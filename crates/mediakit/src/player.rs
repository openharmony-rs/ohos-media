//! Safe wrapper around the OpenHarmony AVPlayer.
//!
//! Like Android's `MediaPlayer`, the player owns its internal state machine:
//! once a [`Source`] has been attached via [`AvPlayer::set_source`]
//! the native player reaches `Initialized`, and the crate automatically
//! attaches the video surface (if any) and calls `Prepare`. Consumers only
//! drive playback (`play`/`pause`/`seek`/...) and react to [`InfoEvent`]s.

use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use libc::pollfd;
use log::{debug, warn};
use ohos_media_sys::avformat::{
    OH_AVFormat, OH_AVFormat_GetFloatValue, OH_AVFormat_GetIntValue, OH_AVFormat_GetLongValue,
};
use ohos_media_sys::avplayer::{
    OH_AVPlayer_Create, OH_AVPlayer_Pause, OH_AVPlayer_Play, OH_AVPlayer_Prepare,
    OH_AVPlayer_Release, OH_AVPlayer_Seek, OH_AVPlayer_SetFDSource, OH_AVPlayer_SetOnErrorCallback,
    OH_AVPlayer_SetOnInfoCallback, OH_AVPlayer_SetPlaybackSpeed, OH_AVPlayer_SetURLSource,
    OH_AVPlayer_SetVideoSurface, OH_AVPlayer_SetVolume, OH_AVPlayer_Stop,
};
use ohos_media_sys::avplayer_base::{
    AVPlaybackSpeed, AVPlayerOnInfoType, AVPlayerSeekMode, OH_AVPlayer, OH_PLAYER_BUFFERING_TYPE,
    OH_PLAYER_BUFFERING_VALUE, OH_PLAYER_CURRENT_POSITION, OH_PLAYER_DURATION,
    OH_PLAYER_IS_LIVE_STREAM, OH_PLAYER_SEEK_POSITION, OH_PLAYER_STATE,
    OH_PLAYER_STATE_CHANGE_REASON, OH_PLAYER_VIDEO_HEIGHT, OH_PLAYER_VIDEO_WIDTH, OH_PLAYER_VOLUME,
};
use ohos_sys_opaque_types::{OH_NativeImage, OHNativeWindow};
use ohos_window_sys::native_buffer::native_buffer::OH_NativeBuffer_Usage;
use ohos_window_sys::native_image::{
    OH_ConsumerSurface_Create, OH_ConsumerSurface_SetDefaultUsage,
    OH_NativeImage_AcquireNativeWindow, OH_NativeImage_AcquireNativeWindowBuffer,
    OH_NativeImage_Destroy, OH_NativeImage_ReleaseNativeWindowBuffer,
    OH_NativeImage_SetOnFrameAvailableListener, OH_OnFrameAvailableListener,
};
use ohos_window_sys::native_window::{
    OH_NativeWindow_DestroyNativeWindow, OH_NativeWindow_GetBufferHandleFromNative,
    OH_NativeWindow_NativeObjectReference, OH_NativeWindow_NativeObjectUnreference,
};

use crate::builder::{AvPlayerBuilder, NoVideo};
use crate::dynapi::{OH_AVPlaybackStrategy, playback_strategy_api};
use crate::error::{Error, PlaybackError, Result};
use crate::event::{BufferingType, InfoEvent, PlayerState, StateChangeReason};
use crate::frame::Frame;
use crate::frame_callback::{FrameData, FrameWorker, PixelFormat, WorkerMsg};
use crate::source::{MediaSource, Source};

/// A safe, thread-safe handle to an OpenHarmony AVPlayer instance.
///
/// Cloning the handle shares the same underlying player. All methods may be
/// called from any thread; callbacks are delivered on AVPlayer-internal
/// threads.
///
/// # Setup sequence
///
/// 1. [`AvPlayer::builder`] — configure callbacks (`on_info`/`on_error`) and
///    the video output mode (`video_cpu`; video only). The mode is a
///    construction-time choice locked in by the builder's type state,
///    mirroring Android's `MediaCodec.configure(surface)` — the surface must
///    exist before `prepare`, so it cannot be reconfigured later.
///    [`AvPlayer::new`] is the audio-only/no-callback shorthand;
///    [`AvPlayer::set_frame_available_callback`] + [`AvPlayer::acquire_frame`]
///    remain as the low-level escape hatch.
/// 2. [`AvPlayer::set_source`] — attach a [`Source`], which initializes the
///    native player immediately. A `Custom` source carries its total `size`
///    (the native `SetDataSource` requires it up front). The crate then waits
///    for `Initialized`, attaches the surface and prepares automatically.
/// 3. React to [`InfoEvent::StateChanged`] with [`PlayerState::Prepared`],
///    then [`AvPlayer::play`].
#[derive(Clone)]
pub struct AvPlayer {
    inner: Arc<Mutex<PlayerInner>>,
}

