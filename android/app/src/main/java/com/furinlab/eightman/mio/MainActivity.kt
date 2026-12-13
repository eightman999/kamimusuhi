package com.furinlab.eightman.mio

import android.content.ActivityNotFoundException
import android.content.Intent
import android.os.Bundle
import android.speech.RecognizerIntent
import android.speech.tts.TextToSpeech
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import java.util.Locale

class MainActivity : ComponentActivity() {
    private val vm by viewModels<MioViewModel>()
    private var speech: TextToSpeech? = null
    private var speechReady = false
    private var foreground = false
    private var started = false

    private val recognition = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
        if (result.resultCode == RESULT_OK && vm.connected) {
            val words = result.data?.getStringArrayListExtra(RecognizerIntent.EXTRA_RESULTS)
                ?.firstOrNull()?.trim().orEmpty()
            if (words.isNotBlank()) vm.addToDraft(words) else vm.notice = "音声を聞き取れませんでした。"
        }
    }

    private fun voiceInput() {
        val request = Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH)
            .putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM)
            .putExtra(RecognizerIntent.EXTRA_LANGUAGE, "ja-JP")
            .putExtra(RecognizerIntent.EXTRA_PROMPT, "澪へのメッセージを入力")
            .putExtra(RecognizerIntent.EXTRA_PREFER_OFFLINE, true)
        try {
            recognition.launch(request)
        } catch (_: ActivityNotFoundException) {
            vm.notice = "音声入力に対応するアプリがありません。キーボードから入力できます。"
        } catch (_: SecurityException) {
            vm.notice = "端末で音声入力が許可されていません。"
        }
    }

    private fun readAloud(text: String) {
        if (speech?.isSpeaking == true) {
            speech?.stop()
            return
        }
        if (speechReady) {
            speak(text)
            return
        }
        if (speech != null) return
        speech = TextToSpeech(applicationContext) { result ->
            runOnUiThread {
                val engine = speech ?: return@runOnUiThread
                val voice = if (result == TextToSpeech.SUCCESS) {
                    engine.voices?.firstOrNull {
                        it.locale.language == Locale.JAPANESE.language && !it.isNetworkConnectionRequired
                    }
                } else null
                if (voice != null && engine.setVoice(voice) == TextToSpeech.SUCCESS) {
                    speechReady = true
                    speak(text)
                } else {
                    engine.shutdown()
                    speech = null
                    vm.notice = "端末に日本語のオフライン読み上げ音声が見つかりません。"
                }
            }
        }
    }

    private fun speak(text: String) {
        if (!foreground || !vm.connected) return
        val chunks = text.chunked(TextToSpeech.getMaxSpeechInputLength() - 1)
        for ((i, part) in chunks.withIndex()) {
            val mode = if (i == 0) TextToSpeech.QUEUE_FLUSH else TextToSpeech.QUEUE_ADD
            if (speech?.speak(part, mode, null, "mio-$i") == TextToSpeech.ERROR) {
                vm.notice = "読み上げに失敗しました。"
                return
            }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        if (!BuildConfig.DEBUG) window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        if (savedInstanceState == null) receive(intent)
        setContent { MioApp(vm, ::voiceInput, ::readAloud) }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        receive(intent)
    }

    private fun receive(intent: Intent) {
        if (intent.action == Intent.ACTION_SEND && intent.type == "text/plain") {
            val content = intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString()
            if (content == null) vm.notice = "共有されたテキストがありません。"
            else vm.open(null, content)
        } else {
            vm.open(intent.getStringExtra("page"), null)
        }
    }

    override fun onStart() {
        super.onStart()
        foreground = true
        if (started && vm.connected && !vm.loading && !vm.busy) vm.refresh()
        started = true
    }

    override fun onStop() {
        foreground = false
        speech?.stop()
        vm.saveLater(immediate = true)
        super.onStop()
    }

    override fun onDestroy() {
        speech?.shutdown()
        speech = null
        super.onDestroy()
    }
}
