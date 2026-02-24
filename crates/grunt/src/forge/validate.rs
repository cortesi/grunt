//! Script source validation.

use std::collections::BTreeSet;

use proc_macro2::{Delimiter, Group, TokenStream, TokenTree};
use syn::visit::Visit;

use crate::config::CompilePolicy;
use crate::error::GruntError;

/// Validate source according to compile policy.
pub fn validate_source(source: &str, policy: &CompilePolicy) -> Result<(), GruntError> {
    let tokens: TokenStream = match source.parse() {
        Ok(tokens) => tokens,
        Err(_) => return Ok(()),
    };

    let mut banned = BTreeSet::new();
    banned.extend([
        "include",
        "include_str",
        "include_bytes",
        "env",
        "option_env",
    ]);
    for macro_name in &policy.banned_macros {
        if let Some(last) = macro_name.rsplit("::").next() {
            banned.insert(last);
        }
    }

    scan_tokens(tokens, policy, &banned)?;

    if let Ok(file) = syn::parse_file(source) {
        let mut visitor = ModValidator { errors: Vec::new() };
        visitor.visit_file(&file);
        if let Some(err) = visitor.errors.into_iter().next() {
            return Err(err);
        }
    }

    Ok(())
}

struct ModValidator {
    errors: Vec<GruntError>,
}

impl<'ast> Visit<'ast> for ModValidator {
    fn visit_item_mod(&mut self, i: &'ast syn::ItemMod) {
        for attr in &i.attrs {
            if attr.path().is_ident("path") {
                let line = i.mod_token.span.start().line as u32;
                self.errors.push(GruntError::synthetic_compile_error(
                    "`#[path]` on modules is not allowed",
                    line,
                ));
            }
        }

        if i.content.is_none() {
            let line = i.mod_token.span.start().line as u32;
            self.errors.push(GruntError::synthetic_compile_error(
                "external module declarations are not allowed",
                line,
            ));
        }

        syn::visit::visit_item_mod(self, i);
    }
}

fn scan_tokens(
    tokens: TokenStream,
    policy: &CompilePolicy,
    banned_macros: &BTreeSet<&str>,
) -> Result<(), GruntError> {
    let mut iter = tokens.into_iter().peekable();
    while let Some(token) = iter.next() {
        match token {
            TokenTree::Ident(ident) => {
                let line = ident.span().start().line as u32;

                if policy.forbid_unsafe && ident == "unsafe" {
                    return Err(GruntError::synthetic_compile_error(
                        "`unsafe` is forbidden by compile policy",
                        line,
                    ));
                }

                if let Some(TokenTree::Punct(punct)) = iter.peek()
                    && punct.as_char() == '!'
                    && banned_macros.contains(ident.to_string().as_str())
                {
                    return Err(GruntError::synthetic_compile_error(
                        format!("macro `{ident}!` is forbidden"),
                        line,
                    ));
                }
            }
            TokenTree::Group(group) => {
                scan_group(group, policy, banned_macros)?;
            }
            _ => {}
        }
    }

    Ok(())
}

fn scan_group(
    group: Group,
    policy: &CompilePolicy,
    banned_macros: &BTreeSet<&str>,
) -> Result<(), GruntError> {
    if group.delimiter() != Delimiter::None {
        scan_tokens(group.stream(), policy, banned_macros)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::config::CompilePolicy;

    use super::validate_source;

    #[test]
    fn rejects_external_mod() {
        let policy = CompilePolicy::default();
        let source = "mod foo;";
        assert!(validate_source(source, &policy).is_err());
    }

    #[test]
    fn rejects_include_macro() {
        let policy = CompilePolicy::default();
        let source = "fn x() { let _ = include_str!(\"x\"); }";
        assert!(validate_source(source, &policy).is_err());
    }

    #[test]
    fn rejects_banned_macro() {
        let mut policy = CompilePolicy::default();
        policy.banned_macros = vec!["std::process::exit".to_owned()];
        let source = "fn x() { exit!(1); }";
        assert!(validate_source(source, &policy).is_err());
    }

    #[test]
    fn accepts_clean_script() {
        let policy = CompilePolicy::default();
        let source = "fn x() {}";
        assert!(validate_source(source, &policy).is_ok());
    }

    #[test]
    fn rejects_path_attr_with_blank_line() {
        let policy = CompilePolicy::default();
        let source = "#[path = \"other.rs\"]\n\nmod other;";
        assert!(validate_source(source, &policy).is_err());
    }

    #[test]
    fn rejects_path_attr_with_comment() {
        let policy = CompilePolicy::default();
        let source = "#[path = \"other.rs\"]\n// a comment\nmod other;";
        assert!(validate_source(source, &policy).is_err());
    }
}
