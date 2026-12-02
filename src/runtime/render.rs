use super::CoreRuntime;
use crate::backend::{Extent2D, FrameCapture, FrameTarget, RenderRegion};
use crate::render_pipeline::RenderPipeline;
use crate::render_pipeline::draw::{DrawList, TextureInfo};
use art3m1s_render::host::{DrawPass, draw_active};
use asb_interpreter::event::WaitReason;

impl CoreRuntime {
    /// Recreate the backend-owned render target and viewport/projection state.
    /// 当舞台尺寸改变时调用（例如加载不同分辨率的项目）。
    pub(super) fn resize_stage(&mut self, new_width: u32, new_height: u32) -> Result<(), String> {
        self.gpu.resize(Extent2D::new(new_width, new_height))?;
        self.stage_w = new_width;
        self.stage_h = new_height;
        self.last_rendered_scene = None;
        self.last_submitted_frame = None;

        Ok(())
    }

    /// Renders the current logical scene into the persistent internal FBO.
    /// Returns the actual repaint region, or `None` when no pixels changed.
    pub(super) fn render_current_frame(
        &mut self,
        profile: &mut crate::profiler::FrameProfile,
    ) -> Option<RenderRegion> {
        if let Err(error) = self.gpu.begin_frame(FrameTarget::Main) {
            crate::core_warn!("[runtime] begin GPU frame failed: {error}");
            return None;
        }

        // 转场捕获：在渲染新帧前，若合成器需要捕捉旧画面，则从当前 FBO 读取
        let pipeline = RenderPipeline::new(&self.compositor);
        if pipeline.needs_trans_capture() {
            let capture_started = profile.mark();
            let capture_size = self
                .gpu
                .render_dimensions()
                .map_or(Extent2D::new(self.stage_w, self.stage_h), |dimensions| {
                    dimensions.render_size
                });
            let capture_draw_size = TextureInfo {
                width: self.stage_w,
                height: self.stage_h,
            };
            match self.gpu.capture_frame("__trans_capture__", capture_size) {
                FrameCapture::Texture(texture, info, origin) => {
                    pipeline.capture_trans_gpu_texture(texture, info, capture_draw_size, origin);
                }
                FrameCapture::Pixels(pixels) => pipeline.capture_trans_texture(
                    &pixels,
                    capture_size.width,
                    capture_size.height,
                    capture_draw_size,
                    &mut *self.gpu,
                ),
            }
            profile.transition_capture_ns = crate::profiler::FrameProfile::elapsed(capture_started);
        }
        drop(pipeline);

        let build_started = profile.mark();
        // glyph 点击等待图标：进入点击等待（Generic/Generic0）且文本已全部显出时，
        // 把等待图标图层移动到最后一个字符旁并显示；否则隐藏。每帧驱动，避免依赖
        // script.rs 的 wait 建立/退出路径（那不在本任务白名单内）。
        self.frame_visual_dirty |= self.drive_click_wait_icon();

        let texture_revision = self.gpu.texture_content_revision();
        if !self.frame_visual_dirty
            && self.last_submitted_frame.is_some()
            && self.last_submitted_texture_revision == texture_revision
            && !RenderPipeline::new(&self.compositor).is_transition_in_progress()
        {
            let frame = self.last_submitted_frame.as_ref().unwrap();
            let gpu_started = profile.mark();
            let cleared_debug_overlay = self.gpu.clear_damage_overlay(frame);
            profile.gpu_submit_ns = crate::profiler::FrameProfile::elapsed(gpu_started);
            if let Some(region) = cleared_debug_overlay {
                record_render_region(profile, region, self.stage_w, self.stage_h);
            }
            self.gpu.end_frame();
            return cleared_debug_overlay;
        }

        // Backlog and text metrics can only change along the full visual path.
        // Static ticks keep the previous snapshot instead of cloning every
        // message page and reproduction tag at display refresh rate.
        self.sync_backlog_snapshot();

        let (frame, _, _) = self.build_bound_scene(true, None);
        profile.frame_build_ns = crate::profiler::FrameProfile::elapsed(build_started);
        profile.draw_list_commands = (frame.commands.len() + frame.mask_commands.len()) as u64;
        let changed_textures = self
            .gpu
            .changed_texture_ids_since(self.last_submitted_texture_revision);
        if !frame_requires_render(
            self.last_submitted_frame.as_ref(),
            self.last_submitted_texture_revision,
            &frame,
            texture_revision,
        ) {
            let gpu_started = profile.mark();
            let cleared_debug_overlay = self.gpu.clear_damage_overlay(&frame);
            profile.gpu_submit_ns = crate::profiler::FrameProfile::elapsed(gpu_started);
            if let Some(region) = cleared_debug_overlay {
                record_render_region(profile, region, self.stage_w, self.stage_h);
            }
            self.gpu.end_frame();
            return cleared_debug_overlay;
        }

        let opaque_textures = self
            .last_submitted_frame
            .iter()
            .chain(std::iter::once(&frame))
            .flat_map(|draw_list| draw_list.commands.iter())
            .map(|command| command.texture)
            .filter(|&texture| self.gpu.texture_is_opaque(texture))
            .collect::<std::collections::HashSet<_>>();
        let visualize_damage = self.host.damage_visualization_enabled();
        let damage_started = profile.mark();
        let damage_decision = frame_damage(
            self.last_submitted_frame.as_ref(),
            self.last_submitted_texture_revision,
            &frame,
            texture_revision,
            &changed_textures,
            &opaque_textures,
            self.stage_w,
            self.stage_h,
        );
        profile.damage_compute_ns = crate::profiler::FrameProfile::elapsed(damage_started);
        let gpu_started = profile.mark();
        let pass = match damage_decision {
            DamageDecision::Skip => {
                let gpu_started = profile.mark();
                let cleared_debug_overlay = self.gpu.clear_damage_overlay(&frame);
                profile.gpu_submit_ns = crate::profiler::FrameProfile::elapsed(gpu_started);
                if let Some(region) = cleared_debug_overlay {
                    record_render_region(profile, region, self.stage_w, self.stage_h);
                }
                self.last_submitted_frame = Some(frame);
                self.last_submitted_texture_revision = texture_revision;
                self.last_rendered_scene = Some(self.compositor.scene_snapshot());
                self.last_rendered_clock_ms = self.compositor.clock_ms();
                self.gpu.end_frame();
                return cleared_debug_overlay;
            }
            DamageDecision::Partial(rect) => DrawPass::Damage {
                rect,
                visualize: visualize_damage,
            },
            DamageDecision::Full if visualize_damage => DrawPass::Visualize { clear: None },
            DamageDecision::Full => DrawPass::Default,
        };
        let repaint_region = draw_active(self.gpu.as_mut(), &frame, pass);
        profile.gpu_submit_ns = crate::profiler::FrameProfile::elapsed(gpu_started);
        record_render_region(profile, repaint_region, self.stage_w, self.stage_h);
        self.last_submitted_frame = Some(frame);
        self.last_submitted_texture_revision = texture_revision;
        self.last_rendered_scene = Some(self.compositor.scene_snapshot());
        self.last_rendered_clock_ms = self.compositor.clock_ms();

        self.gpu.end_frame();
        Some(repaint_region)
    }

