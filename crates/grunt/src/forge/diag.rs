//! rustc diagnostic parsing.

use std::collections::BTreeMap;
use std::path::PathBuf;

use cargo_metadata::diagnostic::DiagnosticLevel as CargoDiagnosticLevel;
use cargo_metadata::{CompilerMessage, Message};

use crate::error::{
    CodeFrame, CompileReport, Diagnostic, DiagnosticLevel, DiagnosticSpan, DiagnosticSummary,
    RawOutput, ToolchainInfo,
};

/// Parsed output from a cargo build stream.
#[derive(Debug, Clone)]
pub struct ParsedDiagnostics {
    /// Compiler warnings extracted from build messages.
    pub warnings: Vec<Diagnostic>,
    /// Path to compiled wasm artifact, when present.
    pub artifact_path: Option<PathBuf>,
    /// Compile report when build failed.
    pub report: Option<CompileReport>,
}

/// Parse cargo JSON output into normalized diagnostics.
pub fn parse(
    stdout: &str,
    stderr: &str,
    toolchain: &ToolchainInfo,
    helper_diagnostic_labels: &BTreeMap<String, String>,
    success: bool,
) -> ParsedDiagnostics {
    let mut diagnostics = Vec::new();
    let mut artifact_path = None;
    let mut build_success = success;

    for message in Message::parse_stream(stdout.as_bytes()) {
        let Ok(message) = message else {
            continue;
        };

        match message {
            Message::CompilerMessage(CompilerMessage { message, .. }) => {
                diagnostics.push(convert_diagnostic(message, helper_diagnostic_labels));
            }
            Message::CompilerArtifact(artifact) => {
                if let Some(path) = artifact
                    .filenames
                    .iter()
                    .find(|path| path.extension().is_some_and(|ext| ext == "wasm"))
                {
                    artifact_path = Some(path.as_std_path().to_path_buf());
                }
            }
            Message::BuildFinished(result) => {
                build_success = result.success;
            }
            _ => {}
        }
    }

    if diagnostics.is_empty() {
        parse_fallback_lines(
            stdout,
            helper_diagnostic_labels,
            &mut diagnostics,
            &mut build_success,
        );
    }
    diagnostics.retain(|diagnostic| !is_non_actionable_warning(diagnostic));

    let summary = DiagnosticSummary {
        errors: diagnostics
            .iter()
            .filter(|d| matches!(d.level, DiagnosticLevel::Error))
            .count() as u32,
        warnings: diagnostics
            .iter()
            .filter(|d| matches!(d.level, DiagnosticLevel::Warning))
            .count() as u32,
    };

    let report = if build_success && summary.errors == 0 {
        None
    } else {
        Some(CompileReport {
            schema_version: 1,
            toolchain: toolchain.clone(),
            diagnostics: diagnostics.clone(),
            summary,
            raw: RawOutput {
                stderr: stderr.to_owned(),
                stdout: stdout.to_owned(),
            },
        })
    };

    let warnings = diagnostics
        .into_iter()
        .filter(|d| matches!(d.level, DiagnosticLevel::Warning))
        .collect();

    ParsedDiagnostics {
        warnings,
        artifact_path,
        report,
    }
}

fn is_non_actionable_warning(diagnostic: &Diagnostic) -> bool {
    matches!(diagnostic.level, DiagnosticLevel::Warning)
        && !diagnostic
            .spans
            .iter()
            .any(|span| is_script_source_file(&span.file))
}

fn is_script_source_file(file: &str) -> bool {
    let normalized = file.replace('\\', "/");
    normalized == "src/script.rs" || normalized.ends_with("/src/script.rs")
}

