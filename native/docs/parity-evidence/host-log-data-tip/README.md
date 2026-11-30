# VIanalysis 上位机日志游标和数据标注

Python 基线为 3.2.41（`2259c28`），录制环境为 Python 3.14.4、PySide6 6.11.2
和 `QT_QPA_PLATFORM=offscreen`。参考脚本创建 `VibrationAnalysisPage`，调用原版的绘图、
曲线选择、标注放置、游标关闭及重新定位与拖动路径。Rust 侧发送 egui 鼠标事件，
读取正式日志图生成的文字，并核对重新开启时的 1.4 点纵线和 1.8 点十字。
20 条录制覆盖叠加、子图、两源同 X 不同时、缺失点、空时间及缩放。
拖动时和松开鼠标后的读数均经检查。

## 复跑

1. 从 `native` 运行 `cargo +1.77.2 test --locked --target x86_64-pc-windows-msvc -p vna-ui-egui --lib host_log_readouts_match_qt`。
   设置 `VNA_HOST_LOG_TIP_WIDE=1` 可切换到 1366×768、192 DPI。记录 Cargo 输出的
   测试程序绝对路径，设为 `VNA_HOST_LOG_TIP_TEST`。
2. 使用 rust-anything 2.1.0 和宿主 Rust 1.100.0。把 `reference.py` 和 `inputs.jsonl`
   复制到独立的验证目录，执行 `rust-anything bridge <验证目录> reference.py`。
   把 `port.rs` 复制到生成 crate 的 `src`。
3. 将基线 Python 环境加入 `PATH`，基线工作区设为 `PYTHONPATH`，设
   `QT_QPA_PLATFORM=offscreen`。运行 `rust-anything record <生成 crate> --count 0 --inputs <验证目录>/inputs.jsonl`。
   对照归档录制，再运行 `build`、`diff` 和 `gate`。2026 年 11 月 23 日均通过，20/20。
4. 运行 `rust-anything shadow <生成 crate>`。将生成的 `shadow` 目录加入 `PYTHONPATH`，
   设置 `QT_SCALE_FACTOR=2`、`VNA_HOST_LOG_TIP_WIDE=1` 和 `RUST_ANYTHING_MODE=shadow`，
   分别调用 `reference_shadow.host_log_cursor` 和 `reference_shadow.host_log_data_tip`
   重放 0 至 9。`stats` 为 20 次、零差异。

验证桥 `bench` 记录标注每次约 Python 34.4 ms、Rust 37.7 ms，游标每次约 Python
42.4 ms、Rust 43.0 ms。分别计入创建 Qt 窗体和启动 Rust 测试进程。
另运行 `cargo +1.77.2 test --locked --target x86_64-pc-windows-msvc -p vna-ui-egui --lib ordered_log_picking -- --nocapture`。
同一百万样本合成曲线的 16 次缩放取点，调试构建全量搜索约 1.77 s，有序搜索约 40 µs，
点坐标和索引逐项一致。现场长日志的端到端操作耗时另按 B5 串测。
