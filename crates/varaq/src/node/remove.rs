use super::{DATA_BYTES, Node, SLOT_BYTES};
impl Node {
    pub fn remove_slot(&mut self, i: usize) -> bool {
        let n = self.len();
        if i >= n {
            return false;
        }
        let s = self.slot(i);
        self.space_used -= s.key_len + s.payload_len;
        for j in i..n - 1 {
            let next = self.slot(j + 1);
            self.set_slot(j, next);
        }
        self.count -= 1;
        self.make_hints();
        true
    }
    /// Removes the slots `from..to` at once: one move of the slots after them and one pass over
    /// the hints, where removing them one by one with `remove_slot` takes a move and a pass
    /// each. Their bytes stay in the heap until the node is compacted, as with `remove_slot`.
    pub fn remove_range(&mut self, from: usize, to: usize) -> bool {
        let n = self.len();
        if from >= to || to > n {
            return false;
        }
        for i in from..to {
            let s = self.slot(i);
            self.space_used -= s.key_len + s.payload_len;
        }
        self.data.copy_within(to * SLOT_BYTES..n * SLOT_BYTES, from * SLOT_BYTES);
        self.count -= (to - from) as u16;
        self.make_hints();
        true
    }
    pub fn remove(&mut self, key: &[u8]) -> bool {
        match self.lower_bound(key) {
            (i, true) => self.remove_slot(i),
            (_, false) => false,
        }
    }
    #[must_use]
    pub fn free_space_after_compaction(&self) -> usize {
        DATA_BYTES.saturating_sub(self.len() * SLOT_BYTES).saturating_sub(self.space_used as usize)
    }
    #[must_use]
    pub fn is_under_full(&self) -> bool {
        self.free_space_after_compaction() >= Self::UNDER_FULL
    }
    pub const UNDER_FULL: usize = DATA_BYTES * 3 / 5;
}
