//! 基于 glow 的 GLES 渲染后端。
//!
//! 这是渲染管线 draw-list 抽象的具体实现。它把每帧的
//! [`DrawList`](crate::draw::DrawList) 翻译成 GLES 绘制调用：每条
//! [`DrawCommand`](crate::draw::DrawCommand) 用一个带纹理的四边形画出，
//! 应用世界变换、不透明度、混合模式与颜色滤镜。
//!
//! ## 为什么是 GLES / ANGLE
//!
//! 着色器按 GLES (`#version 300 es`) 编写，正是 ANGLE 暴露的 API；运行在真实
//! ANGLE 上无需改动渲染代码，只需把 EGL/GLES 函数指针从 ANGLE 的
//! `libEGL`/`libGLESv2` 加载进 [`glow::Context`]。为了能在没有独立 ANGLE 库的
//! 开发机上做离屏验证，着色器的 `#version` 头是运行时可切换的（见
//! [`ShaderProfile`]）——桌面 GL Core 与 GLES 的着色器主体完全一致。
//!
//! ## 坐标
//!
//! 合成器在舞台像素坐标系里工作（原点左上、Y 向下）。渲染器通过一个正交投影把
//! 舞台坐标映射到 NDC，因此 [`DrawCommand::transform`] 可以直接当作像素空间的
//! 仿射变换使用。

use crate::backend::RenderRegion;
use crate::draw::{
    BlendMode, ClipRect, ColorFilter, DrawCommand, DrawList, ShaderGroup, TextureId, TextureInfo,
};
use glow::HasContext;
use std::cell::Cell;
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::rc::Rc;

mod backend;
mod binary_cache;
mod hlsl;
pub mod platform;
mod provider;
mod shader;
mod shader_source;

pub use backend::GlBackend;
#[cfg(all(target_os = "macos", feature = "metal"))]
pub(crate) use backend::MetalEffectDraw;
pub use provider::{GlTextureProvider, PlaceholderKind};
pub use shader::ShaderProfile;

const MAX_GLSL_PROGRAMS: usize = 256;
const MAX_GLSL_SOURCE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RenderProfile {
    pub draw_calls: u64,
    pub vertices: u64,
    pub texture_binds: u64,
    pub dynamic_mesh_uploaded_bytes: u64,
}

fn next_shader_group(
    frame: &DrawList,
    start: usize,
    end: usize,
    group_limit: usize,
) -> Option<(usize, ShaderGroup)> {
    frame
        .shader_groups
        .iter()
        .enumerate()
        .take(group_limit)
        .filter(|(_, group)| group.start == start && group.end > start && group.end <= end)
        .max_by_key(|(group_index, group)| (group.end, *group_index))
        .map(|(group_index, group)| (group_index, group.clone()))
}

fn shader_group_blend(group: &ShaderGroup) -> BlendMode {
    if group.effect.name != crate::shader::GROUP_COMPOSITE_SHADER {
        return BlendMode::PremultipliedAlpha;
    }
    let mode = group
        .effect
        .uniforms
        .get("blendMode")
        .and_then(|values| values.first())
        .copied()
        .unwrap_or(0.0) as i32;
    match mode {
        1 => BlendMode::PremultipliedAdd,
        2 => BlendMode::Screen,
        3 => BlendMode::Multiply,
        _ => BlendMode::PremultipliedAlpha,
    }
}

/// GLES 渲染器：持有 GL 程序、四边形几何与舞台尺寸。
///
/// 渲染器借用一个 [`glow::Context`]（用 `Rc` 共享，方便和
/// [`GlTextureProvider`] 共用同一上下文）。它不拥有窗口/EGL 上下文——那由宿主
/// （winit + glutin，或测试里的 CGL 离屏上下文）负责创建并设为当前。
pub struct GlRenderer {
    gl: Rc<glow::Context>,
    program: glow::Program,
    program_bindings: ProgramBindings,
    custom_programs: HashMap<String, Rc<CustomProgram>>,
    glsl_programs: HashMap<Box<[u8]>, CachedGlslProgram>,
    glsl_source_bytes: usize,
    glsl_cache_clock: u64,
    binary_cache: Option<binary_cache::Cache>,
    profile: ShaderProfile,
    white_texture: glow::Texture,
    transparent_texture: glow::Texture,
    backdrop_target: Cell<Option<GroupTarget>>,
    group_targets: Vec<GroupTarget>,
    mask_group_targets: Vec<GroupTarget>,
    vao: glow::VertexArray,
    #[allow(dead_code)]
    vbo: glow::Buffer,
    mesh_vao: glow::VertexArray,
    mesh_vbo: glow::Buffer,
    stage_width: f32,
    stage_height: f32,
    /// GL 视口的物理像素尺寸。
    ///
    /// 与 [`stage_width`]/[`stage_height`]（游戏设计分辨率，用于投影矩阵）区分开：
    /// 在 Retina/HiDPI 显示器上，窗口可绘制表面的物理像素数是逻辑尺寸乘以缩放因子，
    /// 视口必须用物理像素，否则画面只占左下角并出现拉伸/花屏。默认等于舞台尺寸。
    viewport_width: i32,
    viewport_height: i32,
    /// 上一帧临时绘制的脏区调试色。下一次渲染必须把它一并重绘，避免调试色
    /// 烘进持久 FBO 后污染后续局部帧。
    last_damage_overlay: Option<RenderRegion>,
    damage_flash_index: usize,
    profiling_enabled: Cell<bool>,
    profile_draw_calls: Cell<u64>,
    profile_vertices: Cell<u64>,
    profile_texture_binds: Cell<u64>,
    profile_dynamic_mesh_uploaded_bytes: Cell<u64>,
}

