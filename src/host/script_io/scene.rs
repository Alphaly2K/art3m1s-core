use super::*;
use crate::compositor::query::layer_info_entry;
use crate::compositor::{Compositor, TextureInfo, TweenHandler};
use crate::host::frame::FrameTexture;
use crate::host::input::InputFrame;
use crate::host::media::VideoFrame;
use crate::video_layer::{
    VIDEO_LAYER_TEXTURE_PREFIX, is_video_layer_texture_name, video_layer_texture_name,
};
use asb_interpreter::event::{LayerEvent, WaitReason};
use asb_interpreter::lua_engine::EngineCallbacks;
use std::collections::HashSet;
use std::io::Cursor;
use std::sync::{Arc, Mutex};

mod edit;
mod emote;
mod frames;
mod pointer;
mod shader;
mod text;
pub(super) use edit::EditSnapshot;
pub(super) use edit::LayerEdits;
pub(super) use shader::SceneShaders;
pub(super) use shader::{shader_language, shader_language_name, supports_shader_asset};
pub(super) use text::FontRead;

const MAX_TEXTURES: usize = 4096;
const MAX_TEXTURE_BYTES: usize = 128 * 1024 * 1024;
const MAX_IMAGE_BYTES: u64 = 64 * 1024 * 1024;

impl ScriptIoSession {
    pub(in crate::host) fn open_queued_project(
        &mut self,
        ini: &[u8],
        platform: &str,
        reported_os: Option<&str>,
    ) -> Result<u64, ScriptIoError> {
        let epoch = self.open_project(ini, platform, reported_os)?;
        let scene = SceneCallbacks(Arc::new(Mutex::new(SceneProjection {
            dirty: true,
            emote_enabled: self.emote_enabled,
            shader_caps: self.shader_caps,
            ..Default::default()
        })));
        let reduced_scene = scene.0.clone();
        self.scene = Some(SceneIo {
            scene: scene.0.clone(),
            pending: None,
            pending_font: None,
            pending_shader: None,
            clock_origin_ns: None,
            clock_base_ms: 0,
            tween_handlers: Vec::new(),
            pointer: Default::default(),
        });
        self.interpreter.set_engine_callbacks(Box::new(scene));
        self.interpreter.set_callback(move |event| match event {
            Event::Layer(_)
            | Event::LayerEventHandler { .. }
            | Event::SetEventHandler { .. }
            | Event::DelEventHandler { .. }
            | Event::LayerRename { .. }
            | Event::LayerEdit { .. }
            | Event::LayerTweenDelete { .. }
            | Event::Anime { .. } => {
                let mut scene = reduced_scene.lock().unwrap();
                if scene.missing_assets(&event).next().is_some() {
                    return CallbackResult::Pause;
                }
                scene.apply(&event);
                CallbackResult::Continue
            }
            Event::TweenSetStart => {
                let mut scene = reduced_scene.lock().unwrap();
                scene.group_sync_layers.clear();
                scene.apply(&event);
                CallbackResult::Continue
            }
            Event::TweenSetEnd => {
                let mut scene = reduced_scene.lock().unwrap();
                scene.apply(&event);
                if scene.group_sync_layers.is_empty() {
                    CallbackResult::Continue
                } else {
                    CallbackResult::Pause
                }
            }
            Event::LayerTween { sync, ref id, .. } => {
                let mut scene = reduced_scene.lock().unwrap();
                scene.apply(&event);
                if !sync {
                    CallbackResult::Continue
                } else if scene.compositor.collecting_tweens() {
                    scene.group_sync_layers.push(id.clone());
                    CallbackResult::Continue
                } else {
                    CallbackResult::Pause
                }
            }
            _ => CallbackResult::Pause,
        });
        Ok(epoch)
    }

    pub(super) fn scene_handlers_ready(&self) -> bool {
        matches!(self.shutdown, Shutdown::Open)
            && matches!(self.scenario_event, None | Some(Event::Wait { .. }))
            && (!self.audio.ready_handlers.is_empty()
                || !self.video.ready_handlers.is_empty()
                || self.scene.as_ref().is_some_and(|scene| {
                    !scene.tween_handlers.is_empty() || !scene.pointer.tags.is_empty()
                }))
    }

