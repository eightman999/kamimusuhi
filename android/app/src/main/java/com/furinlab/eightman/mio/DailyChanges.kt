package com.furinlab.eightman.mio

import java.security.MessageDigest
import java.util.Base64

/** Only opaque keys are retained on the phone. Feed items already read at first sight
 * are remembered too, so marking an old post unread is not a new event. */
internal class DailyChanges {
    private val observed = linkedSetOf<String>()
    private val actionable = mutableSetOf<String>()
    private val digest = MessageDigest.getInstance("SHA-256")

    fun approval(id: String) = remember("approval", id)
    fun post(id: String, read: Boolean) = remember("post", id, notify = !read)

    fun goal(id: String, state: String, question: String?) {
        when (state) {
            "done" -> remember("done", id)
            // A routine timestamp change on an outstanding question is not a new question.
            "escalated" -> remember("question", id, question.orEmpty().trim())
        }
    }

    private fun remember(kind: String, id: String, version: String = "", notify: Boolean = true) {
        if (id.isBlank()) return
        val bytes = "$kind:${id.length}:$id:$version".toByteArray()
        val key = Base64.getEncoder().encodeToString(digest.digest(bytes))
        observed.add(key)
        if (notify) actionable.add(key)
    }

    /** A null baseline is the first successful poll. An empty one is a real empty inbox.
     * Keep all current IDs plus a bounded tail for items that disappear then resurface. */
    fun compare(previous: String?): Delta {
        val past = previous.orEmpty().split(',').filter(String::isNotEmpty).toSet()
        val changed = previous != null && actionable.any { it !in past }
        val absent = past.filterNot(observed::contains).takeLast(512)
        return Delta(changed, (absent + observed).joinToString(","))
    }

    data class Delta(val notify: Boolean, val checkpoint: String)
}
