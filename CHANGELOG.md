# Changelog

本文档记录 `art3m1s-core` 的重要变更。

## [Unreleased]

### 修复

- `e:include` 的目标不存在时静默跳过并继续执行脚本；读取、编译和执行错误仍抛出。加载器用 `NotFound` 表达缺失，与可续行 IO 的 include 语义一致。
- 宿主音频命令引用的 `bgm`、`se`、`voice` 资源不存在时只丢弃该次播放，缺失的循环段只忽略循环点；`SHINKI_EMU_ARTEMIS_AUDIO_SOURCE` 保留给读取与设备故障。
- `[mouse]` 的 `hide` 改读作空闲自动消隐的开关：非零值不再立即隐藏系统光标，只按 `autohide` 毫秒启用空闲消隐，未给正数时长时用 1 秒默认值；`hide=0` 仍是显式可见，`null` 不修改设置。
- `var system=get_message_tags` / `get_backlog_tags` 返回的再现标签改为 `标签名,键,值,…` 令牌串（原为 `[font size="40"]` 这种括号写法），与脚本用 `explode(",", …)` 两两取参数的读法一致；`get_message_tags` 遇到 `id` 为空或 `0`（未定义变量哨兵）时落到当前消息层。
- 脚本解析识别 `/* … */` 块注释：注释内容不再被当作剧情文本打印，也不会执行其中的标签；剥离时保留行号，`[lua]` 块内的 `/*` 属于 Lua 源码，不受影响。
- 读档不再重放没有任何字体信息（页首快照为空且页内无 `font` 标签）的消息层。这类层是渲染器隐式创建的兜底层，字体与位置都不可知，按默认字体重放会把文字画到错误位置；修复前核心写进该层的启动脚本残片也因此不会随旧存档重现。
- 读档在执行 `onLoad` 前绑定保存位置的点击等待，避免回调调用辅助脚本后把等待错误绑定到辅助脚本；回调可完成，保存位置仍等待下一次输入。
- 接受宿主的 ABI 滚轮事件（`INPUT_WHEEL`）：按整数行数换算成 `136`（滚轮上）与 `137`（滚轮下）的按下/抬起边沿，小数行数跨帧累积。此前滚轮被当成无效输入，滚动一次就会以 `SHINKI_EMU_ARTEMIS_INPUT` 终止会话。
- 脚本 `[mouse] left=/top=` 的语义对齐原版引擎的同步游标：标签一执行就把位置写回输入快照，随后的 `e:getMousePoint()` 立即读到新点；宿主的指针事件如果只是回投这个位置，不再覆盖快照；超出舞台的坐标只更新快照、不交给宿主。此前快照只由宿主指针事件更新，靠 `getMousePoint()` 累加的“光标追尾”动画每步都从同一旧点算，指针只走完十分之一就停在弹窗按钮外；`mouse_reset` 的越界停留点又会让系统光标闪到右下角。
- `onLoad` 重写脚本栈时，若保存帧及其调用链仍被保留，则保留对应的点击等待；替换掉保存帧时丢弃该等待。
- FFmpeg 自定义 AVIO 按 buffer 指针地址释放；成功、失败和提前停止均在 input 关闭后回收 AVIO，避免非法释放与遗漏回收。
- PF8 索引中的反斜杠条目可通过斜杠或反斜杠读取，保留已有大小写规则，不扩大匹配范围。

### 变更

- 默认 feature 仅启用 `gl-backend`；macOS/iOS 自动编译 Metal，Windows/Linux/Android 自动编译 Vulkan。
- core 动态库只导出 `art3m1s_get_api_v1`；原有 `art3m1s_*` 平铺符号全部退出动态库导出面。对象操作通过不透明句柄，像素/blob/字符串数据继续使用裸指针加长度。
- 移除实验性 Eluna E-Mote 后端：删除 `crates/eluna`、`src/runtime/emote/eluna*.rs`、
  `emote_parity_probe` 工具与函数表槽位 `runtime_set_emote_backend`。E-Mote 统一由内置
  `crates/art3m1s-emote` 提供；这样 core 不再与 `siglus_rs` 各自 vendored 的
  `eluna_rs` 在同一 lockfile 里同名冲突。
