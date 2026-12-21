# 厂商网页端电量协议与 Agent 接入分析

下方研究结论记录实施前状态；已落地内容和验证范围见末尾「实施记录」。

## 结论与范围

直接访问 Logitech Web Connect、ASUS Gear Link、Razer Synapse Web，下载入口、设备清单及设备 JS，追踪电量函数、报文构造和传输。此次没有向硬件发送查询，没有验证任何具体设备实机成功率，也没有修改程序、配置、版本或依赖。

现有四种协议是 HID 传输与静态解码模板，并非四种已经实现的厂商协议。单次固定查询基本够用；动态功能发现、多个查询结果合并、跨接口收发、严格响应关联仍有缺口。不能据本报告宣布整个品牌已经支持。

| 对象 | 官网代码证据 | 现有能力判断 |
| --- | --- | --- |
| 罗技 Web Connect | `getFeature(4100)` 优先，回退 `getFeature(4096)`，分别是 HID++ `0x1004`、`0x1000`；底层 `sendReport` | 已知设备槽位、功能索引后可用 Output/Input 静态查询；自动发现完整流程不能直接塞进当前 JSON |
| ASUS KERIS II ACE，PID 6934 / 0x1B16 | `fetchPowerInfo()` → `sendCommandWithResponse(18,7,0,...)`；Output 发送，等待 Input | 传输与线性解码可以表达；仍须确定连接模式、Report ID、实际收发接口及初始化要求 |
| ASUS AZOTH，PID 6787 / 0x1A83 | 设备共享 chunk 含鼠标与键盘服务；键盘电量布局不同于鼠标 | 有兼容路径，但不能把 chunk 中任意一个同名函数当成该型号的调用链 |
| 雷蛇 DeathAdder V4 Pro，PID 190 / 0x00BE；Viper V4 Pro，PID 229 / 0x00E5 | 设备 bundle 含 `sendFeatureReport` / `receiveFeatureReport`、电量查询、独立充电查询、事务校验及重试 | Feature 传输可以表达；必须继续锁定该型号实例使用的协议类，不能把 bundle 中耳机等通用模块当作鼠标证据 |

罗技此处分析的是官方 Web Connect，不是 G HUB 网页驱动，也不能直接代表所有 LIGHTSPEED 游戏设备。雷蛇官方清单本次获取到 21 项，已包含无线鼠标，不能仅依赖早期“只支持有线键盘”的介绍。

## 可复核来源

关键下载保存在 `target/tmp/vendor-web/`。`evidence.json` 记录源码 URL、下载时间、SHA-256、UTF-16 字符位置及短代码片段；位置不是字节偏移。JS 为静态文本，未执行。

