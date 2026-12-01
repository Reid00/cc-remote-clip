use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rustix::event::{
    FdSetElement, FdSetIter, Timespec, fd_set_insert, fd_set_num_elements, select,
};
use rustix::process::{ioctl_tiocsctty, setsid};
use rustix::stdio::stdin;
use rustix::termios::{OptionalActions, Termios, tcgetattr, tcgetwinsize, tcsetattr, tcsetwinsize};
use rustix_openpty::openpty;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM, SIGWINCH};
use signal_hook::iterator::{backend::SignalDelivery, exfiltrator::SignalOnly};

use crate::input::Input;

type Signals = SignalDelivery<UnixStream, SignalOnly>;

struct RawMode(Termios);
impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = tcsetattr(stdin(), OptionalActions::Now, &self.0);
    }
}

pub(crate) fn run(
    command: Command,
    ready: Option<&[u8]>,
    mut paste: impl FnMut(&mut File, &[u8]) -> io::Result<()>,
) -> Result<ExitCode> {
    run_with_child(command, ready, |pty, key, _pid| paste(pty, key))
}

pub(crate) fn run_with_child(
    mut command: Command,
    ready: Option<&[u8]>,
    mut paste: impl FnMut(&mut File, &[u8], u32) -> io::Result<()>,
) -> Result<ExitCode> {
    let (rx, tx) = UnixStream::pair()?;
    let mut signals = Signals::with_pipe(rx, tx, SignalOnly, [SIGWINCH, SIGINT, SIGTERM, SIGHUP])?;
    let original = tcgetattr(stdin())?;
    let pty = openpty(Some(&original), Some(&tcgetwinsize(stdin())?))?;
    let master = File::from(pty.controller);
    command
        .stdin(pty.user.try_clone()?)
        .stdout(pty.user.try_clone()?)
        .stderr(pty.user);
    // OpenSSH reads password/host-key prompts from /dev/tty, not stdin. Give it
    // the inner terminal as its controlling tty. Only syscalls occur before exec.
    unsafe {
        command.pre_exec(|| {
            setsid()?;
            ioctl_tiocsctty(stdin())?;
            Ok(())
        });
    }
    let mut raw = original.clone();
    raw.make_raw();
    tcsetattr(stdin(), OptionalActions::Now, &raw)?;
    let guard = RawMode(original);
    let mut child = command
        .spawn()
        .context("could not start the child process in the local terminal")?;
    drop(command); // Command otherwise retains slave fds and the relay never sees EOF.
    let pid = child.id();
    let result = relay(master, &mut signals, ready, |pty, key| paste(pty, key, pid));
    drop(guard);
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    result?;
    Ok(ExitCode::from(
        status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)) as u8,
    ))
}

// select (not poll) also works on macOS when stdin is opened as /dev/tty.
fn readable(fds: [BorrowedFd<'_>; 3], timeout: Option<Duration>) -> io::Result<[bool; 3]> {
    let nums = fds.map(|fd| fd.as_raw_fd());
    let bound = *nums.iter().max().unwrap() + 1;
    let mut set = vec![FdSetElement::default(); fd_set_num_elements(3, bound)];
    for fd in nums {
        fd_set_insert(&mut set, fd);
    }
    let timeout = timeout.map(|t| Timespec::try_from(t).unwrap());
    // All inserted descriptors are borrowed for the duration of select.
    unsafe {
        select(bound, Some(&mut set), None, None, timeout.as_ref())?;
    }
    Ok(nums.map(|fd| FdSetIter::new(&set).any(|v| v == fd)))
}

fn relay(
    mut master: File,
    signals: &mut Signals,
    mut marker: Option<&[u8]>,
    mut paste: impl FnMut(&mut File, &[u8]) -> io::Result<()>,
) -> Result<()> {
    let mut input = Input::default();
    let mut tail = Vec::new();
    let mut deadline = None::<Instant>;
    let mut out = io::stdout().lock();
    let mut buf = [0u8; 8192];
    loop {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            input.flush(&mut master)?;
            deadline = None;
        }
        let timeout = deadline.map(|d| d.saturating_duration_since(Instant::now()));
        let events = readable(
            [stdin(), master.as_fd(), signals.get_read().as_fd()],
            timeout,
        );
        let [keyboard, output, signaled] = match events {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => other?,
        };
        if signaled {
            for sig in signals.pending() {
                if sig == SIGWINCH {
                    tcsetwinsize(&master, tcgetwinsize(stdin())?)?;
                } else {
                    bail!("received signal {sig}; connection closed");
                }
            }
        }
        if output {
            let n = match master.read(&mut buf) {
                // Linux PTYs signal EOF as EIO when the slave closes.
                Err(e) if e.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error()) => 0,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                other => other?,
            };
            if n == 0 {
                out.write_all(&tail)?;
                out.flush()?;
                return Ok(());
            }
            if let Some(expected) = marker {
                if forward_until_ready(&mut tail, expected, &buf[..n], &mut out)? {
                    marker = None;
                }
            } else {
                out.write_all(&buf[..n])?;
            }
            out.flush()?;
        }
        if keyboard {
            let n = match rustix::io::read(stdin(), &mut buf[..]) {
                Err(rustix::io::Errno::INTR) => continue,
                other => other?,
            };
            if n == 0 {
                bail!("the local terminal closed");
            }
            if marker.is_some() {
                master.write_all(&buf[..n])?;
                continue;
            } // Never paste into SSH authentication.
            input.feed(&buf[..n], &mut master, &mut paste)?;
            deadline = input
                .pending()
                .then(|| Instant::now() + Duration::from_millis(40));
        }
    }
}

// Strip just our startup marker, even across reads. Do not buffer login prompts.
fn forward_until_ready(
    tail: &mut Vec<u8>,
    marker: &[u8],
    bytes: &[u8],
    out: &mut impl Write,
) -> io::Result<bool> {
    tail.extend_from_slice(bytes);
    if let Some(i) = tail.windows(marker.len()).position(|w| w == marker) {
        out.write_all(&tail[..i])?;
        out.write_all(&tail[i + marker.len()..])?;
        tail.clear();
        return Ok(true);
    }
    let mut keep = tail.len().min(marker.len() - 1);
    while !tail.ends_with(&marker[..keep]) {
        keep -= 1;
    }
    let end = tail.len() - keep;
    out.write_all(&tail[..end])?;
    tail.drain(..end);
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn login_prompts_are_immediate_and_only_the_session_marker_arms_paste() {
        let mut out = Vec::new();
        let mut tail = Vec::new();
        let marker = b"\x1b]cc-remote-clip;/tmp/cc-clip-test\x07";
        assert!(!forward_until_ready(&mut tail, marker, b"Password: ", &mut out).unwrap());
        assert_eq!(out, b"Password: ");
        assert!(!forward_until_ready(&mut tail, marker, &marker[..9], &mut out).unwrap());
        assert!(
            forward_until_ready(
                &mut tail,
                marker,
                &[&marker[9..], b"prompt"].concat(),
                &mut out
            )
            .unwrap()
        );
        assert_eq!(out, b"Password: prompt");
    }
}
