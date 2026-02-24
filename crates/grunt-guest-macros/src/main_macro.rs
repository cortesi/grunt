use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::Ident;
use syn::{Error, FnArg, ItemFn, ReturnType, Type, parse2};

pub fn expand(input: TokenStream) -> syn::Result<TokenStream> {
    let mut function: ItemFn = parse2(input)?;
    let original_name = function.sig.ident.clone();

    if original_name != "execute" {
        return Err(Error::new_spanned(
            &function.sig.ident,
            "`#[grunt_guest::main]` must be used on `fn execute(...)`",
        ));
    }

    if function.sig.asyncness.is_some() {
        return Err(Error::new_spanned(
            &function.sig,
            "`#[grunt_guest::main]` does not support async functions",
        ));
    }

    if function.sig.inputs.len() > 1 {
        return Err(Error::new_spanned(
            &function.sig.inputs,
            "`execute` accepts at most one argument",
        ));
    }

    let req_ty = match function.sig.inputs.first() {
        Some(FnArg::Typed(arg)) => Some((*arg.ty).clone()),
        Some(FnArg::Receiver(_)) => {
            return Err(Error::new_spanned(
                &function.sig.inputs,
                "`execute` cannot have a receiver",
            ));
        }
        None => None,
    };

    let req_bind = req_ty.as_ref().map(|_| format_ident!("__grunt_req"));

    let output_kind = match &function.sig.output {
        ReturnType::Default => OutputKind::FireAndForget,
        ReturnType::Type(_, ty) => parse_result_type(ty)?,
    };

    function.sig.ident = format_ident!("__grunt_user_execute");
    let user_name = function.sig.ident.clone();

    let decode_req = decode_request_tokens(req_ty.as_ref(), req_bind.as_ref());
    let call_user = call_user_tokens(&user_name, req_bind.as_ref());
    let convert_output = convert_output_tokens(&output_kind, &call_user);

    Ok(quote! {
        #function

        use grunt_guest::wit_bindgen as wit_bindgen;

        mod __grunt_bindings {
            grunt_guest::wit_bindgen::generate!({
                path: "wit",
                world: "script",
            });
        }

        struct __GruntComponent;

        impl __grunt_bindings::Guest for __GruntComponent {
            fn execute(payload: Vec<u8>) -> Result<Vec<u8>, Vec<u8>> {
                #decode_req
                #convert_output
            }
        }

        __grunt_bindings::export!(__GruntComponent with_types_in __grunt_bindings);
    })
}

enum OutputKind {
    TypedResult { _ok: Box<Type>, _err: Box<Type> },
    FireAndForget,
}

fn decode_request_tokens(req_ty: Option<&Type>, req_bind: Option<&Ident>) -> TokenStream {
    if let (Some(req_ty), Some(req_bind)) = (req_ty, req_bind) {
        quote! {
            let #req_bind: #req_ty = match grunt_guest::codex::decode(&payload) {
                Ok(value) => value,
                Err(err) => {
                    let bytes = grunt_guest::codex::encode(
                        &format!("request decode failed: {err}")
                    ).unwrap_or_else(|_| b"request-decode-failed".to_vec());
                    return Err(bytes);
                }
            };
        }
    } else {
        quote! {
            let (): () = match grunt_guest::codex::decode(&payload) {
                Ok(value) => value,
                Err(err) => {
                    let bytes = grunt_guest::codex::encode(
                        &format!("request decode failed: {err}")
                    ).unwrap_or_else(|_| b"request-decode-failed".to_vec());
                    return Err(bytes);
                }
            };
        }
    }
}

fn call_user_tokens(user_name: &Ident, req_bind: Option<&Ident>) -> TokenStream {
    if let Some(req_bind) = req_bind {
        quote! { #user_name(#req_bind) }
    } else {
        quote! { #user_name() }
    }
}

fn convert_output_tokens(output_kind: &OutputKind, call_user: &TokenStream) -> TokenStream {
    match output_kind {
        OutputKind::TypedResult { .. } => quote! {
            match #call_user {
                Ok(ok_value) => match grunt_guest::codex::encode(&ok_value) {
                    Ok(bytes) => Ok(bytes),
                    Err(err) => Err(grunt_guest::codex::encode(
                        &format!("response encode failed: {err}")
                    ).unwrap_or_else(|_| b"response-encode-failed".to_vec())),
                },
                Err(err_value) => Err(grunt_guest::codex::encode(&err_value)
                    .unwrap_or_else(|_| b"guest-error-encode-failed".to_vec())),
            }
        },
        OutputKind::FireAndForget => quote! {
            #call_user;
            Ok(grunt_guest::codex::encode(&())
                .unwrap_or_else(|_| Vec::new()))
        },
    }
}

fn parse_result_type(ty: &Type) -> syn::Result<OutputKind> {
    let Type::Path(type_path) = ty else {
        return Err(Error::new_spanned(
            ty,
            "`execute` must return `Result<Res, Err>` or no return type",
        ));
    };

    let Some(segment) = type_path.path.segments.last() else {
        return Err(Error::new_spanned(
            ty,
            "`execute` must return `Result<Res, Err>` or no return type",
        ));
    };

    if segment.ident != "Result" {
        return Err(Error::new_spanned(
            ty,
            "`execute` must return `Result<Res, Err>` or no return type",
        ));
    }

    let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
        return Err(Error::new_spanned(
            ty,
            "`Result` return must include `<Ok, Err>`",
        ));
    };

    let mut result_args = args.args.iter();
    let Some(syn::GenericArgument::Type(ok)) = result_args.next() else {
        return Err(Error::new_spanned(ty, "missing `Ok` type parameter"));
    };
    let Some(syn::GenericArgument::Type(err)) = result_args.next() else {
        return Err(Error::new_spanned(ty, "missing `Err` type parameter"));
    };

    Ok(OutputKind::TypedResult {
        _ok: Box::new(ok.clone()),
        _err: Box::new(err.clone()),
    })
}
