//! Runtime [`EngineCallbacks`] implementation backed by the FFI bridge.
//!
//! This module is runtime plumbing: it adapts script-engine callbacks to host
//! FFI services for input, file access, magic paths, and volume changes.

use asb_interpreter::lua_engine::{EmoteLayerCommand, EngineCallbacks};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use super::magic_path;
use super::control::{KEY_WHEEL_DOWN, KEY_WHEEL_UP};
use crate::host_files::HostResources;

pub(super) type LayerInfoTable =
    std::sync::Arc<std::sync::Mutex<super::layer_info::LayerQueryState>>;

/// Engine callbacks that use the FFI bridge for all file access.
pub(super) struct FfiCallbacks {
    pub input: std::sync::Arc<std::sync::Mutex<InputSnapshot>>,
    pub magic_paths: std::sync::Arc<magic_path::MagicPathTable>,
    pub layer_info: LayerInfoTable,
    pub resources: HostResources,
    pub host: crate::host::HostSession,
    pub surface_cache: Arc<std::sync::Mutex<SurfaceCache>>,
    pub volumes: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, f32>>>,
    pub debug_skip_active: Arc<AtomicBool>,
    pub script_status: Arc<AtomicU8>,
    pub emote: super::emote::SharedEmoteState,
}

/// overrideKey 状态位集合（docs/lua/engine/overrideKey.txt）。
pub(super) use crate::host::input::{
    OVERRIDE_IS_DECIDE, OVERRIDE_IS_DOWN, OVERRIDE_IS_DOWN_EDGE, OVERRIDE_IS_PUSH,
    OVERRIDE_IS_UP_EDGE,
};

/// isPush 的按键重复阈值：按下 0.5s 后转为持续 true（docs/lua/engine/isPush.txt）。
const PUSH_REPEAT_DELAY: std::time::Duration = std::time::Duration::from_millis(500);

/// 脚本 `[mouse]` 造成的位置回投要在多久之内才认作回投。
///
/// 宿主把游标放到指定点后，系统事件回到宿主、再经输入管线抵核心，实测为
/// 一帧到数帧。窗口放宽到 1 秒仍远小于玩家真正的二次移动间隔，且只用于
/// 忽略与脚本刚设过的点重合的事件。
const WARP_ECHO_WINDOW: std::time::Duration = std::time::Duration::from_millis(1000);

/// 回投落点的舍入容差（舞台像素）。
///
/// 宿主以物理像素定位，回到核心要乘缩放比再按 1600×900 映射；实测同一位置
/// 的最大偏差为 1 像素。容差取 3 仍远小于任何可点区域，不会掩盖真实移动。
const WARP_ECHO_TOLERANCE: i32 = 3;

/// 记住多少个脚本设过的位置；追尾动画一次十步，留足几轮余量。
const MAX_REMEMBERED_WARPS: usize = 64;

/// 本帧冻结后的有效输入。overrideKey 在 onEnterFrame 里改写 raw bits，
/// 指针 / setonpush / keyconfig 只读这份视图，不再各自解释 clicked、
/// keys_down_edge 或 scripted_down_edge。
#[derive(Clone, Debug, Default)]
pub(super) struct EffectiveInputFrame {
    pub keys: BTreeMap<u32, u32>,
    pub mouse_x: i32,
    pub mouse_y: i32,
}

impl EffectiveInputFrame {
    pub(super) fn bits(&self, key: u32) -> u32 {
        self.keys.get(&key).copied().unwrap_or(0)
    }

    pub(super) fn has(&self, key: u32, bit: u32) -> bool {
        self.bits(key) & bit != 0
    }
}

/// 触摸阶段（art3m1s_runtime_feed_touch 的 phase 参数）。
pub(super) const TOUCH_PHASE_DOWN: u8 = 0;
pub(super) const TOUCH_PHASE_MOVE: u8 = 1;
pub(super) const TOUCH_PHASE_UP: u8 = 2;

/// 单个触摸点的当前状态：位置 + 最近一次阶段。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct TouchPoint {
    pub x: i32,
    pub y: i32,
    pub phase: u8,
    /// 触摸开始（down）时的起点，供 flick 位移阈值判定。
    pub start_x: i32,
    pub start_y: i32,
}

/// 触摸控制态：多点上限 / 长按开关 / flick 阈值（setUseMultiTouch /
/// setUseTouchHold / setFlickSensitivity）。
#[derive(Clone, Copy, Debug)]
pub(super) struct TouchControl {
    /// 多点触控上限：None = 无限（setUseMultiTouch(-1)）。
    pub multi_touch_limit: Option<u32>,
    /// 长按是否启用（setUseTouchHold）。缺省启用。
    pub touch_hold_enabled: bool,
    /// flick 位移阈值（像素）：None = 禁用滑动（setFlickSensitivity(-1)）。
    pub flick_sensitivity: Option<f64>,
}

impl Default for TouchControl {
    fn default() -> Self {
        Self {
            multi_touch_limit: None,
            touch_hold_enabled: true,
            flick_sensitivity: None,
        }
    }
}

/// Minimal input state snapshot mirrored from the host event loop.
#[derive(Default)]
pub(super) struct InputSnapshot {
    pub mouse_x: i32,
    pub mouse_y: i32,
    pub clicked: bool,
    pub mouse_buttons_down: std::collections::HashSet<u32>,
    pub mouse_buttons_down_edge: std::collections::HashSet<u32>,
    pub mouse_buttons_up_edge: std::collections::HashSet<u32>,
    pub keys_down: std::collections::HashSet<u32>,
    pub keys_down_edge: std::collections::HashSet<u32>,
    pub keys_up_edge: std::collections::HashSet<u32>,
    /// 帧作用域按键覆盖：键 → 状态位集合（见 OVERRIDE_* 常量）。
    /// 位集合 0 = 该键所有查询强制为 false（点击无效化）。
    pub key_overrides: HashMap<u32, u32>,
    /// `e:overrideKey{status=...}` 省略 key 时的全键覆盖位集合。
    pub override_all_keys: Option<u32>,
    /// 每键按下时刻，isPush 的 0.5s 重复触发语义依赖它。
    /// 由宿主每帧经 [`note_frame_for_push`](Self::note_frame_for_push) 维护。
    pub keys_pressed_at: HashMap<u32, std::time::Instant>,
    /// 当前活跃触摸点：唯一 id → 位置/阶段。宿主经 feed_touch 维护，
    /// getTouchCount / getTouchPoint 从这里读真实数据。
    pub touches: HashMap<u32, TouchPoint>,
    /// 触摸控制态（多点上限 / 长按 / flick 阈值）。
    pub touch_control: TouchControl,
    /// 本帧检测到的 flick 位移向量（up 时按阈值判定后置入），供脚本查询/清帧。
    pub flick_edge: Option<(i32, i32)>,
    /// 高精度滚轮的小数行数余额；凑满一格才产生一次按键边沿。
    pub wheel_accum: f64,
    /// 脚本用 `[mouse] left=/top=` 设过的位置（含时刻）。
    ///
    /// 原版引擎里这次移动是引擎内部状态变更，不会反过来当作“用户移动”产生
    /// 输入事件；宿主却会在随后的指针事件里把同一位置报回来。若不识别这种
    /// 回投，快照会被旧位置覆盖，脚本下一步读到的还是旧点。
    pub script_warps: std::collections::VecDeque<(i32, i32, std::time::Instant)>,
}

