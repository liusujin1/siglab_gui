# VIanalysis 主图空轴

Python/Qt 3.2.41 打开 `sample.vna` 后不选通道。等首次布局稳定后，从
`VnaAxisItem.generateDrawSpecs` 记录实际绘制的纵轴文字。Rust 通过正式
主图布局测试读取渲染结果，并同时检查三图的实际绘图尺寸与轴线。

1. 按[工况栏对照](../analysis-readme/README.md)构建测试程序并设置参考环境。
   将测试程序路径设为 `VNA_AXIS_TEST`。
2. 在 Cargo 工作区外复制本目录的 `reference.py` 和 `inputs.jsonl`，
   执行 `rust-anything bridge <临时目录> reference.py`，用本目录 `port.rs`
   替换生成的 `src/port.rs`。
3. 执行 `rust-anything record <生成 crate> --count 0 --inputs <临时目录>/inputs.jsonl`，
   再运行 `build`、`diff` 和 `gate`。两个尺寸均为 2/2 中的通过用例。
