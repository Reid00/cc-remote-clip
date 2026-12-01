//! Remove only the installation containing the running executable.
use anyhow::{Context, Result, ensure};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const PROGRAM: &str = env!("CARGO_PKG_NAME");

enum Installer {
    Cargo(PathBuf),
    Release,
}

fn cargo() -> Command {
    let mut cmd = Command::new("cargo");
    // An uninstall must not depend on the current project's .cargo configuration.
    cmd.current_dir("/");
    cmd
}

fn installer(exe: &Path) -> Result<Installer> {
    let bin = exe.parent().context("Missing executable directory")?;
    let home = PathBuf::from(env::var_os("HOME").context("HOME is not set")?);
    ensure!(home.is_absolute(), "HOME must be an absolute path");
    if bin.file_name() == Some(OsStr::new("bin")) {
        let root = bin.parent().context("Missing installation root")?;
        if root.join(".crates.toml").try_exists()? || root.join(".crates2.json").try_exists()? {
            let list = cargo()
                .args(["install", "--list", "--offline", "--root"])
                .arg(root)
                .output()
                .context("Could not check installation ownership; is Cargo on PATH?")?;
            ensure!(
                list.status.success(),
                "Could not inspect Cargo installation at {}: {}",
                root.display(),
                String::from_utf8_lossy(&list.stderr).trim()
            );
            // Cargo lists a package heading followed by its indented binary names.
            let mut ours = false;
            for line in String::from_utf8(list.stdout)?.lines() {
                if !line.starts_with(char::is_whitespace) {
                    ours = line.starts_with("cc-remote-clip v");
                } else if line.trim() == PROGRAM {
                    ensure!(
                        ours,
                        "This executable belongs to a different Cargo package; use its package manager"
                    );
                    return Ok(Installer::Cargo(root.to_owned()));
                }
            }
        }
    }
    let default = home.join(".local/bin");
    let custom = env::var_os("CC_REMOTE_CLIP_INSTALL_DIR").map(PathBuf::from);
    ensure!(
        std::iter::once(default)
            .chain(custom)
            .any(|p| p.is_absolute() && p.canonicalize().is_ok_and(|d| d == bin)),
        "Unrecognized installation at {}. For a custom release install, set CC_REMOTE_CLIP_INSTALL_DIR to its directory; otherwise use your package manager. Nothing was removed.",
        exe.display()
    );
    Ok(Installer::Release)
}

pub(crate) fn run() -> Result<()> {
    let exe = env::current_exe()?.canonicalize()?;
    let original = exe.symlink_metadata()?;
    ensure!(
        exe.file_name() == Some(OsStr::new(PROGRAM))
            && original.is_file()
            && original.nlink() == 1
            && original.uid() == rustix::process::getuid().as_raw(),
        "Refusing to remove {}: expected a single regular cc-remote-clip executable owned by you",
        exe.display()
    );
    let method = installer(&exe)?;
    crate::service::stop()?;
    crate::setup::uninstall_hooks()?;
    let now = exe.symlink_metadata()?;
    ensure!(
        now.is_file()
            && now.nlink() == 1
            && now.uid() == original.uid()
            && now.dev() == original.dev()
            && now.ino() == original.ino(),
        "{} changed during uninstall; the executable was not removed",
        exe.display()
    );
    match method {
        Installer::Cargo(root) => {
            let status = cargo()
                .args(["uninstall", "--offline", "--root"])
                .arg(root)
                .args(["--bin", PROGRAM, PROGRAM])
                .status()
                .context("Could not run cargo uninstall")?;
            ensure!(status.success(), "cargo uninstall failed ({status})");
        }
        Installer::Release => {
            fs::remove_file(&exe).with_context(|| format!("Could not remove {}", exe.display()))?
        }
    }
    eprintln!(
        "Uninstalled cc-remote-clip from {}. Open a new local terminal.",
        exe.display()
    );
    Ok(())
}
