//! Interactive shell integration. Only `serve` and explicit uninstall call this module.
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
const HOOK: &[u8] = include_bytes!("../shell/ssh-hook.sh");
const FISH: &[u8] = include_bytes!("../shell/cc-remote-clip.fish");
const FISH_PATH: &str = "fish/conf.d/cc-remote-clip.fish";
const GHOST_SH: &[u8] = include_bytes!("../shell/ghostty-backend.sh");
const GHOST_FISH: &[u8] = include_bytes!("../shell/cc-remote-clip-ghostty.fish");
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
        Err(e) => Err(e).with_context(|| format!("检查 {}", path.display())),
    }
}

// Walk, don't create_dir_all through a dotfile-manager symlink. For a custom
// ZDOTDIR / XDG_CONFIG_HOME outside HOME, start at the common trusted ancestor.
fn directory(home: &Path, dir: &Path, create: bool) -> Result<bool> {
    ensure!(
        dir.is_absolute() && !dir.components().any(|c| c == Component::ParentDir),
        "{} 不是安全的绝对目录",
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
                    "不会在非本用户目录内创建 {}",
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
            "{} 是符号链接、非本用户目录或允许他人写入，未改动",
            here.display()
        );
        owner = Some(m.uid());
    }
    ensure!(owner == Some(uid), "{} 不属于本用户", dir.display());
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
        "{} 不是本用户可安全修改的普通文件（可能由 dotfile 工具管理）",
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
        ensure!(&read(path)? == old, "{} 已变化，未删除", path.display());
        fs::remove_file(path)?;
        return Ok(true);
    };
    let mut tmp = NamedTempFile::new_in(path.parent().unwrap())?;
    tmp.write_all(data)?;
    tmp.as_file().set_permissions(Permissions::from_mode(
        old.as_ref().map_or(0o600, |f| f.mode),
    ))?;
    tmp.as_file().sync_all()?;
    ensure!(&read(path)? == old, "{} 已变化，未覆盖", path.display());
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
        "{} 内容不同，保留你的文件",
        path.display()
    );
    replace(path, &old, install.then_some(data))
}

