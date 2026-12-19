//! Persistent Download Manager with queue, pause/resume, and progress tracking
//!
//! This module implements a robust download manager that:
//! - Persists download state to SQLite
//! - Supports pause/resume with byte-range resumption
//! - Provides real-time progress tracking
//! - Handles concurrent downloads with semaphore-based control
//! - Automatically recovers from app restarts
//!
//! The HTTP side is `pipeline::download::fetch_resumable`, shared with the server's
//! pipeline: a ranged resume answered with `200` restarts from zero, the final length
//! is verified, dropped connections reconnect with a new `Range` (with backoff), stalled
//! sockets time out, and a cancel is never mistaken for a finished download. This file
//! keeps what is Android-specific: bytes go straight into `task.download_path`, progress
//! and the learned total are mirrored into `DownloadTasks` (Kotlin polls them), and the
//! validator of a partial lives in `<download_path>.meta`.
//!
//! Partials written before that sidecar existed have none. They are resumed without a
//! validator, trusting `Content-Range` to start at the right byte; everything else
//! (a `200`, a wrong offset, a short or long body) still restarts or retries cleanly.

use crate::error::{LibationError, Result};
use crate::pipeline::download::{
    fetch_resumable, header_map, read_meta, remove_meta, write_meta, Fetch,
    FetchSink, PartMeta, RetryPolicy,
};
use crate::pipeline::{FailureKind, PipelineError};
use serde::{Deserialize, Serialize};
use sqlx::{SqlitePool, Row};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::fs;
use tokio::sync::{watch, RwLock, Semaphore};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Fail a connection attempt that hasn't connected after this long. A stalled response
/// or body is caught by the shared fetch's stall timeout (60 s).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// How often in-flight progress is written to `DownloadTasks`.
const PROGRESS_INTERVAL: Duration = Duration::from_secs(1);
/// How long pause/cancel wait for a worker to stop before writing their status.
const STOP_WAIT: Duration = Duration::from_secs(2);

/// Distinguishes workers for the same task, so a finishing worker never removes the
/// entry of a newer one for the same task id.
static WORKER_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Status of a download task
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[sqlx(type_name = "TEXT")]
pub enum TaskStatus {
    #[serde(rename = "queued")]
    Queued,
    #[serde(rename = "downloading")]
    Downloading,
    #[serde(rename = "paused")]
    Paused,
    #[serde(rename = "completed")]
    Completed,
    #[serde(rename = "failed")]
    Failed,
    #[serde(rename = "cancelled")]
    Cancelled,
    #[serde(rename = "decrypting")]
    Decrypting,
    #[serde(rename = "validating")]
    Validating,
    #[serde(rename = "copying")]
    Copying,
    #[serde(rename = "encoding")]
    Encoding,
    /// Joining a multi-part download (Chirp's per-track files) into one book.
    #[serde(rename = "joining")]
    Joining,
}

impl TaskStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            TaskStatus::Queued => "queued",
            TaskStatus::Downloading => "downloading",
            TaskStatus::Paused => "paused",
            TaskStatus::Completed => "completed",
            TaskStatus::Failed => "failed",
            TaskStatus::Cancelled => "cancelled",
            TaskStatus::Decrypting => "decrypting",
            TaskStatus::Validating => "validating",
            TaskStatus::Copying => "copying",
            TaskStatus::Encoding => "encoding",
            TaskStatus::Joining => "joining",
        }
    }

    pub fn from_str(s: &str) -> Result<Self> {
        match s {
            "queued" => Ok(TaskStatus::Queued),
            "downloading" => Ok(TaskStatus::Downloading),
            "paused" => Ok(TaskStatus::Paused),
            "completed" => Ok(TaskStatus::Completed),
            "failed" => Ok(TaskStatus::Failed),
            "cancelled" => Ok(TaskStatus::Cancelled),
            "decrypting" => Ok(TaskStatus::Decrypting),
            "validating" => Ok(TaskStatus::Validating),
            "copying" => Ok(TaskStatus::Copying),
            "encoding" => Ok(TaskStatus::Encoding),
            "joining" => Ok(TaskStatus::Joining),
            _ => Err(LibationError::InvalidInput(format!("Invalid task status: {}", s))),
        }
    }
}

/// What [`PersistentDownloadManager::update_task_source`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceUpdate {
    /// The task took the new source (it was paused).
    pub updated: bool,
    /// Its partial couldn't be checked against the new source, so it was deleted and
    /// the download starts again from zero.
    pub restarted: bool,
}

/// Download task representing a book download
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadTask {
    pub task_id: String,
    pub asin: String,
    pub title: String,
    pub status: TaskStatus,
    pub bytes_downloaded: u64,
    pub total_bytes: u64,
    pub download_url: String,
    pub download_path: String,
    pub output_path: String,
    #[serde(default)]
    pub request_headers: HashMap<String, String>,
    pub error: Option<String>,
    pub retry_count: i32,
    pub created_at: String,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub aaxc_key: Option<String>,
    pub aaxc_iv: Option<String>,
    pub output_directory: Option<String>,
}

impl DownloadTask {
    /// Calculate download percentage
    pub fn progress_percentage(&self) -> f64 {
        if self.total_bytes == 0 {
            return 0.0;
        }
        (self.bytes_downloaded as f64 / self.total_bytes as f64) * 100.0
    }

    /// Check if task is terminal (completed, failed, or cancelled)
    pub fn is_terminal(&self) -> bool {
        matches!(
            self.status,
            TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
        )
    }

    /// Check if task can be resumed. A total of 0 is unknown (no response has given one
    /// yet, or a re-pointed task was reset to start over), not "nothing left to fetch".
    pub fn can_resume(&self) -> bool {
        matches!(self.status, TaskStatus::Paused | TaskStatus::Failed)
            && (self.total_bytes == 0 || self.bytes_downloaded < self.total_bytes)
    }

    /// Check if task has stored conversion keys for retry
    pub fn can_retry_conversion(&self) -> bool {
        self.status == TaskStatus::Failed
            && self.aaxc_key.is_some()
            && self.aaxc_iv.is_some()
    }
}

/// Progress callback function type
pub type ProgressCallback = Box<dyn Fn(DownloadTask) + Send + Sync>;

/// A running download worker. The entry stays in the active map until the worker has
/// exited (its end handler removes it), including while a pause or cancel is waiting
/// for it to stop: as long as it is there, nothing else writes `download_path`.
struct ActiveDownload {
    cancel: CancellationToken,
    generation: u64,
    /// The file the worker writes. No other task is started on it meanwhile.
    download_path: String,
    /// Closes (its sender is dropped) once the worker has exited and left the map.
    exited: watch::Receiver<()>,
}

/// How a worker ended without an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkerOutcome {
    /// Every byte is in, verified against the length the server announced.
    Completed,
    /// Pause or cancel stopped it. Whoever stopped it owns the task's status.
    Stopped,
}

/// Persistent Download Manager
///
/// A clone shares the same queue, workers and database: every field is shared state.
#[derive(Clone)]
pub struct PersistentDownloadManager {
    pool: Arc<SqlitePool>,
    max_concurrent: usize,
    semaphore: Arc<Semaphore>,
    active_downloads: Arc<RwLock<HashMap<String, ActiveDownload>>>,
    progress_callbacks: Arc<RwLock<HashMap<String, ProgressCallback>>>,
    http: reqwest::Client,
    retry_policy: RetryPolicy,
    /// How long pause/cancel wait for a worker to stop ([`STOP_WAIT`]; shorter in tests).
    stop_wait: Duration,
}

