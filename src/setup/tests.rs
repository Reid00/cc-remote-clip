use super::*;
use std::process::{Command, Output};
use tempfile::TempDir;

struct Fixture {
    _root: TempDir,
    shells: Shells,
    exe: PathBuf,
}
impl Fixture {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let home = root.path().join("test HOME ' $ with spaces");
        fs::create_dir(&home)?;
        let shells = Shells {
            zdot: root.path().join("external ZDOTDIR"),
            xdg: home.join("xdg path"),
            home,
        };
        let exe = shells.home.join("unlisted 'cargo root'/bin/cc-remote-clip");
        fs::create_dir_all(exe.parent().unwrap())?;
        binary(&exe, b"#!/bin/sh\nprintf '<%s>' \"$@\"\n")?;
        Ok(Self {
            _root: root,
            shells,
            exe,
        })
    }
    fn install(&self) -> Result<bool> {
        self.shells.hooks(&self.exe, true)
    }
    fn uninstall(&self) -> Result<bool> {
        self.shells.hooks(&self.exe, false)
    }
    fn run(&self, shell: &str, args: &[&str]) -> Result<Output> {
        Ok(Command::new(shell)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            // A nested interactive shell must not mistake this inherited hint for a local function.
            .env("CC_REMOTE_CLIP_SHELL_HOOK", "1")
            .env("HOME", &self.shells.home)
            .env("ZDOTDIR", &self.shells.zdot)
            .env("XDG_CONFIG_HOME", &self.shells.xdg)
            .env("XDG_DATA_HOME", self.shells.home.join("data"))
            .env("XDG_CACHE_HOME", self.shells.home.join("cache"))
            .env("TERM", "xterm")
            .env("BASH_SILENCE_DEPRECATION_WARNING", "1")
            .current_dir(&self.shells.home)
            .args(args)
            .output()?)
    }
}
fn binary(path: &Path, data: &[u8]) -> Result<()> {
    fs::write(path, data)?;
    fs::set_permissions(path, Permissions::from_mode(0o700))?;
    Ok(())
}
fn output(result: Output) -> String {
    assert!(result.status.success(), "{result:?}");
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn install_and_rollback_preserve_profiles_bytes_modes_and_inode_on_noop() -> Result<()> {
    let f = Fixture::new()?;
    let home = &f.shells.home;
    let profile = home.join(".profile");
    fs::write(&profile, b"# lowest-priority login profile\n")?;
    let login = home.join(".bash_login");
    let saved = b"# existing \xff\xfe\r\nexport MARKER='no final newline'";
    fs::write(&login, saved)?;
    fs::set_permissions(&login, Permissions::from_mode(0o640))?;
    fs::write(home.join(".bashrc"), b"")?; // Empty but pre-existing, must survive rollback.
    assert!(f.install()?);
    let ino = login.metadata()?.ino();
    assert!(fs::read(&login)?.starts_with(saved));
    assert_eq!(login.metadata()?.mode() & 0o777, 0o640);
    assert_eq!(fs::read(&profile)?, b"# lowest-priority login profile\n");
    assert!(!home.join(".bash_profile").exists());
    assert!(!home.join(".zshrc").exists());
    assert!(f.shells.zdot.join(".zshrc").is_file());
    assert_eq!(fs::read(f.shells.xdg.join(FISH_PATH))?, FISH);
    assert_eq!(fs::read_link(home.join(SHARE).join(PROGRAM))?, f.exe);
    assert!(!home.join(".ssh").exists());
    assert!(!home.join("Library").exists());
    assert!(!f.install()?);
    assert_eq!(ino, login.metadata()?.ino());
    // A new higher-priority profile doesn't prevent cleanup of the old one.
    fs::write(home.join(".bash_profile"), b"# user\n")?;
    assert!(f.uninstall()?);
    assert_eq!(fs::read(&login)?, saved);
    assert_eq!(fs::read(home.join(".bash_profile"))?, b"# user\n");
    assert!(fs::read(home.join(".bashrc"))?.is_empty());
    assert!(!f.shells.zdot.join(".zshrc").exists());
    assert!(!f.shells.xdg.join(FISH_PATH).exists());
    assert!(!home.join(SHARE).exists());
    assert!(!f.uninstall()?);
    Ok(())
}

#[test]
fn leaves_existing_symlinks_hardlinks_and_writable_or_edited_configs_alone() -> Result<()> {
    let f = Fixture::new()?;
    let home = &f.shells.home;
    let managed = home.join("dotfiles");
    fs::create_dir(&managed)?;
    let external = managed.join("bashrc");
    fs::write(&external, b"# mine")?;
    symlink(&external, home.join(".bashrc"))?;
    symlink(&managed, &f.shells.zdot)?;
    fs::hard_link(&external, home.join(".bash_profile"))?;
    fs::create_dir_all(f.shells.xdg.join("fish/conf.d"))?;
    let fish = f.shells.xdg.join(FISH_PATH);
    fs::write(&fish, b"# unrelated file")?;
    assert!(f.install()?);
    assert!(home.join(".bashrc").is_symlink());
    assert!(!managed.join(".zshrc").exists());
    assert!(!home.join(".profile").exists());
    assert_eq!(fs::read(&external)?, b"# mine");
    assert_eq!(fs::read(&fish)?, b"# unrelated file");
    // A partially edited marker or a group-writable file can't be overwritten.
    let rcfile = home.join("rcfile");
    let edited = [BEGIN, b"\necho mine\n", END, b"\n"].concat();
    fs::write(&rcfile, &edited)?;
    assert!(rc(&rcfile, true).is_err());
    assert!(rc(&rcfile, false).is_err());
    assert_eq!(fs::read(&rcfile)?, edited);
    fs::write(&rcfile, b"# keep")?;
    fs::set_permissions(&rcfile, Permissions::from_mode(0o662))?;
    assert!(rc(&rcfile, true).is_err());
    assert_eq!(fs::read(rcfile)?, b"# keep");
    assert!(f.uninstall()?);
    assert_eq!(fs::read(fish)?, b"# unrelated file");
    Ok(())
}

#[test]
fn stable_link_can_move_install_roots_but_never_overwrites_a_user_target() -> Result<()> {
    let f = Fixture::new()?;
    let dir = f.shells.home.join(SHARE);
    assert!(f.install()?);
    let new = f.shells.home.join("another root").join(PROGRAM);
    fs::create_dir_all(new.parent().unwrap())?;
    fs::copy(&f.exe, &new)?;
    assert!(f.shells.hooks(&new, true)?);
    let link = dir.join(PROGRAM);
    assert_eq!(fs::read_link(&link)?, new);
    fs::remove_file(&link)?;
    symlink(&f.exe, &link)?;
    assert!(f.shells.hooks(&new, true).is_err());
    assert!(f.uninstall()?);
    assert_eq!(fs::read_link(link)?, f.exe);
    Ok(())
}

#[test]
fn actual_bash_and_zsh_startup_wrap_only_the_interactive_native_ssh() -> Result<()> {
    let f = Fixture::new()?;
    let home = &f.shells.home;
    fs::write(home.join(".profile"), b"export ACTIVE_PROFILE=yes\n")?;
    assert!(f.install()?);
    let args = "test \"$CC_REMOTE_CLIP_SHELL_HOOK\" = 1 && ssh 'two words' '' '*'";
    let expected = "<ssh-wrapper><two words><><*>";
    assert_eq!(output(f.run("/bin/zsh", &["-ic", args])?), expected);
    assert_eq!(output(f.run("/bin/bash", &["-ic", args])?), expected);
    // macOS terminals often launch a LOGIN bash; there is no implicit .bashrc.
    let login = "test \"$ACTIVE_PROFILE\" = yes && test \"$CC_REMOTE_CLIP_SHELL_HOOK\" = 1 && PATH=/usr/bin:/bin && ssh 'two words' '' '*'";
    assert_eq!(output(f.run("/bin/bash", &["-lic", login])?), expected);
    for shell in ["/bin/bash", "/bin/zsh"] {
        let probe = ". \"$HOME/.local/share/cc-remote-clip/ssh-hook.sh\"; command -v ssh";
        assert_eq!(output(f.run(shell, &["-c", probe])?).trim(), "/usr/bin/ssh");
        let twice = ". \"$HOME/.local/share/cc-remote-clip/ssh-hook.sh\"; test \"$CC_REMOTE_CLIP_SHELL_HOOK\" = 1 && command -v scp";
        assert_eq!(
            output(f.run(shell, &["-ic", twice])?).trim(),
            "/usr/bin/scp"
        );
    }
    // Re-hash when a project subsequently brings its own binary onto PATH.
    let custom = home.join("bin");
    fs::create_dir(&custom)?;
    binary(&custom.join("ssh"), b"#!/bin/sh\nprintf custom")?;
    for shell in ["/bin/bash", "/bin/zsh"] {
        assert_eq!(
            output(f.run(shell, &["-ic", "PATH=\"$HOME/bin:$PATH\"; ssh xyz"])?),
            "custom"
        );
    }
    fs::remove_file(&f.exe)?;
    for shell in ["/bin/bash", "/bin/zsh"] {
        let v = f.run(shell, &["-ic", "ssh -V"])?;
        assert!(
            v.status.success() && String::from_utf8_lossy(&v.stderr).contains("OpenSSH"),
            "{v:?}"
        );
    }
    Ok(())
}

#[test]
fn shell_owners_keep_their_existing_functions_aliases_and_custom_ssh() -> Result<()> {
    for (shell, suffix) in [("/bin/zsh", ".zshrc"), ("/bin/bash", ".bashrc")] {
        for (setup, expected) in [
            ("ssh() { printf my-function; }\n", "my-function"),
            ("alias ssh='printf my-alias'\n", "my-alias"),
            ("PATH=\"$HOME/bin:$PATH\"\n", "my-binary"),
        ] {
            let f = Fixture::new()?;
            let home = &f.shells.home;
            fs::create_dir_all(&f.shells.zdot)?;
            fs::create_dir(home.join("bin"))?;
            binary(&home.join("bin/ssh"), b"#!/bin/sh\nprintf my-binary")?;
            let dir = if shell == "/bin/zsh" {
                &f.shells.zdot
            } else {
                home
            };
            fs::write(dir.join(suffix), setup)?;
            assert!(f.install()?);
            assert_eq!(
                output(f.run(
                    shell,
                    &["-ic", "test -z \"${CC_REMOTE_CLIP_SHELL_HOOK-}\" && ssh"]
                )?),
                expected
            );
        }
    }
    Ok(())
}

#[test]
fn fish_uses_its_interactive_conf_d_without_shadowing_a_user_function() -> Result<()> {
    let Some(fish) = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|p| p.join("fish"))
        .find(|p| p.is_absolute() && p.is_file())
    else {
        eprintln!("fish 未安装；跳过进程测试，仍然测试了 conf.d 安装及卸载");
        return Ok(());
    };
    let f = Fixture::new()?;
    assert!(f.install()?);
    let fish = fish.to_str().unwrap();
    let again = "source \"$XDG_CONFIG_HOME/fish/conf.d/cc-remote-clip.fish\"; test \"$CC_REMOTE_CLIP_SHELL_HOOK\" = 1; and ssh 'two words' '' '*'";
    assert_eq!(
        output(f.run(fish, &["-ic", again])?),
        "<ssh-wrapper><two words><><*>"
    );
    assert_eq!(
        output(f.run(
            fish,
            &[
                "-c",
                "not set -q CC_REMOTE_CLIP_SHELL_HOOK; and type -t ssh"
            ]
        )?)
        .trim(),
        "file"
    );
    let functions = f.shells.xdg.join("fish/functions");
    fs::create_dir_all(&functions)?;
    fs::write(
        functions.join("ssh.fish"),
        "function ssh\n printf my-fish\nend\n",
    )?;
    assert_eq!(
        output(f.run(
            fish,
            &["-ic", "not set -q CC_REMOTE_CLIP_SHELL_HOOK; and ssh"]
        )?),
        "my-fish"
    );
    Ok(())
}

