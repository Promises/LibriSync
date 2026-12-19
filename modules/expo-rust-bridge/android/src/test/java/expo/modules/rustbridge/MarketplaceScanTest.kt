package expo.modules.rustbridge

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Run: ./gradlew :expo-rust-bridge:testDebugUnitTest */
class MarketplaceScanTest {
    private fun store(
        marketplace: String?,
        reachedEnd: Boolean = true,
        gaveUp: Boolean = false,
        pagesSynced: Int = 1,
        pagesSkipped: Int = 0,
        itemsFailed: Int = 0,
        itemsSeen: Int = 10,
        itemsAdded: Int = 2,
        itemsUpdated: Int = 8,
    ) = MarketplaceScan.StoreResult(
        marketplace, reachedEnd, gaveUp, pagesSynced, pagesSkipped, itemsFailed, itemsSeen,
        itemsAdded, itemsUpdated,
    )

    // ---- stores: home first, each extra once

    @Test
    fun anAccountWithoutExtrasScansItsHomeStoreOnly() {
        assertEquals(listOf<String?>(null), MarketplaceScan.stores(emptyList()))
    }

    @Test
    fun extrasFollowTheHomeStoreInTheOrderSaved() {
        assertEquals(listOf(null, "uk", "de"), MarketplaceScan.stores(listOf("uk", "de")))
    }

    @Test
    fun extrasAreNormalisedAndDeduplicated() {
        assertEquals(
            listOf(null, "uk", "de"),
            MarketplaceScan.stores(listOf(" UK", "uk", "", "de", "DE ")),
        )
    }

    // ---- combine: one generation, absent-marking only when every store completed

    @Test
    fun countsAreSummedAcrossStores() {
        val scan = MarketplaceScan.combine(
            listOf(
                store(null, itemsSeen = 300, itemsAdded = 1, itemsUpdated = 299, pagesSynced = 2),
                store("uk", itemsSeen = 12, itemsAdded = 12, itemsUpdated = 0, itemsFailed = 1),
            )
        )
        assertTrue(scan.reachedEnd)
        assertEquals(312, scan.itemsSeen)
        assertEquals(13, scan.itemsAdded)
        assertEquals(299, scan.itemsUpdated)
        assertEquals(1, scan.itemsFailed)
        assertEquals(3, scan.pagesSynced)
        assertEquals(0, scan.pagesSkipped)
    }

    @Test
    fun oneStoreThatDidNotReachItsEndBlocksAbsentMarkingForTheAccount() {
        val scan = MarketplaceScan.combine(
            listOf(
                store(null),
                store("uk", reachedEnd = false, gaveUp = true, pagesSkipped = 3),
            )
        )
        assertFalse(scan.reachedEnd)
        assertEquals(3, scan.pagesSkipped)
    }

    @Test
    fun aStoreThatNeverRanCountsAsNotReachingTheEnd() {
        assertFalse(MarketplaceScan.combine(listOf(store(null)), storesPlanned = 2).reachedEnd)
    }

    @Test
    fun noResultsNeverReachTheEnd() {
        assertFalse(MarketplaceScan.combine(emptyList()).reachedEnd)
    }

    @Test
    fun aSingleCompleteHomeStoreReachesTheEndAsBefore() {
        assertTrue(MarketplaceScan.combine(listOf(store(null))).reachedEnd)
    }

    // ---- shouldRetry: only when nothing at all could be imported

    @Test
    fun retriesWhenEveryStoreGaveUpWithNothingImported() {
        val failed = store(null, reachedEnd = false, gaveUp = true, itemsAdded = 0, itemsUpdated = 0)
        assertTrue(MarketplaceScan.shouldRetry(listOf(failed)))
        assertTrue(MarketplaceScan.shouldRetry(listOf(failed, failed.copy(marketplace = "uk"))))
    }

    @Test
    fun doesNotRetryWhenOnlyAnExtraStoreGaveUp() {
        val failed = store("uk", reachedEnd = false, gaveUp = true, itemsAdded = 0, itemsUpdated = 0)
        assertFalse(MarketplaceScan.shouldRetry(listOf(store(null), failed)))
    }

    @Test
    fun retriesWhenTheHomeStoreGaveUpWithNothingImportedEvenIfAnExtraWorked() {
        // The account's own library couldn't be read: not a clean run for reconcile or
        // auto-download, whatever the extra store brought in.
        val home = store(null, reachedEnd = false, gaveUp = true, pagesSynced = 0, pagesSkipped = 3,
            itemsSeen = 0, itemsAdded = 0, itemsUpdated = 0)
        assertTrue(MarketplaceScan.shouldRetry(listOf(home, store("uk", itemsAdded = 12))))
    }

