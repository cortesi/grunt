//! Demo CLI for Grunt.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use grunt::{
    Dependency, DependencySource, Grunt, GruntConfig, GruntError, HostApi, HostRegistry,
    TemplateSpec, WasiPolicy,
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
    let spec = TemplateSpec::builder()
        .dependency(Dependency {
            name: "itoa".to_owned(),
            version: "1".to_owned(),
            source: DependencySource::CratesIo,
            features: vec![],
        })
        .helper("demo_script_api", DEMO_SCRIPT_API_SRC)
        .build();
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
