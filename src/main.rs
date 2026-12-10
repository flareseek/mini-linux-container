use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use nix::fcntl::OFlag;
use nix::mount::{MntFlags, MsFlags, mount, umount2};
use nix::sched::{CloneFlags, clone};
use nix::sys::signal::{SigHandler, Signal, signal};
use nix::sys::wait::{WaitStatus, waitpid};
use nix::unistd::{Pid, chdir, execvp, pipe2, pivot_root, read, sethostname, write};
use std::ffi::CString;
use std::fs;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const STACK_SIZE: usize = 1024 * 1024; // 1MB
const CGROUP_ROOT: &str = "/sys/fs/cgroup";
const HOST_IP: &str = "10.0.0.1/24";
const CONTAINER_IP: &str = "10.0.0.2/24";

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

    // 부모가 signal 무시하도록
    unsafe {
        signal(Signal::SIGINT, SigHandler::SigIgn)?;
        signal(Signal::SIGQUIT, SigHandler::SigIgn)?;
    }

    // cgroup
    let cgroup_dir = Path::new(CGROUP_ROOT).join(format!("mini-container-{child_pid}"));

    let setup_result = (|| -> Result<()> {
        // PID는 Copy trait
        setup_cgroup(&cgroup_dir, child_pid).context("[parent] setup_cgroup 실패")?;
        setup_network(child_pid).context("[parent] setup_network 실패")?;
        write(&write_fd, b"1").context("[parent] 컨테이너 시작 신호 전송 실패")?;
        Ok(())
    })();
    drop(write_fd);

    let status = waitpid(child_pid, None).context("[parent] waitpid 실패")?;
    cleanup_cgroup(&cgroup_dir);
    if overlay_dir.exists() {
        fs::remove_dir_all(&overlay_dir).context("[parent] overlay_dir 제거 실패")?;
    }
    setup_result?;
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

fn setup_cgroup(cg_dir: &Path, pid: Pid) -> Result<()> {
    fs::write(
        Path::new(CGROUP_ROOT).join("cgroup.subtree_control"),
        "+cpu +memory +pids",
    )
    .context("[parent] cgroup.subtree_control 설정 실패")?;

    // 임시로 하드코딩
    fs::create_dir(cg_dir).with_context(|| format!("[parent] {} 생성 실패", cg_dir.display()))?;
    fs::write(cg_dir.join("memory.max"), "100M")
        .with_context(|| format!("[parent] {} memory.max 설정 실패", cg_dir.display()))?;
    fs::write(cg_dir.join("pids.max"), "10")
        .with_context(|| format!("[parent] {} pids.max 설정 실패", cg_dir.display()))?;
    fs::write(cg_dir.join("cpu.max"), "50000 100000")
        .with_context(|| format!("[parent] {} cpu.max 설정 실패", cg_dir.display()))?;
    fs::write(cg_dir.join("cgroup.procs"), format!("{}", pid))
        .with_context(|| format!("[parent] {} cgroup.procs 설정 실패", cg_dir.display()))?;

    Ok(())
}

fn cleanup_cgroup(cg_dir: &Path) {
    if !cg_dir.exists() {
        return;
    }
    for _ in 0..10 {
        if fs::remove_dir(cg_dir).is_ok() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    eprintln!("[parent] warning: {} 삭제 실패", cg_dir.display());
}

fn setup_network(pid: Pid) -> Result<()> {
    let pid_s = pid.to_string();
    let host_if = format!("vh{pid}");
    let ctr_if = format!("vc{pid}");

    run_command(&[
        "ip", "link", "add", &host_if, "type", "veth", "peer", "name", &ctr_if,
    ])?;
    run_command(&["ip", "link", "set", &ctr_if, "netns", &pid_s])?;
    run_command(&["ip", "addr", "add", HOST_IP, "dev", &host_if])?;
    run_command(&["ip", "link", "set", &host_if, "up"])?;

    let in_ns = |args: &[&str]| -> Result<()> {
        let mut full = vec!["nsenter", "-t", &pid_s, "-n"];
        full.extend_from_slice(args);
        run_command(&full)
    };

    in_ns(&["ip", "link", "set", &ctr_if, "name", "eth0"])?;
    in_ns(&["ip", "addr", "add", CONTAINER_IP, "dev", "eth0"])?;
    in_ns(&["ip", "link", "set", "eth0", "up"])?;
    in_ns(&["ip", "link", "set", "lo", "up"])?;
    Ok(())
}

fn run_command(args: &[&str]) -> Result<()> {
    let status = Command::new(args[0])
        .args(&args[1..])
        .status()
        .with_context(|| format!("{} 실행 실패", args[0]))?;

    if !status.success() {
        bail!("명령 실패: {} ({status})", args.join(" "));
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