impl InputSnapshot {
    /// Clear all physical input state when starting a new engine session.
    /// Unlike `clear_edges`, this also releases held keys/buttons/touches and
    /// their repeat timers so a reset cannot resurrect the previous session's
    /// control-skip or drag state.
    pub fn reset_all(&mut self) {
        self.mouse_buttons_down.clear();
        self.keys_down.clear();
        self.keys_pressed_at.clear();
        self.touches.clear();
        self.touch_control = TouchControl::default();
        self.wheel_accum = 0.0;
        self.script_warps.clear();
        self.clear_edges();
    }

    pub fn clear_edges(&mut self) {
        self.clicked = false;
        self.mouse_buttons_down_edge.clear();
        self.mouse_buttons_up_edge.clear();
        self.keys_down_edge.clear();
        self.keys_up_edge.clear();
        self.key_overrides.clear();
        self.override_all_keys = None;
        // flick 是本帧边沿事件，帧末清除。已松开（up 阶段）的触摸点也在此移除，
        // 使 getTouchCount 只反映当前仍按住的手指。
        self.flick_edge = None;
        self.touches.retain(|_, t| t.phase != TOUCH_PHASE_UP);
    }

    /// 宿主投喂一次触摸事件。`phase`：0=down / 1=move / 2=up。
    ///
    /// - down：受 setUseMultiTouch 上限约束，超出上限的新手指被忽略（不入表）。
    /// - move：更新位置，保留 down 时记录的起点。
    /// - up：先按 flick 阈值判定滑动（位移超过 setFlickSensitivity 则置 flick_edge），
    ///   触摸点标记为 up，帧末由 [`clear_edges`](Self::clear_edges) 移除。
    pub fn feed_touch(&mut self, id: u32, phase: u8, x: i32, y: i32) {
        match phase {
            TOUCH_PHASE_DOWN => {
                // 已在表内的同 id（宿主重复 down）视为位置更新，不占新配额。
                if !self.touches.contains_key(&id) {
                    if let Some(limit) = self.touch_control.multi_touch_limit {
                        if self.touches.len() as u32 >= limit {
                            // 达到多点上限：忽略这根新手指。
                            return;
                        }
                    }
                }
                self.touches.insert(
                    id,
                    TouchPoint {
                        x,
                        y,
                        phase: TOUCH_PHASE_DOWN,
                        start_x: x,
                        start_y: y,
                    },
                );
            }
            TOUCH_PHASE_MOVE => {
                if let Some(point) = self.touches.get_mut(&id) {
                    point.x = x;
                    point.y = y;
                    point.phase = TOUCH_PHASE_MOVE;
                }
            }
            TOUCH_PHASE_UP => {
                if let Some(point) = self.touches.get_mut(&id) {
                    point.x = x;
                    point.y = y;
                    point.phase = TOUCH_PHASE_UP;
                    // flick 判定：move→up 的总位移超过灵敏度阈值即视为滑动。
                    if let Some(threshold) = self.touch_control.flick_sensitivity {
                        let dx = x - point.start_x;
                        let dy = y - point.start_y;
                        let dist = ((dx * dx + dy * dy) as f64).sqrt();
                        if dist >= threshold {
                            self.flick_edge = Some((dx, dy));
                        }
                    }
                }
            }
            // 未知阶段：忽略（协议只定义 0/1/2）。
            _ => {}
        }
    }

    /// 脚本 `[mouse] left=/top=` 移动指针时同步快照位置。
    ///
    /// 原版引擎把 `[mouse]` 当成立即生效的游标移动，脚本随后调
    /// `e:getMousePoint()` 读到的就是新位置。单轴缺省时保留另一轴，与宿主的
    /// 单轴移动语义一致。设过的点会被记下，供 [`host_pointer`](Self::host_pointer)
    /// 识别宿主的回投。
    pub fn set_mouse_point(&mut self, x: Option<i32>, y: Option<i32>) {
        let before = (self.mouse_x, self.mouse_y);
        if let Some(x) = x {
            self.mouse_x = x;
        }
        if let Some(y) = y {
            self.mouse_y = y;
        }
        if x.is_some() || y.is_some() {
            // 既记新位置，也记被它取代的位置：宿主可能把两者中的任何一个回投
            // 成指针事件（先到的是 warp 之前的旧点，之后才轮到 warp 本身）。
            self.remember_script_warp(before);
            self.remember_script_warp((self.mouse_x, self.mouse_y));
        }
    }

    fn remember_script_warp(&mut self, point: (i32, i32)) {
        if self
            .script_warps
            .back()
            .is_some_and(|(x, y, _)| (*x, *y) == point)
        {
            return;
        }
        self.script_warps
            .push_back((point.0, point.1, std::time::Instant::now()));
        while self.script_warps.len() > MAX_REMEMBERED_WARPS {
            self.script_warps.pop_front();
        }
    }

    /// 宿主报告的指针位置。
    ///
    /// 若它落在脚本刚刚设过的某一点上（含极小的取整误差），这次移动就是宿主
    /// 把游戏自己的 warp 回投成指针事件，不能当成新输入：采纳它会让快照退回
    /// 到上一次的位置，脚本的逐帧追尾动画因此重复同一步、停在目标之外。
    pub fn host_pointer(&mut self, x: i32, y: i32) {
        let now = std::time::Instant::now();
        self.script_warps.retain(|(_, _, at)| {
            now.duration_since(*at) <= WARP_ECHO_WINDOW
        });
        let echoed = self.script_warps.iter().any(|(wx, wy, _)| {
            (wx - x).abs() <= WARP_ECHO_TOLERANCE && (wy - y).abs() <= WARP_ECHO_TOLERANCE
        });
        if echoed {
            return;
        }
        self.mouse_x = x;
        self.mouse_y = y;
    }

    /// 宿主投喂一次滚轮事件。`delta_y` 以行（detent）为单位，正值=向上。
    ///
    /// Artemis 把滚轮当作两个离散按键（136=上、137=下），没有"按住"状态。
    /// 高精度滚轮会送来小数行数，这里按整数格累积，每凑满一格就在本帧给出
    /// 按下与抬起两个边沿，让 keyconfig role 与 `UserInput` 各触发一次。
    pub fn feed_wheel(&mut self, delta_y: f64) {
        if !delta_y.is_finite() {
            return;
        }
        self.wheel_accum += delta_y;
        let notches = self.wheel_accum.trunc();
        self.wheel_accum -= notches;
        if notches == 0.0 {
            return;
        }
        let key = if notches > 0.0 {
            KEY_WHEEL_UP
        } else {
            KEY_WHEEL_DOWN
        };
        self.keys_down_edge.insert(key);
        self.keys_up_edge.insert(key);
    }

    /// getTouchCount：当前活跃触摸点数量（不含本帧已松开待清除的？—— up 点在
    /// 帧末才清，本帧内仍计入，与 getTouchPoint 的可枚举集合保持一致）。
    pub(super) fn touch_count(&self) -> u32 {
        self.touches.len() as u32
    }

    /// getTouchPoint(index)：按 id 升序取第 `index`（0 基）个触摸点的坐标。
    ///
    /// 解释器绑定用序号索引取位置（旧规范形态）；这里按 id 排序保证枚举稳定。
    /// 越界返回 (0, 0)。
    pub(super) fn touch_point(&self, index: u32) -> (i32, i32) {
        let mut ids: Vec<&u32> = self.touches.keys().collect();
        ids.sort_unstable();
        ids.get(index as usize)
            .and_then(|id| self.touches.get(id))
            .map(|p| (p.x, p.y))
            .unwrap_or((0, 0))
    }

