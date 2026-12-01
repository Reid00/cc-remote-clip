//! The interactive shell hook calls us with the original SSH argv. Ordinary
//! logins get their own PTY and disposable control socket, not a terminal-specific ID.
use anyhow::{Context, Result};
use std::ffi::OsString;
use std::fs::Permissions;
use std::io::{self, IsTerminal, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use tempfile::Builder;

use crate::{clipboard, relay, service, session};

const SSH: &str = "/usr/bin/ssh";

// Only classify; never rebuild the user's options, host, quoting or remote
// command. Unknown/new forms go straight to ssh, not through our parser.
fn shell_login(args: &[OsString]) -> bool {
    let mut i = 0;
    while let Some(word) = args.get(i) {
        i += 1;
        let bytes = word.as_bytes();
        if bytes == b"--" {
            return args.len() == i + 1 && !args[i].is_empty();
        }
        if !bytes.starts_with(b"-") {
            return !bytes.is_empty() && i == args.len();
        }
        if bytes.len() == 1 {
            return false;
        }
        for (pos, &ch) in bytes.iter().enumerate().skip(1) {
            match ch {
                // Address family, agent/X11/auth flags, compression, verbosity, PTY.
                b'4' | b'6' | b'A' | b'a' | b'C' | b'K' | b'k' | b'q' | b'v' | b't' | b'X'
                | b'x' | b'Y' | b'y' => (),
                b'B' | b'b' | b'c' | b'e' | b'F' | b'I' | b'i' | b'J' | b'l' | b'm' | b'o'
                | b'P' | b'p' => {
                    let value = if pos + 1 < bytes.len() {
                        &bytes[pos + 1..]
                    } else {
                        let Some(next) = args.get(i) else {
                            return false;
                        };
                        i += 1;
                        next.as_bytes()
                    };
                    if value.is_empty() {
                        return false;
                    }
                    if ch == b'o' {
                        let key = value
                            .split(|b| *b == b'=' || b.is_ascii_whitespace())
                            .find(|part| !part.is_empty())
                            .unwrap_or_default();
                        if [
                            "ControlPath",
                            "ControlMaster",
                            "ControlPersist",
                            "SessionType",
                            "RemoteCommand",
                            "ForkAfterAuthentication",
                            "StdinNull",
                            "RequestTTY",
                            "LocalForward",
                            "RemoteForward",
                            "DynamicForward",
                        ]
                        .iter()
                        .any(|s| key.eq_ignore_ascii_case(s.as_bytes()))
                        {
                            return false;
                        }
                    }
                    break; // remainder of this option word belongs to its value
                }
                // E.g. -G/V/Q, -O/S/M, -T/N/f/n, -s/W, forwarding-only
                // options, logging/debug options with side effects, or invalid flags.
                _ => return false,
            }
        }
    }
    false
}

// Options in Host/Match may select a command, a tunnel, or a shared master
// even for `ssh dev`. Don't replace those semantics. -G expands config locally;
// it never authenticates (the user's own Match exec may run, as with ssh -G).
fn normal_config(text: &[u8]) -> bool {
    let mut tty = false;
    let mut session = false;
    for line in text.split(|&c| c == b'\n') {
        let Some(pos) = line.iter().position(|&b| b == b' ') else {
            continue;
        };
        let (k, v) = (&line[..pos], line[pos + 1..].trim_ascii());
        match k {
            b"requesttty" => {
                tty = matches!(v, b"auto" | b"yes" | b"true" | b"force");
                if !tty {
                    return false;
                }
            }
            b"sessiontype" => {
                session = v == b"default";
                if !session {
                    return false;
                }
            }
            // A master may start or grant forwarding with different semantics
            // from a stock non-multiplexed connection. Don't take over a tunnel.
            b"localforward" | b"remoteforward" | b"dynamicforward" => return false,
            b"tunnel" if !matches!(v, b"no" | b"false") => return false,
            b"controlmaster" if !matches!(v, b"false" | b"no") => return false,
            b"controlpath" | b"remotecommand" if v != b"none" => return false,
            b"controlpersist" | b"stdinnull" | b"forkafterauthentication"
                if !matches!(v, b"no" | b"false" | b"0") =>
            {
                return false;
            }
            _ => (),
        }
    }
    tty && session
}
fn native(args: &[OsString]) -> Result<ExitCode> {
    Err(Command::new(SSH).args(args).exec()).context("Could not execute /usr/bin/ssh")
}

// The private `ghostty-bin/ssh` symlink is on PATH only in opted-in Ghostty
// shells. Descendants can inherit PATH: scripts, scp, ProxyJump subprocesses,
// and `command ssh` must still get native OpenSSH, not the interactive hook.
pub(crate) fn ghostty_backend(args: &[OsString]) -> Result<ExitCode> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() || !shell_login(args) {
        return native(args);
    }
    let from_ghostty = rustix::process::getppid().is_some_and(|pid| {
        Command::new("/bin/ps")
            .args(["-p", &pid.as_raw_pid().to_string(), "-o", "ucomm="])
            .output()
            .is_ok_and(|o| o.status.success() && o.stdout.trim_ascii() == b"ghostty")
    });
    if from_ghostty {
        run(args)
    } else {
        native(args)
    }
}

