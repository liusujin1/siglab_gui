# VIanalysis 工况栏对照

Python/Qt 3.2.41（`2259c28`）和 Rust 各打开一份使用长中文文件名的
`sample.vna`，旁边放置含长行的 `readme.txt`。在 960×600 和 1366×768
核对正文折行、只读复制和收起后恢复三图宽度。Rust 回放同时检查展开后
三张实际绘图区位于首屏并保持等高。

1. 在 `native` 用 `cargo +1.77.2 test --locked --target x86_64-pc-windows-msvc -p vna-ui-egui --lib --no-run` 编译。
   将 Cargo 输出的测试程序路径设为 `VNA_README_TEST`，将格式 DLL 路径设为 `VNA_FORMATS_DLL`。
2. 把 `reference.py` 和 `inputs.jsonl` 复制到 Cargo 工作区以外的临时目录。
   运行 `rust-anything bridge <临时目录> reference.py`，用本目录 `port.rs` 替换桥的 `src/port.rs`。
3. 设置基线源码的 `PYTHONPATH`、`QT_QPA_PLATFORM=offscreen` 和 `VNA_REFERENCE_SAMPLE`。
   将基线 Python 的 `Scripts` 目录置于 `PATH` 开头。
4. 运行 `rust-anything record <生成 crate> --count 0 --inputs <临时目录>/inputs.jsonl`，
   与归档录制比较，然后运行 `build`、`diff` 和 `gate`。

`diff` 和 `gate` 均为 2/2。桥每次启动 Rust 测试进程来验证完整交互，耗时包含
进程和测试启动，不能用于比较绘制性能。
