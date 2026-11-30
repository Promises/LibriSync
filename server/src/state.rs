//! Shared application state.

use std::sync::{Arc, RwLock, Weak};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rust_core::storage::Database;
use sqlx::SqlitePool;
use tokio_util::sync::CancellationToken;

use crate::config::Config;
use crate::events::Hub;
use crate::executor::SharedExecutor;
use crate::logging::{LevelSetter, LogBuffer};
use crate::login;
use crate::notify::Notifier;
use crate::queue::Runtime;
use crate::scheduler::Tasks;
use crate::settings::{self, Settings};
use crate::sync;

pub type AppState = Arc<App>;

pub struct App {
    pub cfg: Config,
    /// The rust-core database (`librisync.db`). Write core tables only through it.
    pub core: Arc<Database>,
    /// `server.db`, with the core DB attached as `core` (read-only use).
    pub db: SqlitePool,
    pub hub: Hub,
    pub http: reqwest::Client,
    pub logs: LogBuffer,
    pub set_log_level: LevelSetter,
    pub started: DateTime<Utc>,
    pub logins: login::Sessions,
    pub syncs: sync::Running,
    pub token_locks: crate::accounts::TokenLocks,
    pub queue: Runtime,
    pub tasks: Tasks,
    pub notifier: Notifier,
    pub executor: SharedExecutor,
    /// LibriVox catalogue (search, fetch, resolve links).
    pub catalog: crate::librivox::SharedCatalog,
    pub shutdown: CancellationToken,
    /// Failed sign-ins, API keys, device tokens, pairing and setup codes.
    pub auth_limiter: crate::authlimit::AuthLimiter,
    pub forward_warning: crate::net::ForwardWarning,
    /// The one-time code `POST /auth/setup` requires while no user exists (in memory
    /// only, new on every start, printed to the log).
    setup_code: RwLock<Option<String>>,
    settings: RwLock<Settings>,
    api_key: RwLock<String>,
    tools: RwLock<Option<Result<String, String>>>,
    me: Weak<App>,
}

pub struct Deps {
    pub cfg: Config,
    pub executor: SharedExecutor,
    pub catalog: crate::librivox::SharedCatalog,
    pub logs: LogBuffer,
    pub set_log_level: LevelSetter,
}

impl App {
    /// Open both databases, load settings and the API key.
    pub async fn build(deps: Deps) -> Result<AppState> {
        let cfg = deps.cfg;
        std::fs::create_dir_all(&cfg.config_dir)
            .with_context(|| format!("creating {}", cfg.config_dir.display()))?;
        let core = Database::new(cfg.core_db_path())
            .await
            .with_context(|| format!("opening {}", cfg.core_db_path().display()))?;
        let db = crate::db::open(&cfg.server_db_path(), &cfg.core_db_path()).await?;
        let mut settings = settings::load(&db).await?;
        let api_key = settings::load_or_create_api_key(&db).await?;
        let setup_code = (crate::auth::user_count(&db).await? == 0).then(crate::auth::new_setup_code);
        settings.media.library_dir = cfg.library_dir.display().to_string();
        let http = reqwest::Client::builder()
            .user_agent(concat!("LibriSync-Server/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(std::time::Duration::from_secs(20))
            .build()
            .context("building the HTTP client")?;

        Ok(Arc::new_cyclic(|me| App {
            core: Arc::new(core),
            db,
            hub: Hub::default(),
            notifier: Notifier::new(http.clone()),
            http,
            logs: deps.logs,
            set_log_level: deps.set_log_level,
            started: crate::time::now(),
            logins: login::Sessions::default(),
            syncs: sync::Running::default(),
            token_locks: Default::default(),
            queue: Runtime::default(),
            tasks: Tasks::new(),
            executor: deps.executor,
            catalog: deps.catalog,
            shutdown: CancellationToken::new(),
            auth_limiter: Default::default(),
            forward_warning: Default::default(),
            setup_code: RwLock::new(setup_code),
            settings: RwLock::new(settings),
            api_key: RwLock::new(api_key),
            tools: RwLock::new(None),
            me: me.clone(),
            cfg,
        }))
    }

    /// A strong handle to this app, for spawning background work from `&App`.
    pub fn self_arc(&self) -> Option<AppState> {
        self.me.upgrade()
    }

    /// The settings as the API shows them: read-only fields filled in from their sources.
    pub fn settings(&self) -> Settings {
        let mut s = self.stored_settings();
        s.general.api_key = self.api_key();
        s.media.library_dir = self.cfg.library_dir.display().to_string();
        if let Some(url) = &self.cfg.application_url {
            s.general.external_url = Some(url.clone());
            s.general.external_url_from_env = true;
        }
        s
    }

    /// The settings as stored (`general.externalUrl` is the user's own, even while
    /// `LIBRISYNC_APPLICATION_URL` overrides it).
    pub fn stored_settings(&self) -> Settings {
        self.settings.read().map(|s| s.clone()).unwrap_or_default()
    }

    /// The address phones and links use to reach this server, when known:
    /// `LIBRISYNC_APPLICATION_URL`, else Settings -> General -> External URL.
    pub fn external_url(&self) -> Option<String> {
        self.cfg.application_url.clone().or_else(|| self.stored_settings().general.external_url)
    }

    /// The first-run setup code, while setup is pending.
    pub fn setup_code(&self) -> Option<String> {
        self.setup_code.read().ok().and_then(|c| c.clone())
    }

    /// Setup is done; the code is spent.
    pub fn clear_setup_code(&self) {
        if let Ok(mut c) = self.setup_code.write() {
            *c = None;
        }
    }

    pub fn set_settings(&self, s: Settings) {
        if let Ok(mut cur) = self.settings.write() {
            *cur = s;
        }
    }

    pub fn api_key(&self) -> String {
        self.api_key.read().map(|k| k.clone()).unwrap_or_default()
    }

    pub fn set_api_key(&self, key: String) {
        if let Ok(mut k) = self.api_key.write() {
            *k = key;
        }
    }

    /// Result of the last `ffmpeg` check (`None` = not checked yet).
    pub fn tools_status(&self) -> Option<Result<String, String>> {
        self.tools.read().ok().and_then(|t| t.clone())
    }

    pub fn set_tools_status(&self, status: Result<String, String>) {
        if let Err(e) = &status {
            tracing::warn!("ffmpeg check failed: {e}");
        }
        if let Ok(mut t) = self.tools.write() {
            *t = Some(status);
        }
    }
}
