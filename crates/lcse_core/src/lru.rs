//! 严格字节级 LRU 缓存（保 iPhone 8P 3GB RAM 防 OOM 红线）。
//!
//! 任意时刻保证 `current_bytes() <= max_bytes()`：
//! - 纹理 LRU 缓存硬上限：128 MiB (`TEXTURE_LRU_MAX_BYTES`)
//! - SE 音效缓存硬上限：16 MiB (`SE_LRU_MAX_BYTES`)

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

/// 纹理 LRU 缓存硬上限（128 MiB）。
pub const TEXTURE_LRU_MAX_BYTES: usize = 128 * 1024 * 1024;
/// SE 音效缓存硬上限（16 MiB）。
pub const SE_LRU_MAX_BYTES: usize = 16 * 1024 * 1024;

/// 可计量字节占用的缓存值。
pub trait ByteSized {
    /// 返回该对象占用的堆内存字节数。
    fn byte_size(&self) -> usize;
}

struct CacheEntry<V> {
    value: V,
    bytes: usize,
    /// 最新访问时间戳序号，用于惰性淘汰队头过时记录。
    generation: u64,
}

/// 严格按字节预算淘汰的 LRU 缓存。
pub struct ByteLruCache<K, V> {
    max_bytes: usize,
    current_bytes: usize,
    tick: u64,
    map: HashMap<K, CacheEntry<V>>,
    /// (key, generation) 访问队列，队头为最旧记录。
    order: VecDeque<(K, u64)>,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl<K, V> ByteLruCache<K, V>
where
    K: Eq + Hash + Clone,
    V: ByteSized,
{
    /// 创建指定字节上限的 LRU 缓存。
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            current_bytes: 0,
            tick: 0,
            map: HashMap::new(),
            order: VecDeque::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    /// 缓存允许的最大字节数。
    #[inline]
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// 当前已缓存的总字节数（恒满足 `<= max_bytes()`）。
    #[inline]
    pub fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    /// 当前条目数。
    #[inline]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// 是否为空。
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// 统计信息：(命中次数, 未命中次数, 驱逐次数)。
    #[inline]
    pub fn stats(&self) -> (u64, u64, u64) {
        (self.hits, self.misses, self.evictions)
    }

    /// 查询条目并刷新其 LRU 热度。
    pub fn get(&mut self, key: &K) -> Option<&V> {
        if let Some(entry) = self.map.get_mut(key) {
            self.tick = self.tick.wrapping_add(1);
            entry.generation = self.tick;
            self.order.push_back((key.clone(), self.tick));
            self.hits += 1;
            self.compact_order_if_needed();
            // 重新借用不可变引用返回
            self.map.get(key).map(|e| &e.value)
        } else {
            self.misses += 1;
            None
        }
    }

    /// 只读查询，不改变 LRU 热度（适合调试与断言）。
    pub fn peek(&self, key: &K) -> Option<&V> {
        self.map.get(key).map(|e| &e.value)
    }

    /// 插入或覆盖条目，并严格驱逐最久未用项直到总占用不超过 `max_bytes`。
    ///
    /// 若单条对象的 `byte_size() > max_bytes`，则拒绝缓存并返回 `false`（仍保证红线不被突破）。
    pub fn insert(&mut self, key: K, value: V) -> bool {
        let bytes = value.byte_size();
        if bytes > self.max_bytes {
            // 清除可能存在的旧值，避免残留过时数据
            self.remove(&key);
            return false;
        }

        // 若已存在旧 key，先扣除旧字节数
        if let Some(old) = self.map.remove(&key) {
            self.current_bytes = self.current_bytes.saturating_sub(old.bytes);
        }

        // 先腾出足够空间
        while self.current_bytes + bytes > self.max_bytes {
            if !self.evict_one() {
                break;
            }
        }

        self.tick = self.tick.wrapping_add(1);
        let gen_id = self.tick;
        self.map.insert(
            key.clone(),
            CacheEntry {
                value,
                bytes,
                generation: gen_id,
            },
        );
        self.order.push_back((key, gen_id));
        self.current_bytes += bytes;
        self.compact_order_if_needed();
        true
    }

    /// 移除指定键。
    pub fn remove(&mut self, key: &K) -> Option<V> {
        if let Some(old) = self.map.remove(key) {
            self.current_bytes = self.current_bytes.saturating_sub(old.bytes);
            Some(old.value)
        } else {
            None
        }
    }

    /// 清空全部缓存并归零占用（用于场景切换或语音释放）。
    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.current_bytes = 0;
    }

    /// 响应低内存告警，驱逐最久未用项直至缓存字节占用不超过 `target_bytes`。
    pub fn trim_to_bytes(&mut self, target_bytes: usize) -> usize {
        let limit = target_bytes.min(self.max_bytes);
        while self.current_bytes > limit {
            if !self.evict_one() {
                break;
            }
        }
        self.current_bytes
    }

    /// 驱逐一条当前最久未用的有效条目。
    fn evict_one(&mut self) -> bool {
        while let Some((key, gen_id)) = self.order.pop_front() {
            let is_live = self
                .map
                .get(&key)
                .is_some_and(|entry| entry.generation == gen_id);
            if is_live {
                if let Some(removed) = self.map.remove(&key) {
                    self.current_bytes = self.current_bytes.saturating_sub(removed.bytes);
                    self.evictions += 1;
                    return true;
                }
            }
        }
        false
    }

    /// 防止访问队列中堆积过多失效历史节点。
    fn compact_order_if_needed(&mut self) {
        let limit = self.map.len().saturating_mul(4).max(64);
        if self.order.len() <= limit {
            return;
        }
        let mut live: Vec<(K, u64)> = self
            .map
            .iter()
            .map(|(k, e)| (k.clone(), e.generation))
            .collect();
        live.sort_by_key(|(_, g)| *g);
        self.order = live.into_iter().collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Blob(Vec<u8>);
    impl ByteSized for Blob {
        fn byte_size(&self) -> usize {
            self.0.len()
        }
    }

    #[test]
    fn byte_lru_enforces_hard_limit_and_evicts_oldest() {
        let mut cache = ByteLruCache::new(100);
        assert!(cache.insert("a".to_string(), Blob(vec![0; 40])));
        assert!(cache.insert("b".to_string(), Blob(vec![0; 40])));
        assert_eq!(cache.current_bytes(), 80);

        // 刷新 a 的热度，使 b 成为最久未用
        assert!(cache.get(&"a".to_string()).is_some());

        // 插入 50B 的 c -> 需要驱逐 b(40B)，剩余 a(40B)+c(50B)=90B <= 100B
        assert!(cache.insert("c".to_string(), Blob(vec![0; 50])));
        assert!(cache.current_bytes() <= 100);
        assert_eq!(cache.current_bytes(), 90);
        assert!(cache.peek(&"b".to_string()).is_none());
        assert!(cache.peek(&"a".to_string()).is_some());
        assert!(cache.peek(&"c".to_string()).is_some());

        // 超过总上限的单条对象拒绝缓存
        assert!(!cache.insert("huge".to_string(), Blob(vec![0; 101])));
        assert_eq!(cache.current_bytes(), 90);
    }
}
