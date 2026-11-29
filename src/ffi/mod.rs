//! Versioned C interfaces for Artemis and the other engine adapters.

mod artemis;
mod engines;
mod support;

pub use artemis::*;
#[cfg(feature = "krkr-engine")]
pub use engines::krkr as krkr_api;
#[cfg(feature = "rfvp-engine")]
pub use engines::rfvp as rfvp_api;
#[cfg(feature = "sena-engine")]
pub use engines::sena as sena_api;
#[cfg(feature = "siglus-engine")]
pub use engines::siglus as siglus_api;
