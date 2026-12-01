//! Interactive shell integration. Startup and explicit uninstall call this module.
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, ensure};
use std::env;
use std::ffi::OsStr;
use std::fs::{self, Metadata, Permissions};
use std::io::{ErrorKind, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};
use tempfile::NamedTempFile;

const SHARE: &str = ".local/share/cc-remote-clip";
const PROGRAM: &str = "cc-remote-clip";
const HOOK: &[u8] = include_bytes!("setup/hooks/ssh-hook.sh");
const FISH: &[u8] = include_bytes!("setup/hooks/cc-remote-clip.fish");
const FISH_PATH: &str = "fish/conf.d/cc-remote-clip.fish";
const GHOST_SH: &[u8] = include_bytes!("setup/hooks/ghostty-backend.sh");
const GHOST_FISH: &[u8] = include_bytes!("setup/hooks/cc-remote-clip-ghostty.fish");
const GHOST_FISH_PATH: &str = "fish/conf.d/cc-remote-clip-ghostty.fish";
const HOOK_EXTRA: &[u8] = b"\n# cc-remote-clip: Ghostty's PATH-based ssh backend (also works after first-prompt initialization).\n";
const PROFILES: [&str; 3] = [".bash_profile", ".bash_login", ".profile"];
const BEGIN: &[u8] = b"# >>> cc-remote-clip >>>";
const END: &[u8] = b"# <<< cc-remote-clip <<<";
const CREATED: &[u8] = b"# cc-remote-clip: created this startup file\n";
const SEPARATOR: &[u8] = b"\n# cc-remote-clip: added preceding newline\n";
// .profile can also be read by other shells: keep the guard POSIX-compatible.
const BLOCK: &[u8] = br#"# >>> cc-remote-clip >>>
case $- in *i*)
    if [ -n "${BASH_VERSION-}${ZSH_VERSION-}" ] && [ -r "$HOME/.local/share/cc-remote-clip/ssh-hook.sh" ]; then
        . "$HOME/.local/share/cc-remote-clip/ssh-hook.sh"
    fi ;;
esac
# <<< cc-remote-clip <<<
"#;

fn metadata(path: &Path) -> Result<Option<Metadata>> {
    match path.symlink_metadata() {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("could not inspect {}", path.display())),
    }
}

// Walk, don't create_dir_all through a dotfile-manager symlink. For a custom
// ZDOTDIR / XDG_CONFIG_HOME outside HOME, start at the common trusted ancestor.
fn directory(home: &Path, dir: &Path, create: bool) -> Result<bool> {
    ensure!(
        dir.is_absolute() && !dir.components().any(|c| c == Component::ParentDir),
        "{} is not a safe absolute directory path",
        dir.display()
    );
    let base = home.ancestors().find(|p| dir.starts_with(p)).unwrap();
    let uid = rustix::process::getuid().as_raw();
    let mut owner = None;
    let ancestors: Vec<_> = dir.ancestors().filter(|p| p.starts_with(base)).collect();
    for here in ancestors.into_iter().rev() {
        let m = match metadata(here)? {
            Some(m) => m,
            None if !create => return Ok(false),
            None => {
                ensure!(
                    owner == Some(uid),
                    "refusing to create {} in a directory you do not own",
                    here.display()
                );
                fs::DirBuilder::new().mode(0o700).create(here)?;
                here.symlink_metadata()?
            }
        };
        ensure!(
            m.is_dir()
                && (m.uid() == uid || m.uid() == 0)
                && (m.mode() & 0o022 == 0 || (m.uid() == 0 && m.mode() & 0o1000 != 0)),
            "left {} unchanged: expected a directory (not a symlink) owned by you or root with safe write permissions",
            here.display()
        );
        owner = Some(m.uid());
    }
    ensure!(owner == Some(uid), "you do not own {}", dir.display());
    Ok(true)
}

