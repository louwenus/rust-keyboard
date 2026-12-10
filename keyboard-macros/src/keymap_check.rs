//! Compile-time validation of keymap entries.
//!
//! This module is used by the `#[keymap]` macro. At that point the keymap
//! entries are still concrete key values, so a monomorphic const check can be
//! generated for each of them.
//!
//! The generated code defines a small `KeyContext` implementation which maps a
//! keymap position to the concrete key stored there. Keys can therefore call
//! the configuration check of another key (for instance, a transparent key
//! checking the key it shadows) without dynamic dispatch, which the const
//! evaluator does not support.

use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::{Expr, Stmt, Type, spanned::Spanned};

struct KeymapLiteral {
    /// Statements preceding the array literal, typically `use` declarations.
    prelude: Vec<Stmt>,
    /// One vector of key expressions per layer, flattened in declaration order.
    layers: Vec<Vec<Expr>>,
}

fn parse_keymap_literal(expr: &Expr) -> syn::Result<KeymapLiteral> {
    let (prelude, array) = match expr {
        Expr::Array(array) => (Vec::new(), array),
        Expr::Block(block) => {
            let Some((last, prelude)) = block.block.stmts.split_last() else {
                return Err(syn::Error::new(
                    expr.span(),
                    "keymap configuration check: the keymap block is empty",
                ));
            };
            let Stmt::Expr(last_expr, None) = last else {
                return Err(syn::Error::new(
                    last.span(),
                    "keymap configuration check: expected the keymap array as the last expression of the block",
                ));
            };
            let Expr::Array(array) = last_expr else {
                return Err(syn::Error::new(
                    last_expr.span(),
                    "keymap configuration check: the keymap must be written as an array literal",
                ));
            };
            (prelude.to_vec(), array)
        }
        _ => {
            return Err(syn::Error::new(
                expr.span(),
                "keymap configuration check: the keymap must be written as an array literal",
            ));
        }
    };

    let mut layers = Vec::with_capacity(array.elems.len());
    for layer in &array.elems {
        let mut keys = Vec::new();
        flatten_layer(layer, &mut keys)?;
        layers.push(keys);
    }

    Ok(KeymapLiteral { prelude, layers })
}

fn flatten_layer(expr: &Expr, keys: &mut Vec<Expr>) -> syn::Result<()> {
    match expr {
        Expr::Array(array) => {
            for element in &array.elems {
                flatten_layer(element, keys)?;
            }
            Ok(())
        }
        Expr::Repeat(repeat) => Err(syn::Error::new(
            repeat.span(),
            "keymap configuration check: `[key; N]` repetition is not supported, list the keys explicitly",
        )),
        _ => {
            keys.push(expr.clone());
            Ok(())
        }
    }
}

/// Generate the const-evaluated validation block for a keymap.
///
/// `ty` is the declared type of the keymap static. It is used through the
/// [`omk::keymap::KeymapUser`] trait, so type aliases work as long as they
/// resolve to a `Keymap<User>`.
pub fn generate_keymap_check(ty: &Type, expr: &Expr) -> syn::Result<TokenStream> {
    let literal = parse_keymap_literal(expr)?;

    let ctx_ident = format_ident!("__OmkKeymapConfigCheckCtx");
    let user_ident = format_ident!("__OmkKeymapUser");
    let mut arms = Vec::new();
    let mut checks = Vec::new();

    for (layer, keys) in literal.layers.iter().enumerate() {
        for (index, key) in keys.iter().enumerate() {
            let span = key.span();

            // Dispatch used by `KeyContext::check_key`, for nested checks such
            // as a transparent key asking its shadowed key to validate itself.
            arms.push(quote_spanned! {span=>
                (#layer, Some(#index)) => omk::keymap::run_config_check::<#user_ident, _, _>(
                    #key,
                    self,
                    logical,
                ),
            });

            // Top-level check of every key of the keymap. The span is the
            // token of the key itself so a failure points at the right
            // line/column in the keymap declaration.
            checks.push(quote_spanned! {span=>
                match omk::keymap::run_config_check::<#user_ident, _, _>(
                    #key,
                    &#ctx_ident,
                    omk::keymap::pos_of_index::<#user_ident>(#layer, #index),
                ) {
                    Ok(()) => (),
                    Err(message) => panic!("{}", message),
                }
            });
        }
    }

    let prelude = &literal.prelude;

    Ok(quote! {
        // The anonymous const keeps the named `config_check` const unreachable
        // and scoped to this keymap; referencing it forces its evaluation so
        // const-eval diagnostics name it instead of the anonymous const.
        const _: () = {
            const config_check: () = {
                #(#prelude)*

                type #user_ident = <#ty as omk::keymap::KeymapUser>::User;

                struct #ctx_ident;

                const impl omk::keymap::KeyContext<#user_ident> for #ctx_ident {
                    fn check_key(
                        &self,
                        at: omk::keymap::KeyPos,
                        logical: omk::keymap::KeyPos,
                    ) -> Result<(), &'static str> {
                        match (
                            at.layer,
                            omk::keymap::index_within_layer::<#user_ident>(at),
                        ) {
                            #(#arms)*
                            _ => Err("no key at the requested keymap position"),
                        }
                    }
                }

                #(#checks)*
            };

            config_check;
        };
    })
}
