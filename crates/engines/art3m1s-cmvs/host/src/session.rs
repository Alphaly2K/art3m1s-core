// SPDX-License-Identifier: MPL-2.0

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use art3m1s_cmvs::Projection;
use art3m1s_cmvs::cmvs_core::format::system_save::ProfileSystemSave;
use art3m1s_cmvs::cmvs_core::host::platform::{
    FontDialogResult, MessageDialogRequest, MessageDialogResult, PlatformBackend, PlatformRequest,
    TextDialogRequest, TextDialogResult,
};
use art3m1s_cmvs::cmvs_core::render::raster::RgbaImage;
use art3m1s_cmvs::cmvs_core::runtime::{FrameBudget, FrameOutcome, RuntimeEvent, SaveStorage};
use art3m1s_cmvs::cmvs_font::font::FontRenderer;
use art3m1s_cmvs::cmvs_host::{
    EncodingPolicy, GameBootstrap, HostBackend, HostSession, SessionConfig, default_host_fs,
};
use art3m1s_render::backend::metal::MetalBackend;
use art3m1s_render::host::FrameTextures;
use art3m1s_render::{Extent2D, FrameTarget, GpuBackend, NativeSurface, NativeSurfaceKind};
use cmvs_audio::{HostAudioControl, NativeAudio};

use crate::input::HostInput;

const VM_STEP_BUDGET: usize = 200_000;
const SYSTEM_FONT_PATHS: [&str; 4] = [
    "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc",
    "/System/Library/Fonts/Hiragino Sans GB.ttc",
    "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
    "/System/Library/Fonts/Helvetica.ttc",
];

fn load_system_font() -> Result<FontRenderer, String> {
    let mut primary = None;
    for path in SYSTEM_FONT_PATHS {
        let Ok(bytes) = fs::read(path) else {
            continue;
        };
        if let Some(font) = primary.as_ref() {
            let _ = FontRenderer::add_fallback(font, bytes, 0);
        } else if let Ok(font) = FontRenderer::from_bytes(bytes, 0) {
            primary = Some(font);
        }
    }
    primary.ok_or_else(|| "no readable system font available".into())
}

struct TickBackend<'a> {
    backend: &'a mut HostBackend,
    gpu: &'a mut MetalBackend,
    extent: Extent2D,
    rendered: bool,
}

impl PlatformBackend for TickBackend<'_> {
    fn select_fullscreen_monitor(
        &mut self,
        mode: u32,
    ) -> Result<bool, Box<dyn Error + Send + Sync>> {
        self.backend.select_fullscreen_monitor(mode)
    }

    fn display_count(&self) -> Result<u32, Box<dyn Error + Send + Sync>> {
        self.backend.display_count()
    }

    fn logical_size(&self) -> [u32; 2] {
        self.backend.logical_size()
    }

    fn read_device_frame(&mut self) -> Result<RgbaImage, Box<dyn Error + Send + Sync>> {
        if !self.rendered {
            return self.backend.read_device_frame();
        }
        self.gpu.begin_access();
        let readback = self.gpu.readback_owned(FrameTarget::Main, self.extent);
        self.gpu.end_access();
        let rgba = readback?;
        Ok(RgbaImage::new(self.extent.width, self.extent.height, rgba)?)
    }

    fn window_size(&self) -> Result<[u32; 2], Box<dyn Error + Send + Sync>> {
        self.backend.window_size()
    }

    fn windowed_size(&self) -> Result<[u32; 2], Box<dyn Error + Send + Sync>> {
        self.backend.windowed_size()
    }

    fn fullscreen(&self) -> Result<bool, Box<dyn Error + Send + Sync>> {
        self.backend.fullscreen()
    }

    fn pixel_shader_major(&self) -> Result<u8, Box<dyn Error + Send + Sync>> {
        self.backend.pixel_shader_major()
    }

    fn render_mode(&self) -> Result<u32, Box<dyn Error + Send + Sync>> {
        self.backend.render_mode()
    }

    fn resizable(&self) -> Result<bool, Box<dyn Error + Send + Sync>> {
        self.backend.resizable()
    }

    fn stretch_filter_supported(&self) -> Result<bool, Box<dyn Error + Send + Sync>> {
        self.backend.stretch_filter_supported()
    }

    fn linear_stretch_supported(&self) -> Result<bool, Box<dyn Error + Send + Sync>> {
        self.backend.linear_stretch_supported()
    }

    fn poll_font_dialog(
        &mut self,
        current: &[u8],
    ) -> Result<FontDialogResult, Box<dyn Error + Send + Sync>> {
        self.backend.poll_font_dialog(current)
    }

    fn poll_text_dialog(
        &mut self,
        request: &TextDialogRequest,
    ) -> Result<TextDialogResult, Box<dyn Error + Send + Sync>> {
        self.backend.poll_text_dialog(request)
    }

    fn cancel_text_dialog(&mut self) {
        self.backend.cancel_text_dialog();
    }

    fn poll_message_dialog(
        &mut self,
        request: &MessageDialogRequest,
    ) -> Result<MessageDialogResult, Box<dyn Error + Send + Sync>> {
        self.backend.poll_message_dialog(request)
    }

    fn aspect_mode(&self) -> Result<u32, Box<dyn Error + Send + Sync>> {
        self.backend.aspect_mode()
    }

    fn aspect_scaling(&self) -> Result<bool, Box<dyn Error + Send + Sync>> {
        self.backend.aspect_scaling()
    }

    fn apply(&mut self, request: &PlatformRequest) -> Result<(), Box<dyn Error + Send + Sync>> {
        self.backend.apply(request)
    }
}