impl PersistentDownloadManager {
    /// Create a new manager with existing database pool
    pub async fn new(pool: Arc<SqlitePool>, max_concurrent: usize) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map_err(|e| LibationError::InternalError(format!("HTTP client: {e}")))?;
        Ok(Self {
            pool,
            max_concurrent,
            semaphore: Arc::new(Semaphore::new(max_concurrent)),
            active_downloads: Arc::new(RwLock::new(HashMap::new())),
            progress_callbacks: Arc::new(RwLock::new(HashMap::new())),
            http,
            retry_policy: RetryPolicy::default(),
            stop_wait: STOP_WAIT,
        })
    }

    /// Enqueue a new download
    pub async fn enqueue_download(
        &self,
        asin: String,
        title: String,
        download_url: String,
        total_bytes: u64,
        download_path: String,
        output_path: String,
        request_headers: HashMap<String, String>,
    ) -> Result<String> {
        let task_id = Uuid::new_v4().to_string();
        let now = chrono::Utc::now().to_rfc3339();

        // Insert into database
        let headers_json = serde_json::to_string(&request_headers)
            .map_err(|e| LibationError::InvalidInput(format!("Invalid headers: {}", e)))?;

        sqlx::query(
            r#"
            INSERT INTO DownloadTasks (
                task_id, asin, title, status, bytes_downloaded, total_bytes,
                download_url, download_path, output_path, request_headers, created_at
            )
            VALUES (?, ?, ?, ?, 0, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&task_id)
        .bind(&asin)
        .bind(&title)
        .bind(TaskStatus::Queued.as_str())
        .bind(total_bytes as i64)
        .bind(&download_url)
        .bind(&download_path)
        .bind(&output_path)
        .bind(&headers_json)
        .bind(&now)
        .execute(&*self.pool)
        .await?;

        // Auto-start download if slots available
        self.try_start_next_download().await?;

        Ok(task_id)
    }

    /// Get a task by ID
    pub async fn get_task(&self, task_id: &str) -> Result<DownloadTask> {
        let row = sqlx::query(
            "SELECT * FROM DownloadTasks WHERE task_id = ?"
        )
        .bind(task_id)
        .fetch_one(&*self.pool)
        .await
        .map_err(|_| LibationError::RecordNotFound(format!("Task not found: {}", task_id)))?;

        self.row_to_task(row)
    }

    /// List all tasks, optionally filtered by status
    pub async fn list_tasks(&self, filter: Option<TaskStatus>) -> Result<Vec<DownloadTask>> {
        let rows = if let Some(status) = filter {
            sqlx::query("SELECT * FROM DownloadTasks WHERE status = ? ORDER BY created_at DESC")
                .bind(status.as_str())
                .fetch_all(&*self.pool)
                .await?
        } else {
            sqlx::query("SELECT * FROM DownloadTasks ORDER BY created_at DESC")
                .fetch_all(&*self.pool)
                .await?
        };

        rows.into_iter()
            .map(|row| self.row_to_task(row))
            .collect()
    }

    /// Get count of active downloads (workers running, or stopped but not yet exited)
    pub async fn get_active_count(&self) -> usize {
        self.active_downloads.read().await.len()
    }

    /// Pause a download
    ///
    /// A stopped worker never writes a status, so `paused` is written here. It only
    /// replaces `queued` or `downloading`: a download that finished (verified) before the
    /// worker saw the pause stays `completed`, and a failed one stays `failed`.
    pub async fn pause_download(&self, task_id: &str) -> Result<()> {
        self.stop_worker(task_id).await;

        let paused = sqlx::query(
            "UPDATE DownloadTasks SET status = ? WHERE task_id = ? AND status IN (?, ?)",
        )
        .bind(TaskStatus::Paused.as_str())
        .bind(task_id)
        .bind(TaskStatus::Queued.as_str())
        .bind(TaskStatus::Downloading.as_str())
        .execute(&*self.pool)
        .await?;
        if paused.rows_affected() == 0 {
            // Surface an unknown task id; any other status is left as it is.
            self.get_task(task_id).await?;
        }

        Ok(())
    }

    /// Stop the task's worker, if it has one, and wait briefly for it to flush its
    /// partial file and record the bytes it holds.
    ///
    /// The worker's entry is left in the active map: its end handler removes it once the
    /// worker has really exited. A worker slower to stop than the wait therefore still
    /// holds its task and its file, and a resume in the meantime leaves the task queued
    /// (the end handler starts it) instead of starting a second writer on the same file.
    async fn stop_worker(&self, task_id: &str) {
        let mut exited = {
            let active = self.active_downloads.read().await;
            let Some(download) = active.get(task_id) else { return };
            download.cancel.cancel();
            download.exited.clone()
        };
        // `changed` errs once the sender is dropped, i.e. the worker has exited.
        if tokio::time::timeout(self.stop_wait, exited.changed()).await.is_err() {
            log::warn!(
                "download {task_id}: worker still stopping after {:?}; it keeps the task \
                 until it exits",
                self.stop_wait
            );
        }
    }

    /// Resume a paused download
    pub async fn resume_download(&self, task_id: &str) -> Result<()> {
        let task = self.get_task(task_id).await?;

        if !task.can_resume() {
            return Err(LibationError::InvalidState(
                format!("Task cannot be resumed: {:?}", task.status)
            ));
        }

        // Update status to queued
        self.update_task_status(task_id, TaskStatus::Queued).await?;

        // Try to start it
        self.try_start_next_download().await?;

        Ok(())
    }

    /// Cancel a download
    pub async fn cancel_download(&self, task_id: &str) -> Result<()> {
        // Stop if actively downloading
        self.stop_worker(task_id).await;

        // Get task info before deleting
        let task = self.get_task(task_id).await?;

        // Delete partial file and the record of what it held
        let _ = fs::remove_file(&task.download_path).await;
        remove_meta(Path::new(&task.download_path)).await;

        // Delete task from database (instead of setting to cancelled)
        sqlx::query("DELETE FROM DownloadTasks WHERE task_id = ?")
            .bind(task_id)
            .execute(&*self.pool)
            .await?;

        Ok(())
    }

    /// Retry a failed download
    pub async fn retry_download(&self, task_id: &str) -> Result<()> {
        let task = self.get_task(task_id).await?;

        if task.status != TaskStatus::Failed {
            return Err(LibationError::InvalidState(
                format!("Can only retry failed downloads")
            ));
        }

        // Reset task state
        sqlx::query(
            "UPDATE DownloadTasks SET status = ?, retry_count = retry_count + 1, error = NULL WHERE task_id = ?"
        )
        .bind(TaskStatus::Queued.as_str())
        .bind(task_id)
        .execute(&*self.pool)
        .await?;

        self.try_start_next_download().await?;

        Ok(())
    }

    /// Register a progress callback for a task
    pub async fn register_progress_callback(&self, task_id: String, callback: ProgressCallback) {
        let mut callbacks = self.progress_callbacks.write().await;
        callbacks.insert(task_id, callback);
    }

    /// Resume all paused/queued downloads on app restart
    pub async fn resume_all_pending(&self) -> Result<()> {
        // Update any "downloading" tasks to "queued" (these were interrupted)
        sqlx::query("UPDATE DownloadTasks SET status = ? WHERE status = ?")
            .bind(TaskStatus::Queued.as_str())
            .bind(TaskStatus::Downloading.as_str())
            .execute(&*self.pool)
            .await?;

        // Tasks stuck in conversion stages on restart → mark as failed
        // (in-memory conversion state is lost on restart)
        for stuck_status in &[TaskStatus::Decrypting, TaskStatus::Validating, TaskStatus::Copying] {
            sqlx::query("UPDATE DownloadTasks SET status = ?, error = ? WHERE status = ?")
                .bind(TaskStatus::Failed.as_str())
                .bind("Interrupted: app was closed during conversion")
                .bind(stuck_status.as_str())
                .execute(&*self.pool)
                .await?;
        }

        // Start downloads up to concurrency limit
        for _ in 0..self.max_concurrent {
            if self.try_start_next_download().await.is_err() {
                break;
            }
        }

        Ok(())
    }

    /// Fill any free download slots from the queued tasks. Safe to call
    /// repeatedly (e.g. after a download finishes or fails) to keep the queue
    /// advancing without relying on the next enqueue or an app restart.
    pub async fn start_pending_downloads(&self) -> Result<()> {
        for _ in 0..self.max_concurrent {
            if self.try_start_next_download().await.is_err() {
                break;
            }
        }

        Ok(())
    }

    // ========================================================================
    // Internal Methods
    // ========================================================================

    /// Try to start the next queued download if slots available
    ///
    /// Holds the active-downloads lock from the capacity check until the worker is
    /// registered, and claims the row (`queued` → `downloading`) with a conditional
    /// update, so two concurrent calls can't start two workers on the same file and a
    /// pause can't slip between the claim and the registration.
    ///
    /// Starts the oldest queued task that can run now. A task whose own worker is still
    /// stopping, or whose `download_path` another worker is writing, stays queued: a
    /// second writer would truncate the file under the first (`reconcile_partial`) and
    /// both would append to it. Two tasks for one file happen when a book is enqueued
    /// again while an older task for it is paused, and the auto-resume resumes both.
    async fn try_start_next_download(&self) -> Result<()> {
        let mut active = self.active_downloads.write().await;
        if active.len() >= self.max_concurrent {
            return Ok(());
        }

        let rows = sqlx::query(
            "SELECT * FROM DownloadTasks WHERE status = ? ORDER BY created_at ASC"
        )
        .bind(TaskStatus::Queued.as_str())
        .fetch_all(&*self.pool)
        .await?;

        for row in rows {
            let mut task = self.row_to_task(row)?;
            if active.contains_key(&task.task_id) {
                // A stopped worker for this task is still winding down; its end handler
                // starts the task once it has exited.
                continue;
            }
            if !task.download_path.is_empty()
                && active.values().any(|a| a.download_path == task.download_path)
            {
                log::warn!(
                    "download {}: another task is writing {}; leaving it queued",
                    task.task_id,
                    task.download_path
                );
                continue;
            }

            let claimed = sqlx::query(
                "UPDATE DownloadTasks SET status = ?, started_at = COALESCE(started_at, ?) \
                 WHERE task_id = ? AND status = ?",
            )
            .bind(TaskStatus::Downloading.as_str())
            .bind(chrono::Utc::now().to_rfc3339())
            .bind(&task.task_id)
            .bind(TaskStatus::Queued.as_str())
            .execute(&*self.pool)
            .await?;
            if claimed.rows_affected() == 0 {
                continue;
            }
            task.status = TaskStatus::Downloading;

            let task_id = task.task_id.clone();
            let download_path = task.download_path.clone();
            let cancel = CancellationToken::new();
            let generation = WORKER_GENERATION.fetch_add(1, Ordering::Relaxed);
            let (exited_tx, exited) = watch::channel(());
            self.spawn_worker(task, cancel.clone(), generation, exited_tx);
            active.insert(task_id, ActiveDownload { cancel, generation, download_path, exited });
            return Ok(());
        }
        Ok(())
    }

    /// Spawn the worker for a claimed task, and the handler that records its result.
    ///
    /// `exited` is dropped once the worker has left the active map, which is what
    /// [`Self::stop_worker`] waits for.
    fn spawn_worker(
        &self,
        mut task: DownloadTask,
        cancel: CancellationToken,
        generation: u64,
        exited: watch::Sender<()>,
    ) {
        let manager = self.clone();
        let pool = Arc::clone(&self.pool);
        let semaphore = Arc::clone(&self.semaphore);
        let callbacks = Arc::clone(&self.progress_callbacks);
        let active = Arc::clone(&self.active_downloads);
        let http = self.http.clone();
        let policy = self.retry_policy;

        tokio::spawn(async move {
            let permit = tokio::select! {
                permit = semaphore.acquire_owned() => permit.ok(),
                _ = cancel.cancelled() => None,
            };
            let result = match permit {
                Some(_permit) => {
                    Self::download_worker(&mut task, &pool, &callbacks, &http, &policy, &cancel)
                        .await
                }
                None => Ok(WorkerOutcome::Stopped),
            };
            let stopped = matches!(result, Ok(WorkerOutcome::Stopped));

            match result {
                Ok(WorkerOutcome::Completed) => {
                    // A pause that raced the last byte may already have written `paused`;
                    // the verified-complete file wins, or the task could never resume
                    // (nothing is left to download).
                    let completed = sqlx::query(
                        "UPDATE DownloadTasks SET status = ?, completed_at = ? \
                         WHERE task_id = ? AND status IN (?, ?)",
                    )
                    .bind(TaskStatus::Completed.as_str())
                    .bind(chrono::Utc::now().to_rfc3339())
                    .bind(&task.task_id)
                    .bind(TaskStatus::Downloading.as_str())
                    .bind(TaskStatus::Paused.as_str())
                    .execute(&*pool)
                    .await;
                    if matches!(&completed, Ok(r) if r.rows_affected() > 0) {
                        if let Some(cb) = callbacks.read().await.get(&task.task_id) {
                            task.status = TaskStatus::Completed;
                            cb(task.clone());
                        }
                    }
                }
                Ok(WorkerOutcome::Stopped) => {
                    // Pause or cancel stopped it and owns the status. Writing anything
                    // here is what made a paused part look completed.
                }
                Err(e) => {
                    let failed = sqlx::query(
                        "UPDATE DownloadTasks SET status = ?, error = ? \
                         WHERE task_id = ? AND status = ?",
                    )
                    .bind(TaskStatus::Failed.as_str())
                    .bind(e.to_string())
                    .bind(&task.task_id)
                    .bind(TaskStatus::Downloading.as_str())
                    .execute(&*pool)
                    .await;
                    if matches!(&failed, Ok(r) if r.rows_affected() > 0) {
                        if let Some(cb) = callbacks.read().await.get(&task.task_id) {
                            task.status = TaskStatus::Failed;
                            task.error = Some(e.to_string());
                            cb(task.clone());
                        }
                    }
                }
            }

            // Remove from active, unless a newer worker for this task has taken the slot.
            {
                let mut active = active.write().await;
                if active.get(&task.task_id).is_some_and(|a| a.generation == generation) {
                    active.remove(&task.task_id);
                }
            }
            drop(exited);

            // Resumed while this worker was still stopping: the resume found the task
            // held and left it queued, so start it now that the file is free.
            if stopped {
                let requeued = sqlx::query_scalar::<_, String>(
                    "SELECT status FROM DownloadTasks WHERE task_id = ?",
                )
                .bind(&task.task_id)
                .fetch_optional(&*pool)
                .await
                .ok()
                .flatten()
                .is_some_and(|status| status == TaskStatus::Queued.as_str());
                if requeued {
                    if let Err(e) = manager.start_pending_downloads().await {
                        log::warn!(
                            "download {}: could not restart after stopping: {e}",
                            task.task_id
                        );
                    }
                }
            }
        });
    }

    /// Download one task into `task.download_path`, resuming what is there.
    async fn download_worker(
        task: &mut DownloadTask,
        pool: &SqlitePool,
        callbacks: &RwLock<HashMap<String, ProgressCallback>>,
        http: &reqwest::Client,
        policy: &RetryPolicy,
        cancel: &CancellationToken,
    ) -> Result<WorkerOutcome> {
        let path = Path::new(&task.download_path).to_path_buf();
        Self::reconcile_partial(task, pool, &path).await?;

        let headers = header_map(&task.request_headers).map_err(to_libation_error)?;
        let label = format!("download {}", task.task_id);
        let url = task.download_url.clone();
        // The Android engine has no licence size to hand (Kotlin enqueues the URL), so a
        // response without a length is accepted as it always was.
        let fetch = Fetch { url: &url, headers: &headers, partial: &path, label: &label, expected_len: None };
        let result = {
            let mut sink = TaskSink { pool, task: &mut *task, callbacks, last_write: None };
            fetch_resumable(http, &fetch, &mut sink, policy, cancel).await
        };

        // Record what is really on disk, whatever happened: a later resume starts there.
        let on_disk = fs::metadata(&path).await.map(|m| m.len()).unwrap_or(0);
        task.bytes_downloaded = on_disk;
        sqlx::query("UPDATE DownloadTasks SET bytes_downloaded = ?, total_bytes = ? WHERE task_id = ?")
            .bind(on_disk as i64)
            .bind(task.total_bytes as i64)
            .bind(&task.task_id)
            .execute(pool)
            .await?;

        match result {
            Ok(_) => {
                remove_meta(&path).await;
                Ok(WorkerOutcome::Completed)
            }
            Err(e) if e.kind == FailureKind::Cancelled => Ok(WorkerOutcome::Stopped),
            Err(e) => Err(to_libation_error(e)),
        }
    }

    /// Make the partial file and `bytes_downloaded` agree before resuming. The database
    /// is written at most once a second, so it may lag the file or (after a crash) run
    /// ahead of it; the smaller of the two is what is known to be good.
    async fn reconcile_partial(task: &mut DownloadTask, pool: &SqlitePool, path: &Path) -> Result<()> {
        let on_disk = fs::metadata(path).await.map(|m| m.len()).unwrap_or(0);
        if on_disk > task.bytes_downloaded {
            log::warn!(
                "download {}: file has {on_disk} bytes, database {}; truncating",
                task.task_id,
                task.bytes_downloaded
            );
            let file = fs::OpenOptions::new().write(true).open(path).await?;
            file.set_len(task.bytes_downloaded).await?;
        } else if on_disk < task.bytes_downloaded {
            log::warn!(
                "download {}: database says {} bytes, file has {on_disk}; resuming from the file",
                task.task_id,
                task.bytes_downloaded
            );
            task.bytes_downloaded = on_disk;
            sqlx::query("UPDATE DownloadTasks SET bytes_downloaded = ? WHERE task_id = ?")
                .bind(on_disk as i64)
                .bind(&task.task_id)
                .execute(pool)
                .await?;
        }
        Ok(())
    }

    /// Update task status
    pub async fn update_task_status(&self, task_id: &str, status: TaskStatus) -> Result<()> {
        sqlx::query("UPDATE DownloadTasks SET status = ? WHERE task_id = ?")
            .bind(status.as_str())
            .bind(task_id)
            .execute(&*self.pool)
            .await?;

        Ok(())
    }

    /// Update task status and optionally set error message
    pub async fn update_task_status_with_error(&self, task_id: &str, status: TaskStatus, error: Option<&str>) -> Result<()> {
        if let Some(err_msg) = error {
            sqlx::query("UPDATE DownloadTasks SET status = ?, error = ? WHERE task_id = ?")
                .bind(status.as_str())
                .bind(err_msg)
                .bind(task_id)
                .execute(&*self.pool)
                .await?;
        } else {
            sqlx::query("UPDATE DownloadTasks SET status = ?, error = NULL WHERE task_id = ?")
                .bind(status.as_str())
                .bind(task_id)
                .execute(&*self.pool)
                .await?;
        }

        Ok(())
    }

    /// Update task status and optionally set error/output path.
    pub async fn update_task_status_with_details(
        &self,
        task_id: &str,
        status: TaskStatus,
        error: Option<&str>,
        output_path: Option<&str>,
    ) -> Result<()> {
        match (error, output_path) {
            (Some(err_msg), Some(path)) => {
                sqlx::query("UPDATE DownloadTasks SET status = ?, error = ?, output_path = ? WHERE task_id = ?")
                    .bind(status.as_str())
                    .bind(err_msg)
                    .bind(path)
                    .bind(task_id)
                    .execute(&*self.pool)
                    .await?;
            }
            (Some(err_msg), None) => {
                sqlx::query("UPDATE DownloadTasks SET status = ?, error = ? WHERE task_id = ?")
                    .bind(status.as_str())
                    .bind(err_msg)
                    .bind(task_id)
                    .execute(&*self.pool)
                    .await?;
            }
            (None, Some(path)) => {
                sqlx::query("UPDATE DownloadTasks SET status = ?, error = NULL, output_path = ? WHERE task_id = ?")
                    .bind(status.as_str())
                    .bind(path)
                    .bind(task_id)
                    .execute(&*self.pool)
                    .await?;
            }
            (None, None) => {
                sqlx::query("UPDATE DownloadTasks SET status = ?, error = NULL WHERE task_id = ?")
                    .bind(status.as_str())
                    .bind(task_id)
                    .execute(&*self.pool)
                    .await?;
            }
        }

        Ok(())
    }

    /// Re-point a paused task at a fresh source: a new download URL and the headers it
    /// needs. A paused task from before a restart holds a URL that may have expired; this
    /// keeps its partial file instead of cancelling it and starting again, when the
    /// partial can be shown to belong to the same object.
    ///
    /// Only a `paused` task changes. A `queued` one can be picked up by a worker at any
    /// moment, which reads the row (URL and partial) as it starts, so changing either under
    /// it races; a running worker has already read its URL; a finished or failed task has
    /// nothing left to fetch. Any other status returns `updated: false` and touches nothing.
    ///
    /// The partial is kept only when a resume can check it: its `.meta` sidecar holds an
    /// ETag or Last-Modified (sent as `If-Range`, so a different object answers `200` and
    /// the download restarts), and `expected_total_bytes`, when given, agrees with the
    /// task's known total. Otherwise the partial and its sidecar are deleted and the task
    /// restarts from zero (`restarted: true`): without a validator only `Content-Range`
    /// is checked, and a different object of the same length would be appended to it.
    pub async fn update_task_source(
        &self,
        task_id: &str,
        download_url: &str,
        request_headers: &HashMap<String, String>,
        expected_total_bytes: Option<u64>,
    ) -> Result<SourceUpdate> {
        let headers_json = serde_json::to_string(request_headers)
            .map_err(|e| LibationError::InvalidInput(format!("Invalid headers: {}", e)))?;
        // Unknown task ids are an error; any status but paused is "not updated".
        let task = self.get_task(task_id).await?;
        if task.status != TaskStatus::Paused {
            return Ok(SourceUpdate::default());
        }

        let partial = Path::new(&task.download_path);
        let on_disk = fs::metadata(partial).await.map(|m| m.len()).unwrap_or(0);
        let restart = if on_disk == 0 {
            false
        } else {
            let meta = read_meta(partial).await;
            let validated =
                meta.as_ref().is_some_and(|m| m.etag.is_some() || m.last_modified.is_some());
            let stored_total = Some(task.total_bytes)
                .filter(|&total| total > 0)
                .or_else(|| meta.as_ref().and_then(|m| m.total));
            let total_differs = matches!(
                (expected_total_bytes.filter(|&t| t > 0), stored_total),
                (Some(expected), Some(stored)) if expected != stored
            );
            if !validated || total_differs {
                log::info!(
                    "download {task_id}: re-pointed partial can't be checked against the new \
                     source (validator: {validated}, total differs: {total_differs}); restarting"
                );
            }
            !validated || total_differs
        };

        // The status guard is repeated in the write: a resume between the read and here
        // leaves the task alone. Progress is reset in the same statement, so a worker
        // that starts right after it truncates whatever is on disk to zero
        // (`reconcile_partial`) even before the files below are removed.
        let updated = if restart {
            sqlx::query(
                "UPDATE DownloadTasks SET download_url = ?, request_headers = ?, \
                 bytes_downloaded = 0, total_bytes = 0 WHERE task_id = ? AND status = ?",
            )
        } else {
            sqlx::query(
                "UPDATE DownloadTasks SET download_url = ?, request_headers = ? \
                 WHERE task_id = ? AND status = ?",
            )
        }
        .bind(download_url)
        .bind(&headers_json)
        .bind(task_id)
        .bind(TaskStatus::Paused.as_str())
        .execute(&*self.pool)
        .await?;
        if updated.rows_affected() == 0 {
            return Ok(SourceUpdate::default());
        }

        if restart {
            if let Err(e) = fs::remove_file(partial).await {
                if e.kind() != std::io::ErrorKind::NotFound {
                    log::warn!("download {task_id}: could not delete the old partial: {e}");
                }
            }
            remove_meta(partial).await;
        }
        Ok(SourceUpdate { updated: true, restarted: restart })
    }

    /// Store conversion keys and output directory for a task (enables retry without re-download)
    pub async fn store_conversion_keys(&self, task_id: &str, aaxc_key: &str, aaxc_iv: &str, output_directory: &str) -> Result<()> {
        sqlx::query("UPDATE DownloadTasks SET aaxc_key = ?, aaxc_iv = ?, output_directory = ? WHERE task_id = ?")
            .bind(aaxc_key)
            .bind(aaxc_iv)
            .bind(output_directory)
            .bind(task_id)
            .execute(&*self.pool)
            .await?;

        Ok(())
    }

    /// Convert database row to DownloadTask
    fn row_to_task(&self, row: sqlx::sqlite::SqliteRow) -> Result<DownloadTask> {
        let headers_json: String = row.try_get("request_headers")?;
        let request_headers: HashMap<String, String> = serde_json::from_str(&headers_json)
            .unwrap_or_default();

        let status_str: String = row.try_get("status")?;
        let status = TaskStatus::from_str(&status_str)?;

        Ok(DownloadTask {
            task_id: row.try_get("task_id")?,
            asin: row.try_get("asin")?,
            title: row.try_get("title")?,
            status,
            bytes_downloaded: row.try_get::<i64, _>("bytes_downloaded")? as u64,
            total_bytes: row.try_get::<i64, _>("total_bytes")? as u64,
            download_url: row.try_get("download_url")?,
            download_path: row.try_get("download_path")?,
            output_path: row.try_get("output_path")?,
            request_headers,
            error: row.try_get("error").ok(),
            retry_count: row.try_get("retry_count")?,
            created_at: row.try_get("created_at")?,
            started_at: row.try_get("started_at").ok(),
            completed_at: row.try_get("completed_at").ok(),
            aaxc_key: row.try_get("aaxc_key").ok(),
            aaxc_iv: row.try_get("aaxc_iv").ok(),
            output_directory: row.try_get("output_directory").ok(),
        })
    }

    /// Shorten the retry and stall timings, so tests of reconnects and stalls run fast.
    #[cfg(test)]
    fn set_retry_policy(&mut self, policy: RetryPolicy) {
        self.retry_policy = policy;
    }

    /// Shorten how long pause/cancel wait for a worker, to test a worker slow to stop.
    #[cfg(test)]
    fn set_stop_wait(&mut self, wait: Duration) {
        self.stop_wait = wait;
    }
}