1. [Logitech Web Connect 主脚本](https://logiwebconnect.com/main.js)
   - `getFeatureDescrById(t)` 通过 ROOT 功能查询 feature ID，读取返回的功能索引。
   - `Feature1004.getStatus()` 调用 `postRequest(1)`，返回 `state_of_charge`、`battery_level`、`charging_status`。
   - `battery_level` 是 CRITICAL=1、LOW=2、GOOD=4、FULL=8 的等级标志，不能当百分比；百分比字段应追踪 `state_of_charge`。
   - `Feature1000.getBatteryStatus()` 调用 `postRequest(0)`，返回 `level`、`nextLevel`、`status`。
2. [ASUS 6934 manifest](https://gearlink.asus.com/view/6934/manifest.json) → [实际 HID / 电量 chunk](https://gearlink.asus.com/view/6934/chunk-1.00.04-6934-1781677222-8ec2ef-CEOYheup.js)
   - `makeCommand` 组装 `command, subcommand, index低字节, index高字节, data...`。
   - 鼠标 `fetchPowerInfo()` 参数为十进制 `18,7,0`，即 payload 头 `12 07 00 00`；电量取 payload `[4]`，充电取 `[9] == 1`。
   - 同一共享代码中的键盘 `fetchPowerInfo()` 使用 `18,1,0`，电量取 `[5]`，充电取 `[8] == 1`。这说明品牌内也不能共用一个偏移。
   - `sendReport(reportId, payload)` 的 Report ID 与 payload 分离；BatteryTray 完整响应包含 Report ID，移植上述偏移时通常需加 1，最终以本机原始响应为准。
   - 构造器按 USB / RF 将 payload 补到 64 / 20 字节；完整 HID 缓冲区还需计 Report ID，不能混用长度口径。
   - 官网默认匹配响应前 4 个 payload 字节，还支持指定匹配位置；BatteryTray 当前仅有单个 valid 字节，能力不等价。
   - 部分网页服务层出现 WebSocket `class_id: "10020000"`。这是本地服务 API，不是 HID 查询字节；不能把这个字符串转十六进制后发设备。
3. [ASUS AZOTH manifest](https://gearlink.asus.com/view/6787/manifest.json) → [共享设备 chunk](https://gearlink.asus.com/view/6787/chunk-1.00.22-6787-1784711756-8d8a9d-Cuj2MYi1.js)
   - 包含不同设备服务与同名电量函数，需从初始化实例向下追踪；仅按关键词命中会选错。
4. [雷蛇设备清单](https://synapse.razer.com/dashboard/AvailableDevices.json)
   - Dashboard 的电池图标和 `DEVICE_BATTERY_STATE` 只是展示 / 消息层。实际代码由 `/products/<十进制PID>/` 独立加载。
   - [190 实际 bundle](https://synapse.razer.com/products/190/static/js/main.a38a99e5.js)、[229 实际 bundle](https://synapse.razer.com/products/229/static/js/main.b495d925.js) 均含 Feature 传输；接收端校验 transaction ID，部分协议还处理不同报告长度。
   - bundle 内含 `Math.floor(raw / 255 * 100)` 电量变换。当前 `battery_scale=100/255` 后使用 round，不能逐值复现 floor，存在 1 个百分点差异。
   - 通用模块中电量与充电状态可分开请求；当前一个 profile 只能从同一份响应取二者，不能直接合并两条命令的结果。

## 当前实现的具体限制

- `src/profiles.rs::RequestConfig`：只有一份固定 `bytes_hex`。`attempts` 只是重复同一查询，不是多步握手，也不能把上一步返回的索引填入下一步。
- `src/battery.rs::read_exchange`：一个选中接口、一个设备句柄；缺少分别指定写入接口与读取接口的表达方式。官网存在 control/event 设备概念，但不能据此断言每个电量查询都必须跨接口。
- `src/battery.rs::listen_for_report`：按 Report ID 过滤，再交给固定偏移解码。缺少命令、子命令、接收器槽位、功能索引、事务号的联合匹配，容易混入普通输入或其他查询响应。
- `decode_with_sleep_fallback`：遇到 Offline 后禁用 online/valid 再解码，若电量字节落在 0–100 就可能生成 Sleeping 读数。`read_exchange` 的 Feature 分支见到 percent 即返回，存在把无效响应当休眠电量的路径。应先确认响应属于本次电量查询，再区分离线与休眠。
- `src/device_api.rs::scan_interface`：只读 Feature 探测及最多 8 条被动报告不能替代厂商主动查询；没有被动电量报告不等于设备不支持。
- `src/profiles.rs::AI_PROMPT_TEMPLATE`：要求接口锁定、缺字段填 -1/0、只给最终 JSON；未明确说明官方网页模块定位、动态协议无法表达时的退出路径、WebHID 的 Report ID 换算和共享 bundle 陷阱。容易让 Agent 在错误接口或错误电量函数上反复试。

## 提高成功率的建议顺序

1. **先改善取证和提示词，成本最低。** 根据 VID / PID / 连接方式提供厂商入口；ASUS 从 manifest 找 main/preload 再追 shared chunk，雷蛇从 AvailableDevices 到 products/PID，罗技追 ROOT/feature。仅提供相关函数与构造器片段给 Agent，避免整包塞上下文。要求每个查询绑定来源 URL、文件 hash、函数、目标型号调用链及字段口径。允许 Agent 自己下载官方网页材料，用户无需打开网页连接设备。
2. **严格匹配响应，优先保证读数可信。** 增加多位置字节/掩码匹配；不匹配时继续读，不能触发休眠缓存。协议层明确区分 unrelated、invalid、offline、sleeping。对多设备接收器还要匹配设备槽位。
3. **增加窄范围罗技 HID++ 只读适配器。** 发现设备槽位、版本和 ROOT 功能索引，优先 `0x1004`，回退 `0x1000`；本次证据未覆盖的电池功能保持未知。索引可缓存，但重连后校验。这个适配器比让 Agent 猜固定 feature index 更可靠。
4. **按证据扩展通用引擎。** 分离写/读 Report ID；必要时分别选择收发接口；增加受约束的多步查询、字段提取、第二条状态查询以及 floor/round 选项。优先实现已有实机证据需要的部分，不先造任意脚本解释器。
5. **建立可复用设备证据库。** 按 VID/PID、连接模式、固件、报告长度保存来源与抓到的原始响应；将“仅静态可表达”和“实机通过”分开标记。小模型先匹配已验证记录，未知型号才做深入分析。
6. **用对照样本衡量提升。** 准备三品牌、不同连接方式的设备集；记录获得正确原始响应、正确解析百分比、重连后稳定三个结果，以及耗时/轮次/误判。不能只用一次结果接近用户输入 ±10 判定协议可靠；充电状态需插拔线对照，离线/唤醒和多个普通输入报告也要覆盖。

建议第一轮只实施 1、2、3；ASUS / Razer 沿用现有 HID 模式，依据实机结果再决定是否增加第 4 项。没有设备实测，无法诚实给出成功率提升百分比。

## 实施记录

已完成本地代码修改，版本及依赖保持本轮开始时的状态：

- **接入证据**：扫描返回 `Effect::Scanned`，按请求编号合并回当前设备；切换设备/接入方式或重置草稿后忽略旧结果。扫描未结束时先提示等待，再复制完整提示词。原始报告每条最多摘录 128 字节，明确标记截断；可通过扫描命令获取完整结果。
- **候选身份**：设备候选携带独立的种子协议，用户未粘贴 JSON 时也能把正确 VID/PID、推荐接口传入提示词。标准电量候选直接附上完整只读协议；候选不等于实机验证成功。
- **提示词**：加入三品牌取证路线、目标型号调用链、来源指纹、WebHID ID/偏移换算、共享 bundle 和服务 API 的区分、新协议字段及实机验证约束，同时压缩重复说明。接口改为推荐，所有匹配条件仍须同时满足。
- **通用读取**：增加 `request.read_report_id`、`response.match_bytes`、`response.battery_round`。Feature/Input 都先匹配报告身份；无效标志不再被禁用后重新解码为休眠。缓存保留最后一次新鲜成功值与原时间，不用无效/离线包刷新缓存。
- **CLI**：纯 `protocol/match/request/response` 文档可直接交给 `--try-protocol`；试读用临时名称和 key 校验，不保存这些元数据。结果增加 `detail`，保留回包匹配信息和原始交换。
- **Logitech**：新增 `src/protocols/logitech.rs`，协议名 `logitech_hidpp`。只支持 VID 0x046D 的单个明确厂商 Output/Input 接口；先确认 HID++ 2.x，再动态发现电池功能，优先 0x1004、回退 0x1000。0x1004 还要确认支持百分比，不能把电量等级当百分比。每次重新发现索引，避免重连后使用旧值。

新增字段的默认与限制：

| 字段 | 省略时 | 作用 |
| --- | --- | --- |
| `request.read_report_id` | 跟随 `response.report_id`，未知则 0 | GetFeature 的选择 ID，可与响应 ID 不同 |
| `response.match_bytes` | 空数组 | 最多 32 项 `{offset, mask, value}`，全部匹配后才解码；offset 包含 Report ID |
| `response.battery_round` | `round` | 可选 `floor`，按厂商公式取整 |
| `request.device_index` | 自动发现 | HID++ 使用，255=直连，1–6=接收器槽位；多台设备同时回应时返回候选槽位，要求明确选择 |

HID++ 自动发现每次交换最多等 250 ms；明确槽位后尊重 `timeout_ms`，上限 2000 ms。`detail.exchanges` 记录查询和响应，`detail.device_index` 可写回经确认的候选以缩短日常轮询。不执行配对、配置或固件命令。当前只实现两个电池功能，其他功能和未确认型号仍须另取证。

协议语义另与 [Linux HID++ 实现中的 Unified Battery 能力和状态定义](https://github.com/torvalds/linux/blob/master/drivers/hid/hid-logitech-hidpp.c) 交叉核对。

验证覆盖了回包身份/事务号过滤、读写 Report ID 分离、无效包不污染缓存、全部 256 个原始电量字节的 floor 换算、动态功能索引变化、多槽位歧义、百分比能力检查、提示词设备身份/标准候选和异步扫描过期结果。测试目录使用 `target/tmp/test-temp`，绕开本机系统临时目录的拒绝访问问题。

实际设备兼容性未宣称通过：本机启动验证窗口时 Windows 返回「操作已被用户取消」，未完成桌面交互和真实设备查询；声明式布局及向导逻辑由现有自动测试和新增回归测试覆盖。
