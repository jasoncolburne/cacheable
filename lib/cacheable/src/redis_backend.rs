//! Redis cache backend implementation with local LRU cache and pub/sub invalidation.

use crate::CacheBackend;
use async_trait::async_trait;
use redis::aio::MultiplexedConnection;
use redis::{AsyncCommands, Client as RedisClient};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

const LOCAL_CACHE_MAX_ENTRIES: usize = 1024;
const PUBSUB_CHANNEL: &str = "cache_invalidate";

/// Local cache entry (no TTL - invalidated via pub/sub)
struct LocalCacheEntry {
    value: Vec<u8>,
    last_access: u64,
}

/// Local LRU cache for reducing Redis round trips
pub struct LocalCache {
    entries: HashMap<String, LocalCacheEntry>,
    access_counter: u64,
    max_entries: usize,
}

impl LocalCache {
    fn new(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            access_counter: 0,
            max_entries,
        }
    }

    fn get(&mut self, key: &str) -> Option<Vec<u8>> {
        let entry = self.entries.get_mut(key)?;
        self.access_counter += 1;
        entry.last_access = self.access_counter;
        Some(entry.value.clone())
    }

    fn set(&mut self, key: String, value: Vec<u8>) {
        // Evict LRU if at capacity
        if self.entries.len() >= self.max_entries
            && !self.entries.contains_key(&key)
            && let Some(lru_key) = self
                .entries
                .iter()
                .min_by_key(|(_, v)| v.last_access)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&lru_key);
        }

        self.access_counter += 1;
        self.entries.insert(
            key,
            LocalCacheEntry {
                value,
                last_access: self.access_counter,
            },
        );
    }

    /// Delete a key from local cache
    pub fn delete(&mut self, key: &str) {
        self.entries.remove(key);
    }

    /// Delete keys matching a pattern (prefix*)
    pub fn delete_pattern(&mut self, pattern: &str) {
        if let Some(prefix) = pattern.strip_suffix('*') {
            self.entries.retain(|k, _| !k.starts_with(prefix));
        }
    }
}

/// Redis-based cache backend with local LRU cache and pub/sub invalidation.
///
/// The local cache has no TTL - entries are invalidated via Redis pub/sub
/// when any replica calls delete/invalidate. This provides:
/// - Fast local reads (no Redis round trip for cached keys)
/// - Consistent invalidation across all replicas
/// - No stale reads (pub/sub propagates invalidation immediately)
pub struct RedisBackend {
    client: Option<RedisClient>,
    conn: Arc<RwLock<Option<MultiplexedConnection>>>,
    local_cache: Arc<RwLock<LocalCache>>,
}

impl RedisBackend {
    /// Create a new Redis backend with local LRU cache.
    ///
    /// If connection fails, the backend operates in passthrough mode
    /// (all operations return None/succeed silently).
    pub fn new(redis_url: &str) -> Self {
        let client = match RedisClient::open(redis_url) {
            Ok(client) => {
                tracing::info!("Cache: Redis client created for {}", redis_url);
                Some(client)
            }
            Err(e) => {
                tracing::warn!("Cache: Failed to create Redis client: {}", e);
                None
            }
        };

        if client.is_none() {
            tracing::warn!("Cache: Running without Redis - no caching enabled");
        }

        Self {
            client,
            conn: Arc::new(RwLock::new(None)),
            local_cache: Arc::new(RwLock::new(LocalCache::new(LOCAL_CACHE_MAX_ENTRIES))),
        }
    }

    /// Create a backend from an optional URL.
    ///
    /// Returns a no-op backend if URL is None.
    pub fn from_optional(redis_url: Option<&str>) -> Self {
        match redis_url {
            Some(url) => Self::new(url),
            None => Self {
                client: None,
                conn: Arc::new(RwLock::new(None)),
                local_cache: Arc::new(RwLock::new(LocalCache::new(LOCAL_CACHE_MAX_ENTRIES))),
            },
        }
    }

    /// Get a clone of the local cache for external pub/sub subscription.
    pub fn local_cache(&self) -> Arc<RwLock<LocalCache>> {
        Arc::clone(&self.local_cache)
    }

    /// Get or create a Redis connection.
    async fn get_conn(&self) -> Option<MultiplexedConnection> {
        let client = self.client.as_ref()?;

        // Check if we already have a connection
        {
            let conn = self.conn.read().await;
            if conn.is_some() {
                return conn.clone();
            }
        }

        // Create a new connection
        let mut conn = self.conn.write().await;
        if conn.is_none() {
            match client.get_multiplexed_async_connection().await {
                Ok(c) => {
                    tracing::debug!("Cache: Redis connection established");
                    *conn = Some(c);
                }
                Err(e) => {
                    tracing::warn!("Cache: Failed to connect to Redis: {}", e);
                    return None;
                }
            }
        }
        conn.clone()
    }

