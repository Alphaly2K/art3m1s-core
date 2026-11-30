use art3m1s_native_render::projected_host::{ProjectedHostV1, projected_host_v1};

#[unsafe(no_mangle)]
pub extern "C" fn art3m1s_projected_host_v1() -> *const ProjectedHostV1 {
    projected_host_v1()
}
