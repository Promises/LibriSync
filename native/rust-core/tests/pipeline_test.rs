//! Integration tests for `rust_core::pipeline` against the system ffmpeg.
//!
//! Each test generates short sine-wave tracks with `ffmpeg -f lavfi`, serves them from a
//! tiny HTTP server on localhost (Range support, plus modes that ignore Range, trickle
//! the body slowly, or refuse with 403), and runs the pipeline into a temp dir.
//!
//! If ffmpeg/ffprobe (with libmp3lame) aren't installed, every test prints a note and
//! passes without running.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rust_core::pipeline::{
    self, BookMeta, FailureKind, MediaTools, OutputFormat, PipelineError, PipelineJob,
    PipelineOutput, Progress, ProgressFn, SupplementOptions, SupplementOutcome,
};
use rust_core::providers::{ChaptersFrom, DownloadPart, DownloadPlan, PlanChapter, PlanSupplement};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

// ------------------------------------------------------------------ test server

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Honour `Range`.
    Normal,
    /// Always answer 200 with the whole file.
    IgnoreRange,
    /// Honour `Range`, but trickle the body (8 KiB every 40 ms).
    Slow,
    /// Honour `Range` but ignore `If-Range`, so a changed file is spliced on unless the
    /// client notices.
    IgnoreIfRange,
}

#[derive(Debug, Clone)]
struct Hit {
    path: String,
    range: Option<String>,
    if_range: Option<String>,
    status: u16,
}

/// A strong ETag that changes with the content.
fn etag_of(bytes: &[u8]) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    format!("\"{:016x}-{}\"", hasher.finish(), bytes.len())
}

#[derive(Clone)]
struct TestServer {
    base: String,
    files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    mode: Arc<Mutex<Mode>>,
    hits: Arc<Mutex<Vec<Hit>>>,
}

impl TestServer {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = TestServer {
            base: format!("http://{addr}"),
            files: Arc::default(),
            mode: Arc::new(Mutex::new(Mode::Normal)),
            hits: Arc::default(),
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

    fn add(&self, name: &str, bytes: Vec<u8>) -> String {
        self.files.lock().unwrap().insert(format!("/{name}"), bytes);
        format!("{}/{name}", self.base)
    }

    fn set_mode(&self, mode: Mode) {
        *self.mode.lock().unwrap() = mode;
    }

