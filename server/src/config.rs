//! Process configuration from the environment (see DESIGN.md "Runtime layout").

use std::net::IpAddr;
use std::path::PathBuf;

use anyhow::{anyhow, Context, Result};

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
            application_url: match var("LIBRISYNC_APPLICATION_URL") {
                Some(u) => net::normalize_external_url(&u).map_err(|e| anyhow!("LIBRISYNC_APPLICATION_URL {e}: {u}"))?,
                None => None,
            },
            url_base: net::normalize_url_base(&var("LIBRISYNC_URL_BASE").unwrap_or_default())?,
            trusted_proxies: TrustedProxies::parse(&var("LIBRISYNC_TRUSTED_PROXIES").unwrap_or_default())?,
            librivox_seed: var("LIBRISYNC_LIBRIVOX_SEED"),
            lockdown: match var("LIBRISYNC_LOCKDOWN").as_deref().map(str::to_ascii_lowercase).as_deref() {
                None | Some("false" | "0" | "no" | "off") => false,
                Some("true" | "1" | "yes" | "on") => true,
                Some(other) => anyhow::bail!("LIBRISYNC_LOCKDOWN must be true or false, not {other:?}"),
            },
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