pub(crate) struct PlayerInner {
    av_player: *mut OH_AVPlayer,
    pub(crate) native_image: Option<*mut OH_NativeImage>,
    native_window: Option<*mut OHNativeWindow>,
    playback_strategy: Option<*mut OH_AVPlaybackStrategy>,
    // The custom-source mechanism, kept at a stable address for the native
    // `SetDataSource` pointer; reclaimed in `Drop` after `Release`.
    custom_source: Option<MediaSource>,
    state: PlayerState,
    prepared: bool,
    volume: f64,
    muted: bool,
    playback_rate: f64,
    // Owned trampoline contexts, reclaimed in `Drop`.
    info_ctx: Option<*mut InfoCtx>,
    error_ctx: Option<*mut ErrorCtx>,
    frame_ctx: Option<*mut Box<dyn Fn()>>,
    frame_worker: Option<FrameWorker>,
}

type InfoCallback = Arc<dyn Fn(InfoEvent) + Send + Sync>;
type ErrorCallback = Arc<dyn Fn(PlaybackError) + Send + Sync>;

/// Context handed to the native info callback as `userData`.
///
/// Holds only a `Weak` reference to the player so the callback (which the
/// player owns) cannot form a reference cycle keeping the player alive
/// forever.
///
/// The box is allocated once and its pointer stays registered for the
/// player's entire lifetime; [`AvPlayer::set_info_callback`] swaps the
/// observer inside `cb` instead of re-registering with native code.
struct InfoCtx {
    inner: Weak<Mutex<PlayerInner>>,
    /// Optional embedder observer. The trampoline itself (which drives the
    /// internal state machine) is installed at creation regardless.
    ///
    /// The observer is an `Arc<dyn Fn + Send + Sync>`: `Sync` lets the
    /// trampoline invoke it concurrently without an extra lock, and the `Arc`
    /// keeps an in-flight invocation's closure alive if it is replaced.
    cb: Mutex<Option<InfoCallback>>,
}

impl InfoCtx {
    fn set_callback(&self, cb: InfoCallback) {
        *self.cb.lock().unwrap() = Some(cb);
    }

    fn callback(&self) -> Option<InfoCallback> {
        self.cb.lock().unwrap().clone()
    }
}

struct ErrorCtx {
    cb: Mutex<Option<ErrorCallback>>,
}

impl ErrorCtx {
    fn set_callback(&self, cb: ErrorCallback) {
        *self.cb.lock().unwrap() = Some(cb);
    }

    fn callback(&self) -> Option<ErrorCallback> {
        self.cb.lock().unwrap().clone()
    }
}

/// Installs the info trampoline for the lifetime of the player. The observer
/// starts out unset; [`AvPlayer::set_info_callback`] updates the existing
/// context in place so the registered pointer never changes.
fn install_info_callback(inner: &Arc<Mutex<PlayerInner>>) {
    let ctx = Box::new(InfoCtx {
        inner: Arc::downgrade(inner),
        cb: Mutex::new(None),
    });
    let raw = Box::into_raw(ctx);
    let mut guard = inner.lock().unwrap();
    unsafe {
        let ret =
            OH_AVPlayer_SetOnInfoCallback(guard.av_player, Some(on_info_event), raw as *mut c_void);
        debug!("OH AVPlayer Set INFO Callback: {:?}", ret);
    }
    guard.info_ctx = Some(raw);
}

impl AvPlayer {
    /// Starts configuring a player. Video output (if any) is chosen on the
    /// builder and locked in at [`AvPlayerBuilder::build`]; see the
    /// [builder module](crate::builder) for the type-state contract.
    pub fn builder() -> AvPlayerBuilder<NoVideo> {
        AvPlayerBuilder::new()
    }