pub(crate) struct Session {
    host: HostSession,
    backend: HostBackend,
    audio_control: Option<HostAudioControl>,
    gpu: MetalBackend,
    textures: FrameTextures,
    projection: Projection,
    input: HostInput,
    pub extent: Extent2D,
    paused: bool,
    rendered: bool,
}

impl Session {
    pub fn open(root: PathBuf, saves: PathBuf, profile: Option<String>) -> Result<Self, String> {
        let fs = default_host_fs();
        let root = fs.canonicalize(&root).map_err(|error| error.to_string())?;
        let profile = profile.filter(|id| !id.is_empty());
        let bootstrap = GameBootstrap::load(
            fs.clone(),
            Path::new(&root),
            profile.as_deref(),
            EncodingPolicy::AutoDefaultShiftJis,
        )
        .map_err(|error| error.to_string())?;
        let profile_save = ProfileSystemSave::open_with_fs(&saves, &root, fs)
            .map_err(|error| error.to_string())?;
        let font_dir = profile_save.directory().to_path_buf();
        let font = load_system_font()?;
        let config = SessionConfig {
            profile_id: profile,
            saves: SaveStorage::Profile(profile_save),
            user_font_dir: Some(font_dir),
            host_capture: true,
            decode_cmv_frames: true,
            record_text: true,
            ..SessionConfig::default()
        };
        let mut host = bootstrap
            .into_session(font, config)
            .map_err(|error| error.to_string())?;

        let audio_control = match NativeAudio::new(&root) {
            Ok(audio) => {
                let control = audio.host_control();
                if host.runtime.set_audio_backend(Box::new(audio)).is_ok() {
                    Some(control)
                } else {
                    None
                }
            }
            Err(_) => None,
        };

        let [width, height] = host.runtime.screen_size();
        let extent = Extent2D::new(width, height);
        let mut backend = HostBackend::new([width, height]);
        backend.encoding = host.encoding;
        let gpu = MetalBackend::new(width, height)?;
        Ok(Self {
            host,
            backend,
            audio_control,
            gpu,
            textures: FrameTextures::default(),
            projection: Projection::default(),
            input: HostInput::default(),
            extent,
            paused: false,
            rendered: false,
        })
    }

