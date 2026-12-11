//! Chapter lists: the FFMETADATA chapter file, the concat-demuxer list, and
//! `NN - Title.mp3` naming.
//!
//! Port of `writeJoinFiles`, `escapeFfmetadata` and the chapter naming in
//! `encodeChaptersToMp3` (`modules/expo-rust-bridge/android/.../DownloadOrchestrator.kt`).

use std::path::Path;

use crate::providers::PlanChapter;

use super::fsutil::sanitize_file_name;

/// One chapter, in milliseconds from the start of the book.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Chapter {
    pub title: String,
    pub start_ms: u64,
    pub end_ms: u64,
}

impl Chapter {
    pub(crate) fn duration_ms(&self) -> u64 {
        self.end_ms.saturating_sub(self.start_ms)
    }
}

/// The plan's chapters, minus empty ones (`end <= start`), with blank titles filled in.
pub(crate) fn from_plan(chapters: &[PlanChapter]) -> Vec<Chapter> {
    normalise(
        chapters
            .iter()
            .map(|c| Chapter {
                title: c.title.clone(),
                start_ms: c.start_ms,
                end_ms: c.end_ms,
            })
            .collect(),
    )
}

/// Drop chapters with `end <= start` and give untitled ones `Chapter n`.
pub(crate) fn normalise(chapters: Vec<Chapter>) -> Vec<Chapter> {
    chapters
        .into_iter()
        .filter(|c| c.end_ms > c.start_ms)
        .enumerate()
        .map(|(i, mut c)| {
            if c.title.trim().is_empty() {
                c.title = format!("Chapter {}", i + 1);
            }
            c
        })
        .collect()
}

/// For a joined plan with exactly one chapter per part: the plan's titles, timed by the
/// parts' probed durations (`durations[i]` for part `i`) instead of the store's figures.
/// `None` when the counts differ or a duration is unknown — the plan's own times are
/// then used as they are.
pub(crate) fn retime_per_part(chapters: &[PlanChapter], durations: &[Option<u64>]) -> Option<Vec<Chapter>> {
    if chapters.is_empty() || chapters.len() != durations.len() {
        return None;
    }
    let mut cursor = 0u64;
    let mut out = Vec::with_capacity(chapters.len());
    for (chapter, duration) in chapters.iter().zip(durations) {
        let length = (*duration)?;
        out.push(Chapter { title: chapter.title.clone(), start_ms: cursor, end_ms: cursor + length });
        cursor += length;
    }
    Some(normalise(out))
}

/// Chapters shorter than this are merged into the next one before a book is split into
/// one MP3 per chapter. Libation's `MinimumFileDuration` default (3 s, 068f3731).
pub(crate) const MIN_SPLIT_CHAPTER_MS: u64 = 3_000;

/// Port of Libation's `combineShortChapters` (`FileLiberator/DownloadOptions.Factory.cs`):
/// a chapter shorter than `min_ms` absorbs the chapters after it until it is long
/// enough, titles joined with a space ("Part 1" + "Chapter 1" → "Part 1 Chapter 1").
/// A short final chapter has nothing to absorb and stays. Only for splitting: a
/// chapter marker inside one file costs nothing, a two-second file is clutter.
pub(crate) fn combine_short(chapters: &[Chapter], min_ms: u64) -> Vec<Chapter> {
    let mut out: Vec<Chapter> = Vec::with_capacity(chapters.len());
    let mut iter = chapters.iter().cloned();
    while let Some(mut chapter) = iter.next() {
        while chapter.duration_ms() < min_ms {
            let Some(next) = iter.next() else { break };
            chapter.title = format!("{} {}", chapter.title, next.title);
            chapter.end_ms = next.end_ms;
        }
        out.push(chapter);
    }
    out
}

