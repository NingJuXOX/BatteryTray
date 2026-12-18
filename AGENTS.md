# BatteryTray 维护导航

用途：拿到改动需求后，先在下表找到**起点符号**，再打开文件，不要先通读大文件。

边界：业务数据、状态、持久化、HID、托盘/面板交互流程在本仓库；通用控件外观、动画、主题令牌、产品窗口宿主在 `../ningora`（见 `../ningora/AGENTS.md`）。工作区 `../AGENTS.md` 的版本、推送、Release、PAT、截图规则优先于本文件。

## 按改动类型定位

| 要改什么 | 先看文件 | 入口符号 / 说明 |
| --- | --- | --- |
| 启动与命令行分派 | `src/main.rs` → `src/platform/gui/mod.rs` | `gui::run()`：先试 `device_api::run_command`，再分派 `--about/--editor/--panel/--anim-probe`，默认进 `platform::tray::run()`。 |
| 托盘常驻、菜单、图标刷新 | `src/platform/tray.rs` | `run()` 启动原生通知区循环；`TrayState` 管轮询/配置/通知：`apply_interval`、`request_refresh`、`debounce_refresh`、`apply_result`、`drain_results`、`publish_snapshot`、`sync_configuration`、`note_low_battery`、`note_transitions`、`visible_with_receivers`、`ensure_capacity`。单个图标由 `TraySlot`（`create`/`hide`）与 `make_icon` 生成。 |
| 面板窗口生命周期、输入、命中 | `src/platform/gui/shell/mod.rs` | `impl Scene for Shell`：`frame`、`wants_frames`、`pointer_move/down/up`、`pointer_leave`、`wheel`、`key`、`insert_char`、`paint`、`on_presented`、`flush`；控件点击/键盘落到 `Shell::activate` / `activate_dynamic`，命中表由 `hit_at` 查。 |
| 面板某页长什么样 | `src/platform/gui/shell/devices.rs` → `settings.rs` / `connect.rs` | `Shell::paint` 调 `paint_page`（在 `devices.rs`）按 `self.session.page()` 分派：`paint_devices`/`paint_device_card`/`paint_device_choice`；`paint_settings` 及 `paint_theme_rows`、`paint_interval_row`、`paint_low_row`、`paint_autostart_row`、`paint_notify_row`、`paint_about_row`、`edit_field`、`apply_accent_hex`、`backspace_field`；`paint_connect` 及 `paint_method_step`、`paint_candidate_step`、`paint_protocol_step`、`paint_identity_step`、`paint_edit_step`、`paint_protocol_box`。这些文件只画界面并登记命中区。 |
| 按钮/操作对应的业务行为 | `src/platform/gui/studio.rs` | 链路：`Shell::call(op, args)` → `Session::call` → `dispatch` 的 `match call.op.as_str()`。按 op 定位具体函数，例如设置类 `set_interval`/`set_low`/`set_notify`/`set_device_notify`/`autostart`；设备类 `patch_device`/`delete_device`/`check_device`/`prompt_for`/`save_device`/`compose`/`accept_icon`/`allocate_identity`/`merge_protocol`/`slug`；接入任务 `spawn_scan`/`spawn_test`/`spawn_job`/`run_job`/`poll_job`/`run_test`/`list_candidates`；更新 `check_update`/`download_update`/`download_update_result`/`fetch_latest_release`/`release_asset`/`curl_output`。 |
| 业务状态如何回到 UI | `studio.rs` 与 `shell/mod.rs` | 生产者：`Session::state`、`state_value`、`build_state`、`profile_value`、`attach_nav`；消费者：`Shell::ingest`。两边以 JSON key 约定字段（无共享类型），新增/改字段必须同时搜生产者和 `ingest`；分页/编辑焦点见 `Shell::show_page`、`page_owns`。 |
| 设备配置模型、校验、存取 | `src/profiles.rs`、`src/config.rs` | `DeviceProfile`（含 `MatchConfig`/`RequestConfig`/`ResponseConfig`）、`normalize_profile(s)`、`validate_profile(s)`、`load_profiles`、`save_profiles`、`protocol_document`、`materialize_icons`、`make_ai_prompt*`（含 `AI_PROMPT_TEMPLATE`）都在 `profiles.rs`。`ConfigStore` 负责 `config.json` 的加载/原子写/损坏备份/mtime+size 缓存：`load`、`load_strict`、`save`、`update`、`low_percent`、`set_low_percent`、`set_interval`、`clamp_interval`、`clamp_low_percent`。 |
| 读数调度、重试、锁 | `src/battery.rs` | `BatteryReader`（泛型后端）：`read_all`、`read_profiles`、`read_device`、`read_profile`、`read_with_retry`、内部 `dispatch`、`with_cached_percent`；协议路径 `read_generic`、`read_exchange`、`read_event`、`listen_for_report`、`decode_with_sleep_fallback`；匹配/锁键 `has_matching_interface`、`matching_interfaces`、`device_lock_key`；缓存 `ReadingCache`；特性 `HidBackend`/`HidDevice`/`HidLock`。 |
| Windows HID 实测读写 | `src/platform/hid.rs`、`src/platform/sync.rs` | `WindowsHidBackend` 实现 `HidBackend`；`enumerate_hid`、`WindowsHidDevice`、`PendingTransfer`/`TransferKind`/`TransferOutcome` 处理 Feature/Output/Input 传输与超时；`standard_battery_fields` 只读探测系统解析器字段。`sync.rs` 提供命名互斥量 `NamedMutex`、各页面单实例名与 `HidLock`。 |
| 标准电量字段与接入候选 | `src/descriptor.rs`、`src/platform/hid.rs`、`src/candidates.rs` | `StandardBatteryField`、`ReportKind`、`parse_standard_battery_fields`、`profile_from_standard_battery` 生成 `hid_exchange` 只读候选；`candidates::candidates()` / `DeviceCandidate`/`DiscoveredBattery` 汇总已连接 HID 设备。 |

