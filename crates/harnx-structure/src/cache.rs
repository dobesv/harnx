use super::Index;
use std::collections::VecDeque;
use std::sync::Arc;

const MAX_CACHE_BYTES: usize = 8 * 1024 * 1024;
const MAX_CACHE_ENTRIES: usize = 16;

#[derive(Default)]
pub struct IndexCache {
    entries: VecDeque<(String, Arc<Index>, usize)>,
    bytes: usize,
}

impl IndexCache {
    pub fn get(&mut self, key: &str) -> Option<Arc<Index>> {
        let position = self.entries.iter().position(|(k, _, _)| k == key)?;
        let item = self.entries.remove(position)?;
        let index = item.1.clone();
        self.entries.push_back(item);
        Some(index)
    }

    /// Keep `index` for later reads of the same source. An index cut short by
    /// the time budget is not kept: whether it is partial depends on how busy
    /// the machine was, and the next read may get all of it.
    pub fn insert(&mut self, index: Arc<Index>) {
        if index.timed_out {
            return;
        }
        // Concurrent cold requests may independently parse the same snapshot.
        if self.get(&index.snapshot).is_some() {
            return;
        }
        let strings = index
            .entries
            .iter()
            .map(|e| {
                e.id.capacity()
                    + e.name.capacity()
                    + e.qualified.capacity()
                    + e.signature.capacity()
            })
            .sum::<usize>();
        // The deque key is a separate String clone of the index's snapshot.
        let key_bytes = index.snapshot.len();
        let size = strings
            + key_bytes
            + index.entries.capacity() * std::mem::size_of::<super::Entry>()
            + index.notes.capacity() * std::mem::size_of::<String>()
            + index.notes.iter().map(String::capacity).sum::<usize>()
            + index.snapshot.capacity()
            + std::mem::size_of::<Index>();
        if size > MAX_CACHE_BYTES {
            return;
        }
        while self.bytes + size > MAX_CACHE_BYTES || self.entries.len() >= MAX_CACHE_ENTRIES {
            if let Some((_, _, size)) = self.entries.pop_front() {
                self.bytes -= size;
            }
        }
        self.bytes += size;
        self.entries
            .push_back((index.snapshot.clone(), index, size));
    }
}
