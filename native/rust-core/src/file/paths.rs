// LibriSync - Audible Library Sync for Mobile
// Copyright (C) 2025 Henning Berge
//
// This program is a Rust port of Libation (https://github.com/rmcrackan/Libation)
// Original work Copyright (C) Libation contributors
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program. If not, see <https://www.gnu.org/licenses/>.


//! Path generation and naming templates
//!
//! # Reference C# Sources
//! - `FileManager/NamingTemplate/NamingTemplate.cs` - Template engine
//! - `FileManager/ReplacementCharacters.cs` - Character replacement
//! - `FileManager/FileUtility.cs` - Path sanitization
//! - `LibationFileManager/Configuration.LibationFiles.cs` - Default paths
//!
//! # Template System
//! - Templates use placeholders: `{title}`, `{author}`, etc.
//! - Sanitize for filesystem compatibility
//! - Handle path length limits
//! - Avoid filename collisions

use crate::audio::metadata::AudioMetadata;
use crate::error::{LibationError, Result};
use regex::Regex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

// Platform-specific path limits (in bytes for UTF-8)
#[cfg(target_os = "windows")]
const MAX_PATH_LENGTH: usize = 260;
#[cfg(not(target_os = "windows"))]
const MAX_PATH_LENGTH: usize = 4096;

#[cfg(target_os = "windows")]
const MAX_COMPONENT_LENGTH: usize = 255;
#[cfg(target_os = "macos")]
const MAX_COMPONENT_LENGTH: usize = 255; // 255 bytes in UTF-8
#[cfg(target_os = "linux")]
const MAX_COMPONENT_LENGTH: usize = 255; // 255 bytes
#[cfg(target_os = "android")]
const MAX_COMPONENT_LENGTH: usize = 255;
#[cfg(target_os = "ios")]
const MAX_COMPONENT_LENGTH: usize = 255;
#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "linux",
    target_os = "android",
    target_os = "ios"
)))]
const MAX_COMPONENT_LENGTH: usize = 255;

/// Path template for generating filenames from book metadata
///
/// # Reference: `FileManager/NamingTemplate/NamingTemplate.cs`
#[derive(Debug, Clone)]
pub struct PathTemplate {
    template: String,
}

impl PathTemplate {
    pub fn new(template: String) -> Self {
        Self { template }
    }

    /// Flat file: `{title}.m4b`
    /// Example: "All These Worlds.m4b"
    pub fn flat_file() -> Self {
        Self::new("{title}".to_string())
    }

    /// Author/Book folder: `{author}/{title}/{title}.m4b`
    /// Example: "Dennis E. Taylor/All These Worlds/All These Worlds.m4b"
    pub fn author_book_folder() -> Self {
        Self::new("{author}/{title}/{title}".to_string())
    }

    /// Author/Series+Book: `{author}/{series} {series_seq} - {title_no_series}/{series} {series_seq} - {title_no_series}.m4b`
    /// Example: "Dennis E. Taylor/Bobiverse 3 - All These Worlds/Bobiverse 3 - All These Worlds.m4b"
    /// Falls back to author/title/title if no series
    pub fn author_series_book() -> Self {
        Self::new("{author}/{series_folder}/{series_file}".to_string())
    }

    /// Legacy: Default template: `{author}/{title}`
    pub fn default_audiobook() -> Self {
        Self::new("{author}/{title}".to_string())
    }

    /// Legacy: Series template: `{author}/{series}/{title}`
    pub fn default_series() -> Self {
        Self::new("{author}/{series}/{title}".to_string())
    }

    /// Legacy: With series number: `{author}/{series} #{series_seq} - {title}`
    pub fn default_series_numbered() -> Self {
        Self::new("{author}/{series} #{series_seq} - {title}".to_string())
    }

    /// Legacy: Simple template: `{title} - {author}`
    pub fn simple() -> Self {
        Self::new("{title} - {author}".to_string())
    }

    /// Render template with metadata
    ///
    /// Each tag value has its filename characters replaced before it is inserted, so a
    /// `/` inside a value ("AC/DC") becomes `∕` and only the template's own `/` separate
    /// folders.
    ///
    /// # Reference: `FileManager/NamingTemplate/NamingTemplate.cs` Evaluate(), and
    /// `LibationFileManager/Templates/Templates.cs` GetTemplatePartsStrings(), which runs
    /// every tag value through `ReplaceFilenameChars` before the path is split.
    pub fn render(&self, metadata: &AudioMetadata) -> Result<String> {
        let tags = Self::extract_tags(metadata);

        // One pass over the template, so a value that itself looks like a tag ("{author}"
        // in a title) is never substituted again. Unknown or empty tags render as "".
        let tag_regex = Regex::new(r"\{([a-z_]+)\}").unwrap();
        let result = tag_regex.replace_all(&self.template, |caps: &regex::Captures| {
            tags.get(&caps[1])
                .map(|value| replace_chars(value, true))
                .unwrap_or_default()
        });

        // Clean up multiple slashes and whitespace
        Ok(Self::clean_path_string(&result))
    }

