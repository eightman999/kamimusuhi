package com.furinlab.eightman.mio

import android.app.NotificationManager
import android.appwidget.AppWidgetManager
import android.content.Context
import android.content.Intent
import android.widget.FrameLayout
import android.widget.RemoteViews
import android.widget.TextView
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.work.workDataOf
import java.io.IOException
import java.net.InetAddress
import kotlinx.coroutines.runBlocking
import java.util.concurrent.atomic.AtomicInteger
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith

/** Uses only a fresh debug install and a loopback fake. Never opens an existing connection. */
@RunWith(AndroidJUnit4::class)
class CompanionTest {
    @get:Rule val compose = createEmptyComposeRule()
    private val context get() = ApplicationProvider.getApplicationContext<Context>()

    private fun await(matcher: SemanticsMatcher) {
        compose.waitUntil(15_000) { compose.onAllNodes(matcher).fetchSemanticsNodes().isNotEmpty() }
    }

    @Test fun widgetContainsThreeDestinations() {
        val info = AppWidgetManager.getInstance(context).installedProviders.single {
            it.provider.packageName == context.packageName && it.provider.className == MioWidget::class.java.name
        }
        compose.runOnUiThread {
            val view = RemoteViews(context.packageName, info.initialLayout).apply(context, FrameLayout(context))
            assertEquals("今日", view.findViewById<TextView>(R.id.widget_today_label).text)
            assertEquals("入力", view.findViewById<TextView>(R.id.widget_chat).text)
            assertEquals("音声", view.findViewById<TextView>(R.id.widget_voice).text)
        }
        assertEquals(3, Shortcut.entries.map { it.intent(context) }.distinct().size)
    }