    pub(super) fn read_current_frame_into(&mut self, out_pixels: &mut [u8]) -> usize {
        let render_size = self
            .gpu
            .render_dimensions()
            .map_or(Extent2D::new(self.stage_w, self.stage_h), |dimensions| {
                dimensions.render_size
            });
        if render_size == Extent2D::new(self.stage_w, self.stage_h) {
            return match self
                .gpu
                .readback(FrameTarget::Main, render_size, out_pixels)
            {
                Ok(written) => written,
                Err(error) => {
                    crate::core_warn!("[runtime] GPU readback failed: {error}");
                    0
                }
            };
        }

        let Ok(scene) = self.gpu.readback_owned(FrameTarget::Main, render_size) else {
            crate::core_warn!("[runtime] scaled SceneColor readback failed");
            return 0;
        };
        let Some(expected) = Extent2D::new(self.stage_w, self.stage_h).rgba8_len() else {
            return 0;
        };
        if out_pixels.len() < expected {
            return 0;
        }
        if !resize_rgba_linear(
            &scene,
            render_size,
            &mut out_pixels[..expected],
            Extent2D::new(self.stage_w, self.stage_h),
        ) {
            crate::core_warn!("[runtime] scaled SceneColor has an invalid RGBA8 length");
            return 0;
        }
        expected
    }

    /// 用上一帧场景重建转场源画面。
    ///
    /// 图像层来自上一帧，因此仍能正常淡出；文本命令则按当前合成器状态生成，
    /// 这样脚本在 `[trans]` 前隐藏/删除消息层时，旧剧情文字不会被烘进源纹理。
    pub(super) fn refresh_transition_source_frame(&mut self) {
        let Some(scene) = self.last_rendered_scene.clone() else {
            // 首帧尚无场景快照时保留 FBO 原内容，沿用原有捕获行为。
            return;
        };
        if let Err(error) = self.gpu.begin_frame(FrameTarget::Main) {
            crate::core_warn!("[runtime] transition source begin-frame failed: {error}");
            return;
        }
        let (frame, text_layers, text_commands) =
            self.build_bound_scene(false, Some((&scene, self.last_rendered_clock_ms)));
        draw_active(self.gpu.as_mut(), &frame, DrawPass::Default);
        // The FBO now contains a reconstructed transition source rather than
        // the frame represented by `last_submitted_frame`.
        self.last_submitted_frame = None;
        crate::core_debug!(
            "[runtime] transition source snapshot text_layers={} text_commands={}",
            text_layers,
            text_commands
        );
        self.gpu.end_frame();
    }

    fn build_bound_scene(
        &mut self,
        include_transition: bool,
        scene_snapshot: Option<(&crate::compositor::Scene, u64)>,
    ) -> (DrawList, usize, usize) {
        let text_map = self.build_text_commands();
        let text_layer_count = text_map.len();
        let text_command_count = text_map.values().map(Vec::len).sum();
        let (mut emote_map, emote_files) = self.build_emote_commands();
        let has_emote_commands = !emote_map.is_empty();
        let has_text_commands = !text_map.is_empty();
        let mut content_source = |layer_id: &str| emote_map.remove(layer_id).unwrap_or_default();
        let mut text_map = text_map;
        let mut text_source = |layer_id: &str| text_map.remove(layer_id).unwrap_or_default();
        let content_for: Option<&mut crate::render_pipeline::LayerDrawSource<'_>> =
            has_emote_commands.then_some(&mut content_source);
        let text_for: Option<&mut crate::render_pipeline::LayerDrawSource<'_>> =
            has_text_commands.then_some(&mut text_source);
        let pipeline = RenderPipeline::new(&self.compositor);
        let mut frame = if let Some((scene, clock_ms)) = scene_snapshot {
            pipeline.build_scene_with_content(
                scene,
                clock_ms,
                &mut *self.gpu,
                content_for,
                text_for,
            )
        } else if include_transition {
            pipeline.build_composited_with_content(&mut *self.gpu, content_for, text_for)
        } else {
            pipeline.build_with_content(&mut *self.gpu, content_for, text_for)
        };
        #[cfg(feature = "ffmpeg")]
        self.media_session.append_fullscreen_texture(
            &mut frame,
            &mut *self.gpu,
            self.stage_w,
            self.stage_h,
        );
        frame.materialize_stencil_groups(crate::render_pipeline::shader::ALPHA_MASK_SHADER);
        let mut used_files = scene_snapshot
            .map(|(scene, _)| scene.collect_files())
            .unwrap_or_else(|| self.compositor.scene().collect_files());
        // 文本 atlas 不在场景树里，显式保活防止被 retain 驱逐。
        // 视频图层纹理无需保活：播放期间 set_layer_file 把它挂在场景树上。
        if let Some(renderer) = self.text_renderer.as_ref() {
            used_files.extend(renderer.retained_texture_names());
        }
        used_files.extend(emote_files);
        #[cfg(feature = "ffmpeg")]
        if self.media_session.is_enabled() {
            used_files.insert(super::media_session::FULLSCREEN_VIDEO_TEXTURE.to_string());
        }
        for f in RenderPipeline::new(&self.compositor).retained_files() {
            used_files.insert(f);
        }
        used_files.extend(super::project::BUILTIN_TEXTURES.map(|(name, _)| name.to_owned()));
        self.gpu.retain(&used_files);
        (frame, text_layer_count, text_command_count)
    }