#[derive(PartialEq)]
struct File {
    bytes: Vec<u8>,
    mode: u32,
    inode: u64,
}
fn read(path: &Path) -> Result<Option<File>> {
    let Some(m) = metadata(path)? else {
        return Ok(None);
    };
    ensure!(
        m.is_file()
            && m.nlink() == 1
            && m.uid() == rustix::process::getuid().as_raw()
            && m.mode() & 0o200 != 0
            && m.mode() & 0o7022 == 0,
        "{} is not a regular file you can safely modify (it may be managed by a dotfile tool)",
        path.display()
    );
    Ok(Some(File {
        bytes: fs::read(path)?,
        mode: m.mode() & 0o777,
        inode: m.ino(),
    }))
}
fn bytes(file: &Option<File>) -> Option<&[u8]> {
    file.as_ref().map(|f| f.bytes.as_slice())
}
// Preserve all bytes outside the managed text and the existing Unix mode. A
// concurrent edit, new file, link, device, read-only file, etc. isn't ours.
fn replace(path: &Path, old: &Option<File>, new: Option<&[u8]>) -> Result<bool> {
    if bytes(old) == new {
        return Ok(false);
    }
    let Some(data) = new else {
        ensure!(
            &read(path)? == old,
            "{} changed; refusing to delete it",
            path.display()
        );
        fs::remove_file(path)?;
        return Ok(true);
    };
    let mut tmp = NamedTempFile::new_in(path.parent().unwrap())?;
    tmp.write_all(data)?;
    tmp.as_file().set_permissions(Permissions::from_mode(
        old.as_ref().map_or(0o600, |f| f.mode),
    ))?;
    tmp.as_file().sync_all()?;
    ensure!(
        &read(path)? == old,
        "{} changed; refusing to overwrite it",
        path.display()
    );
    if old.is_some() {
        tmp.persist(path)?;
    } else {
        tmp.persist_noclobber(path)?;
    }
    Ok(true)
}
fn asset(path: &Path, data: &[u8], install: bool) -> Result<bool> {
    let old = read(path)?;
    ensure!(
        old.is_none() || bytes(&old) == Some(data),
        "{} has different contents; keeping your file",
        path.display()
    );
    replace(path, &old, install.then_some(data))
}

// Keep the standard hook's early returns local so Ghostty's backend setup still runs.
fn shell_asset(path: &Path, install: bool) -> Result<bool> {
    let data = [
        b"_cc_remote_clip_init() {\n".as_slice(),
        HOOK,
        b"}\n_cc_remote_clip_init\nunset -f _cc_remote_clip_init\n",
        HOOK_EXTRA,
        GHOST_SH,
    ]
    .concat();
    asset(path, &data, install)
}

fn backend_link(home: &Path, base: &Path, install: bool) -> Result<bool> {
    let dir = base.join("ghostty-bin");
    if !directory(home, &dir, install)? {
        return Ok(false);
    }
    let link = dir.join("ssh");
    let target = Path::new("../cc-remote-clip");
    let changed = match metadata(&link)? {
        None if install => {
            symlink(target, &link)?;
            true
        }
        None => false,
        Some(m) => {
            ensure!(
                m.is_symlink()
                    && m.uid() == rustix::process::getuid().as_raw()
                    && fs::read_link(&link)? == target,
                "{} is not cc-remote-clip's SSH link; leaving it unchanged",
                link.display()
            );
            if !install {
                fs::remove_file(&link)?;
            }
            !install
        }
    };
    if !install && fs::read_dir(&dir)?.next().is_none() {
        fs::remove_dir(dir)?;
    }
    Ok(changed)
}