    fn hits(&self) -> Vec<Hit> {
        self.hits.lock().unwrap().clone()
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
        let mut lines = text.lines();
        let path = lines
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("/")
            .to_string();
        let headers: Vec<(String, String)> = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
            .collect();
        let header = |name: &str| headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
        let range = header("range");
        let if_range = header("if-range");
        let mode = *self.mode.lock().unwrap();
        let file = self.files.lock().unwrap().get(&path).cloned();

        let record = |status: u16| {
            self.hits.lock().unwrap().push(Hit {
                path: path.clone(),
                range: range.clone(),
                if_range: if_range.clone(),
                status,
            });
        };
        let Some(file) = file else {
            let status = if path.starts_with("/expired") { 403 } else { 404 };
            record(status);
            let head = format!("HTTP/1.1 {status} Nope\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            socket.write_all(head.as_bytes()).await?;
            return Ok(());
        };
        let len = file.len() as u64;
        let etag = etag_of(&file);
        // RFC 9110 §13.1.5: a stale If-Range validator means "send the whole file".
        let if_range_holds = mode == Mode::IgnoreIfRange
            || if_range.as_deref().map_or(true, |v| v == etag);
        let start = match (&range, mode) {
            _ if !if_range_holds => None,
            (Some(r), Mode::Normal | Mode::Slow | Mode::IgnoreIfRange) => r
                .strip_prefix("bytes=")
                .and_then(|r| r.strip_suffix('-'))
                .and_then(|n| n.parse::<u64>().ok()),
            _ => None,
        };
        let (status, head, body) = match start {
            Some(s) if s >= len => {
                (416, format!("HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{len}\r\nContent-Length: 0\r\n"), &file[..0])
            }
            Some(s) => (
                206,
                format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {s}-{}/{len}\r\nContent-Length: {}\r\nETag: {etag}\r\n",
                    len - 1,
                    len - s
                ),
                &file[s as usize..],
            ),
            None => (200, format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nETag: {etag}\r\n"), &file[..]),
        };
        record(status);
        socket.write_all(format!("{head}Connection: close\r\n\r\n").as_bytes()).await?;
        if mode == Mode::Slow {
            for chunk in body.chunks(8 * 1024) {
                socket.write_all(chunk).await?;
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        } else {
            socket.write_all(body).await?;
        }
        socket.shutdown().await?;
        Ok(())
    }
}

// ------------------------------------------------------------------ helpers

async fn tools_or_skip() -> Option<MediaTools> {
    let tools = MediaTools::from_env();
    match tools.check().await {
        Ok(version) => {
            println!("using ffmpeg {version}");
            Some(tools)
        }
        Err(e) => {
            println!("NOTE: skipping pipeline integration test — {}", e.message);
            None
        }
    }
}

fn ffmpeg(args: &[&str]) {
    let status = Command::new(std::env::var("FFMPEG_PATH").unwrap_or_else(|_| "ffmpeg".into()))
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .status()
        .expect("run ffmpeg");
    assert!(status.success(), "ffmpeg {args:?}");
}

/// A sine tone. `encoder` is `aac` or `libmp3lame`.
fn tone(dir: &Path, name: &str, freq: u32, secs: u32, rate: u32, encoder: &str, extra: &[&str]) -> Vec<u8> {
    let path = dir.join(name);
    let source = format!("sine=frequency={freq}:duration={secs}:sample_rate={rate}");
    let mut args = vec!["-f", "lavfi", "-i", &source, "-c:a", encoder, "-b:a", "96k"];
    args.extend_from_slice(extra);
    args.push(path.to_str().unwrap());
    ffmpeg(&args);
    std::fs::read(path).unwrap()
}

fn cover_jpeg(dir: &Path) -> Vec<u8> {
    let path = dir.join("cover-src.jpg");
    ffmpeg(&["-f", "lavfi", "-i", "color=c=blue:s=64x64:d=1", "-frames:v", "1", path.to_str().unwrap()]);
    std::fs::read(path).unwrap()
}

fn ffprobe(path: &Path) -> Value {
    let out = Command::new(std::env::var("FFPROBE_PATH").unwrap_or_else(|_| "ffprobe".into()))
        .args(["-v", "error", "-print_format", "json", "-show_format", "-show_streams", "-show_chapters"])
        .arg(path)
        .output()
        .expect("run ffprobe");
    assert!(out.status.success(), "ffprobe {}", path.display());
    serde_json::from_slice(&out.stdout).unwrap()
}

fn tag<'a>(probe: &'a Value, key: &str) -> Option<&'a str> {
    probe["format"]["tags"][key].as_str()
}

fn has_cover(probe: &Value) -> bool {
    probe["streams"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["codec_type"] == "video" && s["disposition"]["attached_pic"] == 1)
}

/// A book whose store isn't known, so nothing adds identity tags: for the tests that
/// check the delivered file byte for byte (download resume and splicing).
fn untagged_meta() -> BookMeta {
    BookMeta { source: None, ..meta(None) }
}

fn meta(cover_url: Option<String>) -> BookMeta {
    BookMeta {
        product_id: "chirp_123".into(),
        source: Some("chirp".into()),
        title: "The Test Book".into(),
        subtitle: None,
        authors: vec!["Ann Author".into()],
        narrators: vec!["Nora Narrator".into(), "Ned Reader".into()],
        series: Some("Test Saga".into()),
        series_sequence: Some("2".into()),
        publisher: Some("Test House".into()),
        copyright: Some("&#169;2021 Ann Author (P)2021 Test House".into()),
        release_date: Some("2021-03-04".into()),
        description: Some("A book used in tests.".into()),
        language: Some("English".into()),
        genres: vec!["Fiction".into()],
        asin: None,
        isbn: Some("9780000000002".into()),
        cover_url,
    }
}

fn plain(url: String, filename: &str) -> DownloadPart {
    DownloadPart::Plain { url, headers: Default::default(), filename: filename.into() }
}

fn job(plan: DownloadPlan, meta: BookMeta, format: OutputFormat, root: &Path, sidecars: bool) -> PipelineJob {
    PipelineJob {
        plan,
        meta,
        format,
        work_dir: root.join("work"),
        dest_dir: root.join("library/Ann Author/The Test Book"),
        file_stem: "The Test Book".into(),
        write_sidecars: sidecars,
        supplement: Default::default(),
    }
}

fn collect_progress() -> (ProgressFn, Arc<Mutex<Vec<Progress>>>) {
    let seen: Arc<Mutex<Vec<Progress>>> = Arc::default();
    let sink = Arc::clone(&seen);
    (Arc::new(move |p: Progress| sink.lock().unwrap().push(p)), seen)
}

async fn run(job: PipelineJob, tools: &MediaTools) -> Result<PipelineOutput, PipelineError> {
    let (progress, _) = collect_progress();
    pipeline::run(job, tools, &reqwest::Client::new(), progress, CancellationToken::new()).await
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Three 4 s tracks: longer than the 3 s minimum, so MP3 output keeps one per chapter.
fn three_track_plan(server: &TestServer, scratch: &Path) -> DownloadPlan {
    let parts = (1..=3)
        .map(|i| {
            let bytes = tone(scratch, &format!("src{i}.m4a"), 300 * i, 4, 44_100, "aac", &[]);
            plain(server.add(&format!("track{i}.m4a"), bytes), &format!("{i:03}.m4a"))
        })
        .collect();
    let chapters = ["One", "Two: The Sequel", "Three"]
        .iter()
        .enumerate()
        .map(|(i, title)| PlanChapter {
            title: title.to_string(),
            start_ms: i as u64 * 4000,
            end_ms: (i as u64 + 1) * 4000,
        })
        .collect();
    DownloadPlan { parts, embed_metadata: true, chapters, join_parts: true, licence_throttled: false, acr: None, locale: None, supplement: None, chapters_from: ChaptersFrom::Unspecified }
}

// ------------------------------------------------------------------ tests

#[tokio::test]
async fn check_reports_a_version() {
    let Some(tools) = tools_or_skip().await else { return };
    let version = tools.check().await.unwrap();
    assert!(!version.is_empty());

    let missing = MediaTools { ffmpeg: "/nonexistent/ffmpeg".into(), ffprobe: tools.ffprobe.clone() };
    let err = missing.check().await.unwrap_err();
    assert_eq!(err.kind, FailureKind::Ffmpeg);
}

/// Review finding 5: a store's file delivered as it is (`embed_metadata: false`, as
/// Libro.fm's packaged M4B) still gets the identity tags, its own tags and faststart
/// layout kept.
#[tokio::test]
async fn a_store_file_delivered_as_is_still_gets_the_identity_tags() {
    let Some(tools) = tools_or_skip().await else { return };
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let book = tone(root.path(), "store.m4b", 440, 3, 44_100, "aac", &["-metadata", "title=Store Title", "-movflags", "+faststart", "-f", "ipod"]);
    let plan = DownloadPlan {
        parts: vec![plain(server.add("store.m4b", book), "9781470380281.m4b")],
        embed_metadata: false,
        chapters: vec![],
        join_parts: false,
        licence_throttled: false, acr: None, locale: None, supplement: None,
        chapters_from: ChaptersFrom::Unspecified,
    };
    let job = job(plan, meta(None), OutputFormat::M4b, root.path(), false);
    let out = run(job, &tools).await.expect("pipeline");

    let probe = ffprobe(&out.audio_files[0]);
    assert_eq!(tag(&probe, "title"), Some("Store Title"), "the store's own tags kept");
    assert_eq!(tag(&probe, "LIBRISYNC_SOURCE"), Some("chirp"));
    assert_eq!(tag(&probe, "LIBRISYNC_ID"), Some("chirp_123"));
    let bytes = std::fs::read(&out.audio_files[0]).unwrap();
    let at = |t: &[u8]| bytes.windows(4).position(|w| w == t).unwrap();
    assert!(at(b"moov") < at(b"mdat"), "still faststart");
}

#[tokio::test]
async fn single_plain_m4b_is_tagged_with_cover_and_sidecars() {
    let Some(tools) = tools_or_skip().await else { return };
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let book = tone(root.path(), "book-src.m4b", 440, 4, 44_100, "aac", &["-f", "ipod"]);
    let url = server.add("book.m4b", book);
    let cover = server.add("cover.jpg", cover_jpeg(root.path()));

    let plan = DownloadPlan {
        parts: vec![plain(url, "B0TEST.m4b")],
        embed_metadata: true,
        chapters: vec![],
        join_parts: false,
        licence_throttled: false, acr: None, locale: None, supplement: None,
        chapters_from: ChaptersFrom::Unspecified,
    };
    let job = job(plan, meta(Some(cover)), OutputFormat::M4b, root.path(), true);
    let (dest, work) = (job.dest_dir.clone(), job.work_dir.clone());
    let out = run(job, &tools).await.expect("pipeline");

    assert_eq!(out.audio_files, vec![dest.join("The Test Book.m4b")]);
    assert!(out.total_bytes > 0);
    let duration = out.duration_ms.unwrap();
    assert!((3900..=4200).contains(&duration), "duration {duration}");
    assert_eq!(
        names_in(&dest),
        vec!["The Test Book.m4b", "cover.jpg", "desc.txt", "metadata.opf", "reader.txt"]
    );
    assert!(!work.exists(), "work dir removed on success");

    let probe = ffprobe(&out.audio_files[0]);
    assert_eq!(tag(&probe, "title"), Some("The Test Book"));
    assert_eq!(tag(&probe, "album"), Some("The Test Book"));
    assert_eq!(tag(&probe, "artist"), Some("Ann Author"));
    assert_eq!(tag(&probe, "composer"), Some("Nora Narrator, Ned Reader"));
    assert!(has_cover(&probe), "cover embedded");
    assert_eq!(std::fs::read_to_string(dest.join("reader.txt")).unwrap(), "Nora Narrator, Ned Reader\n");
    let opf = std::fs::read_to_string(dest.join("metadata.opf")).unwrap();
    assert!(opf.contains("<dc:identifier id=\"BookId\" opf:scheme=\"ISBN\">9780000000002</dc:identifier>"));
}

#[tokio::test]
async fn an_m4b_carries_the_book_tags_libation_adds() {
    let Some(tools) = tools_or_skip().await else { return };
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let book = tone(root.path(), "book-src.m4b", 440, 4, 44_100, "aac", &["-f", "ipod"]);
    let plan = DownloadPlan {
        parts: vec![plain(server.add("book.m4b", book), "B0TEST.m4b")],
        embed_metadata: true,
        ..Default::default()
    };
    let meta = BookMeta {
        product_id: "B0TESTASIN".into(),
        source: Some("audible".into()),
        asin: Some("B0TESTASIN".into()),
        subtitle: Some("A Subtitle".into()),
        ..meta(None)
    };
    let out = run(job(plan, meta, OutputFormat::M4b, root.path(), false), &tools).await.expect("pipeline");

    let probe = ffprobe(&out.audio_files[0]);
    // The store's copyright line, normalised as Libation does; the long description.
    assert_eq!(tag(&probe, "copyright"), Some("©2021 Ann Author ℗2021 Test House"));
    assert_eq!(tag(&probe, "synopsis"), Some("A book used in tests."));
    // com.pilabor.tone freeform atoms and the iTunes `asin` atom.
    for (key, value) in [
        ("SUBTITLE", "A Subtitle"),
        ("PUBLISHER", "Test House"),
        ("LANGUAGE", "English"),
        ("SERIES", "Test Saga"),
        ("PART", "2"),
        ("AUDIBLE_ASIN", "B0TESTASIN"),
        ("LIBRISYNC_ID", "B0TESTASIN"),
    ] {
        assert_eq!(tag(&probe, key), Some(value), "{key}: {}", probe["format"]["tags"]);
    }
    assert_eq!(tag(&probe, "grouping"), None, "the product id never goes in grouping");
    let bytes = std::fs::read(&out.audio_files[0]).unwrap();
    assert!(bytes.windows(16).any(|w| w == b"com.pilabor.tone"));
    // ffprobe skips item atoms it doesn't know, so look for `asin` → `data` directly.
    let asin = b"asin\0\0\0\x1adata\0\0\0\x01\0\0\0\0B0TESTASIN";
    assert!(bytes.windows(asin.len()).any(|w| w == asin), "an iTunes asin atom");
}

/// An M4B source with its own chapter markers, as an AAXC carries them: "Source A" and
/// "Source B", 3 s each.
fn m4b_with_chapters(dir: &Path) -> Vec<u8> {
    let meta = dir.join("source-chapters.ffmeta");
    std::fs::write(
        &meta,
        ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=3000\ntitle=Source A\n\
         [CHAPTER]\nTIMEBASE=1/1000\nSTART=3000\nEND=6000\ntitle=Source B\n",
    )
    .unwrap();
    let path = dir.join("chaptered-src.m4b");
    ffmpeg(&[
        "-f", "lavfi", "-i", "sine=frequency=440:duration=6:sample_rate=44100",
        "-f", "ffmetadata", "-i", meta.to_str().unwrap(),
        "-map", "0:a", "-map_chapters", "1", "-c:a", "aac", "-b:a", "96k", "-f", "ipod",
        path.to_str().unwrap(),
    ]);
    std::fs::read(path).unwrap()
}

/// The plan's chapters replace the file's own only when they are timed for that very
/// file (Audible's licence, or the licensed version's metadata that corrects it). Here
/// the store's chapters stop 1 s short; written over the file's, the last one runs on
/// to the end of the audio.
#[tokio::test]
async fn licensed_chapters_replace_the_files_own_markers_and_others_do_not() {
    let Some(tools) = tools_or_skip().await else { return };
    for (from, expected) in [
        (ChaptersFrom::LicensedVersionMetadata, ["Plan One", "Plan Two"]),
        (ChaptersFrom::Licence, ["Plan One", "Plan Two"]),
        (ChaptersFrom::DefaultVersionMetadata, ["Source A", "Source B"]),
        (ChaptersFrom::Unspecified, ["Source A", "Source B"]),
    ] {
        let root = tempfile::tempdir().unwrap();
        let server = TestServer::start().await;
        let url = server.add("book.m4b", m4b_with_chapters(root.path()));
        let plan = DownloadPlan {
            parts: vec![plain(url, "B0TEST.m4b")],
            embed_metadata: true,
            chapters: vec![
                PlanChapter { title: "Plan One".into(), start_ms: 0, end_ms: 2_000 },
                PlanChapter { title: "Plan Two".into(), start_ms: 2_000, end_ms: 5_000 },
            ],
            chapters_from: from,
            ..Default::default()
        };
        let out = run(job(plan, meta(None), OutputFormat::M4b, root.path(), false), &tools)
            .await
            .expect("pipeline");
        assert_eq!(out.chapter_count, 2, "{from:?}");

        let probe = ffprobe(&out.audio_files[0]);
        let chapters = probe["chapters"].as_array().unwrap();
        let titles: Vec<&str> = chapters.iter().map(|c| c["tags"]["title"].as_str().unwrap()).collect();
        assert_eq!(titles, expected, "{from:?}");
        let second_start: f64 = chapters[1]["start_time"].as_str().unwrap().parse().unwrap();
        let last_end: f64 = chapters[1]["end_time"].as_str().unwrap().parse().unwrap();
        if from.replaces_embedded() {
            assert!((second_start - 2.0).abs() < 0.1, "{from:?}: second chapter at {second_start}");
            assert!(last_end > 5.8, "{from:?}: the last chapter runs to the end, not {last_end}");
        } else {
            assert!((second_start - 3.0).abs() < 0.1, "{from:?}: second chapter at {second_start}");
        }
    }
}

/// MP3 per chapter splits by the plan's chapters, except Audible's default-version ones
/// when the file has its own markers (the AAX fallback).
#[tokio::test]
async fn default_version_chapters_do_not_override_the_files_markers_when_splitting() {
    let Some(tools) = tools_or_skip().await else { return };
    for (from, expected) in [
        (ChaptersFrom::Licence, ["01 - Plan One.mp3", "02 - Plan Two.mp3"]),
        (ChaptersFrom::DefaultVersionMetadata, ["01 - Source A.mp3", "02 - Source B.mp3"]),
    ] {
        let root = tempfile::tempdir().unwrap();
        let server = TestServer::start().await;
        let url = server.add("book.m4b", m4b_with_chapters(root.path()));
        let plan = DownloadPlan {
            parts: vec![plain(url, "B0TEST.m4b")],
            embed_metadata: true,
            chapters: vec![
                PlanChapter { title: "Plan One".into(), start_ms: 0, end_ms: 3_500 },
                PlanChapter { title: "Plan Two".into(), start_ms: 3_500, end_ms: 6_000 },
            ],
            chapters_from: from,
            ..Default::default()
        };
        let job = job(plan, meta(None), OutputFormat::Mp3, root.path(), false);
        let dest = job.dest_dir.clone();
        run(job, &tools).await.expect("pipeline");
        assert_eq!(names_in(&dest), expected, "{from:?}");
    }
}

#[tokio::test]
async fn joined_tracks_become_one_chaptered_m4b() {
    let Some(tools) = tools_or_skip().await else { return };
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let plan = three_track_plan(&server, root.path());
    let cover = server.add("cover.jpg", cover_jpeg(root.path()));
    let job = job(plan, meta(Some(cover)), OutputFormat::M4b, root.path(), false);
    let dest = job.dest_dir.clone();
    let (progress, seen) = collect_progress();
    let out = pipeline::run(job, &tools, &reqwest::Client::new(), progress, CancellationToken::new())
        .await
        .expect("pipeline");

    assert_eq!(out.chapter_count, 3);
    assert_eq!(names_in(&dest), vec!["The Test Book.m4b"]);
    let probe = ffprobe(&out.audio_files[0]);
    let chapters = probe["chapters"].as_array().unwrap();
    let titles: Vec<&str> = chapters.iter().map(|c| c["tags"]["title"].as_str().unwrap()).collect();
    assert_eq!(titles, vec!["One", "Two: The Sequel", "Three"]);
    assert_eq!(probe["streams"][0]["codec_name"], "aac");
    assert_eq!(tag(&probe, "title"), Some("The Test Book"));
    assert_eq!(tag(&probe, "album"), Some("The Test Book"));
    assert_eq!(tag(&probe, "album_artist"), Some("Ann Author"));
    assert_eq!(tag(&probe, "show"), Some("Test Saga"));
    assert_eq!(tag(&probe, "episode_id"), Some("2"));
    // Identity tags, written after ffmpeg as freeform atoms.
    assert_eq!(tag(&probe, "LIBRISYNC_SOURCE"), Some("chirp"));
    assert_eq!(tag(&probe, "LIBRISYNC_ID"), Some("chirp_123"));
    assert_eq!(tag(&probe, "LIBRISYNC_TAGS"), Some("1"));
    assert_eq!(tag(&probe, "date"), Some("2021"));
    assert_eq!(tag(&probe, "genre"), Some("Fiction"));
    assert!(has_cover(&probe));

    let stages: Vec<_> = seen.lock().unwrap().iter().map(|p| p.stage).collect();
    for stage in [pipeline::Stage::Downloading, pipeline::Stage::Joining, pipeline::Stage::Validating] {
        assert!(stages.contains(&stage), "{stage:?} reported");
    }
}

#[tokio::test]
async fn joined_tracks_as_mp3_per_chapter_replace_a_previous_m4b() {
    let Some(tools) = tools_or_skip().await else { return };
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let plan = three_track_plan(&server, root.path());

    // First an M4B, then the same book again as MP3 into the same folder.
    let first = run(job(plan.clone(), meta(None), OutputFormat::M4b, root.path(), false), &tools)
        .await
        .expect("m4b run");
    assert!(first.audio_files[0].exists());

    let job = job(plan, meta(None), OutputFormat::Mp3, root.path(), false);
    let dest = job.dest_dir.clone();
    let out = run(job, &tools).await.expect("mp3 run");
    assert_eq!(out.chapter_count, 3);
    assert_eq!(
        names_in(&dest),
        vec!["01 - One.mp3", "02 - Two The Sequel.mp3", "03 - Three.mp3"],
        "previous M4B removed"
    );
    for (i, (file, title)) in out
        .audio_files
        .iter()
        .zip(["One", "Two: The Sequel", "Three"])
        .enumerate()
    {
        let probe = ffprobe(file);
        assert_eq!(probe["streams"][0]["codec_name"], "mp3");
        assert_eq!(tag(&probe, "title"), Some(title));
        assert_eq!(tag(&probe, "track"), Some(format!("{}/3", i + 1).as_str()));
        assert_eq!(tag(&probe, "album"), Some("The Test Book"));
        assert_eq!(tag(&probe, "artist"), Some("Ann Author"));
        assert_eq!(tag(&probe, "series"), Some("Test Saga"));
        assert_eq!(tag(&probe, "LIBRISYNC_SOURCE"), Some("chirp"));
        assert_eq!(tag(&probe, "LIBRISYNC_ID"), Some("chirp_123"));
        assert!(probe["chapters"].as_array().unwrap().is_empty(), "no per-file chapters");
        let secs: f64 = probe["format"]["duration"].as_str().unwrap().parse().unwrap();
        assert!((3.8..4.3).contains(&secs), "chapter {} lasts {secs}s", i + 1);
    }
}

#[tokio::test]
async fn mixed_codec_tracks_are_joined_by_reencoding() {
    let Some(tools) = tools_or_skip().await else { return };
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let a = tone(root.path(), "a.m4a", 300, 2, 44_100, "aac", &[]);
    let b = tone(root.path(), "b.mp3", 600, 2, 22_050, "libmp3lame", &["-ac", "1"]);
    let plan = DownloadPlan {
        parts: vec![
            plain(server.add("a.m4a", a), "001.m4a"),
            plain(server.add("b.mp3", b), "002.mp3"),
        ],
        embed_metadata: true,
        chapters: vec![],
        join_parts: true,
        licence_throttled: false, acr: None, locale: None, supplement: None,
        chapters_from: ChaptersFrom::Unspecified,
    };
    let out = run(job(plan, meta(None), OutputFormat::M4b, root.path(), false), &tools)
        .await
        .expect("pipeline");
    let probe = ffprobe(&out.audio_files[0]);
    assert_eq!(probe["streams"][0]["codec_name"], "aac");
    // No plan chapters: one per part.
    let titles: Vec<&str> = probe["chapters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["tags"]["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, vec!["Part 1", "Part 2"]);
    // A join drops the parts' metadata, so the store's line (normalised) is written.
    assert_eq!(tag(&probe, "copyright"), Some("©2021 Ann Author ℗2021 Test House"));
}

/// Libation 178b7ee1 (`tags.Copyright ??= book.Copyright`): a source file's own copyright
/// line wins over the store's, and is normalised like it.
#[tokio::test]
async fn a_source_files_own_copyright_wins_over_the_store_line() {
    let Some(tools) = tools_or_skip().await else { return };
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let book = tone(
        root.path(),
        "own-cprt.m4b",
        440,
        3,
        44_100,
        "aac",
        &["-metadata", "copyright=&#169;2019 Recording Line (P)2019 Studio", "-f", "ipod"],
    );
    let plan = DownloadPlan {
        parts: vec![plain(server.add("book.m4b", book), "B0CPRT.m4b")],
        embed_metadata: true,
        ..Default::default()
    };
    let out = run(job(plan, meta(None), OutputFormat::M4b, root.path(), false), &tools)
        .await
        .expect("pipeline");
    let probe = ffprobe(&out.audio_files[0]);
    assert_eq!(tag(&probe, "copyright"), Some("©2019 Recording Line ℗2019 Studio"));
}

/// Audiobooks.com's shape: the whole book is one MP3, and the store's chapters are
/// offsets into it. A one-part join is how the plan gets those chapters honoured.
fn one_file_with_store_chapters(server: &TestServer, scratch: &Path) -> DownloadPlan {
    let bytes = tone(scratch, "book.mp3", 440, 6, 44_100, "libmp3lame", &[]);
    DownloadPlan {
        parts: vec![plain(server.add("book.mp3", bytes), "207032.mp3")],
        embed_metadata: true,
        chapters: vec![
            PlanChapter { title: "Introduction".into(), start_ms: 0, end_ms: 1_000 },
            PlanChapter { title: "Chapter 1".into(), start_ms: 1_000, end_ms: 3_500 },
            PlanChapter { title: "Chapter 2".into(), start_ms: 3_500, end_ms: 6_000 },
        ],
        join_parts: true,
        licence_throttled: false, acr: None, locale: None, supplement: None,
        chapters_from: ChaptersFrom::Unspecified,
    }
}

#[tokio::test]
async fn one_mp3_with_store_chapters_becomes_a_chaptered_m4b() {
    let Some(tools) = tools_or_skip().await else { return };
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let plan = one_file_with_store_chapters(&server, root.path());
    let job = job(plan, meta(None), OutputFormat::M4b, root.path(), false);
    let dest = job.dest_dir.clone();
    let out = run(job, &tools).await.expect("pipeline");

    assert_eq!(names_in(&dest), vec!["The Test Book.m4b"]);
    assert_eq!(out.chapter_count, 3);
    let probe = ffprobe(&out.audio_files[0]);
    assert_eq!(probe["streams"][0]["codec_name"], "aac");
    let chapters = probe["chapters"].as_array().unwrap();
    let titles: Vec<&str> = chapters.iter().map(|c| c["tags"]["title"].as_str().unwrap()).collect();
    assert_eq!(titles, vec!["Introduction", "Chapter 1", "Chapter 2"], "the store's, not one per part");
    let start: f64 = chapters[2]["start_time"].as_str().unwrap().parse().unwrap();
    assert!((3.4..3.6).contains(&start), "third chapter starts at {start}s");
}

#[tokio::test]
async fn one_mp3_with_store_chapters_splits_into_mp3_per_chapter() {
    let Some(tools) = tools_or_skip().await else { return };
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let plan = one_file_with_store_chapters(&server, root.path());
    let job = job(plan, meta(None), OutputFormat::Mp3, root.path(), false);
    let dest = job.dest_dir.clone();
    let out = run(job, &tools).await.expect("pipeline");

    // The 1 s introduction is under the 3 s minimum, so it is merged into the next
    // chapter (titles joined with a space, as Libation does); the M4B keeps all three
    // markers (`one_mp3_with_store_chapters_becomes_a_chaptered_m4b`).
    assert_eq!(names_in(&dest), vec!["01 - Introduction Chapter 1.mp3", "02 - Chapter 2.mp3"]);
    assert_eq!(out.chapter_count, 2);
    let probe = ffprobe(&out.audio_files[0]);
    assert_eq!(tag(&probe, "title"), Some("Introduction Chapter 1"));
    assert_eq!(tag(&probe, "track"), Some("1/2"));
    let secs: f64 = probe["format"]["duration"].as_str().unwrap().parse().unwrap();
    assert!((3.3..3.8).contains(&secs), "merged chapter lasts {secs}s");
    let secs: f64 = ffprobe(&out.audio_files[1])["format"]["duration"].as_str().unwrap().parse().unwrap();
    assert!((2.3..2.8).contains(&secs), "chapter 2 lasts {secs}s");
}

#[tokio::test]
async fn mp3_per_chapter_runs_the_last_chapter_to_the_end_of_the_audio() {
    let Some(tools) = tools_or_skip().await else { return };
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let mut plan = one_file_with_store_chapters(&server, root.path());
    // The store's chapters stop 2 s short of the 6 s file.
    plan.chapters = vec![
        PlanChapter { title: "One".into(), start_ms: 0, end_ms: 3_000 },
        PlanChapter { title: "Two".into(), start_ms: 3_000, end_ms: 4_000 },
    ];
    let job = job(plan, meta(None), OutputFormat::Mp3, root.path(), false);
    let out = run(job, &tools).await.expect("pipeline");

    assert_eq!(out.chapter_count, 2, "a short last chapter has nothing to merge into");
    let secs: f64 = ffprobe(&out.audio_files[1])["format"]["duration"].as_str().unwrap().parse().unwrap();
    assert!((2.8..3.3).contains(&secs), "the tail isn't cut off: last chapter lasts {secs}s");
}

#[tokio::test]
async fn joined_mp3_tracks_become_an_m4b_timed_by_the_files() {
    let Some(tools) = tools_or_skip().await else { return };
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let parts = (1..=2)
        .map(|i| {
            let bytes = tone(root.path(), &format!("s{i}.mp3"), 300 * i, 2 * i, 44_100, "libmp3lame", &[]);
            plain(server.add(&format!("s{i}.mp3"), bytes), &format!("{i:03}.mp3"))
        })
        .collect();
    // LibriVox-style chapters: one per part, with stated lengths that are off.
    let plan = DownloadPlan {
        parts,
        embed_metadata: true,
        chapters: vec![
            PlanChapter { title: "First".into(), start_ms: 0, end_ms: 3_000 },
            PlanChapter { title: "Second".into(), start_ms: 3_000, end_ms: 9_000 },
        ],
        join_parts: true,
        licence_throttled: false, acr: None, locale: None, supplement: None,
        chapters_from: ChaptersFrom::Unspecified,
    };
    let job = job(plan, meta(None), OutputFormat::M4b, root.path(), false);
    let dest = job.dest_dir.clone();
    let out = run(job, &tools).await.expect("pipeline");

    assert_eq!(names_in(&dest), vec!["The Test Book.m4b"]);
    let probe = ffprobe(&out.audio_files[0]);
    assert_eq!(probe["streams"][0]["codec_name"], "aac");
    let chapters = probe["chapters"].as_array().unwrap();
    let titles: Vec<&str> = chapters.iter().map(|c| c["tags"]["title"].as_str().unwrap()).collect();
    assert_eq!(titles, vec!["First", "Second"]);
    // The second chapter starts where the first file ended (~2 s), not at the stated 3 s.
    let start: f64 = chapters[1]["start_time"].as_str().unwrap().parse().unwrap();
    assert!((1.9..2.2).contains(&start), "second chapter starts at {start}s");
}

fn store_zip() -> Vec<u8> {
    use std::io::Write;
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut cursor);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, body) in [
            ("Book/CD1/01 - Intro.mp3", b"ID3-first".as_slice()),
            ("Book/02 - Next.mp3", b"ID3-second".as_slice()),
            ("Book/readme.txt", b"not audio".as_slice()),
            ("../escape.mp3", b"evil".as_slice()),
        ] {
            zip.start_file(name, options).unwrap();
            zip.write_all(body).unwrap();
        }
        zip.finish().unwrap();
    }
    cursor.into_inner()
}

