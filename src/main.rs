use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use nix::sched::{CloneFlags, clone};
use nix::sys::signal::Signal;
use nix::sys::wait::{WaitStatus, waitpid};
use nix::unistd::{execvp, sethostname};
use std::ffi::CString;
use std::path::PathBuf;
use std::process::ExitCode;

const STACK_SIZE: usize = 1024 * 1024; // 1MB

#[cfg(test)]
mod tests;

#[derive(Parser, Debug)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    Run(RunArgs),
}

#[derive(Args, Debug)]
struct RunArgs {
    #[arg(short, long)]
    base: PathBuf,

    #[arg(short, long)]
    layers: Vec<PathBuf>,

    #[arg(long, default_value = "mini-container")]
    hostname: String,

    #[arg(last = true, num_args = 1.., default_value = "/bin/sh")]
    cmd: Vec<CString>,
}

fn main() -> Result<ExitCode> {
    let cli = Cli::parse();

    let code = match cli.command {
        Commands::Run(config) => run(&config)?,
    };
    Ok(ExitCode::from(code as u8))
}

fn run(config: &RunArgs) -> Result<i32> {
    let flags = CloneFlags::CLONE_NEWUTS; // hostname
    let mut stack = vec![0u8; STACK_SIZE];
    let callback = Box::new(|| match child_main(config) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("컨테이너 실행 실패: {:?}", e);
            1
        }
    });

    let child_pid = unsafe {
        clone(
            callback,
            &mut stack,
            flags,
            Some(Signal::SIGCHLD as i32), // 종료시 보낼 signal
        )
    }
    .context("clone 실패 (root 실행 확인)")?;

    let status = waitpid(child_pid, None).context("[parent] waitpid 실패")?;
    Ok(exit_code(status))
}

fn child_main(config: &RunArgs) -> Result<()> {
    sethostname(&config.hostname).context("[child] sethostname 실패")?;
    let Err(e) = execvp(&config.cmd[0], &config.cmd);
    Err(e).with_context(|| format!("[child] execvp {:?} 실패", config.cmd[0]))
}

fn exit_code(status: WaitStatus) -> i32 {
    match status {
        WaitStatus::Exited(_, code) => code,                 // 정상 종료
        WaitStatus::Signaled(_, sig, _) => 128 + sig as i32, // 시그널로 종료 (Exit Code = 128 + Signal Number)
        _ => 1,
    }
}
