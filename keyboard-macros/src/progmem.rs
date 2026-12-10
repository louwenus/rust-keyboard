//! # Progmem Macro Implementation
//!
//! This module provides the implementation for the `progmem` procedural macro.
//! The macro is used to place static variables in the `.progmem.data` section of memory, which is typically used for read-only program memory in embedded systems.
//!
//! ## Usage
//! The `progmem` macro can be applied to static variables to store them in program memory.
//!
//! ## Example
//! ```rust
//! progmem! {
//!     static FOO: [u8; 4] = [1, 2, 3, 4];
//! }
//! ```
//! This generates:
//! ```rust
//! #[unsafe(link_section = ".progmem.data")]
//! static FOO_PROGMEM: [u8; 4] = [1, 2, 3, 4];
//! const FOO: progmem::ProgmemRef<[u8; 4]> = unsafe { progmem::ProgmemRef::new(&raw const FOO_PROGMEM) };
//! ```

use std::collections::HashMap;

use proc_macro::TokenStream;
use quote::ToTokens;
use syn::{ItemConst, parse_macro_input, parse_quote, parse_quote_spanned, spanned::Spanned};

/// A keymap invariant rule checked at macro-expansion time.
///
/// # Design note (why token-level, not type-driven)
/// `Layer` is `[&'static dyn CustomKey<User>; N]`, which erases the concrete key
/// type. A type-driven const check would require carrying per-key invariant
/// metadata into the keymap entry type (e.g. an invariant tag on the entry/const),
/// which would force changes to every key constant/registration site. Instead we
/// enforce invariants by scanning the keymap initializer tokens inside this macro:
/// - "no check => no extra code on key type registration" (just add a rule here),
/// - other keys can register invariants by adding a `KeymapRule`,
/// - whole-keymap checks can be added as functions called from
///   `check_keymap_invariants`.
///
/// Tradeoff: token-level matching is name-based (it matches the identifier used in
/// the keymap literal). This catches the real invariant with minimal churn; a
/// type-driven mechanism would be more robust to aliasing but would rewrite the key
/// API.
struct KeymapRule {
    /// Identifier token that triggers the rule (e.g. a key constant name).
    ident: &'static str,
    /// Human-readable diagnostic shown on violation.
    message: &'static str,
    /// Returns true when the occurrence at `layer_index` is forbidden.
    forbidden_on_layer: fn(usize) -> bool,
}

const KEYMAP_RULES: &[KeymapRule] = &[
    KeymapRule {
        ident: "TRANSPARENT_UP",
        message: "TransparentUp must not appear on layer 0: its release path computes `key_actual_layer - 1` and would underflow to layer 255 (a transparent chain also cannot resolve below the bottom layer). Move it to layer >= 1.",
        forbidden_on_layer: |layer| layer == 0,
    },
    KeymapRule {
        ident: "TransparentUp",
        message: "TransparentUp must not appear on layer 0: its release path computes `key_actual_layer - 1` and would underflow to layer 255 (a transparent chain also cannot resolve below the bottom layer). Move it to layer >= 1.",
        forbidden_on_layer: |layer| layer == 0,
    },
    // Add further key/keymap invariants here (no per-key registration needed).
];

/// Collect local aliases visible inside the keymap initializer block.
///
/// A plain identifier scan is defeated by the most ordinary keymap edit:
/// `use omk::keys::TRANSPARENT_UP as TU;` followed by `TU` in layer 0. Resolve
/// the aliases declared in the initializer (imports, consts and type aliases)
/// so the invariant still fires. Aliases declared outside the initializer
/// expression cannot be resolved by a token macro; that residual limitation is
/// documented on `KeymapRule`.
fn collect_aliases(expr: &syn::Expr) -> HashMap<String, String> {
    use syn::{Expr, Item, Stmt, Type, UseTree};

    fn add_use(tree: &UseTree, aliases: &mut HashMap<String, String>) {
        match tree {
            UseTree::Path(p) => add_use(&p.tree, aliases),
            UseTree::Rename(r) => {
                aliases.insert(r.rename.to_string(), r.ident.to_string());
            }
            UseTree::Group(g) => {
                for item in &g.items {
                    add_use(item, aliases);
                }
            }
            UseTree::Name(_) | UseTree::Glob(_) => {}
        }
    }

    fn path_last_ident(expr: &Expr) -> Option<String> {
        match expr {
            Expr::Path(p) => p.path.segments.last().map(|s| s.ident.to_string()),
            Expr::Reference(r) => path_last_ident(&r.expr),
            Expr::Paren(p) => path_last_ident(&p.expr),
            Expr::Group(g) => path_last_ident(&g.expr),
            _ => None,
        }
    }

    fn type_last_ident(ty: &Type) -> Option<String> {
        match ty {
            Type::Path(p) => p.path.segments.last().map(|s| s.ident.to_string()),
            Type::Reference(r) => type_last_ident(&r.elem),
            Type::Paren(p) => type_last_ident(&p.elem),
            Type::Group(g) => type_last_ident(&g.elem),
            _ => None,
        }
    }

    fn visit(expr: &Expr, aliases: &mut HashMap<String, String>) {
        if let Expr::Block(block) = expr {
            for stmt in &block.block.stmts {
                match stmt {
                    Stmt::Item(Item::Use(u)) => add_use(&u.tree, aliases),
                    Stmt::Item(Item::Const(c)) => {
                        if let Some(target) = path_last_ident(&c.expr) {
                            aliases.insert(c.ident.to_string(), target);
                        }
                    }
                    Stmt::Item(Item::Type(t)) => {
                        if let Some(target) = type_last_ident(&t.ty) {
                            aliases.insert(t.ident.to_string(), target);
                        }
                    }
                    _ => {}
                }
            }
        }
        match expr {
            Expr::Paren(p) => visit(&p.expr, aliases),
            Expr::Group(g) => visit(&g.expr, aliases),
            _ => {}
        }
    }

    let mut aliases = HashMap::new();
    visit(expr, &mut aliases);
    aliases
}