#[tokio::test]
async fn zip_parts_are_extracted_flat_and_safely() {
    let Some(tools) = tools_or_skip().await else { return };
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let url = server.add("parts.zip", store_zip());
    let plan = DownloadPlan {
        parts: vec![DownloadPart::Zip { url, headers: Default::default() }],
        embed_metadata: false,
        chapters: vec![],
        join_parts: false,
        licence_throttled: false, acr: None, locale: None, supplement: None,
        chapters_from: ChaptersFrom::Unspecified,
    };
    let job = job(plan, meta(None), OutputFormat::Mp3, root.path(), true);
    let dest = job.dest_dir.clone();
    let out = run(job, &tools).await.expect("pipeline");

    assert_eq!(out.audio_files, vec![dest.join("01 - Intro.mp3"), dest.join("02 - Next.mp3")]);
    assert_eq!(std::fs::read(dest.join("01 - Intro.mp3")).unwrap(), b"ID3-first");
    assert_eq!(
        names_in(&dest),
        vec!["01 - Intro.mp3", "02 - Next.mp3", "desc.txt", "metadata.opf", "reader.txt"]
    );
    assert!(!dest.parent().unwrap().join("escape.mp3").exists());
    assert!(!root.path().join("escape.mp3").exists());
}

/// Start a run against a slow server and cancel it once some bytes are on disk.
/// Returns the partial file's size.
async fn cancelled_partial_download(
    tools: &MediaTools,
    server: &TestServer,
    plan: DownloadPlan,
    root: &Path,
) -> (u64, PathBuf) {
    server.set_mode(Mode::Slow);
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let progress: ProgressFn = Arc::new(move |p: Progress| {
        if p.bytes_done > 64 * 1024 {
            trigger.cancel();
        }
    });
    let job = job(plan, untagged_meta(), OutputFormat::M4b, root, false);
    let work = job.work_dir.clone();
    let err = pipeline::run(job, tools, &reqwest::Client::new(), progress, cancel)
        .await
        .expect_err("cancelled");
    assert_eq!(err.kind, FailureKind::Cancelled);
    let partial = work.join("book.m4b.part");
    let size = std::fs::metadata(&partial).expect("partial kept").len();
    (size, partial)
}

