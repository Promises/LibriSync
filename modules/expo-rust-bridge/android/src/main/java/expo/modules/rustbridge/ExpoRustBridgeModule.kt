package expo.modules.rustbridge

import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition
import expo.modules.kotlin.Promise
import expo.modules.kotlin.functions.Coroutine
import org.json.JSONObject
import org.json.JSONArray
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.RectF
import android.graphics.Typeface
import android.net.Uri
import android.provider.DocumentsContract
import android.webkit.CookieManager
import androidx.documentfile.provider.DocumentFile
import android.app.Activity
import android.content.Intent
import expo.modules.kotlin.functions.Queues
import expo.modules.rustbridge.reconcile.DownloadFolder
import expo.modules.rustbridge.reconcile.DownloadReconciler
import expo.modules.rustbridge.reconcile.TagUpdater
import expo.modules.rustbridge.reconcile.UserClearedBooks
import expo.modules.rustbridge.workers.WorkerScheduler
import com.journeyapps.barcodescanner.ScanIntentResult
import com.journeyapps.barcodescanner.ScanOptions
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.io.File
import java.io.FileOutputStream
import java.net.URL
import kotlin.math.ceil
import kotlin.math.max
import kotlin.math.min

class ExpoRustBridgeModule : Module() {
  /** The JS call waiting on [SCAN_QR_REQUEST]'s result (`scanQrCode`). */
  private var pendingQrScan: Promise? = null

  /** The JS call waiting on [PICK_DIRECTORY_REQUEST]'s result (`pickDirectoryNative`). */
  private var pendingDirectoryPick: Promise? = null

  override fun definition() = ModuleDefinition {
    Name("ExpoRustBridge")

    // ============================================================================
    // AUTHENTICATION FUNCTIONS
    // ============================================================================

    /**
     * Generate an OAuth authorization URL for Audible login.
     *
     * @param localeCode The Audible locale (e.g., "us", "uk", "de")
     * @param deviceSerial The serial of a sign-in already started, or empty to start one.
     *   Rust then picks what to register as, from the user's Audible audio quality.
     * @return Map with success flag and either data (url, pkce, state) or error message
     */
    Function("generateOAuthUrl") { localeCode: String, deviceSerial: String ->
      val params = JSONObject().apply {
        put("locale_code", localeCode)
        put("device_serial", deviceSerial)
        put("audible_quality", audibleQualitySetting())
      }
      parseJsonResponse(nativeGenerateOAuthUrl(params.toString()))
    }

    /** What an account with this stored identity is registered as, and whether to sign in again. */
    Function("getAudibleRegistrationStatus") { identityJson: String ->
      try {
        val params = JSONObject().apply {
          put("identity", JSONObject(identityJson))
          put("audible_quality", audibleQualitySetting())
        }
        parseJsonResponse(nativeAudibleRegistrationStatus(params.toString()))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Install the sign-in cookies, if the sign-in uses any (Android registrations do, iPhone
     * ones don't), after the WebView has cleared the last account.
     * Keep the values in native code. The JS caller only needs to know when to navigate.
     */
    AsyncFunction("prepareSignIn") { localeCode: String, deviceSerial: String ->
      try {
        val params = JSONObject().apply {
          put("locale_code", localeCode)
          put("device_serial", deviceSerial)
          put("device_profile", deviceProfile())
        }
        val response = JSONObject(nativeSignInCookies(params.toString()))
        if (response.getBoolean("success")) {
          response.optJSONObject("data")?.let { installSignInCookies(it) }
          mapOf("success" to true, "data" to true)
        } else {
          mapOf("success" to false, "error" to response.getString("error"))
        }
      } catch (_: Exception) {
        // A WebView or JSON exception could contain the cookie value.
        mapOf("success" to false, "error" to "Could not prepare the Audible sign-in page.")
      }
    }

    /**
     * Parse the OAuth callback URL to extract authorization code.
     *
     * @param callbackUrl The callback URL received from Audible OAuth
     * @return Map with success flag and either data (auth_code, state) or error message
     */
    Function("parseOAuthCallback") { callbackUrl: String ->
      val params = JSONObject().apply {
        put("callback_url", callbackUrl)
      }
      parseJsonResponse(nativeParseOAuthCallback(params.toString()))
    }

    /**
     * Exchange authorization code for access and refresh tokens.
     *
     * @param localeCode The Audible locale
     * @param authCode The authorization code from callback
     * @param deviceSerial The device serial number
     * @param pkceVerifier The PKCE code verifier from initial OAuth request
     * @return Promise resolving to Map with tokens or rejecting with error
     */
    AsyncFunction("exchangeAuthCode") { localeCode: String, authCode: String, deviceSerial: String, pkceVerifier: String ->
      try {
        val params = JSONObject().apply {
          put("locale_code", localeCode)
          put("authorization_code", authCode)
          put("device_serial", deviceSerial)
          put("pkce_verifier", pkceVerifier)
          put("device_profile", deviceProfile())
        }
        val result = nativeExchangeAuthCode(params.toString())
        parseJsonResponse(result)
      } catch (e: Exception) {
        mapOf(
          "success" to false,
          "error" to "Exchange auth code error: ${e.message}"
        )
      }
    }

    /**
     * Refresh an expired access token using the refresh token.
     *
     * @param localeCode The Audible locale
     * @param refreshToken The refresh token
     * @param deviceSerial The device serial number
     * @return Promise resolving to Map with new tokens or rejecting with error
     */
    AsyncFunction("refreshAccessToken") { localeCode: String, refreshToken: String, deviceSerial: String ->
      try {
        val params = JSONObject().apply {
          put("locale_code", localeCode)
          put("refresh_token", refreshToken)
          put("device_serial", deviceSerial)
        }
        val result = nativeRefreshAccessToken(params.toString())
        parseJsonResponse(result)
      } catch (e: Exception) {
        mapOf(
          "success" to false,
          "error" to "Refresh token error: ${e.message}"
        )
      }
    }

    /**
     * Get activation bytes for DRM removal using access token.
     *
     * @param localeCode The Audible locale
     * @param accessToken The access token
     * @return Promise resolving to Map with activation bytes or rejecting with error
     */
    // Takes the whole account, not a token: activation bytes come from a signed request
    // (device key from registration), which the access token cannot authenticate.
    AsyncFunction("getActivationBytes") { localeCode: String, accountJson: String ->
      try {
        val params = JSONObject().apply {
          put("locale_code", localeCode)
          put("account_json", accountJson)
        }
        val result = nativeGetActivationBytes(params.toString())
        parseJsonResponse(result)
      } catch (e: Exception) {
        mapOf(
          "success" to false,
          "error" to "Get activation bytes error: ${e.message}"
        )
      }
    }

    // ============================================================================
    // DATABASE FUNCTIONS
    // ============================================================================

    /**
     * Initialize the SQLite database with schema.
     *
     * @param dbPath The path to the SQLite database file
     * @return Map with success flag and error message if failed
     */
    Function("initDatabase") { dbPath: String ->
      val params = JSONObject().apply {
        put("db_path", dbPath)
      }
      parseJsonResponse(nativeInitDatabase(params.toString()))
    }

    /**
     * Sync library from Audible API to local database.
     *
     * @param dbPath The path to the SQLite database file
     * @param accountJson JSON string containing account info (access_token, locale, etc.)
     * @return Promise resolving to Map with sync results or rejecting with error
     */
    AsyncFunction("syncLibrary") { dbPath: String, accountJson: String ->
      try {
        val params = JSONObject().apply {
          put("db_path", dbPath)
          put("account_json", accountJson)
        }
        val result = nativeSyncLibrary(params.toString())
        parseJsonResponse(result)
      } catch (e: Exception) {
        mapOf(
          "success" to false,
          "error" to "Sync library error: ${e.message}"
        )
      }
    }

    /**
     * Sync a single page of library from Audible API.
     *
     * This allows for progressive UI updates by fetching one page at a time.
     *
     * @param dbPath The path to the SQLite database file
     * @param accountJson JSON string containing account info (access_token, locale, etc.)
     * @param page The page number to fetch (1-indexed)
     * @param marketplace The store to scan, as a country code (`"uk"`): one of the account's
     *   extra marketplaces. Null scans the account's home store.
     * @return Promise resolving to Map with sync results including has_more flag
     */
    AsyncFunction("syncLibraryPage") { dbPath: String, accountJson: String, page: Int, importPlusTitles: Boolean?, marketplace: String? ->
      try {
        // Audible-only. nativeSyncLibraryPage is the Audible sync with options (the generic
        // provider dispatcher has none); same token check, same result shape.
        val importPlus = importPlusTitles ?: appContext.reactContext
          ?.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
          ?.let { importPlusTitlesSetting(it) } ?: true
        val params = JSONObject().apply {
          put("db_path", dbPath)
          put("account_json", accountJson)
          put("page", page)
          put("import_plus_titles", importPlus)
          if (!marketplace.isNullOrBlank()) put("marketplace", marketplace)
        }
        val result = nativeSyncLibraryPage(params.toString())
        val parsed = parseJsonResponse(result)
        // On the final page of a full sync, tell the background manager the library sync
        // finished so auto-download (if enabled) checks for newly added books. Nothing
        // emitted this before, so auto-download never triggered after a sync.
        val data = parsed["data"] as? Map<*, *>
        val hasMore = (data?.get("has_more") as? Boolean) ?: (parsed["has_more"] as? Boolean) ?: true
        if (parsed["success"] == true && !hasMore) {
          // Best-effort: the sync itself already succeeded and is persisted; a failure to
          // notify auto-download must not turn the final page into a sync error.
          runCatching {
            appContext.reactContext?.let { ctx ->
              expo.modules.rustbridge.tasks.BackgroundTaskManager.getInstance(ctx).notifyLibrarySyncComplete()
            }
          }.onFailure { android.util.Log.w("ExpoRustBridge", "Failed to notify auto-download after sync", it) }
        }
        parsed
      } catch (e: Exception) {
        mapOf(
          "success" to false,
          "error" to "Sync library page error: ${e.message}"
        )
      }
    }

    // Multi-provider generic bridge. `providerSyncLibraryPage` is used internally by
    // `syncLibraryPage` (Audible); `providerLogin` / `providerGetDownloadPlan` back the
    // Libro.fm (and future) providers.
    AsyncFunction("providerLogin") { provider: String, fieldsJson: String ->
      try {
        val params = JSONObject().apply {
          put("provider", provider)
          put("fields", JSONObject(fieldsJson))
        }
        parseJsonResponse(nativeProviderLogin(params.toString()))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to "Provider login error: ${e.message}")
      }
    }

    // Check for newer store User-Agents etc. (client-profiles.json); at most daily.
    AsyncFunction("refreshClientProfiles") { dbPath: String ->
      try {
        val params = JSONObject().apply { put("db_path", dbPath) }
        parseJsonResponse(nativeRefreshClientProfiles(params.toString()))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to "Client profiles error: ${e.message}")
      }
    }

    AsyncFunction("providerSyncLibraryPage") { provider: String, dbPath: String, accountJson: String, page: Int ->
      try {
        val params = JSONObject().apply {
          put("provider", provider)
          put("db_path", dbPath)
          put("account_json", accountJson)
          put("page", page)
        }
        parseJsonResponse(nativeProviderSyncLibraryPage(params.toString()))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to "Provider sync error: ${e.message}")
      }
    }

    // ---- Paged-sync bookkeeping, token refresh and Audible library removal ----
    // parseJsonResponse keeps `error_code`, so TS can tell a refused credential
    // (`auth_expired`) from a transient failure.

    // Start a paged library sync; returns {generation} for markAbsentAfterSync.
    AsyncFunction("beginPagedSync") { dbPath: String, accountId: String ->
      try {
        val params = JSONObject().apply {
          put("db_path", dbPath)
          put("account_id", accountId)
        }
        parseJsonResponse(nativeBeginPagedSync(params.toString()))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to "Begin paged sync error: ${e.message}")
      }
    }

