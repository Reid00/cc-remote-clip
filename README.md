# cc-remote-clip

在 Mac 上复制图片，在远端 Claude Code 输入框按 **Ctrl+V**。本机启动一次服务，之后照常 `ssh dev`，不用手动传文件，也不用给每台开发机安装工具。

适用于 macOS 上使用系统 OpenSSH 的交互式 zsh、bash 和 fish。终端需要能把 `Ctrl+V` 交给程序；不需要安装终端插件或修改 Ghostty 配置。

## 安装

**Cargo（crates.io）**：`0.2.2` 发布后，可在 Mac 上直接安装最新发布版：

```sh
cargo install --locked --registry crates-io cc-remote-clip
```

**Cargo（从 GitHub 编译）**：也可以指定 Git 标签，不需要先 `git clone`。例如，安装固定版本 `v0.2.1`：

```sh
cargo install --locked --git https://github.com/Reid00/cc-remote-clip.git --tag v0.2.1 --force cc-remote-clip
```

如果想试用**最新合并到 `main` 的代码**，而不是固定版本，改用：

```sh
cargo install --locked --git https://github.com/Reid00/cc-remote-clip.git --branch main --force cc-remote-clip
```

**curl（已发布版本）**：从 [GitHub Releases](https://github.com/Reid00/cc-remote-clip/releases) 下载适合 Apple Silicon 或 Intel Mac 的二进制，校验 SHA-256 后安装到 `~/.local/bin`，无需 sudo 或 Cargo：

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/Reid00/cc-remote-clip/releases/latest/download/install.sh | sh
```

任选一种方式，安装后用 `cc-remote-clip --version` 确认版本。只有 `--branch main` 安装的是开发版；crates.io 和 curl 安装的都是发布版。

## 使用

1. **在 Mac 上**运行 `cc-remote-clip`（等同于 `cc-remote-clip serve`），并保持服务运行。首次启动会为当前用户的交互式 shell 安装 SSH 接入，不会替你登录远端。
2. **新开一个本地终端**，输入平时使用的命令，例如 `ssh dev`。登录前应看到 **`[cc-remote-clip] 本次 ssh 已接入`**。已有 SSH 会话不能补接，需要重新登录。
3. **在远端**进入项目目录，手动运行 `claude`。在 Mac 复制图片，或按 `Control+Shift+Command+4` 截图到剪贴板，然后回到 Claude 输入框按 **Control+V**。看到 `[Image #1]` 后再输入问题、按回车发送。

`ssh server1`、`ssh server2` 或 `ssh -J jump dev` 用法相同，不需要 `cc-remote-clip dev`。普通文字仍用终端原有的粘贴快捷键（macOS 通常是 `Command+V`）。

## 工作原理

工具绑定的是**一次 SSH 登录**，而不是当前有焦点的窗口。按图片粘贴键时，本机先确认这个终端的前台进程和已认证的 SSH 主连接，再读取剪贴板。随后分两条通道完成粘贴：

- **辅助通道传图片**：复用同一连接，把 PNG 写入目标机的私有临时文件。工具只在按下粘贴键且确认有图像时传图，不会在复制时后台同步。远端目录权限为 `0700`，文件为 `0600`，正常情况下约两分钟后清理。
- **原交互通道传路径**：核对原连接仍有效后，把远端路径作为一次粘贴送回原终端。Claude Code 从该路径读取图片；工具不自动按回车。切到另一个窗口不会改变本次图片的目标。

[架构、时序与安全边界](docs/architecture.md) · [发布说明](docs/releasing.md)

## 没有出现图片？

先看**这次登录**有没有出现「本次 ssh 已接入」。服务窗口显示「就绪」只能说明服务启动了，不能证明另一个终端的登录已经接入。在**新的本地 shell**（不是远端）运行：

```sh
cc-remote-clip doctor dev
```

- **没有接入提示**：检查服务是否在线、当前 shell 是否加载接入、目标 SSH 配置是否支持普通交互登录。Ghostty 1.4 启用 `ssh-env` 或 `ssh-terminfo` 时，还应看到 `Ghostty +ssh 的后端：已接入`。无需关闭这些功能。已有的自定义 `ssh` 别名、客户端或共享连接配置不会被强行替换。
- **已接入但没有附件**：确认复制的是图像而非网址，终端没有截走 `Ctrl+V`，远端 `/tmp` 可写，且 SSH 服务允许同一连接打开第二个会话通道（`MaxSessions` 至少为 2）。输入和输出图片上限为 32 MiB，最多 4000 万像素。
- **注意目标主机**：可以通过 `-J` 直达最终目标。不要从 `ssh A` 再手动 `ssh B` 后向 B 粘图：Mac 只能确认连接到了 A。VS Code 的本地集成终端可以运行普通 `ssh`；Remote-SSH 扩展和 mosh 不走此路径。

在运行服务的终端按 `Ctrl+C` 可停止服务，后续新登录仍可使用原生 SSH。如需撤销 shell 接入，停止服务后运行 `cc-remote-clip uninstall-hooks`，再新开终端即可。