fn big_plain_plan(server: &TestServer, scratch: &Path) -> (DownloadPlan, Vec<u8>) {
    let bytes = tone(scratch, "big-src.m4b", 440, 40, 44_100, "aac", &["-f", "ipod"]);
    let url = server.add("big.m4b", bytes.clone());
    let plan = DownloadPlan {
        parts: vec![plain(url, "book.m4b")],
        embed_metadata: false,
        chapters: vec![],
        join_parts: false,
        licence_throttled: false, acr: None, locale: None, supplement: None,
        chapters_from: ChaptersFrom::Unspecified,
    };
    (plan, bytes)
}

#[tokio::test]
async fn cancelled_download_resumes_with_a_range_request() {
    let Some(tools) = tools_or_skip().await else { return };
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let (plan, original) = big_plain_plan(&server, root.path());
    let (partial_size, _) = cancelled_partial_download(&tools, &server, plan.clone(), root.path()).await;
    assert!(partial_size > 0 && partial_size < original.len() as u64);

    server.set_mode(Mode::Normal);
    let out = run(job(plan, untagged_meta(), OutputFormat::M4b, root.path(), false), &tools)
        .await
        .expect("resumed run");
    let resumed = server
        .hits()
        .into_iter()
        .find(|h| h.range.is_some())
        .expect("a ranged request");
    assert_eq!(resumed.path, "/big.m4b");
    assert_eq!(resumed.range.as_deref(), Some(format!("bytes={partial_size}-").as_str()));
    assert!(resumed.if_range.is_some(), "the resume names the object it continues");
    assert_eq!(resumed.status, 206);
    assert_eq!(std::fs::read(&out.audio_files[0]).unwrap(), original, "byte-identical");
}

