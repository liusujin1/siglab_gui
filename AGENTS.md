# VNA Native 开发与协作指南

> 本目录是 **VNA Native（Rust / egui）现役开发工作树**（分支 `codex/rust-native-migration`）。新会话直接从这里启动，无需翻阅几十轮的旧聊天记录。

## 1. 项目定位与现状
- **产品形态**：将 Python/Qt 版采集端与分析端迁移为 Rust/egui 原生客户端。
- **产品交付四件套（必须保持四个文件）**：`VNATest.exe`、`VIanalysis.exe`、`VNAUpdater.exe`、`vna_app.dll`。
- **产品版本号**：以 `native/VERSION` 为准（不要仅看 `native/Cargo.toml` 的内部 crate version）。
- **行为对照基线**：Python 3.2.41（主仓库 `D:\SynologyDrive\codex\vna` 保留历史基线与交接记录，Rust 正式代码只在本工作树修改）。
- **架构与文档**：详细对齐清单见 `native/docs/parity-plan.md`，说明见 `native/README.md`。

## 2. 核心目录结构（`native/`）
- `native/crates/core`：信号处理、DSP、算法与数据核心
- `native/crates/formats`：文件格式读写（VNA、CSV/DAT、工程文件、表格限额与恢复）
- `native/crates/daq`：采集设备后端与独立采集宿主（设备 API 不得阻塞 UI 线程）
- `native/crates/ui`：界面运行时状态、导入批次、工作区逻辑
- `native/crates/ui-egui`：egui 绘图、独立图窗与交互界面
- `native/crates/app-runtime` & `native/apps`：应用入口与 DLL/EXE 组装
- `native/scripts/`：构建、验证、公网/内网发布脚本

## 3. 工具链与目录规范
- **Rust 工具链**：固定 `1.77.2`，目标 `x86_64-pc-windows-msvc`（Windows 7 SP1+ 兼容，不得引入未打包的外部运行时 DLL 依赖）。
- **构建缓存与产物路径（避免污染同步盘）**：
  - `CARGO_TARGET_DIR=C:\CargoTarget`
  - `CARGO_BUILD_JOBS=4`
  - `VNA_NATIVE_BUILD_ROOT=C:\BuildCache\build\vna\native`
  - 大型构建/发布产物输出到 `C:\BuildCache\build\vna` 与 `C:\BuildCache\dist\vna`；内网交付 7z 放共享目录 `D:\SynologyDrive\codex`。
  - CMake 路径：`C:\BuildCache\build\vna\tools\cmake\data\bin`。
  - 历史格式桥接库位于构建根下 `format-bridge\Release\vna_formats.dll`。

## 4. 常用命令
- **运行 Rust 测试**（在 `native/` 下执行）：
  ```powershell
  cargo +1.77.2 test --locked --workspace
  ```
  日常小改动优先跑对应 crate 的定向测试，提交前再补全量/回归测试。
- **构建与发布脚本**：
  - 预览/Release 打包：`native/scripts/build-preview.ps1`
  - 内网包打包：`native/scripts/build-lan-release.ps1`
  - 产物与 PE/Win7/窗口冒烟检查：`native/scripts/verify-preview.ps1`
  - 双渠道发布：`native/scripts/release-native.ps1`（带 `-Publish` 前要求相关源码已 commit，且**必须经用户明确授权才执行正式发布**）

## 5. 硬性工程约束
- 保持原始电压、实际采样率、通道顺序与来源元数据完整；工程单位换算不得重复施加；显示抽稀不得回流算法/平均/存储。
- 禁止用 Python 子进程冒充未实现的 Rust 功能。
- 本机模拟测试不代表真实 Win7 / 实机硬件 / 真实 SMB 共享盘已验收，汇报时如实区分“已实测”与“待现场确认”。
- 物理硬件（Ethernet / 串口）通过笔记本桥接访问：`C:\Scripts\laptop-bridge\laptop-hardware.ps1`（SSH 使用 `C:\Program Files\Git\usr\bin\ssh.exe`）。

## 6. 会话与 Git 协作约定
- **中文汇报**：简洁说明改了什么、怎么验证的、还有哪些待现场确认项。
- **一事一会话**：每个独立 Bug、新功能或发版尽量开独立 Thread；做完并验证通过后做小颗粒度 `git commit`，不要把几十个需求堆在同一个长会话里。
- **并行开发**：需要同时跑多个不相关任务或高风险重构时，基于 `codex/rust-native-migration` 开独立 Worktree。
- **变更保护**：未经用户明确要求，不执行正式公网发布或强制覆盖历史提交；检查 `git status` 保护未提交改动。
