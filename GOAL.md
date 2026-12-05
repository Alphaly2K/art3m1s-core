# 引擎 Host 接口重构

## 长期目标

- Core 负责脚本、图层、文本、E-Mote、存档格式和平台无关的渲染数据。
- Host 负责物理 I/O、GPU 绘制与呈现、音视频设备和系统服务。
- Artemis 各平台统一使用 Luau。其他引擎保留各自的脚本、资源和存档语义。

## 当前状态

- Artemis v2 已有独立 Core 和 Host SDK。资源、存档、时间、媒体及渲染由 Host 接入。macOS 发布构建在支持的系统与后端上使用 v2，legacy v1 继续提供兼容入口。ABI、线程和帧生命周期规则见 [Host ABI](doc/HOST_ABI_V2.md)。
- HLSL 与 GLSL 由 Host 按预算预热，运行时发现新着色器时按需编译并复用缓存。两者使用统一的帧协议。接口见 [着色器 ABI](doc/SHADER_ABI.md)。
- RFVP、KRKR、Siglus、Sena 和 KatzeSystem2 的适配 crate 集中在 `crates/engines/`。Core 的外部引擎 ABI 入口位于 `src/ffi/engines/`，共享封面解码、句柄与 PCM 位于 `src/ffi/support/`。通用投影帧 Host 位于 `art3m1s-native-render`。Flutter Host 的六套现有引擎适配各有独立目录，复用共享纹理、音频与资源处理。
- Artemis、KRKR、Siglus 和 KatzeSystem2 已接入各自的 E-Mote 路径。Softpal 与 Siglus 的 fork 保留通用成就请求契约，运行时尚未接入成就回调。
- 六套引擎的原生 GPU 播放入口共用 Host 的帧提交路径。Artemis 使用 ARFP，RFVP 使用帧租约，Siglus、KRKR 和 Sena 由适配器生成可重放的命令和纹理。macOS 的 KatzeSystem2 将带投影顶点的三角形和纹理交给共享 Host。旧 ABI 仍提供兼容入口。
- macOS 原生验证覆盖六套引擎的合成播放输入，KatzeSystem2 的投影帧读回和 IOSurface 重绑，以及 Artemis 的 E-Mote、分组、转场、HLSL 和缩略图。macOS Host 支持串联 Anime4K 与 MetalFX。
- Ethornell 的独立适配器将场景、纹理和文字交给共享绘制路径。macOS Host 接管资源读取、存档和系统字体，并通过 Metal 提供 IOSurface 与 RGBA 帧。原生验证覆盖双会话存档隔离、关闭后读档、暂停期间重绑 IOSurface。公开试玩《穢翼のユースティア》以已安装目录布局启动，验证了 1280×720 画面和暂停恢复。脚本请求的原生对话框尚未接入。
- 独立的 `art3m1s-rnscripter` adapter 将场景和选项投影为共用绘制命令。macOS Host 动态库通过 Metal 呈现，已用合成输入验证归档图片、文字精灵、翻译后的对话与选项，以及鼠标和键盘分支选择。Flutter 到原生 Host 的验证覆盖悬停、脚本右键等待、滚轮、键盘捕获和暂停时取消按压。脚本右键菜单及 `systemcall save/load` 使用共享绘制命令呈现存档槽和确认页。右键菜单支持对话回想、跳读与暂时隐藏对白。`systemcall end` 打开退出确认框，默认取消可继续脚本。脚本消息和 CSV 读写已接入 macOS Host。CSV 最后一条记录后的换行不会产生空记录。签名调试包内的 Metal Host 读完以 CRLF 结尾的两条记录后立即返回 `csveof = 1`。官方按钮示例验证了图块悬停、离开恢复和按钮返回值。Metal 读回核对了 2–18 号转场、规则图平铺、马赛克、震屏和转场暂停恢复。Flutter 已接通导入、播放、冻结恢复、每游戏翻译补丁与在线翻译。原生验证还覆盖音频暂停后从原位置继续、AB 循环衔接、编号存档与全局变量恢复。VM 支持 `skip` 相对行跳转和行内 `if`、`notif` 嵌套。字符串拼接可用于路径、条件和动态标签。 `#RRGGBB` 可用于 `stralias`、字符串拼接和比较。macOS 原生回读验证了含颜色表达式的脚本分支。脚本支持 `~`、`jumpf`、`jumpb` 和 `cmp`。存档保留上次执行过的跳转标记。 `tablegoto` 根据索引跳转，越界时执行下一句。`getversion` 返回脚本兼容级别 `296`。原生 Host 验证了游戏通过版本检查并呈现标题帧。 构建使用独立的固定版本源码检出。 `wave`、`waveloop` 和 `wavestop` 使用独立音效声道。存档会恢复循环音效，`stop` 同时停止背景音乐和旧式音效。macOS 使用生成的音频执行了这些命令，混音测试覆盖音量、暂停和编号语音声道。
- RNScripter 的 macOS Host 支持直接呈现到舞台尺寸的 BGRA IOSurface。原生像素检查通过首帧、暂停会话重绑、双会话交接和 RGBA 回读。公开试玩《泡沫》验证了标题菜单、悬停与键盘选择、从标题到首句对白的转场，以及右键菜单关闭后继续对白。标题和开场的 MIDI 背景音乐由 macOS Host 在后台合成，沿用现有音量、暂停恢复与循环。原生像素检查还验证了 Shift-JIS 脚本在页尾遇到配置标点时暂停，以及读档后继续显示剩余文字。 `_@` 和下划线加反斜杠可取消显式等待。旧存档沿用对应的脚本指令布局。
- RNScripter 导入与 macOS 播放支持编号 `.utf` 和 `.utf.txt` 脚本。Metal 首帧验证覆盖带 BOM 的入口、同后缀分卷和入口优先级。 `labelexist` 可根据可选脚本分卷中的标签选择分支。macOS Metal 回读验证了有无分卷时各自的首帧。 扩展脚本头的 `S` 字段可以指定舞台尺寸。Metal 回读验证了 1280×720 舞台尺寸和画面边缘。 `nscript.dat` 可加载按编号排序的 `.np` 更新分卷。Metal 回读验证了存在或缺少更新包时的各自分支，以及更新分卷通过 `tablegosub` 调用子程序、传参并返回同一行继续执行。 存档槽位、全局变量和已读及资源记录按完整脚本摘要保存。原生验证覆盖读取旧目录、安装分卷后的同号槽位、移除分卷恢复旧存档和重新安装分卷恢复新版存档。 `tal` 支持立绘透明度和转场。macOS Metal 与 SDL 回读均覆盖半透明、隐藏及替换立绘后的恢复。 `prnum` 与 `prnumclear` 使用独立的数字显示槽位。Metal 和 SDL 回读覆盖三列数字、同槽替换和清除。 `isdown` 报告按钮等待是否由按下触发，原生验证覆盖鼠标按下、独立抬起、超时，以及普通回车、`getenter` 捕获的回车与 `spclclk` 空格。 `lookbackcolor` 可单独设置对白回顾的文字颜色。Metal 回读验证了回顾界面与当前对白各自使用脚本指定的颜色。
- RNScripter 的 `nsadir` 在下一次 `nsa` 时切换资源包目录。脚本回归覆盖存档恢复和越界路径。macOS Metal 回读覆盖经大小写匹配打开嵌套目录中的 NS2 包，以及切回根目录后刷新同名图片。
- RNScripter 在自动打开对白窗口时执行 `windoweffect`，转场结束后显示对白。读档保留剩余转场时间和待显示的对白。macOS Metal 回读覆盖暂停恢复、文本出现的时机，以及控制行之后的脚本分支。 连续转场使用上一段的完整目标画面作为起点。像素检查覆盖关闭对白窗口后切换背景，以及在两段效果之间暂停和恢复。 `btnwait` 和 `btnwait2` 在关窗转场完成后开始等待。原生回读确认转场结束后才开始计算按钮等待时长。 开启自动关窗时，精灵指令在转场后读取资源和修改场景。官方文字按钮进阶示例使用 `erasetextwindow 0`，macOS Metal 验证了两种悬停提示及点击翻页。
- RNScripter 的 `v` 和 `dv` 语音简写保留文件名的前导零，分别发往传统 WAV 和对白语音通道。脚本回归核对文件路径及通道，macOS Host 的混音回归覆盖两种通道同时使用时的音量控制。
- RNScripter 回想菜单会在已有页面应用新译文。 当前对白和回想都保留原文的缩进与链接边缘空白。VM 回归测试核对了译文布局和链接的原始按钮编号。macOS Metal 验证覆盖暂停时收到译文、恢复后更新旧对白，以及关闭翻译后保留当前页和焦点。 游戏字体缺少字形时，macOS Host 会查找系统字体。Metal 读回验证了使用拉丁字体的游戏可以显示不同的简体中文字形。
- RNScripter 的普通选项和 `cselbtn` 会隐藏开头的脚本反引号。Metal 读回验证了两种选项，脚本仍可读取原始文本。 多行选项支持将分隔逗号放在下一行开头。macOS 验证了第二项可以显示并进入对应分支。 `select`、`selgosub` 和 `selnum` 打开选项时结束自动播放和快进。Metal 回读验证了 `select` 的第一次确认可以进入分支。
- RNScripter 遇到脚本的 99 号 DLL 转场时按指定时长执行交叉淡入淡出。Metal 读回验证了内联转场、编号转场和暂停后继续。
- RNScripter 的 `quakex` 与 `quakey` 按脚本指定次数摆动，振幅随时间衰减。Metal 读回核对了横向和纵向偏移、暂停恢复和结束时归位。 6–9 号帘幕按脚本指定的方向展开。Metal 读回核对了四种方向的条带边界、起始帧和结束帧。
- RNScripter 的 macOS Host 使用 `menuselectcolor` 指定的菜单文字颜色。Metal 读回验证了选中项、普通项、空存档槽和切换选中项。 文字精灵和脚本菜单隐藏旧式反引号。Metal 读回验证了二者的显示，以及使用带反引号的原始文本匹配菜单翻译。 `menusetwindow` 控制菜单背景和标签样式。像素检查覆盖字号、字距、粗体、阴影与背景，脚本行距调整后仍可点击对应选项。
- RNScripter 快进会越过 `delay`，`wait` 按脚本指定时长完成。 脚本显式执行 `click` 时退出快进并等待输入。Metal 读回核对了这两种指令之间的画面变化。 `effectblank` 让有时长的转场和震屏在结束后保留画面。Metal 回读核对了转场结束后的等待和会话暂停后剩余时间。
- RNScripter 支持 `trap`、`r_trap` 和 `lr_trap`。macOS Metal 读回验证了鼠标左右键、Enter、Space 和 Esc 的跳转，以及按钮等待保留原输入、自动播放先退出、命中后目标标签的等待仍需要一次输入。`isskip` 返回当前的快进或自动播放状态。
- RNScripter 的 `btnwait` 和 `btnwait2` 会结束快进。Metal 回读核对了键盘确认后收到的按钮编号与播放状态，以及后续对白仍等待输入。官方按钮示例的五个按钮均显示各自的结果并返回菜单。 快进时 `textbtnwait` 在同一帧返回 `0`，优先于按钮超时。Metal 回读验证了后续 `checkkey` 可读取 `SKIP`，且下一条显式 `click` 仍等待输入。 启用 `autoclick` 或自动播放后，按钮超时返回 `0`。Metal 回读核对了普通超时返回值和暂停后剩余等待时间。 普通按钮等待时，光标不在按钮上也可按 Enter，脚本收到 `0`。原生回读覆盖暂停前按下、恢复后松开的旧事件，以及 `getenter` 返回 `-19`。 普通按钮等待在悬停时也接受空格，默认返回 `0` 和 `SPACE`。原生 Host 验证了后续同一按钮仍能点击。
- RNScripter 的 macOS Host 支持用上下键在脚本按钮间循环，Enter 确认可见焦点。原生测试覆盖官方图集按钮、自定义选项、鼠标接管、暂停恢复和 `getcursor` 按键码。Flutter 集成测试覆盖手柄方向键与确认键。 脚本未捕获滚轮时，滚动不会清除按钮高亮或打断已按下的确认键。Metal 回读同时验证了 `usewheel` 仍返回滚轮码。 方向键移动更新舞台上的指针坐标。原生回读覆盖连续 `btnwait2`、同一位置更换按钮、`btnwait` 清除按钮，以及 `getmousepos` 返回按钮中心。
- RNScripter 的 `windowchip` 随 `texton`、`textoff` 和 `windowerase` 切换关联精灵。macOS Metal 回读核对了隐藏和恢复时的画面、其他精灵的状态，以及退出隐藏后继续脚本。 `texthide` 保留对白窗背景，`textshow` 恢复文字。Metal 回读核对了原文和译文，以及 `textoff` 后窗口保持关闭。
- RNScripter 支持 `linepage2` 的行末等待和翻页，以及 `yesnobox`、`okcancelbox` 的确认结果。macOS 原生验证覆盖横排和竖排、确认框鼠标与键盘操作、默认拒绝及 Esc 和右键取消。存档保留待处理的翻页和确认结果变量。
- RNScripter 的 `bexec` 和 `checkkey` 接入具名按钮事件。 `existspbtn` 为已加载的精灵注册按钮。原生 Metal 验证了点击精灵后进入对应的脚本分支，VM 测试覆盖读档后选择以及缺失精灵。macOS 验证覆盖中键、滚轮、键盘、悬停按钮编号、超时和快进。上一轮按钮等待结束后，迟到的键鼠释放不会推进下一轮等待。 普通按钮等待也支持脚本按需捕获 Page Up、Page Down 和鼠标中键。`getinsert` 和 `getzxc` 已通过 macOS Host 验证，返回脚本约定的值并保留 `checkkey` 事件名。 `useescspc` 区分 Escape、Space 和鼠标点击。`spclclk` 让 Space 激活当前悬停的按钮，macOS 验证覆盖触发时机及旧释放事件。 会话暂停会丢弃尚未执行的游戏输入。原生验证覆盖普通点击和按钮等待，以及暂停前已选定的脚本对话框结果。 `bsp`、`bdef` 和 `bclear` 已接入 macOS Host。Metal 读回检查了按钮的三种姿态、暂停时取消按下态、零号精灵的选中结果及清除按钮后的空白点击。 `transbtn` 和 `btrans` 按精灵帧及按钮图集的像素透明度命中。原生验证覆盖重叠按钮、图集偏移、清除后恢复矩形命中，以及鼠标静止时悬停状态保持稳定。
- RNScripter 在按钮等待结束后只按新对白的长度计算自动播放延迟。VM 回归覆盖两次 `btnwait2` 之间存档和读档，以及随后 `textbtnwait` 的计时。macOS Host 使用更新后的版本通过原生暂停和输入回读。
- RNScripter 执行 `csp` 后移除普通精灵关联的按钮和专属动作。同槽位重新加载精灵时，旧按钮不会出现。VM 回归覆盖存档恢复、清除单槽和全部槽位，以及 `csp2` 保留普通精灵按钮。更新后的 macOS Host 通过暂停及输入回读。
- RNScripter 支持在赋值和条件表达式中用 `mod` 取余，优先级与乘除相同。macOS Metal 回读验证了混合运算进入预期分支。
- RNScripter 的 `gosub` 支持向 `getparam` 和 `getparam2` 传参。VM 回归验证了读取参数前存档并恢复。macOS Metal 回读覆盖整数引用、字符串和省略参数的默认值。
- RNScripter 的 `if` 和 `notif` 按脚本编码比较字符串。macOS Metal 回读验证了 Shift-JIS 和 UTF-8 分别进入符合其编码顺序的分支。
- RNScripter 的 `return $0` 支持空值返回调用方，以及指定标签时跳转。VM 验证了在对白回调中存档、读档和继续对白。macOS Metal 回读验证了两条返回路径。
- RNScripter 支持在子程序参数、跳转、返回和条件中拼接标签。VM 回归覆盖了在读取参数前存档，恢复后检查访问记录和跳转。macOS Metal 回读验证了脚本进入预期分支。
- RNScripter 读档后在 `loadgosub` 前退出自动播放。VM 回归覆盖读档后等待输入，macOS Metal 回读验证了读档回调根据 `isskip` 进入预期分支。
- RNScripter 的 `for` 使用经 `intlimit` 限制后的计数器判断循环是否结束。VM 回归覆盖达到上限时存档和恢复，macOS Metal 回读验证了循环进入脚本指定的 `break` 分支。
- RNScripter 的 `gettag` 支持对白标签中的数值别名和变量引用。VM 回归覆盖对白回调中存档和读档，macOS Metal 回读验证了字面量、别名和变量进入共同分支。
- RNScripter 的 `repaint` 会在后续脚本执行前呈现暂存的图层，并保留对白窗口状态。macOS Metal 回读验证了重绘帧以及下一条指令清除精灵后的画面。公开版《Narcissu》声音模式的脚本验证覆盖 12 首曲目的播放请求和返回标题。
- RNScripter 的 macOS Host 可用 F10 打开脚本定义的多级菜单。原生 Flutter 集成验证覆盖进入点击设置、选择 `CLICKPAGE` 或 `CLICKDEF`、逐级返回，以及两种模式下的对白、翻页和独立 `click` 等待。内嵌菜单也提供系统字体分页、恢复默认字体、音效开关和音效音量。Metal 回读覆盖 10% 音量步进、返回时恢复焦点、切换对白译文字体、保留脚本指定的注音字体以及恢复原字形。混音测试覆盖玩家音效音量与脚本音量叠加、静音继续推进播放和 BGM 音量。字体与音效设置随当前播放会话保留。恢复会话时，指针位置同步会保留 F10 子菜单的键盘选中行。原生 Metal 回读验证了选中行、实际鼠标移动切换选中项，以及关闭菜单后仍停在原来的脚本按钮等待。
- RNScripter 的 `bar`、`selectcolor` 和 `menuselectcolor` 支持字符串表达式指定颜色。存档测试覆盖变量、别名和拼接。macOS Metal 回读覆盖进度条及选项的普通和高亮颜色。
- RNScripter 的 `bg` 支持别名、变量和字符串表达式指定纯色。脚本回归确认纯色不会触发图片读取，macOS Metal 回读覆盖颜色别名、变量、以颜色字面量开头的拼接表达式和具名颜色。
- RNScripter 的 `textcolor` 接受颜色字面量和字符串表达式。存档保留已显示对白的颜色。macOS Metal 回读验证了已有字形保留颜色，翻页后仍使用新颜色。 应用长度不同的译文时，行内颜色在译文对应位置切换。macOS 回读确认译文的两个颜色区域。
- RNScripter 的 `selectcolor` 已接入标准选项和 `cselbtn`，`selectvoice` 通过 Host 混合选项音效。Metal 读回验证了初始高亮、移出选项、鼠标和键盘切换、同名后续选项重置，以及自定义按钮的颜色和脚本跳转。VM 测试验证了读档不重播展开音。签名 macOS 调试包已更新，包内含 RNScripter 播放组件和许可证。
- RNScripter 的 `mesbox`、`yesnobox` 和 `okcancelbox` 标题及正文共用每游戏翻译。macOS 原生验证了运行中启用在线翻译、界面等待时更新译文、空译文时显示原文以及确认框默认拒绝。
- RNScripter 支持 `puttext` 在条件分支中显示字符串变量。原生 Metal 验证覆盖同一字符串内的点击与翻页等待，以及每段对话接收在线译文。VM 存档测试覆盖在两个等待点恢复后继续显示已经求值的字符串。`setwindow` 与 `setwindow3` 支持脚本变量提供窗口颜色。包内 Metal 回读确认变量与字面颜色的绘制结果及边界一致。`locate` 设置后续文字位置。包内 Metal 回读验证了已显示文字留在原处，替换译文改变长度后，后续文字仍按指定位置绘制。`texec2` 在脚本等待选择时保留当前对白，到下一行出现时才翻页。签名调试包的 Metal 回读覆盖对白保留、暂停恢复与点击后翻页。
- RNScripter 在画面留白和窗口外清除鼠标高亮。Flutter 与 macOS Host 的原生回归测试核对了边缘按钮的颜色变化、留白点击返回空白命中及脚本读取上一个有效鼠标坐标。
- RNScripter 支持 `autosaveoff` 和 `savepoint`。macOS 原生 Host 写入两个存档槽并重新打开会话，分别恢复到本页对白首次显示和脚本指定的存档点。 菜单和脚本读档均能恢复待选分支，默认项可用回车确认，恢复时应用当前翻译。 `csel` 期间存档保留进入选项前的检查点。原生 Host 验证了写入存档、重开游戏、恢复选项和进入所选分支。 `textgosub` 回调打开的系统菜单可以写入当前对白检查点。原生 Host 验证了菜单存档、从后续对白读回以及再次翻页。
- RNScripter 在刷新翻译时先处理当前对白和选项，再处理历史对白。macOS 通过 70 页历史的合成脚本验证了在线翻译队列达到上限时，两条当前选项仍最先提交。
- RNScripter 每页从 `textbtnstart` 指定的编号分配文本按钮。Metal 回读验证了第二页链接的悬停颜色与点击分支。VM 回归测试覆盖读档后翻页。`textbtnwait` 保留脚本已注册的按钮，签名调试包已验证连续两次等待均可点击同一按钮。
- RNScripter 的 `rmenu` 脚本菜单项共用每游戏翻译。 `:s` 和 `strsp` 文字精灵也使用每游戏翻译。Metal 回读验证了运行中启用翻译、更新译文、回退原文以及点击更长的译文按钮。脚本查询精灵尺寸时仍返回原始尺寸。原生 Metal 验证覆盖菜单打开后更新译文、空译文回退原文、更新时保留选择，以及译文菜单项执行原脚本动作。 `savename` 指定的存档标题、读档标题和槽位名称共用翻译设置。原生验证核对了打开菜单后更新译文、恢复原文以及保留选中的存档槽。 启用在线翻译时，打开的存档菜单先于历史对白提交请求。带 70 页历史的合成脚本验证了请求队列填满时的顺序。
- RNScripter 支持 `!sN`、`!sd`、`!wN` 和 `!dN`。macOS 原生验证覆盖逐字速度、点击跳过可取消的停顿、会话暂停后保留剩余等待时间，以及提交译文请求时只使用对话文本。
- RNScripter 支持 `versionstr`，SDL 的版本菜单显示脚本提供的两行正文。macOS Host 使用合成项目验证了该命令之后的首帧输出。日文《Narcissu》的公开补丁脚本已通过两级标题菜单并进入正文。RNScripter 支持 `mode_ext`、已读跳过、脚本请求全屏以及 BGM 淡入淡出。macOS Host 使用每游戏存档目录持久化已读位置。原生 Flutter 验证覆盖窗口请求顺序、全屏锁定和脚本等待窗口操作。混音测试覆盖立体声淡变、暂停恢复及并行音效。法文发行版通过 macOS Metal 从标题进入正文并翻页。原生回读验证了对话翻译请求和译文到达后重绘，标题读档菜单已通过原生画面检查，包含使用旧版字体参数的文字精灵。设置页的进度条沿用通用绘制命令，Metal 回读验证了长度与清除。脚本可查询 Host 的实际全屏状态。原生存档验证覆盖自定义菜单写入、重新打开后回到原对白，以及继续下一页。 原生暂停验证覆盖计时保留、暂停前待处理输入的清除，以及忽略暂停中的帧推进和输入。 公开发行的《My Black Cat》通过标题、对白和首个三选一分支的脚本验证。macOS Metal 回读覆盖行内对白颜色、翻页和译文保留颜色。macOS Metal 回读验证了 `monocro` 和 `nega` 的图层边界、反色顺序和淡变。`blt` 的图集复制在场景滤镜之后绘制，原生验证覆盖裁剪、镜像、缩放、暂停恢复和转场。《My Black Cat》公开英文版的 432 条选项路径通过脚本层遍历并回到标题。`ofscpy` 复用 Host 已呈现的画面作为转场起点，待补充依赖独立累积缓冲区的样本。

