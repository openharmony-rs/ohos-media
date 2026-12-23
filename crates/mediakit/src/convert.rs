//! Pure YUV→RGB conversion math and colorspace inference.
//!
//! This module has **no native dependencies** — it only uses the `yuv` crate
//! and plain Rust types, so its unit tests run on any host
//! (`cargo test -p ohos-mediakit --lib`). The native side
//! ([`crate::frame`], [`crate::frame_callback`]) locates the planes and reads
//! the buffer's color metadata, then hands a [`NvView`] to [`nv_to_rgb`].
//!
//! Internal implementation detail: not part of the crate's public API.

use yuv::{
    YuvBiPlanarImage, YuvConversionMode, YuvError, YuvRange, YuvStandardMatrix, yuv_nv12_to_bgra,
    yuv_nv12_to_rgba, yuv_nv21_to_bgra, yuv_nv21_to_rgba,
};

/// Interleaved chroma sample order of a semi-planar YUV 4:2:0 buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UvOrder {
    /// U first (NV12, `OH_NativeBuffer_Format` YCBCR_420_SP).
    Uv = 0,
    /// V first (NV21, `OH_NativeBuffer_Format` YCRCB_420_SP).
    Vu = 1,
}

/// Packed output pixel format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RgbFormat {
    Bgra = 0,
    Rgba = 1,
}

/// YUV range + conversion matrix used to decode a buffer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ColorParams {
    pub range: YuvRange,
    pub matrix: YuvStandardMatrix,
}

/// A located semi-planar YUV 4:2:0 view; borrows memory, owns nothing.
///
/// `y`/`uv` may include row padding (`*_stride` ≥ row bytes); the conversion
/// reads only the visible pixels. Slice lengths must satisfy the minimums
/// checked by [`nv_to_rgb`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct NvView<'a> {
    pub y: &'a [u8],
    pub uv: &'a [u8],
    pub width: u32,
    pub height: u32,
    pub y_stride: u32,
    pub uv_stride: u32,
    pub order: UvOrder,
    pub color: ColorParams,
}

/// Why a conversion could not run. Validation failures are reported, never
/// panics.
#[derive(Debug)]
pub(crate) enum ConvertError {
    /// Width or height is zero.
    ZeroDimension,
    /// A stride is smaller than its row's visible byte count.
    StrideTooSmall,
    /// A plane slice is shorter than the layout requires.
    BufferTooShort,
    /// Dimensions too large for the output allocation.
    TooLarge,
    /// The `yuv` crate rejected the image.
    Yuv(YuvError),
}

impl std::fmt::Display for ConvertError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ZeroDimension => write!(f, "width or height is zero"),
            Self::StrideTooSmall => write!(f, "stride smaller than row width"),
            Self::BufferTooShort => write!(f, "plane slice too short for layout"),
            Self::TooLarge => write!(f, "dimensions too large"),
            Self::Yuv(e) => write!(f, "yuv conversion failed: {e}"),
        }
    }
}

impl std::error::Error for ConvertError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Yuv(e) => Some(e),
            _ => None,
        }
    }
}

/// Single dispatch table indexed by `[UvOrder][RgbFormat]`.
type ConvertFn = fn(
    &YuvBiPlanarImage<'_, u8>,
    &mut [u8],
    u32,
    YuvRange,
    YuvStandardMatrix,
    YuvConversionMode,
) -> Result<(), YuvError>;

const CONVERT: [[ConvertFn; 2]; 2] = [
    [yuv_nv12_to_bgra, yuv_nv12_to_rgba],
    [yuv_nv21_to_bgra, yuv_nv21_to_rgba],
];

