# BatteryTray 和 ningora 优化实测

2026-12-19 在同一台 Windows 电脑上对比两个 Release。基线取本轮开始时的桌面程序，含先前未提交的拖拽和切页功能。优化版使用本地 ningora。完整文件摘要和每次运行的结果见 [原始数据](optimization-data.csv)。

## 用户能感受到什么

内置图标场景的绘制开销降幅最大，32 台设备时尤其明显。两台自定义图片设备在短测中的绘制 P95 增加了 25 微秒。各组峰值工作集的中位数变化都在 0.2 MiB 以内。没有证据表明所有场景都更流畅或更省内存。

每组启动 3 次独立进程。表中每格按旧版 → 新版排列。时间为每次运行内部 P95 的中位数，单位为毫秒。工作集按 200 毫秒间隔采样，取单次峰值的中位数。

| 图标和设备数 | 布局准备 | 绘制 | 绘制至提交完成 | 帧间隔 | 工作集 MiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| 内置 2 | 0.097 → 0.083 | 1.014 → 0.326 | 2.406 → 1.762 | 8.494 → 8.043 | 56.9 → 56.9 |
| 内置 32 | 0.269 → 0.236 | 4.363 → 0.608 | 6.367 → 2.766 | 9.132 → 8.383 | 57.4 → 57.3 |
| 自定义 2 | 0.089 → 0.088 | 0.296 → 0.321 | 1.793 → 1.868 | 8.314 → 8.403 | 57.1 → 57.1 |
| 自定义 32 | 0.286 → 0.194 | 0.739 → 0.626 | 3.013 → 2.605 | 8.819 → 8.325 | 59.7 → 59.9 |

绘制至提交完成包含无障碍节点更新和 EndDraw，不含布局准备和等待下一帧。帧间隔还受显示刷新和系统调度影响。每个进程测量 8 轮导航下移、导航上移、主题切换，共 24 段，使用独立临时配置和模拟读数。自定义图片使用同一张 256 像素 PNG 的不同文件。

- 短测合计超过 10 毫秒的帧间隔从 76/10,474（0.73%）降至 34/10,542（0.32%）。内置图标两组共 50 → 10 次，自定义图片两组共 26 → 24 次。
- 项目原有的动画检测通过 286/288 → 282/288 段。它还检查运动途中停住再恢复等现象。新版有 6 段未通过，不能据平均开销下降推断卡顿消失。旧版双自定义图标首轮出现一次 1,751.917 毫秒的极端帧间隔，原始记录保留。
- 另测 2 台内置图标设备空闲状态，采样约 6.8 秒。两版各记录 1 帧，单核 CPU 占用 0.460% → 0.232%，工作集 55.7 → 53.4 MiB。仅各测一次，不能据此估算长期节电效果。

## 双自定义图片长测

额外运行 64 轮，每版 192 段。两台设备使用不同路径的自定义图片，接近桌面实际配置。一次长测和三次短测对这一场景的速度判断不同，因此不宣称双自定义图片必然更快。

| 指标 | 旧版 | 新版 |
| --- | ---: | ---: |
| 绘制 P95 | 0.369 ms | 0.309 ms |
| 绘制至提交完成 P95 | 2.063 ms | 1.893 ms |
| 帧间隔 P95 | 8.621 ms | 8.237 ms |
| 超过 10 ms | 33/6,947 | 15/6,994 |
| 最长帧间隔 | 42.684 ms | 41.567 ms |
| 动画检测通过 | 191/192 | 190/192 |

旧版第 4 轮上移出现 42.7 ms 间隔。新版第 39 轮下移出现一次 21.3 ms 的位置重复，下一帧恢复运动，第 43 轮下移出现 41.6 ms 间隔。轮次使用探针从 0 开始的编号。测试未改动原有检测阈值。

## 配置处理与兼容性

将同一批 1,024 条模拟配置按每组 32 台送入 `normalize_profiles`。样本覆盖缺失字段、空值、重复键和编号、禁用、超界数值、十六进制和额外字段。两个版本序列化出的 1,024 行 JSON 共 766,908 字节，Windows `fc /b` 逐字节比较一致，SHA-256 均为 `CD04FFFD3E272B4F65D464841FE37842E22C3E8C28C3414141DD5F060C3B748C`。

每轮循环 160 次，轮换 32 组，使用 `black_box` 保留调用。按每批 32 台的平均纳秒数记录 7 轮，取中位数。该指标只包含内存中的配置规范化，不含文件读取、设备查询和渲染。

| 版本 | 7 轮数据，单位 ns | 中位数 |
| --- | --- | ---: |
| 旧版 | 689068, 564521, 587259, 596847, 616921, 666781, 617796 | 616.921 μs |
| 新版 | 86778, 93666, 87163, 88602, 85473, 87890, 85876 | 87.163 μs |

该步骤耗时减少 85.9%。桌面程序大小从 2,356,736 字节降至 2,342,400 字节，减少 14 KiB。

## 变更范围

