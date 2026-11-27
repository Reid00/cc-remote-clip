use super::*;
use std::process::Command;

#[test]
fn first_start_embeds_assets_backs_up_config_and_is_repeatable() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let exe = home.join("Cargo install root with 'quotes'/bin/cc-remote-clip");
    directory(exe.parent().unwrap())?;
    // The Match exec probe is a stand-in, so this test never touches a live daemon.
    write_atomic(&exe, b"#!/bin/sh\n[ \"$1\" = enabled ]\n", 0o700, false)?;
    let ssh = home.join(".ssh");
    directory(&ssh)?;
    let config = ssh.join("config");
    let old = b"# preserved comment\r\nHost fixture\r\n    HostName example.invalid\r\n";
    write_atomic(&config, old, 0o640, false)?;
    assert!(install_files(home, &exe)?);
    assert_eq!(fs::read(ssh.join(".cc-remote-clip-config.before"))?, old);
    assert_eq!(
        fs::read(&config)?,
        [format!("{INCLUDE}\n").as_bytes(), old].concat()
    );
    assert_eq!(config.metadata()?.mode() & 0o777, 0o640);
    assert_eq!(fs::read_link(ssh.join("cc-clip-bin"))?, exe);

    let dir = home.join("Library/Services").join(NAME).join("Contents");
    for path in [dir.join("Info.plist"), dir.join("document.wflow")] {
        assert!(
            Command::new("/usr/bin/plutil")
                .arg("-lint")
                .arg(path)
                .output()?
                .status
                .success()
        );
    }
    assert!(
        fs::read_to_string(dir.join("document.wflow"))?.contains(&format!("exec \"{BIN}\" paste"))
    );
    // Use the absolute -F path: OpenSSH resolves '~' in Include from passwd, not $HOME.
    let parsed = Command::new("/usr/bin/ssh")
        .arg("-F")
        .arg(ssh.join("cc-clip.conf"))
        .args(["-G", "fixture.invalid"])
        .env("HOME", home)
        .env("GHOSTTY_SURFACE_ID", "fixturepane")
        .output()?;
    assert!(
        parsed.status.success(),
        "{}",
        String::from_utf8_lossy(&parsed.stderr)
    );
    assert!(String::from_utf8(parsed.stdout)?.contains("controlmaster auto\n"));
    let inode = config.metadata()?.ino();
    assert!(!install_files(home, &exe)?);
    assert_eq!(inode, config.metadata()?.ino());
    Ok(())
}

#[test]
fn migrates_the_old_script_but_never_overwrites_an_edited_asset() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path();
    let exe = home.join(".cargo/bin/cc-remote-clip");
    let ssh = home.join(".ssh");
    let dir = home.join("Library/Services").join(NAME).join("Contents");
    directory(&ssh)?;
    directory(&dir)?;
    fs::write(dir.join("Info.plist"), INFO)?;
    fs::write(dir.join("document.wflow"), FLOW)?;
    fs::write(ssh.join("cc-clip.conf"), SSH)?;
    fs::write(ssh.join("config"), format!("# keep\n\n{INCLUDE}\nHost *\n"))?;
    assert!(install_files(home, &exe)?);
    assert!(!ssh.join(".cc-remote-clip-config.before").exists());
    assert!(!install_files(home, &exe)?);
    fs::write(ssh.join("cc-clip.conf"), b"# user-managed")?;
    assert!(install_files(home, &exe).is_err());
    assert_eq!(fs::read(ssh.join("cc-clip.conf"))?, b"# user-managed");
    Ok(())
}

#[test]
fn does_not_replace_symlinked_config_or_assume_a_scoped_include_is_global() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let ssh = tmp.path();
    let target = ssh.join("dotfile");
    let old = format!("Host one\n    {INCLUDE}\n");
    fs::write(&target, &old)?;
    symlink(&target, ssh.join("config"))?;
    assert!(include(ssh).is_err());
    assert_eq!(fs::read_to_string(&target)?, old);
    assert_eq!(fs::read_link(ssh.join("config"))?, target);
    fs::write(
        &target,
        "# already configured\niNclude\t~/.ssh/cc-clip.conf # managed\n",
    )?;
    assert!(!include(ssh)?);
    Ok(())
}

#[test]
fn only_changes_the_requested_shortcut_in_an_isolated_preferences_domain() -> Result<()> {
    use objc2::AnyThread;
    use objc2_foundation::{NSDictionary, NSString, NSUserDefaults};
    let unique = tempfile::tempdir()?;
    let domain = format!(
        "local.cc-remote-clip.test.{}",
        unique.path().file_name().unwrap().to_string_lossy()
    );
    let name = NSString::from_str(&domain);
    let prefs = NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&name)).unwrap();
    let key = NSString::from_str("NSUserKeyEquivalents");
    let other = NSString::from_str("Other Test Item");
    let saved = NSString::from_str("@b");
    let custom = NSDictionary::from_slices(&[&*other], &[&*saved]);
    unsafe { prefs.setObject_forKey(Some(&custom), &key) }; // NSString property list, test domain only
    assert!(prefs.synchronize());
    let result = (|| -> Result<()> {
        assert!(shortcut_for(&domain)?);
        assert!(!shortcut_for(&domain)?);
        let value = prefs.dictionaryForKey(&key).unwrap();
        assert_eq!(
            value
                .objectForKey(&other)
                .unwrap()
                .downcast_ref::<NSString>(),
            Some(&*saved)
        );
        let chord = NSString::from_str("^v");
        assert_eq!(
            value
                .objectForKey(&NSString::from_str("CC Remote Image"))
                .unwrap()
                .downcast_ref::<NSString>(),
            Some(&*chord)
        );
        let busy = NSDictionary::from_slices(&[&*other], &[&*chord]);
        unsafe { prefs.setObject_forKey(Some(&busy), &key) };
        assert!(prefs.synchronize());
        assert!(!shortcut_for(&domain)?);
        assert!(
            prefs
                .dictionaryForKey(&key)
                .unwrap()
                .objectForKey(&NSString::from_str("CC Remote Image"))
                .is_none()
        );
        Ok(())
    })();
    prefs.removePersistentDomainForName(&name);
    prefs.synchronize();
    result
}