    /// getTouchPoint() 无参表形态：返回全部触摸点 (id, x, y)，按 id 升序。
    /// 文档要求以「触摸唯一标识符」为键返回 {[id]={x,y}}，故这里带上真实 id。
    pub(super) fn touch_points(&self) -> Vec<(u32, i32, i32)> {
        let mut ids: Vec<u32> = self.touches.keys().copied().collect();
        ids.sort_unstable();
        ids.into_iter()
            .filter_map(|id| self.touches.get(&id).map(|p| (id, p.x, p.y)))
            .collect()
    }

    /// 每帧记录新按下按键的时间戳，并清理已松开的键（isPush 数据源）。
    pub fn note_frame_for_push(&mut self, now: std::time::Instant) {
        for key in &self.keys_down_edge {
            self.keys_pressed_at.entry(*key).or_insert(now);
        }
        let down = self.keys_down.clone();
        self.keys_pressed_at.retain(|key, _| down.contains(key));
    }

    /// 单键覆盖优先于全键覆盖。
    fn override_mask(&self, vk: u32) -> Option<u32> {
        self.key_overrides
            .get(&vk)
            .copied()
            .or(self.override_all_keys)
    }

    fn candidate_keys(&self) -> BTreeSet<u32> {
        let mut keys = BTreeSet::new();
        keys.extend(self.keys_down.iter().copied());
        keys.extend(self.keys_down_edge.iter().copied());
        keys.extend(self.keys_up_edge.iter().copied());
        keys.extend(self.mouse_buttons_down.iter().copied());
        keys.extend(self.mouse_buttons_down_edge.iter().copied());
        keys.extend(self.mouse_buttons_up_edge.iter().copied());
        keys.extend(self.key_overrides.keys().copied());
        if self.clicked {
            keys.insert(1);
        }
        keys
    }

    fn raw_down(&self, vk: u32) -> bool {
        self.keys_down.contains(&vk) || (vk == 1 && self.mouse_buttons_down.contains(&1))
    }

    fn raw_down_edge(&self, vk: u32) -> bool {
        self.keys_down_edge.contains(&vk)
            || (vk == 1 && (self.clicked || self.mouse_buttons_down_edge.contains(&1)))
    }

    fn raw_up_edge(&self, vk: u32) -> bool {
        self.keys_up_edge.contains(&vk) || (vk == 1 && self.mouse_buttons_up_edge.contains(&1))
    }

    fn raw_push(&self, vk: u32, now: std::time::Instant) -> bool {
        if self.raw_down_edge(vk) {
            return true;
        }
        if !self.raw_down(vk) {
            return false;
        }
        self.keys_pressed_at
            .get(&vk)
            .is_some_and(|pressed_at| now.duration_since(*pressed_at) >= PUSH_REPEAT_DELAY)
    }

    fn raw_bits(&self, vk: u32, now: std::time::Instant) -> u32 {
        let mut bits = 0;
        if self.raw_down(vk) {
            bits |= OVERRIDE_IS_DOWN;
        }
        if self.raw_down_edge(vk) {
            bits |= OVERRIDE_IS_DOWN_EDGE | OVERRIDE_IS_DECIDE;
        }
        if self.raw_up_edge(vk) {
            bits |= OVERRIDE_IS_UP_EDGE;
        }
        if self.raw_push(vk, now) {
            bits |= OVERRIDE_IS_PUSH;
        }
        bits
    }

    fn key_down(&self, vk: u32) -> bool {
        match self.override_mask(vk) {
            Some(mask) => mask & OVERRIDE_IS_DOWN != 0,
            None => self.raw_down(vk),
        }
    }

    fn key_down_edge(&self, vk: u32) -> bool {
        match self.override_mask(vk) {
            Some(mask) => mask & OVERRIDE_IS_DOWN_EDGE != 0,
            None => self.raw_down_edge(vk),
        }
    }

    fn key_up_edge(&self, vk: u32) -> bool {
        match self.override_mask(vk) {
            Some(mask) => mask & OVERRIDE_IS_UP_EDGE != 0,
            None => self.raw_up_edge(vk),
        }
    }

    /// isPush：按下瞬间 true → 0.5s 内 false → 0.5s 后持续 true。
    fn push(&self, vk: u32, now: std::time::Instant) -> bool {
        match self.override_mask(vk) {
            Some(mask) => mask & OVERRIDE_IS_PUSH != 0,
            None => self.raw_push(vk, now),
        }
    }

    /// isDecide：只看该键自身的 DECIDE 位。键 1 的 raw DECIDE 来自鼠标左键
    /// 按下边沿 / `feed_click`；Enter/Space 不再合并进键 1。
    /// 覆盖存在时整组 bits 被替换——`overrideKey{key=1,status=0}` 使点击无效。
    fn decide(&self, vk: u32) -> bool {
        match self.override_mask(vk) {
            Some(mask) => mask & OVERRIDE_IS_DECIDE != 0,
            None => self.raw_down_edge(vk),
        }
    }

    /// 冻结 onEnterFrame / overrideKey 之后的本帧有效输入。
    /// Lua 查询仍走 query-time（上面的 key_down/decide/push），以便回调内先读
    /// raw 再 overrideKey；指针和 keyconfig 只消费这份冻结视图。
    pub(super) fn effective_frame(&self, now: std::time::Instant) -> EffectiveInputFrame {
        let mut keys = BTreeMap::new();
        for vk in self.candidate_keys() {
            let bits = match self.override_mask(vk) {
                Some(mask) => mask,
                None => self.raw_bits(vk, now),
            };
            if bits != 0 {
                keys.insert(vk, bits);
            }
        }
        EffectiveInputFrame {
            keys,
            mouse_x: self.mouse_x,
            mouse_y: self.mouse_y,
        }
    }

    pub(super) fn has_raw_decide_or_down_edge(&self, vk: u32) -> bool {
        self.raw_down_edge(vk)
    }
}

impl EngineCallbacks for FfiCallbacks {
    fn debug(&self, _level: i32, data: &str, _raw: bool) {
        self.host.log("I", data);
    }

    fn enqueue_tag(&self, _tag: String, _params: HashMap<String, String>) {}
    fn set_event_handler(&self, _handlers: HashMap<String, String>) {}

    fn get_script_status(&self) -> u8 {
        self.script_status.load(Ordering::SeqCst)
    }

    fn is_key_down(&self, key_id: u32) -> bool {
        self.input.lock().unwrap().key_down(key_id)
    }

    fn is_key_down_edge(&self, key_id: u32) -> bool {
        self.input.lock().unwrap().key_down_edge(key_id)
    }

    fn is_key_up_edge(&self, key_id: u32) -> bool {
        self.input.lock().unwrap().key_up_edge(key_id)
    }

    fn is_decide(&self) -> bool {
        self.is_decide_key(1)
    }

    fn is_decide_key(&self, key_id: u32) -> bool {
        self.input.lock().unwrap().decide(key_id)
    }

    fn is_push(&self, key_id: u32) -> bool {
        self.input
            .lock()
            .unwrap()
            .push(key_id, std::time::Instant::now())
    }

