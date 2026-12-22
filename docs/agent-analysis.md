# Agent 命令行分析工具

工具编译在 BatteryTray 主 EXE 内，无 Python、PowerShell、JS 运行时或其他辅助 EXE 依赖；不内置 AI、不联网分析、不修改设备配置、不自动退出其他软件。工具产生的 JSON、Markdown、输入的协议/来源 JSON 都是数据文件，不是运行依赖。

## 朋友如何测试

把新的 `BattleTray.exe` 发给朋友，在「接入」选择设备并复制提示词给 Agent 即可。提示词要求先通过此 EXE 诊断；所有实际 HID 查询也必须由它执行。失败后把本轮 `.json` 和 `.json.md` 两份报告一起发回来，暂时不关驱动、不改服务或提权。

## 普通协议的 Output 传输

普通自定义 Output 协议可在 `request` 内指定两个字段。旧 JSON 省略时沿用 `"output_method": "control"` 和 `"input_before_output": false`，不会根据 Win32 31 自动改用中断传输。外部协议中方法必须是字符串，预监听必须是 JSON 布尔值。

若有目标型号官方只读依据，且实测在同一集合通过 `--raw-only --output-method interrupt` 取得匹配响应，将以下两项合入原有 `request`，保留查询、接口和身份校验。

```json
{
  "output_method": "interrupt",
  "input_before_output": true
}
```

- `interrupt` 使用有超时的重叠 WriteFile。预监听仅适用于 Output→Input，发送前丢弃已排队的旧报告，连续取到 8 个则停止发送。原有重试策略仍生效，预监听重试会在同一接口锁下先关闭上轮句柄，再打开新句柄。
- 普通单集合原始采包、候选分析、`--try-protocol`、接入试读和托盘读取都使用 JSON 指定的发送方式。单独的 CLI 选项只影响本轮原始诊断。将成功条件写回最终 JSON 后，核实来源和只读用途，用同一份文件执行 `--try-protocol 候选.json --protocol-exit --confirm-query`，有参考电量时加 `--expect`。通过解码后仍需核对实际电量及在线状态。
- 纠错提示词的 `trial.wire` 保留 `arm_input`、`output_interrupt` 或 `output` 的顺序、结果和 Win32 码。预监听失败时没有发送，写入失败时不把准备的字节标为已发送。仅保留符合原有隐私过滤条件的响应。

## 命令

以下以当前目录中的 `BattleTray.exe` 为例。终端没有回显不代表失败；这是 Windows GUI 子系统程序，调用方必须等待进程退出，然后读报告。PowerShell 可以用 `Start-Process -Wait` 等待。

```text
BattleTray.exe --analyze --out devices-01.json
BattleTray.exe --analyze --vid 0x1532 --pid 190 --out razer-01.json
BattleTray.exe --analyze --vid 0x0B05 --pid 6934 --passive-only --out asus-passive-01.json
BattleTray.exe --analyze --vid 0x046D --pid 0xC548 --device-id 报告中的ID --out logi-01.json
BattleTray.exe --analyze --vid 0x1532 --pid 190 --interface-id 报告中的ID --protocol candidate.json --evidence source.json --out razer-02.json
```