    pub(super) fn dispatch_scene_handlers(&mut self) -> Result<(), ScriptIoError> {
        if !self.scene_handlers_ready() {
            return Ok(());
        }
        let mut tags = std::mem::take(&mut self.audio.ready_handlers);
        tags.append(&mut self.video.ready_handlers);
        if let Some(scene) = self.scene.as_mut() {
            tags.append(&mut scene.pointer.tags);
            tags.extend(scene.tween_handlers.drain(..).flat_map(|h| {
                crate::script_handler::handler_tags(
                    h.handler.as_deref(),
                    h.file.as_deref(),
                    h.label.as_deref(),
                    h.call,
                    &h.extra_params,
                    &[],
                )
            }));
        }
        if !tags.is_empty() {
            if let Some(event) = self.scenario_event.take() {
                // An explicit target jump replaces the current script position.
                let allow_helper_return = tags.iter().any(|(tag, _)| tag == "calllua")
                    && tags.iter().all(|(tag, _)| tag != "jump");
                self.interpreter.park_wait_for_host_dispatch(
                    &event,
                    self.wait_start.take(),
                    allow_helper_return,
                )?;
            }
            self.interpreter.append_queued_tags(tags);
            self.completed = false;
        }
        Ok(())
    }

    pub(super) fn sync_tween_finished(&self) -> bool {
        let (
            Some(scene),
            Some(Event::Wait {
                reason: WaitReason::LayerTweens { layers },
            }),
        ) = (&self.scene, &self.scenario_event)
        else {
            return false;
        };
        let scene = scene.scene.lock().unwrap();
        layers.iter().all(|id| {
            scene
                .compositor
                .scene()
                .get(id)
                .is_none_or(|layer| layer.tweens.is_empty())
        })
    }
}

#[derive(Default)]
struct SceneProjection {
    compositor: Compositor,
    lua_volumes: audio::LuaVolumes,
    input: InputFrame,
    magic_paths: crate::magic_path::MagicPathTable,
    textures: HashMap<String, Option<Arc<FrameTexture>>>,
    texture_bytes: usize,
    texture_revision: u64,
    video_frames: HashMap<String, Arc<FrameTexture>>,
    pending_video_frames: HashMap<String, Arc<FrameTexture>>,
    video_revision: u64,
    edited: edit::LayerEdits,
    text: text::SceneText,
    emote: emote::SceneEmote,
    emote_enabled: bool,
    shaders: shader::SceneShaders,
    shader_caps: u64,
    dirty: bool,
    group_sync_layers: Vec<String>,
    pending_sync_layer_events: Vec<Event>,
}

enum QueryCompositor<'a> {
    Live(&'a Compositor),
    Projected(Box<Compositor>),
}

impl QueryCompositor<'_> {
    fn as_ref(&self) -> &Compositor {
        match self {
            Self::Live(compositor) => compositor,
            Self::Projected(compositor) => compositor,
        }
    }
}

impl SceneProjection {
    fn check_video_frame_budget(
        &self,
        id: &str,
        bytes: usize,
        budget: usize,
    ) -> Result<(), ProtocolError> {
        let used: usize = self
            .video_frames
            .values()
            .chain(
                self.pending_video_frames
                    .iter()
                    .filter_map(|(layer, pixels)| (layer != id).then_some(pixels)),
            )
            .map(|texture| texture.rgba.len())
            .sum();
        if bytes <= budget.saturating_sub(used) {
            return Ok(());
        }
        // An unchanged retry can only succeed if promoting the pending frames frees space.
        let after_step: usize = self
            .video_frames
            .iter()
            .filter_map(|(id, pixels)| {
                (!self.pending_video_frames.contains_key(id)).then_some(pixels)
            })
            .chain(self.pending_video_frames.values())
            .map(|texture| texture.rgba.len())
            .sum();
        if bytes <= budget.saturating_sub(after_step) {
            Err(ProtocolError::WouldBlock)
        } else {
            Err(ProtocolError::Limit)
        }
    }

    fn set_control_layer_visible(&mut self, id: &str, visible: bool) {
        self.apply(&Event::Layer(LayerEvent::SetProperty {
            id: id.to_owned(),
            property: "visible".into(),
            value: if visible { "1" } else { "0" }.into(),
        }));
    }

    fn apply(&mut self, event: &Event) {
        if let Event::LayerEdit { .. } = event {
            self.dirty |= self
                .edited
                .apply(self.compositor.scene(), &self.textures, event);
            return;
        }
        self.compositor.apply_event(event);
        if let Event::Layer(LayerEvent::Create { id, .. } | LayerEvent::Create2 { id, .. }) = event
        {
            self.edited.remove(id);
        }
        self.edited.retain_bound(self.compositor.scene());
        self.emote.retain(self.compositor.scene());
        self.dirty = true;
    }

