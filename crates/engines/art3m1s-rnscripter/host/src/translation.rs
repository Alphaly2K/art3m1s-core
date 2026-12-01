// SPDX-License-Identifier: MPL-2.0

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

const MAX_REQUEST_BYTES: usize = 65_536;
const MAX_QUEUED_REQUESTS: usize = 64;
const MAX_RECENT_REQUESTS: usize = 4096;
const MAX_RETAINED_BYTES: usize = 4 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Translation {
    enabled: bool,
    cache: HashMap<String, String>,
    pending: VecDeque<Arc<str>>,
    recent: VecDeque<Arc<str>>,
    seen: HashSet<Arc<str>>,
    retained_bytes: usize,
}

impl Translation {
    pub(super) fn lookup(&mut self, source: &str) -> Option<String> {
        if let Some(replacement) = self.cache.get(source) {
            return (!replacement.trim().is_empty()).then(|| replacement.clone());
        }
        if !self.enabled
            || source.trim().is_empty()
            || source.len() > MAX_REQUEST_BYTES
            || self.pending.len() >= MAX_QUEUED_REQUESTS
            || self.seen.contains(source)
        {
            return None;
        }
        while self.seen.len() >= MAX_RECENT_REQUESTS
            || self.retained_bytes + source.len() > MAX_RETAINED_BYTES
        {
            let oldest = self.recent.pop_front()?;
            self.forget(&oldest);
        }
        let source: Arc<str> = source.into();
        self.retained_bytes += source.len();
        self.seen.insert(Arc::clone(&source));
        self.pending.push_back(source);
        None
    }

    pub(super) fn replace_cache(&mut self, values: HashMap<String, String>) {
        self.cache = values;
        self.pending.retain(|source| {
            if self.cache.contains_key(source.as_ref()) {
                self.recent.push_back(Arc::clone(source));
                false
            } else {
                true
            }
        });
    }

    pub(super) fn set_enabled(&mut self, enabled: bool) -> bool {
        if self.enabled == enabled {
            return false;
        }
        self.enabled = enabled;
        if !enabled {
            self.pending.clear();
            self.recent.clear();
            self.seen.clear();
            self.retained_bytes = 0;
        }
        true
    }

    pub(super) fn take(&mut self, capacity: usize) -> Result<Option<Arc<str>>, String> {
        let Some(request) = self.pending.front() else {
            return Ok(None);
        };
        if request.len() > capacity {
            return Err("translation request buffer is too small".into());
        }
        let request = self.pending.pop_front().unwrap();
        self.recent.push_back(Arc::clone(&request));
        Ok(Some(request))
    }

    fn forget(&mut self, source: &str) {
        self.seen.remove(source);
        self.retained_bytes -= source.len();
    }
}

#[cfg(test)]
mod tests {
    use super::Translation;

    #[test]
    fn restarting_online_translation_allows_a_new_request_for_the_same_text() {
        let mut state = Translation::default();
        state.set_enabled(true);
        assert_eq!(state.lookup("source"), None);
        assert_eq!(state.take(32).unwrap().as_deref(), Some("source"));
        assert_eq!(state.lookup("source"), None);
        assert_eq!(state.take(32).unwrap(), None);

        state.set_enabled(false);
        state.set_enabled(true);
        assert_eq!(state.lookup("source"), None);
        assert_eq!(state.take(32).unwrap().as_deref(), Some("source"));
    }
}
