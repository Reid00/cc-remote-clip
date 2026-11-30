# cc-remote-clip

English · [简体中文](README.zh-CN.md)

Copy an image on your Mac and press **Ctrl+V** to paste it into Claude Code over SSH. Use your usual `ssh` command; there's nothing to install on the remote host.

Works with the macOS OpenSSH client in interactive zsh, bash, and fish shells. Your terminal must pass `Ctrl+V` through to applications. No terminal plugin or Ghostty configuration is required.

## Install

Choose one method and run it **on your Mac**.

**With Cargo**, install the latest version published to crates.io:

```sh
cargo install --locked cc-remote-clip
```

**Without Rust or Cargo**, use the prebuilt binary from the [latest GitHub Release](https://github.com/Reid00/cc-remote-clip/releases/latest):

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/Reid00/cc-remote-clip/releases/latest/download/install.sh | sh
```

The installer selects the Apple Silicon or Intel binary for your Mac, verifies its SHA-256 checksum, and installs it to `~/.local/bin` without `sudo`. If needed, add that directory to your `PATH`.

Check the installation with `cc-remote-clip --version`.

<details>
<summary>Install from a Git branch or tag instead</summary>

To try unreleased changes on `main` without cloning the repository:

```sh
cargo install --locked --git https://github.com/Reid00/cc-remote-clip.git --branch main cc-remote-clip
```

To build a specific release, replace `--branch main` with `--tag <tag>` using a tag from [GitHub Releases](https://github.com/Reid00/cc-remote-clip/releases).

</details>

## Quick start

1. **On your Mac**, run `cc-remote-clip` and leave it running. On first start, it sets up SSH integration for your interactive shells. It does not log in to a host for you.
2. Open a **new local terminal** and connect as usual, for example `ssh dev` (use your own host name). Before login, look for `[cc-remote-clip] 本次 ssh 已接入` — this means image paste is enabled for this session. Sessions that were already open need to reconnect.
3. **On the remote host**, open your project and run `claude`. Copy an image on your Mac, or take a screenshot to the clipboard with `Control+Shift+Command+4`. Press **Ctrl+V** at the Claude Code prompt. When `[Image #1]` appears, type your question and press Enter to send.

For a jump host, use `ssh -J jump dev` so the connection ends at the intended host. For plain text, keep using your terminal's usual paste shortcut (typically `Command+V` on macOS).

## How it works

Image paste is tied to **the SSH session where you press Ctrl+V**, not whichever window happens to have focus later. Before reading the clipboard, the tool checks the terminal's foreground process and the authenticated SSH connection.

- **Image data** travels over a second channel on that connection. The PNG is written to a private temporary file on the target host (directory `0700`, file `0600`) and normally removed after about two minutes. Copying an image alone never uploads it.
- **The file path** is pasted into the original terminal after the connection is checked again. Claude Code reads the image from that path. The tool never presses Enter for you.

[Architecture and security boundaries](docs/architecture.md) · [Release guide](docs/releasing.md)

## No image at the prompt?

Check whether **this login** showed the SSH integration message. Seeing `就绪` (ready) in the service terminal only confirms that the service started. In a **new local shell**, not on the remote host, run:

```sh
cc-remote-clip doctor dev
```

Replace `dev` with your SSH host name.

- **No integration message:** Check that the service is running, the new shell loaded the integration, and the host supports an ordinary interactive SSH login. With Ghostty 1.4's `ssh-env` or `ssh-terminfo` enabled, `doctor` should also print `Ghostty +ssh 的后端：已接入`. There's no need to disable those features. Existing custom `ssh` aliases, clients, and connection-sharing settings are left alone.
- **Connected, but no image:** Copy an image rather than a URL. Make sure the terminal passes through `Ctrl+V`, the remote `/tmp` is writable, and the SSH server allows a second session channel (`MaxSessions` of at least 2). Input and output images are limited to 32 MiB, with a 40-megapixel limit.
- **Nested SSH or another transport:** If you run `ssh A` and then `ssh B`, the Mac can only verify the connection to A. Connect directly to B with `ssh -J A B` instead. A regular `ssh` from VS Code's local terminal works; its Remote-SSH extension and mosh don't use this integration.

Press `Ctrl+C` in the service terminal to stop it. New logins will use ordinary SSH. To remove the shell integration, stop the service, run `cc-remote-clip uninstall-hooks` on your Mac, and open a new terminal.
