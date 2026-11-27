//! Experimental per-surface input, independent of GUI focus. This mode is not
//! installed as Ghostty's default command until the physical-key acceptance test.
use anyhow::{Context, Result, ensure};
use rustix::termios::{LocalModes, tcgetattr, tcgetpgrp};
use std::env;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, IsTerminal, Write};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use crate::{clipboard, input, service, session};

const ACTIVE: &str = "CC_REMOTE_CLIP_RELAY";

// Shell choice is independent of the remote host and never interpolated into a command.
fn login_shell(path: PathBuf) -> Result<Command> {
    ensure!(
        path.is_absolute() && path.is_file(),
        "找不到绝对路径的登录 shell"
    );
    let name = path.file_name().context("登录 shell 路径无效")?;
    let mut arg0 = OsString::from("-");
    arg0.push(name);
    let mut cmd = Command::new(&path);
    cmd.arg0(arg0);
    Ok(cmd)
}
fn shell() -> Result<Command> {
    let path = PathBuf::from(env::var_os("SHELL").context("未设置 SHELL，不替换当前 shell")?);
    ensure!(
        path.canonicalize()? != env::current_exe()?.canonicalize()?,
        "SHELL 不能指向中继本身"
    );
    login_shell(path)
}

pub(crate) fn run() -> Result<ExitCode> {
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "请从测试分屏启动 relay"
    );
    let mut shell = shell()?;
    if !service::enabled() || env::var_os(ACTIVE).is_some() {
        return Err(shell.exec()).context("直接启动登录 shell 失败");
    }
    let surface = env::var("GHOSTTY_SURFACE_ID")?;
    shell.env(ACTIVE, "1");
    run_shell(
        shell,
        &service::location(),
        &surface,
        service::enabled,
        clipboard::read_image,
        120,
    )
}