    /// Extract tags from metadata
    ///
    /// # Reference: `FileManager/NamingTemplate/PropertyTagCollection.cs`
    fn extract_tags(metadata: &AudioMetadata) -> HashMap<String, String> {
        let mut tags = HashMap::new();

        // Title
        tags.insert("title".to_string(), metadata.title.clone());

        // Author(s)
        if !metadata.authors.is_empty() {
            tags.insert("author".to_string(), metadata.authors[0].clone());
            tags.insert("authors".to_string(), metadata.format_authors());
        } else {
            tags.insert("author".to_string(), "Unknown Author".to_string());
            tags.insert("authors".to_string(), "Unknown Author".to_string());
        }

        // Narrator(s)
        if !metadata.narrators.is_empty() {
            tags.insert("narrator".to_string(), metadata.narrators[0].clone());
            tags.insert("narrators".to_string(), metadata.format_narrators());
        }

        // Series
        let mut title_no_series = metadata.title.clone();
        if let Some(ref series) = metadata.series {
            tags.insert("series".to_string(), series.name.clone());

            let series_seq = series.position.as_ref()
                .map(|p| p.clone())
                .unwrap_or_default();

            tags.insert("series_seq".to_string(), series_seq.clone());

            // Strip series name from title for {title_no_series} tag
            // Remove patterns like "Bobiverse 3 - " or "Cradle: " or "(Cradle Book 3)"
            // Compare the title's own prefix (same byte length as the series name), not
            // lowercased copies: lowercasing can change byte lengths, so slicing the
            // original at an offset found in a lowercased copy could split a character.
            let prefix_matches = title_no_series
                .get(..series.name.len())
                .map_or(false, |prefix| prefix.to_lowercase() == series.name.to_lowercase());

            // Try to remove series name from beginning
            if prefix_matches {
                let after_series = &title_no_series[series.name.len()..];
                // Remove common separators: " - ", ": ", " ", "#X - "
                title_no_series = after_series
                    .trim_start_matches(':')
                    .trim_start_matches('-')
                    .trim_start()
                    .to_string();
            }

            // Try to remove series name from parentheses
            let paren_pattern = format!("({})", series.name);
            if title_no_series.contains(&paren_pattern) {
                title_no_series = title_no_series.replace(&paren_pattern, "").trim().to_string();
            }

            // Build series_folder and series_file tags for Author/Series+Book pattern
            // Format: "SeriesName Seq - Title"
            let series_folder = if !series_seq.is_empty() {
                format!("{} {} - {}", series.name, series_seq, metadata.title)
            } else {
                format!("{} - {}", series.name, metadata.title)
            };

            tags.insert("series_folder".to_string(), series_folder.clone());
            tags.insert("series_file".to_string(), series_folder);
        } else {
            // No series - fall back to title/title pattern
            tags.insert("series_folder".to_string(), metadata.title.clone());
            tags.insert("series_file".to_string(), metadata.title.clone());
        }
        tags.insert("title_no_series".to_string(), title_no_series);

        // Year
        if let Some(ref date) = metadata.publication_date {
            // Extract year from date (format: YYYY-MM-DD or just YYYY)
            if let Some(year) = date.split('-').next() {
                tags.insert("year".to_string(), year.to_string());
            }
        }

        // ASIN
        if let Some(ref asin) = metadata.asin {
            tags.insert("asin".to_string(), asin.clone());
        }

        // Genre (first one)
        if !metadata.genres.is_empty() {
            tags.insert("genre".to_string(), metadata.genres[0].clone());
        }

        tags
    }

    /// Clean up path string
    fn clean_path_string(path: &str) -> String {
        // Replace multiple slashes with single slash
        let slash_regex = Regex::new(r"/+").unwrap();
        let result = slash_regex.replace_all(path, "/");

        // Trim whitespace around slashes and at ends
        let parts: Vec<&str> = result.split('/').map(|s| s.trim()).collect();
        let result = parts
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<&str>>()
            .join("/");

        result
    }
}

/// Path builder for constructing full file paths
///
/// # Reference: Multiple C# sources combined
#[derive(Debug)]
pub struct PathBuilder {
    base_directory: PathBuf,
    template: PathTemplate,
}

impl PathBuilder {
    pub fn new(base_directory: PathBuf, template: PathTemplate) -> Self {
        Self {
            base_directory,
            template,
        }
    }

    /// Build full path from metadata
    ///
    /// # Reference: `LibationFileManager/Configuration.cs` and `FileManager/FileUtility.cs`
    pub fn build_path(&self, metadata: &AudioMetadata, extension: &str) -> Result<PathBuf> {
        let relative_path = self.template.render(metadata)?;

        let mut path = self.base_directory.clone();
        for component in sanitize_relative_path(&relative_path, extension) {
            path.push(component);
        }

        // Ensure total path doesn't exceed limits
        let path_str = path.to_string_lossy();
        if path_str.as_bytes().len() > MAX_PATH_LENGTH {
            return Err(LibationError::InvalidPath(format!(
                "Path too long ({} bytes): {}",
                path_str.as_bytes().len(),
                path_str
            )));
        }

        Ok(path)
    }

