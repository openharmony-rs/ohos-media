//! Error types for AVPlayer playback.

use std::fmt;

pub use ohos_media_common::{Error, Result};

/// A terminal playback error reported asynchronously by the AVPlayer
/// (e.g. unsupported decoder, demux failure).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaybackError {
    pub code: i32,
    pub message: String,
}

impl fmt::Display for PlaybackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "AVPlayer error {}: {}", self.code, self.message)
    }
}

impl std::error::Error for PlaybackError {}
