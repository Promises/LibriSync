package expo.modules.rustbridge

import org.json.JSONObject

/**
 * An Audible account's library scan across its stores (upstream Libation 14.0.0 #1983).
 *
 * An account can scan extra marketplaces besides the one it registered in (its home
 * store), with the same sign-in. The stores are scanned as a unit: one sync generation
 * for the account, and books it didn't see are marked absent only when **every** store's
 * scan reached the end. A store that failed would otherwise make its books look removed.
 *
 * Pure logic, so it is unit-tested without Android or the native library.
 */
object MarketplaceScan {
    /** The account JSON key holding the extra stores (country codes, home not included). */
    const val ADDITIONAL_MARKETPLACES = "additional_marketplaces"

    /**
     * The stores to scan, home first: `null` stands for the home store (the page call
     * then sends no `marketplace`), followed by each extra once, in the order saved.
     */
    fun stores(additionalMarketplaces: List<String>): List<String?> {
        val extras = additionalMarketplaces
            .map { it.trim().lowercase() }
            .filter { it.isNotEmpty() }
            .distinct()
        return listOf<String?>(null) + extras
    }

    /** [stores] for an account JSON; an account without the key scans its home store only. */
    fun storesOf(account: JSONObject): List<String?> {
        val array = account.optJSONArray(ADDITIONAL_MARKETPLACES) ?: return stores(emptyList())
        return stores((0 until array.length()).mapNotNull { array.optString(it, null) })
    }

    /** What one store's page loop ended with. */
    data class StoreResult(
        /** The store's country code; null for the home store. */
        val marketplace: String?,
        /** Ended on the store's real last page, with no page given up on. */
        val reachedEnd: Boolean,
        /** Stopped after too many consecutive failed pages. */
        val gaveUp: Boolean,
        val pagesSynced: Int,
        val pagesSkipped: Int,
        val itemsFailed: Int,
        val itemsSeen: Int,
        val itemsAdded: Int,
        val itemsUpdated: Int,
    )

    /** The account's scan as `markAbsentAfterSync` and the summary see it. */
    data class Combined(
        val reachedEnd: Boolean,
        val pagesSynced: Int,
        val pagesSkipped: Int,
        val itemsFailed: Int,
        val itemsSeen: Int,
        val itemsAdded: Int,
        val itemsUpdated: Int,
    )

    /**
     * Combine every store's result. `reachedEnd` is true only when there were results and
     * every store reached its end; the counts are summed. [storesPlanned] guards against a
     * store that never ran (a missing result counts as not reaching the end).
     */
    fun combine(results: List<StoreResult>, storesPlanned: Int = results.size): Combined =
        Combined(
            reachedEnd = results.isNotEmpty() && results.size >= storesPlanned &&
                results.all { it.reachedEnd },
            pagesSynced = results.sumOf { it.pagesSynced },
            pagesSkipped = results.sumOf { it.pagesSkipped },
            itemsFailed = results.sumOf { it.itemsFailed },
            itemsSeen = results.sumOf { it.itemsSeen },
            itemsAdded = results.sumOf { it.itemsAdded },
            itemsUpdated = results.sumOf { it.itemsUpdated },
        )

    /**
     * Whether the run must be retried later rather than finish as a success: the **home**
     * store gave up without importing anything, so the API or the connection is gone
     * rather than one bad page. That is the give-up rule the single-store sync always had,
     * and it still applies when an extra store worked: the home store is the account's
     * library, and a run that couldn't read any of it is no basis for reconciling the
     * download folder or auto-downloading. An extra store that gave up is retried by the
     * next scheduled run instead. Without a home result, every store must have given up
     * with nothing imported.
     */
    fun shouldRetry(results: List<StoreResult>): Boolean {
        if (results.isEmpty()) return false
        val home = results.firstOrNull { it.marketplace == null }
        val decisive = if (home != null) listOf(home) else results
        return decisive.all { it.gaveUp } && decisive.sumOf { it.itemsAdded + it.itemsUpdated } == 0
    }

