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
- **面板**：`--panel` / `--editor` / `--about` 打开同一扇窗口，分为**设备 / 接入 / 设置**三页；侧栏胶囊滑动、卡片错峰入场、悬停提亮、深浅色渐变等动画；浅色为 Windows 11 风格的浅蓝。自定义图标会显示缩略预览，数值输入框可自填刷新间隔（秒）。
- **向导**：接入页列出 HID 设备，用 Windows HID 原生解析器寻找标准 Battery Strength 字段并预填只读候选（标为「标准电量」）；也可以粘贴 AI 提示词或协议 JSON。必须实测读到电量并由用户确认数字后才保存；支持内置图标或本地图片（PNG / ICO / BMP / SVG）。
- **架构**：托盘是唯一 HID 数据源，面板只订阅 `readings.json` 快照，避免两个进程抢同一接收器。面板空闲时低频轮询、动画用高精度定时器按刷新率分帧、隐藏时释放离屏缓冲。
- **命令行**：枚举、扫描、协议试跑与写入均输出 JSON，方便脚本或 AI 助手调用。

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
| `--catalog` | JSON：配置、设备与全部 HID 接口 |
| `--export-protocol <key>` | 打印该设备可粘贴的协议 JSON |
| `--scan --vid 0x1234 --pid 0x5678 [--mi N] [--passive-ms N]` | 只读收集原始响应 |
| `--send --hex "00 20 01" [--mode feature\|output] [--mi N] [--timeout-ms N] [--read-len N]` | 发一次查询报文并读响应 |
| `--apply-profile device.json [--dry-run\|--test]` | 试读或写入协议；`-` 从 stdin 读 |
| `--once` / `--probe` / `--list-hid` | 单次读数 / 逐台探测 / 列出 HID 接口 |
| `--install [--no-startup]` / `--install-desktop` | 桌面入口与开机自启 |

`--catalog` / `--scan` / `--send` / `--apply-profile` 输出带 `ok` 信封的 JSON，成功退出码 0、失败 1；`--export-protocol` 成功时直接输出协议对象。发送自定义报文前请确认它只是查询，不会改变设备持久状态。

---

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

`protocol` 支持三个行为不变的旧预设与一个组合式协议，完全由 `request` / `response` 驱动：

- `hid_feature`：写 Feature 后读 Feature；`hid_output_input`：写 Output 后读 Input；`hid_event`：可选 Output 控制握手后监听主动推送的 Input 事件（纯监听时 `request.bytes_hex` 可留空）。
- `hid_exchange`：由 `request.write`（`none` / `feature` / `output`）与 `request.read`（`feature` / `input` / `both`）组合。`write=none` 时 `bytes_hex` 必须留空，绝不发送任何报文：`read=feature` 直接 GetFeature，`read=input` 只监听 Input，`read=both` 先尝试 Feature 再等待 Input。`write=feature` 或 `output` 才会在每轮先写 `bytes_hex`、等 `settle_ms`，再读取；`attempts` 限制在 1–5 轮，`interval_ms` 为轮间等待（0–5000 毫秒），默认 1 / 0。Feature 读取按 `response.report_id` 取报告，Input 读取同样按它过滤。

`response` 的偏移相对包含 Report ID 的完整响应，`-1` 表示禁用该检查。旧三种协议忽略新增字段，旧配置无需迁移或改写，也不会自动切换协议。设置页「导出协议」和 `--export-protocol` 只带 `protocol` / `match` / `request` / `response`，导入其他电脑时仍须实机读到电量。

接入向导在 Windows 上通过系统 HID 解析器（`HidD_GetPreparsedData` / `HidP_GetValueCaps`）查看已枚举接口的值能力；句柄只读，不发送报告。只接受 Usage Page `0x06` / Usage `0x20`、逻辑范围 0–100、单个报告、位宽 1–16 位的 Battery Strength 字段。系统解析器不直接给出位偏移，因此程序在本地合成报告缓冲区，用 `HidP_GetUsageValue` 找出连续的字段位并换算为 `battery_bytes` 1–2 字节，生成 `hid_exchange` + `write=none` 候选。编号报告和无编号报告（Report ID 0）都支持：Windows HID 缓冲区在两种情况下都带首字节报告 ID，后者该字节为 0。不会猜偏移，也不会自动保存：仍须实机试读并确认电量。没有该标准字段的设备仍走原来的种子 + 提示词流程。

其他华硕型号可在接入向导里用 `hid_event` 或实测的 `hid_output_input` 手动适配。

配置的 `devices_version` 当前为 1；读到更高版本会加载并保留未知字段，但拒绝写回，以免降级。手工改配置建议在托盘退出后进行。

---

## 运行逻辑

