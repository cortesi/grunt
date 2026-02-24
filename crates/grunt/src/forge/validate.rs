//! Script source validation.

use std::collections::BTreeSet;

use proc_macro2::{Delimiter, Group, TokenStream, TokenTree};

use crate::config::CompilePolicy;
use crate::error::GruntError;

/// Validate source according to compile policy.
pub fn validate_source(source: &str, policy: &CompilePolicy) -> Result<(), GruntError> {
    validate_lines(source, policy)?;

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

    scan_tokens(tokens, policy, &banned)
}

fn validate_lines(source: &str, policy: &CompilePolicy) -> Result<(), GruntError> {
    let mut previous_path_attr = false;

    for (idx, line) in source.lines().enumerate() {
        let line_no = idx as u32 + 1;
        let trimmed = line.trim();

        if trimmed.starts_with("#[path") {
            previous_path_attr = true;
            continue;
        }

        if previous_path_attr {
            if trimmed.starts_with("mod ") {
                return Err(GruntError::synthetic_compile_error(
                    "`#[path]` on modules is not allowed",
                    line_no,
                ));
            }
            // Blank lines and line comments do not cancel a pending #[path].
            if trimmed.is_empty() || trimmed.starts_with("//") {
                continue;
            }
            previous_path_attr = false;
        }

        if trimmed.starts_with("mod ") && trimmed.ends_with(';') && !trimmed.contains('{') {
            return Err(GruntError::synthetic_compile_error(
                "external module declarations are not allowed",
                line_no,
            ));
        }

        if policy.forbid_unsafe && contains_word(trimmed, "unsafe") {
            return Err(GruntError::synthetic_compile_error(
                "`unsafe` is forbidden by compile policy",
                line_no,
            ));
        }
    }

    Ok(())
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

fn contains_word(line: &str, word: &str) -> bool {
    line.split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|token| token == word)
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
