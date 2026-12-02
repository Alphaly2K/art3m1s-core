//! Backend-neutral rendering API shared by Art3m1s core and engine adapters.
//!
//! This initial crate contains the DrawList, texture, post-process and shader
//! contracts only. Concrete GL/Metal/Vulkan backends are migrated separately.

#[cfg(feature = "artemis-frame")]
pub mod artemis;
pub mod backend;
pub mod draw;
#[cfg(feature = "emote")]
pub mod emote;
pub mod external;
pub mod hlsl;
pub mod host;
pub mod naming;
pub mod post_process;
pub mod shader;
pub mod types;

pub use backend::{
    AssetSource, FrameCapture, GpuBackend, GpuProfileStats, RenderRegion, Yuv420pPlanes,
};
pub use draw::{
    BlendMode, ClipRect, ColorFilter, DrawCommand, DrawCommandKey, DrawList, DrawMesh,
    LayerCommandKind, LayerDrawSource, LayerShaderGroupKind, NativeEmoteMaterial, ShaderEffect,
    ShaderGroup, ShaderGroupKey, StencilMetadata, TextureId, TextureInfo, TextureOrigin,
    TextureProvider,
};
pub use external::{
    ExternalImage, ExternalImageKind, ExternalTextureHandle, FrameTargetHandle, GpuSyncKind,
    GpuSyncToken, ResourceOwnership, VideoImportCapability, VideoSurfaceHandle,
};
pub use post_process::{
    PostProcessContext, PostProcessPass, PostProcessPipeline, RenderDimensions,
    RenderQualityPreset, SceneTarget, UpscaleConfig, UpscaleMode,
};
pub use shader::{
    ALPHA_MASK_SHADER, GROUP_COMPOSITE_SHADER, RULE_TRANS_SHADER, SPRITE_MONOCHROME_SHADER,
    SPRITE_MOSAIC_SHADER, SPRITE_NEAREST_SHADER, SPRITE_OLD_MOVIE_SHADER, SPRITE_PIXEL_COPY_SHADER,
    SPRITE_RESAMPLE_SHADER, SPRITE_RULE_REVEAL_SHADER, SPRITE_SHADER,
};
pub use types::{
    BackendCapabilities, BackendInfo, BackendKind, BackendStability, Extent2D, FrameTarget,
    NativeSurface, NativeSurfaceKind, PipelineId, RenderTarget, RenderTargetDesc, RenderTargetId,
    TextureData, TextureDesc, TextureFormat, TextureUpdate, TextureUsage,
};
