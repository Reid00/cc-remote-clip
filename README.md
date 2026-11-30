# cc-remote-clip

**在 Mac 上复制截图，在普通 SSH 会话里的 Claude Code 按 `Ctrl+V`。** 无需手动 `scp`，不需要改 Ghostty 配置或安装终端插件，远端也不用安装本项目。适用于把 `Ctrl+V` 发给终端程序的 macOS 终端，例如 Terminal.app、iTerm2、Ghostty 和 VS Code 的**本地集成终端**。

## 使用：只启动本机服务

```sh
cc-remote-clip         # 在 Mac 上启动并保持运行；等价于 cc-remote-clip serve
```

**首次启动后新开一个本地终端**，再照常操作：

```sh
ssh dev               # 这里仍然输入 ssh，不用换成工具自己的启动命令
# 已在远端
cd my-project
claude
```

正常接入时，登录前会看到 `[cc-remote-clip] 本次 ssh 已接入`。如果没有看到，请在**本地而非远端**的新终端运行 `cc-remote-clip doctor dev`：服务、shell 接入和目标配置都应可用。服务启动之前已经建立的 SSH 无法补接；要退出并重新 `ssh`。

复制图片（或在 Mac 用 `Control+Shift+Command+4` 截图到剪贴板），回到 Claude 输入框，按 **Control+V**。看到 `[Image #1]` 后再写问题、按回车。普通文本继续使用终端原来的粘贴方式，通常是 `Command+V`。

`serve` 自动为本用户的**交互式 zsh、bash、fish** 接入 `ssh` 函数。它不替换 `/usr/bin/ssh`，不修改终端模拟器，不在新机器上部署服务，不用为每个 SSH 别名单独配置。已经打开的 shell 需要重新加载启动文件，已经连上的 SSH 需要重新登录；工具不能事后接管它们。`Ctrl+C` 停止服务后，新登录直接执行原生 SSH。

**Ghostty 用户不用关闭 `ssh-env` / `ssh-terminfo`。** Ghostty 1.4 的内置 `ssh` 会在第一个提示符出现时接管命令，再由 `ghostty +ssh` 调用外部 SSH。本工具让它选中专用后端而不是绕过图片通道，保留 Ghostty 原有的功能。不需要改 Ghostty 或手动重绑 `Ctrl+V`。升级后运行一次 `cc-remote-clip` 并新开本地窗口；`doctor dev` 在这种窗口中还会显示 `Ghostty +ssh 的后端：已接入`。只见服务“就绪”而登录前没有“本次 ssh 已接入”，**不代表这个登录能传图**。

## 工作原理

入口从窗口移到了**每次交互 SSH 登录**。服务在线且调用是普通登录时，Mac 上的包装层通过 PTY 转发输入输出，启动真正的 OpenSSH，为这次登录分配私有控制 socket。每个终端、每次登录各自绑定，即使两个窗口连接同一个 `dev`，也不会根据窗口标题或当前桌面焦点猜目标。

按 `Ctrl+V` 后，先核对本 PTY、前台 SSH PID 和已认证主连接，再取 Mac 剪贴板的图片。通过原连接的辅助会话将 PNG 写入远端私有临时文件，再把路径作为一次终端粘贴送回**原会话**。不会自动回车，不会把二进制或 Base64 打到输入框。图片目录权限 `0700`、文件 `0600`，通常约两分钟后清理；不负责清理 Claude 自己的会话记录。[架构与安全边界](docs/architecture.md)

## 与 cc-clip 的区别

对比的是 [cc-clip 的 macOS → Linux Claude Code 模式](https://github.com/ShunmeiCho/cc-clip/tree/c7e25a177ca1b59169e26aef9e2a90b80b15a86b)。

| | cc-remote-clip（本项目） | cc-clip |
| --- | --- | --- |
| 由谁发起 | 本机 SSH 包装层收到目标会话的快捷键，主动上传图片 | 远端 `xclip` / `wl-paste` 适配器响应 Claude 的剪贴板读取请求 |
| Claude 怎样取得图片 | 通过该会话中粘入的远端临时文件路径 | 通过反向转发请求 Mac 服务，适配器将图像字节写到 stdout |
| 部署 | 仅 Mac；需要能透传按键的本地交互 shell | Mac 服务 + 每个受信任远端的适配器、PATH 和凭据 + SSH 反向转发 |

## 安装

**当前工作树（0.2.0，新接入方案）：**

```sh
cargo install --locked --path . --force
```

**已发布版本：** [GitHub Releases](https://github.com/Reid00/cc-remote-clip/releases) 同时提供 Apple Silicon 和 Intel 版本。**如果最新发布标签仍是 `v0.1.0`，下面的安装途径得到的是旧的 Ghostty 版，并非上述 shell 接入方案。** 当前工作树的修改不自动发布到 GitHub 或 crates.io。

```sh
# Cargo，从已发布的 Git 标签编译（不用克隆仓库）
cargo install --locked --git https://github.com/Reid00/cc-remote-clip.git --tag v0.1.0 cc-remote-clip

# curl，安装最新公开 Release，校验 SHA-256 后写入 ~/.local/bin；不需要 sudo 或 Cargo
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/Reid00/cc-remote-clip/releases/latest/download/install.sh | sh
```

只有运行 `serve` 才安装接入，不是 `cargo install` 或 curl 脚本本身。使用 `cc-remote-clip --version` 检查实际二进制。

## 范围与排查

- **支持的是普通、新建的交互式 `/usr/bin/ssh` 登录**，例如 `ssh dev`、`ssh -p 2222 user@host`、`ssh -J jump dev`。支持的 shell、终端透传按键以及远端允许至少两个 SSH session 通道，三者都需要。**不等于所有 Claude 窗口**：从 A 再 `ssh B`、VS Code Remote-SSH 扩展、mosh 或容器内不同文件系统不在此方案范围。请在 Claude 输入框中按键；工具不能判断远端当前应用是否 Claude。
- **不改变已有 SSH 用途。** 非交互命令、管道、端口转发专用调用、`ssh -G`、`ssh -T`、显式控制 socket 或已有共享主连接配置走原生 SSH；`scp`、`sftp` 不接入。已有自定义 `ssh` 别名、函数或非系统客户端不会被强行覆盖；`/usr/bin/ssh` 可显式绕开。
- **诊断：** 在新开的**本地 shell**里运行 `cc-remote-clip doctor dev` 和 `type ssh`。服务就绪以用户目录中的内核文件锁为准，不再依赖长期留在 `/tmp` 下的服务 socket；新登录会按需重建私有会话目录。服务须在线，shell 须已加载本工具的函数。终端或编辑器如果截走 `Ctrl+V`，服务收不到它；系统级快捷键不能被后台服务绕过。
- **回滚：** 停止服务后运行 `cc-remote-clip uninstall-hooks`，新开终端即恢复原状。只移除可识别的本工具接入块。升级时会尝试退役 v0.1 自己安装且未被修改的快速操作/SSH 片段，不恢复整份 SSH 备份，不覆盖用户自定义配置。若你曾**自行**在 Ghostty 写入 `command = ... relay`，可以自行移除；新方案不会编辑 Ghostty 的配置文件。
