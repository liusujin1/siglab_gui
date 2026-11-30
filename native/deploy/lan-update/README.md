# VNA Native 局域网更新部署说明

面向 Windows Server 2019 内网更新服务器（支持直接复用已有的 `C:\PythonVNAUpdate` IIS 站点 `PythonVNA-LAN-Update`）。
Rust 正式版使用独立的 `/vna-rust/` 子路径（`http://172.17.160.21:8095/vna-rust/manifest.json`）与 `history-vna-rust` 历史目录，与原 Python 版 `/pythonvna/` 完全隔离、互不影响。

## 1. 服务器导入新版（日常操作）
将 `LAN_VNA_v版本号_delivery` 中的全部文件（通常仅 1 个分片 `LAN_VNA_v版本号.zip.part00001` + `deploy_to_server.bat`，单文件均严格小于 49 MB）带入内网服务器同一文件夹，双击 **`deploy_to_server.bat`** 并确认管理员权限：
- 自动校验分片 SHA-256、流式合并并解包到临时目录；
- 自动识别本机已部署的 IIS 更新站点（`C:\PythonVNAUpdate`）；
- 自动将包发布到 `public\vna-rust\` 并原子切换 `public\vna-rust\manifest.json`；
- 自动验证 `http://<服务器IP>:<端口>/vna-rust/manifest.json`；
- 退出码 `0` 表示磁盘发布与 HTTP 验证均成功；退出码 `2` 表示磁盘发布成功但 HTTP 校验失败。

## 2. 内网客户端安装与后续在线更新
- 首次分发使用 `VNA_Native_v版本号_LAN.7z`。解压到本机独立目录后直接运行 `VNATest.exe` 或 `VIanalysis.exe`。客户端包包含四个程序文件，默认更新地址 `http://172.17.160.21:8095/vna-rust/manifest.json` 已编入程序。
- 后续服务器部署新版后，客户端点击软件内「检查更新」即可自动更新；内网更新包已剔除 `update_config.json`，更新后自动保留内网更新地址。
- 如需手动修改客户端更新地址，先执行 `deploy_to_server.bat --extract-only` 解出 `tools`，再运行 `tools\configure_client.bat`。

## 3. 全新服务器首次部署
如在一台尚未安装更新服务的 Windows Server 2019 上部署，先运行 `deploy_to_server.bat --extract-only` 解出 `tools`，以管理员身份运行 `tools\install_server.bat` 配置固定 IP、网段与端口，再双击 `deploy_to_server.bat` 导入版本。

## 4. 生成内网部署包

在 Rust 工作树内构建。将示例中的版本号换成 `native\Cargo.toml` 中的版本，并为每次发行选用新的版本号和输出目录。

```powershell
$release = 'C:\BuildCache\dist\vna\lan-0.1.2\VNA_Native_v0.1.2'
$url = 'http://172.17.160.21:8095/vna-rust/manifest.json'
.\native\scripts\build-preview.ps1 -OutputDirectory $release -UpdateManifestUrl $url
.\native\scripts\build-lan-release.ps1 -ReleasePath $release -LanManifestUrl $url
```