    /// Build path for cover art
    pub fn build_cover_path(&self, metadata: &AudioMetadata) -> Result<PathBuf> {
        self.build_path(metadata, "jpg")
    }

    /// Build path for cue sheet
    pub fn build_cue_path(&self, audio_path: &Path) -> PathBuf {
        audio_path.with_extension("cue")
    }
}

/// Get default library path for the platform
///
/// # Reference: `LibationFileManager/Configuration.LibationFiles.cs`
pub fn get_default_library_path() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            let mut path = PathBuf::from(home);
            path.push("Library");
            path.push("Application Support");
            path.push("LibriSync");
            path.push("Library");
            return path;
        }
        return PathBuf::from("./library");
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            let mut path = PathBuf::from(home);
            path.push(".local");
            path.push("share");
            path.push("librisync");
            path.push("library");
            return path;
        }
        return PathBuf::from("./library");
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            let mut path = PathBuf::from(appdata);
            path.push("LibriSync");
            path.push("Library");
            return path;
        }
        return PathBuf::from("./library");
    }

    #[cfg(target_os = "android")]
    {
        // Android: Use app-specific directory
        // This will need to be passed from Java/Kotlin layer
        PathBuf::from("/data/data/com.librisync/files/library")
    }

    #[cfg(target_os = "ios")]
    {
        // iOS: Use documents directory
        // This will need to be determined at runtime
        if let Some(home) = std::env::var_os("HOME") {
            let mut path = PathBuf::from(home);
            path.push("Documents");
            path.push("library");
            return path;
        }
        PathBuf::from("./library")
    }

    #[cfg(not(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "windows",
        target_os = "android",
        target_os = "ios"
    )))]
    {
        PathBuf::from("./library")
    }
}

/// Sanitize filename (removes/replaces invalid characters for filenames)
///
/// Commas are dropped (a LibriSync choice since the naming presets were added; upstream
/// keeps them), invalid characters are replaced as in [`replace_chars`], and no leading
/// whitespace or trailing whitespace/dots remain.
///
/// # Reference: `FileManager/ReplacementCharacters.cs` ReplaceFilenameChars(), and the
/// trailing `[\s\.]*` rule of `FileManager/FileUtility.cs` removeInvalidWhitespace()
pub fn sanitize_filename(name: &str) -> String {
    finish_component(replace_chars(name, true), "file")
}

/// Sanitize path component (directory name)
///
/// Like [`sanitize_filename`], except that `/` and `\` are dropped rather than replaced.
///
/// # Reference: `FileManager/FileUtility.cs` GetSafePath()
pub fn sanitize_path_component(name: &str) -> String {
    finish_component(replace_chars(name, false), "folder")
}

/// Trim, guard Windows reserved names, and fall back when nothing is left.
fn finish_component(replaced: String, fallback: &str) -> String {
    let mut result = trim_component(&replaced).to_string();

    if cfg!(target_os = "windows") {
        result = handle_windows_reserved_names(&result);
    }

    if result.is_empty() {
        result = fallback.to_string();
    }

    result
}

/// No leading whitespace; no trailing whitespace or dots, in any mix ("Vol. 1. " → "Vol. 1").
/// Leading dots are kept, as upstream keeps them.
///
/// # Reference: `FileManager/FileUtility.cs` removeInvalidWhitespace() — `[\s\.]*` before
/// each separator, `\s*` after it.
fn trim_component(name: &str) -> &str {
    name.trim_start()
        .trim_end_matches(|c: char| c.is_whitespace() || c == '.')
}

/// Strip commas and replace every character that can't appear in a file name.
///
/// `is_filename`: a `/` becomes `∕` and a `\` is removed (upstream's filename-only
/// replacements). Otherwise both are dropped, since the caller has already split the
/// path on them.
///
/// # Reference: `FileManager/ReplacementCharacters.cs` ReplaceFilenameChars() /
/// ReplacePathChars()
fn replace_chars(name: &str, is_filename: bool) -> String {
    let chars: Vec<char> = name.chars().filter(|&c| c != ',').collect();
    let mut result = String::with_capacity(name.len());

    for (i, &c) in chars.iter().enumerate() {
        let prev_char = i.checked_sub(1).map(|p| chars[p]);
        let next_char = chars.get(i + 1).copied();

        if let Some(replacement) = replace_char(c, prev_char, next_char, is_filename) {
            result.push(replacement);
        }
    }

    result
}

