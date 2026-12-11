// LibriSync - Audible Library Sync for Mobile
// Copyright (C) 2025 Henning Berge
//
// This program is a Rust port of Libation (https://github.com/rmcrackan/Libation)
// Original work Copyright (C) Libation contributors
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.

//! Direct port of Libation's marketplace probe (14.0.0 #1983).
//! Reference: references/Libation/Source/AudibleUtilities/MarketplaceProbe.cs
//!
//! Asks each Audible marketplace whether this login holds anything there. A title
//! bought while an Amazon address was briefly set to another country stays in that
//! country's library for good, and a scan of the account's own marketplace never sees
//! it: no error, no warning, the titles are simply absent. One device registration is
//! honoured by every marketplace, so the only thing standing between those titles and a
//! scan is knowing which marketplace to look in.
//!
//! One request per marketplace, in sequence and [`REQUEST_SPACING`] apart: enough to
//! get a count, and no more traffic than a user who pressed a button should cause.
//! Nothing here runs on its own; the accounts screen asks for it. The licence cooldown
//! (`license_throttled_until_<account>`) lives in the app's preferences, out of Rust's
//! sight, so the app refuses to probe during it.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::api::auth::{Account, Locale};
use crate::api::client::AudibleClient;
use crate::error::{LibationError, Result};
use crate::storage::Database;

/// Space between two marketplace requests. A deliberate trickle rather than a fan-out.
pub const REQUEST_SPACING: Duration = Duration::from_millis(250);

/// What asking one marketplace found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarketplaceProbeOutcome {
    /// This account's own marketplace, or one it already scans. Not asked.
    AlreadyScanned,
    /// Scanned by another account row of the same login (the older way to hold two
    /// marketplaces). Not asked.
    ScannedByAnotherAccount,
    /// The marketplace answered and holds titles.
    TitlesFound,
    /// The marketplace answered and holds nothing.
    Empty,
    /// The marketplace could not be asked. Says nothing either way about what is there.
    Failed,
}

/// One marketplace's row in the probe's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketplaceProbeResult {
    pub country_code: String,
    pub name: String,
    pub outcome: MarketplaceProbeOutcome,
    /// Titles the marketplace reports (`Total-Count`); `None` when it was not asked or
    /// answered without the count.
    pub title_count: Option<i64>,
    /// For `scanned_by_another_account`: the account already scanning it.
    pub claimed_by: Option<String>,
    /// For `failed`: why.
    pub error: Option<String>,
}

impl MarketplaceProbeResult {
    fn new(locale: &Locale, outcome: MarketplaceProbeOutcome) -> Self {
        Self {
            country_code: locale.country_code.clone(),
            name: locale.name.clone(),
            outcome,
            title_count: None,
            claimed_by: None,
            error: None,
        }
    }

    /// Whether adding this marketplace to the account is the user's to choose.
    pub fn can_add(&self) -> bool {
        matches!(
            self.outcome,
            MarketplaceProbeOutcome::TitlesFound | MarketplaceProbeOutcome::Empty
        )
    }
}

/// The marketplaces worth asking about, ordered by name.
///
/// Upstream asks only the account's own kind (`WithUsername`: pre-Amazon locales and
/// modern ones are separate worlds with their own logins). LibriSync knows only the
/// modern marketplaces, and its `Locale::with_username` means something else (the app
/// stores `code != "jp"`), so every known marketplace is a candidate.
pub fn candidate_locales(_account: &Account) -> Vec<Locale> {
    let mut locales = Locale::all();
    locales.sort_by(|a, b| a.name.cmp(&b.name));
    locales
}

/// Probe every candidate marketplace for `account`, one at a time. A marketplace that
/// can't be asked is reported as `failed` and the rest carry on. An error is returned
/// only when the account itself can't be used: it isn't signed in, or the one token
/// refresh made up front (when the token is near expiry) fails.
///
/// Each marketplace costs exactly one request: no retry after a 5xx or a dropped
/// connection, and no token refresh after a 401. A store that answers 401 is `failed`;
/// the token was just checked, so its refusal says something about that store, not the
/// token, and refreshing for it would only add traffic.
///
/// Port of `MarketplaceProbe.ProbeAsync`.
pub async fn probe(db: &Database, account: &Account) -> Result<Vec<MarketplaceProbeResult>> {
    probe_spaced(db, account, REQUEST_SPACING).await
}

