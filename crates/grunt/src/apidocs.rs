//! API documentation generation.

use proc_macro2::Span;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::spanned::Spanned;
use syn::{Attribute, Error, Meta, Signature, Token, Visibility};

/// Documentation for a single template dependency.
#[derive(Debug, Clone)]
pub struct DependencyDoc {
    /// Crate name scripts should import (e.g. `grunt_guest`).
    pub crate_name: String,
    /// Cargo package name (e.g. `grunt-guest`).
    pub package_name: String,
    /// Version string.
    pub version: String,
}

/// Assembled API documentation for the script environment.
#[derive(Debug, Clone, Default)]
pub struct ApiDocs {
    /// Entrypoint/macro contract for script authoring.
    pub script_contract: String,
    /// Host function documentation from [`crate::HostApi::api_docs`], if provided.
    pub host_functions: Option<String>,
    /// Direct script-visible dependency crates.
    pub dependencies: Vec<DependencyDoc>,
    /// Unified script-facing API surface extracted from helper modules.
    pub script_surface: Option<String>,
}

impl ApiDocs {
    /// Render the documentation as a single markdown string for LLM consumption.
    pub fn render(&self) -> String {
        let mut out = String::from("# Script API Documentation\n");

        if !self.script_contract.is_empty() {
            out.push_str("\n## Script Contract\n\n");
            out.push_str("```rust\n");
            out.push_str(self.script_contract.trim_end());
            out.push_str("\n```\n");
        }

        let mut script_api_parts = Vec::new();
        if let Some(host) = &self.host_functions {
            if !host.trim().is_empty() {
                script_api_parts.push(host.trim_end());
            }
        }
        if let Some(surface) = &self.script_surface {
            if !surface.trim().is_empty() {
                script_api_parts.push(surface.trim_end());
            }
        }
        if !script_api_parts.is_empty() {
            out.push_str("\n## Script API\n\n");
            out.push_str("```rust\n");
            out.push_str(&script_api_parts.join("\n\n"));
            out.push_str("\n```\n");
        }

        if !self.dependencies.is_empty() {
            out.push_str("\n## Available Crates\n");
            for dep in &self.dependencies {
                if dep.crate_name == dep.package_name {
                    out.push_str(&format!("\n- `{}` `{}`\n", dep.crate_name, dep.version));
                } else {
                    out.push_str(&format!(
                        "\n- `{}` (package `{}`) `{}`\n",
                        dep.crate_name, dep.package_name, dep.version
                    ));
                }
            }
        }

        out
    }
}

#[derive(Clone)]
struct HostDocDeclaration {
    attrs: Vec<Attribute>,
    sig: Signature,
}

struct HostDocDeclarations {
    items: Vec<HostDocDeclaration>,
}

impl Parse for HostDocDeclarations {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut items = Vec::new();
        while !input.is_empty() {
            let attrs = input.call(Attribute::parse_outer)?;
            let sig: Signature = input.parse()?;
            input.parse::<Token![;]>()?;
            items.push(HostDocDeclaration { attrs, sig });
        }
        Ok(Self { items })
    }
}

/// Normalize host API docs into plain function declarations.
///
/// This accepts either:
/// - A `declare_host_fns! { ... }` block, or
/// - A sequence of bare `fn ... -> Result<..>;` declarations.
///
/// Declarations marked with `#[doc(hidden)]` are omitted.
pub fn normalize_host_functions(source: &str) -> syn::Result<String> {
    let declarations = parse_host_declarations(source)?;
    let source_lines = source.lines().collect::<Vec<_>>();
    let mut rendered = Vec::new();

    for declaration in declarations {
        if is_doc_hidden(&declaration.attrs) {
            continue;
        }

        let mut item = String::new();
        for line in doc_comment_lines(&declaration.attrs) {
            item.push_str("/// ");
            item.push_str(line.trim());
            item.push('\n');
        }
        item.push_str(&render_signature(&declaration.sig, &source_lines));
        rendered.push(item.trim_end().to_owned());
    }

    Ok(rendered.join("\n\n"))
}