    /// Publish invalidation message for cross-replica cache sync
    async fn publish_invalidation(&self, message: &str) {
        let Some(mut conn) = self.get_conn().await else {
            return;
        };

        if let Err(e) = conn.publish::<_, _, ()>(PUBSUB_CHANNEL, message).await {
            tracing::warn!("Cache PUBLISH error: {}", e);
        }
    }

    async fn get_from_redis(&self, key: &str) -> Option<Vec<u8>> {
        let mut conn = self.get_conn().await?;

        match conn.get::<_, Option<Vec<u8>>>(key).await {
            Ok(Some(bytes)) => {
                let mut local = self.local_cache.write().await;
                local.set(key.to_string(), bytes.clone());
                Some(bytes)
            }
            Ok(None) => None,
            Err(e) => {
                tracing::warn!("Cache GET error for {}: {}", key, e);
                None
            }
        }
    }
}

#[async_trait]
impl CacheBackend for RedisBackend {
    async fn get(&self, key: &str) -> Option<Vec<u8>> {
        // Check local cache first
        {
            let mut local = self.local_cache.write().await;
            if let Some(value) = local.get(key) {
                return Some(value);
            }
        }

        // Fall back to Redis
        self.get_from_redis(key).await
    }

    async fn set(&self, key: &str, value: &[u8], ttl_seconds: u64) {
        // Update local cache
        {
            let mut local = self.local_cache.write().await;
            local.set(key.to_string(), value.to_vec());
        }

        // Update Redis
        let Some(mut conn) = self.get_conn().await else {
            return;
        };

        if let Err(e) = conn.set_ex::<_, _, ()>(key, value, ttl_seconds).await {
            tracing::warn!("Cache SET error for {}: {}", key, e);
        }
    }

    async fn delete(&self, keys: &[String]) {
        if keys.is_empty() {
            return;
        }

        // Delete from local cache
        {
            let mut local = self.local_cache.write().await;
            for key in keys {
                local.delete(key);
            }
        }

        // Delete from Redis
        let Some(mut conn) = self.get_conn().await else {
            return;
        };

        if let Err(e) = conn.del::<_, ()>(keys).await {
            tracing::warn!("Cache DEL error: {}", e);
        }

        // Publish invalidation for other replicas
        for key in keys {
            self.publish_invalidation(&format!("key:{}", key)).await;
        }
    }

    async fn delete_pattern(&self, pattern: &str) {
        // Delete from local cache
        {
            let mut local = self.local_cache.write().await;
            local.delete_pattern(pattern);
        }

        // Delete from Redis
        let Some(mut conn) = self.get_conn().await else {
            return;
        };

        // Use SCAN to find and delete matching keys
        let mut cursor = 0u64;
        let mut total_deleted = 0usize;

        loop {
            let result: Result<(u64, Vec<String>), redis::RedisError> = redis::cmd("SCAN")
                .arg(cursor)
                .arg("MATCH")
                .arg(pattern)
                .arg("COUNT")
                .arg(100)
                .query_async(&mut conn)
                .await;

            match result {
                Ok((next_cursor, keys)) => {
                    if !keys.is_empty() {
                        if let Err(e) = conn.del::<_, ()>(&keys).await {
                            tracing::warn!("Cache pattern DEL error: {}", e);
                        } else {
                            total_deleted += keys.len();
                        }
                    }
                    if next_cursor == 0 {
                        break;
                    }
                    cursor = next_cursor;
                }
                Err(e) => {
                    tracing::warn!("Cache SCAN error for pattern {}: {}", pattern, e);
                    break;
                }
            }
        }

        if total_deleted > 0 {
            tracing::debug!("Cache pattern delete {}: {} keys", pattern, total_deleted);
        }

        // Publish pattern invalidation for other replicas
        self.publish_invalidation(&format!("pattern:{}", pattern))
            .await;
    }

    async fn exists(&self, key: &str) -> bool {
        // Check local cache first
        {
            let mut local = self.local_cache.write().await;
            if local.get(key).is_some() {
                return true;
            }
        }

        // Fall back to Redis - use GET to also warm local cache
        self.get_from_redis(key).await.is_some()
    }

    fn is_available(&self) -> bool {
        self.client.is_some()
    }
}

/// Get the pub/sub channel name for cache invalidation
pub fn pubsub_channel() -> &'static str {
    PUBSUB_CHANNEL
}

