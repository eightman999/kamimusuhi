package com.furinlab.eightman.mio

import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okhttp3.mockwebserver.SocketPolicy
import org.junit.After
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Test

class MioApiTest {
    private val server = MockWebServer()
    private lateinit var account: Account
    private val api get() = MioApi(account)

    @Before fun setUp() {
        server.start(java.net.InetAddress.getByName("127.0.0.1"), 0)
        account = Account("http://127.0.0.1:${server.port}", "fixture-only", "demo")
    }

    @After fun tearDown() = server.shutdown()

    private fun response(body: String) = MockResponse().setBody(body)

    private suspend fun failure(block: suspend () -> Unit): MioFailure {
        try {
            block()
        } catch (e: MioFailure) {
            return e
        }
        throw AssertionError("An unconfirmed operation must not succeed")
    }

    @Test fun originAndSubjectStayPrivate() = runBlocking {
        assertFalse(account.toString().contains(account.token))
        listOf("all", "*", "-x", "a/b", "x".repeat(65)).forEach {
            failure { MioApi(account.copy(subject = it)) }
        }
        listOf("http://example.org", "https://example.org/api", "https://user@example.org", "https://example.org/?q=1").forEach {
            failure { MioApi(account.copy(base = it)) }
        }
        if (!BuildConfig.DEBUG) failure { MioApi(account) }
        assertEquals(0, server.requestCount)
    }

    @Test fun talkUsesSelectedAuthorAndSerializesInput() = runBlocking {
        assumeTrue(BuildConfig.DEBUG)
        server.enqueue(response("""{"subject":"demo","response":"返事","latency_ms":641,
          "routes":[{"stage":"decision","model":"small","ok":true,"latency_ms":20},
                    {"stage":"generation","model":"writer","selected":true,"ok":true},
                    {"stage":"evaluation","model":"judge","ok":true}],
          "route":{"model":"judge"}}"""))
        val text = "テスト\n\"日記\""
        val turn = api.talk(text)
        val req = server.takeRequest()
        assertEquals("/v1/kamimusuhi/talk", req.path)
        assertEquals("POST", req.method)
        assertTrue(req.getHeader("Authorization") == "Bearer " + account.token)
        val payload = Json.parseToJsonElement(req.body.readUtf8()).jsonObject
        assertEquals("demo", payload.getValue("subject").jsonPrimitive.content)
        assertEquals(text, payload.getValue("message").jsonPrimitive.content)
        assertEquals("writer", turn.model)
        assertEquals("判断 · small · 20 ms", turn.stages.first())
        assertEquals(641L, turn.latency)
        assertEquals("返事", turn.reply)
    }

    @Test fun refusalIsDifferentFromAnUnconfirmedNetworkError() = runBlocking {
        assumeTrue(BuildConfig.DEBUG)
        server.enqueue(response("""{"error":"gate_refused"}""").setResponseCode(502))
        server.enqueue(response("<html>bad gateway</html>").setResponseCode(502))
        server.enqueue(response("""{"subject":"demo","turns":[
          {"subject":"demo","message":"hi","kind":"failed","error":"gate_refused","response":"discarded"}
        ]}"""))
        assertTrue(failure { api.talk("hi") }.refused)
        assertFalse(failure { api.talk("hi again") }.refused)
        val turn = api.history().single()
        assertEquals("refused", turn.kind)
        assertEquals("", turn.reply)
        assertEquals(3, server.requestCount)
    }

    @Test fun historyFoldsNoPendingOrUncertainReplyIntoSuccess() = runBlocking {
        assumeTrue(BuildConfig.DEBUG)
        server.enqueue(response("""{"subject":"demo","turns":[
        {"subject":"demo","kind":"answered","message":"a","response":"b","route":{"model":"judge"}},
        {"subject":"demo","kind":"received","message":"c","response":null},
        {"subject":"demo","kind":"failed","message":"d","error":"internal"},
        {"subject":"demo","kind":"proposed","message":"e","response":"proposal"}
        ]}"""))
        val turns = api.history()
        assertEquals(listOf("answered","received","failed","proposed"), turns.map { it.kind })
        assertNull(turns.first().model)
        assertEquals(listOf("b", "", "", ""), turns.map { it.reply })
    }

    @Test fun missingOrAmbiguousGenerationNeverNamesAnAuthor() = runBlocking {
        assumeTrue(BuildConfig.DEBUG)
        val generation = """{"stage":"generation","model":"candidate","ok":true,"selected":true}"""
        for (calls in listOf(
            """{"stage":"generation","model":"candidate","ok":false,"selected":true}""",
            """{"stage":"generation","model":"candidate","ok":true}""",
            "$generation,$generation",
        )) {
            server.enqueue(response("""{"subject":"demo","response":"返事","routes":[$calls]}"""))
            assertNull(api.talk("test").model)
        }
    }

    @Test fun historyAndMemoryRejectCrossSubjectResponses() = runBlocking {
        assumeTrue(BuildConfig.DEBUG)
        server.enqueue(response("""{"subject":"demo","turns":[{"subject":"other","message":"a","kind":"answered","response":"b"}]}"""))
        server.enqueue(response("""{"subject":"demo","domains":{"episodic":{"records":[{"subject_key":"other","payload":"hidden"}]},"relationship":{"records":[]}}}"""))
        failure { api.history() }
        failure { api.memories() }
        assertEquals(2, server.requestCount)
    }

