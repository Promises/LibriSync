//! Process configuration from the environment (see DESIGN.md "Runtime layout").

use std::net::IpAddr;
use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::net::{self, TrustedProxies};

#[derive(Debug, Clone)]
pub struct Config {
    pub config_dir: PathBuf,
    pub library_dir: PathBuf,
    pub port: u16,
    pub bind: IpAddr,
    /// `LIBRISYNC_LOG` when explicitly set; it then wins over the UI's log level.
    pub log_override: Option<String>,
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    /// `LIBRISYNC_APPLICATION_URL`, normalised: the public URL of this instance. When set
    /// it overrides the `general.externalUrl` setting (see [`crate::state::App::external_url`]).
    pub application_url: Option<String>,
    /// `LIBRISYNC_URL_BASE`, normalised: `""` (root) or `/librisync`. Every route is
    /// served under it.
    pub url_base: String,
    /// `LIBRISYNC_TRUSTED_PROXIES`: peers whose `X-Forwarded-*` headers are believed.
    pub trusted_proxies: TrustedProxies,
    /// `LIBRISYNC_LIBRIVOX_SEED`: LibriVox books to put on the shelf at start-up (ids or
    /// links, comma or newline separated, or `@/path/to/file`). See `librivox::parse_seed`.
    pub librivox_seed: Option<String>,
    /// `LIBRISYNC_LOCKDOWN=true`: only a signed-in admin (web UI session) may change
    /// anything; the API key and paired devices are limited to browsing, downloading and
    /// getting books onto the server. For a demo / review instance. See
    /// [`crate::auth::lockdown_may`].
    pub lockdown: bool,
    /// Problems with the environment that didn't stop start-up, for the log once it is up.
    pub startup_warnings: Vec<String>,
}

/// `LIBRISYNC_APPLICATION_URL`, normalised. An invalid one is ignored with a warning
/// rather than refusing to start: it only shapes links (the pairing QR, notifications),
/// for which the setting or the address a request came in on serve instead. The value
/// itself is not repeated, as it may carry a password.
fn application_url(raw: Option<&str>) -> (Option<String>, Option<String>) {
    let Some(raw) = raw else { return (None, None) };
    match net::normalize_external_url(raw) {
        Ok(url) => (url, None),
        Err(e) => (
            None,
            Some(format!(
                "Ignoring LIBRISYNC_APPLICATION_URL: it {e}. Links use Settings → General → External URL, \
                 or the address each request came in on, instead."
            )),
        ),
    }
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let port = match var("LIBRISYNC_PORT") {
            Some(p) => p.parse().with_context(|| format!("LIBRISYNC_PORT is not a port: {p}"))?,
            None => 8383,
        };
        let bind = match var("LIBRISYNC_BIND") {
            Some(b) => b.parse().with_context(|| format!("LIBRISYNC_BIND is not an IP address: {b}"))?,
            None => IpAddr::from([0, 0, 0, 0]),
        };
        let (application_url, url_warning) = application_url(var("LIBRISYNC_APPLICATION_URL").as_deref());
        Ok(Self {
            config_dir: PathBuf::from(var("LIBRISYNC_CONFIG_DIR").unwrap_or_else(|| "/config".into())),
            library_dir: PathBuf::from(
                var("LIBRISYNC_LIBRARY_DIR").unwrap_or_else(|| "/audiobooks".into()),
            ),
            port,
            bind,
            log_override: var("LIBRISYNC_LOG"),
            ffmpeg: PathBuf::from(var("FFMPEG_PATH").unwrap_or_else(|| "ffmpeg".into())),
            ffprobe: PathBuf::from(var("FFPROBE_PATH").unwrap_or_else(|| "ffprobe".into())),
            application_url,
            url_base: net::normalize_url_base(&var("LIBRISYNC_URL_BASE").unwrap_or_default())?,
            trusted_proxies: TrustedProxies::parse(&var("LIBRISYNC_TRUSTED_PROXIES").unwrap_or_default())?,
            librivox_seed: var("LIBRISYNC_LIBRIVOX_SEED"),
            lockdown: match var("LIBRISYNC_LOCKDOWN").as_deref().map(str::to_ascii_lowercase).as_deref() {
                None | Some("false" | "0" | "no" | "off") => false,
                Some("true" | "1" | "yes" | "on") => true,
                Some(other) => anyhow::bail!("LIBRISYNC_LOCKDOWN must be true or false, not {other:?}"),
            },
            startup_warnings: url_warning.into_iter().collect(),
        })
    }

    pub fn core_db_path(&self) -> PathBuf {
        self.config_dir.join("librisync.db")
    }
    pub fn server_db_path(&self) -> PathBuf {
        self.config_dir.join("server.db")
    }
    pub fn logs_dir(&self) -> PathBuf {
        self.config_dir.join("logs")
    }
    pub fn work_dir(&self) -> PathBuf {
        self.config_dir.join("work")
    }
    pub fn cover_cache_dir(&self) -> PathBuf {
        self.config_dir.join("cache").join("covers")
    }

    /// The address the healthcheck subcommand should reach: loopback when bound to all
    /// interfaces, the bind address otherwise; with the URL base.
    pub fn local_url(&self) -> String {
        let host = if self.bind.is_unspecified() {
            match self.bind {
                IpAddr::V4(_) => "127.0.0.1".to_string(),
                IpAddr::V6(_) => "[::1]".to_string(),
            }
        } else {
            match self.bind {
                IpAddr::V4(a) => a.to_string(),
                IpAddr::V6(a) => format!("[{a}]"),
            }
        };
        format!("http://{host}:{}{}", self.port, self.url_base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_invalid_application_url_is_ignored_with_a_warning() {
        assert_eq!(application_url(None), (None, None));
        assert_eq!(application_url(Some("https://books.example.com/librisync/")).0.as_deref(), Some("https://books.example.com/librisync"));
        assert_eq!(application_url(Some("https://books.example.com")).1, None);
        for bad in ["books.example.com", "ftp://books.example.com", "https://user:secret@books.example.com"] {
            let (url, warning) = application_url(Some(bad));
            assert_eq!(url, None, "{bad}");
            let warning = warning.expect("a warning");
            assert!(warning.starts_with("Ignoring LIBRISYNC_APPLICATION_URL: it must"), "{warning}");
            assert!(!warning.contains("secret"), "the value is not logged: {warning}");
        }
    }
}
