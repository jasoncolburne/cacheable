//! Type-safe caching with pluggable backends.
//!
//! This crate provides:
//! - `Cacheable` trait for types that can be cached
//! - `CacheBackend` trait for pluggable cache backends
//! - `Cache<B>` for type-safe cache operations
//! - `RedisBackend` implementation (with `redis` feature)
//!
//! # Example
//!
//! ```ignore
//! use cacheable::{Cacheable, Cache, RedisBackend};
//!
//! #[derive(Cacheable, Serialize, Deserialize)]
//! #[cache(prefix = "domain")]
//! pub struct SlimDomain {
//!     #[cache_key(primary)]
//!     pub prefix: String,
//!     #[cache_key(secondary)]
//!     pub name: String,
//! }
//!
//! // Create cache with Redis backend
//! let backend = RedisBackend::new("redis://localhost:6379").await?;
//! let cache = Cache::new(backend);
//!
//! // Type-safe operations
//! cache.set(&domain).await;
//! let cached: Option<SlimDomain> = cache.get_by_primary("prefix123").await;
//! cache.invalidate(&domain).await;
//! ```

#![cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::expect_used, clippy::unwrap_in_result)
)]

mod backend;
mod cache;
mod traits;

#[cfg(feature = "redis")]
mod redis_backend;

// Re-export derive macro
pub use cacheable_derive::Cacheable;

// Re-export traits and backends
pub use backend::{CacheBackend, NoOpBackend};
pub use cache::Cache;
pub use traits::Cacheable;

// Re-export backends
#[cfg(feature = "redis")]
pub use redis_backend::{
    LocalCache, RedisBackend, create_pubsub_subscriber, parse_invalidation_message, pubsub_channel,
};
