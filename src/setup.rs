//! Per-user desktop integration, on explicit service startup (never during a Cargo build).
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, bail, ensure};
use std::fs::{self, Permissions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

const NAME: &str = "CC Remote Image.workflow";
const INFO: &[u8] = include_bytes!("../macos/CC Remote Image.workflow/Contents/Info.plist");
const FLOW: &str = include_str!("../macos/CC Remote Image.workflow/Contents/document.wflow");
const SSH: &str = include_str!("../macos/ssh.conf");
const INCLUDE: &str = "Include ~/.ssh/cc-clip.conf";
const OLD_BIN: &str = "$HOME/.cargo/bin/cc-remote-clip";
const BIN: &str = "$HOME/.ssh/cc-clip-bin";

// Never follow a symlink or replace a device/pipe when installing regular files.
fn contents(path: &Path) -> Result<Option<Vec<u8>>> {
    match path.symlink_metadata() {
        Ok(m) if m.is_file() => Ok(Some(fs::read(path)?)),
        Ok(_) => bail!("{} 不是普通文件，不会覆盖", path.display()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
fn directory(path: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    ensure!(
        path.symlink_metadata()?.is_dir(),
        "{} 不是普通目录，不会写入",
        path.display()
    );
    Ok(())
}
fn write_atomic(path: &Path, data: &[u8], mode: u32, replace: bool) -> Result<()> {
    let mut tmp = NamedTempFile::new_in(path.parent().unwrap())?;
    tmp.write_all(data)?;
    tmp.as_file()
        .set_permissions(Permissions::from_mode(mode))?;
    tmp.as_file().sync_all()?;
    if replace {
        tmp.persist(path)?;
    } else {
        tmp.persist_noclobber(path)?;
    }
    Ok(())
}
// Recognize the exact assets from the old shell installer; never clobber local edits.
fn asset(path: &Path, data: &[u8], previous: Option<&[u8]>) -> Result<bool> {
    let old = contents(path)?;
    if old.as_deref() == Some(data) {
        return Ok(false);
    }
    ensure!(
        old.is_none() || old.as_deref() == previous,
        "{} 已存在且内容不同，为保留你的修改，未覆盖",
        path.display()
    );
    write_atomic(path, data, 0o600, old.is_some())?;
    Ok(true)
}
fn bin_link(link: &Path, exe: &Path) -> Result<()> {
    match fs::read_link(link) {
        Ok(old) if old == exe => Ok(()),
        Ok(old) => {
            // This name belongs to us only if it already points to the program.
            ensure!(
                old.is_absolute() && old.file_name() == exe.file_name(),
                "{} 已指向其他程序，不会替换",
                link.display()
            );
            let staging = tempfile::tempdir_in(link.parent().unwrap())?;
            let new = staging.path().join("bin");
            symlink(exe, &new)?;
            fs::rename(new, link)?;
            Ok(())
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(symlink(exe, link)?),
        Err(e) => Err(e).with_context(|| format!("{} 不是本工具的符号链接", link.display())),
    }
}
fn has_initial_include(config: &[u8]) -> bool {
    // A matching line inside `Host`/`Match` does not enable all plain SSH logins.
    let first = config
        .split(|&b| b == b'\n')
        .map(|l| l.trim_ascii())
        .find(|l| !l.is_empty() && !l.starts_with(b"#"));
    first.is_some_and(|line| {
        let mut words = line
            .split(|b| b.is_ascii_whitespace())
            .filter(|w| !w.is_empty());
        words
            .next()
            .is_some_and(|w| w.eq_ignore_ascii_case(b"Include"))
            && words.next() == Some(b"~/.ssh/cc-clip.conf".as_slice())
            && words.next().is_none_or(|w| w.starts_with(b"#"))
    })
}
fn include(ssh: &Path) -> Result<bool> {
    let config = ssh.join("config");
    // Dotfile-managed symlinks stay intact. Accept an already configured link,
    // but don't silently edit some other repository through it.
    if config.is_symlink() {
        ensure!(
            fs::metadata(&config)?.is_file() && has_initial_include(&fs::read(&config)?),
            "{} 是符号链接，未改动；请在其目标文件开头加入 `{INCLUDE}`",
            config.display()
        );
        return Ok(false);
    }
    let original = contents(&config)?;
    let old = original.as_deref().unwrap_or_default();
    if has_initial_include(old) {
        return Ok(false);
    }
    let mut mode = 0o600;
    if original.is_some() {
        let meta = config.metadata()?;
        ensure!(
            meta.uid() == rustix::process::getuid().as_raw() && meta.nlink() == 1,
            "{} 的所有者或硬链接不适合自动改写；请手动加入 `{INCLUDE}`",
            config.display()
        );
        mode = meta.mode() & 0o777;
        ensure!(
            mode & 0o022 == 0,
            "{} 允许其他用户写入，未改动",
            config.display()
        );
        asset(&ssh.join(".cc-remote-clip-config.before"), old, None)?;
    }
    let mut new = format!("{INCLUDE}\n").into_bytes();
    new.extend_from_slice(old);
    ensure!(
        contents(&config)? == original,
        "SSH 配置在安装期间变化，请重新启动"
    );
    write_atomic(&config, &new, mode, original.is_some())?;
    Ok(true)
}
fn workflow(services: &Path) -> Result<bool> {
    let bundle = services.join(NAME);
    let flow = FLOW.replace(OLD_BIN, BIN);
    match bundle.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => {
            // Don't expose a half-installed bundle to the macOS Services scanner.
            let staging = tempfile::tempdir_in(services)?;
            let dir = staging.path().join("Contents");
            directory(&dir)?;
            asset(&dir.join("document.wflow"), flow.as_bytes(), None)?;
            asset(&dir.join("Info.plist"), INFO, None)?;
            fs::rename(staging.path(), bundle)?;
            Ok(true)
        }
        Ok(meta) => {
            let dir = bundle.join("Contents");
            ensure!(
                meta.is_dir()
                    && dir.symlink_metadata()?.is_dir()
                    && contents(&dir.join("Info.plist"))?.as_deref() == Some(INFO),
                "{} 已存在且不是本工具的快速操作，未覆盖",
                bundle.display()
            );
            asset(
                &dir.join("document.wflow"),
                flow.as_bytes(),
                Some(FLOW.as_bytes()),
            )
        }
        Err(e) => Err(e.into()),
    }
}
fn install_files(home: &Path, exe: &Path) -> Result<bool> {
    ensure!(home.is_absolute() && exe.is_absolute(), "需要绝对路径");
    let ssh = home.join(".ssh");
    directory(&ssh)?;
    bin_link(&ssh.join("cc-clip-bin"), exe)?;
    let services = home.join("Library/Services");
    directory(&services)?;
    let mut changed = workflow(&services)?;
    changed |= asset(
        &ssh.join("cc-clip.conf"),
        SSH.replace(OLD_BIN, BIN).as_bytes(),
        Some(SSH.as_bytes()),
    )?;
    changed |= include(&ssh)?;
    Ok(changed)
}

pub(crate) fn first_run() -> Result<()> {
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME 未设置")?);
    let changed = install_files(&home, &std::env::current_exe()?)
        .context("配置本机 SSH 和 Ghostty 快速操作")?;
    let shortcut = shortcut_for("com.mitchellh.ghostty")?;
    if changed || shortcut {
        objc2_app_kit::NSUpdateDynamicServices();
        eprintln!(
            "已配置本机 SSH 和 Ghostty 快速操作。若 Ghostty 已经打开而快捷键未出现，请退出并重新打开 Ghostty。"
        );
    }
    Ok(())
}

// NSKeyEquivalent in a Services declaration is a Command-key default. Use an
// actual app-scoped menu shortcut for Control+V; don't edit the global keymap.
fn shortcut_for(domain: &str) -> Result<bool> {
    use objc2::AnyThread;
    use objc2::runtime::AnyObject;
    use objc2_foundation::{NSMutableDictionary, NSString, NSUserDefaults};
    let name = NSString::from_str(domain);
    let prefs = NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&name))
        .context("无法读取应用快捷键偏好")?;
    let key = NSString::from_str("NSUserKeyEquivalents");
    let menu = NSString::from_str("CC Remote Image");
    let chord = NSString::from_str("^v");
    let items = if let Some(existing) = prefs.dictionaryForKey(&key) {
        if let Some(v) = existing.objectForKey(&menu) {
            if v.downcast_ref::<NSString>() != Some(&*chord) {
                eprintln!(
                    "CC Remote Image 已有自定义快捷键，已保留；请使用现有按键或在系统设置中改为 Control+V。"
                );
            }
            return Ok(false);
        }
        if existing
            .to_vecs()
            .1
            .iter()
            .any(|v| v.downcast_ref::<NSString>() == Some(&*chord))
        {
            eprintln!(
                "Ghostty 已把 Control+V 分配给其他菜单项，未抢占；可从‘服务 → CC Remote Image’粘贴。"
            );
            return Ok(false);
        }
        NSMutableDictionary::dictionaryWithDictionary(&existing)
    } else {
        ensure!(
            prefs.objectForKey(&key).is_none(),
            "现有菜单快捷键格式不兼容，未覆盖"
        );
        NSMutableDictionary::<NSString, AnyObject>::new()
    };
    ensure!(
        !prefs.objectIsForcedForKey(&key),
        "Ghostty 菜单快捷键由系统策略管理，无法自动设置"
    );
    items.insert(&*menu, &chord);
    // The dictionary came from UserDefaults (property-list values); the new
    // entry is NSString -> NSString. Never replace unrelated preference keys.
    unsafe { prefs.setObject_forKey(Some(&items), &key) };
    ensure!(prefs.synchronize(), "无法保存 Ghostty 的菜单快捷键");
    Ok(true)
}
