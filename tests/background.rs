//! Exercise the installed CLI contract without touching the user's shell profiles.
#![cfg(target_os = "macos")]

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};

fn cli(home: &Path, args: &[&str]) -> Result<Output> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_cc-remote-clip"))
        .args(args)
        .env_clear()
        .env("HOME", home)
        .env("CFFIXED_USER_HOME", home)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            anyhow::bail!("{args:?} did not return to the caller");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(child.wait_with_output()?)
}

fn expect(home: &Path, args: &[&str], success: bool, message: &str) -> Result<()> {
    let out = cli(home, args)?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    ensure!(
        out.status.success() == success && text.contains(message),
        "{args:?}: {}: {text}",
        out.status
    );
    Ok(())
}

fn expect_status(home: &Path, label: &str, code: i32) -> Result<()> {
    let out = cli(home, &["status"])?;
    assert_eq!(out.status.code(), Some(code), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout)?,
        format!("Local service: {label}\n")
    );
    Ok(())
}

#[test]
fn background_service_lifecycle() -> Result<()> {
    // A full socket pathname for this HOME would also exceed Darwin's limit.
    let tmp = tempfile::tempdir()?;
    let home = tmp.path().join("test-home-".repeat(12));
    fs::create_dir(&home)?;
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700))?;
    struct Cleanup<'a>(&'a Path);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let _ = cli(self.0, &["stop"]);
        }
    }
    let _cleanup = Cleanup(&home);
    expect_status(&home, "not running", 1)?;
    assert!(fs::read_dir(&home)?.next().is_none()); // Querying a fresh HOME installs nothing.
    expect(&home, &["stop"], true, "not running")?;
    expect(&home, &[], true, "running in the background")?;
    let socket = home.join(".local/share/cc-remote-clip/stop.sock");
    let inode = fs::symlink_metadata(&socket)?.ino();
    expect_status(&home, "running", 0)?;
    // This shell has no hook: doctor fails, but the service is still ready.
    expect(&home, &["doctor"], false, "Local service: running")?;
    expect(&home, &["start"], true, "already running")?;
    assert_eq!(fs::symlink_metadata(&socket)?.ino(), inode);
    expect(&home, &["stop"], true, "cc-remote-clip stopped.")?;
    assert!(!socket.exists());
    expect_status(&home, "not running", 1)?; // An unlocked leftover lease is not a worker.
    expect(&home, &["doctor"], false, "Local service: not running")?;
    expect(&home, &["start"], true, "running in the background")?;
    expect(&home, &[], true, "already running")?;
    expect_status(&home, "running", 0)?;
    expect(&home, &["stop"], true, "cc-remote-clip stopped.")?;
    Ok(())
}

#[test]
fn status_distinguishes_a_transition_from_a_stopped_service() -> Result<()> {
    let home = tempfile::tempdir()?;
    let dir = home.path().join(".local/share/cc-remote-clip");
    fs::create_dir_all(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    let start = fs::File::create(dir.join("start.lock"))?;
    start.set_permissions(fs::Permissions::from_mode(0o600))?;
    start.try_lock()?;
    expect_status(home.path(), "starting or stopping", 1)?;
    assert!(!dir.join("ready.lock").exists());
    start.unlock()?;
    expect_status(home.path(), "not running", 1)
}

#[test]
fn service_commands_reject_host_arguments() -> Result<()> {
    let home = tempfile::tempdir()?;
    for cmd in ["start", "status", "uninstall"] {
        expect(
            home.path(),
            &[cmd, "-C", "/"],
            false,
            "-C is only valid when connecting to a host",
        )?;
        expect(
            home.path(),
            &[cmd, "example"],
            false,
            "Only doctor accepts an additional host name",
        )?;
    }
    assert!(fs::read_dir(home.path())?.next().is_none());
    Ok(())
}

#[test]
fn startup_failure_is_reported_to_the_caller() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    // A file where the private state directory should be must not be replaced.
    let blocked = tmp.path().join(".local");
    fs::write(&blocked, b"keep")?;
    expect(tmp.path(), &[], false, ".local")?;
    assert_eq!(fs::read(blocked)?, b"keep");
    Ok(())
}