#[test]
fn prior_hook_upgrades_without_duplicate_rc_blocks_and_does_not_take_foreign_links() -> Result<()> {
    let f = Fixture::new()?;
    let dir = f.shells.home.join(SHARE);
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("ssh-hook.sh"), HOOK)?; // exact prior release bytes
    assert!(f.install()?);
    let backend = dir.join("ghostty-bin/ssh");
    assert_eq!(fs::read_link(&backend)?, Path::new("../cc-remote-clip"));
    assert!(backend.is_file());
    assert_eq!(fs::read(f.shells.xdg.join(GHOST_FISH_PATH))?, GHOST_FISH);
    assert!(!f.install()?);
    fs::remove_file(&backend)?;
    symlink("/bin/echo", &backend)?;
    assert!(f.install().is_err());
    f.uninstall()?;
    assert_eq!(fs::read_link(&backend)?, Path::new("/bin/echo"));
    assert!(!f.shells.xdg.join(GHOST_FISH_PATH).exists());
    Ok(())
}

#[test]
fn ghostty_lookup_survives_late_ssh_definition_and_preserves_custom_path() -> Result<()> {
    let f = Fixture::new()?;
    f.install()?;
    let backend = f.shells.home.join(SHARE).join("ghostty-bin/ssh");
    for (sh, rc, which) in [
        (
            "/bin/zsh",
            f.shells.zdot.join(".zshrc"),
            "builtin whence -p ssh",
        ),
        (
            "/bin/bash",
            f.shells.home.join(".bashrc"),
            "builtin type -P ssh",
        ),
    ] {
        let vendor = format!("function ssh {{ {which}; }}\n");
        let old = fs::read(&rc)?;
        for after in [false, true] {
            let mut startup =
                b"export TERM_PROGRAM=ghostty GHOSTTY_SHELL_FEATURES=cursor,ssh-env\n".to_vec();
            if !after {
                startup.extend(vendor.as_bytes());
            }
            startup.extend(&old);
            if after {
                startup.extend(vendor.as_bytes());
            }
            fs::write(&rc, &startup)?;
            assert_eq!(
                output(f.run(sh, &["-ic", "ssh"])?).trim(),
                backend.to_str().unwrap()
            );
            // Simulate a project-owned external ssh present before the initialization.
            let bin = f.shells.home.join("custom");
            fs::create_dir_all(&bin)?;
            binary(&bin.join("ssh"), b"#!/bin/sh\nexit 0\n")?;
            fs::write(
                &rc,
                [b"PATH=\"$HOME/custom:$PATH\"\n".as_slice(), &startup].concat(),
            )?;
            assert_eq!(
                output(f.run(sh, &["-ic", "ssh"])?).trim(),
                bin.join("ssh").to_str().unwrap()
            );
        }
        fs::write(rc, old)?;
    }
    Ok(())
}

