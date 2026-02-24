//! Cargo build execution.

use std::path::Path;

use tokio::process::Command;
use wasmtime::component::Component;
use wasmtime::{Config, Engine};

use crate::config::CompilePolicy;
use crate::error::{Diagnostic, GruntError, ToolchainInfo};
use crate::forge::diag;

/// Successful compile output.
#[derive(Debug, Clone)]
pub struct CompileOutput {
    /// Component bytes.
    pub component: Vec<u8>,
    /// Warning diagnostics.
    pub warnings: Vec<Diagnostic>,
}

/// Compile the script in a workspace slot.
pub async fn compile_workspace(
    slot_dir: &Path,
    policy: &CompilePolicy,
    toolchain: &ToolchainInfo,
) -> Result<CompileOutput, GruntError> {
    let mut command = Command::new("cargo");
    command
        .arg("build")
        .arg("--target")
        .arg("wasm32-wasip2")
        .arg("--frozen")
        .arg("--message-format=json")
        .current_dir(slot_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let output = command.output().await.map_err(|err| {
        GruntError::HostError(anyhow::anyhow!("failed to run cargo build: {err}"))
    })?;

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

    let parsed = diag::parse(&stdout, &stderr, toolchain, output.status.success());
    if let Some(report) = parsed.report {
        return Err(GruntError::CompileError(report));
    }

    let wasm_path = slot_dir.join("target/wasm32-wasip2/debug/grunt_script.wasm");
    let bytes = tokio::fs::read(&wasm_path).await.map_err(|err| {
        GruntError::HostError(anyhow::anyhow!(
            "compiled artifact missing at {}: {err}",
            wasm_path.display()
        ))
    })?;

    if bytes.len() as u64 > policy.max_artifact_bytes {
        return Err(GruntError::HostError(anyhow::anyhow!(
            "artifact exceeds max_artifact_bytes ({} > {})",
            bytes.len(),
            policy.max_artifact_bytes
        )));
    }

    if !looks_like_expected_component(&bytes) {
        return Err(GruntError::HostError(anyhow::anyhow!(
            "compiled artifact did not match expected world shape"
        )));
    }

    Ok(CompileOutput {
        component: bytes,
        warnings: parsed.warnings,
    })
}

fn looks_like_expected_component(bytes: &[u8]) -> bool {
    let mut config = Config::new();
    config.wasm_component_model(true);
    let Ok(engine) = Engine::new(&config) else {
        return false;
    };

    Component::new(&engine, bytes).is_ok()
}
