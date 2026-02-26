//! Demo CLI for Grunt.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use grunt::{
    Dependency, DependencySource, ErrorDisposition, Grunt, HostApi, HostRegistry, TemplateSpec,
    WasiPolicy,
};

mod demo_types;

use demo_types::{CallerInfo, DemoRequest, DemoResponse};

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
    /// Compile and validate a script without executing it.
    Check {
        /// Path to a `.rs` script.
        script_file: PathBuf,
    },
    /// Print cache totals and per-entry sizes.
    Stats,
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

const DEMO_SCRIPT_API_SRC: &str = concat!(
    include_str!("demo_types.rs"),
    "\n\n",
    include_str!("../scripts/demo_surface.rs")
);

impl HostApi<DemoHostState> for DemoHostApi {
    fn register(
        &self,
        registry: &mut HostRegistry<DemoHostState>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        registry.register_script_entrypoint_types::<DemoRequest, DemoResponse, String>();
        grunt::register_host_fn!(
            registry,
            "host_name",
            /// Return a stable host label for this process.
            |_state: &mut DemoHostState| async move { Ok::<String, String>("demo-host".into()) }
        );
        grunt::register_host_fn!(
            registry,
            "next_ticket",
            /// Allocate the next monotonically increasing ticket id.
            |state: &mut DemoHostState| async move {
                let next = state.next_ticket;
                state.next_ticket += 1;
                Ok::<u64, String>(next)
            }
        );
        grunt::register_host_fn!(
            registry,
            "record_line",
            /// Persist a formatted event line and return the total number of records.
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
            #[doc(hidden)]
            /// Internal debug function not intended for script authors.
            |state: &mut DemoHostState| async move {
                let count = u32::try_from(state.recorded_lines.len())
                    .map_err(|_| "record count overflow".to_owned())?;
                Ok::<u32, String>(count)
            }
        );
        Ok(())
    }
}

fn demo_config(root_dir: PathBuf, skip_warmup: bool) -> grunt::Config<DemoHostState> {
    let spec = TemplateSpec::builder()
        .dependency(Dependency {
            name: "itoa".to_owned(),
            version: "1".to_owned(),
            source: DependencySource::CratesIo,
            features: vec![],
        })
        .helper("demo_script_api", DEMO_SCRIPT_API_SRC)
        .build();
    grunt::Config::builder(root_dir, spec, Box::new(DemoHostApi))
        .with_max_concurrent_builds(2)
        .with_execution_timeout(Duration::from_secs(5))
        .with_skip_warmup(skip_warmup)
        .with_wasi_policy(WasiPolicy::deny_all())
        .build()
}

async fn run_script(config: grunt::Config<DemoHostState>, script_file: &Path) -> Result<ExitCode> {
    let source = fs::read_to_string(script_file)
        .with_context(|| format!("failed to read script {}", script_file.display()))?;

    let grunt = Grunt::new(config).await?;
    let compiled = match grunt.prepare(source).await {
        Ok(compiled) => compiled,
        Err(err) => return Ok(print_error(err)),
    };

    let prepared = compiled.bind::<DemoRequest, DemoResponse>();
    match prepared
        .execute(demo_request(), DemoHostState::default())
        .await
    {
        Ok(value) => {
            println!("success: {}", value.line);
            println!("event: {} ({})", value.event.label, value.event.ticket);
            println!("records: {}", value.records);
            if !value.audit.is_empty() {
                println!("audit: {}", value.audit.join(" | "));
            }
            Ok(ExitCode::SUCCESS)
        }
        Err(err) => Ok(print_error(err)),
    }
}

async fn check_script(
    config: grunt::Config<DemoHostState>,
    script_file: &Path,
) -> Result<ExitCode> {
    let source = fs::read_to_string(script_file)
        .with_context(|| format!("failed to read script {}", script_file.display()))?;

    let grunt = Grunt::new(config).await?;
    match grunt.check(source).await {
        Ok(report) => {
            println!("check_ok");
            println!("script_id: {}", report.script_id);
            println!("issues: {}", report.warnings.len());
            for warning in &report.warnings {
                print_warning_issue(warning);
            }
            Ok(ExitCode::SUCCESS)
        }
        Err(err) => Ok(print_error(err)),
    }
}

