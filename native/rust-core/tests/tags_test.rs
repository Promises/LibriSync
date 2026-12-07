//! The identity-tag reader against files written by a real ffmpeg, the way the Android
//! app and the server pipeline write them. Skipped (with a note) when ffmpeg isn't
//! installed.

use std::path::Path;
use std::process::Command;

use rust_core::tags::read_identity;

fn ffmpeg(args: &[&str]) -> bool {
    match Command::new("ffmpeg").args(["-v", "error", "-y"]).args(args).status() {
        Ok(s) => s.success(),
        Err(_) => false,
    }
}

fn identity(path: &Path) -> rust_core::tags::FileIdentity {
    read_identity(&mut std::fs::File::open(path).unwrap()).unwrap()
}

#[test]
fn ffmpeg_written_files_give_up_their_ids() {
    let dir = tempfile::tempdir().unwrap();
    let tone = ["-f", "lavfi", "-i", "sine=frequency=440:duration=3"];

    // The Android app's M4B: the product id in `grouping` (moov at the end by default).
    let m4b = dir.path().join("app.m4b");
    let m4b_s = m4b.to_str().unwrap();
    if !ffmpeg(&[&tone[..], &["-c:a", "aac", "-metadata", "title=Red Rising", "-metadata", "grouping=B00I2VWW5U", "-f", "mp4", m4b_s]].concat()) {
        eprintln!("ffmpeg not available; skipping");
        return;
    }
    assert_eq!(identity(&m4b).grouping.as_deref(), Some("B00I2VWW5U"));

    // The same with the metadata moved before the audio.
    let fast = dir.path().join("fast.m4b");
    assert!(ffmpeg(&["-i", m4b_s, "-c", "copy", "-movflags", "+faststart", "-f", "mp4", fast.to_str().unwrap()]));
    assert_eq!(identity(&fast).candidate_ids(), ["B00I2VWW5U"]);

    // The server's MP3: `asin`/`isbn` as TXXX frames; the app's MP3: `grouping` (TIT1).
    let mp3 = dir.path().join("book.mp3");
    assert!(ffmpeg(&[&tone[..], &[
        "-c:a", "libmp3lame", "-id3v2_version", "3",
        "-metadata", "asin=B00I2VWW5U", "-metadata", "isbn=9781470380281",
        "-metadata", "grouping=audiobooksdotcom_207032", mp3.to_str().unwrap(),
    ]].concat()));
    let id = identity(&mp3);
    assert_eq!(id.asin.as_deref(), Some("B00I2VWW5U"));
    assert_eq!(id.isbn.as_deref(), Some("9781470380281"));
    assert_eq!(id.grouping.as_deref(), Some("audiobooksdotcom_207032"));
}