- 无 VID/PID：仅枚举，不发送设备查询。读取 `devices` 中的 VID/PID、物理设备 ID、接口 ID、USB/Bluetooth 判断；`usb_devices` 也列出没有 HID collection 的 USB 父节点和驱动服务，避免漏掉仅有 XInput/音频/私有驱动的手柄与耳机。三个品牌即使不能自动添加，也会返回对应 PID 的品牌路线。
- 有目标：检查 USB 祖先、声明的报告 ID、metadata / Input read / Feature-Output RW 三种访问模式，再采集声明 Feature 与厂商 Input。自动尝试标准 Battery Strength、符合条件的 HID++ 或已绑定 ASUS 查询。
- `--mi 0..255`：进一步筛选接口；一个 MI 内可能仍有多个 Usage/collection，必要时用唯一 `--interface-id`。
- `--device-id`：物理 USB 父设备 ID 的摘要；有多台相同 VID/PID 时必须明确选择，不能仅凭名称取第一台。
- `--interface-id`：本机该 HID collection 路径的摘要。重连后可能变化，应以新枚举为准。
- `--passive-only`：只做访问检查、声明 Feature 读取和厂商 Input 监听，不发 Output/SetFeature 查询。
- `--feature-id 0..255`：只读指定的已声明 Feature ID，便于补读默认前四个以外的报告；未声明的 ID 不会被猜测扫描。
- `--listen-ms 50..5000`：厂商 Input 的监听窗口，默认 180 ms。
- `--budget-ms 1000..60000`：默认 20000，阶段之间检查预算；已开始的有超时 I/O 及取消清理可能跨过预算。超过预算会标记 `budget_exhausted`，跳过不能当作不支持。
- `--protocol`：试读一个 Agent 提供的协议，必须恰好匹配目标中的一个接口；不会越过选择范围读到另一台相同设备。
- `--protocol query.json --raw-only`：电量偏移未知时只执行单轮 `hid_exchange` 并抓取原始交换。仅允许厂商集合及已声明 Report ID；私有发送仍需 `--evidence`。不解码电量、不输出可导入协议，不能把 `raw_exchange_completed` 当成收到响应或验证成功。
- `--evidence`：私有 Feature/Output 查询必需的来源说明，避免无证据的命令试探。工具记录来源，但不自动证明 Agent 的说明真实。
- `--out`：可写目录中的**新** `.json` 文件，同时生成 `.json.md`。不覆盖已有文件。省略时写 `%APPDATA%\BatteryTray\diagnostics\analysis-时间-PID.json`。

选择条件只约束本次诊断。现有可导入配置仍以 VID/PID/MI/Usage/长度匹配，不包含物理序列号绑定；多台相同型号同时使用时，保存前需确认这一限制。所有报告均为 UTF-8。

来源说明示例：

```json
{
  "source": "官方 JS URL 或本地来源文件",
  "sha256": "实际来源文件的 SHA-256，可选",
  "function": "目标型号调用链里的电量查询函数",
  "read_only_reason": "具体说明为何只是电量查询，以及报文、接口和解析字段的依据"
}
```

例如已从描述符确认目标厂商接口有 Feature ID 7，可先用 `--feature-id 7 --passive-only` 取原始数据；无需编造电量偏移。如果已取得查询依据但还不知道响应布局，查询 JSON 可以省略所有电量字段：

```json
{
  "protocol": "hid_exchange",
  "match": {"vid": 5426, "pid": 190},
  "request": {"write": "none", "read": "feature", "read_report_id": 7},
  "response": {"report_id": 7}
}
```

这只是原始读取的字段用法，ID/VID/PID 必须取自目标实际枚举；有多接口时还须 `--interface-id`。取得原始数据后，Agent 才依据证据填写电量解码并去掉 `--raw-only` 做正常验证。

## 接入向导与二轮纠错

向导先查标准 Battery Strength 字段。缺少标准字段时按可用传输长度、厂商 Usage Page 和双向能力推荐接口。推荐只用于生成草稿，同一 MI 下的多个集合仍要核对 Usage、Report ID 和包长。试读遇到多个符合条件的接口会停止并列出候选。

试读未解码，或读数偏离参考值超过 10 个百分点时，点击「复制纠错提示词」。该操作只复制上次试读的证据，不再发送查询，也不会自动上传。更换设备、编辑协议或修改参考电量后请重新试读。

- 提示词包含协议字段、实际接口的 MI、Usage、长度、参考值、结果和可用的收发记录。成功发送的短报文按 Windows 缓冲区长度展示补零。没有成功发送时不会把配置字节冒充实发数据。
- 提示词省略设备路径、序列号和产品字符串限定。普通键鼠 Input 及未匹配的输入帧不作为纠错材料。复制给第三方前请检查协议报文，修订后保留本地的 `product_contains` 限定。
- 向导、`--try-protocol`、`--apply-profile` 和 `--analyze` 提供非阻断建议，JSON 字段为 `warnings`。身份规则冲突、非法偏移或超出等待预算仍会阻止读取。

## 有线与无线连接

在「接入」中选择已启用的设备，点击「复用协议」，选择相同 VID 下另一 PID 的设备。核实型号、目标接口和发送内容，按连接模式修订草稿，再点「保存」试读并确认。切换模式时不要假定两边使用相同的请求或解码方式。没有通过试读的备用连接不会覆盖主协议。

每个设备可保存一个主连接和一个备用连接，共用一个托盘图标、缓存和通知设置。两者同时存在时主连接优先。若无线接收器长期插着，建议将有线模式设为主连接。仅当枚举中找不到主连接的匹配接口时才使用备用连接，权限失败、忙或休眠不会触发跨 PID 重发。

