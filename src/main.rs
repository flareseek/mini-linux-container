use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use nix::fcntl::OFlag;
use nix::mount::{MntFlags, MsFlags, mount, umount2};
use nix::sched::{CloneFlags, clone};
use nix::sys::signal::{SigHandler, Signal, signal};
use nix::sys::wait::{WaitStatus, waitpid};
use nix::unistd::{chdir, execvp, pipe2, pivot_root, read, sethostname, write};
use std::ffi::CString;
use std::fs;
use std::os::fd::OwnedFd;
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
    let (read_fd, write_fd) = pipe2(OFlag::O_CLOEXEC).context("[parent] pipe2 실패")?;

    let mut read_fd = Some(read_fd);
    let mut write_fd = Some(write_fd);

    let flags = CloneFlags::CLONE_NEWUTS // hostname
        | CloneFlags::CLONE_NEWPID // pid
        | CloneFlags::CLONE_NEWNS // mount
        | CloneFlags::CLONE_NEWIPC // shared memory
        | CloneFlags::CLONE_NEWNET; // network

    let overlay_dir = PathBuf::from(format!(
        "/tmp/mini-container-overlay-{}",
        std::process::id()
    ));
    let mut stack = vec![0u8; STACK_SIZE];
    let callback = Box::new(|| {
        let read_fd = read_fd.take().unwrap();
        let write_fd = write_fd.take().unwrap();
        match child_main(config, &overlay_dir, read_fd, write_fd) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("컨테이너 실행 실패: {:?}", e);
                1
            }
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
    drop(read_fd);
    let write_fd = write_fd.context("[parent] write_fd take 실패")?;

    // 컨테이너 안 프로세스가 signal 받도록
    unsafe {
        signal(Signal::SIGINT, SigHandler::SigIgn)?;
        signal(Signal::SIGQUIT, SigHandler::SigIgn)?;
    }

    /*
     * cgroup, network 설정
     */

    write(&write_fd, b"1").context("[parent] 컨테이너 시작 신호 전송 실패")?;
    drop(write_fd);

    let status = waitpid(child_pid, None).context("[parent] waitpid 실패")?;
    if overlay_dir.exists() {
        fs::remove_dir_all(&overlay_dir).context("[parent] overlay_dir 제거 실패")?;
    }
    Ok(exit_code(status))
}

fn child_main(
    config: &RunArgs,
    overlay_dir: &Path,
    read_fd: OwnedFd,
    write_fd: OwnedFd,
) -> Result<()> {
    drop(write_fd);
    let mut buf = [0u8; 1];

    let n = read(&read_fd, &mut buf).context("[child] 컨테이너 시작 신호 수신 실패")?;
    drop(read_fd);

    if n == 0 {
        bail!("[child] 컨테이너 시작 신호 수신 실패 (EOF)");
    }

    sethostname(&config.hostname).context("[child] sethostname 실패")?;
    setup_rootfs(config, overlay_dir).context("[child] setup_rootfs 실패")?;
    let Err(e) = execvp(&config.cmd[0], &config.cmd);
    Err(e).with_context(|| format!("[child] execvp {:?} 실패", config.cmd[0]))
}

fn setup_rootfs(config: &RunArgs, overlay_dir: &Path) -> Result<()> {
    mount(
        None::<&str>,
        "/",
        None::<&str>,
        MsFlags::MS_REC | MsFlags::MS_PRIVATE,
        None::<&str>,
    )
    .context("[child] mount --make-rprivate 실패")?;

    let merged_dir = setup_overlay(config, overlay_dir).context("[child] setup_overlay 실패")?;

    setup_device(&merged_dir).context("[child] setup_device 실패")?;
    // cd base; mkdir old_root; pivot_root . old_root; cd / 이지만
    // pivot_root(".", ".") 로 대체 (umount 할때 나중에 mount 된 것부터 해제되므로)
    chdir(&merged_dir).context("[child] chdir 실패")?;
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

fn setup_overlay(config: &RunArgs, overlay_dir: &Path) -> Result<PathBuf> {
    let upper_dir = overlay_dir.join("upper");
    let work_dir = overlay_dir.join("work");
    let merged_dir = overlay_dir.join("merged");

    fs::create_dir_all(&upper_dir).context("[child] overlay upper_dir 생성 실패")?;
    fs::create_dir_all(&work_dir).context("[child] overlay work_dir 생성 실패")?;
    fs::create_dir_all(&merged_dir).context("[child] overlay merged_dir 생성 실패")?;

    let mut lower_dirs: Vec<String> = config
        .layers
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    lower_dirs.push(config.base.display().to_string());
    let lower_dirs = lower_dirs.join(":");

    let options = format!(
        "lowerdir={},upperdir={},workdir={}",
        lower_dirs,
        upper_dir.display(),
        work_dir.display()
    );

    mount(
        Some("overlay"),
        &merged_dir,
        Some("overlay"),
        MsFlags::empty(),
        Some(options.as_str()),
    )
    .context("[child] mount overlay 실패")?;

    Ok(merged_dir)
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