- 文件挂载、存档根和资源覆盖改为独立 `HostResources` 句柄；`CoreRuntime` 在加载项目前绑定资源句柄，运行时的媒体、字体、存档和 asset 查询不再依赖进程全局文件表。
- 不兼容旧平铺 ABI。Host 必须通过 `Art3m1sApiV1` 调用 runtime、文件、输入、profiler 和 host events 入口。

### 新增

- 新增 `art3m1s_get_api_v1` 版本化 C ABI 函数表：宿主只查询一次，按 `struct_size`、`abi_version` 和 `magic` 校验后调用；Dart 已开始用该表承接 host events、文件挂载和 runtime 主循环。
- 新增 runtime FFmpeg 视频会话与 `art3m1s_runtime_set_runtime_media_enabled`：运行时解码 YUV420P、按 PTS 投递，并由 GL/Metal 在 GPU 上转换为可采样视频纹理。
- 新增 callback-free host events v1：日志、media、UI、字体、窗口状态和文本替换改为拉取/推送接口，宿主不再需要向 core 保存 Dart callback trampoline。
- 新增 FFI 导出 allowlist 检查脚本，release 构建出现额外 `art3m1s_*` 导出时直接失败。

### 兼容

- native video import/surface、`video_gl_*`、截图、render/output size、upscale mode/render scale、HLSL shader 和窗口方向通知暂不进入 v1 函数表；需要恢复时先设计新的版本化入口。

## [0.4.0] - 2026-09-09

### 变更

- 项目许可证由 AGPL-3.0 更换为 MPL-2.0（文件级 copyleft，兼容 App Store 分发；`crates/pf8` 保留上游 MIT）。
- 将 git 依赖 `asb-decrypt` 更新到 BSD-3-Clause 版本。
- PFS 归档实现整体替换为基于 pf8 的新实现：条目哈希索引、分卷串联读取、显式条目名编码与范围读取；移除 GPL 重写实现及其 git submodule。
- 渲染路径收口为 backend-neutral GPU API：GL/ANGLE 作为参考后端，Apple 平台默认原生 Metal，Vulkan 仅作为实验后端。
- 更新目前 E-Mote 后端实现，扩展了其对 PSB model variant 和私有 motion 语义的支持，修复了部分动画、口型、眨眼和 visibility/alpha 交互问题。

### 新增

- 原生 Metal 后端，经系统共享纹理直接提交给宿主；支持 MetalFX Spatial 超分，并在不支持的设备上回退到 native render。
- 实验性原生 Vulkan 后端（含 Android）；当前不作为 Android 默认路径。
- 后端无关的 post-process 管线：独立 SceneColor / output size，线性放大与空间超分配置。
- 运行时 Artemis HLSL 子集注册与编译，供游戏自定义 shader 使用。
- 宿主运行时覆盖字体接口（`art3m1s_set_font_override` / `art3m1s_clear_font_override`）：脚本自带字体缺译文字形时，由宿主提供 TTF/OTF 覆盖全部脚本字体的光栅化来源。
- 脚本可见的 reported-OS 覆盖，供宿主为控制台门控逻辑指定上报机种。

### 修复

