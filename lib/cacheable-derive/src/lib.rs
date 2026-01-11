//! Derive macros for type-safe caching.
//!
//! This crate provides the `#[derive(Cacheable)]` macro for generating
//! cache key operations and serialization code.
//!
//! # Example
//!
//! ```ignore
//! #[derive(Cacheable, Serialize, Deserialize)]
//! #[cache(prefix = "domain")]
//! pub struct SlimDomain {
//!     #[cache_key(primary)]
//!     pub prefix: String,
//!     #[cache_key(secondary)]
//!     pub name: String,
//! }
//! ```

use proc_macro::TokenStream;
use quote::quote;
use syn::{Data, DeriveInput, Fields, Lit, parse_macro_input};

/// Get cache_key attribute type: primary, secondary, or variant
fn get_cache_key_type(field: &syn::Field) -> Option<String> {
    for attr in &field.attrs {
        if attr.path().is_ident("cache_key") {
            let mut key_type = None;
            let _ = attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("primary") {
                    key_type = Some("primary".to_string());
                } else if meta.path.is_ident("secondary") {
                    key_type = Some("secondary".to_string());
                } else if meta.path.is_ident("variant") {
                    key_type = Some("variant".to_string());
                }
                Ok(())
            });
            return key_type;
        }
    }
    None
}

/// Parse #[cache(prefix = "...", ttl = N)] attributes
fn parse_cache_attr(input: &DeriveInput) -> (String, u64) {
    let mut prefix = String::new();
    let mut ttl = 3600u64; // Default 1 hour

    for attr in &input.attrs {
        if attr.path().is_ident("cache") {
            let _ = attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("prefix") {
                    meta.input.parse::<syn::Token![=]>()?;
                    let lit: Lit = meta.input.parse()?;
                    if let Lit::Str(s) = lit {
                        prefix = s.value();
                    }
                } else if meta.path.is_ident("ttl") {
                    meta.input.parse::<syn::Token![=]>()?;
                    let lit: Lit = meta.input.parse()?;
                    if let Lit::Int(i) = lit {
                        ttl = i.base10_parse().unwrap_or(3600);
                    }
                }
                Ok(())
            });
        }
    }

    (prefix, ttl)
}

/// Derive macro for Cacheable trait
///
/// Generates type-safe cache key operations for a struct.
///
/// ## Container Attributes
///
/// - `#[cache(prefix = "...")]` - Cache key prefix (required)
/// - `#[cache(ttl = N)]` - TTL in seconds (default: 3600)
///
/// ## Field Attributes
///
/// - `#[cache_key(primary)]` - Primary cache key (required, exactly one)
/// - `#[cache_key(secondary)]` - Secondary cache key (optional, creates alternate lookup)
/// - `#[cache_key(variant)]` - Variant key for filtered queries (e.g., kinds filter)
///
/// ## Generated Code
///
/// The macro generates an implementation of the `Cacheable` trait with:
/// - `cache_prefix()` - Returns the cache prefix
/// - `cache_ttl()` - Returns the TTL in seconds
/// - `primary_cache_key()` - Returns the primary cache key
/// - `secondary_cache_key()` - Returns optional secondary cache key
/// - `variant_cache_key()` - Returns optional variant suffix
/// - `all_cache_keys()` - Returns all cache keys for this instance
///
/// ## Example
///
/// ```ignore
/// #[derive(Cacheable, Serialize, Deserialize)]
/// #[cache(prefix = "adns:records", ttl = 1800)]
/// pub struct CachedRecords {
///     #[cache_key(primary)]
///     pub domain_prefix: String,
///     #[cache_key(secondary)]
///     pub domain_name: String,
///     #[cache_key(variant)]
///     pub kinds: Option<String>,
///     pub records: Vec<SlimRecord>,
/// }
/// ```
#[proc_macro_derive(Cacheable, attributes(cache, cache_key))]
pub fn derive_cacheable(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    let name = &input.ident;

    let fields = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(fields) => &fields.named,
            _ => panic!("Cacheable only supports structs with named fields"),
        },
        _ => panic!("Cacheable only supports structs"),
    };

    let (prefix, ttl) = parse_cache_attr(&input);
    if prefix.is_empty() {
        panic!("Cacheable requires #[cache(prefix = \"...\")] attribute");
    }

    // Find primary, secondary, and variant fields
    let mut primary_field = None;
    let mut secondary_fields = Vec::new();
    let mut variant_field = None;

    for field in fields.iter() {
        let field_name = field.ident.as_ref().unwrap();
        match get_cache_key_type(field) {
            Some(ref t) if t == "primary" => {
                if primary_field.is_some() {
                    panic!("Only one #[cache_key(primary)] field allowed");
                }
                primary_field = Some(field_name.clone());
            }
            Some(ref t) if t == "secondary" => {
                secondary_fields.push(field_name.clone());
            }
            Some(ref t) if t == "variant" => {
                if variant_field.is_some() {
                    panic!("Only one #[cache_key(variant)] field allowed");
                }
                variant_field = Some(field_name.clone());
            }
            _ => {}
        }
    }

    let primary_field = primary_field.expect("Cacheable requires one #[cache_key(primary)] field");

    // Generate primary key method
    let primary_key_impl = quote! {
        fn primary_cache_key(&self) -> String {
            format!("{}:p:{}", Self::cache_prefix(), self.#primary_field)
        }
    };

    // Generate secondary keys method
    let secondary_keys_impl = if secondary_fields.is_empty() {
        quote! {
            fn secondary_cache_keys(&self) -> Vec<String> {
                Vec::new()
            }
        }
    } else {
        let key_formats: Vec<_> = secondary_fields
            .iter()
            .map(|f| {
                quote! {
                    format!("{}:s:{}", Self::cache_prefix(), self.#f)
                }
            })
            .collect();
        quote! {
            fn secondary_cache_keys(&self) -> Vec<String> {
                vec![#(#key_formats),*]
            }
        }
    };

    // Generate variant suffix method
    let variant_impl = if let Some(ref variant) = variant_field {
        quote! {
            fn variant_suffix(&self) -> Option<String> {
                match &self.#variant {
                    Some(v) if !v.is_empty() => Some(v.clone()),
                    _ => Some("*".to_string()),
                }
            }
        }
    } else {
        quote! {
            fn variant_suffix(&self) -> Option<String> {
                None
            }
        }
    };

    // Generate all_cache_keys method
    let all_keys_impl = if variant_field.is_some() {
        quote! {
            fn all_cache_keys(&self) -> Vec<String> {
                // this unwrap_or_default makes sense because it falls through to none when not
                // defined and nothing is appended to the keys
                let suffix = self.variant_suffix().map(|s| format!(":{}", s)).unwrap_or_default();
                let mut keys = vec![format!("{}{}", self.primary_cache_key(), suffix)];
                for secondary in self.secondary_cache_keys() {
                    keys.push(format!("{}{}", secondary, suffix));
                }
                keys
            }
        }
    } else {
        quote! {
            fn all_cache_keys(&self) -> Vec<String> {
                let mut keys = vec![self.primary_cache_key()];
                keys.extend(self.secondary_cache_keys());
                keys
            }
        }
    };

    let expanded = quote! {
        impl cacheable::Cacheable for #name {
            fn cache_prefix() -> &'static str {
                #prefix
            }

            fn cache_ttl() -> u64 {
                #ttl
            }

            #primary_key_impl

            #secondary_keys_impl

            #variant_impl

            #all_keys_impl
        }
    };

    TokenStream::from(expanded)
}
