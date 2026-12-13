package com.furinlab.eightman.mio

import org.junit.Assert.*
import org.junit.Test

class ConversationTest {
    @Test fun draftSizeIsUtf8AndAppendsDoNotDiscardWork() {
        assertTrue("a".repeat(32768).fitsMessage())
        assertFalse(("あ".repeat(10922) + "あ").fitsMessage())
        assertTrue("澪".repeat(10922).fitsMessage())
        assertEquals("メモ\n\n記事", "メモ".appendParagraph("記事"))
        assertEquals("リンク", "".appendParagraph("リンク"))
        assertFalse(Draft("sensitive", "sensitive").toString().contains("sensitive"))
    }

    @Test fun markupKeepsCodeAndUnclosedMarkersLiteral() {
        val input = "会話の**続き**を`共有`\n```\n**literal**\n```\n**未完"
        val formatted = renderMioText(input)
        assertEquals("会話の続きを共有\n```\n**literal**\n```\n**未完", formatted.text)
        assertTrue(formatted.spanStyles.isNotEmpty())
    }

    @Test fun daypartAndPriorityDependOnRealItems() {
        assertEquals("おはよう", greeting(5))
        assertEquals("こんにちは", greeting(11))
        assertEquals("こんばんは", greeting(18))
        val post = Post("p", false, "記事", "", null, emptyList())
        val info = Today(emptyList(), emptyList(), listOf(post))
        assertTrue(dailyLine(info).contains("未読の記事が1件"))
        val ask = Goal("a", "escalated", 1, "進捗", "どれ？", "")
        val approval = Approval("b", "実行前", "{}")
        assertTrue(dailyLine(info.copy(approvals = listOf(approval), goals = listOf(ask))).contains("2件"))
        assertFalse(dailyLine(info.copy(posts = listOf(post.copy(read = true)))).contains("未読"))
    }
}
