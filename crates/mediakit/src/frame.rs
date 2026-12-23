
//! RAII access to decoded video frames.
//!
//! [`Frame`] is the OpenHarmony counterpart of Android's `MediaCodec` output
//! buffer / `Image`: it borrows a decoded buffer from the player's consumer
//! surface and returns it automatically when dropped.
//!
//! At acquire time the frame also captures the buffer's color metadata
//! (`OH_NativeBuffer_GetColorSpace`) and plane layout
//! (`OH_NativeBuffer_MapPlanes`); [`Frame::nv_view`] turns that into a
//! [`NvView`] for the pure conversion math in [`crate::convert`].

use std::sync::{Arc, Mutex};

use ohos_sys_opaque_types::{OH_NativeBuffer, OHNativeWindowBuffer};
use ohos_window_sys::native_buffer::buffer_common::{
    OH_NativeBuffer_ColorSpace, OH_NativeBuffer_Format,
};
use ohos_window_sys::native_buffer::native_buffer::{
    OH_NativeBuffer_FromNativeWindowBuffer, OH_NativeBuffer_GetColorSpace,
    OH_NativeBuffer_MapPlanes, OH_NativeBuffer_Plane, OH_NativeBuffer_Planes,
    OH_NativeBuffer_Unmap,
};
use ohos_window_sys::native_image::OH_NativeImage_ReleaseNativeWindowBuffer;

use crate::convert::{ColorParams, NvView, UvOrder, map_colorspace};
use crate::player::PlayerInner;

/// Whether a native pixel format is one of the semi-planar 4:2:0 layouts
/// (NV12/NV21) that [`crate::convert`] can handle.
pub(crate) fn is_nv_format(format: i32) -> bool {
    let f = format as u32;
    f == OH_NativeBuffer_Format::NATIVEBUFFER_PIXEL_FMT_YCBCR_420_SP.0
        || f == OH_NativeBuffer_Format::NATIVEBUFFER_PIXEL_FMT_YCRCB_420_SP.0
}

/// Native-buffer handle + plane layout captured at acquire time.
pub(crate) struct NativeBufferMeta {
    pub buffer: *mut OH_NativeBuffer,
    /// `Some` when `MapPlanes` succeeded: the reported planes and the mapped
    /// base address (which may differ from the BufferHandle's `virAddr`).
    pub planes: Option<(OH_NativeBuffer_Planes, *mut u8)>,
}

/// A decoded video frame acquired from the player's consumer surface.
///
/// The native buffer is released back to the surface when this value is
/// dropped, so frames should be consumed and dropped promptly — the decoder
/// only has a limited pool of buffers.
pub struct Frame {
    // Keeps the player (and thus the native image) alive while this frame
    // borrows one of its buffers.
    pub(crate) player: Arc<Mutex<PlayerInner>>,
    pub(crate) native_window_buffer: *mut OHNativeWindowBuffer,
    pub(crate) fd: i32,
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) stride: i32,
    pub(crate) size: i32,
    pub(crate) format: i32,
    pub(crate) vir_addr: *mut u8,
    pub(crate) meta: Option<NativeBufferMeta>,
    /// Colorimetry resolved from the buffer tag, or the height-based
    /// fallback when untagged/unreadable.
    pub(crate) color: ColorParams,
    pub(crate) hdr: bool,
    // Probe diagnostics, debug-logged once per stream change by the worker.
    pub(crate) from_ret: i32,
    pub(crate) cs_ret: i32,
    pub(crate) colorspace_raw: u32,
    pub(crate) map_ret: i32,
}