async fn probe_spaced(
    db: &Database,
    account: &Account,
    spacing: Duration,
) -> Result<Vec<MarketplaceProbeResult>> {
    if account.identity.is_none() {
        return Err(LibationError::auth_failed(
            "Account is not signed in",
            Some(account.account_id.clone()),
        ));
    }

    // No interactive login: the premise is that this account's tokens already work in
    // every marketplace. Refresh once up front rather than once per marketplace.
    let account_json = serde_json::to_string(account)?;
    let account: Account = serde_json::from_str(
        &crate::api::auth::ensure_valid_token(db.pool(), &account_json, 30).await?,
    )?;

    let mut results = Vec::new();
    let mut first = true;
    for locale in candidate_locales(&account) {
        if account.has_marketplace(&locale.country_code) {
            results.push(MarketplaceProbeResult::new(
                &locale,
                MarketplaceProbeOutcome::AlreadyScanned,
            ));
            continue;
        }

        if let Some(other) = crate::storage::accounts::marketplace_claimed_by(
            db.pool(),
            &account.account_id,
            &locale.country_code,
        )
                .await?
        {
            results.push(MarketplaceProbeResult {
                claimed_by: Some(other),
                ..MarketplaceProbeResult::new(
                    &locale,
                    MarketplaceProbeOutcome::ScannedByAnotherAccount,
                )
            });
            continue;
        }

        if !first {
            tokio::time::sleep(spacing).await;
        }
        first = false;

        results.push(probe_one(&account, &locale).await);
    }
    Ok(results)
}

/// Ask one marketplace for its library size: a library request for one item bought
/// since 1970, reading `Total-Count` (AudibleApi `GetItemsCountAsync`).
async fn probe_one(account: &Account, locale: &Locale) -> MarketplaceProbeResult {
    let asked = async {
        let client = store_client(account, locale)?;
        client
            .get_with_headers::<serde_json::Value, _>(
                "/1.0/library",
                &[("num_results", "1"), ("purchased_after", "1970-01-01T00:00:00Z")],
            )
            .await
    };
    match asked.await {
        Ok((body, headers)) => {
            let count = crate::api::library::total_count_header(&headers);
            let has_items = body
                .get("items")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|items| !items.is_empty());
            log::info!(
                "Marketplace probe: {} reported {} titles",
                locale.country_code,
                count.map_or_else(|| "no count of".to_string(), |n| n.to_string())
            );
            let (outcome, title_count) = classify(count, has_items);
            MarketplaceProbeResult {
                title_count,
                ..MarketplaceProbeResult::new(locale, outcome)
            }
        }
        Err(e) => {
            log::info!("Marketplace probe: {} could not be checked: {e}", locale.country_code);
            MarketplaceProbeResult {
                error: Some(e.to_string()),
                ..MarketplaceProbeResult::new(locale, MarketplaceProbeOutcome::Failed)
            }
        }
    }
}

/// A count answer. Upstream treats a missing `Total-Count` as "reachable, count
/// unknown" and reports it empty; an answer that lists an item without the header
/// plainly holds titles, so it is `titles_found` with no count.
fn classify(count: Option<i32>, has_items: bool) -> (MarketplaceProbeOutcome, Option<i64>) {
    match count {
        Some(n) if n > 0 => (MarketplaceProbeOutcome::TitlesFound, Some(i64::from(n))),
        Some(_) => (MarketplaceProbeOutcome::Empty, Some(0)),
        None if has_items => (MarketplaceProbeOutcome::TitlesFound, None),
        None => (MarketplaceProbeOutcome::Empty, None),
    }
}