/// Converts a semi-planar YUV 4:2:0 view to tightly packed BGRA/RGBA rows
/// (`width * 4` bytes per row). Validates the layout first; never panics on
/// malformed input. Conversion mode is fixed to `Balanced` (fixed-point,
/// ±3 tolerance vs. the exact formulas).
pub(crate) fn nv_to_rgb(v: &NvView<'_>, out: RgbFormat) -> Result<Vec<u8>, ConvertError> {
    let (w, h) = (v.width as u64, v.height as u64);
    if w == 0 || h == 0 {
        return Err(ConvertError::ZeroDimension);
    }
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let (ys, us) = (v.y_stride as u64, v.uv_stride as u64);
    if ys < w || us < 2 * cw {
        return Err(ConvertError::StrideTooSmall);
    }
    if (v.y.len() as u64) < ys * (h - 1) + w || (v.uv.len() as u64) < us * (ch - 1) + 2 * cw {
        return Err(ConvertError::BufferTooShort);
    }
    let stride = v.width.checked_mul(4).ok_or(ConvertError::TooLarge)?;
    let len = (v.width as usize)
        .checked_mul(v.height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or(ConvertError::TooLarge)?;
    let image = YuvBiPlanarImage {
        y_plane: v.y,
        uv_plane: v.uv,
        width: v.width,
        height: v.height,
        y_stride: v.y_stride,
        uv_stride: v.uv_stride,
    };
    let mut data = vec![0u8; len];
    CONVERT[v.order as usize][out as usize](
        &image,
        &mut data,
        stride,
        v.color.range,
        v.color.matrix,
        YuvConversionMode::Balanced,
    )
    .map_err(ConvertError::Yuv)?;
    Ok(data)
}

/// Colorimetry fallback when the buffer carries no usable colorspace tag
/// (untagged content, or a tag the platform reports as unsupported):
/// limited range, BT.709 for HD-sized frames (height ≥ 720), BT.601
/// otherwise — the conventional broadcast/SD split. Note that some
/// platforms tag untagged h264/h265 as BT.709 limited at *any* height, so
/// this fallback mainly serves codecs whose tag is unreadable (e.g. WebM).
pub(crate) fn fallback_color(height: u32) -> ColorParams {
    ColorParams {
        range: YuvRange::Limited,
        matrix: if height >= 720 {
            YuvStandardMatrix::Bt709
        } else {
            YuvStandardMatrix::Bt601
        },
    }
}

/// Maps a raw `OH_NativeBuffer_ColorSpace` value to conversion parameters.
/// Returns `(params, hdr)`; `hdr` marks BT.2020 PQ/HLG/LOG (HDR) content.
/// For those tags only the Bt2020 matrix and range are applied: the PQ/HLG
/// transfer function is NOT inverted, so HDR-coded values are treated as if
/// they carried SDR gamma. The result is a watchable but color-incorrect
/// approximation (dark/washed mid-tones, clipped highlights); the caller
/// warns once per stream.
///
/// TODO(hdr): a correct HDR→SDR conversion is not implemented yet. It needs
/// four stages after the matrix, in order: (1) inverse transfer function to
/// linear light — PQ EOTF (SMPTE ST 2084) or HLG OETF⁻¹ plus its OOTF;
/// (2) tone mapping of HDR peak luminance (PQ: up to 10 000 nits) down to
/// SDR (~100 nits), e.g. the BT.2390 EETF; (3) gamut mapping BT.2020→BT.709,
/// since out-of-gamut chroma currently clips; (4) the SDR OETF re-encode.
/// The buffer tag carries no mastering metadata (MaxCLL/MaxFALL, mastering
/// display peaks), so a tone mapper here must assume nominal peaks. Until
/// this lands, `hdr` only drives the warn in [`crate::frame_callback`].
///
/// Pure function over the raw numeric value so it is host-testable. Values
/// (ohos-window-sys `buffer_common`, API 11; LOG variants API 26):
/// 1/2 = BT601_EBU/SMPTE_C_FULL, 3 = BT709_FULL, 4/5 = BT2020_HLG/PQ_FULL,
/// 6/7 = BT601_EBU/SMPTE_C_LIMIT, 8 = BT709_LIMIT, 9/10 = BT2020_HLG/PQ_LIMIT,
/// 32/33 = BT2020_LOG_FULL/LIMIT. Everything else (NONE, sRGB/P3, unknown)
/// falls back to [`fallback_color`].
pub(crate) fn map_colorspace(raw: u32, height: u32) -> (ColorParams, bool) {
    let limited = |matrix| ColorParams {
        range: YuvRange::Limited,
        matrix,
    };
    let full = |matrix| ColorParams {
        range: YuvRange::Full,
        matrix,
    };
    match raw {
        6 | 7 => (limited(YuvStandardMatrix::Bt601), false),
        1 | 2 => (full(YuvStandardMatrix::Bt601), false),
        8 => (limited(YuvStandardMatrix::Bt709), false),
        3 => (full(YuvStandardMatrix::Bt709), false),
        9 | 10 | 33 => (limited(YuvStandardMatrix::Bt2020), true),
        4 | 5 | 32 => (full(YuvStandardMatrix::Bt2020), true),
        _ => (fallback_color(height), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthetic uniform-color NV12 buffer with optional row padding.
    fn synth(w: u32, h: u32, ys: u32, us: u32, y: u8, u: u8, v: u8, pad: u8) -> (Vec<u8>, Vec<u8>) {
        let mut ybuf = vec![pad; (ys * h) as usize];
        for r in 0..h {
            for c in 0..w {
                ybuf[(r * ys + c) as usize] = y;
            }
        }
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let mut uvbuf = vec![pad; (us * ch) as usize];
        for r in 0..ch {
            for c in 0..cw {
                let i = (r * us + 2 * c) as usize;
                uvbuf[i] = u;
                uvbuf[i + 1] = v;
            }
        }
        (ybuf, uvbuf)
    }

    fn view<'a>(
        y: &'a [u8],
        uv: &'a [u8],
        w: u32,
        h: u32,
        ys: u32,
        us: u32,
        order: UvOrder,
        color: ColorParams,
    ) -> NvView<'a> {
        NvView {
            y,
            uv,
            width: w,
            height: h,
            y_stride: ys,
            uv_stride: us,
            order,
            color,
        }
    }

    /// RGB channels of pixel (x, y), honoring the output byte order.
    fn px(data: &[u8], w: u32, x: u32, y: u32, fmt: RgbFormat) -> [u8; 3] {
        let i = ((y * w + x) * 4) as usize;
        match fmt {
            RgbFormat::Bgra => [data[i + 2], data[i + 1], data[i]],
            RgbFormat::Rgba => [data[i], data[i + 1], data[i + 2]],
        }
    }

    fn assert_rgb(actual: [u8; 3], expected: [u8; 3]) {
        for k in 0..3 {
            assert!(
                (actual[k] as i16 - expected[k] as i16).abs() <= 3,
                "channel {k}: got {actual:?}, expected {expected:?} (±3)"
            );
        }
    }

    const LIM709: ColorParams = ColorParams {
        range: YuvRange::Limited,
        matrix: YuvStandardMatrix::Bt709,
    };
    const LIM601: ColorParams = ColorParams {
        range: YuvRange::Limited,
        matrix: YuvStandardMatrix::Bt601,
    };
    const FULL709: ColorParams = ColorParams {
        range: YuvRange::Full,
        matrix: YuvStandardMatrix::Bt709,
    };

    /// Spec T1 golden table: encoded (Y,U,V) → expected RGB under the
    /// *correct* colorimetry. Balanced fixed-point tolerance ±3.
    #[test]
    fn golden_table() {
        let cases: &[(u8, u8, u8, ColorParams, [u8; 3])] = &[
            (16, 128, 128, LIM709, [0, 0, 0]),
            (235, 128, 128, LIM709, [255, 255, 255]),
            (51, 109, 212, LIM709, [191, 0, 0]),
            (133, 63, 52, LIM709, [0, 191, 0]),
            (28, 212, 120, LIM709, [0, 0, 191]),
            (65, 100, 212, LIM601, [191, 0, 0]),
            (112, 72, 58, LIM601, [0, 191, 0]),
            (35, 212, 114, LIM601, [0, 0, 191]),
            (0, 128, 128, FULL709, [0, 0, 0]),
            (255, 128, 128, FULL709, [255, 255, 255]),
        ];
        let (w, h) = (16u32, 8u32);
        for &(y, u, v, color, expected) in cases {
            let (yb, uvb) = synth(w, h, w, w, y, u, v, 0xAA);
            for fmt in [RgbFormat::Bgra, RgbFormat::Rgba] {
                let data = nv_to_rgb(&view(&yb, &uvb, w, h, w, w, UvOrder::Uv, color), fmt)
                    .unwrap_or_else(|e| panic!("({y},{u},{v}) {color:?} {fmt:?}: {e}"));
                assert_eq!(data.len(), (w * h * 4) as usize);
                // Byte order: first byte is B for Bgra, R for Rgba (±3 for
                // Balanced fixed-point rounding).
                let first = if fmt == RgbFormat::Bgra {
                    expected[2]
                } else {
                    expected[0]
                };
                assert!(
                    (data[0] as i16 - first as i16).abs() <= 3,
                    "byte order: data[0]={}, expected {first} ({fmt:?})",
                    data[0]
                );
                for (x, yy) in [(0, 0), (w - 1, h - 1), (w / 2, h / 2)] {
                    assert_rgb(px(&data, w, x, yy, fmt), expected);
                }
            }
        }
    }

    /// NV21 (VU) with swapped chroma bytes decodes identically to NV12 (UV).
    #[test]
    fn vu_swap_equivalence() {
        let (w, h) = (16u32, 8u32);
        let (y, u, v) = (51u8, 109u8, 212u8);
        let (yb, uvb) = synth(w, h, w, w, y, u, v, 0);
        let (yb2, uvb2) = synth(w, h, w, w, y, v, u, 0);
        for fmt in [RgbFormat::Bgra, RgbFormat::Rgba] {
            let a = nv_to_rgb(&view(&yb, &uvb, w, h, w, w, UvOrder::Uv, LIM709), fmt).unwrap();
            let b = nv_to_rgb(&view(&yb2, &uvb2, w, h, w, w, UvOrder::Vu, LIM709), fmt).unwrap();
            assert_eq!(a, b);
        }
    }

    /// Row padding must not leak into the output, whatever its fill value.
    #[test]
    fn stride_padding_ignored() {
        let (w, h) = (16u32, 8u32);
        let (ys, us) = (w + 16, w + 24);
        let tight = {
            let (yb, uvb) = synth(w, h, w, w, 133, 63, 52, 0);
            nv_to_rgb(
                &view(&yb, &uvb, w, h, w, w, UvOrder::Uv, LIM709),
                RgbFormat::Bgra,
            )
            .unwrap()
        };
        for pad in [0x00u8, 0xAA, 0xFF] {
            let (yb, uvb) = synth(w, h, ys, us, 133, 63, 52, pad);
            let data = nv_to_rgb(
                &view(&yb, &uvb, w, h, ys, us, UvOrder::Uv, LIM709),
                RgbFormat::Bgra,
            )
            .unwrap();
            assert_eq!(data.len(), (w * h * 4) as usize);
            assert_eq!(data, tight, "padding {pad:#x} leaked into output");
        }
    }

    /// Odd dimensions: no panic, correct output length, sane color.
    #[test]
    fn odd_dimensions() {
        let (w, h) = (15u32, 7u32);
        let (ys, us) = (w, 2 * w.div_ceil(2));
        let (yb, uvb) = synth(w, h, ys, us, 16, 128, 128, 0xAA);
        for fmt in [RgbFormat::Bgra, RgbFormat::Rgba] {
            let data = nv_to_rgb(&view(&yb, &uvb, w, h, ys, us, UvOrder::Uv, LIM709), fmt).unwrap();
            assert_eq!(data.len(), (w * h * 4) as usize);
            assert_rgb(px(&data, w, 0, 0, fmt), [0, 0, 0]);
            assert_rgb(px(&data, w, w - 1, h - 1, fmt), [0, 0, 0]);
        }
    }

    /// Malformed inputs return Err, never panic.
    #[test]
    fn invalid_inputs() {
        let (yb, uvb) = synth(16, 8, 16, 16, 16, 128, 128, 0);
        let ok = view(&yb, &uvb, 16, 8, 16, 16, UvOrder::Uv, LIM709);
        assert!(nv_to_rgb(&ok, RgbFormat::Bgra).is_ok());

        let zero_w = NvView { width: 0, ..ok };
        assert!(matches!(
            nv_to_rgb(&zero_w, RgbFormat::Bgra),
            Err(ConvertError::ZeroDimension)
        ));
        let zero_h = NvView { height: 0, ..ok };
        assert!(matches!(
            nv_to_rgb(&zero_h, RgbFormat::Bgra),
            Err(ConvertError::ZeroDimension)
        ));

        let small_ys = NvView { y_stride: 15, ..ok };
        assert!(matches!(
            nv_to_rgb(&small_ys, RgbFormat::Bgra),
            Err(ConvertError::StrideTooSmall)
        ));
        let small_us = NvView {
            uv_stride: 15,
            ..ok
        };
        assert!(matches!(
            nv_to_rgb(&small_us, RgbFormat::Bgra),
            Err(ConvertError::StrideTooSmall)
        ));

        let short_y = NvView {
            y: &yb[..16 * 7],
            ..ok
        };
        assert!(matches!(
            nv_to_rgb(&short_y, RgbFormat::Bgra),
            Err(ConvertError::BufferTooShort)
        ));
        let short_uv = NvView {
            uv: &uvb[..16 * 3],
            ..ok
        };
        assert!(matches!(
            nv_to_rgb(&short_uv, RgbFormat::Bgra),
            Err(ConvertError::BufferTooShort)
        ));
        let empty_y = NvView { y: &[], ..ok };
        assert!(matches!(
            nv_to_rgb(&empty_y, RgbFormat::Bgra),
            Err(ConvertError::BufferTooShort)
        ));
    }

    #[test]
    fn fallback_height_split() {
        assert_eq!(
            fallback_color(719),
            ColorParams {
                range: YuvRange::Limited,
                matrix: YuvStandardMatrix::Bt601
            }
        );
        assert_eq!(
            fallback_color(720),
            ColorParams {
                range: YuvRange::Limited,
                matrix: YuvStandardMatrix::Bt709
            }
        );
        assert_eq!(fallback_color(0).matrix, YuvStandardMatrix::Bt601);
        assert_eq!(fallback_color(1080).matrix, YuvStandardMatrix::Bt709);
    }

    #[test]
    fn colorspace_mapping() {
        let lim = |m| {
            (
                ColorParams {
                    range: YuvRange::Limited,
                    matrix: m,
                },
                false,
            )
        };
        let full = |m| {
            (
                ColorParams {
                    range: YuvRange::Full,
                    matrix: m,
                },
                false,
            )
        };
        let hdr_lim = (
            ColorParams {
                range: YuvRange::Limited,
                matrix: YuvStandardMatrix::Bt2020,
            },
            true,
        );
        let hdr_full = (
            ColorParams {
                range: YuvRange::Full,
                matrix: YuvStandardMatrix::Bt2020,
            },
            true,
        );
        // BT601_EBU_LIMIT / BT601_SMPTE_C_LIMIT
        assert_eq!(map_colorspace(6, 480), lim(YuvStandardMatrix::Bt601));
        assert_eq!(map_colorspace(7, 480), lim(YuvStandardMatrix::Bt601));
        // BT601_EBU_FULL / BT601_SMPTE_C_FULL
        assert_eq!(map_colorspace(1, 480), full(YuvStandardMatrix::Bt601));
        assert_eq!(map_colorspace(2, 480), full(YuvStandardMatrix::Bt601));
        // BT709_LIMIT / BT709_FULL
        assert_eq!(map_colorspace(8, 720), lim(YuvStandardMatrix::Bt709));
        assert_eq!(map_colorspace(3, 720), full(YuvStandardMatrix::Bt709));
        // BT2020 HLG/PQ/LOG LIMIT and FULL carry the HDR flag.
        for raw in [9, 10, 33] {
            assert_eq!(map_colorspace(raw, 1080), hdr_lim);
        }
        for raw in [4, 5, 32] {
            assert_eq!(map_colorspace(raw, 1080), hdr_full);
        }
        // NONE, untagged/unknown, and non-YUV spaces fall back by height.
        for raw in [0, 11, 16, 999] {
            assert_eq!(map_colorspace(raw, 480), (fallback_color(480), false));
            assert_eq!(map_colorspace(raw, 720), (fallback_color(720), false));
        }
    }
}