    @Test fun firstPollFailureAndUnsubscribePreserveBoundaries() {
        val store = MioStore(context)
        assumeTrue(BuildConfig.DEBUG && store.account() == null && store.draft() == Draft() && !DailyUpdates.enabled(context))
        val state = AtomicInteger()
        val prefs = context.getSharedPreferences("mio.daily", Context.MODE_PRIVATE)
        val manager = checkNotNull(context.getSystemService(NotificationManager::class.java))
        val server = MockWebServer()
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val data = when (request.path) {
                    "/v1/approvals" -> """{"approvals":[]}"""
                    "/v1/commitments" -> """{"commitments":[]}"""
                    "/v1/feed" -> when (state.get()) {
                        0 -> """{"posts":[]}"""
                        1 -> return MockResponse().setResponseCode(503)
                        else -> """{"posts":[{"id":"private-id","title":"private-title","body":"private-body","read":false,"sources":[]}]}"""
                    }
                    else -> return MockResponse().setResponseCode(404)
                }
                return MockResponse().setBody(data)
            }
        }
        server.start(InetAddress.getByName("127.0.0.1"), 0)
        try {
            store.connect(Account("http://127.0.0.1:${server.port}", "fixture-only", "demo"))
            DailyUpdates.setEnabled(context, true)
            val data = workDataOf("subscription" to prefs.getString("subscription", null))
            compose.waitUntil(25_000) { prefs.contains("checkpoint") }
            assertEquals("", prefs.getString("checkpoint", null))
            assertTrue(manager.activeNotifications.isEmpty())
            state.set(1)
            try {
                runBlocking { DailyUpdates.poll(context, data) }
                fail("Failed fetch should not be committed")
            } catch (_: IOException) {
                assertEquals("", prefs.getString("checkpoint", null))
            }
            state.set(2)
            runBlocking { DailyUpdates.poll(context, data) }
            val baseline = prefs.getString("checkpoint", null)
            assertTrue(!baseline.isNullOrEmpty() && !baseline.contains("private"))
            DailyUpdates.setEnabled(context, false)
            val calls = server.requestCount
            runBlocking { DailyUpdates.poll(context, data) }
            assertEquals(calls, server.requestCount)
            assertFalse(prefs.contains("checkpoint"))
        } finally {
            DailyUpdates.setEnabled(context, false)
            server.shutdown()
            store.disconnect()
        }
    }

    @Test fun connectShareSendAndRecover() {
        val store = MioStore(context)
        assumeTrue(BuildConfig.DEBUG && store.account() == null && store.draft() == Draft())
        val calls = AtomicInteger()
        val approvals = AtomicInteger()
        val server = MockWebServer()
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val response = MockResponse()
                val payload = when (request.path) {
                    "/v1/kamimusuhi/history" -> """{"subject":"local-user","turns":[]}"""
                    "/v1/approvals" -> """{"approvals":[{"id":"a","server":"demo","tool":"run","state":"pending","arguments":{"action":"example"}}]}"""
                    "/v1/approvals/decide" -> {
                        approvals.incrementAndGet()
                        """{"ok":false}"""
                    }
                    "/v1/commitments" -> """{"commitments":[]}"""
                    "/v1/feed" -> """{"posts":[]}"""
                    "/v1/kamimusuhi/talk" -> {
                        if (calls.incrementAndGet() > 1) return response.setResponseCode(504)
                        """{"subject":"local-user","response":"届きました","routes":[{"stage":"generation","ok":true,"selected":true,"model":"author"}]}"""
                    }
                    "/v1/kamimusuhi/memory" -> """{"subject":"local-user","domains":{"episodic":{"records":[{"subject_key":"local-user","payload":{"text":"好きな色は緑"}}]},"relationship":{"records":[]}}}"""
                    else -> return response.setResponseCode(404)
                }
                return response.setBody(payload)
            }
        }
        server.start(InetAddress.getByName("127.0.0.1"), 0)
        try {
            ActivityScenario.launch<MainActivity>(MainActivity::class.java).use { app ->
                await(hasTestTag("connect"))
                compose.onNodeWithTag("url").performTextInput("http://127.0.0.1:${server.port}")
                compose.onNodeWithTag("token").performTextInput("fixture-only")
                compose.onNodeWithTag("connect").performScrollTo().performClick()
                await(hasText("実行内容を確認"))
                compose.onNodeWithText("実行内容を確認").performScrollTo().performClick()
                compose.onNodeWithText("承認して実行").assertIsDisplayed()
                compose.onNodeWithText("戻る").performClick()
                assertEquals(0, approvals.get())
                assertFalse(DailyUpdates.enabled(context))
                assertNotNull(store.account())
                app.onActivity { activity ->
                    activity.startActivity(Intent(activity, MainActivity::class.java)
                        .setAction(Intent.ACTION_SEND).setType("text/plain")
                        .putExtra(Intent.EXTRA_TEXT, "記事を相談"))
                }
                await(hasText("下書きに追加"))
                compose.onNodeWithText("下書きに追加").performClick()
                compose.onNodeWithTag("draft").assertTextContains("記事を相談")
                assertEquals(0, calls.get())
                compose.onNodeWithContentDescription("送信").performClick()
                await(hasText("届きました"))
                compose.onNodeWithText("応答の内訳").performClick()
                compose.onNodeWithText("生成 · author · 採用").assertExists()
                compose.onNodeWithContentDescription("音声入力").performClick()
                compose.onNodeWithText("音声で入力").assertIsDisplayed()
                compose.onNodeWithText("やめる").performClick()
                assertEquals(1, calls.get())
                compose.onNodeWithTag("nav-MEMORY").performClick()
                await(hasText("好きな色は緑"))
                compose.onNodeWithText("訂正を相談").performClick()
                compose.onNodeWithTag("draft").assertTextContains("好きな色は緑", substring = true)
                assertEquals(1, calls.get())
                compose.onNodeWithContentDescription("送信").performClick()
                await(hasText("送信結果を確認してください"))
                app.recreate()
                await(hasText("送信結果を確認してください"))
                compose.onNodeWithText("下書きへ").performClick()
                compose.waitUntil(10_000) { store.draft().text.contains("好きな色は緑") }
                assertEquals(2, calls.get())
                val raw = context.getSharedPreferences("mio_private", Context.MODE_PRIVATE).all.values.joinToString()
                assertFalse(raw.contains("fixture-only") || raw.contains("好きな色は緑"))
                assertEquals("local-user", store.account()?.subject)
                compose.onNodeWithTag("nav-SETTINGS").performClick()
                compose.onNodeWithText("接続を解除").performScrollTo().performClick()
                compose.onNodeWithText("解除する").performClick()
                await(hasTestTag("connect"))
                assertNull(store.account())
                assertEquals(Draft(), store.draft())
            }
        } finally {
            server.shutdown()
            store.disconnect()
        }
    }
}
