# Architecture: binding image paste to an SSH login

English · [简体中文](architecture.zh-CN.md) · [Project home](../README.md)

## Local setup

Only the Mac needs the binary. Running `cc-remote-clip start` (or `cc-remote-clip` with no arguments) starts a detached worker and returns after it signals readiness. On first start it installs the integration for interactive zsh, bash, and fish shells. It holds startup and readiness locks in `~/.local/share/cc-remote-clip/`. The wrapper activates only while the service holds the readiness lock; a stale file does not count, and the kernel releases the lock when the process exits. The short-lived SSH session sockets live separately under `/tmp` so their paths stay short. A new login can recreate that directory without affecting service discovery.

`cc-remote-clip status` reports whether the service readiness lock is held and exits unsuccessfully when it is not. `cc-remote-clip stop` contacts a Unix socket in the private state directory; the worker releases its locks before confirming shutdown. The stop socket carries no clipboard data. The service does not open a TCP port, listen for global keystrokes, or poll the clipboard. The remote host needs neither this tool nor X11, `xclip`, or another clipboard adapter.

**The shell integration does not replace OpenSSH.** On startup, the shell defines an `ssh` function that passes each argument unchanged to the binary's internal `ssh-wrapper` command. `scp`, `sftp`, and an explicit `/usr/bin/ssh` bypass the function. No Ghostty `GHOSTTY_SURFACE_ID`, AppleScript, menu shortcut, or terminal setting is required. Only new shells load the integration; it does not take over running programs or existing SSH sessions.

### Ghostty's built-in `+ssh`

With `ssh-env` or `ssh-terminfo` enabled, Ghostty defines its own `ssh` function. In fish, for example, that happens at the first `fish_prompt`, after `conf.d` has run. The shell hook's environment marker alone therefore cannot tell whether Ghostty will use the wrapper.

In these interactive Ghostty shells, if `ssh` would otherwise resolve to system OpenSSH, the startup script adds a private `ghostty-bin` directory to that shell's `PATH`. Ghostty keeps its function, options, environment forwarding, and terminfo setup; its `+ssh` command finds `ghostty-bin/ssh` as the external backend. The backend uses the same `ssh-wrapper` only for interactive logins invoked by Ghostty. For other callers or noninteractive commands it runs `/usr/bin/ssh` unchanged. Ordinary terminals do not add this directory, and the tool does not replace a user's custom `ssh` executable, alias, or function. `tests/ghostty_ssh.py` checks this handoff using an installed Ghostty and the first fish prompt.

## From login to paste

1. **Decide whether to wrap the login.** If stdin or stdout is not a terminal, the service is unavailable, or the arguments do not request an ordinary interactive login, the wrapper runs `exec /usr/bin/ssh` with the original arguments and does not read the clipboard. It does the same if `ssh -G` reports a remote command, no PTY, backgrounding, or custom connection sharing. `ssh -G` evaluates the configuration without authenticating, though OpenSSH can still execute a user-defined `Match exec` rule.
2. **Give the login its own connection.** The wrapper creates a random `0700` directory and a private control socket. It starts the system `ssh` with the original arguments plus `-M -S <private-socket> -o ControlPersist=no`, without adding a remote command. SSH has its own controlling pseudo-terminal (PTY), so OpenSSH handles password and host-key prompts. The relay forwards input, output, and window-size changes between that PTY and the user's terminal. Closing the login releases the local temporary directory. Two terminals logged in to the same host still have separate connections.
3. **Recognize a paste in that terminal.** Only a `Ctrl+V` keystroke from this session, including supported extended keyboard encodings, can trigger an image read. Data inside a bracketed paste passes through unchanged, even if it contains `0x16`. The wrapper knows the SSH child PID and its socket. At keypress it checks the terminal mode, foreground process group, child's TTY, socket ownership, and master PID reported by `ssh -O check`. If it cannot verify the session or login is still in progress, it forwards the key without reading the clipboard.
4. **Read and upload the image.** macOS `NSPasteboard` supplies the image on demand: screenshots and bitmaps are converted to PNG; for a Finder file URL, the tool reads the image file. It cancels if the clipboard changes during the read. Images are limited to 32 MiB and 40 megapixels. After rechecking the session, a helper `ssh -T -S ...` opens an exec channel on the authenticated connection. If the master is gone, the helper does not resolve the host and log in again. On the remote host, `sh`, `mktemp`, `cat`, and `wc` create and verify `/tmp/cc-clip.XXXXXXXXXX/image.png`. The image bytes never appear in a command line or terminal prompt.
5. **Paste the path into the original PTY.** The relay first checks that the transfer succeeded, the returned path matches the expected temporary path, the PTY still exists, the same SSH process is in the foreground, and the socket has not been replaced. Only then does it send the path as a bracketed paste. The user starts `claude` on the remote host; Claude Code opens the file and displays `[Image #1]`. The relay does not watch the screen or press Enter. Receiving a path does not send a message, and subsequent keystrokes stay in order.

## Privacy, failures, and limits

- The remote temporary file is private (`0600`, in a `0700` directory) and normally removed after about 120 seconds. A crash or forced termination can leave it behind; cleanup does not delete Claude history. Use trusted hosts only. If the transfer times out (30 seconds), the target changes, or no second channel is available, no path is pasted. Failure of the helper does not deliberately close the interactive login.
- Remote commands, forwarding-only connections, and custom SSH multiplexing retain their native behavior. Use `/usr/bin/ssh` to bypass the wrapper explicitly. Stopping the service leaves new logins untouched; existing sessions lose image paste but do not need to disconnect.
- The Mac can verify only the SSH connection it started, not an SSH login or container entered later on the remote host. Use `ssh -J jump final` to reach the intended target rather than logging in twice. The tool cannot intercept `Ctrl+V` if the terminal does not send it to the application.
- Starting the service does not configure automatic startup at boot or login. Setup manages its own shell hooks; it does not modify SSH configuration, Ghostty preferences, or macOS Quick Actions. `uninstall-hooks` removes the shell integration. `doctor [host-alias]` checks the local readiness lock, shell integration, session socket count, and optionally the effective SSH configuration, without reading the clipboard or connecting to the host.

## Source map

| Location | Responsibility |
| --- | --- |
| [`src/setup.rs`](../src/setup.rs), [`hooks/`](../src/setup/hooks/) | Install and remove the shell hooks for interactive zsh, bash, and fish. |
| [`src/main.rs`](../src/main.rs), [`src/wrapper.rs`](../src/wrapper.rs) | Preserve `argv`, select eligible logins, fall back to native SSH, and bind the private socket to the OpenSSH child. |
| [`src/session.rs`](../src/session.rs), [`src/input.rs`](../src/input.rs) | Handle the PTY, signals, window resizing, key recognition, and bracketed paste. |
| [`src/relay.rs`](../src/relay.rs), [`src/clipboard.rs`](../src/clipboard.rs) | Verify the target, read the clipboard, then recheck and deliver to the same session. |
| [`src/service.rs`](../src/service.rs) | Check service readiness, verify the authenticated master connection, and upload over a second SSH channel. |
| [`tests/loopback.py`](../tests/loopback.py) | Run `python3 -I tests/loopback.py --wrapper` to test ordinary SSH logins against an isolated OpenSSH server and the Claude UI. With no flag, the script tests the explicit `cc-remote-clip HOST` launcher instead. Both use synthetic keystrokes, not a physical keyboard. |
