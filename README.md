<p align="center">
  <img src="docs/assets/logo.svg" width="144" height="144" alt="Clash Linux 小猫 logo">
</p>

<h1 align="center">Clash Linux</h1>

<p align="center">在 Linux / SSH 终端管理订阅、节点与代理。</p>

<p align="center">
  <a href="#install">下载与安装</a> · <a href="#start">开始使用</a> · <a href="#help">常见问题</a>
</p>

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="docs/assets/terminal-demo.png">
  <img src="docs/assets/terminal-demo.gif" alt="输入 clash 打开工作台，查看订阅并选择节点，返回终端开启代理和查看状态">
</picture>

- **管理订阅**：保存多个订阅，更新内容，按需切换。
- **选择节点**时，列表随窗口大小排成 1 至 3 列。按 `/` 搜索，按 `t` 查看全部节点的测速进度，按 Enter 使用所选节点。
- **切换模式**时，可选规则、全局或直连。
- **开关代理**：在任意目录输入 `clash` 打开工作台，用 `clash on` 开启当前终端代理。
- **查看状态**：检查核心和当前终端代理，查看连接诊断与实时日志。

<a id="install"></a>

## 下载与安装

当前版本 **0.8.1** 支持 Linux x86_64 / amd64，需要 glibc 和 libgcc。一键安装通过项目下载站获取管理程序和 Mihomo 核心，首次安装无需访问 GitHub，也无需 sudo、Python、Rust 或 Node.js。

### 一键安装

```bash
curl -fsS https://sub.lzt23.com/clash/install.sh | bash
```

按回车接受默认目录 `~/.local/share/clash-linux-rust`，或输入其他路径。安装完成后，在当前终端执行安装器显示的 `source` 命令，再输入 `clash`。新开的 Bash / Zsh 终端会自动加载。

指定安装目录

```bash
curl -fsS https://sub.lzt23.com/clash/install.sh | bash -s -- --prefix "$HOME/apps/clash-linux"
```

