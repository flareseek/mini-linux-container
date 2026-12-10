use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use nix::mount::{MntFlags, MsFlags, mount, umount2};
use nix::sched::{CloneFlags, clone};
use nix::sys::signal::Signal;
use nix::sys::wait::{WaitStatus, waitpid};
use nix::unistd::{chdir, execvp, pivot_root, sethostname};
use std::ffi::CString;
use std::fs;
use std::path::{Path, PathBuf};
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
    let flags = CloneFlags::CLONE_NEWUTS // hostname
        | CloneFlags::CLONE_NEWPID // pid
        | CloneFlags::CLONE_NEWNS // mount
        | CloneFlags::CLONE_NEWIPC // shared memory
        | CloneFlags::CLONE_NEWNET; // network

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
    setup_rootfs(&config.base).context("[child] setup_rootfs 실패")?;
    let Err(e) = execvp(&config.cmd[0], &config.cmd);
    Err(e).with_context(|| format!("[child] execvp {:?} 실패", config.cmd[0]))
}

fn setup_rootfs(base: &Path) -> Result<()> {
    mount(
        None::<&str>,
        "/",
        None::<&str>,
        MsFlags::MS_REC | MsFlags::MS_PRIVATE,
        None::<&str>,
    )
    .context("[child] mount --make-rprivate 실패")?;

    // rootfs를 위해 base를 mount
    mount(
        Some(base),
        base,
        None::<&str>,
        MsFlags::MS_BIND | MsFlags::MS_REC,
        None::<&str>,
    )
    .context("[child] mount --bind 실패")?;

    setup_device(base).context("[child] setup_device 실패")?;
    // cd base; mkdir old_root; pivot_root . old_root; cd / 이지만
    // pivot_root(".", ".") 로 대체
    chdir(base).context("[child] chdir 실패")?;
    pivot_root(".", ".").context("[child] pivot_root 실패")?;
    umount2(".", MntFlags::MNT_DETACH).context("[child] umount old_root 실패")?;

    // proc mount
    mount(
        Some("proc"),
        "/proc",
        Some("proc"),
        MsFlags::MS_NOSUID | MsFlags::MS_NOEXEC | MsFlags::MS_NODEV,
        None::<&str>,
    )
    .context("[child] mount proc 실패")?;

    Ok(())
}

fn setup_device(base: &Path) -> Result<()> {
    let dev = base.join("dev");
    mount(
        Some("tmpfs"),
        &dev,
        Some("tmpfs"),
        MsFlags::MS_NOSUID,
        Some("mode=755"),
    )
    .context("[child] mount tmpfs /dev 실패")?;

    // 기본 /dev 장치 source -> target 으로 bind
    for name in ["null", "zero", "random", "urandom", "tty"] {
        let target = dev.join(name);
        fs::File::create(&target).with_context(|| format!("[child] create /dev/{name} 실패"))?;
        let source = Path::new("/dev").join(name);
        mount(
            Some(&source),
            &target,
            None::<&str>,
            MsFlags::MS_BIND,
            None::<&str>,
        )
        .with_context(|| format!("[child] mount /dev/{name} 실패"))?;
    }
    Ok(())
}
fn exit_code(status: WaitStatus) -> i32 {
    match status {
        WaitStatus::Exited(_, code) => code,                 // 정상 종료
        WaitStatus::Signaled(_, sig, _) => 128 + sig as i32, // 시그널로 종료 (Exit Code = 128 + Signal Number)
        _ => 1,
    }
}