    fn get_mouse_point(&self) -> (i32, i32) {
        let s = self.input.lock().unwrap();
        (s.mouse_x, s.mouse_y)
    }

    fn set_mouse_point(&self, x: Option<i32>, y: Option<i32>) {
        self.input.lock().unwrap().set_mouse_point(x, y);
    }

    fn get_touch_count(&self) -> u32 {
        self.input.lock().unwrap().touch_count()
    }

    fn get_touch_point(&self, index: u32) -> (i32, i32) {
        self.input.lock().unwrap().touch_point(index)
    }

    fn get_touch_points(&self) -> Vec<(u32, i32, i32)> {
        self.input.lock().unwrap().touch_points()
    }

    fn is_file_exists(&self, path: &str) -> bool {
        let resolved = magic_path::resolve_path(&self.magic_paths, path);
        self.resources
            .query_size(&resolved)
            .ok()
            .flatten()
            .is_some()
    }

    fn file_write(&self, path: &str, data: &[u8]) -> asb_interpreter::Result<()> {
        let resolved = magic_path::resolve_path(&self.magic_paths, path);
        self.resources
            .write(&resolved, data)
            .map_err(|m| asb_interpreter::Error::IoError(std::io::Error::other(m)))
    }

    fn file_operation(&self, command: &str, params: HashMap<String, String>) {
        let _ = (command, params);
    }

    fn include(&self, _path: &str) {}

    fn override_key(&self, from: u32, to: u32) {
        // 旧签名回退路径：等价于显式指定 key + status。
        self.override_key_status(Some(from), Some(to));
    }

    fn override_key_status(&self, key: Option<u32>, status: Option<u32>) {
        let mut s = self.input.lock().unwrap();
        match (key, status) {
            // 指定键 + 位集合（含显式 0 = 该键所有查询无效化）。
            (Some(key), Some(mask)) => {
                s.key_overrides.insert(key, mask);
            }
            // status 省略 = 取消该键的覆盖。
            (Some(key), None) => {
                s.key_overrides.remove(&key);
            }
            // key 省略 = 覆盖所有键。
            (None, Some(mask)) => {
                s.override_all_keys = Some(mask);
            }
            // 两者都省略 = 取消全部覆盖。
            (None, None) => {
                s.key_overrides.clear();
                s.override_all_keys = None;
            }
        }
    }

    fn set_flick_sensitivity(&self, sensitivity: f64) {
        // setFlickSensitivity.txt：-1 禁用滑动；否则为触发滑动的像素位移阈值。
        let mut s = self.input.lock().unwrap();
        s.touch_control.flick_sensitivity = if sensitivity < 0.0 {
            None
        } else {
            Some(sensitivity)
        };
    }

    fn set_use_multi_touch(&self, mode: i64) {
        // setUseMultiTouch.txt：-1 无限；否则处理至多 mode 个触摸点。
        let mut s = self.input.lock().unwrap();
        s.touch_control.multi_touch_limit = if mode < 0 { None } else { Some(mode as u32) };
    }

    fn set_use_touch_hold(&self, enabled: bool) {
        // setUseTouchHold.txt：长按开关（自动模式下脚本可能每帧改写）。
        self.input.lock().unwrap().touch_control.touch_hold_enabled = enabled;
    }

    fn get_script_block(&self) -> HashMap<String, String> {
        HashMap::new()
    }

    fn get_script_stack(&self) -> Vec<HashMap<String, String>> {
        vec![]
    }

    fn get_script_wait_reason(&self) -> u8 {
        0
    }

    fn get_layer_info(&self, id: &str) -> Option<HashMap<String, String>> {
        self.layer_info.lock().unwrap().get(id, |file| {
            super::layer_info::asset_dimensions(&self.magic_paths, &self.resources, file)
        })
    }

    fn get_layer_info_all(&self) -> Vec<(String, HashMap<String, String>)> {
        // get_layer_info.md：省略 id 的全图层枚举按 id 升序返回。
        self.layer_info.lock().unwrap().all(|file| {
            super::layer_info::asset_dimensions(&self.magic_paths, &self.resources, file)
        })
    }

    fn observe_sync_layer_event(&self, event: &asb_interpreter::Event) {
        self.layer_info.lock().unwrap().observe_sync(event);
    }

    fn clear_sync_layer_events(&self) {
        self.layer_info.lock().unwrap().clear_sync();
    }

    fn get_font_list(&self, monospace: bool, vertical: bool) -> Vec<String> {
        // Host 经 art3m1s_set_font_list_v1 推送可用字体族；
        // 未推送时返回空列表（脚本读到"无可选字体"，退化安全）。
        self.host.query_font_list(monospace, vertical)
    }

    fn get_window_state(&self) -> (bool, bool) {
        // (全屏, 最小化)。Host 经 art3m1s_set_window_state_v1 推送。
        self.host.query_window_state()
    }

    fn write_clipboard(&self, text: &str) {
        // e:writeClipboard → 经 ui_command 转发宿主（Flutter Clipboard.setData）。
        self.host
            .emit_ui("write_clipboard", serde_json::json!({ "string": text }));
    }

    fn call_shell_execute(&self, file: &str, params: HashMap<String, String>) -> i32 {
        // e:callShellExecute → 经 ui_command 转发宿主执行（打开 URL/文件/应用）。
        // 宿主异步执行，这里同步返回 0（成功受理）；失败与否由宿主自处理。
        self.host.emit_ui(
            "shell_execute",
            serde_json::json!({ "file": file, "params": params }),
        );
        0
    }

    // ── surface 绑定族（bindSurface / unbindSurface / …）───────────────
    //
    // 语义：按路径的引用计数内存缓存（bindSurface.txt：同一路径多次 bind
    // 需相同次数 unbind 才释放）。这里把文件字节预取进程内缓存；GPU 纹理
    // 仍由 TextureProvider 按需上传（provider 不在本层可达范围）。
    // 无独立加载线程：bindSurfaceAsync 同步完成，加载队列视为即刻清空，
    // 因此 isLoadingSurface 恒 false、clearSurfaceLoadQueue 无需等待，自洽。

    fn bind_surface(&self, key: &str) {
        let resolved = magic_path::resolve_path(&self.magic_paths, key);
        let mut cache = self.surface_cache.lock().unwrap();
        surface_cache_bind(&mut cache, &resolved, || {
            self.resources.read_file(&resolved).ok()
        });
    }

    fn bind_surface_async(&self, key: &str) {
        self.bind_surface(key);
    }

    fn unbind_surface(&self, key: &str) {
        let resolved = magic_path::resolve_path(&self.magic_paths, key);
        let mut cache = self.surface_cache.lock().unwrap();
        surface_cache_unbind(&mut cache, &resolved);
    }

    fn clear_surface_load_queue(&self) {
        // 同步加载模型下队列恒空，无待清任务。
    }

    fn is_loading_surface(&self) -> bool {
        false
    }

    fn set_script_status(&self, status: u8) {
        self.script_status.store(status, Ordering::SeqCst);
        if status == 0 {
            self.debug_skip_active.store(false, Ordering::SeqCst);
        }
    }

    fn set_magic_path(&self, name: &str, path: &str) {
        let mut table = self.magic_paths.lock().unwrap();
        if path.is_empty() {
            // 文档（setMagicPath.txt）：路径为空字符串时解除分配。若照常插表，
            // resolve 会得到 "/tail" 而非未注册时的 image/ 回退。
            table.remove(name);
        } else {
            table.insert(name.to_string(), path.to_string());
        }
    }

