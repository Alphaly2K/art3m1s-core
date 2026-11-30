use std::ffi::{c_char, c_void};

/// # Safety
/// `label` is null or points to a readable NUL-terminated encoding label.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn art3m1s_katze_model_host_v0(label: *const c_char) -> *const c_void {
    unsafe { art3m1s_katze::create_model_host(label) }
}

/// # Safety
/// `callbacks` is null or a live table from `art3m1s_katze_model_host_v0`.
/// Release it after destroying the runtime session.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn art3m1s_katze_model_host_destroy_v0(callbacks: *const c_void) {
    unsafe { art3m1s_katze::destroy_model_host(callbacks) }
}