    // `paramsJson`: {db_path, account_id, generation, reached_end, pages_skipped,
    // items_failed, items_seen}. Returns {marked, skipped}.
    AsyncFunction("markAbsentAfterSync") { paramsJson: String ->
      try {
        parseJsonResponse(nativeMarkAbsentAfterSync(paramsJson))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to "Mark absent error: ${e.message}")
      }
    }

    // Refresh the stored account's token if it has less than `minSecondsLeft` left
    // (single-flight, persisted by patching the tokens). Returns {account}; fails with
    // error_code `auth_expired` when the refresh token is refused.
    AsyncFunction("ensureValidToken") { dbPath: String, accountId: String, minSecondsLeft: Int ->
      try {
        val params = JSONObject().apply {
          put("db_path", dbPath)
          put("account_id", accountId)
          put("min_seconds_left", minSecondsLeft)
        }
        parseJsonResponse(nativeEnsureValidToken(params.toString()))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to "Token refresh error: ${e.message}")
      }
    }

    // Remove an Audible Plus title from the account's Audible library, then mark it
    // absent locally. Returns {removed}.
    AsyncFunction("removeFromAudibleLibrary") { dbPath: String, accountId: String, asin: String ->
      try {
        val params = JSONObject().apply {
          put("db_path", dbPath)
          put("account_id", accountId)
          put("asin", asin)
        }
        parseJsonResponse(nativeRemoveFromAudibleLibrary(params.toString()))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to "Remove from library error: ${e.message}")
      }
    }

    // ---- Extra Audible marketplaces (upstream 14.0.0 #1983) ----

    // Ask the other stores of the account's kind whether they hold titles for this login.
    // Returns {marketplaces: [{country_code, name, outcome, title_count, claimed_by, error}]}.
    // Each ask is a library request, so it is refused during the account's licence cooldown
    // (error_code `license_throttled`): Rust can't see that cooldown, it lives in prefs here.
    AsyncFunction("probeMarketplaces") { dbPath: String, accountId: String ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val cooldown = DownloadOrchestrator.licenseCooldownRemainingMs(context, accountId)
        if (cooldown > 0) {
          val minutes = DownloadOrchestrator.cooldownMinutes(cooldown)
          mapOf<String, Any?>(
            "success" to false,
            "error_code" to "license_throttled",
            "error" to "Audible is limiting requests for this account, so other marketplaces " +
              "can't be checked now. Try again in about $minutes minute${if (minutes == 1L) "" else "s"}.",
          )
        } else {
          val params = JSONObject().apply {
            put("db_path", dbPath)
            put("account_id", accountId)
          }
          parseJsonResponse(nativeProbeMarketplaces(params.toString()))
        }
      } catch (e: Exception) {
        mapOf("success" to false, "error" to "Marketplace check error: ${e.message}")
      }
    }

    // Replace the account's extra stores. `codesJson`: a JSON array of country codes.
    // Returns {additional_marketplaces} (canonical, home dropped); a store another account
    // of the same login scans fails with error_code `marketplace_claimed`.
    AsyncFunction("setAccountMarketplaces") { dbPath: String, accountId: String, codesJson: String ->
      try {
        val params = JSONObject().apply {
          put("db_path", dbPath)
          put("account_id", accountId)
          put("marketplaces", JSONArray(codesJson))
        }
        parseJsonResponse(nativeSetAccountMarketplaces(params.toString()))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to "Save marketplaces error: ${e.message}")
      }
    }
    // ---- end extra marketplaces ----
    // ---- end paged-sync / token / library-removal block ----

    // `optionsJson` carries provider-specific download settings, e.g. Libro.fm's
    // {"format":"parts"|"m4b"}. Pass "{}" when the provider has none.
    AsyncFunction("providerGetDownloadPlan") { provider: String, dbPath: String, accountJson: String, itemRef: String, optionsJson: String? ->
      try {
        val params = JSONObject().apply {
          put("provider", provider)
          put("db_path", dbPath)
          put("account_json", accountJson)
          put("item_ref", itemRef)
          put("options", JSONObject(optionsJson ?: "{}"))
        }
        parseJsonResponse(nativeProviderGetDownloadPlan(params.toString()))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to "Provider download-plan error: ${e.message}")
      }
    }

    /**
     * Sync one page of episodes for a podcast or periodical parent.
     */
    AsyncFunction("syncPodcastEpisodes") {
      dbPath: String,
      accountJson: String,
      parentAsin: String,
      offset: Int,
      limit: Int
    ->
      try {
        val params = JSONObject().apply {
          put("db_path", dbPath)
          put("account_json", accountJson)
          put("parent_asin", parentAsin)
          put("offset", offset)
          put("limit", limit)
        }
        val result = nativeSyncPodcastEpisodes(params.toString())
        parseJsonResponse(result)
      } catch (e: Exception) {
        mapOf(
          "success" to false,
          "error" to "Sync podcast episodes error: ${e.message}"
        )
      }
    }

    /**
     * Persist the user-selected download directory for background sync workers.
     */
    Function("setDownloadDirectory") { directory: String ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        DownloadDirectorySettings.save(context, directory)
        mapOf("success" to true, "data" to mapOf("saved" to true))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Read the native copy of the user-selected download directory.
     */
    Function("getDownloadDirectory") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        mapOf(
          "success" to true,
          "data" to mapOf("directory" to DownloadDirectorySettings.get(context))
        )
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Download folder reconcile (see [DownloadReconciler]): verify recorded downloads
     * against the folder and link files found there. Never deletes or moves files.
     *
     * @param directory the download folder; null = the saved one.
     * @param candidatesJson connected mode: the server's books
     *   `[{id, title, subtitle, authors, series, seriesSequence, provider, …}]`, recorded
     *   in the phone DB when linked; null = match the phone's own library (standalone).
     * @param optionsJson `{ clearMissing?, confirmMassMissing?, relinkUserCleared?,
     *   verifyOnly? }` (all false by default). `clearMissing` and `relinkUserCleared` are
     *   for the user's own scan only: automatic runs report missing books and leave books
     *   the user marked not downloaded alone.
     */
    AsyncFunction("reconcileDownloads") Coroutine { dbPath: String, directory: String?, candidatesJson: String?, optionsJson: String? ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val options = JSONObject(optionsJson ?: "{}")
        val result = withContext(Dispatchers.IO) {
          DownloadReconciler.reconcile(
            context,
            dbPath,
            directory,
            candidatesJson?.let(DownloadReconciler::parseCandidates),
            DownloadReconciler.Options(
              clearMissing = options.optBoolean("clearMissing", false),
              confirmMassMissing = options.optBoolean("confirmMassMissing", false),
              relinkUserCleared = options.optBoolean("relinkUserCleared", false),
              verifyOnly = options.optBoolean("verifyOnly", false),
            ),
          )
        }
        mapOf("success" to true, "data" to result.toMap())
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Before downloading a book: if its files are already where a download would put
     * them, link them instead. `expectedFilesJson` is the server's `[{name, size}]`
     * (connected mode) or null. Resolves `{ path }` — null when nothing was linked.
     */
    AsyncFunction("linkIfAlreadyPresent") Coroutine { dbPath: String, directory: String?, bookId: String, title: String, expectedFilesJson: String? ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val expected = expectedFilesJson?.let { json ->
          val array = JSONArray(json)
          (0 until array.length()).mapNotNull { i ->
            array.optJSONObject(i)?.let { it.optString("name") to it.optLong("size", -1L) }
          }.filter { it.first.isNotBlank() }.ifEmpty { null }
        }
        val path = withContext(Dispatchers.IO) {
          DownloadReconciler.linkIfAlreadyPresent(context, dbPath, directory, bookId, title, expected)
        }
        mapOf("success" to true, "data" to mapOf("path" to path))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /** Record a LibriSync Server book (`BookView` JSON) in the phone DB under `accountId`. */
    AsyncFunction("recordServerBook") Coroutine { dbPath: String, accountId: String, bookJson: String ->
      try {
        val params = JSONObject().apply {
          put("db_path", dbPath)
          put("account_id", accountId)
          put("book", JSONObject(bookJson))
        }
        parseJsonResponse(withContext(Dispatchers.IO) { nativeRecordServerBook(params.toString()) })
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /** Schedule the daily download folder reconcile (idempotent). */
    Function("scheduleDownloadReconcile") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        WorkerScheduler.scheduleDownloadReconcile(context)
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * The last download folder scan's details (lists of what was linked, missing, unclear,
     * …) as the JSON string the reconcile saved, or null if none was saved yet.
     * `summaryOnly`: the same without the lists (when, mode, folder, counts).
     */
    AsyncFunction("getLastDownloadScan") { summaryOnly: Boolean ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        mapOf("success" to true, "data" to mapOf("json" to DownloadReconciler.lastScanJson(context, summaryOnly)))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Update the identity tags of downloaded M4B/M4A books in place ([TagUpdater]).
     * Resolves the run's summary: `{ ranAt, durationMs, books, updated, current, skipped,
     * unavailable, failed, errors }`.
     */
    AsyncFunction("updateDownloadTags") Coroutine { dbPath: String ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val summary = withContext(Dispatchers.IO) { TagUpdater.run(context, dbPath) }
        mapOf("success" to true, "data" to mapOf("json" to summary.toJson().toString()))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /** The last tag update's summary JSON, or null if none ran. */
    Function("getLastTagUpdate") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        mapOf("success" to true, "data" to mapOf("json" to TagUpdater.lastRunJson(context)))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /** When a download folder reconcile last ran (epoch ms, 0 = never). */
    Function("getDownloadReconcileLastRun") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        mapOf("success" to true, "data" to mapOf("last_run_at" to DownloadReconciler.lastRunAt(context).toDouble()))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Folder picker without a pre-registered ActivityResultLauncher.
     *
     * `Directory.pickDirectoryAsync` (expo-file-system) throws "Attempting to launch an
     * unregistered ActivityResultLauncher" once the activity has been recreated while the
     * JS runtime survived: its launcher was registered with the old activity. This starts
     * `ACTION_OPEN_DOCUMENT_TREE` on whatever activity is current and takes the result
     * through [OnActivityResult]. Resolves with the tree URI (a persistable read/write
     * permission is taken on it), or null when the user cancels.
     */
    AsyncFunction("pickDirectoryNative") { promise: Promise ->
      val activity = appContext.currentActivity
      if (activity == null) {
        promise.reject("ERR_NO_ACTIVITY", "There is no screen to show the folder picker on.", null)
        return@AsyncFunction
      }
      if (pendingDirectoryPick != null) {
        promise.reject("ERR_PICKER_OPEN", "A folder picker is already open.", null)
        return@AsyncFunction
      }
      val intent = Intent(Intent.ACTION_OPEN_DOCUMENT_TREE).apply {
        addFlags(
          Intent.FLAG_GRANT_READ_URI_PERMISSION or
            Intent.FLAG_GRANT_WRITE_URI_PERMISSION or
            Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION or
            Intent.FLAG_GRANT_PREFIX_URI_PERMISSION
        )
      }
      pendingDirectoryPick = promise
      try {
        activity.startActivityForResult(intent, PICK_DIRECTORY_REQUEST)
      } catch (e: Exception) {
        pendingDirectoryPick = null
        promise.reject("ERR_PICKER", e.message ?: "Could not open the folder picker.", e)
      }
    }.runOnQueue(Queues.MAIN)

    /**
     * Full-screen QR scanner (ZXing, no Google libraries). Resolves with the code's text,
     * or null when the user backs out. The caller asks for the camera permission first.
     */
    AsyncFunction("scanQrCode") { prompt: String, promise: Promise ->
      val activity = appContext.currentActivity
      if (activity == null) {
        promise.reject("ERR_NO_ACTIVITY", "There is no screen to show the scanner on.", null)
        return@AsyncFunction
      }
      if (pendingQrScan != null) {
        promise.reject("ERR_SCANNER_OPEN", "The scanner is already open.", null)
        return@AsyncFunction
      }
      val options = ScanOptions()
        .setCaptureActivity(QrScannerActivity::class.java)
        .setDesiredBarcodeFormats(ScanOptions.QR_CODE)
        .setPrompt(prompt)
        .setBeepEnabled(false)
        .setOrientationLocked(false) // the manifest pins the screen to portrait
      pendingQrScan = promise
      try {
        activity.startActivityForResult(options.createScanIntent(activity), SCAN_QR_REQUEST)
      } catch (e: Exception) {
        pendingQrScan = null
        promise.reject("ERR_SCANNER", e.message ?: "Could not open the scanner.", e)
      }
    }.runOnQueue(Queues.MAIN)

    OnActivityResult { _, payload ->
      if (payload.requestCode == SCAN_QR_REQUEST) {
        val promise = pendingQrScan ?: return@OnActivityResult
        pendingQrScan = null
        // Null when the user backed out; typed so the nullable `resolve` is chosen.
        val text: String? = ScanIntentResult.parseActivityResult(payload.resultCode, payload.data).contents
        promise.resolve(text)
        return@OnActivityResult
      }
      if (payload.requestCode != PICK_DIRECTORY_REQUEST) return@OnActivityResult
      val promise = pendingDirectoryPick ?: return@OnActivityResult
      pendingDirectoryPick = null

      val uri = payload.data?.data
      if (payload.resultCode != Activity.RESULT_OK || uri == null) {
        promise.resolve(null)
        return@OnActivityResult
      }
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        DownloadFolder.persistPermission(context, uri, payload.data?.flags ?: 0)
        promise.resolve(uri.toString())
      } catch (e: Exception) {
        promise.reject("ERR_PICKER_PERMISSION", e.message ?: "Could not keep access to the folder.", e)
      }
    }

    /**
     * Get paginated list of books from database.
     *
     * @param dbPath The path to the SQLite database file
     * @param offset The pagination offset
     * @param limit The number of books to retrieve
     * @return Map with success flag and list of books or error message
     */
    Function("getBooks") { dbPath: String, offset: Int, limit: Int ->
      val params = JSONObject().apply {
        put("db_path", dbPath)
        put("offset", offset)
        put("limit", limit)
      }
      parseJsonResponse(nativeGetBooks(params.toString()))
    }

    /**
     * Search books in database by title, author, or narrator.
     *
     * @param dbPath The path to the SQLite database file
     * @param query The search query string
     * @return Map with success flag and list of matching books or error message
     */
    Function("searchBooks") { dbPath: String, query: String ->
      val params = JSONObject().apply {
        put("db_path", dbPath)
        put("query", query)
      }
      parseJsonResponse(nativeSearchBooks(params.toString()))
    }

    /**
     * Get books with advanced filtering, sorting, and search.
     *
     * @param dbPath The path to the SQLite database file
     * @param offset Pagination offset
     * @param limit Maximum number of results
     * @param searchQuery Optional search query (searches title, author, narrator)
     * @param seriesName Optional series filter
     * @param category Optional category/genre filter
     * @param sortField Sort field: "title", "release_date", "date_added", "series", "length", or "downloaded"
     * @param extras JSON with additional filters and sort options
     * @return Map with success flag, books array, and total_count
     */
    Function("getBooksWithFilters") {
      dbPath: String,
      offset: Int,
      limit: Int,
      searchQuery: String?,
      seriesName: String?,
      category: String?,
      sortField: String?,
      extras: String?
    ->
      val params = JSONObject().apply {
        put("db_path", dbPath)
        put("offset", offset)
        put("limit", limit)
        if (searchQuery != null) put("search_query", searchQuery)
        if (seriesName != null) put("series_name", seriesName)
        if (category != null) put("category", category)
        if (sortField != null) put("sort_field", sortField)
        // Extra filters and sort options share the last Expo function argument.
        if (extras != null) {
          try {
            val extrasObj = JSONObject(extras)
            if (extrasObj.has("sort_direction")) put("sort_direction", extrasObj.getString("sort_direction"))
            if (extrasObj.has("source")) put("source", extrasObj.getString("source"))
            if (extrasObj.has("downloaded_group_sort_field")) put("downloaded_group_sort_field", extrasObj.getString("downloaded_group_sort_field"))
            if (extrasObj.has("downloaded_group_sort_direction")) put("downloaded_group_sort_direction", extrasObj.getString("downloaded_group_sort_direction"))
            if (extrasObj.has("account")) put("account", extrasObj.getString("account"))
            if (extrasObj.has("origin_asin")) put("origin_asin", extrasObj.getString("origin_asin"))
            if (extrasObj.has("include_podcasts")) put("include_podcasts", extrasObj.getBoolean("include_podcasts"))
            if (extrasObj.has("podcasts_only")) put("podcasts_only", extrasObj.getBoolean("podcasts_only"))
            if (extrasObj.has("spatial_only")) put("spatial_only", extrasObj.getBoolean("spatial_only"))
            // Multi-select filters (JSON arrays of strings)
            if (extrasObj.has("series_names")) put("series_names", extrasObj.getJSONArray("series_names"))
            if (extrasObj.has("categories")) put("categories", extrasObj.getJSONArray("categories"))
            if (extrasObj.has("accounts")) put("accounts", extrasObj.getJSONArray("accounts"))
          } catch (_: Exception) {
            // If extras is not valid JSON, treat it as sort_direction for backward compat
            put("sort_direction", extras)
          }
        }
      }
      parseJsonResponse(nativeGetBooksWithFilters(params.toString()))
    }

    // Read the synced metadata on a worker. Only an explicit catalogue check uses the network.
    AsyncFunction("getBookAudioVersions") Coroutine { dbPath: String, asin: String, checkCatalog: Boolean ->
      withContext(Dispatchers.IO) {
        val params = JSONObject().apply {
          put("db_path", dbPath)
          put("asin", asin)
          put("check_catalog", checkCatalog)
        }
        parseJsonResponse(nativeGetBookAudioVersions(params.toString()))
      }
    }

    /**
     * Get all unique series names from the library.
     *
     * @param dbPath The path to the SQLite database file
     * @return Map with success flag and array of series names
     */
    Function("getAllSeries") { dbPath: String ->
      val params = JSONObject().apply {
        put("db_path", dbPath)
      }
      parseJsonResponse(nativeGetAllSeries(params.toString()))
    }

    /**
     * Export the library database as a single consistent SQLite file.
     *
     * @param dbPath The path to the SQLite database file
     * @param destPath Destination file path for the exported copy
     * @return Map with success flag and dest_path
     */
    Function("exportDatabase") { dbPath: String, destPath: String ->
      val params = JSONObject().apply {
        put("db_path", dbPath)
        put("dest_path", destPath)
      }
      parseJsonResponse(nativeExportDatabase(params.toString()))
    }

    /**
     * Get all unique categories/genres from the library.
     *
     * @param dbPath The path to the SQLite database file
     * @return Map with success flag and array of category names
     */
    Function("getAllCategories") { dbPath: String ->
      val params = JSONObject().apply {
        put("db_path", dbPath)
      }
      parseJsonResponse(nativeGetAllCategories(params.toString()))
    }

    /**
     * Render library export rows as a PNG file.
     */
    AsyncFunction("createLibraryExportImage") { entriesJson: String, outputUri: String, promise: Promise ->
      Thread {
        try {
          createLibraryExportImageFile(entriesJson, outputUri)
          promise.resolve(mapOf(
            "success" to true,
            "data" to mapOf("uri" to outputUri)
          ))
        } catch (e: Exception) {
          promise.resolve(mapOf(
            "success" to false,
            "error" to "Create library export image error: ${e.message}"
          ))
        }
      }.start()
    }

    /**
     * Copy text to the system clipboard.
     */
    Function("copyTextToClipboard") { text: String ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val clipboard = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        clipboard.setPrimaryClip(ClipData.newPlainText("LibriSync Library Export", text))
        mapOf(
          "success" to true,
          "data" to mapOf("copied" to true)
        )
      } catch (e: Exception) {
        mapOf(
          "success" to false,
          "error" to "Copy text to clipboard error: ${e.message}"
        )
      }
    }

    /**
     * The device's ABIs, most preferred first, so the update check can offer
     * the matching per-ABI APK instead of the universal one.
     */
    Function("getSupportedAbis") {
      mapOf(
        "success" to true,
        "data" to mapOf("abis" to android.os.Build.SUPPORTED_ABIS.toList())
      )
    }


    /**
     * Get list of supported Audible locales.
     *
     * @return Map with success flag and array of supported locales or error message
     */
    Function("getSupportedLocales") {
      val params = JSONObject() // Empty params
      parseJsonResponse(nativeGetSupportedLocales(params.toString()))
    }

    /**
     * Get customer information from Audible API.
     *
     * @param localeCode The Audible locale (e.g., "us", "uk")
     * @param accessToken Valid access token
     * @return Map with success flag and customer info (name, email) or error message
     */
    // Takes the whole account: this endpoint is ADP-signed with the device key from
    // registration, so an access token alone cannot authenticate it.
    AsyncFunction("getCustomerInformation") { localeCode: String, accountJson: String, promise: Promise ->
      val params = JSONObject().apply {
        put("locale_code", localeCode)
        put("account_json", accountJson)
      }
      val response = parseJsonResponse(nativeGetCustomerInformation(params.toString()))
      promise.resolve(response)
    }

    // ============================================================================
    // FFMPEG-KIT FUNCTIONS (16KB Page Size Compatible)
    // ============================================================================

    /**
     * Get audio file duration and metadata using FFprobe.
     *
     * @param filePath Path to audio file
     * @return Promise resolving to Map with duration and metadata
     */
    AsyncFunction("getAudioInfo") { filePath: String ->
      try {
        val session = com.arthenica.ffmpegkit.FFprobeKit.getMediaInformation(filePath)
        val info = session.mediaInformation

        if (info != null) {
          mapOf(
            "success" to true,
            "data" to mapOf(
              "duration" to info.duration.toDoubleOrNull(),
              "bitrate" to info.bitrate,
              "format" to info.format,
              "size" to info.size
            )
          )
        } else {
          mapOf(
            "success" to false,
            "error" to "Could not get media information"
          )
        }
      } catch (e: Exception) {
        mapOf(
          "success" to false,
          "error" to "Get audio info error: ${e.message}"
        )
      }
    }

    // ============================================================================
    // DOWNLOAD MANAGER FUNCTIONS
    // ============================================================================

    /**
     * Enqueue a download using the persistent download manager.
     *
     * @param dbPath Path to SQLite database
     * @param accountJson Complete account JSON
     * @param asin Book ASIN
     * @param title Book title
     * @param outputDirectory Output directory (can be SAF URI)
     * @param quality Download quality
     * @return Promise resolving to Map with task_id
     */
    AsyncFunction("enqueueDownload") { dbPath: String, accountJson: String, asin: String, title: String, outputDirectory: String, quality: String ->
      try {
        DownloadService.enqueueBook(
          context = appContext.reactContext ?: throw Exception("Context not available"),
          dbPath = dbPath,
          accountJson = accountJson,
          asin = asin,
          title = title,
          outputDirectory = outputDirectory,
          quality = quality
        )

        mapOf(
          "success" to true,
          "data" to mapOf("message" to "Download enqueued")
        )
      } catch (e: Exception) {
        mapOf(
          "success" to false,
          "error" to "Enqueue download error: ${e.message}"
        )
      }
    }

    /**
     * Get download task status.
     *
     * @param dbPath Path to SQLite database
     * @param taskId Task ID
     * @return Map with task details
     */
    Function("getDownloadTask") { dbPath: String, taskId: String ->
      val params = JSONObject().apply {
        put("db_path", dbPath)
        put("task_id", taskId)
      }
      parseJsonResponse(nativeGetDownloadTask(params.toString()))
    }

    /**
     * List download tasks with optional filter.
     *
     * @param dbPath Path to SQLite database
     * @param filter Optional status filter ("queued", "downloading", "completed", "failed", etc.)
     * @return Map with list of tasks
     */
    Function("listDownloadTasks") { dbPath: String, filter: String? ->
      val params = JSONObject().apply {
        put("db_path", dbPath)
        filter?.let { put("filter", it) }
      }
      parseJsonResponse(nativeListDownloadTasks(params.toString()))
    }

    /**
     * Live per-ASIN stage progress (decrypting/validating/copying) + ETA for the
     * foreground download pipeline. Returns a JSON string:
     *   { "<asin>": { "stage": String, "percentage": Int, "eta_seconds": Long } }
     * Complements listDownloadTasks, whose DB rows lack stage percentage and ETA.
     */
    Function("getStageProgress") {
      StageProgressStore.snapshotJson()
    }

    /**
     * Pause a download.
     *
     * @param dbPath Path to SQLite database
     * @param taskId Task ID to pause
     * @return Map with success status
     */
    Function("pauseDownload") { dbPath: String, taskId: String ->
      val params = JSONObject().apply {
        put("db_path", dbPath)
        put("task_id", taskId)
      }
      parseJsonResponse(nativePauseDownload(params.toString()))
    }

    /**
     * Resume a paused download.
     *
     * @param dbPath Path to SQLite database
     * @param taskId Task ID to resume
     * @return Map with success status
     */
    Function("resumeDownload") { dbPath: String, taskId: String ->
      val params = JSONObject().apply {
        put("db_path", dbPath)
        put("task_id", taskId)
      }
      parseJsonResponse(nativeResumeDownload(params.toString()))
    }

    /**
     * Cancel a download.
     *
     * @param dbPath Path to SQLite database
     * @param taskId Task ID to cancel
     * @return Map with success status
     */
    Function("cancelDownload") { dbPath: String, taskId: String ->
      val params = JSONObject().apply {
        put("db_path", dbPath)
        put("task_id", taskId)
      }
      parseJsonResponse(nativeCancelDownload(params.toString()))
    }

    /**
     * Clean up a book's download by ASIN (notification, active + pending queues, queue
     * advance). Complements cancelDownload, which only cancels the native Rust task.
     */
    Function("stopDownloadMonitoring") { asin: String ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        DownloadService.stopDownloadMonitoring(context, asin)
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    // ============================================================================
    // BACKGROUND TASK MANAGER FUNCTIONS (New System)
    // ============================================================================

    /**
     * Compatibility no-op.
     * Periodic background work is scheduled through WorkManager.
     */
    Function("startBackgroundService") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        expo.modules.rustbridge.tasks.BackgroundTaskService.start(context)
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Stop the background task service.
     * This will disable all automatic features (token refresh, library sync, auto-download).
     */
    Function("stopBackgroundService") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        expo.modules.rustbridge.tasks.BackgroundTaskService.stopService(context)
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Enqueue a download using the new background task system.
     *
     * @param asin Book ASIN
     * @param title Book title
     * @param author Optional book author
     * @param accountJson Complete account JSON
     * @param outputDirectory Output directory (SAF URI)
     * @param quality Download quality
     * @return Map with the enqueue status, or the reason the download could not start
     */
    AsyncFunction("enqueueDownloadNew") Coroutine { asin: String, title: String, author: String?, accountJson: String, outputDirectory: String, quality: String ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val dbPath = AppPaths.databasePath(context)

        val outcome = DownloadService.awaitEnqueue(asin) {
          DownloadService.enqueueBook(
            context = context,
            dbPath = dbPath,
            accountJson = accountJson,
            asin = asin,
            title = title,
            outputDirectory = outputDirectory,
            quality = quality
          )
        }
        enqueueResponse(outcome)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Retry conversion for a failed download that still has the cached .aax file.
     *
     * @param dbPath Database path
     * @param asin Book ASIN
     * @return Map with success status
     */
    AsyncFunction("retryConversion") { dbPath: String, asin: String ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")

        DownloadService.retryConversion(
          context = context,
          dbPath = dbPath,
          asin = asin
        )
        mapOf("success" to true, "data" to mapOf("message" to "Conversion retry started"))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    // --- Licence throttle (wave 2, K2) ---------------------------------------------
    /**
     * Forget an account's licence-throttle cooldowns (keyed per Audible customer, so every
     * marketplace of the same login: [LicenceThrottleKey]) and its titles' recorded licence
     * denials. Call after the account signs in again: the
     * refusals belonged to the old registration (upstream fb8b53cf).
     *
     * @return `{success, data: {cleared}}`; `cleared` says whether a cooldown was in effect
     */
    Function("clearLicenseThrottle") { accountId: String ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val cleared = DownloadOrchestrator.clearLicenseThrottle(context, accountId)
        mapOf("success" to true, "data" to mapOf("cleared" to cleared))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }
    // --- end licence throttle ------------------------------------------------------

    /**
     * Start library sync using WorkManager.
     *
     * @param fullSync Whether to do a full sync (default: false)
     * @return Map with task_id
     */
    AsyncFunction("startLibrarySyncNew") { fullSync: Boolean ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        expo.modules.rustbridge.tasks.BackgroundTaskService.startLibrarySync(context, fullSync)
        mapOf("success" to true, "data" to mapOf("message" to "Library sync scheduled"))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Enable automatic downloads after library sync.
     */
    Function("enableAutoDownload") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val manager = expo.modules.rustbridge.tasks.BackgroundTaskManager.getInstance(context)
        manager.enableAutoDownload()
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Disable automatic downloads.
     */
    Function("disableAutoDownload") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val manager = expo.modules.rustbridge.tasks.BackgroundTaskManager.getInstance(context)
        manager.disableAutoDownload()
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Save account to SQLite database (single source of truth).
     *
     * @param dbPath Database path
     * @param accountJson Account JSON string
     * @param fromSignIn The user just signed in: the save may replace the stored device
     *   registration. Every other save keeps it (a stale copy must not undo a sign-in).
     */
    AsyncFunction("saveAccount") { dbPath: String, accountJson: String, fromSignIn: Boolean? ->
      try {
        val params = JSONObject().apply {
          put("db_path", dbPath)
          put("account_json", accountJson)
          // Only a real sign-in may replace a stored registration; absent means "no".
          put("from_sign_in", fromSignIn == true)
        }
        val result = nativeSaveAccount(params.toString())
        parseJsonResponse(result)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Get primary account from SQLite database.
     *
     * @param dbPath Database path
     * @return Account JSON or null if no account exists
     */
    AsyncFunction("getPrimaryAccount") { dbPath: String, provider: String? ->
      try {
        val params = JSONObject().apply {
          put("db_path", dbPath)
          if (provider != null) put("provider", provider)
        }
        val result = nativeGetPrimaryAccount(params.toString())
        parseJsonResponse(result)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Get one account from SQLite database.
     */
    AsyncFunction("getAccount") { dbPath: String, accountId: String ->
      try {
        val params = JSONObject().apply {
          put("db_path", dbPath)
          put("account_id", accountId)
        }
        val result = nativeGetAccount(params.toString())
        parseJsonResponse(result)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Get all accounts from SQLite database, optionally scoped to one provider
     * ("audible", "librofm", …). Pass null for every account.
     */
    AsyncFunction("getAllAccounts") { dbPath: String, provider: String? ->
      try {
        val params = JSONObject().apply {
          put("db_path", dbPath)
          if (provider != null) put("provider", provider)
        }
        val result = nativeGetAllAccounts(params.toString())
        parseJsonResponse(result)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Delete account from SQLite database.
     *
     * @param dbPath Database path
     * @param accountId Account identifier
     */
    AsyncFunction("deleteAccount") { dbPath: String, accountId: String ->
      try {
        val params = JSONObject().apply {
          put("db_path", dbPath)
          put("account_id", accountId)
        }
        val result = nativeDeleteAccount(params.toString())
        parseJsonResponse(result)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Enable automatic library sync.
     *
     * @param intervalHours Sync interval in hours (default: 24)
     */
    Function("enableAutoSync") { intervalHours: Int? ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val prefs = context.getSharedPreferences("library_sync_prefs", Context.MODE_PRIVATE)

        // Set interval if provided
        if (intervalHours != null && intervalHours > 0) {
          prefs.edit().putInt("sync_interval_hours", intervalHours).apply()
        }

        prefs.edit().putBoolean("auto_sync_enabled", true).apply()
        mapOf("success" to true, "data" to mapOf("intervalHours" to (intervalHours ?: 24)))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Disable automatic library sync.
     */
    Function("disableAutoSync") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val prefs = context.getSharedPreferences("library_sync_prefs", Context.MODE_PRIVATE)
        prefs.edit().putBoolean("auto_sync_enabled", false).apply()
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Pause a task.
     *
     * @param taskId Task ID to pause
     */
    AsyncFunction("pauseTask") { taskId: String ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val manager = expo.modules.rustbridge.tasks.BackgroundTaskManager.getInstance(context)
        val success = kotlinx.coroutines.runBlocking {
          manager.pauseTask(taskId)
        }
        mapOf("success" to success)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Resume a paused task.
     *
     * @param taskId Task ID to resume
     */
    AsyncFunction("resumeTask") { taskId: String ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val manager = expo.modules.rustbridge.tasks.BackgroundTaskManager.getInstance(context)
        val success = kotlinx.coroutines.runBlocking {
          manager.resumeTask(taskId)
        }
        mapOf("success" to success)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Cancel a task.
     *
     * @param taskId Task ID to cancel
     */
    AsyncFunction("cancelTask") { taskId: String ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val manager = expo.modules.rustbridge.tasks.BackgroundTaskManager.getInstance(context)
        val success = kotlinx.coroutines.runBlocking {
          manager.cancelTask(taskId)
        }
        mapOf("success" to success)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Get all active tasks.
     *
     * @return List of active tasks with their details
     */
    Function("getActiveTasks") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val manager = expo.modules.rustbridge.tasks.BackgroundTaskManager.getInstance(context)
        val tasks = manager.getActiveTasks()

        val taskMaps = tasks.map { task ->
          mapOf(
            "id" to task.id,
            "type" to task.type.name,
            "priority" to task.priority.name,
            "status" to task.status.name,
            "metadata" to task.metadata,
            "createdAt" to task.createdAt.time,
            "startedAt" to task.startedAt?.time,
            "completedAt" to task.completedAt?.time,
            "error" to task.error
          )
        }

        mapOf("success" to true, "data" to taskMaps)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Get a specific task by ID.
     *
     * @param taskId Task ID
     * @return Task details or null if not found
     */
    Function("getTask") { taskId: String ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val manager = expo.modules.rustbridge.tasks.BackgroundTaskManager.getInstance(context)
        val task = manager.getTask(taskId)

        if (task != null) {
          mapOf(
            "success" to true,
            "data" to mapOf(
              "id" to task.id,
              "type" to task.type.name,
              "priority" to task.priority.name,
              "status" to task.status.name,
              "metadata" to task.metadata,
              "createdAt" to task.createdAt.time,
              "startedAt" to task.startedAt?.time,
              "completedAt" to task.completedAt?.time,
              "error" to task.error
            )
          )
        } else {
          mapOf("success" to false, "error" to "Task not found")
        }
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Clear all tasks (for debugging/recovery from stuck states).
     */
    Function("clearAllTasks") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val manager = expo.modules.rustbridge.tasks.BackgroundTaskManager.getInstance(context)
        manager.clearAllTasks()
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Legacy compatibility status.
     * Background sync is now scheduled work, not a persistent foreground service.
     *
     * @return Map with isRunning boolean
     */
    Function("isBackgroundServiceRunning") {
      try {
        val context = appContext.reactContext
        val running = context?.let {
          expo.modules.rustbridge.tasks.BackgroundTaskManager.getInstance(it).isRunning()
        } ?: false
        mapOf("success" to true, "data" to mapOf("isRunning" to running))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Whether auto-download is currently enabled (reads the persisted pref).
     */
    Function("isAutoDownloadEnabled") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val enabled = expo.modules.rustbridge.tasks.BackgroundTaskManager.getInstance(context).isAutoDownloadEnabled()
        mapOf("success" to true, "data" to mapOf("isEnabled" to enabled))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Clear download state for all books.
     *
     * Resets download status but keeps all book metadata.
     *
     * @param dbPath Database path
     */
    AsyncFunction("clearDownloadState") { dbPath: String ->
      try {
        val params = JSONObject().apply {
          put("db_path", dbPath)
        }
        val result = nativeClearDownloadState(params.toString())
        parseJsonResponse(result)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Get the downloaded file path for a book by ASIN.
     *
     * @param dbPath Database path
     * @param asin Book ASIN (Audible product ID)
     * @return Map with file_path (null if not found)
     */
    AsyncFunction("getBookFilePath") { dbPath: String, asin: String ->
      try {
        val params = JSONObject().apply {
          put("db_path", dbPath)
          put("asin", asin)
        }
        val result = nativeGetBookFilePath(params.toString())
        parseJsonResponse(result)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Clear download state for a single book by ASIN.
     *
     * This marks a book as not downloaded, clearing its download status
     * and removing any download tasks to reset to default state.
     * Optionally deletes the downloaded file from disk.
     *
     * @param dbPath Database path
     * @param asin Book ASIN (Audible product ID)
     * @param deleteFile Whether to delete the downloaded file
     */
    AsyncFunction("clearBookDownloadState") { dbPath: String, asin: String, deleteFile: Boolean ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        var cleanupResult = DeleteCleanupResult(fileDeleted = false)
        var deleteError: String? = null
        var rustShouldDeleteFile = deleteFile

        if (deleteFile) {
          val filePath = getBookFilePathForDeletion(dbPath, asin)
          if (!filePath.isNullOrBlank()) {
            rustShouldDeleteFile = false
            try {
              cleanupResult = deleteDownloadedFile(context, filePath)
              if (!cleanupResult.fileDeleted) {
                deleteError = "File deletion returned false"
              }
            } catch (e: Exception) {
              deleteError = e.message ?: e.javaClass.simpleName
              android.util.Log.w("ExpoRustBridge", "Failed to delete downloaded file $filePath", e)
            }
          }
        }

        val params = JSONObject().apply {
          put("db_path", dbPath)
          put("asin", asin)
          put("delete_file", rustShouldDeleteFile)
        }
        val result = nativeClearBookDownloadState(params.toString())
        val parsed = parseJsonResponse(result)

        if (deleteFile && !rustShouldDeleteFile && parsed["success"] == true) {
          val data = mutableMapOf<String, Any?>()
          (parsed["data"] as? Map<*, *>)?.forEach { (key, value) ->
            if (key is String) {
              data[key] = value
            }
          }
          data["file_deleted"] = cleanupResult.fileDeleted
          data["deleted_path"] = cleanupResult.deletedPath
          data["cover_deleted"] = cleanupResult.coverDeleted
          data["book_folder_deleted"] = cleanupResult.bookFolderDeleted
          data["author_folder_deleted"] = cleanupResult.authorFolderDeleted
          cleanupResult.cleanupError?.let { data["cleanup_error"] = it }
          deleteError?.let { data["delete_error"] = it }

          mapOf("success" to true, "data" to data)
        } else {
          parsed
        }
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Remember that the user marked a book as not downloaded, so automatic download
     * folder reconciles don't link its leftover files to it again (see
     * [UserClearedBooks]). Call after the user's own "Mark as Not Downloaded" /
     * "Remove from phone", not when clearing a stale task before a retry.
     */
    Function("markDownloadClearedByUser") { bookId: String ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        UserClearedBooks.add(context, bookId)
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Set the file path for a book manually.
     *
     * Allows marking a book as downloaded by associating it with an existing
     * audio file. Creates a download task with status "completed".
     *
     * @param dbPath Database path
     * @param asin Audible product ID
     * @param title Book title
     * @param filePath Absolute path to the audio file
     */
    AsyncFunction("setBookFilePath") { dbPath: String, asin: String, title: String, filePath: String ->
      try {
        val params = JSONObject().apply {
          put("db_path", dbPath)
          put("asin", asin)
          put("title", title)
          put("file_path", filePath)
        }
        val result = parseJsonResponse(nativeSetBookFilePath(params.toString()))
        // The user linked a file to it: no longer a book they marked not downloaded.
        if (result["success"] == true) {
          appContext.reactContext?.let { UserClearedBooks.remove(it, asin) }
        }
        result
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Create cover art file (EmbeddedCover.jpg) for a book.
     *
     * Downloads and saves the book's cover image as EmbeddedCover.jpg (500x500)
     * in the same directory as the audio file for Smart Audiobook Player compatibility.
     *
     * @param asin Audible product ID
     * @param coverUrl URL of the cover image
     * @param audioFilePath Path to the audio file (cover will be saved in same directory)
     */
    AsyncFunction("createCoverArtFile") { asin: String, coverUrl: String, audioFilePath: String ->
      var coverFile: File? = null
      var originalBitmap: android.graphics.Bitmap? = null
      var resizedBitmap: android.graphics.Bitmap? = null

      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")

        // Download cover image to cache
        val cacheDir = context.cacheDir
        val cacheCoverFile = File(cacheDir, "cover_$asin.jpg")
        coverFile = cacheCoverFile

        // Download the cover image
        val url = java.net.URL(coverUrl.replace(Regex("_SL\\d+_"), "_SL500_"))
        val connection = url.openConnection() as java.net.HttpURLConnection
        connection.connectTimeout = 10000
        connection.readTimeout = 10000
        connection.connect()

        if (connection.responseCode != 200) {
          throw Exception("Failed to download cover image: HTTP ${connection.responseCode}")
        }

        cacheCoverFile.outputStream().use { output ->
          connection.inputStream.use { input ->
            input.copyTo(output)
          }
        }

        // Load and resize cover image
        val original = android.graphics.BitmapFactory.decodeFile(cacheCoverFile.absolutePath)
          ?: throw Exception("Failed to decode cover image")
        originalBitmap = original

        val resized = android.graphics.Bitmap.createScaledBitmap(
          original,
          500,
          500,
          true
        )
        resizedBitmap = resized

        val coverPath = writeEmbeddedCover(context, audioFilePath, resized)

        mapOf(
          "success" to true,
          "data" to mapOf(
            "coverPath" to coverPath,
            "message" to "Cover art created successfully"
          )
        )
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      } finally {
        if (resizedBitmap != originalBitmap) {
          resizedBitmap?.recycle()
        }
        originalBitmap?.recycle()
        coverFile?.delete()
      }
    }

    /**
     * Clear all library data (for testing).
     *
     * @param dbPath Database path
     */
    AsyncFunction("clearLibrary") { dbPath: String ->
      try {
        val params = JSONObject().apply {
          put("db_path", dbPath)
        }
        val result = nativeClearLibrary(params.toString())
        parseJsonResponse(result)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    // ========================================================================
    // LibriVox Functions
    // ========================================================================

    AsyncFunction("insertLibrivoxBook") { dbPath: String, bookJson: String ->
      try {
        val bookData = JSONObject(bookJson)
        val params = JSONObject().apply {
          put("db_path", dbPath)
          put("librivox_id", bookData.getString("librivox_id"))
          put("title", bookData.getString("title"))
          put("authors", bookData.getJSONArray("authors"))
          put("narrators", bookData.optJSONArray("narrators") ?: org.json.JSONArray())
          put("description", bookData.optString("description", ""))
          put("length_in_minutes", bookData.optInt("length_in_minutes", 0))
          put("language", bookData.optString("language", "en"))
          if (bookData.has("cover_url")) put("cover_url", bookData.getString("cover_url"))
        }
        val result = nativeInsertLibrivoxBook(params.toString())
        parseJsonResponse(result)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    AsyncFunction("downloadLibrivoxFile") { librivoxId: String, title: String, author: String?, downloadUrl: String, outputDirectory: String ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")

        DownloadService.enqueueLibrivoxBook(
          context = context,
          librivoxId = librivoxId,
          title = title,
          author = author ?: "",
          downloadUrl = downloadUrl,
          outputDirectory = outputDirectory
        )

        mapOf(
          "success" to true,
          "data" to mapOf("message" to "LibriVox download enqueued")
        )
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    // Generic download entry point: the Rust provider produces the plan, so any provider
    // in the registry downloads through this one function.
    AsyncFunction("enqueueProviderDownload") Coroutine { provider: String, accountJson: String, itemRef: String, title: String, author: String?, outputDirectory: String, optionsJson: String? ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")

        val outcome = DownloadService.awaitEnqueue(itemRef) {
          DownloadService.enqueueProviderBook(
            context = context,
            provider = provider,
            accountJson = accountJson,
            itemRef = itemRef,
            title = title,
            author = author ?: "",
            outputDirectory = outputDirectory,
            optionsJson = optionsJson ?: "{}"
          )
        }
        enqueueResponse(outcome)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Test bridge connection and verify Rust library is loaded.
     *
     * @return Map with bridge status information
     */
    Function("testBridge") {
      mapOf(
        "bridgeActive" to true,
        "rustLoaded" to true,
        "version" to "0.1.0"
      )
    }

    /**
     * Legacy test function - logs a message from Rust.
     *
     * @param message The message to log
     * @return The response from Rust
     */
    Function("logFromRust") { message: String ->
      val params = JSONObject().apply {
        put("message", message)
      }
      parseJsonResponse(nativeLogFromRust(params.toString()))
    }

    // ============================================================================
    // BACKGROUND WORKER SCHEDULING (WorkManager)
    // ============================================================================

    /**
     * Schedule periodic token refresh worker (12 hour interval recommended).
     *
     * @param intervalHours How often to check for token expiry
     * @return Map with success flag
     */
    Function("scheduleTokenRefresh") { intervalHours: Int ->
      try {
        WorkerScheduler.scheduleTokenRefresh(appContext.reactContext!!, intervalHours.toLong())
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Schedule periodic library sync worker.
     *
     * @param intervalHours How often to sync library (recommended: 24 hours)
     * @param wifiOnly If true, only sync on unmetered (WiFi) connections
     * @return Map with success flag
     */
    Function("scheduleLibrarySync") { intervalHours: Int, wifiOnly: Boolean ->
      try {
        WorkerScheduler.scheduleLibrarySync(appContext.reactContext!!, intervalHours.toLong(), wifiOnly)
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Cancel token refresh worker.
     *
     * @return Map with success flag
     */
    Function("cancelTokenRefresh") {
      try {
        WorkerScheduler.cancelTokenRefresh(appContext.reactContext!!)
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Cancel library sync worker.
     *
     * @return Map with success flag
     */
    Function("cancelLibrarySync") {
      try {
        WorkerScheduler.cancelLibrarySync(appContext.reactContext!!)
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Cancel all background workers.
     *
     * @return Map with success flag
     */
    Function("cancelAllBackgroundTasks") {
      try {
        WorkerScheduler.cancelAllWork(appContext.reactContext!!)
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    // ============================================================================
    // CONNECTED MODE (LibriSync Server)
    // ============================================================================

    /**
     * Record that the phone is connected to a LibriSync Server as `accountId` (the
     * `librisync:<deviceId>` account), or — with null — that it no longer is.
     *
     * Connected pauses every phone-side sync / auto-download path (they consult
     * [ServerModeState]) and schedules the wants worker; disconnected undoes both.
     */
    Function("setServerConnection") { accountId: String? ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        if (accountId.isNullOrBlank()) {
          ServerModeState.clear(context)
          WorkerScheduler.cancelServerWants(context)
        } else {
          ServerModeState.setConnected(context, accountId)
          WorkerScheduler.scheduleServerWants(context)
        }
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /** The native view of connected mode: `{ account_id: String | null }`. */
    Function("getServerConnection") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        mapOf("success" to true, "data" to mapOf("account_id" to ServerModeState.connectedAccountId(context)))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /** Run the wants worker once now (the app came to the foreground). No-op if not connected. */
    Function("runServerWantsNow") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        if (ServerModeState.isStandalonePaused(context)) {
          WorkerScheduler.runServerWantsNow(context)
        }
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Master stop — cancel all downloads only: cancel every Rust download row (active, queued,
     * paused) and tear down the foreground download engine (abort conversions, clear queues +
     * notifications). Leaves scheduled sync/token work alone.
     */
    Function("cancelAllDownloads") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val cancelled = cancelAllPersistentDownloads(AppPaths.databasePath(context))
        expo.modules.rustbridge.DownloadService.cancelAllDownloads(context)
        mapOf("success" to true, "data" to mapOf("cancelled" to cancelled))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Master stop — cancel all running processes: everything cancelAllDownloads does, plus
     * quiescing the background task manager (its queued tasks) and
     * cancelling all scheduled WorkManager jobs (library sync + token refresh).
     */
    Function("cancelAllProcesses") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val cancelled = cancelAllPersistentDownloads(AppPaths.databasePath(context))
        expo.modules.rustbridge.DownloadService.cancelAllDownloads(context)
        expo.modules.rustbridge.tasks.BackgroundTaskManager.getInstance(context).clearAllTasks()
        WorkerScheduler.cancelAllWork(context)
        mapOf("success" to true, "data" to mapOf("cancelled" to cancelled))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Get status of token refresh worker.
     *
     * @return Map with worker state
     */
    Function("getTokenRefreshStatus") {
      try {
        val state = WorkerScheduler.getTokenRefreshStatus(appContext.reactContext!!)
        mapOf(
          "success" to true,
          "state" to (state?.toString() ?: "NOT_SCHEDULED")
        )
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Get status of library sync worker.
     *
     * @return Map with worker state
     */
    Function("getLibrarySyncStatus") {
      try {
        val state = WorkerScheduler.getLibrarySyncStatus(appContext.reactContext!!)
        mapOf(
          "success" to true,
          "state" to (state?.toString() ?: "NOT_SCHEDULED")
        )
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Set file naming pattern preference.
     *
     * @param pattern The naming pattern: "flat_file", "author_book_folder", or "author_series_book"
     * @return Map with success status
     */
    Function("setNamingPattern") { pattern: String ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val prefs = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
        prefs.edit().putString("naming_pattern", pattern).apply()
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /**
     * Get file naming pattern preference.
     *
     * @return Map with pattern value
     */
    Function("getNamingPattern") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val prefs = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
        val pattern = prefs.getString("naming_pattern", "author_series_book") ?: "author_series_book"
        mapOf("success" to true, "data" to mapOf("pattern" to pattern))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    Function("setPodcastNamingPattern") { pattern: String ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val prefs = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
        prefs.edit().putString("podcast_naming_pattern", pattern).apply()
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    Function("getPodcastNamingPattern") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val prefs = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
        val pattern = prefs.getString("podcast_naming_pattern", "podcast_episode_folder")
          ?: "podcast_episode_folder"
        mapOf("success" to true, "data" to mapOf("pattern" to pattern))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    Function("setDownloadMode") { mode: String ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val prefs = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
        prefs.edit().putString("download_mode", mode).apply()
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    Function("getDownloadMode") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val prefs = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
        val mode = prefs.getString("download_mode", "parallel") ?: "parallel"
        mapOf("success" to true, "data" to mapOf("mode" to mode))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    // Output format for every provider: "m4b" = one file per book, "mp3" = one MP3 per
    // chapter (Audible, split locally) or per part (Libro.fm, served that way). Libro.fm
    // reaches its provider as download plan options; Audible is split by the engine.
    Function("setDownloadFormat") { format: String ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val prefs = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
        prefs.edit().putString("download_format", format).apply()
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    Function("getDownloadFormat") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val prefs = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
        // "parts" is the pre-0.0.28 Libro.fm-only value for the same thing as "mp3".
        val stored = prefs.getString("download_format", null)
          ?: prefs.getString("librofm_format", null)
          ?: "m4b"
        val format = if (stored == "mp3" || stored == "parts") "mp3" else "m4b"
        mapOf("success" to true, "data" to mapOf("format" to format))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    // Audible audio quality: "standard" (the ADRM licence, AAC-LC), "xhe" (xHE-AAC) or
    // "spatial" (E-AC-3 JOC). The last two come through Widevine and are decrypted on the
    // device; the engine reads the same preference for every download, including
    // auto-download's, so it lives in the shared settings rather than in JS state.
    Function("setAudibleQuality") { quality: String? ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val stored = if (quality == "xhe" || quality == "spatial") quality!! else DownloadOrchestrator.AUDIBLE_QUALITY_STANDARD
        val prefs = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
        prefs.edit().putString(DownloadOrchestrator.AUDIBLE_QUALITY_KEY, stored).apply()
        mapOf("success" to true, "data" to mapOf("quality" to stored))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    Function("getAudibleQuality") {
      try {
        mapOf("success" to true, "data" to mapOf("quality" to audibleQualitySetting()))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    /** Whether this device can decrypt Widevine undecoded (L1 CDM and the passthrough component), and why not. */
    Function("getWidevineCapabilities") {
      try {
        mapOf("success" to true, "data" to WidevineL1.capabilities().toJson())
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    // Whether an Audible sync imports Audible Plus catalogue titles (Libation 368e6952).
    // Stored as "true"/"false"; LibrarySyncWorker and syncLibraryPage read it.
    Function("setImportPlusTitles") { enabled: Boolean ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val prefs = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
        prefs.edit().putString("import_plus_titles", enabled.toString()).apply()
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    Function("getImportPlusTitles") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val prefs = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
        mapOf("success" to true, "data" to mapOf("enabled" to importPlusTitlesSetting(prefs)))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    // Books per rolling 24 h that auto-download may start; 0 = no limit (Libation 818510d1).
    // Stored as a decimal string; AutoDownloadWorker reads it.
    Function("setDailyDownloadLimit") { limit: Int ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val prefs = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
        prefs.edit().putString("daily_download_limit", limit.coerceAtLeast(0).toString()).apply()
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    Function("getDailyDownloadLimit") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val prefs = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
        val limit = AppSettingValues.dailyDownloadLimit(prefs.all[AppSettingValues.DAILY_DOWNLOAD_LIMIT])
        mapOf("success" to true, "data" to mapOf("limit" to limit))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    Function("setValidationLevel") { level: String ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val prefs = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
        prefs.edit().putString("validation_level", level).apply()
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    Function("getValidationLevel") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val prefs = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
        val level = prefs.getString("validation_level", "full") ?: "full"
        mapOf("success" to true, "data" to mapOf("level" to level))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    Function("setSmartPlayerCover") { enabled: Boolean ->
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val prefs = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
        prefs.edit().putString("smart_player_cover_enabled", enabled.toString()).apply()
        mapOf("success" to true)
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

    Function("getSmartPlayerCover") {
      try {
        val context = appContext.reactContext ?: throw Exception("Context not available")
        val prefs = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
        val enabled = prefs.getString("smart_player_cover_enabled", "false") == "true"
        mapOf("success" to true, "data" to mapOf("enabled" to enabled))
      } catch (e: Exception) {
        mapOf("success" to false, "error" to e.message)
      }
    }

  }

  // ============================================================================
  // JSON PARSING HELPERS
  // ============================================================================

  /**
   * The bridge envelope for an awaited enqueue. A refusal becomes a failure the UI can
   * show; `status` tells JS whether the book started, is queued, or was already running.
   * No answer within the timeout means the service is still working on it, so report it
   * as started, as every enqueue was reported before outcomes were awaited.
   */
  private fun enqueueResponse(outcome: DownloadService.EnqueueOutcome?): Map<String, Any?> {
    val status = when (outcome) {
      is DownloadService.EnqueueOutcome.Failed ->
        return mapOf("success" to false, "error" to outcome.message)
      DownloadService.EnqueueOutcome.Queued -> "queued"
      DownloadService.EnqueueOutcome.AlreadyActive -> "already_active"
      DownloadService.EnqueueOutcome.Started, null -> "started"
    }
    return mapOf("success" to true, "data" to mapOf("status" to status))
  }

  /**
   * Escape metadata value for FFmpeg command line.
   * Wraps in double quotes and escapes special characters.
   */
  private fun escapeMetadata(value: String): String {
    val escaped = value
      .replace("\\", "\\\\")  // Escape backslashes
      .replace("\"", "\\\"")  // Escape double quotes
    return "\"$escaped\""  // Wrap in double quotes
  }

  /**
   * Cancel every in-flight/pending Rust download task. Returns the count actually cancelled.
   *
   * Only cancels work that is actually running or waiting; terminal rows are left untouched.
   * Cancelling deletes the DownloadTasks row, and a "completed" row is what links a downloaded
   * book to its file — deleting it would drop the book back to "not downloaded" and force a
   * re-sync. So completed/failed/cancelled rows are preserved.
   */
  private fun cancelAllPersistentDownloads(dbPath: String): Int {
    val cancelable = setOf("queued", "downloading", "paused", "decrypting", "joining", "validating", "copying", "encoding")
    var cancelled = 0
    val listParsed = parseJsonResponse(nativeListDownloadTasks(JSONObject().apply { put("db_path", dbPath) }.toString()))
    if (listParsed["success"] != true) {
      android.util.Log.w("ExpoRustBridge", "cancelAll: listing download tasks failed: ${listParsed["error"]}")
      return 0
    }
    val data = listParsed["data"] as? Map<*, *>
    @Suppress("UNCHECKED_CAST")
    val tasks = (data?.get("tasks") as? List<Map<*, *>>) ?: emptyList()
    tasks.forEach { t ->
      val status = (t["status"] as? String)?.lowercase() ?: ""
      if (status !in cancelable) return@forEach  // preserve completed (downloaded) + failed/cancelled
      val tid = t["task_id"] as? String ?: return@forEach
      val result = runCatching {
        parseJsonResponse(nativeCancelDownload(JSONObject().apply { put("db_path", dbPath); put("task_id", tid) }.toString()))
      }.getOrNull()
      if (result?.get("success") == true) {
        cancelled++
      } else {
        android.util.Log.w("ExpoRustBridge", "cancelAll: failed to cancel $tid: ${result?.get("error")}")
      }
    }
    return cancelled
  }

  /**
   * Parse JSON response from Rust into a Kotlin Map.
   *
   * Rust returns JSON in the format:
   * Success: { "success": true, "data": {...} }
   * Error: { "success": false, "error": "error message" }
   *
   * @param jsonString The JSON string from Rust
   * @return Map with success flag and either data or error
   */
  private fun parseJsonResponse(jsonString: String): Map<String, Any?> {
    return try {
      val json = JSONObject(jsonString)
      val success = json.getBoolean("success")

      if (success) {
        mapOf(
          "success" to true,
          "data" to parseJsonValue(json.get("data"))
        )
      } else {
        // Keep the classification Rust attaches (error_code, and on licence refusals
        // not_entitled / throttled), so TS can tell "sign in again" from a network blip.
        buildMap {
          put("success", false)
          put("error", json.getString("error"))
          for (key in CODED_ERROR_KEYS) {
            if (json.has(key) && !json.isNull(key)) put(key, json.get(key))
          }
        }
      }
    } catch (e: Exception) {
      mapOf(
        "success" to false,
        "error" to "Failed to parse JSON response: ${e.message}"
      )
    }
  }

  private val CODED_ERROR_KEYS = listOf("error_code", "not_entitled", "throttled")

  /**
   * Recursively parse JSON values into Kotlin types.
   *
   * @param value The JSON value to parse
   * @return Kotlin representation (Map, List, or primitive)
   */
  private fun parseJsonValue(value: Any?): Any? {
    return when (value) {
      is JSONObject -> {
        val map = mutableMapOf<String, Any?>()
        value.keys().forEach { key ->
          map[key] = parseJsonValue(value.get(key))
        }
        map
      }
      is JSONArray -> {
        (0 until value.length()).map { i ->
          parseJsonValue(value.get(i))
        }
      }
      JSONObject.NULL -> null
      else -> value
    }
  }

  private data class LibraryImageEntry(
    val type: String,
    val title: String = "",
    val subtitle: String = "",
    val authors: String = "",
    val series: String = "",
    val length: String = "",
    val coverUrl: String = ""
  )

  private fun createLibraryExportImageFile(entriesJson: String, outputUri: String) {
    val entries = parseLibraryImageEntries(entriesJson)
    val bookCount = entries.count { it.type == "book" }
    val maxHeight = 30_000
    var columns = 1
    var width = 1_200
    var height = measureLibraryImageHeight(entries, columns)

    while (height > maxHeight && columns < 10) {
      columns += 1
      width = max(1_200, 96 + columns * 220 + (columns - 1) * 12)
      height = measureLibraryImageHeight(entries, columns)
    }

    if (height > maxHeight) {
      throw Exception("Library is too large for a single PNG export ($bookCount audiobooks)")
    }

    val bitmap = Bitmap.createBitmap(width, max(1, height), Bitmap.Config.RGB_565)
    val canvas = Canvas(bitmap)
    canvas.drawColor(Color.rgb(236, 239, 244))

    val paints = LibraryImagePaints()
    var y = 36f
    val pendingBooks = mutableListOf<LibraryImageEntry>()

    fun flushBooks() {
      if (pendingBooks.isEmpty()) return
      val gap = 12f
      val padding = 48f
      val cardWidth = (width - padding * 2 - gap * (columns - 1)) / columns
      val cardHeight = if (columns == 1) 150f else 172f

      pendingBooks.chunked(columns).forEach { row ->
        row.forEachIndexed { column, entry ->
          val x = padding + column * (cardWidth + gap)
          drawLibraryImageBook(canvas, entry, RectF(x, y, x + cardWidth, y + cardHeight), columns, paints)
        }
        y += cardHeight + gap
      }

      pendingBooks.clear()
    }

    entries.forEach { entry ->
      when (entry.type) {
        "book" -> pendingBooks.add(entry)
        "header" -> {
          flushBooks()
          y = drawLibraryImageHeader(canvas, entry, y, width.toFloat(), paints)
        }
        "group" -> {
          flushBooks()
          y = drawLibraryImageGroup(canvas, entry, y, width.toFloat(), paints)
        }
      }
    }
    flushBooks()

    val uri = Uri.parse(outputUri)
    if (uri.scheme != "file") {
      bitmap.recycle()
      throw Exception("PNG output must be a file URI")
    }

    val outputPath = Uri.decode(uri.path ?: throw Exception("Missing output path"))
    val outputFile = File(outputPath)
    outputFile.parentFile?.mkdirs()

    FileOutputStream(outputFile).use { stream ->
      if (!bitmap.compress(Bitmap.CompressFormat.PNG, 100, stream)) {
        throw Exception("Failed to encode PNG")
      }
    }
    bitmap.recycle()
  }

  private fun parseLibraryImageEntries(entriesJson: String): List<LibraryImageEntry> {
    val jsonArray = JSONArray(entriesJson)
    return (0 until jsonArray.length()).map { index ->
      val item = jsonArray.getJSONObject(index)
      LibraryImageEntry(
        type = item.optString("type"),
        title = item.optString("title"),
        subtitle = item.optString("subtitle"),
        authors = item.optString("authors"),
        series = item.optString("series"),
        length = item.optString("length"),
        coverUrl = item.optString("cover_url")
      )
    }
  }

  private fun measureLibraryImageHeight(entries: List<LibraryImageEntry>, columns: Int): Int {
    var height = 72
    var pendingBooks = 0
    val cardHeight = if (columns == 1) 150 else 172
    val gap = 12

    fun flushBooks() {
      if (pendingBooks == 0) return
      val rows = ceil(pendingBooks.toDouble() / columns.toDouble()).toInt()
      height += rows * (cardHeight + gap)
      pendingBooks = 0
    }

    entries.forEach { entry ->
      when (entry.type) {
        "book" -> pendingBooks += 1
        "header" -> {
          flushBooks()
          height += 104
        }
        "group" -> {
          flushBooks()
          height += 58
        }
      }
    }

    flushBooks()
    return height + 36
  }

  private class LibraryImagePaints {
    val title = Paint(Paint.ANTI_ALIAS_FLAG).apply {
      color = Color.rgb(46, 52, 64)
      textSize = 32f
      typeface = Typeface.DEFAULT_BOLD
    }
    val subtitle = Paint(Paint.ANTI_ALIAS_FLAG).apply {
      color = Color.rgb(76, 86, 106)
      textSize = 20f
    }
    val group = Paint(Paint.ANTI_ALIAS_FLAG).apply {
      color = Color.rgb(46, 52, 64)
      textSize = 21f
      typeface = Typeface.DEFAULT_BOLD
    }
    val bookTitle = Paint(Paint.ANTI_ALIAS_FLAG).apply {
      color = Color.rgb(46, 52, 64)
      textSize = 18f
      typeface = Typeface.DEFAULT_BOLD
    }
    val metadata = Paint(Paint.ANTI_ALIAS_FLAG).apply {
      color = Color.rgb(76, 86, 106)
      textSize = 15f
    }
    val length = Paint(Paint.ANTI_ALIAS_FLAG).apply {
      color = Color.rgb(94, 129, 172)
      textSize = 15f
      typeface = Typeface.DEFAULT_BOLD
    }
    val card = Paint(Paint.ANTI_ALIAS_FLAG).apply {
      color = Color.WHITE
      style = Paint.Style.FILL
    }
    val border = Paint(Paint.ANTI_ALIAS_FLAG).apply {
      color = Color.rgb(216, 222, 233)
      style = Paint.Style.STROKE
      strokeWidth = 1f
    }
    val accent = Paint(Paint.ANTI_ALIAS_FLAG).apply {
      color = Color.rgb(136, 192, 208)
      style = Paint.Style.FILL
    }
    val coverPlaceholder = Paint(Paint.ANTI_ALIAS_FLAG).apply {
      color = Color.rgb(216, 222, 233)
      style = Paint.Style.FILL
    }
    val coverText = Paint(Paint.ANTI_ALIAS_FLAG).apply {
      color = Color.rgb(76, 86, 106)
      textSize = 14f
      textAlign = Paint.Align.CENTER
      typeface = Typeface.DEFAULT_BOLD
    }
  }

  private fun drawLibraryImageHeader(
    canvas: Canvas,
    entry: LibraryImageEntry,
    y: Float,
    width: Float,
    paints: LibraryImagePaints
  ): Float {
    canvas.drawText(entry.title, 48f, y + 36f, paints.title)
    canvas.drawText(entry.subtitle, 48f, y + 68f, paints.subtitle)
    canvas.drawRect(48f, y + 92f, width - 48f, y + 96f, paints.accent)
    return y + 116f
  }

  private fun drawLibraryImageGroup(
    canvas: Canvas,
    entry: LibraryImageEntry,
    y: Float,
    width: Float,
    paints: LibraryImagePaints
  ): Float {
    val rect = RectF(48f, y, width - 48f, y + 42f)
    canvas.drawRoundRect(rect, 8f, 8f, paints.accent)
    canvas.drawText(entry.title, 64f, y + 28f, paints.group)
    return y + 58f
  }

  private fun drawLibraryImageBook(
    canvas: Canvas,
    entry: LibraryImageEntry,
    rect: RectF,
    columns: Int,
    paints: LibraryImagePaints
  ) {
    canvas.drawRoundRect(rect, 8f, 8f, paints.card)
    canvas.drawRoundRect(rect, 8f, 8f, paints.border)

    val innerPadding = if (columns == 1) 16f else 12f
    val coverSize = if (columns == 1) 112f else min(76f, rect.width() * 0.34f)
    val coverRect = RectF(
      rect.left + innerPadding,
      rect.top + innerPadding,
      rect.left + innerPadding + coverSize,
      rect.top + innerPadding + coverSize
    )

    val coverBitmap = loadCoverBitmap(entry.coverUrl, coverSize.toInt())
    if (coverBitmap != null) {
      canvas.drawBitmap(coverBitmap, null, coverRect, null)
      coverBitmap.recycle()
    } else {
      canvas.drawRoundRect(coverRect, 6f, 6f, paints.coverPlaceholder)
      canvas.drawText("AUDIO", coverRect.centerX(), coverRect.centerY() + 5f, paints.coverText)
    }

    val textLeft = coverRect.right + innerPadding
    val textWidth = rect.right - textLeft - innerPadding
    var textY = rect.top + innerPadding + 20f
    val titleLines = if (columns == 1) 2 else 3

    textY = drawWrappedText(canvas, entry.title, textLeft, textY, textWidth, paints.bookTitle, titleLines, 22f)
    textY = drawWrappedText(canvas, entry.authors, textLeft, textY + 4f, textWidth, paints.metadata, 1, 18f)
    if (entry.series.isNotBlank()) {
      textY = drawWrappedText(canvas, entry.series, textLeft, textY + 2f, textWidth, paints.metadata, 1, 18f)
    }
    canvas.drawText(entry.length, textLeft, textY + 20f, paints.length)
  }

  private fun drawWrappedText(
    canvas: Canvas,
    text: String,
    x: Float,
    y: Float,
    maxWidth: Float,
    paint: Paint,
    maxLines: Int,
    lineHeight: Float
  ): Float {
    if (text.isBlank() || maxWidth <= 0f) return y

    var remaining = text.trim()
    var currentY = y
    var lines = 0

    while (remaining.isNotEmpty() && lines < maxLines) {
      var count = paint.breakText(remaining, true, maxWidth, null)
      if (count <= 0) count = 1

      var end = count
      if (count < remaining.length) {
        val lastSpace = remaining.substring(0, count).lastIndexOf(' ')
        if (lastSpace > 0) end = lastSpace
      }

      var line = remaining.substring(0, end).trim()
      remaining = remaining.drop(end).trimStart()

      if (remaining.isNotEmpty() && lines == maxLines - 1) {
        while (paint.measureText("$line...") > maxWidth && line.length > 1) {
          line = line.dropLast(1)
        }
        line = "$line..."
        remaining = ""
      }

      canvas.drawText(line, x, currentY, paint)
      currentY += lineHeight
      lines += 1
    }

    return currentY
  }

  private fun loadCoverBitmap(urlString: String, size: Int): Bitmap? {
    if (urlString.isBlank() || size <= 0) return null

    return try {
      val connection = URL(urlString).openConnection()
      connection.connectTimeout = 2_500
      connection.readTimeout = 4_000
      connection.getInputStream().use { stream ->
        val original = BitmapFactory.decodeStream(stream) ?: return null
        val scaled = Bitmap.createScaledBitmap(original, size, size, true)
        if (scaled != original) original.recycle()
        scaled
      }
    } catch (_: Exception) {
      null
    }
  }

  private data class DeleteCleanupResult(
    val fileDeleted: Boolean,
    val deletedPath: String? = null,
    val coverDeleted: Boolean = false,
    val bookFolderDeleted: Boolean = false,
    val authorFolderDeleted: Boolean = false,
    val cleanupError: String? = null
  )

  private data class TreeDocumentContext(
    val treeUri: Uri,
    val treeDocumentId: String,
    val documentId: String,
    val parentDocumentId: String?
  )

  private data class DocumentChild(
    val documentId: String,
    val displayName: String,
    val mimeType: String?
  )

  private fun getBookFilePathForDeletion(dbPath: String, asin: String): String? {
    val params = JSONObject().apply {
      put("db_path", dbPath)
      put("asin", asin)
    }
    val parsed = parseJsonResponse(nativeGetBookFilePath(params.toString()))
    if (parsed["success"] != true) {
      return null
    }

    val data = parsed["data"] as? Map<*, *> ?: return null
    return data["file_path"] as? String
  }

  private fun deleteDownloadedFile(context: Context, filePath: String): DeleteCleanupResult {
    return if (filePath.startsWith("content://")) {
      deleteContentDocument(context, Uri.parse(filePath), filePath)
    } else {
      deleteFilePath(filePath)
    }
  }

  private fun deleteFilePath(filePath: String): DeleteCleanupResult {
    val file = File(filePath.removePrefix("file://"))
    val fileDeleted = file.exists() && file.delete()

    return DeleteCleanupResult(
      fileDeleted = fileDeleted,
      deletedPath = if (fileDeleted) filePath else null
    )
  }

  private fun deleteContentDocument(context: Context, uri: Uri, originalPath: String): DeleteCleanupResult {
    val resolver = context.contentResolver
    val documentId = try {
      DocumentsContract.getDocumentId(uri)
    } catch (_: Exception) {
      null
    }
    val treeContext = documentId?.let { findTreeDocumentContext(context, it) }
    var fileDeleted = false

    try {
      fileDeleted = DocumentFile.fromSingleUri(context, uri)?.delete() == true
    } catch (e: Exception) {
      android.util.Log.d("ExpoRustBridge", "Single document delete failed for $uri: ${e.message}")
    }

    try {
      if (!fileDeleted && DocumentsContract.isDocumentUri(context, uri) && DocumentsContract.deleteDocument(resolver, uri)) {
        fileDeleted = true
      }
    } catch (e: Exception) {
      android.util.Log.d("ExpoRustBridge", "Direct document delete failed for $uri: ${e.message}")
    }

    if (!fileDeleted && treeContext != null) {
      try {
        fileDeleted = deleteDocumentById(context, treeContext.treeUri, treeContext.documentId)
      } catch (e: Exception) {
        android.util.Log.d("ExpoRustBridge", "Tree document delete failed for $uri: ${e.message}")
      }
    }

    if (!fileDeleted && treeContext != null) {
      try {
        fileDeleted = deleteDocumentByTreeWalk(context, treeContext)
      } catch (e: Exception) {
        android.util.Log.d("ExpoRustBridge", "Tree walk delete failed for $uri: ${e.message}")
      }
    }

    if (!fileDeleted) {
      fileDeleted = try {
        resolver.delete(uri, null, null) > 0
      } catch (e: Exception) {
        android.util.Log.d("ExpoRustBridge", "Content resolver delete failed for $uri: ${e.message}")
        false
      }
    }

    if (!fileDeleted) {
      return DeleteCleanupResult(fileDeleted = false)
    }

    var coverDeleted = false
    var bookFolderDeleted = false
    var authorFolderDeleted = false
    var cleanupError: String? = null

    if (treeContext?.parentDocumentId != null) {
      try {
        val cleanup = cleanupDeletedContentDocument(context, treeContext)
        coverDeleted = cleanup.coverDeleted
        bookFolderDeleted = cleanup.bookFolderDeleted
        authorFolderDeleted = cleanup.authorFolderDeleted
      } catch (e: Exception) {
        cleanupError = e.message ?: e.javaClass.simpleName
        android.util.Log.w("ExpoRustBridge", "Downloaded-file cleanup failed for $uri", e)
      }
    }

    return DeleteCleanupResult(
      fileDeleted = true,
      deletedPath = originalPath,
      coverDeleted = coverDeleted,
      bookFolderDeleted = bookFolderDeleted,
      authorFolderDeleted = authorFolderDeleted,
      cleanupError = cleanupError
    )
  }

  private fun cleanupDeletedContentDocument(
    context: Context,
    treeContext: TreeDocumentContext
  ): DeleteCleanupResult {
    val parentId = treeContext.parentDocumentId ?: return DeleteCleanupResult(fileDeleted = true)
    var coverDeleted = false
    var bookFolderDeleted = false
    var authorFolderDeleted = false

    val siblingsAfterFileDelete = listDocumentChildren(context, treeContext.treeUri, parentId)
    val hasOtherAudioFiles = siblingsAfterFileDelete.any { child ->
      child.documentId != treeContext.documentId && isAudioFile(child.displayName, child.mimeType)
    }

    if (!hasOtherAudioFiles) {
      val cover = siblingsAfterFileDelete.firstOrNull { it.displayName == "EmbeddedCover.jpg" }
      if (cover != null) {
        coverDeleted = deleteDocumentById(context, treeContext.treeUri, cover.documentId)
      }
    }

    if (parentId != treeContext.treeDocumentId &&
        isDocumentDirectoryEmpty(context, treeContext.treeUri, parentId)) {
      bookFolderDeleted = deleteDocumentById(context, treeContext.treeUri, parentId)

      if (bookFolderDeleted) {
        val authorDocumentId = getParentDocumentId(parentId)
        if (!authorDocumentId.isNullOrBlank() &&
            authorDocumentId != treeContext.treeDocumentId &&
            isDocumentDirectoryEmpty(context, treeContext.treeUri, authorDocumentId)) {
          authorFolderDeleted = deleteDocumentById(context, treeContext.treeUri, authorDocumentId)
        }
      }
    }

    return DeleteCleanupResult(
      fileDeleted = true,
      coverDeleted = coverDeleted,
      bookFolderDeleted = bookFolderDeleted,
      authorFolderDeleted = authorFolderDeleted
    )
  }

  private fun findTreeDocumentContext(context: Context, documentId: String): TreeDocumentContext? {
    return context.contentResolver.persistedUriPermissions
      .filter { it.isWritePermission }
      .mapNotNull { permission ->
        val treeDocumentId = try {
          DocumentsContract.getTreeDocumentId(permission.uri)
        } catch (_: Exception) {
          null
        }

        if (!treeDocumentId.isNullOrBlank() && isDocumentWithinTree(documentId, treeDocumentId)) {
          TreeDocumentContext(
            treeUri = permission.uri,
            treeDocumentId = treeDocumentId,
            documentId = documentId,
            parentDocumentId = getParentDocumentId(documentId)
          )
        } else {
          null
        }
      }
      .maxByOrNull { it.treeDocumentId.length }
  }

  private fun isDocumentWithinTree(documentId: String, treeDocumentId: String): Boolean {
    return documentId == treeDocumentId ||
      documentId.startsWith("$treeDocumentId/") ||
      (treeDocumentId.endsWith(":") && documentId.startsWith(treeDocumentId))
  }

  private fun getParentDocumentId(documentId: String): String? {
    val index = documentId.lastIndexOf('/')
    return if (index > 0) documentId.substring(0, index) else null
  }

  private fun listDocumentChildren(
    context: Context,
    treeUri: Uri,
    parentDocumentId: String
  ): List<DocumentChild> {
    val resolver = context.contentResolver
    val childrenUri = DocumentsContract.buildChildDocumentsUriUsingTree(treeUri, parentDocumentId)
    val projection = arrayOf(
      DocumentsContract.Document.COLUMN_DOCUMENT_ID,
      DocumentsContract.Document.COLUMN_DISPLAY_NAME,
      DocumentsContract.Document.COLUMN_MIME_TYPE
    )
    val children = mutableListOf<DocumentChild>()

    resolver.query(childrenUri, projection, null, null, null)?.use { cursor ->
      val idColumn = cursor.getColumnIndexOrThrow(DocumentsContract.Document.COLUMN_DOCUMENT_ID)
      val nameColumn = cursor.getColumnIndexOrThrow(DocumentsContract.Document.COLUMN_DISPLAY_NAME)
      val mimeColumn = cursor.getColumnIndexOrThrow(DocumentsContract.Document.COLUMN_MIME_TYPE)

      while (cursor.moveToNext()) {
        children.add(
          DocumentChild(
            documentId = cursor.getString(idColumn),
            displayName = cursor.getString(nameColumn),
            mimeType = cursor.getString(mimeColumn)
          )
        )
      }
    }

    return children
  }

  private fun isDocumentDirectoryEmpty(context: Context, treeUri: Uri, documentId: String): Boolean {
    return listDocumentChildren(context, treeUri, documentId).isEmpty()
  }

  private fun deleteDocumentById(context: Context, treeUri: Uri, documentId: String): Boolean {
    val documentUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, documentId)
    return DocumentsContract.deleteDocument(context.contentResolver, documentUri)
  }

  private fun deleteDocumentByTreeWalk(context: Context, treeContext: TreeDocumentContext): Boolean {
    val root = DocumentFile.fromTreeUri(context, treeContext.treeUri) ?: return false
    val relativePath = relativeDocumentPath(treeContext.documentId, treeContext.treeDocumentId)
      ?: return false
    val parts = relativePath.split('/').filter { it.isNotBlank() }
    if (parts.isEmpty()) return false

    var current = root
    for (part in parts.dropLast(1)) {
      current = current.findFile(part)?.takeIf { it.isDirectory } ?: return false
    }

    return current.findFile(parts.last())?.delete() == true
  }

  private fun relativeDocumentPath(documentId: String, treeDocumentId: String): String? {
    return when {
      documentId == treeDocumentId -> null
      documentId.startsWith("$treeDocumentId/") -> documentId.removePrefix("$treeDocumentId/")
      treeDocumentId.endsWith(":") && documentId.startsWith(treeDocumentId) ->
        documentId.removePrefix(treeDocumentId).trimStart('/')
      else -> null
    }
  }

  private fun isAudioFile(displayName: String, mimeType: String?): Boolean {
    if (mimeType?.startsWith("audio/") == true) {
      return true
    }

    val lowerName = displayName.lowercase()
    return lowerName.endsWith(".m4b") ||
      lowerName.endsWith(".m4a") ||
      lowerName.endsWith(".mp4") ||
      lowerName.endsWith(".mp3") ||
      lowerName.endsWith(".aac") ||
      lowerName.endsWith(".flac") ||
      lowerName.endsWith(".ogg") ||
      lowerName.endsWith(".opus") ||
      lowerName.endsWith(".wav") ||
      lowerName.endsWith(".aax") ||
      lowerName.endsWith(".aaxc")
  }

  private fun writeEmbeddedCover(
    context: Context,
    audioFilePath: String,
    bitmap: android.graphics.Bitmap
  ): String {
    return if (audioFilePath.startsWith("content://")) {
      writeEmbeddedCoverToDocumentTree(context, Uri.parse(audioFilePath), bitmap)
    } else {
      val path = audioFilePath.removePrefix("file://")
      val targetDir = File(path).parentFile
        ?: throw Exception("Could not access parent directory")

      if (!targetDir.exists() || !targetDir.isDirectory) {
        throw Exception("Could not access parent directory")
      }

      if (!targetDir.canWrite()) {
        throw Exception("No write permission for parent directory")
      }

      val embeddedCover = File(targetDir, "EmbeddedCover.jpg")
      if (embeddedCover.exists() && !embeddedCover.delete()) {
        throw Exception("Failed to delete existing EmbeddedCover.jpg")
      }

      embeddedCover.outputStream().use { outputStream ->
        if (!bitmap.compress(android.graphics.Bitmap.CompressFormat.JPEG, 90, outputStream)) {
          throw Exception("Failed to write EmbeddedCover.jpg")
        }
      }

      embeddedCover.absolutePath
    }
  }

  private fun writeEmbeddedCoverToDocumentTree(
    context: Context,
    audioUri: Uri,
    bitmap: android.graphics.Bitmap
  ): String {
    val resolver = context.contentResolver
    val documentId = try {
      DocumentsContract.getDocumentId(audioUri)
    } catch (_: Exception) {
      null
    }

    val treeDocumentId = try {
      DocumentsContract.getTreeDocumentId(audioUri)
    } catch (_: Exception) {
      null
    }

    if (documentId.isNullOrBlank() || treeDocumentId.isNullOrBlank()) {
      throw Exception(
        "Cannot create EmbeddedCover.jpg next to this file because Android only granted access to the file, not its folder."
      )
    }

    val parentDocumentId = if (documentId.contains('/')) {
      documentId.substringBeforeLast('/')
    } else if (documentId != treeDocumentId) {
      treeDocumentId
    } else {
      ""
    }
    if (parentDocumentId.isBlank()) {
      throw Exception("Could not access parent directory")
    }

    deleteDocumentInDirectory(context, audioUri, parentDocumentId, "EmbeddedCover.jpg")

    val parentUri = DocumentsContract.buildDocumentUriUsingTree(audioUri, parentDocumentId)
    val embeddedCoverUri = DocumentsContract.createDocument(
      resolver,
      parentUri,
      "image/jpeg",
      "EmbeddedCover.jpg"
    ) ?: throw Exception("Failed to create EmbeddedCover.jpg")

    resolver.openOutputStream(embeddedCoverUri)?.use { outputStream ->
      if (!bitmap.compress(android.graphics.Bitmap.CompressFormat.JPEG, 90, outputStream)) {
        throw Exception("Failed to write EmbeddedCover.jpg")
      }
    } ?: throw Exception("Failed to open output stream for EmbeddedCover.jpg")

    return embeddedCoverUri.toString()
  }

  private fun deleteDocumentInDirectory(
    context: Context,
    treeUri: Uri,
    parentDocumentId: String,
    displayName: String
  ) {
    val resolver = context.contentResolver
    val childrenUri = DocumentsContract.buildChildDocumentsUriUsingTree(treeUri, parentDocumentId)
    val projection = arrayOf(
      DocumentsContract.Document.COLUMN_DOCUMENT_ID,
      DocumentsContract.Document.COLUMN_DISPLAY_NAME
    )

    resolver.query(childrenUri, projection, null, null, null)?.use { cursor ->
      val idColumn = cursor.getColumnIndexOrThrow(DocumentsContract.Document.COLUMN_DOCUMENT_ID)
      val nameColumn = cursor.getColumnIndexOrThrow(DocumentsContract.Document.COLUMN_DISPLAY_NAME)

      while (cursor.moveToNext()) {
        if (cursor.getString(nameColumn) == displayName) {
          val childDocumentId = cursor.getString(idColumn)
          val childUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, childDocumentId)

          if (!DocumentsContract.deleteDocument(resolver, childUri)) {
            throw Exception("Failed to delete existing $displayName")
          }
        }
      }
    }
  }

  // ============================================================================
  // COMPANION OBJECT
  // ============================================================================

  // Called on the Expo async queue. Use the synchronous setCookie overload so
  // navigation cannot get ahead of the writes. No flush to persistent storage.
  private fun installSignInCookies(cookies: JSONObject) {
    val domain = cookies.getString("domain")
    val url = "https://www.$domain/ap/signin"
    val manager = CookieManager.getInstance()
    manager.setAcceptCookie(true)
    val frc = "frc=${cookies.getString("frc")}"
    val mapMd = "map-md=${cookies.getString("map_md")}"
    val sid = "sid=${cookies.getString("sid")}"
    manager.setCookie(url, "$frc; Domain=.$domain; Path=/ap; Secure")
    manager.setCookie(url, "$mapMd; Domain=.$domain; Path=/ap; Secure")
    manager.setCookie(url, "$sid; Domain=.$domain; Path=/; Secure")

    // The synchronous overload has no return value. Fail before opening Amazon
    // if the WebView rejected a cookie or still holds another device's values.
    val installed = manager.getCookie(url).orEmpty().split(';').map { it.trim() }
    check(installed.containsAll(listOf(frc, mapMd, sid)))
  }

  /** `app_settings/audible_quality`: `standard` unless the user chose `xhe` or `spatial`. */
  private fun audibleQualitySetting(): String {
    val context = appContext.reactContext ?: throw Exception("Context not available")
    val stored = context.getSharedPreferences("app_settings", Context.MODE_PRIVATE)
      .getString(DownloadOrchestrator.AUDIBLE_QUALITY_KEY, null)
    return if (stored == "xhe" || stored == "spatial") stored else DownloadOrchestrator.AUDIBLE_QUALITY_STANDARD
  }

  /** Both cookie preparation and registration use this handset with Rust's app versions. */
  private fun deviceProfile(): JSONObject = JSONObject().apply {
    put("manufacturer", android.os.Build.MANUFACTURER)
    put("model", android.os.Build.MODEL)
    put("product", android.os.Build.PRODUCT)
    put("os_version", android.os.Build.FINGERPRINT)
    put("os_version_number", android.os.Build.VERSION.SDK_INT.toString())
  }

  /** `app_settings/import_plus_titles`: off only when stored as false; unset is on. */
  private fun importPlusTitlesSetting(prefs: android.content.SharedPreferences): Boolean =
    AppSettingValues.importPlusTitles(prefs.all[AppSettingValues.IMPORT_PLUS_TITLES])

  companion object {
    /** Request code for `pickDirectoryNative`'s ACTION_OPEN_DOCUMENT_TREE. */
    private const val PICK_DIRECTORY_REQUEST = 0x5AF7
    private const val SCAN_QR_REQUEST = 0x5AF8

    init {
      try {
        System.loadLibrary("rust_core")
        android.util.Log.i("ExpoRustBridge", "Successfully loaded rust_core library")
      } catch (e: UnsatisfiedLinkError) {
        // Library not found - this is expected in development mode
        // until Rust library is built
        android.util.Log.w("ExpoRustBridge", "Failed to load rust_core library: ${e.message}")
      }
    }

    // All native methods accept a single JSON string parameter
    // Made static so DownloadService can access them
    @JvmStatic external fun nativeGenerateOAuthUrl(paramsJson: String): String
    @JvmStatic external fun nativeAudibleRegistrationStatus(paramsJson: String): String
    @JvmStatic external fun nativeSignInCookies(paramsJson: String): String
    @JvmStatic external fun nativeParseOAuthCallback(paramsJson: String): String
    @JvmStatic external fun nativeExchangeAuthCode(paramsJson: String): String
    @JvmStatic external fun nativeRefreshAccessToken(paramsJson: String): String
    @JvmStatic external fun nativeGetActivationBytes(paramsJson: String): String
    @JvmStatic external fun nativeInitDatabase(paramsJson: String): String
    @JvmStatic external fun nativeSyncLibrary(paramsJson: String): String
    @JvmStatic external fun nativeSyncLibraryPage(paramsJson: String): String
    // Paged-sync bookkeeping, token refresh, Audible library removal
    @JvmStatic external fun nativeBeginPagedSync(paramsJson: String): String
    @JvmStatic external fun nativeMarkAbsentAfterSync(paramsJson: String): String
    @JvmStatic external fun nativeEnsureValidToken(paramsJson: String): String
    @JvmStatic external fun nativeRemoveFromAudibleLibrary(paramsJson: String): String
    // Extra Audible marketplaces of an account
    @JvmStatic external fun nativeProbeMarketplaces(paramsJson: String): String
    @JvmStatic external fun nativeSetAccountMarketplaces(paramsJson: String): String
    // Multi-provider generic dispatchers (crate::providers)
    @JvmStatic external fun nativeProviderLogin(paramsJson: String): String
    @JvmStatic external fun nativeProviderSyncLibraryPage(paramsJson: String): String
    @JvmStatic external fun nativeRefreshClientProfiles(paramsJson: String): String
    // Identity tags of one audio file (crate::tags), for the folder scan
    @JvmStatic external fun nativeReadFileIdentity(paramsJson: String): String
    @JvmStatic external fun nativeWriteFileIdentity(paramsJson: String): String
    @JvmStatic external fun nativeRetagFile(paramsJson: String): String
    @JvmStatic external fun nativeProviderGetDownloadPlan(paramsJson: String): String
    @JvmStatic external fun nativeWidevineDrmLicense(paramsJson: String): String
    @JvmStatic external fun nativeWidevinePlan(paramsJson: String): String
    @JvmStatic external fun nativeWidevineRemux(paramsJson: String): String
    @JvmStatic external fun nativeSyncPodcastEpisodes(paramsJson: String): String
    @JvmStatic external fun nativeGetBooks(paramsJson: String): String
    @JvmStatic external fun nativeGetBookByAsin(paramsJson: String): String
    @JvmStatic external fun nativeGetBookAudioVersions(paramsJson: String): String
    @JvmStatic external fun nativeSearchBooks(paramsJson: String): String
    @JvmStatic external fun nativeGetBooksWithFilters(paramsJson: String): String
    @JvmStatic external fun nativeGetAllSeries(paramsJson: String): String
    @JvmStatic external fun nativeGetAllCategories(paramsJson: String): String
    @JvmStatic external fun nativeDownloadBook(paramsJson: String): String
    @JvmStatic external fun nativeDecryptAAX(paramsJson: String): String
    @JvmStatic external fun nativeValidateActivationBytes(paramsJson: String): String
    @JvmStatic external fun nativeGetSupportedLocales(paramsJson: String): String
    @JvmStatic external fun nativeBuildFilePath(paramsJson: String): String
    @JvmStatic external fun nativeGetCustomerInformation(paramsJson: String): String
    @JvmStatic external fun nativeLogFromRust(paramsJson: String): String
    @JvmStatic external fun nativeExportDatabase(paramsJson: String): String

    // License function (get license without downloading)
    @JvmStatic external fun nativeGetDownloadLicense(paramsJson: String): String

    // Download Manager functions
    @JvmStatic external fun nativeEnqueueDownload(paramsJson: String): String
    @JvmStatic external fun nativeGetDownloadTask(paramsJson: String): String
    @JvmStatic external fun nativeStartPendingDownloads(paramsJson: String): String
    @JvmStatic external fun nativeListDownloadTasks(paramsJson: String): String
    @JvmStatic external fun nativePauseDownload(paramsJson: String): String
    @JvmStatic external fun nativeResumeDownload(paramsJson: String): String
    @JvmStatic external fun nativeCancelDownload(paramsJson: String): String
    @JvmStatic external fun nativeUpdateDownloadTaskStatus(paramsJson: String): String
    @JvmStatic external fun nativeStoreConversionKeys(paramsJson: String): String
    @JvmStatic external fun nativeUpdateDownloadTaskSource(paramsJson: String): String

    // Account functions
    @JvmStatic external fun nativeSaveAccount(paramsJson: String): String
    @JvmStatic external fun nativeGetPrimaryAccount(paramsJson: String): String
    @JvmStatic external fun nativeGetAccount(paramsJson: String): String
    @JvmStatic external fun nativeGetAllAccounts(paramsJson: String): String
    @JvmStatic external fun nativeDeleteAccount(paramsJson: String): String

    // Testing functions
    @JvmStatic external fun nativeClearDownloadState(paramsJson: String): String
    @JvmStatic external fun nativeGetBookFilePath(paramsJson: String): String
    @JvmStatic external fun nativeClearBookDownloadState(paramsJson: String): String
    @JvmStatic external fun nativeSetBookFilePath(paramsJson: String): String
    @JvmStatic external fun nativeRecordServerBook(paramsJson: String): String
    @JvmStatic external fun nativeClearLibrary(paramsJson: String): String

    // LibriVox
    @JvmStatic external fun nativeInsertLibrivoxBook(paramsJson: String): String
  }
}
