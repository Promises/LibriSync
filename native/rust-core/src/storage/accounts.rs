// LibriSync - Audible Library Sync for Mobile
// Copyright (C) 2025 Henning Berge
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.

//! Account storage operations
//!
//! Functions for saving and retrieving account data from SQLite.
//! Accounts are stored as JSON in the database for flexibility.

use crate::error::{LibationError, Result};
use crate::storage::WriteTransaction;
use sqlx::{SqliteConnection, SqlitePool};

// Account ids match regardless of case (Libation 6ca78b04): Libro.fm keys accounts by
// the bare email as typed, so signing in again as "Me@x.com" must find "me@x.com"
// rather than add a second account. Lookups compare with `COLLATE NOCASE` (ASCII case,
// like upstream's comparisons of the ids that occur in practice). A save under another
// spelling updates the stored row and **keeps its spelling**: the id is never renamed,
// because the LibriSync Server keeps exact account ids in its own tables, and a rename
// here would orphan them. Different providers never match.

/// The stored spelling of `account_id`: an exact match first, else a case-variant.
pub async fn resolve_account_id(pool: &SqlitePool, account_id: &str) -> Result<Option<String>> {
    let id: Option<String> = sqlx::query_scalar(
        r#"
        SELECT account_id FROM Accounts
        WHERE account_id = ?1 COLLATE NOCASE
        ORDER BY account_id = ?1 DESC, updated_at DESC, rowid DESC
        LIMIT 1
        "#,
    )
    .bind(account_id)
    .fetch_optional(pool)
    .await?;
    Ok(id)
}

/// Move everything stored under `variant` (a case-variant of `keep`, same provider) to
/// `keep`, then delete the `variant` account row:
/// - `Accounts`: `keep` takes the variant's `decrypt_key` and `additional_marketplaces`
///   when it has none, the earliest
///   `created_at` (so the account keeps its place as "primary"), and `library_scan` off
///   when either spelling had it off (1 is the column default, so 0 is the one value a
///   row can carry that the other lacks);
/// - `BookAccounts`: a book linked under both spellings keeps the link a sync saw last
///   (`last_seen_at`), else `keep`'s;
/// - `LibraryBooks.account`, re-pointed;
/// - `SyncGenerations`: `keep` takes the higher generation, so a sync begun later is
///   still newer than every stamp either spelling left.
///
/// Only migration 13 calls it; saving never merges.
pub(crate) async fn merge_account_into(
    conn: &mut SqliteConnection,
    variant: &str,
    keep: &str,
) -> Result<()> {
    sqlx::query(
        r#"
        UPDATE Accounts SET
            decrypt_key = COALESCE(
                NULLIF(decrypt_key, ''),
                (SELECT NULLIF(v.decrypt_key, '') FROM Accounts v WHERE v.account_id = ?2)),
            created_at = MIN(created_at, COALESCE(
                (SELECT v.created_at FROM Accounts v WHERE v.account_id = ?2), created_at)),
            library_scan = MIN(library_scan, COALESCE(
                (SELECT v.library_scan FROM Accounts v WHERE v.account_id = ?2), library_scan))
        WHERE account_id = ?1
        "#,
    )
    .bind(keep)
    .bind(variant)
    .execute(&mut *conn)
    .await?;

    // Migration 13 merges before migration 15 adds the column on an upgrade from an
    // older schema; there is nothing to carry then.
    let has_extras_column: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('Accounts') WHERE name = 'additional_marketplaces')",
    )
    .fetch_one(&mut *conn)
    .await?;
    if has_extras_column {
        sqlx::query(
            r#"
            UPDATE Accounts SET additional_marketplaces = COALESCE(
                additional_marketplaces,
                (SELECT v.additional_marketplaces FROM Accounts v WHERE v.account_id = ?2))
            WHERE account_id = ?1
            "#,
        )
        .bind(keep)
        .bind(variant)
        .execute(&mut *conn)
        .await?;
    }

    sqlx::query(
        r#"
        DELETE FROM BookAccounts
        WHERE account = ?1
          AND EXISTS (
              SELECT 1 FROM BookAccounts v
              WHERE v.book_id = BookAccounts.book_id AND v.account = ?2
                AND v.last_seen_at IS NOT NULL
                AND (BookAccounts.last_seen_at IS NULL OR v.last_seen_at > BookAccounts.last_seen_at)
          )
        "#,
    )
    .bind(keep)
    .bind(variant)
    .execute(&mut *conn)
    .await?;
    sqlx::query("UPDATE OR IGNORE BookAccounts SET account = ?1 WHERE account = ?2")
        .bind(keep)
        .bind(variant)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM BookAccounts WHERE account = ?")
        .bind(variant)
        .execute(&mut *conn)
        .await?;

    sqlx::query("UPDATE LibraryBooks SET account = ?1 WHERE account = ?2")
        .bind(keep)
        .bind(variant)
        .execute(&mut *conn)
        .await?;

    sqlx::query(
        r#"
        INSERT INTO SyncGenerations (account, generation, started_at)
        SELECT ?1, generation, started_at FROM SyncGenerations WHERE account = ?2
        ON CONFLICT(account) DO UPDATE SET
            generation = MAX(SyncGenerations.generation, excluded.generation)
        "#,
    )
    .bind(keep)
    .bind(variant)
    .execute(&mut *conn)
    .await?;
    sqlx::query("DELETE FROM SyncGenerations WHERE account = ?")
        .bind(variant)
        .execute(&mut *conn)
        .await?;

    sqlx::query("DELETE FROM Accounts WHERE account_id = ?")
        .bind(variant)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// The id a save of `account_id` for `provider` writes to: the stored row of that
/// provider whose id matches regardless of case (the exact spelling first, else the most
/// recently updated), keeping its spelling; `None` when there is none, and the save adds
/// the account under `account_id`. Scoped to the provider, so another provider's account
/// with the same id in other case is never the one updated.
async fn stored_spelling(
    conn: &mut SqliteConnection,
    account_id: &str,
    provider: &str,
) -> Result<Option<String>> {
    let id: Option<String> = sqlx::query_scalar(
        r#"
        SELECT account_id FROM Accounts
        WHERE account_id = ?1 COLLATE NOCASE
          AND COALESCE(provider, 'audible') = ?2
        ORDER BY account_id = ?1 DESC, updated_at DESC, rowid DESC
        LIMIT 1
        "#,
    )
    .bind(account_id)
    .bind(provider)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(id)
}

fn parse_account_json(account_json: &str) -> Result<serde_json::Value> {
    serde_json::from_str(account_json)
        .map_err(|e| LibationError::InvalidInput(format!("Invalid account JSON: {}", e)))
}

/// Provider tag (multi-provider). Defaults to 'audible' for legacy accounts.
fn account_provider(account: &serde_json::Value) -> &str {
    account["provider"].as_str().unwrap_or("audible")
}

