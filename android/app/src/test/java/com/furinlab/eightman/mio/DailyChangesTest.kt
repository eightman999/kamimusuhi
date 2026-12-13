package com.furinlab.eightman.mio

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class DailyChangesTest {
    @Test fun silentBaselineAndAggregatedDeduplication() {
        val snapshot = DailyChanges().apply {
            post("article", false)
            approval("decision")
            goal("goal", "escalated", "private question")
        }
        val initial = snapshot.compare(null)
        assertFalse(initial.notify)
        assertFalse(initial.checkpoint.contains("article"))
        assertFalse(initial.checkpoint.contains("private question"))
        assertFalse(snapshot.compare(initial.checkpoint).notify)
        val after = DailyChanges().apply {
            approval("decision")
            post("article", false)
            goal("goal", "escalated", " private question ")
        }
        assertFalse(after.compare(initial.checkpoint).notify)
        after.goal("goal", "escalated", "different question")
        assertTrue(after.compare(initial.checkpoint).notify)
    }

    @Test fun newItemsAfterEmptyPollAreNotSilentlyIgnored() {
        val empty = DailyChanges().compare(null)
        for (item in listOf(
            DailyChanges().apply { approval("id") },
            DailyChanges().apply { goal("id", "done", null) },
            DailyChanges().apply { goal("id", "escalated", null) },
            DailyChanges().apply { post("id", false) },
        )) {
            assertTrue(item.compare(empty.checkpoint).notify)
            assertFalse(item.compare(item.compare(empty.checkpoint).checkpoint).notify)
        }
    }

    @Test fun resolvedAndResurfacingItemsAreQuietButCompletionIsNew() {
        val initial = DailyChanges().apply {
            post("id", true)
            goal("id", "escalated", "question")
            approval("id")
        }.compare(null)
        val later = DailyChanges().apply {
            goal("id", "active", null)
            goal("other", "abandoned", null)
            post("new", true)
            approval("")
        }.compare(initial.checkpoint)
        assertFalse(later.notify)
        val current = DailyChanges().apply {
            approval("id")
            post("id", false)
            goal("id", "escalated", "question")
        }
        assertFalse(current.compare(later.checkpoint).notify)
        current.goal("id", "done", null)
        assertTrue(current.compare(later.checkpoint).notify)
    }
}
