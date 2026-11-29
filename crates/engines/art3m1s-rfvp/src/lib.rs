//! RFVP integration boundary for Art3m1s.
//!
//! The base crate provides backend-neutral RFVP command types and conversion
//! into the Art3m1s draw list. Optional features add the dependency on the
//! RFVP fork and the host runtime that drives it. The crate never depends on
//! `art3m1s-core`.

pub mod commands;
#[cfg(feature = "host-runtime")]
pub mod ffi_v2;
#[cfg(feature = "host-runtime")]
pub mod host_runtime;
#[cfg(feature = "host-runtime")]
pub mod profiler;
pub mod protocol;
#[cfg(feature = "rfvp-fork")]
pub mod rfvp_bridge;
#[cfg(feature = "rfvp-fork")]
pub mod runtime;
pub mod textures;

pub use commands::{AdaptedFrame, AdapterError, DrawListAdapter};
#[cfg(feature = "host-runtime")]
pub use host_runtime::{
    RfvpAudioSampleFormat, RfvpEncodedAudioKind, RfvpFrameRuntime, RfvpHostAudioCommand,
    RfvpHostAudioCommandKind, RfvpHostEvent, RfvpHostInputEvent, RfvpHostRuntime,
    RfvpHostRuntimeError, RfvpNls, RfvpPointerButton, RfvpReplayError, RfvpReplayFrame,
    RfvpTouchPhase,
};
#[cfg(feature = "host-runtime")]
pub use profiler::RfvpProfiler;
pub use protocol::{
    ColorRgba, CommandBlendMode, DrawGlyphCmd, DrawImageCmd, DrawSolidCmd, HitProxy, HitProxyTable,
    PrimId, RectI16, RenderCommand, RenderFrame, Rgba8, TextureHandle, Vertex2D,
};
#[cfg(feature = "rfvp-fork")]
pub use runtime::{ExternalRenderer, ExternalRendererError, RfvpRenderResult};
pub use textures::TextureBindings;

#[cfg(feature = "host-runtime")]
pub fn decode_cover_texture(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    use rfvp::subsystem::resources::texture::NvsgTexture;
    let word = |offset| {
        bytes
            .get(offset..offset + 4)
            .and_then(|word| word.try_into().ok())
            .map(u32::from_le_bytes)
    };
    if word(4)? > 64 * 1024 * 1024 || word(8)? as usize > bytes.len().checked_sub(12)? {
        return None;
    }
    let dimension = |offset| {
        bytes
            .get(offset..offset + 2)
            .and_then(|word| word.try_into().ok())
            .map(u16::from_le_bytes)
            .map(usize::from)
    };
    let area = dimension(20)?.checked_mul(dimension(22)?)?;
    if area == 0 || area > 16 * 1024 * 1024 || word(32)? > 1_024 {
        return None;
    }
    let mut texture = NvsgTexture::new("");
    texture.read_texture(bytes, |_| true).ok()?;
    let rgba = texture.get_texture(0).ok()?.to_rgba8();
    Some((rgba.width(), rgba.height(), rgba.into_raw()))
}
