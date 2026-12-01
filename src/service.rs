//! Attach to the foreground OpenSSH master. Never start a login or a remote Claude session.
use anyhow::{Context, Result, ensure};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::process::getuid;
use std::env;
use std::fs::{self, OpenOptions};
use std::fs::{File, TryLockError};
use std::io::ErrorKind;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::Duration;
use std::time::Instant;

// Only a single login's OpenSSH ControlPath needs to be short on Darwin. The
// daemon's discovery/ready state must NOT share its lifetime with /tmp.
pub(crate) fn location() -> PathBuf {
    PathBuf::from(format!("/tmp/cc-clip-{}", getuid().as_raw()))
}
fn private(dir: &Path) -> Result<()> {
    let m = dir.symlink_metadata()?;
    ensure!(
        m.is_dir() && m.uid() == getuid().as_raw() && m.mode() & 0o077 == 0,
        "{} must be a private directory (0700) owned by the current user, not a symlink",
        dir.display()
    );
    Ok(())
}
pub(crate) fn ensure_session_root(dir: &Path) -> Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => (),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e.into()),
    }
    private(dir)
}

// The lease advertises readiness; the stop socket never receives clipboard data.
// An unlocked leftover file is *not* a live service. Exiting, SIGKILL, or a
// reboot releases the lock automatically. Never unlink a lease in normal use:
// a recreated pathname could describe a different inode from the live lock.
const READY: &str = "ready.lock";
const START_LOCK: &str = "start.lock";
const STOP_SOCKET: &str = "stop.sock";

fn state_dir() -> Result<PathBuf> {
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .context("HOME must be set to an absolute path")?;
    Ok(home.join(".local/share/cc-remote-clip"))
}
fn lease(dir: &Path, name: &str, create: bool) -> Result<File> {
    private(dir)?;
    let path = dir.join(name);
    let file = OpenOptions::new()
        .read(true)
        .write(create)
        .create(create)
        .mode(0o600)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(&path)?;
    let m = file.metadata()?;
    ensure!(
        m.is_file()
            && m.nlink() == 1
            && m.uid() == getuid().as_raw()
            && m.mode() & 0o077 == 0
            && same_socket(&m, &path.symlink_metadata()?),
        "The service state file is unsafe or has been replaced"
    );
    Ok(file)
}
// Only the worker's exclusive lock means the service is live. Shared probes
// don't make each other look like a worker, and never create state on disk.
fn locked(dir: &Path, name: &str) -> Result<bool> {
    let file = match lease(dir, name, false) {
        Ok(file) => file,
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
        {
            return Ok(false);
        }
        Err(e) => return Err(e),
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(e) => Err(e.into()),
    }
}
pub(crate) fn running() -> bool {
    state_dir()
        .and_then(|dir| locked(&dir, READY))
        .unwrap_or(false)
}
pub(crate) fn start() -> Result<()> {
    // stdout is a private startup handshake. Setup warnings and fatal errors go
    // straight to the invoking terminal, but the ready worker keeps no terminal FDs.
    let mut child = Command::new(env::current_exe()?)
        .arg("--service-worker")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .context("Could not start the background service")?;
    let mut ack = [0];
    if child.stdout.take().unwrap().read_exact(&mut ack).is_err() {
        anyhow::bail!("The background service did not start ({})", child.wait()?);
    }
    ensure!(ack == *b"1", "Unexpected response during service startup");
    Ok(())
}

fn notify_started() -> Result<()> {
    let null = File::options().write(true).open("/dev/null")?;
    rustix::stdio::dup2_stderr(&null)?;
    let mut out = std::io::stdout().lock();
    out.write_all(b"1")?;
    out.flush()?;
    rustix::stdio::dup2_stdout(null)?;
    Ok(())
}

