package com.furinlab.eightman.mio

import java.io.IOException
import java.util.concurrent.TimeUnit
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.*
import okhttp3.Call
import okhttp3.Callback
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody
import okhttp3.Response
import okio.BufferedSink

class MioFailure(val hint: String, val refused: Boolean = false) : IOException(hint)

private const val MAX_RESPONSE_BYTES = 16L * 1024 * 1024
private const val CONNECTION_ERROR = "通信が途切れました。再送する前に履歴や状態を確認してください。"
private val client = OkHttpClient.Builder()
    .followRedirects(false)
    .followSslRedirects(false)
    .retryOnConnectionFailure(false)
    .connectTimeout(12, TimeUnit.SECONDS)
    .readTimeout(240, TimeUnit.SECONDS)
    .callTimeout(250, TimeUnit.SECONDS)
    .build()

// A 503 with Retry-After: 0 may otherwise cause a second POST even when connection retries are off.
private class SinglePost(json: JsonObject) : RequestBody() {
    private val bytes = json.toString().encodeToByteArray()
    override fun contentType() = "application/json; charset=utf-8".toMediaType()
    override fun contentLength() = bytes.size.toLong()
    override fun isOneShot() = true
    override fun writeTo(sink: BufferedSink) { sink.write(bytes) }
}

private fun invalid(): Nothing = throw MioFailure("応答を確認できません。最新の状態を再取得してください。")
private fun JsonObject.text(name: String) = (this[name] as? JsonPrimitive)?.takeIf { it.isString }?.content
private fun JsonObject.required(name: String) = text(name)?.takeIf { it.isNotBlank() } ?: invalid()
private fun JsonObject.flag(name: String) = (this[name] as? JsonPrimitive)?.takeUnless { it.isString }?.booleanOrNull
private fun JsonObject.number(name: String) = (this[name] as? JsonPrimitive)?.longOrNull
private fun JsonObject.obj(name: String) = this[name] as? JsonObject ?: invalid()
private fun JsonObject.rows(name: String) = (this[name] as? JsonArray)?.map { it as? JsonObject ?: invalid() } ?: invalid()

class MioApi(private val account: Account) {
    private val origin = account.base.toHttpUrlOrNull()?.takeIf {
        (it.isHttps || (BuildConfig.DEBUG && it.host == "127.0.0.1")) &&
            it.encodedPath == "/" && it.query == null && it.fragment == null &&
            it.username.isEmpty() && it.password.isEmpty()
    } ?: throw MioFailure("接続先の HTTPS アドレスを確認してください。")

    init {
        if (!account.subject.matches(Regex("[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}")) || account.subject == "all") {
            throw MioFailure("個別の会話先を指定してください。")
        }
        if (account.token.isEmpty() || account.token.any { it.code !in 33..126 }) {
            throw MioFailure("接続トークンを確認してください。")
        }
    }

    private suspend fun request(
        path: String,
        json: JsonObject? = null,
        write: Boolean = false,
    ): JsonObject = suspendCancellableCoroutine { continuation ->
        val request = Request.Builder()
            .url(origin.newBuilder().encodedPath(path).build())
            .header("Authorization", "Bearer " + account.token)
            .header("Accept", "application/json")
            .apply { if (json != null) post(SinglePost(json)) }
            .build()
        val call = client.newCall(request)
        if (!write && path != "/v1/kamimusuhi/talk") call.timeout().timeout(55, TimeUnit.SECONDS)
        continuation.invokeOnCancellation { call.cancel() }
        call.enqueue(object : Callback {
            override fun onFailure(call: Call, e: IOException) {
                continuation.resumeWithException(MioFailure(CONNECTION_ERROR))
            }

            override fun onResponse(call: Call, response: Response) {
                val result = try {
                    response.use { read(it, write) }
                } catch (e: MioFailure) {
                    continuation.resumeWithException(e)
                    return
                } catch (e: IOException) {
                    onFailure(call, e)
                    return
                } catch (_: IllegalArgumentException) {
                    continuation.resumeWithException(MioFailure("澪からの応答を読み取れませんでした。"))
                    return
                }
                continuation.resume(result)
            }
        })
    }

