//! Connected mode (CONNECTED_MODE.md): paired devices, pairing codes, device tokens and
//! the books each device wants.
//!
//! A phone pairs once, with a one-time code (shown by the web UI as a QR code) or the
//! admin API key, and gets its own bearer token. Tokens and codes are stored only as
//! SHA-256 hashes; looking one up by its hash is the comparison, so no secret is ever
//! compared byte by byte in Rust.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration as StdDuration, Instant};

use chrono::Duration;
use rand::{Rng, RngCore};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use crate::state::App;
use crate::time;

/// How long a pairing code is valid.
pub const CODE_MINUTES: i64 = 10;
/// Pairing code length and alphabet: no 0/O, 1/I/L, so a code read off a screen can't
/// be mistyped into another valid one.
pub const CODE_LEN: usize = 8;
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
/// `lastSeen` is written at most this often per device.
const LAST_SEEN_EVERY_SECS: i64 = 60;
pub const NAME_MAX: usize = 100;
pub const PLATFORM_MAX: usize = 32;

/// `DeviceView` in API.md.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct DeviceView {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub created_at: String,
    pub last_seen: Option<String>,
}

/// `BookView.wantedBy` entries.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WantedBy {
    pub device_id: String,
    pub name: String,
}

pub fn sha256_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

/// A new 256-bit device token (hex).
pub fn new_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

pub fn new_code() -> String {
    let mut rng = rand::thread_rng();
    (0..CODE_LEN)
        .map(|_| CODE_ALPHABET[rng.gen_range(0..CODE_ALPHABET.len())] as char)
        .collect()
}

