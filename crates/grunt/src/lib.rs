//! Grunt host runtime crate.

pub(crate) mod apidocs;
pub(crate) mod codex;
pub(crate) mod config;
pub(crate) mod error;
pub(crate) mod forge;
pub(crate) mod host;
pub(crate) mod runtime;
pub(crate) mod vault;

pub use apidocs::{
    ApiDocs, DependencyDoc, ScriptSurfaceError, render_script_surface_from_package_dir,
    render_script_surface_from_prelude_source,
};
pub use config::{
    CompilePolicy, Config, ConfigBuilder, Dependency, DependencySource, ExecuteLimits,
    TemplateHelper, TemplateSpec, WasiPolicy, WorkspaceMode,
};
pub use error::{
    CodeFrame, CompileReport, DecodeError, Diagnostic, DiagnosticLevel, DiagnosticSpan,
    DiagnosticSummary, Error, ErrorDisposition, RawOutput, ToolchainInfo,
};
pub use host::{HostApi, HostRegistry};
pub use runtime::{
    CacheEntryStat, CacheStats, CheckReport, CompiledScript, Grunt, PreparedScript, ScriptId,
};

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {}
}
