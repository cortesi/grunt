//! Workspace automation tasks.

use std::process::Command;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(author, version, about)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Run format and lint checks.
    Tidy,
    /// Run full workspace tests.
    Test,
    /// Run workspace checks.
    Check,
}

fn run(cmd: &str, args: &[&str]) -> Result<()> {
    let status = Command::new(cmd)
        .args(args)
        .status()
        .with_context(|| format!("failed to start {cmd}"))?;
    if status.success() {
        Ok(())
    } else {
        anyhow::bail!("command failed: {cmd} {}", args.join(" "))
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Tidy => {
            run("cargo", &["fmt", "--all"])?;
            run(
                "cargo",
                &[
                    "clippy",
                    "--workspace",
                    "--all-targets",
                    "--",
                    "-D",
                    "warnings",
                ],
            )
        }
        Commands::Test => run("cargo", &["test", "--workspace"]),
        Commands::Check => run("cargo", &["check", "--workspace", "--all-targets"]),
    }
}
