//! Demo CLI for Grunt.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use grunt::{Grunt, GruntConfig, GruntError, TemplateSpec, WasiPolicy};

#[derive(Parser, Debug)]
#[command(author, version, about = "Grunt demo CLI")]
struct Cli {
    /// Root directory for demo state and caches.
    #[arg(long, default_value = "./demo_data")]
    root_dir: PathBuf,
    /// Skip warmup compile in `Grunt::new`.
    #[arg(long)]
    no_warmup: bool,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Compile and execute a script file.
    Run {
        /// Path to a `.rs` script.
        script_file: PathBuf,
    },
    /// Cache maintenance and inspection.
    Cache {
        #[command(subcommand)]
        command: CacheCommand,
    },
}

#[derive(Subcommand, Debug)]
enum CacheCommand {
    /// Delete demo cache and reinitialize.
    Reset,
    /// Print cache artifact count and total size.
    Info,
}

#[tokio::main]
async fn main() -> ExitCode {
    match run_cli().await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("host_error: {err:#}");
            ExitCode::from(1)
        }
    }
}

async fn run_cli() -> Result<ExitCode> {
    let cli = Cli::parse();
    let config = demo_config(cli.root_dir, cli.no_warmup);

    match cli.command {
        Commands::Run { script_file } => run_script(&config, &script_file).await,
        Commands::Cache {
            command: CacheCommand::Reset,
        } => reset_cache(&config).await,
        Commands::Cache {
            command: CacheCommand::Info,
        } => cache_info(&config).await,
    }
}

fn demo_config(root_dir: PathBuf, skip_warmup: bool) -> GruntConfig<()> {
    let mut config = GruntConfig::new(root_dir, TemplateSpec::default(), Box::new(()));
    config.max_concurrent_builds = 2;
    config.execution_timeout = Duration::from_secs(5);
    config.skip_warmup = skip_warmup;
    config.wasi_policy = WasiPolicy::deny_all();
    config
}

async fn run_script(config: &GruntConfig<()>, script_file: &Path) -> Result<ExitCode> {
    let source = fs::read_to_string(script_file)
        .with_context(|| format!("failed to read script {}", script_file.display()))?;

    let grunt = Grunt::new(clone_config(config)).await?;
    let compiled = match grunt.prepare(source).await {
        Ok(compiled) => compiled,
        Err(err) => return Ok(print_error(err)),
    };

    let prepared = compiled.bind::<(), String>();
    match prepared.execute((), ()).await {
        Ok(value) => {
            println!("success: {value}");
            Ok(ExitCode::SUCCESS)
        }
        Err(err) => Ok(print_error(err)),
    }
}

async fn reset_cache(config: &GruntConfig<()>) -> Result<ExitCode> {
    if config.root_dir.exists() {
        fs::remove_dir_all(&config.root_dir)
            .with_context(|| format!("failed to remove {}", config.root_dir.display()))?;
    }

    let grunt = Grunt::new(clone_config(config)).await?;
    drop(grunt);
    println!("cache reset");
    Ok(ExitCode::SUCCESS)
}

async fn cache_info(config: &GruntConfig<()>) -> Result<ExitCode> {
    let grunt = Grunt::new(clone_config(config)).await?;
    let (count, bytes) = grunt.cache_stats()?;
    println!("artifacts: {count}");
    println!("bytes: {bytes}");
    Ok(ExitCode::SUCCESS)
}

fn print_error(err: GruntError) -> ExitCode {
    match err {
        GruntError::CompileError(report) => {
            eprintln!("compile_error");
            eprintln!("{}", report.to_json());
        }
        err @ GruntError::GuestError(_) => {
            eprintln!("guest_error");
            match err.as_guest_error::<String>() {
                Some(Ok(value)) => eprintln!("{value}"),
                Some(Err(decode_err)) => eprintln!("failed to decode guest error: {decode_err}"),
                None => unreachable!(),
            }
        }
        GruntError::Trap {
            message,
            captured_stderr,
        } => {
            eprintln!("trap");
            eprintln!("{message}");
            if !captured_stderr.is_empty() {
                eprintln!("{captured_stderr}");
            }
        }
        GruntError::Timeout => {
            eprintln!("timeout");
        }
        GruntError::HostError(err) => {
            eprintln!("host_error");
            eprintln!("{err:#}");
        }
        err => {
            eprintln!("error: {err}");
        }
    }
    ExitCode::from(1)
}

fn clone_config(config: &GruntConfig<()>) -> GruntConfig<()> {
    GruntConfig {
        root_dir: config.root_dir.clone(),
        max_concurrent_builds: config.max_concurrent_builds,
        workspace_mode: config.workspace_mode,
        template: config.template.clone(),
        wasi_policy: config.wasi_policy.clone(),
        host: Box::new(()),
        execution_timeout: config.execution_timeout,
        max_memory_bytes: config.max_memory_bytes,
        max_table_elements: config.max_table_elements,
        cache_max_bytes: config.cache_max_bytes,
        cache_ttl: config.cache_ttl,
        max_component_cache_entries: config.max_component_cache_entries,
        epoch_interval: config.epoch_interval,
        gc_interval: config.gc_interval,
        skip_warmup: config.skip_warmup,
    }
}
