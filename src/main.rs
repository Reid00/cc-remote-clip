mod clipboard;
mod input;
mod relay;
mod service;
mod session;
#[cfg(target_os = "macos")]
mod setup;
mod ssh;

use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;

use anyhow::{Context, Result, ensure};
use clap::Parser;

/// 在 Mac 启动 Ghostty 图片粘贴服务，照常 ssh 登录并手动运行 Claude Code。
#[derive(Parser)]
#[command(version)]
struct Args {
    /// serve：当前服务；relay：隔离实验分屏；doctor：本机诊断；HOST：兼容旧启动器
    #[arg(default_value = "serve", value_name = "serve|relay|doctor|paste|HOST")]
    host: String,
    /// 远端工作目录（绝对路径，或相对于远端登录目录）
    #[arg(short = 'C', long)]
    cwd: Option<String>,
}

fn run() -> Result<ExitCode> {
    let args = Args::parse();
    ensure!(
        cfg!(target_os = "macos"),
        "请在装有图形桌面的 Mac 上启动此工具，远端不需要安装"
    );
    if matches!(args.host.as_str(), "relay" | "doctor") {
        ensure!(args.cwd.is_none(), "分屏原型不接受 -C");
        return if args.host == "relay" {
            relay::run()
        } else {
            relay::doctor()
        };
    }
    if args.host == "enabled" {
        return Ok(if service::enabled() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        });
    }
    if matches!(args.host.as_str(), "serve" | "paste") {
        ensure!(args.cwd.is_none(), "服务模式不需要 -C");
        if args.host == "serve" {
            service::serve()?;
        } else {
            service::request()?;
        }
        return Ok(ExitCode::SUCCESS);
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