#[tokio::test]
async fn a_server_that_ignores_range_restarts_the_download() {
    let Some(tools) = tools_or_skip().await else { return };
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let (plan, original) = big_plain_plan(&server, root.path());
    cancelled_partial_download(&tools, &server, plan.clone(), root.path()).await;

    server.set_mode(Mode::IgnoreRange);
    let out = run(job(plan, untagged_meta(), OutputFormat::M4b, root.path(), false), &tools)
        .await
        .expect("restarted run");
    let last = server.hits().last().cloned().unwrap();
    assert!(last.range.is_some(), "the client asked to resume");
    assert_eq!(last.status, 200, "the server sent everything");
    // Appending the full body to the partial would corrupt it; restarting keeps it exact.
    assert_eq!(std::fs::read(&out.audio_files[0]).unwrap(), original);
}

/// The object behind the download's name is replaced between runs (a new signed URL for
/// a re-encoded file, a CDN swap). The partial of the old object must not be resumed.
async fn replace_object_behind_partial(mode: Mode) -> Option<(Vec<Hit>, Vec<u8>, Vec<u8>)> {
    let tools = tools_or_skip().await?;
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let (plan, _) = big_plain_plan(&server, root.path());
    let (partial_size, partial) =
        cancelled_partial_download(&tools, &server, plan.clone(), root.path()).await;
    assert!(partial_size > 0);
    assert!(
        partial.with_file_name("book.m4b.part.meta").exists(),
        "the partial records which object it holds"
    );
    let first_run_hits = server.hits().len();

    let other = tone(root.path(), "other-src.m4b", 880, 30, 44_100, "aac", &["-f", "ipod"]);
    server.add("big.m4b", other.clone());
    server.set_mode(mode);
    let out = run(job(plan, untagged_meta(), OutputFormat::M4b, root.path(), false), &tools)
        .await
        .expect("run against the replaced object");
    let produced = std::fs::read(&out.audio_files[0]).unwrap();
    let hits = server.hits().split_off(first_run_hits);
    Some((hits, produced, other))
}

