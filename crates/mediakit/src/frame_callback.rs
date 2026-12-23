//! Owned-frame delivery with YUV→RGB conversion.
//!
//! The builder's `video_cpu` step ([`crate::AvPlayerBuilder::video_cpu`])
//! registers a consumer pixel format and a closure. The crate pumps frame
//! notifications on an internal worker thread, acquires each decoded
//! buffer, and converts it from NV12/NV21 to the requested RGB format.
//! Colorimetry comes from the buffer's color-space tag; untagged buffers
//! fall back to limited-range BT.709 (height ≥ 720) or BT.601 (smaller).
//! BT.2020 PQ/HLG (HDR) content gets the Bt2020 matrix only — the transfer
//! function is not inverted and there is no tone or gamut mapping, so HDR
//! output is color-incorrect on SDR (warned once; the missing stages are
//! listed in the TODO(hdr) on [`crate::convert::map_colorspace`]).
//! Native formats other than NV12/NV21 are dropped with a per-format
//! warning.
//!
//! The native buffer is released before the closure runs; the closure
//! receives plain owned memory ([`FrameData`]) with no native handles or
//! lifetime obligations. This mirrors GStreamer's appsink caps model: the
//! consumer declares the format it wants, the framework owns the conversion
//! machinery (the math itself lives in [`crate::convert`], host-testable).

use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Mutex, Weak};
use std::thread::JoinHandle;

use log::{debug, warn};

use crate::convert::{RgbFormat, map_colorspace, nv_to_rgb};
use crate::frame::Frame;
use crate::player::{AvPlayer, PlayerInner};

/// The pixel format of delivered [`FrameData`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PixelFormat {
    /// Packed BGRA8, `stride == width * 4`.
    Bgra,
    /// Packed RGBA8, `stride == width * 4`.
    Rgba,
}

/// An owned decoded frame: plain memory, no native handles.
///
/// Delivered on the crate's frame-worker thread after the native buffer has
/// already been released, so it may be stashed, moved across threads, or
/// dropped at leisure without holding up the decoder.
#[derive(Debug, Clone)]
pub struct FrameData {
    pub data: Vec<u8>,
    pub format: PixelFormat,
    pub width: u32,
    pub height: u32,
    /// Row stride of `data` in bytes. Output rows are always tightly packed:
    /// `width * 4`.
    pub stride: u32,
}

pub(crate) enum WorkerMsg {
    Frame,
    Stop,
}

/// Handle to the crate-owned frame worker; stopping it is the player's job
/// (on drop).
pub(crate) struct FrameWorker {
    notify: Sender<WorkerMsg>,
    handle: Option<JoinHandle<()>>,
}

impl FrameWorker {
    pub(crate) fn new(notify: Sender<WorkerMsg>, handle: JoinHandle<()>) -> Self {
        FrameWorker {
            notify,
            handle: Some(handle),
        }
    }

    /// Signals the worker to exit and waits for it. Safe to call from the
    /// worker thread itself (which happens when the callback drops the last
    /// player handle): the join is skipped in that case.
    pub(crate) fn stop(mut self) {
        let _ = self.notify.send(WorkerMsg::Stop);
        if let Some(handle) = self.handle.take()
            && handle.thread().id() != std::thread::current().id()
        {
            let _ = handle.join();
        }
    }
}

/// Per-worker state: warn-once sets and the colorimetry cache, plus the
/// stream-change key for the metadata probe log.
#[derive(Default)]
struct WorkerState {
    warned_formats: Vec<i32>,
    warned_layouts: Vec<i32>,
    last_stream: Option<(i32, i32, i32, i32, i32)>,
    last_color: Option<(u32, u32)>,
    hdr_warned: bool,
}

impl WorkerState {
    fn warn_unsupported_once(&mut self, format: i32) {
        if !self.warned_formats.contains(&format) {
            self.warned_formats.push(format);
            warn!("Unsupported native frame format {format}; only NV12/NV21 are converted");
        }
    }

    fn warn_bad_layout_once(&mut self, format: i32) {
        if !self.warned_layouts.contains(&format) {
            self.warned_layouts.push(format);
            warn!("NV12/NV21 frame (format {format}) has an unusable plane layout; dropped");
        }
    }
}

