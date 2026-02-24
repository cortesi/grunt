//! Procedural macros for Grunt guest scripts.

mod declare_fns;
mod main_macro;

use proc_macro::TokenStream;

/// Attribute macro for script entrypoint.
#[proc_macro_attribute]
pub fn main(_attr: TokenStream, item: TokenStream) -> TokenStream {
    main_macro::expand(item.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Generate typed host function stubs.
#[proc_macro]
pub fn declare_host_fns(input: TokenStream) -> TokenStream {
    declare_fns::expand(input.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