    private fun read(response: Response, write: Boolean): JsonObject {
        if (response.code == 502 && response.request.url.encodedPath == "/v1/kamimusuhi/talk") {
            // An explicit terminal verdict is distinct from a lost HTTP response.
            val error = try {
                val body = response.peekBody(512L * 1024).string()
                (Json.parseToJsonElement(body) as? JsonObject)?.text("error")
            } catch (_: IllegalArgumentException) {
                null
            }
            if (error == "gate_refused") throw MioFailure("審査で回答が却下されました。", refused = true)
        }
        if (response.code != 200) throw MioFailure(when (response.code) {
            401, 403 -> "接続トークンまたはアクセス権を確認してください。"
            404 -> "対象が見つかりません。接続先と最新の状態を確認してください。"
            409 -> "状態が変化しました。再取得して確認してください。"
            429 -> "混み合っています。しばらくしてから確認してください。"
            in 300..399 -> "転送は許可されていません。接続先を確認してください。"
            else -> "通信に失敗しました（HTTP ${response.code}）。最新の状態を確認してください。"
        })
        val source = response.body?.source() ?: invalid()
        if (source.request(MAX_RESPONSE_BYTES + 1)) throw MioFailure("受信データが大きすぎます。")
        val obj = Json.parseToJsonElement(source.readUtf8()) as? JsonObject ?: invalid()
        if ((obj["error"] != null && obj["error"] != JsonNull) || obj.flag("ok") == false) {
            throw MioFailure("処理に失敗しました。最新の状態を確認してください。")
        }
        if ((write || "ok" in obj) && obj.flag("ok") != true) invalid()
        return obj
    }

    private fun scoped(limit: Int) = buildJsonObject {
        put("subject", account.subject)
        put("limit", limit)
    }

    private fun JsonObject.checkSubject() {
        if (text("subject") != account.subject) invalid()
    }

    private fun JsonObject.turn(message: String, kind: String): Turn {
        checkSubject()
        val reply = if (kind == "answered") required("response") else ""
        // Legacy "route" is the final call and can identify a judge rather than the author.
        val routes = (this["routes"] as? JsonArray).orEmpty().filterIsInstance<JsonObject>()
        val author = routes.singleOrNull {
            it.text("stage") == "generation" && it.flag("selected") == true && it.flag("ok") == true
        }?.text("model")?.takeIf { kind == "answered" }
        val stages = routes.map { call ->
            val stage = when (call.text("stage")) {
                "decision" -> "判断"
                "generation" -> "生成"
                "evaluation" -> "評価"
                else -> "その他"
            }
            listOfNotNull(
                stage,
                call.text("model"),
                call.number("latency_ms")?.let { "$it ms" },
                when {
                    call.flag("ok") == false -> "失敗"
                    call.text("stage") != "generation" -> null
                    call.flag("selected") == true -> "採用"
                    call.number("quality_bps") == 0L -> "修正・却下"
                    else -> null
                },
                if (call.text("selection_reason") == "generation_quality") "過去の評価を反映" else null,
            ).joinToString(" · ")
        }
        val truncated = flag("routes_truncated") == true
        return Turn(
            message, reply, if (kind == "failed" && text("error") == "gate_refused") "refused" else kind,
            author.takeUnless { truncated }, number("latency_ms"), text("ts"),
            if (truncated) stages + "件数が多いため、以降の内訳は省略されました。" else stages,
        )
    }

    suspend fun history(): List<Turn> = withContext(Dispatchers.Default) {
        val result = request("/v1/kamimusuhi/history", scoped(60))
        result.checkSubject()
        // The journal also contains unfinished and failed requests, never replies to display.
        result.rows("turns").map { row -> row.turn(row.required("message"), row.required("kind")) }
    }