- 编译 ASB/IET 直接解析二进制记录，保留 Lua 字符串、源行号和编译器跳转地址，修复含内嵌引号的脚本在启动时解析失败，以及编译条件分支和循环错误。
- 编译宏保留原文件标签、条件返回和调用期间的参数作用域，支持动态调用目标，防止按钮、语音等宏的可选参数相互污染。
- 按接口约定让 `e:var` 返回字符串、标签过滤器接收求值后的参数，修复非数字字符串比较错误，并补充宏局部变量的查询、写入和恢复。
- 补充 `getFrameNumber`、`getScriptSize`，图层查询返回可见性、透明度及变换属性，修复另一类标签宏模板中按钮未注册、开始游戏后脚本停止的问题。
- 存读档回调传入文件名，编号存档保留编译宏调用参数，不回滚全局存档索引。
- magicpath 支持反斜杠分隔符，避免带尾部分隔符的映射产生重复斜杠。
- 空字体图集及上传失败时不再被当作游戏文件读取，避免误报 `image/text/atlas` 缺失。
- 修复 Lua 标签过滤器返回放行时吞掉同名宏的问题，使背景、事件 CG 和立绘宏可以继续执行；保留非零返回值拦截及过滤器替换命令的行为。
- 启动时按项目字符编码读取可选的 `tag.ini`，支持分节编号参数表和带前缀的日文行标签，避免立绘命令被当成对白；参数表按解释器隔离，不串用其他游戏定义。
- 图层信息查询包含同批尚未派发的图层事件；首次加载图片时按需读取文件头尺寸，避免立绘定位读到宽高 0 后被移出舞台。查询复用合成器规则，不触发额外绘制。
- 导入用 headless caption 探测不再跳过 `[stop]` / 按键等待，避免 boot 脚本在 `[jump label="top"]` 上空转卡死；加载用的 `[wt]` 仍会越过以到达 `[caption]`。
- 读档后保留恢复点的点击等待与消息页，不再被旧 UI 批次或错误行号覆盖；存档保留按钮状态、当前剧情序列化和 onLoad 前的持久 Lua 表。
- 对齐 `[reset]`、`chgmsg` 栈、无 `$` 的 estimate、calllua 队列和 skip/ctrlskip 语义，减少设置回调与快进把人名/对白层搅在一起的问题。
- 修复原生 Metal 在共享 Flutter 纹理上闪烁，以及部分 Vulkan 场景上下颠倒、Android 文本页 ticker 卡住的问题。

### 已知边界

- 原生 Vulkan 仍为实验后端：Android 默认继续使用 ANGLE / OpenGL ES。
- MetalFX Spatial 需要 macOS 13+ / iOS 16+ 且 GPU 支持；不支持 Temporal、FSR 或帧生成。
- HLSL 仍只兼容已验证游戏使用的 Artemis shader 子集。
- E-Mote 对少量未验证的 PSB model variant 和私有 motion 语义仍可能不完整。

## [0.3.0] - 2026-09-01

### 新增

- 新增移动端侧 ASTC 纹理压缩支持。
- 新增 DXT5 纹理压缩支持。
- 新增静止帧跳过重新渲染机制。
- 新增脏区渲染更新机制。
- 调试模式新增 Profiler 功能。
- 新增 libmpv 解码器预热以加速视频解码播放。
- 新增 E-Mote 纹理缓存和释放机制。
- 新增字体纹理缓存机制。

### 变更

- 将 ANGLE 实现统一为 Google 官方分支。
- 画面输出路径更改为系统共享纹理。

### 修复

- 修复了 skip mode 相关 bug。
- 修复了 E-mote 播放计时器和游戏渲染时序不同步的问题。
- 修复了由于自定义参数丢失而造成的逐字动画示例文本无法显示的问题。

### 已知边界

- HLSL 仍只兼容已验证游戏使用的 Artemis shader 子集。
- E-Mote 对少量未验证的 PSB model variant 和私有 motion 语义仍可能不完整，将在下个版本中提供实验性路径扩展对 E-mote 的支持。

## [0.2.2] - 2026-07-31

### 新增

- 增加 intermediate-render 图层组的独立合成阶段，支持组级 alpha、颜色、混合模式、
  mask 和 shader 结果。
- 图层信息查询可返回缓动中的实时位置，并在脚本未指定尺寸时回退到纹理逻辑尺寸。
- BGM 事件支持 Artemis `*_a` 引导段与 `*_b` 循环段的分段播放信息。

### 变更

- 跳过模式不再为每页固定停留三帧；当前页完整显示一帧后即可继续推进。
- 文本排版按脚本的 `spacetop`、`spacemiddle`、`spacebottom`、逐行对齐和字距语义计算。
- 事件过滤器接收注册标签的完整参数，并区分“假装成功”和“假装失败”。

### 修复