    /// Creates a new player in the `Idle` state, without an embedder observer
    /// or video output. Shorthand for `AvPlayer::builder().build()`; use the
    /// builder to configure video.
    ///
    /// The internal state-machine trampoline is installed here: the player
    /// attaches its surface and prepares on `Initialized` whether or not an
    /// `on_info` observer is ever attached.
    pub fn new() -> Result<Self> {
        let av_player = unsafe { OH_AVPlayer_Create() };
        if av_player.is_null() {
            return Err(Error {
                code: ohos_media_sys::averrors::OH_AVErrCode::AV_ERR_NO_MEMORY.0 as i32,
                operation: "AvPlayer::new",
            });
        }
        debug!("Creating OHOS Player!");
        let inner = Arc::new(Mutex::new(PlayerInner {
            av_player,
            native_image: None,
            native_window: None,
            playback_strategy: None,
            custom_source: None,
            state: PlayerState::Idle,
            prepared: false,
            volume: 1.0,
            muted: false,
            playback_rate: 1.0,
            info_ctx: None,
            error_ctx: None,
            frame_ctx: None,
            frame_worker: None,
        }));
        install_info_callback(&inner);
        Ok(AvPlayer { inner })
    }

    /// Reconstructs a handle from its inner Arc (used by the frame worker,
    /// which holds only a `Weak` reference).
    pub(crate) fn from_inner(inner: Arc<Mutex<PlayerInner>>) -> Self {
        AvPlayer { inner }
    }