/// Make the last chapter end where the audio does. Audible's chapter data is sometimes
/// short of (or past) the real file length; split by it, the tail of the book would be
/// lost. Port of the "prevent erroneous truncation" step in Libation's
/// `DownloadDecryptBook.Converter_RetrievedMetadata`. Unknown duration: unchanged.
pub(crate) fn end_at_duration(mut chapters: Vec<Chapter>, duration_ms: Option<u64>) -> Vec<Chapter> {
    if let (Some(last), Some(duration)) = (chapters.last_mut(), duration_ms) {
        if duration > last.start_ms {
            last.end_ms = duration;
        }
    }
    chapters
}

/// Escape a value for an FFMETADATA file: `=`, `;`, `#`, `\` and newline are prefixed
/// with a backslash. Carriage returns and NULs are dropped — they have no escaped form.
pub(crate) fn escape_ffmetadata(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '=' | ';' | '#' | '\\' | '\n' => {
                out.push('\\');
                out.push(c);
            }
            '\r' | '\0' => {}
            c => out.push(c),
        }
    }
    out
}

/// An `;FFMETADATA1` file holding only chapters (absolute ms, `TIMEBASE=1/1000`).
pub(crate) fn ffmetadata(chapters: &[Chapter]) -> String {
    let mut out = String::from(";FFMETADATA1\n");
    for chapter in chapters {
        out.push_str("[CHAPTER]\nTIMEBASE=1/1000\n");
        out.push_str(&format!("START={}\nEND={}\n", chapter.start_ms, chapter.end_ms));
        out.push_str(&format!("title={}\n", escape_ffmetadata(&chapter.title)));
    }
    out
}

/// A concat-demuxer list: one `file '<path>'` line per input, `'` escaped as `'\''`.
pub(crate) fn concat_list(paths: &[&Path]) -> String {
    let mut out = String::from("ffconcat version 1.0\n");
    for path in paths {
        let escaped = path.to_string_lossy().replace('\'', "'\\''");
        out.push_str(&format!("file '{escaped}'\n"));
    }
    out
}

