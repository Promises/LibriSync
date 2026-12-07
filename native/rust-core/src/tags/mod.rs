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

pub use read::{read_identity, FileIdentity};