pub(crate) fn doctor() -> Result<ExitCode> {
    let id = env::var("GHOSTTY_SURFACE_ID").unwrap_or_default();
    let pane = service::surface(&id);
    let ready = service::enabled();
    let active = env::var_os(ACTIVE).is_some();
    println!(
        "Ghostty 分屏标识：{}\n服务探测：{}\n当前 shell 经实验中继启动：{}",
        if pane { "有" } else { "无或不支持" },
        if ready { "已连接" } else { "未启用" },
        if active { "是" } else { "否" }
    );
    println!(
        "只检查本机；未读取剪贴板，未登录远端，未验证桌面按键。中继拒绝粘贴时会报告失败阶段。"
    );
    Ok(if pane && ready && active {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Gets the kernel foreground group **on this PTY master**, not the foreground
/// macOS application. Authentication prompts can have a foreground ssh too;
/// a canonical tty or the absence of an authenticated mux must pass through.
fn foreground(master: &File) -> Result<Option<u32>> {
    let t = tcgetattr(master)?;
    if t.local_modes
        .intersects(LocalModes::ICANON | LocalModes::ECHO)
    {
        return Ok(None);
    }
    let pid = match tcgetpgrp(master) {
        Ok(pid) => pid.as_raw_pid() as u32,
        Err(rustix::io::Errno::OPNOTSUPP | rustix::io::Errno::NOTTY) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let name = rustix::pty::ptsname(master, Vec::new())?;
    let tty = PathBuf::from(OsString::from_vec(name.into_bytes()));
    Ok(service::is_ssh_on_tty(pid, &tty)?.then_some(pid))
}

// Closing the Ghostty window doesn't necessarily invalidate tcgetpgrp on
// Darwin. While an upload is synchronous, SIGHUP may still be queued in the
// relay's signal pipe. Test the *outer* terminal's HUP without consuming input.
fn pane_open(terminal: &impl std::os::fd::AsFd) -> Result<bool> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let mut fd = [PollFd::new(terminal, PollFlags::IN)]; // Darwin reports PTY hangup with read interest.
    poll(
        &mut fd,
        Some(&Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        }),
    )?;
    Ok(!fd[0]
        .revents()
        .intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL))
}

struct Target {
    pid: u32,
    socket: PathBuf,
    identity: fs::Metadata,
}
impl Target {
    fn get(master: &File, dir: &Path, surface: &str) -> Result<Option<Self>> {
        let Some(pid) = foreground(master).context("前台 SSH 检查")? else {
            return Ok(None);
        };
        // Before authentication, there is no verified mux. Preserve the native
        // key; never read the clipboard for an SSH password/host-key prompt.
        let (socket, identity) = service::socket_for_surface(dir, pid, Some(surface))
            .context("复用通道未就绪；原键透传，未读取剪贴板")?;
        Ok(Some(Self {
            pid,
            socket,
            identity,
        }))
    }
    fn check(&self, master: &File) -> Result<()> {
        ensure!(pane_open(&rustix::stdio::stdin())?, "原分屏已关闭");
        ensure!(foreground(master)? == Some(self.pid), "原前台任务已变化");
        let now = service::verify_master(&self.socket, self.pid)?;
        ensure!(
            service::same_socket(&self.identity, &now),
            "原复用连接已变化"
        );
        // The mux check involved another process; inspect the kernel foreground
        // group last, immediately before the consumer can use this result.
        ensure!(
            pane_open(&rustix::stdio::stdin())?
                && tcgetpgrp(master)?.as_raw_pid() as u32 == self.pid,
            "原分屏或前台任务已变化"
        );
        Ok(())
    }
}

fn run_shell(
    shell: Command,
    dir: &Path,
    surface: &str,
    enabled: impl Fn() -> bool,
    image: impl Fn() -> Result<Option<Vec<u8>>>,
    grace: u8,
) -> Result<ExitCode> {
    session::run(shell, None, |master, key| {
        if !enabled() {
            return master.write_all(key);
        }
        let target = match Target::get(master, dir, surface) {
            Ok(Some(target)) => target,
            Ok(None) => return master.write_all(key),
            Err(err) => {
                eprint!("\r\n[cc-remote-clip] {err:#}\r\n");
                return master.write_all(key);
            }
        };
        let result = (|| -> Result<Option<String>> {
            let bytes = image().context("读取图片失败")?;
            target.check(master).context("上传前复核失败，未上传")?;
            let Some(bytes) = bytes else { return Ok(None) };
            ensure!(enabled(), "服务已停止，未上传");
            let path = service::upload(&target.socket, &bytes, grace).context("SSH 上传未确认")?;
            ensure!(enabled(), "服务已停止，已上传但未投递");
            target
                .check(master)
                .context("图片已上传，但原任务已变化，未投递")?;
            Ok(Some(path))
        })();
        match result {
            Ok(Some(path)) => {
                // One short write on the original PTY, never appended to another
                // pane or followed by Enter. The relay keeps later input ordered.
                input::write_path(master, &path).map_err(|err| {
                    io::Error::new(
                        err.kind(),
                        format!("图片已上传，但向原 PTY 写入失败：{err}"),
                    )
                })
            }
            Ok(None) => master.write_all(key),
            Err(err) => {
                eprint!("\r\n[cc-remote-clip] {err:#}\r\n");
                Ok(())
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn starts_the_original_shell_as_a_login_shell() -> Result<()> {
        let zsh = login_shell(PathBuf::from("/bin/zsh"))?
            .args(["-f", "-c", "[[ -o login ]]"])
            .status()?;
        assert!(zsh.success());
        if let Some(fish) = ["/opt/homebrew/bin/fish", "/usr/local/bin/fish"]
            .into_iter()
            .map(PathBuf::from)
            .find(|p| p.is_file())
        {
            assert!(
                login_shell(fish)?
                    .args(["--no-config", "-c", "status is-login"])
                    .status()?
                    .success()
            );
        }
        Ok(())
    }

    #[test]
    fn closed_outer_pane_is_detected_without_consuming_queued_input() -> Result<()> {
        let pty = rustix_openpty::openpty(None, None)?;
        assert!(pane_open(&pty.user)?);
        rustix::io::write(&pty.controller, b"a\n")?;
        assert!(pane_open(&pty.user)?);
        let mut buf = [0; 2];
        assert_eq!(rustix::io::read(&pty.user, &mut buf[..])?, 2);
        assert_eq!(&buf, b"a\n");
        drop(pty.controller);
        // During parallel tests an unrelated fork can still hold the controller
        // until exec closes CLOEXEC fds. Wait for the kernel's actual last close.
        let end = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while pane_open(&pty.user)? {
            assert!(std::time::Instant::now() < end, "hangup was not delivered");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Ok(())
    }

    #[test]
    fn canonical_or_unowned_pty_never_becomes_a_target() -> Result<()> {
        let pty = rustix_openpty::openpty(None, None)?;
        let master = File::from(pty.controller);
        let mut attrs = tcgetattr(&pty.user)?;
        attrs.local_modes.insert(LocalModes::ICANON);
        rustix::termios::tcsetattr(&pty.user, rustix::termios::OptionalActions::Now, &attrs)?;
        assert!(Target::get(&master, Path::new("/not-a-mux-directory"), "test")?.is_none());
        Ok(())
    }

    #[test]
    #[ignore = "driven by the isolated relay fixture"]
    fn fixture_shell() {
        let mut shell = shell().unwrap();
        shell.env(ACTIVE, "1");
        let status = run_shell(
            shell,
            Path::new(&env::var_os("CLIP_TEST_SOCKETS").unwrap()),
            &env::var("GHOSTTY_SURFACE_ID").unwrap(),
            || true,
            || {
                if let Some(log) = env::var_os("CLIP_TEST_READ_LOG") {
                    fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(log)?
                        .write_all(b"R")?;
                }
                Ok(Some(fs::read(env::var_os("CLIP_TEST_IMAGE").unwrap())?))
            },
            4,
        )
        .unwrap();
        assert_eq!(status, ExitCode::SUCCESS);
    }
}
