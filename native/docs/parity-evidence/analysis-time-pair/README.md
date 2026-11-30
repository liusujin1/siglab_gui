# VIanalysis 时域传递率

Python/Qt 3.2.41（`2259c28`）和 Rust 导入同一份 256 点、256 Hz 的纯时域 CSV。
先点响应再扩选参考，确认传递率仍按数据列表顺序使用第一路作为参考。
两尺寸回放比较曲线名称、全部 128 个正频率点的 dB 值和显示轴范围，保留六位小数。
Rust 定向测试另查 CSV 逐行一致及三图内绘图区等宽。

1. 按[空轴对照](../analysis-empty-axis/README.md)构建测试程序并设置 `VNA_AXIS_TEST`；
   `QT_QPA_PLATFORM=offscreen`，`QT_SCALE_FACTOR=2`。
2. 将本目录的 `reference.py` 和 `inputs.jsonl` 复制到 Cargo 工作区外的临时目录，
   运行 `rust-anything bridge <临时目录> reference.py`，复制 `port.rs` 到生成 crate 的 `src`。
3. 运行 `rust-anything record <生成 crate> --count 0 --inputs <临时目录>/inputs.jsonl`，
   再运行 `build`、`diff` 和 `gate`。

`diff` 和 `gate` 均为 2/2。首点 1 Hz 为 6.022534 dB，末点 128 Hz 为 6.030977 dB。
桥接计时约为 Qt 858 ms／次、Rust 172 ms／次，包含布局或测试进程启动。
