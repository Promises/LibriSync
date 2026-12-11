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
/// - `Accounts`: `keep` takes the variant's `decrypt_key` when it has none, the earliest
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

/// Save an account, keeping the stored tokens when they are newer.
///
/// For callers that refresh a token and then save the whole account they hold (the
/// Android token and sync workers after `refreshAccessToken`). If the stored row is the
/// same device registration and its access token expires later than the one being saved,
/// the stored access and refresh tokens are kept: a stale copy can't put an older token
/// over one a concurrent refresh already saved. Everything else is saved as given.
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
        if stored_tokens_are_newer(&stored_identity, &incoming["identity"]) {
            if let Some(identity) = incoming.get_mut("identity").and_then(|i| i.as_object_mut()) {
                identity.insert("access_token".into(), stored_identity["access_token"].clone());
                identity.insert("refresh_token".into(), stored_identity["refresh_token"].clone());
            }
            eprintln!(
                "Saving account '{account_id}': kept the stored tokens, which are newer than the ones given"
            );
        }
    }
    write_account(tx.conn(), account_id, &incoming).await?;
    tx.commit().await
}

/// Same device serial (non-empty), and the stored access token expires strictly later.
fn stored_tokens_are_newer(stored: &serde_json::Value, incoming: &serde_json::Value) -> bool {
    let serial = |identity: &serde_json::Value| {
        identity["device_serial_number"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
    };
    let expiry = |identity: &serde_json::Value| {
        identity["access_token"]["expires_at"]
            .as_str()
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
    };
    match (serial(stored), serial(incoming), expiry(stored), expiry(incoming)) {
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
    write_account(tx.conn(), account_id, &account).await?;
    tx.commit().await
}

/// Insert or update the account inside the caller's transaction. An existing account of
/// the same provider whose id differs only in case is updated under its stored spelling
/// (see `stored_spelling`).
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

    let row_id = stored_spelling(&mut *conn, account_id, provider)
        .await?
        .unwrap_or_else(|| account_id.to_string());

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
    let row: Option<(String, String, String, String, Option<String>, String)> = sqlx::query_as(
        r#"
        SELECT
            account_id,
            account_name,
            locale_code,
            identity_json,
            decrypt_key,
            COALESCE(provider, 'audible')
        FROM Accounts
        WHERE account_id = ?1 COLLATE NOCASE
        ORDER BY account_id = ?1 DESC, updated_at DESC, rowid DESC
        LIMIT 1
        "#,
    )
    .bind(account_id)
    .fetch_optional(pool)
    .await?;

    if let Some((acc_id, acc_name, locale_code, identity_json, decrypt_key, provider)) = row {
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

        // Serialize to string (serde handles escaping correctly)
        Ok(Some(serde_json::to_string(&account)?))
    } else {
        Ok(None)
    }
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

        // A later token, or another device's (a new sign-in), is saved as given.
        save_account_keeping_newer_tokens(
            db.pool(),
            "acct:us",
            &account("later", "2030-01-01T13:00:00Z", "dev1", "N"),
        )
        .await
        .unwrap();
        assert!(get_account(db.pool(), "acct:us").await.unwrap().unwrap().contains("\"later\""));
        save_account_keeping_newer_tokens(
            db.pool(),
            "acct:us",
            &account("resigned", "2030-01-01T10:00:00Z", "dev2", "N"),
        )
        .await
        .unwrap();
        assert!(get_account(db.pool(), "acct:us").await.unwrap().unwrap().contains("\"resigned\""));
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
}
