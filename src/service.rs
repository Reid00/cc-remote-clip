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
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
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
        "{} 必须是本用户拥有的私有目录（0700），不能是符号链接",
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

// A kernel lease is enough: this service never receives clipboard data or RPCs.
// An unlocked leftover file is *not* a live service. Exiting, SIGKILL, or a
// reboot releases the lock automatically. Never unlink a lease in normal use:
// a recreated pathname could describe a different inode from the live lock.
const READY: &str = "ssh-wrapper-v2.ready.lock";
fn state_dir() -> Option<PathBuf> {
    let home = PathBuf::from(env::var_os("HOME")?);
    home.is_absolute()
        .then(|| home.join(".local/share/cc-remote-clip"))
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
        "服务状态文件不安全或已被替换"
    );
    Ok(file)
}
fn probe(dir: &Path) -> bool {
    let Ok(file) = lease(dir, READY, false) else {
        return false;
    };
    // Shared probes don't make one another look like a running daemon.
    matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock))
}
pub(crate) fn running() -> bool {
    state_dir().is_some_and(|dir| probe(&dir))
}
pub(crate) fn surface(s: &str) -> bool {
    !s.is_empty() && s.len() <= 24 && s.bytes().all(|c| c.is_ascii_alphanumeric())
}
pub(crate) fn enabled() -> bool {
    env::var("GHOSTTY_SURFACE_ID").is_ok_and(|s| surface(&s)) && running()
}

pub(crate) fn serve() -> Result<()> {
    let dir = state_dir().context("HOME 不是绝对路径")?;
    #[cfg(target_os = "macos")]
    crate::setup::prepare_service_dir(&dir)?;
    let start = lease(&dir, "serve-v2.lock", true)?;
    // Serializes first-run edits too. A second invocation is idempotent, not a
    // second daemon, and never unlinks an active service's state.
    if let Err(err) = start.try_lock() {
        if matches!(err, TryLockError::WouldBlock) && probe(&dir) {
            // The daemon only holds a kernel lease. After an in-place upgrade
            // refresh owned shell assets without stopping an existing login.
            #[cfg(target_os = "macos")]
            crate::setup::first_run()?;
            eprintln!(
                "cc-remote-clip is already running. Shell integration has been checked. Open a new local terminal and use ssh as usual."
            );
            return Ok(());
        }
        return Err(err).context("服务正在启动或无法锁定服务目录");
    }
    #[cfg(target_os = "macos")]
    crate::setup::first_run()?;
    ensure_session_root(&location())?;
    let ready = lease(&dir, READY, true)?;
    ready.try_lock().context("无法标记服务就绪")?;
    eprintln!(
        "cc-remote-clip 就绪。在新开的本机终端中照常 ssh 登录，再运行 claude；保持此进程运行，Ctrl+C 停止服务。"
    );
    loop {
        std::thread::park();
    }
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
#[cfg(test)]
fn socket_for(dir: &Path, pid: u32) -> Result<PathBuf> {
    Ok(socket_for_surface(dir, pid, None)?.0)
}
pub(crate) fn socket_for_surface(
    dir: &Path,
    pid: u32,
    expected: Option<&str>,
) -> Result<(PathBuf, fs::Metadata)> {
    private(dir)?;
    let out = Command::new("/usr/sbin/lsof")
        .args(["-nP", "-a", "-p", &pid.to_string(), "-U", "-Fn"])
        .output()?;
    let path = socket_candidate(dir, std::str::from_utf8(&out.stdout)?, expected)?;
    let identity = verify_master(&path, pid)?;
    Ok((path, identity))
}

fn socket_candidate(dir: &Path, listing: &str, expected: Option<&str>) -> Result<PathBuf> {
    let mut sockets = Vec::new();
    for name in listing.lines().filter_map(|l| l.strip_prefix('n')) {
        let p = Path::new(name);
        if p.parent() != Some(dir) {
            continue;
        }
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        // Darwin reports the original bind name, before OpenSSH links the socket.
        let base = name.split('.').next().unwrap_or("");
        if let Some((id, hash)) = base.split_once('-')
            && surface(id)
            && expected.is_none_or(|active| id == active)
            && hash.len() == 40
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            sockets.push(dir.join(base));
        }
    }
    sockets.sort();
    sockets.dedup();
    ensure!(
        sockets.len() == 1,
        "当前 ssh 没有独立复用连接，请确认服务已启动、SSH Include 已生效，然后重新 ssh 登录"
    );
    Ok(sockets.pop().unwrap())
}

