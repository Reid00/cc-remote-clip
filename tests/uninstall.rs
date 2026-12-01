//! Exercise self-uninstall only on copies in a disposable installation root.
#![cfg(target_os = "macos")]

use anyhow::Result;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

const PROGRAM: &str = "cc-remote-clip";
const BUILT: &str = env!("CARGO_BIN_EXE_cc-remote-clip");

fn command(exe: &Path, home: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.env_clear()
        .env("HOME", home)
        .env("CFFIXED_USER_HOME", home)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
    cmd
}

fn cli(exe: &Path, home: &Path, args: &[&str]) -> Result<Output> {
    Ok(command(exe, home).args(args).output()?)
}

#[test]
fn uninstalls_the_running_release_and_preserves_user_files() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path();
    let bin = home.join(".local/bin");
    fs::create_dir_all(&bin)?;
    let exe = bin.join(PROGRAM);
    fs::copy(BUILT, &exe)?;
    fs::write(bin.join("another-tool"), b"keep")?;
    fs::write(home.join(".zshrc"), b"# my profile\n")?;
    let start = cli(&exe, home, &["start"])?;
    assert!(start.status.success(), "{start:?}");
    let state = home.join(".local/share/cc-remote-clip");
    fs::write(state.join("mine"), b"keep")?;
    assert!(state.join("stop.sock").exists());
    assert!(state.join("ssh-hook.sh").is_file());

    let out = cli(&exe, home, &["uninstall"])?;
    // On failure, never leak this fixture's worker. Do not run uninstall on BUILT.
    if !out.status.success() {
        let _ = cli(Path::new(BUILT), home, &["stop"]);
    }
    assert!(out.status.success(), "{out:?}");
    assert!(!exe.exists());
    assert!(!state.join("stop.sock").exists());
    assert!(!state.join("ssh-hook.sh").exists());
    assert!(
        !home
            .join(".config/fish/conf.d/cc-remote-clip.fish")
            .exists()
    );
    assert_eq!(fs::read(home.join(".zshrc"))?, b"# my profile\n");
    assert_eq!(fs::read(state.join("mine"))?, b"keep");
    assert_eq!(fs::read(bin.join("another-tool"))?, b"keep");
    Ok(())
}

#[test]
fn refuses_unrecognized_executable_and_invalid_arguments_without_changes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path();
    let build = home.join("build");
    fs::create_dir(&build)?;
    let exe = build.join(PROGRAM);
    fs::copy(BUILT, &exe)?;
    for args in [
        &["uninstall"][..],
        &["uninstall", "host"],
        &["uninstall", "-C", "/"],
    ] {
        let out = cli(&exe, home, args)?;
        assert!(!out.status.success(), "{out:?}");
        assert!(exe.is_file());
    }
    assert!(!home.join(".local").exists());
    let out = command(&exe, home)
        .env("CC_REMOTE_CLIP_INSTALL_DIR", &build)
        .arg("uninstall")
        .output()?;
    assert!(out.status.success(), "{out:?}");
    assert!(!exe.exists());
    Ok(())
}

#[test]
fn uses_cargo_to_remove_only_the_tracked_binary_from_its_actual_root() -> Result<()> {
    let home = tempfile::tempdir()?;
    let root = home.path().join("custom cargo root");
    let bin = root.join("bin");
    fs::create_dir_all(&bin)?;
    let exe = bin.join(PROGRAM);
    fs::copy(BUILT, &exe)?;
    fs::write(bin.join("other"), b"keep")?;
    let receipt = root.join(".crates.toml");
    let other = "\"other 1.0.0 (path+file:///fixture)\" = [\"other\"]\n";
    fs::write(
        &receipt,
        format!(
            "[v1]\n{other}\"cc-remote-clip {} (path+file:///fixture)\" = [\"cc-remote-clip\"]\n",
            env!("CARGO_PKG_VERSION")
        ),
    )?;
    let original = fs::read(&receipt)?;
    // A failed Cargo check must not fall back to unlinking a tracked executable.
    let out = command(&exe, home.path())
        .env("PATH", "")
        .arg("uninstall")
        .output()?;
    assert!(!out.status.success());
    assert!(exe.is_file());
    assert_eq!(fs::read(&receipt)?, original);
    let cargo_bin = Path::new(env!("CARGO")).parent().unwrap();
    let out = command(&exe, home.path())
        .env(
            "PATH",
            std::env::join_paths([cargo_bin, Path::new("/usr/bin"), Path::new("/bin")])?,
        )
        .env("CARGO_HOME", home.path().join("cargo-home"))
        .arg("uninstall")
        .output()?;
    assert!(out.status.success(), "{out:?}");
    assert!(!exe.exists());
    assert!(!fs::read_to_string(&receipt)?.contains(PROGRAM));
    assert!(fs::read_to_string(&receipt)?.contains("other 1.0.0"));
    assert_eq!(fs::read(bin.join("other"))?, b"keep");
    Ok(())
}