    pub fn tick(&mut self, delta_ms: u32) -> Result<i32, String> {
        if self.paused {
            return Ok(0);
        }

        let Session {
            host,
            backend,
            audio_control: _,
            gpu,
            textures,
            projection,
            input,
            extent,
            paused: _,
            rendered,
        } = self;

        let HostSession {
            runtime,
            font: _,
            bindings,
            input: cmvs_input,
            driver,
            encoding: _,
        } = host;

        driver.sample_input(runtime.input_mut(), |action_input| {
            input.sample(cmvs_input, bindings, action_input);
        });
        driver.latch_delta(delta_ms);

        let mut tick_backend = TickBackend {
            backend,
            gpu,
            extent: *extent,
            rendered: *rendered,
        };
        let mut budget = FrameBudget::steps(VM_STEP_BUDGET);
        let outcome = driver
            .run_slice_batched(runtime, &mut budget, |rt, max_steps| {
                let (used, event) = rt.tick_batch(max_steps, &mut tick_backend);
                if let Ok(RuntimeEvent::MainEnteredWithoutSnapshot) = event {
                    return (used, Ok(RuntimeEvent::Progress));
                }
                (used, event)
            })
            .map_err(|error| error.to_string())?;

        match outcome {
            FrameOutcome::Stopped(RuntimeEvent::Quit) => {
                let _ = runtime.save_preferences(backend.preferences());
                return Ok(2);
            }
            FrameOutcome::Stopped(other) => {
                return Err(format!("CMVS stopped: {other:?}"));
            }
            FrameOutcome::Inactive => {
                runtime
                    .poll_audio_output()
                    .map_err(|error| error.to_string())?;
                return Ok(0);
            }
            FrameOutcome::BudgetExhausted => {
                return Ok(0);
            }
            FrameOutcome::Yield => {}
        }

        if let Some(point) = runtime.input_mut().take_warp() {
            cmvs_input.set_pointer(point[0], point[1]);
        }

        driver
            .finish_frame(runtime, delta_ms)
            .map_err(|error| error.to_string())?;
        runtime
            .poll_audio_output()
            .map_err(|error| error.to_string())?;

        let stage = runtime.screen_size();
        let new_extent = Extent2D::new(stage[0], stage[1]);
        if new_extent != *extent {
            gpu.begin_access();
            gpu.clear_native_surface();
            let resized = gpu.resize(new_extent);
            gpu.end_access();
            resized?;
            *extent = new_extent;
            backend.size = stage;
            *rendered = false;
        }

        let linear = backend.render != 0;
        host.with_gpu_target::<(), Box<dyn Error + Send + Sync>>(linear, |target| {
            let scene_frame = projection.project(target)?;
            gpu.begin_access();
            let submitted = textures.submit(gpu, scene_frame, false);
            gpu.end_access();
            submitted?;
            Ok(())
        })
        .map_err(|error| error.to_string())?;
        *rendered = true;

        if host.runtime.capture_due() {
            gpu.begin_access();
            let readback = gpu.readback_owned(FrameTarget::Main, *extent);
            gpu.end_access();
            let rgba = readback?;
            let image = RgbaImage::new(extent.width, extent.height, rgba)
                .map_err(|error| error.to_string())?;
            host.runtime
                .supply_capture(image)
                .map_err(|error| error.to_string())?;
        }

        Ok(1)
    }

    pub fn pause(&mut self, paused: bool) -> Result<(), String> {
        if self.paused != paused {
            self.paused = paused;
            if paused {
                self.input.cancel(&mut self.host.input);
                self.host.driver.suspend();
            }
            if let Some(control) = &self.audio_control {
                control.set_active(!paused);
            }
        }
        Ok(())
    }

    pub fn input(
        &mut self,
        kind: u32,
        code: i32,
        x: f32,
        y: f32,
        value: f32,
    ) -> Result<(), String> {
        if self.paused && kind != 7 {
            return Ok(());
        }
        self.input
            .apply(&mut self.host.input, kind, x, y, code, value)
    }

    pub fn attach(&mut self, address: usize, width: u32, height: u32) -> Result<(), String> {
        if address == 0 || Extent2D::new(width, height) != self.extent {
            return Err("shared surface must match the CMVS stage".into());
        }
        self.gpu.begin_access();
        let attached = self.gpu.set_native_surface(NativeSurface {
            kind: NativeSurfaceKind::AppleIoSurface,
            handle: std::ptr::with_exposed_provenance_mut(address),
            extent: self.extent,
        });
        self.gpu.end_access();
        attached
    }

    pub fn detach(&mut self) {
        self.gpu.begin_access();
        self.gpu.clear_native_surface();
        self.gpu.end_access();
    }

    pub fn present(&mut self) -> Result<(), String> {
        if !self.rendered {
            return Err("no frame has been drawn".into());
        }
        self.gpu.begin_access();
        let presented = self.gpu.present(None);
        self.gpu.end_access();
        presented
    }

    pub fn read_rgba(&mut self, length: usize) -> Result<Vec<u8>, String> {
        if !self.rendered {
            return Err("no frame has been drawn".into());
        }
        if length < self.extent.rgba8_len().ok_or("frame size overflow")? {
            return Err("pixel buffer is too small".into());
        }
        self.gpu.begin_access();
        let readback = self.gpu.readback_owned(FrameTarget::Main, self.extent);
        self.gpu.end_access();
        readback
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(control) = &self.audio_control {
            control.set_active(false);
        }
        let _ = self
            .host
            .runtime
            .save_preferences(self.backend.preferences());
        self.detach();
    }
}
