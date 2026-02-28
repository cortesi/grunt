use proc_macro2::TokenStream;
use quote::quote;
use syn::{
    Error, FnArg, Pat, ReturnType, Signature, Token, Type,
    parse::{Parse, ParseStream},
};

pub fn expand(input: TokenStream) -> syn::Result<TokenStream> {
    let declarations: HostDecls = syn::parse2(input)?;

    let mut generated = Vec::new();
    for decl in &declarations.items {
        generated.push(expand_decl(decl)?);
    }

    Ok(quote! { #(#generated)* })
}

struct HostDecls {
    items: Vec<Signature>,
}

impl Parse for HostDecls {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut items = Vec::new();
        while !input.is_empty() {
            let sig: Signature = input.parse()?;
            input.parse::<Token![;]>()?;
            items.push(sig);
        }
        Ok(Self { items })
    }
}

fn expand_decl(sig: &Signature) -> syn::Result<TokenStream> {
    if sig.asyncness.is_some() {
        return Err(Error::new_spanned(
            sig,
            "declare_host_fns signatures cannot be async",
        ));
    }

    let fn_name = sig.ident.clone();
    let call_name = fn_name.to_string();

    let (ok_ty, err_ty) = parse_result_type(&sig.output)?;

    let mut arg_idents = Vec::new();
    let mut arg_types = Vec::new();
    for arg in &sig.inputs {
        let FnArg::Typed(typed) = arg else {
            return Err(Error::new_spanned(
                arg,
                "receiver arguments are not supported",
            ));
        };

        let Pat::Ident(pat_ident) = typed.pat.as_ref() else {
            return Err(Error::new_spanned(
                &typed.pat,
                "arguments must be simple identifiers",
            ));
        };

        arg_idents.push(pat_ident.ident.clone());
        arg_types.push((*typed.ty).clone());
    }

    let output = quote! {
        pub fn #fn_name(#(#arg_idents: #arg_types),*) -> Result<#ok_ty, #err_ty> {
            let __payload = grunt_guest::codex::encode(&(#(#arg_idents,)*))
                .expect("failed to encode host call payload");

            let __result = crate::script::__grunt_bindings::grunt::runtime::host::call(
                #call_name,
                &__payload,
            );

            match __result {
                Ok(__ok_bytes) => Ok(
                    grunt_guest::codex::decode::<#ok_ty>(&__ok_bytes)
                        .expect("failed to decode host ok payload")
                ),
                Err(__err_bytes) => Err(
                    grunt_guest::codex::decode::<#err_ty>(&__err_bytes)
                        .expect("failed to decode host err payload")
                ),
            }
        }
    };

    Ok(output)
}

fn parse_result_type(output: &ReturnType) -> syn::Result<(Type, Type)> {
    let ReturnType::Type(_, ty) = output else {
        return Err(Error::new_spanned(
            output,
            "host declaration must return Result<Ok, Err>",
        ));
    };

    let Type::Path(path) = ty.as_ref() else {
        return Err(Error::new_spanned(
            ty,
            "host declaration must return Result<Ok, Err>",
        ));
    };

    let Some(segment) = path.path.segments.last() else {
        return Err(Error::new_spanned(
            ty,
            "host declaration must return Result<Ok, Err>",
        ));
    };

    if segment.ident != "Result" {
        return Err(Error::new_spanned(
            ty,
            "host declaration must return Result<Ok, Err>",
        ));
    }

    let syn::PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return Err(Error::new_spanned(
            ty,
            "Result return must include `<Ok, Err>`",
        ));
    };

    let mut args = arguments.args.iter();
    let Some(syn::GenericArgument::Type(ok_ty)) = args.next() else {
        return Err(Error::new_spanned(ty, "missing `Ok` type parameter"));
    };
    let Some(syn::GenericArgument::Type(err_ty)) = args.next() else {
        return Err(Error::new_spanned(ty, "missing `Err` type parameter"));
    };

    Ok((ok_ty.clone(), err_ty.clone()))
}