    fn event_assets<'a>(&'a self, event: &'a Event) -> impl Iterator<Item = &'a str> {
        let files = match event {
            Event::Layer(LayerEvent::Create { file, .. } | LayerEvent::Create2 { file, .. }) => {
                [Some(file.as_str()), None, None]
            }
            Event::Layer(LayerEvent::SetProperties { id, properties }) => {
                let shader = properties
                    .get("shader")
                    .map(String::as_str)
                    .or_else(|| self.compositor.scene().get(id)?.props.shader.as_deref());
                let custom = shader.is_some_and(|name| !name.is_empty());
                let layer = self.compositor.scene().get(id);
                let binding = |name: &str| {
                    let value = properties
                        .get(name)
                        .or_else(|| layer?.props.custom.get(name))?;
                    Some(
                        self.compositor
                            .scene()
                            .get(value)
                            .and_then(|layer| layer.file.as_deref())
                            .unwrap_or(value.as_str()),
                    )
                };
                let mask = if custom {
                    (self.shader_caps != 0).then(|| binding("mask")).flatten()
                } else {
                    properties.get("mask").map(String::as_str)
                };
                [
                    mask,
                    properties
                        .get("intermediate_render_mask")
                        .map(String::as_str),
                    (custom && self.shader_caps != 0)
                        .then(|| binding("textureUser"))
                        .flatten(),
                ]
            }
            Event::Anime {
                mode, file, mask, ..
            } if matches!(mode.as_str(), "init" | "add") => [
                file.as_deref(),
                mask.as_deref()
                    .filter(|mask| Some(*mask) != file.as_deref()),
                None,
            ],
            Event::LayerEdit { mode, file, .. } if mode == "blend" => [file.as_deref(), None, None],
            _ => [None, None, None],
        };
        files
            .into_iter()
            .flatten()
            .filter(|file| !file.is_empty() && !is_video_layer_texture_name(file))
    }

    fn missing_assets<'a>(&'a self, event: &'a Event) -> impl Iterator<Item = &'a str> {
        self.event_assets(event)
            .filter(|file| !self.textures.contains_key(*file))
    }

    fn make_texture_room<'a>(
        &mut self,
        rgba_len: usize,
        protected: impl IntoIterator<Item = &'a str>,
    ) -> bool {
        if self.textures.len() >= MAX_TEXTURES || rgba_len > MAX_TEXTURE_BYTES - self.texture_bytes
        {
            let keep: HashSet<_> = scene_assets(self.compositor.scene(), self.shader_caps)
                .chain(self.edited.overlay_assets())
                .collect();
            let protected: HashSet<_> = protected.into_iter().collect();
            self.textures.retain(|key, texture| {
                if keep.contains(key.as_str()) || protected.contains(key.as_str()) {
                    return true;
                }
                self.texture_bytes -= texture.as_ref().map_or(0, |texture| texture.rgba.len());
                false
            });
        }
        self.textures.len() < MAX_TEXTURES && rgba_len <= MAX_TEXTURE_BYTES - self.texture_bytes
    }

    fn query_compositor(&self) -> QueryCompositor<'_> {
        if self.pending_sync_layer_events.is_empty() {
            return QueryCompositor::Live(&self.compositor);
        }
        let mut projected = Compositor::new();
        projected.sync_query_scene_from(&self.compositor);
        for event in &self.pending_sync_layer_events {
            projected.apply_event(event);
        }
        QueryCompositor::Projected(Box::new(projected))
    }

    fn missing_layer_info_assets(&self, id: Option<&str>) -> Vec<(String, String, String)> {
        let query = self.query_compositor();
        let compositor = query.as_ref();
        let now_ms = compositor.clock_ms();
        let mut seen = HashSet::new();
        let mut missing = Vec::new();
        let mut push_layer = |layer: &crate::compositor::Layer| {
            let props = crate::compositor::build::resolved_props(layer, now_ms);
            let needs_dimensions =
                props.clip_rect().is_none() && (props.width.is_none() || props.height.is_none());
            if !needs_dimensions {
                return;
            }
            let Some(file) = layer
                .file
                .as_deref()
                .filter(|file| !file.is_empty() && !is_video_layer_texture_name(file))
            else {
                return;
            };
            if self.textures.contains_key(file) || !seen.insert(file.to_owned()) {
                return;
            }
            let resolved = crate::magic_path::resolve_path(&self.magic_paths, file);
            missing.push((file.to_owned(), format!("{resolved}.png"), resolved));
        };
        if let Some(id) = id {
            if let Some(layer) = compositor.scene().get(id) {
                push_layer(layer);
            }
        } else {
            let mut layers: Vec<_> = compositor.scene().all_layers().collect();
            layers.sort_unstable_by(|a, b| a.id.cmp(&b.id));
            for layer in layers {
                push_layer(layer);
            }
        }
        missing
    }

    fn cache_layer_info_asset(
        &mut self,
        key: &str,
        bytes: Option<&[u8]>,
        final_attempt: bool,
    ) -> bool {
        let image = bytes.and_then(decode_texture);
        let has_image = image.is_some();
        let rgba_len = image.as_ref().map_or(0, |image| image.as_raw().len());
        let fits = self.make_texture_room(rgba_len, [key]);
        if has_image && fits {
            let texture = image.and_then(|image| {
                let (width, height) = image.dimensions();
                let rgba = image.into_raw().into_boxed_slice();
                let revision = self
                    .texture_revision
                    .checked_add(1)
                    .filter(|id| *id < emote::EMOTE_TEXTURE_BASE)?;
                self.texture_revision = revision;
                self.texture_bytes += rgba.len();
                Some(Arc::new(FrameTexture {
                    revision,
                    width,
                    height,
                    rgba,
                }))
            });
            if let Some(texture) = texture {
                let existing = self.textures.insert(key.to_owned(), Some(texture));
                if let Some(Some(prev)) = existing {
                    self.texture_bytes -= prev.rgba.len();
                }
                return true;
            }
        }
        if final_attempt && !has_image && fits {
            let existing = self.textures.insert(key.to_owned(), None);
            if let Some(Some(prev)) = existing {
                self.texture_bytes -= prev.rgba.len();
            }
        }
        false
    }

    fn layer_info(&self, layer: &crate::compositor::Layer) -> HashMap<String, String> {
        layer_info_entry(
            layer,
            self.compositor.clock_ms(),
            layer
                .file
                .as_deref()
                .and_then(|file| match file.strip_prefix(VIDEO_LAYER_TEXTURE_PREFIX) {
                    Some(id) => self.video_frames.get(id),
                    None => self.textures.get(file)?.as_ref(),
                })
                .map(|texture| TextureInfo {
                    width: texture.width,
                    height: texture.height,
                }),
        )
    }
}