    /// Attaches (or replaces) the informational-event observer. Optional:
    /// the internal state machine runs regardless, since the trampoline is
    /// installed at creation. Should be set before attaching a source so no
    /// early events are missed.
    ///
    /// The callback must not drop the last `AvPlayer` handle.
    pub fn set_info_callback<F: Fn(InfoEvent) + Send + Sync + 'static>(&self, f: F) {
        let raw = {
            let inner = self.inner.lock().unwrap();
            inner
                .info_ctx
                .expect("info callback context is installed at creation")
        };
        // SAFETY: `raw` is owned by `PlayerInner` and freed only in `Drop`,
        // which cannot run while `self` is borrowed.
        unsafe { &*raw }.set_callback(Arc::new(f));
    }

    /// Registers the terminal-error callback. AVPlayer reports fatal errors
    /// (e.g. unsupported decoder, demux failure) here; without it playback
    /// failure is silent (the player just never starts).
    pub fn set_error_callback<F: Fn(PlaybackError) + Send + Sync + 'static>(&self, f: F) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(raw) = inner.error_ctx {
            // SAFETY: `raw` is owned by `PlayerInner` and alive under the
            // inner lock.
            unsafe { &*raw }.set_callback(Arc::new(f));
            return;
        }
        let ctx = Box::new(ErrorCtx {
            cb: Mutex::new(Some(Arc::new(f))),
        });
        let raw = Box::into_raw(ctx);
        unsafe {
            let ret = OH_AVPlayer_SetOnErrorCallback(
                inner.av_player,
                Some(on_error_event),
                raw as *mut c_void,
            );
            debug!("OH AVPlayer Set ERROR Callback: {:?}", ret);
        }
        inner.error_ctx = Some(raw);
    }

    /// Creates the consumer surface used to receive decoded video frames and
    /// registers the frame-available notification. Low-level escape hatch:
    /// prefer the builder's `video_cpu` for owned-frame delivery.
    ///
    /// Must be called before the source is attached (i.e. before
    /// [`AvPlayer::set_source`]); the surface is attached to the native player
    /// automatically once it reaches `Initialized`. Calling this twice (or
    /// after the builder already configured video) is a no-op with a warning.
    pub fn set_frame_available_callback<F: Fn() + Send + Sync + 'static>(&self, f: F) {
        let mut inner = self.inner.lock().unwrap();
        if inner.native_image.is_some() {
            warn!("Frame available callback already set up; ignoring");
            return;
        }
        let f: Box<dyn Fn()> = Box::new(f);
        let f: Box<Box<dyn Fn()>> = Box::new(f);
        unsafe {
            let (native_image, native_window) = create_consumer_surface();
            let raw_ptr_f = Box::into_raw(f);
            let listener = OH_OnFrameAvailableListener {
                context: raw_ptr_f as *mut c_void,
                onFrameAvailable: Some(frame_available_cb),
            };
            let res = OH_NativeImage_SetOnFrameAvailableListener(native_image, listener);
            debug!("Native Image Set On Frame Available Listener done: {}", res);
            inner.native_image = Some(native_image);
            inner.native_window = Some(native_window);
            inner.frame_ctx = Some(raw_ptr_f);
        }
        inner.maybe_prepare();
    }

    /// Sets up CPU-readback video output at build time (called by
    /// [`AvPlayerBuilder::build`](crate::AvPlayerBuilder::build) for
    /// `video_cpu`). Creates the consumer surface and the internal worker
    /// thread that acquires each decoded frame, converts it from NV12/NV21
    /// to `format` (colorimetry from the buffer's metadata, with a
    /// height-based fallback when untagged), releases the native buffer,
    /// and delivers plain owned memory ([`FrameData`]) to `f`.
    ///
    /// Only called once, on a freshly built player: no surface, listener or
    /// worker exists yet. The callback must not drop the last `AvPlayer`
    /// handle.
    pub(crate) fn install_cpu_video(
        &self,
        format: PixelFormat,
        f: Box<dyn FnMut(FrameData) + Send + Sync>,
    ) {
        let (notify_tx, rx) = mpsc::channel();
        let weak = Arc::downgrade(&self.inner);
        let handle = std::thread::Builder::new()
            .name("ohos-media frame worker".to_owned())
            .spawn(move || crate::frame_callback::worker_loop(rx, weak, format, f))
            .expect("Failed to spawn frame worker thread");
        let worker = FrameWorker::new(notify_tx.clone(), handle);
        let mut inner = self.inner.lock().unwrap();
        let (native_image, native_window) = unsafe { create_consumer_surface() };
        inner.native_image = Some(native_image);
        inner.native_window = Some(native_window);
        // The native listener only pumps a notification to the worker;
        // all heavy work happens off the callback thread.
        let notify: Box<dyn Fn()> = Box::new(move || {
            let _ = notify_tx.send(WorkerMsg::Frame);
        });
        let raw = Box::into_raw(Box::new(notify));
        unsafe {
            let listener = OH_OnFrameAvailableListener {
                context: raw as *mut c_void,
                onFrameAvailable: Some(frame_available_cb),
            };
            let res = OH_NativeImage_SetOnFrameAvailableListener(native_image, listener);
            debug!("Native Image Set On Frame Available Listener done: {}", res);
        }
        inner.frame_ctx = Some(raw);
        inner.frame_worker = Some(worker);
        inner.maybe_prepare();
    }

    /// Attaches an input source, transitioning the native player to
    /// `Initialized`.
    ///
    /// [`Source::Url`] and [`Source::Fd`] are handed to the native player
    /// directly (the platform does its own I/O). [`Source::Custom`] is attached
    /// via `SetDataSource`, which requires the total size up front — a custom
    /// source with `size == 0` is rejected with `AV_ERR_INVALID_VAL`, since
    /// attaching it would make the player misdetect the media as a live stream.
    /// Custom sources also require API 21+ (`OH_AVPlayer_SetDataSource`).
    ///
    /// Call once, while the player is still idle (before it is prepared).
    pub fn set_source(&self, source: Source) -> Result<()> {
        let mut inner = self.inner.lock().unwrap();
        let av_player = inner.av_player;
        let code = match source {
            Source::Url(url) => {
                let Ok(url) = CString::new(url.as_str()) else {
                    return Err(Error {
                        code: ohos_media_sys::averrors::OH_AVErrCode::AV_ERR_INVALID_VAL.0 as i32,
                        operation: "AvPlayer::set_source",
                    });
                };
                unsafe { OH_AVPlayer_SetURLSource(av_player, url.as_ptr()) }
            }
            Source::Fd { fd, offset, length } => unsafe {
                OH_AVPlayer_SetFDSource(av_player, fd, offset, length)
            },
            Source::Custom {
                src,
                size,
                on_need_data,
            } => {
                // A custom source must be sized before attach (`SetDataSource`
                // would otherwise misdetect it as a live stream).
                if size == 0 {
                    return Err(Error {
                        code: ohos_media_sys::averrors::OH_AVErrCode::AV_ERR_INVALID_VAL.0 as i32,
                        operation: "AvPlayer::set_source (custom source not sized)",
                    });
                }
                let ms = MediaSource::new(src, size, on_need_data)?;
                // Store before attaching: `SetDataSource` captures a pointer to
                // the mechanism's inline `data_src`, so it must already sit at
                // its final, stable address and must not move afterwards.
                inner.custom_source = Some(ms);
                debug!("Setup data source");
                inner
                    .custom_source
                    .as_mut()
                    .unwrap()
                    .set_data_src(av_player)
            }
        };
        if let Some(err) = Error::from_code(code, "AvPlayer::set_source") {
            return Err(err);
        }
        Ok(())
    }

    /// Starts or resumes playback.
    pub fn play(&self) -> Result<()> {
        let inner = self.inner.lock().unwrap();
        debug!("OH_AVPlayer_Play!");
        Error::from_code(
            unsafe { OH_AVPlayer_Play(inner.av_player) },
            "AvPlayer::play",
        )
        .map_or(Ok(()), Err)
    }

    /// Pauses playback.
    pub fn pause(&self) -> Result<()> {
        let inner = self.inner.lock().unwrap();
        debug!("OH_AVPlayer_Pause!");
        Error::from_code(
            unsafe { OH_AVPlayer_Pause(inner.av_player) },
            "AvPlayer::pause",
        )
        .map_or(Ok(()), Err)
    }

    /// Stops playback.
    pub fn stop(&self) -> Result<()> {
        let inner = self.inner.lock().unwrap();
        debug!("OH_AVPlayer_Stop!");
        Error::from_code(
            unsafe { OH_AVPlayer_Stop(inner.av_player) },
            "AvPlayer::stop",
        )
        .map_or(Ok(()), Err)
    }

    /// Seeks to the given position in milliseconds (closest-sync mode).
    pub fn seek(&self, position_ms: i32) -> Result<()> {
        let inner = self.inner.lock().unwrap();
        debug!("OH_AVPlayer_Seek! :{}", position_ms);
        Error::from_code(
            unsafe {
                OH_AVPlayer_Seek(
                    inner.av_player,
                    position_ms,
                    AVPlayerSeekMode::AV_SEEK_CLOSEST,
                )
            },
            "AvPlayer::seek",
        )
        .map_or(Ok(()), Err)
    }

    /// Sets the playback volume (0.0..=1.0).
    ///
    /// Mute is tracked independently: setting the volume while muted stores
    /// the new volume but keeps the native output silent until unmuted.
    pub fn set_volume(&self, volume: f64) -> Result<()> {
        let mut inner = self.inner.lock().unwrap();
        inner.volume = volume;
        let gain = if inner.muted { 0.0 } else { volume };
        let code = unsafe { OH_AVPlayer_SetVolume(inner.av_player, gain as f32, gain as f32) };
        Error::from_code(code, "AvPlayer::set_volume").map_or(Ok(()), Err)
    }

    /// The current playback volume (the stored volume, even while muted).
    pub fn volume(&self) -> f64 {
        self.inner.lock().unwrap().volume
    }

    /// Mutes or unmutes playback, preserving the stored volume.
    pub fn set_mute(&self, mute: bool) -> Result<()> {
        debug!("OH_AVPlayer Set mute: {}", mute);
        let mut inner = self.inner.lock().unwrap();
        inner.muted = mute;
        let gain = if mute { 0.0 } else { inner.volume };
        let code = unsafe { OH_AVPlayer_SetVolume(inner.av_player, gain as f32, gain as f32) };
        Error::from_code(code, "AvPlayer::set_mute").map_or(Ok(()), Err)
    }

    /// Whether the player is currently muted.
    pub fn muted(&self) -> bool {
        self.inner.lock().unwrap().muted
    }

    /// Sets the playback rate, rounded toward 1x to the nearest speed the
    /// native player supports (0.125x..3x).
    pub fn set_playback_rate(&self, rate: f64) -> Result<()> {
        let mut inner = self.inner.lock().unwrap();
        inner.playback_rate = rate;
        // Round toward 1x: for rates >= 1 round down, for rates < 1 round up.
        let speed = if rate >= 1.0 {
            match rate {
                3.0.. => AVPlaybackSpeed::AV_SPEED_FORWARD_3_00_X,
                2.0.. => AVPlaybackSpeed::AV_SPEED_FORWARD_2_00_X,
                1.75.. => AVPlaybackSpeed::AV_SPEED_FORWARD_1_75_X,
                1.5.. => AVPlaybackSpeed::AV_SPEED_FORWARD_1_50_X,
                1.25.. => AVPlaybackSpeed::AV_SPEED_FORWARD_1_25_X,
                _ => AVPlaybackSpeed::AV_SPEED_FORWARD_1_00_X,
            }
        } else {
            match rate {
                ..=0.0 => AVPlaybackSpeed::AV_SPEED_FORWARD_1_00_X,
                ..=0.125 => AVPlaybackSpeed::AV_SPEED_FORWARD_0_125_X,
                ..=0.25 => AVPlaybackSpeed::AV_SPEED_FORWARD_0_25_X,
                ..=0.5 => AVPlaybackSpeed::AV_SPEED_FORWARD_0_50_X,
                ..=0.75 => AVPlaybackSpeed::AV_SPEED_FORWARD_0_75_X,
                _ => AVPlaybackSpeed::AV_SPEED_FORWARD_1_00_X,
            }
        };
        let code = unsafe { OH_AVPlayer_SetPlaybackSpeed(inner.av_player, speed) };
        Error::from_code(code, "AvPlayer::set_playback_rate").map_or(Ok(()), Err)
    }

    /// The last playback rate set through [`AvPlayer::set_playback_rate`].
    pub fn playback_rate(&self) -> f64 {
        self.inner.lock().unwrap().playback_rate
    }

    /// The current lifecycle state, as last reported by the native player.
    pub fn state(&self) -> PlayerState {
        self.inner.lock().unwrap().state
    }

    /// Acquires the next decoded video frame from the consumer surface,
    /// waiting for the buffer fence if necessary. Returns `None` when no
    /// frame is available or the surface was not set up.
    ///
    /// The returned [`Frame`] releases its native buffer on drop.
    pub fn acquire_frame(&self) -> Option<Frame> {
        let inner = self.inner.lock().unwrap();
        let native_image = inner.native_image?;
        let mut native_window_buffer = std::ptr::null_mut();
        let mut fence_fd = 0;
        let ret = unsafe {
            OH_NativeImage_AcquireNativeWindowBuffer(
                native_image,
                &mut native_window_buffer,
                &mut fence_fd,
            )
        };
        if ret != 0 || native_window_buffer.is_null() {
            warn!("Failed to acquire native window buffer: ret={}", ret);
            return None;
        }
        debug!("Fence fd: {}", fence_fd);
        if fence_fd != 0 && fence_fd != -1 {
            let mut pollfds = pollfd {
                fd: fence_fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let ret = unsafe { libc::poll(&mut pollfds, 1, 3000) };
            if ret <= 0 {
                warn!("Fence wait timeout or failed");
                unsafe {
                    OH_NativeImage_ReleaseNativeWindowBuffer(
                        native_image,
                        native_window_buffer,
                        -1,
                    );
                }
                return None;
            }
        }
        let ret =
            unsafe { OH_NativeWindow_NativeObjectReference(native_window_buffer as *mut c_void) };
        if ret != 0 {
            warn!("Native Window Buffer Reference Failed!");
        }

        let (fd, width, height, stride, size, format, vir_addr) = unsafe {
            let buffer_handle = OH_NativeWindow_GetBufferHandleFromNative(native_window_buffer);
            (
                (*buffer_handle).fd,
                (*buffer_handle).width,
                (*buffer_handle).height,
                (*buffer_handle).stride,
                (*buffer_handle).size,
                (*buffer_handle).format,
                (*buffer_handle).virAddr as *mut u8,
            )
        };
        let ret =
            unsafe { OH_NativeWindow_NativeObjectUnreference(native_window_buffer as *mut c_void) };
        if ret != 0 {
            warn!("Native Window Buffer Unreference failed!");
        }
        let mut frame = Frame {
            player: self.inner.clone(), //FIXME: why do we need a player clone here?
            native_window_buffer,
            fd,
            width,
            height,
            stride,
            size,
            format,
            vir_addr,
            meta: None,
            color: crate::convert::fallback_color(height.max(0) as u32),
            hdr: false,
            from_ret: 0,
            cs_ret: 0,
            colorspace_raw: 0,
            map_ret: 0,
        };
        frame.map_metadata();
        Some(frame)
    }
}