| 读数类型、协议辅助、提示与策略 | `src/protocol.rs`、`src/refresh.rs`、`src/policy.rs` | `Reading`/`ReadingStatus`、`parse_hex`、`hex_dump`、`decode_generic_response`；`format_tooltip`/`compose_tooltip`、`LowBattery`/`low_battery_action`、`EpisodeEvent`/`PresenceEpisodes`；`FailurePolicy`（连续失败达到阈值只上报一次，不停止轮询）。均为纯逻辑，副作用由调用方执行。 |
| 跨进程快照、刷新请求 | `src/snapshot.rs` | `Snapshot`、`SNAPSHOT_FILE`（`readings.json`）/`REQUEST_FILE`（`refresh.request`）、`publish`、`load`、`is_fresh`、`clear`、`request`、`take_request`、`path`/`request_path`。托盘写快照，面板读快照；点刷新只是投请求标记。 |
| 图标、自定义图片 | `src/icon.rs`（+ `../ningora/src/glyph.rs`） | 校验/缩放/缓存：`validate_image_file`、`device_icon_rgba`、`device_glyph_rgba`、`custom_icon_rgba`、`icon_bytes`、`percent_color`；SVG 光栅化在 `load_svg`。内置设备剪影由 `ningora::glyph` 提供；百分比配色与托盘叠加见 `battery_layers`/`device_icon_rgba`。 |
| 开机自启、快捷方式、桌面入口 | `src/platform/system.rs` | `AutostartState`、`autostart_state`、`set_autostart`、`startup_shortcut_path`、`create_shortcut`、`install_desktop_shortcut`、`ensure_desktop_entries`、`create_dir_link`/`create_file_link`、`open_url`、`focus_window`、`known_folder`。 |
| CLI / 自动化接口 | `src/device_api.rs` | `run_command(arguments)` 分派全部参数；核心 `catalog`、`scan`、`send`/`SendSpec`、`apply_profile_json`、`try_protocol_json`；`--help` 文本也在该文件维护。输出带 `ok` 信封的 JSON。 |
| 诊断日志 | `src/log.rs` | `LOG_FILE`（`batterytray.log`）、`note`、`append_line`，>256 KiB 轮转。调用点搜索 `diag_` 宏。 |
| 自更新与替换 exe | `studio.rs`、`shell/mod.rs` | 检查/下载/解压在 `studio.rs`：`check_update`、`download_update_result`、`download_url`、`feed_tag`、`release_asset`、`version_tuple`；替换进程/重启用 `Shell::replace_executable`。 |
| 面板通用控件/主题/动画 | `../ningora` | 不在本仓库改：`widgets.rs`（按钮/开关/滑块/对话框/提示等）、`theme.rs`、`anim.rs`、`paint.rs`、`frame.rs`。新控件先看 `../ningora/AGENTS.md`。 |