#[tokio::test]
async fn a_partial_of_a_replaced_object_is_not_resumed() {
    let Some((hits, produced, other)) = replace_object_behind_partial(Mode::Normal).await else {
        return;
    };
    let resume = &hits[0];
    assert!(resume.range.is_some() && resume.if_range.is_some(), "{resume:?}");
    assert_eq!(resume.status, 200, "a stale If-Range gets the whole new file");
    assert_eq!(produced, other, "no bytes of the old object survive");
}

#[tokio::test]
async fn a_server_ignoring_if_range_cannot_splice_two_objects() {
    let Some((hits, produced, other)) = replace_object_behind_partial(Mode::IgnoreIfRange).await
    else {
        return;
    };
    assert_eq!(hits[0].status, 206, "the server resumed regardless: {hits:?}");
    let restart = hits.iter().skip(1).find(|h| h.range.is_none()).expect("a fresh download");
    assert_eq!(restart.status, 200);
    assert_eq!(produced, other, "the changed object was noticed and fetched whole");
}

#[tokio::test]
async fn a_truncated_file_fails_validation_and_is_kept() {
    let Some(tools) = tools_or_skip().await else { return };
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let full = tone(root.path(), "full.m4b", 440, 20, 44_100, "aac", &["-movflags", "+faststart", "-f", "ipod"]);
    let truncated = full[..full.len() / 2].to_vec();
    let url = server.add("truncated.m4b", truncated.clone());
    let plan = DownloadPlan {
        parts: vec![plain(url, "book.m4b")],
        embed_metadata: false,
        chapters: vec![],
        join_parts: false,
        licence_throttled: false, acr: None, locale: None, supplement: None,
        chapters_from: ChaptersFrom::Unspecified,
    };
    let job = job(plan, meta(None), OutputFormat::M4b, root.path(), false);
    let (work, dest) = (job.work_dir.clone(), job.dest_dir.clone());
    let err = run(job, &tools).await.expect_err("validation must fail");
    println!("validation error: {}", err.message);
    assert_eq!(err.kind, FailureKind::Validation, "{}", err.message);
    assert!(err.is_retryable());
    assert_eq!(std::fs::read(work.join("book.m4b")).unwrap(), truncated, "source kept for the caller");
    assert!(names_in(&dest).is_empty(), "nothing left in the book folder");
}