#[derive(Default)]
struct SceneCallbacks(Arc<Mutex<SceneProjection>>);

impl SceneCallbacks {
    fn set_audio_volume(&self, channel: audio::LuaVolumeChannel, volume: f32) {
        self.0.lock().unwrap().lua_volumes.set(channel, volume);
    }
}

pub(super) struct SceneIo {
    scene: Arc<Mutex<SceneProjection>>,
    pending: Option<PendingAsset>,
    pending_font: Option<(Event, FontRead)>,
    pending_shader: Option<(String, String)>,
    clock_origin_ns: Option<u64>,
    clock_base_ms: u64,
    tween_handlers: Vec<TweenHandler>,
    pointer: pointer::PointerDispatch,
}

struct PendingAsset {
    event: Event,
    read: TextureRead,
    remaining: VecDeque<String>,
    protected: Vec<String>,
}

pub(super) enum AssetProgress {
    More(IoRequest),
    Transition(Event),
    Applied,
}

pub(super) struct TextureRead {
    file: String,
    exact_path: Option<String>,
    over_budget: bool,
}

impl TextureRead {
    fn start(file: String, paths: &crate::magic_path::MagicPathTable) -> (Self, IoRequest) {
        let path = crate::magic_path::resolve_path(paths, &file);
        let request = IoRequest::Read {
            path: format!("{path}.png"),
        };
        (
            Self {
                file,
                exact_path: Some(path),
                over_budget: false,
            },
            request,
        )
    }
}

impl SceneIo {
    pub(super) fn flush_lua_volumes(
        &self,
        transport: &mut SessionTransport,
    ) -> Result<(), ProtocolError> {
        self.scene.lock().unwrap().lua_volumes.flush(transport)
    }

    pub(super) fn set_control_layer_visible(&self, id: &str, visible: bool) {
        self.scene
            .lock()
            .unwrap()
            .set_control_layer_visible(id, visible);
    }

    pub(super) fn invalidate_texture(&self, key: &str) {
        let mut scene = self.scene.lock().unwrap();
        for key in [Some(key), key.strip_suffix(".png")].into_iter().flatten() {
            if let Some(Some(texture)) = scene.textures.remove(key) {
                scene.texture_bytes -= texture.rgba().len();
            }
        }
    }

    pub(super) fn transition_rule(&self, name: &str) -> Option<Arc<FrameTexture>> {
        let key = self.resolve_asset_key(name).ok()?;
        self.scene.lock().unwrap().textures.get(&key)?.clone()
    }

    pub(super) fn attach_video_layer(&self, id: &str) {
        let mut scene = self.scene.lock().unwrap();
        scene
            .compositor
            .set_layer_file(id, Some(video_layer_texture_name(id)));
        scene.edited.remove(id);
        scene.video_frames.remove(id);
        scene.pending_video_frames.remove(id);
        scene.dirty = true;
    }

    pub(super) fn clear_video_layer(&self, id: &str) {
        let mut scene = self.scene.lock().unwrap();
        scene
            .compositor
            .clear_layer_file_if_matches(id, &video_layer_texture_name(id));
        scene.pending_video_frames.remove(id);
        scene.video_frames.remove(id);
        scene.dirty = true;
    }

