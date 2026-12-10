//! Implementation of the `#[key]` attribute.
//!
//! The macro can be used in two forms:
//!
//! ```rust,ignore
//! #[key]
//! pub struct NoOpKey;
//! ```
//!
//! which generates empty [`CustomKey`] and [`KeyConfig`] implementations, or
//!
//! ```rust,ignore
//! #[key]
//! impl<User: Keyboard> LayerHold {
//!     fn on_pressed(&self, keyboard: &mut OmkKeyboard<User>) { /* ... */ }
//!
//!     fn config_check<C: KeyContext<User>>(
//!         &self,
//!         ctx: &C,
//!         pos: KeyPos,
//!     ) -> Result<(), &'static str> { /* ... */ }
//! }
//! ```
//!
//! which splits the inherent methods into the two traits. `config_check` is
//! allowed to use the ordinary `KeyContext<User>` bound; the macro adds the
//! `[const]` bound required by const evaluation. Type parameters of the impl
//! automatically receive the `[const] KeyConfig<User>` bound in the generated
//! const impl, so generic composite keys only need the normal bounds.

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{
    GenericParam, Generics, ImplItem, ImplItemFn, ItemImpl, ItemStruct, parse_quote,
    spanned::Spanned,
};

pub fn key_impl(_args: TokenStream, input: TokenStream) -> TokenStream {
    if let Ok(item) = syn::parse::<ItemStruct>(input.clone()) {
        return expand_struct(item).into();
    }

    match syn::parse::<ItemImpl>(input) {
        Ok(item) => match expand_impl(item) {
            Ok(tokens) => tokens.into(),
            Err(error) => error.into_compile_error().into(),
        },
        Err(_) => syn::Error::new(
            proc_macro2::Span::call_site(),
            "#[key] must be used on a struct or on an inherent impl block",
        )
        .into_compile_error()
        .into(),
    }
}

fn bound_is_named(bound: &syn::TypeParamBound, name: &str) -> bool {
    match bound {
        syn::TypeParamBound::Trait(trait_bound) => trait_bound
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == name),
        _ => false,
    }
}

/// Replace a structured bound (`KeyConfig`, `KeyContext`, ...) by a new one.
///
/// `[const]` bounds are represented as raw tokens by syn, so they are never
/// removed by this helper. They are only produced by this macro.
fn replace_bound(param: &mut syn::TypeParam, name: &str, new_bound: syn::TypeParamBound) {
    let mut bounds = syn::punctuated::Punctuated::new();
    for bound in param.bounds.iter() {
        if !bound_is_named(bound, name) {
            bounds.push(bound.clone());
        }
    }
    bounds.push(new_bound);
    param.bounds = bounds;
}

/// Ensure that the generics contain `User: Keyboard`.
fn ensure_user_param(generics: &mut Generics) {
    for param in generics.params.iter_mut().filter_map(|param| match param {
        GenericParam::Type(param) => Some(param),
        _ => None,
    }) {
        if param.ident == "User" {
            if !param
                .bounds
                .iter()
                .any(|bound| bound_is_named(bound, "Keyboard"))
            {
                param.bounds.push(parse_quote!(omk::Keyboard));
            }
            return;
        }
    }

    // Lifetimes must come first.
    let mut params = syn::punctuated::Punctuated::new();
    let mut inserted = false;
    for param in generics.params.iter() {
        if !inserted && !matches!(param, GenericParam::Lifetime(_)) {
            params.push(parse_quote!(User: omk::Keyboard));
            inserted = true;
        }
        params.push(param.clone());
    }
    if !inserted {
        params.push(parse_quote!(User: omk::Keyboard));
    }
    generics.params = params;
}