    /// 每帧驱动 glyph 点击等待图标的显隐。
    ///
    /// 仅在处于点击等待（[wt]/[wt0] → `WaitReason::Generic`/`Generic0`）且当前页
    /// 文本已逐字显出完毕时显示图标；退出等待或文本仍在逐字时隐藏。位置与图层由
    /// 文本子系统的 `click_wait_icon_placement` 决定（[glyph] 未配置图标图层则不显）。
    ///
    /// page_end 判定：解释器目前不区分行末/页末等待（两者都是 Generic），此处一律
    /// 按行末处理（page_end=false，用 [glyph] 的 layer）。精确的页末检测需解释器透传
    /// rp 换页信号，见任务 skipped 说明。
    fn drive_click_wait_icon(&mut self) -> bool {
        let show =
            wait_reason_is_click_wait(self.wait_reason.as_ref()) && self.is_text_reveal_complete();
        if show {
            self.enter_click_wait_icon(false)
        } else {
            self.exit_click_wait_icon()
        }
    }
}

fn resize_rgba_linear(
    source: &[u8],
    source_size: Extent2D,
    output: &mut [u8],
    output_size: Extent2D,
) -> bool {
    let Some(source) =
        image::RgbaImage::from_raw(source_size.width, source_size.height, source.to_vec())
    else {
        return false;
    };
    let resized = image::imageops::resize(
        &source,
        output_size.width,
        output_size.height,
        image::imageops::FilterType::Triangle,
    );
    output.copy_from_slice(resized.as_raw());
    true
}

fn record_render_region(
    profile: &mut crate::profiler::FrameProfile,
    region: RenderRegion,
    stage_w: u32,
    stage_h: u32,
) {
    profile.rendered = true;
    profile.stage_pixels = stage_w as u64 * stage_h as u64;
    profile.damage_pixels = match region {
        RenderRegion::Full => profile.stage_pixels,
        RenderRegion::Rect([_, _, width, height]) => {
            let width = width.max(0.0).min(stage_w as f32);
            let height = height.max(0.0).min(stage_h as f32);
            (width * height).round() as u64
        }
    };
}

/// 是否处于点击等待（行末/页末点击继续）。[wt]/[wt0] 建立 Generic/Generic0；
/// 定时/停止/媒体同步类等待不算点击等待，不驱动等待图标。
fn wait_reason_is_click_wait(reason: Option<&WaitReason>) -> bool {
    matches!(
        reason,
        Some(WaitReason::Generic) | Some(WaitReason::Generic0)
    )
}

