# 减振器独立相频图的自动范围

Python 3.2.41（`2259c28`）的 `TraceAnalysisPage` 使用实际独立图绘制路径。
输入为 0.25–255.75 Hz 共 1,023 个频点，每个点的相位都为 45°。
在 960×600 和 1366×768 下，独立图纵轴范围都是 42.39°–47.61°。
Rust 入口前的定向回归渲染正式图窗，并核对主图仍保留 −187.2°–187.2°。

1. 在 `native` 用 `cargo +1.77.2 test --locked --target x86_64-pc-windows-msvc -p vna-ui-egui --lib diagnostic_window_autoscales_constant_phase_from_full_resolution_data` 生成测试程序。将输出的 `vna_ui_egui-*.exe` 绝对路径设为 `VNA_TRACE_PHASE_TEST`。
2. 把本目录的 `reference.py`、`inputs.jsonl` 复制到独立验证目录，执行 `rust-anything bridge <验证目录> reference.py`，用本目录的 `port.rs` 替换生成的 `src/port.rs`。
3. 设置 `PYTHONPATH` 为基线源码目录，`QT_QPA_PLATFORM=offscreen`，并将基线 Python 的 `Scripts` 放到 `PATH` 开头。
4. 运行 `rust-anything record <生成 crate> --count 0 --inputs <验证目录>/inputs.jsonl`。与本目录的录制比较，再运行 `rust-anything diff <生成 crate>` 和 `rust-anything gate <生成 crate>`。

两种尺寸 `diff` 和 `gate` 均通过 2/2。实窗另用 SDM 样本验证修复前的空白与修复后的 45° 曲线。
验证桥测的是两端桌面绘制的结果，不用于估算实窗性能。