    pub(super) fn submit_video_pixels(
        &self,
        id: &str,
        frame: VideoFrame<'_>,
    ) -> Result<(), ProtocolError> {
        let [width, height] = [frame.width, frame.height];
        if width == 0
            || height == 0
            || width > 8192
            || height > 8192
            || frame.rgba.len() as u64 != u64::from(width) * u64::from(height) * 4
        {
            return Err(ProtocolError::Argument("invalid video frame size"));
        }
        if frame.rgba.len() as u64 > MAX_IMAGE_BYTES {
            return Err(ProtocolError::Limit);
        }
        let mut scene = self.scene.lock().unwrap();
        scene.check_video_frame_budget(id, frame.rgba.len(), MAX_TEXTURE_BYTES)?;
        let revision = scene
            .video_revision
            .checked_add(1)
            .filter(|id| *id < 1 << 62)
            .ok_or(ProtocolError::Limit)?;
        scene.video_revision = revision;
        scene.pending_video_frames.insert(
            id.to_owned(),
            Arc::new(FrameTexture {
                revision: (1 << 62) | revision,
                width,
                height,
                rgba: frame.rgba.into(),
            }),
        );
        Ok(())
    }

    pub(super) fn advance_video_frames(&self) {
        let mut scene = self.scene.lock().unwrap();
        let pending = std::mem::take(&mut scene.pending_video_frames);
        if !pending.is_empty() {
            scene.video_frames.extend(pending);
            scene.dirty = true;
        }
    }

    pub(super) fn resolve_asset_key(&self, name: &str) -> Result<String, ProtocolError> {
        let scene = self.scene.lock().unwrap();
        logical_key(&crate::magic_path::resolve_path(&scene.magic_paths, name))
    }

    pub(super) fn with_input<R>(&self, f: impl FnOnce(&mut InputFrame) -> R) -> R {
        f(&mut self.scene.lock().unwrap().input)
    }

    pub(super) fn take_scene_wait(&self, event: Event) -> Event {
        let layers = match event {
            Event::LayerTween { id, sync: true, .. } => vec![id],
            Event::TweenSetEnd => std::mem::take(&mut self.scene.lock().unwrap().group_sync_layers),
            other => return other,
        };
        Event::Wait {
            reason: WaitReason::LayerTweens { layers },
        }
    }

    pub(super) fn advance_clock(&mut self, monotonic_ns: u64) {
        let origin = *self.clock_origin_ns.get_or_insert(monotonic_ns);
        let elapsed_ms = self
            .clock_base_ms
            .saturating_add((monotonic_ns - origin) / 1_000_000);
        let mut scene = self.scene.lock().unwrap();
        let delta_ms = elapsed_ms - scene.compositor.clock_ms();
        scene.dirty |= scene.compositor.advance(delta_ms);
        scene.dirty |= scene.text.advance(delta_ms);
        scene.dirty |= scene.emote.advance(delta_ms);
        self.tween_handlers.extend(
            scene
                .compositor
                .poll_tween_events()
                .into_iter()
                .filter(|h| h.handler.is_some() || h.file.is_some() || h.label.is_some()),
        );
    }

    pub(super) fn asset_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn save_snapshot(&self) -> crate::compositor::Scene {
        let mut snapshot = self.scene.lock().unwrap().compositor.snapshot_for_host();
        snapshot.strip_video_bindings();
        snapshot
    }

    pub(super) fn restore_snapshot(
        &mut self,
        snapshot: Option<crate::compositor::Scene>,
        shaders: Option<SceneShaders>,
        edits: LayerEdits,
        frame: Option<HostFrame>,
    ) {
        let mut scene = self.scene.lock().unwrap();
        scene
            .compositor
            .restore_host_snapshot(snapshot.unwrap_or_default());
        self.clock_base_ms = scene.compositor.clock_ms();
        self.clock_origin_ns = frame.map(|frame| frame.monotonic_ns);
        scene.group_sync_layers.clear();
        scene.video_frames.clear();
        scene.pending_video_frames.clear();
        scene.edited = edits;
        scene.emote.clear();
        if let Some(shaders) = shaders {
            scene.shaders = shaders;
        }
        self.tween_handlers.clear();
        self.pointer = Default::default();
        scene.dirty = true;
    }

    pub(super) fn snapshot_textures(
        &self,
        snapshot: &crate::compositor::Scene,
        edits: &EditSnapshot,
    ) -> Result<(HashSet<String>, VecDeque<String>), ProtocolError> {
        let scene = self.scene.lock().unwrap();
        let edited = LayerEdits::required_assets(snapshot, edits)?;
        let required: std::collections::BTreeSet<_> = scene_assets(snapshot, scene.shader_caps)
            .chain(edited.iter().copied())
            .collect();
        let missing = required
            .iter()
            .filter(|&&file| match scene.textures.get(file) {
                None => true,
                Some(None) => edited.contains(&file),
                Some(Some(_)) => false,
            })
            .map(|&file| file.to_owned())
            .collect();
        Ok((required.into_iter().map(str::to_owned).collect(), missing))
    }