fn frame_requires_render(
    previous: Option<&DrawList>,
    previous_texture_revision: u64,
    current: &DrawList,
    current_texture_revision: u64,
) -> bool {
    previous != Some(current) || previous_texture_revision != current_texture_revision
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum DamageDecision {
    Skip,
    Partial([f32; 4]),
    Full,
}

fn frame_damage(
    previous: Option<&DrawList>,
    previous_texture_revision: u64,
    current: &DrawList,
    current_texture_revision: u64,
    changed_textures: &std::collections::HashSet<crate::render_pipeline::draw::TextureId>,
    opaque_textures: &std::collections::HashSet<crate::render_pipeline::draw::TextureId>,
    stage_width: u32,
    stage_height: u32,
) -> DamageDecision {
    let Some(previous) = previous else {
        return DamageDecision::Full;
    };
    let mut damage: Option<[f32; 4]> = None;
    let mut changed_keys = std::collections::HashSet::new();
    if previous.command_keys.iter().any(Option::is_some)
        || current.command_keys.iter().any(Option::is_some)
    {
        if accumulate_keyed_damage(
            previous,
            current,
            changed_textures,
            opaque_textures,
            &mut changed_keys,
            &mut damage,
        )
        .is_none()
        {
            return DamageDecision::Full;
        }
    } else {
        if accumulate_positional_damage(
            previous,
            current,
            changed_textures,
            opaque_textures,
            &mut damage,
        )
        .is_none()
        {
            return DamageDecision::Full;
        }
    }
    if accumulate_shader_group_damage(
        previous,
        current,
        changed_textures,
        opaque_textures,
        &changed_keys,
        &mut damage,
    )
    .is_none()
    {
        return DamageDecision::Full;
    }

    // A provider generation changed without identifying a sampled texture.
    // Keep the conservative full redraw for unknown invalidations such as a
    // cache eviction; ordinary uploads are localized by `changed_textures`.
    if damage.is_none()
        && previous_texture_revision != current_texture_revision
        && changed_textures.is_empty()
    {
        return DamageDecision::Full;
    }

    let Some([x, y, width, height]) = damage else {
        return DamageDecision::Skip;
    };
    let x0 = (x - 2.0).floor().max(0.0);
    let y0 = (y - 2.0).floor().max(0.0);
    let x1 = (x + width + 2.0).ceil().min(stage_width as f32);
    let y1 = (y + height + 2.0).ceil().min(stage_height as f32);
    if x1 <= x0 || y1 <= y0 {
        return DamageDecision::Skip;
    }
    let damage = [x0, y0, x1 - x0, y1 - y0];
    let stage_area = stage_width as f32 * stage_height as f32;
    let damage_area = damage[2] * damage[3];
    if damage_area < stage_area * 0.8 {
        DamageDecision::Partial(damage)
    } else {
        DamageDecision::Full
    }
}

fn accumulate_keyed_damage(
    previous: &DrawList,
    current: &DrawList,
    changed_textures: &std::collections::HashSet<crate::render_pipeline::draw::TextureId>,
    opaque_textures: &std::collections::HashSet<crate::render_pipeline::draw::TextureId>,
    changed_keys: &mut std::collections::HashSet<crate::render_pipeline::draw::DrawCommandKey>,
    damage: &mut Option<[f32; 4]>,
) -> Option<()> {
    use std::collections::HashMap;

    let mut old_by_key = HashMap::new();
    let mut new_by_key = HashMap::new();
    for (index, command) in previous.commands.iter().enumerate() {
        if let Some(key) = previous.command_key(index)
            && old_by_key.insert(key, (index, command)).is_some()
        {
            return None;
        }
    }
    for (index, command) in current.commands.iter().enumerate() {
        if let Some(key) = current.command_key(index)
            && new_by_key.insert(key, (index, command)).is_some()
        {
            return None;
        }
    }

    // Insertion/removal keeps the relative order of surviving layers and is
    // safe to localize. A real z-order change can affect every overlap between
    // reordered layers, so retain the conservative full redraw for that case.
    let old_common_order = previous
        .command_keys
        .iter()
        .filter_map(Option::as_ref)
        .filter(|key| new_by_key.contains_key(key))
        .collect::<Vec<_>>();
    let new_common_order = current
        .command_keys
        .iter()
        .filter_map(Option::as_ref)
        .filter(|key| old_by_key.contains_key(key))
        .collect::<Vec<_>>();
    if old_common_order != new_common_order {
        return None;
    }

    for (&key, &(old_index, old)) in &old_by_key {
        let new = new_by_key.get(key).copied();
        if accumulate_command_pair(
            Some((previous, old_index, old)),
            new.map(|(index, command)| (current, index, command)),
            changed_textures,
            opaque_textures,
            damage,
        )? {
            changed_keys.insert(key.clone());
        }
    }
    for (&key, &(new_index, new)) in &new_by_key {
        if !old_by_key.contains_key(key) {
            if accumulate_command_pair(
                None,
                Some((current, new_index, new)),
                changed_textures,
                opaque_textures,
                damage,
            )? {
                changed_keys.insert(key.clone());
            }
        }
    }

    let old_anonymous = previous
        .commands
        .iter()
        .enumerate()
        .filter_map(|(index, command)| {
            previous
                .command_key(index)
                .is_none()
                .then_some((index, command))
        })
        .collect::<Vec<_>>();
    let new_anonymous = current
        .commands
        .iter()
        .enumerate()
        .filter_map(|(index, command)| {
            current
                .command_key(index)
                .is_none()
                .then_some((index, command))
        })
        .collect::<Vec<_>>();
    for index in 0..old_anonymous.len().max(new_anonymous.len()) {
        let _ = accumulate_command_pair(
            old_anonymous
                .get(index)
                .map(|&(command_index, command)| (previous, command_index, command)),
            new_anonymous
                .get(index)
                .map(|&(command_index, command)| (current, command_index, command)),
            changed_textures,
            opaque_textures,
            damage,
        )?;
    }
    Some(())
}

fn accumulate_positional_damage(
    previous: &DrawList,
    current: &DrawList,
    changed_textures: &std::collections::HashSet<crate::render_pipeline::draw::TextureId>,
    opaque_textures: &std::collections::HashSet<crate::render_pipeline::draw::TextureId>,
    damage: &mut Option<[f32; 4]>,
) -> Option<()> {
    for index in 0..previous.commands.len().max(current.commands.len()) {
        let _ = accumulate_command_pair(
            previous
                .commands
                .get(index)
                .map(|command| (previous, index, command)),
            current
                .commands
                .get(index)
                .map(|command| (current, index, command)),
            changed_textures,
            opaque_textures,
            damage,
        )?;
    }
    Some(())
}

fn accumulate_command_pair(
    old: Option<CommandAt<'_>>,
    new: Option<CommandAt<'_>>,
    changed_textures: &std::collections::HashSet<crate::render_pipeline::draw::TextureId>,
    opaque_textures: &std::collections::HashSet<crate::render_pipeline::draw::TextureId>,
    damage: &mut Option<[f32; 4]>,
) -> Option<bool> {
    let sampled_texture_changed = old
        .into_iter()
        .chain(new)
        .any(|(_, _, command)| command_samples_changed_texture(command, changed_textures));
    if old.map(|(_, _, command)| command) == new.map(|(_, _, command)| command)
        && !sampled_texture_changed
    {
        return Some(false);
    }
    for (frame, index, command) in [old, new].into_iter().flatten() {
        let bounds = command_bounds(command)?;
        if command_is_fully_occluded(frame, index, bounds, opaque_textures) {
            continue;
        }
        *damage = Some(match *damage {
            Some(existing) => union_rect(existing, bounds),
            None => bounds,
        });
    }
    Some(true)
}

type CommandAt<'a> = (
    &'a DrawList,
    usize,
    &'a crate::render_pipeline::draw::DrawCommand,
);

