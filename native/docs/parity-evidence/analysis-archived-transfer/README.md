# VIanalysis 存档传递率

Python/Qt 3.2.41（`2259c28`）和 Rust 打开同一份 `dsa/vna/sample.vna`。
在 960×600、1366×768 和 192 DPI 下，分别选择一个响应通道、参考加响应、
两个响应。每次记录曲线名称、频点数、第一个频点及幅值、横纵轴范围和实际绘制的
刻度。Rust 定向测试另外验证 CSV 为 200 行，第一行从 25 Hz 开始。

1. 按[主图坐标范围对照](../analysis-selected-axis/README.md)构建测试程序，
   设置 `VNA_AXIS_TEST`、`VNA_REFERENCE_SAMPLE` 及 Qt 参考环境。
2. 将 `reference.py` 和 `inputs.jsonl` 放入 Cargo 工作区之外的验证目录，
   运行 `rust-anything bridge <验证目录> reference.py`。将 `port.rs` 复制到生成 crate 的 `src`。
3. 执行 `rust-anything record <生成 crate> --count 0 --inputs <验证目录>/inputs.jsonl`，
   核对归档 `cases.jsonl`，再运行 `build`、`diff`、`gate`。

`diff` 和 `gate` 均为 6/6，宽窗参考加响应的影子对照也通过。桥接回放计时为
Qt 836 ms／次、Rust 411 ms／次，包含布局或测试进程启动。
