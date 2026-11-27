# cc-remote-clip

**在 Mac 上复制截图，在 SSH 里的 Claude Code 按 `Ctrl+V`。** 不用先保存图片、手动 `scp` 或粘贴路径。安装在 Mac 即可；开发机不需要本项目的二进制、X11 或剪贴板服务。

适合在 **Ghostty → `ssh dev` → `claude`** 中工作的用户，尤其是同时打开多个 SSH 分屏时。普通文本仍按终端原有方式粘贴。

## 工作原理

每个启用 **relay** 的 Ghostty 分屏，都在原来的登录 shell 前面加一层本地终端中继（PTY）。你仍然用系统的 `ssh` 登录，自己在远端运行 `claude`。

按 `Ctrl+V` 时，中继先确认**这个分屏**的前台 SSH 和已认证的主连接，然后才读取 Mac 剪贴板，把 PNG 通过同一连接的辅助通道写到远端私有临时文件。上传完成、原连接仍在时，它把**远端路径**作为一次粘贴送回**原分屏**。Claude Code 将其识别为 `[Image #1]`；工具不会替你按回车。图片通常约两分钟后从临时目录清理。

本机的 `serve` 负责接入配置和可用性探测；relay 不需要猜测哪个窗口在前台，也不会持续同步剪贴板。[详细架构与安全边界 →](docs/architecture.md)

## 与 cc-clip 的区别

对比的是 [ShunmeiCho/cc-clip 的 macOS → Linux Claude Code 模式](https://github.com/ShunmeiCho/cc-clip/tree/c7e25a177ca1b59169e26aef9e2a90b80b15a86b)，不是它的其他客户端模式。

| | cc-remote-clip（relay） | cc-clip |
| --- | --- | --- |
| 谁发起取图 | Mac 上当前 Ghostty 分屏捕获粘贴键，主动上传图片 | 远端 Claude 调用 `xclip` / `wl-paste`，由适配器向 Mac 请求图片 |
| Claude 收到什么 | 已上传图片的远端路径，由 Claude 添加为附件 | 剪贴板命令经标准输出返回的图片字节 |
| 需要部署什么 | 只在 Mac 部署；远端用已有 OpenSSH 和常用 Unix 命令 | 本机服务、每个受信远端的剪贴板适配器和凭据，以及 SSH 反向转发 |
| 更适合 | 用 Ghostty，希望开发机无需安装工具 | 能配置远端，希望沿用远端程序原生的剪贴板读取流程 |

## 安装（二选一，在 Mac 上执行）

**Cargo：从 GitHub 版本标签编译。** 需要较新的稳定版 Rust 和 Xcode Command Line Tools，不需要先克隆仓库。这不是 crates.io 软件包。

```sh
cargo install --locked --git https://github.com/Reid00/cc-remote-clip.git --tag v0.1.0 cc-remote-clip
```

**curl：从 [GitHub Releases](https://github.com/Reid00/cc-remote-clip/releases) 下载预编译程序。** 支持 Apple Silicon 和 Intel Mac。脚本自动选择架构并验证 SHA-256，默认安装到 `~/.local/bin`；不用 Cargo 或 sudo。

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/Reid00/cc-remote-clip/releases/latest/download/install.sh | sh
```

两种方式都只安装 CLI，不会自动登录、启动服务或改 SSH 配置。用 `cc-remote-clip --version` 检查安装；如果找不到命令，把 Cargo 的 `~/.cargo/bin` 或 curl 的 `~/.local/bin` 加入 `PATH`。curl 安装也支持在管道右侧使用 `CC_REMOTE_CLIP_VERSION=v0.1.0 sh` 固定版本，或通过 `CC_REMOTE_CLIP_INSTALL_DIR` 指定绝对安装目录。

## 使用

1. **在 Mac 启动服务并保持运行：**

   ```sh
   cc-remote-clip serve
   ```

   首次启动会准备 SSH 复用配置（先备份已有的普通 `~/.ssh/config`），也会注册兼容的 macOS 快速操作。**它不会自动把 Ghostty 的默认 shell 改为 relay。**

2. **让新 Ghostty 分屏使用 relay（只需配置一次）。** 先用 `command -v cc-remote-clip` 找到实际安装路径。下面以 curl 的安装目录为例；Cargo 用户将 `.local/bin` 换成 `.cargo/bin`。已有自定义 `command` 时，先在独立配置中试用，不要直接覆盖。

   ```ini
   command = shell:exec "$HOME/.local/bin/cc-remote-clip" relay
   keybind = ctrl+v=text:\x16
   ```

   若旧版菜单项 `CC Remote Image` 也绑定了 `Ctrl+V`，取消或移开**旧菜单项**的快捷键，不要让两个处理器抢同一个键。重载 Ghostty 配置并**新开分屏**，在本机（SSH 前）运行 `cc-remote-clip doctor`，应显示服务已连接、当前 shell 经中继启动。

3. **照常登录，在远端 Claude 输入框粘贴。**

   ```sh
   ssh dev          # 本机
   cd my-project    # 登录之后，在远端
   claude
   ```

   在 Mac 复制图片，或按 `Control+Shift+Command+4` 将选区截图复制到剪贴板；回到 Claude 输入框按 **Control+V**，看到附件后再输入问题并发送。

**环境与限制：**本机使用 Ghostty 1.4+ 和支持 `Match sessiontype shell` 的 OpenSSH；远端需要 `claude`、可写的 `/tmp`，并允许同一 SSH 连接打开第二个会话通道。首次配置或启动服务后要重新登录，不能给之前的 SSH 会话补建通道。可用 `ssh -J jump dev` 直达最终目标；不要在 `ssh A` 后再从 A 登录 B 来传图，Mac 只能验证到 A。