impl Frame {
    /// Reads color space and plane layout from the native buffer. Failures
    /// are non-fatal: the color falls back to the height-based rule and the
    /// planes to the size-disambiguated heuristic in [`Frame::nv_view`].
    /// Called once, right after acquisition.
    pub(crate) fn map_metadata(&mut self) {
        unsafe {
            let mut buffer: *mut OH_NativeBuffer = std::ptr::null_mut();
            self.from_ret =
                OH_NativeBuffer_FromNativeWindowBuffer(self.native_window_buffer, &mut buffer);
            if self.from_ret != 0 || buffer.is_null() {
                return;
            }
            let mut cs = OH_NativeBuffer_ColorSpace(0);
            self.cs_ret = OH_NativeBuffer_GetColorSpace(buffer, &mut cs);
            if self.cs_ret == 0 {
                self.colorspace_raw = cs.0;
                let (color, hdr) = map_colorspace(cs.0, self.height.max(0) as u32);
                self.color = color;
                self.hdr = hdr;
            }
            let mut planes = OH_NativeBuffer_Planes {
                planeCount: 0,
                planes: [OH_NativeBuffer_Plane {
                    offset: 0,
                    rowStride: 0,
                    columnStride: 0,
                }; 4],
            };
            let mut addr: *mut std::ffi::c_void = std::ptr::null_mut();
            self.map_ret = OH_NativeBuffer_MapPlanes(buffer, &mut addr, &mut planes);
            let mapped = (self.map_ret == 0).then_some((planes, addr as *mut u8));
            self.meta = Some(NativeBufferMeta {
                buffer,
                planes: mapped,
            });
        }
    }

    /// Visible video width in pixels.
    pub fn width(&self) -> i32 {
        self.width
    }

    /// Visible video height in pixels.
    pub fn height(&self) -> i32 {
        self.height
    }

    /// Row stride in bytes (may include padding beyond `width`).
    pub fn stride(&self) -> i32 {
        self.stride
    }

    /// Size of the underlying native buffer in bytes.
    pub fn size(&self) -> i32 {
        self.size
    }

    /// Native pixel format value (`OH_NativeBuffer_Format`).
    pub fn format(&self) -> i32 {
        self.format
    }

    /// File descriptor of the underlying native buffer.
    pub fn fd(&self) -> i32 {
        self.fd
    }

    /// Returns a semi-planar YUV 4:2:0 view of this frame, or `None` when
    /// the native format is not NV12/NV21 or the buffer cannot hold a valid
    /// layout.
    ///
    /// Plane location prefers the driver-reported layout (`MapPlanes`),
    /// whose mapped base address is authoritative: on recycled buffers the
    /// BufferHandle's `virAddr` may be null (our `Unmap` at drop tears down
    /// that mapping) while `MapPlanes` still maps a fresh view.
    /// OHOS plane strides are named from the pixel's point of view:
    /// `rowStride` is the byte step between adjacent pixels *within* a row
    /// (1 for Y, 2 for interleaved chroma) and `columnStride` is the byte
    /// step between rows (the usual row pitch). Interleaved chroma is
    /// reported as two planes one byte apart (the U and V samples of each
    /// UV pair), so the chroma plane is the remaining plane with the
    /// smallest offset and its `columnStride` is the UV row pitch. With two
    /// chroma planes their offset order gives the UV order (plane array
    /// order is Y, U, V); with a single chroma plane, or when `MapPlanes` is
    /// unavailable, the order comes from the BufferHandle format
    /// (YCBCR_420_SP → UV, YCRCB_420_SP → VU), the decoder's declared layout.
    ///
    /// When `MapPlanes` is unavailable the heuristic fallback applies:
    /// - VP8/VP9-style codecs pack the planes tightly: Y at `stride *
    ///   height`, interleaved UV right after.
    /// - HarmonyOS hardware decoders height-align the Y plane (observed:
    ///   rounded up to a multiple of 32 rows), so UV starts at
    ///   `stride * aligned_height` instead.
    ///
    /// The reported buffer size disambiguates: the aligned layout is used
    /// only when it actually fits; tight-packed buffers fall back to
    /// `stride * height`.
    pub(crate) fn nv_view(&self) -> Option<NvView<'_>> {
        if self.width <= 0 || self.height <= 0 {
            return None;
        }
        if !is_nv_format(self.format) {
            // Other native formats (RGB, P010, ...) are not supported.
            return None;
        }
        let order = if self.format as u32
            == OH_NativeBuffer_Format::NATIVEBUFFER_PIXEL_FMT_YCBCR_420_SP.0
        {
            UvOrder::Uv
        } else {
            UvOrder::Vu
        };
        let (w, h) = (self.width as u64, self.height as u64);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let size = self.size.max(0) as u64;
        let stride = self.stride.max(0) as u64;

