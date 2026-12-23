//! Runtime-loaded optional AVPlayer APIs.
//!
//! Symbols are resolved once via `dlopen`/`dlsym` (through the helpers in
//! `ohos_media_common::dynamic`) so a single binary runs on devices older than
//! the API level these functions were introduced in: a hard `extern` reference
//! would make the dynamic linker reject the whole library on such devices,
//! since OHOS musl binds eagerly.

use std::ffi::c_void;
use std::sync::LazyLock;

use ohos_media_common::dynamic::{Library, open_library, symbol};
use ohos_media_sys::avcodec_base::OH_AVDataSourceExt;
use ohos_media_sys::averrors::OH_AVErrCode;
use ohos_media_sys::avplayer_base::OH_AVPlayer;

/// Opaque handle for the API-23 playback strategy, defined locally because
/// ohos-media-sys gates it behind the `api-23` feature, which cannot be enabled
/// against an API-21 SDK: the crate's api-23 modules carry `#[link(name =
/// "avmedia_base")]` / `#[link(name = "avmedia_source")]` directives that rustc
/// honors even when no symbols are used, and the API-21 sysroot has no stubs
/// for those libraries. The C side never sees this definition — we only pass
/// pointers returned by the device's own `OH_AVPlaybackStrategy_Create` back
/// to its functions, so a zero-sized opaque marker is ABI-identical.
#[repr(C)]
pub(crate) struct OH_AVPlaybackStrategy {
    _unused: [u8; 0],
}

type CreateStrategyFn = unsafe extern "C" fn() -> *mut OH_AVPlaybackStrategy;
type DestroyStrategyFn = unsafe extern "C" fn(*mut OH_AVPlaybackStrategy) -> OH_AVErrCode;
type SetShowFirstFrameFn = unsafe extern "C" fn(*mut OH_AVPlaybackStrategy, bool) -> OH_AVErrCode;
type SetPlaybackStrategyFn =
    unsafe extern "C" fn(*mut OH_AVPlayer, *mut OH_AVPlaybackStrategy) -> OH_AVErrCode;

/// The API-23 playback-strategy symbol group, loaded all-or-nothing: these four
/// symbols were introduced together, so if any is missing the whole group is
/// unavailable. Do NOT add older-API symbols (e.g. the API-21
/// `OH_AVPlayer_SetDataSource`) as required fields here — devices that have
/// them but lack the strategy group would lose them too.
pub(crate) struct PlaybackStrategyApi {
    /// Keeps the library mapped: the fn pointers below are only valid while it
    /// is loaded, and dropping a `Library` calls `dlclose`. Today libavplayer.so
    /// is also a DT_NEEDED dependency so it would stay loaded anyway, but this
    /// preserves the invariant if the hard link is ever removed.
    _lib: Library,
    pub(crate) create: CreateStrategyFn,
    pub(crate) destroy: DestroyStrategyFn,
    pub(crate) set_show_first_frame_on_prepare: SetShowFirstFrameFn,
    pub(crate) set_playback_strategy: SetPlaybackStrategyFn,
}

static PLAYBACK_STRATEGY_API: LazyLock<Option<PlaybackStrategyApi>> = LazyLock::new(|| unsafe {
    let lib = open_library("libavplayer.so")?;
    // `symbol` copies each fn pointer out of the `Symbol` guard (fn pointers
    // are `Copy`), severing the borrow on `lib` so the struct can own plain
    // pointers and live in a `'static` LazyLock.
    Some(PlaybackStrategyApi {
        create: symbol(&lib, c"OH_AVPlaybackStrategy_Create")?,
        destroy: symbol(&lib, c"OH_AVPlaybackStrategy_Destroy")?,
        set_show_first_frame_on_prepare: symbol(
            &lib,
            c"OH_AVPlaybackStrategy_SetShowFirstFrameOnPrepare",
        )?,
        set_playback_strategy: symbol(&lib, c"OH_AVPlayer_SetPlaybackStrategy")?,
        _lib: lib, // move last — the lookups above borrow it
    })
});

/// Returns the API-23 playback-strategy functions if the running device
/// provides them, `None` otherwise (e.g. API < 23).
pub(crate) fn playback_strategy_api() -> Option<&'static PlaybackStrategyApi> {
    PLAYBACK_STRATEGY_API.as_ref()
}

type SetDataSourceFn =
    unsafe extern "C" fn(*mut OH_AVPlayer, *mut OH_AVDataSourceExt, *mut c_void) -> OH_AVErrCode;

/// The API-21 data-source symbol group, probed independently of the API-23
/// strategy group above: API-21/22 devices have `OH_AVPlayer_SetDataSource`
/// but not the strategy symbols, so the groups must not be merged into one
/// all-or-nothing load.
pub(crate) struct DataSourceApi {
    /// Keeps the library mapped; see `AvPlayerApi::_lib`.
    _lib: Library,
    pub(crate) set_data_source: SetDataSourceFn,
}

static DATA_SOURCE_API: LazyLock<Option<DataSourceApi>> = LazyLock::new(|| unsafe {
    let lib = open_library("libavplayer.so")?;
    Some(DataSourceApi {
        set_data_source: symbol(&lib, c"OH_AVPlayer_SetDataSource")?,
        _lib: lib, // move last — the lookup above borrows it
    })
});

/// Returns the API-21 data-source function if the running device provides it,
/// `None` otherwise (API < 21).
pub(crate) fn data_source_api() -> Option<&'static DataSourceApi> {
    DATA_SOURCE_API.as_ref()
}
