//! Implementation of the `#[keymap]` attribute.
//!
//! The macro does two things:
//!
//! 1. expands the static exactly like `#[progmem]` does, after wrapping the
//!    initializer in the `unsafe` but validated-only `Keymap::new_unchecked`;
//! 2. generates the compile-time configuration check for every key of the
//!    literal keymap.
//!
//! The wrapper type has a private `ConfigValidated` field, so a plain
//! `#[progmem]` static cannot be typed as a `Keymap` without an explicit
//! `unsafe` construction.

use proc_macro::TokenStream;
use quote::quote;
use syn::{ItemStatic, parse_macro_input, parse_quote_spanned, spanned::Spanned};

use crate::{keymap_check, progmem};

pub fn keymap_impl(_args: TokenStream, input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as ItemStatic);
    let ty = (*input.ty).clone();
    let expr = (*input.expr).clone();

    let validation = match keymap_check::generate_keymap_check(&ty, &expr) {
        Ok(tokens) => tokens,
        Err(error) => error.into_compile_error(),
    };

    let mut wrapped = input;
    wrapped.expr = Box::new(parse_quote_spanned! {expr.span()=>
        unsafe { omk::keymap::Keymap::new_unchecked(#expr) }
    });

    let progmem = progmem::expand_item_static(wrapped);

    quote! {
        #progmem
        #validation
    }
    .into()
}
