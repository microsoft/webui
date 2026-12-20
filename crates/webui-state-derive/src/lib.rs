// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Derive macro for [`webui_state::StateSource`] and [`webui_state::StateObject`].

use std::collections::HashSet;

use proc_macro::TokenStream;
use proc_macro2::{Delimiter, Group, Span, TokenStream as TokenStream2, TokenTree};
use quote::quote;
use syn::punctuated::Punctuated;
use syn::{
    parse_macro_input, parse_quote, Attribute, Data, DeriveInput, Error, Expr, ExprLit, Fields,
    GenericArgument, GenericParam, Ident, Lit, Meta, Path, PathArguments, Token, Type, Visibility,
};

/// Derive zero-copy `StateSource` and `StateObject` implementations for a struct.
///
/// Generates an `O(1)` compiled `match` lookup for template fields so native Rust
/// hosts can render directly from domain structs with zero `serde_json::Value` or
/// `BTreeMap` allocation.
///
/// # Supported attributes
///
/// - Container: `#[webui(rename_all = "camelCase")]` (supports `camelCase`,
///   `snake_case`, `kebab-case`, `PascalCase`, `SCREAMING_SNAKE_CASE`, `lowercase`,
///   `UPPERCASE`)
/// - Container: `#[webui(crate = "path::to::webui_state")]`
/// - Field: `#[webui(rename = "customName")]`
/// - Field: `#[webui(skip)]`
#[proc_macro_derive(WebUIState, attributes(webui))]
pub fn derive_webui_state(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_derive(input, parse_quote!(::webui_state)) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.into_compile_error().into(),
    }
}

/// Internal derive entrypoint re-exported as `webui_handler::WebUIState`.
#[doc(hidden)]
#[proc_macro_derive(WebUIStateHandler, attributes(webui))]
pub fn derive_webui_state_handler(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_derive(input, parse_quote!(::webui_handler)) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.into_compile_error().into(),
    }
}

/// Internal derive entrypoint re-exported as `webui::WebUIState`.
#[doc(hidden)]
#[proc_macro_derive(WebUIStateFacade, attributes(webui))]
pub fn derive_webui_state_facade(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_derive(input, parse_quote!(::webui)) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.into_compile_error().into(),
    }
}

#[derive(Clone, Copy)]
enum RenameRule {
    None,
    CamelCase,
    SnakeCase,
    KebabCase,
    PascalCase,
    ScreamingSnakeCase,
    Lowercase,
    Uppercase,
}

impl RenameRule {
    fn parse(value: &str, span: proc_macro2::Span) -> Result<Self, Error> {
        match value {
            "camelCase" => Ok(Self::CamelCase),
            "snake_case" => Ok(Self::SnakeCase),
            "kebab-case" => Ok(Self::KebabCase),
            "PascalCase" => Ok(Self::PascalCase),
            "SCREAMING_SNAKE_CASE" => Ok(Self::ScreamingSnakeCase),
            "lowercase" => Ok(Self::Lowercase),
            "UPPERCASE" => Ok(Self::Uppercase),
            other => Err(Error::new(
                span,
                format!(
                    "unsupported `rename_all` rule `{other}`; expected one of: \
                     camelCase, snake_case, kebab-case, PascalCase, SCREAMING_SNAKE_CASE, \
                     lowercase, UPPERCASE"
                ),
            )),
        }
    }

    fn apply(self, ident: &str) -> String {
        let ident = ident.strip_prefix("r#").unwrap_or(ident);
        match self {
            Self::None | Self::SnakeCase => ident.to_owned(),
            Self::KebabCase => ident.replace('_', "-"),
            Self::Lowercase => ident.to_ascii_lowercase(),
            Self::Uppercase => ident.to_ascii_uppercase(),
            Self::ScreamingSnakeCase => ident.to_ascii_uppercase(),
            Self::PascalCase => to_pascal_case(ident),
            Self::CamelCase => to_camel_case(ident),
        }
    }
}

