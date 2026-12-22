<img src="assets/app-source-256.png" align="right" width="88" alt="电量托盘图标">

# BatteryTray · 电量托盘

在 Windows 任务栏通知区域查看无线鼠标、耳机、键盘和手柄的剩余电量。每台设备可以单独设置托盘图标和低电量提醒。打开面板，还能一起查看多台设备的读数和连接状态。

**[下载 Windows x64 版](https://github.com/NingJuXOX/BatteryTray/releases/latest)** · [设备诊断指南](docs/agent-analysis.md) · [反馈问题](https://github.com/NingJuXOX/BatteryTray/issues)

![电量托盘的设备面板](assets/shot-devices.png)

## 第一次使用

1. 从 Releases 下载 `BatteryTray-<版本>-x64.exe`，放在打算长期使用的目录，双击运行。程序以单个 EXE 运行，无需安装后台服务。
2. 在任务栏通知区域找到电量托盘。图标可能在折叠菜单里。右键选择 **打开面板**，进入 **接入 → 新建设备**。
3. 已有适用于该型号和连接方式的协议，选 **JSON 导入**。第一次接入未知设备，选 **AI 分析**，再从列表中选择当前使用的设备或接收器。
4. 在协议页填入可选的参考电量，例如厂商软件刚显示的 `63`。设置名称和图标后选择 **保存**。向导会先试读，请核对读数和设备状态再确认。

> 本文介绍当前源码。下载的发行版可能较早，尤其是中断发送、预监听和纠错记录等功能，请以对应版本的说明为准。

## 我的设备能读吗？

BatteryTray 通过 Windows HID 接口读取电量，主要面向 USB 有线设备和 2.4 GHz 无线接收器。能在列表里看到设备，只说明系统枚举到了接口。能否读取电量还取决于设备公开了哪些数据、接收器配对了什么外设，以及当前使用哪种连接方式。

| 你手上有什么 | 接下来怎么做 |
| --- | --- |
| 列表带有「标准电量」标记 | 向导找到了标准 Battery Strength 字段。先用预填协议试读，核对后再保存。 |
| 已有别人分享的 JSON | 确认型号和连接方式一致。粘贴包含 `protocol`、`match`、`request`、`response` 的协议对象，保留接口条件和回包校验。 |
| 只有设备和厂商软件 | 在「AI 分析」中复制提示词，交给能在本机运行 EXE、查看厂商资料的助手。将返回的协议 JSON 粘回向导。 |
| 同一个接收器下面有多个接口 | 核对实际配对的鼠标或键盘，以及接口号、Usage Page、Usage 和报告长度。同一个接收器可能同时转发多台设备的数据。 |

有些设备可直接读取状态，有些需要先发送一条查询报文。遇到私有查询确认框，请核对目标设备、查询来源和只读用途。不要尝试来源不清的指令，也不要为了得到百分比而删除回包校验。

<details>
<summary>查看接入页截图</summary>

![接入向导中的设备选择与协议设置](assets/shot-access.png)

</details>

### 同一台设备切换有线和无线

先接入常用连接，再在「接入」中选中已启用的设备，点击 **复用协议**，选择同一厂商下另一产品 ID 的设备。按第二种连接方式调整协议并单独试读。通过后，两种连接共用一个托盘图标和提醒设置。

只有找不到主连接的匹配接口时，程序才会使用备用连接。**如果接收器一直插在电脑上，建议把有线模式设为主连接。** 这样插线时优先读取有线接口，拔线后再使用接收器。忙碌、休眠或读取失败都不会触发跨设备重发。

## 日常使用

| 位置 | 可以做什么 |
| --- | --- |
| 托盘右键菜单 | 立即刷新、打开面板、设置开机自启和刷新间隔、退出程序 |
| 设备 | 查看电量、连接和充电状态，拖动卡片调整顺序。充电状态需要协议提供相应字段 |
| 接入 | 编辑协议和提醒，分别选择面板与托盘图标。支持 PNG、ICO、BMP 和 SVG |
| 设置 | 配置通知、主题色、动效、托盘电量样式和检查更新 |

默认每 **60 秒**刷新一次，可设置为 30 到 1800 秒。新设备默认低电量阈值为 **20%**，阈值设为 0 可关闭低电量提醒。托盘可以使用底部条、电量环或侧边条，面板可选择星轨、潮汐或脉冲动效。

<details>
<summary>查看设置页截图</summary>

![外观、通知和更新设置](assets/shot-about.png)

</details>

## 试读失败或电量不更新

先确认设备处于唤醒状态，并在厂商软件中核对当前电量。新增、修改协议或重新启用设备时需要试读。无法解码，或读数与参考电量相差超过 10 个百分点时，可以先**停用保存**。仅修改名称或图标无需重新试读。

| 现象 | 先检查什么 |
| --- | --- |
| 未找到设备或匹配到多个接口 | 确认有线或无线模式、VID/PID、接口号和 Usage。切换连接后重新选择设备。 |
| Output 写入失败 | 失败发生在发送阶段。核对 Report ID、完整报文长度和发送方式。Win32 31 是通用传输错误，单凭它无法判断设备被占用。 |
| 采包有响应，向导却失败 | 比对采包与最终 JSON 的发送方式、预监听顺序和接收接口。命令行上的临时参数不会自动写进协议。 |
| 有百分比但与实际不符 | 确认响应属于目标设备和电量查询，检查偏移是否计入 Report ID，并排除接收器返回旧值的情况。 |
| 面板显示「上次电量」 | 这是此前的读数。手动唤醒设备后，右键托盘选择「立即刷新」，再看读数时间和在线状态。 |

试读失败后可点击 **复制纠错提示词**，它会复制上次试读的协议和收发证据，不会重新发送查询或自动上传。分享前请检查报文及本地信息。反馈问题时附上程序版本、设备型号、连接方式、参考电量和错误码，便于复现。

<details>
<summary>ROG OMNI 鼠标案例 · 采包成功后如何保留发送方式</summary>

在这台接收器配对的鼠标上，默认控制传输曾返回 Win32 31，使用中断传输并先监听输入后收到了匹配响应。要在新版向导复现该次查询，需将下面两项合入原来的 `request` 对象。

```json
{
  "output_method": "interrupt",
  "input_before_output": true
}
```

这两项只适用于有相应依据的查询。省略时沿用 `control` 和 `false`。普通协议在同一个 HID 集合收发，若响应只出现在另一个集合，请保留诊断报告。

[完整鼠标候选 JSON](tests/fixtures/rog-omni-mouse.json) · [案例与验证范围](docs/asus-omni-case-review.md) · [传输方式说明](docs/agent-analysis.md#普通协议的-output-传输)

</details>

## 配置、备份与卸载

在资源管理器地址栏输入 `%APPDATA%\BatteryTray\`。换电脑前建议退出托盘并备份整个目录，恢复后检查自定义图片路径。

| 文件 | 用途 |
| --- | --- |
| `config.json` | 设备协议、顺序、轮询和提醒设置。解析失败时，原文件会备份为 `config.json.corrupt-<时间戳>` |
| `icons\`、`ui-cache.json` | 本地图片和界面偏好 |
| `readings.json` | 托盘最近发布的读数，供面板显示 |
| `batterytray.log`、`diagnostics\` | 运行日志和命令行分析报告 |

更换 EXE 前先从托盘退出旧进程，避免继续使用旧程序试读。卸载时先关闭开机自启，再退出并删除 EXE 和相关快捷方式。确认无需保留配置后，可删除上述数据目录。

## 命令行与诊断

以下 PowerShell 示例在 EXE 所在目录运行。将第一行文件名改为实际下载的文件名。程序使用 Windows GUI 子系统，终端可能没有回显。示例会等待诊断结束，再输出 JSON 报告的内容。同目录还会生成一份较易阅读的 `.json.md` 文件。

```powershell
$exe = (Resolve-Path '.\battery-tray.exe').Path
$report = 'inventory-' + (Get-Date -Format 'yyyyMMdd-HHmmss') + '.json'
Start-Process -FilePath $exe -ArgumentList '--analyze','--out',$report -WorkingDirectory $PWD.Path -Wait
Get-Content -LiteralPath $report -Raw -Encoding UTF8
```

不指定设备时，`--analyze` 只做枚举。指定 VID/PID 后，程序可能尝试有依据的电量查询。查看 [Agent 分析指南](docs/agent-analysis.md) 了解被动采集、来源文件、原始报文和错误分类。

| 参数 | 用途 |
| --- | --- |
| `--panel` / `--editor` / `--about` | 分别打开设备、接入和设置页 |
| `--catalog` / `--export-protocol <key>` | 枚举配置与接口，或导出指定设备的主连接协议 |
| `--try-protocol device.json --expect 63` | 试读并与参考值比较，结果写入 `device.json.result.json`，不修改配置。没有参考值时省略 `--expect` |
| `--apply-profile device.json --dry-run` | 校验并试读整批配置。实际保存需使用 `--confirm-apply` |
| `--help` / `--version` | 查看完整参数或版本，必要时重定向标准输出 |

私有查询需先核实来源和用途，再对试读或导入命令加 `--confirm-query`。`--dry-run` 仍会试读。诊断报告的 `ok` 表示分析流程完成，试读结果的 `protocol_ok` 表示解码通过且符合已提供的参考范围。即使数值吻合，仍需核实设备是否在线、读数是否为当前电量。

## 从源码构建

使用 Windows x64、Rust 1.85 或更新版本及匹配的 MSVC 或 GNU 工具链。当前 [Cargo.toml](Cargo.toml) 使用相邻目录 `../ningora`。请准备包含 `App` 和声明式控件的 [Ningora](https://github.com/NingJuXOX/ningora) 源码，旧标签 `v0.3.0` 缺少这些接口。

```text
workspace/
├── BatteryTray/
│   └── Cargo.toml
└── ningora/
    └── Cargo.toml
```

在 `BatteryTray` 目录运行以下命令，生成的程序位于 `target\release\battery-tray.exe`。

```powershell
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
```

修改设备协议时，从[导入校验](src/profiles/import.rs)、[读取调度](src/battery.rs)和 [Windows HID 实现](src/platform/hid.rs) 开始。托盘轮询位于 [tray.rs](src/platform/tray.rs)，面板的试读与保存位于 [studio.rs](src/platform/gui/studio.rs)。[OMNI 回归测试](src/analysis/omni_tests.rs) 使用模拟报文，不需要连接该设备。

## 许可证

[MIT](LICENSE)