    suspend fun talk(text: String): Turn {
        if (text.isBlank() || !text.fitsMessage()) {
            throw MioFailure("メッセージは空欄を避けて32KB以内にしてください。")
        }
        val reply = request("/v1/kamimusuhi/talk", buildJsonObject {
            put("subject", account.subject)
            put("message", text)
        })
        if (reply["delivery_state"] != null && reply["delivery_state"] != JsonNull) invalid()
        return reply.turn(text, "answered")
    }

    suspend fun memories(): List<Memory> = withContext(Dispatchers.Default) {
        val result = request("/v1/kamimusuhi/memory", scoped(24))
        result.checkSubject()
        val domains = result.obj("domains")
        listOf("episodic", "relationship").flatMap { domain ->
            domains.obj(domain).rows("records").map { row ->
                if (row.text("subject_key") != account.subject) invalid()
                val payload = row["payload"] ?: invalid()
                val text = when (payload) {
                    is JsonObject -> listOf("text", "summary", "fact").firstNotNullOfOrNull(payload::text)
                    is JsonPrimitive -> payload.contentOrNull
                    else -> null
                }
                Memory(domain, text ?: payload.toString(), row.text("created_at"), row.number("independent_evidence_count"))
            }
        }.sortedByDescending { it.time }
    }

    suspend fun today(): Today = withContext(Dispatchers.Default) {
        coroutineScope {
            val approvals = async {
                request("/v1/approvals").rows("approvals").filter { it.required("state") == "pending" }.map {
                    val arguments = it["arguments"] ?: invalid()
                    Approval(it.required("id"), it.required("server") + " / " + it.required("tool"), arguments.toString())
                }
            }
            val goals = async {
                request("/v1/commitments", buildJsonObject {
                    put("action", "list")
                    put("all", true)
                }).rows("commitments").map {
                    val checkpoint = it["checkpoint"] as? JsonObject
                    val detail = listOfNotNull(it.text("outcome"), checkpoint?.text("doing"), checkpoint?.text("current_state"))
                        .filter(String::isNotBlank).distinct().joinToString("\n")
                    Goal(it.required("id"), it.required("state"), it.number("updated_at") ?: invalid(),
                        it.required("goal"), it.text("question"), detail)
                }.sortedByDescending { it.updated }
            }
            val posts = request("/v1/feed").rows("posts").map {
                val sources = it.rows("sources").mapNotNull { source ->
                    source.text("url")?.toHttpUrlOrNull()?.takeIf { url ->
                        url.username.isEmpty() && url.password.isEmpty()
                    }?.toString()
                }
                Post(it.required("id"), it.flag("read") ?: invalid(), it.required("title"),
                    it.text("body") ?: invalid(), it.text("why"), sources)
            }
            Today(approvals.await(), goals.await(), posts)
        }
    }

    suspend fun markRead(id: String) {
        val result = request("/v1/feed", buildJsonObject {
            put("action", "mark_read")
            put("id", id)
            put("read", true)
        }, write = true).obj("post")
        if (result.text("id") != id || result.flag("read") != true) invalid()
    }

    suspend fun decide(id: String, approve: Boolean) {
        val result = request("/v1/approvals/decide", buildJsonObject {
            put("id", id)
            put("decision", if (approve) "approve" else "reject")
        }, write = true)
        if (approve) {
            // host_exec returns {ok, result} without the MCP state field.
            if ("state" in result) {
                if (result.text("state") != "done" || result["result"] == null || result["result"] == JsonNull) invalid()
            } else if (result.obj("result").flag("ok") != true) invalid()
        } else {
            val row = result.obj("approval")
            if (row.text("id") != id || row.text("state") != "rejected") invalid()
        }
    }

    suspend fun resume(id: String, note: String) {
        if (note.isBlank()) throw MioFailure("回答を入力してください。")
        val result = request("/v1/commitments", buildJsonObject {
            put("action", "resume")
            put("id", id)
            put("note", note)
        }, write = true).obj("commitment")
        if (result.text("id") != id || result.text("state") != "active") invalid()
    }
}
