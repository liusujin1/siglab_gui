# VNA Native 局域网更新部署说明

面向 Windows Server 2019 内网更新服务器（支持直接复用已有的 `C:\PythonVNAUpdate` IIS 站点 `PythonVNA-LAN-Update`）。
Rust 正式版使用独立的 `/vna-rust/` 子路径（`http://172.17.160.21:8095/vna-rust/manifest.json`）与 `history-vna-rust` 历史目录，与原 Python 版 `/pythonvna/` 完全隔离、互不影响。

## 1. 服务器导入新版（日常操作）
将 `LAN_VNA_v版本号_delivery.7z` 解压到内网服务器同一文件夹，双击 **`deploy_to_server.bat`** 并确认管理员权限：
- 校验 `package` 目录中的四个程序文件，在服务器临时目录生成现有更新器使用的 ZIP；
- 自动识别本机已部署的 IIS 更新站点（`C:\PythonVNAUpdate`）；
- 自动将包发布到 `public\vna-rust\` 并原子切换 `public\vna-rust\manifest.json`；
- 自动验证 `http://<服务器IP>:<端口>/vna-rust/manifest.json`；
- 退出码 `0` 表示磁盘发布与 HTTP 验证均成功；退出码 `2` 表示磁盘发布成功但 HTTP 校验失败。

## 2. 内网客户端安装与后续在线更新
- 首次分发可使用部署包 `package` 目录中的四个程序文件，或用 `-IncludeClient` 生成独立的 `VNA_Native_v版本号_LAN.7z`。复制到本机独立目录后运行 `VNATest.exe` 或 `VIanalysis.exe`。默认更新地址 `http://172.17.160.21:8095/vna-rust/manifest.json` 已编入程序。
- 后续服务器部署新版后，客户端点击软件内「检查更新」即可自动更新；内网更新包已剔除 `update_config.json`，更新后自动保留内网更新地址。
- 如需手动修改客户端更新地址，运行 `tools\configure_client.bat`。

## 3. 全新服务器首次部署
如在一台尚未安装更新服务的 Windows Server 2019 上部署，以管理员身份运行 `tools\install_server.bat` 配置固定 IP、网段与端口，再双击 `deploy_to_server.bat` 导入版本。

## 4. 生成内网部署包

公网稳定版和内网部署包一起交付时，使用 `native\scripts\release-native.ps1 -Publish`。已有内网程序目录时，可单独生成部署包：

```powershell
.\native\scripts\build-lan-release.ps1 -ReleasePath 'C:\BuildCache\dist\vna\release-v0.1.19\lan\VNA_Native_v0.1.19' -OutputDirectory 'C:\BuildCache\dist\vna\lan-repack'
```
