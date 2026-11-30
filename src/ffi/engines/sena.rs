//! Native device integration for the Sena v1 table.

use std::ffi::c_void;

pub use art3m1s_sena::abi::SenaApi;
use art3m1s_sena::abi::{self, AudioOutput};

use crate::backend::{BackendSelection, create_backend};
use crate::ffi::support::pcm_output::Output;

impl AudioOutput for Output {
    fn capacity(&self) -> usize {
        Output::capacity(self)
    }

    fn append(&self, samples: &[f32]) {
        Output::append(self, samples);
    }

    fn suspend(&self, suspended: bool) {
        Output::suspend(self, suspended);
    }
}

extern "C" fn device_audio(id: u64, action: u32) -> i32 {
    abi::device_audio(id, action, || Ok(Box::new(Output::start()?)))
}

unsafe extern "C" fn set_surface(
    id: u64,
    kind: i32,
    handle: *mut c_void,
    width: u32,
    height: u32,
) -> i32 {
    unsafe {
        abi::set_surface(id, kind, handle, width, height, |width, height| {
            create_backend(BackendSelection::PlatformDefault, width, height)
        })
    }
}

static API: SenaApi = SenaApi::new(device_audio, set_surface);

#[unsafe(no_mangle)]
pub extern "C" fn art3m1s_sena_get_api_v1() -> *const SenaApi {
    &API
}
