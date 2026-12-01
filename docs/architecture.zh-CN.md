# 架构：绑定 SSH 登录，而不是某个终端应用

[English](architecture.md) · 简体中文 · [项目首页](../README.zh-CN.md)

## 部署与初始化

Mac 上只需一个二进制。运行 `cc-remote-clip` 或 `cc-remote-clip start` 会启动独立的后台进程，待服务确认就绪后返回终端。服务在本用户的 `~/.local/share/cc-remote-clip/` 下持有启动锁和就绪锁，并在首次启动时为交互 zsh、bash、fish 安装 shell 接入。`cc-remote-clip status` 会报告就绪锁是否仍被持有；服务未运行时以失败状态退出。`cc-remote-clip stop` 通过私有状态目录中的 Unix socket 通知服务停止，服务释放锁后才确认退出；该 socket 不传输剪贴板数据。本机不开放 TCP 端口；远端不运行本工具，也不用装 X11、`xclip` 或其他剪贴板适配器。只有内核就绪锁确实被持有时，包装层才启用；单纯存在一个旧文件不是服务在线。进程退出会自动释放锁。`/tmp` 只用于短路径的 SSH 会话 socket，新登录可重建目录；清理这些短期文件不影响服务发现。服务不监听全局按键，也不轮询剪贴板。

**shell 接入 ≠ 替换 SSH。** shell 启动时定义的 `ssh` 函数保留所有参数边界，调用本机二进制的内部入口 `ssh-wrapper`；`scp`、`sftp` 和显式 `/usr/bin/ssh` 不经过这个函数。接入不需要 Ghostty 的 `GHOSTTY_SURFACE_ID`、AppleScript、菜单快捷键或终端模拟器设置。新 shell 才会加载；已运行的程序或已连接的 SSH 不会被接管。

### Ghostty 内置 `+ssh` 的交接

启用 `ssh-env` 或 `ssh-terminfo` 的 Ghostty 会自行定义 `ssh`；例如 fish 的集成在第一次 `fish_prompt` 时才定义，晚于 `conf.d`。因此 shell hook 的环境标记不能独自证明接入。仅在这种 Ghostty 交互 shell 且原本解析到系统 OpenSSH 时，启动脚本将本工具的 `ghostty-bin` 加入该 shell 的 `PATH`。Ghostty 保留自己的函数、选项、环境传递和 terminfo 流程，`+ssh` 的外部后端解析到用户私有的 `ghostty-bin/ssh`。该入口检查调用来自 Ghostty 的进程，且为交互登录，随后才进入同一个 `ssh-wrapper`；非交互命令或其他进程调用后端仍原样执行 `/usr/bin/ssh`。普通终端不添加这个目录，用户自定义的 `ssh` 文件、别名和函数不会被本工具强行替换。`tests/ghostty_ssh.py` 专门使用已安装的 Ghostty 和 fish 首提示符来验证这个环节。

## 一次登录与粘贴