fn convert_diagnostic(
    message: cargo_metadata::diagnostic::Diagnostic,
    helper_diagnostic_labels: &BTreeMap<String, String>,
) -> Diagnostic {
    let spans = message
        .spans
        .into_iter()
        .map(|span| {
            let code_frame = if span.text.is_empty() {
                None
            } else {
                let start_line = to_u32(span.line_start);
                Some(CodeFrame {
                    start_line,
                    lines: span
                        .text
                        .into_iter()
                        .enumerate()
                        .map(|(i, line)| format!("{} | {}", start_line + i as u32, line.text))
                        .collect(),
                })
            };

            DiagnosticSpan {
                file: remap_diagnostic_file(span.file_name, helper_diagnostic_labels),
                line_start: to_u32(span.line_start),
                column_start: to_u32(span.column_start),
                line_end: to_u32(span.line_end),
                column_end: to_u32(span.column_end),
                label: span.label,
                is_primary: span.is_primary,
                code_frame,
            }
        })
        .collect();

    Diagnostic {
        level: map_level(message.level),
        code: message.code.map(|code| code.code),
        message: message.message,
        spans,
        rendered: message.rendered,
    }
}

fn map_level(level: CargoDiagnosticLevel) -> DiagnosticLevel {
    match level {
        CargoDiagnosticLevel::Error | CargoDiagnosticLevel::Ice => DiagnosticLevel::Error,
        CargoDiagnosticLevel::FailureNote => DiagnosticLevel::Note,
        CargoDiagnosticLevel::Warning => DiagnosticLevel::Warning,
        CargoDiagnosticLevel::Note => DiagnosticLevel::Note,
        CargoDiagnosticLevel::Help => DiagnosticLevel::Help,
        _ => DiagnosticLevel::Note,
    }
}

fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn remap_diagnostic_file(
    file: String,
    helper_diagnostic_labels: &BTreeMap<String, String>,
) -> String {
    let normalized = file.replace('\\', "/");
    for (helper_path, label) in helper_diagnostic_labels {
        if normalized == *helper_path || normalized.ends_with(&format!("/{helper_path}")) {
            return format!("host helper `{label}`");
        }
    }
    file
}

