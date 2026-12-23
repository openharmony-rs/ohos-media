//! Type-state builder for [`AvPlayer`].
//!
//! Video output is a construction-time choice, not a settable property: the
//! decoder's buffer layout (CPU-readable vs GPU-resident) is fixed when the
//! consumer surface is created, before `prepare`, so the output mode cannot
//! change over a player's lifetime. The builder encodes this in the type
//! system — [`AvPlayerBuilder<NoVideo>`] offers the `video_*` methods,
//! [`AvPlayerBuilder<VideoSet>`] does not — making a second (possibly
//! conflicting) registration a compile error instead of a runtime check.
//!
//! ```no_run
//! use ohos_mediakit::{AvPlayer, PixelFormat};
//!
//! // Video player: the mode is locked in by `video_cpu`.
//! let player = AvPlayer::builder()
//!     .video_cpu(PixelFormat::Bgra, |frame| { /* upload frame.data */ })
//!     .build()
//!     .unwrap();
//!
//! // Audio-only player: just skip the video step.
//! let audio = AvPlayer::builder().build().unwrap();
//! ```

use std::marker::PhantomData;

use crate::error::{PlaybackError, Result};
use crate::event::InfoEvent;
use crate::frame_callback::{FrameData, PixelFormat};
use crate::player::AvPlayer;

/// Type-state marker: no video output configured yet.
pub struct NoVideo;

/// Type-state marker: video output configured; the mode is locked in.
pub struct VideoSet;

/// Builder for [`AvPlayer`]. See the [module docs](self) for the type-state
/// contract. Not cloneable: the video-output choice is linear.
#[must_use = "a builder does nothing unless you call `build`"]
pub struct AvPlayerBuilder<Video = NoVideo> {
    info_cb: Option<Box<dyn Fn(InfoEvent) + Send + Sync>>,
    error_cb: Option<Box<dyn Fn(PlaybackError) + Send + Sync>>,
    video: Option<VideoConfig>,
    _state: PhantomData<Video>,
}

enum VideoConfig {
    Cpu {
        format: PixelFormat,
        cb: Box<dyn FnMut(FrameData) + Send + Sync>,
    },
    // The GL texture mode (`video_gl`) will add a variant here; it takes a
    // GlContextDesc and returns Result, handing the builder back on failure
    // so the caller can fall back to `video_cpu`.
}

impl AvPlayerBuilder<NoVideo> {
    pub(crate) fn new() -> Self {
        AvPlayerBuilder {
            info_cb: None,
            error_cb: None,
            video: None,
            _state: PhantomData,
        }
    }

    /// Configures CPU-readback video output: the crate converts each decoded
    /// NV12/NV21 frame to `format` on an internal worker thread — colorimetry
    /// comes from the buffer's color-space tag, falling back to limited-range
    /// BT.709 (height ≥ 720) or BT.601 (smaller) when untagged — and delivers
    /// plain owned memory ([`FrameData`]) to `f`, with the native buffer
    /// already released. Other native formats are dropped with a warning.
    ///
    /// Consumes the `NoVideo` state: the returned builder has no `video_*`
    /// methods, so the mode can be neither changed nor registered twice.
    ///
    /// ```compile_fail
    /// use ohos_mediakit::{AvPlayer, PixelFormat};
    /// // ERROR: `AvPlayerBuilder<VideoSet>` has no `video_cpu` method.
    /// let _ = AvPlayer::builder()
    ///     .video_cpu(PixelFormat::Bgra, |_| {})
    ///     .video_cpu(PixelFormat::Rgba, |_| {});
    /// ```
    pub fn video_cpu<F: FnMut(FrameData) + Send + Sync + 'static>(
        self,
        format: PixelFormat,
        f: F,
    ) -> AvPlayerBuilder<VideoSet> {
        AvPlayerBuilder {
            info_cb: self.info_cb,
            error_cb: self.error_cb,
            video: Some(VideoConfig::Cpu {
                format,
                cb: Box::new(f),
            }),
            _state: PhantomData,
        }
    }
}

impl<Video> AvPlayerBuilder<Video> {
    /// Registers the informational-event observer, delivered before the
    /// source is attached so no early state changes are missed.
    ///
    /// Optional: the player's internal state machine (surface attach +
    /// prepare on `Initialized`) is installed at creation and runs whether
    /// or not an observer is attached — a player built without `on_info`
    /// still plays.
    pub fn on_info<F: Fn(InfoEvent) + Send + Sync + 'static>(mut self, f: F) -> Self {
        self.info_cb = Some(Box::new(f));
        self
    }

    /// Registers the terminal-error callback. Without it, playback failure
    /// is silent (the player just never starts).
    pub fn on_error<F: Fn(PlaybackError) + Send + Sync + 'static>(mut self, f: F) -> Self {
        self.error_cb = Some(Box::new(f));
        self
    }

    /// Creates the player. With video configured, the consumer surface and
    /// frame worker are set up here, before any source can be attached.
    pub fn build(self) -> Result<AvPlayer> {
        let player = AvPlayer::new()?;
        if let Some(cb) = self.info_cb {
            player.set_info_callback(cb);
        }
        if let Some(cb) = self.error_cb {
            player.set_error_callback(cb);
        }
        if let Some(VideoConfig::Cpu { format, cb }) = self.video {
            player.install_cpu_video(format, cb);
        }
        Ok(player)
    }
}
