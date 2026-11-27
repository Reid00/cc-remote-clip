# 架构：一次 Ctrl+V 如何到达远端 Claude Code

普通 SSH 传递终端输入输出，不会把 Mac 剪贴板变成远端剪贴板。`relay` 解决的是这个差异：**在本地收到按键，从对应的 SSH 连接上传图片，再把远端文件路径粘贴到原分屏。** 图片和路径走不同的通道，Claude Code 最终读取的是它所在机器上的文件。

## 部署边界

| 组件 | 在哪里运行 | 职责 |
| --- | --- | --- |
| `cc-remote-clip serve` | Mac，每个用户一个服务 | 准备本地接入配置，监听私有 Unix socket。SSH 和 relay 用它探测服务是否可用。在 **relay 模式下，图片不经过这个服务 socket**。 |
| `cc-remote-clip relay` | Mac，每个启用的 Ghostty 分屏一个进程 | 启动用户原有的登录 shell，双向转发终端字节，处理本分屏的图片粘贴。没有可用服务时，直接执行原 shell。 |
| 系统 OpenSSH | Mac 客户端和已有的远端 SSH 服务 | 用户照常 `ssh dev`。同一条已认证连接承载交互终端和一次性的上传通道，不为粘贴重新登录。 |
| 远端 shell、临时文件、Claude Code | Unix 开发机 | 用 `sh`、`mktemp`、`cat`、`wc` 等常用命令保存和校验 PNG；Claude Code 从粘入的路径添加附件。无需部署本项目二进制、X11 或剪贴板适配器。 |

`cargo install` 安装的是一个 Mac 二进制，不是多个独立程序。不带参数运行等同于 `serve`。当前首次启动会配置 SSH 和兼容的快速操作，**不会把 Ghostty 的默认启动命令改成 `relay`**。要走 relay 路径，需要该分屏本身通过 `relay` 启动，并把 `Ctrl+V` 交给终端，而非交给旧菜单快捷键。

## 为什么 relay 知道按键来自哪个分屏

普通分屏直接启动 shell。启用 relay 后，Ghostty 启动的是 `relay`；它创建一对 **PTY（伪终端）**，在内侧启动 `$SHELL` 的登录模式。shell 和后来运行的 `ssh` 把 PTY 当作自己的终端；relay 持有另一端，向内转发按键，向外转发屏幕输出和窗口尺寸变化。用户仍在原来的 shell 中选择目录、主机和远端程序。

例如，A 分屏连 `dev`，B 分屏也连 `dev`。在 A 按键时，事件直接进入 A 的 relay，不会广播给 B。两个分屏各有自己的 PTY；SSH 的 `ControlPath` 也包含 Ghostty 分屏标识 `${GHOSTTY_SURFACE_ID}` 和 OpenSSH 连接哈希 `%C`。**不靠窗口标题或主机名猜目标**，也不在上传完成后重新选择“现在有焦点的窗口”。

## 一次图片粘贴的顺序

1. **识别按键。** relay 在本分屏的终端输入流识别 `Ctrl+V`（常见编码为 `0x16`）。普通输入照常转发；粘贴一段普通文字时，已经处于 bracketed paste 边界内的字节不会被当作新的图片快捷键。
2. **先确认连接，再读图。** relay 查询内侧 PTY 的前台进程组和终端模式，核对前台是这个 TTY 上的 `ssh`。然后从该进程实际持有的 socket 中筛选本分屏的唯一候选，用 `ssh -O check` 核对主连接 PID，并记录 socket 的设备号和 inode。不是合格的 SSH 终端、尚未建立复用连接或服务不在时，relay 不读图，原键透传。
3. **从 Mac 取 PNG。** 目标确认后才读取 `NSPasteboard`。截图或复制的位图可直接作为 PNG 或转换为 PNG；Finder 复制的图片文件则通过文件 URL 读取实际图片，而不是文件图标。读取中剪贴板变化会取消本次粘贴；没有图片则透传原键。输入和转换后的 PNG 上限为 32 MiB，像素上限为 4000 万。
4. **用辅助通道传图片。** relay 再核验原分屏和连接，调用 `ssh -S <控制socket> -T`，复用交互登录的已认证连接。辅助通道只传二进制 PNG 和上传结果，不分配终端，也不允许找不到 socket 时退回到另一次登录。远端创建私有 `/tmp/cc-clip.XXXXXXXXXX/image.png`（目录 `0700`、文件 `0600`），核对字节数后返回路径。Mac 还要检查退出状态及路径格式；辅助上传超时为 30 秒。
5. **用交互通道送路径。** 上传成功后再核验原 PTY 未挂断、前台 SSH 和控制 socket 仍是同一个，把远端绝对路径包在终端的 *bracketed paste* 标记之间（`ESC [ 200 ~` / `ESC [ 201 ~`），一次写回**原 PTY**。交互终端收到的是路径，不是 PNG 或 Base64。Claude Code 识别图片路径后在输入框显示 `[Image #1]`。relay 不追加回车，后续键入的回车也不会越过正在处理的粘贴。

