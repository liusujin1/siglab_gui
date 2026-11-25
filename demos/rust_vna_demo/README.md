# Rust VNA 启动与绘图测试程序

这是独立的技术验证程序，版本 0.1.0，全部使用模拟数据，不访问 NI 或 USB 设备。
它不是正式软件的替代版本，也不包含完整的分析、文件读写和更新功能。

## 运行

- 64 位 Windows：双击 `RustVNADemo_x64.exe`。
- 32 位 Windows：双击 `RustVNADemo_x86.exe`；此程序也可在一般的 64 位 Windows 上测试。
- 每个 EXE 均可单独复制运行，不需要附带 Python、Qt、WebView 或额外的数据文件。
- 程序采用 Win32 原生控件和 GDI 绘图，不要求 OpenGL。
- 构建固定使用 Rust 1.77.2、静态 C 运行库及 Windows 6.1 子系统版本，
  以 Windows 7 SP1 为兼容性测试目标。尚需目标机器实测，不能代表全部 Win7 环境均已通过。

## 功能

- 四路连续模拟时域信号，采样率 4096 Hz。
- 2048 点 Hann 窗、去均值、单边 PSD；FFT 使用 RustFFT。
- `Pause / Start`：暂停或恢复。
- `Average PSD`：切换 PSD 累积平均；平均时，时域曲线和 PSD 均持续更新。
- `Reset average`：重新累计平均。
- `CH1` 至 `CH4`：显示或隐藏通道。
- `Frequency` 和 `Amplitude`：调整模拟信号，修改时会重置平均累计。
- 鼠标滚轮：调整时域纵轴；在绘图区双击：恢复纵轴。
- 底部显示主函数进入到首帧的时间、最近一帧 DSP 和绘图耗时、累计绘图次数。

## 比较共享盘与本地盘

1. 把此目录放到共享盘，运行 `measure-startup.bat`，拍照或记录命令窗口的结果。
2. 关闭程序，再启动一次，分别记录第一次和第二次结果。
3. 条件允许时，把同一套文件放到本地盘重复测试。
4. 在目标 Win7 电脑上重复运行。如果无法打开，拍下系统弹窗。
5. 启用平均、调整滑块、拖动窗口大小，观察是否卡顿或闪烁。

`measure-startup.bat` 测量从发起进程启动到窗口首帧就绪的近似耗时，包含程序加载阶段。
程序底部的 `first paint (after entry)` 只计算进入 Rust 主函数之后的部分，
不包含 Windows 从共享盘加载 EXE、系统扫描等时间，不能独立代表双击后的完整等待。
Windows/SMB 的缓存会影响结果；第一次测试也不一定是真正的冷启动。
计时脚本失败时仍可直接双击 EXE，用手表记录完整等待。

计时与运行报告保存在 `%TEMP%\RustVNADemo`。程序正常退出时刷新运行报告。
本机计时结果不能代替目标网络盘、目标 Win7 电脑的实测结果。

## 从源码构建

在有 Visual Studio C++ Build Tools 和 Rust 工具链的开发电脑上执行：

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\build-demo.ps1
```

脚本会运行 DSP 测试并构建 x64、x86 两份单文件 EXE。
本项目的工具链也可隔离安装在主仓库 `build\rust-demo-tools`；
脚本优先使用这个位置，不修改正式 Python 软件的打包或发布配置。
依赖版本由 `Cargo.lock` 锁定。测试程序没有实现真实采集，
因此其大小和速度不能直接推算完整迁移后的最终产品。