fn command_is_fully_occluded(
    frame: &DrawList,
    index: usize,
    bounds: [f32; 4],
    opaque_textures: &std::collections::HashSet<crate::render_pipeline::draw::TextureId>,
) -> bool {
    let mut uncovered = vec![bounds];
    for (occluder_index, occluder) in frame.commands.iter().enumerate().skip(index + 1) {
        let Some(cover) = opaque_occluder_bounds(frame, occluder_index, occluder, opaque_textures)
        else {
            continue;
        };
        uncovered = uncovered
            .into_iter()
            .flat_map(|rect| subtract_rect(rect, cover))
            .collect();
        if uncovered.is_empty() {
            return true;
        }
        // A highly fragmented cover is unusual for this engine. Stop
        // conservatively instead of spending unbounded time in frame damage.
        if uncovered.len() > 64 {
            return false;
        }
    }
    false
}

fn opaque_occluder_bounds(
    frame: &DrawList,
    index: usize,
    command: &crate::render_pipeline::draw::DrawCommand,
    opaque_textures: &std::collections::HashSet<crate::render_pipeline::draw::TextureId>,
) -> Option<[f32; 4]> {
    if command.opacity < 1.0
        || !command.opacity.is_finite()
        || !matches!(
            command.blend,
            crate::render_pipeline::draw::BlendMode::Alpha
                | crate::render_pipeline::draw::BlendMode::PremultipliedAlpha
        )
        || command.shader.is_some()
        || command.mesh.is_some()
        || command.stencil.is_some()
        || !opaque_textures.contains(&command.texture)
        || frame
            .shader_groups
            .iter()
            .any(|group| group.start <= index && index < group.end)
    {
        return None;
    }
    let matrix = command.transform.matrix2;
    if matrix.x_axis.y.abs() > 1.0e-5 || matrix.y_axis.x.abs() > 1.0e-5 {
        return None;
    }
    command_bounds(command)
}

fn subtract_rect(rect: [f32; 4], cover: [f32; 4]) -> Vec<[f32; 4]> {
    let Some(overlap) = intersect_rect(rect, cover) else {
        return vec![rect];
    };
    let [x, y, width, height] = rect;
    let [ox, oy, ow, oh] = overlap;
    let right = x + width;
    let bottom = y + height;
    let overlap_right = ox + ow;
    let overlap_bottom = oy + oh;
    let mut remaining = Vec::with_capacity(4);
    if oy > y {
        remaining.push([x, y, width, oy - y]);
    }
    if overlap_bottom < bottom {
        remaining.push([x, overlap_bottom, width, bottom - overlap_bottom]);
    }
    if ox > x {
        remaining.push([x, oy, ox - x, oh]);
    }
    if overlap_right < right {
        remaining.push([overlap_right, oy, right - overlap_right, oh]);
    }
    remaining
}

fn accumulate_shader_group_damage(
    previous: &DrawList,
    current: &DrawList,
    changed_textures: &std::collections::HashSet<crate::render_pipeline::draw::TextureId>,
    opaque_textures: &std::collections::HashSet<crate::render_pipeline::draw::TextureId>,
    changed_keys: &std::collections::HashSet<crate::render_pipeline::draw::DrawCommandKey>,
    damage: &mut Option<[f32; 4]>,
) -> Option<()> {
    use crate::render_pipeline::draw::{ShaderGroup, ShaderGroupKey};
    use std::collections::HashMap;

    let mut old_by_key: HashMap<&ShaderGroupKey, &ShaderGroup> = HashMap::new();
    let mut new_by_key: HashMap<&ShaderGroupKey, &ShaderGroup> = HashMap::new();
    for group in &previous.shader_groups {
        if let Some(key) = group.key.as_ref()
            && old_by_key.insert(key, group).is_some()
        {
            return None;
        }
    }
    for group in &current.shader_groups {
        if let Some(key) = group.key.as_ref()
            && new_by_key.insert(key, group).is_some()
        {
            return None;
        }
    }

    let old_anonymous = previous
        .shader_groups
        .iter()
        .filter(|group| group.key.is_none())
        .collect::<Vec<_>>();
    let new_anonymous = current
        .shader_groups
        .iter()
        .filter(|group| group.key.is_none())
        .collect::<Vec<_>>();
    if old_anonymous != new_anonymous {
        return None;
    }

    for (&key, &old) in &old_by_key {
        let new = new_by_key.get(key).copied();
        let semantic_changed = match new {
            Some(new) => {
                shader_group_semantics_changed(previous, old, current, new, changed_textures)?
            }
            None => true,
        };
        let member_changed = group_contains_changed_key(previous, old, changed_keys)?;
        let unsafe_member_change = member_changed && !shader_group_is_pixel_local(old);
        if semantic_changed || unsafe_member_change {
            accumulate_group_bounds(previous, old, opaque_textures, damage)?;
            if let Some(new) = new {
                accumulate_group_bounds(current, new, opaque_textures, damage)?;
            }
        }
    }
    for (&key, &new) in &new_by_key {
        if old_by_key.contains_key(key) {
            continue;
        }
        accumulate_group_bounds(current, new, opaque_textures, damage)?;
    }
    Some(())
}

fn shader_group_semantics_changed(
    old_frame: &DrawList,
    old: &crate::render_pipeline::draw::ShaderGroup,
    new_frame: &DrawList,
    new: &crate::render_pipeline::draw::ShaderGroup,
    changed_textures: &std::collections::HashSet<crate::render_pipeline::draw::TextureId>,
) -> Option<bool> {
    if old.effect != new.effect || old.clip_bounds != new.clip_bounds {
        return Some(true);
    }
    if effect_samples_changed_texture(&old.effect, changed_textures)
        || effect_samples_changed_texture(&new.effect, changed_textures)
    {
        return Some(true);
    }
    let old_masks = group_masks(old_frame, old)?;
    let new_masks = group_masks(new_frame, new)?;
    Some(
        old_masks != new_masks
            || old_masks
                .iter()
                .chain(new_masks.iter())
                .any(|command| command_samples_changed_texture(command, changed_textures)),
    )
}