impl GlRenderer {
    /// 用给定的 GL 上下文、舞台尺寸和着色器 profile 创建渲染器。
    ///
    /// # Safety
    /// 调用方必须保证 `gl` 对应的 GL 上下文当前已被设为当前上下文，且在渲染器
    /// 存活期间有效。
    pub fn new(
        gl: Rc<glow::Context>,
        stage_width: u32,
        stage_height: u32,
        profile: ShaderProfile,
    ) -> Result<Self, String> {
        unsafe {
            let program = shader::build_program(&gl, profile)?;
            let program_bindings = ProgramBindings::new(&gl, program);
            let white_texture = create_solid_texture(&gl, [255, 255, 255, 255])?;
            let transparent_texture = create_solid_texture(&gl, [0, 0, 0, 0])?;
            let alpha_mask_program =
                shader::build_builtin_program(&gl, profile, crate::shader::ALPHA_MASK_SHADER)?;
            let mut custom_programs = HashMap::new();
            custom_programs.insert(
                crate::shader::ALPHA_MASK_SHADER.to_owned(),
                Rc::new(CustomProgram::new(&gl, alpha_mask_program, false)),
            );
            let group_composite_program =
                shader::build_builtin_program(&gl, profile, crate::shader::GROUP_COMPOSITE_SHADER)?;
            custom_programs.insert(
                crate::shader::GROUP_COMPOSITE_SHADER.to_owned(),
                Rc::new(CustomProgram::new(&gl, group_composite_program, true)),
            );
            // [trans type=2] 规则图像转场内置 shader，与 alpha-mask 同样在
            // 初始化时编译并注册到 custom_programs。
            let rule_trans_program =
                shader::build_builtin_program(&gl, profile, crate::shader::RULE_TRANS_SHADER)?;
            custom_programs.insert(
                crate::shader::RULE_TRANS_SHADER.to_owned(),
                Rc::new(CustomProgram::new(&gl, rule_trans_program, false)),
            );

            // 单位四边形，两个三角形，含纹理坐标。布局：x, y, u, v。
            // 顶点位置是 0..1 的单位方块，顶点着色器再乘以 size 与 transform。
            let vertices: [f32; 24] = [
                // pos    // uv
                0.0, 0.0, 0.0, 0.0, //
                1.0, 0.0, 1.0, 0.0, //
                1.0, 1.0, 1.0, 1.0, //
                0.0, 0.0, 0.0, 0.0, //
                1.0, 1.0, 1.0, 1.0, //
                0.0, 1.0, 0.0, 1.0, //
            ];

            let vao = gl.create_vertex_array()?;
            let vbo = gl.create_buffer()?;
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            gl.buffer_data_u8_slice(
                glow::ARRAY_BUFFER,
                bytemuck_cast(&vertices),
                glow::STATIC_DRAW,
            );
            let stride = 4 * std::mem::size_of::<f32>() as i32;
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, stride, 0);
            gl.enable_vertex_attrib_array(1);
            gl.vertex_attrib_pointer_f32(
                1,
                2,
                glow::FLOAT,
                false,
                stride,
                2 * std::mem::size_of::<f32>() as i32,
            );
            gl.bind_vertex_array(None);

            let mesh_vao = gl.create_vertex_array()?;
            let mesh_vbo = gl.create_buffer()?;
            gl.bind_vertex_array(Some(mesh_vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(mesh_vbo));
            gl.buffer_data_size(glow::ARRAY_BUFFER, 0, glow::DYNAMIC_DRAW);
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, stride, 0);
            gl.enable_vertex_attrib_array(1);
            gl.vertex_attrib_pointer_f32(
                1,
                2,
                glow::FLOAT,
                false,
                stride,
                2 * std::mem::size_of::<f32>() as i32,
            );
            gl.bind_vertex_array(None);

            let renderer = GlRenderer {
                gl: gl.clone(),
                program,
                program_bindings,
                custom_programs,
                glsl_programs: HashMap::new(),
                glsl_source_bytes: 0,
                glsl_cache_clock: 0,
                binary_cache: None,
                profile,
                white_texture,
                transparent_texture,
                backdrop_target: Cell::new(None),
                group_targets: Vec::new(),
                mask_group_targets: Vec::new(),
                vao,
                vbo,
                mesh_vao,
                mesh_vbo,
                stage_width: stage_width as f32,
                stage_height: stage_height as f32,
                // 默认视口等于舞台尺寸；HiDPI 宿主应在拿到可绘制表面后调用
                // [`set_viewport_size`] 传入物理像素尺寸。
                viewport_width: stage_width as i32,
                viewport_height: stage_height as i32,
                last_damage_overlay: None,
                damage_flash_index: 0,
                profiling_enabled: Cell::new(false),
                profile_draw_calls: Cell::new(0),
                profile_vertices: Cell::new(0),
                profile_texture_binds: Cell::new(0),
                profile_dynamic_mesh_uploaded_bytes: Cell::new(0),
            };
            Ok(renderer)
        }
    }

    /// 设置 GL 视口的物理像素尺寸（用于 HiDPI/Retina）。
    ///
    /// 投影矩阵仍按舞台设计分辨率工作，因此图层坐标无需改动；这里只调整光栅化
    /// 时映射到帧缓冲的像素范围。宿主应在创建表面后以及每次 resize 后调用。
    pub fn set_viewport_size(&mut self, width: u32, height: u32) {
        self.viewport_width = width as i32;
        self.viewport_height = height as i32;
    }

    /// 获取当前视口宽度。
    pub fn viewport_width(&self) -> u32 {
        self.viewport_width as u32
    }

    /// 获取当前视口高度。
    pub fn viewport_height(&self) -> u32 {
        self.viewport_height as u32
    }

    /// 设置舞台设计分辨率（用于投影矩阵）。
    ///
    /// 当加载不同分辨率的项目时调用，更新投影矩阵以匹配新的舞台尺寸。
    pub fn set_stage_size(&mut self, width: u32, height: u32) {
        self.stage_width = width as f32;
        self.stage_height = height as f32;
        self.last_damage_overlay = None;
    }

    pub(crate) fn set_profile_enabled(&self, enabled: bool) {
        self.profiling_enabled.set(enabled);
        let _ = self.take_profile_stats();
    }

    pub(crate) fn take_profile_stats(&self) -> RenderProfile {
        RenderProfile {
            draw_calls: self.profile_draw_calls.replace(0),
            vertices: self.profile_vertices.replace(0),
            texture_binds: self.profile_texture_binds.replace(0),
            dynamic_mesh_uploaded_bytes: self.profile_dynamic_mesh_uploaded_bytes.replace(0),
        }
    }

    fn record_draw(&self, vertices: u64, texture_binds: u64) {
        if !self.profiling_enabled.get() {
            return;
        }
        self.profile_draw_calls
            .set(self.profile_draw_calls.get().saturating_add(1));
        self.profile_vertices
            .set(self.profile_vertices.get().saturating_add(vertices));
        self.profile_texture_binds.set(
            self.profile_texture_binds
                .get()
                .saturating_add(texture_binds),
        );
    }

    /// Register one Artemis `[lyshader]` HLSL effect under its script id.
    pub fn register_hlsl_shader(&mut self, name: &str, source: &[u8]) -> Result<(), String> {
        let program = unsafe { shader::build_effect_program(&self.gl, self.profile, source)? };
        self.custom_programs.insert(
            name.into(),
            Rc::new(CustomProgram::new(&self.gl, program, false)),
        );
        Ok(())
    }

    pub fn register_glsl_shader(&mut self, name: &str, source: &[u8]) -> Result<(), String> {
        let program = self.load_glsl(source)?;
        self.custom_programs.insert(name.into(), program);
        Ok(())
    }

    fn can_cache_glsl(&self, source: &[u8]) -> bool {
        self.glsl_programs.len() < MAX_GLSL_PROGRAMS
            && source.len() <= MAX_GLSL_SOURCE_BYTES - self.glsl_source_bytes
    }

    fn load_glsl(&mut self, source: &[u8]) -> Result<Rc<CustomProgram>, String> {
        self.glsl_cache_clock += 1;
        if let Some(cached) = self.glsl_programs.get_mut(source) {
            cached.last_used = self.glsl_cache_clock;
            return Ok(Rc::clone(&cached.program));
        }
        let program = unsafe {
            shader::build_glsl_effect_program(
                &self.gl,
                self.profile,
                source,
                self.binary_cache.as_ref(),
            )?
        };
        let program = Rc::new(CustomProgram::new(&self.gl, program, true));
        if source.len() <= MAX_GLSL_SOURCE_BYTES {
            // Active bindings own their programs even after a cache entry is evicted.
            while !self.can_cache_glsl(source) {
                let oldest = self
                    .glsl_programs
                    .iter()
                    .min_by_key(|(_, cached)| cached.last_used)
                    .map(|(key, _)| key.clone())
                    .unwrap();
                self.glsl_source_bytes -= oldest.len();
                self.glsl_programs.remove(&oldest);
            }
            self.glsl_source_bytes += source.len();
            self.glsl_programs.insert(
                source.into(),
                CachedGlslProgram {
                    program: Rc::clone(&program),
                    last_used: self.glsl_cache_clock,
                },
            );
        }
        Ok(program)
    }

    fn prepare_glsl(&mut self, source: &[u8]) -> Result<(), String> {
        if !self.glsl_programs.contains_key(source) && !self.can_cache_glsl(source) {
            return Err("GLSL prewarm limit reached".into());
        }
        self.load_glsl(source).map(|_| ())
    }

    pub fn unregister_hlsl_shader(&mut self, name: &str) -> bool {
        self.custom_programs.remove(name).is_some()
    }

    /// 确保 `targets[depth]` 存在且尺寸匹配，返回其 FBO 与颜色纹理。
    /// 尺寸变化时销毁重建。
    unsafe fn ensure_target_at(
        gl: &glow::Context,
        targets: &mut Vec<GroupTarget>,
        depth: usize,
        width: i32,
        height: i32,
    ) -> Result<(glow::Framebuffer, glow::Texture), String> {
        while targets.len() <= depth {
            let (framebuffer, texture) = unsafe { platform::create_fbo_target(gl, width, height)? };
            targets.push(GroupTarget {
                framebuffer,
                texture,
                width,
                height,
            });
        }

        if targets[depth].width != width || targets[depth].height != height {
            let old = targets[depth];
            unsafe {
                gl.delete_framebuffer(old.framebuffer);
                gl.delete_texture(old.texture);
            }
            let (framebuffer, texture) = unsafe { platform::create_fbo_target(gl, width, height)? };
            targets[depth] = GroupTarget {
                framebuffer,
                texture,
                width,
                height,
            };
        }
        let target = targets[depth];
        Ok((target.framebuffer, target.texture))
    }

    unsafe fn ensure_group_target(
        &mut self,
        depth: usize,
    ) -> Result<(glow::Framebuffer, glow::Texture), String> {
        unsafe {
            Self::ensure_target_at(
                &self.gl,
                &mut self.group_targets,
                depth,
                self.stage_width as i32,
                self.stage_height as i32,
            )
        }
    }

    unsafe fn ensure_mask_group_target(
        &mut self,
        depth: usize,
    ) -> Result<(glow::Framebuffer, glow::Texture), String> {
        unsafe {
            Self::ensure_target_at(
                &self.gl,
                &mut self.mask_group_targets,
                depth,
                self.stage_width as i32,
                self.stage_height as i32,
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn render_range(
        &mut self,
        frame: &DrawList,
        mesh_ranges: &[Option<(i32, i32)>],
        mask_mesh_ranges: &[Option<(i32, i32)>],
        start: usize,
        end: usize,
        group_limit: usize,
        depth: usize,
        viewport: (i32, i32),
        top_left_target: bool,
        damage: Option<[f32; 4]>,
    ) {
        let mut index = start;
        while index < end {
            let group = next_shader_group(frame, index, end, group_limit);

            let Some((group_index, group)) = group else {
                unsafe {
                    self.draw_one(
                        &frame.commands[index],
                        mesh_ranges[index],
                        top_left_target,
                        viewport,
                        damage,
                    );
                }
                index += 1;
                continue;
            };

            let parent_framebuffer = framebuffer_from_raw(unsafe {
                self.gl.get_parameter_i32(glow::FRAMEBUFFER_BINDING)
            });
            let group_target = unsafe { self.ensure_group_target(depth) };
            let Ok((group_framebuffer, group_texture)) = group_target else {
                log::warn!(
                    "shader 组 FBO 分配失败，整组按无效果直绘: {}",
                    group_target.unwrap_err()
                );
                unsafe {
                    self.render_range(
                        frame,
                        mesh_ranges,
                        mask_mesh_ranges,
                        group.start,
                        group.end,
                        group_index,
                        depth,
                        viewport,
                        top_left_target,
                        damage,
                    );
                }
                index = group.end;
                continue;
            };
            unsafe {
                self.gl
                    .bind_framebuffer(glow::FRAMEBUFFER, Some(group_framebuffer));
                self.gl
                    .viewport(0, 0, self.stage_width as i32, self.stage_height as i32);
                // The parent pass may have a top-left damage scissor enabled.
                // Group targets use their own bottom-left projection and must
                // start from a fully transparent image; inheriting that scissor
                // leaves stale pixels in the reused offscreen target.
                self.gl.disable(glow::SCISSOR_TEST);
                self.gl.clear_color(0.0, 0.0, 0.0, 0.0);
                self.gl.clear(glow::COLOR_BUFFER_BIT);
                self.render_range(
                    frame,
                    mesh_ranges,
                    mask_mesh_ranges,
                    group.start,
                    group.end,
                    group_index,
                    depth + 1,
                    (self.stage_width as i32, self.stage_height as i32),
                    false,
                    None,
                );

                let mut effect = group.effect.clone();
                if let Some([mask_start, mask_end]) = group.mask_range
                    && let Some((mask_framebuffer, mask_texture)) = self
                        .ensure_mask_group_target(depth)
                        .map_err(|e| {
                            log::warn!("mask FBO 分配失败，该组遮罩不生效: {e}");
                        })
                        .ok()
                {
                    self.gl
                        .bind_framebuffer(glow::FRAMEBUFFER, Some(mask_framebuffer));
                    self.gl
                        .viewport(0, 0, self.stage_width as i32, self.stage_height as i32);
                    self.gl.disable(glow::SCISSOR_TEST);
                    self.gl.clear_color(0.0, 0.0, 0.0, 0.0);
                    self.gl.clear(glow::COLOR_BUFFER_BIT);
                    for (mask_index, mask_range) in mask_mesh_ranges
                        .iter()
                        .enumerate()
                        .take(mask_end)
                        .skip(mask_start)
                    {
                        self.draw_one(
                            &frame.mask_commands[mask_index],
                            *mask_range,
                            false,
                            (self.stage_width as i32, self.stage_height as i32),
                            None,
                        );
                    }
                    effect.mask_texture = Some(TextureId(mask_texture.0.get() as u64));
                }

                self.gl
                    .bind_framebuffer(glow::FRAMEBUFFER, parent_framebuffer);
                self.gl.viewport(0, 0, viewport.0, viewport.1);
                self.draw_one(
                    &DrawCommand {
                        texture: TextureId(group_texture.0.get() as u64),
                        size: TextureInfo {
                            width: self.stage_width as u32,
                            height: self.stage_height as u32,
                        },
                        transform: glam::Affine2::IDENTITY,
                        opacity: 1.0,
                        // Rendering into a transparent group target produces
                        // premultiplied RGB. Composite that target without
                        // multiplying its alpha a second time.
                        blend: shader_group_blend(&group),
                        color: ColorFilter::default(),
                        clip: ClipRect {
                            uv_offset: [0.0, 0.0],
                            uv_scale: [1.0, 1.0],
                            quad_size: [self.stage_width, self.stage_height],
                        },
                        clip_bounds: group.clip_bounds,
                        shader: Some(effect),
                        mesh: None,
                        stencil: None,
                        native_emote: None,
                    },
                    None,
                    top_left_target,
                    viewport,
                    damage,
                );
            }
            index = group.end;
        }
    }

    /// 把舞台像素坐标映射到 NDC 的正交投影（行主序 3x3，列向量约定）。
    ///
    /// 舞台：x∈[0,W] 映射到 [-1,1]，y∈[0,H] 映射到 [1,-1]（Y 翻转，原点左上）。
    /// 以 `mat3` 形式传入着色器，作用于 `(x, y, 1)`。
    fn projection(&self) -> [f32; 9] {
        let w = self.stage_width;
        let h = self.stage_height;
        // 列主序填充（glUniformMatrix3fv transpose=false 期望列主序）。
        [
            2.0 / w,
            0.0,
            0.0, // col 0
            0.0,
            -2.0 / h,
            0.0, // col 1
            -1.0,
            1.0,
            1.0, // col 2
        ]
    }

    fn texture_target_projection(&self) -> [f32; 9] {
        let w = self.stage_width;
        let h = self.stage_height;
        [
            2.0 / w,
            0.0,
            0.0, // col 0
            0.0,
            2.0 / h,
            0.0, // col 1
            -1.0,
            -1.0,
            1.0, // col 2
        ]
    }

    /// 用 alpha 预设之外的混合模式设置 GL 混合状态。
    unsafe fn set_blend(&self, blend: BlendMode) {
        let gl = &self.gl;
        unsafe {
            gl.enable(glow::BLEND);
            gl.blend_equation_separate(glow::FUNC_ADD, glow::FUNC_ADD);
            match blend {
                BlendMode::Alpha => {
                    gl.blend_func_separate(
                        glow::SRC_ALPHA,
                        glow::ONE_MINUS_SRC_ALPHA,
                        glow::ONE,
                        glow::ONE_MINUS_SRC_ALPHA,
                    );
                }
                BlendMode::PremultipliedAlpha => {
                    gl.blend_func_separate(
                        glow::ONE,
                        glow::ONE_MINUS_SRC_ALPHA,
                        glow::ONE,
                        glow::ONE_MINUS_SRC_ALPHA,
                    );
                }
                BlendMode::PremultipliedAdd => {
                    gl.blend_func(glow::ONE, glow::ONE);
                }
                BlendMode::Add => {
                    gl.blend_func(glow::SRC_ALPHA, glow::ONE);
                }
                BlendMode::Screen => {
                    gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_COLOR);
                }
                BlendMode::Multiply => {
                    gl.blend_func(glow::DST_COLOR, glow::ONE_MINUS_SRC_ALPHA);
                }
                BlendMode::NativeAdd => {
                    gl.blend_func_separate(glow::SRC_ALPHA, glow::ONE, glow::ZERO, glow::ONE);
                }
                BlendMode::NativeReverseSubtract => {
                    gl.blend_equation_separate(glow::FUNC_REVERSE_SUBTRACT, glow::FUNC_ADD);
                    gl.blend_func_separate(glow::SRC_ALPHA, glow::ONE, glow::ZERO, glow::ONE);
                }
                BlendMode::NativeMultiply => {
                    gl.blend_func_separate(
                        glow::DST_COLOR,
                        glow::ONE_MINUS_SRC_ALPHA,
                        glow::ZERO,
                        glow::ONE,
                    );
                }
                BlendMode::Opaque => {
                    gl.blend_func_separate(glow::ONE, glow::ZERO, glow::ZERO, glow::ONE);
                }
                BlendMode::Product => {
                    gl.blend_func_separate(glow::DST_COLOR, glow::ZERO, glow::ZERO, glow::ONE);
                }
                BlendMode::DestinationSquared => {
                    gl.blend_func_separate(glow::ZERO, glow::DST_COLOR, glow::ZERO, glow::ONE);
                }
                BlendMode::Minimum | BlendMode::Maximum | BlendMode::Subtract => {
                    let operation = match blend {
                        BlendMode::Minimum => glow::MIN,
                        BlendMode::Maximum => glow::MAX,
                        _ => glow::FUNC_REVERSE_SUBTRACT,
                    };
                    gl.blend_equation_separate(operation, glow::FUNC_ADD);
                    gl.blend_func_separate(glow::ONE, glow::ONE, glow::ZERO, glow::ONE);
                }
                BlendMode::NativeScreen => {
                    gl.blend_func_separate(
                        glow::ONE_MINUS_DST_COLOR,
                        glow::ONE,
                        glow::ZERO,
                        glow::ONE,
                    );
                }
            }
        }
    }

    /// 画单条命令。调用方需已 use program / bind vao / 设好投影。
    unsafe fn draw_one(
        &self,
        cmd: &DrawCommand,
        mesh_range: Option<(i32, i32)>,
        top_left_target: bool,
        viewport: (i32, i32),
        damage: Option<[f32; 4]>,
    ) {
        let gl = &self.gl;
        unsafe {
            let custom_program = cmd
                .shader
                .as_ref()
                .and_then(|effect| self.custom_programs.get(&effect.name).map(Rc::as_ref));
            let (program, bindings) = custom_program
                .map(|custom| (custom.program, &custom.bindings))
                .unwrap_or((self.program, &self.program_bindings));
            gl.use_program(Some(program));
            gl.uniform_matrix_3_f32_slice(
                bindings.projection.as_ref(),
                false,
                &if top_left_target {
                    self.projection()
                } else {
                    self.texture_target_projection()
                },
            );

            let scissor = match (cmd.clip_bounds, damage) {
                (Some(clip), Some(damage)) => match intersect_rect(clip, damage) {
                    Some(rect) => Some(rect),
                    None => return,
                },
                (Some(clip), None) => Some(clip),
                (None, Some(damage)) => Some(damage),
                (None, None) => None,
            };
            if !self.apply_scissor(scissor, top_left_target, viewport) {
                return;
            }

            self.set_blend(cmd.blend);
            self.record_draw(
                mesh_range.map_or(6, |(_, count)| count.max(0) as u64),
                if custom_program.is_some() { 4 } else { 1 },
            );

            // transform: glam::Affine2 → mat3（列主序）。
            let m = cmd.transform.matrix2;
            let t = cmd.transform.translation;
            let transform3: [f32; 9] = [
                m.x_axis.x, m.x_axis.y, 0.0, // col 0
                m.y_axis.x, m.y_axis.y, 0.0, // col 1
                t.x, t.y, 1.0, // col 2
            ];
            gl.uniform_matrix_3_f32_slice(bindings.transform.as_ref(), false, &transform3);
            let has_mesh = mesh_range.is_some();
            // Mesh positions are already in local pixels. The quad path keeps
            // using unit vertices expanded by the clipped sprite dimensions.
            gl.uniform_2_f32(
                bindings.size.as_ref(),
                if has_mesh { 1.0 } else { cmd.clip.quad_size[0] },
                if has_mesh { 1.0 } else { cmd.clip.quad_size[1] },
            );
            gl.uniform_2_f32(
                bindings.stage_size.as_ref(),
                self.stage_width,
                self.stage_height,
            );
            // UV 重映射：把 0..1 的顶点 UV 映射到裁剪子区域。
            gl.uniform_2_f32(
                bindings.uv_offset.as_ref(),
                cmd.clip.uv_offset[0],
                cmd.clip.uv_offset[1],
            );
            gl.uniform_2_f32(
                bindings.uv_scale.as_ref(),
                cmd.clip.uv_scale[0],
                cmd.clip.uv_scale[1],
            );
            gl.uniform_4_f32_slice(
                bindings.sample_rect.as_ref(),
                &crate::shader::sprite_sample_rect(cmd),
            );
            gl.uniform_1_f32(bindings.opacity.as_ref(), cmd.opacity);
            let c = cmd.color;
            gl.uniform_3_f32(
                bindings.multiply.as_ref(),
                c.multiply[0],
                c.multiply[1],
                c.multiply[2],
            );
            gl.uniform_1_i32(bindings.grayscale.as_ref(), c.grayscale as i32);
            gl.uniform_1_i32(bindings.negative.as_ref(), c.negative as i32);
            gl.uniform_1_i32(
                bindings.emote_enabled.as_ref(),
                cmd.native_emote.is_some() as i32,
            );
            if let Some(material) = cmd.native_emote {
                let uv = material.uv_rect;
                gl.uniform_4_f32(bindings.emote_uv_rect.as_ref(), uv[0], uv[1], uv[2], uv[3]);
                for (location, color) in [
                    (&bindings.emote_color_tl, material.corner_colors[0]),
                    (&bindings.emote_color_tr, material.corner_colors[1]),
                    (&bindings.emote_color_bl, material.corner_colors[2]),
                    (&bindings.emote_color_br, material.corner_colors[3]),
                ] {
                    gl.uniform_4_f32(location.as_ref(), color[0], color[1], color[2], color[3]);
                }
                gl.uniform_1_i32(
                    bindings.emote_blend_mode.as_ref(),
                    material.blend_mode as i32,
                );
                let clip = material.clip_rect;
                gl.uniform_4_f32(
                    bindings.emote_clip_rect.as_ref(),
                    clip[0],
                    clip[1],
                    clip[2],
                    clip[3],
                );
                let wipe = material.wipe;
                gl.uniform_3_f32(bindings.emote_wipe.as_ref(), wipe[0], wipe[1], wipe[2]);
            }

            let backdrop = if custom_program.is_some_and(CustomProgram::samples_backdrop) {
                // Allocating the snapshot can replace the active texture binding.
                gl.active_texture(glow::TEXTURE0 + 2);
                self.copy_backdrop(viewport, top_left_target)
                    .unwrap_or_else(|error| {
                        log::warn!("GLSL background copy failed: {error}");
                        self.transparent_texture
                    })
            } else {
                self.transparent_texture
            };
            gl.active_texture(glow::TEXTURE0);
            let texture = texture_from_id(cmd.texture);
            gl.bind_texture(glow::TEXTURE_2D, texture);
            if texture.is_some() {
                let filter = if crate::shader::uses_nearest_sampler(cmd.shader.as_ref()) {
                    glow::NEAREST
                } else {
                    glow::LINEAR
                };
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, filter as i32);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, filter as i32);
            }

            if let Some(custom) = custom_program {
                gl.uniform_1_i32(bindings.texture_fore.as_ref(), 0);
                let mask_texture = cmd
                    .shader
                    .as_ref()
                    .and_then(|effect| effect.mask_texture)
                    .and_then(texture_from_id)
                    .unwrap_or(self.white_texture);
                bind_texture(gl, 1, mask_texture);
                gl.uniform_1_i32(bindings.texture_mask.as_ref(), 1);
                bind_texture(gl, 2, backdrop);
                gl.uniform_1_i32(bindings.texture_back.as_ref(), 2);

                let user_texture = cmd
                    .shader
                    .as_ref()
                    .and_then(|effect| effect.user_texture)
                    .and_then(texture_from_id)
                    .unwrap_or(self.transparent_texture);
                bind_texture(gl, 3, user_texture);
                gl.uniform_1_i32(bindings.texture_user.as_ref(), 3);
                if let Some(uniforms) = &custom.glsl_uniforms {
                    for (location, unit) in &uniforms.samplers {
                        gl.uniform_1_i32(Some(location), *unit);
                    }
                }

                gl.uniform_1_f32(bindings.alpha.as_ref(), cmd.opacity);
                gl.uniform_1_f32(bindings.invert_mask.as_ref(), 0.0);
                gl.uniform_3_f32(
                    bindings.color_multiply.as_ref(),
                    c.multiply[0],
                    c.multiply[1],
                    c.multiply[2],
                );
                if let Some(effect) = &cmd.shader {
                    for (name, values) in &effect.uniforms {
                        if let Some(uniforms) = &custom.glsl_uniforms {
                            if let Some(uniform) = uniforms.constants.get(name) {
                                uniform.set(gl, values);
                            }
                        } else {
                            gl.uniform_1_f32_slice(
                                gl.get_uniform_location(program, name).as_ref(),
                                values,
                            );
                        }
                    }
                }
            } else {
                gl.uniform_1_i32(bindings.sampler.as_ref(), 0);
            }

            if let Some((first, count)) = mesh_range {
                gl.bind_vertex_array(Some(self.mesh_vao));
                gl.draw_arrays(glow::TRIANGLES, first, count);
                gl.bind_vertex_array(Some(self.vao));
            } else {
                gl.draw_arrays(glow::TRIANGLES, 0, 6);
            }
        }
    }

    fn copy_backdrop(
        &self,
        (width, height): (i32, i32),
        flip_y: bool,
    ) -> Result<glow::Texture, String> {
        let gl = &self.gl;
        unsafe {
            while gl.get_error() != glow::NO_ERROR {}
            let read = framebuffer_from_raw(gl.get_parameter_i32(glow::READ_FRAMEBUFFER_BINDING));
            let draw = framebuffer_from_raw(gl.get_parameter_i32(glow::DRAW_FRAMEBUFFER_BINDING));
            let result = (|| {
                let target = if let Some(target) = self.backdrop_target.get()
                    && (target.width, target.height) == (width, height)
                {
                    target
                } else {
                    let (framebuffer, texture) = platform::create_fbo_target(gl, width, height)?;
                    let target = GroupTarget {
                        framebuffer,
                        texture,
                        width,
                        height,
                    };
                    if let Some(old) = self.backdrop_target.replace(Some(target)) {
                        gl.delete_framebuffer(old.framebuffer);
                        gl.delete_texture(old.texture);
                    }
                    target
                };
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, draw);
                gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(target.framebuffer));
                let scissor = gl.is_enabled(glow::SCISSOR_TEST);
                gl.disable(glow::SCISSOR_TEST);
                let (y0, y1) = if flip_y { (height, 0) } else { (0, height) };
                gl.blit_framebuffer(
                    0,
                    0,
                    width,
                    height,
                    0,
                    y0,
                    width,
                    y1,
                    glow::COLOR_BUFFER_BIT,
                    glow::NEAREST,
                );
                if scissor {
                    gl.enable(glow::SCISSOR_TEST);
                }
                let error = gl.get_error();
                if error != glow::NO_ERROR {
                    return Err(format!("GL {error:#x}"));
                }
                Ok(target.texture)
            })();
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, read);
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, draw);
            result
        }
    }

    unsafe fn apply_scissor(
        &self,
        rect: Option<[f32; 4]>,
        top_left_target: bool,
        viewport: (i32, i32),
    ) -> bool {
        let Some(rect) = rect else {
            unsafe { self.gl.disable(glow::SCISSOR_TEST) };
            return true;
        };
        let Some([x, y, width, height]) =
            intersect_rect(rect, [0.0, 0.0, self.stage_width, self.stage_height])
        else {
            return false;
        };
        let sx = viewport.0 as f32 / self.stage_width;
        let sy = viewport.1 as f32 / self.stage_height;
        let left = (x * sx).floor() as i32;
        let right = ((x + width) * sx).ceil() as i32;
        let bottom = if top_left_target {
            ((self.stage_height - (y + height)) * sy).floor() as i32
        } else {
            (y * sy).floor() as i32
        };
        let top = if top_left_target {
            ((self.stage_height - y) * sy).ceil() as i32
        } else {
            ((y + height) * sy).ceil() as i32
        };
        unsafe {
            self.gl.enable(glow::SCISSOR_TEST);
            self.gl
                .scissor(left, bottom, (right - left).max(1), (top - bottom).max(1));
        }
        true
    }

    unsafe fn draw_damage_overlay(&mut self, region: RenderRegion) {
        const FLASH_COLORS: [[f32; 3]; 4] = [
            [1.0, 0.12, 0.08],
            [0.05, 0.72, 1.0],
            [0.18, 1.0, 0.28],
            [1.0, 0.82, 0.05],
        ];
        let color = FLASH_COLORS[self.damage_flash_index % FLASH_COLORS.len()];
        self.damage_flash_index = self.damage_flash_index.wrapping_add(1);
        unsafe {
            self.draw_one(
                &DrawCommand {
                    texture: TextureId(self.white_texture.0.get() as u64),
                    size: TextureInfo {
                        width: 1,
                        height: 1,
                    },
                    transform: glam::Affine2::IDENTITY,
                    opacity: 0.24,
                    blend: BlendMode::Alpha,
                    color: ColorFilter {
                        multiply: color,
                        grayscale: false,
                        negative: false,
                    },
                    clip: ClipRect {
                        uv_offset: [0.0, 0.0],
                        uv_scale: [1.0, 1.0],
                        quad_size: [self.stage_width, self.stage_height],
                    },
                    clip_bounds: None,
                    shader: None,
                    mesh: None,
                    stencil: None,
                    native_emote: None,
                },
                None,
                true,
                (self.viewport_width, self.viewport_height),
                region.damage(),
            );
        }
    }

    fn render_internal(
        &mut self,
        frame: &DrawList,
        damage: Option<[f32; 4]>,
        visualize_damage: bool,
        clear: [f32; 4],
    ) -> RenderRegion {
        let samples_backdrop = |effect: &crate::draw::ShaderEffect| {
            self.custom_programs
                .get(&effect.name)
                .is_some_and(|program| program.samples_backdrop())
        };
        let current_region = if damage.is_some()
            && (frame
                .commands
                .iter()
                .chain(&frame.mask_commands)
                .filter_map(|command| command.shader.as_ref())
                .any(samples_backdrop)
                || frame
                    .shader_groups
                    .iter()
                    .any(|group| samples_backdrop(&group.effect)))
        {
            RenderRegion::Full
        } else {
            RenderRegion::from_damage(damage)
        };
        let repaint_region = self
            .last_damage_overlay
            .map(|previous| previous.union(current_region))
            .unwrap_or(current_region);
        let repaint_damage = repaint_region.damage();
        let gl = self.gl.clone();
        unsafe {
            gl.viewport(0, 0, self.viewport_width, self.viewport_height);
            if !self.apply_scissor(
                repaint_damage,
                true,
                (self.viewport_width, self.viewport_height),
            ) {
                return repaint_region;
            }
            gl.clear_color(clear[0], clear[1], clear[2], clear[3]);
            gl.clear(glow::COLOR_BUFFER_BIT);

            let mut mesh_vertices = Vec::new();
            let mesh_ranges = frame
                .commands
                .iter()
                .map(|command| {
                    command
                        .mesh
                        .as_ref()
                        .filter(|mesh| !mesh.vertices.is_empty())
                        .map(|mesh| {
                            let first = mesh_vertices.len() as i32;
                            mesh_vertices.extend_from_slice(&mesh.vertices);
                            (first, mesh.vertices.len() as i32)
                        })
                })
                .collect::<Vec<_>>();
            let mask_mesh_ranges = frame
                .mask_commands
                .iter()
                .map(|command| {
                    command
                        .mesh
                        .as_ref()
                        .filter(|mesh| !mesh.vertices.is_empty())
                        .map(|mesh| {
                            let first = mesh_vertices.len() as i32;
                            mesh_vertices.extend_from_slice(&mesh.vertices);
                            (first, mesh.vertices.len() as i32)
                        })
                })
                .collect::<Vec<_>>();
            self.upload_mesh(&mesh_vertices);
            gl.bind_vertex_array(Some(self.vao));

            self.render_range(
                frame,
                &mesh_ranges,
                &mask_mesh_ranges,
                0,
                frame.commands.len(),
                frame.shader_groups.len(),
                0,
                (self.viewport_width, self.viewport_height),
                true,
                repaint_damage,
            );

            if visualize_damage {
                self.draw_damage_overlay(current_region);
            }

            gl.disable(glow::SCISSOR_TEST);
            gl.bind_vertex_array(None);
            gl.use_program(None);
        }
        self.last_damage_overlay = visualize_damage.then_some(current_region);
        repaint_region
    }

    unsafe fn upload_mesh(&self, vertices: &[[f32; 4]]) {
        if vertices.is_empty() {
            return;
        }
        unsafe {
            let floats =
                std::slice::from_raw_parts(vertices.as_ptr().cast::<f32>(), vertices.len() * 4);
            self.gl.bind_vertex_array(Some(self.mesh_vao));
            self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.mesh_vbo));
            self.gl.buffer_data_u8_slice(
                glow::ARRAY_BUFFER,
                bytemuck_cast(floats),
                glow::DYNAMIC_DRAW,
            );
            if self.profiling_enabled.get() {
                self.profile_dynamic_mesh_uploaded_bytes.set(
                    self.profile_dynamic_mesh_uploaded_bytes
                        .get()
                        .saturating_add(std::mem::size_of_val(floats) as u64),
                );
            }
        }
    }

    #[cfg(all(target_os = "macos", feature = "metal"))]
    fn draw_into_metal(
        &self,
        command: &DrawCommand,
        viewport: (i32, i32),
        damage: Option<[f32; 4]>,
    ) -> Result<(), String> {
        let gl = &self.gl;
        unsafe {
            gl.viewport(0, 0, viewport.0, viewport.1);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::STENCIL_TEST);
            gl.disable(glow::CULL_FACE);
            gl.color_mask(true, true, true, true);
            let mesh = command
                .mesh
                .as_ref()
                .filter(|mesh| !mesh.vertices.is_empty())
                .map(|mesh| {
                    self.upload_mesh(&mesh.vertices);
                    (0, mesh.vertices.len() as i32)
                });
            gl.bind_vertex_array(Some(self.vao));
            // Metal maps its first memory row to GL y=0, like our group targets.
            self.draw_one(command, mesh, false, viewport, damage);
            gl.disable(glow::SCISSOR_TEST);
            gl.bind_vertex_array(None);
            gl.use_program(None);
            let error = gl.get_error();
            if error != glow::NO_ERROR {
                return Err(format!("GLSL draw into Metal failed: GL {error:#x}"));
            }
        }
        Ok(())
    }

    pub(crate) fn render_damage(&mut self, frame: &DrawList, damage: [f32; 4]) -> RenderRegion {
        self.render_internal(frame, Some(damage), false, [0.0, 0.0, 0.0, 1.0])
    }

    pub(crate) fn render_damage_visualized(
        &mut self,
        frame: &DrawList,
        damage: [f32; 4],
    ) -> RenderRegion {
        self.render_internal(frame, Some(damage), true, [0.0, 0.0, 0.0, 1.0])
    }

    pub(crate) fn render_visualized(&mut self, frame: &DrawList) -> RenderRegion {
        self.render_internal(frame, None, true, [0.0, 0.0, 0.0, 1.0])
    }

    /// 清掉上一帧临时脏区色。返回实际重绘区域，供外部纹理做同范围提交。
    pub(crate) fn clear_damage_overlay(&mut self, frame: &DrawList) -> Option<RenderRegion> {
        let region = self.last_damage_overlay?;
        Some(self.render_internal(frame, region.damage(), false, [0.0, 0.0, 0.0, 1.0]))
    }

    /// Draws the persistent internal FBO texture into the currently bound
    /// framebuffer. ANGLE cannot blit an RGBA FBO into a BGRA-backed
    /// IOSurface default framebuffer, but its regular texture draw path handles
    /// that format conversion correctly without a CPU readback.
    pub(crate) fn present_texture(
        &self,
        texture: glow::Texture,
        width: i32,
        height: i32,
        damage: Option<[f32; 4]>,
        top_left_memory: bool,
    ) -> Result<(), String> {
        let gl = &self.gl;
        unsafe {
            // Do not attribute an error left by the scene pass to this copy.
            while gl.get_error() != glow::NO_ERROR {}

            gl.viewport(0, 0, width, height);
            if !self.apply_scissor(damage, !top_left_memory, (width, height)) {
                return Ok(());
            }
            gl.disable(glow::BLEND);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::STENCIL_TEST);
            gl.disable(glow::CULL_FACE);
            gl.color_mask(true, true, true, true);
            gl.use_program(Some(self.program));
            gl.bind_vertex_array(Some(self.vao));

            gl.uniform_matrix_3_f32_slice(
                self.program_bindings.projection.as_ref(),
                false,
                &self.projection(),
            );
            gl.uniform_matrix_3_f32_slice(
                self.program_bindings.transform.as_ref(),
                false,
                &[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            );
            gl.uniform_2_f32(
                self.program_bindings.size.as_ref(),
                self.stage_width,
                self.stage_height,
            );
            // A window framebuffer displays GL y=0 at the bottom, so its
            // top-left stage quad must flip the FBO texture during sampling.
            // IOSurface/CVPixelBuffer consumers instead display the first
            // memory row (GL y=0) at the top; leaving V unchanged compensates
            // for that target-row inversion.
            let (uv_offset_y, uv_scale_y) = if top_left_memory {
                (0.0, 1.0)
            } else {
                (1.0, -1.0)
            };
            gl.uniform_2_f32(self.program_bindings.uv_offset.as_ref(), 0.0, uv_offset_y);
            gl.uniform_2_f32(self.program_bindings.uv_scale.as_ref(), 1.0, uv_scale_y);
            gl.uniform_1_f32(self.program_bindings.opacity.as_ref(), 1.0);
            gl.uniform_3_f32(self.program_bindings.multiply.as_ref(), 1.0, 1.0, 1.0);
            gl.uniform_1_i32(self.program_bindings.grayscale.as_ref(), 0);
            gl.uniform_1_i32(self.program_bindings.negative.as_ref(), 0);
            gl.uniform_1_i32(self.program_bindings.emote_enabled.as_ref(), 0);
            gl.uniform_4_f32(self.program_bindings.sample_rect.as_ref(), 0., 0., 0., 0.);
            gl.uniform_1_i32(self.program_bindings.sampler.as_ref(), 0);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::LINEAR as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::LINEAR as i32,
            );
            self.record_draw(6, 1);
            gl.uniform_1_i32(self.program_bindings.present_antialias.as_ref(), 1);
            gl.draw_arrays(glow::TRIANGLES, 0, 6);
            gl.uniform_1_i32(self.program_bindings.present_antialias.as_ref(), 0);
            gl.flush();

            gl.disable(glow::SCISSOR_TEST);
            gl.bind_vertex_array(None);
            gl.use_program(None);
            let error = gl.get_error();
            if error != glow::NO_ERROR {
                return Err(format!("external texture draw failed: GL {error:#x}"));
            }
        }
        Ok(())
    }
}

