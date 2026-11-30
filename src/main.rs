mod clipboard;
mod input;
mod relay;
mod service;
mod session;
#[cfg(target_os = "macos")]
mod setup;
mod ssh;
mod wrapper;

use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use clap::Parser;

/// 在 Mac 启动图片粘贴服务，在新的交互式终端照常 ssh 登录和运行 Claude Code。
#[derive(Parser)]
#[command(version)]
struct Args {
    /// serve：启动服务并接入 shell；doctor：本机诊断；uninstall-hooks：移除接入
    #[arg(
        default_value = "serve",
        value_name = "serve|doctor|uninstall-hooks|HOST"
    )]
    host: String,
    /// 仅用于 doctor：可选的 SSH 主机别名（只检查配置，不登录）
    #[arg(value_name = "SSH_HOST")]
    doctor_host: Option<String>,
    /// 远端工作目录（绝对路径，或相对于远端登录目录）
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
        "请在装有图形桌面的 Mac 上启动此工具，远端不需要安装"
    );
    ensure!(
        args.cwd.is_none()
            || !matches!(
                args.host.as_str(),
                "serve" | "doctor" | "relay" | "uninstall-hooks"
            ),
        "服务模式不接受 -C"
    );
    ensure!(
        args.doctor_host.is_none() || args.host == "doctor",
        "只有 doctor 接受额外的主机名"
    );
    match args.host.as_str() {
        "relay" => return relay::run(), // compatibility: manually configured v0.1 window
        "doctor" => return wrapper::doctor(args.doctor_host.as_deref()),
        "enabled" => return Ok(ExitCode::FAILURE), // disables left-over v0.1 ssh.conf rules
        "paste" => anyhow::bail!("旧菜单粘贴入口已停用；请在新终端中照常使用 ssh"),
        "uninstall-hooks" => {
            #[cfg(target_os = "macos")]
            setup::uninstall_hooks()?;
            return Ok(ExitCode::SUCCESS);
        }
        "serve" => {
            service::serve()?;
            return Ok(ExitCode::SUCCESS);
        }
        _ => (),
    }
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "请在本机交互式终端中运行"
    );
    connect(&args.host, args.cwd.as_deref(), clipboard::read_image)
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
            Err(error) => eprint!("\r\n[cc-remote-clip] 粘贴失败：{error:#}\r\n"),
        }
        Ok(())
    })
    .context("SSH 终端会话")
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
