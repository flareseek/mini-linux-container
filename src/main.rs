use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use nix::unistd::execvp;
use std::ffi::CString;
use std::path::PathBuf;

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

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Run(config) => run(&config)?,
    }
    Ok(())
}

fn run(config: &RunArgs) -> Result<()> {
    child(config).context("컨테이너 실행 실패")
}

fn child(config: &RunArgs) -> Result<()> {
    let Err(e) = execvp(&config.cmd[0], &config.cmd);
    Err(e).with_context(|| format!("[child] execvp {:?} 실패", config.cmd[0]))
}
