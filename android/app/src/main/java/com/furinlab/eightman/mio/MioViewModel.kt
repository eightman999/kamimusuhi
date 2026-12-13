package com.furinlab.eightman.mio

import android.app.Application
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import java.io.IOException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

enum class Page(val label: String) { TODAY("今日"), CHAT("会話"), MEMORY("記憶"), SETTINGS("設定") }

internal fun String.fitsMessage() = length <= 32768 && encodeToByteArray().size <= 32768

internal fun String.appendParagraph(text: String) = if (isBlank()) text else trimEnd() + "\n\n" + text

class MioViewModel(application: Application) : AndroidViewModel(application) {
    private val store = MioStore(application)
    private val storage = Mutex()
    private var account by mutableStateOf<Account?>(null)
    val connected get() = account != null
    val subject get() = account?.subject.orEmpty()
    val base get() = account?.base.orEmpty()
    var ready by mutableStateOf(false)
        private set
    var busy by mutableStateOf(false)
        private set
    var page by mutableStateOf(Page.TODAY)
        private set
    var notice by mutableStateOf<String?>(null)
    var loadError by mutableStateOf<String?>(null)
        private set
    var loading by mutableStateOf(false)
        private set
    var today by mutableStateOf<Today?>(null)
        private set
    var turns by mutableStateOf<List<Turn>>(emptyList())
        private set
    var memories by mutableStateOf<List<Memory>>(emptyList())
        private set
    var draft by mutableStateOf(Draft())
        private set
    var incoming by mutableStateOf<String?>(null)
        private set
    var wantVoice by mutableStateOf(false)
    var sending by mutableStateOf(false)
        private set

    private var refreshJob: Job? = null
    private var draftJob: Job? = null

    init {
        viewModelScope.launch {
            try {
                val (user, saved) = withContext(Dispatchers.IO) { store.account() to store.draft() }
                account = user
                if (user != null) {
                    draft = saved
                    if (saved.uncertain != null && page == Page.TODAY) page = Page.CHAT
                    refresh()
                }
            } catch (_: IOException) {
                notice = "端末の保存データを開けません。接続情報を再設定してください。"
            } finally {
                ready = true
            }
        }
    }

    fun connect(url: String, token: String, subject: String) {
        if (busy || !ready || connected) return
        val user = Account(url.trim().removeSuffix("/"), token.trim(), subject.trim())
        busy = true
        notice = null
        viewModelScope.launch {
            try {
                val history = MioApi(user).history()
                withContext(Dispatchers.IO) {
                    storage.withLock {
                        DailyUpdates.setEnabled(getApplication(), false)
                        store.connect(user)
                    }
                }
                turns = history
                account = user
                if (page != Page.CHAT) refresh()
            } catch (e: IOException) {
                notice = (e as? MioFailure)?.hint ?: "接続情報を保存できませんでした。"
            } finally {
                busy = false
            }
        }
    }

    fun disconnect() {
        if (busy || sending) return
        busy = true
        cancelRefresh()
        draftJob?.cancel()
        viewModelScope.launch {
            try {
                withContext(Dispatchers.IO) {
                    storage.withLock {
                        DailyUpdates.setEnabled(getApplication(), false)
                        store.disconnect()
                    }
                }
                notice = null
            } catch (_: IOException) {
                notice = "保存データの消去を確認できません。端末の空き容量を確認してください。"
            } finally {
                account = null
                page = Page.TODAY
                turns = emptyList()
                memories = emptyList()
                today = null
                draft = Draft()
                incoming = null
                wantVoice = false
                busy = false
            }
        }
    }

    fun navigate(target: Page) {
        page = target
        wantVoice = false
        refresh()
    }

    fun open(destination: String?, sharedText: String?) {
        when {
            sharedText != null -> {
                val text = sharedText.trim()
                if (text.isEmpty() || !text.fitsMessage()) {
                    notice = "共有できるのは空欄を除く32KB以内のテキストです。"
                    return
                }
                incoming = text
                navigate(Page.CHAT)
            }
            destination == "today" -> navigate(Page.TODAY)
            destination == "chat" || destination == "voice" -> {
                navigate(Page.CHAT)
                wantVoice = destination == "voice"
            }
        }
    }

    // Even an exported intent from an unknown sender can only propose a draft.
    fun resolveShare(accept: Boolean) {
        if (accept) addToDraft(incoming ?: return)
        incoming = null
    }

