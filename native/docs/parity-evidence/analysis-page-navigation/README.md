# VIanalysis 页面键盘切换

Python 3.2.41（`2259c28`）的 `DiagnosticMainWindow` 在左侧列表收到鼠标点击后，
使用方向键、Home 和 End 切换页面。到达首尾时保持当前页。
`reference.py` 记录当前行和实际可见页一致时的页索引。Rust 桥调用正式 `render_nav_rail`
的 egui 输入回归，观察序列为 `0,0,1,2,4,4,3,0`。

## 复跑

1. 在 `native` 运行 `cargo +1.77.2 test --locked --target x86_64-pc-windows-msvc -p vna-ui-egui --lib analysis_page_navigation_matches_qt`。
   把生成的 `vna_ui_egui-*.exe` 绝对路径设为 `VNA_ANALYSIS_NAVIGATION_TEST`。
2. 把 `reference.py` 和 `inputs.jsonl` 复制到独立验证目录，运行
   `rust-anything bridge <验证目录> reference.py`，将 `port.rs` 复制到生成 crate 的 `src`。
3. 把基线 `.venv/Scripts` 加到 `PATH`，将 `PYTHONPATH` 指向基线源码，设置
   `QT_QPA_PLATFORM=offscreen`。执行 `rust-anything record <生成 crate> --count 0 --inputs <验证目录>/inputs.jsonl`，
   比较 `cases.jsonl`，然后执行 `rust-anything gate <生成 crate>`。
4. 1366×768、192 DPI 的回放设置 `VNA_NAV_WIDE=1` 和 `QT_SCALE_FACTOR=2`，
   使用 `rust-anything shadow <生成 crate>` 生成对照模块，设置 `RUST_ANYTHING_MODE=shadow`，
   将生成的 `shadow` 目录与验证目录一起加到 `PYTHONPATH`，调用
   `reference_shadow.analysis_navigation` 重放 0 至 7。

本轮 `gate` 8/8，高 DPI 影子对照零差异。该记录覆盖页面切换与首尾边界。