/// Replacement for one character, `None` when it is removed. These are upstream's
/// `HiFi_NTFS` defaults (`ReplacementCharacters.Default(ntfs: true)`): Android's shared
/// storage and SAF reject the same characters NTFS does.
///
/// # Reference: `FileManager/ReplacementCharacters.cs` GetFilenameCharReplacement() /
/// GetPathCharReplacement()
fn replace_char(
    c: char,
    prev_char: Option<char>,
    next_char: Option<char>,
    is_filename: bool,
) -> Option<char> {
    // char.IsLetter(c) || char.IsNumber(c)
    let is_word = |c: Option<char>| c.map_or(false, |c| c.is_alphanumeric());

    // Smart quote handling
    if c == '"' {
        // Opening: at the start, or after a non-word character and before a word character
        if prev_char.is_none() || (!is_word(prev_char) && is_word(next_char)) {
            return Some('\u{201C}'); // “ left double quotation mark
        }
        // Closing: at the end, or after a word character and before a non-word character
        if next_char.is_none() || (!is_word(next_char) && is_word(prev_char)) {
            return Some('\u{201D}'); // ” right double quotation mark
        }
        return Some('\u{FF02}'); // ＂ fullwidth quotation mark
    }

    match c {
        '/' | '\\' if !is_filename => None,
        '/' => Some('\u{2215}'),  // ∕ division slash
        '\\' => None,             // FilenameBackSlash("")
        '<' => Some('\u{FF1C}'),  // ＜ fullwidth less-than sign
        '>' => Some('\u{FF1E}'),  // ＞ fullwidth greater-than sign
        ':' => Some('_'),
        '|' => Some('\u{23D0}'),  // ⏐ vertical line extension
        '?' => Some('\u{FF1F}'),  // ？ fullwidth question mark
        '*' => Some('\u{2731}'),  // ✱ heavy asterisk
        c if c.is_control() => Some('_'), // OtherInvalid("_"), NUL included
        c => Some(c),
    }
}

/// Handle Windows reserved filenames
///
/// # Reference: `FileManager/ReplacementCharacters.cs` and Windows filesystem docs
fn handle_windows_reserved_names(name: &str) -> String {
    let upper = name.to_uppercase();
    let reserved = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
        "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];

    for reserved_name in &reserved {
        if upper == *reserved_name || upper.starts_with(&format!("{}.", reserved_name)) {
            return format!("_{}", name);
        }
    }

    name.to_string()
}

/// Truncate path component to fit within byte limit
///
/// Cuts at a character boundary with no ellipsis, then drops whatever trailing whitespace
/// or dots the cut exposed (upstream re-runs removeInvalidWhitespace after truncating).
///
/// # Reference: `FileManager/FileUtility.cs` TruncateFilename() (bytes on non-Windows)
pub fn truncate_component(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }

    let mut index = max_bytes;
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }

    text[..index]
        .trim_end_matches(|c: char| c.is_whitespace() || c == '.')
        .to_string()
}

/// Room left in a file name for the " (n)" a collision appends, so that a book's first
/// 99 duplicates keep its whole name. A later suffix still fits: [`avoid_collision`]
/// shortens the stem for it, as upstream's GetValidFilename does.
///
/// # Reference: `LibationFileManager/Templates/Templates.cs` GetFilename()
/// ("reduce allowable filename length by 5 chars, allowing for up to 99 duplicates")
const COLLISION_SUFFIX_RESERVE: usize = 5;

/// The highest " (n)" [`avoid_collision`] tries.
const MAX_COLLISION_COUNTER: u32 = 9999;

/// Cap a sanitised component at `max_bytes`, falling back to `fallback` when nothing is
/// left: a name of only dots and spaces trims to nothing once truncated, and an empty
/// component would silently drop its folder from a `PathBuf` (or leave `//` in a path).
fn fit_component(sanitized: &str, max_bytes: usize, fallback: &str) -> String {
    let fitted = truncate_component(sanitized, max_bytes);
    if fitted.is_empty() {
        fallback.to_string()
    } else {
        fitted
    }
}

/// "m4b" / ".m4b" → ".m4b"; blank → "".
///
/// # Reference: `FileManager/FileUtility.cs` GetStandardizedExtension()
fn standardized_extension(extension: &str) -> String {
    let trimmed = extension.trim().trim_matches('.');
    if trimmed.is_empty() {
        String::new()
    } else {
        format!(".{}", trimmed)
    }
}

/// Sanitise a rendered relative path (`/`-separated) into its components: every folder
/// sanitised and capped at [`MAX_COMPONENT_LENGTH`] bytes, then the file name with the
/// extension. The extension is never sanitised, and the stem is capped so that stem,
/// extension and a collision suffix fit in one component.
///
/// # Reference: `LibationFileManager/Templates/Templates.cs` GetFilename() and
/// `FileManager/FileUtility.cs` GetValidFilename() (a7e9479e: the extension is left
/// out of sanitising)
fn sanitize_relative_path(rendered: &str, extension: &str) -> Vec<String> {
    let parts: Vec<&str> = rendered.split('/').collect();
    let (file_part, dir_parts) = parts.split_last().expect("split yields at least one part");
    sanitize_components(dir_parts, file_part, extension)
}

/// A relative path (`/`-joined) from folder names and a file name that are each *one*
/// component, whatever they contain: a `/` in a title is sanitised, never a separator.
/// Same sanitising and length caps as a rendered naming template (every folder capped at
/// [`MAX_COMPONENT_LENGTH`] bytes, the file name's stem leaving room for the extension
/// and a collision suffix).
pub fn sanitize_relative_components(folders: &[&str], file_name: &str, extension: &str) -> String {
    sanitize_components(folders, file_name, extension).join("/")
}