1. **分类。** 如果标准输入输出不是终端、服务不在、参数不是普通交互登录，或者 `ssh -G` 展开的配置明确选择了远端命令、非 PTY、后台或自定义共享连接，包装层 `exec /usr/bin/ssh`，原样传参，不读取剪贴板。对符合条件的登录，`ssh -G` 只用于计算配置，不会发起认证；用户自定义的 `Match exec` 仍可能被 OpenSSH 执行。
2. **建立会话。** 创建只属于此次登录的随机 `0700` 目录和控制 socket；用原参数启动系统 `ssh`，为此次连接添加 `-M -S <私有socket> -o ControlPersist=no`，不添加远端命令。内侧 PTY 成为 `ssh` 的控制终端，密码和主机密钥确认提示由 OpenSSH 自己处理。外侧是实际终端；中继照常转发输入、屏幕输出与窗口尺寸变化。关闭本次登录即释放本机临时目录。两个终端登录同一台主机仍是两条独立连接。
3. **识别真实粘贴键。** 只处理从这次会话的终端送入的 `Ctrl+V`（包括已支持的扩展键盘编码）。处于 bracketed paste 范围的正文原样透传，不会因正文中含 `0x16` 而触发读图。包装层事先握有实际启动的 SSH 子进程 PID 和私有 socket 路径；按键时核对终端模式、前台进程组、子进程的 TTY、socket 所有者和 `ssh -O check` 返回的主进程 PID。无法验证或还在登录提示时，透传按键，不读取本机图片。
4. **取图并上传。** 使用原生 macOS `NSPasteboard` 按需读图：截图/位图转 PNG，Finder 文件 URL 读取图片文件。读图期间剪贴板变化取消操作；上限 32 MiB、4000 万像素。复核原会话后，辅助 `ssh -T -S ...` 仅能在已认证连接中打开 exec 通道，找不到主连接时不会重新解析主机并另外登录。远端 `sh`、`mktemp`、`cat`、`wc` 等生成并校验 `/tmp/cc-clip.XXXXXXXXXX/image.png`；不在命令行或终端输入框里包含图片数据。
5. **送回正确的输入框。** 只有 SSH 成功、返回的是允许的临时路径、原 PTY 仍在、前台仍是同一 SSH 且 socket 没被替换，才把路径用 bracketed paste 包裹后投递到**原 PTY**。用户仍在远端手工启动 `claude`，由 Claude 打开这个路径并显示 `[Image #1]`。中继不观察 Claude 的屏幕，也不替用户按回车；“收到路径”不表示消息已发送。后续按键保持顺序。

## 隐私、失败与边界

- 图片落到目标机私有临时文件（文件 `0600`，目录 `0700`）。通常约 120 秒后清理，远端强杀或崩溃可能残留；不删除 Claude 的历史。只在你信任的主机上使用。传输超时（30 秒）、目标变化、通道不足时不插入路径，辅助客户端失败不会有意关闭交互登录。
- 原生远端命令、端口转发专用请求及自定义 SSH 复用设置有自己的语义，优先保留，不偷偷改写。如果只想绕过包装，可直接执行 `/usr/bin/ssh`。服务关闭后新登录完全透传；活动会话停止提供图片粘贴而不必退出 SSH。
- 本机只能验证本机发起的 SSH 连接，不能识别远端再套一层 SSH 或容器，也不能让未向程序发送 `Ctrl+V` 的终端产生这个键。使用 `ssh -J jump final` 直达最终目标，而不是先登录跳板再手工登录最终主机。
- 启动服务不会设置开机或登录自启。只管理本工具的 shell 接入，不修改 SSH 配置、Ghostty 偏好设置或 macOS 快速操作。`uninstall-hooks` 提供可逆操作，`doctor [主机别名]` 检查本机就绪锁、shell 接入标记、会话 socket 数和可选的 SSH 有效配置，不读图或连接远端。

## 源码地图

| 位置 | 职责 |
| --- | --- |
| [`src/setup.rs`](../src/setup.rs)、[`hooks/`](../src/setup/hooks/) | 为交互式 zsh、bash 和 fish 安装或移除 shell 接入脚本。 |
| [`src/main.rs`](../src/main.rs)、[`src/wrapper.rs`](../src/wrapper.rs) | 保留原始 `argv` 的内部入口、选取适用登录、原生回退、绑定独立 socket 和 OpenSSH 子进程。 |
| [`src/session.rs`](../src/session.rs)、[`src/input.rs`](../src/input.rs) | PTY、信号与窗口、原键识别和 bracketed paste。 |
| [`src/relay.rs`](../src/relay.rs)、[`src/clipboard.rs`](../src/clipboard.rs) | 核对目标、读取图片、复核并投递到同一次登录。 |
| [`src/service.rs`](../src/service.rs) | 服务存活探测、已认证 mux 校验、SSH 辅助通道上传。 |
| [`tests/loopback.py`](../tests/loopback.py) | 运行 `python3 -I tests/loopback.py --wrapper`，通过隔离的 OpenSSH 服务与 Claude UI 验证普通 SSH 登录。不带参数时测试的是显式 `cc-remote-clip HOST` 直连入口。两种测试都使用合成按键，不能替代在实际终端中按键验证。 |