#[test]
fn tags_written_into_a_real_m4b_keep_its_chapters_cover_and_audio() {
    use rust_core::tags::{rewrite_m4b, write_m4b, IdentityTags, Placement};
    let dir = tempfile::tempdir().unwrap();
    let meta = dir.path().join("chapters.txt");
    std::fs::write(&meta, ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=2000\ntitle=One\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=2000\nEND=4000\ntitle=Two\n").unwrap();
    let cover = dir.path().join("cover.jpg");
    let book = dir.path().join("book.m4b");
    if !ffmpeg(&["-f", "lavfi", "-i", "color=c=red:s=64x64", "-frames:v", "1", cover.to_str().unwrap()]) {
        eprintln!("ffmpeg not available; skipping");
        return;
    }
    let tags = IdentityTags { source: "librofm".into(), id: "9781470380281".into(), asin: None, isbn: Some("9781470380281".into()) };

    // (faststart, placement); None = rewrite_m4b, the server's copy-and-rename.
    for (faststart, placement) in [
        (false, Some(Placement::Compact)),
        (true, Some(Placement::CrashSafe)),
        (true, None),
        (false, None),
    ] {
        let mut args = vec![
            "-f", "lavfi", "-i", "sine=frequency=440:duration=4",
            "-i", meta.to_str().unwrap(), "-i", cover.to_str().unwrap(),
            "-map", "0:a", "-map", "2:v", "-map_chapters", "1",
            "-c:a", "aac", "-c:v", "mjpeg", "-disposition:v:0", "attached_pic",
            "-metadata", "title=Red Rising", "-metadata", "grouping=9781470380281",
        ];
        if faststart {
            args.extend(["-movflags", "+faststart"]);
        }
        args.extend(["-f", "ipod", book.to_str().unwrap()]);
        assert!(ffmpeg(&args));
        let decode_before = audio_md5(&book);

        match placement {
            Some(p) => {
                write_m4b(&book, &tags, p, true).unwrap();
            }
            None => {
                let before = std::fs::metadata(&book).unwrap().len();
                rewrite_m4b(&book, &tags, true).unwrap();
                let bytes = std::fs::read(&book).unwrap();
                let at = |t: &[u8]| bytes.windows(4).position(|w| w == t).unwrap();
                assert_eq!(at(b"moov") < at(b"mdat"), faststart, "the rewrite keeps the layout");
                let grown = bytes.len() as i64 - before as i64;
                assert!(grown.abs() < 2_000, "only the tags changed size ({grown} bytes): no dead copy left");
            }
        }

        let probe = Command::new("ffprobe")
            .args(["-v", "error", "-show_chapters", "-show_entries", "format_tags:stream=codec_name", "-of", "json"])
            .arg(&book)
            .output()
            .unwrap();
        assert!(probe.status.success(), "ffprobe failed: {}", String::from_utf8_lossy(&probe.stderr));
        let json: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
        let tag = |k: &str| json["format"]["tags"][k].as_str().map(String::from);
        assert_eq!(tag("LIBRISYNC_SOURCE").as_deref(), Some("librofm"), "faststart={faststart}");
        assert_eq!(tag("ISBN").as_deref(), Some("9781470380281"));
        assert_eq!(tag("title").as_deref(), Some("Red Rising"));
        assert_eq!(tag("grouping"), None, "product-id grouping dropped");
        assert_eq!(json["chapters"].as_array().unwrap().len(), 2, "chapters kept");
        let codecs: Vec<&str> = json["streams"].as_array().unwrap().iter().filter_map(|s| s["codec_name"].as_str()).collect();
        assert!(codecs.contains(&"mjpeg"), "cover kept: {codecs:?}");
        assert_eq!(audio_md5(&book), decode_before, "decoded audio identical");
    }
}

/// MD5 of the decoded audio: equal before and after means not one sample changed.
fn audio_md5(path: &Path) -> String {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-map", "0:a", "-f", "md5", "-"])
        .output()
        .unwrap();
    assert!(out.status.success(), "decode failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[tokio::test]
async fn retagging_a_downloaded_book_changes_only_its_tags() {
    use rust_core::pipeline::{retag_book, BookMeta, MediaTools};
    let dir = tempfile::tempdir().unwrap();
    let book = dir.path().join("Animal Farm");
    std::fs::create_dir(&book).unwrap();
    let meta_file = dir.path().join("chapters.txt");
    std::fs::write(&meta_file, ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=1500\ntitle=One\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=1500\nEND=3000\ntitle=Two\n").unwrap();
    let m4b = book.join("Animal Farm.m4b");
    // An M4B as an older build wrote it: the product id in grouping, no identity keys.
    if !ffmpeg(&[
        "-f", "lavfi", "-i", "sine=frequency=440:duration=3", "-i", meta_file.to_str().unwrap(),
        "-map", "0:a", "-map_chapters", "1", "-c:a", "aac",
        "-metadata", "title=Animal Farm", "-metadata", "grouping=chirp_224712", "-f", "ipod", m4b.to_str().unwrap(),
    ]) {
        eprintln!("ffmpeg not available; skipping");
        return;
    }
    // Two chapter MP3s as an older server wrote them: asin/isbn-less, no identity keys.
    for n in 1..=2 {
        assert!(ffmpeg(&[
            "-f", "lavfi", "-i", "sine=frequency=330:duration=2", "-c:a", "libmp3lame", "-id3v2_version", "3",
            "-metadata", &format!("title=Chapter {n}"), "-metadata", "album=Animal Farm",
            book.join(format!("0{n} - Chapter {n}.mp3")).to_str().unwrap(),
        ]));
    }
    let before: Vec<String> = ["Animal Farm.m4b", "01 - Chapter 1.mp3", "02 - Chapter 2.mp3"]
        .iter()
        .map(|f| audio_md5(&book.join(f)))
        .collect();

    let meta = BookMeta {
        product_id: "chirp_224712".into(),
        title: "Animal Farm".into(),
        source: Some("chirp".into()),
        ..Default::default()
    };
    // A leftover temp copy from an interrupted run is swept.
    std::fs::write(book.join(".Animal Farm.m4b.librisync-retag"), b"half a copy").unwrap();
    let tools = MediaTools::from_env();
    let report = retag_book(&tools, &book, &meta, true).await;
    assert_eq!((report.updated, report.current, report.skipped), (3, 0, 0), "{report:?}");
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert!(report.sidecar_written);

    let after: Vec<String> = ["Animal Farm.m4b", "01 - Chapter 1.mp3", "02 - Chapter 2.mp3"]
        .iter()
        .map(|f| audio_md5(&book.join(f)))
        .collect();
    assert_eq!(before, after, "not one sample changed");
    let m4b_id = identity(&m4b);
    assert_eq!(m4b_id.source.as_deref(), Some("chirp"));
    assert_eq!(m4b_id.grouping, None, "the old grouping marker is gone");
    assert_eq!(identity(&book.join("02 - Chapter 2.mp3")).id.as_deref(), Some("chirp_224712"));
    let probe = Command::new("ffprobe").args(["-v", "error", "-show_chapters", "-of", "csv"]).arg(&m4b).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&probe.stdout).lines().count(), 2, "chapters kept");
    assert!(std::fs::read_to_string(book.join("metadata.opf")).unwrap().contains("<dc:tag>Chirp</dc:tag>"));
    assert!(std::fs::read_dir(&book).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().starts_with('.')), "no temp files left");

    // A second run finds everything current and writes nothing.
    let again = retag_book(&tools, &book, &meta, true).await;
    assert_eq!((again.updated, again.current, again.sidecar_written), (0, 3, false), "{again:?}");
}
