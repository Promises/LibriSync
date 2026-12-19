package expo.modules.rustbridge

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Run: ./gradlew :expo-rust-bridge:testDebugUnitTest */
class AutoDownloadPolicyTest {
    private val hour = 60 * 60 * 1000L
    private val day = 24 * hour

    // ---- LicenceBackoff: the tiers of Libation's DownloadRetryBackoffTests

    @Test
    fun waitDoublesWithEachConsecutiveRefusal() {
        assertEquals(24 * hour, LicenceBackoff.waitMs(RefusalKind.LICENSE_DENIED, 1))
        assertEquals(48 * hour, LicenceBackoff.waitMs(RefusalKind.LICENSE_DENIED, 2))
        assertEquals(96 * hour, LicenceBackoff.waitMs(RefusalKind.LICENSE_DENIED, 3))
        assertEquals(6 * hour, LicenceBackoff.waitMs(RefusalKind.ASSET_UNAVAILABLE, 1))
        assertEquals(12 * hour, LicenceBackoff.waitMs(RefusalKind.ASSET_UNAVAILABLE, 2))
        assertEquals(1 * hour, LicenceBackoff.waitMs(RefusalKind.SERVICE_INTERRUPTION, 1))
        assertEquals(2 * hour, LicenceBackoff.waitMs(RefusalKind.SERVICE_INTERRUPTION, 2))
    }

    @Test
    fun waitIsCappedEvenForAbsurdCounts() {
        for (failures in listOf(20, 100, Int.MAX_VALUE)) {
            assertEquals(30 * day, LicenceBackoff.waitMs(RefusalKind.LICENSE_DENIED, failures))
            assertEquals(7 * day, LicenceBackoff.waitMs(RefusalKind.ASSET_UNAVAILABLE, failures))
            assertEquals(12 * hour, LicenceBackoff.waitMs(RefusalKind.SERVICE_INTERRUPTION, failures))
        }
    }

    @Test
    fun everyKindIsRetriedEventuallyAndNeverWithinTheHour() {
        for (kind in RefusalKind.values()) {
            assertTrue(LicenceBackoff.waitMs(kind, Int.MAX_VALUE) <= 30 * day)
            assertTrue(LicenceBackoff.waitMs(kind, 1) >= hour)
        }
    }

    @Test
    fun aCountOfZeroOrLessIsTheFirstRefusal() {
        val first = LicenceBackoff.waitMs(RefusalKind.LICENSE_DENIED, 1)
        assertEquals(first, LicenceBackoff.waitMs(RefusalKind.LICENSE_DENIED, 0))
        assertEquals(first, LicenceBackoff.waitMs(RefusalKind.LICENSE_DENIED, -5))
    }

    @Test
    fun refusalsAreClassifiedLikeLibation() {
        // Rust's LicenseDenied messages (api/license.rs), as the JNI envelope carries them.
        assertEquals(
            RefusalKind.LICENSE_DENIED,
            LicenceBackoff.classify(
                "license_denied",
                "Audible denied the download license: Not entitled to this title — Audible Plus " +
                    "catalogue title without an active membership, or no longer owned. " +
                    "[Ownership: RequesterEligibility (No Ownership information returned by DAOQS)]"
            )
        )
        assertEquals(
            RefusalKind.SERVICE_INTERRUPTION,
            LicenceBackoff.classify("license_denied", "Audible denied the download license: AYCL: GenericError")
        )
        assertEquals(
            RefusalKind.SERVICE_INTERRUPTION,
            LicenceBackoff.classify("license_denied", "Audible denied the download license: no reason given")
        )
        assertEquals(
            RefusalKind.ASSET_UNAVAILABLE,
            LicenceBackoff.classify("internal", "Content license doesn't contain an offline URL")
        )
        // Upstream's `acr:null` text never comes from Rust, so it isn't a refusal here.
        assertNull(LicenceBackoff.classify("internal", "API request failed: {\"message\":\"... acr:null ...\"}"))
        // A throttle is the account's cooldown, not the title's; transport and auth errors
        // are retried on the next run.
        assertNull(LicenceBackoff.classify("license_throttled", "Audible is temporarily throttling"))
        assertNull(LicenceBackoff.classify("network", "Network error: timed out"))
        assertNull(LicenceBackoff.classify("auth_expired", "Token expired"))
        assertNull(LicenceBackoff.classify(null, "Parse error"))
    }

