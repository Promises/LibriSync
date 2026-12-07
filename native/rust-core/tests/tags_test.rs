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