/// Extract a single script-facing API surface from Ruskel output.
///
/// Ruskel renders a root module per crate. This keeps only visible, non-module items from
/// that root module to avoid exposing helper file/module names.
pub fn unified_script_surface_from_ruskel(ruskel_output: &str) -> syn::Result<Option<String>> {
    let file: syn::File = syn::parse_str(ruskel_output)?;
    let source_lines = ruskel_output.lines().collect::<Vec<_>>();

    let root_module = file.items.iter().find_map(|item| match item {
        syn::Item::Mod(module) => Some(module),
        _ => None,
    });
    let Some(root_module) = root_module else {
        return Ok(None);
    };
    let Some((_, items)) = &root_module.content else {
        return Ok(None);
    };

    let mut rendered = Vec::new();
    for item in items {
        if matches!(item, syn::Item::Mod(_)) || !item_is_visible(item) {
            continue;
        }
        if item_has_doc_hidden(item) {
            continue;
        }
        if let syn::Item::Use(item_use) = item {
            if use_tree_mentions_ident(&item_use.tree, "grunt_guest") {
                continue;
            }
        }
        if let Some(snippet) = item_source(item, &source_lines) {
            rendered.push(snippet);
        } else {
            rendered.push(quote!(#item).to_string());
        }
    }

    if rendered.is_empty() {
        Ok(None)
    } else {
        Ok(Some(rendered.join("\n\n")))
    }
}

fn parse_host_declarations(source: &str) -> syn::Result<Vec<HostDocDeclaration>> {
    if let Ok(decls) = syn::parse_str::<HostDocDeclarations>(source) {
        return Ok(decls.items);
    }

    if let Ok(item_macro) = syn::parse_str::<syn::ItemMacro>(source) {
        return parse_host_macro(item_macro);
    }

    let file = syn::parse_file(source)?;
    for item in file.items {
        if let syn::Item::Macro(item_macro) = item {
            if let Ok(decls) = parse_host_macro(item_macro) {
                return Ok(decls);
            }
        }
    }

    Err(Error::new(
        Span::call_site(),
        "host docs must be either bare declarations or a declare_host_fns! block",
    ))
}

fn parse_host_macro(item_macro: syn::ItemMacro) -> syn::Result<Vec<HostDocDeclaration>> {
    let Some(last) = item_macro.mac.path.segments.last() else {
        return Err(Error::new_spanned(
            item_macro.mac.path,
            "host docs macro path cannot be empty",
        ));
    };
    if last.ident != "declare_host_fns" {
        return Err(Error::new_spanned(
            item_macro.mac.path,
            "expected declare_host_fns! macro",
        ));
    }
    Ok(syn::parse2::<HostDocDeclarations>(item_macro.mac.tokens)?.items)
}

fn doc_comment_lines(attrs: &[Attribute]) -> Vec<String> {
    let mut lines = Vec::new();
    for attr in attrs {
        if !attr.path().is_ident("doc") {
            continue;
        }
        let Meta::NameValue(name_value) = &attr.meta else {
            continue;
        };
        let syn::Expr::Lit(expr_lit) = &name_value.value else {
            continue;
        };
        let syn::Lit::Str(doc) = &expr_lit.lit else {
            continue;
        };
        lines.push(doc.value());
    }
    lines
}

fn is_doc_hidden(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if !attr.path().is_ident("doc") {
            return false;
        }
        let Meta::List(list) = &attr.meta else {
            return false;
        };
        let mut hidden = false;
        let _ = list.parse_nested_meta(|meta| {
            if meta.path.is_ident("hidden") {
                hidden = true;
            }
            Ok(())
        });
        hidden
    })
}

