# Openharmony Media Kit Wrapper

This crate provide safe wrapper around `AVPlayer` that allow end to end media
playback using OpenHarmony native API. 


## API-level compatibility

Only symbols available since API 12/13/20 are hard-linked. Newer optional
APIs are resolved at runtime with `dlopen`/`dlsym`:

- `OH_AVPlayer_SetDataSource` (API 21) — custom data sources;
  `MediaSourceBuilder::build()` returns `DataSourceUnavailable` on older
  devices.
- The playback-strategy group (API 23) — used to show the first frame during
  `prepare`; silently skipped on older devices.

This matters because OHOS musl binds eagerly: a single hard reference to a
missing symbol prevents the entire library from loading on older devices.

### Video frame conversion

`video_cpu(PixelFormat, cb)` delivers owned, tightly packed BGRA/RGBA rows.
Only NV12/NV21 decoder output is converted; other native formats are dropped
with a per-format warning. Plane locations come from `OH_NativeBuffer_MapPlanes`
when available, with a buffer-size-disambiguated fallback (tight-packed vs
32-row-aligned Y plane). Colorimetry comes from the buffer's
`OH_NativeBuffer_GetColorSpace` tag; untagged or unreadable buffers fall back
to **limited range, BT.709 at height ≥ 720, BT.601 below**. BT.2020 PQ/HLG/LOG
content uses the Bt2020 matrix without tone mapping (warned once).

The conversion math and colorspace mapping are pure Rust (`convert.rs`, no
native deps) and unit-tested on the host:

```sh
cargo test -p ohos-mediakit --lib   # runs on any host, no device needed
```

The native modules and sys dependencies are gated on `target_os = "ohos"`,
so host builds compile only the pure parts. The optional `rayon` feature
(`ohos-media = { features = ["rayon"] }`) switches `yuv` to row-parallel
conversion; it pays off at ≥ 1080p and costs a little on small frames.

## License

Apache-2.0.