/// Parse a cache invalidation message.
/// Returns (type, value) where type is "key" or "pattern".
pub fn parse_invalidation_message(message: &str) -> Option<(&str, &str)> {
    message.split_once(':')
}

/// Create a Redis pub/sub subscriber connected to a channel.
///
/// Returns a PubSub connection ready for message iteration.
/// Use `pubsub.on_message()` to get a stream of messages.
///
/// # Example
///
/// ```ignore
/// use futures_util::StreamExt;
///
/// let mut pubsub = create_pubsub_subscriber(&redis_url, "my_channel").await?;
/// let mut stream = pubsub.on_message();
/// while let Some(msg) = stream.next().await {
///     let payload: String = msg.get_payload()?;
///     // handle payload
/// }
/// ```
pub async fn create_pubsub_subscriber(
    redis_url: &str,
    channel: &str,
) -> Result<redis::aio::PubSub, String> {
    let client = RedisClient::open(redis_url)
        .map_err(|e| format!("Failed to create Redis client: {}", e))?;

    let mut pubsub = client
        .get_async_pubsub()
        .await
        .map_err(|e| format!("Failed to get pubsub connection: {}", e))?;

    pubsub
        .subscribe(channel)
        .await
        .map_err(|e| format!("Failed to subscribe to {}: {}", channel, e))?;

    tracing::info!("Subscribed to pub/sub channel: {}", channel);
    Ok(pubsub)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_backend_without_redis() {
        let backend = RedisBackend::from_optional(None);
        assert!(!backend.is_available());

        // All operations should gracefully handle missing Redis
        assert!(backend.get("test").await.is_none());
        assert!(!backend.exists("test").await);
        backend.set("test", b"value", 60).await;
        backend.delete(&["test".to_string()]).await;
        backend.delete_pattern("test:*").await;
    }

    #[tokio::test]
    async fn test_backend_with_redis() {
        use testcontainers::runners::AsyncRunner;
        use testcontainers_modules::redis::Redis;

        let container = Redis::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(6379).await.unwrap();
        let redis_url = format!("redis://127.0.0.1:{}", port);

        let backend = RedisBackend::new(&redis_url);
        assert!(backend.is_available());

        // Test set and get
        backend.set("test:key1", b"value1", 60).await;
        let result = backend.get("test:key1").await;
        assert_eq!(result, Some(b"value1".to_vec()));

        // Test get non-existent key
        let result = backend.get("test:nonexistent").await;
        assert!(result.is_none());

        // Test exists
        assert!(backend.exists("test:key1").await);
        assert!(!backend.exists("test:nonexistent").await);

        // Test delete
        backend.set("test:key2", b"value2", 60).await;
        backend.delete(&["test:key2".to_string()]).await;
        let result = backend.get("test:key2").await;
        assert!(result.is_none());

        // Test delete pattern
        backend.set("pattern:a", b"1", 60).await;
        backend.set("pattern:b", b"2", 60).await;
        backend.set("pattern:c", b"3", 60).await;
        backend.set("other:x", b"4", 60).await;

        backend.delete_pattern("pattern:*").await;

        assert!(backend.get("pattern:a").await.is_none());
        assert!(backend.get("pattern:b").await.is_none());
        assert!(backend.get("pattern:c").await.is_none());
        assert!(backend.get("other:x").await.is_some()); // Should still exist
    }

    #[tokio::test]
    async fn test_backend_ttl() {
        use testcontainers::runners::AsyncRunner;
        use testcontainers_modules::redis::Redis;

        let container = Redis::default().start().await.unwrap();
        let port = container.get_host_port_ipv4(6379).await.unwrap();
        let redis_url = format!("redis://127.0.0.1:{}", port);

        let backend = RedisBackend::new(&redis_url);

        // Set with very short TTL
        backend.set("ttl:key", b"expires", 1).await;

        // Should exist immediately
        assert!(backend.get("ttl:key").await.is_some());

        // Wait for expiration
        tokio::time::sleep(tokio::time::Duration::from_secs(2)).await;

        // Clear local cache to test Redis expiration
        {
            let mut local = backend.local_cache.write().await;
            local.delete("ttl:key");
        }

        // Should be gone from Redis
        assert!(backend.get("ttl:key").await.is_none());
    }

    #[test]
    fn test_parse_invalidation_message() {
        assert_eq!(
            parse_invalidation_message("key:SlimDomain:p:Eprefix123"),
            Some(("key", "SlimDomain:p:Eprefix123"))
        );
        assert_eq!(
            parse_invalidation_message("pattern:SlimDomain:*"),
            Some(("pattern", "SlimDomain:*"))
        );
        assert_eq!(parse_invalidation_message("invalid"), None);
    }
}
