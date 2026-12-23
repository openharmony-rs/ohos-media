//! Safe abstractions for the OpenHarmony AVCodec Kit.
//!
//! Currently provides [`codecs`], a container/codec support registry used to
//! answer `canPlayType`-style queries. The raw AVCodec C-APIs (capability
//! queries via `OH_AVCodec_GetCapability`, `AVSource`/`AVDemuxer`, hardware
//! `VideoDecoder`/`VideoEncoder`) will be wrapped here as the media pipeline
//! grows.

pub mod codecs;
