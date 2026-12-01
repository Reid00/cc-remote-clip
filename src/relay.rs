//! Verify that an image paste stays on the SSH child and PTY that received the keystroke.
use anyhow::{Context, Result, ensure};
use rustix::termios::{LocalModes, tcgetattr, tcgetpgrp};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use crate::{input, service};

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

// Closing the outer terminal does not necessarily invalidate tcgetpgrp on Darwin.
// SIGHUP may still be queued during an upload; check for hangup without consuming input.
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

pub(crate) struct Target {
    pid: u32,
    socket: PathBuf,
    identity: fs::Metadata,
}
impl Target {
    pub(crate) fn for_child(master: &File, pid: u32, socket: &Path) -> Result<Option<Self>> {
        if !socket.exists() || foreground(master)? != Some(pid) {
            return Ok(None);
        }
        let identity = service::verify_master(socket, pid)?;
        Ok(Some(Self {
            pid,
            socket: socket.into(),
            identity,
        }))
    }
    fn check(&self, master: &File) -> Result<()> {
        ensure!(
            pane_open(&rustix::stdio::stdin())?,
            "the original pane closed"
        );
        ensure!(
            foreground(master)? == Some(self.pid),
            "the foreground process changed"
        );
        let now = service::verify_master(&self.socket, self.pid)?;
        ensure!(
            service::same_socket(&self.identity, &now),
            "the multiplexed SSH connection changed"
        );
        // The mux check involved another process; inspect the kernel foreground
        // group last, immediately before the consumer can use this result.
        ensure!(
            pane_open(&rustix::stdio::stdin())?
                && tcgetpgrp(master)?.as_raw_pid() as u32 == self.pid,
            "the original pane or foreground process changed"
        );
        Ok(())
    }
}

pub(crate) fn paste_to(
    master: &mut File,
    key: &[u8],
    target: &Target,
    enabled: &impl Fn() -> bool,
    image: &impl Fn() -> Result<Option<Vec<u8>>>,
    grace: u8,
) -> io::Result<()> {
    let result = (|| -> Result<Option<String>> {
        let bytes = image().context("could not read the image")?;
        target
            .check(master)
            .context("could not verify the target before upload; image not uploaded")?;
        let Some(bytes) = bytes else { return Ok(None) };
        ensure!(enabled(), "the service stopped; image not uploaded");
        let path = service::upload(&target.socket, &bytes, grace)
            .context("could not confirm the SSH upload")?;
        ensure!(
            enabled(),
            "image uploaded, but the service stopped; image path not sent"
        );
        target
            .check(master)
            .context("image uploaded, but the original target changed; image path not sent")?;
        Ok(Some(path))
    })();
    match result {
        Ok(Some(path)) => {
            // One short write on the original PTY, never appended to another
            // pane or followed by Enter. The relay keeps later input ordered.
            input::write_path(master, &path).map_err(|err| {
                io::Error::new(
                    err.kind(),
                    format!(
                        "image uploaded, but writing the path to the original PTY failed: {err}"
                    ),
                )
            })
        }
        Ok(None) => master.write_all(key),
        Err(err) => {
            eprint!("\r\n[cc-remote-clip] {err:#}\r\n");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn canonical_pty_has_no_foreground_paste_target() -> Result<()> {
        let pty = rustix_openpty::openpty(None, None)?;
        let master = File::from(pty.controller);
        let mut attrs = tcgetattr(&pty.user)?;
        attrs.local_modes.insert(LocalModes::ICANON);
        rustix::termios::tcsetattr(&pty.user, rustix::termios::OptionalActions::Now, &attrs)?;
        assert!(foreground(&master)?.is_none());
        Ok(())
    }
}