/// Codes are compared case-insensitively, ignoring spaces and dashes ("abcd-efgh").
pub fn normalize_code(code: &str) -> String {
    code.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// Issue a pairing code; returns the code and its expiry. Expired and used codes are
/// pruned on the way.
pub async fn create_pairing_code(pool: &SqlitePool) -> sqlx::Result<(String, String)> {
    let now = time::now();
    sqlx::query("DELETE FROM pairing_codes WHERE used = 1 OR expires_at <= ?")
        .bind(time::fmt(now))
        .execute(pool)
        .await?;
    let code = new_code();
    let expires = time::fmt(now + Duration::minutes(CODE_MINUTES));
    sqlx::query("INSERT INTO pairing_codes (code_hash, created_at, expires_at) VALUES (?, ?, ?)")
        .bind(sha256_hex(&code))
        .bind(time::fmt(now))
        .bind(&expires)
        .execute(pool)
        .await?;
    Ok((code, expires))
}

/// Spend a pairing code. True once per valid, unexpired code; the update is the check,
/// so two phones racing with one code can't both succeed.
pub async fn consume_code(pool: &SqlitePool, code: &str) -> sqlx::Result<bool> {
    let normalized = normalize_code(code);
    if normalized.len() != CODE_LEN {
        return Ok(false);
    }
    let done = sqlx::query("UPDATE pairing_codes SET used = 1 WHERE code_hash = ? AND used = 0 AND expires_at > ?")
        .bind(sha256_hex(&normalized))
        .bind(time::now_str())
        .execute(pool)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Register a device; returns it and its token (shown once).
pub async fn create_device(pool: &SqlitePool, name: &str, platform: &str) -> sqlx::Result<(DeviceView, String)> {
    let token = new_token();
    let device = DeviceView {
        id: uuid::Uuid::new_v4().to_string(),
        name: name.to_string(),
        platform: platform.to_string(),
        created_at: time::now_str(),
        last_seen: None,
    };
    sqlx::query("INSERT INTO devices (id, name, platform, token_hash, created_at) VALUES (?, ?, ?, ?, ?)")
        .bind(&device.id)
        .bind(&device.name)
        .bind(&device.platform)
        .bind(sha256_hex(&token))
        .bind(&device.created_at)
        .execute(pool)
        .await?;
    Ok((device, token))
}

/// The live (not revoked) device a bearer token belongs to.
pub async fn by_token(pool: &SqlitePool, token: &str) -> sqlx::Result<Option<DeviceView>> {
    sqlx::query_as("SELECT id, name, platform, created_at, last_seen FROM devices WHERE token_hash = ? AND revoked = 0")
        .bind(sha256_hex(token))
        .fetch_optional(pool)
        .await
}

/// Record that the device was just seen, unless it was within the last minute.
pub async fn touch(pool: &SqlitePool, device: &mut DeviceView) {
    let now = time::now();
    let recent = device
        .last_seen
        .as_deref()
        .and_then(time::parse)
        .is_some_and(|t| now - t < Duration::seconds(LAST_SEEN_EVERY_SECS));
    if recent {
        return;
    }
    let stamp = time::fmt(now);
    match sqlx::query("UPDATE devices SET last_seen = ? WHERE id = ?")
        .bind(&stamp)
        .bind(&device.id)
        .execute(pool)
        .await
    {
        Ok(_) => device.last_seen = Some(stamp),
        Err(e) => tracing::warn!("Could not record device {} as seen: {e}", device.id),
    }
}

pub async fn list(pool: &SqlitePool) -> sqlx::Result<Vec<DeviceView>> {
    sqlx::query_as(
        "SELECT id, name, platform, created_at, last_seen FROM devices WHERE revoked = 0 ORDER BY created_at, id",
    )
    .fetch_all(pool)
    .await
}

/// Revoke a device and drop its wants. False if there is no such live device.
pub async fn revoke(pool: &SqlitePool, id: &str) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    let done = sqlx::query("UPDATE devices SET revoked = 1 WHERE id = ? AND revoked = 0")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM device_wants WHERE device_id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(done.rows_affected() == 1)
}

/// `(book id, added at)` for every want of a device, oldest first.
pub async fn wants(pool: &SqlitePool, device_id: &str) -> sqlx::Result<Vec<(String, String)>> {
    sqlx::query_as("SELECT book_id, added_at FROM device_wants WHERE device_id = ? ORDER BY added_at, book_id")
        .bind(device_id)
        .fetch_all(pool)
        .await
}

/// Add a want (idempotent: an existing want keeps its `addedAt`).
pub async fn add_want(pool: &SqlitePool, device_id: &str, book_id: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO device_wants (device_id, book_id, added_at) VALUES (?, ?, ?)
         ON CONFLICT(device_id, book_id) DO NOTHING",
    )
    .bind(device_id)
    .bind(book_id)
    .bind(time::now_str())
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn remove_want(pool: &SqlitePool, device_id: &str, book_id: &str) -> sqlx::Result<bool> {
    let done = sqlx::query("DELETE FROM device_wants WHERE device_id = ? AND book_id = ?")
        .bind(device_id)
        .bind(book_id)
        .execute(pool)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// The live devices wanting each of `book_ids` (for `BookView.wantedBy`), in one query.
pub async fn wanted_by(pool: &SqlitePool, book_ids: &[&str]) -> sqlx::Result<HashMap<String, Vec<WantedBy>>> {
    let mut map: HashMap<String, Vec<WantedBy>> = HashMap::new();
    if book_ids.is_empty() {
        return Ok(map);
    }
    let ids_json = serde_json::to_string(book_ids).unwrap_or_else(|_| "[]".into());
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT w.book_id, w.device_id, d.name FROM device_wants w
         JOIN devices d ON d.id = w.device_id AND d.revoked = 0
         WHERE w.book_id IN (SELECT value FROM json_each(?))
         ORDER BY w.book_id, w.added_at, d.name",
    )
    .bind(ids_json)
    .fetch_all(pool)
    .await?;
    for (book, device_id, name) in rows {
        map.entry(book).or_default().push(WantedBy { device_id, name });
    }
    Ok(map)
}

/// A book was just downloaded: tell every device that wants it (`deviceWant` events).
pub async fn announce_ready(app: &App, book_id: &str) {
    let devices: Vec<String> = match sqlx::query_scalar(
        "SELECT w.device_id FROM device_wants w JOIN devices d ON d.id = w.device_id AND d.revoked = 0
         WHERE w.book_id = ? ORDER BY w.device_id",
    )
    .bind(book_id)
    .fetch_all(&app.db)
    .await
    {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!("Could not read device wants for {book_id}: {e}");
            return;
        }
    };
    for device_id in devices {
        app.hub.publish("deviceWant", &json!({ "deviceId": device_id, "bookId": book_id }));
    }
}