编辑「备用连接」可以重新验证或设为主连接。「移除备用」需保存才生效。备用协议仅保存在本机配置的 `alternate_protocol` 中，导出协议只分享主连接，外部 JSON 不能直接附带备用连接。

## 重试与设备状态

`hid_feature`、`hid_output_input`、`hid_exchange` 共用 `request.attempts`（1～5，默认 1）和 `request.interval_ms`（0～5000，默认 0）。每次尝试都会重新执行已配置的发送与读取，`write=none` 始终只读。确认可重发且设备会忙时，可先试 3 次、间隔 100 毫秒，再按厂商时序调整。`hid_event` 只执行一轮监听，`logitech_hidpp` 走独立事务流程。

计划等待上限为 15000 毫秒，计算方式为「次数 ×（发送后等待 + Input 监听超时）+（次数 − 1）× 间隔」。没有发送或没有 Input 时对应项计 0，底层系统调用另计。配置多次后不再叠加 Windows 整轮重试。单次配置遇到暂时性系统错误时仍可在预算内重开一次。旧配置中已填写的多次尝试现在也适用于前两种协议。

以下仅演示虚拟接收器的 `response` 片段。偏移包含 Report ID。请依据目标型号的回包和厂商代码填写，不要直接套用这些数值。

```json
{
  "report_id": 0,
  "match_bytes": [{"offset": 2, "mask": 255, "value": 7}],
  "busy_bytes": [{"offset": 1, "mask": 255, "value": 1}],
  "offline_bytes": [{"offset": 1, "mask": 255, "value": 3}],
  "valid_offset": 1,
  "valid_equals": 2,
  "battery_offset": 3,
  "battery_scale": 0.39215686274509803,
  "battery_round": "floor"
}
```

1. 先按 `report_id` 和 `match_bytes` 核对身份。保留固定的命令、子命令和槽位。若原先把成功码也放在 `match_bytes`，将该状态检查移到 `valid_offset` 和 `valid_equals`，否则忙响应无法通过身份检查。
2. `busy_bytes` 与 `offline_bytes` 各最多 32 项，缺省或空数组表示关闭。每组内全部条件都要满足 `(byte & mask) == value`。两组须互斥，且不得与身份字段冲突。状态规则至少需要一项身份约束。已确认的状态短包无需携带电量字节。
3. 忙响应耗尽次数返回 `busy`。明确离线时停止，缓存存在则显示 `sleeping`，否则显示 `offline`。没有系统错误的空响应重试耗尽后也按离线处理。错误响应、忙响应和缓存均不会更新最后成功时间。示例中仅成功码 2 允许解码，原始值 193 按厂商公式向下取整得到 75%。缺少厂商证据时保持默认 `round`。
4. `--try-protocol` 和 `--analyze` 的读数详情包含 `attempts_used`。执行 GetFeature 后查看 `read_report_id`、`read_report_id_source` 和 `feature_len`。优先用 `request.read_report_id`，其次用 `response.report_id`，再回退到 0。请求 ID 和实际响应 ID 可不同。若来源为 `default` 且无响应，核对声明的 Feature ID 和驱动调用，勿遍历。
5. 根据 `failure_reason` 区分 `device_busy`、`device_offline`、`no_response`、`identity_mismatch` 与 `transport_error`。传输失败时保留 `win32_code`。身份不匹配时先核对接口和命令，勿放宽匹配。协议导入必须显式提供 `protocol`，加载已有配置时使用的兼容默认值不适用于外部 JSON。

### 多个离线码与无效原值

如果同一型号的两种状态码都已确认为离线，可使用 `"offline_bytes": [{"offset": 1, "values": [3, 4]}]`。仅一项可使用 `values` 替代 `value`，其他条件仍须全部匹配。保存时会展开为 `offline_any`，最多 16 组，组内全部命中、组间任一命中即可。也可直接填写 `"offline_any": [[{"offset":1,"value":3}],[{"offset":1,"value":4}]]`。所有离线组均须与忙状态互斥。通用传输失败码不一定代表设备休眠。

`"invalid_raw": [255]` 可排除厂商明确标为无效的电量值。它在掩码、移位后和倍率、舍入前检查，最多 32 项。命中返回 `invalid_raw`，不会将无效值写入缓存。缺省不排除 0 或 255，两者都可能代表真实电量。

## 自动尝试的边界

