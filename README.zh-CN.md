# cc-remote-clip

[English](README.md) · 简体中文

在 Mac 上复制图片，在远端 Claude Code 输入框按 **Ctrl+V**。本机启动一次服务，之后照常 `ssh dev`，不用手动传文件，也不用给每台开发机安装工具。

适用于 macOS 上使用系统 OpenSSH 的交互式 zsh、bash 和 fish。终端需要能把 `Ctrl+V` 交给程序；不需要安装终端插件或修改 Ghostty 配置。

## 安装

任选一种方式，**在 Mac 上执行**，不用登录远端。

**已有 Cargo**：从 crates.io 安装最新发布版，无需指定版本号：

```sh
cargo install --locked cc-remote-clip
```

**不装 Rust 或 Cargo**：直接使用[最新 GitHub Release](https://github.com/Reid00/cc-remote-clip/releases/latest) 的预编译二进制：

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/Reid00/cc-remote-clip/releases/latest/download/install.sh | sh
```

脚本会为你的 Mac 选择 Apple Silicon 或 Intel 版本，校验 SHA-256 后安装到 `~/.local/bin`，不需要 `sudo`。如果这个目录不在 `PATH` 中，请把它加入 `PATH`。

安装后用 `cc-remote-clip --version` 确认版本。

<details>
<summary>从 Git 分支或标签安装</summary>

要试用 `main` 上尚未发布的改动，无需先克隆仓库：

```sh
cargo install --locked --git https://github.com/Reid00/cc-remote-clip.git --branch main cc-remote-clip
```

要从源码安装某个固定版本，把 `--branch main` 换成 `--tag <标签>`，标签可在 [GitHub Releases](https://github.com/Reid00/cc-remote-clip/releases) 查看。

</details>

## 使用

1. **在 Mac 上**运行 `cc-remote-clip start`，或直接运行 `cc-remote-clip`。首次启动会为当前用户的交互式 shell 安装 SSH 接入；后台服务就绪后就会返回提示符，可以关闭这个终端。它不会替你登录远端，也不会设置登录自启。
2. **新开一个本地终端**，照常连接，例如 `ssh dev`（把 `dev` 换成你的主机名）。登录前应看到 **`[cc-remote-clip] Image paste enabled for this SSH session.`**。已有 SSH 会话不能补接，需要重新登录。
3. **在远端**进入项目目录，手动运行 `claude`。在 Mac 复制图片，或按 `Control+Shift+Command+4` 截图到剪贴板，然后回到 Claude Code 输入框按 **Ctrl+V**。看到 `[Image #1]` 后再输入问题、按回车发送。

需要跳板机时，可用 `ssh -J jump dev` 直达目标主机。普通文字仍用终端原有的粘贴快捷键（macOS 通常是 `Command+V`）。

## 工作原理

工具绑定的是**按下 Ctrl+V 的那次 SSH 登录**，而不是后来获得焦点的窗口。按下粘贴键后，本机先确认终端的前台进程和已认证的 SSH 主连接，再读取剪贴板。

- **辅助通道传图片**：复用同一连接，把 PNG 写入目标机的私有临时文件（目录权限 `0700`，文件权限 `0600`），正常情况下约两分钟后清理。只复制图片不会触发上传。
- **原交互通道传路径**：核对原连接仍有效后，把远端路径粘贴到原终端。Claude Code 从该路径读取图片；工具不自动按回车。

[架构、时序与安全边界](docs/architecture.zh-CN.md) · [发布说明](docs/releasing.zh-CN.md)

## 没有出现图片？

先看**这次登录**有没有出现 `Image paste enabled for this SSH session.`。启动时看到 `cc-remote-clip is running in the background.` 只表示本机服务已启动，不能证明某次 SSH 登录已接入。在**新的本地 shell**（不是远端）运行：

```sh
cc-remote-clip doctor dev
```

把 `dev` 换成你的 SSH 主机名。

- **没有接入提示**：检查服务是否在线、当前 shell 是否加载接入、目标 SSH 配置是否支持普通交互登录。Ghostty 1.4 启用 `ssh-env` 或 `ssh-terminfo` 时，`doctor` 还应显示 `Ghostty +ssh backend: enabled`。无需关闭这些功能。已有的自定义 `ssh` 别名、客户端或共享连接配置不会被强行替换。
- **已接入但没有附件**：确认复制的是图像而非网址，终端没有截走 `Ctrl+V`，远端 `/tmp` 可写，且 SSH 服务允许同一连接打开第二个会话通道（`MaxSessions` 至少为 2）。输入和输出图片上限为 32 MiB，最多 4000 万像素。
- **注意目标主机**：从 `ssh A` 再手动 `ssh B` 时，Mac 只能确认连接到了 A。请改用 `ssh -J A B` 直达 B。VS Code 的本地集成终端可以运行普通 `ssh`；Remote-SSH 扩展和 mosh 不走此路径。

只想查看本机服务状态时，在 Mac 上运行 `cc-remote-clip status`。服务就绪时退出码为 `0`，否则为 `1`；与 `doctor` 不同，它不检查 shell 接入或 SSH 配置。`cc-remote-clip stop` 可以停止服务，不会断开 SSH 会话。

## 卸载

**在 Mac 本机**运行以下命令，不要在远端主机上执行：

```sh
cc-remote-clip uninstall
```

该命令会停止后台服务、移除由它管理的 shell 接入，并卸载你调用的这份程序。你自己的 shell 配置会保留，已有 SSH 会话也不会断开。

- **通过 Cargo 安装：** 卸载命令会针对对应的安装目录调用 `cargo uninstall`，请确保 `PATH` 中有 `cargo`。
- **通过预编译二进制安装：** 默认目录 `~/.local/bin` 会被自动识别。如果安装到了其他目录，请在运行卸载命令时将 `CC_REMOTE_CLIP_INSTALL_DIR` 设为该目录的绝对路径。

如果想**保留程序**、只移除 shell 接入，请改用以下命令：

```sh
cc-remote-clip stop
cc-remote-clip uninstall-hooks
```

无论选择哪种方式，完成后都请新开一个本地终端，让 shell 加载更新后的配置。