fn expand_struct(item: ItemStruct) -> TokenStream2 {
    let ident = &item.ident;
    let (_, ty_generics, _) = item.generics.split_for_impl();

    let mut custom_generics = item.generics.clone();
    ensure_user_param(&mut custom_generics);
    for param in custom_generics
        .params
        .iter_mut()
        .filter_map(|param| match param {
            GenericParam::Type(param) => Some(param),
            _ => None,
        })
    {
        if param.ident != "User" {
            replace_bound(
                param,
                "CustomKey",
                parse_quote!(omk::keymap::CustomKey<User>),
            );
        }
    }
    let (custom_impl_generics, _, custom_where) = custom_generics.split_for_impl();

    let mut config_generics = item.generics.clone();
    ensure_user_param(&mut config_generics);
    for param in config_generics
        .params
        .iter_mut()
        .filter_map(|param| match param {
            GenericParam::Type(param) => Some(param),
            _ => None,
        })
    {
        if param.ident != "User" {
            replace_bound(
                param,
                "KeyConfig",
                parse_quote!([const] omk::keymap::KeyConfig<User>),
            );
        }
    }
    let (config_impl_generics, _, config_where) = config_generics.split_for_impl();

    quote! {
        #item

        impl #custom_impl_generics omk::keymap::CustomKey<User> for #ident #ty_generics #custom_where {}

        const impl #config_impl_generics omk::keymap::KeyConfig<User> for #ident #ty_generics #config_where {}
    }
}

fn expand_impl(item: ItemImpl) -> syn::Result<TokenStream2> {
    if let Some((_, trait_path, _)) = &item.trait_ {
        return Err(syn::Error::new(
            trait_path.span(),
            "#[key] must be used on an inherent impl block, not a trait impl",
        ));
    }

    let attrs = item.attrs;
    let self_ty = item.self_ty;
    let mut generics = item.generics;
    ensure_user_param(&mut generics);

    let mut custom_items = Vec::new();
    let mut config_item: Option<ImplItemFn> = None;
    let mut inherent_items = Vec::new();

    for impl_item in item.items {
        match impl_item {
            ImplItem::Fn(mut fun) => match fun.sig.ident.to_string().as_str() {
                "on_pressed" | "on_released" | "complete_on_pressed" | "complete_on_released" => {
                    custom_items.push(ImplItem::Fn(fun));
                }
                "config_check" => {
                    // The inherent method is never emitted; the body is moved
                    // into a const trait impl where `const fn` is not allowed
                    // on the method, and `[const]` bounds are required.
                    fun.sig.constness = None;
                    for param in
                        fun.sig
                            .generics
                            .params
                            .iter_mut()
                            .filter_map(|param| match param {
                                GenericParam::Type(param) => Some(param),
                                _ => None,
                            })
                    {
                        replace_bound(
                            param,
                            "KeyContext",
                            parse_quote!([const] omk::keymap::KeyContext<User>),
                        );
                    }
                    config_item = Some(fun);
                }
                _ => inherent_items.push(ImplItem::Fn(fun)),
            },
            other => inherent_items.push(other),
        }
    }

    let (impl_generics, _, where_clause) = generics.split_for_impl();
    let custom_impl = quote! {
        #(#attrs)*
        impl #impl_generics omk::keymap::CustomKey<User> for #self_ty #where_clause {
            #(#custom_items)*
        }
    };

    let mut config_generics = generics.clone();
    for param in config_generics
        .params
        .iter_mut()
        .filter_map(|param| match param {
            GenericParam::Type(param) => Some(param),
            _ => None,
        })
    {
        if param.ident != "User" {
            replace_bound(
                param,
                "KeyConfig",
                parse_quote!([const] omk::keymap::KeyConfig<User>),
            );
        }
    }
    let (config_impl_generics, _, config_where) = config_generics.split_for_impl();
    let config_body = match config_item {
        Some(fun) => quote! { #fun },
        None => quote! {},
    };
    let config_impl = quote! {
        #(#attrs)*
        const impl #config_impl_generics omk::keymap::KeyConfig<User> for #self_ty #config_where {
            #config_body
        }
    };

    let inherent_impl = if inherent_items.is_empty() {
        quote! {}
    } else {
        let (impl_generics, _, where_clause) = generics.split_for_impl();
        quote! {
            #(#attrs)*
            impl #impl_generics #self_ty #where_clause {
                #(#inherent_items)*
            }
        }
    };

    Ok(quote! {
        #custom_impl
        #config_impl
        #inherent_impl
    })
}
