//! Error and diagnostic model.

use std::collections::BTreeSet;
use std::fmt::Write as _;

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

    /// Render a plain-text compile report suitable for LLM feedback.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "script_feedback");
        let _ = writeln!(out, "compile_error");
        let _ = writeln!(
            out,
            "summary: {} error(s), {} warning(s)",
            self.summary.errors, self.summary.warnings
        );

        if self.diagnostics.is_empty() {
            let _ = writeln!(out);
            let _ = writeln!(out, "(no diagnostics)");
            return out.trim_end().to_owned();
        }

        for (index, diagnostic) in self.diagnostics.iter().enumerate() {
            let _ = writeln!(out);
            if index > 0 {
                let _ = writeln!(out);
            }
            let _ = write!(out, "{}", render_diagnostic_text(diagnostic));
        }

        out.trim_end().to_owned()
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

impl DiagnosticLevel {
    fn as_text(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Note => "note",
            Self::Help => "help",
        }
    }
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
#[derive(Debug, thiserror::Error)]
#[error("decode error: {0}")]
pub struct DecodeError(String);

// Private string-backed error for GruntError::internal().
#[derive(Debug)]
struct StrError(String);

impl std::fmt::Display for StrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StrError {}

/// Classification for how an integrator should route an error.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ErrorDisposition {
    /// Script-level feedback suitable for an LLM authoring loop.
    ScriptFeedback,
    /// Host-level failure that should be handled by the integrator.
    HostFatal,
}

/// Top-level error type returned by Grunt.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Compilation failed.
    #[error("compile error ({} errors, {} warnings)", .0.summary.errors, .0.summary.warnings)]
    CompileError(CompileReport),
    /// Guest returned a typed error payload.
    #[error("guest returned an error payload")]
    GuestError(Vec<u8>),
    /// Guest trap.
    #[error("trap: {message}")]
    Trap {
        /// Trap message.
        message: String,
        /// Captured stderr for context.
        captured_stderr: String,
    },
    /// Execution timeout.
    #[error("execution timed out")]
    Timeout,
    /// Internal host-side error.
    #[error("internal error: {0}")]
    Internal(Box<dyn std::error::Error + Send + Sync + 'static>),
}

impl Error {
    /// Create an `Internal` error from a string message.
    pub(crate) fn internal(msg: impl Into<String>) -> Self {
        Self::Internal(Box::new(StrError(msg.into())))
    }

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

    /// Return how this error should be handled by an integrator.
    pub fn disposition(&self) -> ErrorDisposition {
        match self {
            Self::CompileError(_) | Self::GuestError(_) | Self::Trap { .. } | Self::Timeout => {
                ErrorDisposition::ScriptFeedback
            }
            Self::Internal(_) => ErrorDisposition::HostFatal,
        }
    }

    /// Render a plain-text representation suitable for logs and LLM feedback loops.
    pub fn to_text(&self) -> String {
        match self {
            Self::CompileError(report) => report.to_text(),
            Self::GuestError(bytes) => render_guest_error_text(bytes),
            Self::Trap {
                message,
                captured_stderr,
            } => render_trap_text(message, captured_stderr),
            Self::Timeout => {
                "script_feedback\ntimeout\nexecution timed out while running script".to_owned()
            }
            Self::Internal(err) => format!("host_fatal\ninternal_error\n{err:#}"),
        }
    }

    /// Return text only for script-feedback errors.
    pub fn script_feedback_text(&self) -> Option<String> {
        (self.disposition() == ErrorDisposition::ScriptFeedback).then(|| self.to_text())
    }
}

fn render_diagnostic_text(diagnostic: &Diagnostic) -> String {
    let mut out = String::new();
    if let Some(code) = &diagnostic.code {
        let _ = writeln!(
            out,
            "{}[{code}]: {}",
            diagnostic.level.as_text(),
            diagnostic.message
        );
    } else {
        let _ = writeln!(
            out,
            "{}: {}",
            diagnostic.level.as_text(),
            diagnostic.message
        );
    }

    if diagnostic.spans.is_empty() {
        return out.trim_end().to_owned();
    }

    for span in &diagnostic.spans {
        let kind = if span.is_primary {
            "primary"
        } else {
            "related"
        };
        let _ = writeln!(
            out,
            "  {kind} at {}:{}:{}-{}:{}",
            span.file, span.line_start, span.column_start, span.line_end, span.column_end
        );
        if let Some(label) = &span.label {
            let _ = writeln!(out, "    label: {}", label.trim());
        }
        if let Some(frame) = &span.code_frame {
            let _ = writeln!(out, "    context:");
            for line in &frame.lines {
                let _ = writeln!(out, "      {}", line.trim_end());
            }
        }
    }

    out.trim_end().to_owned()
}

