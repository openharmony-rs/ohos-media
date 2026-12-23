//! Safe abstractions for media on OpenHarmony/HarmonyOS.
//!
//! This crate is the umbrella of the `ohos-media` workspace, which wraps
//! `ohos-media-sys` (the OpenHarmony Media Kit + AVCodec Kit C-APIs) in safe
//! Rust, one crate per kit:
//!
//! - [`mediakit`] (`ohos-mediakit`): Media Kit — [`AvPlayer`] playback,
//!   [`Source`] inputs (`Url`/`Fd`/`Custom`), [`DataSource`], [`Frame`].
//! - [`avcodeckit`] (`ohos-avcodeckit`): AVCodec Kit — the [`codecs`] support
//!   registry (raw codec APIs will follow).
//! - `ohos-media-common`: shared error types and runtime symbol loading.
//!
//! Kit items are also re-exported at the crate root, so `ohos_media::AvPlayer`
//! and `ohos_media::mediakit::AvPlayer` name the same type. Each kit can be
//! disabled via its cargo feature (`mediakit`, `avcodeckit`).
//!
//! The Media Kit wrapper follows Android's media framework encapsulation:
//! [`AvPlayer`] corresponds to `MediaPlayer` (it owns the native state
//! machine — surface attachment and `prepare` happen automatically),
//! [`DataSource`] to `MediaDataSource` (the embedder's byte supply for a custom
//! source), and [`Frame`] to a `MediaCodec` output buffer / `Image` (RAII access
//! to decoded frames).
//!
//! All OpenHarmony-specific details — native handle lifetimes, `OH_AVFormat`
//! parsing, decoder buffer layout quirks, and runtime detection of APIs that
//! only exist on newer OS versions — are encapsulated inside the workspace.
//! The public API exposes only plain Rust types.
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
//! use ohos_media::{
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
//! The workspace links only against symbols available since API 12/13/20.
//! Newer optional APIs (`OH_AVPlayer_SetDataSource`, API 21; the playback
//! strategy group, API 23) are resolved at runtime via `dlopen`/`dlsym`, so
//! one binary runs on older devices too — OHOS musl binds eagerly, and a
//! hard reference to a missing symbol would prevent the whole library from
//! loading.

#[cfg(feature = "avcodeckit")]
pub use ohos_avcodeckit as avcodeckit;
#[cfg(feature = "avcodeckit")]
pub use ohos_avcodeckit::codecs;
#[cfg(feature = "mediakit")]
pub use ohos_mediakit as mediakit;
#[cfg(feature = "mediakit")]
pub use ohos_mediakit::*;