    fn debug_skip(&self, index: i64) {
        if index > 0 {
            // The runtime publishes status 4 at its next status sync. A direct write would be
            // read as setScriptStatus and force a stop.
            self.debug_skip_active.store(true, Ordering::SeqCst);
        }
    }
    fn set_master_volume(&self, volume: f32) {
        self.volumes
            .lock()
            .unwrap()
            .insert("master".to_string(), volume);
    }
    fn set_bgm_volume(&self, volume: f32) {
        self.volumes
            .lock()
            .unwrap()
            .insert("bgm".to_string(), volume);
    }
    fn set_se_volume(&self, volume: f32) {
        self.volumes
            .lock()
            .unwrap()
            .insert("se".to_string(), volume);
    }
    fn set_voice_volume(&self, volume: f32) {
        self.volumes
            .lock()
            .unwrap()
            .insert("voice".to_string(), volume);
    }

    fn load_png_comments(&self, path: &str) -> Option<HashMap<String, String>> {
        let resolved = magic_path::resolve_path(&self.magic_paths, path);
        let bytes = self.resources.read_file(&resolved).ok()?;
        let comments = asb_interpreter::lua_engine::parse_png_text_chunks(&bytes);
        if comments.is_empty() {
            None
        } else {
            Some(comments)
        }
    }

    fn create_emote_layer(
        &self,
        id: &str,
        files: &[String],
        width: u32,
        height: u32,
    ) -> asb_interpreter::Result<bool> {
        let mut loaded = Vec::with_capacity(files.len());
        for file in files {
            let resolved = magic_path::resolve_path(&self.magic_paths, file);
            let bytes = self.resources.read_file(&resolved).map_err(|message| {
                asb_interpreter::Error::IoError(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    message,
                ))
            })?;
            loaded.push((resolved, bytes));
        }
        self.emote
            .lock()
            .unwrap()
            .create_layer(id, loaded, width, height, self.resources.clone())
            .map_err(|message| asb_interpreter::Error::RuntimeError { line: 0, message })
    }

    fn get_emote_layer(&self, id: &str, next: bool) -> Option<bool> {
        self.emote.lock().unwrap().get_layer(id, next)
    }

    fn command_emote_layer(
        &self,
        id: &str,
        next: bool,
        command: EmoteLayerCommand,
    ) -> asb_interpreter::Result<()> {
        self.emote
            .lock()
            .unwrap()
            .command(id, next, command)
            .map_err(|message| asb_interpreter::Error::RuntimeError { line: 0, message })
    }
}

// ── surface 绑定缓存 ────────────────────────────────────────────────
//
// 每个 runtime 拥有自己的缓存，callbacks 只共享该 runtime 的引用。

/// 单条 surface 绑定：引用计数 + 预取的文件字节（读取失败时为 None，
/// 但计数语义照常生效）。
pub(super) struct SurfaceEntry {
    pub refs: usize,
    /// 预取的文件字节。当前只做内存驻留（bindSurface 的引用计数语义已生效）；
    /// GPU 侧预上传需 TextureProvider 配合，接线后此字段即被消费。
    #[allow(dead_code)]
    pub bytes: Option<Vec<u8>>,
}

pub(super) type SurfaceCache = HashMap<String, SurfaceEntry>;

/// bind：引用计数 +1；首次绑定时经 loader 预取字节。返回新的计数。
pub(super) fn surface_cache_bind(
    cache: &mut SurfaceCache,
    path: &str,
    loader: impl FnOnce() -> Option<Vec<u8>>,
) -> usize {
    if let Some(entry) = cache.get_mut(path) {
        entry.refs += 1;
        return entry.refs;
    }
    cache.insert(
        path.to_string(),
        SurfaceEntry {
            refs: 1,
            bytes: loader(),
        },
    );
    1
}

