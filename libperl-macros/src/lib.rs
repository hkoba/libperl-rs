//! Procedural macros for libperl-rs.
//!
//! - `#[thx]` — function attribute that splices `my_perl: *mut
//!   PerlInterpreter` as the first parameter in threaded builds and is a
//!   no-op in non-threaded builds. Lets a single Rust source compile
//!   against both `MULTIPLICITY` modes without manual `cfg` branches.
//! - `#[perl_hook]` — function attribute that turns
//!   `fn(perl: &Perl, ...)` into the `unsafe extern "C" fn` perl calls
//!   for a pp function, op checker or op-free hook, in both modes.
//! - `#[xs_sub]` — function attribute that turns a high-level Rust
//!   signature like `fn is_even(n: IV) -> bool { ... }` into a complete
//!   XS-callable `extern "C"` trampoline. (Phase 3.2 — TBD.)
//! - `xs_boot!` — declarative macro that emits the module's `boot_<name>`
//!   entry. (Phase 3.3 — TBD.)
//!
//! Threading mode is selected at proc-macro compile time via
//! `cfg(perl_useithreads)`, set by `build.rs`.

use proc_macro::TokenStream;
use quote::quote;
use syn::{parse_macro_input, FnArg, ItemFn};

mod xs_sub;
mod xs_boot;

/// `#[xs_sub]` — see `xs_sub` module documentation.
#[proc_macro_attribute]
pub fn xs_sub(attr: TokenStream, item: TokenStream) -> TokenStream {
    xs_sub::xs_sub(attr, item)
}

/// `xs_boot!` — see `xs_boot` module documentation.
#[proc_macro]
pub fn xs_boot(input: TokenStream) -> TokenStream {
    xs_boot::xs_boot(input)
}

/// `#[perl_hook]` — turn `fn name(perl: &Perl, args...) -> R { ... }`
/// into the `unsafe extern "C" fn` that perl calls for a pp function,
/// an op checker or an op-free hook (see `libperl_rs::hook`).
///
/// The first parameter must be the interpreter, written `name: &Perl`.
/// It is removed from the C signature: on threaded builds it is
/// rebuilt from the `my_perl` argument perl passes, on non-threaded
/// builds from nothing. The remaining parameters and the return type
/// are passed through unchanged, so they must be FFI types:
///
/// | hook | write | becomes |
/// |---|---|---|
/// | pp function | `fn f(perl: &Perl) -> *mut OP` | `PpAddr` |
/// | op checker | `fn f(perl: &Perl, op: *mut OP) -> *mut OP` | `OpChecker` |
/// | op-free hook | `fn f(perl: &Perl, op: *mut OP)` | `OpFreeFn` |
///
/// Threaded expansion of the first row:
///
/// ```ignore
/// unsafe extern "C" fn f(my_perl: *mut ::libperl_rs::PerlInterpreter) -> *mut OP {
///     let __perl = ::core::mem::ManuallyDrop::new(unsafe {
///         ::libperl_rs::Perl::from_raw_unchecked(my_perl)
///     });
///     let perl: &::libperl_rs::Perl = &*__perl;
///     /* body */
/// }
/// ```
///
/// The body runs inside an `unsafe extern "C" fn`: it must not unwind.
#[proc_macro_attribute]
pub fn perl_hook(_attr: TokenStream, item: TokenStream) -> TokenStream {
    let func = parse_macro_input!(item as ItemFn);
    let ItemFn { attrs, vis, sig, block } = func;

    if let Some(tok) = sig
        .asyncness
        .map(|t| t.span)
        .or(sig.abi.as_ref().map(|a| a.extern_token.span))
    {
        return syn::Error::new(tok, "#[perl_hook] takes a plain `fn`; it adds `unsafe extern \"C\"` itself")
            .to_compile_error()
            .into();
    }
    if !sig.generics.params.is_empty() {
        return syn::Error::new_spanned(&sig.generics, "#[perl_hook] functions cannot be generic")
            .to_compile_error()
            .into();
    }

    let mut inputs = sig.inputs.iter();
    let perl_ident = match inputs.next() {
        Some(FnArg::Typed(pt)) => match (&*pt.pat, &*pt.ty) {
            (syn::Pat::Ident(pi), syn::Type::Reference(r)) if r.mutability.is_none() => {
                pi.ident.clone()
            }
            _ => {
                return syn::Error::new_spanned(
                    pt,
                    "#[perl_hook]: the first parameter must be the interpreter, written `perl: &Perl`",
                )
                .to_compile_error()
                .into();
            }
        },
        _ => {
            return syn::Error::new_spanned(
                &sig.ident,
                "#[perl_hook]: the first parameter must be the interpreter, written `perl: &Perl`",
            )
            .to_compile_error()
            .into();
        }
    };
    let rest: Vec<&FnArg> = inputs.collect();
    let name = &sig.ident;
    let output = &sig.output;

    let (c_params, my_perl_setup) = if cfg!(perl_useithreads) {
        (
            quote! { my_perl: *mut ::libperl_rs::PerlInterpreter, #( #rest ),* },
            quote! {},
        )
    } else {
        (
            quote! { #( #rest ),* },
            quote! { let my_perl: *mut ::libperl_rs::PerlInterpreter = ::core::ptr::null_mut(); },
        )
    };

    quote! {
        #( #attrs )*
        #vis unsafe extern "C" fn #name( #c_params ) #output {
            #my_perl_setup
            // ManuallyDrop: the interpreter is perl's, not ours.
            let __perl_hook_storage = ::core::mem::ManuallyDrop::new(unsafe {
                ::libperl_rs::Perl::from_raw_unchecked(my_perl)
            });
            let #perl_ident: &::libperl_rs::Perl = &*__perl_hook_storage;
            #block
        }
    }
    .into()
}

/// `#[thx]` — splice `my_perl: *mut ::libperl_sys::PerlInterpreter` as the
/// first parameter of `fn` in threaded builds; pass through unchanged in
/// non-threaded builds.
///
/// The injected name `my_perl` matches the C convention (`aTHX_`) and the
/// project's naming rule (see `docs/plan/README.md` §3.8). The
/// fully-qualified path `::libperl_sys::PerlInterpreter` is hard-coded
/// rather than `$crate::PerlInterpreter` because proc-macros emit raw
/// tokens — the path is resolved at the *call site* of `#[thx]`.
///
/// Examples
/// --------
///
/// Source:
///
/// ```ignore
/// #[thx]
/// fn helper(sv: *mut SV) -> i32 { /* ... */ }
/// ```
///
/// Threaded expansion:
///
/// ```ignore
/// fn helper(my_perl: *mut ::libperl_sys::PerlInterpreter, sv: *mut SV) -> i32 { /* ... */ }
/// ```
///
/// Non-threaded expansion: identical to the input.
#[proc_macro_attribute]
pub fn thx(_attr: TokenStream, item: TokenStream) -> TokenStream {
    let mut func = parse_macro_input!(item as ItemFn);
    if cfg!(perl_useithreads) {
        let my_perl_param: FnArg = syn::parse_quote! {
            my_perl: *mut ::libperl_sys::PerlInterpreter
        };
        func.sig.inputs.insert(0, my_perl_param);
    }
    quote!(#func).into()
}
