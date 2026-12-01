use std::fs::Permissions;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use tempfile::{Builder, TempDir};

// OpenSSH runs remote commands through the user's shell. Pass the fixed sh program
// and each argument as a single quoted word; never interpolate a user path into it.
fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn shell(script: &str, args: &[&str]) -> String {
    let mut cmd = format!("sh -c {} sh", quote(script));
    for arg in args {
        cmd.push(' ');
        cmd.push_str(&quote(arg));
    }
    cmd
}

const LAUNCH: &str = r#"set -eu
dir=$1
cd "$2"
umask 077
mkdir -m 700 "$dir"
trap 'rm -f "$dir"/*.png "$dir"/*.part; rmdir "$dir"' EXIT
trap 'exit 129' HUP
trap 'exit 143' TERM
if command -v claude >/dev/null 2>&1; then app=claude
elif [ -x "$HOME/.local/bin/claude" ]; then app="$HOME/.local/bin/claude"
else printf '%s\n' 'cc-remote-clip: claude not found in PATH or ~/.local/bin' >&2; exit 127
fi
printf '\033]cc-remote-clip;%s\007' "$dir"
"$app""#;

const UPLOAD: &str = r#"set -eu
umask 077
path=$1
trap 'rm -f "$path.part"' EXIT
cat > "$path.part"
[ "$(wc -c < "$path.part")" -eq "$2" ]
mv "$path.part" "$path""#;

pub(crate) struct Remote {
    host: String,
    local: TempDir,
    dir: String,
}

impl Remote {
    pub(crate) fn new(host: &str) -> Result<Self> {
        ensure!(
            !host.is_empty() && !host.starts_with('-') && !host.contains(char::is_whitespace),
            "invalid SSH destination"
        );
        // A short path fits macOS's Unix socket length limit. Only our processes
        // may use this master; the remote dir must also be newly created or fail.
        let local = Builder::new()
            .prefix("cc-clip-local-")
            .rand_bytes(16)
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?;
        let dir = format!(
            "/tmp/cc-clip-{}",
            local
                .path()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .trim_start_matches("cc-clip-local-")
        );
        Ok(Self {
            host: host.to_owned(),
            local,
            dir,
        })
    }

    fn socket(&self) -> std::path::PathBuf {
        self.local.path().join("ssh")
    }

    pub(crate) fn launch(&self, cwd: Option<&str>) -> (Command, Vec<u8>) {
        // Prefix a relative path so `cd` cannot interpret it as an option or use CDPATH.
        let cwd = cwd.unwrap_or(".");
        let cwd = if Path::new(cwd).is_absolute() {
            cwd.to_owned()
        } else {
            format!("./{cwd}")
        };
        let mut cmd = Command::new("ssh");
        cmd.args([
            "-tt",
            "-M",
            "-o",
            "ControlPersist=no",
            "-o",
            "RemoteCommand=none",
            "-S",
        ])
        .arg(self.socket())
        .arg("--")
        .arg(&self.host)
        .arg(shell(LAUNCH, &[&self.dir, &cwd]));
        (
            cmd,
            format!("\x1b]cc-remote-clip;{}\x07", self.dir).into_bytes(),
        )
    }

    pub(crate) fn upload(&self, number: u64, png: &[u8]) -> Result<String> {
        let path = format!("{}/{number}.png", self.dir);
        // Never fall back to another connection (it could land on a different dev
        // machine). ProxyCommand is not run when the existing mux socket is used.
        let mut child = Command::new("ssh")
            .args([
                "-T",
                "-o",
                "ControlMaster=no",
                "-o",
                "ProxyCommand=false",
                "-o",
                "BatchMode=yes",
                "-o",
                "RemoteCommand=none",
                "-S",
            ])
            .arg(self.socket())
            .arg("--")
            .arg(&self.host)
            .arg(shell(UPLOAD, &[&path, &png.len().to_string()]))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("could not start the SSH upload")?;
        let written = child.stdin.take().unwrap().write_all(png);
        let output = child.wait_with_output()?;
        ensure!(
            output.status.success(),
            "SSH upload failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
        written.context("could not write the image data")?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_literal_shell_arguments() {
        let value = "a b'$HOME;`echo bad`\nend";
        let output = Command::new("sh")
            .arg("-c")
            .arg(shell("printf %s \"$1\"", &[value]))
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, value.as_bytes());
    }

    #[test]
    fn upload_is_binary_private_and_never_publishes_partial_files() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("image.png");
        let upload = |data: &[u8], expected: &str| {
            let mut child = Command::new("sh")
                .args(["-c", UPLOAD, "sh", path.to_str().unwrap(), expected])
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(data).unwrap();
            child.wait().unwrap().success()
        };
        assert!(!upload(b"short", "50"));
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
        let data = b"\x89PNG\r\n\x1a\n\x00\xff";
        assert!(upload(data, &data.len().to_string()));
        assert_eq!(std::fs::read(&path).unwrap(), data);
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
}