fn group_masks<'a>(
    frame: &'a DrawList,
    group: &crate::render_pipeline::draw::ShaderGroup,
) -> Option<&'a [crate::render_pipeline::draw::DrawCommand]> {
    match group.mask_range {
        Some([start, end]) => frame.mask_commands.get(start..end),
        None => Some(&[]),
    }
}

fn group_contains_changed_key(
    frame: &DrawList,
    group: &crate::render_pipeline::draw::ShaderGroup,
    changed_keys: &std::collections::HashSet<crate::render_pipeline::draw::DrawCommandKey>,
) -> Option<bool> {
    let keys = frame.command_keys.get(group.start..group.end)?;
    Some(keys.iter().flatten().any(|key| changed_keys.contains(key)))
}

fn shader_group_is_pixel_local(group: &crate::render_pipeline::draw::ShaderGroup) -> bool {
    matches!(
        group.effect.name.as_str(),
        crate::render_pipeline::shader::ALPHA_MASK_SHADER
            | crate::render_pipeline::shader::GROUP_COMPOSITE_SHADER
    )
}

fn effect_samples_changed_texture(
    effect: &crate::render_pipeline::draw::ShaderEffect,
    changed_textures: &std::collections::HashSet<crate::render_pipeline::draw::TextureId>,
) -> bool {
    effect
        .mask_texture
        .into_iter()
        .chain(effect.user_texture)
        .any(|texture| changed_textures.contains(&texture))
}

fn command_samples_changed_texture(
    command: &crate::render_pipeline::draw::DrawCommand,
    changed_textures: &std::collections::HashSet<crate::render_pipeline::draw::TextureId>,
) -> bool {
    changed_textures.contains(&command.texture)
        || command
            .shader
            .as_ref()
            .is_some_and(|effect| effect_samples_changed_texture(effect, changed_textures))
}

fn accumulate_group_bounds(
    frame: &DrawList,
    group: &crate::render_pipeline::draw::ShaderGroup,
    opaque_textures: &std::collections::HashSet<crate::render_pipeline::draw::TextureId>,
    damage: &mut Option<[f32; 4]>,
) -> Option<()> {
    let bounds = if let Some(clip) = group.clip_bounds {
        clip
    } else if shader_group_is_pixel_local(group) {
        let mut bounds = None;
        for command in frame.commands.get(group.start..group.end)? {
            let command_bounds = command_bounds(command)?;
            bounds = Some(match bounds {
                Some(existing) => union_rect(existing, command_bounds),
                None => command_bounds,
            });
        }
        bounds?
    } else {
        return None;
    };
    if group.end > group.start
        && command_is_fully_occluded(frame, group.end - 1, bounds, opaque_textures)
    {
        return Some(());
    }
    *damage = Some(match *damage {
        Some(existing) => union_rect(existing, bounds),
        None => bounds,
    });
    Some(())
}

fn command_bounds(command: &crate::render_pipeline::draw::DrawCommand) -> Option<[f32; 4]> {
    let width = command.clip.quad_size[0];
    let height = command.clip.quad_size[1];
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return None;
    }
    let quad_corners = [
        glam::Vec2::ZERO,
        glam::Vec2::new(width, 0.0),
        glam::Vec2::new(width, height),
        glam::Vec2::new(0.0, height),
    ];
    let mesh_points = command.mesh.as_ref().and_then(|mesh| {
        (!mesh.vertices.is_empty()).then(|| {
            mesh.vertices
                .iter()
                .map(|vertex| glam::Vec2::new(vertex[0], vertex[1]))
                .collect::<Vec<_>>()
        })
    });
    let points: &[glam::Vec2] = mesh_points.as_deref().unwrap_or(&quad_corners);
    let mut min = glam::Vec2::splat(f32::INFINITY);
    let mut max = glam::Vec2::splat(f32::NEG_INFINITY);
    for &local_point in points {
        let point = command.transform.transform_point2(local_point);
        min = min.min(point);
        max = max.max(point);
    }
    let mut bounds = [min.x, min.y, max.x - min.x, max.y - min.y];
    if let Some(clip) = command.clip_bounds {
        bounds = intersect_rect(bounds, clip)?;
    }
    bounds
        .iter()
        .all(|value| value.is_finite())
        .then_some(bounds)
}

fn intersect_rect(left: [f32; 4], right: [f32; 4]) -> Option<[f32; 4]> {
    let x0 = left[0].max(right[0]);
    let y0 = left[1].max(right[1]);
    let x1 = (left[0] + left[2]).min(right[0] + right[2]);
    let y1 = (left[1] + left[3]).min(right[1] + right[3]);
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1 - x0, y1 - y0])
}

fn union_rect(left: [f32; 4], right: [f32; 4]) -> [f32; 4] {
    let x0 = left[0].min(right[0]);
    let y0 = left[1].min(right[1]);
    let x1 = (left[0] + left[2]).max(right[0] + right[2]);
    let y1 = (left[1] + left[3]).max(right[1] + right[3]);
    [x0, y0, x1 - x0, y1 - y0]
}

#[cfg(test)]
mod tests {
    use super::{
        DamageDecision, command_bounds, frame_damage, frame_requires_render, resize_rgba_linear,
        wait_reason_is_click_wait,
    };
    use crate::backend::Extent2D;
    use crate::render_pipeline::draw::{
        BlendMode, ClipRect, ColorFilter, DrawCommand, DrawList, DrawMesh, LayerCommandKind,
        LayerShaderGroupKind, ShaderEffect, ShaderGroup, ShaderGroupKey, TextureId, TextureInfo,
    };
    use asb_interpreter::event::WaitReason;
    use std::collections::HashSet;

