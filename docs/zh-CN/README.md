# DMA Speed Test

基于 Rust、GPUI 和 Ely 组件开发的 Windows x64 DMA 测速工具。项目参考 Lone's DMA Test Tool 的测试流程，将命令行操作改为桌面界面，加入持久设备连接、英文日志、依赖更新和内核符号下载。



[English](../../README.md) · [简体中文](../zh-CN/README.md) · [Документация на русском](../ru-RU/README.md)

## 界面预览

![preview](../../preview.png)


截图来自实际运行的程序，显示 DMA 初始化和符号缓存检查完成后的状态。运行测试后，指标区域显示测量数据。

## 功能

- 完整测试依次执行固定 5 秒的 4 KiB 测速、Scatter 吞吐和固定 10 秒的压力测试。
- 单独运行测速或压力测试时，可选择 10、30、60、300、600 秒。
- 4 KiB 测速展示平均每秒读取页数，Scatter 展示成功读取的吞吐速度，单位为十进制 MB/s。
- GUI 显示后连接 DMA，以遮罩和进度条展示启动状态。后台线程持有连接直到程序退出。
- 缺少 DLL 时下载官方 MemProcFS 发布包，校验 SHA-256 后安装。设置页分别提供 MemProcFS 依赖和软件本身的启动自动检查及手动检查。软件安装包并发下载并通过 SHA-256 校验，下载完成后会询问是否退出程序并启动安装。
- 连接后识别目标内核 PDB，缺少缓存时从 Microsoft Symbol Server 下载。
- 支持英文、简体中文、繁体中文、俄语。首次启动使用 sys-locale 匹配系统语言，无法匹配时默认英文，已保存的选择优先。
- 内容区域固定为 648 × 516，内置窗口按钮，日志内部滚动。背景请求 Windows Acrylic 和 70% 深色遮罩，显示效果取决于系统透明设置及桌面合成。
- 启动同一路径下的第二个实例时，在创建新 GUI 前结束旧实例。

## 构建与运行

可从最新发布下载 Windows x64 安装包（`*-setup.exe`）或独立 EXE，`SHA256SUMS.txt` 提供文件校验值。[下载最新版本](https://github.com/circumdigital/DMASpeedTest/releases/latest)

需要 Windows x64、Rust 1.100.1、Visual Studio C++ 构建工具及 Windows SDK。硬件测速需要兼容的 DMA 设备和已安装的驱动。

```powershell
git clone https://github.com/circumdigital/DMASpeedTest.git
cd DMASpeedTest
cargo build --release --locked
./target/release/dma-speed-test.exe
```

EXE 内嵌字体、图标和翻译资源。DLL 从 EXE 同目录下的 lib、EXE 目录查找，开发构建额外检查工作区 lib。必需文件包含 leechcore.dll、leechcore_driver.dll、vmm.dll、FTD3XX.dll、dbghelp.dll、tinylz4.dll 和 vcruntime140.dll。

启动顺序为加载字体、显示 GUI、检查依赖、连接 DMA、识别目标内核及准备符号。PDB 保存到 EXE 旁的 `Symbols/ntkrnlmp.pdb/<GUID+Age>/ntkrnlmp.pdb`，设置保存到 lib/settings.json，下载的依赖版本和当前版本指针保存在 lib 下。

## 技术栈

| 领域 | 实现 |
| --- | --- |
| 语言 | Rust 2024 edition、Cargo workspace |
| 桌面 UI | Ely Core 0.2.0、gpui-pre / gpui-pre-platform 0.3.10 |
| 硬件访问 | libloading 动态加载 LeechCore C API，MemProcFS VMM 识别内核 |
| 并发 | 标准库线程、通道、原子取消标记、GPUI 异步轮询 |
| 下载和安装 | reqwest、多线程分段下载、单连接回退、sha2、zip、tempfile |
| 配置与国际化 | serde、serde_json、sys-locale 0.3.2、内嵌 JSON 字典 |
| Windows 集成 | windows-sys、raw-window-handle、Acrylic、实例启动协调 |
| 资源和发布 | Instrument Sans、Red Hat Text、Red Hat Mono、DingTalk JinBuTi、jf-openhuninn、Baumans、embed-resource、GitHub Actions |

## 架构

crates/bench 负责连接、物理内存读取、Scatter 批次、统计和取消。crates/desktop 负责窗口、测试控制、启动流程及后台事件。DMA 工作线程通过通道接收请求，持有连接并执行测试，再将统计和状态事件送回 UI。依赖更新和符号下载使用独立后台线程。英文文档提供架构图。

| 模块 | 职责 |
| --- | --- |
| main.rs | 仪表板、测试配置、进度遮罩、工作线程事件 |
| runtime.rs | DLL 查找、设置、发布包下载、校验和安装 |
| symbols.rs | 目标内核 PDB 标识、下载和缓存 |
| i18n.rs | 系统语言匹配、翻译字典和界面消息 |
| backdrop.rs | Windows Acrylic 背景 |
| single_instance.rs | 新旧实例协调和旧进程结束 |
| assets | 字体、图标和多语言资源 |

取消在当前原生读取返回后生效。压力测试每批读取 16 页，批间至少等待 8 ms，整批失败、累计失败 32 页或单批耗时达到 250 ms 时提前结束。

## 与 lone_dma_test 的关系

本项目参考原版 lone_dma_test 可执行程序的写法与已观察行为，包括测试分类、FPGA 算法选项和英文日志格式。完整测试中的 5 秒测速节奏也参考了开发期间提供的原版运行日志。

Rust 版根据 LeechCore 和 MemProcFS 公开接口实现 GUI、连接生命周期、测量、依赖管理和符号流程。已有分析仅确认部分原版行为，精确地址采样、计时边界、原版压力测试内部逻辑、进程和模块检查及 mmap.txt 导入仍未完整复刻。当前批次大小与压力测试停止条件属于 Rust 版实现选择。证据记录保存在分析笔记中。[逆向笔记](../../REVERSE_ENGINEERING.md)

## 自动发布

每次分支 push 会执行格式检查、Clippy、测试和 Windows x64 release 构建，再发布独立 EXE、Inno Setup 安装包与 SHA256SUMS.txt。也可以在 Actions 页面手动运行工作流。标签和发布文件名使用 `v0.1.<run_number>`，程序及安装器使用数字版本 `0.1.<run_number>`。程序页脚和更新检查使用构建时嵌入的版本号，更新来源为当前仓库的最新发布。工作流使用具有 contents 写权限的 GITHUB_TOKEN，仓库或组织策略需要允许该权限。[工作流](../../.github/workflows/release.yml)

## 引用

- UI 组件和设计规范。[Ely GPUI](https://elygpui.com/docs/installation/)
- 窗口背景及视觉参考。[ELYTerminal](https://github.com/ELY-Open-Source/ELYTerminal)
- 依赖与内核识别。[MemProcFS](https://github.com/ufrisk/MemProcFS)
- DMA 访问库。[LeechCore](https://github.com/ufrisk/LeechCore)

第三方 DLL 声明随 lib 中的文件提供。