## 大文件内部地图（热点）

| 文件 | 里面通常有什么 | 常见定位提示 |
| --- | --- | --- |
| `src/platform/gui/shell/mod.rs` | 控件 id 常量、`NumberRow`/`Card`/`Candidate`/`Pending`、`Shell` 状态、`impl Shell`（`ingest`、`load_form`、`call`/`poll_job`、`show_page`/`page_owns`、`activate`/`activate_dynamic`、`hit_at`、`paint_footer`/`paint_rail`、`replace_executable`）、`impl Scene for Shell`、末尾 `draw_fit`/`ensure_image`/`image_key` 与少量测试 | 改页面视觉多数在 `paint`；改交互进 `activate*`；改状态字段进 `ingest`；不要在这里找业务持久化（去 `studio.rs`）。 |
| `src/platform/gui/studio.rs` | `Session` + `call`、`dispatch` 路由、`Host`/`Jobs`/`JobKind` 任务线程与完成队列、`state_value`/`build_state` 状态组装、各业务 op 函数、更新器网络/解压、参数解析小工具、测试 | 顶部是宿主/会话，中部是 op 实现；先搜 op 名再读对应函数。 |
| `src/platform/tray.rs` | 顶部单元测试、`TrayState` 的轮询/图标/通知/配置同步、`TraySlot`、`Action` 菜单枚举、`make_icon`/`taskbar_is_light` | 刷新节奏看 `apply_interval`/`request_refresh`；图标外观看 `make_icon` 与 `TraySlot`；通知文案/条件看 `note_low_battery`/`note_transitions`/`show_*`。 |
| `src/battery.rs` | `BatteryReader` 调度与各协议读取、缓存、测试 | 先确定 `DeviceProfile.protocol` 走哪条 `read_*`，再改对应分支；锁与重试在 `read_with_retry`/`device_lock_key`。 |
| `src/profiles.rs` | 常量/数据结构、`normalize_*`、`load_profiles`/`enabled_profiles`/`tray_profiles`、`validate_profile`、`materialize_icons`、`save_profiles`、`protocol_document`、`make_ai_prompt*`、测试 | 改 JSON 字段：结构体 + `normalize_*` 两边都改；AI 提示词模板在文件靠后，与模型逻辑分开定位。 |

## 改前提醒

- **JS 式松耦合是现状**：UI→业务用 `op` 字符串 + `Map<String, Value>`，业务→UI 用 JSON 状态；改跨层功能时同时搜调用方字符串、`dispatch` 分支、`ingest`/`build_state` 与测试。
- **EOL 不统一**：`git -C BatteryTray ls-files --eol -- <file>` 为准；当前 `config.rs`、`profiles.rs`、`platform/{tray,system,sync}.rs`、`platform/gui/shell/{connect,devices,settings}.rs` 是 CRLF。不要无意把整个文件转 LF，也别随手跑 `cargo fmt` 后提交无关换行改动。
- **Lint 红线**：`Cargo.toml` 拒绝 `unwrap`/`expect`/`panic`，`unsafe` 必须有安全说明；`cargo clippy --all-targets -- -D warnings`。
- **测试位置**：多数纯逻辑在各自文件底部 `#[cfg(test)] mod tests`；跨模块/Windows 集成在 `tests/integration.rs`。跑 `cargo test`；CI 还跑 `cargo fmt --check`、clippy、`cargo build --release`。
- **`.tmp/` 是未跟踪的历史备份**（如 `legacy-backup`），不是当前程序入口，不要基于它修改。