    #[test]
    fn scaled_scene_readback_returns_output_sized_rgba() {
        let mut output = vec![0; 2 * 2 * 4];
        assert!(resize_rgba_linear(
            &[12, 34, 56, 255],
            Extent2D::new(1, 1),
            &mut output,
            Extent2D::new(2, 2),
        ));
        assert!(
            output
                .chunks_exact(4)
                .all(|pixel| pixel == [12, 34, 56, 255])
        );
    }

    #[test]
    fn click_wait_covers_generic_variants_only() {
        assert!(wait_reason_is_click_wait(Some(&WaitReason::Generic)));
        assert!(wait_reason_is_click_wait(Some(&WaitReason::Generic0)));
        assert!(!wait_reason_is_click_wait(None));
        assert!(!wait_reason_is_click_wait(Some(&WaitReason::Timed {
            milliseconds: 100,
            input: 1,
        })));
        assert!(!wait_reason_is_click_wait(Some(&WaitReason::Stop {
            reason: None,
        })));
        assert!(!wait_reason_is_click_wait(Some(&WaitReason::KeyWait {
            buttons: vec![],
        })));
    }

    #[test]
    fn unchanged_draw_list_and_textures_skip_rendering() {
        let frame = DrawList::default();
        assert!(frame_requires_render(None, 0, &frame, 0));
        assert!(!frame_requires_render(Some(&frame), 7, &frame, 7));
        assert!(frame_requires_render(Some(&frame), 7, &frame, 8));
    }

    fn quad(x: f32, y: f32) -> DrawCommand {
        let size = TextureInfo {
            width: 30,
            height: 40,
        };
        DrawCommand {
            texture: TextureId(1),
            size,
            transform: glam::Affine2::from_translation(glam::Vec2::new(x, y)),
            opacity: 1.0,
            blend: BlendMode::Alpha,
            color: ColorFilter::default(),
            clip: ClipRect::full(size),
            clip_bounds: None,
            shader: None,
            mesh: None,
            stencil: None,
            native_emote: None,
        }
    }

    #[test]
    fn moved_quad_damages_old_and_new_bounds_only() {
        let mut old = DrawList::new();
        old.push(quad(10.0, 20.0));
        let mut new = DrawList::new();
        new.push(quad(15.0, 20.0));

        assert_eq!(
            frame_damage(
                Some(&old),
                4,
                &new,
                4,
                &HashSet::new(),
                &HashSet::new(),
                100,
                100,
            ),
            DamageDecision::Partial([8.0, 18.0, 39.0, 44.0])
        );
    }

    #[test]
    fn texture_upload_and_direct_shader_change_stay_within_command_bounds() {
        let mut old = DrawList::new();
        old.push(quad(10.0, 20.0));
        let changed_textures = HashSet::from([TextureId(1)]);
        assert_eq!(
            frame_damage(
                Some(&old),
                4,
                &old,
                5,
                &changed_textures,
                &HashSet::new(),
                100,
                100,
            ),
            DamageDecision::Partial([8.0, 18.0, 34.0, 44.0])
        );

        let mut new = old.clone();
        new.commands[0].shader = Some(crate::render_pipeline::draw::ShaderEffect {
            name: "effect".into(),
            uniforms: Default::default(),
            mask_texture: None,
            user_texture: None,
        });
        assert_eq!(
            frame_damage(
                Some(&old),
                4,
                &new,
                4,
                &HashSet::new(),
                &HashSet::new(),
                100,
                100,
            ),
            DamageDecision::Partial([8.0, 18.0, 34.0, 44.0])
        );
    }

    fn shader_group(start: usize, end: usize, layer_id: &str, name: &str) -> ShaderGroup {
        ShaderGroup {
            key: Some(ShaderGroupKey::Layer {
                layer_id: layer_id.to_owned(),
                kind: LayerShaderGroupKind::Declared,
            }),
            start,
            end,
            effect: ShaderEffect {
                name: name.to_owned(),
                uniforms: Default::default(),
                mask_texture: None,
                user_texture: None,
            },
            clip_bounds: None,
            mask_range: None,
        }
    }

    #[test]
    fn static_shader_group_does_not_expand_unrelated_hover_damage() {
        let mut old = DrawList::new();
        old.push_layer("background", LayerCommandKind::Visual, 0, quad(0.0, 0.0));
        old.push_layer("button", LayerCommandKind::Visual, 0, quad(60.0, 20.0));
        old.push_shader_group(shader_group(0, 1, "background", "custom-effect"));

        let mut new = old.clone();
        new.commands[1].opacity = 0.5;

        assert_eq!(
            frame_damage(
                Some(&old),
                4,
                &new,
                4,
                &HashSet::new(),
                &HashSet::new(),
                120,
                100,
            ),
            DamageDecision::Partial([58.0, 18.0, 34.0, 44.0])
        );
    }

    #[test]
    fn changed_member_of_unbounded_custom_shader_group_remains_conservative() {
        let mut old = DrawList::new();
        old.push_layer("button", LayerCommandKind::Visual, 0, quad(60.0, 20.0));
        old.push_shader_group(shader_group(0, 1, "button", "custom-effect"));

        let mut new = old.clone();
        new.commands[0].opacity = 0.5;

        assert_eq!(
            frame_damage(
                Some(&old),
                4,
                &new,
                4,
                &HashSet::new(),
                &HashSet::new(),
                120,
                100,
            ),
            DamageDecision::Full
        );
    }

    #[test]
    fn changed_member_of_builtin_group_uses_command_bounds() {
        let mut old = DrawList::new();
        old.push_layer("button", LayerCommandKind::Visual, 0, quad(60.0, 20.0));
        old.push_shader_group(shader_group(
            0,
            1,
            "button",
            crate::render_pipeline::shader::GROUP_COMPOSITE_SHADER,
        ));

        let mut new = old.clone();
        new.commands[0].opacity = 0.5;

        assert_eq!(
            frame_damage(
                Some(&old),
                4,
                &new,
                4,
                &HashSet::new(),
                &HashSet::new(),
                120,
                100,
            ),
            DamageDecision::Partial([58.0, 18.0, 34.0, 44.0])
        );
    }

