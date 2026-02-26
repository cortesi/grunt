//! Demo CLI for Grunt.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use grunt::{
    CompilePolicy, Dependency, DependencySource, Grunt, GruntConfig, GruntError, HostApi,
    HostRegistry, TemplateSpec, WasiPolicy,
};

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
    /// Print API documentation for scripts.
    ApiDocs,
}

#[derive(Subcommand, Debug)]
enum CacheCommand {
    /// Delete demo cache and reinitialize.
    Reset,
    /// Print cache artifact count and total size.
    Info,
}

#[derive(Debug)]
struct DemoHostState {
    next_ticket: u64,
    recorded_lines: Vec<String>,
}

impl Default for DemoHostState {
    fn default() -> Self {
        Self {
            next_ticket: 1000,
            recorded_lines: Vec::new(),
        }
    }
}

#[derive(Debug, Default)]
struct DemoHostApi;

impl HostApi<DemoHostState> for DemoHostApi {
    fn register(
        &self,
        registry: &mut HostRegistry<DemoHostState>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        grunt::register_host_fn!(
            registry,
            "host_name",
            |_state: &mut DemoHostState| async move { Ok::<String, String>("demo-host".into()) }
        );
        grunt::register_host_fn!(
            registry,
            "next_ticket",
            |state: &mut DemoHostState| async move {
                let next = state.next_ticket;
                state.next_ticket += 1;
                Ok::<u64, String>(next)
            }
        );
        grunt::register_host_fn!(
            registry,
            "record_line",
            |state: &mut DemoHostState, line: String| async move {
                state.recorded_lines.push(line);
                let count = u32::try_from(state.recorded_lines.len())
                    .map_err(|_| "record count overflow".to_owned())?;
                Ok::<u32, String>(count)
            }
        );
        grunt::register_host_fn!(
            registry,
            "internal_state_len",
            |state: &mut DemoHostState| async move {
                let count = u32::try_from(state.recorded_lines.len())
                    .map_err(|_| "record count overflow".to_owned())?;
                Ok::<u32, String>(count)
            }
        );
        Ok(())
    }

    fn api_docs(&self) -> Option<String> {
        Some(
            r#"/// Return a stable host label for this process.
fn host_name() -> Result<String, String>;
/// Allocate the next monotonically increasing ticket id.
fn next_ticket() -> Result<u64, String>;
/// Persist a formatted event line and return the total number of records.
fn record_line(line: String) -> Result<u32, String>;
#[doc(hidden)]
/// Internal debug function not intended for script authors.
fn internal_state_len() -> Result<u32, String>;"#
                .into(),
        )
    }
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

    match cli.command {
        Commands::Run { script_file } => {
            run_script(demo_config(cli.root_dir, cli.no_warmup), &script_file).await
        }
        Commands::Cache {
            command: CacheCommand::Reset,
        } => reset_cache(demo_config(cli.root_dir, cli.no_warmup)).await,
        Commands::Cache {
            command: CacheCommand::Info,
        } => cache_info(demo_config(cli.root_dir, cli.no_warmup)).await,
        Commands::ApiDocs => api_docs_cmd(demo_config(cli.root_dir, cli.no_warmup)).await,
    }
}

fn demo_config(root_dir: PathBuf, skip_warmup: bool) -> GruntConfig<DemoHostState> {
    let mut helpers_src = HashMap::new();
    helpers_src.insert(
        PathBuf::from("src/demo_surface.rs"),
        r#"/// Structured event shape scripts can use when formatting lines.
pub struct EventLine {
    /// Canonical host label.
    pub label: String,
    /// Monotonic ticket number.
    pub ticket: u64,
}

impl EventLine {
    /// Build a new event descriptor from script-visible host data.
    pub fn new(label: String, ticket: u64) -> Self {
        Self { label, ticket }
    }
}

/// Normalize host labels into a stable lowercase slug.
pub fn canonicalize_label(raw: &str) -> String {
    raw.trim().to_lowercase().replace(' ', "-")
}

#[doc(hidden)]
pub fn format_ticket(ticket: u64) -> String {
    let mut buf = itoa::Buffer::new();
    format!("ticket-{}", buf.format(ticket))
}

/// Format an event line from a structured event descriptor.
pub fn format_event(event: &EventLine) -> String {
    format!("{}::{}", event.label, format_ticket(event.ticket))
}"#
        .to_owned(),
    );

    let spec = TemplateSpec {
        dependencies: vec![Dependency {
            name: "itoa".to_owned(),
            version: "1".to_owned(),
            source: DependencySource::CratesIo,
            features: vec![],
        }],
        helpers_src,
        compile_policy: CompilePolicy::default(),
    };
    let mut config = GruntConfig::new(root_dir, spec, Box::new(DemoHostApi));
    config.max_concurrent_builds = 2;
    config.execution_timeout = Duration::from_secs(5);
    config.skip_warmup = skip_warmup;
    config.wasi_policy = WasiPolicy::deny_all();
    config
}

async fn run_script(config: GruntConfig<DemoHostState>, script_file: &Path) -> Result<ExitCode> {
    let source = fs::read_to_string(script_file)
        .with_context(|| format!("failed to read script {}", script_file.display()))?;

    let grunt = Grunt::new(config).await?;
    let compiled = match grunt.prepare(source).await {
        Ok(compiled) => compiled,
        Err(err) => return Ok(print_error(err)),
    };

    let prepared = compiled.bind::<(), String>();
    match prepared.execute((), DemoHostState::default()).await {
        Ok(value) => {
            println!("success: {value}");
            Ok(ExitCode::SUCCESS)
        }
        Err(err) => Ok(print_error(err)),
    }
}

async fn reset_cache(config: GruntConfig<DemoHostState>) -> Result<ExitCode> {
    if config.root_dir.exists() {
        fs::remove_dir_all(&config.root_dir)
            .with_context(|| format!("failed to remove {}", config.root_dir.display()))?;
    }

    let grunt = Grunt::new(config).await?;
    drop(grunt);
    println!("cache reset");
    Ok(ExitCode::SUCCESS)
}

async fn cache_info(config: GruntConfig<DemoHostState>) -> Result<ExitCode> {
    let grunt = Grunt::new(config).await?;
    let (count, bytes) = grunt.cache_stats()?;
    println!("artifacts: {count}");
    println!("bytes: {bytes}");
    Ok(ExitCode::SUCCESS)
}

async fn api_docs_cmd(config: GruntConfig<DemoHostState>) -> Result<ExitCode> {
    let grunt = Grunt::new(config).await?;
    let docs = grunt.api_docs().await?;
    print!("{}", docs.render());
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
        GruntError::Internal(err) => {
            eprintln!("internal_error");
            eprintln!("{err:#}");
        }
        err => {
            eprintln!("error: {err}");
        }
    }
    ExitCode::from(1)
}
