package com.furinlab.eightman.mio

data class Account(val base: String, val token: String, val subject: String) {
    override fun toString() = "Account(redacted)"
}

data class Today(val approvals: List<Approval>, val goals: List<Goal>, val posts: List<Post>)
data class Approval(val id: String, val title: String, val arguments: String)
data class Goal(
    val id: String,
    val state: String,
    val updated: Long,
    val goal: String,
    val question: String?,
    val detail: String,
)
data class Post(
    val id: String,
    val read: Boolean,
    val title: String,
    val body: String,
    val why: String?,
    val sources: List<String>,
)
data class Turn(
    val message: String,
    val reply: String,
    val kind: String = "answered",
    val model: String? = null,
    val latency: Long? = null,
    val time: String? = null,
    val stages: List<String> = emptyList(),
)
data class Memory(val category: String, val body: String, val time: String?, val evidence: Long? = null)