/// The manager's side of the shared fetch: the validator in `<download_path>.meta`,
/// progress and the learned total in `DownloadTasks` (at most once a second, plus the
/// start and end of every attempt), and the task's progress callback.
struct TaskSink<'a> {
    pool: &'a SqlitePool,
    task: &'a mut DownloadTask,
    callbacks: &'a RwLock<HashMap<String, ProgressCallback>>,
    last_write: Option<Instant>,
}

impl TaskSink<'_> {
    async fn write_progress(&mut self) {
        let written = sqlx::query(
            "UPDATE DownloadTasks SET bytes_downloaded = ?, total_bytes = ? WHERE task_id = ?",
        )
        .bind(self.task.bytes_downloaded as i64)
        .bind(self.task.total_bytes as i64)
        .bind(&self.task.task_id)
        .execute(self.pool)
        .await;
        if let Err(e) = written {
            // Progress is advisory; the bytes on disk are recorded when the worker ends.
            log::warn!("download {}: could not record progress: {e}", self.task.task_id);
        }
        self.last_write = Some(Instant::now());
        if let Some(cb) = self.callbacks.read().await.get(&self.task.task_id) {
            cb(self.task.clone());
        }
    }
}

impl FetchSink for TaskSink<'_> {
    async fn recall(&mut self, partial: &Path) -> Option<PartMeta> {
        // A partial from before the sidecar existed: resume it without a validator. The
        // shared fetch still restarts on a 200, a wrong Content-Range start, or a length
        // that doesn't add up, so the worst case is a clean restart.
        Some(read_meta(partial).await.unwrap_or_default())
    }

    async fn remember(&mut self, partial: &Path, meta: &PartMeta) -> std::result::Result<(), PipelineError> {
        write_meta(partial, meta).await
    }

    async fn forget(&mut self, partial: &Path) {
        remove_meta(partial).await;
        self.task.bytes_downloaded = 0;
        // The total belonged to the discarded object. The restart's response sets the new
        // one; a response without a length leaves it unknown rather than stale.
        self.task.total_bytes = 0;
        self.write_progress().await;
    }

    async fn progress(&mut self, done: u64, total: Option<u64>, _rate: Option<u64>, force: bool) {
        self.task.bytes_downloaded = done;
        // The server's own figure (Content-Range, else Content-Length) replaces whatever
        // was stored: the enqueue-time value is 0 or an estimate.
        let total_changed = total.is_some_and(|t| t != self.task.total_bytes);
        if let Some(total) = total {
            self.task.total_bytes = total;
        }
        let due = self.last_write.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL);
        if force || total_changed || due {
            self.write_progress().await;
        }
    }
}

