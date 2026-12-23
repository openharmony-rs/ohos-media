//! Container/codec support registry for the AVPlayer.
//!
//! Sources:
//! - <https://developer.huawei.com/consumer/en/doc/harmonyos-guides/obtain-supported-codecs>
//! - <https://developer.huawei.com/consumer/en/doc/harmonyos-guides/media-kit-intro-V5#supported-formats-and-protocols>

use std::collections::HashMap;
use std::sync::LazyLock;

static REGISTRY: LazyLock<HashMap<&'static str, &'static [&'static str]>> = LazyLock::new(|| {
    let mut registry: HashMap<&'static str, &'static [&'static str]> = HashMap::new();
    // Video containers
    registry.insert("video/mp4", &["hev1*", "hvc1*", "aac", "mp3", "avc*"]);
    registry.insert("video/mkv", &["hev1*", "hvc1*", "aac", "mp3", "avc*"]);
    registry.insert("video/ts", &["hev1*", "hvc1*", "aac", "mp3", "avc*"]);
    // Audio containers
    registry.insert("audio/m4a", &["aac"]);
    registry.insert("audio/aac", &["aac"]);
    registry.insert("audio/mp3", &["mp3"]);
    registry.insert("audio/ogg", &["vorbis"]);
    registry.insert("audio/wav", &["1", "audio/pcm"]);
    registry.insert("audio/flac", &["flac"]);
    registry.insert("audio/amr", &["amr"]);
    registry.insert("audio/ape", &["ape"]);
    registry
});

/// Checks whether the AVPlayer supports the given container MIME type
/// (e.g. `"video/mp4"`) together with all of the given codec strings
/// (e.g. `["avc1.42E01E", "mp4a.40.2"]`).
///
/// An empty codec list only checks container support. Registered codecs may
/// end in `*` to match any codec with that prefix (e.g. `avc*`).
pub fn supports_mime_and_codecs(container_type: &str, codecs: &[&str]) -> bool {
    let Some(supported_codecs) = REGISTRY.get(container_type) else {
        return false;
    };
    codecs.iter().all(|codec| {
        supported_codecs.contains(codec) || {
            supported_codecs.iter().any(|supported_codec| {
                if let Some(stripped) = supported_codec.strip_suffix('*')
                    && codec.starts_with(stripped)
                {
                    return true;
                }
                false
            })
        }
    })
}
