//! Shared plumbing for the `ohos-media` kit wrappers.
//!
//! - [`Error`] / [`Result`]: the common error type, since both the Media Kit
//!   and the AVCodec Kit report failures as `OH_AVErrCode`.
//! - [`dynamic`]: helpers for resolving optional native symbols at runtime,
//!   so one binary runs on devices older than the API level a symbol was
//!   introduced in.

pub mod dynamic;
mod error;

pub use error::{Error, Result};
