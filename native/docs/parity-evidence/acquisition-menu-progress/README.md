# PythonVNATest 平均进度对照

原版为 Python 3.2.41（`2259c28`）。录制使用 Python 3.14.4、PySide6 6.11.2
及 `QT_QPA_PLATFORM=offscreen`。脚本读取真实 Qt 进度条的可见性和文字，
通过原版槽函数提交状态。回放「设置」用菜单动作核对。Rust 侧重放 egui 顶栏并
读取实际绘制文字，采集宿主的状态变化另由 `acquisition_lifecycle` 验证。

`reference.py`、`inputs.jsonl`、`cases.jsonl` 分别保存原版操作、入参和已录结果。
`port.rs` 适配正式 Rust 工作区的 `acquisition_top_bar_matches_legacy_average_progress`
用例。适配器供验证使用，发行包运行时无需 Python。

## 复跑

1. 从 `native` 运行 `cargo +1.77.2 test --locked --target x86_64-pc-windows-msvc -p vna-ui-egui --lib acquisition_top_bar_matches_legacy_average_progress --no-run`。
   把 Cargo 输出的测试 EXE 绝对路径设为 `VNA_ACQUISITION_MENU_TEST`。
2. 使用 rust-anything 2.1.0。把这里的 `reference.py`、`inputs.jsonl` 复制到
   新的验证目录。执行 `rust-anything bridge <验证目录> reference.py`。
   把这里的 `port.rs` 复制到生成 crate 的 `src/port.rs`。若验证目录在 `native/target`
   内，在生成的 `Cargo.toml` 增加独立的 `[workspace]`。
3. 把基线 Python 环境加入 `PATH`，`PYTHONPATH` 指向基线工作区，设置
   `QT_QPA_PLATFORM=offscreen`。执行
   `rust-anything record <生成 crate> --count 0 --inputs <验证目录>/inputs.jsonl`，
   将录制结果与这里的 `cases.jsonl` 比较，再执行 `build`、`diff` 和 `gate`。
   2026 年 11 月 23 日用 Rust 1.100.0 构建验证桥，`diff` 和 `gate` 均为 13/13。
4. 执行 `rust-anything shadow <生成 crate>`。从生成目录的 `shadow` 导入
   `reference_shadow`，以 `RUST_ANYTHING_MODE=shadow` 重放 0 至 12，
   预期调用 13 次且差异为 0。`bench` 记录约 245 ms 对 63 ms 每次，包含
   创建 Qt 窗体或启动 Rust 测试进程的开销。