#[tokio::test]
async fn a_refused_link_is_reported_as_expired() {
    let Some(tools) = tools_or_skip().await else { return };
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let plan = DownloadPlan {
        parts: vec![plain(format!("{}/expired/book.m4b", server.base), "book.m4b")],
        embed_metadata: false,
        chapters: vec![],
        join_parts: false,
        licence_throttled: false, acr: None, locale: None, supplement: None,
        chapters_from: ChaptersFrom::Unspecified,
    };
    let err = run(job(plan, meta(None), OutputFormat::M4b, root.path(), false), &tools)
        .await
        .expect_err("403");
    assert_eq!(err.kind, FailureKind::Expired);
}

/// The Audible Plus case: the AAX service answered a title the customer wasn't entitled
/// to with a text body and 200. That must fail as a non-retryable `InvalidPlan` quoting
/// the body (without its URLs), not as a "corrupt download", and the bogus file must go.
#[tokio::test]
async fn an_error_page_served_as_200_is_not_audio() {
    let Some(tools) = tools_or_skip().await else { return };
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let page = b"<!DOCTYPE html><html><head><title>Access Denied</title></head><body>\
        <h1>Access Denied</h1><p>You don't have permission to access \
        https://cds.audible.com/download?asin=B0PLUSTITL on this server.</p></body></html>";
    let url = server.add("book.aax", page.to_vec());
    let plan = DownloadPlan {
        parts: vec![DownloadPart::Aax {
            url,
            headers: Default::default(),
            activation_bytes: "1a2b3c4d".into(),
            filename: "book.aax".into(),
        }],
        embed_metadata: true,
        chapters: vec![],
        join_parts: false,
        licence_throttled: false, acr: None, locale: None, supplement: None,
        chapters_from: ChaptersFrom::Unspecified,
    };
    let job = job(plan, meta(None), OutputFormat::M4b, root.path(), false);
    let (work, dest) = (job.work_dir.clone(), job.dest_dir.clone());
    let err = run(job, &tools).await.expect_err("an error page is not a book");
    println!("error: {}", err.message);
    assert_eq!(err.kind, FailureKind::InvalidPlan, "{}", err.message);
    assert!(!err.is_retryable());
    assert!(err.message.contains("not audio"), "{}", err.message);
    assert!(err.message.contains("Access Denied"), "{}", err.message);
    assert!(!err.message.contains("cds.audible.com"), "URL leaked: {}", err.message);
    assert!(!work.join("book.aax").exists(), "the bogus file is deleted for the next attempt");
    assert!(names_in(&dest).is_empty(), "nothing left in the book folder");
    let downloads = server.hits().iter().filter(|h| h.path == "/book.aax").count();
    assert_eq!(downloads, 1);
}

// ------------------------------------------------------------------ PDF supplements

const PDF: &[u8] = b"%PDF-1.7\n1 0 obj << /Type /Catalog >> endobj\ntrailer << >>\n%%EOF\n";

/// One plain M4B and, when `pdf` names a served path, the plan's supplement.
fn plan_with_supplement(server: &TestServer, scratch: &Path, pdf: Option<&str>) -> DownloadPlan {
    let book = tone(scratch, "book-src.m4b", 440, 4, 44_100, "aac", &["-f", "ipod"]);
    DownloadPlan {
        parts: vec![plain(server.add("book.m4b", book), "B0TEST.m4b")],
        embed_metadata: true,
        supplement: pdf.map(|p| PlanSupplement { url: format!("{}/{p}", server.base), headers: Default::default() }),
        ..Default::default()
    }
}

fn wanting_supplement(mut job: PipelineJob) -> PipelineJob {
    job.supplement = SupplementOptions { fetch: true, overwrite: false };
    job
}

/// No file of the job's left behind under a temp name.
fn no_temps(dir: &Path) {
    let names = names_in(dir);
    assert!(names.iter().all(|n| !n.starts_with(".librisync-tmp")), "{names:?}");
}

#[tokio::test]
async fn the_pdf_supplement_is_saved_beside_the_book() {
    let Some(tools) = tools_or_skip().await else { return };
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    server.add("companion.pdf", PDF.to_vec());
    let plan = plan_with_supplement(&server, root.path(), Some("companion.pdf"));
    let job = wanting_supplement(job(plan, meta(None), OutputFormat::M4b, root.path(), false));
    let dest = job.dest_dir.clone();

    let out = run(job, &tools).await.expect("pipeline");

    let pdf = dest.join("The Test Book.pdf");
    assert_eq!(
        out.supplement,
        Some(SupplementOutcome::Saved { path: pdf.clone(), bytes: PDF.len() as u64, kept_existing: false })
    );
    assert_eq!(std::fs::read(&pdf).unwrap(), PDF);
    assert_eq!(names_in(&dest), vec!["The Test Book.m4b", "The Test Book.pdf"]);
    let json = serde_json::to_value(&out.supplement).unwrap();
    assert_eq!(json["status"], "saved", "{json}");
}