    @Test
    fun anUnavailableAssetIsHeldBackSixHoursToAWeek() {
        // Rust's `license_asset_unavailable` (acr:null, no offline URL, Widevine-only),
        // whatever the text says. Upstream 824ff10d: 6 h doubling to 7 d.
        assertEquals(
            RefusalKind.ASSET_UNAVAILABLE,
            LicenceBackoff.classify("license_asset_unavailable", "Audible has no audio for this title (acr: null)")
        )
        assertEquals(6 * 60 * 60 * 1000L, LicenceBackoff.waitMs(RefusalKind.ASSET_UNAVAILABLE, 1))
        assertEquals(7 * day, LicenceBackoff.waitMs(RefusalKind.ASSET_UNAVAILABLE, 20))
    }

    @Test
    fun consecutiveRefusalsCountUpAndADifferentKindRestarts() {
        val t0 = 1_000_000L
        val first = LicenceBackoff.next(null, RefusalKind.LICENSE_DENIED, t0)
        assertEquals(1, first.consecutiveFailures)
        assertEquals(t0 + day, first.retryAfterMs)

        val second = LicenceBackoff.next(first, RefusalKind.LICENSE_DENIED, t0 + day)
        assertEquals(2, second.consecutiveFailures)
        assertEquals(t0 + day + 2 * day, second.retryAfterMs)

        val other = LicenceBackoff.next(second, RefusalKind.ASSET_UNAVAILABLE, t0 + 5 * day)
        assertEquals(1, other.consecutiveFailures)
        assertEquals(t0 + 5 * day + 6 * hour, other.retryAfterMs)
    }

    @Test
    fun entriesRoundTripAndJunkIsNoRecord() {
        val entry = LicenceBackoff.Entry(RefusalKind.SERVICE_INTERRUPTION, 3, 10L, 20L)
        assertEquals(entry, LicenceBackoff.decode(entry.encode()))
        for (junk in listOf(null, "", "x", "NOPE|1|2|3", "LICENSE_DENIED|a|2|3", "LICENSE_DENIED|1|2")) {
            assertNull(junk, LicenceBackoff.decode(junk))
        }
    }

    @Test
    fun aTitleIsDeferredOnlyUntilItsRetryTime() {
        val entry = LicenceBackoff.Entry(RefusalKind.LICENSE_DENIED, 1, 0L, 100L)
        assertTrue(LicenceBackoff.isDeferred(entry, 99L))
        assertFalse(LicenceBackoff.isDeferred(entry, 100L))
        assertFalse(LicenceBackoff.isDeferred(null, 0L))
    }

    @Test
    fun aRetryTimeFromARunAheadClockIsClampedToTheCap() {
        val now = 100 * day
        // Written while the clock was a year ahead: held back no longer than the kind's cap.
        val ahead = LicenceBackoff.Entry(RefusalKind.SERVICE_INTERRUPTION, 1, now + 365 * day, now + 365 * day + hour)
        val clamped = LicenceBackoff.clamped(ahead, now)
        assertEquals(LicenceBackoff.Entry(RefusalKind.SERVICE_INTERRUPTION, 1, now, now + 12 * hour), clamped)
        // Stored clamped, it expires: clamping it again later doesn't move it.
        assertEquals(clamped, LicenceBackoff.clamped(clamped, now + 6 * hour))
        assertTrue(LicenceBackoff.isDeferred(clamped, now + 12 * hour - 1))
        assertFalse(LicenceBackoff.isDeferred(clamped, now + 12 * hour))

        val denied = LicenceBackoff.Entry(RefusalKind.LICENSE_DENIED, 1, now, now + 400 * day)
        assertEquals(now + 30 * day, LicenceBackoff.clamped(denied, now).retryAfterMs)

        // A sane record is returned as it is (no rewrite needed).
        val sane = LicenceBackoff.next(null, RefusalKind.ASSET_UNAVAILABLE, now)
        assertTrue(sane === LicenceBackoff.clamped(sane, now + hour))
    }

