use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser, Debug)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    Run {
        #[arg(short, long)]
        base: PathBuf,

        #[arg(short, long)]
        layers: Vec<PathBuf>,

        #[arg(long, default_value = "mini-container")]
        hostname:String,

        #[arg(short, long, default_value = "/bin/sh")]
        cmd: String,
    }
}

fn main() {
    let cli = Cli::parse();
    println!("{:?}", cli);
}
