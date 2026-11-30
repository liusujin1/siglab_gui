# VIanalysis 清空后切换图窗类型

Python 3.2.41（`2259c28`）的 `DiagnosticMainWindow` 打开 `sample.vna`，
只选第一通道后清空图窗，将第一图从 Time 切为 CumPSD。三图画出 1、1、0 条曲线。
取消选中通道并清空后，将第一图切回 Time，三图仍为空。Rust 通过正式主图渲染、
egui 指针事件和后台请求调度重放，两个尺寸均使用 192 DPI。

1. 在 `native` 用 `cargo +1.77.2 test --locked --target x86_64-pc-windows-msvc -p vna-ui-egui --lib --no-run` 构建。把 Cargo 输出的测试程序绝对路径设为 `VNA_MAIN_TRACE_TEST`，并设置 `VNA_FORMATS_DLL` 为正式格式库路径。
2. 将本目录的 `reference.py` 和 `inputs.jsonl` 复制到独立临时目录，执行 `rust-anything bridge <验证目录> reference.py`。用本目录 `port.rs` 替换生成的 `src/port.rs`。
3. 设置 `PYTHONPATH` 为基线源码目录，`VNA_REFERENCE_SAMPLE` 为 `dsa/vna/sample.vna` 绝对路径，`QT_QPA_PLATFORM=offscreen`。将基线 Python 的 `Scripts` 放到 `PATH` 开头。
4. 执行 `rust-anything record <生成 crate> --count 0 --inputs <验证目录>/inputs.jsonl`。与归档录制比较，再执行 `diff` 和 `gate`。

两个尺寸的 `diff`、`gate` 均为 2/2。验证桥用于重放图窗行为。