pub(crate) fn worker() -> Result<()> {
    rustix::process::setsid().context("Could not detach from the terminal")?;
    let dir = state_dir()?;
    #[cfg(target_os = "macos")]
    crate::setup::prepare_service_dir(&dir)?;
    let start = lease(&dir, START_LOCK, true)?;
    // Serializes first-run edits too. A second invocation is idempotent, not a
    // second daemon, and never unlinks an active service's state.
    if let Err(err) = start.try_lock() {
        if matches!(err, TryLockError::WouldBlock) && locked(&dir, READY)? {
            // Refresh owned shell assets after an upgrade without stopping a login.
            #[cfg(target_os = "macos")]
            crate::setup::first_run()?;
            eprintln!(
                "cc-remote-clip is already running. Open a new local terminal and use ssh as usual."
            );
            return notify_started();
        }
        return Err(err)
            .context("The service is starting, or its state directory could not be locked");
    }
    #[cfg(target_os = "macos")]
    crate::setup::first_run()?;
    ensure_session_root(&location())?;
    std::env::set_current_dir(&dir)?; // A relative socket path fits even with a long HOME.
    // Only the startup lock holder may clear a socket left by a crashed worker.
    if let Ok(meta) = Path::new(STOP_SOCKET).symlink_metadata() {
        ensure!(
            meta.file_type().is_socket() && meta.uid() == getuid().as_raw(),
            "Refusing to replace a non-service file at {STOP_SOCKET}"
        );
        fs::remove_file(STOP_SOCKET)?;
    }
    let listener =
        UnixListener::bind(STOP_SOCKET).context("Could not create the private stop socket")?;
    let ready = lease(&dir, READY, true)?;
    ready
        .try_lock()
        .context("Could not acquire the service readiness lock")?;
    eprintln!(
        "cc-remote-clip is running in the background. Open a new local terminal and use ssh as usual. To stop: cc-remote-clip stop"
    );
    notify_started()?;
    // A connection inside this user-only directory means stop. Acknowledge only
    // after releasing both locks, so the caller can immediately start again.
    let (mut caller, _) = listener.accept()?;
    drop(listener);
    fs::remove_file(STOP_SOCKET)?;
    drop(ready);
    drop(start);
    caller.write_all(b"1")?;
    Ok(())
}

enum State {
    Running,
    StartingOrStopping,
    Stopped,
}

fn state(dir: &Path) -> Result<State> {
    if locked(dir, READY)? {
        Ok(State::Running)
    } else if locked(dir, START_LOCK)? {
        Ok(State::StartingOrStopping)
    } else {
        Ok(State::Stopped)
    }
}

pub(crate) fn status() -> Result<ExitCode> {
    let (label, code) = match state(&state_dir()?)? {
        State::Running => ("running", ExitCode::SUCCESS),
        State::StartingOrStopping => ("starting or stopping", ExitCode::FAILURE),
        State::Stopped => ("not running", ExitCode::FAILURE),
    };
    println!("Local service: {label}");
    Ok(code)
}

pub(crate) fn stop() -> Result<()> {
    let dir = state_dir()?;
    match state(&dir)? {
        State::Running => (),
        State::StartingOrStopping => anyhow::bail!(
            "The service is starting or stopping. Retry cc-remote-clip stop in a moment."
        ),
        State::Stopped => {
            eprintln!("cc-remote-clip is not running.");
            return Ok(());
        }
    }
    std::env::set_current_dir(dir)?;
    let mut worker =
        UnixStream::connect(STOP_SOCKET).context("Could not reach the background service")?;
    worker.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut ack = [0];
    worker
        .read_exact(&mut ack)
        .context("The service did not confirm shutdown")?;
    ensure!(
        ack == *b"1",
        "Unexpected response from the background service"
    );
    eprintln!("cc-remote-clip stopped.");
    Ok(())
}

pub(crate) fn is_ssh_on_tty(pid: u32, device: &Path) -> Result<bool> {
    let out = Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "tty=,comm="])
        .output()?;
    let text = std::str::from_utf8(&out.stdout)?.trim();
    let Some((tty, exe)) = text.split_once(char::is_whitespace) else {
        return Ok(false);
    };
    Ok(out.status.success()
        && Path::new(exe.trim())
            .file_name()
            .is_some_and(|s| s == "ssh")
        && device.strip_prefix("/dev").ok() == Some(Path::new(tty.trim_start_matches("/dev/"))))
}

