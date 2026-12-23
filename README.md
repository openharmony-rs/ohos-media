# Openharmony Media Kit Safe Wrapper (ohos-media)


The goal of this repo is to provide a safe and general wrapper around
[Openharmony Media kit](https://developer.huawei.com/consumer/en/doc/doccenter-references/api/media-api)'s -sys FFI,
that include AVCodecKit, MediaKit. Documentation and example of how to use crate can be found in code file.

## Workspace layout

We have one umbrella crate `ohos-media`, along with per -sys crate related wrapper package.

|       package           | path              | description  |
| `ohos-media-common`     | crates/common     | common datastructrue and utility shared across other package like `ErrorCode`, `Libloading::Library` etc. |
| `ohos-mediakit`         | crates/mediakit   | MediaKit Wrapper crate, provide all-in-one player API `AVPlayer` and related utility function |
| `ohos-codeckit`         | crates/avcodeckit | AVCodecKit Wrapper crate, for demux and decode manually  |

## Usage

See the crate-level documentation in `src/lib.rs` for a complete example.

## License

Apache-2.0.