/// Save a copy of an account someone held, never undoing a newer save of its sign-in.
///
/// For callers that save the whole account they hold (the Android token and sync workers
/// after `refreshAccessToken`, the UI after a refresh). Two protections:
///
/// - **Another registration is stored**: the stored row has a device serial and the copy
///   carries a different one (or none). The account was signed in again after the copy
///   was read, so the copy holds the *old* registration: the stored identity, tokens
///   included, is kept. Only [`save_account_from_sign_in`] replaces a registration.
/// - **Same registration, newer stored token**: the stored access token expires later
///   than the copy's, so the stored access and refresh tokens are kept: a stale copy
///   can't put an older token over one a concurrent refresh already saved.
///
/// Everything else is saved as given.
pub async fn save_account_keeping_newer_tokens(
    pool: &SqlitePool,
    account_id: &str,
    account_json: &str,
) -> Result<()> {
    let mut incoming = parse_account_json(account_json)?;

    // Compare and write in one immediate transaction: read outside it, a refresh saved
    // between the read and the write would be overwritten by this older copy.
    let mut tx = WriteTransaction::begin(pool).await?;
    let provider = account_provider(&incoming).to_string();
    if let Some(row_id) = stored_spelling(tx.conn(), account_id, &provider).await? {
        let stored_identity: String =
            sqlx::query_scalar("SELECT identity_json FROM Accounts WHERE account_id = ?")
                .bind(&row_id)
                .fetch_one(tx.conn())
                .await?;
        let stored_identity: serde_json::Value =
            serde_json::from_str(&stored_identity).map_err(|e| {
                LibationError::InvalidState(format!("Corrupt identity JSON in database: {}", e))
            })?;
        if registration_was_replaced(&stored_identity, &incoming["identity"]) {
            if let Some(account) = incoming.as_object_mut() {
                account.insert("identity".into(), stored_identity);
            }
            eprintln!(
                "Saving account '{}': kept the stored sign-in, a later registration than the one given",
                crate::text::mask_account_id(account_id)
            );
        } else if stored_tokens_are_newer(&stored_identity, &incoming["identity"]) {
            if let Some(identity) = incoming.get_mut("identity").and_then(|i| i.as_object_mut()) {
                identity.insert("access_token".into(), stored_identity["access_token"].clone());
                identity.insert("refresh_token".into(), stored_identity["refresh_token"].clone());
            }
            eprintln!(
                "Saving account '{}': kept the stored tokens, which are newer than the ones given",
                crate::text::mask_account_id(account_id)
            );
        }
    }
    let written = write_account(tx.conn(), account_id, &incoming).await;
    commit_or_roll_back(tx, written).await
}

/// Save an account the user has just signed in to: its identity replaces the stored one,
/// even when it is another device registration (Sign In Again, or a first sign-in).
///
/// The only save that may change an account's registration; every save of a copy goes
/// through [`save_account_keeping_newer_tokens`], which refuses to.
pub async fn save_account_from_sign_in(
    pool: &SqlitePool,
    account_id: &str,
    account_json: &str,
) -> Result<()> {
    save_account(pool, account_id, account_json).await
}