    // ---- DailyDownloadCap

    @Test
    fun offMeansUnlimited() {
        val allowance = DailyDownloadCap.evaluate(0, listOf(1L, 2L, 3L), 10L)
        assertFalse(allowance.limited)
        assertTrue(allowance.allowsAnother)
        assertNull(allowance.remaining)
        assertNull(allowance.nextCapacityAtMs)
    }

    @Test
    fun onlyTheLast24HoursCount() {
        val now = 10 * day
        val requests = listOf(now - day - 1, now - day, now - day + 1, now - hour)
        // Exactly 24 h old has aged out, as upstream's `CompletedAt > now - Window`.
        assertEquals(listOf(now - day + 1, now - hour), DailyDownloadCap.inWindow(requests, now))
        val allowance = DailyDownloadCap.evaluate(3, requests, now)
        assertEquals(2, allowance.used)
        assertEquals(1, allowance.remaining)
        assertTrue(allowance.allowsAnother)
        assertNull(allowance.nextCapacityAtMs)
    }

    @Test
    fun atTheLimitCapacityReturnsWhenTheOldestCountedRequestAgesOut() {
        val now = 10 * day
        val requests = listOf(now - 3 * hour, now - 5 * hour, now - hour)
        val allowance = DailyDownloadCap.evaluate(3, requests, now)
        assertFalse(allowance.allowsAnother)
        assertEquals(0, allowance.remaining)
        assertEquals(now - 5 * hour + day, allowance.nextCapacityAtMs)

        // Over the limit (lowered since): enough must age out for one more to fit.
        val lowered = DailyDownloadCap.evaluate(1, requests, now)
        assertEquals(now - hour + day, lowered.nextCapacityAtMs)
    }

    @Test
    fun aStampSlightlyAheadCountsButOneAWindowAheadIsDropped() {
        val now = 10 * day
        val requests = listOf(now - hour, now + hour, now + day, now + day + 1, now + 30 * day)
        assertEquals(listOf(now - hour, now + hour, now + day), DailyDownloadCap.inWindow(requests, now))
        val allowance = DailyDownloadCap.evaluate(3, requests, now)
        assertEquals(3, allowance.used)
        assertFalse(allowance.allowsAnother)
        // Recording drops the bogus ones too, so they can't pile up.
        assertEquals(listOf(now - hour, now + hour, now + day, now), DailyDownloadCap.record(requests, now))
    }

    @Test
    fun recordingKeepsOnlyTheWindowAndAddsTheNewRequest() {
        val now = 10 * day
        assertEquals(listOf(now - hour, now), DailyDownloadCap.record(listOf(now - 2 * day, now - hour), now))
        assertEquals(listOf(now), DailyDownloadCap.record(emptyList(), now))
    }

    @Test
    fun aRunsBudgetLeavesRoomForBooksAlreadyHeld() {
        val now = 10 * day
        val unlimited = DailyDownloadCap.evaluate(0, emptyList(), now)
        assertEquals(10, DailyDownloadCap.runBudget(unlimited, 10, held = 50))

        val fiveLeft = DailyDownloadCap.evaluate(8, listOf(now - hour, now - 2 * hour, now - 3 * hour), now)
        assertEquals(5, fiveLeft.remaining)
        assertEquals(5, DailyDownloadCap.runBudget(fiveLeft, 10, held = 0))
        assertEquals(2, DailyDownloadCap.runBudget(fiveLeft, 10, held = 3))
        assertEquals(0, DailyDownloadCap.runBudget(fiveLeft, 10, held = 9))
        assertEquals(4, DailyDownloadCap.runBudget(fiveLeft, 4, held = 0))
    }

