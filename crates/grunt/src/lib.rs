//! Grunt host runtime crate.

pub mod codex;
pub mod config;
pub mod error;
pub(crate) mod forge;
pub mod grunt;
pub mod host;
pub(crate) mod vault;

pub use config::{
    CompilePolicy, Dependency, DependencySource, ExecuteLimits, GruntConfig, TemplateSpec,
    WasiPolicy, WorkspaceMode,
};
pub use error::{
    CodeFrame, CompileReport, Diagnostic, DiagnosticLevel, DiagnosticSpan, DiagnosticSummary,
    GruntError, RawOutput, ToolchainInfo,
};
pub use grunt::{CompiledScript, Grunt, PreparedScript, ScriptId};
pub use host::{HostApi, HostRegistry};

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {}
}
