# BatteryTray 维护导航

用途：拿到改动需求后，先在下表找到**起点符号**，再打开文件，不要先通读大文件。

边界：业务数据、状态、持久化、HID、托盘/面板交互流程在本仓库；通用控件外观、动画、主题令牌、产品窗口宿主在 `../ningora`（见 `../ningora/AGENTS.md`）。工作区 `../AGENTS.md` 的版本、推送、Release、PAT、截图规则优先于本文件。

## 按改动类型定位

| 要改什么 | 先看文件 | 入口符号 / 说明 |
| --- | --- | --- |
| 启动与命令行分派 | `src/main.rs` → `src/platform/gui/mod.rs` | `gui::run()`：先试 `device_api::run_command`，再分派 `--about/--editor/--panel/--anim-probe`，默认进 `platform::tray::run()`。 |
| 托盘常驻、菜单、图标刷新 | `src/platform/tray.rs` | `run()` 启动原生通知区循环；`TrayState` 管轮询/配置/通知：`apply_interval`、`request_refresh`、`debounce_refresh`、`apply_result`、`drain_results`、`publish_snapshot`、`sync_configuration`、`note_low_battery`、`note_transitions`、`keep_present_receivers`、`ensure_capacity`。单个图标由 `TraySlot`（`create`/`hide`）与 `make_icon` 生成。 |
| 面板窗口生命周期、输入、命中 | `src/platform/gui/shell/mod.rs`、`actions.rs`、`dialog.rs`、`a11y.rs`、`appearance.rs`、`probe.rs` | `mod.rs` 含 `impl Scene for Shell`、`Shell` 状态与 `ID_*` 常量；动作与消息派发见 `actions.rs`（`apply_page_messages`、`apply_message`、`activate`），弹窗与焦点陷阱见 `dialog.rs`，宿主 UIA 节点树见 `a11y.rs`，外观缓存/DWM 标题栏/自定义图标桥接见 `appearance.rs`，`anim-probe` 特性探针见 `probe.rs`。 |
| 页面外观 | `src/platform/gui/shell/devices.rs`、`settings.rs`、`connect.rs` | `paint_page` 按页分派。设备卡片见 `devices_view`，设置页和接入页分别见 `settings_view` 和 `connect_view`。通用弹窗坐标由 ningora 的 `widgets::dialog_layout` 提供。 |
| 页面无窗口测试 | `src/platform/gui/shell/headless.rs` | 通过 ningora 的 `TestApp` 驱动 `Shell::page_view` 和 `apply_message`，检查响应式布局、焦点和操作。运行 `cargo test --lib platform::gui::shell:: -- --skip live_uia`。 |
| 设备电量动效 | `shell/devices.rs` 的 `Gauges`、`displayed_percent`、`power_state` | 按设备键绑定读数和动画，重排保留进度。样式和开关由 `shell/mod.rs` 的 `load_theme`、`save_theme` 读写本地 `ui-cache.json`。绘制见 ningora 的 `widgets/power.rs`。 |
| 按钮与业务行为 | `src/platform/gui/studio.rs`、`studio/types.rs` | `Shell::call` → `Session::execute` → `Shell::apply_result`。按 `Command` 分支找操作。后台任务从 `Session::start` 启动，`Session::poll` 取回单次结果。 |
| 业务状态回到 UI | `studio.rs`、`shell/mod.rs` | `Session::state_at` 构建并缓存 `PanelState`。`Shell::sync_state` 同步当前页面，切换设备时 `load_form` 从卡片载入 `DeviceDraft`。 |
| 设备配置模型、校验、存取 | `src/profiles.rs`、`src/config.rs` | `DeviceProfile`（含 `MatchConfig`/`RequestConfig`/`ResponseConfig`）、`normalize_profile(s)`、`validate_profile(s)`、`load_profiles`、`save_profiles`、`protocol_document`、`materialize_icons`、`make_ai_prompt*`（含 `AI_PROMPT_TEMPLATE`）都在 `profiles.rs`。`ConfigStore` 负责 `config.json` 的加载/原子写/损坏备份/mtime+size 缓存：`load`、`load_strict`、`save`、`update`、`low_percent`、`set_low_percent`、`set_interval`、`clamp_interval`、`clamp_low_percent`。 |
| 读数调度、重试、锁 | `src/battery.rs` | `BatteryReader`（泛型后端）：`read_all`、`read_profiles`、`read_device`、`read_profile`、`read_with_retry`、内部 `dispatch`、`with_cached_percent`；协议路径 `read_generic`、`read_exchange`、`read_event`、`listen_for_report`、`feature_read_report_id`；匹配/锁键 `has_matching_interface`、`matching_interfaces`、`device_lock_key`；缓存 `ReadingCache`；特性 `HidBackend`/`HidDevice`/`HidLock`。 |
| 罗技 HID++ 动态只读查询 | `src/protocols/logitech.rs`、`battery.rs::read_logitech` | 先确认 HID++ 2.x，再查 ROOT、电池功能 0x1004/0x1000；自动/指定槽位、事务匹配和查询 trace 均在协议模块，提示词/校验在 `profiles.rs`。 |
| Windows HID 实测读写 | `src/platform/hid.rs`、`src/platform/sync.rs` | `WindowsHidBackend` 实现 `HidBackend`；`enumerate_hid`、`WindowsHidDevice`、`PendingTransfer`/`TransferKind`/`TransferOutcome` 处理 Feature/Output/Input 传输与超时；`standard_battery_fields` 只读探测系统解析器字段。`sync.rs` 提供命名互斥量 `NamedMutex`、各页面单实例名与 `HidLock`。 |
| 标准电量字段与接入候选 | `src/descriptor.rs`、`src/platform/hid.rs`、`src/candidates.rs` | `StandardBatteryField`、`ReportKind`、`parse_standard_battery_fields`、`profile_from_standard_battery` 生成 `hid_exchange` 只读候选；`candidates::candidates()` / `DeviceCandidate`/`DiscoveredBattery` 汇总已连接 HID 设备。 |