fn sanitize_components(dir_parts: &[&str], file_part: &str, extension: &str) -> Vec<String> {
    let ext = standardized_extension(extension);

    let mut components: Vec<String> = dir_parts
        .iter()
        .map(|part| fit_component(&sanitize_path_component(part), MAX_COMPONENT_LENGTH, "folder"))
        .collect();

    // A rendered name that already ends in the extension isn't given it twice.
    let stem = if !ext.is_empty()
        && file_part.len() >= ext.len()
        && file_part.is_char_boundary(file_part.len() - ext.len())
        && file_part[file_part.len() - ext.len()..].eq_ignore_ascii_case(&ext)
    {
        &file_part[..file_part.len() - ext.len()]
    } else {
        file_part
    };

    let max_stem = MAX_COMPONENT_LENGTH
        .saturating_sub(ext.len())
        .saturating_sub(COLLISION_SUFFIX_RESERVE);
    let stem = fit_component(&sanitize_filename(stem), max_stem, "file");
    components.push(format!("{}{}", stem, ext));

    components
}

/// The file name for collision `counter`: `stem (n).ext`, the stem shortened so the whole
/// name stays within [`MAX_COMPONENT_LENGTH`] bytes.
///
/// # Reference: `FileManager/FileUtility.cs` GetValidFilename() (the stem is truncated
/// by the increment's length)
fn collision_name(stem: &str, extension: &str, counter: u32) -> String {
    let suffix = format!(" ({counter})");
    let ext = if extension.is_empty() { String::new() } else { format!(".{extension}") };
    let max_stem = MAX_COMPONENT_LENGTH.saturating_sub(suffix.len() + ext.len());
    format!("{}{suffix}{ext}", fit_component(stem, max_stem, "file"))
}

/// Avoid filename collision by appending (1), (2), etc. Gives up after
/// [`MAX_COLLISION_COUNTER`] and returns that (existing) name.
///
/// # Reference: `FileManager/FileUtility.cs` GetValidFilename()
pub fn avoid_collision(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }

    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let extension = path.extension().and_then(|s| s.to_str()).unwrap_or("");

    let mut counter = 1;
    loop {
        let new_path = parent.join(collision_name(stem, extension, counter));
        if !new_path.exists() || counter >= MAX_COLLISION_COUNTER {
            return new_path;
        }
        counter += 1;
    }
}

/// Naming pattern for audiobook files
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamingPattern {
    /// Flat file: `{title}.m4b`
    /// Example: "All These Worlds.m4b"
    FlatFile,

    /// Author/Book folder: `{author}/{title}/{title}.m4b`
    /// Example: "Dennis E. Taylor/All These Worlds/All These Worlds.m4b"
    AuthorBookFolder,

    /// Author/Series+Book: `{author}/{series} {series_seq} - {title_no_series}/{series} {series_seq} - {title_no_series}.m4b`
    /// Example: "Dennis E. Taylor/Bobiverse 3 - All These Worlds/Bobiverse 3 - All These Worlds.m4b"
    /// Falls back to author/title/title if no series
    AuthorSeriesBook,
}

impl NamingPattern {
    pub fn to_template(&self) -> PathTemplate {
        match self {
            NamingPattern::FlatFile => PathTemplate::flat_file(),
            NamingPattern::AuthorBookFolder => PathTemplate::author_book_folder(),
            NamingPattern::AuthorSeriesBook => PathTemplate::author_series_book(),
        }
    }

    pub fn from_string(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "flat" | "flat_file" => Some(NamingPattern::FlatFile),
            "author_book" | "author_book_folder" => Some(NamingPattern::AuthorBookFolder),
            "author_series" | "author_series_book" => Some(NamingPattern::AuthorSeriesBook),
            _ => None,
        }
    }
}

/// Build file path using specified naming pattern
///
/// Returns the relative path (no base directory) ready to append to output directory.
/// Example: "Dennis E. Taylor/Bobiverse 3 - All These Worlds/Bobiverse 3 - All These Worlds.m4b"
pub fn build_file_path(
    metadata: &AudioMetadata,
    pattern: NamingPattern,
    extension: &str,
) -> Result<String> {
    let rendered = pattern.to_template().render(metadata)?;
    Ok(sanitize_relative_path(&rendered, extension).join("/"))
}

