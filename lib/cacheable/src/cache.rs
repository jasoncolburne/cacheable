//! Type-safe cache operations.

use crate::{CacheBackend, Cacheable};

/// Type-safe cache wrapper.
///
/// Provides high-level cache operations for `Cacheable` types using
/// a pluggable backend.
///
/// # Example
///
/// ```ignore
/// let backend = RedisBackend::new("redis://localhost:6379").await?;
/// let cache = Cache::new(backend);
///
/// // Set a value (stores under all keys: primary + secondary)
/// cache.set(&domain).await;
///
/// // Get by primary key
/// let domain: Option<SlimDomain> = cache.get_by_primary("prefix123").await;
///
/// // Get by secondary key
/// let domain: Option<SlimDomain> = cache.get_by_secondary("example.com").await;
///
/// // Invalidate all keys for this instance
/// cache.invalidate(&domain).await;
/// ```
pub struct Cache<B: CacheBackend> {
    backend: B,
}

impl<B: CacheBackend> Cache<B> {
    /// Create a new cache with the given backend.
    pub fn new(backend: B) -> Self {
        Self { backend }
    }

    /// Check if the cache backend is available.
    pub fn is_available(&self) -> bool {
        self.backend.is_available()
    }

    /// Get a reference to the underlying backend.
    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Check if a value exists by its primary key (without fetching).
    pub async fn exists_by_primary<T: Cacheable>(&self, primary_value: &str) -> bool {
        self.backend
            .exists(&T::primary_lookup_key(primary_value))
            .await
    }

    /// Check if a value exists by its secondary key (without fetching).
    pub async fn exists_by_secondary<T: Cacheable>(&self, secondary_value: &str) -> bool {
        self.backend
            .exists(&T::secondary_lookup_key(secondary_value))
            .await
    }

    /// Get a value by its primary key.
    pub async fn get_by_primary<T: Cacheable>(&self, primary_value: &str) -> Option<T> {
        self.get_by_key::<T>(&T::primary_lookup_key(primary_value))
            .await
    }

    /// Get a value by its primary key with variant.
    pub async fn get_by_primary_with_variant<T: Cacheable>(
        &self,
        primary_value: &str,
        variant: Option<&str>,
    ) -> Option<T> {
        let base_key = T::primary_lookup_key(primary_value);
        let key = T::lookup_key_with_variant(&base_key, variant);
        self.get_by_key::<T>(&key).await
    }

    /// Get a value by its secondary key.
    pub async fn get_by_secondary<T: Cacheable>(&self, secondary_value: &str) -> Option<T> {
        self.get_by_key::<T>(&T::secondary_lookup_key(secondary_value))
            .await
    }

    /// Get a value by its secondary key with variant.
    pub async fn get_by_secondary_with_variant<T: Cacheable>(
        &self,
        secondary_value: &str,
        variant: Option<&str>,
    ) -> Option<T> {
        let base_key = T::secondary_lookup_key(secondary_value);
        let key = T::lookup_key_with_variant(&base_key, variant);
        self.get_by_key::<T>(&key).await
    }

    /// Get a value by exact cache key.
    async fn get_by_key<T: Cacheable>(&self, key: &str) -> Option<T> {
        let bytes = self.backend.get(key).await?;
        match serde_json::from_slice(&bytes) {
            Ok(value) => Some(value),
            Err(e) => {
                tracing::warn!("Cache deserialize error for {}: {}", key, e);
                None
            }
        }
    }

    /// Store a value under all its cache keys.
    pub async fn set<T: Cacheable>(&self, value: &T) {
        let bytes = match serde_json::to_vec(value) {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!("Cache serialize error: {}", e);
                return;
            }
        };

        let ttl = T::cache_ttl();
        for key in value.all_cache_keys() {
            self.backend.set(&key, &bytes, ttl).await;
        }
    }

    /// Invalidate all cache keys for a value.
    pub async fn invalidate<T: Cacheable>(&self, value: &T) {
        let keys = value.all_cache_keys();
        self.backend.delete(&keys).await;
    }

    /// Invalidate by primary key (when you don't have the full value).
    pub async fn invalidate_by_primary<T: Cacheable>(&self, primary_value: &str) {
        let key = T::primary_lookup_key(primary_value);
        self.backend.delete(&[key]).await;
    }

    /// Invalidate by primary key with all variants (pattern delete).
    pub async fn invalidate_by_primary_all_variants<T: Cacheable>(&self, primary_value: &str) {
        let pattern = format!("{}:*", T::primary_lookup_key(primary_value));
        self.backend.delete_pattern(&pattern).await;
    }

    /// Invalidate by secondary key (when you don't have the full value).
    pub async fn invalidate_by_secondary<T: Cacheable>(&self, secondary_value: &str) {
        let key = T::secondary_lookup_key(secondary_value);
        self.backend.delete(&[key]).await;
    }

    /// Invalidate by secondary key with all variants (pattern delete).
    pub async fn invalidate_by_secondary_all_variants<T: Cacheable>(&self, secondary_value: &str) {
        let pattern = format!("{}:*", T::secondary_lookup_key(secondary_value));
        self.backend.delete_pattern(&pattern).await;
    }

    /// Invalidate all entries for a type by prefix pattern.
    ///
    /// Use with caution - this deletes ALL cached entries for the type.
    pub async fn invalidate_all<T: Cacheable>(&self) {
        let pattern = format!("{}:*", T::cache_prefix());
        self.backend.delete_pattern(&pattern).await;
    }
}