/// `POST /devices/pair` attempts allowed per client address and in total, per minute.
pub const PAIR_PER_IP_PER_MINUTE: usize = 10;
pub const PAIR_GLOBAL_PER_MINUTE: usize = 30;
const WINDOW: StdDuration = StdDuration::from_secs(60);

/// Sliding-window limiter for pairing attempts. Every attempt counts, successful or
/// not: the code (or API key) is the credential, so this bounds how fast it can be
/// guessed. Behind a reverse proxy every client shares the proxy's address; the
/// forwarded address isn't used because any client can claim one.
#[derive(Default)]
pub struct PairLimiter {
    inner: Mutex<LimiterState>,
}

#[derive(Default)]
struct LimiterState {
    per_ip: HashMap<Option<IpAddr>, VecDeque<Instant>>,
    global: VecDeque<Instant>,
}

impl PairLimiter {
    /// Count an attempt. `Err(retry after)` when over a limit (the attempt is not counted).
    pub fn check(&self, ip: Option<IpAddr>) -> Result<(), StdDuration> {
        self.check_at(ip, Instant::now())
    }

    fn check_at(&self, ip: Option<IpAddr>, now: Instant) -> Result<(), StdDuration> {
        let Ok(mut s) = self.inner.lock() else { return Err(WINDOW) };
        let prune = |q: &mut VecDeque<Instant>| {
            while q.front().is_some_and(|t| now.duration_since(*t) >= WINDOW) {
                q.pop_front();
            }
        };
        prune(&mut s.global);
        s.per_ip.retain(|_, q| {
            prune(q);
            !q.is_empty()
        });
        let retry = |q: &VecDeque<Instant>| q.front().map_or(WINDOW, |t| WINDOW.saturating_sub(now.duration_since(*t)));
        if s.global.len() >= PAIR_GLOBAL_PER_MINUTE {
            return Err(retry(&s.global));
        }
        if let Some(q) = s.per_ip.get(&ip).filter(|q| q.len() >= PAIR_PER_IP_PER_MINUTE) {
            return Err(retry(q));
        }
        s.global.push_back(now);
        s.per_ip.entry(ip).or_default().push_back(now);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_use_the_unambiguous_alphabet_and_normalise() {
        for _ in 0..200 {
            let c = new_code();
            assert_eq!(c.len(), CODE_LEN);
            assert!(c.bytes().all(|b| CODE_ALPHABET.contains(&b)), "{c}");
            assert!(!c.contains(['0', 'O', '1', 'I', 'L']));
        }
        assert_eq!(normalize_code(" abcd-efgh "), "ABCDEFGH");
        assert_eq!(new_token().len(), 64);
    }

    #[test]
    fn the_pair_limiter_caps_each_address_and_the_total() {
        let l = PairLimiter::default();
        let t0 = Instant::now();
        let a = Some(IpAddr::from([10, 0, 0, 1]));
        for _ in 0..PAIR_PER_IP_PER_MINUTE {
            assert!(l.check_at(a, t0).is_ok());
        }
        let wait = l.check_at(a, t0).unwrap_err();
        assert!(wait <= WINDOW && wait > StdDuration::from_secs(50));
        // Another address still gets in, until the global cap.
        let mut admitted = PAIR_PER_IP_PER_MINUTE;
        for i in 0..100u8 {
            if l.check_at(Some(IpAddr::from([10, 0, 1, i])), t0).is_ok() {
                admitted += 1;
            }
        }
        assert_eq!(admitted, PAIR_GLOBAL_PER_MINUTE);
        // The window slides.
        assert!(l.check_at(a, t0 + WINDOW).is_ok());
    }
}