/// A per-pane basename is only a hint, not proof. The peer on the socket must
/// confirm it belongs to the foreground SSH PID observed on this exact TTY.
pub(crate) fn verify_master(path: &Path, pid: u32) -> Result<std::fs::Metadata> {
    let m = path.symlink_metadata()?;
    ensure!(
        m.file_type().is_socket() && m.uid() == getuid().as_raw(),
        "非法 SSH socket"
    );
    let out = mux(path).args(["-O", "check", "clip.invalid"]).output()?;
    ensure!(
        out.status.success()
            && String::from_utf8_lossy(&out.stderr).contains(&format!("(pid={pid})")),
        "SSH 主连接已变化，取消粘贴"
    );
    ensure!(
        same_socket(&m, &path.symlink_metadata()?),
        "SSH socket 在核对期间被替换"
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
        .context("远端上传未确认")?;
    ensure!(
        valid_image(path),
        "远端返回的不是预期的图片路径；检查非交互 shell 是否向 stdout 打印了提示"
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
                        "SSH 上传超时，未投递路径",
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
        ensure!(reply.len() < 256, "远端上传确认过长");
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            ensure!(Instant::now() < deadline, "SSH 上传超时，未投递路径");
            std::thread::sleep(Duration::from_millis(10));
        };
        ensure!(
            status.success(),
            "SSH 上传失败 ({status})；请检查 MaxSessions 和远端命令"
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
        assert!(!probe(&state));
        let ready = lease(&state, READY, true)?;
        assert!(!probe(&state));
        ready.try_lock()?;
        assert!(probe(&state));
        // A new terminal can mount/recreate a different /tmp tree while serve is
        // alive. Discovery must survive and the next login must recreate its root.
        fs::rename(&muxes, root.path().join("other-tmp"))?;
        assert!(probe(&state));
        ensure_session_root(&muxes)?;
        assert!(probe(&state));
        drop(ready);
        // A concurrently forked test child can briefly retain the open-file
        // description until exec closes CLOEXEC fds. Wait for the last close.
        let end = Instant::now() + Duration::from_secs(1);
        while probe(&state) {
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
        assert!(!probe(dir.path()));
        assert!(lease(dir.path(), READY, true).is_err());
        assert!(surface("0x1234567890abcdef"));
        assert!(!surface("../other"));
        Ok(())
    }
    #[test]
    fn relay_never_selects_a_different_surface_or_an_ambiguous_connection() {
        let dir = Path::new("/tmp/fixture");
        let hash = "0".repeat(40);
        let listing = format!(
            "n/tmp/fixture/B-{hash}.random\nn/tmp/fixture/A-{hash}.other\nn/tmp/outside/A-{hash}\n"
        );
        assert_eq!(
            socket_candidate(dir, &listing, Some("A")).unwrap(),
            dir.join(format!("A-{hash}"))
        );
        assert!(socket_candidate(dir, &listing, Some("C")).is_err());
        assert!(socket_candidate(dir, &listing, None).is_err());
        assert!(socket_candidate(dir, &format!("n/tmp/fixture/B-{hash}\n"), Some("A")).is_err());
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
        assert!(error.to_string().contains("超时"));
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
    #[test]
    #[ignore = "driven by python3 -I tests/loopback.py --service"]
    fn existing_master() {
        let pid = env::var("CLIP_TEST_PID").unwrap().parse().unwrap();
        let tty = Command::new("/bin/ps")
            .args(["-p", &format!("{pid}"), "-o", "tty="])
            .output()
            .unwrap();
        let tty = format!(
            "/dev/{}",
            String::from_utf8(tty.stdout)
                .unwrap()
                .trim()
                .trim_start_matches("/dev/")
        );
        assert!(is_ssh_on_tty(pid, Path::new(&tty)).unwrap());
        let socket = socket_for(Path::new(&env::var("CLIP_TEST_SOCKETS").unwrap()), pid).unwrap();
        let path = upload(
            &socket,
            &fs::read(env::var("CLIP_TEST_IMAGE").unwrap()).unwrap(),
            4,
        )
        .unwrap();
        println!("PASTE_PATH={path}");
    }
}