fn demo_request() -> DemoRequest {
    DemoRequest {
        caller: CallerInfo {
            user_id: 7,
            display_name: "Example Caller".to_owned(),
        },
        message: "demo payload".to_owned(),
        tags: vec!["smoke".to_owned(), "demo".to_owned()],
    }
}

async fn reset_cache(config: grunt::Config<DemoHostState>) -> Result<ExitCode> {
    if config.root_dir.exists() {
        fs::remove_dir_all(&config.root_dir)
            .with_context(|| format!("failed to remove {}", config.root_dir.display()))?;
    }

    let grunt = Grunt::new(config).await?;
    drop(grunt);
    println!("cache reset");
    Ok(ExitCode::SUCCESS)
}

async fn cache_info(config: grunt::Config<DemoHostState>) -> Result<ExitCode> {
    let grunt = Grunt::new(config).await?;
    let stats = grunt.cache_stats()?;
    println!("artifacts: {}", stats.artifacts);
    println!(
        "bytes: {} ({})",
        stats.total_bytes,
        format_bytes(stats.total_bytes)
    );
    Ok(ExitCode::SUCCESS)
}

async fn stats_cmd(config: grunt::Config<DemoHostState>) -> Result<ExitCode> {
    let grunt = Grunt::new(config).await?;
    let total_bytes = grunt.cache_stats()?.total_bytes;
    let entries = grunt.cache_entry_stats()?;

    println!("cache_bytes: {total_bytes} ({})", format_bytes(total_bytes));
    println!("entries: {}", entries.len());
    for entry in entries {
        println!(
            "entry {} {} ({})",
            entry.script_id,
            entry.bytes,
            format_bytes(entry.bytes)
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes == 0 {
        return "0 B".to_owned();
    }

    let mut value = bytes;
    let mut remainder = 0_u64;
    let mut unit_index = 0_usize;
    while value >= 1024 && unit_index + 1 < UNITS.len() {
        remainder = value % 1024;
        value /= 1024;
        unit_index += 1;
    }

    if unit_index == 0 {
        format!("{bytes} {}", UNITS[unit_index])
    } else {
        let tenths = (remainder * 10) / 1024;
        format!("{value}.{tenths} {}", UNITS[unit_index])
    }
}

fn print_warning_issue(diagnostic: &grunt::Diagnostic) {
    if let Some(code) = &diagnostic.code {
        println!("warning[{code}]: {}", diagnostic.message.trim());
    } else {
        println!("warning: {}", diagnostic.message.trim());
    }

    for span in &diagnostic.spans {
        println!(
            "  at {}:{}:{}-{}:{}",
            span.file, span.line_start, span.column_start, span.line_end, span.column_end
        );
        if let Some(label) = &span.label {
            println!("    label: {}", label.trim());
        }
    }
}

async fn api_docs_cmd(config: grunt::Config<DemoHostState>) -> Result<ExitCode> {
    let grunt = Grunt::new(config).await?;
    let docs = grunt.api_docs().await?;
    print!("{}", docs.render());
    Ok(ExitCode::SUCCESS)
}

fn print_error(err: grunt::Error) -> ExitCode {
    eprintln!("{}", err.to_text());
    match err.disposition() {
        ErrorDisposition::ScriptFeedback => ExitCode::from(2),
        ErrorDisposition::HostFatal => ExitCode::from(1),
    }
}

async fn run_cli() -> Result<ExitCode> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Run { script_file } => {
            run_script(demo_config(cli.root_dir, cli.no_warmup), &script_file).await
        }
        Commands::Check { script_file } => {
            check_script(demo_config(cli.root_dir, cli.no_warmup), &script_file).await
        }
        Commands::Stats => stats_cmd(demo_config(cli.root_dir, cli.no_warmup)).await,
        Commands::Cache {
            command: CacheCommand::Reset,
        } => reset_cache(demo_config(cli.root_dir, cli.no_warmup)).await,
        Commands::Cache {
            command: CacheCommand::Info,
        } => cache_info(demo_config(cli.root_dir, cli.no_warmup)).await,
        Commands::ApiDocs => api_docs_cmd(demo_config(cli.root_dir, cli.no_warmup)).await,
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