- BatteryTray 统一管理配置和设备列表的缓存，托盘轮询复用接口信息，清理重复筛选、无消费者的通知历史和旧按钮命令。设备协议和通知触发规则保留在主程序中。
- ningora 复用图标的透明度掩码和位图，仅在颜色变化时重新着色。控件共用一份位置数据，多行文本选区用 DirectWrite 按范围计算。
- 与本轮开始时两仓库的 src 快照比较，BatteryTray 12 个文件增加 377 行、删除 632 行，ningora 8 个文件增加 295 行、删除 444 行，合计净减 404 行。统计包括源码中的单元测试，另有维护导航和实测文档。

## 功能验证

- 两仓库均通过 `cargo fmt --check`、`cargo clippy --offline --locked --all-targets -- -D warnings`、`cargo test --offline --locked` 和 Release 构建。ningora 87 项，BatteryTray 常规 121 项。另行运行默认忽略的三页实窗 UI Automation 测试也通过，共 209 项。
- 新旧 Release 均以独立配置实测 6 个切页方向、24 次快速切换、侧栏普通点击、协议文本选择、侧栏和设备卡片双向拖拽。拖动中未保存，松手后读取磁盘顺序正确，未出现排序提示。两个进程均正常退出。
- 对比窗口左上角 550 × 430 像素范围，设置页、快速切页结束、侧栏落位、设备卡片落位四处的 PNG 文件哈希相同。协议文本选择区域单独查看，按行高亮更连续，光标和选中范围一致。未进行全屏逐帧像素对比。
- Debug 测试构建有图标嵌入访问拒绝警告，已用 `objdump -p` 确认 Release 包含图标、图标组和版本资源。

桌面替换后已重新启动托盘并恢复设置页，文件哈希与本次 Release 一致。原配置哈希保持不变，新快照中两条读数与配置顺序一致，一台 73%，一台未找到。未实测未连接设备的协议交换或强制触发系统低电量提醒。

## 复测面板

在 BatteryTray 仓库中用 PowerShell 7 运行以下命令。关闭面板，保留托盘。对比另一份构建时给脚本传入 `-Program`。CSV 中 run 1–3 为常规测试，4 为空闲采样，5 为长测。

```powershell
cargo build --offline --locked --release
.\tools\measure-panel.ps1 -Counts 2,32 -Icons builtin,custom -Repeat 3
.\tools\measure-panel.ps1 -Counts 2 -Icons builtin -Idle
.\tools\measure-panel.ps1 -Counts 2 -Icons custom -Long
```

<details>
<summary>复测配置处理的 Rust 程序和编译参数</summary>

分别在两个版本完成 Release 构建后运行，把下方 Rust 源码保存到 `target/tmp/bench.rs`。本机的 Windows GNU 工具链还需要原生依赖的库目录。

```powershell
$native = Get-ChildItem "$HOME/.cargo/registry/src/index.crates.io-*/*x86_64*gnu-*/lib" -Directory |
    ForEach-Object { "-Lnative=" + $_.FullName }
rustc @native --edition=2021 -C opt-level=z -C lto -C codegen-units=1 -C strip=symbols -L dependency=target/release/deps --extern battery_tray=target/release/libbattery_tray.rlib target/tmp/bench.rs -o target/tmp/bench.exe
.\target\tmp\bench.exe target/tmp/profiles.jsonl
```

```rust
use battery_tray::profiles::{custom_profile, normalize_profiles};
use std::{hint::black_box, time::Instant};

fn main() {
    let mut fixtures = Vec::new();
    for i in 0..1024u32 {
        let mut v = custom_profile(&format!("m{}", i%13), "Demo  Mouse 测试", i%29).to_value().unwrap();
        if i%3==0 { v.as_object_mut().unwrap().remove("protocol"); }
        if i%4==0 { v["request"] = Default::default(); }
        if i%5==0 { v["key"] = "".into(); }
        if i%6==0 { v["protocol"] = Default::default(); }
        if i%7==0 { v["match"]["usage"] = "0xFFFF".into(); }
        if i%8==0 { v["match"] = Default::default(); }
        if i%9==0 { v["response"] = Default::default(); }
        if i%10==0 { v["enabled"] = false.into(); }
        v["response"]["battery_offset"] = (i * 3).into();
        v["request"]["settle_ms"] = (i * 10).into();
        v["extra_field"] = i.into();
        fixtures.push(v);
    }
    let mut dump = String::new();
    for group in fixtures.chunks(32) {
        for p in normalize_profiles(group) {
            dump.push_str(&p.to_value().unwrap().to_string());
            dump.push('\n');
        }
    }
    std::fs::write(std::env::args().nth(1).unwrap(), dump).unwrap();
    for run in 0..7 {
        let t = Instant::now();
        for i in 0..160 {
            let start = (i%32) * 32;
            black_box(normalize_profiles(black_box(&fixtures[start..start+32])));
        }
        println!("{run},{}", t.elapsed().as_nanos()/160);
    }
}
```
</details>
