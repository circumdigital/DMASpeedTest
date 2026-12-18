# Lone's DMA Test Tool 逆向笔记

本文整理已有的 `lone_dma_test/lone-dma-test.exe` 静态分析记录。依赖 DLL 的接口以公开头文件为准。

## 样本与分析证据

| 项目 | 已记录的值 |
| --- | --- |
| 产品名称 | Lone's DMA Test Tool |
| 文件版本 | `2.0.8993.33763` |
| 原始文件名 | `lone-dma-test.dll` |
| SHA-256 | `EA1E47A9B5DDC880D125074920396E7D1426E4624D98B7E86DA0D66A23E32834` |
| PE 平台 | Windows x64，机器类型 `0x8664` |
| PE 特征 | 包含 `.managed` 和 `hydrated` 节，COM Descriptor 目录为空。与 .NET NativeAOT 的产物特征一致，具体构建方式仍待确认。 |

已有证据主要来自 PE 头、版本资源、ASCII 和 UTF-16LE 字符串。反汇编记录未建立测试文案到具体循环的引用关系。

## 菜单与测试行为

| 功能 | EXE 中的证据 | 可确认的行为 |
| --- | --- | --- |
| 完整测试 | `1. Full Test (Recommended)`、`Overall Test Result` | 提供完整测试入口与汇总文案。阶段顺序与通过条件待确认。 |
| 单页测速 | `Speed Test Results (4kB Reads)`、`Total Reads`、`Failed Reads`、`Total Read Speed` | 测试以 4 KiB 读取为单位，报告总读取数、失败数和读速。 |
| Scatter 吞吐 | `Throughput Test Results (Scatter Read)`、`Total Pages`、`Failed Pages`、`Total Read Throughput` | 按页统计 Scatter 读取结果和吞吐。 |
| 压力测试 | `Stress Test Duration (secs) [default: 600 (10 min)]`、`[i] Running Stress Test for`、`[i] Test in progress until`、`[i] Test Result:`、`[OK] Stress Test` | 支持设置持续时间，默认 600 秒。文案显示有开始、预计结束时间和测试结果。具体读取方式、统计字段和通过条件待确认。 |
| 选项 | `Select an FPGA Algorithm`、`Select Logging Level` | 算法选项为 Auto（默认）、Async Normal、Async Tiny、Old Normal、Old Tiny。日志选项为 None、Verbose（默认）、Very Verbose。 |

## 初始化与原生接口

- EXE 保留了 `VMMDLL_InitializeEx`、`VMMDLL_Map_GetPhysMem`、`VMMDLL_PidGetFromName` 和 `VMMDLL_Map_GetModuleW` 等 MemProcFS 接口名。界面文案显示旧版包含 DMA 初始化、获取物理内存映射、查找 `smss.exe` 和枚举进程模块等检查。各检查的调用顺序及失败分支待确认。
- `Loading Memory Map (mmap.txt)` 文案表明旧版涉及 `mmap.txt`。文件格式、加载条件及映射优先级待确认。
- EXE 保留了 `LcAllocScatter1` 和 `LcReadScatter` 等 LeechCore 接口名，与 Scatter 吞吐文案相符。每批页数、地址挑选方式和缓冲区复用策略待确认。

## Rust GUI 重写

| 项目 | 当前实现 |
| --- | --- |
| Workspace | `crates/bench` 负责基准测试与只读 LeechCore 后端，`crates/desktop` 负责 GPUI 0.3.0 窗口。 |
| 测试流程 | 完整测试依次运行单页测速、Scatter 吞吐、压力测试。后台线程执行测试，窗口显示各阶段进度与结果。取消在当前读取调用返回后生效。 |
| 单页采样 | 在可读页范围内按页循环读取 5 秒，逐秒统计成功页数。5 秒与逐秒输出来自用户提供的旧版实测日志。 |
| Scatter 采样 | 吞吐测试最多读取 65,536 页，每批最多 256 页。压力测试按批次循环读取至指定时长。 |
| 统计 | 读速 = 成功页数 × 4096 ÷ 用时（秒）÷ 1,000,000，单位为十进制 MB/s。失败页单独计数。 |
| 设备接入 | 默认进入模拟模式。硬件模式通过用户选择的 `leechcore.dll` 获取设备内存映射，执行单页和 Scatter 只读测速。 |

采样上限、批大小、完整测试阶段顺序和读速公式记录的是 Rust 版实现。旧版的采样策略、计时边界、MB/s 换算口径和完整测试通过条件仍待确认。进程探测、模块枚举和 `mmap.txt` 导入尚未移植。已有验证覆盖 Windows 构建、窗口启动、模拟测试完成和取消，实卡测速待验证。
