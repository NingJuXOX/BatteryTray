# ASUS OMNI 接收器失败记录复核

来源：[朋友的 Agent 分享记录](https://workbuddy.link/p/zMrYpbNpPuTgV3Atxx2hZR?shareId=8bf639db-85cc-4aa7-921c-b07fd4b2ce96)，2026-12-20。目标 `0B05:1ACE`，朋友构建 SHA-256 `bb52fe7bb30fbef4fd3ada842c28779a92e5b44a4362fc7e30c98c0a49d8994b`。本机没有该设备，以下是日志和本地实现的复核，不是 ASUS 实机通过记录。

## 已确认的工具缺陷及修复

1. `--try-protocol` 在失败读数不含 `detail.matched` 时，用 Map 下标访问触发 panic。改用可选读取，失败仍生成正常 JSON 和结果文件。增加空 detail、仅有 Win32 码、未找到设备和锁冲突的回归测试。不是未知 JSON 字段导致，不能靠删字段解决。
2. Output 超过接口完整长度时，本地返回 false，却留下错误码 0。现在明确返回本地长度错误并记录 87；不执行设备传输。
3. 旧 trace 的 length 是调用方提供的字节数，没有显示补零后的缓冲区。分析修订号升为 2，新增 declared_output_length、buffer_length、prepared_buffer_hex、local_length_rejection 和 Windows 诊断 Output 路由。prepared_buffer_hex 只说明准备的缓冲区，不证明已发送成功。

## 原始证据能说明什么

初始报告显示 MI 2 有三个不同厂商集合：FF02/ID 1、FF00/ID 2、FF01/ID 3；其 Input/Output 完整长度都是 64。FF01 集合的访问检查成功，且被动收到一条 64 字节 Input：`03 12 07 00 00 34 02 14 DD 0E 00 …`。因此不能把整台接收器说成被独占，也不能把“没有有效电量候选”解释成“收不到任何数据”。

分享记录引用的官方鼠标布局若适用于实际下游设备，完整偏移 5 的 0x34 可解释为 52%；电压完整偏移 8–9 可解释为 0x0EDD。但仍需确认下游型号和实际调用链，并取得可重复匹配的新读数。一次被动包不能确认当前电量、数据归属或查询成功。

| 日志中的传入长度 | 本地实现的处理 | 可得结论 |
| --- | --- | --- |
| 21B，Win32 31 | 自动补零到 64B | 本轮诊断 Output 路径失败 |
| 70B，false/code 0 | 超过 64B，本地直接拒绝 | 没有进行这轮设备传输；旧错误报告存在缺陷 |
| 64B，Win32 31 | 原样 64B | 与 21B 那轮补零后的数据相同，不是另一个有效长度对照 |

所以原记录“3 轮一致失败，因此不是长度问题”的排除无效。协议字段也不应为了规避工具崩溃而删掉 match_bytes：那会丢失回包身份校验。

## 尚待朋友实机确认

- 提供 OMNI 配对的鼠标/键盘具体型号、官方显示电量，以及完整候选和来源文件。
- 核对下游 PID、控制与事件集合、Report ID；接收器 manifest 的 hasPowerInfo=false 不能代替下游设备分析。
- 首轮 Windows 诊断 Output 使用 `DeviceIoControl(IOCTL_HID_SET_OUTPUT_REPORT)`，不会回退无限阻塞的同步 WriteFile。朋友的 Win32 31 出现在此路径，不能据此证明中断 Output 路径也失败。
- Win32 31 是通用失败，不是独占、休眠或报文错误的唯一证据。若需唤醒，只提醒用户手动操作。

本轮修复可重新生成可信的失败结果，但没有宣称已解决 OMNI 电量读取。转发新版单 EXE 后，应使用完整协议和新报告重新验证，保留身份校验，不把现有候选作为已验证配置添加。

## 后续单集合 WriteFile 复测

[OMNI 鼠标候选 JSON](../tests/fixtures/rog-omni-mouse.json) 供这台接收器配对的鼠标复测，须用支持传输字段的新版程序。充电判定保持关闭，尚未在该设备上验证新版向导。请勿直接套用于其他下游型号或键盘。

[第二次分享](https://workbuddy.link/p/Ajg9f3FK4xOEwMC6s1gMMZ?shareId=a285cb83-ff38-47c5-a3fd-a7ac95dd5da1) 报告 MI 2、FF01、ID 3 通过中断发送收到 `03 12 07 00 00 1E 02 14 B2 0E …`。完整偏移 5 的 0x1E 为 30%。分享中的最终 JSON 遗漏了成功时使用的传输方式，旧程序也只在原始诊断中支持显式 WriteFile。截图本身没有该次向导的 Win32 原码。

当前版本的单集合协议支持保存 `request.output_method="interrupt"` 和 `request.input_before_output=true`，旧 JSON 仍默认走 control。回归测试按已知前缀补零模拟该响应，验证身份过滤、超时及写失败重试、保存重载和托盘读取。尚需用新版 EXE 在目标设备核对最终 JSON，详见[朋友端提示词](omni-friend-retest.txt)。跨集合接收仅用于诊断。

## 修复后验证

155 项单元测试及 6 项集成测试通过，1 项交互测试忽略；fmt、clippy 和 release 构建通过。桌面单 EXE 仍为 1.0.0，SHA-256 `5dbc374d978147ea89f638f121395d7f34212ea0ce9800b1869a3bad4210bd9f`。实际 CLI 对不存在设备返回可读的 not_found JSON 和结果文件，受控退出码为 1，没有 panic；本机零发送 Feature 读取仍为鼠标 73%。ASUS 设备不在本机，未进行该型号的重新发送验证。
