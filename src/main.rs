mod clipboard;
mod input;
mod relay;
mod service;
mod session;
#[cfg(target_os = "macos")]
mod setup;
mod ssh;
#[cfg(target_os = "macos")]
mod uninstall;
mod wrapper;

use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use clap::Parser;

/// Paste images from your Mac into Claude Code over an interactive SSH connection.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Start the background service (start, the default), stop it (stop), or
    /// check if it is running (status). Use doctor to check the setup,
    /// uninstall-hooks to remove just the shell integration, or uninstall to
    /// stop the service, remove its shell integration and uninstall the program.
    #[arg(value_name = "start|stop|status|doctor|uninstall-hooks|uninstall|HOST")]
    host: Option<String>,
    #[arg(long, hide = true, exclusive = true)]
    service_worker: bool,
    /// Optional SSH host alias for doctor (checks the configuration without logging in)
    #[arg(value_name = "SSH_HOST")]
    doctor_host: Option<String>,
    /// Remote working directory (absolute or relative to the remote login directory)
    #[arg(short = 'C', long)]
    cwd: Option<String>,
}

fn run() -> Result<ExitCode> {
    // OpenSSH owns its CLI syntax. Clap must never consume, expand or re-quote ssh options.
    let mut raw = std::env::args_os();
    if raw.next().is_some_and(|path| {
        std::path::Path::new(&path).file_name() == Some(std::ffi::OsStr::new("ssh"))
    }) {
        return wrapper::ghostty_backend(&raw.collect::<Vec<_>>());
    }
    if raw.next().as_deref() == Some(std::ffi::OsStr::new("ssh-wrapper")) {
        return wrapper::run(&raw.collect::<Vec<_>>());
    }
    let args = Args::parse();
    ensure!(
        cfg!(target_os = "macos"),
        "Run this tool on a Mac with a graphical desktop. The remote host does not need it."
    );
    if args.service_worker {
        service::worker()?;
        return Ok(ExitCode::SUCCESS);
    }
    let host = args.host.as_deref();
    ensure!(
        args.cwd.is_none()
            || !matches!(
                host,
                None | Some(
                    "start" | "stop" | "status" | "doctor" | "uninstall-hooks" | "uninstall"
                )
            ),
        "-C is only valid when connecting to a host"
    );
    ensure!(
        args.doctor_host.is_none() || host == Some("doctor"),
        "Only doctor accepts an additional host name"
    );
    match host {
        None | Some("start") => service::start()?,
        Some("stop") => service::stop()?,
        Some("status") => return service::status(),
        Some("doctor") => return wrapper::doctor(args.doctor_host.as_deref()),
        Some("uninstall-hooks") => {
            #[cfg(target_os = "macos")]
            setup::uninstall_hooks()?;
        }
        Some("uninstall") => {
            #[cfg(target_os = "macos")]
            uninstall::run()?;
        }
        Some(host) => {
            ensure!(
                io::stdin().is_terminal() && io::stdout().is_terminal(),
                "Run this command in an interactive terminal on your Mac"
            );
            return connect(host, args.cwd.as_deref(), clipboard::read_image);
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn connect(
    host: &str,
    cwd: Option<&str>,
    read_image: impl Fn() -> Result<Option<Vec<u8>>>,
) -> Result<ExitCode> {
    let remote = ssh::Remote::new(host)?;
    let (command, ready) = remote.launch(cwd);
    let mut image_number = 0u64;
    session::run(command, Some(&ready), |writer, original_key| {
        let result = (|| -> Result<Option<String>> {
            let Some(image) = read_image()? else {
                return Ok(None);
            };
            image_number += 1;
            remote.upload(image_number, &image).map(Some)
        })();
        match result {
            Ok(Some(path)) => input::write_path(writer, &path)?,
            Ok(None) => writer.write_all(original_key)?, // Not an image; retain Claude's binding.
            Err(error) => eprint!("\r\n[cc-remote-clip] Paste failed: {error:#}\r\n"),
        }
        Ok(())
    })
    .context("SSH terminal session")
}

fn main() -> ExitCode {
    match run() {
        Ok(status) => status,
        Err(error) => {
            eprintln!("cc-remote-clip: {error:#}");
            ExitCode::FAILURE
        }
    }
}