fn render_guest_error_text(bytes: &[u8]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "script_feedback");
    let _ = writeln!(out, "guest_error");
    match codex::decode::<String>(bytes) {
        Ok(message) => {
            let _ = writeln!(out, "message: {}", message.trim());
            append_location_hints(&mut out, &message);
        }
        Err(err) => {
            let _ = writeln!(
                out,
                "message: failed to decode guest error as String: {err}"
            );
            let _ = writeln!(out, "raw_error_bytes: {}", bytes.len());
        }
    }
    out.trim_end().to_owned()
}

fn render_trap_text(message: &str, captured_stderr: &str) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "script_feedback");
    let _ = writeln!(out, "trap");
    let _ = writeln!(out, "message: {}", message.trim());
    append_location_hints(&mut out, message);

    if !captured_stderr.trim().is_empty() {
        let _ = writeln!(out, "stderr:");
        for line in captured_stderr.lines() {
            let _ = writeln!(out, "  {}", line.trim_end());
        }
        append_location_hints(&mut out, captured_stderr);
    }

    out.trim_end().to_owned()
}

fn append_location_hints(out: &mut String, text: &str) {
    let locations = extract_source_locations(text);
    if locations.is_empty() {
        return;
    }
    let _ = writeln!(out, "location_hints:");
    for location in locations {
        let _ = writeln!(out, "  - {location}");
    }
}

fn extract_source_locations(text: &str) -> Vec<String> {
    let mut locations = BTreeSet::new();
    for token in text.split_whitespace() {
        let token = token.trim_matches(|ch: char| {
            matches!(
                ch,
                '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '"' | '\''
            )
        });
        if let Some(location) = parse_source_location(token) {
            locations.insert(location);
        }
    }
    locations.into_iter().collect()
}

fn parse_source_location(token: &str) -> Option<String> {
    let mut parts = token.rsplitn(3, ':');
    let col = parts.next()?.parse::<u32>().ok()?;
    let line = parts.next()?.parse::<u32>().ok()?;
    let file = parts.next()?;
    if line == 0 || col == 0 || !file.contains(".rs") {
        return None;
    }
    Some(format!("{file}:{line}:{col}"))
}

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

    #[test]
    fn compile_report_text_includes_locations_and_context() {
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
                    line_start: 7,
                    column_start: 5,
                    line_end: 7,
                    column_end: 18,
                    label: Some("expected `u32`".to_owned()),
                    is_primary: true,
                    code_frame: Some(CodeFrame {
                        start_line: 6,
                        lines: vec![
                            "6 | let x = 1;".to_owned(),
                            "7 | let y: u32 = \"no\";".to_owned(),
                        ],
                    }),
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

        let text = report.to_text();
        assert!(text.contains("compile_error"));
        assert!(text.contains("error[E0308]"));
        assert!(text.contains("src/script.rs:7:5-7:18"));
        assert!(text.contains("context:"));
        assert!(text.contains("7 | let y: u32 = \"no\";"));
    }

    #[test]
    fn compile_report_text_separates_diagnostics_with_blank_line() {
        let report = CompileReport {
            schema_version: 1,
            toolchain: ToolchainInfo {
                rustc: "rustc 1".to_owned(),
                cargo: "cargo 1".to_owned(),
            },
            diagnostics: vec![
                Diagnostic {
                    level: DiagnosticLevel::Error,
                    code: Some("E0001".to_owned()),
                    message: "first".to_owned(),
                    spans: Vec::new(),
                    rendered: None,
                },
                Diagnostic {
                    level: DiagnosticLevel::Error,
                    code: Some("E0002".to_owned()),
                    message: "second".to_owned(),
                    spans: Vec::new(),
                    rendered: None,
                },
            ],
            summary: DiagnosticSummary {
                errors: 2,
                warnings: 0,
            },
            raw: RawOutput {
                stderr: String::new(),
                stdout: String::new(),
            },
        };

        let text = report.to_text();
        assert!(text.contains("error[E0001]: first\n\nerror[E0002]: second"));
    }

    #[test]
    fn grunt_error_disposition_routes_internal_as_fatal() {
        let compile = Error::synthetic_compile_error("bad", 3);
        assert_eq!(compile.disposition(), ErrorDisposition::ScriptFeedback);
        assert!(compile.script_feedback_text().is_some());

        let internal = Error::internal("disk failure");
        assert_eq!(internal.disposition(), ErrorDisposition::HostFatal);
        assert!(internal.script_feedback_text().is_none());
        assert!(internal.to_text().contains("host_fatal"));
    }

    #[test]
    fn trap_text_extracts_location_hint() {
        let err = Error::Trap {
            message: "panic at src/script.rs:12:9".to_owned(),
            captured_stderr: String::new(),
        };
        let text = err.to_text();
        assert!(text.contains("trap"));
        assert!(text.contains("location_hints"));
        assert!(text.contains("src/script.rs:12:9"));
    }
}
