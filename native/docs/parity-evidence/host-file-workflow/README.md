# VIanalysis 上位机数据操作对照

原版为 Python 3.2.41（`2259c28`）。录制环境为 Python 3.14.4 和 PySide6 6.11.2。
`reference.py` 用原版 `VibrationAnalysisPage` 载入频响和日志 CSV，再向 Qt 文件列表发送
键盘事件。两类输入各 10 条，检查当前行、显式选中、删除和清空后的列表，以及
活跃标签的 CSV 表头和每项值。原版调用真实 CSV 写入路径，保存窗返回值由脚本提供。
Rust 对照测试使用真实 egui 事件和采集数据导入流程，保存窗建议路径由测试选择器捕获。

## 复跑

1. 在 `native` 执行 `cargo +1.77.2 test --locked --target x86_64-pc-windows-msvc -p vna-ui-egui --lib tools_view::tests::`。
   `host_file_workflow_matches_qt` 使用同目录的 `cases.jsonl` 校验正式 Rust 输出。
   设 `VNA_HOST_FILE_WORKFLOW_WIDE=1` 可将这组用例切换到 1366×768、192 DPI。
2. 将 Cargo 日志中的 `vna_ui_egui-*.exe` 绝对路径设为 `VNA_HOST_FILE_WORKFLOW_TEST`。
   把 `reference.py` 和 `inputs.jsonl` 复制到独立验证目录，运行
   `rust-anything bridge <验证目录> reference.py`，将 `port.rs` 复制到生成 crate 的 `src`。
   若验证目录在 `native/target` 内，在生成 `Cargo.toml` 添加独立 `[workspace]`。
3. 将 Python 基线虚拟环境加入 `PATH`、基线工作区设为 `PYTHONPATH`，并设
   `QT_QPA_PLATFORM=offscreen`。运行 `rust-anything record <生成 crate> --count 0 --inputs <验证目录>/inputs.jsonl`，
   比较 `cases.jsonl`，再运行 `build`、`diff` 和 `gate`。本轮用 rust-anything 2.1.0、
   宿主 Rust 1.100.0，`diff` 和 `gate` 20/20。
4. 运行 `rust-anything shadow <生成 crate>`，并在 `PYTHONPATH` 加入生成的 `shadow`
   目录。设置 `QT_SCALE_FACTOR=2`、`VNA_HOST_FILE_WORKFLOW_WIDE=1` 和
   `RUST_ANYTHING_MODE=shadow`，调用 `reference_shadow.host_file_workflow` 重放 0 至 19。
   本轮为 20 次、零差异。`bench` 约为原版 61 ms、Rust 验证桥 164 ms 每次，
   桥测量包含为每个用例启动测试进程的成本，适用于复跑成本评估。