    private fun cancelRefresh() {
        refreshJob?.cancel()
        refreshJob = null
        loading = false
        loadError = null
    }

    fun refresh() {
        cancelRefresh()
        val user = account ?: return
        val requested = page
        if (requested == Page.SETTINGS || (requested == Page.CHAT && sending)) return
        loading = true
        refreshJob = viewModelScope.launch {
            try {
                val api = MioApi(user)
                when (requested) {
                    Page.TODAY -> today = api.today()
                    Page.CHAT -> turns = api.history()
                    Page.MEMORY -> memories = api.memories()
                    Page.SETTINGS -> Unit
                }
            } catch (e: IOException) {
                loadError = (e as? MioFailure)?.hint ?: "更新できませんでした。"
            } finally {
                if (isActive) loading = false
            }
        }
    }

    private suspend fun persist(value: Draft) = withContext(Dispatchers.IO) {
        storage.withLock { store.saveDraft(value) }
    }

    fun edit(text: String) {
        if (!text.fitsMessage()) {
            notice = "下書きは32KB以内にしてください。"
            return
        }
        draft = draft.copy(text = text)
        saveLater()
    }

    fun addToDraft(text: String) {
        if (page != Page.CHAT) navigate(Page.CHAT)
        edit(draft.text.appendParagraph(text))
    }

    fun saveLater(immediate: Boolean = false) {
        if (!connected) return
        draftJob?.cancel()
        val value = draft
        draftJob = viewModelScope.launch {
            if (!immediate) delay(300)
            try {
                persist(value)
            } catch (_: IOException) {
                notice = "下書きは端末に保存できていません。"
            }
        }
    }

    fun resolveUncertain(restore: Boolean) {
        if (sending) return
        val message = draft.uncertain ?: return
        val text = if (restore) draft.text.appendParagraph(message) else draft.text
        if (!text.fitsMessage()) {
            notice = "先に下書きを短くしてください。"
            return
        }
        draft = Draft(text)
        saveLater(true)
    }

    fun send() {
        val user = account ?: return
        val text = draft.text.trim()
        if (text.isBlank() || sending || draft.uncertain != null || busy) return
        cancelRefresh()
        draftJob?.cancel()
        draft = Draft(uncertain = text)
        sending = true
        notice = null
        viewModelScope.launch {
            try {
                // Persist first. A killed process must not make a half-sent POST look unsent.
                persist(draft)
                val answer = MioApi(user).talk(text)
                turns = (turns + answer).takeLast(60)
                draft = draft.copy(uncertain = null)
                saveLater(true)
            } catch (e: IOException) {
                if (e is MioFailure && e.refused) {
                    turns = (turns + Turn(text, "", "refused")).takeLast(60)
                    draft = draft.copy(uncertain = null)
                    saveLater(true)
                } else if (e is MioFailure) {
                    notice = e.hint
                } else {
                    draft = Draft(text.appendParagraph(draft.text).trimEnd())
                    notice = "端末に送信状態を保存できなかったため、送信を中止しました。"
                }
            } finally {
                sending = false
            }
        }
    }

    // No automatic retries for side effects. A failed refresh after a successful action
    // leaves its local copy retired rather than presenting the same approval twice.
    private fun change(success: String, operation: suspend (MioApi) -> Unit) {
        val user = account ?: return
        if (busy) return
        cancelRefresh()
        busy = true
        viewModelScope.launch {
            try {
                operation(MioApi(user))
                notice = success
            } catch (e: IOException) {
                notice = (e as? MioFailure)?.hint ?: "結果が不明です。最新の状態を確認してください。"
            } finally {
                busy = false
                if (page == Page.TODAY) refresh()
            }
        }
    }

    fun decide(item: Approval, approve: Boolean) = change(if (approve) "承認し、実行が完了しました。" else "却下しました。") {
        it.decide(item.id, approve)
        today = today?.let { t -> t.copy(approvals = t.approvals.filterNot { a -> a.id == item.id }) }
    }

    fun resume(item: Goal, note: String) = change("回答を送り、作業を再開しました。") {
        it.resume(item.id, note)
        today = today?.let { t -> t.copy(goals = t.goals.filterNot { g -> g.id == item.id }) }
    }

    fun markRead(post: Post) = change("既読にしました。") {
        it.markRead(post.id)
        today = today?.let { t -> t.copy(posts = t.posts.map { p -> if (p.id == post.id) p.copy(read = true) else p }) }
    }
}