/// Map the shared fetch's failure onto the error the manager stores in `error`.
fn to_libation_error(e: PipelineError) -> LibationError {
    match e.kind {
        FailureKind::Network => LibationError::NetworkError { message: e.message, is_transient: true },
        FailureKind::Http | FailureKind::Expired => {
            LibationError::NetworkError { message: e.message, is_transient: false }
        }
        FailureKind::DiskFull | FailureKind::Io => LibationError::FileIoError(e.message),
        FailureKind::InvalidPlan | FailureKind::NotPdf => LibationError::InvalidInput(e.message),
        FailureKind::Cancelled => LibationError::Cancelled,
        FailureKind::Ffmpeg | FailureKind::Validation => LibationError::DownloadFailed(e.message),
    }
}

/// `<download_path>.meta`, the record of which object a partial download holds.
#[cfg(test)]
fn meta_path(download_path: &str) -> std::path::PathBuf {
    crate::pipeline::download::partial_meta_path(Path::new(download_path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Database;

    #[tokio::test]
    async fn test_enqueue_download() {
        let db = Database::new_in_memory().await.unwrap();
        let manager = PersistentDownloadManager::new(Arc::new(db.pool().clone()), 0).await.unwrap();

        let task_id = manager.enqueue_download(
            "B001".to_string(),
            "Test Book".to_string(),
            "https://example.com/book.aax".to_string(),
            1000,
            "/tmp/book.aax".to_string(),
            "/tmp/book.m4b".to_string(),
            HashMap::new(),
        ).await.unwrap();

        let task = manager.get_task(&task_id).await.unwrap();
        assert_eq!(task.asin, "B001");
        assert_eq!(task.status, TaskStatus::Queued);
    }

    #[tokio::test]
    async fn test_list_tasks() {
        let db = Database::new_in_memory().await.unwrap();
        let manager = PersistentDownloadManager::new(Arc::new(db.pool().clone()), 0).await.unwrap();

        manager.enqueue_download(
            "B001".to_string(), "Book 1".to_string(), "https://example.com/1".to_string(),
            1000, "/tmp/1.aax".to_string(), "/tmp/1.m4b".to_string(), HashMap::new(),
        ).await.unwrap();

        manager.enqueue_download(
            "B002".to_string(), "Book 2".to_string(), "https://example.com/2".to_string(),
            2000, "/tmp/2.aax".to_string(), "/tmp/2.m4b".to_string(), HashMap::new(),
        ).await.unwrap();

        let tasks = manager.list_tasks(None).await.unwrap();
        assert_eq!(tasks.len(), 2);
    }

    #[tokio::test]
    async fn test_pause_download() {
        let db = Database::new_in_memory().await.unwrap();
        let manager = PersistentDownloadManager::new(Arc::new(db.pool().clone()), 0).await.unwrap();

        let task_id = manager.enqueue_download(
            "B001".to_string(), "Test Book".to_string(), "https://example.com/book.aax".to_string(),
            1000, "/tmp/book.aax".to_string(), "/tmp/book.m4b".to_string(), HashMap::new(),
        ).await.unwrap();

        manager.pause_download(&task_id).await.unwrap();

        let task = manager.get_task(&task_id).await.unwrap();
        assert_eq!(task.status, TaskStatus::Paused);
    }

    // ------------------------------------------------------------ worker tests
    //
    // A one-file HTTP server on 127.0.0.1 whose misbehaviour is chosen per test, in the
    // style of `tests/pipeline_test.rs`.

    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Mode {
        /// Honour `Range`.
        Normal,
        /// Always answer 200 with the whole file.
        IgnoreRange,
        /// Honour `Range`, but close the connection after this many body bytes, although
        /// `Content-Length` announced the rest.
        CloseEvery(usize),
        /// Never send a byte past this offset. A 200 announces the full length and is cut
        /// off; a 206 carries `Content-Range` but no `Content-Length` and ends cleanly.
        StopAt(usize),
        /// The first request sends this many bytes and then hangs; later ones are normal.
        StallFirst(usize),
        /// Honour `Range`, trickling the body (4 KiB every 20 ms).
        Slow,
        /// Always answer 200 with the whole file, and close the connection after this
        /// many body bytes (archive.org's on-the-fly zips behave like this).
        IgnoreRangeCloseEvery(usize),
        /// Honour `Range`, but serve at most this many bytes per request: a complete,
        /// correctly labelled `206` (`Content-Range: bytes s-e/len`, `Content-Length`)
        /// that ends before the file does.
        Blocks(usize),
    }

    #[derive(Clone)]
    struct TestServer {
        url: String,
        file: Arc<Vec<u8>>,
        mode: Arc<Mutex<Mode>>,
        /// The `Range` header of every request, in order.
        ranges: Arc<Mutex<Vec<Option<String>>>>,
        /// The `If-Range` header of every request, in order.
        if_ranges: Arc<Mutex<Vec<Option<String>>>>,
    }

    impl TestServer {
        async fn start(file: Vec<u8>, mode: Mode) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = TestServer {
                url: format!("http://{addr}/book.aaxc"),
                file: Arc::new(file),
                mode: Arc::new(Mutex::new(mode)),
                ranges: Arc::default(),
                if_ranges: Arc::default(),
            };
            let handle = server.clone();
            tokio::spawn(async move {
                loop {
                    let Ok((socket, _)) = listener.accept().await else { break };
                    let handle = handle.clone();
                    tokio::spawn(async move {
                        let _ = handle.serve(socket).await;
                    });
                }
            });
            server
        }

        fn ranges(&self) -> Vec<Option<String>> {
            self.ranges.lock().unwrap().clone()
        }

        async fn serve(&self, mut socket: TcpStream) -> std::io::Result<()> {
            let mut request = Vec::new();
            let mut buf = [0u8; 4096];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = socket.read(&mut buf).await?;
                if n == 0 {
                    return Ok(());
                }
                request.extend_from_slice(&buf[..n]);
            }
            let text = String::from_utf8_lossy(&request).into_owned();
            let header = |name: &str| {
                text.lines()
                    .filter_map(|l| l.split_once(':'))
                    .find(|(k, _)| k.trim().eq_ignore_ascii_case(name))
                    .map(|(_, v)| v.trim().to_string())
            };
            let range = header("range");
            self.if_ranges.lock().unwrap().push(header("if-range"));
            let first = {
                let mut ranges = self.ranges.lock().unwrap();
                ranges.push(range.clone());
                ranges.len() == 1
            };
            let mode = *self.mode.lock().unwrap();
            let len = self.file.len();
            let requested = range
                .as_deref()
                .and_then(|r| r.strip_prefix("bytes="))
                .and_then(|r| r.strip_suffix('-'))
                .and_then(|r| r.parse::<usize>().ok());
            let start = match (mode, requested) {
                (Mode::IgnoreRange | Mode::IgnoreRangeCloseEvery(_), _) | (_, None) => None,
                (_, Some(start)) => Some(start),
            };

            if let Some(start) = start.filter(|s| *s >= len) {
                let _ = start;
                let head = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{len}\r\n\
                     Content-Length: 0\r\nConnection: close\r\n\r\n"
                );
                return socket.write_all(head.as_bytes()).await;
            }
            let from = start.unwrap_or(0);
            if let (Mode::Blocks(n), Some(s)) = (mode, start) {
                let end = (s + n).min(len);
                let head = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {s}-{}/{len}\r\n\
                     Content-Length: {}\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n",
                    end - 1,
                    end - s
                );
                socket.write_all(head.as_bytes()).await?;
                socket.write_all(&self.file[s..end]).await?;
                socket.flush().await?;
                return socket.shutdown().await;
            }
            let mut head = match start {
                Some(s) => format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {s}-{}/{len}\r\n",
                    len - 1
                ),
                None => "HTTP/1.1 200 OK\r\n".to_string(),
            };
            let stop_at_206 = matches!(mode, Mode::StopAt(_)) && start.is_some();
            if !stop_at_206 {
                head.push_str(&format!("Content-Length: {}\r\n", len - from));
            }
            head.push_str("ETag: \"v1\"\r\nConnection: close\r\n\r\n");
            socket.write_all(head.as_bytes()).await?;

            let body = &self.file[from..];
            match mode {
                Mode::Normal | Mode::IgnoreRange | Mode::Blocks(_) => socket.write_all(body).await?,
                Mode::CloseEvery(n) | Mode::IgnoreRangeCloseEvery(n) => {
                    socket.write_all(&body[..n.min(body.len())]).await?
                }
                Mode::StopAt(p) => socket.write_all(&self.file[from..p.max(from).min(len)]).await?,
                Mode::StallFirst(n) if first => {
                    socket.write_all(&body[..n.min(body.len())]).await?;
                    socket.flush().await?;
                    tokio::time::sleep(Duration::from_secs(30)).await;
                }
                Mode::StallFirst(_) => socket.write_all(body).await?,
                Mode::Slow => {
                    for chunk in body.chunks(4096) {
                        socket.write_all(chunk).await?;
                        socket.flush().await?;
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                }
            }
            socket.flush().await?;
            socket.shutdown().await
        }
    }

    /// Recognisable, non-repeating content, so a misplaced byte range shows.
    fn book_bytes(len: usize) -> Vec<u8> {
        (0..len).map(|i| ((i * 7 + i / 251) % 256) as u8).collect()
    }

    fn fast_policy() -> RetryPolicy {
        RetryPolicy {
            stall_timeout: Duration::from_millis(500),
            max_attempts: 3,
            base_backoff: Duration::from_millis(10),
            max_backoff: Duration::from_millis(50),
        }
    }

    async fn test_manager(max_concurrent: usize) -> PersistentDownloadManager {
        let db = Database::new_in_memory().await.unwrap();
        let mut manager =
            PersistentDownloadManager::new(Arc::new(db.pool().clone()), max_concurrent).await.unwrap();
        manager.set_retry_policy(fast_policy());
        manager
    }

    async fn enqueue(manager: &PersistentDownloadManager, url: &str, path: &Path) -> String {
        manager
            .enqueue_download(
                "B0TEST".to_string(),
                "Test Book".to_string(),
                url.to_string(),
                0,
                path.to_string_lossy().into_owned(),
                String::new(),
                HashMap::new(),
            )
            .await
            .unwrap()
    }

    /// Poll until the task leaves `downloading` (or `queued`).
    async fn wait_settled(manager: &PersistentDownloadManager, task_id: &str) -> DownloadTask {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let task = manager.get_task(task_id).await.unwrap();
            if !matches!(task.status, TaskStatus::Downloading | TaskStatus::Queued) {
                // Let the handler drop its active-downloads entry.
                for _ in 0..100 {
                    if manager.get_active_count().await == 0 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                return task;
            }
            assert!(Instant::now() < deadline, "task never settled: {task:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// A partial download from an earlier run, as the database and disk would hold it.
    async fn seed_partial(
        manager: &PersistentDownloadManager,
        url: &str,
        path: &Path,
        bytes: &[u8],
        total: u64,
    ) -> String {
        std::fs::write(path, bytes).unwrap();
        let task_id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO DownloadTasks (task_id, asin, title, status, bytes_downloaded, \
             total_bytes, download_url, download_path, output_path, request_headers, created_at) \
             VALUES (?, 'B0TEST', 'Test Book', 'paused', ?, ?, ?, ?, '', '{}', ?)",
        )
        .bind(&task_id)
        .bind(bytes.len() as i64)
        .bind(total as i64)
        .bind(url)
        .bind(path.to_string_lossy().as_ref())
        .bind(chrono::Utc::now().to_rfc3339())
        .execute(&*manager.pool)
        .await
        .unwrap();
        task_id
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn downloads_and_verifies_a_whole_file() {
        let book = book_bytes(200_000);
        let server = TestServer::start(book.clone(), Mode::Normal).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.aaxc");
        let manager = test_manager(1).await;

        let task_id = enqueue(&manager, &server.url, &path).await;
        let task = wait_settled(&manager, &task_id).await;

        assert_eq!(task.status, TaskStatus::Completed);
        assert_eq!(task.bytes_downloaded, book.len() as u64);
        assert_eq!(task.total_bytes, book.len() as u64);
        assert_eq!(std::fs::read(&path).unwrap(), book);
        assert!(!meta_path(&task.download_path).exists(), "sidecar removed once complete");
    }

    /// Bug 1: a `200` to a ranged resume must replace the partial, not be appended to it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_200_to_a_resume_restarts_from_zero() {
        let book = book_bytes(150_000);
        let server = TestServer::start(book.clone(), Mode::IgnoreRange).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.aaxc");
        let manager = test_manager(1).await;
        let task_id =
            seed_partial(&manager, &server.url, &path, &book[..40_000], book.len() as u64).await;

        manager.resume_download(&task_id).await.unwrap();
        let task = wait_settled(&manager, &task_id).await;

        assert_eq!(server.ranges()[0].as_deref(), Some("bytes=40000-"));
        assert_eq!(task.status, TaskStatus::Completed);
        assert_eq!(std::fs::read(&path).unwrap(), book, "the partial must not be appended to");
        assert_eq!(task.bytes_downloaded, book.len() as u64);
    }

    /// Only a paused task takes a new source: a queued one races the worker that reads
    /// its row, and a running, finished or failed one has nothing to re-point.
    #[tokio::test]
    async fn update_task_source_changes_only_paused_tasks() {
        let manager = test_manager(0).await;
        let dir = tempfile::tempdir().unwrap();
        let headers: HashMap<String, String> =
            [("User-Agent".to_string(), "fresh".to_string())].into_iter().collect();

        let paused = enqueue(&manager, "https://old/paused", &dir.path().join("p")).await;
        manager.pause_download(&paused).await.unwrap();
        let update = manager.update_task_source(&paused, "https://new/p", &headers, None).await;
        assert_eq!(update.unwrap(), SourceUpdate { updated: true, restarted: false });
        let task = manager.get_task(&paused).await.unwrap();
        assert_eq!(task.download_url, "https://new/p");
        assert_eq!(task.request_headers, headers);
        assert_eq!(task.status, TaskStatus::Paused, "the status is left alone");

        for status in
            [TaskStatus::Queued, TaskStatus::Downloading, TaskStatus::Completed, TaskStatus::Failed]
        {
            let id = enqueue(&manager, "https://old/x", &dir.path().join(status.as_str())).await;
            manager.update_task_status(&id, status.clone()).await.unwrap();
            let update = manager.update_task_source(&id, "https://new/x", &headers, None).await;
            assert_eq!(update.unwrap(), SourceUpdate::default(), "{status:?}");
            assert_eq!(manager.get_task(&id).await.unwrap().download_url, "https://old/x");
        }

        assert!(manager
            .update_task_source("no-such-task", "https://new", &headers, None)
            .await
            .is_err());
    }

    /// A paused task whose URL has gone dead keeps its partial when re-pointed at a fresh
    /// URL for the same object (its sidecar's ETag matches): the resume asks for the
    /// remaining bytes only.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_repointed_paused_task_resumes_its_partial_from_the_new_url() {
        let book = book_bytes(150_000);
        let len = book.len() as u64;
        let server = TestServer::start(book.clone(), Mode::Normal).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.aaxc");
        let manager = test_manager(1).await;
        // Nothing listens on port 9: the old, expired URL.
        let task_id =
            seed_partial(&manager, "http://127.0.0.1:9/expired.aaxc", &path, &book[..60_000], len)
                .await;
        let meta = PartMeta { total: Some(len), etag: Some("\"v1\"".into()), last_modified: None };
        write_meta(&path, &meta).await.unwrap();

        let update =
            manager.update_task_source(&task_id, &server.url, &HashMap::new(), Some(len)).await;
        assert_eq!(update.unwrap(), SourceUpdate { updated: true, restarted: false });
        manager.resume_download(&task_id).await.unwrap();
        let task = wait_settled(&manager, &task_id).await;

        assert_eq!(server.ranges()[0].as_deref(), Some("bytes=60000-"));
        assert_eq!(server.if_ranges.lock().unwrap()[0].as_deref(), Some("\"v1\""));
        assert_eq!(task.status, TaskStatus::Completed);
        assert_eq!(std::fs::read(&path).unwrap(), book);
    }

    /// A partial with no sidecar can't be checked against a new source: only
    /// `Content-Range` would be, and a different object of the same length passes that.
    /// Re-pointing it deletes the partial and the download starts from zero, so the new
    /// object's bytes are never appended to the old one's.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_repointed_partial_without_a_validator_restarts_from_zero() {
        let new_object = book_bytes(150_000);
        let len = new_object.len() as u64;
        let server = TestServer::start(new_object.clone(), Mode::Normal).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.aaxc");
        let manager = test_manager(1).await;
        // 60 000 bytes of another object of the same length, and no sidecar.
        let task_id =
            seed_partial(&manager, "http://127.0.0.1:9/expired.aaxc", &path, &[0xAA; 60_000], len)
                .await;

        let update = manager.update_task_source(&task_id, &server.url, &HashMap::new(), None).await;
        assert_eq!(update.unwrap(), SourceUpdate { updated: true, restarted: true });
        assert!(!path.exists(), "the unverifiable partial is gone");
        let task = manager.get_task(&task_id).await.unwrap();
        assert_eq!((task.bytes_downloaded, task.total_bytes), (0, 0));

        manager.resume_download(&task_id).await.unwrap();
        let task = wait_settled(&manager, &task_id).await;

        assert_eq!(server.ranges(), vec![None], "fetched whole, not resumed");
        assert_eq!(task.status, TaskStatus::Completed, "{:?}", task.error);
        assert_eq!(std::fs::read(&path).unwrap(), new_object);
    }

    /// A sidecar with a validator, but the new source is a different size than the task
    /// recorded: a different object, so the partial goes and the download restarts.
    #[tokio::test]
    async fn a_repointed_partial_of_another_size_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.aaxc");
        let manager = test_manager(0).await;
        let task_id =
            seed_partial(&manager, "http://127.0.0.1:9/old.aaxc", &path, &[1; 1_000], 5_000).await;
        let meta = PartMeta { total: Some(5_000), etag: Some("\"v1\"".into()), last_modified: None };
        write_meta(&path, &meta).await.unwrap();

        let update =
            manager.update_task_source(&task_id, "http://new", &HashMap::new(), Some(6_000)).await;
        assert_eq!(update.unwrap(), SourceUpdate { updated: true, restarted: true });
        assert!(!path.exists());
        assert!(!meta_path(&path.to_string_lossy()).exists());
        let task = manager.get_task(&task_id).await.unwrap();
        assert_eq!((task.bytes_downloaded, task.total_bytes), (0, 0));
        assert_eq!(task.download_url, "http://new");
    }

    /// A partial from before the `.meta` sidecar existed still resumes with `Range`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_legacy_partial_without_sidecar_resumes() {
        let book = book_bytes(150_000);
        let server = TestServer::start(book.clone(), Mode::Normal).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.aaxc");
        let manager = test_manager(1).await;
        let task_id =
            seed_partial(&manager, &server.url, &path, &book[..60_000], book.len() as u64).await;

        manager.resume_download(&task_id).await.unwrap();
        let task = wait_settled(&manager, &task_id).await;

        assert_eq!(server.ranges(), vec![Some("bytes=60000-".to_string())]);
        assert_eq!(task.status, TaskStatus::Completed);
        assert_eq!(std::fs::read(&path).unwrap(), book);
    }

    /// The database runs ahead of the file (a crash before the buffer reached disk):
    /// resume from what the file really holds.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resume_trusts_the_shorter_of_file_and_database() {
        let book = book_bytes(150_000);
        let server = TestServer::start(book.clone(), Mode::Normal).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.aaxc");
        let manager = test_manager(1).await;
        let task_id =
            seed_partial(&manager, &server.url, &path, &book[..50_000], book.len() as u64).await;
        sqlx::query("UPDATE DownloadTasks SET bytes_downloaded = 70000 WHERE task_id = ?")
            .bind(&task_id)
            .execute(&*manager.pool)
            .await
            .unwrap();

        manager.resume_download(&task_id).await.unwrap();
        let task = wait_settled(&manager, &task_id).await;

        assert_eq!(server.ranges(), vec![Some("bytes=50000-".to_string())]);
        assert_eq!(task.status, TaskStatus::Completed);
        assert_eq!(std::fs::read(&path).unwrap(), book);
    }

    /// Bugs 2 and 3: the connection keeps dropping before the announced length; each
    /// drop reconnects with a new `Range` until the file is whole.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropped_connections_reconnect_and_resume() {
        let book = book_bytes(100_000);
        let server = TestServer::start(book.clone(), Mode::CloseEvery(30_000)).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.aaxc");
        let manager = test_manager(1).await;

        let task_id = enqueue(&manager, &server.url, &path).await;
        let task = wait_settled(&manager, &task_id).await;

        assert_eq!(task.status, TaskStatus::Completed, "{:?}", task.error);
        assert_eq!(std::fs::read(&path).unwrap(), book);
        assert_eq!(
            server.ranges(),
            vec![
                None,
                Some("bytes=30000-".to_string()),
                Some("bytes=60000-".to_string()),
                Some("bytes=90000-".to_string()),
            ]
        );
    }

    /// Bug 2: a body that ends short of the announced total is never marked completed.
    /// The 206s here end cleanly (no error from the stream), and only `Content-Range`
    /// says the file is longer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_truncated_download_fails_and_keeps_its_partial() {
        let book = book_bytes(100_000);
        let server = TestServer::start(book.clone(), Mode::StopAt(64_000)).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.aaxc");
        let manager = test_manager(1).await;
        // Resuming makes every response a 206 that ends cleanly at 64 000; the old
        // worker marked that completed.
        let task_id =
            seed_partial(&manager, &server.url, &path, &book[..20_000], book.len() as u64).await;

        manager.resume_download(&task_id).await.unwrap();
        let task = wait_settled(&manager, &task_id).await;

        assert_eq!(task.status, TaskStatus::Failed);
        let error = task.error.unwrap_or_default();
        assert!(error.contains("64000 of 100000"), "{error}");
        assert_eq!(task.bytes_downloaded, 64_000);
        assert_eq!(task.total_bytes, 100_000);
        assert_eq!(std::fs::read(&path).unwrap(), &book[..64_000]);
        // First request, then the bounded reconnects that gained nothing.
        // The first response gained bytes and counts as attempt one; the rest gained
        // nothing.
        assert_eq!(server.ranges().len(), fast_policy().max_attempts as usize);

        // The partial is resumable once the server behaves.
        *server.mode.lock().unwrap() = Mode::Normal;
        manager.retry_download(&task_id).await.unwrap();
        let task = wait_settled(&manager, &task_id).await;
        assert_eq!(task.status, TaskStatus::Completed);
        assert_eq!(std::fs::read(&path).unwrap(), book);
        assert_eq!(server.ranges().last().unwrap().as_deref(), Some("bytes=64000-"));
    }

    /// A server that serves large files in blocks: every `206` is whole and correctly
    /// labelled but ends before the file does. The next range is requested at once — a
    /// backoff per block (Libation 0debb98d) would make this take minutes; here the
    /// backoff is set to 30 s, so any backoff at all fails the deadline.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn whole_short_ranges_are_followed_without_backoff() {
        let book = book_bytes(400_000);
        let server = TestServer::start(book.clone(), Mode::Blocks(76_000)).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.aaxc");
        let mut manager = test_manager(1).await;
        manager.set_retry_policy(RetryPolicy {
            base_backoff: Duration::from_secs(30),
            max_backoff: Duration::from_secs(30),
            ..fast_policy()
        });
        let task_id =
            seed_partial(&manager, &server.url, &path, &book[..20_000], book.len() as u64).await;

        let started = Instant::now();
        manager.resume_download(&task_id).await.unwrap();
        let task = wait_settled(&manager, &task_id).await;

        assert_eq!(task.status, TaskStatus::Completed, "{:?}", task.error);
        assert!(started.elapsed() < Duration::from_secs(10), "backed off: {:?}", started.elapsed());
        assert_eq!(std::fs::read(&path).unwrap(), book);
        // 20 000 → 400 000 in 76 000-byte blocks (each at least MIN_BLOCK): five ranges,
        // more than max_attempts.
        assert_eq!(server.ranges().len(), 5, "{:?}", server.ranges());
    }

    /// Bug 4: a socket that stops sending is abandoned after the stall timeout and the
    /// download reconnects instead of hanging forever.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stalled_response_times_out_and_reconnects() {
        let book = book_bytes(100_000);
        let server = TestServer::start(book.clone(), Mode::StallFirst(20_000)).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.aaxc");
        let manager = test_manager(1).await;

        let task_id = enqueue(&manager, &server.url, &path).await;
        let task = wait_settled(&manager, &task_id).await;

        assert_eq!(task.status, TaskStatus::Completed, "{:?}", task.error);
        assert_eq!(std::fs::read(&path).unwrap(), book);
        assert_eq!(server.ranges(), vec![None, Some("bytes=20000-".to_string())]);
    }

    /// Bug 5: pausing mid-download leaves the task paused with its partial intact, never
    /// completed, and fires no completion callback; resuming finishes it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pause_mid_download_is_not_completion() {
        let book = book_bytes(400_000);
        let server = TestServer::start(book.clone(), Mode::Slow).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.aaxc");
        let manager = test_manager(1).await;

        let task_id = enqueue(&manager, &server.url, &path).await;
        let seen: Arc<Mutex<Vec<TaskStatus>>> = Arc::default();
        let log = Arc::clone(&seen);
        manager
            .register_progress_callback(
                task_id.clone(),
                Box::new(move |task| log.lock().unwrap().push(task.status)),
            )
            .await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        manager.pause_download(&task_id).await.unwrap();

        let task = manager.get_task(&task_id).await.unwrap();
        assert_eq!(task.status, TaskStatus::Paused);
        // `row_to_task` reads a NULL column as "" (pre-existing).
        assert!(task.completed_at.as_deref().unwrap_or("").is_empty(), "{task:?}");
        assert!(task.bytes_downloaded > 0 && task.bytes_downloaded < book.len() as u64);
        let on_disk = std::fs::read(&path).unwrap();
        assert_eq!(on_disk.len() as u64, task.bytes_downloaded, "database matches the file");
        assert_eq!(on_disk, &book[..on_disk.len()]);
        assert!(meta_path(&task.download_path).exists(), "validator kept for the resume");
        assert_eq!(manager.get_active_count().await, 0);
        // Still paused once the stopped worker has had every chance to write something.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(manager.get_task(&task_id).await.unwrap().status, TaskStatus::Paused);
        assert!(!seen.lock().unwrap().contains(&TaskStatus::Completed));

        *server.mode.lock().unwrap() = Mode::Normal;
        manager.resume_download(&task_id).await.unwrap();
        let task = wait_settled(&manager, &task_id).await;
        assert_eq!(task.status, TaskStatus::Completed);
        assert_eq!(std::fs::read(&path).unwrap(), book);
        assert_eq!(
            server.ranges().last().unwrap().as_deref(),
            Some(format!("bytes={}-", on_disk.len()).as_str())
        );
        assert!(seen.lock().unwrap().contains(&TaskStatus::Completed));
    }

    /// Bug 5: cancelling mid-download removes the task and its files, and nothing is
    /// marked completed afterwards.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancel_mid_download_is_not_completion() {
        let book = book_bytes(400_000);
        let server = TestServer::start(book, Mode::Slow).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.aaxc");
        let manager = test_manager(1).await;

        let task_id = enqueue(&manager, &server.url, &path).await;
        let seen: Arc<Mutex<Vec<TaskStatus>>> = Arc::default();
        let log = Arc::clone(&seen);
        manager
            .register_progress_callback(
                task_id.clone(),
                Box::new(move |task| log.lock().unwrap().push(task.status)),
            )
            .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        manager.cancel_download(&task_id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;

        assert!(manager.get_task(&task_id).await.is_err(), "task row deleted");
        assert!(!path.exists());
        assert!(!meta_path(&path.to_string_lossy()).exists());
        let seen = seen.lock().unwrap();
        assert!(!seen.contains(&TaskStatus::Completed) && !seen.contains(&TaskStatus::Failed));
    }

    /// Pausing a task that is still waiting for a download slot keeps it from starting.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pause_while_waiting_for_a_slot_never_starts() {
        let book = book_bytes(400_000);
        let server = TestServer::start(book, Mode::Slow).await;
        let dir = tempfile::tempdir().unwrap();
        let manager = test_manager(1).await;

        let first = enqueue(&manager, &server.url, &dir.path().join("a.aaxc")).await;
        let second = enqueue(&manager, &server.url, &dir.path().join("b.aaxc")).await;
        assert_eq!(manager.get_task(&second).await.unwrap().status, TaskStatus::Queued);
        for _ in 0..200 {
            if !server.ranges().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        manager.pause_download(&second).await.unwrap();
        manager.pause_download(&first).await.unwrap();
        manager.start_pending_downloads().await.unwrap();

        assert_eq!(manager.get_task(&second).await.unwrap().status, TaskStatus::Paused);
        assert!(!dir.path().join("b.aaxc").exists());
        assert_eq!(server.ranges().len(), 1, "only the first task ever requested");
    }

    use std::sync::atomic::AtomicBool;

    /// Poll until the task reaches `status`.
    async fn wait_status(
        manager: &PersistentDownloadManager,
        task_id: &str,
        status: TaskStatus,
    ) -> DownloadTask {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let task = manager.get_task(task_id).await.unwrap();
            if task.status == status {
                return task;
            }
            assert!(Instant::now() < deadline, "task never became {status:?}: {task:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Poll until `done` holds.
    async fn wait_until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting until {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// A progress callback that blocks the worker while `hold` is set, the way a worker
    /// busy elsewhere can't see a cancel yet. `held` is raised once it blocks.
    fn holding_callback(
        hold: &Arc<AtomicBool>,
        held: &Arc<AtomicBool>,
        when: impl Fn(&DownloadTask) -> bool + Send + Sync + 'static,
    ) -> ProgressCallback {
        let (hold, held) = (Arc::clone(hold), Arc::clone(held));
        Box::new(move |task| {
            if hold.load(Ordering::SeqCst) && when(&task) {
                held.store(true, Ordering::SeqCst);
                while hold.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        })
    }

    /// A server that ignores `Range` and drops every connection part way: each attempt
    /// restarts from zero and gets no further than the last, which is no progress. It
    /// used to count as progress (bytes past the restart's zero), so this retried forever.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ignoring_range_and_dropping_every_time_gives_up() {
        let book = book_bytes(100_000);
        let server = TestServer::start(book, Mode::IgnoreRangeCloseEvery(30_000)).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.zip");
        let manager = test_manager(1).await;

        let task_id = enqueue(&manager, &server.url, &path).await;
        let task = wait_settled(&manager, &task_id).await;

        assert_eq!(task.status, TaskStatus::Failed, "{task:?}");
        // The first attempt gained 30 000 bytes; the next two restarted and gained nothing.
        assert_eq!(
            server.ranges(),
            vec![None, Some("bytes=30000-".to_string()), Some("bytes=30000-".to_string())]
        );
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 30_000);
    }

    /// A worker slower to stop than the pause's wait used to lose its active entry while
    /// still writing, so a resume started a second worker on the same file. It now keeps
    /// the task until it exits, and then starts the resumed task itself.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn resume_while_the_old_worker_is_still_stopping_waits_for_it() {
        let book = book_bytes(1_000_000);
        let server = TestServer::start(book.clone(), Mode::Slow).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.aaxc");
        let mut manager = test_manager(1).await;
        manager.set_stop_wait(Duration::from_millis(20));

        let task_id = enqueue(&manager, &server.url, &path).await;
        let (hold, held) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicBool::new(false)));
        // Block once some bytes are in, so the resume has a partial to continue.
        let some_bytes = |t: &DownloadTask| t.bytes_downloaded > 0;
        manager
            .register_progress_callback(task_id.clone(), holding_callback(&hold, &held, some_bytes))
            .await;
        wait_until("the worker blocks", || held.load(Ordering::SeqCst)).await;

        manager.pause_download(&task_id).await.unwrap();
        assert_eq!(manager.get_task(&task_id).await.unwrap().status, TaskStatus::Paused);
        assert_eq!(manager.get_active_count().await, 1, "the stopping worker keeps its entry");

        manager.resume_download(&task_id).await.unwrap();
        assert_eq!(manager.get_task(&task_id).await.unwrap().status, TaskStatus::Queued);
        assert_eq!(server.ranges().len(), 1, "no second writer while the first is stopping");

        hold.store(false, Ordering::SeqCst);
        let task = wait_status(&manager, &task_id, TaskStatus::Completed).await;
        assert_eq!(std::fs::read(&path).unwrap(), book);
        assert_eq!(task.bytes_downloaded, book.len() as u64);
        let ranges = server.ranges();
        assert_eq!(ranges.len(), 2, "{ranges:?}");
        assert!(ranges[1].as_deref().is_some_and(|r| r != "bytes=0-"), "{ranges:?}");
    }

    /// Two tasks for one file (a book enqueued again while an old task for it was paused):
    /// the second waits until the first's worker is done instead of truncating the file
    /// under it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_second_task_for_the_same_file_waits_for_the_first() {
        let book = book_bytes(400_000);
        let server = TestServer::start(book.clone(), Mode::Slow).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.aaxc");
        let manager = test_manager(2).await;

        let first = enqueue(&manager, &server.url, &path).await;
        wait_until("the first task requests", || !server.ranges().is_empty()).await;
        let second = enqueue(&manager, &server.url, &path).await;
        assert_eq!(manager.get_task(&second).await.unwrap().status, TaskStatus::Queued);

        let task = wait_settled(&manager, &first).await;
        assert_eq!(task.status, TaskStatus::Completed);
        assert_eq!(std::fs::read(&path).unwrap(), book, "the first download is intact");
        assert_eq!(server.ranges().len(), 1, "the second never ran alongside the first");
        assert_eq!(manager.get_task(&second).await.unwrap().status, TaskStatus::Queued);

        // Once the file is free, the second runs as usual.
        manager.start_pending_downloads().await.unwrap();
        let task = wait_settled(&manager, &second).await;
        assert_eq!(task.status, TaskStatus::Completed);
        assert_eq!(std::fs::read(&path).unwrap(), book);
    }

    /// A partial that already holds every byte (the app died between the last byte and
    /// the status write): the resume gets a 416 and the task completes without a
    /// download.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_416_on_a_complete_partial_completes_it() {
        let book = book_bytes(120_000);
        let len = book.len() as u64;
        let server = TestServer::start(book.clone(), Mode::Normal).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.aaxc");
        let manager = test_manager(1).await;
        let task_id = seed_partial(&manager, &server.url, &path, &book, len).await;
        let meta = PartMeta { total: Some(len), etag: Some("\"v1\"".into()), last_modified: None };
        write_meta(&path, &meta).await.unwrap();
        // As `resume_all_pending` leaves an interrupted task.
        manager.update_task_status(&task_id, TaskStatus::Queued).await.unwrap();

        manager.start_pending_downloads().await.unwrap();
        let task = wait_settled(&manager, &task_id).await;

        assert_eq!(task.status, TaskStatus::Completed, "{:?}", task.error);
        assert_eq!(server.ranges(), vec![Some(format!("bytes={len}-"))]);
        assert_eq!(std::fs::read(&path).unwrap(), book);
        assert_eq!((task.bytes_downloaded, task.total_bytes), (len, len));
        assert!(!meta_path(&task.download_path).exists());
    }

    /// The file on the server changed since the partial was written (its sidecar names
    /// another ETag): the resume is sent with `If-Range`, the mismatching 206 is refused,
    /// and the download restarts from zero instead of splicing two files.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_etag_change_restarts_instead_of_resuming() {
        let book = book_bytes(150_000);
        let len = book.len() as u64;
        let server = TestServer::start(book.clone(), Mode::Normal).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.aaxc");
        let manager = test_manager(1).await;
        // Bytes of an older version of the file.
        let stale = vec![0xAAu8; 40_000];
        let task_id = seed_partial(&manager, &server.url, &path, &stale, len).await;
        let meta = PartMeta { total: Some(len), etag: Some("\"v0\"".into()), last_modified: None };
        write_meta(&path, &meta).await.unwrap();

        manager.resume_download(&task_id).await.unwrap();
        let task = wait_settled(&manager, &task_id).await;

        assert_eq!(task.status, TaskStatus::Completed, "{:?}", task.error);
        assert_eq!(server.ranges(), vec![Some("bytes=40000-".to_string()), None]);
        assert_eq!(server.if_ranges.lock().unwrap()[0].as_deref(), Some("\"v0\""));
        assert_eq!(std::fs::read(&path).unwrap(), book, "no stale bytes kept");
        assert!(!meta_path(&task.download_path).exists());
    }

    /// A pause that lands after the last byte but before the worker records it: the pause
    /// writes `paused` (its wait runs out), then the verified-complete file wins.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_pause_racing_the_last_byte_ends_completed() {
        let book = book_bytes(100_000);
        let len = book.len() as u64;
        let server = TestServer::start(book.clone(), Mode::Slow).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.aaxc");
        let mut manager = test_manager(1).await;
        manager.set_stop_wait(Duration::from_millis(20));

        let task_id = enqueue(&manager, &server.url, &path).await;
        let (hold, held) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicBool::new(false)));
        // Block on the final progress report: every byte is on disk, nothing recorded yet.
        let at_end = move |t: &DownloadTask| {
            t.status == TaskStatus::Downloading && t.total_bytes == len && t.bytes_downloaded == len
        };
        manager
            .register_progress_callback(task_id.clone(), holding_callback(&hold, &held, at_end))
            .await;
        wait_until("the last byte is in", || held.load(Ordering::SeqCst)).await;

        manager.pause_download(&task_id).await.unwrap();
        assert_eq!(manager.get_task(&task_id).await.unwrap().status, TaskStatus::Paused);

        hold.store(false, Ordering::SeqCst);
        let task = wait_status(&manager, &task_id, TaskStatus::Completed).await;
        assert_eq!(task.bytes_downloaded, len);
        assert_eq!(std::fs::read(&path).unwrap(), book);
        assert_eq!(server.ranges().len(), 1);
    }
}
