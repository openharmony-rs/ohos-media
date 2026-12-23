//! Error types for the media API.

use std::fmt;

#[cfg(target_env = "ohos")]
use ohos_media_sys::averrors::OH_AVErrCode;

/// An error reported by a native media operation (Media Kit or AVCodec Kit).
///
/// `code` is the raw `OH_AVErrCode` value (see the OpenHarmony
/// `native_media_averrors.h` documentation); `operation` names the crate
/// method that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error {
    pub code: i32,
    pub operation: &'static str,
}

impl Error {
    /// Maps a native return code to an error: `None` on `AV_ERR_OK`,
    /// `Some(Error)` naming the failed `operation` otherwise.
    ///
    /// Only available on OpenHarmony targets (the sys error enum is a
    /// native-only dependency).
    #[cfg(target_env = "ohos")]
    pub fn from_code(code: OH_AVErrCode, operation: &'static str) -> Option<Self> {
        if code == OH_AVErrCode::AV_ERR_OK {
            None
        } else {
            Some(Self {
                code: code.0 as i32,
                operation,
            })
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} failed with OH_AVErrCode({})",
            self.operation, self.code
        )
    }
}

impl std::error::Error for Error {}

/// Result alias used throughout the kit wrappers.
pub type Result<T> = std::result::Result<T, Error>;