/// unbind：引用计数 -1，归零时移除缓存。返回剩余计数（未绑定时 None）。
pub(super) fn surface_cache_unbind(cache: &mut SurfaceCache, path: &str) -> Option<usize> {
    let entry = cache.get_mut(path)?;
    entry.refs = entry.refs.saturating_sub(1);
    if entry.refs == 0 {
        cache.remove(path);
        Some(0)
    } else {
        Some(entry.refs)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        InputSnapshot, OVERRIDE_IS_DECIDE, OVERRIDE_IS_DOWN, OVERRIDE_IS_DOWN_EDGE,
        OVERRIDE_IS_PUSH, OVERRIDE_IS_UP_EDGE, TOUCH_PHASE_DOWN, TOUCH_PHASE_MOVE, TOUCH_PHASE_UP,
        surface_cache_bind, surface_cache_unbind,
    };
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    #[test]
    fn key_override_zero_masks_all_queries_for_one_frame() {
        let mut input = InputSnapshot::default();
        input.keys_down.insert(1);
        input.keys_down_edge.insert(1);
        input.clicked = true;
        assert!(input.key_down(1));
        assert!(input.decide(1));

        // e:overrideKey{key=1, status=0}：该键所有查询无效化。
        input.key_overrides.insert(1, 0);
        assert!(!input.key_down(1));
        assert!(!input.key_down_edge(1));
        assert!(!input.decide(1));
        assert!(!input.push(1, Instant::now()));

        // 帧末清除后恢复物理状态。
        input.clear_edges();
        assert!(input.key_down(1));
    }

    #[test]
    fn key_override_bits_map_to_individual_queries() {
        let mut input = InputSnapshot::default();
        input.key_overrides.insert(32, OVERRIDE_IS_DOWN);
        assert!(input.key_down(32));
        assert!(!input.key_down_edge(32));
        assert!(!input.key_up_edge(32));
        assert!(!input.decide(32));
        assert!(!input.push(32, Instant::now()));

        // 组合位（如 36 = isDown|isDecide）逐位生效。
        input
            .key_overrides
            .insert(32, OVERRIDE_IS_DOWN | OVERRIDE_IS_DECIDE);
        assert!(input.key_down(32));
        assert!(input.decide(32));

        input.key_overrides.insert(
            32,
            OVERRIDE_IS_PUSH | OVERRIDE_IS_DOWN_EDGE | OVERRIDE_IS_UP_EDGE,
        );
        assert!(input.push(32, Instant::now()));
        assert!(input.key_down_edge(32));
        assert!(input.key_up_edge(32));
    }

    #[test]
    fn reset_all_releases_held_input_and_restores_touch_defaults() {
        let mut input = InputSnapshot::default();
        input.keys_down.insert(17);
        input.mouse_buttons_down.insert(1);
        input.keys_pressed_at.insert(17, Instant::now());
        input.feed_touch(4, TOUCH_PHASE_DOWN, 10, 20);
        input.touch_control.touch_hold_enabled = false;
        input.reset_all();

        assert!(input.keys_down.is_empty());
        assert!(input.mouse_buttons_down.is_empty());
        assert!(input.keys_pressed_at.is_empty());
        assert!(input.touches.is_empty());
        assert!(input.touch_control.touch_hold_enabled);
    }

    #[test]
    fn cursor_follow_reads_back_the_point_it_just_requested() {
        // 脚本的追尾动画先算出每步位移，再重复 10 次
        //   fx = (target - m.x) / 10; tag{"mouse", left=getMousePoint().x + fx}
        // 每步都从"当前"点上加，所以原版引擎里十步正好走到目标。若宿主异步
        // 回投、快照读不到刚请求的位置，每步都从同一起点加，指针只走完十分
        // 之一就停住——这正是弹窗里光标停错地方的现象。
        let mut input = InputSnapshot::default();
        let step = (400 / 10, 300 / 10);
        for step_index in 1..=10 {
            input.set_mouse_point(
                Some(input.mouse_x + step.0),
                Some(input.mouse_y + step.1),
            );
            if step_index == 1 {
                assert_eq!((input.mouse_x, input.mouse_y), (40, 30));
            }
        }
        assert_eq!((input.mouse_x, input.mouse_y), (400, 300));
    }

    #[test]
    fn cursor_follow_without_position_feedback_stops_short() {
        // 对照组：快照位置不更新时，十步都基于同一起点，只走一步的距离。
        let mut input = InputSnapshot::default();
        let step = ((400 - input.mouse_x) / 10, (300 - input.mouse_y) / 10);
        for _ in 0..10 {
            input.mouse_x = step.0;
            input.mouse_y = step.1;
        }
        assert_eq!((input.mouse_x, input.mouse_y), (40, 30));
    }

    #[test]
    fn single_axis_cursor_requests_keep_the_other_axis() {
        let mut input = InputSnapshot::default();
        input.set_mouse_point(Some(640), Some(360));
        input.set_mouse_point(Some(100), None);
        assert_eq!((input.mouse_x, input.mouse_y), (100, 360));
        input.set_mouse_point(None, Some(50));
        assert_eq!((input.mouse_x, input.mouse_y), (100, 50));
        // 两个轴都缺省时不改任何值（`[mouse] hide=` 这类请求）。
        input.set_mouse_point(None, None);
        assert_eq!((input.mouse_x, input.mouse_y), (100, 50));
    }

    #[test]
    fn host_echo_of_a_script_warp_does_not_move_the_snapshot_back() {
        let mut input = InputSnapshot::default();
        input.set_mouse_point(Some(531), Some(447));
        // 回投会带上物理↔舞台的取整误差。
        input.host_pointer(530, 446);
        assert_eq!((input.mouse_x, input.mouse_y), (531, 447));
        // 真实移动（不在脚本设过的点上）照常生效。
        input.host_pointer(700, 600);
        assert_eq!((input.mouse_x, input.mouse_y), (700, 600));
    }

    #[test]
    fn cursor_follow_survives_late_echoes_of_earlier_steps() {
        // adv.lua 的追尾：fx 只算一次，之后每步读当前点再加 fx。宿主会把前几步
        // 依次回投；若采纳这些回投，快照退回上一位置，后面几步就重复同一点，
        // 十步之后只走完一部分距离。这里逐步模拟：设点 → 回投上一步 → 再设点。
        let mut input = InputSnapshot::default();
        let step = (20, 20);
        let mut previous = (0, 0);
        for _ in 0..10 {
            let next = (input.mouse_x + step.0, input.mouse_y + step.1);
            input.set_mouse_point(Some(next.0), Some(next.1));
            // 回投的是上一个位置（含 1 像素取整误差）。
            input.host_pointer(previous.0 + 1, previous.1 + 1);
            previous = next;
        }
        assert_eq!(
            (input.mouse_x, input.mouse_y),
            (200, 200),
            "ten steps must accumulate instead of repeating the first one"
        );
    }

    #[test]
    fn wheel_accumulates_fractional_rows_into_key_edges() {
        let mut input = InputSnapshot::default();

        // 高精度滚轮：0.4 + 0.4 不足一格，仍不产生边沿。
        input.feed_wheel(0.4);
        input.feed_wheel(0.4);
        assert!(input.keys_down_edge.is_empty());
        assert!((input.wheel_accum - 0.8).abs() < 1e-9);

        // 再 0.4 凑满一格：滚轮上 = 136，同一帧给出按下与抬起。
        input.feed_wheel(0.4);
        assert!(input.keys_down_edge.contains(&136));
        assert!(input.keys_up_edge.contains(&136));
        assert!(!input.keys_down.contains(&136));
        assert!((input.wheel_accum - 0.2).abs() < 1e-9);

        // 反向一格：滚轮下 = 137，余额继续往下累计。
        input.clear_edges();
        input.feed_wheel(-1.5);
        assert!(input.keys_down_edge.contains(&137));
        assert!(input.keys_up_edge.contains(&137));
        assert!((input.wheel_accum + 0.3).abs() < 1e-9);

        // 非有限增量直接丢弃，不污染余额。
        input.clear_edges();
        input.feed_wheel(f64::NAN);
        assert!(input.keys_down_edge.is_empty());
        assert!((input.wheel_accum + 0.3).abs() < 1e-9);
    }

    #[test]
    fn reset_all_drops_pending_wheel_remainder() {
        let mut input = InputSnapshot::default();
        input.feed_wheel(0.5);
        assert!(input.wheel_accum > 0.0);
        input.reset_all();
        assert_eq!(input.wheel_accum, 0.0);
        assert!(input.keys_down_edge.is_empty());
        assert!(input.keys_up_edge.is_empty());
    }

    #[test]
    fn omitted_key_override_applies_to_all_keys() {
        let mut input = InputSnapshot::default();
        input.keys_down.insert(13);
        input.clicked = true;

        // e:overrideKey{status=0}：全键无效化。
        input.override_all_keys = Some(0);
        assert!(!input.key_down(13));
        assert!(!input.decide(1));

        // 单键覆盖优先于全键覆盖。
        input.key_overrides.insert(13, OVERRIDE_IS_DOWN);
        assert!(input.key_down(13));
    }

    #[test]
    fn key_override_status_32_freezes_dummy_decide_without_down_edge() {
        let mut input = InputSnapshot::default();
        input.key_overrides.insert(124, OVERRIDE_IS_DECIDE);
        let frame = input.effective_frame(Instant::now());
        assert_eq!(frame.bits(124), OVERRIDE_IS_DECIDE);
        assert!(!frame.has(124, OVERRIDE_IS_DOWN_EDGE));
        assert!(!frame.has(124, OVERRIDE_IS_PUSH));
        assert!(!input.has_raw_decide_or_down_edge(124));
        assert!(input.decide(124));

        // 仅 isDown 位不是 DECIDE，也不会被当成物理边沿。
        let mut input = InputSnapshot::default();
        input.key_overrides.insert(124, OVERRIDE_IS_DOWN);
        let frame = input.effective_frame(Instant::now());
        assert!(frame.has(124, OVERRIDE_IS_DOWN));
        assert!(!frame.has(124, OVERRIDE_IS_DECIDE));
        assert!(!input.has_raw_decide_or_down_edge(124));
    }

    #[test]
    fn push_repeats_after_half_a_second_of_holding() {
        let t0 = Instant::now();
        let mut input = InputSnapshot::default();

        // 按下瞬间：edge 存在 → true。
        input.keys_down.insert(7);
        input.keys_down_edge.insert(7);
        input.note_frame_for_push(t0);
        assert!(input.push(7, t0));

        // 0.5s 内（edge 已清）→ false。
        input.keys_down_edge.clear();
        assert!(!input.push(7, t0 + Duration::from_millis(200)));

        // 0.5s 后持续 true。
        assert!(input.push(7, t0 + Duration::from_millis(500)));
        assert!(input.push(7, t0 + Duration::from_millis(900)));

        // 松开后 false，且时间戳被清理。
        input.keys_down.remove(&7);
        input.note_frame_for_push(t0 + Duration::from_millis(1000));
        assert!(!input.push(7, t0 + Duration::from_millis(1000)));
        assert!(!input.keys_pressed_at.contains_key(&7));
    }

    #[test]
    fn decide_uses_click_for_mouse_and_edge_for_keys() {
        let mut input = InputSnapshot::default();
        input.clicked = true;
        input.keys_down_edge.insert(13);
        assert!(input.decide(1));
        assert!(input.decide(13));
        // 键盘回车按下边沿存在时，键 32（空格）自身无边沿仍非确认。
        assert!(!input.decide(99));
    }

    #[test]
    fn decide_key1_only_uses_its_own_bits() {
        let mut input = InputSnapshot::default();
        assert!(!input.decide(1));

        // Enter 只构成键 13 的 DECIDE，不再合并进键 1。
        input.keys_down_edge.insert(13);
        assert!(!input.decide(1));
        assert!(input.decide(13));

        // Space 只构成键 32 的 DECIDE，默认隐藏而不是前进。
        let mut input = InputSnapshot::default();
        input.keys_down_edge.insert(32);
        assert!(!input.decide(1));
        assert!(input.decide(32));

        // 鼠标点击 / feed_click 仍是键 1 的 DECIDE。
        let mut input = InputSnapshot::default();
        input.clicked = true;
        assert!(input.decide(1));

        // overrideKey{key=1,status=0} 只屏蔽键 1，不影响 Enter。
        let mut input = InputSnapshot::default();
        input.clicked = true;
        input.keys_down_edge.insert(13);
        input.key_overrides.insert(1, 0);
        assert!(!input.decide(1));
        assert!(input.decide(13));
    }

    #[test]
    fn physical_key1_bits_distinguish_click_hold_and_feed_click() {
        let now = Instant::now();

        // feed_click / clicked：一次性 PUSH|DOWN_EDGE|DECIDE，没有 DOWN。
        let mut input = InputSnapshot::default();
        input.clicked = true;
        let frame = input.effective_frame(now);
        assert_eq!(
            frame.bits(1),
            OVERRIDE_IS_PUSH | OVERRIDE_IS_DOWN_EDGE | OVERRIDE_IS_DECIDE
        );
        assert!(!frame.has(1, OVERRIDE_IS_DOWN));
        assert!(input.has_raw_decide_or_down_edge(1));

        // 鼠标按下边沿：DOWN 与边沿位同时存在。
        let mut input = InputSnapshot::default();
        input.mouse_buttons_down.insert(1);
        input.mouse_buttons_down_edge.insert(1);
        input.keys_down.insert(1);
        input.keys_down_edge.insert(1);
        let frame = input.effective_frame(now);
        assert_eq!(
            frame.bits(1),
            OVERRIDE_IS_DOWN | OVERRIDE_IS_DOWN_EDGE | OVERRIDE_IS_DECIDE | OVERRIDE_IS_PUSH
        );

        // 按住鼠标、边沿已清：只剩 DOWN。
        input.mouse_buttons_down_edge.clear();
        input.keys_down_edge.clear();
        input.clicked = false;
        let frame = input.effective_frame(now);
        assert_eq!(frame.bits(1), OVERRIDE_IS_DOWN);
        assert!(!input.has_raw_decide_or_down_edge(1));
    }

    #[test]
    fn override_status_zero_masks_effective_frame_and_clears_after_one_tick() {
        let mut input = InputSnapshot::default();
        input.clicked = true;
        input.keys_down_edge.insert(13);
        input.key_overrides.insert(124, OVERRIDE_IS_DECIDE);
        input.override_all_keys = Some(0);
        let frame = input.effective_frame(Instant::now());
        // 全键 status=0 屏蔽 raw 键；单键覆盖优先，dummy 124 仍是 DECIDE。
        assert_eq!(frame.bits(1), 0);
        assert_eq!(frame.bits(13), 0);
        assert_eq!(frame.bits(124), OVERRIDE_IS_DECIDE);
        assert!(!input.decide(1));
        assert!(!input.decide(13));
        assert!(input.decide(124));

        // 帧末清边沿也清掉 override，下一帧 dummy decide 不能残留。
        input.clear_edges();
        let frame = input.effective_frame(Instant::now());
        assert!(frame.keys.is_empty());
        assert!(!input.decide(124));
    }

    #[test]
    fn touch_feed_tracks_points_and_counts() {
        let mut input = InputSnapshot::default();
        assert_eq!(input.touch_count(), 0);
        assert_eq!(input.touch_point(0), (0, 0));

        // 两根手指按下，按 id 升序枚举。
        input.feed_touch(10, TOUCH_PHASE_DOWN, 100, 200);
        input.feed_touch(3, TOUCH_PHASE_DOWN, 40, 50);
        assert_eq!(input.touch_count(), 2);
        assert_eq!(input.touch_point(0), (40, 50)); // id=3
        assert_eq!(input.touch_point(1), (100, 200)); // id=10
        assert_eq!(input.touch_point(2), (0, 0)); // 越界

        // move 更新位置。
        input.feed_touch(3, TOUCH_PHASE_MOVE, 45, 55);
        assert_eq!(input.touch_point(0), (45, 55));

        // up 标记后本帧仍可枚举，帧末 clear_edges 移除。
        input.feed_touch(3, TOUCH_PHASE_UP, 46, 56);
        assert_eq!(input.touch_count(), 2);
        input.clear_edges();
        assert_eq!(input.touch_count(), 1);
        assert_eq!(input.touch_point(0), (100, 200)); // 仅剩 id=10
    }

    #[test]
    fn multi_touch_limit_truncates_extra_fingers() {
        let mut input = InputSnapshot::default();
        // setUseMultiTouch(2)：只处理 2 根手指。
        input.touch_control.multi_touch_limit = Some(2);
        input.feed_touch(1, TOUCH_PHASE_DOWN, 0, 0);
        input.feed_touch(2, TOUCH_PHASE_DOWN, 1, 1);
        input.feed_touch(3, TOUCH_PHASE_DOWN, 2, 2); // 超上限，忽略
        assert_eq!(input.touch_count(), 2);
        assert_eq!(input.touch_point(2), (0, 0)); // 第三根未入表

        // 同 id 重复 down 不占新配额（视为位置更新）。
        input.feed_touch(1, TOUCH_PHASE_DOWN, 9, 9);
        assert_eq!(input.touch_count(), 2);
        assert_eq!(input.touch_point(0), (9, 9));

        // 无限模式（-1 → None）不截断。
        let mut input = InputSnapshot::default();
        input.touch_control.multi_touch_limit = None;
        for id in 0..5 {
            input.feed_touch(id, TOUCH_PHASE_DOWN, 0, 0);
        }
        assert_eq!(input.touch_count(), 5);
    }

    #[test]
    fn flick_detected_when_up_displacement_exceeds_threshold() {
        let mut input = InputSnapshot::default();
        input.touch_control.flick_sensitivity = Some(30.0);

        // 位移不足阈值 → 无 flick。
        input.feed_touch(1, TOUCH_PHASE_DOWN, 0, 0);
        input.feed_touch(1, TOUCH_PHASE_MOVE, 10, 10);
        input.feed_touch(1, TOUCH_PHASE_UP, 10, 10); // 距离约 14.1 < 30
        assert_eq!(input.flick_edge, None);
        input.clear_edges();

        // 位移超过阈值 → flick，向量为总位移。
        input.feed_touch(2, TOUCH_PHASE_DOWN, 0, 0);
        input.feed_touch(2, TOUCH_PHASE_MOVE, 40, 0);
        input.feed_touch(2, TOUCH_PHASE_UP, 40, 0); // 距离 40 >= 30
        assert_eq!(input.flick_edge, Some((40, 0)));
        // flick 是本帧边沿，帧末清除。
        input.clear_edges();
        assert_eq!(input.flick_edge, None);

        // 禁用滑动（-1 → None）时永不触发 flick。
        let mut input = InputSnapshot::default();
        input.touch_control.flick_sensitivity = None;
        input.feed_touch(1, TOUCH_PHASE_DOWN, 0, 0);
        input.feed_touch(1, TOUCH_PHASE_UP, 999, 999);
        assert_eq!(input.flick_edge, None);
    }

    #[test]
    fn surface_cache_refcount_semantics() {
        let mut cache = HashMap::new();

        // 同一路径 bind 两次只加载一次，需要 unbind 两次才真正释放。
        assert_eq!(
            surface_cache_bind(&mut cache, "image/a", || Some(vec![1])),
            1
        );
        assert_eq!(
            surface_cache_bind(&mut cache, "image/a", || panic!("不应重复加载")),
            2
        );
        assert_eq!(cache["image/a"].bytes.as_deref(), Some(&[1u8][..]));

        assert_eq!(surface_cache_unbind(&mut cache, "image/a"), Some(1));
        assert!(cache.contains_key("image/a"));
        assert_eq!(surface_cache_unbind(&mut cache, "image/a"), Some(0));
        assert!(!cache.contains_key("image/a"));

        // 未绑定路径的 unbind 是空操作。
        assert_eq!(surface_cache_unbind(&mut cache, "image/a"), None);
    }

    #[test]
    fn set_magic_path_empty_string_unbinds_the_prefix() {
        use super::FfiCallbacks;
        use crate::runtime::magic_path;
        use asb_interpreter::lua_engine::EngineCallbacks;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU8};

        let magic_paths: Arc<magic_path::MagicPathTable> =
            Arc::new(std::sync::Mutex::new(HashMap::new()));
        let callbacks = FfiCallbacks {
            input: Arc::new(std::sync::Mutex::new(InputSnapshot::default())),
            magic_paths: Arc::clone(&magic_paths),
            layer_info: Arc::new(std::sync::Mutex::new(Default::default())),
            resources: crate::host_files::default_resources().clone(),
            host: crate::host::HostSession::legacy(),
            surface_cache: Default::default(),
            volumes: Arc::new(std::sync::Mutex::new(HashMap::new())),
            debug_skip_active: Arc::new(AtomicBool::new(false)),
            script_status: Arc::new(AtomicU8::new(0)),
            emote: Arc::new(std::sync::Mutex::new(
                crate::runtime::emote::EmoteState::default(),
            )),
        };

        callbacks.set_magic_path("bg", "background");
        assert_eq!(
            magic_path::resolve_path(&magic_paths, ":bg/title"),
            "background/title"
        );

        // setMagicPath.txt：路径空串 = 解除分配，解析回退到 image/ 约定。
        callbacks.set_magic_path("bg", "");
        assert_eq!(
            magic_path::resolve_path(&magic_paths, ":bg/title"),
            "image/bg/title"
        );
    }

    /// 构造一个仅关注 input 快照的 FfiCallbacks（其余字段用空占位）。
    fn callbacks_with_input(
        input: std::sync::Arc<std::sync::Mutex<InputSnapshot>>,
    ) -> super::FfiCallbacks {
        use super::FfiCallbacks;
        use crate::runtime::magic_path;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU8};

        FfiCallbacks {
            input,
            magic_paths: Arc::new(std::sync::Mutex::new(HashMap::new()))
                as Arc<magic_path::MagicPathTable>,
            layer_info: Arc::new(std::sync::Mutex::new(Default::default())),
            resources: crate::host_files::default_resources().clone(),
            host: crate::host::HostSession::legacy(),
            surface_cache: Default::default(),
            volumes: Arc::new(std::sync::Mutex::new(HashMap::new())),
            debug_skip_active: Arc::new(AtomicBool::new(false)),
            script_status: Arc::new(AtomicU8::new(0)),
            emote: Arc::new(std::sync::Mutex::new(
                crate::runtime::emote::EmoteState::default(),
            )),
        }
    }

    #[test]
    fn surface_bindings_belong_to_their_runtime() {
        use asb_interpreter::EngineCallbacks;

        let mut a = callbacks_with_input(Default::default());
        let mut b = callbacks_with_input(Default::default());
        a.resources = crate::host_files::HostResources::new();
        b.resources = crate::host_files::HostResources::new();
        a.resources.set_override("face", b"A".to_vec()).unwrap();
        b.resources.set_override("face", b"B".to_vec()).unwrap();
        a.bind_surface("face");
        a.bind_surface("face");
        b.bind_surface("face");
        assert_eq!(a.surface_cache.lock().unwrap()["face"].refs, 2);
        assert_eq!(b.surface_cache.lock().unwrap()["face"].refs, 1);
        assert_eq!(
            b.surface_cache.lock().unwrap()["face"].bytes.as_deref(),
            Some(&b"B"[..])
        );
        a.unbind_surface("face");
        drop(a);
        assert_eq!(b.surface_cache.lock().unwrap()["face"].refs, 1);
        b.unbind_surface("face");
        assert!(b.surface_cache.lock().unwrap().is_empty());
    }

    #[test]
    fn touch_callbacks_read_snapshot_and_controls_write_snapshot() {
        use asb_interpreter::lua_engine::EngineCallbacks;
        use std::sync::Arc;

        let input = Arc::new(std::sync::Mutex::new(InputSnapshot::default()));
        let callbacks = callbacks_with_input(Arc::clone(&input));

        // 控制态：setUseMultiTouch / setUseTouchHold / setFlickSensitivity 落进快照。
        callbacks.set_use_multi_touch(1);
        callbacks.set_use_touch_hold(false);
        callbacks.set_flick_sensitivity(25.0);
        {
            let s = input.lock().unwrap();
            assert_eq!(s.touch_control.multi_touch_limit, Some(1));
            assert!(!s.touch_control.touch_hold_enabled);
            assert_eq!(s.touch_control.flick_sensitivity, Some(25.0));
        }
        // -1：无限多点 / 禁用滑动。
        callbacks.set_use_multi_touch(-1);
        callbacks.set_flick_sensitivity(-1.0);
        {
            let s = input.lock().unwrap();
            assert_eq!(s.touch_control.multi_touch_limit, None);
            assert_eq!(s.touch_control.flick_sensitivity, None);
        }

        // getTouchCount / getTouchPoint 读快照真实触摸数据（受上限 1 约束前先设无限）。
        input
            .lock()
            .unwrap()
            .feed_touch(7, TOUCH_PHASE_DOWN, 320, 240);
        assert_eq!(callbacks.get_touch_count(), 1);
        assert_eq!(callbacks.get_touch_point(0), (320, 240));
        assert_eq!(callbacks.get_touch_point(1), (0, 0));
    }
}
