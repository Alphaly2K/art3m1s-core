use art3m1s_render::host::FrameTextures;
use art3m1s_render::{Extent2D, GpuBackend, NativeSurface};
use pal_vm::scene::FrameScene;

use crate::scene::frame;

pub(super) struct Presenter {
    gpu: Box<dyn GpuBackend>,
    textures: FrameTextures,
    extent: Extent2D,
}

impl Presenter {
    pub(super) fn new(
        scene: &FrameScene,
        surface: NativeSurface,
        create_backend: impl FnOnce(u32, u32) -> Result<Box<dyn GpuBackend>, String>,
    ) -> Result<Self, String> {
        let extent = Extent2D::new(scene.logical_width, scene.logical_height);
        let mut gpu = create_backend(extent.width, extent.height)?;
        gpu.set_native_surface(surface)?;
        Ok(Self {
            gpu,
            textures: FrameTextures::default(),
            extent,
        })
    }

    pub(super) fn present(&mut self, scene: &FrameScene) -> Result<(), String> {
        self.gpu.begin_access();
        let result = self.draw(scene);
        self.gpu.end_access();
        result
    }

    fn draw(&mut self, scene: &FrameScene) -> Result<(), String> {
        let extent = Extent2D::new(scene.logical_width, scene.logical_height);
        if self.extent != extent {
            self.gpu.resize(extent)?;
            self.extent = extent;
        }
        self.textures
            .submit(self.gpu.as_mut(), frame(scene), true)?;
        Ok(())
    }
}
