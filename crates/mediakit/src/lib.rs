//! Safe abstractions for the OpenHarmony Media Kit (AVPlayer playback).
//!
//! This crate wraps the OpenHarmony [AVPlayer C-API] in the spirit of
//! Android's media framework: [`AvPlayer`] corresponds to `MediaPlayer`
//! (it owns the native state machine — surface attachment and `prepare`
//! happen automatically), [`DataSource`] to `MediaDataSource` (the embedder's
//! byte supply for a custom [`Source`], alongside the platform-driven
//! `Url`/`Fd`), and [`Frame`] to a `MediaCodec` output buffer /
//! `Image` (RAII access to decoded frames).
//!
//! All OpenHarmony-specific details — native handle lifetimes, `OH_AVFormat`
//! parsing, decoder buffer layout quirks, and runtime detection of APIs that
//! only exist on newer OS versions — are encapsulated inside the crate. The
//! public API exposes only plain Rust types.
//!
//! [AVPlayer C-API]: https://docs.openharmony.cn/pages/v5.0/zh-cn/application-dev/reference/apis-media-kit/_a_v_player.md
//!
//! # Usage
//!
//! ```no_run
//! # #[cfg(not(target_env = "ohos"))]
//! # fn main() {}
//! # #[cfg(target_env = "ohos")]
//! # fn main() {
//! use std::sync::Arc;
//! use ohos_mediakit::{
//!     AvPlayer, DataSource, InfoEvent, PixelFormat, PlayerState, Read, Source,
//! };
//!
//! // Video output is a construction-time choice: `video_cpu` locks the
//! // player into CPU-readback mode (the builder's type state makes a
//! // second or conflicting registration a compile error). The crate
//! // converts each decoded NV12/NV21 frame to the requested RGB format on
//! // its internal worker thread — colorimetry comes from the buffer's
//! // metadata, with a height-based fallback when untagged — and delivers
//! // owned memory; the native buffer is already released.
//! let player = AvPlayer::builder()
//!     .on_info(|event| match event {
//!         InfoEvent::StateChanged { state: PlayerState::Prepared, .. } => {
//!             // Ready to play.
//!         },
//!         _ => {},
//!     })
//!     .on_error(|err| eprintln!("playback failed: {err}"))
//!     .video_cpu(PixelFormat::Bgra, |frame| {
//!         // Upload frame.data (packed BGRA, row stride frame.stride).
//!     })
//!     .build()
//!     .unwrap();
//!
//! // A custom source is any byte supply implementing `DataSource`. This one
//! // serves an in-memory blob; a network embedder would stage downloaded
//! // bytes and return `Read::NeedData` to ask for more (the crate relays it
//! // through the `on_need_data` callback). The buffering strategy is the
//! // embedder's, not the crate's.
//! struct BytesSource(Arc<Vec<u8>>);
//! impl DataSource for BytesSource {
//!     fn read_at(&self, pos: u64, buf: &mut [u8]) -> Read {
//!         let data = &self.0;
//!         let start = (pos as usize).min(data.len());
//!         let n = (data.len() - start).min(buf.len());
//!         buf[..n].copy_from_slice(&data[start..start + n]);
//!         if n == 0 { Read::Eof } else { Read::Filled(n) }
//!     }
//! }
//! let data = Arc::new(vec![0u8; 1024 * 1024]);
//! player
//!     .set_source(Source::Custom {
//!         src: Arc::new(BytesSource(data.clone())),
//!         size: data.len() as u64,
//!         on_need_data: None,
//!     })
//!     .unwrap();
//! // ... play() once Prepared.
//! # }
//! ```
//!
//! # API-level compatibility
//!
//! The crate links only against symbols available since API 12/13/20.
//! Newer optional APIs (`OH_AVPlayer_SetDataSource`, API 21; the playback
//! strategy group, API 23) are resolved at runtime via `dlopen`/`dlsym`, so
//! one binary runs on older devices too — OHOS musl binds eagerly, and a
//! hard reference to a missing symbol would prevent the whole library from
//! loading.

// The native player machinery only exists on OpenHarmony targets; the sys
// dependencies are target-gated in Cargo.toml accordingly. On other hosts
// the crate still compiles: the plain error/event types and the pure
// conversion math (`convert`, unit-tested on the host) remain available.
#[cfg(target_env = "ohos")]
mod builder;
#[cfg(target_env = "ohos")]
mod dynapi;
mod error;
mod event;
#[cfg(target_env = "ohos")]
mod frame;
#[cfg(target_env = "ohos")]
mod frame_callback;
#[cfg(target_env = "ohos")]
mod player;
#[cfg(target_env = "ohos")]
mod source;

// Pure conversion math: no native deps, host-testable. Used only by the
// OHOS-gated modules, hence dead_code is allowed on other hosts.
#[cfg_attr(not(target_env = "ohos"), allow(dead_code))]
mod convert;

#[cfg(target_env = "ohos")]
pub use builder::{AvPlayerBuilder, NoVideo, VideoSet};
pub use error::{Error, PlaybackError, Result};
pub use event::{BufferingType, InfoEvent, PlayerState, StateChangeReason};
#[cfg(target_env = "ohos")]
pub use frame::Frame;
#[cfg(target_env = "ohos")]
pub use frame_callback::{FrameData, PixelFormat};
#[cfg(target_env = "ohos")]
pub use player::AvPlayer;
#[cfg(target_env = "ohos")]
pub use source::{DataSource, Read, Source};