- 修复隐藏或删除消息窗父图层、切换 UI、返回标题和转场时剧情文本仍残留的问题。
- 修复侧边浮窗缓动期间 `get_layer_info` 返回旧坐标，导致展开后无法按脚本收回的问题。
- 修复 intermediate-render 把父透明度重复乘到人物面部等重叠子图层，造成局部透明异常。
- 修复异步译文长于原文时 reveal 进度提前结束、后半段文字保持透明的问题。
- 修复居中/右对齐换行、Ruby 行高和脚本字距没有按 Artemis 排版参数生效的问题。
- 修复若干预处理器、系统变量、输入事件参数和消息层恢复语义的兼容性缺口。

### 已知边界

- HLSL 仍只兼容已验证游戏使用的 Artemis shader 子集。
- E-Mote 对少量未验证的 PSB model variant 和私有 motion 语义仍可能不完整。
- 画面输出仍通过宿主读取 RGBA buffer。

## [0.2.1] - 2026-07-27

### 新增

- 增加独立/分层消息图层模式，兼容脚本通过 `chgmsg` 切换文本承载层。
- 字形缓存支持多页 atlas，并在同一字体族中自动寻找缺失字符。

### 变更

- `pfs-upk-rust` 作为固定提交的 Git submodule 接入，构建前需递归初始化 submodule。

### 修复

- 修复嵌套 shader group 没有按场景树顺序递归合成，导致部分品牌页和标题画面纹理缺失。
- 修复切换字体后错误复用旧 glyph，以及单页 atlas 填满后文字突然消失的问题。
- 修复 PFS V8 解密在分块读取时从每个 chunk 重新开始 XOR key，导致超过 16 MiB 的
  OTF 等资源后半段损坏；随机访问现在会按归档内偏移继续 key stream。

## [0.2.0] - 2026-07-27

### 新增

- 将 `asb-interpreter`、`art3m1s-emote` 作为支持 crate 并入仓库；
  常规构建不再依赖缺失的 Git submodule 或 sibling repository。
- ASB/IET 大规模兼容性补全，扩展控制流、文本、图层、媒体、存档、
  系统和 callback event。

- 增加同步文本补丁与非阻塞异步翻译回填，并保护 Ruby 和逐字显示动画。
- 增加触摸、右键、hover、变换后的拖动和基于 alpha 的 hit-test。
- 分离系统存档与编号存档，并扩充 scene、interpreter 和 audio snapshot。

### 变更

- 重构文本渲染、backlog 和 glyph 状态，让 UI 切换与译文复用同一套 scenario text 生命周期。

### 修复

- 编号存档不再序列化或恢复持久化 `g.*`/`s.*` 状态，避免读取旧档后抹掉较新的存档槽。
- 修复 stop/wait、queued tag 和 inline event-frame bookkeeping 引起的
  start/continue/load/save 与返回标题卡死。
  drag release 和 drag 绑定变量不更新。
- 修复关闭 backlog 或其他 `mw` 窗口后剧情无法推进。
- 修复仅供渲染的 texture 被回收后反复 cache hit、刷屏日志并丢失 shader/mask 资源。
- 修复图层视频完成通知、重复启动和 24 FPS 视频锁定游戏渲染循环。
- 修复 E-Mote 部件位置、动作插值、口型、眼球/眨眼与多处 visibility/alpha 交互。

### 已知边界

- HLSL 只兼容测试游戏中观察到的 Artemis shader 子集，不支持任意 HLSL。
- E-Mote 对部分私有 easing/pass 语义、外部纹理和未测试 PSB model variant 的支持仍不完整。
- 部分平台 event 需要宿主实现，否则回退为安全的 no-op/default response。
- 画面输出仍使用 RGBA readback buffer。

## [0.1.0] - 2026-07-26

- 首个公开 Rust runtime，包含 ASB 解释、scene composition、OpenGL 离屏渲染、宿主 FFI、
  PFS 资源和基础存档/媒体/输入接入。
- 增加 E-Mote PSB 解析与 runtime 渲染，包括动作、表情、口型和眨眼。（试验性）
- 增加宿主解码的图层视频；宿主可把借用的 RGBA8 帧直接上传为动态 GL 纹理，无需在
    core 中放入解码器。
- 增加原生对话框 request/response、headless caption probe 和更多宿主 UI/平台回调。
- 为 `system.ini`、脚本和 PFS path 增加 Shift_JIS/UTF-8 charset 处理。