- 托盘按 `interval` 刷新，结果写入 `readings.json` 并更新图标；面板每 1.5 秒订阅一次，点「刷新」只是投递请求标记。托盘未运行时面板回退本地读取。
- 跨进程设备锁按接口路径命名，两个配置指向同一接收器会共用一把锁（等待超时 2.5 秒）；每台设备各起一个线程读取，结果按配置顺序返回。
- 只有错误码属于「重试可能成功」（未就绪、被占用、超时）才重试一次；Feature / Output 传输带 2 秒超时。
- 2.4G 接收器拔掉后图标连续两轮枚举匹配不到才移除，避免插拔其他 USB 设备时闪一下；休眠设备的最后读数会保留并标注时间，不计入连续失败。
- 设备列表为空时托盘保留一个通用图标用于打开面板。

---

## 项目结构

| 路径 | 职责 |
| --- | --- |
| `src/main.rs` `src/lib.rs` | 入口与模块声明（可测试部分与 Windows 实现分离） |
| `src/platform/tray.rs` | 托盘循环、菜单、图标、请求轮询 |
| `src/platform/gui/shell/` `studio.rs` | Win32 + Direct2D + DirectWrite 界面：`mod.rs` 场景与分发，`devices.rs` / `settings.rs` / `connect.rs` 分页 |
| `src/platform/gui/task.rs` `mod.rs` | 后台任务、DPI 与图标、窗口分发 |
| `src/platform/hid.rs` `sync.rs` `system.rs` | HID 读写与锁、进程单例、快捷方式与自启 |
| `src/battery.rs` `descriptor.rs` `candidates.rs` `profiles.rs` `config.rs` | 读数调度与组合传输、标准电量字段模型与纯解析器、候选聚合与自动识别、配置与提示词、原子读写 |
| `src/protocol.rs` `refresh.rs` `policy.rs` `snapshot.rs` | 协议结构、刷新策略、状态判定、跨进程快照 |
| `src/icon.rs` `error.rs` `device_api.rs` `log.rs` | 图标、错误类型、命令行接口、诊断日志 |
| UI 库 | 独立仓库 `NingJuXOX/ningora`：`paint.rs` 绘制与缓存、`widgets.rs` 控件、`anim.rs` 动画轨道、`host.rs` 窗口与帧节拍；展示页在 ningora 仓库 `cargo run --bin ningora-gallery` |
| `assets/app.ico` `build.rs` | 图标资源与 exe 资源段 |
| `tests/integration.rs` | 集成测试 |

项目启用严格 lint：禁止 `unwrap` / `expect` / `panic`，所有 `unsafe` 块必须写安全理由。CI 在 `windows-latest` 上跑 `cargo fmt` / `clippy` / `test` / `build --release`。仓库行尾不统一（早期 CRLF 与后来 LF 混用），改文件前先看 `git ls-files --eol`，按索引行尾写回；`cargo fmt` 会统一成 LF，跑完需恢复。

---

## 常见问题

**SmartScreen 拦截？** 见「快速开始」的未签名说明。

**面板是空的？** 首次启动没有设备时，点「接入」按向导实测读到电量后才会出现卡片；

**接入时为什么自动填了协议？** 向导通过 Windows 自带的 HID 解析器找到了标准 Generic Device Controls / Battery Strength 字段，会标为「标准电量」并填入 `hid_exchange` 只读候选（`write=none`）。字段的位偏移由本地合成报告缓冲区推算，不向设备发送任何报告。这只是待验证建议，不会自动保存或写入配置；请直接试读并确认真实电量。没有识别到标准字段时仍可用 AI 提示词或手动协议。

**这次改动会影响我已有的设备吗？** 不会自动改已有配置或协议。`hid_feature` / `hid_output_input` / `hid_event` 的执行逻辑保持原样，旧配置缺少新字段时使用空值 / 1 次 / 0 间隔；只有新加入的 `hid_exchange` 使用组合传输，HID 自动识别也只生成待验证候选。

**数据不更新？** 先确认托盘在跑；托盘退出后面板只回退读一次。可点「刷新」或查日志。

**显示「--」或「休眠」？** 2.4G 鼠标静置会停射频，接收器仍返回最后电量，程序保留数字并标注读数时间；真正拔掉才显示「离线」。

**显示「未找到」？** 核对 VID/PID 与 Usage、接收器是否插好、接口是否被占用；`--catalog` 可枚举接口。

**命令行没输出？** GUI 子系统需重定向，如 `battery-tray.exe --once > once.txt`。

**配置改坏了？** 原文件另存为 `config.json.corrupt-<时间戳>` 后回退默认，把备份改回即可。

**自定义图标？** 设备设置页可上传 PNG / ICO / BMP / SVG，路径写进配置；SVG 只画路径、多边形、渐变，不画 `<text>` 与 `<image>`，且不加载外部文件，换机器请一并带走图片。

---

## 许可证

[MIT](LICENSE)。