fn to_pascal_case(ident: &str) -> String {
    let mut out = String::with_capacity(ident.len());
    let mut upper_next = true;
    for ch in ident.chars() {
        if ch == '_' {
            upper_next = true;
        } else if upper_next {
            out.extend(ch.to_uppercase());
            upper_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

fn to_camel_case(ident: &str) -> String {
    let pascal = to_pascal_case(ident);
    let mut chars = pascal.chars();
    match chars.next() {
        Some(first) => {
            let mut out = String::with_capacity(pascal.len());
            out.extend(first.to_lowercase());
            out.push_str(chars.as_str());
            out
        }
        None => String::new(),
    }
}

struct ContainerAttrs {
    rename_all: RenameRule,
    crate_path: Path,
}

struct FieldAttrs {
    rename: Option<String>,
    skip: bool,
}

fn parse_meta_list(attr: &Attribute) -> Result<Punctuated<Meta, Token![,]>, Error> {
    attr.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
}

fn parse_string_lit(expr: &Expr) -> Result<syn::LitStr, Error> {
    if let Expr::Lit(ExprLit {
        lit: Lit::Str(lit), ..
    }) = expr
    {
        return Ok(lit.clone());
    }
    Err(Error::new_spanned(expr, "expected a string literal"))
}

fn parse_container_attrs(
    attrs: &[Attribute],
    default_crate_path: Path,
) -> Result<ContainerAttrs, Error> {
    let mut result = ContainerAttrs {
        rename_all: RenameRule::None,
        crate_path: default_crate_path,
    };
    for attr in attrs {
        if !attr.path().is_ident("webui") {
            continue;
        }
        for meta in parse_meta_list(attr)? {
            match meta {
                Meta::NameValue(nv) if nv.path.is_ident("rename_all") => {
                    let lit = parse_string_lit(&nv.value)?;
                    result.rename_all = RenameRule::parse(&lit.value(), lit.span())?;
                }
                Meta::NameValue(nv) if nv.path.is_ident("crate") => {
                    let lit = parse_string_lit(&nv.value)?;
                    result.crate_path = lit
                        .parse::<Path>()
                        .map_err(|e| Error::new(lit.span(), format!("invalid crate path: {e}")))?;
                }
                other => {
                    return Err(Error::new_spanned(
                        other,
                        "unsupported #[webui(...)] container attribute; expected `rename_all` or `crate`",
                    ));
                }
            }
        }
    }
    Ok(result)
}

fn parse_field_attrs(attrs: &[Attribute]) -> Result<FieldAttrs, Error> {
    let mut result = FieldAttrs {
        rename: None,
        skip: false,
    };
    for attr in attrs {
        if !attr.path().is_ident("webui") {
            continue;
        }
        for meta in parse_meta_list(attr)? {
            match meta {
                Meta::Path(path) if path.is_ident("skip") => {
                    result.skip = true;
                }
                Meta::NameValue(nv) if nv.path.is_ident("rename") => {
                    let lit = parse_string_lit(&nv.value)?;
                    result.rename = Some(lit.value());
                }
                other => {
                    return Err(Error::new_spanned(
                        other,
                        "unsupported #[webui(...)] field attribute; expected `rename` or `skip`",
                    ));
                }
            }
        }
    }
    Ok(result)
}

struct ExposedField {
    ident: Ident,
    key: String,
    ty: Type,
    vis: Visibility,
}

fn collect_fields(input: &DeriveInput, rename_all: RenameRule) -> Result<Vec<ExposedField>, Error> {
    let Data::Struct(data) = &input.data else {
        return Err(Error::new_spanned(
            input,
            "`#[derive(WebUIState)]` can only be derived for structs with named fields or unit structs",
        ));
    };

    let fields = match &data.fields {
        Fields::Named(named) => &named.named,
        Fields::Unit => return Ok(Vec::new()),
        Fields::Unnamed(_) => {
            return Err(Error::new_spanned(
                input,
                "`#[derive(WebUIState)]` does not support tuple structs; use named fields",
            ));
        }
    };

    let mut exposed = Vec::with_capacity(fields.len());
    let mut seen_keys = HashSet::with_capacity(fields.len());
    for field in fields {
        let Some(ident) = field.ident.clone() else {
            continue;
        };
        let attrs = parse_field_attrs(&field.attrs)?;
        if attrs.skip {
            continue;
        }
        let key = attrs
            .rename
            .unwrap_or_else(|| rename_all.apply(&ident.to_string()));
        if !seen_keys.insert(key.clone()) {
            return Err(Error::new_spanned(
                field,
                format!("duplicate WebUI state key `{key}` in `#[derive(WebUIState)]`"),
            ));
        }
        exposed.push(ExposedField {
            ident,
            key,
            ty: field.ty.clone(),
            vis: field.vis.clone(),
        });
    }
    Ok(exposed)
}

/// Iteratively checks whether `root_ty` references any declared type parameter in `params`.
fn type_mentions_any_param(root_ty: &Type, params: &HashSet<&Ident>) -> bool {
    if params.is_empty() {
        return false;
    }
    let mut stack: Vec<&Type> = vec![root_ty];
    while let Some(ty) = stack.pop() {
        match ty {
            Type::Path(type_path) => {
                if let Some(qself) = &type_path.qself {
                    stack.push(&qself.ty);
                } else if let Some(first) = type_path.path.segments.first() {
                    if params.contains(&first.ident) {
                        return true;
                    }
                }
                push_path_type_args(&type_path.path, &mut stack);
            }
            Type::Reference(r) => stack.push(&r.elem),
            Type::Slice(s) => stack.push(&s.elem),
            Type::Array(a) => stack.push(&a.elem),
            Type::Ptr(p) => stack.push(&p.elem),
            Type::Group(g) => stack.push(&g.elem),
            Type::Paren(p) => stack.push(&p.elem),
            Type::Tuple(t) => stack.extend(t.elems.iter()),
            _ => {}
        }
    }
    false
}

fn push_path_type_args<'a>(path: &'a Path, stack: &mut Vec<&'a Type>) {
    for segment in &path.segments {
        match &segment.arguments {
            PathArguments::AngleBracketed(args) => {
                for arg in &args.args {
                    match arg {
                        GenericArgument::Type(inner) => stack.push(inner),
                        GenericArgument::AssocType(assoc) => stack.push(&assoc.ty),
                        _ => {}
                    }
                }
            }
            PathArguments::Parenthesized(args) => {
                stack.extend(args.inputs.iter());
                if let syn::ReturnType::Type(_, ret) = &args.output {
                    stack.push(ret);
                }
            }
            PathArguments::None => {}
        }
    }
}

/// Iteratively checks whether `root_ty` references the derived struct itself
/// (by name or `Self`), which would create a self-recursive `StateSource` trait
/// obligation in the generated `where` clause.
fn type_mentions_self(root_ty: &Type, struct_ident: &Ident) -> bool {
    let mut stack: Vec<&Type> = vec![root_ty];
    while let Some(ty) = stack.pop() {
        match ty {
            Type::Path(type_path) => {
                if let Some(qself) = &type_path.qself {
                    stack.push(&qself.ty);
                } else if type_path
                    .path
                    .segments
                    .last()
                    .is_some_and(|seg| seg.ident == *struct_ident || seg.ident == "Self")
                {
                    return true;
                }
                push_path_type_args(&type_path.path, &mut stack);
            }
            Type::Reference(r) => stack.push(&r.elem),
            Type::Slice(s) => stack.push(&s.elem),
            Type::Array(a) => stack.push(&a.elem),
            Type::Ptr(p) => stack.push(&p.elem),
            Type::Group(g) => stack.push(&g.elem),
            Type::Paren(p) => stack.push(&p.elem),
            Type::Tuple(t) => stack.extend(t.elems.iter()),
            _ => {}
        }
    }
    false
}

fn expand_derive(input: DeriveInput, default_crate_path: Path) -> Result<TokenStream2, Error> {
    let container = parse_container_attrs(&input.attrs, default_crate_path)?;
    let fields = collect_fields(&input, container.rename_all)?;
    let crate_path = &container.crate_path;
    let struct_ident = &input.ident;

    let type_params: HashSet<&Ident> = input
        .generics
        .params
        .iter()
        .filter_map(|param| match param {
            GenericParam::Type(tp) => Some(&tp.ident),
            _ => None,
        })
        .collect();

    let mut generics = input.generics.clone();
    if !type_params.is_empty() {
        let mut predicates: Vec<syn::WherePredicate> = Vec::new();
        for field in &fields {
            if type_mentions_any_param(&field.ty, &type_params)
                && !type_mentions_self(&field.ty, struct_ident)
            {
                let field_ty = &field.ty;
                predicates.push(parse_quote!(#field_ty: #crate_path::StateSource));
            }
        }
        if !predicates.is_empty() {
            generics.make_where_clause().predicates.extend(predicates);
        }
    }
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();

    let mut sorted_fields: Vec<&ExposedField> = fields.iter().collect();
    sorted_fields.sort_by(|a, b| a.key.cmp(&b.key));
    let is_already_sorted = fields
        .iter()
        .zip(sorted_fields.iter())
        .all(|(a, b)| a.key == b.key);

    let field_count = fields.len();
    let get_arms = fields.iter().map(|field| {
        let ident = &field.ident;
        let key = &field.key;
        quote! {
            #key => ::core::option::Option::Some(#crate_path::StateSource::as_state_ref(&self.#ident)),
        }
    });
    let entry_arms_decl = fields.iter().enumerate().map(|(index, field)| {
        let ident = &field.ident;
        let key = &field.key;
        quote! {
            #index => ::core::option::Option::Some((#key, #crate_path::StateSource::as_state_ref(&self.#ident))),
        }
    });
    let visit_stmts_decl = fields.iter().map(|field| {
        let ident = &field.ident;
        let key = &field.key;
        quote! {
            visitor(#key, #crate_path::StateSource::as_state_ref(&self.#ident));
        }
    });

    let entry_body = if is_already_sorted {
        quote! {
            match index {
                #(#entry_arms_decl)*
                _ => ::core::option::Option::None,
            }
        }
    } else {
        let entry_arms_sorted = sorted_fields.iter().enumerate().map(|(index, field)| {
            let ident = &field.ident;
            let key = &field.key;
            quote! {
                #index => ::core::option::Option::Some((#key, #crate_path::StateSource::as_state_ref(&self.#ident))),
            }
        });
        quote! {
            if #crate_path::serde_json_preserves_order() {
                match index {
                    #(#entry_arms_decl)*
                    _ => ::core::option::Option::None,
                }
            } else {
                match index {
                    #(#entry_arms_sorted)*
                    _ => ::core::option::Option::None,
                }
            }
        }
    };

    let visit_body = if is_already_sorted {
        quote! {
            #(#visit_stmts_decl)*
        }
    } else {
        let visit_stmts_sorted = sorted_fields.iter().map(|field| {
            let ident = &field.ident;
            let key = &field.key;
            quote! {
                visitor(#key, #crate_path::StateSource::as_state_ref(&self.#ident));
            }
        });
        quote! {
            if #crate_path::serde_json_preserves_order() {
                #(#visit_stmts_decl)*
            } else {
                #(#visit_stmts_sorted)*
            }
        }
    };

    let key_literals: Vec<&str> = fields.iter().map(|f| f.key.as_str()).collect();
    let contains_body = if key_literals.is_empty() {
        quote! { let _ = key; false }
    } else {
        quote! { ::core::matches!(key, #(#key_literals)|*) }
    };

    // Emit monomorphic `TypedField<KEY_HASH>` impls for opt-in AOT typed state
    // rendering, failing loudly if two fields on the same struct ever collide.
    let typed_field_impls = build_typed_field_impls(&input, &generics, crate_path, &fields)?;

    Ok(quote! {
        #[automatically_derived]
        impl #impl_generics #crate_path::StateSource for #struct_ident #ty_generics #where_clause {
            #[inline]
            fn as_state_ref(&self) -> #crate_path::StateRef<'_> {
                #crate_path::StateRef::from_object(self)
            }
        }

        #[automatically_derived]
        impl #impl_generics #crate_path::StateObject for #struct_ident #ty_generics #where_clause {
            #[inline]
            fn state_len(&self) -> usize {
                #field_count
            }

            #[inline]
            fn state_get(&self, key: &str) -> ::core::option::Option<#crate_path::StateRef<'_>> {
                match key {
                    #(#get_arms)*
                    _ => ::core::option::Option::None,
                }
            }

            #[inline]
            fn state_contains_key(&self, key: &str) -> bool {
                #contains_body
            }

            #[inline]
            fn state_entry_at(&self, index: usize) -> ::core::option::Option<(&str, #crate_path::StateRef<'_>)> {
                #entry_body
            }

            fn state_for_each_entry<'__webui_state>(
                &'__webui_state self,
                visitor: &mut dyn ::core::ops::FnMut(
                    &'__webui_state str,
                    #crate_path::StateRef<'__webui_state>,
                ),
            ) {
                let _ = &visitor;
                #visit_body
            }
        }

        #typed_field_impls
    })
}

fn fnv1a64(key: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in key.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Returns `true` when `field_vis` is at least as visible as `struct_vis`,
/// guaranteeing that naming the field's concrete type in an associated type of
/// a public trait impl for `&Struct` cannot introduce a privacy violation (E0446).
///
/// Fields with narrower visibility (for example a private field of a private
/// struct type on a `pub struct`) skip concrete `TypedField` emission and
/// transparently resolve via `FieldProbe`'s `StateSource` fallback tier.
fn field_vis_covers_struct_vis(field_vis: &Visibility, struct_vis: &Visibility) -> bool {
    match (field_vis, struct_vis) {
        (Visibility::Public(_), _) | (Visibility::Inherited, Visibility::Inherited) => true,
        (Visibility::Restricted(f), Visibility::Inherited) => {
            f.path.is_ident("crate") || f.path.is_ident("super") || f.path.is_ident("self")
        }
        (Visibility::Restricted(f), Visibility::Restricted(s)) => {
            (f.path.is_ident("crate") && s.path.is_ident("crate"))
                || (f.path.is_ident("super") && s.path.is_ident("super"))
                || (f.path.is_ident("self") && s.path.is_ident("self"))
        }
        _ => false,
    }
}

/// Iteratively replace every `Self` keyword token in `tokens` with the concrete
/// `#struct_ident #ty_generics` type (or `<#struct_ident #ty_generics>` before
/// `::` when `has_ty_generics` is true) so types, generic bounds, and where
/// predicates copied into `impl ... for &'__webui_typed Struct` refer to the
/// struct rather than `&Struct`.
fn replace_self_in_tokens(
    tokens: TokenStream2,
    struct_ident: &Ident,
    ty_generics: &syn::TypeGenerics<'_>,
    has_ty_generics: bool,
) -> TokenStream2 {
    struct GroupFrame {
        delimiter: Delimiter,
        span: Span,
        parent_out: Vec<TokenTree>,
        items: Vec<TokenTree>,
        idx: usize,
    }

    let replacement_plain: Vec<TokenTree> =
        quote!(#struct_ident #ty_generics).into_iter().collect();
    let replacement_qualified: Vec<TokenTree> = if has_ty_generics {
        quote!(<#struct_ident #ty_generics>).into_iter().collect()
    } else {
        replacement_plain.clone()
    };

    let mut cur_items: Vec<TokenTree> = tokens.into_iter().collect();
    let mut cur_idx = 0usize;
    let mut cur_out: Vec<TokenTree> = Vec::with_capacity(cur_items.len());
    let mut stack: Vec<GroupFrame> = Vec::new();

    loop {
        if cur_idx < cur_items.len() {
            let tt = cur_items[cur_idx].clone();
            cur_idx += 1;
            match tt {
                TokenTree::Ident(ref id) if id == "Self" => {
                    let followed_by_path_sep = matches!(
                        (cur_items.get(cur_idx), cur_items.get(cur_idx + 1)),
                        (Some(TokenTree::Punct(p1)), Some(TokenTree::Punct(p2)))
                            if p1.as_char() == ':' && p2.as_char() == ':'
                    );
                    let rep = if followed_by_path_sep {
                        &replacement_qualified
                    } else {
                        &replacement_plain
                    };
                    cur_out.extend(rep.iter().cloned());
                }
                TokenTree::Group(group) => {
                    let delimiter = group.delimiter();
                    let span = group.span();
                    let inner_items: Vec<TokenTree> = group.stream().into_iter().collect();
                    let parent_out = std::mem::take(&mut cur_out);
                    let parent_items = std::mem::replace(&mut cur_items, inner_items);
                    let parent_idx = std::mem::replace(&mut cur_idx, 0);
                    stack.push(GroupFrame {
                        delimiter,
                        span,
                        parent_out,
                        items: parent_items,
                        idx: parent_idx,
                    });
                }
                other => cur_out.push(other),
            }
        } else if let Some(GroupFrame {
            delimiter,
            span,
            mut parent_out,
            items,
            idx,
        }) = stack.pop()
        {
            let mut rebuilt = Group::new(delimiter, cur_out.into_iter().collect::<TokenStream2>());
            rebuilt.set_span(span);
            parent_out.push(TokenTree::Group(rebuilt));
            cur_out = parent_out;
            cur_items = items;
            cur_idx = idx;
        } else {
            break;
        }
    }

    cur_out.into_iter().collect()
}

fn build_typed_field_impls(
    input: &DeriveInput,
    generics: &syn::Generics,
    crate_path: &Path,
    fields: &[ExposedField],
) -> syn::Result<TokenStream2> {
    let mut seen_hashes: std::collections::HashMap<u64, &str> =
        std::collections::HashMap::with_capacity(fields.len());
    let mut typed_fields: Vec<&ExposedField> = Vec::with_capacity(fields.len());
    for field in fields {
        if !field_vis_covers_struct_vis(&field.vis, &input.vis) {
            continue;
        }
        let hash = fnv1a64(&field.key);
        if let Some(prev) = seen_hashes.insert(hash, &field.key) {
            return Err(syn::Error::new(
                field.ident.span(),
                format!(
                    "WebUIState field key `{}` collides on 64-bit FNV-1a hash with `{prev}`; rename one key with `#[webui(rename = \"...\")]`",
                    field.key
                ),
            ));
        }
        typed_fields.push(field);
    }

    let struct_ident = &input.ident;
    let (_, ty_generics, where_clause) = generics.split_for_impl();
    let has_ty_generics = !input.generics.params.is_empty();
    let mut typed_generics = input.generics.clone();
    typed_generics
        .params
        .insert(0, parse_quote!('__webui_typed));
    let (raw_typed_impl_generics, _, _) = typed_generics.split_for_impl();
    let typed_impl_generics = replace_self_in_tokens(
        quote!(#raw_typed_impl_generics),
        struct_ident,
        &ty_generics,
        has_ty_generics,
    );
    let typed_where_clause = replace_self_in_tokens(
        quote!(#where_clause),
        struct_ident,
        &ty_generics,
        has_ty_generics,
    );

    let impls = typed_fields.iter().map(|field| {
        let ident = &field.ident;
        let raw_field_ty = &field.ty;
        let field_ty = replace_self_in_tokens(
            quote!(#raw_field_ty),
            struct_ident,
            &ty_generics,
            has_ty_generics,
        );
        let hash = fnv1a64(&field.key);
        quote! {
            #[automatically_derived]
            impl #typed_impl_generics #crate_path::TypedField<'__webui_typed, #hash>
                for &'__webui_typed #struct_ident #ty_generics #typed_where_clause
            {
                type Output = &'__webui_typed #field_ty;

                #[inline(always)]
                fn webui_typed_field(
                    self,
                    _tag: #crate_path::FieldTag<#hash>,
                    _key: &str,
                ) -> &'__webui_typed #field_ty {
                    &self.#ident
                }
            }
        }
    });
    let struct_impls = quote! {
        #[automatically_derived]
        impl #typed_impl_generics #crate_path::TypedIterable<'__webui_typed>
            for &'__webui_typed #struct_ident #ty_generics #typed_where_clause
        {
            type Item = #crate_path::TypedAbsent;
            type Iter = ::core::iter::Empty<#crate_path::TypedAbsent>;

            #[inline(always)]
            fn into_typed_iter(
                self,
            ) -> #crate_path::TypedIterOutcome<Self::Iter> {
                #crate_path::TypedIterOutcome::NotArray
            }
        }

        #[automatically_derived]
        impl #typed_impl_generics #crate_path::TypedLength
            for &'__webui_typed #struct_ident #ty_generics #typed_where_clause
        {
            #[inline(always)]
            fn typed_length(self) -> #crate_path::TypedMaybe<u64> {
                #crate_path::TypedMaybe::Absent
            }
        }
    };

    Ok(quote! { #struct_impls #(#impls)* })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_typed_field_impls_rejects_hash_collisions() {
        let input: DeriveInput = parse_quote! {
            struct Dup {
                a: String,
                b: String,
            }
        };
        let fields = vec![
            ExposedField {
                ident: parse_quote!(a),
                key: "same".to_owned(),
                ty: parse_quote!(String),
                vis: Visibility::Inherited,
            },
            ExposedField {
                ident: parse_quote!(b),
                key: "same".to_owned(),
                ty: parse_quote!(String),
                vis: Visibility::Inherited,
            },
        ];
        let crate_path: Path = parse_quote!(::webui_state);
        let err = build_typed_field_impls(&input, &input.generics, &crate_path, &fields)
            .expect_err("duplicate field hash must fail derive");
        assert!(err.to_string().contains("collides on 64-bit FNV-1a hash"));
    }
}