- 《Hallucinate》在 macOS Metal 显示标题、归档按钮和 SPB 动画。点击开始后，脚本截图生成了 120×80 的 BMP，游戏随后继续推进。Metal 验证覆盖同一轮的场景更新、滤镜、重复保存、清除、路径边界和转场。覆盖截图后通过等价相对路径重新加载时会刷新图像。原版脚本的四条选择路线均已在 VM 中返回菜单。macOS 包内 Host 实测通过原先中断的路线，未知命令记录行号后继续执行。SDL 和 macOS Metal 已接通旧电影图层，按精灵顺序处理画面。原生检查覆盖颗粒、灰尘、动画时间、暂停及隐藏，Metal 还核对了反色叠加和滤镜截图。包内动态库通过《Hallucinate》标题、暂停恢复、开始按钮和截图验证。旧版 DLL 的逐像素一致性尚待核实。
- RNScripter 适配层与 macOS Metal Host 补齐了文字精灵继承 `defaultfont`（保留显式 `spfont`）、`fileexist` 经由共享资产校验并返回布尔结果、异步 MIDI 与一次性/循环 BGM 的 `bgm_playing` 状态同步（切换 MIDI 时清除旧 BGM）、未开启 `transbtn` 时隐藏精灵按钮的指针与键盘焦点命中、同帧移动指针接 `spclclk` 空格按下激活、`F10` 让位已捕获的脚本功能键及仅 `automode` 时的默认菜单回退、按钮等待中鼠标按下先退出自动播放而不触发抬起点击，以及 `windowerase` 隐藏标准选项与 `cselbtn`。适配器投影测试、Host 音频/MIDI 单测与 macOS Metal 读回回归已通过验证。
- CMVS / CVNS 独立适配器（`art3m1s-cmvs`）与 macOS Metal Host 已接入固定提交 `4f893928b0147a3424cccb299d87a56bfbf47a32` 的 `Shizuku-in/cmvs-rs`（`MIT OR Apache-2.0`，无需上游补丁）。适配器将 `GpuTarget`（场景图层与解码视频帧）投影为共用 `SceneFrame` 并在遮罩、屏幕遮罩、Billboard 与 CVNS 图层上使用软件合成纹理回退；macOS Host 接管只读游戏目录、独立每游戏 `ProfileSystemSave` 存档目录、系统 CJK 字体、可选原生音频及暂停控制、按需 Metal 设备帧回读（`0x203e` / `0x2304`），以及 BGRA `IOSurface` 与 RGBA 呈现。适配器投影单测、Host 输入映射单测及 macOS Metal 合成冒烟测试均已通过（覆盖只读游戏目录、双会话存档隔离、输入跳过等待、暂停与暂停期间丢弃输入、延迟及即时截图回读、CJK 字形渲染与双 IOSurface 重绑）。文本/字体/确认原生弹窗与公开实机 Demo 验证待补充。

## 待办

1. 以实际发行游戏补齐跨平台验证。覆盖着色器与 E-Mote、输入与窗口行为、A/B BGM、存档恢复和会话切换。按各平台的实际发行配置核对渲染、设备音频和包内依赖。
2. 使用公开的 NScripter 游戏继续验证 RNScripter，补齐移植版的脚本系统请求和输入边界。
3. `xsystem35-sdl2` 与 `xsystem4` 暂缓接入，当前优先推进 RNScripter 开发与兼容性验证。
4. 为 CMVS / CVNS 补充已解包公开试玩或发行版实机验证，并视需要补齐脚本请求的系统文本/字体/消息弹窗。