#[tokio::test]
async fn a_supplement_that_is_not_a_pdf_is_dropped_and_the_book_still_succeeds() {
    let Some(tools) = tools_or_skip().await else { return };
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    server.add("companion.pdf", b"<!DOCTYPE html><html><body>Sign in</body></html>".to_vec());
    let plan = plan_with_supplement(&server, root.path(), Some("companion.pdf"));
    let job = wanting_supplement(job(plan, meta(None), OutputFormat::M4b, root.path(), false));
    let dest = job.dest_dir.clone();

    let out = run(job, &tools).await.expect("the book does not fail over its PDF");

    match &out.supplement {
        Some(SupplementOutcome::Failed { kind: FailureKind::NotPdf, message }) => {
            assert!(message.contains("web page"), "{message}")
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(names_in(&dest), vec!["The Test Book.m4b"], "nothing saved under the PDF's name");
    no_temps(&dest);
}

#[tokio::test]
async fn a_missing_or_expired_supplement_is_reported_and_the_book_still_succeeds() {
    let Some(tools) = tools_or_skip().await else { return };
    for (path, kind) in [("gone.pdf", FailureKind::Http), ("expired/companion.pdf", FailureKind::Expired)] {
        let root = tempfile::tempdir().unwrap();
        let server = TestServer::start().await;
        let plan = plan_with_supplement(&server, root.path(), Some(path));
        let job = wanting_supplement(job(plan, meta(None), OutputFormat::M4b, root.path(), false));
        let dest = job.dest_dir.clone();

        let out = run(job, &tools).await.expect("the book does not fail over its PDF");

        match &out.supplement {
            Some(SupplementOutcome::Failed { kind: k, message }) => {
                assert_eq!(*k, kind, "{path}: {message}");
                assert!(!message.contains(&server.base), "no signed URL in the message: {message}");
            }
            other => panic!("{path}: {other:?}"),
        }
        assert_eq!(names_in(&dest), vec!["The Test Book.m4b"], "{path}");
        no_temps(&dest);
    }
}

#[tokio::test]
async fn the_supplement_is_fetched_only_when_the_job_asks() {
    let Some(tools) = tools_or_skip().await else { return };
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    server.add("companion.pdf", PDF.to_vec());
    let plan = plan_with_supplement(&server, root.path(), Some("companion.pdf"));
    let out = run(job(plan, meta(None), OutputFormat::M4b, root.path(), false), &tools).await.expect("pipeline");
    assert_eq!(out.supplement, None);
    assert!(server.hits().iter().all(|h| h.path != "/companion.pdf"), "{:?}", server.hits());

    // Asked for, but the licence named none: Audible has no PDF for the title.
    let root = tempfile::tempdir().unwrap();
    let plan = plan_with_supplement(&server, root.path(), None);
    let job = wanting_supplement(job(plan, meta(None), OutputFormat::M4b, root.path(), false));
    let out = run(job, &tools).await.expect("pipeline");
    assert_eq!(out.supplement, Some(SupplementOutcome::NotOffered));
}

/// The back-fill path (Libation 870b596d): a supplement for a book already on disk,
/// outside a pipeline run. Needs no ffmpeg.
#[tokio::test]
async fn a_supplement_is_saved_for_a_book_already_downloaded() {
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    server.add("companion.pdf", PDF.to_vec());
    let supplement = PlanSupplement { url: format!("{}/companion.pdf", server.base), headers: Default::default() };
    let dest = root.path().join("Ann Author/The Test Book");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("The Test Book.m4b"), b"audio").unwrap();
    let pdf = dest.join("The Test Book.pdf");
    let save = |overwrite| {
        let (supplement, dest) = (supplement.clone(), dest.clone());
        async move {
            pipeline::save_supplement(&reqwest::Client::new(), &supplement, &dest, "The Test Book", overwrite, CancellationToken::new())
                .await
        }
    };

    let saved = SupplementOutcome::Saved { path: pdf.clone(), bytes: PDF.len() as u64, kept_existing: false };
    assert_eq!(save(false).await, saved);
    assert_eq!(std::fs::read(&pdf).unwrap(), PDF);

    // A valid PDF already there is kept without a request, unless overwriting.
    let hits = server.hits().len();
    assert_eq!(
        save(false).await,
        SupplementOutcome::Saved { path: pdf.clone(), bytes: PDF.len() as u64, kept_existing: true }
    );
    assert_eq!(server.hits().len(), hits, "nothing fetched");
    assert_eq!(save(true).await, saved);
    assert_eq!(server.hits().len(), hits + 1);

    // An error page an earlier version saved under the name is replaced.
    std::fs::write(&pdf, b"{\"message\":\"Not found\"}").unwrap();
    assert_eq!(save(false).await, saved);
    assert_eq!(std::fs::read(&pdf).unwrap(), PDF);
    no_temps(&dest);

    // A book folder that is gone is not recreated for a PDF alone.
    let missing = root.path().join("Ann Author/Moved Away");
    let outcome = pipeline::save_supplement(
        &reqwest::Client::new(),
        &supplement,
        &missing,
        "Moved Away",
        false,
        CancellationToken::new(),
    )
    .await;
    assert!(matches!(outcome, SupplementOutcome::Failed { kind: FailureKind::Io, .. }), "{outcome:?}");
    assert!(!missing.exists());
}

/// MP3 per chapter: the PDF is named after the book (its stem), not after a chapter
/// file, and sits beside the chapter files.
#[tokio::test]
async fn the_pdf_supplement_is_saved_beside_mp3_chapter_files() {
    let Some(tools) = tools_or_skip().await else { return };
    let root = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    server.add("companion.pdf", PDF.to_vec());
    let mut plan = one_file_with_store_chapters(&server, root.path());
    plan.supplement = Some(PlanSupplement { url: format!("{}/companion.pdf", server.base), headers: Default::default() });
    let job = wanting_supplement(job(plan, meta(None), OutputFormat::Mp3, root.path(), false));
    let dest = job.dest_dir.clone();

    let out = run(job, &tools).await.expect("pipeline");

    assert_eq!(
        names_in(&dest),
        vec!["01 - Introduction Chapter 1.mp3", "02 - Chapter 2.mp3", "The Test Book.pdf"]
    );
    assert_eq!(out.audio_files.len(), 2, "the PDF is not an audio file");
    assert!(matches!(&out.supplement, Some(SupplementOutcome::Saved { kept_existing: false, .. })), "{:?}", out.supplement);
    assert!(pipeline::supplement_present(&dest, "The Test Book").await);
    no_temps(&dest);
}