        let (base, y_off, y_stride, uv_off, uv_stride, order) =
            match self.meta.as_ref().and_then(|m| m.planes.as_ref()) {
                Some((planes, addr)) if !addr.is_null() && planes.planeCount >= 2 => {
                    let n = (planes.planeCount as usize).min(planes.planes.len());
                    // consists of 3 planes: Y-U-V with its own rowStride/offset/columnStride.
                    let y = planes.planes[0];
                    let chroma = &planes.planes[1..n];
                    let first = chroma.iter().min_by_key(|p| p.offset)?;
                    // Y must be tightly packed pixels; chroma must be interleaved
                    // (pixel step 2) with a single row pitch. Planar chroma or
                    // subsampled-packed layouts are not NV12/NV21.
                    if y.rowStride != 1
                        || chroma
                            .iter()
                            .any(|p| p.rowStride != 2 || p.columnStride != first.columnStride)
                    {
                        return None;
                    }
                    let order = if chroma.len() >= 2 {
                        // Whichever of U/V sits at the lower offset is the first
                        // byte of each UV pair.
                        if chroma[0].offset <= chroma[1].offset {
                            UvOrder::Uv
                        } else {
                            UvOrder::Vu
                        }
                    } else {
                        order
                    };
                    (
                        *addr,
                        y.offset,
                        y.columnStride as u64,
                        first.offset,
                        first.columnStride as u64,
                        order,
                    )
                }
                _ => {
                    // The heuristic reads through the BufferHandle's own mapping.
                    // Recycled buffers may have a null `virAddr` (our `Unmap` on
                    // drop tears it down); those are only usable via `MapPlanes`.
                    if self.vir_addr.is_null() {
                        return None;
                    }
                    let y_plane = stride * h;
                    if y_plane > size {
                        return None;
                    }
                    let aligned = h.div_ceil(32) * 32;
                    let uv_off = if aligned > h && stride * aligned * 3 / 2 <= size {
                        stride * aligned
                    } else {
                        y_plane
                    };
                    (self.vir_addr, 0, stride, uv_off, stride, order)
                }
            };

        // Exactly the lengths `nv_to_rgb` validates; they must fit in the
        // buffer, and strides must cover the visible row bytes.
        let y_need = y_stride * (h - 1) + w;
        let uv_need = uv_stride * (ch - 1) + 2 * cw;
        if y_stride < w || uv_stride < 2 * cw || y_off + y_need > size || uv_off + uv_need > size {
            return None;
        }
        Some(NvView {
            y: unsafe { std::slice::from_raw_parts(base.add(y_off as usize), y_need as usize) },
            uv: unsafe { std::slice::from_raw_parts(base.add(uv_off as usize), uv_need as usize) },
            width: w as u32,
            height: h as u32,
            y_stride: y_stride as u32,
            uv_stride: uv_stride as u32,
            order,
            color: self.color,
        })
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        let inner = self.player.lock().unwrap();
        if let Some(meta) = &self.meta {
            unsafe {
                if meta.planes.is_some() {
                    OH_NativeBuffer_Unmap(meta.buffer);
                }
                // No Unreference here: FromNativeWindowBuffer only wraps the
                // surface's buffer, it does not add a reference of our own.
                // Unreferencing it dropped the BufferQueue's own reference
                // and the next producer FlushBuffer hit freed slot memory
                // (SIGSEGV in BufferQueue::DoFlushBufferLocked, device-verified).
            }
        }
        if let Some(native_image) = inner.native_image {
            unsafe {
                OH_NativeImage_ReleaseNativeWindowBuffer(
                    native_image,
                    self.native_window_buffer,
                    -1,
                );
            }
        }
    }
}

// The native buffer handle is process-wide; the frame may be consumed on a
// different thread than the one that acquired it.
unsafe impl Send for Frame {}