fn parse_fallback_lines(
    stdout: &str,
    helper_diagnostic_labels: &BTreeMap<String, String>,
    diagnostics: &mut Vec<Diagnostic>,
    build_success: &mut bool,
) {
    for line in stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let Ok(json) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };

        match json.get("reason").and_then(serde_json::Value::as_str) {
            Some("compiler-message") => {
                let Some(message) = json.get("message").cloned() else {
                    continue;
                };
                let Ok(message) =
                    serde_json::from_value::<cargo_metadata::diagnostic::Diagnostic>(message)
                else {
                    continue;
                };
                diagnostics.push(convert_diagnostic(message, helper_diagnostic_labels));
            }
            Some("build-finished") => {
                if let Some(success) = json.get("success").and_then(serde_json::Value::as_bool) {
                    *build_success = success;
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::error::ToolchainInfo;

    use super::parse;

    #[test]
    fn parses_known_error_payload() {
        let stdout = r#"{"reason":"compiler-message","message":{"message":"mismatched types","code":{"code":"E0308","explanation":null},"level":"error","spans":[{"file_name":"src/script.rs","byte_start":0,"byte_end":1,"line_start":1,"line_end":1,"column_start":1,"column_end":2,"is_primary":true,"text":[],"label":"expected","suggested_replacement":null,"suggestion_applicability":null,"expansion":null}],"children":[],"rendered":null}}
{"reason":"build-finished","success":false}
"#;
        let parsed = parse(
            stdout,
            "",
            &ToolchainInfo {
                rustc: "rustc".to_owned(),
                cargo: "cargo".to_owned(),
            },
            &BTreeMap::new(),
            false,
        );
        let report = parsed.report.expect("report");
        assert_eq!(report.diagnostics[0].code.as_deref(), Some("E0308"));
        assert_eq!(report.diagnostics[0].spans[0].file, "src/script.rs");
        assert_ne!(report.diagnostics[0].spans[0].line_start, 0);
    }

    #[test]
    fn remaps_helper_files_to_host_labels() {
        let stdout = r#"{"reason":"compiler-message","message":{"message":"oops","code":{"code":"E0308","explanation":null},"level":"error","spans":[{"file_name":"src/__grunt_helper_000_surface.rs","byte_start":0,"byte_end":1,"line_start":1,"line_end":1,"column_start":1,"column_end":2,"is_primary":true,"text":[],"label":"expected","suggested_replacement":null,"suggestion_applicability":null,"expansion":null}],"children":[],"rendered":null}}
{"reason":"build-finished","success":false}
"#;
        let mut helper_labels = BTreeMap::new();
        helper_labels.insert(
            "src/__grunt_helper_000_surface.rs".to_owned(),
            "surface".to_owned(),
        );
        let parsed = parse(
            stdout,
            "",
            &ToolchainInfo {
                rustc: "rustc".to_owned(),
                cargo: "cargo".to_owned(),
            },
            &helper_labels,
            false,
        );
        let report = parsed.report.expect("report");
        assert_eq!(report.diagnostics[0].spans[0].file, "host helper `surface`");
    }

    #[test]
    fn filters_non_actionable_warning_without_script_span() {
        let stdout = r#"{"reason":"compiler-message","message":{"message":"unstable feature specified for `-Ctarget-feature`: `atomics`","code":null,"level":"warning","spans":[],"children":[],"rendered":null}}
{"reason":"build-finished","success":true}
"#;
        let parsed = parse(
            stdout,
            "",
            &ToolchainInfo {
                rustc: "rustc".to_owned(),
                cargo: "cargo".to_owned(),
            },
            &BTreeMap::new(),
            true,
        );
        assert!(parsed.warnings.is_empty());
        assert!(parsed.report.is_none());
    }

    #[test]
    fn keeps_script_warning_with_script_span() {
        let stdout = r#"{"reason":"compiler-message","message":{"message":"unused variable: `x`","code":{"code":"unused_variables","explanation":null},"level":"warning","spans":[{"file_name":"src/script.rs","byte_start":0,"byte_end":1,"line_start":2,"line_end":2,"column_start":9,"column_end":10,"is_primary":true,"text":[],"label":"unused variable","suggested_replacement":null,"suggestion_applicability":null,"expansion":null}],"children":[],"rendered":null}}
{"reason":"build-finished","success":true}
"#;
        let parsed = parse(
            stdout,
            "",
            &ToolchainInfo {
                rustc: "rustc".to_owned(),
                cargo: "cargo".to_owned(),
            },
            &BTreeMap::new(),
            true,
        );
        assert_eq!(parsed.warnings.len(), 1);
        assert!(parsed.report.is_none());
    }

    #[test]
    fn failure_note_is_not_counted_as_error() {
        let stdout = r#"{"reason":"compiler-message","message":{"message":"mismatched types","code":{"code":"E0308","explanation":null},"level":"error","spans":[{"file_name":"src/script.rs","byte_start":0,"byte_end":1,"line_start":11,"line_end":11,"column_start":22,"column_end":36,"is_primary":true,"text":[],"label":"expected `String`, found `u64`","suggested_replacement":null,"suggestion_applicability":null,"expansion":null}],"children":[],"rendered":null}}
{"reason":"compiler-message","message":{"message":"For more information about this error, try `rustc --explain E0308`.","code":null,"level":"failure-note","spans":[],"children":[],"rendered":null}}
{"reason":"build-finished","success":false}
"#;
        let parsed = parse(
            stdout,
            "",
            &ToolchainInfo {
                rustc: "rustc".to_owned(),
                cargo: "cargo".to_owned(),
            },
            &BTreeMap::new(),
            false,
        );
        let report = parsed.report.expect("report");
        assert_eq!(report.summary.errors, 1);
        assert_eq!(report.summary.warnings, 0);
        assert_eq!(report.diagnostics.len(), 2);
        assert!(matches!(
            report.diagnostics[1].level,
            super::DiagnosticLevel::Note
        ));
    }
}