impl GlRenderer {
    /// Renders a complete draw list into the currently bound framebuffer.
    pub fn render(&mut self, frame: &DrawList) {
        self.render_with_clear_color(frame, [0.0, 0.0, 0.0, 1.0]);
    }

    pub(crate) fn render_with_clear_color(
        &mut self,
        frame: &DrawList,
        color: [f32; 4],
    ) -> RenderRegion {
        self.render_internal(frame, None, false, color)
    }
}

fn intersect_rect(left: [f32; 4], right: [f32; 4]) -> Option<[f32; 4]> {
    if !left
        .iter()
        .chain(right.iter())
        .all(|value| value.is_finite())
    {
        return None;
    }
    let x0 = left[0].max(right[0]);
    let y0 = left[1].max(right[1]);
    let x1 = (left[0] + left[2]).min(right[0] + right[2]);
    let y1 = (left[1] + left[3]).min(right[1] + right[3]);
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1 - x0, y1 - y0])
}

impl Drop for GlRenderer {
    fn drop(&mut self) {
        let gl = &self.gl;
        unsafe {
            gl.delete_program(self.program);
            gl.delete_texture(self.white_texture);
            gl.delete_texture(self.transparent_texture);
            if let Some(target) = self.backdrop_target.take() {
                gl.delete_framebuffer(target.framebuffer);
                gl.delete_texture(target.texture);
            }
            for target in &self.group_targets {
                gl.delete_framebuffer(target.framebuffer);
                gl.delete_texture(target.texture);
            }
            for target in &self.mask_group_targets {
                gl.delete_framebuffer(target.framebuffer);
                gl.delete_texture(target.texture);
            }
            gl.delete_vertex_array(self.vao);
            gl.delete_buffer(self.vbo);
            gl.delete_vertex_array(self.mesh_vao);
            gl.delete_buffer(self.mesh_vbo);
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct GroupTarget {
    framebuffer: glow::Framebuffer,
    texture: glow::Texture,
    width: i32,
    height: i32,
}

struct CachedGlslProgram {
    program: Rc<CustomProgram>,
    last_used: u64,
}

struct CustomProgram {
    gl: Rc<glow::Context>,
    program: glow::Program,
    bindings: ProgramBindings,
    glsl_uniforms: Option<GlslUniforms>,
}

impl CustomProgram {
    fn new(gl: &Rc<glow::Context>, program: glow::Program, reflect: bool) -> Self {
        Self {
            gl: Rc::clone(gl),
            program,
            bindings: ProgramBindings::new(gl, program),
            glsl_uniforms: reflect.then(|| GlslUniforms::reflect(gl, program)),
        }
    }

    fn samples_backdrop(&self) -> bool {
        self.glsl_uniforms
            .as_ref()
            .is_some_and(|uniforms| uniforms.samples_backdrop)
    }
}

impl Drop for CustomProgram {
    fn drop(&mut self) {
        unsafe { self.gl.delete_program(self.program) };
    }
}

#[derive(Default)]
struct GlslUniforms {
    samples_backdrop: bool,
    samplers: Vec<(glow::UniformLocation, i32)>,
    constants: HashMap<String, GlslUniform>,
}

impl GlslUniforms {
    fn reflect(gl: &glow::Context, program: glow::Program) -> Self {
        let mut bindings = Self::default();
        unsafe {
            for index in 0..gl.get_active_uniforms(program) {
                let Some(uniform) = gl.get_active_uniform(program, index) else {
                    continue;
                };
                if uniform.utype == glow::SAMPLER_2D {
                    let unit = match uniform.name.as_str() {
                        "samplerFore" | "textureFore" => 0,
                        "samplerMask" | "textureMask" => 1,
                        "samplerBack" | "textureBack" | "u_texture_back" => 2,
                        "samplerUser" | "textureUser" => 3,
                        _ => continue,
                    };
                    if let Some(location) = gl.get_uniform_location(program, &uniform.name) {
                        bindings.samples_backdrop |= unit == 2;
                        bindings.samplers.push((location, unit));
                    }
                    continue;
                }
                let width = match uniform.utype {
                    glow::FLOAT => 1,
                    glow::FLOAT_VEC2 => 2,
                    glow::FLOAT_VEC3 => 3,
                    glow::FLOAT_VEC4 => 4,
                    _ => continue,
                };
                let Some(location) = gl.get_uniform_location(program, &uniform.name) else {
                    continue;
                };
                let name = uniform.name.strip_suffix("[0]").unwrap_or(&uniform.name);
                bindings.constants.insert(
                    name.into(),
                    GlslUniform {
                        location,
                        width,
                        len: uniform.size as usize * width,
                    },
                );
            }
        }
        bindings
    }
}

struct GlslUniform {
    location: glow::UniformLocation,
    width: usize,
    len: usize,
}

impl GlslUniform {
    /// Matches the uniform-buffer backends: excess values are dropped and a partial
    /// trailing element is zero-filled.
    fn set(&self, gl: &glow::Context, values: &[f32]) {
        let values = &values[..values.len().min(self.len)];
        if values.is_empty() {
            return;
        }
        let padded;
        let values = if values.len() % self.width == 0 {
            values
        } else {
            let mut buffer = values.to_vec();
            buffer.resize(values.len().next_multiple_of(self.width), 0.0);
            padded = buffer;
            &padded
        };
        let location = Some(&self.location);
        unsafe {
            match self.width {
                1 => gl.uniform_1_f32_slice(location, values),
                2 => gl.uniform_2_f32_slice(location, values),
                3 => gl.uniform_3_f32_slice(location, values),
                4 => gl.uniform_4_f32_slice(location, values),
                _ => unreachable!(),
            }
        }
    }
}

struct ProgramBindings {
    projection: Option<glow::UniformLocation>,
    transform: Option<glow::UniformLocation>,
    size: Option<glow::UniformLocation>,
    stage_size: Option<glow::UniformLocation>,
    uv_offset: Option<glow::UniformLocation>,
    uv_scale: Option<glow::UniformLocation>,
    opacity: Option<glow::UniformLocation>,
    multiply: Option<glow::UniformLocation>,
    grayscale: Option<glow::UniformLocation>,
    negative: Option<glow::UniformLocation>,
    emote_enabled: Option<glow::UniformLocation>,
    present_antialias: Option<glow::UniformLocation>,
    sample_rect: Option<glow::UniformLocation>,
    emote_uv_rect: Option<glow::UniformLocation>,
    emote_color_tl: Option<glow::UniformLocation>,
    emote_color_tr: Option<glow::UniformLocation>,
    emote_color_bl: Option<glow::UniformLocation>,
    emote_color_br: Option<glow::UniformLocation>,
    emote_blend_mode: Option<glow::UniformLocation>,
    emote_clip_rect: Option<glow::UniformLocation>,
    emote_wipe: Option<glow::UniformLocation>,
    sampler: Option<glow::UniformLocation>,
    texture_back: Option<glow::UniformLocation>,
    texture_fore: Option<glow::UniformLocation>,
    texture_mask: Option<glow::UniformLocation>,
    texture_user: Option<glow::UniformLocation>,
    alpha: Option<glow::UniformLocation>,
    invert_mask: Option<glow::UniformLocation>,
    color_multiply: Option<glow::UniformLocation>,
}

impl ProgramBindings {
    fn new(gl: &glow::Context, program: glow::Program) -> Self {
        let get = |name| unsafe { gl.get_uniform_location(program, name) };
        Self {
            projection: get("u_projection"),
            transform: get("u_transform"),
            size: get("u_size"),
            stage_size: get("u_stage_size"),
            uv_offset: get("u_uv_offset"),
            uv_scale: get("u_uv_scale"),
            opacity: get("u_opacity"),
            multiply: get("u_multiply"),
            grayscale: get("u_grayscale"),
            negative: get("u_negative"),
            emote_enabled: get("u_emote_enabled"),
            present_antialias: get("u_present_antialias"),
            sample_rect: get("u_sample_rect"),
            emote_uv_rect: get("u_emote_uv_rect"),
            emote_color_tl: get("u_emote_color_tl"),
            emote_color_tr: get("u_emote_color_tr"),
            emote_color_bl: get("u_emote_color_bl"),
            emote_color_br: get("u_emote_color_br"),
            emote_blend_mode: get("u_emote_blend_mode"),
            emote_clip_rect: get("u_emote_clip_rect"),
            emote_wipe: get("u_emote_wipe"),
            sampler: get("u_sampler"),
            texture_back: get("u_texture_back"),
            texture_fore: get("u_texture_fore"),
            texture_mask: get("u_texture_mask"),
            texture_user: get("u_texture_user"),
            alpha: get("alpha"),
            invert_mask: get("invertMask"),
            color_multiply: get("colorMultiply"),
        }
    }
}

fn texture_from_id(id: crate::draw::TextureId) -> Option<glow::Texture> {
    NonZeroU32::new(id.0 as u32).map(glow::NativeTexture)
}

fn framebuffer_from_raw(raw: i32) -> Option<glow::Framebuffer> {
    NonZeroU32::new(raw as u32).map(glow::NativeFramebuffer)
}

unsafe fn bind_texture(gl: &glow::Context, unit: u32, texture: glow::Texture) {
    unsafe {
        gl.active_texture(glow::TEXTURE0 + unit);
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
    }
}

unsafe fn create_solid_texture(gl: &glow::Context, rgba: [u8; 4]) -> Result<glow::Texture, String> {
    unsafe {
        let texture = gl.create_texture()?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MIN_FILTER,
            glow::LINEAR as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MAG_FILTER,
            glow::LINEAR as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_S,
            glow::CLAMP_TO_EDGE as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_T,
            glow::CLAMP_TO_EDGE as i32,
        );
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA as i32,
            1,
            1,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(&rgba)),
        );
        gl.bind_texture(glow::TEXTURE_2D, None);
        Ok(texture)
    }
}