| 读数类型、协议辅助、提示与策略 | `src/protocol.rs`、`src/refresh.rs`、`src/policy.rs` | `Reading`/`ReadingStatus`、`parse_hex`、`hex_dump`、`decode_generic_response`；`format_tooltip`/`compose_tooltip`、`LowBattery`/`low_battery_action`、`EpisodeEvent`/`PresenceEpisodes`；`FailurePolicy`（连续失败达到阈值只上报一次，不停止轮询）。均为纯逻辑，副作用由调用方执行。 |
| 跨进程快照、刷新请求 | `src/snapshot.rs` | `Snapshot`、`SNAPSHOT_FILE`（`readings.json`）/`REQUEST_FILE`（`refresh.request`）、`publish`、`load`、`is_fresh`、`clear`、`request`、`take_request`、`path`/`request_path`。托盘写快照，面板读快照；点刷新只是投请求标记。 |
| 图标、自定义图片 | `src/icon.rs`（+ `../ningora/src/glyph.rs`） | 校验/缩放/缓存：`validate_image_file`、`device_icon_rgba`、`device_glyph_rgba`、`custom_icon_rgba`、`icon_bytes`、`percent_color`；SVG 光栅化在 `load_svg`。内置设备剪影由 `ningora::glyph` 提供；百分比配色与托盘叠加见 `battery_layers`/`device_icon_rgba`。 |
| 开机自启、快捷方式、桌面入口 | `src/platform/system.rs` | `AutostartState`、`autostart_state`、`set_autostart`、`startup_shortcut_path`、`create_shortcut`、`install_desktop_shortcut`、`open_url`、`focus_window`、`known_folder`。 |
| Agent 诊断与常用电量探测 | `src/analysis.rs`、`src/diagnostics.rs`、`src/platform/hid/diagnostics.rs` | `--analyze`：原生总线/报告ID/访问模式取证、同接口锁、受来源约束的候选试读、JSON/Markdown。错误分类/品牌路线/固定查询在 diagnostics；新路径须同步 profiles 提示词和 docs/agent-analysis.md；不把相关进程当句柄所有者。 |
| CLI / 自动化接口 | `src/device_api.rs` | `run_command(arguments)` 分派全部参数；核心 `catalog`、`scan`、`send`/`SendSpec`、`apply_profile_json`、`try_protocol_json`；`--help` 文本也在该文件维护。输出带 `ok` 信封的 JSON。 |
| 诊断日志 | `src/log.rs` | `LOG_FILE`（`batterytray.log`）、`note`、`append_line`，>256 KiB 轮转。调用点搜索 `diag_` 宏。 |
| 自更新与替换 exe | `src/platform/gui/studio/release.rs`、`update.rs`、`install-update.ps1` | `update_result` 检查新版本，`download_update_result` 下载校验，`start_install` 复核后交由内嵌脚本替换、重启和处理回滚。 |
| 面板通用控件/主题/动画 | `../ningora` | 不在本仓库改：`widgets.rs`（按钮/开关/滑块/对话框/提示等）、`theme.rs`、`anim.rs`、`paint.rs`、`frame.rs`。新控件先看 `../ningora/AGENTS.md`。 |