    #[test]
    fn texture_change_fully_covered_by_opaque_upper_layer_skips_rendering() {
        let mut frame = DrawList::new();
        frame.push_layer("animated", LayerCommandKind::Visual, 0, quad(10.0, 20.0));
        let mut cover = quad(10.0, 20.0);
        cover.texture = TextureId(2);
        frame.push_layer("cover", LayerCommandKind::Visual, 0, cover);

        assert_eq!(
            frame_damage(
                Some(&frame),
                4,
                &frame,
                5,
                &HashSet::from([TextureId(1)]),
                &HashSet::from([TextureId(2)]),
                100,
                100,
            ),
            DamageDecision::Skip
        );
    }

    #[test]
    fn multiple_opaque_upper_layers_can_jointly_cover_damage() {
        let mut frame = DrawList::new();
        frame.push_layer("animated", LayerCommandKind::Visual, 0, quad(10.0, 20.0));
        let mut left = quad(10.0, 20.0);
        left.texture = TextureId(2);
        left.clip.quad_size = [15.0, 40.0];
        frame.push_layer("left-cover", LayerCommandKind::Visual, 0, left);
        let mut right = quad(25.0, 20.0);
        right.texture = TextureId(3);
        right.clip.quad_size = [15.0, 40.0];
        frame.push_layer("right-cover", LayerCommandKind::Visual, 0, right);

        assert_eq!(
            frame_damage(
                Some(&frame),
                4,
                &frame,
                5,
                &HashSet::from([TextureId(1)]),
                &HashSet::from([TextureId(2), TextureId(3)]),
                100,
                100,
            ),
            DamageDecision::Skip
        );
    }

    #[test]
    fn translucent_upper_layer_does_not_hide_texture_damage() {
        let mut frame = DrawList::new();
        frame.push_layer("animated", LayerCommandKind::Visual, 0, quad(10.0, 20.0));
        let mut cover = quad(10.0, 20.0);
        cover.texture = TextureId(2);
        cover.opacity = 0.5;
        frame.push_layer("cover", LayerCommandKind::Visual, 0, cover);

        assert_eq!(
            frame_damage(
                Some(&frame),
                4,
                &frame,
                5,
                &HashSet::from([TextureId(1)]),
                &HashSet::from([TextureId(2)]),
                100,
                100,
            ),
            DamageDecision::Partial([8.0, 18.0, 34.0, 44.0])
        );
    }

    #[test]
    fn shader_group_member_is_not_assumed_to_be_an_opaque_cover() {
        let mut frame = DrawList::new();
        frame.push_layer("animated", LayerCommandKind::Visual, 0, quad(10.0, 20.0));
        let mut cover = quad(10.0, 20.0);
        cover.texture = TextureId(2);
        frame.push_layer("cover", LayerCommandKind::Visual, 0, cover);
        frame.push_shader_group(shader_group(
            1,
            2,
            "cover",
            crate::render_pipeline::shader::GROUP_COMPOSITE_SHADER,
        ));

        assert_eq!(
            frame_damage(
                Some(&frame),
                4,
                &frame,
                5,
                &HashSet::from([TextureId(1)]),
                &HashSet::from([TextureId(2)]),
                100,
                100,
            ),
            DamageDecision::Partial([8.0, 18.0, 34.0, 44.0])
        );
    }

    #[test]
    fn inserted_layer_command_does_not_dirty_shifted_following_layers() {
        let mut old = DrawList::new();
        old.push_layer("a", LayerCommandKind::Visual, 0, quad(0.0, 20.0));
        old.push_layer("c", LayerCommandKind::Visual, 0, quad(140.0, 20.0));

        let mut new = DrawList::new();
        new.push_layer("a", LayerCommandKind::Visual, 0, quad(0.0, 20.0));
        new.push_layer("b", LayerCommandKind::Visual, 0, quad(50.0, 20.0));
        new.push_layer("c", LayerCommandKind::Visual, 0, quad(140.0, 20.0));

        assert_eq!(
            frame_damage(
                Some(&old),
                4,
                &new,
                4,
                &HashSet::new(),
                &HashSet::new(),
                200,
                100,
            ),
            DamageDecision::Partial([48.0, 18.0, 34.0, 44.0])
        );
    }

    #[test]
    fn reordered_layers_keep_conservative_full_damage() {
        let mut old = DrawList::new();
        old.push_layer("a", LayerCommandKind::Visual, 0, quad(0.0, 20.0));
        old.push_layer("b", LayerCommandKind::Visual, 0, quad(50.0, 20.0));
        let mut new = DrawList::new();
        new.push_layer("b", LayerCommandKind::Visual, 0, quad(50.0, 20.0));
        new.push_layer("a", LayerCommandKind::Visual, 0, quad(0.0, 20.0));

        assert_eq!(
            frame_damage(
                Some(&old),
                4,
                &new,
                4,
                &HashSet::new(),
                &HashSet::new(),
                200,
                100,
            ),
            DamageDecision::Full
        );
    }

    #[test]
    fn mesh_damage_uses_deformed_vertex_bounds() {
        let mut command = quad(10.0, 20.0);
        command.mesh = Some(DrawMesh {
            vertices: vec![
                [5.0, 5.0, 0.0, 0.0],
                [15.0, 5.0, 1.0, 0.0],
                [15.0, 12.0, 1.0, 1.0],
            ]
            .into(),
        });
        assert_eq!(command_bounds(&command), Some([15.0, 25.0, 10.0, 7.0]));
    }
}