因此，切到 B 分屏不会把 A 的路径发给 B；如果 A 关闭、SSH 断开或前台任务改变，复核失败就不再投递。**“已上传”不等于“已附加”**：若文件已经上传才发生变化，原主机上可能暂时仍有图片，按清理策略处理。正常情况下约 120 秒后删除工具创建的文件；远端进程被强杀或主机崩溃时可能残留。Claude Code 自己的会话记录不在清理范围内。

## 与兼容模式的区别

| 入口 | 如何接收按键、如何回填 |
| --- | --- |
| **分屏 relay** | 输入本就属于某个 PTY；同一个 relay 读图、上传、写回该 PTY。不调用 AppleScript，不需要判断 Ghostty 是否为前台应用。 |
| **macOS 快速操作**（`paste` → `serve`） | 菜单动作向服务发送粘贴请求，服务通过 AppleScript 查询 Ghostty 当前分屏，再通过 `input text` 回填。`Ghostty is not frontmost` 来自此路径。不要让它和 relay 同时占用 `Ctrl+V`。 |
| **旧启动器**（`cc-remote-clip HOST`） | 工具自己创建 SSH 会话并在远端启动 `claude`。它是兼容入口，不是日常使用 relay 的前提。 |

## 能判断什么，不能判断什么

- relay 能确认本机前台的 **SSH 连接**，不能证明远端正在运行的程序一定是 Claude；请在 Claude 输入框中按键。在远端普通 shell 中，粘入的只会是路径，不会自动执行。
- `ssh -J jump dev` 的最终目标仍是 `dev`。但先 `ssh A`、再在 A 上 `ssh B` 时，Mac 只认识 A，**不要**用此方式向 B 粘图。容器、mosh、跨机 tmux 等也不承诺同一个文件系统可见。
- 新的 SSH 登录需要在服务可用时建立，且远端允许第二个会话通道（`MaxSessions` 至少为 2）。上传通道被拒、超时或回复不符合预期，不会插入未经确认的路径。工具不会后台同步剪贴板。
- `doctor` 在 **Mac 本地、SSH 之前**检查分屏标识、服务连通性和 shell 的 relay 标记；它不读剪贴板，也不能替代真正按键后看到附件的验收。

## 从源码开始阅读

| 入口 | 关注点 |
| --- | --- |
| [`src/main.rs`](../src/main.rs)、[`src/setup.rs`](../src/setup.rs)、[`macos/ssh.conf`](../macos/ssh.conf) | 命令分流、首次启动的文件和快捷键配置、何时启用 SSH 复用。 |
| [`src/session.rs`](../src/session.rs)、[`src/input.rs`](../src/input.rs) | PTY 生命周期、按键与输出转发、粘贴边界。 |
| [`src/relay.rs`](../src/relay.rs) | `run_shell` 串起一次按键；`Target::get` / `Target::check` 获取并复核目标。 |
| [`src/clipboard.rs`](../src/clipboard.rs)、[`src/service.rs`](../src/service.rs) | `read_image` 读取和校验本机图片；`socket_for_surface`、`verify_master`、`upload` 是 relay 直接调用的复用与传输函数，不是远程 API。 |
| [`tests/loopback.py`](../tests/loopback.py) | `--relay` 用按键字节驱动两个独立 PTY、真实 OpenSSH 与 Claude，检查图片归属、无回车和清理；`--relay-desktop` 才要求操作者在 Ghostty 中按实体键。 |