    @Test fun memorySupportsStringAndStructuredPayloads() = runBlocking {
        assumeTrue(BuildConfig.DEBUG)
        server.enqueue(response("""{"subject":"demo","domains":{
          "episodic":{"records":[{"subject_key":"demo","payload":"昨日","created_at":"2026-12-11T00:00:00Z"}]},
          "relationship":{"records":[{"subject_key":"demo","payload":{"fact":"今日"},"created_at":"2026-12-12T00:00:00Z"}]}
        }}"""))
        assertEquals(listOf("今日", "昨日"), api.memories().map { it.body })
        assertTrue(server.takeRequest().body.readUtf8().contains("\"subject\":\"demo\""))
    }

    @Test fun todayLoadsAllCommitmentsAndOnlyPendingApprovals() = runBlocking {
        assumeTrue(BuildConfig.DEBUG)
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest) = when (request.path) {
                "/v1/approvals" -> response("""{"approvals":[
                  {"id":"a","server":"docs","tool":"write","arguments":{"count":2},"state":"pending"},
                  {"id":"b","state":"done"}]}""")
                "/v1/commitments" -> if (request.body.readUtf8().contains("\"all\":true")) response(
                    """{"commitments":[{"id":"g","goal":"調査","updated_at":320,"state":"done","outcome":"完了"}]}"""
                ) else MockResponse().setResponseCode(400)
                "/v1/feed" -> response("""{"posts":[{"id":"p","read":false,"title":"空","body":"雲",
                    "sources":[{"url":"https://example.org/x"},{"url":"javascript:void(0)"}]}]}""")
                else -> MockResponse().setResponseCode(404)
            }
        }
        val today = api.today()
        assertEquals(Approval("a", "docs / write", """{"count":2}"""), today.approvals.single())
        assertEquals("完了", today.goals.single().detail)
        assertEquals(listOf("https://example.org/x"), today.posts.single().sources)
    }

    @Test fun checkedMutationsRequireTheExpectedResult() = runBlocking {
        assumeTrue(BuildConfig.DEBUG)
        server.enqueue(response("""{"ok":true,"result":{"ok":true}}"""))
        server.enqueue(response("""{"ok":true,"state":"done","result":{"message":"done"}}"""))
        server.enqueue(response("""{"ok":true,"approval":{"id":"r","state":"rejected"}}"""))
        server.enqueue(response("""{"ok":true,"post":{"id":"p","read":true}}"""))
        server.enqueue(response("""{"ok":true,"commitment":{"id":"g","state":"active"}}"""))
        api.decide("a", true)
        api.decide("b", true)
        api.decide("r", false)
        api.markRead("p")
        api.resume("g", "続けて")
        assertEquals(listOf("approve", "approve", "reject", "mark_read", "resume"), List(5) {
            val body = Json.parseToJsonElement(server.takeRequest().body.readUtf8()).jsonObject
            (body["decision"] ?: body.getValue("action")).jsonPrimitive.content
        })
    }

    @Test fun failedAmbiguousOrMismatchedResponsesNeverReportSuccess() = runBlocking {
        assumeTrue(BuildConfig.DEBUG)
        listOf(
            """{"ok":false,"result":{"error":"private-detail"}}""",
            """{"ok":true,"state":"failed","result":{}}""",
            """{"ok":true,"result":{}}""",
            """{"ok":"true","result":{}}""",
            """{}""",
        ).forEach {
            server.enqueue(response(it))
            assertFalse(failure { api.decide("a", true) }.hint.contains("private-detail"))
        }
        server.enqueue(response("""{"ok":true,"commitment":{"id":"other","state":"active"}}"""))
        failure { api.resume("g", "再開") }
        server.enqueue(response("""{"ok":true,"post":{"id":"p","read":false}}"""))
        failure { api.markRead("p") }
        server.enqueue(response("""{"subject":"demo","response":"提案","delivery_state":"proposed_pending_verification"}"""))
        failure { api.talk("テスト") }
        server.enqueue(response("<html>private-detail</html>"))
        assertFalse(failure { api.history() }.hint.contains("private-detail"))
    }

    @Test fun redirectsAndServiceRetriesCannotReplayWrites() = runBlocking {
        assumeTrue(BuildConfig.DEBUG)
        server.enqueue(MockResponse().setResponseCode(307).setHeader("Location", account.base + "/other"))
        server.enqueue(MockResponse().setResponseCode(503).setHeader("Retry-After", "0"))
        server.enqueue(response("""{"subject":"demo","response":"replayed"}"""))
        failure { api.talk("one") }
        failure { api.talk("two") }
        assertEquals(2, server.requestCount)
    }

    @Test fun cancellationStopsAWedgedRequest() = runBlocking {
        assumeTrue(BuildConfig.DEBUG)
        server.enqueue(MockResponse().setSocketPolicy(SocketPolicy.NO_RESPONSE))
        val turn = async(start = CoroutineStart.UNDISPATCHED) { api.talk("wait") }
        assertNotNull(server.takeRequest(2, TimeUnit.SECONDS))
        withTimeout(2_000) { turn.cancelAndJoin() }
        assertTrue(turn.isCancelled)
    }

    @Test fun validateBeforeUsingNetwork() = runBlocking {
        assumeTrue(BuildConfig.DEBUG)
        failure { api.talk(" ") }
        failure { api.talk("あ".repeat(12_000)) }
        failure { api.resume("g", " ") }
        assertEquals(0, server.requestCount)
    }
}
