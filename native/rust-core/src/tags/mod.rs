//! Identity tags in audiobook files: which store a file came from and which book it is.
//!
//! LibriSync marks the files it writes so that the folder scan, players and Audiobookshelf
//! can tell a book from its file rather than from its name:
//!
//! | Key                | Value                                             |
//! |--------------------|---------------------------------------------------|
//! | `LIBRISYNC_SOURCE` | provider id, as in `Books.source` (`audible`, …)  |
//! | `LIBRISYNC_ID`     | product id as stored (`audiobooksdotcom_207032`)  |
//! | `ASIN` / `ISBN`    | the store's real identifiers, when it has them    |
//! | `LIBRISYNC_TAGS`   | the tag format version                            |
//!
//! M4B files carry them as iTunes freeform atoms (`----:com.apple.iTunes:<KEY>`), MP3
//! files as ID3 `TXXX` frames. Files the Android app wrote before these keys existed
//! carry the product id in `grouping`, which is read too.

pub mod read;
pub mod write;

pub use read::{read_identity, FileIdentity};
pub use write::{write_m4b, IdentityTags, Placement, Written, TAG_FORMAT_VERSION};

/// `value` as a bare ISBN-13 if it is one (hyphens and spaces allowed, checksum valid).
/// Stores label fields loosely; only a real ISBN goes into a file or the database.
pub fn isbn13(value: &str) -> Option<String> {
    let digits: String = value.chars().filter(|c| !matches!(c, '-' | ' ')).collect();
    if digits.len() != 13 || !digits.bytes().all(|b| b.is_ascii_digit()) || !(digits.starts_with("978") || digits.starts_with("979")) {
        return None;
    }
    let sum: u32 = digits.bytes().take(12).enumerate().map(|(i, b)| (b - b'0') as u32 * if i % 2 == 0 { 1 } else { 3 }).sum();
    ((10 - sum % 10) % 10 == (digits.as_bytes()[12] - b'0') as u32).then_some(digits)
}

#[cfg(test)]
mod tests {
    #[test]
    fn isbn13_accepts_only_real_isbns() {
        assert_eq!(super::isbn13("9781470380281").as_deref(), Some("9781470380281"));
        assert_eq!(super::isbn13("978-1-4703-8028-1").as_deref(), Some("9781470380281"));
        assert_eq!(super::isbn13("9781470380282"), None, "bad checksum");
        assert_eq!(super::isbn13("1234567890123"), None, "not a book prefix");
        assert_eq!(super::isbn13("B00I2VWW5U"), None);
    }
}