// Wrap the existing hook verbatim in a function: its early returns and custom
// ssh protections still apply. Then independently configure Ghostty's backend.
fn shell_asset(path: &Path, install: bool) -> Result<bool> {
    let data = [
        b"_cc_remote_clip_init() {\n".as_slice(),
        HOOK,
        b"}\n_cc_remote_clip_init\nunset -f _cc_remote_clip_init\n",
        HOOK_EXTRA,
        GHOST_SH,
    ]
    .concat();
    let old = read(path)?;
    ensure!(
        old.is_none() || matches!(bytes(&old), Some(v) if v == data || v == HOOK),
        "{} 内容不同，保留你的 shell 接入",
        path.display()
    );
    replace(path, &old, install.then_some(data.as_slice()))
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
                "{} 是其他 SSH 程序，未替换",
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

// A receipt of the exact previous target lets a later serve from a different
// install root update OUR link, but never repoint a symlink edited by the user.
fn program_link(dir: &Path, exe: &Path, install: bool) -> Result<bool> {
    const HEADER: &[u8] = b"cc-remote-clip link target\n";
    let link = dir.join(PROGRAM);
    let receipt = dir.join("link-target");
    let saved = read(&receipt)?;
    let expected = if let Some(data) = bytes(&saved) {
        let target = data.strip_prefix(HEADER).context("无法识别 link-target")?;
        let p = Path::new(OsStr::from_bytes(target));
        ensure!(p.is_absolute(), "link-target 已修改");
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
                "{} 不是本工具的链接",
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
            "{} 已指向其他位置，保留链接",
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
            "{} 的接入标记已修改或重复，未改动",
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
        "{} 的接入标记不完整，未改动",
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
        eprintln!("cc-remote-clip：{err:#}");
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
        let home = PathBuf::from(env::var_os("HOME").context("HOME 未设置")?);
        ensure!(home.is_absolute(), "HOME 不是绝对路径");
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
            .with_context(|| format!("请检查 {}（不自动改写受管理的配置）", path.display())),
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
            ensure!(exe.is_absolute(), "可执行文件需要绝对路径");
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

// v0.1 migration: byte-exact fingerprints, not templates to install. Never
// restore .cc-remote-clip-config.before or delete user-modified files.
const NAME: &str = "CC Remote Image.workflow";
const INFO: &[u8] = include_bytes!("../macos/CC Remote Image.workflow/Contents/Info.plist");
const FLOW: &str = include_str!("../macos/CC Remote Image.workflow/Contents/document.wflow");
const SSH: &str = include_str!("../macos/ssh.conf");
const INCLUDE: &[u8] = b"Include ~/.ssh/cc-clip.conf\n";
const OLD_BIN: &str = "$HOME/.cargo/bin/cc-remote-clip";
const BIN: &str = "$HOME/.ssh/cc-clip-bin";
fn original(file: &Option<File>, template: &str) -> bool {
    bytes(file)
        .is_some_and(|b| b == template.as_bytes() || b == template.replace(OLD_BIN, BIN).as_bytes())
}
fn retire_ssh(home: &Path) -> Result<bool> {
    let ssh = home.join(".ssh");
    if !directory(home, &ssh, false)? {
        return Ok(false);
    }
    let path = ssh.join("cc-clip.conf");
    let conf = read(&path)?;
    if conf.is_none() {
        // An orphaned Include or link has no asset fingerprint. Tell the user
        // where to look instead of mistaking their own configuration for ours.
        let config = ssh.join("config");
        if metadata(&ssh.join("cc-clip-bin"))?.is_some()
            || (metadata(&config)?.is_some_and(|m| m.is_file())
                && find(&fs::read(&config)?.to_ascii_lowercase(), b"cc-clip.conf").is_some())
        {
            eprintln!(
                "{} 中可能留有旧版 Include 或 cc-clip-bin，无法确认归属，请手动检查。",
                ssh.display()
            );
        }
        return Ok(false);
    }
    ensure!(
        original(&conf, SSH),
        "{} 已修改，保留原有 SSH 接入，请手动检查",
        path.display()
    );
    let path_config = ssh.join("config");
    let config = read(&path_config)?;
    if let Some(text) = bytes(&config) {
        let rest = text.strip_prefix(INCLUDE);
        ensure!(
            find(&rest.unwrap_or(text).to_ascii_lowercase(), b"cc-clip.conf").is_none(),
            "{} 有自定义 Include，保留原有 SSH 接入，请手动检查",
            path_config.display()
        );
        if let Some(rest) = rest {
            // Remove only the exact line v0.1 prepended, not the user's edits
            // since installation. Don't even read the backup to restore it.
            let created =
                rest.is_empty() && metadata(&ssh.join(".cc-remote-clip-config.before"))?.is_none();
            replace(&path_config, &config, (!created).then_some(rest))?;
        }
    }
    replace(&path, &conf, None)
}
fn retire_workflow(home: &Path, domain: &str) -> Result<bool> {
    let bundle = home.join("Library/Services").join(NAME);
    if !directory(home, &bundle, false)? {
        return Ok(false);
    }
    let dir = bundle.join("Contents");
    ensure!(
        directory(home, &dir, false)?
            && fs::read_dir(&bundle)?.count() == 1
            && fs::read_dir(&dir)?.count() == 2,
        "{} 并非未修改的旧版快速操作，已保留；请手动检查快捷键",
        bundle.display()
    );
    let info_path = dir.join("Info.plist");
    let flow_path = dir.join("document.wflow");
    let info = read(&info_path)?;
    let flow = read(&flow_path)?;
    ensure!(
        bytes(&info) == Some(INFO) && original(&flow, FLOW),
        "{} 已修改，保留快速操作和快捷键",
        bundle.display()
    );
    shortcut(domain, true)?; // Only a verified v0.1 bundle warrants changing this preference.
    replace(&info_path, &info, None)?;
    replace(&flow_path, &flow, None)?;
    fs::remove_dir(dir)?;
    fs::remove_dir(bundle)?;
    Ok(true)
}
fn shortcut(domain: &str, owned_workflow: bool) -> Result<bool> {
    use objc2::AnyThread;
    use objc2_foundation::{NSDictionary, NSMutableDictionary, NSString, NSUserDefaults};
    let name = NSString::from_str(domain);
    let prefs = NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&name))
        .context("无法读取旧快捷键")?;
    let key = NSString::from_str("NSUserKeyEquivalents");
    let menu = NSString::from_str("CC Remote Image");
    // dictionaryForKey: can inherit a GLOBAL default. Read this domain alone.
    let Some(value) = prefs
        .persistentDomainForName(&name)
        .and_then(|d| d.objectForKey(&key))
    else {
        return Ok(false);
    };
    let existing = value
        .downcast_ref::<NSDictionary>()
        .context("旧快捷键格式不兼容，请手动检查")?;
    let Some(chord) = existing.objectForKey(&menu) else {
        return Ok(false);
    };
    if !owned_workflow {
        eprintln!(
            "Ghostty 仍有 CC Remote Image 菜单快捷键，无法确认其归属，已保留；若与 Ctrl+V 冲突，请手动解除。"
        );
        return Ok(false);
    }
    if chord.downcast_ref::<NSString>() != Some(&*NSString::from_str("^v")) {
        eprintln!("CC Remote Image 的自定义快捷键已保留，请在系统设置中手动检查。");
        return Ok(false);
    }
    ensure!(
        !prefs.objectIsForcedForKey_inDomain(&key, &name),
        "旧快捷键由系统策略管理，未改动"
    );
    let remaining = NSMutableDictionary::dictionaryWithDictionary(existing);
    remaining.removeObjectForKey(&menu);
    if remaining.count() == 0 {
        prefs.removeObjectForKey(&key); // The sole entry was our old shortcut.
    } else {
        // SAFETY: the unmodified entries came from this property-list dictionary.
        unsafe { prefs.setObject_forKey(Some(&remaining), &key) };
    }
    ensure!(prefs.synchronize(), "无法保存旧快捷键的更改");
    Ok(true)
}
fn migrate(home: &Path, exe: &Path, domain: &str) -> bool {
    let workflow = report(retire_workflow(home, domain));
    if !workflow {
        report(shortcut(domain, false));
    }
    let ssh = report(retire_ssh(home));
    // A modified workflow/config could still use this link. Never take it out
    // from underneath them, or remove a similarly named unrelated program.
    if workflow || ssh {
        report((|| {
            let dir = home.join(".ssh");
            if !directory(home, &dir, false)?
                || metadata(&dir.join("cc-clip.conf"))?.is_some()
                || metadata(&home.join("Library/Services").join(NAME))?.is_some()
            {
                return Ok(false);
            }
            let link = dir.join("cc-clip-bin");
            let Some(m) = metadata(&link)? else {
                return Ok(false);
            };
            let target = fs::read_link(&link)
                .with_context(|| format!("{} 不是旧版链接，未删除", link.display()))?;
            ensure!(
                m.uid() == rustix::process::getuid().as_raw()
                    && target.is_absolute()
                    && (target.as_path() == exe
                        || target == home.join(".cargo/bin").join(PROGRAM)
                        || target == home.join(".local/bin").join(PROGRAM)),
                "{} 不指向可确认的安装位置，为保留自定义链接，请手动检查",
                link.display()
            );
            fs::remove_file(link)?;
            Ok(true)
        })());
    }
    workflow
}

fn configure(install: bool) -> Result<()> {
    let shells = Shells::from_env()?;
    let exe = env::current_exe()?.canonicalize()?;
    if migrate(&shells.home, &exe, "com.mitchellh.ghostty") {
        objc2_app_kit::NSUpdateDynamicServices();
    }
    if shells.hooks(&exe, install)? {
        eprintln!(
            "{}。请新开本机终端并重新 ssh 登录；已有 SSH 会话不受影响。",
            if install {
                "已配置交互式 shell 的 ssh 接入"
            } else {
                "已移除可识别的 shell 接入"
            }
        );
    }
    Ok(())
}
/// Validate ancestors before creating/opening the service's stable private leases.
pub(crate) fn prepare_service_dir(path: &Path) -> Result<()> {
    let shells = Shells::from_env()?;
    ensure!(path == shells.home.join(SHARE), "无效的服务目录");
    directory(&shells.home, path, true)?;
    Ok(())
}
pub(crate) fn first_run() -> Result<()> {
    configure(true)
}

pub(crate) fn uninstall_hooks() -> Result<()> {
    configure(false)
}