/// File name for chapter `n` (1-based) of `total`: `NN - Title.mp3`. The number is
/// zero-padded to at least two digits, and to the width of `total` beyond 99, so the
/// files sort in playback order.
pub(crate) fn chapter_file_name(n: usize, total: usize, title: &str) -> String {
    let width = total.to_string().len().max(2);
    let fallback = format!("Chapter {n}");
    format!(
        "{n:0width$} - {}.mp3",
        sanitize_file_name(title, &fallback),
        width = width
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(title: &str, start_ms: u64, end_ms: u64) -> Chapter {
        Chapter { title: title.into(), start_ms, end_ms }
    }

    #[test]
    fn ffmetadata_escapes_special_characters() {
        assert_eq!(escape_ffmetadata("a=b;c#d\\e"), "a\\=b\\;c\\#d\\\\e");
        assert_eq!(escape_ffmetadata("line1\nline2"), "line1\\\nline2");
        assert_eq!(escape_ffmetadata("crlf\r\nend"), "crlf\\\nend");
        assert_eq!(escape_ffmetadata("plain title"), "plain title");
    }

    #[test]
    fn ffmetadata_lists_chapters_in_milliseconds() {
        let text = ffmetadata(&[ch("One", 0, 1500), ch("Two = 2", 1500, 3000)]);
        assert_eq!(
            text,
            ";FFMETADATA1\n\
             [CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=1500\ntitle=One\n\
             [CHAPTER]\nTIMEBASE=1/1000\nSTART=1500\nEND=3000\ntitle=Two \\= 2\n"
        );
    }

    #[test]
    fn concat_list_quotes_paths() {
        let list = concat_list(&[Path::new("/w/001.m4a"), Path::new("/w/it's.m4a")]);
        assert_eq!(
            list,
            "ffconcat version 1.0\nfile '/w/001.m4a'\nfile '/w/it'\\''s.m4a'\n"
        );
    }

    #[test]
    fn chapter_names_are_padded_and_sanitised() {
        assert_eq!(chapter_file_name(1, 12, "Opening Credits"), "01 - Opening Credits.mp3");
        assert_eq!(chapter_file_name(7, 9, "Part 2: Home/Away"), "07 - Part 2 Home Away.mp3");
        assert_eq!(chapter_file_name(3, 150, "Three"), "003 - Three.mp3");
        assert_eq!(chapter_file_name(150, 150, "Last"), "150 - Last.mp3");
        assert_eq!(chapter_file_name(4, 10, "  ?? "), "04 - Chapter 4.mp3");
    }

    #[test]
    fn per_part_chapters_take_the_probed_durations() {
        let plan = |t: &str, s, e| PlanChapter { title: t.into(), start_ms: s, end_ms: e };
        let chapters = [plan("One", 0, 60_000), plan("Two", 60_000, 120_000)];
        assert_eq!(
            retime_per_part(&chapters, &[Some(60_400), Some(59_000)]),
            Some(vec![ch("One", 0, 60_400), ch("Two", 60_400, 119_400)])
        );
        assert_eq!(retime_per_part(&chapters, &[Some(1), None]), None, "an unknown duration");
        assert_eq!(retime_per_part(&chapters, &[Some(1)]), None, "not one chapter per part");
        assert_eq!(retime_per_part(&[], &[]), None);
    }

    #[test]
    fn short_chapters_merge_into_the_next_as_libation_does() {
        // The example in Libation's combineShortChapters comment.
        let book = [
            ch("Part 1", 0, 2_000),
            ch("Chapter 1", 2_000, 2_100_000),
            ch("Chapter 2", 2_100_000, 3_720_000),
            ch("Part 2", 3_720_000, 3_722_000),
            ch("Chapter 3", 3_722_000, 6_060_000),
            ch("Chapter 4", 6_060_000, 7_500_000),
        ];
        assert_eq!(
            combine_short(&book, MIN_SPLIT_CHAPTER_MS),
            vec![
                ch("Part 1 Chapter 1", 0, 2_100_000),
                ch("Chapter 2", 2_100_000, 3_720_000),
                ch("Part 2 Chapter 3", 3_720_000, 6_060_000),
                ch("Chapter 4", 6_060_000, 7_500_000),
            ]
        );
    }

    #[test]
    fn a_run_of_short_chapters_merges_until_long_enough_and_a_short_last_one_stays() {
        let book = [
            ch("A", 0, 1_000),
            ch("B", 1_000, 2_000),
            ch("C", 2_000, 3_500),
            ch("D", 3_500, 60_000),
            ch("End", 60_000, 61_000),
        ];
        assert_eq!(
            combine_short(&book, 3_000),
            vec![ch("A B C", 0, 3_500), ch("D", 3_500, 60_000), ch("End", 60_000, 61_000)]
        );
        // Exactly the minimum is long enough; zero disables merging.
        assert_eq!(combine_short(&[ch("A", 0, 3_000), ch("B", 3_000, 4_000)], 3_000).len(), 2);
        assert_eq!(combine_short(&book, 0), book.to_vec());
        assert!(combine_short(&[], 3_000).is_empty());
    }

    #[test]
    fn the_last_chapter_ends_with_the_audio() {
        let book = vec![ch("One", 0, 1_000), ch("Two", 1_000, 2_000)];
        assert_eq!(end_at_duration(book.clone(), Some(2_500))[1], ch("Two", 1_000, 2_500));
        assert_eq!(end_at_duration(book.clone(), Some(1_800))[1], ch("Two", 1_000, 1_800));
        assert_eq!(end_at_duration(book.clone(), None), book);
        assert_eq!(end_at_duration(book.clone(), Some(900)), book, "ends before the last starts");
        assert!(end_at_duration(Vec::new(), Some(5)).is_empty());
    }

    #[test]
    fn normalise_drops_empty_chapters_and_names_untitled_ones() {
        let out = normalise(vec![ch("", 0, 1000), ch("Zero", 1000, 1000), ch("B", 1000, 2000)]);
        assert_eq!(out, vec![ch("Chapter 1", 0, 1000), ch("B", 1000, 2000)]);
    }
}
