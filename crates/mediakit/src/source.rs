//! Media data sources for the AVPlayer.
//!
//! [`Source`] models the input kinds the player accepts: platform-driven
//! [`Source::Url`]/[`Source::Fd`] and embedder-driven [`Source::Custom`].
//!
//! The custom kind carries the embedder's byte supply ([`DataSource`]), the
//! total media size, and an optional need-data callback. The crate wraps
//! these in an internal native *mechanism* ([`MediaSource`]) that bridges the
//! player's synchronous `readAt` callback to [`DataSource::read_at`], relays
//! "need data" requests to the embedder outside any lock, and handles the
//! size-gated `SetDataSource` attach and the callback lifetime. It holds no
//! buffering policy of its own; the caching/staging strategy lives entirely
//! in the embedder's [`DataSource`] implementation.

use core::slice;
use std::os::fd::RawFd;
use std::sync::Arc;

use log::debug;
use ohos_media_sys::avbuffer::OH_AVBuffer;
use ohos_media_sys::avcodec_base::OH_AVDataSourceExt;
use ohos_media_sys::averrors::OH_AVErrCode;
use ohos_media_sys::avplayer_base::OH_AVPlayer;

use crate::dynapi::{DataSourceApi, data_source_api};
use crate::error::{Error, Result};

/// The input kinds the native AVPlayer accepts.
///
/// The variants differ in *who does the I/O*: for [`Source::Url`] and
/// [`Source::Fd`] the platform reads and seeks on its own and no bytes flow
/// through the embedder, while [`Source::Custom`] pulls bytes from the
/// embedder through a `readAt` callback. The set is closed — it mirrors the
/// platform's three `Set*Source` entry points — so it is an enum, not a
/// trait: a common `read_at`/`push_data` interface would be meaningless for
/// the platform-driven kinds. The embedder-varying byte supply inside the
/// custom kind is expressed by the [`DataSource`] trait instead.
#[non_exhaustive]
pub enum Source {
    /// An HTTP(S) URL. The platform's network stack does all I/O (fetching,
    /// caching, seeking); the embedder only supplies the string. Attached to
    /// the native player immediately by [`crate::AvPlayer::set_source`].
    Url(String),
    /// A file descriptor the platform reads from. Attached immediately by
    /// [`crate::AvPlayer::set_source`].
    ///
    /// The fd is borrowed: the caller keeps ownership and must keep it open
    /// until playback is finished. `offset` and `length` select the byte
    /// range of the media inside the file.
    Fd { fd: RawFd, offset: i64, length: i64 },
    /// Embedder-supplied bytes, pulled by the player through `readAt` from a
    /// [`DataSource`]. `size` is the total media length in bytes and must be
    /// non-zero: the native `SetDataSource` requires the total size up front
    /// and would otherwise misdetect the media as a live stream.
    /// `on_need_data`, when set, is called (outside any lock) whenever the
    /// source returns [`Read::NeedData`], asking the embedder to (re)start
    /// fetching at the given byte offset. Attached immediately by
    /// [`crate::AvPlayer::set_source`]; requires API 21+.
    Custom {
        src: Arc<dyn DataSource>,
        size: u64,
        on_need_data: Option<Box<dyn Fn(u64) + Send + Sync>>,
    },
}

/// The outcome of a [`DataSource::read_at`] call.
pub enum Read {
    /// Wrote this many bytes into the buffer. `Filled(0)` means nothing is
    /// available right now (but no new fetch is requested); the player will
    /// call again later.
    Filled(usize),
    /// No data at this position; the embedder should (re)start fetching at
    /// the given byte offset. The mechanism relays it through the
    /// `on_need_data` callback (outside any lock) and returns a short read to
    /// the player, which retries.
    NeedData(u64),
    /// End of the media; no more bytes will become available.
    Eof,
}

/// The embedder's byte supply for a custom [`Source`].
///
/// The native player pulls bytes through `readAt`; this trait is that pull
/// entry point. Implementations own their strategy — blocking I/O (a local
/// file), or non-blocking staging fed by an async producer — and the crate
/// assumes nothing about fetch concurrency or data ordering.
///
/// `read_at` runs on an AVPlayer-internal thread. It must not block on the
/// embedder's fetch machinery: return [`Read::NeedData`] to request bytes
/// (the mechanism relays it outside any lock). A blocking implementation may
/// instead block on its own I/O. Use interior mutability (`&self`) so the
/// same source can be shared with the mechanism and fed from another thread.
pub trait DataSource: Send + Sync {
    /// Fill `buf` with media bytes starting at byte position `pos`.
    fn read_at(&self, pos: u64, buf: &mut [u8]) -> Read;
}

