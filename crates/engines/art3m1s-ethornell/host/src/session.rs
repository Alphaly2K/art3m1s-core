// SPDX-License-Identifier: MPL-2.0

use std::path::PathBuf;
use std::sync::Arc;

use art3m1s_ethornell::{FontProvider, HostConfig, HostRuntime, Projection, TextRasterizer};

use crate::files::{GameFiles, Saves};
use art3m1s_render::backend::metal::MetalBackend;
use art3m1s_render::host::FrameTextures;
use art3m1s_render::{Extent2D, FrameTarget, GpuBackend, NativeSurface, NativeSurfaceKind};

pub(crate) struct Session {
    runtime: HostRuntime,
    text: TextRasterizer,
    gpu: MetalBackend,
    textures: FrameTextures,
    projection: Projection,
    pub extent: Extent2D,
    now_ns: u64,
    paused: bool,
    fresh_clock: bool,
    rendered: bool,
}

impl Session {
    pub fn open(root: PathBuf, saves: PathBuf) -> Result<Self, String> {
        let resources = Arc::new(GameFiles::mount(&root).map_err(|error| error.to_string())?);
        let store = Arc::new(Saves::mount(&saves).map_err(|error| error.to_string())?);
        let user_files = store.load().map_err(|error| error.to_string())?;
        let runtime = HostRuntime::create_external_with_io(
            HostConfig {
                resource_root: "/bgi-resource".into(),
                user_root: "/bgi-user".into(),
                font_path: None,
                font_data: None,
                font_face_index: 0,
                gbk: false,
                backend: 0,
                strict: false,
                trace: false,
                silent: false,
            },
            resources,
            store,
            user_files,
            |required| FontProvider::load_system_for_text_preferring(&["ＭＳ ゴシック"], required),
        )
        .map_err(|error| error.to_string())?;
        let (width, height) = runtime.stage_size();
        let text = runtime.text_rasterizer();
        Ok(Self {
            runtime,
            text,
            gpu: MetalBackend::new(width, height)?,
            textures: FrameTextures::default(),
            projection: Projection::default(),
            extent: Extent2D::new(width, height),
            now_ns: 0,
            paused: false,
            fresh_clock: true,
            rendered: false,
        })
    }

    pub fn tick(&mut self, delta_ms: u32) -> Result<i32, String> {
        if self.paused {
            return Ok(0);
        }
        if !std::mem::take(&mut self.fresh_clock) {
            self.now_ns = self.now_ns.saturating_add(u64::from(delta_ms) * 1_000_000);
        }
        self.runtime
            .step(self.now_ns)
            .map_err(|error| error.to_string())?;
        while let Some(event) = self.runtime.poll_event() {
            match event.kind {
                1 if event.code != 0 => crate::report_error(&event.text),
                2 | 5 => return Err(format!("unsupported game request: {}", event.text)),
                _ => {}
            }
        }
        if self.runtime.is_closed() {
            return Ok(2);
        }
        let Some(frame) = self
            .runtime
            .take_frame()
            .map_err(|error| error.to_string())?
        else {
            return Ok(0);
        };
        let extent = Extent2D::new(frame.width, frame.height);
        if extent != self.extent {
            self.gpu.clear_native_surface();
            self.gpu.resize(extent)?;
            self.extent = extent;
            self.rendered = false;
        }
        let text = &self.text;
        let frame = self.projection.frame(&frame, |command| {
            text.rasterize(command).map_err(|error| error.to_string())
        })?;
        self.textures.submit(&mut self.gpu, frame, false)?;
        self.rendered = true;
        Ok(1)
    }

    pub fn pause(&mut self, paused: bool) -> Result<(), String> {
        if self.paused != paused {
            self.runtime
                .pause(u32::from(paused))
                .map_err(|error| error.to_string())?;
            self.paused = paused;
            self.fresh_clock = true;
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
        if !(x.is_finite() && y.is_finite() && value.is_finite()) {
            return Err("input values must be finite".into());
        }
        self.runtime
            .input(kind, x, y, code, value)
            .map_err(|error| error.to_string())
    }

    pub fn attach(&mut self, address: usize, width: u32, height: u32) -> Result<(), String> {
        if address == 0 || Extent2D::new(width, height) != self.extent {
            return Err("shared surface must match the Ethornell stage".into());
        }
        self.gpu.set_native_surface(NativeSurface {
            kind: NativeSurfaceKind::AppleIoSurface,
            handle: std::ptr::with_exposed_provenance_mut(address),
            extent: self.extent,
        })
    }

    pub fn detach(&mut self) {
        self.gpu.clear_native_surface();
    }

    pub fn present(&mut self) -> Result<(), String> {
        if !self.rendered {
            return Err("no frame has been drawn".into());
        }
        self.gpu.present(None)
    }

    pub fn read_rgba(&mut self, length: usize) -> Result<Vec<u8>, String> {
        if !self.rendered {
            return Err("no frame has been drawn".into());
        }
        if length < self.extent.rgba8_len().ok_or("frame size overflow")? {
            return Err("pixel buffer is too small".into());
        }
        self.gpu.readback_owned(FrameTarget::Main, self.extent)
    }
}