pub(crate) fn worker_loop<F: FnMut(FrameData)>(
    rx: Receiver<WorkerMsg>,
    weak: Weak<Mutex<PlayerInner>>,
    format: PixelFormat,
    mut cb: F,
) {
    let mut st = WorkerState::default();
    // Exits on Stop, or when every sender is dropped (player gone).
    while let Ok(WorkerMsg::Frame) = rx.recv() {
        // Weak, not strong: the worker must not keep the player alive.
        let Some(inner) = weak.upgrade() else {
            break;
        };
        let player = AvPlayer::from_inner(inner);
        let Some(frame) = player.acquire_frame() else {
            continue;
        };
        let data = convert(&frame, format, &mut st);
        // Release the native buffer before running consumer code: the
        // decoder's limited buffer pool must not depend on consumer behavior.
        drop(frame);
        if let Some(data) = data {
            cb(data);
        }
    }
}

fn convert(frame: &Frame, fmt: PixelFormat, st: &mut WorkerState) -> Option<FrameData> {
    // Metadata probe: log once per stream change (debug level), so device
    // logs reveal what the decoder actually reports without spamming.
    let key = (
        frame.width(),
        frame.height(),
        frame.stride(),
        frame.size(),
        frame.format(),
    );
    // Handle dynamic width/hieght/stride/size/format change.
    if st.last_stream != Some(key) {
        st.last_stream = Some(key);
        log_probe(frame);
    }
    if !crate::frame::is_nv_format(frame.format()) {
        st.warn_unsupported_once(frame.format());
        return None;
    }
    // Here we always assume hardware give nv format Code
    // Need to check if that assumption break in future.
    let view = frame.nv_view().or_else(|| {
        st.warn_bad_layout_once(frame.format());
        None
    })?;
    let color_key = (frame.colorspace_raw, view.height);
    if st.last_color != Some(color_key) {
        st.last_color = Some(color_key);
        let (params, hdr) = map_colorspace(color_key.0, color_key.1);
        debug!("Frame color: raw={} -> {params:?}", color_key.0);
        if hdr && !st.hdr_warned {
            st.hdr_warned = true;
            // TODO(hdr): delete this warn once the converter implements the
            // full HDR→SDR chain (inverse PQ/HLG transfer function → tone
            // map → gamut map BT.2020→BT.709 → SDR OETF; see
            // `convert::map_colorspace`). Until then HDR frames are only
            // matrix-converted, which is not color-correct, and the warn is
            // how that limitation stays visible in device logs.
            warn!("HDR (BT.2020) content: decoding with the Bt2020 matrix, no tone mapping");
        }
    }
    // We just allow output Bgra/Rgba For now.
    let out = match fmt {
        PixelFormat::Bgra => RgbFormat::Bgra,
        PixelFormat::Rgba => RgbFormat::Rgba,
    };
    let data = nv_to_rgb(&view, out)
        .map_err(|e| warn!("Frame conversion failed: {e}"))
        .ok()?;
    Some(FrameData {
        data,
        format: fmt,
        width: view.width,
        height: view.height,
        stride: view.width * 4,
    })
}

/// One-line dump of the BufferHandle fields and the native-buffer metadata
/// probe results (return codes, colorspace, plane layout).
fn log_probe(frame: &Frame) {
    let planes = frame.meta.as_ref().and_then(|m| m.planes.as_ref());
    let addr_match = planes.map(|(_, addr)| *addr == frame.vir_addr);
    debug!(
        "Frame probe: {}x{} stride={} size={} fmt={} vir={:?} | from={} cs={} color={} map={} addr_match={:?} planes={:?}",
        frame.width(),
        frame.height(),
        frame.stride(),
        frame.size(),
        frame.format(),
        frame.vir_addr,
        frame.from_ret,
        frame.cs_ret,
        frame.colorspace_raw,
        frame.map_ret,
        addr_match,
        planes.map(|(p, _)| (p.planeCount, &p.planes[..(p.planeCount as usize).min(4)])),
    );
}