/// Walk the keymap initializer tokens and enforce `KEYMAP_RULES`.
///
/// Expected shape: `{ ... [[ layer0... ], [layer1...], ...] }` (the same shape
/// used by `static KEYMAP: Keymap<User> = { use ...; [[...],[...]] };`).
/// We locate the outer layer array as the first `[...]` whose direct children
/// are themselves `[...]` groups (one per layer), then scan each layer.
fn check_keymap_invariants(expr: &syn::Expr) -> Result<(), syn::Error> {
    use proc_macro2::{Delimiter, TokenTree};

    fn collect_layer_groups(tokens: proc_macro2::TokenStream) -> Option<Vec<proc_macro2::Group>> {
        for tt in tokens.clone() {
            if let TokenTree::Group(g) = tt {
                if g.delimiter() == Delimiter::Bracket {
                    let children: Vec<proc_macro2::Group> = g
                        .stream()
                        .into_iter()
                        .filter_map(|tt| match tt {
                            TokenTree::Group(ig) if ig.delimiter() == Delimiter::Bracket => Some(ig),
                            _ => None,
                        })
                        .collect();
                    if !children.is_empty() {
                        return Some(children);
                    }
                }
                // Recurse to find a nested keymap literal (e.g. inside a block).
                if let Some(found) = collect_layer_groups(g.stream()) {
                    return Some(found);
                }
            }
        }
        None
    }

    fn scan_idents(stream: proc_macro2::TokenStream, out: &mut Vec<(String, proc_macro2::Span)>) {
        for tt in stream {
            match tt {
                TokenTree::Ident(id) => out.push((id.to_string(), id.span())),
                TokenTree::Group(g) => scan_idents(g.stream(), out),
                _ => {}
            }
        }
    }

    let aliases = collect_aliases(expr);
    let tokens = expr.to_token_stream();
    let Some(layers) = collect_layer_groups(tokens) else {
        return Ok(()); // not a keymap-shaped literal; nothing to validate
    };

    let mut violations: Vec<(proc_macro2::Span, String)> = Vec::new();
    for (layer_index, layer) in layers.iter().enumerate() {
        let mut idents = Vec::new();
        scan_idents(layer.stream(), &mut idents);
        for (name, span) in idents {
            // Resolve aliases declared in the initializer so an import, const
            // or type alias cannot hide a restricted key from the scan.
            let mut resolved = name;
            let mut depth = 0;
            while let Some(next) = aliases.get(&resolved) {
                resolved = next.clone();
                depth += 1;
                if depth > 16 {
                    break;
                }
            }
            for rule in KEYMAP_RULES {
                if resolved == rule.ident && (rule.forbidden_on_layer)(layer_index) {
                    violations.push((
                        span,
                        format!("keymap invariant violation (layer {layer_index}): {}", rule.message),
                    ));
                }
            }
        }
    }

    if let Some((span, msg)) = violations.into_iter().next() {
        return Err(syn::Error::new(span, msg));
    }
    Ok(())
}

/// Implements the `progmem` macro.
///
/// - Modifies the static variable to place it in the `.progmem.data` section.
/// - Creates a `ProgmemRef` constant to reference the variable safely.
/// - When the initializer is a keymap-shaped literal, enforces compile-time keymap
///   invariants (see `KEYMAP_RULES`).
pub(crate) fn progmem_impl(_args: TokenStream, input: TokenStream) -> proc_macro::TokenStream {
    let input = parse_macro_input!(input as syn::ItemStatic);
    let expr = input.expr.clone();
    let ty = (*input.ty).clone();

    // Compile-time keymap invariant checks (token-level, no per-key registration needed).
    if let Err(e) = check_keymap_invariants(&expr) {
        return e.to_compile_error().into();
    }

    ItemConst {
        attrs: input.attrs,
        vis: input.vis,
        const_token: syn::token::Const {
            span: input.static_token.span(),
        },
        ident: input.ident,
        generics: syn::Generics {
            ..Default::default()
        },
        colon_token: input.colon_token,
        ty: parse_quote!(progmem::ProgmemRef::<#ty>),
        eq_token: input.eq_token,
        expr: parse_quote_spanned!(
            expr.span() =>
            unsafe {
                #[unsafe(link_section = ".progmem.data")]
                static PROGMEM_STORAGE:#ty = #expr;

                progmem::ProgmemRef::<#ty>::new(&raw const PROGMEM_STORAGE)
            }
        ),
        semi_token: input.semi_token,
    }
    .into_token_stream()
    .into()
}