fn legacy(f: &Fixture) -> Result<PathBuf> {
    let home = &f.shells.home;
    let ssh = home.join(".ssh");
    fs::create_dir(&ssh)?;
    symlink(&f.exe, ssh.join("cc-clip-bin"))?;
    fs::write(ssh.join("cc-clip.conf"), SSH.replace(OLD_BIN, BIN))?;
    fs::write(
        ssh.join("config"),
        [INCLUDE, b"# changes AFTER v0.1\r\n"].concat(),
    )?;
    fs::write(
        ssh.join(".cc-remote-clip-config.before"),
        b"# ancient backup\n",
    )?;
    let bundle = home.join("Library/Services").join(NAME);
    let dir = bundle.join("Contents");
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("Info.plist"), INFO)?;
    fs::write(dir.join("document.wflow"), FLOW.replace(OLD_BIN, BIN))?;
    Ok(bundle)
}

#[test]
fn migrate_removes_only_v01_assets_and_their_exact_app_local_shortcut() -> Result<()> {
    use objc2::AnyThread;
    use objc2_foundation::{NSDictionary, NSString, NSUserDefaults};
    let f = Fixture::new()?;
    let home = &f.shells.home;
    let domain = format!(
        "local.cc-remote-clip.test.{}",
        f._root.path().file_name().unwrap().to_string_lossy()
    );
    let name = NSString::from_str(&domain);
    let prefs = NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&name)).unwrap();
    let key = NSString::from_str("NSUserKeyEquivalents");
    let other = NSString::from_str("Unrelated item");
    let menu = NSString::from_str("CC Remote Image");
    let saved = NSString::from_str("@b");
    let chord = NSString::from_str("^v");
    let map = NSDictionary::from_slices(&[&*other, &*menu], &[&*saved, &*chord]);
    unsafe { prefs.setObject_forKey(Some(&map), &key) }; // Temporary, unique suite only.
    assert!(prefs.synchronize());
    let result = (|| -> Result<()> {
        assert!(!migrate(home, &f.exe, &domain)); // Exact chord ALONE doesn't establish ownership.
        assert_eq!(prefs.dictionaryForKey(&key).unwrap().count(), 2);
        let bundle = legacy(&f)?;
        assert!(migrate(home, &f.exe, &domain));
        assert!(!migrate(home, &f.exe, &domain));
        let map = prefs.dictionaryForKey(&key).unwrap();
        assert!(map.objectForKey(&menu).is_none());
        assert_eq!(
            map.objectForKey(&other).unwrap().downcast_ref::<NSString>(),
            Some(&*saved)
        );
        let ssh = home.join(".ssh");
        assert_eq!(fs::read(ssh.join("config"))?, b"# changes AFTER v0.1\r\n");
        assert_eq!(
            fs::read(ssh.join(".cc-remote-clip-config.before"))?,
            b"# ancient backup\n"
        );
        assert!(!bundle.exists() && !ssh.join("cc-clip.conf").exists());
        assert!(metadata(&ssh.join("cc-clip-bin"))?.is_none());
        // Even with an owned bundle, a changed menu chord belongs to the user.
        let custom = NSDictionary::from_slices(&[&*menu], &[&*saved]);
        unsafe { prefs.setObject_forKey(Some(&custom), &key) };
        assert!(prefs.synchronize());
        assert!(!shortcut(&domain, true)?);
        assert_eq!(
            prefs
                .dictionaryForKey(&key)
                .unwrap()
                .objectForKey(&menu)
                .unwrap()
                .downcast_ref::<NSString>(),
            Some(&*saved)
        );
        Ok(())
    })();
    prefs.removePersistentDomainForName(&name);
    prefs.synchronize();
    result
}

#[test]
fn migration_leaves_modified_workflows_ssh_includes_and_dependencies() -> Result<()> {
    let f = Fixture::new()?;
    let bundle = legacy(&f)?;
    fs::write(bundle.join("other"), b"user content")?;
    let ssh = f.shells.home.join(".ssh");
    let edited = b"Host mine\n  Include ~/.ssh/cc-clip.conf\n";
    fs::write(ssh.join("config"), edited)?;
    assert!(!migrate(
        &f.shells.home,
        &f.exe,
        "local.cc-remote-clip.test.unused"
    ));
    assert_eq!(fs::read(ssh.join("config"))?, edited);
    assert!(ssh.join("cc-clip.conf").is_file());
    assert_eq!(fs::read_link(ssh.join("cc-clip-bin"))?, f.exe);
    assert_eq!(fs::read(bundle.join("other"))?, b"user content");
    fs::write(ssh.join("config"), INCLUDE)?;
    fs::write(ssh.join("cc-clip.conf"), b"# my integration")?;
    assert!(retire_ssh(&f.shells.home).is_err());
    assert_eq!(fs::read(ssh.join("config"))?, INCLUDE);
    assert_eq!(fs::read(ssh.join("cc-clip.conf"))?, b"# my integration");
    Ok(())
}