    /** A store as people read it: `UK`, `US (home)`, or `home` when its code isn't known. */
    fun storeLabel(marketplace: String?, homeCode: String?): String =
        marketplace?.uppercase()
            ?: homeCode?.trim()?.takeIf { it.isNotEmpty() }?.let { "${it.uppercase()} (home)" }
            ?: "home"

    /**
     * What kept each store's scan from being complete, one line per problem, naming the
     * store; empty when every planned store ([stores], home as null) finished cleanly.
     * These are the conditions under which books may not be marked absent.
     */
    fun storeProblems(results: List<StoreResult>, stores: List<String?>, homeCode: String?): List<String> =
        stores.flatMap { store ->
            val label = storeLabel(store, homeCode)
            val result = results.firstOrNull { it.marketplace == store }
                ?: return@flatMap listOf("$label: not scanned")
            buildList {
                when {
                    result.gaveUp -> add("$label: gave up after repeated failed pages")
                    !result.reachedEnd -> add("$label: stopped before its last page")
                }
                if (result.pagesSkipped > 0) add("$label: ${result.pagesSkipped} page(s) skipped")
                if (result.itemsFailed > 0) add("$label: ${result.itemsFailed} unreadable item(s)")
            }
        }

    /**
     * Why books can't be marked absent after this scan, naming the stores at fault, or
     * null when every store completed. Books only another store holds would otherwise
     * look removed.
     */
    fun absentSkipReason(results: List<StoreResult>, stores: List<String?>, homeCode: String?): String? =
        storeProblems(results, stores, homeCode).takeIf { it.isNotEmpty() }
            ?.let { "not every store finished its scan (${it.joinToString("; ")})" }

    /**
     * A background scan as the plain-text sync report Settings → Diagnostics shows (the
     * same file and layout `src/services/diagnostics.ts` writes for a sync the user ran).
     */
    fun report(
        appLine: String,
        whenIso: String,
        accountLabel: String,
        results: List<StoreResult>,
        stores: List<String?>,
        homeCode: String?,
        absentSkipped: String?,
    ): String {
        val scan = combine(results, stores.size)
        val problems = storeProblems(results, stores, homeCode)
        return buildString {
            appendLine("=== LibriSync sync report ===")
            appendLine(appLine)
            appendLine("When: $whenIso")
            appendLine("Account: $accountLabel (background sync)")
            appendLine()
            appendLine("Items fetched:      ${scan.itemsSeen}")
            appendLine("Books added:        ${scan.itemsAdded}")
            appendLine("Books updated:      ${scan.itemsUpdated}")
            appendLine("Unreadable:         ${scan.itemsFailed}")
            if (absentSkipped != null) appendLine("Unavailable check:  skipped ($absentSkipped)")
            val pages = scan.pagesSynced + scan.pagesSkipped
            appendLine("Pages fetched:      $pages${if (scan.pagesSkipped > 0) " (${scan.pagesSkipped} skipped)" else ""}")
            appendLine()
            appendLine("Store      Pages  Items  Added  Updated  Skipped  Result")
            for (store in stores) {
                val label = storeLabel(store, homeCode).padEnd(11)
                val r = results.firstOrNull { it.marketplace == store }
                if (r == null) {
                    appendLine("${label}not scanned")
                    continue
                }
                val outcome = when {
                    r.gaveUp -> "gave up"
                    !r.reachedEnd -> "incomplete"
                    else -> "complete"
                }
                appendLine(
                    label +
                        (r.pagesSynced + r.pagesSkipped).toString().padEnd(7) +
                        r.itemsSeen.toString().padEnd(7) +
                        r.itemsAdded.toString().padEnd(7) +
                        r.itemsUpdated.toString().padEnd(9) +
                        r.pagesSkipped.toString().padEnd(9) +
                        outcome
                )
            }
            if (problems.isNotEmpty()) {
                appendLine()
                appendLine("Errors (${problems.size}):")
                problems.forEachIndexed { i, p -> appendLine("${i + 1}. $p") }
            }
        }.trimEnd()
    }
}
