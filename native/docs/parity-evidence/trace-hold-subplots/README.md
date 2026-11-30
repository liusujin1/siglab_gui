# 减振器子图与保持曲线

Python 3.2.41（`2259c28`）与正式 egui 控件在 192 DPI 下分别使用 960×600
和 1366×768。以 IDE 时域数据为当前选区，把 HAC 的绘图模式预先设为「子图」，
在 IDE 页开启「保持曲线」，切到 HAC 后尝试点击保持，再切回 IDE 并重新开启。
依次读取保持状态，结果为 `true,false,false,true`。切到 HAC 时开关立即关闭，
即使当前选区没有 HAC 文件。切回 IDE 时开关重新可用。

1. 在 `native` 执行 `cargo +1.77.2 test --locked --target x86_64-pc-windows-msvc -p vna-ui-egui --lib trace_tab_switch_resets_hold -- --nocapture`，将生成的 `vna_ui_egui-*.exe` 绝对路径设为 `VNA_TRACE_HOLD_TEST`。
2. 将本目录的 `reference.py` 和 `inputs.jsonl` 复制到独立验证目录，执行 `rust-anything bridge <验证目录> reference.py`。用本目录的 `port.rs` 替换生成的 `src/port.rs`。
3. 将 `PYTHONPATH` 指向原版源码，设置 `QT_QPA_PLATFORM=offscreen` 和 `QT_SCALE_FACTOR=2`，将基线 Python 的 `Scripts` 放到 `PATH` 开头。
4. 执行 `rust-anything record <生成 crate> --count 0 --inputs <验证目录>/inputs.jsonl`，对照本目录的录制，再执行 `rust-anything build <生成 crate>`、`rust-anything diff <生成 crate>` 和 `rust-anything gate <生成 crate>`。
5. 执行 `rust-anything shadow <生成 crate>`，将 `shadow`、`python` 和验证目录加到 `PYTHONPATH`，设置 `RUST_ANYTHING_MODE=shadow`，分别调用 `reference_shadow.trace_hold(960, 600)` 和 `reference_shadow.trace_hold(1366, 768)`。

`diff` 和 `gate` 均为 2/2，影子对照两次零差异。Qt 用鼠标事件切页和点击，
Rust 用 egui 指针回放。结果覆盖保持状态和开关启禁用，原生文件对话框另外验收。