impl PlayerInner {
    /// Runs the one-time initialization actions once the player reaches
    /// `Initialized`: attach the video surface (if a consumer surface was
    /// set up) and prepare. Called with the inner lock held, from the info
    /// callback thread and after surface setup.
    fn maybe_prepare(&mut self) {
        if self.state != PlayerState::Initialized || self.prepared {
            return;
        }
        self.prepared = true;
        unsafe {
            if let Some(native_window) = self.native_window {
                OH_AVPlayer_SetVideoSurface(self.av_player, native_window);
            }
            // API-23 playback strategy: render the first frame already during
            // prepare, so a paused <video> shows a picture. Resolved at
            // runtime; absent on older devices.
            if let Some(api) = playback_strategy_api() {
                let strategy = (api.create)();
                if !strategy.is_null() {
                    let ret = (api.set_show_first_frame_on_prepare)(strategy, true);
                    let set_ret = (api.set_playback_strategy)(self.av_player, strategy);
                    debug!(
                        "ShowFirstFrameOnPrepare: {:?}, SetPlaybackStrategy: {:?}",
                        ret, set_ret
                    );
                    self.playback_strategy = Some(strategy);
                }
            }
            debug!("OH_AVPlayer Prepare Called!");
            OH_AVPlayer_Prepare(self.av_player);
        }
    }
}