fn item_is_visible(item: &syn::Item) -> bool {
    match item {
        syn::Item::Const(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::Enum(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::ExternCrate(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::Fn(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::Static(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::Struct(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::Trait(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::TraitAlias(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::Type(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::Union(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::Use(item) => matches!(item.vis, Visibility::Public(_)),
        syn::Item::Impl(_) => true,
        _ => false,
    }
}

fn item_has_doc_hidden(item: &syn::Item) -> bool {
    match item {
        syn::Item::Const(item) => is_doc_hidden(&item.attrs),
        syn::Item::Enum(item) => is_doc_hidden(&item.attrs),
        syn::Item::ExternCrate(item) => is_doc_hidden(&item.attrs),
        syn::Item::Fn(item) => is_doc_hidden(&item.attrs),
        syn::Item::Impl(item) => is_doc_hidden(&item.attrs),
        syn::Item::Static(item) => is_doc_hidden(&item.attrs),
        syn::Item::Struct(item) => is_doc_hidden(&item.attrs),
        syn::Item::Trait(item) => is_doc_hidden(&item.attrs),
        syn::Item::TraitAlias(item) => is_doc_hidden(&item.attrs),
        syn::Item::Type(item) => is_doc_hidden(&item.attrs),
        syn::Item::Union(item) => is_doc_hidden(&item.attrs),
        syn::Item::Use(item) => is_doc_hidden(&item.attrs),
        _ => false,
    }
}

fn use_tree_mentions_ident(tree: &syn::UseTree, ident: &str) -> bool {
    match tree {
        syn::UseTree::Path(path) => {
            path.ident == ident || use_tree_mentions_ident(&path.tree, ident)
        }
        syn::UseTree::Name(name) => name.ident == ident,
        syn::UseTree::Rename(rename) => rename.ident == ident || rename.rename == ident,
        syn::UseTree::Group(group) => group
            .items
            .iter()
            .any(|item| use_tree_mentions_ident(item, ident)),
        syn::UseTree::Glob(_) => false,
    }
}

fn item_source(item: &syn::Item, source_lines: &[&str]) -> Option<String> {
    let span = item.span();
    span_source(span, source_lines)
}

fn render_signature(sig: &Signature, source_lines: &[&str]) -> String {
    if let Some(source) = span_source(sig.span(), source_lines) {
        let mut normalized = source.trim().to_owned();
        if !normalized.ends_with(';') {
            normalized.push(';');
        }
        return normalized;
    }

    let sig = quote!(#sig).to_string();
    format!("{sig};")
}

fn span_source(span: Span, source_lines: &[&str]) -> Option<String> {
    let start = span.start().line;
    let end = span.end().line;
    if start == 0 || end == 0 || start > end || end > source_lines.len() {
        return None;
    }
    let lines = &source_lines[start - 1..end];
    let indent = lines
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.chars().take_while(|ch| ch.is_whitespace()).count())
        .min()
        .unwrap_or(0);

    let snippet = lines
        .iter()
        .map(|line| line.chars().skip(indent).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    Some(snippet.trim_end().to_owned())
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
            host_functions: Some("fn ping() -> Result<(), String>;".into()),
            ..Default::default()
        };
        let rendered = docs.render();
        assert!(rendered.contains("## Script API"));
        assert!(rendered.contains("fn ping() -> Result<(), String>;"));
    }

    #[test]
    fn render_script_contract_included() {
        let docs = ApiDocs {
            script_contract: "#[main]\nfn execute() -> Result<(), String> { Ok(()) }".into(),
            ..Default::default()
        };
        let rendered = docs.render();
        assert!(rendered.contains("## Script Contract"));
        assert!(rendered.contains("#[main]"));
    }

    #[test]
    fn render_dependency_included() {
        let docs = ApiDocs {
            dependencies: vec![DependencyDoc {
                crate_name: "serde".into(),
                package_name: "serde".into(),
                version: "1.0.0".into(),
            }],
            ..Default::default()
        };
        let rendered = docs.render();
        assert!(rendered.contains("## Available Crates"));
        assert!(rendered.contains("- `serde` `1.0.0`"));
    }

    #[test]
    fn render_script_surface_included() {
        let docs = ApiDocs {
            script_surface: Some("pub fn helper() -> u32 {};".into()),
            ..Default::default()
        };
        let rendered = docs.render();
        assert!(rendered.contains("## Script API"));
        assert!(rendered.contains("pub fn helper() -> u32 {};"));
    }

    #[test]
    fn normalize_host_functions_strips_macro_wrapper() {
        let source = r#"grunt_guest::declare_host_fns! {
    /// Ping.
    fn ping() -> Result<(), String>;
}"#;
        let normalized = normalize_host_functions(source).expect("normalize");
        assert!(normalized.contains("/// Ping."));
        assert!(normalized.contains("fn ping"));
        assert!(!normalized.contains("declare_host_fns"));
    }

    #[test]
    fn normalize_host_functions_omits_doc_hidden() {
        let source = r#"grunt_guest::declare_host_fns! {
    #[doc(hidden)]
    fn internal() -> Result<(), String>;
    fn visible() -> Result<(), String>;
}"#;
        let normalized = normalize_host_functions(source).expect("normalize");
        assert!(!normalized.contains("internal"));
        assert!(normalized.contains("visible"));
    }

    #[test]
    fn unified_script_surface_omits_module_names() {
        let ruskel = r#"pub mod grunt_script {
    pub mod prelude {
        pub use itoa;
        pub fn canonicalize_label(raw: &str) -> String {}
    }

    pub mod demo_surface {
        pub fn canonicalize_label(raw: &str) -> String {}
    }

    pub use itoa;
    pub fn canonicalize_label(raw: &str) -> String {}
}"#;

        let unified = unified_script_surface_from_ruskel(ruskel)
            .expect("surface")
            .expect("some");
        assert!(unified.contains("pub use itoa;"));
        assert!(unified.contains("pub fn canonicalize_label"));
        assert!(!unified.contains("pub mod prelude"));
        assert!(!unified.contains("pub mod demo_surface"));
    }

    #[test]
    fn unified_script_surface_omits_internal_grunt_guest_use() {
        let ruskel = r#"pub mod grunt_script {
    pub use grunt_guest::main;
    pub use itoa;
}"#;

        let unified = unified_script_surface_from_ruskel(ruskel)
            .expect("surface")
            .expect("some");
        assert!(!unified.contains("grunt_guest"));
        assert!(unified.contains("pub use itoa;"));
    }

    #[test]
    fn unified_script_surface_omits_doc_hidden_items() {
        let ruskel = r#"pub mod grunt_script {
    #[doc(hidden)]
    pub fn hidden_helper() -> u64 {}

    pub fn visible_helper() -> u64 {}
}"#;

        let unified = unified_script_surface_from_ruskel(ruskel)
            .expect("surface")
            .expect("some");
        assert!(!unified.contains("hidden_helper"));
        assert!(unified.contains("visible_helper"));
    }
}
