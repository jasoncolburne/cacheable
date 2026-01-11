//! Cache backend trait for pluggable storage.

use async_trait::async_trait;

/// Backend trait for cache storage.
///
/// Implementations handle the actual storage and retrieval of cached data.
/// All operations are async and should handle errors gracefully (return None/Ok
/// on failures rather than propagating errors for cache operations).
///
/// # Implementations
///
/// - `RedisBackend` - Redis-based distributed cache (requires `redis` feature)
/// - Custom implementations for other backends (memcached, in-memory, etc.)
#[async_trait]
pub trait CacheBackend: Send + Sync {
    /// Get a value by key.
    ///
    /// Returns `None` if key doesn't exist or on error (graceful degradation).
    async fn get(&self, key: &str) -> Option<Vec<u8>>;

    /// Set a value with TTL.
    ///
    /// Errors are logged but not propagated (graceful degradation).
    async fn set(&self, key: &str, value: &[u8], ttl_seconds: u64);

    /// Delete specific keys.
    ///
    /// Errors are logged but not propagated.
    async fn delete(&self, keys: &[String]);

    /// Delete keys matching a pattern.
    ///
    /// Pattern syntax is backend-specific (e.g., Redis uses `*` wildcards).
    /// Errors are logged but not propagated.
    async fn delete_pattern(&self, pattern: &str);

    /// Check if a key exists (without fetching value).
    ///
    /// Returns `false` if key doesn't exist or on error.
    async fn exists(&self, key: &str) -> bool;

    /// Check if the backend is available.
    fn is_available(&self) -> bool;
}

/// No-op backend for testing or when caching is disabled.
pub struct NoOpBackend;

#[async_trait]
impl CacheBackend for NoOpBackend {
    async fn get(&self, _key: &str) -> Option<Vec<u8>> {
        None
    }

    async fn set(&self, _key: &str, _value: &[u8], _ttl_seconds: u64) {}

    async fn delete(&self, _keys: &[String]) {}

    async fn delete_pattern(&self, _pattern: &str) {}

    async fn exists(&self, _key: &str) -> bool {
        false
    }

    fn is_available(&self) -> bool {
        false
    }
}
