# VIanalysis 主图坐标范围

Python/Qt 3.2.41（`2259c28`）和 Rust 打开同一份 `dsa/vna/sample.vna`。
每个尺寸记录启动空图的横轴、选中第一通道后的 Time 和 PSD 横轴、选中前两通道并
切换到 Coherence 后的默认纵轴及执行「自动缩放」后的纵轴。PSD 横轴记录绘图坐标
`log10(Hz)`。范围以九位小数保留，避免格式化差异。

1. 按[空轴对照](../analysis-empty-axis/README.md)构建测试程序并设置参考环境。
   设 `VNA_AXIS_TEST` 指向 Rust 测试程序，并设 `QT_SCALE_FACTOR=2`。
2. 将 `reference.py` 和 `inputs.jsonl` 复制到 Cargo 工作区之外，运行
   `rust-anything bridge <验证目录> reference.py`。将 `port.rs` 复制到生成 crate 的 `src`。
3. 运行 `rust-anything record <生成 crate> --count 0 --inputs <验证目录>/inputs.jsonl`，
   对照归档的 `cases.jsonl`，然后执行 `build`、`diff` 和 `gate`。

`diff` 与 `gate` 均为 10/10。Rust 端通过正式 egui 绘制回放读出轴范围，
其中「自动缩放」实际回放了右键菜单的点击，窄窗的影子对照也通过。
桥接计时为 Qt 936 ms／次、Rust 356 ms／次，分别包含 Qt 布局和 Rust 测试进程启动，
不用于衡量应用绘图或启动性能。
