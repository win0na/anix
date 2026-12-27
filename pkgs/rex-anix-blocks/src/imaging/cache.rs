//! Small byte-bounded LRU maps for the imaging worker caches.
//!
//! The worker is a single thread, so these are plain maps with access ticks.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;

use super::decode::{FileIdentity, Prepared};
use super::render::RenderKey;
use super::{GraphicRenderMode, GraphicRendered, Rendered};

/// Identity of a decoded source independent of its path: a local open-file
/// identity or caller-keyed bytes (key carries remote version uniqueness).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SourceKey {
    Local(FileIdentity),
    Bytes { key: String, len: usize },
}

/// Cache identity of one rendered graphic: source, pixel box and render mode.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct GraphicCacheKey {
    pub(crate) source: SourceKey,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) mode: GraphicRenderMode,
}

pub(crate) struct ByteLru<K, V> {
    entries: HashMap<K, Entry<V>>,
    total: usize,
    cap: usize,
    tick: u64,
}

struct Entry<V> {
    value: V,
    size: usize,
    used: u64,
}

impl<K, V> ByteLru<K, V>
where
    K: Eq + Hash + Clone,
{
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            entries: HashMap::new(),
            total: 0,
            cap,
            tick: 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn total(&self) -> usize {
        self.total
    }

    pub(crate) fn get(&mut self, key: &K) -> Option<&V> {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let entry = self.entries.get_mut(key)?;
        entry.used = tick;
        Some(&entry.value)
    }

    pub(crate) fn insert(&mut self, key: K, value: V, size: usize) -> bool {
        if size > self.cap {
            return false;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.total -= old.size;
        }
        while self.total.saturating_add(size) > self.cap {
            let Some(victim) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(old) = self.entries.remove(&victim) {
                self.total -= old.size;
            }
        }
        if self.total.saturating_add(size) > self.cap {
            return false;
        }
        self.tick = self.tick.wrapping_add(1);
        self.total += size;
        self.entries.insert(
            key,
            Entry {
                value,
                size,
                used: self.tick,
            },
        );
        true
    }

    #[cfg(test)]
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.total = 0;
    }
}

/// Worker-local set of caches. Owned by the single imaging worker thread.
pub(crate) struct Caches {
    pub(crate) sources: ByteLru<FileIdentity, Arc<Vec<u8>>>,
    pub(crate) prepared: ByteLru<SourceKey, Arc<Prepared>>,
    pub(crate) rendered: ByteLru<RenderKey, Arc<Rendered>>,
    pub(crate) graphics: ByteLru<GraphicCacheKey, Arc<GraphicRendered>>,
}

impl Caches {
    pub(crate) fn new() -> Self {
        Self {
            sources: ByteLru::new(super::CACHE_SOURCE_BYTES),
            prepared: ByteLru::new(super::CACHE_PREPARED_BYTES),
            rendered: ByteLru::new(super::CACHE_RENDERED_BYTES),
            graphics: ByteLru::new(super::CACHE_GRAPHIC_BYTES),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lru_evicts_least_recently_used_and_respects_budget() {
        let mut lru: ByteLru<&'static str, u32> = ByteLru::new(10);
        assert!(lru.insert("a", 1, 4));
        assert!(lru.insert("b", 2, 4));
        assert_eq!(lru.total(), 8);
        assert_eq!(lru.get(&"a"), Some(&1));
        // "b" is now the least recently used entry.
        assert!(lru.insert("c", 3, 4));
        assert_eq!(lru.get(&"a"), Some(&1));
        assert_eq!(lru.get(&"b"), None);
        assert_eq!(lru.get(&"c"), Some(&3));
        assert_eq!(lru.total(), 8);
        // Replacing a key keeps the total accurate.
        assert!(lru.insert("a", 9, 6));
        assert_eq!(lru.total(), 10);
        assert_eq!(lru.get(&"a"), Some(&9));
        // Oversized entries are refused without disturbing the cache.
        assert!(!lru.insert("big", 4, 11));
        assert_eq!(lru.total(), 10);
        assert_eq!(lru.get(&"big"), None);
        lru.clear();
        assert_eq!(lru.len(), 0);
        assert_eq!(lru.total(), 0);
    }
}
