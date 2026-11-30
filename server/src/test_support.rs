//! Test fixtures: an [`App`] on temporary databases with a scripted executor.

use std::collections::VecDeque;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rust_core::pipeline::{OutputFormat, PipelineError, PipelineJob, PipelineOutput, ProgressFn};
use rust_core::providers::{DownloadPlan, ProviderId};
use rust_core::storage::Database;
use tokio_util::sync::CancellationToken;

use crate::config::Config;
use crate::executor::{Executor, PlanFailure};
use crate::logging::LogBuffer;
use crate::state::{App, AppState, Deps};

/// Plans and runs from scripts; records every plan request.
#[derive(Default)]
pub struct FakeExecutor {
    pub plans: Mutex<VecDeque<Result<DownloadPlan, PlanFailure>>>,
    pub runs: Mutex<VecDeque<Result<(), PipelineError>>>,
    pub plan_calls: Mutex<Vec<String>>,
    /// Pipeline runs (one per attempt, including same-plan retries).
    pub run_calls: Mutex<Vec<std::path::PathBuf>>,
    /// What `check_tools` answers; `None` = a working ffmpeg.
    pub tools: Mutex<Option<Result<String, String>>>,
    /// Called with the book id at the start of every plan request.
    #[allow(clippy::type_complexity)]
    pub on_plan: Mutex<Option<Box<dyn Fn(&str) + Send + Sync>>>,
}

pub fn empty_plan() -> DownloadPlan {
    DownloadPlan { parts: Vec::new(), embed_metadata: false, chapters: Vec::new(), join_parts: false, licence_throttled: false }
}

#[async_trait]
impl Executor for FakeExecutor {
    async fn plan(
        &self,
        _core: &Database,
        _provider: ProviderId,
        _account: &serde_json::Value,
        book_id: &str,
        _options: &serde_json::Value,
    ) -> Result<DownloadPlan, PlanFailure> {
        if let Ok(mut c) = self.plan_calls.lock() {
            c.push(book_id.to_string());
        }
        if let Some(hook) = self.on_plan.lock().ok().as_deref().and_then(Option::as_ref) {
            hook(book_id);
        }
        self.plans.lock().ok().and_then(|mut p| p.pop_front()).unwrap_or_else(|| Ok(empty_plan()))
    }

    async fn run(&self, job: PipelineJob, _p: ProgressFn, _c: CancellationToken) -> Result<PipelineOutput, PipelineError> {
        if let Ok(mut c) = self.run_calls.lock() {
            c.push(job.dest_dir.clone());
        }
        let next = self.runs.lock().ok().and_then(|mut r| r.pop_front()).unwrap_or(Ok(()));
        next.map(|_| PipelineOutput {
            audio_files: vec![job.dest_dir.join(format!("{}.m4b", job.file_stem))],
            dest_dir: job.dest_dir,
            total_bytes: 1234,
            duration_ms: Some(60_000),
            chapter_count: 1,
            format: OutputFormat::M4b,
        })
    }

    async fn check_tools(&self) -> Result<String, String> {
        self.tools.lock().ok().and_then(|t| t.clone()).unwrap_or_else(|| Ok("ffmpeg test".into()))
    }
}

pub async fn test_app_with(executor: Arc<FakeExecutor>) -> (AppState, tempfile::TempDir) {
    test_app_configured(executor, |_| {}).await
}

/// [`test_app_with`], with the configuration adjusted first.
pub async fn test_app_configured(
    executor: Arc<FakeExecutor>,
    adjust: impl FnOnce(&mut Config),
) -> (AppState, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let library = dir.path().join("library");
    std::fs::create_dir_all(&library).expect("library dir");
    let mut cfg = Config {
        config_dir: dir.path().join("config"),
        library_dir: library,
        port: 0,
        bind: IpAddr::from([127, 0, 0, 1]),
        log_override: None,
        ffmpeg: "ffmpeg".into(),
        ffprobe: "ffprobe".into(),
        application_url: None,
        url_base: String::new(),
        trusted_proxies: Default::default(),
    };
    adjust(&mut cfg);
    let app = App::build(Deps {
        cfg,
        executor,
        logs: LogBuffer::default(),
        set_log_level: Arc::new(|_: &str| {}),
    })
    .await
    .expect("app");
    (app, dir)
}

pub async fn test_app() -> (AppState, tempfile::TempDir) {
    test_app_with(Arc::new(FakeExecutor::default())).await
}

/// A signed-in store account (fake credentials).
pub async fn add_account(app: &AppState, id: &str, provider: &str) {
    let json = serde_json::json!({
        "account_id": id,
        "account_name": id,
        "provider": provider,
        "locale": { "country_code": "us" },
        "identity": { "access_token": "test-token" },
    });
    rust_core::storage::accounts::save_account(app.core.pool(), id, &json.to_string())
        .await
        .unwrap();
    crate::accounts::ensure_state(app, id).await.unwrap();
}

/// A store book owned by `account`, in a series.
pub async fn add_book(app: &AppState, account: &str, provider: &str, id: &str, title: &str) {
    let authors = vec!["Ann Author".to_string()];
    rust_core::storage::queries::insert_store_book(
        app.core.pool(),
        &rust_core::storage::queries::StoreBook {
            source: provider,
            product_id: id,
            title,
            subtitle: None,
            authors: &authors,
            narrators: &[],
            publisher: None,
            description: "",
            length_in_minutes: 60,
            cover_url: None,
            language: "english",
            date_published: Some("2020-01-01"),
            is_abridged: false,
            is_downloadable: true,
            series: Some(rust_core::storage::queries::StoreSeries { series_key: "s1", name: "Saga", order: Some("2") }),
            account,
        },
    )
    .await
    .unwrap();
}
