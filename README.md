# DMA Speed Test

A Windows x64 DMA benchmark application built with Rust, GPUI, and Ely components. The project brings the workflow of Lone's DMA Test Tool into a desktop interface with a persistent device connection, live English logs, dependency updates, and kernel symbol downloads.

![GitHub Release](https://img.shields.io/github/v/release/circumdigital/DMASpeedTest?display_name=tag&label=version&color=171717) ![GitHub stars](https://img.shields.io/github/stars/circumdigital/DMASpeedTest?style=flat&color=171717)


[简体中文](docs/zh-CN/README.md) · [Документация на русском](docs/ru-RU/README.md)

## Preview

![DMA Speed Test dashboard preview](preview.png)

## Features

- Full Test runs a 5-second 4 KiB speed test, Scatter throughput, and a 10-second stress test.
- Individual speed and stress tests offer 10, 30, 60, 300, and 600 seconds.
- Speed results show average pages read per second. Scatter results show successful read throughput in decimal MB/s.
- The GUI appears before DMA initialization. A startup overlay displays progress, and a worker thread keeps the connection open until shutdown.
- Missing dependencies download from official MemProcFS releases. Settings provide separate automatic checks for MemProcFS dependencies and the application itself. Application installers download in parallel, pass SHA-256 verification, and prompt before the app exits to start setup.
- Target kernel PDB identification and Microsoft Symbol Server downloads use an executable-relative Symbols cache.
- English, Simplified Chinese, Traditional Chinese, and Russian support live switching. sys-locale selects the initial language, with English as the fallback. Saved preferences take precedence.
- The fixed 648 × 516 content area has custom window controls and a scrollable log. Windows Acrylic uses a 70% dark tint. Its appearance depends on Windows transparency settings and desktop composition.
- Starting another instance from the same executable path terminates the previous instance before creating the new GUI.

## Build and run

Download the Windows x64 installer (`*-setup.exe`) or standalone EXE from the latest release. Checksums are provided in `SHA256SUMS.txt`. [Latest release](https://github.com/circumdigital/DMASpeedTest/releases/latest)

Use Windows x64, Rust 1.100.1, and Visual Studio C++ build tools with a Windows SDK. Hardware testing requires a compatible DMA device and its installed driver.

```powershell
git clone https://github.com/circumdigital/DMASpeedTest.git
cd DMASpeedTest
cargo build --release --locked
./target/release/dma-speed-test.exe
```

GitHub Releases include a standalone EXE, an Inno Setup installer, and SHA256SUMS.txt. The EXE embeds the interface fonts, icons, and translation catalogs. DLLs are resolved from the executable's lib directory, the executable directory, and the workspace lib directory during development. Required files include leechcore.dll, leechcore_driver.dll, vmm.dll, FTD3XX.dll, dbghelp.dll, tinylz4.dll, and vcruntime140.dll.

Startup loads fonts, opens the GUI, resolves dependencies, connects DMA, and identifies the target kernel. Missing PDB files download to `Symbols/ntkrnlmp.pdb/<GUID+Age>/ntkrnlmp.pdb` beside the EXE. Preferences are saved in lib/settings.json. Downloaded dependency versions and the active version pointer live under lib.

## Technology stack

| Area | Implementation |
| --- | --- |
| Language | Rust 2024 edition, Cargo workspace |
| Desktop UI | Ely Core 0.2.0, gpui-pre and gpui-pre-platform 0.3.10 |
| Device access | LeechCore C API through libloading, MemProcFS VMM for kernel discovery |
| Concurrency | Standard-library threads, channels, atomic cancellation, GPUI async polling |
| Downloads | reqwest blocking clients, segmented download threads, single-connection fallback |
| Integrity and extraction | sha2, zip, tempfile |
| Configuration and languages | serde, serde_json, sys-locale 0.3.2, embedded JSON catalogs |
| Windows integration | windows-sys, raw-window-handle, Acrylic, startup process coordination |
| Assets and delivery | Instrument Sans, Red Hat Text, Red Hat Mono, DingTalk JinBuTi, jf-openhuninn, Baumans, embed-resource, GitHub Actions |

## Architecture

```mermaid
flowchart TD
    UI[Desktop dashboard] -->|Test requests| Worker[Persistent DMA worker]
    Worker --> Bench[dma-bench test engine]
    Bench --> LC[LeechCore and DMA device]
    Worker -->|Stats and events| UI
    UI --> Runtime[Dependency updater]
    Runtime --> Releases[Official MemProcFS releases]
    Worker --> Symbols[Kernel identity and symbol cache]
    Symbols --> VMM[MemProcFS VMM]
    Symbols --> Server[Microsoft Symbol Server]
```

| Location | Responsibility |
| --- | --- |
| crates/bench | Connection ownership, physical reads, Scatter batches, statistics, cancellation |
| crates/desktop/src/main.rs | Dashboard, test controls, startup overlay, worker events |
| crates/desktop/src/runtime.rs | DLL discovery, preferences, downloads, validation and installation |
| crates/desktop/src/symbols.rs | Target kernel PDB identification and symbol cache |
| crates/desktop/src/i18n.rs | System locale matching, catalogs, UI message formatting |
| crates/desktop/src/backdrop.rs | Windows Acrylic integration |
| crates/desktop/src/single_instance.rs | Startup coordination and previous-instance termination |
| assets | Fonts, icons, translation catalogs |

The DMA worker owns the connection and processes requests through a channel. Statistics and connection events return through another channel. Updates and symbol downloads run in background threads. Cancellation takes effect after the current native read returns. The stress test reads 16-page batches with at least 8 ms between batches and stops after a fully failed batch, 32 failed pages in total, or a batch lasting at least 250 ms.

## Relationship to lone_dma_test

This project references the implementation approach and observed behavior of the original lone_dma_test executable, Lone's DMA Test Tool. Test categories, FPGA algorithm choices, and English log conventions follow the original tool. The 5-second speed-test cadence also follows original execution logs supplied during development.

The Rust code implements the GUI, worker lifecycle, measurements, dependency management, and symbol workflow using public LeechCore and MemProcFS interfaces. Existing analysis establishes portions of the original behavior. Exact address sampling, timing boundaries, original stress-test internals, process/module checks, and mmap.txt import remain incompletely reproduced. Current batch limits and stress-stop conditions are Rust implementation decisions. The existing analysis notes record the evidence in Chinese. [Analysis notes](REVERSE_ENGINEERING.md)

## Automated releases

Every branch push triggers formatting checks, Clippy, tests, and a Windows x64 release build. The workflow publishes a standalone EXE, an Inno Setup installer, and SHA256SUMS.txt to a GitHub Release tagged with v0.1 followed by the workflow run number. The application footer displays the matching release version and links to this repository. It uses GITHUB_TOKEN with contents write permission, subject to repository and organization settings. [Release workflow](.github/workflows/release.yml)

The workflow also supports manual runs from the Actions tab. Release tags and asset filenames use `v0.1.<run_number>`, while the application and installer use the numeric version `0.1.<run_number>`. Application update checks use the embedded build version and this repository's latest release.

## References

- UI components and design system. [Ely GPUI](https://elygpui.com/docs/installation/)
- Window background and visual reference. [ELYTerminal](https://github.com/ELY-Open-Source/ELYTerminal)
- Runtime dependencies and kernel discovery. [MemProcFS](https://github.com/ufrisk/MemProcFS)
- DMA access library. [LeechCore](https://github.com/ufrisk/LeechCore)

Third-party DLL notices accompany the files under lib.