    @Test
    fun theLimitMessageSaysWhenCapacityReturns() {
        val now = 10 * day
        val full = DailyDownloadCap.evaluate(2, listOf(now - 20 * hour, now - hour), now)
        val message = DailyDownloadCap.limitMessage(full, 2, now)
        assertTrue(message, message.startsWith("Daily download limit reached: 2 books per 24 hours, 2 requested"))
        assertTrue(message, message.endsWith("resumes in about 4 hours."))
        val soon = DailyDownloadCap.evaluate(1, listOf(now - day + 90_000), now)
        assertTrue(DailyDownloadCap.limitMessage(soon, 1, now).endsWith("resumes in about 2 minutes."))
    }

    // ---- AppSettingValues: whatever type a writer stored

    @Test
    fun theDailyLimitSettingReadsAnyStoredType() {
        assertEquals(0, AppSettingValues.dailyDownloadLimit(null))
        assertEquals(0, AppSettingValues.dailyDownloadLimit(""))
        assertEquals(0, AppSettingValues.dailyDownloadLimit("off"))
        assertEquals(0, AppSettingValues.dailyDownloadLimit("-3"))
        assertEquals(0, AppSettingValues.dailyDownloadLimit("0"))
        assertEquals(25, AppSettingValues.dailyDownloadLimit(" 25 "))
        assertEquals(25, AppSettingValues.dailyDownloadLimit(25))
        assertEquals(25, AppSettingValues.dailyDownloadLimit(25L))
        assertEquals(25, AppSettingValues.dailyDownloadLimit(25.9f))
        assertEquals(0, AppSettingValues.dailyDownloadLimit(-4))
        assertEquals(Int.MAX_VALUE, AppSettingValues.dailyDownloadLimit(Long.MAX_VALUE))
        assertEquals(Int.MAX_VALUE, AppSettingValues.dailyDownloadLimit("99999999999"))
        assertEquals(0, AppSettingValues.dailyDownloadLimit(true))
        assertEquals(0, AppSettingValues.dailyDownloadLimit(setOf("5")))
    }

    @Test
    fun theImportPlusTitlesSettingReadsAnyStoredType() {
        assertTrue(AppSettingValues.importPlusTitles(null))
        assertTrue(AppSettingValues.importPlusTitles("true"))
        assertTrue(AppSettingValues.importPlusTitles(""))
        assertFalse(AppSettingValues.importPlusTitles("false"))
        assertFalse(AppSettingValues.importPlusTitles(" FALSE "))
        assertTrue(AppSettingValues.importPlusTitles(true))
        assertFalse(AppSettingValues.importPlusTitles(false))
        assertFalse(AppSettingValues.importPlusTitles(0))
        assertTrue(AppSettingValues.importPlusTitles(1))
        assertTrue(AppSettingValues.importPlusTitles(1.5f))
    }

    // ---- DownloadsInFlight

    private fun row(asin: String, status: String, output: String? = "") = DownloadsInFlight.TaskRow(asin, status, output)

    @Test
    fun everyUnfinishedStatusIsInFlight() {
        val tasks = DownloadsInFlight.ACTIVE_STATUSES.mapIndexed { i, status -> row("B$i", status) }
        assertEquals(tasks.map { it.asin }.toSet(), DownloadsInFlight.asins(tasks, emptySet()))
        val ended = listOf(row("F", "failed"), row("C", "completed", "/books/C.m4b"), row("X", "cancelled"))
        assertEquals(emptySet<String>(), DownloadsInFlight.asins(ended, emptySet()))
    }