/// 把 `&[f32]` 当作字节切片传给 GL，避免引入 bytemuck 依赖。
fn bytemuck_cast(data: &[f32]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(data.as_ptr() as *const u8, std::mem::size_of_val(data)) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw::ShaderEffect;
    use std::collections::BTreeMap;

    fn shader_group(start: usize, end: usize, name: &str) -> ShaderGroup {
        ShaderGroup {
            key: None,
            start,
            end,
            effect: ShaderEffect {
                name: name.to_owned(),
                uniforms: BTreeMap::new(),
                mask_texture: None,
                user_texture: None,
            },
            clip_bounds: None,
            mask_range: None,
        }
    }

    #[test]
    fn group_composite_uses_premultiplied_blend_variant() {
        let mut group = shader_group(0, 1, crate::shader::GROUP_COMPOSITE_SHADER);
        assert_eq!(shader_group_blend(&group), BlendMode::PremultipliedAlpha);
        group.effect.uniforms.insert("blendMode".into(), vec![1.0]);
        assert_eq!(shader_group_blend(&group), BlendMode::PremultipliedAdd);
    }

    #[test]
    fn identical_shader_ranges_descend_in_build_order() {
        let mut frame = DrawList::new();
        frame.push_shader_group(shader_group(0, 1, "inner"));
        frame.push_shader_group(shader_group(0, 1, "middle"));
        frame.push_shader_group(shader_group(0, 1, "outer"));

        let (outer_index, outer) =
            next_shader_group(&frame, 0, 1, frame.shader_groups.len()).unwrap();
        let (middle_index, middle) = next_shader_group(&frame, 0, 1, outer_index).unwrap();
        let (inner_index, inner) = next_shader_group(&frame, 0, 1, middle_index).unwrap();

        assert_eq!(outer.effect.name, "outer");
        assert_eq!(middle.effect.name, "middle");
        assert_eq!(inner.effect.name, "inner");
        assert_eq!(inner_index, 0);
        assert!(next_shader_group(&frame, 0, 1, inner_index).is_none());
    }

    #[test]
    fn damage_intersection_clips_to_both_rectangles() {
        assert_eq!(
            intersect_rect([10.0, 10.0, 20.0, 20.0], [25.0, 5.0, 20.0, 20.0]),
            Some([25.0, 10.0, 5.0, 15.0])
        );
        assert_eq!(
            intersect_rect([0.0, 0.0, 5.0, 5.0], [6.0, 0.0, 5.0, 5.0]),
            None
        );
    }

    #[test]
    fn damage_overlay_cleanup_repaints_old_and_new_regions() {
        assert_eq!(
            RenderRegion::Rect([10.0, 10.0, 20.0, 10.0])
                .union(RenderRegion::Rect([25.0, 5.0, 20.0, 20.0])),
            RenderRegion::Rect([10.0, 5.0, 35.0, 20.0])
        );
        assert_eq!(
            RenderRegion::Rect([1.0, 2.0, 3.0, 4.0]).union(RenderRegion::Full),
            RenderRegion::Full
        );
    }

    #[cfg(target_os = "macos")]
    unsafe fn make_present_source(gl: &glow::Context) -> glow::Texture {
        unsafe {
            let texture = gl.create_texture().unwrap();
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::NEAREST as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::NEAREST as i32,
            );
            // GL uploads rows bottom first, matching the persistent scene FBO.
            let pixels = [
                0, 0, 255, 255, 0, 0, 255, 255, // stage bottom
                255, 0, 0, 255, 255, 0, 0, 255, // stage top
            ];
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA as i32,
                2,
                2,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&pixels)),
            );
            texture
        }
    }

    #[cfg(target_os = "macos")]
    unsafe fn read_raw_pixels(gl: &glow::Context) -> Vec<u8> {
        let mut pixels = vec![0; 16];
        unsafe {
            gl.read_pixels(
                0,
                0,
                2,
                2,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixels)),
            );
        }
        pixels
    }

    #[cfg(target_os = "macos")]
    fn raw_pixel(pixels: &[u8], x: usize, bottom_left_y: usize) -> [u8; 4] {
        let index = (bottom_left_y * 2 + x) * 4;
        pixels[index..index + 4].try_into().unwrap()
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn texture_present_keeps_the_stage_upright() {
        let Ok((gl, _ctx, _)) = platform::create_offscreen_context(platform::GfxBackend::Cgl, 2, 2)
        else {
            return;
        };
        let renderer = GlRenderer::new(gl.clone(), 2, 2, ShaderProfile::GlCore330).unwrap();
        let source = unsafe { make_present_source(&gl) };
        let (target, _) = unsafe { platform::create_fbo_target(&gl, 2, 2).unwrap() };
        unsafe { gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target)) };

        renderer.present_texture(source, 2, 2, None, false).unwrap();
        let pixels = unsafe { read_raw_pixels(&gl) };

        assert_eq!(raw_pixel(&pixels, 0, 1), [255, 0, 0, 255]);
        assert_eq!(raw_pixel(&pixels, 0, 0), [0, 0, 255, 255]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn texture_present_smooths_a_diagonal() {
        let Ok((gl, _context, _)) =
            platform::create_offscreen_context(platform::GfxBackend::Cgl, 8, 8)
        else {
            return;
        };
        let renderer = GlRenderer::new(gl.clone(), 8, 8, ShaderProfile::GlCore330).unwrap();
        let (target, _) = unsafe { platform::create_fbo_target(&gl, 8, 8).unwrap() };
        let (_, source) = unsafe { platform::create_fbo_target(&gl, 8, 8).unwrap() };
        let diagonal: Vec<u8> = (0..8)
            .flat_map(|y| {
                (0..8).flat_map(move |x| {
                    let value = if x >= y { 255 } else { 0 };
                    [value, value, value, 255]
                })
            })
            .collect();
        let mut pixels = [0u8; 8 * 8 * 4];
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(source));
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                0,
                8,
                8,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&diagonal)),
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target));
        }
        renderer.present_texture(source, 8, 8, None, false).unwrap();
        unsafe {
            gl.read_pixels(
                0,
                0,
                8,
                8,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixels)),
            );
        }
        let pixel = |x: usize, y: usize| &pixels[(y * 8 + x) * 4..][..4];
        assert_eq!(pixel(6, 1), [255; 4]);
        assert_eq!(pixel(1, 6), [0, 0, 0, 255]);
        assert!((180..=240).contains(&pixel(3, 3)[0]));
        assert!((15..=75).contains(&pixel(3, 4)[0]));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn texture_present_limits_writes_to_top_left_damage() {
        let Ok((gl, _ctx, _)) = platform::create_offscreen_context(platform::GfxBackend::Cgl, 2, 2)
        else {
            return;
        };
        let renderer = GlRenderer::new(gl.clone(), 2, 2, ShaderProfile::GlCore330).unwrap();
        let source = unsafe { make_present_source(&gl) };
        let (target, _) = unsafe { platform::create_fbo_target(&gl, 2, 2).unwrap() };
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target));
            gl.disable(glow::SCISSOR_TEST);
            gl.clear_color(0.0, 1.0, 0.0, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
        }

        renderer
            .present_texture(source, 2, 2, Some([0.0, 0.0, 1.0, 1.0]), false)
            .unwrap();
        let pixels = unsafe { read_raw_pixels(&gl) };

        assert_eq!(raw_pixel(&pixels, 0, 1), [255, 0, 0, 255]);
        assert_eq!(raw_pixel(&pixels, 1, 1), [0, 255, 0, 255]);
        assert_eq!(raw_pixel(&pixels, 0, 0), [0, 255, 0, 255]);
        assert_eq!(raw_pixel(&pixels, 1, 0), [0, 255, 0, 255]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn iosurface_memory_rows_keep_the_stage_upright() {
        let Ok((gl, _ctx, _)) = platform::create_offscreen_context(platform::GfxBackend::Cgl, 2, 2)
        else {
            return;
        };
        let renderer = GlRenderer::new(gl.clone(), 2, 2, ShaderProfile::GlCore330).unwrap();
        let source = unsafe { make_present_source(&gl) };
        let (target, _) = unsafe { platform::create_fbo_target(&gl, 2, 2).unwrap() };
        unsafe { gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target)) };

        renderer.present_texture(source, 2, 2, None, true).unwrap();
        let pixels = unsafe { read_raw_pixels(&gl) };

        // CVPixelBuffer displays GL's first/bottom memory row as its top row.
        assert_eq!(raw_pixel(&pixels, 0, 0), [255, 0, 0, 255]);
        assert_eq!(raw_pixel(&pixels, 0, 1), [0, 0, 255, 255]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn iosurface_damage_writes_the_first_memory_row_for_stage_top() {
        let Ok((gl, _ctx, _)) = platform::create_offscreen_context(platform::GfxBackend::Cgl, 2, 2)
        else {
            return;
        };
        let renderer = GlRenderer::new(gl.clone(), 2, 2, ShaderProfile::GlCore330).unwrap();
        let source = unsafe { make_present_source(&gl) };
        let (target, _) = unsafe { platform::create_fbo_target(&gl, 2, 2).unwrap() };
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target));
            gl.disable(glow::SCISSOR_TEST);
            gl.clear_color(0.0, 1.0, 0.0, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
        }

        renderer
            .present_texture(source, 2, 2, Some([0.0, 0.0, 1.0, 1.0]), true)
            .unwrap();
        let pixels = unsafe { read_raw_pixels(&gl) };

        assert_eq!(raw_pixel(&pixels, 0, 0), [255, 0, 0, 255]);
        assert_eq!(raw_pixel(&pixels, 1, 0), [0, 255, 0, 255]);
        assert_eq!(raw_pixel(&pixels, 0, 1), [0, 255, 0, 255]);
        assert_eq!(raw_pixel(&pixels, 1, 1), [0, 255, 0, 255]);
    }
}
