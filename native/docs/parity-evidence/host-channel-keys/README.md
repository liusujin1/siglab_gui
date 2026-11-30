# VIanalysis 上位机曲线列表键盘对照

Python 3.2.41（`2259c28`）原版 `VibrationAnalysisPage` 分别加载三组频响和三路
日志。在 Qt 列表依次执行末行选择、Shift+↑、Ctrl+↑、Ctrl+Space、Home、End
和 Ctrl+A。保存每步实际绘制的曲线顺序。egui 回放用鼠标先定位第三行，然后通过
同一组按键改变选区。频响曲线从当前图 CSV 表头读回，日志曲线从绘图结果读回。

1. 在 `native` 运行 `cargo +1.77.2 test --locked --target x86_64-pc-windows-msvc -p vna-ui-egui --lib host_channel_keys_update_the_selected_plot_like_qt`。
   将生成的 `vna_ui_egui-*.exe` 绝对路径设为 `VNA_HOST_FILE_WORKFLOW_TEST`。
2. 将 `reference.py` 和 `inputs.jsonl` 复制到独立临时目录，运行
   `rust-anything bridge <验证目录> reference.py`，用本目录 `port.rs` 替换生成的 `src/port.rs`。
3. 将基线虚拟环境的 `Scripts` 加到 `PATH`，基线源码设为 `PYTHONPATH`，
   并设置 `QT_QPA_PLATFORM=offscreen`。运行
   `rust-anything record <生成 crate> --count 0 --inputs <验证目录>/inputs.jsonl`，
   与归档的 `cases.jsonl` 比较，再运行 `rust-anything gate <生成 crate>`。
4. 设置 `VNA_HOST_FILE_WORKFLOW_WIDE=1` 时，正式 egui 测试使用 1366×768、192 DPI。

96 DPI 的正式 egui 定向测试通过，192 DPI 的 `rust-anything gate` 通过 2/2，
两组共对照 14 次绘图。上位机文件列表、导出和取消的独立门禁复跑通过 20/20。