    @Test
    fun aFinishedPartIsInFlightOnlyWhileTheServiceHasTheBook() {
        val parts = listOf(row("CHIRP", "completed", ""), row("JOIN", "completed", null))
        assertEquals(setOf("CHIRP"), DownloadsInFlight.asins(parts, setOf("CHIRP")))
        // Interrupted (the service no longer has it): free to download again.
        assertEquals(emptySet<String>(), DownloadsInFlight.asins(parts, emptySet()))
    }

    @Test
    fun booksTheServiceHoldsCountWithoutAnyTask() {
        // Held in sequential mode: no task until a slot frees up.
        assertEquals(setOf("HELD", "Q"), DownloadsInFlight.asins(listOf(row("Q", "queued"), row("", "queued")), setOf("HELD")))
    }

    // ---- DuplicateRequest: the automatic flag's decisions

    @Test
    fun onlyTheUsersRequestClearsBackoffAndOnlyAnAutomaticOneIsCapped() {
        assertTrue(DuplicateRequest.clearsRefusalBackoff(automatic = false))
        assertFalse(DuplicateRequest.clearsRefusalBackoff(automatic = true))
        assertTrue(DuplicateRequest.countsAgainstDailyCap(automatic = true))
        assertFalse(DuplicateRequest.countsAgainstDailyCap(automatic = false))
    }

    @Test
    fun beforeTheLicenceOnlyAWatchedTaskSettlesTheRequest() {
        assertEquals(DuplicateRequest.Action.PROCEED, DuplicateRequest.beforeLicence(null, false, false))
        assertEquals(DuplicateRequest.Action.PROCEED, DuplicateRequest.beforeLicence("paused", false, false))
        assertEquals(DuplicateRequest.Action.PROCEED, DuplicateRequest.beforeLicence("downloading", false, true))
        assertEquals(DuplicateRequest.Action.ALREADY_ACTIVE, DuplicateRequest.beforeLicence("downloading", true, false))
        assertEquals(DuplicateRequest.Action.ALREADY_ACTIVE, DuplicateRequest.beforeLicence("queued", true, true))
        assertEquals(DuplicateRequest.Action.RESUME, DuplicateRequest.beforeLicence("paused", true, false))
        // Auto-download never undoes a pause.
        assertEquals(DuplicateRequest.Action.ALREADY_ACTIVE, DuplicateRequest.beforeLicence("paused", true, true))
    }

    @Test
    fun withAFreshSourceAStalePausedTaskIsReplacedOnlyForTheUser() {
        assertEquals(DuplicateRequest.Action.REPLACE, DuplicateRequest.withFreshSource("paused", false, false))
        assertEquals(DuplicateRequest.Action.ADOPT, DuplicateRequest.withFreshSource("paused", false, true))
        assertEquals(DuplicateRequest.Action.ADOPT, DuplicateRequest.withFreshSource("downloading", false, false))
        assertEquals(DuplicateRequest.Action.ADOPT, DuplicateRequest.withFreshSource("queued", false, true))
        assertEquals(DuplicateRequest.Action.RESUME, DuplicateRequest.withFreshSource("paused", true, false))
        assertEquals(DuplicateRequest.Action.ALREADY_ACTIVE, DuplicateRequest.withFreshSource("paused", true, true))
        assertEquals(DuplicateRequest.Action.ALREADY_ACTIVE, DuplicateRequest.withFreshSource("downloading", true, false))
    }

    @Test
    fun requestListsRoundTrip() {
        val requests = listOf(1L, 22L, 333L)
        assertEquals(requests, DailyDownloadCap.decode(DailyDownloadCap.encode(requests)))
        assertEquals(emptyList<Long>(), DailyDownloadCap.decode(null))
        assertEquals(listOf(5L), DailyDownloadCap.decode("x,5,"))
    }
}