/// Parses a native info payload into a safe event. Returns `None` for info
/// types this crate does not surface.
fn parse_info(info_type: AVPlayerOnInfoType, body: *mut OH_AVFormat) -> Option<InfoEvent> {
    match info_type {
        AVPlayerOnInfoType::AV_INFO_TYPE_STATE_CHANGE => {
            let mut state = -1;
            let mut reason = -1;
            unsafe {
                OH_AVFormat_GetIntValue(body, OH_PLAYER_STATE, &mut state);
                OH_AVFormat_GetIntValue(body, OH_PLAYER_STATE_CHANGE_REASON, &mut reason);
            }
            Some(InfoEvent::StateChanged {
                state: PlayerState::from_raw(state as u32),
                reason: StateChangeReason::from_raw(reason),
            })
        }
        AVPlayerOnInfoType::AV_INFO_TYPE_RESOLUTION_CHANGE => {
            let mut width = -1;
            let mut height = -1;
            unsafe {
                OH_AVFormat_GetIntValue(body, OH_PLAYER_VIDEO_WIDTH, &mut width);
                OH_AVFormat_GetIntValue(body, OH_PLAYER_VIDEO_HEIGHT, &mut height);
            }
            Some(InfoEvent::ResolutionChanged { width, height })
        }
        AVPlayerOnInfoType::AV_INFO_TYPE_DURATION_UPDATE => {
            let mut duration_ms: i64 = -1;
            unsafe {
                OH_AVFormat_GetLongValue(body, OH_PLAYER_DURATION, &mut duration_ms);
            }
            Some(InfoEvent::DurationUpdated {
                duration: Duration::from_millis(duration_ms.max(0) as u64),
            })
        }
        AVPlayerOnInfoType::AV_INFO_TYPE_POSITION_UPDATE => {
            let mut position_ms = -1;
            unsafe {
                OH_AVFormat_GetIntValue(body, OH_PLAYER_CURRENT_POSITION, &mut position_ms);
            }
            Some(InfoEvent::PositionUpdated {
                position: Duration::from_millis(position_ms.max(0) as u64),
            })
        }
        AVPlayerOnInfoType::AV_INFO_TYPE_SEEKDONE => {
            let mut position_ms = -1;
            unsafe {
                OH_AVFormat_GetIntValue(body, OH_PLAYER_SEEK_POSITION, &mut position_ms);
            }
            Some(InfoEvent::SeekDone {
                position: Duration::from_millis(position_ms.max(0) as u64),
            })
        }
        AVPlayerOnInfoType::AV_INFO_TYPE_BUFFERING_UPDATE => {
            let mut kind = -1;
            let mut value = -1;
            unsafe {
                OH_AVFormat_GetIntValue(body, OH_PLAYER_BUFFERING_TYPE, &mut kind);
                OH_AVFormat_GetIntValue(body, OH_PLAYER_BUFFERING_VALUE, &mut value);
            }
            Some(InfoEvent::BufferingUpdate {
                kind: BufferingType::from_raw(kind as u32),
                value,
            })
        }
        AVPlayerOnInfoType::AV_INFO_TYPE_IS_LIVE_STREAM => {
            let mut value = -1;
            unsafe {
                OH_AVFormat_GetIntValue(body, OH_PLAYER_IS_LIVE_STREAM, &mut value);
            }
            Some(InfoEvent::LiveStreamDetected(value == 1))
        }
        AVPlayerOnInfoType::AV_INFO_TYPE_VOLUME_CHANGE => {
            let mut volume = 0.0;
            unsafe {
                OH_AVFormat_GetFloatValue(body, OH_PLAYER_VOLUME, &mut volume);
            }
            Some(InfoEvent::VolumeChanged(volume))
        }
        _ => {
            debug!("Unhandled info type: {:?}", info_type);
            None
        }
    }
}