/// The native mechanism for a custom [`Source`]: bridges the player's
/// `readAt` to a [`DataSource`], relays need-data requests to the embedder,
/// and attaches via the size-gated `SetDataSource`. It holds no buffering
/// policy — that lives in the [`DataSource`] implementation.
///
/// Constructed inside [`crate::AvPlayer::set_source`] from the
/// [`Source::Custom`] fields; not part of the public API.
pub(crate) struct MediaSource {
    data_src: OH_AVDataSourceExt,
    // Double-boxed closure handed to the C side as `userData`; reclaimed in
    // `Drop`. It owns an `Arc` clone of the [`DataSource`], keeping the byte
    // supply alive for as long as the native player may call back into it.
    closure_handle: *mut Box<dyn Fn(*mut u8, u32, i64) -> i32>,
    api: &'static DataSourceApi,
}

impl MediaSource {
    /// Builds the mechanism around the embedder's byte supply, or fails when
    /// the running device is older than API 21 (`OH_AVPlayer_SetDataSource`
    /// absent). `size` is written into the native `OH_AVDataSourceExt` before
    /// attach.
    pub(crate) fn new(
        src: Arc<dyn DataSource>,
        size: u64,
        on_need_data: Option<Box<dyn Fn(u64) + Send + Sync>>,
    ) -> Result<Self> {
        let api = data_source_api().ok_or(Error {
            code: OH_AVErrCode::AV_ERR_INVALID_VAL.0 as i32,
            operation: "AvPlayer::set_source (custom data source requires API 21)",
        })?;
        let read_at_closure = move |buffer: *mut u8, length: u32, pos: i64| -> i32 {
            debug!(
                "Inside Read At Closure: {:p}, length: {}, pos: {}",
                buffer, length, pos
            );
            let buf = unsafe { slice::from_raw_parts_mut(buffer, length as usize) };
            // `read_at` locks internally and returns before we relay the
            // need-data request, so the (possibly blocking) callback runs
            // outside the source lock — it cannot deadlock against a
            // concurrent push into the same source.
            match src.read_at(pos.max(0) as u64, buf) {
                Read::Filled(n) => n as i32,
                Read::NeedData(p) => {
                    if let Some(callback) = &on_need_data {
                        callback(p);
                    }
                    0
                }
                Read::Eof => 0,
            }
        };

        let box_closure: Box<dyn Fn(*mut u8, u32, i64) -> i32> = Box::new(read_at_closure);
        // Double boxing is needed because we need to convert the closure into a raw pointer to pass to C,
        // but Rust does not allow us to directly convert a Box<dyn Fn> into a raw pointer, we need to first box it
        // and then convert the box into a raw pointer.
        let double_box_closure = Box::new(box_closure);

        extern "C" fn oh_avdatasource_read_at_callback(
            data: *mut OH_AVBuffer,
            length: i32,
            pos: i64,
            user_data: *mut std::ffi::c_void,
        ) -> i32 {
            assert!(
                !user_data.is_null(),
                "oh_avdatasource_read_at_callback: user_data must not be null"
            );
            let f = unsafe { &*(user_data as *mut Box<dyn Fn(*mut u8, u32, i64) -> i32>) };
            let buffer_addr = unsafe { ohos_media_sys::avbuffer::OH_AVBuffer_GetAddr(data) };
            f(buffer_addr, length as u32, pos)
        }
        let data_src = OH_AVDataSourceExt {
            size: size as i64,
            readAt: Some(oh_avdatasource_read_at_callback),
        };

        let raw_ptr_f = Box::into_raw(double_box_closure);

        Ok(Self {
            data_src,
            closure_handle: raw_ptr_f,
            api,
        })
    }

    /// Attaches this source to the native player via `SetDataSource`.
    ///
    /// The native player keeps a pointer to the inline `data_src` field, so the
    /// source must already be at its final address and must not move after this
    /// call (the caller stores it in `PlayerInner.custom_source` first).
    pub(crate) fn set_data_src(&mut self, av_player: *mut OH_AVPlayer) -> OH_AVErrCode {
        unsafe {
            (self.api.set_data_source)(
                av_player,
                &mut self.data_src as *mut OH_AVDataSourceExt,
                self.closure_handle as *mut std::ffi::c_void,
            )
        }
    }
}

impl Drop for MediaSource {
    fn drop(&mut self) {
        unsafe {
            let box_closure = Box::from_raw(self.closure_handle);
            drop(box_closure);
        }
    }
}

// The only non-`Send` field is `closure_handle`, a raw pointer to an exclusively
// owned double-boxed closure whose captures (`Arc<dyn DataSource>` and the
// `on_need_data` callback) are themselves `Send + Sync`. Moving the source
// across threads moves that ownership; the native player only borrows the
// pointer after `set_data_src`, and the crate releases the player before this
// `Drop` reclaims the box (see `PlayerInner::drop`), so no aliasing spans the
// move. This mirrors the `Send + Sync` assertion already made for `PlayerInner`.
unsafe impl Send for MediaSource {}