/// Get a safe, unique filename
///
/// # Reference: `FileManager/FileUtility.cs` GetValidFilename()
pub fn get_safe_filename(
    base_path: &Path,
    metadata: &AudioMetadata,
    template: &PathTemplate,
    extension: &str,
) -> Result<PathBuf> {
    let builder = PathBuilder::new(base_path.to_path_buf(), template.clone());
    let path = builder.build_path(metadata, extension)?;

    // Avoid collision
    Ok(avoid_collision(&path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::metadata::SeriesInfo;

    fn test_metadata() -> AudioMetadata {
        AudioMetadata {
            title: "Test Book".to_string(),
            authors: vec!["John Doe".to_string()],
            narrators: vec!["Jane Smith".to_string()],
            publisher: Some("Test Publisher".to_string()),
            publication_date: Some("2023".to_string()),
            language: Some("en".to_string()),
            series: Some(SeriesInfo {
                name: "Test Series".to_string(),
                position: Some("1".to_string()),
            }),
            description: None,
            genres: vec!["Fiction".to_string()],
            runtime_minutes: Some(600),
            asin: Some("B001TEST".to_string()),
            cover_art_url: None,
        }
    }

    #[test]
    fn test_render_simple_template() {
        let template = PathTemplate::new("{title} - {author}".to_string());
        let metadata = test_metadata();
        let result = template.render(&metadata).unwrap();
        assert_eq!(result, "Test Book - John Doe");
    }

    #[test]
    fn test_render_path_template() {
        let template = PathTemplate::new("{author}/{title}".to_string());
        let metadata = test_metadata();
        let result = template.render(&metadata).unwrap();
        assert_eq!(result, "John Doe/Test Book");
    }

    #[test]
    fn test_render_series_template() {
        let template = PathTemplate::new("{author}/{series} #{series_seq} - {title}".to_string());
        let metadata = test_metadata();
        let result = template.render(&metadata).unwrap();
        assert_eq!(result, "John Doe/Test Series #1 - Test Book");
    }

    #[test]
    fn test_sanitize_filename() {
        assert_eq!(sanitize_filename("test<>file"), "test＜＞file");
        assert_eq!(sanitize_filename("test:file"), "test_file");
        assert_eq!(sanitize_filename("test|file"), "test⏐file");
        assert_eq!(sanitize_filename("test?file"), "test？file");
        assert_eq!(sanitize_filename("test*file"), "test✱file");
        assert_eq!(sanitize_filename("test/file"), "test∕file");
    }

    #[test]
    fn test_sanitize_path_component() {
        // Path components should not contain slashes at all
        assert_eq!(sanitize_path_component("test/folder"), "testfolder");
        assert_eq!(sanitize_path_component("test:folder"), "test_folder");
    }

    #[test]
    fn test_truncate_component() {
        let long_text = "a".repeat(300);
        let truncated = truncate_component(&long_text, 255);
        assert!(truncated.as_bytes().len() <= 255);
    }

    #[test]
    fn test_trim_whitespace_and_dots() {
        assert_eq!(sanitize_filename("  test  "), "test");
        assert_eq!(sanitize_filename("test..."), "test");
        assert_eq!(sanitize_filename("  test...  "), "test");
        // Mixed trailing dots and spaces (upstream's `[\s\.]*`), leading dots kept.
        assert_eq!(sanitize_filename("Vol. 1. . "), "Vol. 1");
        assert_eq!(sanitize_path_component("Jr. . "), "Jr");
        assert_eq!(sanitize_filename(".hidden"), ".hidden");
    }

    fn metadata_with(title: &str, author: &str, series: Option<(&str, &str)>) -> AudioMetadata {
        AudioMetadata {
            title: title.to_string(),
            authors: vec![author.to_string()],
            series: series.map(|(name, position)| SeriesInfo {
                name: name.to_string(),
                position: Some(position.to_string()),
            }),
            ..test_metadata()
        }
    }

    #[test]
    fn test_quotes_become_typographic_quotes() {
        // ReplacementCharacters HiFi_NTFS: OpenQuote “, CloseQuote ”, OtherQuote ＂.
        assert_eq!(sanitize_filename("\"Hello\" World"), "\u{201C}Hello\u{201D} World");
        assert_eq!(sanitize_filename("The \"Best\" Book"), "The \u{201C}Best\u{201D} Book");
        assert_eq!(sanitize_filename("a\"b"), "a\u{FF02}b");
        assert_eq!(sanitize_filename("x \" y"), "x \u{FF02} y");
        // Non-ASCII neighbours: the quote's position is in characters, not bytes.
        assert_eq!(sanitize_filename("Ægir \"Öl\""), "Ægir \u{201C}Öl\u{201D}");
        assert_eq!(sanitize_path_component("\"Ö\""), "\u{201C}Ö\u{201D}");
    }

    #[test]
    fn test_backslash_is_removed_from_filenames() {
        // FilenameBackSlash("") in the NTFS defaults.
        assert_eq!(sanitize_filename("This\\That"), "ThisThat");
        assert_eq!(sanitize_path_component("This\\That"), "ThisThat");
    }

    #[test]
    fn test_control_characters_and_commas() {
        assert_eq!(sanitize_filename("a\0b\tc"), "a_b_c");
        // Commas are dropped (LibriSync's choice, kept so existing names don't change).
        assert_eq!(sanitize_filename("Hello, World"), "Hello World");
    }

    #[test]
    fn test_long_non_ascii_name_is_linear_and_correct() {
        let name = format!("{}\"", "é".repeat(20_000));
        let out = sanitize_filename(&name);
        assert!(out.ends_with('\u{201D}'));
        assert_eq!(out.chars().count(), 20_001);
    }

    #[test]
    fn test_slash_in_a_value_does_not_create_a_folder() {
        let metadata = metadata_with("Back in Black", "AC/DC", None);
        assert_eq!(
            build_file_path(&metadata, NamingPattern::AuthorBookFolder, "m4b").unwrap(),
            "AC\u{2215}DC/Back in Black/Back in Black.m4b"
        );
        let metadata = metadata_with("Either/Or", "Søren Kierkegaard", Some(("Works", "2")));
        assert_eq!(
            build_file_path(&metadata, NamingPattern::AuthorSeriesBook, "m4b").unwrap(),
            "Søren Kierkegaard/Works 2 - Either\u{2215}Or/Works 2 - Either\u{2215}Or.m4b"
        );
    }

    #[test]
    fn test_presets_are_unchanged_for_ordinary_metadata() {
        let metadata = metadata_with("All These Worlds", "Dennis E. Taylor", Some(("Bobiverse", "3")));
        assert_eq!(
            build_file_path(&metadata, NamingPattern::FlatFile, "m4b").unwrap(),
            "All These Worlds.m4b"
        );
        assert_eq!(
            build_file_path(&metadata, NamingPattern::AuthorBookFolder, "m4b").unwrap(),
            "Dennis E. Taylor/All These Worlds/All These Worlds.m4b"
        );
        assert_eq!(
            build_file_path(&metadata, NamingPattern::AuthorSeriesBook, ".m4b").unwrap(),
            "Dennis E. Taylor/Bobiverse 3 - All These Worlds/Bobiverse 3 - All These Worlds.m4b"
        );
        let metadata = metadata_with("Dune: Messiah?", "Frank Herbert", None);
        assert_eq!(
            build_file_path(&metadata, NamingPattern::AuthorBookFolder, "m4b").unwrap(),
            "Frank Herbert/Dune_ Messiah\u{FF1F}/Dune_ Messiah\u{FF1F}.m4b"
        );
    }

    #[test]
    fn test_a_value_that_looks_like_a_tag_is_not_substituted() {
        let metadata = metadata_with("{author}", "Someone", None);
        assert_eq!(
            build_file_path(&metadata, NamingPattern::FlatFile, "m4b").unwrap(),
            "{author}.m4b"
        );
    }

    #[test]
    fn test_extension_is_added_once_and_never_sanitised() {
        // A title that merely ends in the letters still gets the extension.
        let metadata = metadata_with("Learning m4b", "A", None);
        assert_eq!(
            build_file_path(&metadata, NamingPattern::FlatFile, "m4b").unwrap(),
            "Learning m4b.m4b"
        );
        // One that ends in the extension itself isn't given it twice.
        let metadata = metadata_with("Notes.M4B", "A", None);
        assert_eq!(
            build_file_path(&metadata, NamingPattern::FlatFile, "m4b").unwrap(),
            "Notes.m4b"
        );
        // No extension asked for → none added.
        let metadata = metadata_with("Plain", "A", None);
        assert_eq!(build_file_path(&metadata, NamingPattern::FlatFile, "").unwrap(), "Plain");
    }

    #[test]
    fn test_long_names_are_truncated_per_component() {
        let title = "a".repeat(300);
        let metadata = metadata_with(&title, &"b".repeat(300), None);
        let path = build_file_path(&metadata, NamingPattern::AuthorBookFolder, "m4b").unwrap();
        let parts: Vec<&str> = path.split('/').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].len(), MAX_COMPONENT_LENGTH);
        assert_eq!(parts[1].len(), MAX_COMPONENT_LENGTH);
        // Stem + ".m4b" + room for " (n)".
        assert_eq!(parts[2].len(), MAX_COMPONENT_LENGTH - COLLISION_SUFFIX_RESERVE);
        assert!(parts[2].ends_with(".m4b"));
    }

    /// The naming change, pinned case by case: what the old code produced for each input
    /// (in the comment) and what it produces now. Books downloaded before the change keep
    /// their old names on disk; these are the inputs where a re-download names differently.
    #[test]
    fn test_file_names_that_changed_from_the_old_naming() {
        let flat = |title: &str| build_file_path(&metadata_with(title, "A", None), NamingPattern::FlatFile, "m4b").unwrap();
        let by_author = |author: &str| {
            build_file_path(&metadata_with("T", author, None), NamingPattern::AuthorBookFolder, "m4b").unwrap()
        };

        // `/` in a value: was "AC/DC/Back in Black/Back in Black.m4b" (an extra folder).
        let metadata = metadata_with("Back in Black", "AC/DC", None);
        assert_eq!(
            build_file_path(&metadata, NamingPattern::AuthorBookFolder, "m4b").unwrap(),
            "AC\u{2215}DC/Back in Black/Back in Black.m4b"
        );
        // was "Either/Or.m4b" (a folder "Either" holding "Or.m4b").
        assert_eq!(flat("Either/Or"), "Either\u{2215}Or.m4b");

        // `\` in a file name: was "This_That.m4b". In a folder it was, and is, dropped.
        assert_eq!(flat("This\\That"), "ThisThat.m4b");
        assert_eq!(by_author("This\\That"), "ThisThat/T/T.m4b");

        // Over 255 bytes: was untruncated (304 bytes, ENAMETOOLONG on write).
        let long = flat(&"a".repeat(300));
        assert_eq!(long, format!("{}.m4b", "a".repeat(MAX_COMPONENT_LENGTH - COLLISION_SUFFIX_RESERVE - 4)));
        assert_eq!(long.len(), 250);

        // Trailing dots and spaces: was "Vol. 1. .m4b" and folder "Jr. ".
        assert_eq!(flat("Vol. 1. . "), "Vol. 1.m4b");
        assert_eq!(by_author("Jr. . "), "Jr/T/T.m4b");

        // A title ending in the extension: "Notes.M4B" was "Notes.M4B.m4b"; "Notes.m4b"
        // was, and is, "Notes.m4b". A title merely ending in the letters ("Learning m4b")
        // got no extension at all; now it gets one.
        assert_eq!(flat("Notes.M4B"), "Notes.m4b");
        assert_eq!(flat("Notes.m4b"), "Notes.m4b");
        assert_eq!(flat("Learning m4b"), "Learning m4b.m4b");
    }

    #[test]
    fn test_a_component_that_truncates_to_nothing_gets_a_placeholder() {
        // 300 leading dots: kept by sanitising (leading dots are allowed), truncated to
        // 255 dots, which the trailing-dot rule then removes entirely. Without a
        // placeholder the folder vanished ("A//file.m4b").
        let dots = format!("{}x", ".".repeat(300));
        let metadata = metadata_with(&dots, "A", None);
        assert_eq!(
            build_file_path(&metadata, NamingPattern::AuthorBookFolder, "m4b").unwrap(),
            "A/folder/file.m4b"
        );
        let builder = PathBuilder::new(PathBuf::from("/base"), PathTemplate::author_book_folder());
        assert_eq!(builder.build_path(&metadata, "m4b").unwrap(), PathBuf::from("/base/A/folder/file.m4b"));
        // Only dots and spaces: nothing survives sanitising either.
        assert_eq!(sanitize_path_component(". . ."), "folder");
        assert_eq!(sanitize_filename(" .. "), "file");
    }

    #[test]
    fn test_collision_names_never_exceed_the_component_limit() {
        let stem = "a".repeat(MAX_COMPONENT_LENGTH - COLLISION_SUFFIX_RESERVE - 4);
        // Up to (99) the reserve is enough and the stem is untouched.
        assert_eq!(collision_name(&stem, "m4b", 99), format!("{stem} (99).m4b"));
        assert_eq!(collision_name(&stem, "m4b", 99).len(), MAX_COMPONENT_LENGTH);
        // Beyond it the stem gives way, as upstream's GetValidFilename does.
        for counter in [100, MAX_COLLISION_COUNTER] {
            let name = collision_name(&stem, "m4b", counter);
            assert_eq!(name.len(), MAX_COMPONENT_LENGTH, "{counter}");
            assert!(name.ends_with(&format!(" ({counter}).m4b")));
        }
        // Multi-byte stems are cut at a character boundary.
        let name = collision_name(&"é".repeat(200), "", 1000);
        assert!(name.len() <= MAX_COMPONENT_LENGTH && name.ends_with(" (1000)"));

        // And on disk: a full-length name with (1)..(99) taken gets (100) within the limit.
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join(format!("{stem}.m4b"));
        std::fs::write(&first, b"").unwrap();
        for counter in 1..=99 {
            std::fs::write(dir.path().join(collision_name(&stem, "m4b", counter)), b"").unwrap();
        }
        let next = avoid_collision(&first);
        let name = next.file_name().unwrap().to_str().unwrap();
        assert!(name.ends_with(" (100).m4b") && name.len() <= MAX_COMPONENT_LENGTH, "{name}");
    }

    #[test]
    fn test_truncation_respects_char_boundaries_and_trailing_rules() {
        // "é" is two bytes: cutting at an odd byte count backs off a whole character.
        let out = truncate_component(&"é".repeat(10), 5);
        assert_eq!(out, "éé");
        // A cut that ends on a space or dot doesn't leave it trailing.
        assert_eq!(truncate_component("abc. def", 5), "abc");
        assert_eq!(truncate_component("short", 10), "short");
    }

    #[test]
    fn test_title_no_series_does_not_split_a_character() {
        // 'ẞ' (3 bytes) lowercases to 'ß' (2 bytes): the old byte offset split it and panicked.
        let template = PathTemplate::new("{title_no_series}".to_string());
        let metadata = metadata_with("ẞig Tale", "A", Some(("ß", "1")));
        assert_eq!(template.render(&metadata).unwrap(), "ẞig Tale");

        let metadata = metadata_with("Cradle: Unsouled", "A", Some(("cradle", "1")));
        assert_eq!(template.render(&metadata).unwrap(), "Unsouled");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn test_windows_reserved_names() {
        assert_eq!(sanitize_filename("CON"), "_CON");
        assert_eq!(sanitize_filename("PRN"), "_PRN");
        assert_eq!(sanitize_filename("AUX"), "_AUX");
        assert_eq!(sanitize_filename("NUL"), "_NUL");
        assert_eq!(sanitize_filename("COM1"), "_COM1");
        assert_eq!(sanitize_filename("CON.txt"), "_CON.txt");
    }
}