/// The identity's device serial, when it has a non-empty one.
fn device_serial(identity: &serde_json::Value) -> Option<&str> {
    identity["device_serial_number"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
}

/// The stored row is a device registration (it has a serial) and the copy isn't that
/// one: another serial, or none (a copy read before the account had one).
fn registration_was_replaced(stored: &serde_json::Value, incoming: &serde_json::Value) -> bool {
    device_serial(stored).is_some_and(|stored_serial| device_serial(incoming) != Some(stored_serial))
}

/// Same device serial (non-empty), and the stored access token expires strictly later.
fn stored_tokens_are_newer(stored: &serde_json::Value, incoming: &serde_json::Value) -> bool {
    let expiry = |identity: &serde_json::Value| {
        identity["access_token"]["expires_at"]
            .as_str()
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
    };
    match (device_serial(stored), device_serial(incoming), expiry(stored), expiry(incoming)) {
        (Some(a), Some(b), Some(stored_expiry), Some(incoming_expiry)) => {
            a == b && stored_expiry > incoming_expiry
        }
        _ => false,
    }
}

/// Save or update account in database
///
/// # Arguments
/// * `pool` - Database connection pool
/// * `account_id` - Account identifier (email or username)
/// * `account_json` - Complete account JSON (includes identity, locale, etc.)
///
/// # Returns
/// Success status
pub async fn save_account(pool: &SqlitePool, account_id: &str, account_json: &str) -> Result<()> {
    let account = parse_account_json(account_json)?;
    let mut tx = WriteTransaction::begin(pool).await?;
    let written = write_account(tx.conn(), account_id, &account).await;
    commit_or_roll_back(tx, written).await
}

/// Commit after a successful write; after a failed one, roll back explicitly (dropping the
/// transaction would close its connection instead of handing it back to the pool) and
/// return the write's error.
async fn commit_or_roll_back(tx: WriteTransaction, written: Result<()>) -> Result<()> {
    match written {
        Ok(()) => tx.commit().await,
        Err(e) => {
            let _ = tx.rollback().await;
            Err(e)
        }
    }
}

/// Insert or update the account inside the caller's transaction. An existing account of
/// the same provider whose id differs only in case is updated under its stored spelling
/// (see `stored_spelling`).
///
/// `additional_marketplaces` is never written here, even when the JSON carries it: workers
/// and the UI re-save whole account JSON they read earlier, and a stale copy must not undo
/// a marketplace change. Only [`set_additional_marketplaces`] writes it.
async fn write_account(
    conn: &mut SqliteConnection,
    account_id: &str,
    account: &serde_json::Value,
) -> Result<()> {
    let account_name = account["account_name"].as_str().unwrap_or(account_id);
    let provider = account_provider(account);

    // Locale is optional: Audible accounts carry one; DRM-free providers (Libro.fm)
    // don't. Fall back to "us" so a locale-less account doesn't fail to save.
    let locale_code = account
        .get("locale")
        .or_else(|| account.get("identity").and_then(|identity| identity.get("locale")))
        .and_then(|locale| locale["country_code"].as_str())
        .unwrap_or("us");

    // Extract identity JSON
    let identity_json = account["identity"].to_string();

    // Extract token expiry if available
    let token_expires_at = account["identity"]["access_token"]["expires_at"].as_str();

    let decrypt_key = account["decrypt_key"].as_str();

    let row_id = match stored_spelling(&mut *conn, account_id, provider).await? {
        Some(row_id) => row_id,
        None => {
            // A new Audible row whose home store another account of the same login
            // already scans (as its home, or as an extra) would import that store twice
            // (upstream `AccountsSettings.validate` on add). Only a new row is checked:
            // re-saving an existing one (token refresh, re-sign-in, a worker's save)
            // never is.
            if provider == "audible" {
                if let Some(claimed_by) = claimed_by(&mut *conn, account_id, locale_code).await? {
                    return Err(LibationError::MarketplaceClaimed {
                        marketplace: canonical_marketplace(locale_code)
                            .unwrap_or_else(|| locale_code.to_ascii_lowercase()),
                        claimed_by,
                    });
                }
            }
            account_id.to_string()
        }
    };

    // Insert or replace account
    sqlx::query(
        r#"
        INSERT INTO Accounts (
            account_id,
            account_name,
            locale_code,
            identity_json,
            token_expires_at,
            decrypt_key,
            provider
        ) VALUES (?, ?, ?, ?, ?, ?, ?)
        ON CONFLICT(account_id) DO UPDATE SET
            account_name = excluded.account_name,
            locale_code = excluded.locale_code,
            identity_json = excluded.identity_json,
            token_expires_at = excluded.token_expires_at,
            decrypt_key = excluded.decrypt_key,
            provider = excluded.provider,
            updated_at = CURRENT_TIMESTAMP
        "#,
    )
    .bind(&row_id)
    .bind(account_name)
    .bind(locale_code)
    .bind(&identity_json)
    .bind(token_expires_at)
    .bind(decrypt_key)
    .bind(provider)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Get account from database by account_id
///
/// # Arguments
/// * `pool` - Database connection pool
/// * `account_id` - Account identifier
///
/// # Returns
/// Complete account JSON or None if not found
pub async fn get_account(pool: &SqlitePool, account_id: &str) -> Result<Option<String>> {
    // id, name, locale_code, identity_json, decrypt_key, provider, additional_marketplaces
    type AccountRow = (String, String, String, String, Option<String>, String, Option<String>);
    let row: Option<AccountRow> = sqlx::query_as(
        r#"
        SELECT
            account_id,
            account_name,
            locale_code,
            identity_json,
            decrypt_key,
            COALESCE(provider, 'audible'),
            additional_marketplaces
        FROM Accounts
        WHERE account_id = ?1 COLLATE NOCASE
        ORDER BY account_id = ?1 DESC, updated_at DESC, rowid DESC
        LIMIT 1
        "#,
    )
    .bind(account_id)
    .fetch_optional(pool)
    .await?;

    if let Some((acc_id, acc_name, locale_code, identity_json, decrypt_key, provider, extras)) = row
    {
        // Parse identity JSON from database
        let identity: serde_json::Value = serde_json::from_str(&identity_json).map_err(|e| {
            LibationError::InvalidState(format!("Corrupt identity JSON in database: {}", e))
        })?;

        let locale = identity.get("locale").cloned().unwrap_or_else(|| {
            serde_json::json!({
                "country_code": locale_code
            })
        });

        // Reconstruct account using serde_json (proper serialization). `provider` must
        // round-trip: without it every account reads back as Audible and the UI would
        // hand a Libro.fm account to the Audible sync/refresh path.
        let mut account = serde_json::json!({
            "account_id": acc_id,
            "account_name": acc_name,
            "provider": provider,
            "locale": locale,
            "identity": identity,
            "library_scan": true
        });

        // Add decrypt_key if present
        if let Some(key) = decrypt_key {
            account["decrypt_key"] = serde_json::Value::String(key);
        }

        // Omitted when empty, so an account with one store reads exactly as before.
        let extras = stored_extras(extras.as_deref(), &locale_code);
        if !extras.is_empty() {
            account["additional_marketplaces"] = serde_json::json!(extras);
        }

        // Serialize to string (serde handles escaping correctly)
        Ok(Some(serde_json::to_string(&account)?))
    } else {
        Ok(None)
    }
}

// Multi-marketplace Audible accounts (Libation 72927943 / 5268e0c3,
// `Account.AdditionalLocaleNames`, `AccountsSettings.GetAccountClaimingMarketplace`).
// One device registration reads every store, so the extra stores are only country codes
// on the account (`Accounts.additional_marketplaces`), never credentials.

/// The canonical (lowercase) country code of a marketplace given as a country code or a
/// locale name, any case (`"UK"`, `"united kingdom"` → `"uk"`); `None` when it is no known
/// Audible store. Upstream stores the canonical name so `de` and `germany` can't become two
/// marketplaces (`Account.canonicalize`).
///
/// Storage's stand-in for `api::auth::Locale::canonical_code`, which belongs in `api` and
/// should replace this once it exists.
pub(crate) fn canonical_marketplace(code: &str) -> Option<String> {
    crate::api::auth::Locale::canonical_code(code).map(str::to_string)
}

/// `codes` canonicalised, unknown ones and `home` dropped, first occurrence kept
/// (upstream `SetAdditionalMarketplaces`).
fn canonical_extras<'a>(codes: impl IntoIterator<Item = &'a str>, home: &str) -> Vec<String> {
    let home = canonical_marketplace(home);
    let mut extras: Vec<String> = Vec::new();
    for code in codes.into_iter().filter_map(canonical_marketplace) {
        if Some(&code) != home.as_ref() && !extras.contains(&code) {
            extras.push(code);
        }
    }
    extras
}

/// The stored column, resolved as upstream's `AdditionalLocales` getter does: unknown
/// codes and the home store dropped again, in case the row was written another way.
/// Unparseable JSON reads as none.
fn stored_extras(column: Option<&str>, home: &str) -> Vec<String> {
    let codes: Vec<String> = column
        .and_then(|json| serde_json::from_str(json).ok())
        .unwrap_or_default();
    canonical_extras(codes.iter().map(String::as_str), home)
}

/// The login an Audible account id belongs to: the `user_id` of `${user_id}:${cc}`
/// (the whole id when it has no `:`). Before one account could hold several stores, a
/// second store was a second account of the same login, so claims compare logins.
fn login_of(account_id: &str) -> &str {
    account_id.rsplit_once(':').map_or(account_id, |(login, _)| login)
}

/// Replace the account's extra marketplaces wholesale and return what was stored.
///
/// `codes` are canonicalised; unknown codes, the account's home store and duplicates are
/// dropped (upstream `Account.SetAdditionalMarketplaces`). A store another account of the
/// same login already scans, as home or extra, is refused with
/// [`LibationError::MarketplaceClaimed`] (`error_code() == "marketplace_claimed"`) and
/// nothing is written: two accounts scanning one store would import it twice (upstream
/// `AccountsSettings.validate`). An empty result stores NULL. Only Audible accounts have
/// stores: another provider's account may only be given an empty list.
pub async fn set_additional_marketplaces(
    pool: &SqlitePool,
    account_id: &str,
    codes: &[String],
) -> Result<Vec<String>> {
    let mut tx = WriteTransaction::begin(pool).await?;
    match write_additional_marketplaces(&mut tx, account_id, codes).await {
        Ok(extras) => {
            tx.commit().await?;
            Ok(extras)
        }
        Err(e) => {
            // Roll back explicitly: dropping the transaction would close its connection
            // instead of handing it back to the pool.
            let _ = tx.rollback().await;
            Err(e)
        }
    }
}

async fn write_additional_marketplaces(
    tx: &mut WriteTransaction,
    account_id: &str,
    codes: &[String],
) -> Result<Vec<String>> {
    let row: Option<(String, String, String)> = sqlx::query_as(
        r#"
        SELECT account_id, locale_code, COALESCE(provider, 'audible')
        FROM Accounts
        WHERE account_id = ?1 COLLATE NOCASE
        ORDER BY account_id = ?1 DESC, updated_at DESC, rowid DESC
        LIMIT 1
        "#,
    )
    .bind(account_id)
    .fetch_optional(tx.conn())
    .await?;
    let Some((row_id, home, provider)) = row else {
        return Err(LibationError::AccountNotFound(account_id.to_string()));
    };

    let extras = canonical_extras(codes.iter().map(String::as_str), &home);
    if provider != "audible" && !extras.is_empty() {
        return Err(LibationError::InvalidInput(format!(
            "{provider} accounts have no Audible marketplaces"
        )));
    }
    for code in &extras {
        if let Some(claimed_by) = claimed_by(tx.conn(), &row_id, code).await? {
            return Err(LibationError::MarketplaceClaimed {
                marketplace: code.clone(),
                claimed_by,
            });
        }
    }

    let column = (!extras.is_empty()).then(|| serde_json::json!(extras).to_string());
    sqlx::query(
        r#"
        UPDATE Accounts
        SET additional_marketplaces = ?, updated_at = CURRENT_TIMESTAMP
        WHERE account_id = ?
        "#,
    )
    .bind(column)
    .bind(&row_id)
    .execute(tx.conn())
    .await?;
    Ok(extras)
}

/// The other Audible account of the same login that already scans marketplace `code`
/// (as its home store, or as an extra), if any: the stored id of the oldest such account.
/// `account_id` itself, in any case, never counts, and logins compare regardless of case.
/// `None` for a code that is no known store. Upstream
/// `AccountsSettings.GetAccountClaimingMarketplace`.
pub async fn marketplace_claimed_by(
    pool: &SqlitePool,
    account_id: &str,
    code: &str,
) -> Result<Option<String>> {
    let mut conn = pool.acquire().await?;
    claimed_by(&mut conn, account_id, code).await
}

async fn claimed_by(
    conn: &mut SqliteConnection,
    account_id: &str,
    code: &str,
) -> Result<Option<String>> {
    let Some(code) = canonical_marketplace(code) else {
        return Ok(None);
    };
    let login = login_of(account_id);
    let others: Vec<(String, String, Option<String>)> = sqlx::query_as(
        r#"
        SELECT account_id, locale_code, additional_marketplaces
        FROM Accounts
        WHERE COALESCE(provider, 'audible') = 'audible'
          AND account_id <> ?1 COLLATE NOCASE
        ORDER BY created_at ASC, rowid ASC
        "#,
    )
    .bind(account_id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(others
        .into_iter()
        .find(|(other, home, extras)| {
            login_of(other).eq_ignore_ascii_case(login)
                && (canonical_marketplace(home).as_ref() == Some(&code)
                    || stored_extras(extras.as_deref(), home).contains(&code))
        })
        .map(|(other, _, _)| other))
}

/// Get primary account (first account in database)
///
/// # Arguments
/// * `pool` - Database connection pool
/// * `provider` - Scope to one provider (`"audible"`, `"librofm"`, …), or `None`
///   for the first account of any provider. Callers on a provider-specific path
///   must scope, or "the first account" can be another provider's.
///
/// # Returns
/// Complete account JSON or None if no accounts exist
pub async fn get_primary_account(
    pool: &SqlitePool,
    provider: Option<&str>,
) -> Result<Option<String>> {
    let row: Option<(String,)> = match provider {
        Some(provider) => {
            sqlx::query_as(
                r#"
                SELECT account_id
                FROM Accounts
                WHERE COALESCE(provider, 'audible') = ?
                ORDER BY created_at ASC
                LIMIT 1
                "#,
            )
            .bind(provider)
            .fetch_optional(pool)
            .await?
        }
        None => {
            sqlx::query_as(
                r#"
                SELECT account_id
                FROM Accounts
                ORDER BY created_at ASC
                LIMIT 1
                "#,
            )
            .fetch_optional(pool)
            .await?
        }
    };

    if let Some((account_id,)) = row {
        get_account(pool, &account_id).await
    } else {
        Ok(None)
    }
}

/// Get all accounts in creation order.
///
/// `provider` scopes the result to one provider (`"audible"`, `"librofm"`, …);
/// `None` returns every account. Callers that drive a provider-specific screen
/// must scope, or they will hand another provider's accounts to a sync/refresh
/// path that can't handle them. Rows written before migration 7 default to
/// `audible`, so the COALESCE keeps legacy accounts visible.
pub async fn get_all_accounts(
    pool: &SqlitePool,
    provider: Option<&str>,
) -> Result<Vec<String>> {
    let account_ids: Vec<String> = match provider {
        Some(provider) => {
            sqlx::query_scalar(
                r#"
                SELECT account_id
                FROM Accounts
                WHERE COALESCE(provider, 'audible') = ?
                ORDER BY created_at ASC
                "#,
            )
            .bind(provider)
            .fetch_all(pool)
            .await?
        }
        None => {
            sqlx::query_scalar(
                r#"
                SELECT account_id
                FROM Accounts
                ORDER BY created_at ASC
                "#,
            )
            .fetch_all(pool)
            .await?
        }
    };

    let mut accounts = Vec::with_capacity(account_ids.len());
    for account_id in account_ids {
        if let Some(account) = get_account(pool, &account_id).await? {
            accounts.push(account);
        }
    }

    Ok(accounts)
}

/// Update token expiry timestamp
///
/// # Arguments
/// * `pool` - Database connection pool
/// * `account_id` - Account identifier
/// * `expires_at` - ISO 8601 timestamp
pub async fn update_token_expiry(
    pool: &SqlitePool,
    account_id: &str,
    expires_at: &str,
) -> Result<()> {
    sqlx::query(
        r#"
        UPDATE Accounts
        SET token_expires_at = ?,
            last_token_refresh = CURRENT_TIMESTAMP
        WHERE account_id = ? COLLATE NOCASE
        "#,
    )
    .bind(expires_at)
    .bind(account_id)
    .execute(pool)
    .await?;

    Ok(())
}

/// Update last library sync timestamp
///
/// # Arguments
/// * `pool` - Database connection pool
/// * `account_id` - Account identifier
pub async fn update_last_sync(pool: &SqlitePool, account_id: &str) -> Result<()> {
    sqlx::query(
        r#"
        UPDATE Accounts
        SET last_library_sync = CURRENT_TIMESTAMP
        WHERE account_id = ? COLLATE NOCASE
        "#,
    )
    .bind(account_id)
    .execute(pool)
    .await?;

    Ok(())
}

/// Delete account from database
///
/// # Arguments
/// * `pool` - Database connection pool
/// * `account_id` - Account identifier
pub async fn delete_account(pool: &SqlitePool, account_id: &str) -> Result<()> {
    // The stored spelling: references use it, not necessarily the caller's.
    let account_id = resolve_account_id(pool, account_id)
        .await?
        .unwrap_or_else(|| account_id.to_string());
    let account_id = account_id.as_str();

    sqlx::query("DELETE FROM BookAccounts WHERE account = ?")
        .bind(account_id)
        .execute(pool)
        .await?;

    sqlx::query("DELETE FROM LibraryBooks WHERE account = ?")
        .bind(account_id)
        .execute(pool)
        .await?;

    sqlx::query("DELETE FROM Accounts WHERE account_id = ?")
        .bind(account_id)
        .execute(pool)
        .await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::database::Database;

    #[tokio::test]
    async fn test_save_and_get_account() {
        let db = Database::new_in_memory().await.unwrap();

        let account_json = r#"{
            "account_id": "test@example.com",
            "account_name": "Test Account",
            "locale": {"country_code": "us", "name": "United States", "domain": "audible.com", "with_username": true},
            "identity": {
                "access_token": {"token": "abc123", "expires_at": "2025-01-01T00:00:00Z"},
                "refresh_token": "xyz789",
                "device_serial_number": "ABC123",
                "locale": {"country_code": "us", "name": "United States", "domain": "audible.com", "with_username": true}
            },
            "decrypt_key": "12345678"
        }"#;

        // Save account
        save_account(db.pool(), "test@example.com", account_json)
            .await
            .unwrap();

        // Get account back
        let retrieved = get_account(db.pool(), "test@example.com")
            .await
            .unwrap()
            .expect("Account not found");

        // Verify it contains expected fields
        let retrieved_json: serde_json::Value = serde_json::from_str(&retrieved).unwrap();
        assert_eq!(retrieved_json["account_id"], "test@example.com");
        assert_eq!(retrieved_json["locale"]["country_code"], "us");
        assert_eq!(retrieved_json["locale"]["domain"], "audible.com");
        assert_eq!(retrieved_json["locale"]["with_username"], true);
    }

    #[tokio::test]
    async fn test_get_primary_account() {
        let db = Database::new_in_memory().await.unwrap();

        let account1 = r#"{"account_id": "first@example.com", "account_name": "First", "locale": {"country_code": "us"}, "identity": {"access_token": {"token": "a"},"refresh_token": "b","device_serial_number": "c"}}"#;
        let account2 = r#"{"account_id": "second@example.com", "account_name": "Second", "locale": {"country_code": "uk"}, "identity": {"access_token": {"token": "d"},"refresh_token": "e","device_serial_number": "f"}}"#;

        save_account(db.pool(), "first@example.com", account1)
            .await
            .unwrap();
        save_account(db.pool(), "second@example.com", account2)
            .await
            .unwrap();

        // Primary should be first one created
        let primary = get_primary_account(db.pool(), None).await.unwrap().unwrap();
        let primary_json: serde_json::Value = serde_json::from_str(&primary).unwrap();
        assert_eq!(primary_json["account_id"], "first@example.com");
    }

    #[tokio::test]
    async fn get_all_accounts_scopes_by_provider() {
        let db = Database::new_in_memory().await.unwrap();

        // A pre-multi-provider account: no `provider` field, must read as audible.
        let audible = r#"{"account_id": "a@example.com", "account_name": "Audible",
            "locale": {"country_code": "us"},
            "identity": {"access_token": {"token": "a"},"refresh_token": "b","device_serial_number": "c"}}"#;
        // Libro.fm: provider-tagged, and deliberately locale-less.
        let librofm = r#"{"account_id": "l@example.com", "account_name": "Libro",
            "provider": "librofm", "identity": {"access_token": "tok", "username": "l@example.com"}}"#;

        save_account(db.pool(), "a@example.com", audible).await.unwrap();
        save_account(db.pool(), "l@example.com", librofm).await.unwrap();

        let ids = |accounts: Vec<String>| -> Vec<String> {
            accounts
                .iter()
                .map(|a| {
                    serde_json::from_str::<serde_json::Value>(a).unwrap()["account_id"]
                        .as_str()
                        .unwrap()
                        .to_string()
                })
                .collect()
        };

        assert_eq!(
            ids(get_all_accounts(db.pool(), Some("audible")).await.unwrap()),
            vec!["a@example.com"]
        );
        assert_eq!(
            ids(get_all_accounts(db.pool(), Some("librofm")).await.unwrap()),
            vec!["l@example.com"]
        );
        assert_eq!(get_all_accounts(db.pool(), None).await.unwrap().len(), 2);

        assert_eq!(
            get_primary_account(db.pool(), Some("librofm"))
                .await
                .unwrap()
                .map(|a| serde_json::from_str::<serde_json::Value>(&a).unwrap()["account_id"]
                    .as_str()
                    .unwrap()
                    .to_string()),
            Some("l@example.com".to_string())
        );
    }

    #[tokio::test]
    async fn provider_round_trips_through_get_account() {
        let db = Database::new_in_memory().await.unwrap();

        let librofm = r#"{"account_id": "l@example.com", "account_name": "Libro",
            "provider": "librofm", "identity": {"access_token": "tok"}}"#;
        save_account(db.pool(), "l@example.com", librofm).await.unwrap();

        let back: serde_json::Value =
            serde_json::from_str(&get_account(db.pool(), "l@example.com").await.unwrap().unwrap())
                .unwrap();
        assert_eq!(back["provider"], "librofm");

        // Legacy row with no provider column value still reads as audible.
        let audible = r#"{"account_id": "a@example.com", "account_name": "A",
            "locale": {"country_code": "us"}, "identity": {"access_token": {"token": "t"}}}"#;
        save_account(db.pool(), "a@example.com", audible).await.unwrap();
        let back: serde_json::Value =
            serde_json::from_str(&get_account(db.pool(), "a@example.com").await.unwrap().unwrap())
                .unwrap();
        assert_eq!(back["provider"], "audible");
    }

    fn librofm(id: &str, token: &str) -> String {
        serde_json::json!({
            "account_id": id, "account_name": id, "provider": "librofm",
            "identity": {"access_token": token, "username": id}
        })
        .to_string()
    }

    async fn ids(db: &Database) -> Vec<String> {
        sqlx::query_scalar("SELECT account_id FROM Accounts ORDER BY account_id")
            .fetch_all(db.pool())
            .await
            .unwrap()
    }

    async fn insert_book(db: &Database, asin: &str) -> i64 {
        sqlx::query(
            "INSERT INTO Books (audible_product_id, title, description, length_in_minutes, content_type, locale) \
             VALUES (?, ?, '', 1, 1, 'us')",
        )
        .bind(asin)
        .bind(asin)
        .execute(db.pool())
        .await
        .unwrap()
        .last_insert_rowid()
    }

    async fn link(db: &Database, book_id: i64, account: &str, seen_at: Option<&str>, absent: bool) {
        sqlx::query(
            "INSERT INTO BookAccounts (book_id, account, last_seen_at, absent_from_last_scan) VALUES (?, ?, ?, ?)",
        )
        .bind(book_id)
        .bind(account)
        .bind(seen_at)
        .bind(absent)
        .execute(db.pool())
        .await
        .unwrap();
    }

    async fn links(db: &Database) -> Vec<(i64, String, bool)> {
        sqlx::query_as("SELECT book_id, account, absent_from_last_scan FROM BookAccounts ORDER BY book_id, account")
            .fetch_all(db.pool())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn signing_in_again_with_other_case_updates_the_one_account_under_its_stored_id() {
        let db = Database::new_in_memory().await.unwrap();
        save_account(db.pool(), "me@example.com", &librofm("me@example.com", "old")).await.unwrap();
        let book = insert_book(&db, "9780000000001").await;
        link(&db, book, "me@example.com", None, false).await;

        save_account(db.pool(), "Me@Example.com", &librofm("Me@Example.com", "new")).await.unwrap();

        // The id is never renamed: the server keeps exact ids in its own tables.
        assert_eq!(ids(&db).await, ["me@example.com"], "no second account, no rename");
        assert_eq!(links(&db).await, [(book, "me@example.com".to_string(), false)]);

        // Every lookup finds it in any case, with the new tokens.
        for spelling in ["me@example.com", "ME@EXAMPLE.COM", "Me@Example.com"] {
            let found = get_account(db.pool(), spelling).await.unwrap().expect(spelling);
            let found: serde_json::Value = serde_json::from_str(&found).unwrap();
            assert_eq!(found["account_id"], "me@example.com");
            assert_eq!(found["identity"]["access_token"], "new");
            assert_eq!(
                resolve_account_id(db.pool(), spelling).await.unwrap().as_deref(),
                Some("me@example.com")
            );
        }
        update_last_sync(db.pool(), "ME@example.com").await.unwrap();
        let synced: Option<String> =
            sqlx::query_scalar("SELECT last_library_sync FROM Accounts").fetch_one(db.pool()).await.unwrap();
        assert!(synced.is_some());

        // The token-keeping save matches the same way.
        save_account_keeping_newer_tokens(db.pool(), "ME@EXAMPLE.COM", &librofm("ME@EXAMPLE.COM", "third"))
            .await
            .unwrap();
        assert_eq!(ids(&db).await, ["me@example.com"]);
        assert!(get_account(db.pool(), "me@example.com").await.unwrap().unwrap().contains("\"third\""));

        delete_account(db.pool(), "me@EXAMPLE.com").await.unwrap();
        assert!(ids(&db).await.is_empty());
        assert!(links(&db).await.is_empty(), "the stored spelling's links went with it");
    }

    /// A case-variant of another provider is never the row a save updates, even when the
    /// id matches it exactly in other case.
    #[tokio::test]
    async fn a_save_never_updates_another_providers_case_variant() {
        let db = Database::new_in_memory().await.unwrap();
        save_account(db.pool(), "Me@x.com", &librofm("Me@x.com", "libro")).await.unwrap();
        let chirp = serde_json::json!({
            "account_id": "me@x.com", "account_name": "C", "provider": "chirp",
            "identity": {"access_token": "chirp"}
        })
        .to_string();
        save_account(db.pool(), "me@x.com", &chirp).await.unwrap();
        save_account(db.pool(), "ME@X.COM", &chirp).await.unwrap();

        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT account_id, provider FROM Accounts ORDER BY account_id")
                .fetch_all(db.pool())
                .await
                .unwrap();
        assert_eq!(
            rows,
            [
                ("Me@x.com".to_string(), "librofm".to_string()),
                ("me@x.com".to_string(), "chirp".to_string()),
            ]
        );
    }

    #[tokio::test]
    async fn case_variants_of_different_providers_stay_apart() {
        let db = Database::new_in_memory().await.unwrap();
        save_account(db.pool(), "shared@example.com", &librofm("shared@example.com", "a")).await.unwrap();
        let audible = r#"{"account_id":"Shared@example.com","account_name":"A","locale":{"country_code":"us"},
            "identity":{"access_token":{"token":"t"},"refresh_token":"r","device_serial_number":"s"}}"#;
        save_account(db.pool(), "Shared@example.com", audible).await.unwrap();
        assert_eq!(ids(&db).await, ["Shared@example.com", "shared@example.com"]);

        // An exact spelling wins the lookup.
        let found: serde_json::Value = serde_json::from_str(
            &get_account(db.pool(), "shared@example.com").await.unwrap().unwrap(),
        )
        .unwrap();
        assert_eq!(found["provider"], "librofm");
    }

    #[tokio::test]
    async fn a_stale_copy_keeps_the_newer_stored_tokens_but_saves_the_rest() {
        let db = Database::new_in_memory().await.unwrap();
        let account = |token: &str, expires: &str, serial: &str, name: &str| {
            serde_json::json!({
                "account_id": "acct:us", "account_name": name, "locale": {"country_code": "us"},
                "identity": {"access_token": {"token": token, "expires_at": expires},
                             "refresh_token": format!("refresh-{token}"),
                             "device_serial_number": serial}
            })
            .to_string()
        };
        save_account(db.pool(), "acct:us", &account("newer", "2030-01-01T12:00:00Z", "dev1", "Old name"))
            .await
            .unwrap();

        save_account_keeping_newer_tokens(
            db.pool(),
            "acct:us",
            &account("older", "2030-01-01T11:00:00.000Z", "dev1", "New name"),
        )
        .await
        .unwrap();
        let row: serde_json::Value =
            serde_json::from_str(&get_account(db.pool(), "acct:us").await.unwrap().unwrap()).unwrap();
        assert_eq!(row["identity"]["access_token"]["token"], "newer");
        assert_eq!(row["identity"]["refresh_token"], "refresh-newer");
        assert_eq!(row["account_name"], "New name");

        // A later token of the same registration is saved as given.
        save_account_keeping_newer_tokens(
            db.pool(),
            "acct:us",
            &account("later", "2030-01-01T13:00:00Z", "dev1", "N"),
        )
        .await
        .unwrap();
        assert!(get_account(db.pool(), "acct:us").await.unwrap().unwrap().contains("\"later\""));
    }

    fn registered(token: &str, expires: &str, serial: Option<&str>, name: &str) -> String {
        let mut identity = serde_json::json!({
            "access_token": {"token": token, "expires_at": expires},
            "refresh_token": format!("refresh-{token}"),
        });
        if let Some(serial) = serial {
            identity["device_serial_number"] = serial.into();
        }
        serde_json::json!({
            "account_id": "acct:us", "account_name": name, "locale": {"country_code": "us"},
            "identity": identity,
        })
        .to_string()
    }

    async fn stored(db: &Database) -> serde_json::Value {
        serde_json::from_str(&get_account(db.pool(), "acct:us").await.unwrap().unwrap()).unwrap()
    }

    /// A worker read the account before Sign In Again and saves its copy afterwards: the
    /// copy is the old registration, even with a later-expiring token, and must not undo
    /// the sign-in. The rest of the copy is still saved.
    #[tokio::test]
    async fn a_copy_of_an_older_registration_keeps_the_stored_sign_in() {
        let db = Database::new_in_memory().await.unwrap();
        save_account_from_sign_in(
            db.pool(),
            "acct:us",
            &registered("signed-in", "2030-01-01T10:00:00Z", Some("new-dev"), "Old name"),
        )
        .await
        .unwrap();

        save_account_keeping_newer_tokens(
            db.pool(),
            "acct:us",
            &registered("stale", "2030-01-01T12:00:00Z", Some("old-dev"), "New name"),
        )
        .await
        .unwrap();
        let row = stored(&db).await;
        assert_eq!(row["identity"]["device_serial_number"], "new-dev");
        assert_eq!(row["identity"]["access_token"]["token"], "signed-in");
        assert_eq!(row["identity"]["refresh_token"], "refresh-signed-in");
        assert_eq!(row["account_name"], "New name");

        // A copy from before the account had a registration at all is refused the same way.
        save_account_keeping_newer_tokens(
            db.pool(),
            "acct:us",
            &registered("legacy", "2030-01-01T12:00:00Z", None, "N"),
        )
        .await
        .unwrap();
        assert_eq!(stored(&db).await["identity"]["access_token"]["token"], "signed-in");
    }

    /// Signing in again replaces the registration, whatever its token expiry.
    #[tokio::test]
    async fn a_sign_in_replaces_the_stored_registration() {
        let db = Database::new_in_memory().await.unwrap();
        save_account(
            db.pool(),
            "acct:us",
            &registered("old", "2030-01-01T12:00:00Z", Some("old-dev"), "A"),
        )
        .await
        .unwrap();

        save_account_from_sign_in(
            db.pool(),
            "acct:us",
            &registered("resigned", "2030-01-01T10:00:00Z", Some("new-dev"), "A"),
        )
        .await
        .unwrap();
        let row = stored(&db).await;
        assert_eq!(row["identity"]["device_serial_number"], "new-dev");
        assert_eq!(row["identity"]["access_token"]["token"], "resigned");

        // And a legacy row without a serial takes a copy as given: nothing to protect.
        let db = Database::new_in_memory().await.unwrap();
        save_account(db.pool(), "acct:us", &registered("legacy", "2030-01-01T12:00:00Z", None, "A"))
            .await
            .unwrap();
        save_account_keeping_newer_tokens(
            db.pool(),
            "acct:us",
            &registered("copy", "2030-01-01T10:00:00Z", Some("dev"), "A"),
        )
        .await
        .unwrap();
        assert_eq!(stored(&db).await["identity"]["access_token"]["token"], "copy");
    }

    #[tokio::test]
    async fn merging_keeps_the_link_a_sync_saw_last() {
        let db = Database::new_in_memory().await.unwrap();
        save_account(db.pool(), "keep@x.com", &librofm("keep@x.com", "k")).await.unwrap();
        // Bypass save_account: a duplicate as an older build could have written it.
        sqlx::query(
            "INSERT INTO Accounts (account_id, account_name, locale_code, identity_json, provider) \
             VALUES ('KEEP@x.com', 'K', 'us', '{}', 'librofm')",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let both_newer_variant = insert_book(&db, "B1").await;
        let both_newer_keep = insert_book(&db, "B2").await;
        let variant_only = insert_book(&db, "B3").await;
        link(&db, both_newer_variant, "keep@x.com", Some("2026-01-01 00:00:00.000"), true).await;
        link(&db, both_newer_variant, "KEEP@x.com", Some("2026-02-01 00:00:00.000"), false).await;
        link(&db, both_newer_keep, "keep@x.com", Some("2026-03-01 00:00:00.000"), false).await;
        link(&db, both_newer_keep, "KEEP@x.com", Some("2026-02-01 00:00:00.000"), true).await;
        link(&db, variant_only, "KEEP@x.com", None, false).await;

        let mut tx = WriteTransaction::begin(db.pool()).await.unwrap();
        merge_account_into(tx.conn(), "KEEP@x.com", "keep@x.com").await.unwrap();
        tx.commit().await.unwrap();

        assert_eq!(ids(&db).await, ["keep@x.com"]);
        assert_eq!(
            links(&db).await,
            [
                (both_newer_variant, "keep@x.com".to_string(), false),
                (both_newer_keep, "keep@x.com".to_string(), false),
                (variant_only, "keep@x.com".to_string(), false),
            ]
        );
    }

    /// The stored row is read inside the write transaction: a refresh that is mid-save
    /// when a stale copy arrives is waited for, and its newer token kept.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stale_copy_waits_for_a_concurrent_save_and_keeps_its_newer_token() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::new(dir.path().join("accounts.db")).await.unwrap();
        let account = |token: &str, expires: &str| {
            serde_json::json!({
                "account_id": "acct:us", "account_name": "A", "locale": {"country_code": "us"},
                "identity": {"access_token": {"token": token, "expires_at": expires},
                             "refresh_token": format!("refresh-{token}"),
                             "device_serial_number": "dev1"}
            })
            .to_string()
        };
        save_account(db.pool(), "acct:us", &account("first", "2030-01-01T10:00:00Z"))
            .await
            .unwrap();

        // A concurrent refresh has written its newer token but not yet committed.
        let mut refresh = WriteTransaction::begin(db.pool()).await.unwrap();
        write_account(
            refresh.conn(),
            "acct:us",
            &serde_json::from_str(&account("newest", "2030-01-01T12:00:00Z")).unwrap(),
        )
        .await
        .unwrap();

        // A worker saves its stale copy, newer than what is committed, older than the
        // refresh's.
        let pool = db.pool().clone();
        let stale = account("stale", "2030-01-01T11:00:00Z");
        let worker = tokio::spawn(async move {
            save_account_keeping_newer_tokens(&pool, "acct:us", &stale).await
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!worker.is_finished(), "the stale save waits for the refresh");
        refresh.commit().await.unwrap();
        worker.await.unwrap().unwrap();

        let row: serde_json::Value =
            serde_json::from_str(&get_account(db.pool(), "acct:us").await.unwrap().unwrap()).unwrap();
        assert_eq!(row["identity"]["access_token"]["token"], "newest");
        assert_eq!(row["identity"]["refresh_token"], "refresh-newest");
    }

    #[tokio::test]
    async fn merging_carries_over_what_the_kept_row_lacks() {
        let db = Database::new_in_memory().await.unwrap();
        let insert = |id: &str, decrypt_key: Option<&str>, scan: i64, created: &str| {
            sqlx::query(
                "INSERT INTO Accounts (account_id, account_name, locale_code, identity_json, provider, \
                 decrypt_key, library_scan, created_at) VALUES (?, ?, 'us', '{}', 'audible', ?, ?, ?)",
            )
            .bind(id.to_string())
            .bind(id.to_string())
            .bind(decrypt_key.map(str::to_string))
            .bind(scan)
            .bind(created.to_string())
        };
        insert("keep@x.com", None, 1, "2026-05-01 00:00:00").execute(db.pool()).await.unwrap();
        insert("KEEP@x.com", Some("1a2b3c4d"), 0, "2025-01-01 00:00:00")
            .execute(db.pool())
            .await
            .unwrap();
        insert("has@x.com", Some("aaaaaaaa"), 1, "2025-01-01 00:00:00").execute(db.pool()).await.unwrap();
        insert("HAS@x.com", Some("bbbbbbbb"), 1, "2026-01-01 00:00:00").execute(db.pool()).await.unwrap();

        let mut tx = WriteTransaction::begin(db.pool()).await.unwrap();
        merge_account_into(tx.conn(), "KEEP@x.com", "keep@x.com").await.unwrap();
        merge_account_into(tx.conn(), "HAS@x.com", "has@x.com").await.unwrap();
        tx.commit().await.unwrap();

        let rows: Vec<(String, Option<String>, i64, String)> = sqlx::query_as(
            "SELECT account_id, decrypt_key, library_scan, created_at FROM Accounts ORDER BY account_id",
        )
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert_eq!(
            rows,
            [
                ("has@x.com".into(), Some("aaaaaaaa".into()), 1, "2025-01-01 00:00:00".into()),
                ("keep@x.com".into(), Some("1a2b3c4d".into()), 0, "2025-01-01 00:00:00".into()),
            ]
        );
    }

    fn audible(id: &str, cc: &str) -> String {
        serde_json::json!({
            "account_id": id, "account_name": id, "provider": "audible",
            "locale": {"country_code": cc},
            "identity": {"access_token": {"token": "t", "expires_at": "2030-01-01T00:00:00Z"},
                         "refresh_token": "r", "device_serial_number": "s"}
        })
        .to_string()
    }

    fn codes(codes: &[&str]) -> Vec<String> {
        codes.iter().map(|c| c.to_string()).collect()
    }

    async fn extras_of(db: &Database, id: &str) -> serde_json::Value {
        let account: serde_json::Value =
            serde_json::from_str(&get_account(db.pool(), id).await.unwrap().unwrap()).unwrap();
        account["additional_marketplaces"].clone()
    }

    async fn extras_column(db: &Database) -> Option<String> {
        sqlx::query_scalar("SELECT additional_marketplaces FROM Accounts")
            .fetch_one(db.pool())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn extras_are_canonicalised_without_home_unknowns_or_duplicates() {
        let db = Database::new_in_memory().await.unwrap();
        save_account(db.pool(), "amzn1.u:us", &audible("amzn1.u:us", "us")).await.unwrap();
        assert_eq!(extras_of(&db, "amzn1.u:us").await, serde_json::Value::Null, "omitted when none");

        let stored = set_additional_marketplaces(
            db.pool(),
            "amzn1.u:us",
            &codes(&[" UK ", "us", "germany", "united kingdom", "xx", "", "DE"]),
        )
        .await
        .unwrap();
        assert_eq!(stored, ["uk", "de"]);
        assert_eq!(extras_of(&db, "amzn1.u:us").await, serde_json::json!(["uk", "de"]));
        assert_eq!(extras_column(&db).await.as_deref(), Some(r#"["uk","de"]"#));

        // Wholesale replace; an empty result stores NULL and the key disappears again.
        assert!(set_additional_marketplaces(db.pool(), "amzn1.u:us", &codes(&["US"]))
            .await
            .unwrap()
            .is_empty());
        assert_eq!(extras_column(&db).await, None);
        assert_eq!(extras_of(&db, "amzn1.u:us").await, serde_json::Value::Null);

        // A row written some other way still reads without its home store or junk.
        sqlx::query(r#"UPDATE Accounts SET additional_marketplaces = '["us","FR","zz","fr"]'"#)
            .execute(db.pool())
            .await
            .unwrap();
        assert_eq!(extras_of(&db, "amzn1.u:us").await, serde_json::json!(["fr"]));
    }

    #[tokio::test]
    async fn setting_extras_matches_the_account_regardless_of_case() {
        let db = Database::new_in_memory().await.unwrap();
        save_account(db.pool(), "amzn1.User:us", &audible("amzn1.User:us", "us")).await.unwrap();
        assert_eq!(
            set_additional_marketplaces(db.pool(), "AMZN1.USER:US", &codes(&["uk"])).await.unwrap(),
            ["uk"]
        );
        assert_eq!(extras_of(&db, "amzn1.user:us").await, serde_json::json!(["uk"]));
        assert_eq!(ids(&db).await, ["amzn1.User:us"]);

        let missing = set_additional_marketplaces(db.pool(), "nobody:us", &codes(&["uk"])).await;
        assert!(matches!(missing, Err(LibationError::AccountNotFound(_))));
    }

    #[tokio::test]
    async fn only_audible_accounts_take_extras() {
        let db = Database::new_in_memory().await.unwrap();
        save_account(db.pool(), "l@x.com", &librofm("l@x.com", "t")).await.unwrap();
        let refused = set_additional_marketplaces(db.pool(), "l@x.com", &codes(&["uk"])).await;
        assert_eq!(refused.unwrap_err().error_code(), "invalid_input");
        assert!(set_additional_marketplaces(db.pool(), "l@x.com", &[]).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn saving_the_account_never_touches_its_extras() {
        let db = Database::new_in_memory().await.unwrap();
        save_account(db.pool(), "amzn1.u:us", &audible("amzn1.u:us", "us")).await.unwrap();
        set_additional_marketplaces(db.pool(), "amzn1.u:us", &codes(&["uk", "de"])).await.unwrap();

        // A copy read before the change (no extras), and copies carrying other extras.
        save_account(db.pool(), "amzn1.u:us", &audible("amzn1.u:us", "us")).await.unwrap();
        let mut other: serde_json::Value =
            serde_json::from_str(&audible("amzn1.u:us", "us")).unwrap();
        other["additional_marketplaces"] = serde_json::json!(["fr"]);
        save_account(db.pool(), "amzn1.u:us", &other.to_string()).await.unwrap();
        save_account_keeping_newer_tokens(db.pool(), "AMZN1.U:US", &other.to_string())
            .await
            .unwrap();
        assert_eq!(extras_of(&db, "amzn1.u:us").await, serde_json::json!(["uk", "de"]));

        // The JSON get_account returns saves back unchanged.
        let read = get_account(db.pool(), "amzn1.u:us").await.unwrap().unwrap();
        save_account(db.pool(), "amzn1.u:us", &read).await.unwrap();
        assert_eq!(extras_of(&db, "amzn1.u:us").await, serde_json::json!(["uk", "de"]));
    }

    /// Adding a row whose home store another row of the same login scans as an extra is
    /// refused (upstream `validate` on add); re-saving an existing row never is, even when
    /// the claim conflicts, so a token refresh or re-sign-in can't start failing.
    #[tokio::test]
    async fn a_new_account_for_a_claimed_store_is_refused_but_a_resave_never_is() {
        let db = Database::new_in_memory().await.unwrap();
        save_account(db.pool(), "amzn1.u:us", &audible("amzn1.u:us", "us")).await.unwrap();
        set_additional_marketplaces(db.pool(), "amzn1.u:us", &codes(&["uk"])).await.unwrap();

        let refused =
            save_account(db.pool(), "amzn1.u:uk", &audible("amzn1.u:uk", "uk")).await.unwrap_err();
        assert_eq!(refused.error_code(), "marketplace_claimed");
        assert!(matches!(
            &refused,
            LibationError::MarketplaceClaimed { marketplace, claimed_by }
                if marketplace == "uk" && claimed_by == "amzn1.u:us"
        ));
        assert!(get_account(db.pool(), "amzn1.u:uk").await.unwrap().is_none(), "nothing written");
        let refused = save_account_keeping_newer_tokens(
            db.pool(),
            "AMZN1.U:uk",
            &audible("AMZN1.U:uk", "uk"),
        )
        .await
        .unwrap_err();
        assert_eq!(refused.error_code(), "marketplace_claimed");

        // Another login, another provider, and the claiming row itself all save.
        save_account(db.pool(), "amzn1.other:uk", &audible("amzn1.other:uk", "uk")).await.unwrap();
        save_account(db.pool(), "amzn1.u:uk", &librofm("amzn1.u:uk", "t")).await.unwrap();
        save_account(db.pool(), "AMZN1.U:US", &audible("AMZN1.U:US", "us")).await.unwrap();
        save_account_keeping_newer_tokens(db.pool(), "amzn1.u:us", &audible("amzn1.u:us", "us"))
            .await
            .unwrap();
        assert_eq!(extras_of(&db, "amzn1.u:us").await, serde_json::json!(["uk"]));

        // A row that exists already is re-saved even if its store is claimed since (rows
        // from before the check, or two rows racing): never refused.
        sqlx::query(
            "INSERT INTO Accounts (account_id, account_name, locale_code, identity_json, provider) \
             VALUES ('amzn1.u:de', 'old', 'de', '{}', 'audible')",
        )
        .execute(db.pool())
        .await
        .unwrap();
        sqlx::query("UPDATE Accounts SET additional_marketplaces = '[\"uk\",\"de\"]' WHERE account_id = 'amzn1.u:us'")
            .execute(db.pool())
            .await
            .unwrap();
        save_account(db.pool(), "amzn1.u:de", &audible("amzn1.u:de", "de")).await.unwrap();
    }

    #[tokio::test]
    async fn a_store_scanned_by_another_account_of_the_login_is_refused() {
        let db = Database::new_in_memory().await.unwrap();
        // One login signed in twice, the pre-multi-marketplace way to read a second store.
        save_account(db.pool(), "amzn1.u:us", &audible("amzn1.u:us", "us")).await.unwrap();
        save_account(db.pool(), "amzn1.u:uk", &audible("amzn1.u:uk", "uk")).await.unwrap();
        // Another login is never a claim, nor is another provider's account.
        save_account(db.pool(), "amzn1.other:de", &audible("amzn1.other:de", "de")).await.unwrap();
        save_account(db.pool(), "amzn1.u:fr", &librofm("amzn1.u:fr", "t")).await.unwrap();

        // uk is the other row's home store; the login compares regardless of case.
        assert_eq!(
            marketplace_claimed_by(db.pool(), "AMZN1.U:us", "United Kingdom")
                .await
                .unwrap()
                .as_deref(),
            Some("amzn1.u:uk")
        );
        let refused = set_additional_marketplaces(db.pool(), "amzn1.u:us", &codes(&["de", "uk"]))
            .await
            .unwrap_err();
        assert_eq!(refused.error_code(), "marketplace_claimed");
        assert!(matches!(
            &refused,
            LibationError::MarketplaceClaimed { marketplace, claimed_by }
                if marketplace == "uk" && claimed_by == "amzn1.u:uk"
        ));
        assert_eq!(extras_of(&db, "amzn1.u:us").await, serde_json::Value::Null, "nothing written");

        // An extra claims as surely as a home store does.
        assert_eq!(
            set_additional_marketplaces(db.pool(), "amzn1.u:us", &codes(&["de", "fr"]))
                .await
                .unwrap(),
            ["de", "fr"]
        );
        assert_eq!(
            marketplace_claimed_by(db.pool(), "amzn1.u:uk", "DE").await.unwrap().as_deref(),
            Some("amzn1.u:us")
        );
        let refused = set_additional_marketplaces(db.pool(), "amzn1.u:uk", &codes(&["fr"])).await;
        assert_eq!(refused.unwrap_err().error_code(), "marketplace_claimed");

        // An account never claims against itself; unknown and unheld codes are unclaimed.
        assert_eq!(marketplace_claimed_by(db.pool(), "amzn1.u:us", "us").await.unwrap(), None);
        assert_eq!(marketplace_claimed_by(db.pool(), "amzn1.u:us", "de").await.unwrap(), None);
        assert_eq!(marketplace_claimed_by(db.pool(), "amzn1.u:uk", "xx").await.unwrap(), None);
        assert_eq!(marketplace_claimed_by(db.pool(), "amzn1.u:uk", "it").await.unwrap(), None);
    }

    #[tokio::test]
    async fn merging_carries_extras_when_the_kept_row_has_none() {
        let db = Database::new_in_memory().await.unwrap();
        let insert = |id: &str, extras: Option<&str>| {
            sqlx::query(
                "INSERT INTO Accounts (account_id, account_name, locale_code, identity_json, provider, \
                 additional_marketplaces) VALUES (?, ?, 'us', '{}', 'audible', ?)",
            )
            .bind(id.to_string())
            .bind(id.to_string())
            .bind(extras.map(str::to_string))
        };
        insert("keep:us", None).execute(db.pool()).await.unwrap();
        insert("KEEP:us", Some(r#"["uk"]"#)).execute(db.pool()).await.unwrap();
        insert("has:us", Some(r#"["de"]"#)).execute(db.pool()).await.unwrap();
        insert("HAS:us", Some(r#"["fr"]"#)).execute(db.pool()).await.unwrap();

        let mut tx = WriteTransaction::begin(db.pool()).await.unwrap();
        merge_account_into(tx.conn(), "KEEP:us", "keep:us").await.unwrap();
        merge_account_into(tx.conn(), "HAS:us", "has:us").await.unwrap();
        tx.commit().await.unwrap();

        let rows: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT account_id, additional_marketplaces FROM Accounts ORDER BY account_id",
        )
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert_eq!(
            rows,
            [
                ("has:us".into(), Some(r#"["de"]"#.into())),
                ("keep:us".into(), Some(r#"["uk"]"#.into())),
            ]
        );
    }

    /// On an upgrade, migration 13 merges before migration 15 has added the column.
    #[tokio::test]
    async fn merging_works_before_the_extras_column_exists() {
        let db = Database::new_in_memory().await.unwrap();
        sqlx::query("ALTER TABLE Accounts DROP COLUMN additional_marketplaces")
            .execute(db.pool())
            .await
            .unwrap();
        for id in ["v:us", "V:us"] {
            sqlx::query(
                "INSERT INTO Accounts (account_id, account_name, locale_code, identity_json) \
                 VALUES (?, ?, 'us', '{}')",
            )
            .bind(id)
            .bind(id)
            .execute(db.pool())
            .await
            .unwrap();
        }
        sqlx::query("DELETE FROM _migrations WHERE id IN (13, 15)")
            .execute(db.pool())
            .await
            .unwrap();
        crate::storage::migrations::run_migrations(db.pool()).await.unwrap();
        assert_eq!(ids(&db).await.len(), 1, "merged");
        assert_eq!(extras_column(&db).await, None, "column added afterwards, NULL");
    }
}