    pub(super) fn capture_layer_edits(&self) -> Result<EditSnapshot, ProtocolError> {
        let scene = self.scene.lock().unwrap();
        scene.edited.capture(&scene.textures)
    }

    pub(super) fn prepare_restored_edits(
        &self,
        snapshot: Option<&crate::compositor::Scene>,
        edits: EditSnapshot,
    ) -> Result<LayerEdits, IoFailure> {
        let scene = self.scene.lock().unwrap();
        if let Some(snapshot) = snapshot {
            return scene.edited.restore(snapshot, edits, &scene.textures);
        }
        if !edits.is_empty() {
            return Err(IoFailure::IoError);
        }
        scene
            .edited
            .restore(&crate::compositor::Scene::default(), edits, &scene.textures)
    }

    pub(super) fn prepare_asset(&mut self, event: &Event) -> Option<IoRequest> {
        if let Event::Trans {
            trans_type: 2,
            rule: Some(rule),
            ..
        } = event
        {
            let key = self.resolve_asset_key(rule).ok()?;
            if self.scene.lock().unwrap().textures.contains_key(&key) {
                return None;
            }
            let (read, request) = self.start_texture_read(key);
            self.pending = Some(PendingAsset {
                event: event.clone(),
                read,
                remaining: VecDeque::new(),
                protected: Vec::new(),
            });
            return Some(request);
        }
        let scene = self.scene.lock().unwrap();
        let mut files = scene.missing_assets(event);
        let file = files.next()?;
        let (read, request) = TextureRead::start(file.to_owned(), &scene.magic_paths);
        let mut remaining = VecDeque::new();
        for candidate in files {
            if candidate != file && !remaining.iter().any(|queued| queued == candidate) {
                remaining.push_back(candidate.to_owned());
            }
        }
        self.pending = Some(PendingAsset {
            event: event.clone(),
            read,
            remaining,
            protected: scene.event_assets(event).map(str::to_owned).collect(),
        });
        Some(request)
    }

    pub(super) fn complete_asset(&mut self, response: IoResponse) -> AssetProgress {
        let mut pending = self.pending.take().unwrap();
        let cancelled = matches!(
            &response,
            IoResponse::Failed {
                kind: IoFailure::Cancelled,
                ..
            }
        );
        if let Some(request) = self.complete_texture(
            &mut pending.read,
            response,
            pending.protected.iter().map(String::as_str),
        ) {
            self.pending = Some(pending);
            return AssetProgress::More(request);
        }
        if !cancelled && let Some(file) = pending.remaining.pop_front() {
            let (read, request) = self.start_texture_read(file);
            pending.read = read;
            self.pending = Some(pending);
            return AssetProgress::More(request);
        }
        if matches!(pending.event, Event::Trans { .. }) {
            return AssetProgress::Transition(pending.event);
        }
        self.scene.lock().unwrap().apply(&pending.event);
        AssetProgress::Applied
    }

    pub(super) fn start_texture_read(&self, file: String) -> (TextureRead, IoRequest) {
        let scene = self.scene.lock().unwrap();
        TextureRead::start(file, &scene.magic_paths)
    }

    pub(super) fn complete_texture<'a>(
        &self,
        read: &mut TextureRead,
        response: IoResponse,
        protected: impl IntoIterator<Item = &'a str>,
    ) -> Option<IoRequest> {
        let mut scene = self.scene.lock().unwrap();
        let image = match response {
            IoResponse::Read(ref bytes) => decode_texture(bytes),
            _ => None,
        };
        let has_image = image.is_some();
        let rgba_len = image.as_ref().map_or(0, |image| image.as_raw().len());
        let fits = scene.make_texture_room(rgba_len, protected);
        read.over_budget |= has_image && !fits;
        if (!has_image || !fits)
            && !matches!(
                response,
                IoResponse::Failed {
                    kind: IoFailure::Cancelled,
                    ..
                }
            )
            && let Some(path) = read.exact_path.take()
        {
            return Some(IoRequest::Read { path });
        }
        if fits && (has_image || !read.over_budget) {
            let texture = image.and_then(|image| {
                let (width, height) = image.dimensions();
                let rgba = image.into_raw().into_boxed_slice();
                let revision = scene
                    .texture_revision
                    .checked_add(1)
                    .filter(|id| *id < emote::EMOTE_TEXTURE_BASE)?;
                scene.texture_revision = revision;
                scene.texture_bytes += rgba.len();
                Some(Arc::new(FrameTexture {
                    revision,
                    width,
                    height,
                    rgba,
                }))
            });
            let existing = scene
                .textures
                .insert(std::mem::take(&mut read.file), texture);
            if let Some(Some(texture)) = existing {
                scene.texture_bytes -= texture.rgba.len();
            }
        }
        None
    }
}

