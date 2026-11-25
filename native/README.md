# PythonVNA Rust 原生预览

版本：0.1.0；功能参考基线：PythonVNA 3.2.41。

这是重构的首批公共底座预览，不具备 Python 正式版的全部功能。
NI、世敖 USB、TCP 真机采集尚未接入；不要用本预览替代正式采集。
本目录与 Python 正式发布目录、更新通道相互独立。

## 运行

- `PythonVNATest.exe`：四通道模拟瞬时、线性平均、停止、原始快照保存和载入。
- `VIanalysis.exe`：载入模拟示例或本预览保存的原始 CSV 快照，显示时域和 PSD。
- 两个程序共用 Rust 源码，各自静态链接；可直接从共享盘启动，无本地程序缓存。
- 原生 Win32 控件和 GDI 绘图；运行不需要 Python、Qt、WebView、OpenGL 或 7-Zip。
- 每个 EXE 内置自己的图标和预览版本信息。
- 实时曲线只在有效帧到达时更新。通道勾选、窗口缩放和纵轴缩放不改原始数据。
- 鼠标滚轮调整时域纵轴，双击或“自动范围”恢复。
- “保存快照”只保存最后一帧原始电压，不代表连续记录，不覆盖同名文件。
- 只显示前四个通道；导入、算法、保存保留快照内全部通道。

两个程序的计算都在原生 Rust 内完成，不会启动隐藏的 Python。
采集软件使用自身的 `--acquisition-host` 后台模式模拟采集，
UI、采集宿主和算法处理线程相互隔离。

## 兼容性与现场检查

- 构建固定为 Rust 1.77.2、x64、静态 CRT、Windows 6.1 子系统。
- 先前 demo 已由用户在 Win7 验证；本次新增依赖和程序仍须在目标 Win7 SP1 x64 上重新验证。
- `check-drivers.bat`：检查本机 x64 NI-DAQmx、libusb-win32 DLL 及必要导出符号，
  不打开、配置或采集设备。驱动存在不代表通过真机验收。
- `measure-startup.bat`：默认启动采集软件五次，输出近似外部启动耗时和 P95。
  测试分析软件：`measure-startup.bat -Product VIanalysis -Runs 10`。
- 请分别在目标本地盘和共享盘运行计时；不把当前开发电脑的数据当作 Win7/网络盘结果。
- 运行报告位于 `%TEMP%\PythonVNA-native`。启动计时含系统加载和报告写入，
  程序报告里的 `first_paint_after_entry_ms` 只计算进入 Rust 后的时间。
- 无历史 MAT/VNA、NPZ、HDF5、Excel、模态会话兼容性承诺；当前 CSV 是有明确头部的预览交换格式。

## 构建

在仓库根目录运行 `build_native_preview.bat`，
或执行 `powershell -NoProfile -ExecutionPolicy Bypass -File scripts\build_native_preview.ps1`。

默认先跑 Rust 测试，再生成：

```text
dist/PythonVNA_Native_Preview_v0.1.0/
  PythonVNATest.exe
  VIanalysis.exe
  preview-build.json
  THIRD_PARTY_NOTICES.txt
  ...
dist/PythonVNA_Native_Preview_v0.1.0.zip
dist/PythonVNA_Native_Preview_v0.1.0.7z  (构建电脑安装 7-Zip 时)
```

构建需要 Windows C++ Build Tools、Windows SDK 和 Rust 1.77.2。
优先使用仓库已有 `build/rust-demo-tools` 中的隔离工具链。
`Cargo.lock` 必须提交，构建使用 `--locked`，不自动升级依赖。

Python 只参与开发阶段的参考数据导出：

```powershell
.\.venv\Scripts\python.exe native\tools\export_reference.py --inventory
```

日常 Rust 构建和测试使用已保存的 golden 数据，不要求 Python 环境。
可在开发电脑执行 `native/tools/smoke-preview.ps1 -PreviewDirectory <预览目录>`，
自动检查独立宿主、快照导出/导入、960×600 与 1366×768 窗口创建和正常退出；
该检查不代替截图或实际鼠标操作验收。
现有 `publish_vna_suite_update.bat` 继续构建 Python 正式版，
本预览构建脚本不向正式更新服务发布任何内容。

## 后续实施

完整范围、代码对应关系和验收状态见源码中的：

- `native/docs/migration-plan.md`
- `native/docs/feature-matrix.csv`
- `native/docs/acceptance.md`
- `native/docs/format-abi.md`

当前完成部分 A/B 的基础设施和模拟快照闭环。
阶段 A 的 NI/USB 真机最小采集、停止，以及 Win7 MAT/HDF5 验证尚未完成，
因此没有把阶段 A 或 B 标为验收完成。