fn mux(socket: &Path) -> Command {
    let mut cmd = Command::new("/usr/bin/ssh");
    // No fallback connection, user forwarding or LocalCommand. The host argument
    // is just a placeholder required by OpenSSH when using an existing master.
    cmd.args(["-F", "/dev/null", "-S"]).arg(socket).args([
        "-o",
        "ControlMaster=no",
        "-o",
        "ProxyCommand=false",
        "-o",
        "BatchMode=yes",
    ]);
    cmd
}
/// The peer on the session's private socket must confirm it is the foreground SSH process.
pub(crate) fn verify_master(path: &Path, pid: u32) -> Result<std::fs::Metadata> {
    let m = path.symlink_metadata()?;
    ensure!(
        m.file_type().is_socket() && m.uid() == getuid().as_raw(),
        "Invalid SSH control socket or owner"
    );
    let out = mux(path).args(["-O", "check", "clip.invalid"]).output()?;
    ensure!(
        out.status.success()
            && String::from_utf8_lossy(&out.stderr).contains(&format!("(pid={pid})")),
        "The SSH master connection changed; paste canceled"
    );
    ensure!(
        same_socket(&m, &path.symlink_metadata()?),
        "The SSH control socket was replaced during verification"
    );
    Ok(m)
}

pub(crate) fn same_socket(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

// The delayed cleanup holds no SSH fds. Consecutive images do not pin the
// server's MaxSessions channels. On a partial upload, the EXIT trap cleans up.
const UPLOAD: &str = r#"sh -c 'set -eu
umask 077
d=$(mktemp -d /tmp/cc-clip.XXXXXXXXXX)
f=$d/image.png
cleanup() { rm -f "$f"; rmdir "$d"; }
trap cleanup 0
trap "exit 1" HUP TERM
cat > "$f"
[ "$(wc -c < "$f")" -eq "$1" ]
(trap "" HUP; sleep "$2"; cleanup) </dev/null >/dev/null 2>&1 &
trap - 0
printf "%s\n" "$f"
' sh"#;
fn valid_image(path: &str) -> bool {
    path.strip_prefix("/tmp/cc-clip.")
        .and_then(|s| s.strip_suffix("/image.png"))
        .is_some_and(|s| s.len() == 10 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}
pub(crate) fn upload(socket: &Path, data: &[u8], grace: u8) -> Result<String> {
    let mut child = mux(socket)
        .args([
            "-T",
            "clip.invalid",
            &format!("{UPLOAD} {} {grace}", data.len()),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    let reply = transfer(&mut child, data, Duration::from_secs(30))?;
    let path = std::str::from_utf8(&reply)?
        .strip_suffix('\n')
        .context("The remote host did not confirm the upload")?;
    ensure!(
        valid_image(path),
        "The remote host returned an unexpected image path. Check whether the noninteractive shell prints messages to stdout."
    );
    Ok(path.into())
}
// A stalled mux channel must not wedge the pane (or leave its terminal raw).
// Only the auxiliary client is killed on timeout, never the interactive master.
fn transfer(child: &mut Child, data: &[u8], timeout: Duration) -> Result<Vec<u8>> {
    // The interactive master receives the other ends via SCM_RIGHTS. Killing a
    // stuck mux client is not enough to wake a blocking read/write.
    struct DeadlinePipe(File, PollFlags, Instant);
    use std::fs::File;
    impl DeadlinePipe {
        fn new(fd: impl Into<OwnedFd>, events: PollFlags, by: Instant) -> Result<Self> {
            let file = File::from(fd.into());
            fcntl_setfl(&file, fcntl_getfl(&file)? | OFlags::NONBLOCK)?;
            Ok(Self(file, events, by))
        }
        fn io<T>(
            &mut self,
            mut op: impl FnMut(&mut File) -> std::io::Result<T>,
        ) -> std::io::Result<T> {
            loop {
                let left = self.2.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(std::io::Error::new(
                        ErrorKind::TimedOut,
                        "SSH upload timed out; no path was pasted",
                    ));
                }
                let mut fds = [PollFd::new(&self.0, self.1)];
                match poll(
                    &mut fds,
                    Some(&Timespec::try_from(left).expect("short upload deadline")),
                ) {
                    Ok(0) | Err(rustix::io::Errno::INTR) => continue,
                    Err(e) => return Err(e.into()),
                    Ok(_) => match op(&mut self.0) {
                        Err(e)
                            if matches!(
                                e.kind(),
                                ErrorKind::WouldBlock | ErrorKind::Interrupted
                            ) =>
                        {
                            continue;
                        }
                        result => return result,
                    },
                }
            }
        }
    }
    impl Read for DeadlinePipe {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            self.io(|f| f.read(b))
        }
    }
    impl Write for DeadlinePipe {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.io(|f| f.write(b))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let deadline = Instant::now() + timeout;
    let result = (|| -> Result<Vec<u8>> {
        DeadlinePipe::new(
            child.stdin.take().expect("piped stdin"),
            PollFlags::OUT,
            deadline,
        )?
        .write_all(data)?;
        // stdin is closed: our receiver only replies after EOF.
        let mut reply = Vec::new();
        DeadlinePipe::new(
            child.stdout.take().expect("piped stdout"),
            PollFlags::IN,
            deadline,
        )?
        .take(256)
        .read_to_end(&mut reply)?;
        ensure!(reply.len() < 256, "The remote upload response was too long");
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            ensure!(
                Instant::now() < deadline,
                "SSH upload timed out; no path was pasted"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        ensure!(
            status.success(),
            "SSH upload failed ({status}); check MaxSessions and the remote command"
        );
        Ok(reply)
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn availability_requires_a_live_kernel_lease_not_a_socket_name() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = root.path().join("state");
        let muxes = root.path().join("tmp");
        ensure_session_root(&state)?;
        ensure_session_root(&muxes)?;
        assert!(!locked(&state, READY)?);
        let ready = lease(&state, READY, true)?;
        assert!(!locked(&state, READY)?);
        ready.try_lock()?;
        assert!(locked(&state, READY)?);
        // Recreating the SSH socket directory while the service is running must
        // not break discovery or prevent the next login from recreating its root.
        fs::rename(&muxes, root.path().join("other-tmp"))?;
        assert!(locked(&state, READY)?);
        ensure_session_root(&muxes)?;
        assert!(locked(&state, READY)?);
        drop(ready);
        // A concurrently forked test child can briefly retain the open-file
        // description until exec closes CLOEXEC fds. Wait for the last close.
        let end = Instant::now() + Duration::from_secs(1);
        while locked(&state, READY)? {
            assert!(Instant::now() < end, "kernel lease remained held");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(state.join(READY).is_file());
        Ok(())
    }
    #[test]
    fn availability_rejects_unsafe_or_unowned_state_paths() -> Result<()> {
        let dir = tempfile::tempdir_in("/tmp")?;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700))?;
        let file = dir.path().join("other");
        let held = File::create(&file)?;
        held.try_lock()?;
        std::os::unix::fs::symlink(&file, dir.path().join(READY))?;
        assert!(locked(dir.path(), READY).is_err());
        assert!(lease(dir.path(), READY, true).is_err());
        Ok(())
    }
    #[test]
    fn upload_deadline_does_not_wait_on_a_blocked_pipe() -> Result<()> {
        let mut idle = Command::new("/bin/sleep")
            .arg("15")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let start = std::time::Instant::now();
        let error =
            transfer(&mut idle, &vec![0; 1024 * 1024], Duration::from_millis(100)).unwrap_err();
        assert!(error.to_string().contains("timed out"));
        assert!(start.elapsed() < Duration::from_secs(4));
        assert!(idle.try_wait()?.is_some());
        Ok(())
    }
    #[test]
    fn only_generated_paths_are_pasted() {
        assert!(valid_image("/tmp/cc-clip.abcd123456/image.png"));
        for bad in [
            "/tmp/cc-clip.xx/image.png",
            "/tmp/cc-clip.abcde/../x/image.png",
            "/tmp/cc-clip.abcd123456/image.png\nquit",
        ] {
            assert!(!valid_image(bad));
        }
    }
}
