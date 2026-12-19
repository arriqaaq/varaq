use super::{DATA_BYTES, Node, PageKind, SLOT_BYTES};
#[derive(Clone, Debug)]
pub struct Split {
    pub separator: Vec<u8>,
}
impl Node {
    pub fn compact(&mut self) -> usize {
        let before = self.free_space();
        let mut fresh = Self::empty(self.kind, self.lower_fence(), self.upper_fence());
        fresh.upper = self.upper;
        fresh.right = self.right;
        fresh.gsn = self.gsn;
        let prefix = self.prefix();
        for i in 0..self.len() {
            if !fresh.insert_parts(prefix, self.key_at(i), self.payload_at(i), self.flags_at(i)) {
                return 0;
            }
        }
        *self = fresh;
        self.free_space().saturating_sub(before)
    }
    #[must_use]
    pub fn split_into(&self, left: &mut Self, right: &mut Self) -> Option<Split> {
        self.split_for(None, left, right)
    }
    #[must_use]
    pub fn split_for(
        &self,
        key: Option<&[u8]>,
        left: &mut Self,
        right: &mut Self,
    ) -> Option<Split> {
        self.choose_split_point(key, |at| self.split_at(at, left, right))
    }
    fn choose_split_point<R>(
        &self,
        key: Option<&[u8]>,
        mut try_at: impl FnMut(usize) -> Option<R>,
    ) -> Option<R> {
        if self.len() < 2 || self.kind == PageKind::Value as u8 {
            return None;
        }
        let last = self.len() - 1;
        let balanced = || {
            let mut sizes = [0_u32; crate::node::DATA_BYTES / SLOT_BYTES];
            let n = self.len().min(sizes.len());
            for (i, size) in sizes.iter_mut().enumerate().take(n) {
                let bytes = self.key_at(i).len() + self.payload_at(i).len() + SLOT_BYTES;
                *size = u32::try_from(bytes).unwrap_or(u32::MAX).min(65_536);
            }
            debug_assert!(
                n >= 2 && n == self.len(),
                "a balanced split of {n} of {} entries",
                self.len()
            );
            crate::calc::balanced_split_point(&sizes[..n])
        };
        let skewed = match key.map(|k| self.lower_bound(k)) {
            Some((i, false)) if i >= self.len() => Some(last),
            Some((0, false)) => Some(1),
            _ => None,
        };
        let forced = None;
        for at in
            forced.into_iter().chain(skewed).chain(core::iter::once_with(balanced)).chain(Some(1))
        {
            if let Some(found) = try_at(at) {
                return Some(found);
            }
        }
        None
    }
    fn split_at(&self, at: usize, left: &mut Self, right: &mut Self) -> Option<Split> {
        let prefix = self.prefix();
        let mut separator = Vec::with_capacity(prefix.len() + self.key_at(at - 1).len());
        separator.extend_from_slice(prefix);
        separator.extend_from_slice(self.key_at(at - 1));
        left.reset_empty(self.kind, self.lower_fence(), Some(&separator));
        right.reset_empty(self.kind, Some(&separator), self.upper_fence());
        let boundary = if self.is_leaf() { at } else { at - 1 };
        for i in 0..boundary {
            if !left.insert_parts(prefix, self.key_at(i), self.payload_at(i), self.flags_at(i)) {
                return None;
            }
        }
        for i in at..self.len() {
            if !right.insert_parts(prefix, self.key_at(i), self.payload_at(i), self.flags_at(i)) {
                return None;
            }
        }
        if !self.is_leaf() {
            let raw: [u8; 8] = self.payload_at(at - 1).try_into().ok()?;
            left.set_upper(u64::from_le_bytes(raw));
            right.set_upper(self.upper());
        }
        Some(Split { separator })
    }
    #[must_use]
    pub fn split_separator(&self, key: Option<&[u8]>) -> Option<Split> {
        self.choose_split_point(key, |at| self.separator_if_fits(at))
    }
    fn separator_if_fits(&self, at: usize) -> Option<Split> {
        let prefix = self.prefix();
        let mut separator = Vec::with_capacity(prefix.len() + self.key_at(at - 1).len());
        separator.extend_from_slice(prefix);
        separator.extend_from_slice(self.key_at(at - 1));
        let lower = self.lower_fence();
        let upper = self.upper_fence();
        let left_prefix = super::fences_share(lower, Some(&separator));
        let right_prefix = super::fences_share(Some(&separator), upper);
        let boundary = if self.is_leaf() { at } else { at - 1 };
        let mut left_bytes = fence_bytes(lower) + separator.len();
        if left_bytes > DATA_BYTES {
            return None;
        }
        for i in 0..boundary {
            let full_key = prefix.len() + self.key_at(i).len();
            left_bytes +=
                SLOT_BYTES + full_key.checked_sub(left_prefix)? + self.payload_at(i).len();
            if left_bytes > DATA_BYTES {
                return None;
            }
        }
        let mut right_bytes = separator.len() + fence_bytes(upper);
        if right_bytes > DATA_BYTES {
            return None;
        }
        for i in at..self.len() {
            let full_key = prefix.len() + self.key_at(i).len();
            right_bytes +=
                SLOT_BYTES + full_key.checked_sub(right_prefix)? + self.payload_at(i).len();
            if right_bytes > DATA_BYTES {
                return None;
            }
        }
        if !self.is_leaf() && self.payload_at(at - 1).len() != 8 {
            return None;
        }
        Some(Split { separator })
    }
}
impl Node {
    #[must_use]
    pub fn merge_space_upper_bound(&self, right: &Self) -> usize {
        let merged = super::fences_share(self.lower_fence(), right.upper_fence());
        let left_grow = (self.prefix_len as usize).saturating_sub(merged) * self.len();
        let right_grow = (right.prefix_len as usize).saturating_sub(merged) * right.len();
        self.space_used as usize
            + right.space_used as usize
            + (self.len() + right.len()) * SLOT_BYTES
            + left_grow
            + right_grow
    }
    #[must_use]
    pub fn is_left_of(&self, right: &Self) -> bool {
        self.upper_fence().is_some_and(|upper| right.lower_fence() == Some(upper))
    }
    #[must_use]
    pub fn merge_into(&self, right: &mut Self, separator: Option<&[u8]>) -> bool {
        if self.kind != right.kind || self.kind == PageKind::Value as u8 || !self.is_left_of(right)
        {
            return false;
        }
        if self.merge_space_upper_bound(right) > DATA_BYTES {
            return false;
        }
        let upper = right.upper();
        let mut merged = Self::empty(self.kind, self.lower_fence(), right.upper_fence());
        if !self.is_leaf() {
            let Some(sep) = separator else { return false };
            if !merged.insert(sep, &self.upper().to_le_bytes()) {
                return false;
            }
        }
        for side in [self, &*right] {
            for i in 0..side.len() {
                let (key, payload) = (side.key_at(i), side.payload_at(i));
                if !merged.insert_parts(side.prefix(), key, payload, side.flags_at(i)) {
                    return false;
                }
            }
        }
        merged.set_upper(upper);
        merged.set_right(right.right());
        *right = merged;
        true
    }
    #[must_use]
    pub fn redistribute_two(
        &self,
        right: &Self,
        key: &[u8],
        value: &[u8],
        out_left: &mut Self,
        out_right: &mut Self,
    ) -> Option<Vec<u8>> {
        if !self.is_leaf() || !right.is_leaf() || !self.is_left_of(right) {
            return None;
        }
        let n_left = self.len();
        let n_right = right.len();
        let total = n_left + n_right;
        if total < 2 {
            return None;
        }
        let incoming_bytes = key.len().saturating_add(value.len()).saturating_add(SLOT_BYTES);
        if incoming_bytes <= DATA_BYTES / 4 {
            let combined_free =
                self.free_space_after_compaction() + right.free_space_after_compaction();
            if combined_free + 256 < incoming_bytes + (DATA_BYTES * 2) / 3 {
                return None;
            }
        }
        let lp = self.prefix();
        let rp = right.prefix();
        let entry_bytes = |idx: usize| -> usize {
            if idx < n_left {
                lp.len() + self.key_at(idx).len() + self.payload_at(idx).len() + SLOT_BYTES
            } else {
                let r = idx - n_left;
                rp.len() + right.key_at(r).len() + right.payload_at(r).len() + SLOT_BYTES
            }
        };
        let mut total_bytes: usize = 0;
        for idx in 0..total {
            total_bytes += entry_bytes(idx);
        }
        let target = usize::midpoint(total_bytes, incoming_bytes);
        let mut prefix_sum: usize = 0;
        let mut best_cut = 1;
        let mut best_diff = usize::MAX;
        for cut in 1..total {
            prefix_sum += entry_bytes(cut - 1);
            let (cp, cs) = if cut - 1 < n_left {
                (lp, self.key_at(cut - 1))
            } else {
                (rp, right.key_at(cut - 1 - n_left))
            };
            let left_load = if compare_parts(cp, cs, key) == core::cmp::Ordering::Less {
                prefix_sum
            } else {
                prefix_sum + incoming_bytes
            };
            let diff = left_load.abs_diff(target);
            if diff < best_diff {
                best_diff = diff;
                best_cut = cut;
            }
        }
        let mut candidates = [0_usize; 3];
        let mut cand_len = 0;
        let mut push_cand = |c: usize| {
            if c >= 1 && c < total && c != n_left && !candidates[..cand_len].contains(&c) {
                candidates[cand_len] = c;
                cand_len += 1;
            }
        };
        push_cand(best_cut);
        if best_cut > 1 {
            push_cand(best_cut - 1);
        }
        if best_cut + 1 < total {
            push_cand(best_cut + 1);
        }
        for &cut in &candidates[..cand_len] {
            let new_sep = full_key_of(self, right, cut - 1);
            if new_sep.is_empty()
                || fence_bytes(self.lower_fence()) + new_sep.len() > DATA_BYTES
                || new_sep.len() + fence_bytes(right.upper_fence()) > DATA_BYTES
            {
                continue;
            }
            out_left.reset_empty(PageKind::Leaf as u8, self.lower_fence(), Some(&new_sep));
            out_right.reset_empty(PageKind::Leaf as u8, Some(&new_sep), right.upper_fence());
            let mut ok = true;
            for idx in 0..cut {
                if !copy_combined_entry(self, right, idx, out_left) {
                    ok = false;
                    break;
                }
            }
            if !ok {
                continue;
            }
            for idx in cut..total {
                if !copy_combined_entry(self, right, idx, out_right) {
                    ok = false;
                    break;
                }
            }
            if !ok {
                continue;
            }
            let fits_incoming = if key <= new_sep.as_slice() {
                out_left.has_room_for(key, value)
            } else {
                out_right.has_room_for(key, value)
            };
            let slack_ok = if incoming_bytes <= DATA_BYTES / 4 {
                let min_slack = DATA_BYTES / 3;
                let (left_free, right_free) = if key <= new_sep.as_slice() {
                    (out_left.free_space().saturating_sub(incoming_bytes), out_right.free_space())
                } else {
                    (out_left.free_space(), out_right.free_space().saturating_sub(incoming_bytes))
                };
                left_free >= min_slack && right_free >= min_slack
            } else {
                true
            };
            if fits_incoming && slack_ok {
                return Some(new_sep);
            }
        }
        None
    }
    #[must_use]
    pub fn split_two_to_three(
        &self,
        right: &Self,
        out_left: &mut Self,
        out_mid: &mut Self,
        out_right: &mut Self,
    ) -> Option<(Vec<u8>, Vec<u8>)> {
        if !self.is_leaf() || !right.is_leaf() || !self.is_left_of(right) {
            return None;
        }
        let n_left = self.len();
        let total = n_left + right.len();
        if total < 3 {
            return None;
        }
        let lp = self.prefix();
        let rp = right.prefix();
        let entry_bytes = |idx: usize| -> usize {
            if idx < n_left {
                lp.len() + self.key_at(idx).len() + self.payload_at(idx).len() + SLOT_BYTES
            } else {
                let r = idx - n_left;
                rp.len() + right.key_at(r).len() + right.payload_at(r).len() + SLOT_BYTES
            }
        };
        let mut total_bytes: usize = 0;
        for idx in 0..total {
            total_bytes += entry_bytes(idx);
        }
        let t1 = total_bytes / 3;
        let t2 = (total_bytes * 2) / 3;
        let mut acc: usize = 0;
        let mut c1 = 1;
        let mut best1 = usize::MAX;
        for cut in 1..=(total - 2) {
            acc += entry_bytes(cut - 1);
            let d = acc.abs_diff(t1);
            if d < best1 {
                best1 = d;
                c1 = cut;
            }
        }
        let mut acc2: usize = 0;
        for idx in 0..c1 {
            acc2 += entry_bytes(idx);
        }
        let mut c2 = c1 + 1;
        let mut best2 = usize::MAX;
        for cut in (c1 + 1)..total {
            acc2 += entry_bytes(cut - 1);
            let d = acc2.abs_diff(t2);
            if d < best2 {
                best2 = d;
                c2 = cut;
            }
        }
        let sep1 = full_key_of(self, right, c1 - 1);
        let sep2 = full_key_of(self, right, c2 - 1);
        if sep1.is_empty()
            || sep2.is_empty()
            || fence_bytes(self.lower_fence()) + sep1.len() > DATA_BYTES
            || sep1.len() + sep2.len() > DATA_BYTES
            || sep2.len() + fence_bytes(right.upper_fence()) > DATA_BYTES
        {
            return None;
        }
        out_left.reset_empty(PageKind::Leaf as u8, self.lower_fence(), Some(&sep1));
        out_mid.reset_empty(PageKind::Leaf as u8, Some(&sep1), Some(&sep2));
        out_right.reset_empty(PageKind::Leaf as u8, Some(&sep2), right.upper_fence());
        for idx in 0..c1 {
            if !copy_combined_entry(self, right, idx, out_left) {
                return None;
            }
        }
        for idx in c1..c2 {
            if !copy_combined_entry(self, right, idx, out_mid) {
                return None;
            }
        }
        for idx in c2..total {
            if !copy_combined_entry(self, right, idx, out_right) {
                return None;
            }
        }
        Some((sep1, sep2))
    }
}
fn compare_parts(prefix: &[u8], suffix: &[u8], other: &[u8]) -> core::cmp::Ordering {
    let p_cmp = prefix.len().min(other.len());
    match prefix[..p_cmp].cmp(&other[..p_cmp]) {
        core::cmp::Ordering::Equal => {
            if other.len() < prefix.len() {
                core::cmp::Ordering::Greater
            } else {
                suffix.cmp(&other[prefix.len()..])
            }
        }
        ord => ord,
    }
}
fn full_key_of(left: &Node, right: &Node, idx: usize) -> Vec<u8> {
    let (prefix, suffix) = if idx < left.len() {
        (left.prefix(), left.key_at(idx))
    } else {
        (right.prefix(), right.key_at(idx - left.len()))
    };
    let mut out = Vec::with_capacity(prefix.len() + suffix.len());
    out.extend_from_slice(prefix);
    out.extend_from_slice(suffix);
    out
}
fn copy_combined_entry(left: &Node, right: &Node, idx: usize, dst: &mut Node) -> bool {
    if idx < left.len() {
        dst.insert_parts(left.prefix(), left.key_at(idx), left.payload_at(idx), left.flags_at(idx))
    } else {
        let r = idx - left.len();
        dst.insert_parts(right.prefix(), right.key_at(r), right.payload_at(r), right.flags_at(r))
    }
}
fn fence_bytes(fence: Option<&[u8]>) -> usize {
    fence.map_or(0, <[u8]>::len)
}