覆盖分析对象是 USB 有线和 USB 2.4G 接收器上的鼠标、键盘、耳机、手柄。它不意味着所有型号已有可用协议：

1. 任意品牌：优先尝试 Windows 解析出的标准 Battery Strength；两次匹配且相近的解码只记为 `repeatable_decode`，不等于设备采样新鲜度已验证。
2. Logitech 的 HID++ 短请求使用 Output 0x10（7 字节），响应支持 Input 0x10（7 字节）和 0x11（20 字节）。双集合先核对声明的 ID，再用 Usage 或包长消除歧义。程序确认 HID++ 2.x 后查询 ROOT 动态索引、电池 0x1004 百分比能力和状态，回退 0x1000。多槽位不猜设备。
3. ASUS：仅自动尝试已绑定源码的 KERIS II ACE PID 6934 和 AZOTH PID 6787，且须匹配厂商集合、唯一 Output ID、对应 Input ID 与长度。报告记录来源和源码 hash；不据共享代码把整个品牌一并判为支持。
4. Razer：先采集标准字段、声明 Feature ID 和厂商报告，再提供 `AvailableDevices.json → products/PID → 实际协议类` 的路线。尚未完成型号调用链绑定的私有命令不会自动发送。
5. 手柄若仅有 XInput/私有接口，或者电量通过独立厂商服务提供，会报告能力缺口；不会把其他控制器的电量猜配给所选 HID 设备。
6. 蓝牙不在自动试读范围；无法证明 USB 总线时也会说明跳过，而不是猜连接方式。
7. SteelSeries 耳机核对接收器型号及非零 Feature ID。品牌提示仅提供排查方向，不会自动发送私有命令。
8. 社区代码仅用于交叉核实型号和字段。罗技可查 [Solaar](https://github.com/pwr-Solaar/Solaar)，雷蛇可查 [OpenRazer](https://github.com/openrazer/openrazer)，赛睿及海盗船耳机可查 [HeadsetControl](https://github.com/Sapd/HeadsetControl)，海盗船键鼠可查 [ckb-next](https://github.com/ckb-next/ckb-next)。仍须核实目标型号的只读用途和各连接模式的实际协议。

## 报告怎么看

分析修订号 2 修复了失败试读缺少 `matched` 时的 CLI 崩溃，并明确区分 Output 超长的本地拒绝、传入长度与补零后的缓冲区。朋友的 OMNI 实例及后续验证边界见 [案例复核](asus-omni-case-review.md)。

修订号 3 增加显式的重叠 `WriteFile` 与多集合原始诊断，继续保持单 EXE。示例（接口 ID 必须替换为本次枚举值）：

```text
BattleTray.exe --analyze --vid 0x0B05 --pid 0x1ACE --out omni-inventory-01.json
BattleTray.exe --analyze --vid 0x0B05 --pid 0x1ACE --interface-id 控制集合ID --raw-only --protocol maintainer-repro-scan.json --evidence evidence-asus-omni.json --output-method interrupt --input-interface-ids 事件集合ID --listen-ms 5000 --out omni-writefile-01.json
```

- `--output-method interrupt`：重叠 WriteFile；单次写超时 2 秒，短写报错；复用现有 CancelIoEx、取消等待与缓冲区保留机制，避免超时后的悬垂访问。
- `--output-method control` 使用 IOCTL。显式 `--output-method` 优先于 JSON，仅对本轮原始诊断有效。指定该选项或额外输入集合都会先挂 Input。只指定额外集合时沿用 JSON 的发送方式。原始报告的尝试项记录本轮选定的 `output_method` 和 `input_before_output`。
- `--input-interface-ids`：逗号分隔，最多 3 个额外厂商 Input 集合，控制集合自身始终监听。要求相同 VID/PID、相同可证明的物理 USB 父设备，拒绝重复、失效或跨设备 ID。不会采集普通键鼠集合。
- 新参数仅接受有目标的 `--raw-only --protocol` 单轮 Output→Input 查询；私有查询仍需来源 evidence。
- 获取所有接口锁并打开后，先排空有界的输入队列、挂起各集合的 ReadFile，再发送一次。每个原始包标注接口和 before_send/after_send；发送前收到的数据不能作为这次查询响应。保留未匹配的厂商包，供后续核对路由。队列持续繁忙时停止，不盲目发送。
- 显式对照报告记录 `matched_response_seen`，但始终 `candidate_read=false`，不输出可导入协议。单集合 WriteFile 可持久化。若匹配响应仅出现在其他输入集合，普通协议仍无法复现，不得作为可用协议交付。
- WebHID 的一个逻辑设备可对应 Windows 多个集合句柄；应按实际声明的 Report ID 选择物理集合，不将 JS 中复用的 controlDevice 对象直接等同于唯一 Windows 路径。

验证覆盖了先挂所有输入再发送、跨集合响应、错误身份与发送前数据、挂输入失败不发送、写失败不切路径，以及通过 Windows NUL 句柄实际调用重叠 WriteFile（不触碰外设）。本机没有 OMNI，仍须朋友实测，不宣称此型号已读通。

修订号 4 增加代码级新鲜度门槛，版本仍为 1.0.0：

- `decoded_read` 表示获得有效、非本软件缓存的解码；`analysis_status=decoded_unverified` 表示数值已取得，但不能证明是设备当前电量。原始 `readings[].status=ok` 只代表该次解码状态。
- 分析使用两个独立读取器/句柄生命周期，保留每轮查询与原始包，避免本软件内存缓存影响第二轮。Feature-only 主动查询还会先做一次无发送对照，放在 `baseline`；Input 不额外消费，不凭空增加初始化命令。
- `freshness_check` 记录重复性、完整原始包是否相同、查询成功发送数、对照结果、查询依赖现象和后续检查。`query_dependency_observed` 只表示“对照无有效解码、发送后有有效解码”，不证明实时采样；失败对照也可能只是暂时通信失败。
- 两次相同值可能是正常稳定电量，也可能来自旧状态；变化值、已发送查询、静态身份匹配、与参考电量一致，同样不能单独排除设备缓存。不能把这些现象判成成功或确定陈旧。
- 自动化试读建议使用 `--try-protocol 候选.json --protocol-exit`，有参考电量时加 `--expect 75`。涉及私有写报文时，须先核实目标接口和只读用途，再显式加 `--confirm-query`。没有来源证据就停止。不要代用户调用 `--apply-profile`。
- `protocol_ok=true` 表示解码有效且已提供的参考值在 ±10 个百分点以内，此时 `--protocol-exit` 返回 0。未提供参考值时 `reference_matches=null`。遇到 `decoded_unverified` 且 `needs_user_freshness_check=true` 时停止修改 JSON 和自动重试，请用户手动核对。`reference_mismatch` 表示超出容差，`no_valid_reading` 表示无有效读数，`rejected` 表示未通过前置检查。
- 自定义 Output→Input 要根据实际回包的命令、子命令和槽位设置 `response.match_bytes`。收到 `warning` 时先核对命令身份。独立充电查询的字段不能移植到电量回包。若官方实现明确使用同一响应的偏移、掩码和比较值，可先启用并注明待插拔复核。
- 当前适配器未提供设备采样时间/有效动态关联等新鲜度证明，保守返回 `freshness_verified=false`、`candidate_read=false`。`--try-protocol` 同样返回 `ok=false`，另有 `decoded_read`、`reference_matches`、`verification_status`，避免另一条验证入口绕过门槛。不是所有协议都不支持，表示当前工具不能自动证明其新鲜度。
- `--try-protocol` 默认在新鲜度未确认时返回退出码 1，仍会写 `.result.json`。必须读报告区分“已解码、待核验”和真正的访问/传输错误；缺少逐次原始包时 `identical_responses=null`，不能解读成包已变化。
- 用户可手动唤醒、重连或冷启动设备后重新枚举并另存报告，对照官方实时电量/在线状态，交维护者复核；工具不会把这些未执行步骤写成已通过，程序重启也不算设备冷启动。禁止模拟输入或自动重置。托盘现有轮询和用户保存的协议不受此诊断门槛影响。

`--analyze` 的 `ok` 仍只表示生成了报告，不表示验证通过。新鲜度未确认时必须反馈报告和缺少的证据，不自动添加设备。

主要证据：

- `enumeration_failures`：已出现的 HID 路径在元数据阶段失败的 API / 错误码，避免被静默丢弃后误认为设备没连接。
- `usb_devices[].device_class / driver_service`：即使没有可读 HID，也能区分 USB 节点是否实际存在；这仍不能自动证明哪个服务持有排他句柄。
- `execution_context`：当前进程是否提权（只检查，不改变权限）。
- `interfaces[].ancestry_kinds / report_ids / access_probes`：总线、描述符和逐访问模式结果。
- `interfaces[].passive`：只读原始报告和错误码；普通键盘输入、鼠标移动、音频等集合不做被动内容采集。
- `attempts[].source / protocol / readings / wire_trace`：来源、候选、重复读取、实际开句柄/锁/Feature/Output/Input 时序、十六进制和错误。输入不匹配时不把普通输入内容塞进候选 trace。
- `related_processes`：相关程序名称和 PID，只是上下文，**不是句柄所有者名单**；不采集命令行、进程路径或账号资料。
- `binary_sha256 / analysis_revision`：区别朋友实际运行的构建；仅主版本号相同不足以说明用的是新版分析工具。
- 报告中的数量、预算、截断标志：表示未覆盖部分，不得据此下结论。

错误分类：

| 证据 | 能说明什么 | 不能说明什么 |
| --- | --- | --- |
| Win32 32 / 33 | 该访问方式发生共享冲突 | 哪个厂商程序持有句柄 |
| Win32 5 | 当前访问方式被拒绝 | 一定是独占；系统保护的普通键鼠集合也可能拒绝 |
| 87 / 1784 | 参数、长度或报告可能不适用 | 驱动占用 |
| 258 / 1460 等超时 | 本次期限内没有完成 | 一定休眠、离线或被独占 |
| `batterytray_internal_contention` | 本程序读锁等待超时 | 厂商驱动占用 |
| `operation_not_supported` | 该传输不受支持，或无法建立有超时的通道 | 整台设备无法读电量 |

诊断路径与托盘复用同一个接口锁。诊断不会回退可能无限阻塞的同步 Feature/Output 调用；如果驱动不支持有超时的通道，保留这一限制，等待维护者根据报告处理。

## 本机端到端验证（2026-12-20）

以下保留历史观察与旧版工具输出；其中“新鲜匹配读数”和 `candidate_read=true` 的新鲜度结论已撤回，原因及修订号4的复验见下文，不能继续作为接入验证通过的依据。

桌面 `BattleTray.exe` 版本 1.0.0，SHA-256 `c09a136d591f034cb5e3b87f579c2b492362807ad23767f20fee44b5993a1bf7`，2,582,528 字节。仅这个 EXE 执行实际设备枚举与读取；Agent 用系统工具启动命令、读取 JSON、下载官方静态 JS，未执行其他 HID 工具。

在界面删除 VK M5 后，重新选择设备、复制提示词、诊断、静态取证、原始读取、候选验证，再在向导试读和保存。原配置未用于候选推导；删除确认界面曾显示旧协议，因此不把这次描述为盲测。最终恢复原设备名称、图片、托盘图标和提醒设置，耳机条目保留。

- 目标：VK M5 接收器 `374A:A322`，MI 2，Usage `FFFF:0002`，Feature ID 0，完整长度 65。
- 官方来源：[VK HUB 主脚本](https://vkhub.valkyrie.com.cn/js/index.1c4fc354.js)，SHA-256 `691eabd08d468f4148db47ffb6729c882d65f553c9ff683da25820c2585c5d97`。`SUPPORT_DONGLES → CommonRyDongle.___dongleCheck24GStatusByF7 → HIDCommon/WebHID` 确认目标接口及状态布局。鼠标电量为 payload[2]、在线为 payload[4]==0，Windows 完整报告偏移分别为 3、5；payload[6]==2 为鼠标接收器标记，加入完整响应 offset 7 的身份校验。
- 实测采用 `write=none`、GetFeature ID 0，没有发送任何命令。原始读取、两次候选读取、独立 `--try-protocol`、向导保存及重启后的托盘刷新均得到 73%，状态为新鲜匹配读数。同期耳机 30%。没有外部参考电量，尚不能独立核对百分比准确性，也未完成放电、充电、睡眠及重新插拔测试。
- 官方主动 F7 查询步骤被环境自动审批拒绝，仅返回 `blocked by policy`；未绕过。纯 GetFeature 路径成功，但不能据此保证所有固件状态下无需先查询。

本轮报告位于 `target/tmp/mouse-e2e-20261220-171027/`，临时证据不作为运行依赖：

| 案例 / 报告 | 观察 | 可定位范围 |
| --- | --- | --- |
| `01-analyze.json`，新版复验 `09-final-full.json`，各附 `.md` | 普通鼠标/键盘集合 Win32 5；厂商 Feature 接口三种访问均成功并有 65 字节回包；另一厂商 Input 超时 258 | 拒绝访问与超时属于具体集合/操作，不能泛化为整台设备独占 |
| `02-raw.json` + `.md` | 无电量偏移的原始读取成功；candidate_read=false | 原始收包不冒充解码成功 |
| `05-final-success.json` + `.md` | 两次 73%，candidate_read=true；wire_trace 仅 GetFeature | 记录来源、接口、完整回包和逐次读取 |
| `06-final-mismatch.json` + `.md` | 故意把鼠标标记条件设为键盘标记；真实回包 matched=false、percent=null | 身份错误不会因存在 0–100 的字节而误判电量；这是人为构造的负例 |
| `07-asus-non-usb.json` + `.md` | 本机 `0B05:19B6` 为 HIDI2C/ACPI 祖先，transport=unknown，跳过且附 ASUS 路线 | 区分本次 USB 范围以外的设备，未测试 ASUS USB 外设 |
| `08-razer-absent.json` + `.md` | 未连接 `1532:00BE`，not_found，仍附目标品牌官方路线 | 未找到目标不声称独占；未测试真实 Razer 设备 |

本机没有真实 Win32 32/33 厂商排他占用案例；报告能保留冲突阶段和原码，但不识别句柄所有者。朋友仍需提供真实失败报告，不能把本轮结果推广为三品牌成功率。

### 2026-12-21：VK M5 的零发送方案验证不足，已修正

次日接收器的 GetFeature 返回 65 字节全零，旧的零发送配置无法读取。该现象不是接口被独占：厂商接口访问成功，但没有执行官网状态查询。前一日连续读到73%不足以证明该配置可在初始状态独立工作。

依据同一官方脚本的 `CommonRyDongle.___dongleCheck24GStatusByF7 → ___commonFeature`，改为每轮 Feature 发送 `00 F7`（完整长度65），等待10ms，再 GetFeature ID0。保留原接口、电量偏移、在线条件和鼠标类型身份校验。原始零包后，官网查询连续两次得到 `00 00 00 3C 01 00 01 02 …`，即60%，随后用程序内置 apply-profile 更新同一设备条目，托盘刷新恢复60%。没有键鼠模拟输入，耳机配置保持一致。

新增每个独立 reader 都重新发送状态查询、拒绝全零不匹配包的回归测试。提示词不再把“优先零发送”理解为可以删除官方必要查询。此次不宣称已验证物理重插或机器冷启动；程序重启验证与硬件冷启动不同。

实测后修正两处 Agent 提示：没有 `--expect` 时明确“未提供参考电量”；响应身份失败时先查查询和匹配条件，不能让 Agent 为凑出电量而改偏移。提示词同时明确普通键鼠集合拒绝不应中断可读厂商接口的有来源分析。验证：152 项单元测试和 6 项集成测试通过，1 项交互测试忽略；fmt、clippy、release 构建通过。测试使用工作区临时目录，避免本机系统临时目录的拒绝访问。

### 修订号4：旧状态不能再冒充验证成功

本机用桌面单EXE复验 VK M5，证据在 `target/tmp/freshness-20261221-104355/`：

- `read-only-report.json` 与 `.json.md`：不发查询，两次 GetFeature 都能解码60%；现在返回 `decoded_unverified`、`candidate_read=false`，记录没有显式查询及相同回包风险，不再按双次同值宣告成功。
- `active-report.json` 与 `.json.md`：先无发送对照，随后两个独立读取器各发送一次有官网依据的 F7。对照和两次响应均为60%，保留完整包、阶段及两次成功发送记录；没有把“发送成功但响应不变”判成新鲜度通过，也没有断言数据一定陈旧。
- `read-only.json.result.json`：`--try-protocol --expect 60` 返回 `decoded_read=true`、`reference_matches=true`，但 `ok=false`、退出码1、`verification_status=decoded_unverified`，确认参考电量与另一入口不能绕过门槛。

配置文件 SHA-256 前后一致，托盘重启后仍按原F7配置显示60%；没有模拟输入、自动重连或冷启动。新增回归覆盖重复非零旧状态、必要查询依赖、查询无变化、数值变化、离线/休眠/软件缓存、CLI入口及Markdown提示。166项单元测试和6项集成测试通过，1项交互测试忽略，fmt/clippy/release通过；这不等于已完成硬件新鲜度证明。
