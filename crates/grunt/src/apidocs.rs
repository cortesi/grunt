//! API documentation generation.

/// Documentation for a single template dependency.
#[derive(Debug, Clone)]
pub struct DependencyDoc {
    /// Crate name.
    pub name: String,
    /// Version string.
    pub version: String,
    /// Ruskel-rendered API skeleton, or an explanatory note if rendering failed.
    pub skeleton: String,
}

/// Documentation for a helper source file.
#[derive(Debug, Clone)]
pub struct HelperDoc {
    /// Filename (e.g. `"prelude.rs"`).
    pub filename: String,
    /// Raw source content.
    pub source: String,
}

/// Assembled API documentation for the script environment.
#[derive(Debug, Clone, Default)]
pub struct ApiDocs {
    /// Host function documentation from [`crate::HostApi::api_docs`], if provided.
    pub host_functions: Option<String>,
    /// API skeletons for each template dependency.
    pub dependencies: Vec<DependencyDoc>,
    /// Helper source files available to scripts.
    pub helpers: Vec<HelperDoc>,
}

impl ApiDocs {
    /// Render the documentation as a single markdown string for LLM consumption.
    pub fn render(&self) -> String {
        let mut out = String::from("# Script API Documentation\n");

        if let Some(host) = &self.host_functions {
            out.push_str("\n## Host Functions\n\n");
            out.push_str("```rust\n");
            out.push_str(host.trim_end());
            out.push_str("\n```\n");
        }

        if !self.dependencies.is_empty() {
            out.push_str("\n## Available Crates\n");
            for dep in &self.dependencies {
                out.push_str(&format!("\n### {} ({})\n\n", dep.name, dep.version));
                out.push_str("```rust\n");
                out.push_str(dep.skeleton.trim_end());
                out.push_str("\n```\n");
            }
        }

        if !self.helpers.is_empty() {
            out.push_str("\n## Helper Modules\n");
            for helper in &self.helpers {
                out.push_str(&format!("\n### {}\n\n", helper.filename));
                out.push_str("```rust\n");
                out.push_str(helper.source.trim_end());
                out.push_str("\n```\n");
            }
        }

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_empty_produces_header() {
        let docs = ApiDocs::default();
        let rendered = docs.render();
        assert!(rendered.contains("# Script API Documentation"));
    }

    #[test]
    fn render_host_functions_included() {
        let docs = ApiDocs {
            host_functions: Some("declare_host_fns! { fn ping() -> Result<(), String>; }".into()),
            ..Default::default()
        };
        let rendered = docs.render();
        assert!(rendered.contains("## Host Functions"));
        assert!(rendered.contains("declare_host_fns!"));
    }

    #[test]
    fn render_dependency_included() {
        let docs = ApiDocs {
            dependencies: vec![DependencyDoc {
                name: "serde".into(),
                version: "1.0.0".into(),
                skeleton: "pub trait Serialize {}".into(),
            }],
            ..Default::default()
        };
        let rendered = docs.render();
        assert!(rendered.contains("## Available Crates"));
        assert!(rendered.contains("### serde (1.0.0)"));
        assert!(rendered.contains("pub trait Serialize {}"));
    }

    #[test]
    fn render_helper_included() {
        let docs = ApiDocs {
            helpers: vec![HelperDoc {
                filename: "prelude.rs".into(),
                source: "pub use serde::*;".into(),
            }],
            ..Default::default()
        };
        let rendered = docs.render();
        assert!(rendered.contains("## Helper Modules"));
        assert!(rendered.contains("### prelude.rs"));
        assert!(rendered.contains("pub use serde::*;"));
    }
}
