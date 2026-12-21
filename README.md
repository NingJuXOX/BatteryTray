<h1 align="center">BatteryTray · 电量托盘</h1>

<p align="center"><img src="assets/app-source-256.png" alt="电量托盘 logo" width="128"></p>

一个用 Rust 写的 Windows 原生托盘程序：通过 USB HID **只读查询**无线鼠标、耳机等外设的电量，把结果显示在托盘图标和现代面板里。单文件 exe，免安装、无需 Python / .NET / WebView2 / 后台服务。

> 由 Rust + Win32 + Direct2D + DirectWrite 原生实现，是作者的第一个项目。`0.6.0` 起界面全面重构，加入了大量动画；`0.7.0` 起 UI 组件库拆分为独立仓库 [ningora](https://github.com/NingJuXOX/ningora)，以 git tag 依赖接入。问题与建议欢迎提 Issue。

---

## 截图

<p align="center"><img src="assets/shot-devices.png" alt="设备面板"></p>

<p align="center"><img src="assets/shot-access.png" alt="接入页"></p>

<p align="center"><img src="assets/shot-about.png" alt="关于页"></p>

---

## 功能

- **HID 只读查询**：按 VID/PID、Usage Page/Usage、接口号、报告长度匹配 HID 接口，解析电量、在线与充电状态。新设备优先尝试不发送报文的只读 Feature 或 Input 查询；需要查询报文时，只有有依据的协议才使用 Feature / Output 写入。
- **托盘**：每台设备一个百分比图标（>60% 绿、20–60% 黄、<20% 红）；右键可打开面板、刷新、设开机自启、调刷新间隔（默认 60 秒，范围 30–1800 秒）。
- **面板**可用 `--panel`、`--editor` 或 `--about` 打开，分为设备、接入和设置三页。在设备卡片或接入侧栏拖动即可调整顺序并自动保存。设备图居中，断连时保留的读数标为“上次电量”。支持自定义主题色、图标预览和刷新间隔。
- **主题色**可点预设色或「选色」打开系统调色板，也可在输入框粘贴 `#RGB`、`#RRGGBB` 或直接输入六位色号。确认后，主题色和调色板里的自定义色保存在本机。
- **电量动效**可在设置里选择星轨、潮汐或脉冲。卡片在进入设备页、悬停、刷新和读数变化时播放。样式和开关仅保存在本机。
- **托盘电量**的三种静态样式都保留设备图标，充电时在角落加闪电。默认的「底部条」在图标下方显示余量，「电量环」环绕图标，「侧边条」在右侧从下往上填充。选择后立即应用到所有托盘设备并在本机保存。没有读数时显示设备图标和空电量条。同类型设备可在接入页分别指定不同的托盘图片。
- **向导**：接入页列出 HID 设备，用 Windows HID 原生解析器寻找标准 Battery Strength 字段并预填只读候选（标为「标准电量」）；也可以粘贴 AI 提示词或协议 JSON。新增、修改协议或重新启用时，请先试读并确认电量。试读失败或与参考值相差超过 10 个百分点时，只能停用保存。单改名称和图标无需试读。支持内置图标或本地图片（PNG / ICO / BMP / SVG）。
- **架构**：托盘是唯一 HID 数据源，面板只订阅 `readings.json` 快照，避免两个进程抢同一接收器。面板空闲时低频轮询、动画用高精度定时器按刷新率分帧、隐藏时释放离屏缓冲。
- **命令行**：枚举、扫描、协议试跑与写入均输出 JSON，方便脚本或 AI 助手调用。
- **Agent 分析**：单 EXE 提供 USB 接口与访问错误取证、来源约束查询和 JSON/Markdown 报告；电量解码与设备数据新鲜度分开，待核验数值不算验证成功。使用方法见 [分析工具说明](docs/agent-analysis.md)。

---

## 快速开始

从 [GitHub Releases](https://github.com/NingJuXOX/BatteryTray/releases/latest) 下载 `BatteryTray-<版本>-x64.exe`，放到任意目录双击运行。首次启动托盘没有设备，右键 →「打开面板」→「接入」添加第一台。配置在 `%APPDATA%\BatteryTray\`，卸载只需删掉 exe 和这个目录。

> exe 未签名，SmartScreen 可能拦一下：点「更多信息」→「仍要运行」；文件被拦时右键 →「属性」→ 勾选「解除锁定」。这是未签名程序的正常提示。

自己构建需要 Windows 10/11 x86_64、Rust ≥ 1.85 与 GNU/MSVC 链接器（MSVC 需 Visual Studio Build Tools）：

```bash
cargo build --release
cargo test
cargo clippy --all-targets -- -D warnings
```

产物在 `target\release\battery-tray.exe`。UI 库已拆为独立仓库 [NingJuXOX/ningora](https://github.com/NingJuXOX/ningora)（crate 名 `ningora`），以 git tag 依赖接入。安装入口：`--install`（桌面入口 + 开机自启）、`--install --no-startup`（只建入口）、`--install-desktop`（只建快捷方式）。开机自启用「启动」文件夹的快捷方式，托盘右键可随时开关。

> exe 是 GUI 子系统，命令行输出要重定向，例如 `battery-tray.exe --catalog > catalog.json`。

---

## 命令行参数

不带参数 = 托盘常驻。

| 命令 | 作用 |
| --- | --- |
| `--help` / `-h` | 用法 |
| `--panel` / `--editor` / `--about` | 打开新界面的设备 / 接入 / 设置页；`--editor --key KEY` 直接编辑设备 |
| `--analyze [--vid VID --pid PID] [--out 新报告.json]` | 单 EXE Agent 分析：总线/访问错误/原始报告/常用查询/品牌路线，生成 JSON 和 Markdown |
| `--version` | 输出程序版本并退出 |
| `--catalog` | JSON：配置、设备与全部 HID 接口 |
| `--export-protocol <key>` | 打印该设备可粘贴的协议 JSON |
| `--scan --vid 0x1234 --pid 0x5678 [--mi N] [--passive-ms N]` | 只读收集原始响应 |
| `--send --vid V --pid P --hex "…" --confirm-query [--mode feature\|output] [--mi N]` | 核实自定义查询后发送一次。Feature 支持 `--read-report-id N` 和 `--read-len N` |
| `--try-protocol device.json [--expect 60] [--protocol-exit]` | 试读并输出 `.result.json`，不改配置 |
| `--apply-profile device.json --dry-run` | 校验并试读整批设备，不写配置。`-` 代表标准输入 |
| `--apply-profile device.json --confirm-apply` | 人工核实后再次试读，全部通过才写入。更新设备需显式提供 `key`，仅合并协议字段 |
| `--once` / `--probe` / `--list-hid` | 单次读数 / 逐台探测 / 列出 HID 接口 |
| `--install [--no-startup]` / `--install-desktop` | 桌面入口与开机自启 |

Agent 接入须先调用 `--analyze`；它的 `ok` 表示报告生成，不表示电量已确认。遇到共享冲突或拒绝访问先提供证据报告，不自动退出驱动。用法和范围见 [Agent 分析工具](docs/agent-analysis.md)。

`--catalog` / `--scan` / `--send` / `--apply-profile` 输出带 `ok` 信封的 JSON，成功退出码 0、失败 1；`--export-protocol` 成功时直接输出协议对象。发送自定义报文前请确认它只是查询，不会改变设备持久状态。

---

自定义 Feature 或 Output 命令需要在核实来源、目标与只读用途后显式添加 `--confirm-query`，包括试读和 `--dry-run`。`--test` 单独使用不能授权写入。`--analyze` 的私有查询仍需 `--evidence`。确认仅表示调用者已核实用途，程序无法从任意字节判断设备端副作用。

自动化可加 `--protocol-exit`。读到有效非缓存电量且与已提供的参考值相差不超过 10 个百分点时，`protocol_ok=true`，该模式退出码为 0，停止修改协议和自动重试。若未提供参考电量，则只检查解码。默认退出码继续跟随 `ok`。设备采样新鲜度未证实时 `ok=false`，仍需人工复核。

Windows 完整测试使用 `cargo test --locked`。Windows 和 Linux 均可运行 `cargo test --locked --lib`，其中 HID 模拟回归无需连接实物，Linux 不构建 Windows 托盘与面板。

## 配置与数据

全部在 `%APPDATA%\BatteryTray\`：`config.json`（主配置）、`readings.json`（快照）、`refresh.request`（刷新标记）、`batterytray.log`（诊断日志，>256 KiB 轮转）、`config.json.corrupt-<时间戳>`（损坏备份）。配置用「临时文件 + 原子替换」写入，并按 `mtime + size` 做进程内缓存，文件没变不重复读盘。

最小配置示例（字段可只写要覆盖的部分，缺省按通用默认值补齐；vid/pid 用十进制）：

```json
{
  "interval": 60,
  "devices": [{
    "key": "my_mouse", "name": "我的鼠标", "protocol": "hid_feature",
    "enabled": true, "show_in_tray": true, "uid": 1, "icon": "mouse", "icon_path": "",
    "match": { "vid": 4660, "pid": 22136, "usage_page": 65535, "usage": 2, "interface_number": -1 },
    "request": { "bytes_hex": "00 F7", "settle_ms": 50, "timeout_ms": 1000 },
    "response": { "battery_offset": 3, "online_offset": 5, "online_equals": 0, "report_id": 0 }
  }]
}
```

`protocol` 支持三种传统传输方式、组合查询和罗技 HID++。

- `hid_feature`：写 Feature 后读 Feature；`hid_output_input`：写 Output 后读 Input；`hid_event`：可选 Output 控制握手后监听主动推送的 Input 事件（纯监听时 `request.bytes_hex` 可留空）。
- `hid_exchange`：由 `request.write`（`none` / `feature` / `output`）与 `request.read`（`feature` / `input` / `both`）组合。`write=none` 时 `bytes_hex` 必须留空，绝不发送任何报文：`read=feature` 直接 GetFeature，`read=input` 只监听 Input，`read=both` 先尝试 Feature 再等待 Input。`write=feature` 或 `output` 才会在每轮先写 `bytes_hex`、等 `settle_ms`，再读取；`attempts` 限制在 1–5 轮，`interval_ms` 为轮间等待（0–5000 毫秒），默认 1 / 0。Feature 读取优先使用 `request.read_report_id`，再取 `response.report_id`，否则用 0。`request.read_len` 仅控制 Feature 读取，Input 使用接口报告长度。`response.report_id` 用于过滤实际响应。
- `logitech_hidpp` 在罗技厂商接口上动态发现电池功能，不接受自定义 `bytes_hex`。

外部 JSON 必须明确给出 `protocol`、`match.vid` 和 `match.pid`。通用协议还要指定 `response.battery_offset`。接口选择同时核对方向、长度和显式条件，多个可用集合时停止并列出候选。`timeout_ms` 为 50–10000，`settle_ms` 为 0–5000，越界输入直接拒绝。单设备每轮计划等待总量上限 15000 ms，包含重试间隔，系统 I/O 耗时另计。

对于复用 Input 的接收器，请根据返回报文填写 `response.match_bytes`。例如 P713 的 `00 12 07` 查询需设置 `report_id=0`，并用 `[{"offset":1,"mask":255,"value":18},{"offset":2,"mask":255,"value":7}]` 同时匹配命令和子命令。只检查第一个命令字节无法排除 `12 08` 通知。该示例来自模拟回归，仅适用于对应协议。

`response` 的偏移相对包含 Report ID 的完整响应，`-1` 表示禁用该检查。旧配置仍按原格式加载。已知会混淆通知包的 P713 查询需补齐身份校验后才能继续读数。设置页「导出协议」和 `--export-protocol` 只带 `protocol` / `match` / `request` / `response`，导入其他电脑时仍须实机读到电量。

接入向导在 Windows 上通过系统 HID 解析器（`HidD_GetPreparsedData` / `HidP_GetValueCaps`）查看已枚举接口的值能力；句柄只读，不发送报告。只接受 Usage Page `0x06` / Usage `0x20`、逻辑范围 0–100、单个报告、位宽 1–16 位的 Battery Strength 字段。系统解析器不直接给出位偏移，因此程序在本地合成报告缓冲区，用 `HidP_GetUsageValue` 找出连续的字段位并换算为 `battery_bytes` 1–2 字节，生成 `hid_exchange` + `write=none` 候选。编号报告和无编号报告（Report ID 0）都支持：Windows HID 缓冲区在两种情况下都带首字节报告 ID，后者该字节为 0。不会猜偏移，也不会自动保存：仍须实机试读并确认电量。没有该标准字段的设备仍走原来的种子 + 提示词流程。

其他华硕型号可在接入向导里用 `hid_event` 或实测的 `hid_output_input` 手动适配。

配置的 `devices_version` 当前为 1；读到更高版本会加载并保留未知字段，但拒绝写回，以免降级。手工改配置建议在托盘退出后进行。

---

## 试读纠错与双模式设备

- 试读失败或与参考电量相差超过 10 个百分点时，点击「复制纠错提示词」把本轮结果交给 AI 核对。复制不会再次访问设备。修改协议或参考值后需重新试读。
- 同一设备有线和无线使用不同 PID 时，在接入页选中已保存的设备，点击「复用协议」，选择新连接并单独验证。两种模式共用一个图标和通知设置。接收器一直插着时，建议将有线模式设为主连接。
- 详见[接入向导与二轮纠错](docs/agent-analysis.md#接入向导与二轮纠错)及[多个离线码与无效原值](docs/agent-analysis.md#多个离线码与无效原值)。

## 运行逻辑

- 托盘按 `interval` 刷新，结果写入 `readings.json` 并更新图标；面板每 1.5 秒订阅一次，点「刷新」只是投递请求标记。托盘未运行时面板回退本地读取。
- 跨进程设备锁按接口路径命名，两个配置指向同一接收器会共用一把锁（等待超时 2.5 秒）；每台设备各起一个线程读取，结果按配置顺序返回。
- `hid_feature`、`hid_output_input` 和 `hid_exchange` 共用 `attempts` 与 `interval_ms`。设备忙、未收到匹配响应或传输暂时失败时可按配置重试。明确离线或权限不足时停止。单次配置仍允许在预算内针对暂时性 Windows 错误重开一次，多次配置不会再叠加整轮重试。
- 2.4G 接收器拔掉后图标连续两轮枚举匹配不到才移除，避免插拔其他 USB 设备时闪一下；休眠设备的最后读数会保留并标注时间，不计入连续失败。
- 设备列表为空时托盘保留一个通用图标用于打开面板。

---

## 项目结构

| 路径 | 职责 |
| --- | --- |
| `src/main.rs` `src/lib.rs` | 入口与模块声明（可测试部分与 Windows 实现分离） |
| `src/platform/tray.rs` | 托盘循环、菜单、图标、请求轮询 |
| `src/platform/gui/shell/` `studio.rs` | Direct2D 面板：`shell/` 用 `ningora::ui::View` 重建并分发设备 / 设置 / 接入三页；`studio.rs` 是会话与业务入口，`studio/types.rs` 定义 `PanelState` / `Command` / `Receipt`，`studio/release.rs` 负责带摘要校验的更新下载。`update.rs` 是纯校验与更新包安全规则。 |
| `src/platform/gui/task.rs` `mod.rs` | 后台任务、DPI 与图标、窗口分发 |
| `src/platform/hid.rs` `sync.rs` `system.rs` | HID 读写与锁、进程单例、快捷方式与自启 |
| `src/battery.rs` `descriptor.rs` `candidates.rs` `profiles.rs` `config.rs` | 读数调度与组合传输、标准电量字段模型与纯解析器、候选聚合与自动识别、配置与提示词、原子读写 |
| `src/protocol.rs` `refresh.rs` `policy.rs` `snapshot.rs` | 协议结构、刷新策略、状态判定、跨进程快照 |
| `src/icon.rs` `error.rs` `device_api.rs` `log.rs` | 图标、错误类型、命令行接口、诊断日志 |
| UI 库 | 独立仓库 `NingJuXOX/ningora`：`ui/` 声明式布局、控件运行时与受控文本编辑，`paint.rs` 绘制与缓存、`widgets/` 控件、`anim.rs` 动画轨道、`frame.rs` 统一窗口宿主与帧节拍；展示页在 ningora 仓库 `cargo run --bin ningora-gallery` |
| `assets/app.ico` `build.rs` | 图标资源与 exe 资源段 |
| `tests/integration.rs` | 集成测试 |

**可访问性与高对比度**：面板声明式的设备、设置、接入三页把最新语义树交给 ningora 的 Windows UI Automation 提供器；宿主导航栏的“设备 / 接入 / 设置”以三个稳定的 TabItem 节点追加到同一树，公开选中状态、实际绘制区域和焦点；`SelectionItem.Select` 转到原有的 `activate → show_page`，`Focus` 在导航项上绘制焦点环。有模态弹窗时只发布模态容器和当前可操作按钮，隐藏背景页面、导航项和旧节点；`Focus` 留在弹窗内，`Click` 只映射到弹窗真实按钮并复用既有 `activate`，背景节点、过期节点和未知请求被拒绝。打开时默认聚焦“取消”，Tab/Shift+Tab 在三/两个按钮间循环，Enter/Space 触发当前按钮，Esc 走原取消路径，其他按键、滚轮和字符输入不会到达被覆盖的页面。关闭后重新发布当前页面与导航树。`Shell::accessibility_action` 将按钮/开关、滑块、受控输入以及上述导航和弹窗请求转回既有处理，不新增旁路业务写入口。宿主把自绘 toast 作为非交互 Status 节点发布：只有存在文本、reveal>0.01 且没有模态遮挡时才进入树，具有稳定 id/key、与绘制相同的窗口 DIP 区域和当前文本；不在键盘焦点顺序，也不接受 Click/Focus。库层给它 polite live 语义，真实通知由宿主周期计时自然撤回。高对比度使用系统 Window/WindowText/Highlight/HighlightText 配色；`WM_SETTINGCHANGE` 会刷新主题。

**已完成的实窗验收（Windows UI Automation）**：`src/platform/gui/shell/live_uia.rs` 的 opt-in 测试让测试进程直接托管生产 `Shell`，每个场景使用独立临时配置，测试构建在后台任务中使用离线更新回执，再由外部 `UIAutomationClient` 查询和操作真实顶层窗口；它不会读取或修改已安装应用的配置。用 `cargo test --lib live_uia_exercises_all_three_migrated_pages -- --ignored --nocapture --test-threads=1` 重跑。本次观测：设备空态读到 5 个节点（含“接入一台”和 3 个导航 TabItem），Invoke 后同窗切到接入页并出现 `new-device`（10 个节点）；设置页读到 34 个节点（文本、受控输入、按钮、复选开关、分隔节点与 3 个导航项），ValuePattern 将刷新间隔 60→90，Invoke 应用后临时配置确实持久化为 90；新设备接入页读到 10 个节点（含启用的 `new-device`）。

**宿主自绘导航栏的真实 UIA 验收**：同一实窗测试仅通过 `SelectionItemPattern.Select`（不模拟鼠标、不发送快捷键）遍历“设备→设置→接入→设备”。起始只选“设备”，`SetFocus` 后该项 `HasKeyboardFocus=True`；系统布置的 3 个节点均为启用的 `ControlType.TabItem`，具名“设备 / 接入 / 设置”，每个节点的 `IsSelected` 在切换前、中、后与当前页面一致。选择“设置”后真实出现 `input-220/222`，选择“接入”后出现 `new-device`，回到“设备”后重新出现“接入一台”；每次均保持同窗，单轮 UIA 测试及其余设备、设置、向导和合成 DPI 场景全部通过。

**早期版本的模态弹窗实窗验收记录**（当前试读未通过时已改为停用保存） 宿主的更新确认和“未读取到电量”确认均把旧式自绘弹窗显式接入同一语义树。容器使用 `AccessibilityRole::Dialog`，共享绘制用的标题/正文，默认焦点在安全的“取消”；更新弹窗公开“取消 / 确定”，保存确认公开“取消 / 再次试读 / 直接保存”，节点的位置与 `widgets::dialog` 的卡片、按钮几何对应。确定性单元测试覆盖了仅三个/四个模态节点、背景与过期节点拒绝、Focus/Invoke、Tab/Shift+Tab 环绕、Enter/Space/Esc、字符与滚轮隔离以及真实绘制按钮的悬停/按下/释放；不调用会下载更新或保存设备的分支。实窗测试在临时 `Session` 上显式打开带假版本号的更新确认（只验证界面，不访问更新服务），外部 UIA 在弹窗期只读到 `dialog-update` 容器和 `dialog-cancel/dialog-confirm` 两个按钮，没有 `input-220`、导航 Tab 或背景 toast；AccessKit 在 Windows 把该角色映射为 `ControlType.Window`，其标准 `WindowPattern.Current.IsModal` 实测为 True。UIA `SetFocus` 使确认按钮的 `HasKeyboardFocus=True`，再聚焦取消也为 True；仅通过 UIA `Invoke` 取消后，真实 `input-220`、三个导航 TabItem 和背景 Status 全部恢复。“未读取到电量”场景直接在临时接入向导的显示设置步打开弹窗。UIA 只读到一个模态窗口和三个按钮，依次对“再次试读”“直接保存”“取消”设置焦点，仅调用“取消”。关闭后设备名 Probe 和导航恢复，临时目录没有生成 config.json。后台回执到达时即使已切换页面，也由活动弹窗独占按钮路由，关闭后拒绝旧按钮。

**刷新间隔与提示事件**　外部 STA 客户端只监听测试窗口的子树，按事件缓存的 AutomationId 区分输入框和提示。连续输入 90 和 120 秒并分别应用，`input-220` 两次发出 `ValueProperty` 变化。第一次新增 `status-toast`，第二次在同一条提示仍可见时替换文案。两次 `LiveRegionChanged` 的缓存名称分别为“间隔已改为 90 秒。”和“间隔已改为 120 秒。”。提示自然消失后计数保持 2，临时配置最终为 120。关闭更新弹窗恢复背景提示时，独立客户端也收到一次事件。

**实时状态边界**：本机 Windows/`.NET` 外部客户端用 `GetCurrentPropertyValue(AutomationElementIdentifiers.LiveSettingProperty)` 读取 Status 时返回 `System.ArgumentException: Unsupported Property.`；所以实窗只确证 StatusBar 角色和真实 `LiveRegionChanged`，不声称外部已读回 polite 属性，该元数据由库/宿主的无窗口测试确认。UIA 客户端需在 toast 出现前已激活提供器；首次激活只发布当时已有子树，不补播首帧已存在的通知，实测主动通知覆盖新增、替换文案和恢复 Status。单独订阅的 `NameProperty` 在本机没有收到回调，不能将实时事件的缓存名称等同于独立属性通知。没有运行 NVDA/Narrator 人工听读。

更深入的同一实窗验收：把设置窗口请求缩到 840×560 物理像素后，窗口被钳制为 1100×800（本次桌面 125% 缩放下的 880×640 DIP 最小尺寸）。底部“检查更新”按钮在滚动前下缘为 1099，已超出窗口下缘 1021；外部 UIA `SetFocus` 后 `HasKeyboardFocus` 从 False 变 True，按钮上缘 1054→942、下缘 987，实际被滚入窗口且仍具名可用。接入向导从“JSON 导入”进入协议步，UIA `ValuePattern.SetValue` 写入 `{"name":"Probe"}` 后读回一致；Invoke“下一步”进入显示设置步（25 个节点，含 `name-input`、图标按钮和 `form-enabled/tray/notify` 复选开关），JSON 名称自动带入为 `Probe`，UIA 改成 `Probe UI` 后读回更新，`form-enabled` 从 On 切换为 Off；Invoke“上一步”回到协议步（5 个节点），协议原文完整保留。没有执行需要真实设备的“试读”或“保存”。

**合成 DPI 消息的宿主验收**：同一实窗测试向窗口发送带有建议矩形的 `WM_DPICHANGED`，不改桌面缩放设置，也不冒充跨显示器切换。起始 UIA 窗口为 1418×997、设置输入框宽 120 高 42；请求 96 DPI 后窗口变为 1136×800，输入框宽 96 高 34，值仍为 `60`；请求恢复原 DPI 后窗口回到 1418×997，输入框回到 120×42，值仍为 `60`，34 个语义节点恢复完整。测试已断言缩放前后控件几何确实改变、恢复后与原值差不超过 2 像素、受控值保留。

**动画节拍与耗时**　运行 `target/release/battery-tray.exe --anim-probe`，无需先启动托盘。静止进度提示由空闲计时器处理到期，任务完成后通过窗口消息唤醒。报告 `target/anim-probe.txt` 保留原有 24 段卡顿判定，另列相邻 EndDraw 的间隔、Shell 绘制（含布局与语义快照）、UIA 发布至 EndDraw 返回的耗时及两段合计，单位为微秒。合计不含等候下一帧和标题栏同步，也无法测量物理屏幕扫描。10 ms 预算统计包含首个非预热帧和跨段间隔，`over_budget` 单独计数，不改变原卡顿退出码。

在本机 Windows 隔离桌面、临时空配置下，系统报告 280 Hz。旧算法将 240 Hz 上限再三分频至 80 Hz，间隔中位数 12.956 ms。现将活动帧率上限设为 144 Hz，四轮 release 测试各 24 段均通过，中位数 7.286–7.325 ms，P95 为 7.767–7.944 ms，共 3496 个间隔中有 8 个超过 10 ms，最长 13.874 ms。注入 40 ms 停顿时检测到 41.2 ms 间隔，退出码为 1。严格逐帧 10 ms 目标仍未达成。

**探针退出码修正**：此前报告打印 `anim-probe exit=0`，但 Node `spawnSync` 观测到实际 Windows 退出码为 2170；同一发布程序的 `--help`、`--version` 均为 0，最小的 Windows 子系统 Rust 进程和调用 `AllocConsole` 的对照进程也都是 0。探针现在在报告和摘要输出已刷新后调用 `TerminateProcess(GetCurrentProcess(), code)`，不再让探针进入会改写状态的原退出路径；具体是哪个退出阶段回调改写未进一步定位。重建后同一 Node 测量返回 `status=0, signal=null`，报告保留 24 段通过和 `anim-probe exit=0`。这项改动只作用于 opt-in 的 `--anim-probe`，不改变正常面板退出。

**真实发布窗口画面检查**：用独立 PowerShell 进程启动 release 探针，按其 PID 与标题定位真正的产品窗口，以 `PrintWindow(..., PW_RENDERFULLCONTENT)` 读取其自然尺寸 **1134×798**；未通过 Win32 强制缩小窗口。实拍可见标题栏、三项侧栏导航、设备页标题/刷新信息与两张设备卡片，卡片和首屏内容边界完整；D2D 内容不是黑帧。该次由 `Process.WaitForExit` 实测 **EXIT=0**、标准输出 **24 段通过**、stderr 为空。采集含个人设备名称/图标的截图仅作一次性验收，不纳入仓库或发布物。此检查不等于真实读屏器、高对比度切换或跨显示器人工验收。

**仍待验收**：当前语义树覆盖三页内容、自绘导航、两种宿主模态弹窗的容器/按钮语义与键盘路径，以及由宿主发布的常规 toast/Status；尚未完整覆盖忙碌进度、独立名称/说明变化等更广泛的主动通知、系统标题栏、文本选区、滚动 pattern 与富文本 UIA pattern。LiveSetting 的客户端可读性与首次激活通知边界见上。NVDA/Narrator 等真实读屏器的人工听读、真实桌面高对比度切换后的截图/听读、真实跨显示器 DPI 切换仍未完成实际验收；最小窗口目前只在本机 125% 缩放下实窗验证，其他缩放比例的完整视觉验收仍需实测。合成 DPI 消息只覆盖宿主重算和缩放恢复，不替代物理屏幕变化时的 Direct2D 目视检查。

项目启用严格 lint：禁止 `unwrap` / `expect` / `panic`，所有 `unsafe` 块必须写安全理由。CI 在 `windows-latest` 上跑 `cargo fmt` / `clippy` / `test` / `build --release`。仓库行尾不统一（早期 CRLF 与后来 LF 混用），改文件前先看 `git ls-files --eol`，按索引行尾写回；`cargo fmt` 会统一成 LF，跑完需恢复。

---

## 常见问题

**SmartScreen 拦截？** 见「快速开始」的未签名说明。

**面板是空的？** 首次启动没有设备时，点「接入」按向导实测读到电量后才会出现卡片；

**接入时为什么自动填了协议？** 向导通过 Windows 自带的 HID 解析器找到了标准 Generic Device Controls / Battery Strength 字段，会标为「标准电量」并填入 `hid_exchange` 只读候选（`write=none`）。字段的位偏移由本地合成报告缓冲区推算，不向设备发送任何报告。这只是待验证建议，不会自动保存或写入配置；请直接试读并确认真实电量。没有识别到标准字段时仍可用 AI 提示词或手动协议。

**已有配置需要调整吗？** 缺省仍为 1 次、间隔 0 毫秒。旧的 `hid_feature` 和 `hid_output_input` 如果写过 `attempts > 1`，现在会按配置重发，请确认设备允许重复查询。无系统错误的 Feature 空响应会标为离线，有缓存时显示休眠并保留原读数时间。设备有明确状态码时可配置 [忙碌与离线规则](docs/agent-analysis.md#重试与设备状态)。

**数据不更新？** 先确认托盘在跑；托盘退出后面板只回退读一次。可点「刷新」或查日志。

**显示「--」或「休眠」？** 2.4G 鼠标静置会停射频，接收器仍返回最后电量，程序保留数字并标注读数时间；真正拔掉才显示「离线」。

**显示「未找到」？** 核对 VID/PID 与 Usage、接收器是否插好、接口是否被占用；`--catalog` 可枚举接口。

**命令行没输出？** GUI 子系统需重定向，如 `battery-tray.exe --once > once.txt`。

**配置改坏了？** 原文件另存为 `config.json.corrupt-<时间戳>` 后回退默认，把备份改回即可。

**自定义图标？** 设备设置页可上传 PNG / ICO / BMP / SVG，路径写进配置；SVG 只画路径、多边形、渐变，不画 `<text>` 与 `<image>`，且不加载外部文件，换机器请一并带走图片。

---

## 许可证

[MIT](LICENSE)。