/// A one-request client for `locale`'s store ([`AudibleClient::single_attempt`]).
fn store_client(account: &Account, locale: &Locale) -> Result<AudibleClient> {
    #[allow(unused_mut)]
    let mut client =
        AudibleClient::for_store(account.clone(), Some(&locale.country_code))?.single_attempt();
    #[cfg(test)]
    if let Some(url) = crate::api::client::test_support::store_url(&locale.country_code) {
        client = client.with_base_url(&url);
    }
    Ok(client)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::client::test_support;

    #[test]
    fn a_count_decides_the_outcome_and_items_stand_in_for_a_missing_header() {
        use MarketplaceProbeOutcome::*;
        assert_eq!(classify(Some(12), false), (TitlesFound, Some(12)));
        assert_eq!(classify(Some(0), true), (Empty, Some(0)));
        assert_eq!(classify(None, true), (TitlesFound, None));
        assert_eq!(classify(None, false), (Empty, None));
    }

    #[test]
    fn results_serialise_snake_case_and_only_answers_can_be_added() {
        let row = MarketplaceProbeResult {
            title_count: Some(3),
            ..MarketplaceProbeResult::new(&Locale::uk(), MarketplaceProbeOutcome::TitlesFound)
        };
        let json = serde_json::to_value(&row).unwrap();
        assert_eq!(json["outcome"], "titles_found");
        assert_eq!(json["country_code"], "uk");
        assert_eq!(json["title_count"], 3);
        assert!(row.can_add());
        for outcome in [
            MarketplaceProbeOutcome::AlreadyScanned,
            MarketplaceProbeOutcome::ScannedByAnotherAccount,
            MarketplaceProbeOutcome::Failed,
        ] {
            assert!(!MarketplaceProbeResult::new(&Locale::uk(), outcome).can_add());
        }
        assert_eq!(
            serde_json::to_value(MarketplaceProbeOutcome::ScannedByAnotherAccount).unwrap(),
            "scanned_by_another_account"
        );
    }

    async fn save(db: &Database, id: &str, home: &str) {
        let mut account = test_support::account(id, "Atna|x", 3600);
        account.identity.as_mut().unwrap().locale = Locale::from_country_code(home).unwrap();
        crate::storage::accounts::save_account(
            db.pool(),
            id,
            &serde_json::to_string(&account).unwrap(),
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn every_marketplace_gets_one_answer_and_only_unclaimed_ones_are_asked() {
        let db = Database::new_in_memory().await.unwrap();
        // The same login already holds Germany as its own account row.
        save(&db, "amzn1.account.PROBE:de", "de").await;
        // A different login's Japan account claims nothing for this one.
        save(&db, "amzn1.account.OTHER:jp", "jp").await;

        let replies: [(&str, Option<test_support::Reply>); 8] = [
            ("ca", Some(count_reply(Some(5), true))),
            ("au", Some(count_reply(Some(0), false))),
            ("fr", Some(count_reply(None, true))),
            ("it", Some(count_reply(None, false))),
            ("es", Some(test_support::json(404, r#"{"message":"Not found"}"#))),
            ("in", Some(count_reply(Some(1), true))),
            ("jp", Some(count_reply(Some(2), true))),
            ("br", Some(test_support::html(403, "<html><title>Forbidden</title></html>"))),
        ];
        let mut servers = Vec::new();
        for (code, reply) in replies {
            let reply = std::sync::Mutex::new(reply);
            let (url, seen) = test_support::serve(move |_| {
                reply.lock().unwrap().take().unwrap_or(test_support::Reply::Drop)
            })
            .await;
            test_support::route_store(code, &url);
            servers.push((code, seen));
        }

        let mut account = test_support::account("amzn1.account.PROBE:us", "Atna|probe", 3600);
        account.additional_marketplaces = vec!["United Kingdom".into()];
        account
            .identity
            .as_mut()
            .unwrap()
            .cookies
            .insert("session-id".into(), "home-session".into());

        let results = probe_spaced(&db, &account, Duration::ZERO).await.unwrap();
        let by_code = |code: &str| results.iter().find(|r| r.country_code == code).unwrap();

        assert_eq!(results.len(), 11, "every marketplace answers once");
        let names: Vec<&str> = results.iter().map(|r| r.name.as_str()).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted, "ordered by name");

        use MarketplaceProbeOutcome::*;
        assert_eq!(by_code("us").outcome, AlreadyScanned);
        assert_eq!(by_code("uk").outcome, AlreadyScanned);
        assert_eq!(by_code("de").outcome, ScannedByAnotherAccount);
        assert_eq!(by_code("de").claimed_by.as_deref(), Some("amzn1.account.PROBE:de"));
        assert_eq!((by_code("ca").outcome, by_code("ca").title_count), (TitlesFound, Some(5)));
        assert_eq!((by_code("au").outcome, by_code("au").title_count), (Empty, Some(0)));
        assert_eq!((by_code("fr").outcome, by_code("fr").title_count), (TitlesFound, None));
        assert_eq!((by_code("it").outcome, by_code("it").title_count), (Empty, None));
        assert_eq!(by_code("jp").outcome, TitlesFound, "another login's account claims nothing");
        for failed in ["es", "br"] {
            assert_eq!(by_code(failed).outcome, Failed, "{failed}");
            assert!(by_code(failed).error.is_some());
        }

        for (code, seen) in &servers {
            let requests = seen.lock().unwrap().clone();
            let expected = 1;
            assert_eq!(requests.len(), expected, "{code}: {requests:?}");
            let request = &requests[0];
            let path = test_support::path(request);
            assert!(path.starts_with("/1.0/library?"), "{path}");
            assert!(path.contains("num_results=1"), "{path}");
            assert!(path.contains("purchased_after=1970-01-01T00%3A00%3A00Z"), "{path}");
            assert!(
                !request.to_ascii_lowercase().contains("session-id"),
                "{code}: the home session stays home"
            );
            assert!(request.contains("x-amz-access-token: Atna|probe"), "{code}");
        }
    }

    fn count_reply(count: Option<i32>, has_items: bool) -> test_support::Reply {
        let body = if has_items { r#"{"items":[{"asin":"B0X"}]}"# } else { r#"{"items":[]}"# };
        let header = count.map(|n| format!("Total-Count: {n}\r\n")).unwrap_or_default();
        test_support::Reply::Raw(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{header}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ))
    }

    /// A store that refuses (401) or fails (500) costs one request, with no token refresh
    /// and no retry, and the stores are asked one at a time, `spacing` apart.
    #[tokio::test]
    async fn a_refusing_store_costs_one_request_and_requests_stay_spaced() {
        let db = Database::new_in_memory().await.unwrap();
        let (refresh_url, refreshes) =
            test_support::serve(|_| test_support::token_reply("Atna|refreshed")).await;
        let mut account = test_support::account("amzn1.account.SPACED:us", "Atna|spaced", 3600);
        test_support::route_refreshes(&account, &refresh_url);
        account.additional_marketplaces = Vec::new();

        let arrivals = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut servers = Vec::new();
        for locale in Locale::all().into_iter().filter(|l| l.country_code != "us") {
            let code = locale.country_code.clone();
            let arrivals = arrivals.clone();
            let reply_code = code.clone();
            let (url, seen) = test_support::serve(move |_| {
                arrivals.lock().unwrap().push(std::time::Instant::now());
                match reply_code.as_str() {
                    "uk" => test_support::json(401, r#"{"message":"Unauthorized"}"#),
                    "de" => test_support::json(500, r#"{"message":"Internal error"}"#),
                    _ => count_reply(Some(0), false),
                }
            })
            .await;
            test_support::route_store(&code, &url);
            servers.push((code, seen));
        }

        let spacing = Duration::from_millis(40);
        let results = probe_spaced(&db, &account, spacing).await.unwrap();
        let by_code = |code: &str| results.iter().find(|r| r.country_code == code).unwrap();

        use MarketplaceProbeOutcome::*;
        assert_eq!(by_code("uk").outcome, Failed);
        assert_eq!(by_code("de").outcome, Failed);
        assert_eq!(by_code("fr").outcome, Empty);
        for (code, seen) in &servers {
            assert_eq!(seen.lock().unwrap().len(), 1, "{code}: exactly one request");
        }
        assert_eq!(refreshes.lock().unwrap().len(), 0, "a store's 401 refreshes nothing");

        let mut arrivals = arrivals.lock().unwrap().clone();
        assert_eq!(arrivals.len(), servers.len());
        arrivals.sort();
        for pair in arrivals.windows(2) {
            assert!(pair[1] - pair[0] >= spacing, "{:?} apart", pair[1] - pair[0]);
        }
    }

    #[tokio::test]
    async fn an_account_that_is_not_signed_in_is_refused() {
        let db = Database::new_in_memory().await.unwrap();
        let account = Account::new("nobody".into()).unwrap();
        let error = probe(&db, &account).await.unwrap_err();
        assert_eq!(error.error_code(), "auth_expired");
    }

}