extern "C" fn on_info_event(
    _player: *mut OH_AVPlayer,
    info_type: AVPlayerOnInfoType,
    info_body: *mut OH_AVFormat,
    user_data: *mut c_void,
) {
    debug_assert!(
        !user_data.is_null(),
        "on_info_event: user_data must not be null"
    );
    let ctx = unsafe { &*(user_data as *const InfoCtx) };
    // Upgrade to a strong reference for the duration of the callback: this
    // keeps the context box (owned by the player) alive even if the embedder
    // drops its last handle from within the callback, and lets us update the
    // internal state machine.
    let Some(inner_arc) = ctx.inner.upgrade() else {
        return;
    };
    let Some(event) = parse_info(info_type, info_body) else {
        return;
    };
    if let InfoEvent::StateChanged { state, reason } = event {
        debug!(
            "AV Player State Change: {:?}, state change reason: {:?}",
            state, reason
        );
        let mut inner = inner_arc.lock().unwrap();
        inner.state = state;
        inner.maybe_prepare();
    }
    if let Some(cb) = ctx.callback() {
        cb(event);
    }
}

extern "C" fn on_error_event(
    _player: *mut OH_AVPlayer,
    error_code: i32,
    error_msg: *const c_char,
    user_data: *mut c_void,
) {
    debug_assert!(
        !user_data.is_null(),
        "on_error_event: user_data must not be null"
    );
    let ctx = unsafe { &*(user_data as *const ErrorCtx) };
    let message = if error_msg.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(error_msg) }
            .to_string_lossy()
            .into_owned()
    };
    if let Some(cb) = ctx.callback() {
        cb(PlaybackError {
            code: error_code,
            message,
        });
    }
}