升级时选择原安装目录，已有订阅、配置和核心会保留。使用 `--yes` 可接受默认目录。自定义镜像与本地安装见[安装说明](rust/README.md#一键安装)。

### 直接下载

| Linux x86_64 | 项目下载站 | 校验 |
| --- | --- | --- |
| 完整包，含 Mihomo v1.19.29 | [下载完整包](https://sub.lzt23.com/clash/rust-v0.8.1/clash-linux-rust-x86_64-unknown-linux-gnu-offline.tar.gz) | [SHA-256](https://sub.lzt23.com/clash/rust-v0.8.1/clash-linux-rust-x86_64-unknown-linux-gnu-offline.tar.gz.sha256) |
| 精简包，需另备或下载核心 | [下载精简包](https://sub.lzt23.com/clash/rust-v0.8.1/clash-linux-rust-x86_64-unknown-linux-gnu.tar.gz) | [SHA-256](https://sub.lzt23.com/clash/rust-v0.8.1/clash-linux-rust-x86_64-unknown-linux-gnu.tar.gz.sha256) |

[全部校验值](https://sub.lzt23.com/clash/rust-v0.8.1/SHA256SUMS) · [GitHub Releases 备用下载](https://github.com/lzt2323/clash/releases/tag/rust-v0.8.1)

### 离线安装（完整包）

完整包名称带 `-offline`，包含管理程序、Mihomo 核心和许可证。将压缩包与 `.sha256` 文件复制到目标机器后，校验、解压并安装，全程无需联网：

```bash
sha256sum -c clash-linux-rust-x86_64-unknown-linux-gnu-offline.tar.gz.sha256
mkdir -p clash-linux-package
tar -xzf clash-linux-rust-x86_64-unknown-linux-gnu-offline.tar.gz -C clash-linux-package
cd clash-linux-package
./clash self-install --prefix "$HOME/.local/share/clash-linux-rust"
source "$HOME/.local/share/clash-linux-rust/env.sh"
```

包内核心缺失或损坏会停止安装，不会回退联网下载。安装目录可通过 `--prefix` 修改；离线安装不包含订阅内容，之后添加远程订阅仍需网络。

精简包不包含核心，首次安装仍需下载核心或显式提供本地核心，见[安装说明](rust/README.md#安装与运行)。

<a id="start"></a>

## 开始使用

### 添加订阅并开启代理

![三步完成首次使用：添加订阅、保存名称和地址、开启终端代理](docs/assets/first-use.svg)

1. 输入 `clash` 打开工作台，按 **3** 进入订阅页，再按 **a** 添加。
2. 填写订阅名称，按 **Enter**；粘贴 Clash / Mihomo 订阅链接或一键导入地址，再按 **Enter**。地址输入会隐藏，首个订阅自动使用。
3. 按 **1** 进入节点页，使用 **↑ / ↓** 选择节点，按 **Enter** 应用；也可以保留“自动选择”。
4. 按 **q** 返回终端，执行 `clash on`，再执行 `clash status`。

看到“核心：运行中”和“当前终端代理：已开启”，即完成首次配置。新开的 Bash / Zsh 终端可在任意目录输入 `clash`；每个 SSH 会话需要单独执行 `clash on`。

[打开 HTML 分步指南](docs/guide.html)：在本地浏览器打开此文件，可逐步查看首次配置的按键和界面变化。

### 常用 CLI 命令

| 命令 | 用途 |
| --- | --- |
| `clash` | 打开终端工作台 |
| `clash on` | 启动核心，并开启当前终端代理 |
| `clash off` | 关闭当前终端代理，核心继续运行 |
| `clash uninstall --purge` | 卸载并清理配置文件 |
| `clash status` | 查看核心、代理、订阅和节点状态 |
| `clash start` | 只启动核心，不修改当前终端代理 |
| `clash stop` | 停止核心，并清除当前终端代理 |
| `clash restart` | 重启核心 |
| `clash doctor` | 检查连接并查看诊断结果 |
| `clash logs --follow` | 持续查看核心日志，按 Ctrl+C 结束查看 |
| `clash menu --plain` | 使用数字文本菜单 |
| `clash app-version` | 查看管理程序版本 |
| `clash help` | 查看完整命令帮助 |

`clash on / off` 只影响当前终端；停止或重启核心会影响所有使用该核心的终端。订阅自动更新、配置备份等进阶操作见[完整使用说明](rust/README.md)。

<a id="help"></a>

## 常见问题

**关闭代理和停止核心有什么区别？**

`clash off` 清除当前终端的代理变量，核心继续运行；`clash stop` 停止核心，会影响其他正在使用它的终端。

**为什么添加订阅后，终端仍没有使用代理？**

添加订阅、选择节点只会保存配置。按 `q` 返回终端后执行 `clash on`；如果提示找不到命令，先按安装输出执行一次 `source`。

**只剩一个订阅时能删除吗？**

可以。在订阅页按 `d` 并确认。最后一项删除时会停止核心，之后可重新添加；当前终端若已开代理，请执行 `clash off`。

**如何升级并保留配置？**

Rust 安装可使用 `clash upgrade --archive FILE --sha256 HASH` 离线升级，保留订阅、配置与核心。旧 Python 安装需显式导入数据，不能直接覆盖。[升级与回滚说明](rust/README.md#管理程序升级)。

**支持 macOS、Windows、ARM64 或 Alpine 吗？**

当前提供并验证的是 Linux x86_64 glibc 版本。其他平台尚未提供经过实机验证的安装包。

更多操作运行 `clash help`，或阅读[完整使用说明](rust/README.md)。参与开发请看[开发与验证](rust/README.md#开发与验证)。

许可证：[GPL-3.0-only](LICENSE)。代理核心使用 [Mihomo](https://github.com/MetaCubeX/mihomo)，完整包随附核心与原始许可证。