fn scene_assets(scene: &crate::compositor::Scene, shader_caps: u64) -> impl Iterator<Item = &str> {
    scene
        .all_layers()
        .flat_map(move |layer| {
            let props = &layer.props;
            let custom_shader =
                shader_caps != 0 && props.shader.as_deref().is_some_and(|id| !id.is_empty());
            let binding = |name: &str| {
                let reference = props.custom.get(name)?;
                Some(
                    scene
                        .get(reference)
                        .and_then(|layer| layer.file.as_deref())
                        .unwrap_or(reference),
                )
            };
            let user = props
                .shader_textures
                .iter()
                .find(|name| name.eq_ignore_ascii_case("textureUser"));
            [
                layer.file.as_deref(),
                layer.mask.as_deref(),
                props
                    .custom
                    .get("intermediate_render_mask")
                    .map(String::as_str),
                custom_shader.then(|| binding("mask")).flatten(),
                custom_shader
                    .then(|| user.and_then(|name| binding(name)))
                    .flatten(),
            ]
        })
        .flatten()
        .chain(scene.anime_states.values().flat_map(|state| {
            state
                .frames
                .iter()
                .flat_map(|frame| [Some(frame.file.as_str()), frame.mask.as_deref()])
                .flatten()
        }))
        .filter(|file| !file.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texture_pressure_reclaims_only_unbound_assets() {
        let mut scene = SceneProjection::default();
        scene.compositor.set_layer_file("1", Some("visible".into()));
        scene.compositor.set_layer_mask("1", Some("mask"));
        for key in ["visible", "mask", "restored", "obsolete"] {
            scene.textures.insert(
                key.into(),
                Some(Arc::new(FrameTexture {
                    revision: scene.textures.len() as u64 + 1,
                    width: 1,
                    height: 1,
                    rgba: vec![0; 4].into(),
                })),
            );
            scene.texture_bytes += 4;
        }
        let leased = scene.textures["obsolete"].clone().unwrap();

        assert!(scene.make_texture_room(MAX_TEXTURE_BYTES - 12, ["restored"]));
        assert!(!scene.textures.contains_key("obsolete"));
        assert_eq!(scene.texture_bytes, 12);
        assert_eq!(leased.rgba(), [0; 4]);
        assert!(!scene.make_texture_room(MAX_TEXTURE_BYTES - 8, ["restored"]));
        assert_eq!(scene.textures.len(), 3);
    }

    #[test]
    fn video_budget_only_retries_when_promotion_can_free_space() {
        let mut scene = SceneProjection::default();
        let texture = |width| {
            Arc::new(FrameTexture {
                revision: 1,
                width,
                height: 1,
                rgba: vec![0; width as usize * 4].into(),
            })
        };
        scene.video_frames.insert("first".into(), texture(6));
        assert_eq!(
            scene.check_video_frame_budget("second", 12, 32),
            Err(ProtocolError::Limit)
        );
        scene
            .pending_video_frames
            .insert("first".into(), texture(1));
        assert_eq!(
            scene.check_video_frame_budget("second", 12, 32),
            Err(ProtocolError::WouldBlock)
        );
        scene
            .video_frames
            .extend(scene.pending_video_frames.drain());
        assert_eq!(scene.check_video_frame_budget("second", 12, 32), Ok(()));
    }
}

fn decode_texture(bytes: &[u8]) -> Option<image::RgbaImage> {
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(MAX_IMAGE_BYTES);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    let rgba_len = u64::from(image.width()) * u64::from(image.height()) * 4;
    (rgba_len <= MAX_IMAGE_BYTES).then(|| image.into_rgba8())
}

impl EngineCallbacks for SceneCallbacks {
    fn set_master_volume(&self, volume: f32) {
        self.set_audio_volume(audio::LuaVolumeChannel::Master, volume);
    }

    fn set_bgm_volume(&self, volume: f32) {
        self.set_audio_volume(audio::LuaVolumeChannel::Bgm, volume);
    }

    fn set_se_volume(&self, volume: f32) {
        self.set_audio_volume(audio::LuaVolumeChannel::Se, volume);
    }

    fn set_voice_volume(&self, volume: f32) {
        self.set_audio_volume(audio::LuaVolumeChannel::Voice, volume);
    }

    fn resolve_emote_model_path(&self, path: &str) -> asb_interpreter::Result<String> {
        self.resolve_emote_path(path)
    }

    fn create_emote_layer_from_bytes(
        &self,
        id: &str,
        file: &str,
        bytes: Vec<u8>,
        width: u32,
        height: u32,
    ) -> asb_interpreter::Result<bool> {
        self.create_emote_model(id, file, bytes, [width, height])
    }

    fn get_emote_layer(&self, id: &str, next: bool) -> Option<bool> {
        self.get_emote_model(id, next)
    }

    fn command_emote_layer(
        &self,
        id: &str,
        next: bool,
        command: asb_interpreter::EmoteLayerCommand,
    ) -> asb_interpreter::Result<()> {
        self.update_emote_model(id, next, command)
    }

    fn set_magic_path(&self, name: &str, path: &str) {
        let scene = self.0.lock().unwrap();
        let mut paths = scene.magic_paths.lock().unwrap();
        if path.is_empty() {
            paths.remove(name);
        } else {
            paths.insert(name.to_owned(), path.to_owned());
        }
    }

    fn get_layer_info(&self, id: &str) -> Option<HashMap<String, String>> {
        let scene = self.0.lock().unwrap();
        let query = scene.query_compositor();
        let layer = query.as_ref().scene().get(id)?;
        Some(scene.layer_info(layer))
    }

    fn get_layer_info_all(&self) -> Vec<(String, HashMap<String, String>)> {
        let scene = self.0.lock().unwrap();
        let query = scene.query_compositor();
        let mut layers: Vec<_> = query.as_ref().scene().all_layers().collect();
        layers.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        layers
            .into_iter()
            .map(|layer| (layer.id.clone(), scene.layer_info(layer)))
            .collect()
    }

    fn observe_sync_layer_event(&self, event: &Event) {
        self.0
            .lock()
            .unwrap()
            .pending_sync_layer_events
            .push(event.clone());
    }

    fn clear_sync_layer_events(&self) {
        self.0.lock().unwrap().pending_sync_layer_events.clear();
    }

    fn missing_layer_info_assets(&self, id: Option<&str>) -> Vec<(String, String, String)> {
        self.0.lock().unwrap().missing_layer_info_assets(id)
    }

    fn cache_layer_info_asset(
        &self,
        key: &str,
        bytes: Option<&[u8]>,
        final_attempt: bool,
    ) -> bool {
        self.0
            .lock()
            .unwrap()
            .cache_layer_info_asset(key, bytes, final_attempt)
    }

    fn debug(&self, _: i32, _: &str, _: bool) {}
    fn enqueue_tag(&self, _: String, _: HashMap<String, String>) {}
    fn set_event_handler(&self, _: HashMap<String, String>) {}
    fn get_script_status(&self) -> u8 {
        0
    }
    fn get_window_state(&self) -> (bool, bool) {
        self.0.lock().unwrap().input.window_state
    }
    fn is_key_down(&self, code: u32) -> bool {
        self.0.lock().unwrap().input.is_down(code)
    }
    fn is_key_down_edge(&self, code: u32) -> bool {
        self.0.lock().unwrap().input.is_pressed(code)
    }
    fn is_key_up_edge(&self, code: u32) -> bool {
        self.0.lock().unwrap().input.is_released(code)
    }
    fn is_decide(&self) -> bool {
        self.is_decide_key(1)
    }
    fn is_decide_key(&self, code: u32) -> bool {
        self.0.lock().unwrap().input.is_decide(code)
    }
    fn is_push(&self, code: u32) -> bool {
        self.0.lock().unwrap().input.is_push(code)
    }
    fn get_mouse_point(&self) -> (i32, i32) {
        self.0.lock().unwrap().input.pointer
    }
    fn get_touch_count(&self) -> u32 {
        self.0.lock().unwrap().input.touches.len() as u32
    }
    fn get_touch_point(&self, index: u32) -> (i32, i32) {
        self.0
            .lock()
            .unwrap()
            .input
            .touches
            .get(index as usize)
            .map_or((0, 0), |&(_, x, y)| (x, y))
    }
    fn get_touch_points(&self) -> Vec<(u32, i32, i32)> {
        self.0.lock().unwrap().input.touches.clone()
    }
    fn is_file_exists(&self, _: &str) -> bool {
        false
    }
    fn file_operation(&self, _: &str, _: HashMap<String, String>) {}
    fn include(&self, _: &str) {}
    fn override_key(&self, code: u32, status: u32) {
        self.override_key_status(Some(code), Some(status));
    }
    fn override_key_status(&self, code: Option<u32>, status: Option<u32>) {
        self.0.lock().unwrap().input.override_key(code, status);
    }
    fn set_flick_sensitivity(&self, _: f64) {}
    fn get_script_block(&self) -> HashMap<String, String> {
        HashMap::new()
    }
    fn get_script_stack(&self) -> Vec<HashMap<String, String>> {
        Vec::new()
    }
    fn get_script_wait_reason(&self) -> u8 {
        0
    }
}