pub(crate) fn run(args: &[OsString]) -> Result<ExitCode> {
    connection(
        args,
        &service::location(),
        service::running,
        clipboard::read_image,
        120,
    )
}

fn config_supported(args: &[OsString]) -> bool {
    Command::new(SSH)
        .arg("-G")
        .args(args)
        .stdin(Stdio::inherit())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|o| o.status.success() && normal_config(&o.stdout))
}

fn ghostty_ssh_integration() -> bool {
    std::env::var("TERM_PROGRAM").as_deref() == Ok("ghostty")
        && std::env::var("GHOSTTY_SHELL_FEATURES").is_ok_and(|s| {
            s.split(',')
                .any(|f| matches!(f, "ssh-env" | "ssh-terminfo"))
        })
}
fn ghostty_backend_on_path() -> bool {
    use std::os::unix::fs::PermissionsExt;
    let (Some(home), Some(path)) = (std::env::var_os("HOME"), std::env::var_os("PATH")) else {
        return false;
    };
    let expected = Path::new(&home).join(".local/share/cc-remote-clip/ghostty-bin/ssh");
    std::env::split_paths(&path)
        .map(|dir| dir.join("ssh"))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
        == Some(expected)
}
pub(crate) fn doctor(host: Option<&str>) -> Result<ExitCode> {
    let running = service::running();
    let hook =
        std::env::var_os("CC_REMOTE_CLIP_SHELL_HOOK").as_deref() == Some(std::ffi::OsStr::new("1"));
    let loaded = if ghostty_ssh_integration() {
        let backend = ghostty_backend_on_path();
        println!(
            "Ghostty +ssh backend: {}",
            if backend {
                "enabled"
            } else {
                "not enabled (Ghostty may still be using system ssh; open a new local terminal)"
            }
        );
        backend
    } else {
        hook
    };
    println!(
        "Local service: {}\nSSH integration loaded in this shell: {}",
        if running {
            "running"
        } else {
            "not running or incompatible"
        },
        if loaded {
            "yes"
        } else {
            "no (open a new local terminal after starting the service)"
        }
    );
    let eligible = if let Some(host) = host {
        anyhow::ensure!(
            !host.is_empty() && !host.starts_with('-') && !host.contains(char::is_whitespace),
            "Enter a single SSH host alias"
        );
        let ok = config_supported(&[host.into()]);
        println!(
            "Effective SSH configuration: {}",
            if ok {
                "supports interactive logins"
            } else {
                "image paste disabled (explicit multiplexing, forwarding, noninteractive login, or invalid configuration); using native ssh"
            }
        );
        ok
    } else {
        true
    };
    let wrappers = std::fs::read_dir(service::location())
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name().as_encoded_bytes().starts_with(b"s-")
                && e.path()
                    .join("mux")
                    .symlink_metadata()
                    .is_ok_and(|m| std::os::unix::fs::FileTypeExt::is_socket(&m.file_type()))
        })
        .count();
    println!(
        "Local SSH control sockets: {wrappers} (file count only). This check does not connect to a remote host or read the clipboard."
    );
    Ok(if running && loaded && eligible {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn connection(
    args: &[OsString],
    runtime: &Path,
    enabled: impl Fn() -> bool,
    image: impl Fn() -> Result<Option<Vec<u8>>>,
    grace: u8,
) -> Result<ExitCode> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() || !shell_login(args) || !enabled()
    {
        return native(args);
    }
    if !config_supported(args) {
        eprintln!(
            "[cc-remote-clip] Image paste is unavailable with this SSH configuration. Using native ssh. Run cc-remote-clip doctor <host> on your Mac to check."
        );
        return native(args);
    }
    if let Err(err) = service::ensure_session_root(runtime) {
        eprintln!(
            "[cc-remote-clip] Could not prepare a private session directory. Using native ssh without image paste: {err:#}"
        );
        return native(args);
    }
    let dir = match Builder::new()
        .prefix("s-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(runtime)
    {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!(
                "[cc-remote-clip] Could not set up the image channel. Using native ssh: {err}"
            );
            return native(args);
        }
    };
    let socket = dir.path().join("mux");
    eprintln!(
        "[cc-remote-clip] Image paste enabled for this SSH session. After login, run claude and press Ctrl+V to paste an image."
    );
    let mut cmd = Command::new(SSH);
    cmd.args(["-M", "-o", "ControlPersist=no", "-S"])
        .arg(&socket)
        .args(args);
    // stdin, PID and socket are captured from *this* invocation. Two terminals
    // may type the exact same alias; never select a different tty or reconnect.
    session::run_with_child(cmd, None, |pty, key, pid| {
        if !enabled() {
            return pty.write_all(key);
        }
        let target = match relay::Target::for_child(pty, pid, &socket) {
            Ok(Some(t)) => t,
            // Password/host-key prompt, native line editor, missing/unverified
            // control master: deliver the native key without reading any image.
            Ok(None) | Err(_) => return pty.write_all(key),
        };
        relay::paste_to(pty, key, &target, &enabled, &image, grace)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::fs;
    use std::os::unix::ffi::OsStringExt;
    fn login(a: &[&str]) -> bool {
        shell_login(&a.iter().map(OsString::from).collect::<Vec<_>>())
    }
    #[test]
    fn intercepts_interactive_shell_logins_only() {
        for a in [
            &["dev"][..],
            &["-J", "jump", "user@dev"],
            &["-vvtt", "-p2222", "-i", "/a file", "dev"],
            &["-F", "custom", "--", "dev"],
            &["-oStrictHostKeyChecking=accept-new", "dev"],
        ] {
            assert!(login(a), "{a:?}");
        }
        for a in [
            &[][..],
            &["-p"],
            &["dev", "ls"],
            &["dev", ""],
            &["-G", "dev"],
            &["-V"],
            &["-nfNT", "dev"],
            &["-Ocheck", "dev"],
            &["-W", "a:22", "jump"],
            &["-s", "dev", "sftp"],
            &["-D1080", "host"],
            &["-S", "/sock", "dev"],
            &["-o", "ControlPath a", "dev"],
            &["-oRemoteCommand=foo", "dev"],
            &["-t", "dev", "claude"],
            &["--"],
            &["--something", "dev"],
        ] {
            assert!(!login(a), "{a:?}");
        }
    }
    #[test]
    fn respects_effective_ssh_config() {
        let plain =
            b"requesttty auto\nsessiontype default\ncontrolmaster false\ncontrolpersist no\n";
        assert!(normal_config(plain));
        for opt in [
            "remotecommand exec bash",
            "controlmaster auto",
            "controlpath /foo",
            "sessiontype subsystem",
            "stdinnull yes",
            "forkafterauthentication yes",
            "requesttty false",
            "controlpersist 10",
            "localforward 8080 [localhost]:80",
            "remoteforward 8081 [localhost]:80",
            "dynamicforward 1080",
            "tunnel ethernet",
        ] {
            assert!(!normal_config(&[plain, opt.as_bytes()].concat()), "{opt}");
        }
        assert!(!normal_config(b""));
    }
    #[test]
    #[ignore = "driven by the isolated cross-terminal SSH harness"]
    fn fixture_connection() {
        let bytes = fs::read(std::env::var_os("CLIP_TEST_ARGS").unwrap()).unwrap();
        let args: Vec<_> = bytes
            .strip_suffix(b"\0")
            .unwrap_or(&bytes)
            .split(|&c| c == 0)
            .map(|s| OsString::from_vec(s.to_vec()))
            .collect();
        let runtime = std::env::var_os("CLIP_TEST_RUNTIME").unwrap();
        let status = connection(
            &args,
            Path::new(&runtime),
            || std::env::var_os("CLIP_TEST_ENABLED").as_deref() == Some(OsStr::new("1")),
            || {
                if let Some(p) = std::env::var_os("CLIP_TEST_READ_LOG") {
                    fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(p)?
                        .write_all(b"R")?;
                }
                Ok(Some(fs::read(
                    std::env::var_os("CLIP_TEST_IMAGE").unwrap(),
                )?))
            },
            4,
        )
        .unwrap();
        assert_eq!(status, ExitCode::SUCCESS);
    }
}