## 大文件内部地图（热点）

| 文件 | 里面通常有什么 | 常见定位提示 |
| --- | --- | --- |
| `src/platform/gui/shell/mod.rs` | `Shell`、`Pending`、`apply_message`、`apply_result`、`impl Scene for Shell` | 业务动作看 `activate` 和 `activate_dynamic`，页面输入看 `page_ui`，模态与读屏看 `dialog_*` 和 `refresh_accessibility`。 |
| `src/platform/gui/studio.rs` | `Session`、配置与读数缓存、表单校验和后台操作 | 协议合并看 `compose` 和 `merge_protocol`，保存看 `save_device` 和 `profiles::save_profiles_with_notification`。 |
| `src/platform/tray.rs` | 顶部单元测试、`TrayState` 的轮询/图标/通知/配置同步、`TraySlot`、`Action` 菜单枚举、`make_icon`/`taskbar_is_light` | 刷新节奏看 `apply_interval`/`request_refresh`；图标外观看 `make_icon` 与 `TraySlot`；通知文案/条件看 `note_low_battery`/`note_transitions`/`show_*`。 |
| `src/battery.rs` | `BatteryReader` 调度与各协议读取、缓存、测试 | 先确定 `DeviceProfile.protocol` 走哪条 `read_*`，再改对应分支；锁与重试在 `read_with_retry`/`device_lock_key`。 |
| `src/profiles.rs` | 常量/数据结构、`normalize_*`、`load_profiles`/`enabled_profiles`/`tray_profiles`、`validate_profile`、`materialize_icons`、`save_profiles`、`protocol_document`、`make_ai_prompt*`、测试 | 改 JSON 字段：结构体 + `normalize_*` 两边都改；AI 提示词模板在文件靠后，与模型逻辑分开定位。 |

## 改前提醒

- 窗口和业务通过 `Command`、`Outcome`、`Effect`、`PanelState` 和 `DeviceDraft` 交互。改跨层字段时一并检查 `studio/types.rs`、生产方、使用方和对应测试。
- **EOL 不统一**：`git -C BatteryTray ls-files --eol -- <file>` 为准。不要无意把整个文件转 LF，也别随手跑 `cargo fmt` 后提交无关换行改动。
- **Lint 红线**：`Cargo.toml` 拒绝 `unwrap`/`expect`/`panic`，`unsafe` 必须有安全说明；`cargo clippy --all-targets -- -D warnings`。
- **测试位置**：多数纯逻辑在各自文件底部 `#[cfg(test)] mod tests`；跨模块/Windows 集成在 `tests/integration.rs`。跑 `cargo test`；CI 还跑 `cargo fmt --check`、clippy、`cargo build --release`。
- **`.tmp/` 是未跟踪的历史备份**（如 `legacy-backup`），不是当前程序入口，不要基于它修改。
