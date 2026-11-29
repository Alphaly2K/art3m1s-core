#[cfg(all(
    feature = "katze-model-host",
    any(
        all(feature = "metal-backend", any(target_os = "macos", target_os = "ios")),
        all(
            feature = "vulkan-backend",
            any(target_os = "linux", target_os = "windows", target_os = "android")
        ),
    )
))]
mod katze;
#[cfg(feature = "krkr-engine")]
pub mod krkr;
#[cfg(feature = "rfvp-engine")]
pub mod rfvp;
#[cfg(feature = "sena-engine")]
pub mod sena;
#[cfg(feature = "siglus-engine")]
pub mod siglus;

#[cfg(all(feature = "metal-backend", target_os = "macos"))]
mod projected_host;
