# VNA 主仓库导航与开发约束

> **重要路标：当前现役 VNA Native（Rust / egui，v0.1.21+）代码不在本目录！**

## 1. 工作区划分
- **本目录（`D:\SynologyDrive\codex\vna`，当前分支 `codex/rust-native-foundation`）**：
  - 保留 Python/Qt 3.2.41 行为对照基线、早期 Rust 模拟预览以及历史交接文件（`.codex/handoffs/`）。
  - 不要把本目录下的旧 `native/` 当成最新 VNA Native 版本去修改。
- **现役 VNA Native 独立仓库**：
  - 路径：`D:\AI_test\vna-native`
  - 分支：`main`（已拆分为独立 Git 仓库，完整保留 v0.1.1～v0.1.21 历史）
  - 详细开发、测试与发布规范见该目录下的 `AGENTS.md`（在 T3 Code 里直接使用 **`vna-native`** 项目开新线程开发）。

## 2. 给新会话的提醒
- 如果用户的需求涉及 **VNA Native（Rust 客户端、VIanalysis.exe、VNATest.exe、VNAUpdater.exe、vna_app.dll、公网/内网发版）**，请先确认是在 `D:\AI_test\vna-native` 操作，并阅读其根目录 `AGENTS.md`。
- 如果用户的需求涉及 **PythonVNA 3.2.x 基线对照或旧脚本**，才在本目录查阅或处理。
- 避免在 `D:\SynologyDrive\codex\vna` 下生成大型构建产物或残留 `.worktrees/`，大型构建输出统一放 `C:\BuildCache\{build,dist}\vna`。
- 全程用中文汇报。