// On startup the previous target receipt lets a new install root update our
// link, but never repoint a symlink edited by the user.
fn program_link(dir: &Path, exe: &Path, install: bool) -> Result<bool> {
    const HEADER: &[u8] = b"cc-remote-clip link target\n";
    let link = dir.join(PROGRAM);
    let receipt = dir.join("link-target");
    let saved = read(&receipt)?;
    let expected = if let Some(data) = bytes(&saved) {
        let target = data
            .strip_prefix(HEADER)
            .context("unrecognized link-target format")?;
        let p = Path::new(OsStr::from_bytes(target));
        ensure!(p.is_absolute(), "link-target has been modified");
        Some(p)
    } else {
        None
    };
    let target = match metadata(&link)? {
        // The user may have installed their binary directly in the stable directory.
        Some(m)
            if m.is_file()
                && expected.is_none()
                && (!install || link.canonicalize()?.as_path() == exe) =>
        {
            return Ok(false);
        }
        Some(m) => {
            ensure!(
                m.is_symlink() && m.uid() == rustix::process::getuid().as_raw(),
                "{} is not a link managed by cc-remote-clip",
                link.display()
            );
            Some(fs::read_link(&link)?)
        }
        None => None,
    };
    if let Some(target) = target.as_deref() {
        if expected.is_none() && (!install || target == exe) {
            return Ok(false); // Already usable, but we didn't create it. Don't adopt it.
        }
        ensure!(
            Some(target) == expected,
            "{} now points elsewhere; keeping the link",
            link.display()
        );
    }
    if install {
        if target.as_deref() == Some(exe) {
            return Ok(false);
        }
        if target.is_some() {
            let stage = tempfile::tempdir_in(dir)?;
            let new = stage.path().join("link");
            symlink(exe, &new)?;
            fs::rename(new, link)?;
        } else {
            symlink(exe, link)?;
        }
        replace(
            &receipt,
            &saved,
            Some(&[HEADER, exe.as_os_str().as_bytes()].concat()),
        )?;
        Ok(true)
    } else {
        if target.is_some() {
            fs::remove_file(link)?;
        }
        replace(&receipt, &saved, None)
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}
fn rc(path: &Path, install: bool) -> Result<bool> {
    let old = read(path)?;
    let text = bytes(&old).unwrap_or_default();
    if let Some(i) = find(text, BEGIN) {
        let suffix = text[i..].strip_prefix(BLOCK);
        ensure!(
            (i == 0 || text[i - 1] == b'\n')
                && find(&text[..i], END).is_none()
                && suffix.is_some_and(|s| find(s, BEGIN).is_none() && find(s, END).is_none()),
            "{} has modified or duplicate shell integration markers; leaving the file unchanged",
            path.display()
        );
        if install {
            return Ok(false);
        }
        let suffix = suffix.unwrap();
        let prefix = &text[..i];
        if prefix == CREATED && suffix.is_empty() {
            return replace(path, &old, None);
        }
        let mut prefix: &[u8] = if prefix == CREATED { b"" } else { prefix };
        if let Some(before) = prefix.strip_suffix(SEPARATOR) {
            // Keep a line boundary if the user subsequently appended shell code.
            prefix = if suffix.is_empty() || suffix.starts_with(b"\n") {
                before
            } else {
                &prefix[..before.len() + 1]
            };
        }
        return replace(path, &old, Some(&[prefix, suffix].concat()));
    }
    ensure!(
        find(text, END).is_none()
            && find(text, CREATED).is_none()
            && find(text, SEPARATOR).is_none(),
        "{} has incomplete shell integration markers; leaving the file unchanged",
        path.display()
    );
    if !install {
        return Ok(false);
    }
    let header = if old.is_none() {
        CREATED
    } else if !text.is_empty() && !text.ends_with(b"\n") {
        SEPARATOR
    } else {
        b""
    };
    replace(path, &old, Some(&[text, header, BLOCK].concat()))
}

fn report(result: Result<bool>) -> bool {
    result.unwrap_or_else(|err| {
        eprintln!("cc-remote-clip: {err:#}");
        false
    })
}
struct Shells {
    home: PathBuf,
    zdot: PathBuf,
    xdg: PathBuf,
}
impl Shells {
    fn from_env() -> Result<Self> {
        let home = PathBuf::from(env::var_os("HOME").context("HOME is not set")?);
        ensure!(home.is_absolute(), "HOME must be an absolute path");
        let zdot = env::var_os("ZDOTDIR")
            .filter(|p| !p.is_empty())
            .map_or_else(|| home.clone(), PathBuf::from);
        let xdg = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        Ok(Self { home, zdot, xdg })
    }
    fn startup(&self, path: PathBuf, install: bool, fish: bool) -> bool {
        report(
            (|| {
                if !directory(&self.home, path.parent().unwrap(), install)? {
                    return Ok(false);
                }
                if fish {
                    let data = if path.ends_with(GHOST_FISH_PATH) {
                        GHOST_FISH
                    } else {
                        FISH
                    };
                    asset(&path, data, install)
                } else {
                    rc(&path, install)
                }
            })()
            .with_context(|| {
                format!(
                    "check {} manually (managed configuration is not overwritten)",
                    path.display()
                )
            }),
        )
    }
    fn login_profile(&self) -> Result<PathBuf> {
        // Bash reads just the FIRST readable login profile. Never introduce a
        // higher-priority file that hides the user's .bash_login or .profile.
        for name in PROFILES {
            let p = self.home.join(name);
            if let Some(m) = metadata(&p)? {
                if m.is_file() && fs::File::open(&p).is_err() {
                    continue;
                }
                // For a link or special file, don't read through it or try to
                // supersede it: startup() will emit the manual setup notice.
                return Ok(p);
            }
        }
        Ok(self.home.join(".profile"))
    }
    fn hooks(&self, exe: &Path, install: bool) -> Result<bool> {
        let dir = self.home.join(SHARE);
        let mut changed = false;
        if install {
            ensure!(exe.is_absolute(), "the executable path must be absolute");
            directory(&self.home, &dir, true)?;
            // Don't wire new shells to an unknown script or executable.
            changed |= program_link(&dir, exe, true)?;
            changed |= backend_link(&self.home, &dir, true)?;
            changed |= shell_asset(&dir.join("ssh-hook.sh"), true)?;
        }
        changed |= self.startup(self.zdot.join(".zshrc"), install, false);
        changed |= self.startup(self.home.join(".bashrc"), install, false);
        if install {
            changed |= self.startup(self.login_profile()?, true, false);
        } else {
            for name in PROFILES {
                changed |= self.startup(self.home.join(name), false, false);
            }
            if self.zdot != self.home {
                changed |= self.startup(self.home.join(".zshrc"), false, false);
            }
        }
        for name in [FISH_PATH, GHOST_FISH_PATH] {
            changed |= self.startup(self.xdg.join(name), install, true);
            let default = self.home.join(".config");
            if !install && default != self.xdg {
                changed |= self.startup(default.join(name), false, true);
            }
        }
        if !install && directory(&self.home, &dir, false)? {
            changed |= report(backend_link(&self.home, &dir, false));
            changed |= report(shell_asset(&dir.join("ssh-hook.sh"), false));
            changed |= report(program_link(&dir, exe, false));
            if fs::read_dir(&dir)?.next().is_none() {
                fs::remove_dir(dir)?;
            }
        }
        Ok(changed)
    }
}

fn configure(install: bool) -> Result<()> {
    let shells = Shells::from_env()?;
    let exe = env::current_exe()?.canonicalize()?;
    if shells.hooks(&exe, install)? {
        eprintln!(
            "{}. Open a new local terminal and reconnect over SSH. Existing SSH sessions are unaffected.",
            if install {
                "Configured SSH integration for interactive shells"
            } else {
                "Removed shell integration managed by cc-remote-clip"
            }
        );
    }
    Ok(())
}
/// Validate ancestors before creating/opening the service's stable private leases.
pub(crate) fn prepare_service_dir(path: &Path) -> Result<()> {
    let shells = Shells::from_env()?;
    ensure!(path == shells.home.join(SHARE), "invalid service directory");
    directory(&shells.home, path, true)?;
    Ok(())
}
pub(crate) fn first_run() -> Result<()> {
    configure(true)
}

pub(crate) fn uninstall_hooks() -> Result<()> {
    configure(false)
}
