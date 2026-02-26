//! Cargo build execution.

use std::collections::BTreeMap;
use std::path::Path;

use tokio::process::Command;
use wasmtime::Engine;
use wasmtime::component::Component;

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
    target_dir: &Path,
    policy: &CompilePolicy,
    toolchain: &ToolchainInfo,
    helper_diagnostic_labels: &BTreeMap<String, String>,
    engine: Engine,
) -> Result<CompileOutput, GruntError> {
    let mut command = Command::new("cargo");
    command
        .arg("build")
        .arg("--target")
        .arg("wasm32-wasip2")
        .arg("--frozen")
        .arg("--message-format=json")
        .env("CARGO_TARGET_DIR", target_dir)
        .current_dir(slot_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let output = command
        .output()
        .await
        .map_err(|err| GruntError::internal(format!("failed to run cargo build: {err}")))?;

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

    let parsed = diag::parse(
        &stdout,
        &stderr,
        toolchain,
        helper_diagnostic_labels,
        output.status.success(),
    );
    if let Some(report) = parsed.report {
        return Err(GruntError::CompileError(report));
    }

    let wasm_path = parsed
        .artifact_path
        .unwrap_or_else(|| slot_dir.join("target/wasm32-wasip2/debug/grunt_script.wasm"));
    let bytes = tokio::fs::read(&wasm_path).await.map_err(|err| {
        GruntError::internal(format!(
            "compiled artifact missing at {}: {err}",
            wasm_path.display()
        ))
    })?;

    if bytes.len() as u64 > policy.max_artifact_bytes {
        return Err(GruntError::internal(format!(
            "artifact exceeds max_artifact_bytes ({} > {})",
            bytes.len(),
            policy.max_artifact_bytes
        )));
    }

    let bytes_clone = bytes.clone();
    let is_valid =
        tokio::task::spawn_blocking(move || Component::new(&engine, &bytes_clone).is_ok())
            .await
            .map_err(|err| GruntError::internal(format!("spawn_blocking failed: {err}")))?;

    if !is_valid {
        return Err(GruntError::internal(
            "compiled artifact did not match expected world shape".to_string(),
        ));
    }

    Ok(CompileOutput {
        component: bytes,
        warnings: parsed.warnings,
    })
}