    @Test
    fun doesNotRetryWhenTheHomeStoreGaveUpAfterImportingSomething() {
        val home = store(null, reachedEnd = false, gaveUp = true, itemsAdded = 0, itemsUpdated = 250)
        assertFalse(MarketplaceScan.shouldRetry(listOf(home, store("uk"))))
    }

    @Test
    fun doesNotRetryWhenAStoreThatGaveUpStillImportedSomething() {
        val partial = store(null, reachedEnd = false, gaveUp = true, itemsAdded = 0, itemsUpdated = 5)
        assertFalse(MarketplaceScan.shouldRetry(listOf(partial)))
    }

    @Test
    fun doesNotRetryWithoutResults() {
        assertFalse(MarketplaceScan.shouldRetry(emptyList()))
    }

    // ---- absentSkipReason / storeProblems: why books weren't marked absent, by store

    @Test
    fun noSkipReasonWhenEveryStoreCompleted() {
        assertNull(MarketplaceScan.absentSkipReason(listOf(store(null), store("uk")), listOf(null, "uk"), "us"))
    }

    @Test
    fun skipReasonNamesTheHomeStoreWhenItFailedAndAnExtraWorked() {
        val home = store(null, reachedEnd = false, gaveUp = true, pagesSkipped = 3)
        val reason = MarketplaceScan.absentSkipReason(listOf(home, store("uk")), listOf(null, "uk"), "us")
        assertNotNull(reason)
        assertTrue(reason!!, reason.contains("US (home): gave up after repeated failed pages"))
        assertTrue(reason, reason.contains("US (home): 3 page(s) skipped"))
        assertFalse(reason, reason.contains("UK"))
    }

    @Test
    fun skipReasonNamesTheExtraStoreThatFailed() {
        val uk = store("uk", reachedEnd = false, gaveUp = true)
        assertEquals(
            listOf("UK: gave up after repeated failed pages"),
            MarketplaceScan.storeProblems(listOf(store(null), uk), listOf(null, "uk"), "us"),
        )
    }

    @Test
    fun aStoreThatNeverRanIsNamedAsNotScanned() {
        assertEquals(
            listOf("DE: not scanned"),
            MarketplaceScan.storeProblems(listOf(store(null)), listOf(null, "de"), "us"),
        )
    }

    @Test
    fun unreadableItemsAndPageLimitsAreProblemsToo() {
        assertEquals(
            listOf("home: stopped before its last page", "home: 2 unreadable item(s)"),
            MarketplaceScan.storeProblems(
                listOf(store(null, reachedEnd = false, itemsFailed = 2)), listOf(null), null,
            ),
        )
    }

    @Test
    fun storeLabels() {
        assertEquals("UK", MarketplaceScan.storeLabel("uk", "us"))
        assertEquals("US (home)", MarketplaceScan.storeLabel(null, "us"))
        assertEquals("home", MarketplaceScan.storeLabel(null, null))
        assertEquals("home", MarketplaceScan.storeLabel(null, " "))
    }

    // ---- report: what Settings → Diagnostics shows for a background scan

    @Test
    fun reportCarriesTheSkippedAbsentReasonAndEachStore() {
        val home = store(null, reachedEnd = false, gaveUp = true, pagesSynced = 0, pagesSkipped = 3,
            itemsSeen = 0, itemsAdded = 0, itemsUpdated = 0)
        val uk = store("uk", pagesSynced = 1, itemsSeen = 12, itemsAdded = 12, itemsUpdated = 0)
        val stores = listOf(null, "uk")
        val reason = MarketplaceScan.absentSkipReason(listOf(home, uk), stores, "us")
        val report = MarketplaceScan.report(
            appLine = "LibriSync 1.0 (android 35)",
            whenIso = "2026-12-11T10:00:00.000Z",
            accountLabel = "Me",
            results = listOf(home, uk),
            stores = stores,
            homeCode = "us",
            absentSkipped = reason,
        )
        assertTrue(report, report.startsWith("=== LibriSync sync report ==="))
        assertTrue(report, report.contains("Account: Me (background sync)"))
        assertTrue(report, report.contains("Unavailable check:  skipped (not every store finished its scan ("))
        assertTrue(report, report.contains("Pages fetched:      4 (3 skipped)"))
        assertTrue(report, report.lines().any { it.startsWith("US (home)") && it.endsWith("gave up") })
        assertTrue(report, report.lines().any { it.startsWith("UK ") && it.endsWith("complete") })
        assertTrue(report, report.contains("Errors (2):"))
        assertTrue(report, report.contains("1. US (home): gave up after repeated failed pages"))
    }
}
