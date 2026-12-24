use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(author, version, about)]
pub struct CliArgs {
    #[arg(short, long)]
    pub gpu_id: Option<String>,
    #[command(subcommand)]
    pub subcommand: CliCommand,
}

#[derive(Subcommand)]
pub enum CliCommand {
    /// List GPUs
    #[clap(alias = "list-gpus")]
    List,
    /// Show GPU info
    Info,
    /// Show GPU stats
    Stats,
    /// Generate debug snapshot
    Snapshot,
}
