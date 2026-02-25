//! Error and diagnostic model.

use std::fmt::{Display, Formatter};

use serde::{Deserialize, Serialize};

use crate::codex;

/// Structured compiler report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompileReport {
    /// Schema version.
    pub schema_version: u32,
    /// Toolchain details.
    pub toolchain: ToolchainInfo,
    /// Diagnostic list.
    pub diagnostics: Vec<Diagnostic>,
    /// Diagnostic counters.
    pub summary: DiagnosticSummary,
    /// Raw process output.
    pub raw: RawOutput,
}

impl CompileReport {
    /// Serialize to canonical JSON schema.
    pub fn to_json(&self) -> String {
        #[derive(Serialize)]
        struct Payload<'a> {
            status: &'static str,
            schema_version: u32,
            toolchain: &'a ToolchainInfo,
            diagnostics: &'a [Diagnostic],
            summary: &'a DiagnosticSummary,
            raw: &'a RawOutput,
        }

        let payload = Payload {
            status: "compile_error",
            schema_version: self.schema_version,
            toolchain: &self.toolchain,
            diagnostics: &self.diagnostics,
            summary: &self.summary,
            raw: &self.raw,
        };

        serde_json::to_string_pretty(&payload)
            .unwrap_or_else(|_| "{\"status\":\"compile_error\"}".to_owned())
    }
}

/// Single normalized diagnostic.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Diagnostic {
    /// Diagnostic level.
    pub level: DiagnosticLevel,
    /// Optional compiler code, such as `E0308`.
    pub code: Option<String>,
    /// Human-readable message.
    pub message: String,
    /// Source spans.
    pub spans: Vec<DiagnosticSpan>,
    /// Optional rendered output.
    pub rendered: Option<String>,
}

/// Span for a diagnostic.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticSpan {
    /// Source file path.
    pub file: String,
    /// Start line.
    pub line_start: u32,
    /// Start column.
    pub column_start: u32,
    /// End line.
    pub line_end: u32,
    /// End column.
    pub column_end: u32,
    /// Optional span label.
    pub label: Option<String>,
    /// Primary-span marker.
    pub is_primary: bool,
    /// Optional code frame.
    pub code_frame: Option<CodeFrame>,
}

/// Pre-rendered source frame.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeFrame {
    /// Starting line for frame.
    pub start_line: u32,
    /// Rendered lines.
    pub lines: Vec<String>,
}

/// Normalized diagnostic levels.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticLevel {
    /// Compiler error.
    Error,
    /// Compiler warning.
    Warning,
    /// Compiler note.
    Note,
    /// Compiler help.
    Help,
}

/// Summary counters.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticSummary {
    /// Number of errors.
    pub errors: u32,
    /// Number of warnings.
    pub warnings: u32,
}

/// Toolchain information.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolchainInfo {
    /// `rustc --version`.
    pub rustc: String,
    /// `cargo --version`.
    pub cargo: String,
}

/// Raw stdout/stderr capture.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawOutput {
    /// Raw stderr.
    pub stderr: String,
    /// Raw stdout.
    pub stdout: String,
}

/// Error encountered when decoding a payload.
#[derive(Debug)]
pub struct DecodeError(String);

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "decode error: {}", self.0)
    }
}
impl std::error::Error for DecodeError {}

/// Top-level error type returned by Grunt.
#[derive(Debug)]
#[non_exhaustive]
pub enum GruntError {
    /// Compilation failed.
    CompileError(CompileReport),
    /// Guest returned a typed error payload.
    GuestError(Vec<u8>),
    /// Guest trap.
    Trap {
        /// Trap message.
        message: String,
        /// Captured stderr for context.
        captured_stderr: String,
    },
    /// Execution timeout.
    Timeout,
    /// Host-side error.
    HostError(anyhow::Error),
}

impl GruntError {
    /// Build a synthetic compile error report for validation failures.
    pub(crate) fn synthetic_compile_error(message: impl Into<String>, line: u32) -> Self {
        let message = message.into();
        let diagnostic = Diagnostic {
            level: DiagnosticLevel::Error,
            code: Some("GRUNT-VALIDATE".to_owned()),
            message: message.clone(),
            spans: vec![DiagnosticSpan {
                file: "src/script.rs".to_owned(),
                line_start: line,
                column_start: 1,
                line_end: line,
                column_end: 1,
                label: Some(message),
                is_primary: true,
                code_frame: None,
            }],
            rendered: None,
        };

        Self::CompileError(CompileReport {
            schema_version: 1,
            toolchain: ToolchainInfo {
                rustc: String::new(),
                cargo: String::new(),
            },
            diagnostics: vec![diagnostic],
            summary: DiagnosticSummary {
                errors: 1,
                warnings: 0,
            },
            raw: RawOutput {
                stderr: String::new(),
                stdout: String::new(),
            },
        })
    }

    /// Decode `GuestError` bytes into a typed error value.
    pub fn as_guest_error<E: serde::de::DeserializeOwned>(&self) -> Option<Result<E, DecodeError>> {
        match self {
            Self::GuestError(bytes) => {
                Some(codex::decode(bytes).map_err(|e| DecodeError(e.to_string())))
            }
            _ => None,
        }
    }
}

impl Display for GruntError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CompileError(report) => write!(
                f,
                "compile error ({} errors, {} warnings)",
                report.summary.errors, report.summary.warnings
            ),
            Self::GuestError(_) => write!(f, "guest returned an error payload"),
            Self::Trap { message, .. } => write!(f, "trap: {message}"),
            Self::Timeout => write!(f, "execution timed out"),
            Self::HostError(err) => write!(f, "host error: {err}"),
        }
    }
}

impl std::error::Error for GruntError {}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    #[test]
    fn compile_report_json_schema() {
        let report = CompileReport {
            schema_version: 1,
            toolchain: ToolchainInfo {
                rustc: "rustc 1".to_owned(),
                cargo: "cargo 1".to_owned(),
            },
            diagnostics: vec![Diagnostic {
                level: DiagnosticLevel::Error,
                code: Some("E0308".to_owned()),
                message: "mismatched types".to_owned(),
                spans: vec![DiagnosticSpan {
                    file: "src/script.rs".to_owned(),
                    line_start: 1,
                    column_start: 1,
                    line_end: 1,
                    column_end: 2,
                    label: None,
                    is_primary: true,
                    code_frame: None,
                }],
                rendered: None,
            }],
            summary: DiagnosticSummary {
                errors: 1,
                warnings: 0,
            },
            raw: RawOutput {
                stderr: String::new(),
                stdout: String::new(),
            },
        };

        let text = report.to_json();
        let json: Value = serde_json::from_str(&text).expect("valid json");
        assert_eq!(json["schema_version"], 1);
        assert_eq!(json["summary"]["errors"], 1);
    }
}