extern "C" fn frame_available_cb(context: *mut c_void) {
    assert!(
        !context.is_null(),
        "frame_available_cb: context must not be null"
    );
    let f = unsafe { &*(context as *mut Box<dyn Fn()>) };
    f();
}

/// Creates the consumer surface (NativeImage) used to receive decoded video
/// frames, plus the producer window attached to the native player.
///
/// # Safety
///
/// The returned handles must eventually be destroyed with
/// `OH_NativeImage_Destroy` / `OH_NativeWindow_DestroyNativeWindow`.
unsafe fn create_consumer_surface() -> (*mut OH_NativeImage, *mut OHNativeWindow) {
    unsafe {
        let native_image = OH_ConsumerSurface_Create();
        debug!("Native image created :{:p}", native_image);
        let ret = OH_ConsumerSurface_SetDefaultUsage(
            native_image,
            OH_NativeBuffer_Usage::NATIVEBUFFER_USAGE_CPU_READ.0 as u64,
        );
        debug!("Set consumer surface default usage: {}", ret);
        let native_window = OH_NativeImage_AcquireNativeWindow(native_image);
        debug!(
            "Native window acquired from native image {:p}",
            native_window
        );
        (native_image, native_window)
    }
}

impl Drop for PlayerInner {
    fn drop(&mut self) {
        // Stop the frame worker before tearing down the native resources it
        // may still be using. The worker holds only a Weak reference, so it
        // cannot be mid-acquire here unless it is this very thread (handled
        // by FrameWorker::stop's self-join guard).
        if let Some(worker) = self.frame_worker.take() {
            worker.stop();
        }
        unsafe {
            // The trampoline contexts must outlive `OH_AVPlayer_Release`:
            // Release synchronously dispatches a final state-change callback,
            // which dereferences `user_data`. Freeing the boxes first turns
            // that callback into a use-after-free (device-verified SIGSEGV).
            // While they are alive the info trampoline is still safe: the
            // strong count is already zero here, so its `Weak::upgrade`
            // fails and it returns without touching the state machine.
            debug!("Releasing AVPlayer because drop is called!");
            OH_AVPlayer_Release(self.av_player);
            if let Some(strategy) = self.playback_strategy
                && let Some(api) = playback_strategy_api()
            {
                (api.destroy)(strategy);
            }
            if let Some(mut native_image) = self.native_image {
                OH_NativeImage_Destroy(&mut native_image);
            }
            if let Some(native_window) = self.native_window {
                OH_NativeWindow_DestroyNativeWindow(native_window);
            }
            if let Some(ctx) = self.frame_ctx.take() {
                drop(Box::from_raw(ctx));
            }
            if let Some(ctx) = self.info_ctx.take() {
                drop(Box::from_raw(ctx));
            }
            if let Some(ctx) = self.error_ctx.take() {
                drop(Box::from_raw(ctx));
            }
        }
    }
}

// The native AVPlayer is thread-safe (all entry points are serialized through
// the inner mutex here); the raw pointers are only used under that lock or
// from native callbacks that the OS dispatches safely.
unsafe impl Send for PlayerInner {}
unsafe impl Sync for PlayerInner {}
