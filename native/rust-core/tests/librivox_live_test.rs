//! Live end-to-end test of the LibriVox provider and `rust_core::pipeline`.
//!
//! Ignored by default: it talks to librivox.org and downloads a whole (short) book from
//! archive.org. No account is needed.
//!
//! ```bash
//! cargo test --test librivox_live_test -- --ignored --nocapture
//! ```
//!
//! `LIBRIVOX_LIVE_ID` picks the book (default 12492, "The Raven and The Philosophy of
//! Composition": three sections, ~43 minutes, ~20 MB), `PIPELINE_LIVE_FORMAT=mp3` tests
//! MP3 per chapter instead of M4B, and `PIPELINE_LIVE_OUT` keeps the result in a
//! directory instead of a temp dir.
//!
//! Flow: resolve the book's page URL back to its id → record it on the shelf of an
//! in-memory DB → plan through `AnyProvider` → `pipeline::run` → assert one M4B with a
//! chapter per section (or one MP3 per section).

use std::process::Command;
use std::sync::Arc;

use rust_core::pipeline::{self, BookMeta, MediaTools, OutputFormat, PipelineJob, Progress};
use rust_core::providers::librivox::{self, BookRef};
use rust_core::providers::{AnyProvider, ProviderId};
use rust_core::storage::Database;
use tokio_util::sync::CancellationToken;

#[tokio::test]
#[ignore]
async fn librivox_book_through_the_pipeline() {
    let tools = MediaTools::from_env();
    println!("ffmpeg {}", tools.check().await.expect("a usable ffmpeg"));

    let id = std::env::var("LIBRIVOX_LIVE_ID").unwrap_or_else(|_| "12492".into());
    let book = librivox::fetch_book(&id).await.expect("fetch the book");
    println!("{} \"{}\" by {:?}, read by {:?}: {} sections, {} s", book.id, book.title, book.authors, book.readers, book.sections.len(), book.total_secs);

    // The page URL resolves back to the same id.
    let page = book.librivox_url.clone().expect("a librivox.org page");
    let r = librivox::parse_book_ref(&page).expect("a page reference");
    assert!(matches!(r, BookRef::Page(_)), "{r:?}");
    assert_eq!(librivox::resolve_book_ref(&r).await.expect("resolve the page"), id);
    if let Some(item) = &book.archive_item {
        let r = librivox::parse_book_ref(&format!("https://archive.org/details/{item}")).unwrap();
        assert_eq!(librivox::resolve_book_ref(&r).await.expect("resolve the archive item"), id);
    }

    let db = Database::new_in_memory().await.unwrap();
    librivox::record_book(&db, librivox::ACCOUNT_ID, &book).await.expect("record");
    let any = AnyProvider::get(ProviderId::Librivox).unwrap();
    let provider = any.as_provider();
    let creds = provider.login(serde_json::json!({})).await.unwrap();
    let plan = provider
        .download_plan(&db, &creds, &book.product_id(), &serde_json::json!({}))
        .await
        .expect("download plan");
    assert_eq!(plan.parts.len(), book.sections.len());

    let format = match std::env::var("PIPELINE_LIVE_FORMAT").as_deref() {
        Ok("mp3") => OutputFormat::Mp3,
        _ => OutputFormat::M4b,
    };
    let temp = tempfile::tempdir().unwrap();
    let root = std::env::var("PIPELINE_LIVE_OUT").map(std::path::PathBuf::from).unwrap_or_else(|_| temp.path().to_path_buf());
    let job = PipelineJob {
        plan,
        meta: BookMeta {
            product_id: book.product_id(),
            title: book.title.clone(),
            authors: book.authors.clone(),
            narrators: book.readers.clone(),
            publisher: Some("LibriVox".into()),
            description: Some(book.description.clone()),
            language: Some(book.language.clone()),
            genres: book.genres.clone(),
            cover_url: book.cover_url.clone(),
            ..Default::default()
        },
        format,
        work_dir: root.join("work"),
        dest_dir: root.join("library").join(&book.title),
        file_stem: book.title.clone(),
        write_sidecars: true,
        supplement: Default::default(),
    };
    let progress: pipeline::ProgressFn = Arc::new(|_: Progress| {});
    let started = std::time::Instant::now();
    let out = pipeline::run(job, &tools, &reqwest::Client::new(), progress, CancellationToken::new())
        .await
        .expect("pipeline");
    println!("done in {:.1?}: {:?}", started.elapsed(), out.audio_files);

    match format {
        OutputFormat::M4b => {
            assert_eq!(out.audio_files.len(), 1);
            let probe = Command::new(std::env::var("FFPROBE_PATH").unwrap_or_else(|_| "ffprobe".into()))
                .args(["-v", "error", "-print_format", "json", "-show_chapters", "-show_streams"])
                .arg(&out.audio_files[0])
                .output()
                .expect("ffprobe");
            let probe: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
            let titles: Vec<&str> = probe["chapters"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c["tags"]["title"].as_str().unwrap_or_default())
                .collect();
            println!("chapters: {titles:?}");
            assert_eq!(probe["streams"][0]["codec_name"], "aac");
            let expected: Vec<&str> = book.sections.iter().map(|s| s.title.as_str()).collect();
            assert_eq!(titles, expected);
        }
        OutputFormat::Mp3 => assert_eq!(out.audio_files.len(), book.sections.len()),
    }
}
