#![allow(unsafe_code)]
use crate::latch::AnyBits;
pub const PAGE_SIZE: usize = 4096;
pub(crate) const HEADER_BYTES: usize = 48 + 4 * HINT_COUNT;
pub(crate) const HINT_COUNT: usize = 16;
pub const DATA_BYTES: usize = PAGE_SIZE - HEADER_BYTES;
pub const SEPARATE_ABOVE: usize = DATA_BYTES / 8;
pub const ENTRY_MOST: usize = (DATA_BYTES - 2 * SLOT_BYTES) / 4;
pub const KEY_MOST: usize = ENTRY_MOST - blob::PAYLOAD_MOST;
#[inline]
pub const fn admit_key(len: usize) -> Result<(), crate::Error> {
    if len > KEY_MOST { Err(crate::Error::KeyTooLarge { len, most: KEY_MOST }) } else { Ok(()) }
}
const _: () = assert!(2 * KEY_MOST + 2 * (ENTRY_MOST + SLOT_BYTES) <= DATA_BYTES);
const _: () = assert!(KEY_MOST + 8 <= ENTRY_MOST);
const _: () = assert!(KEY_MOST + separated::PAYLOAD_MOST <= ENTRY_MOST);
const _: () = assert!(KEY_MOST <= u16::MAX as usize);
#[must_use]
pub fn separates(line: usize, key_len: usize, value_len: usize) -> bool {
    let Some(pair) = key_len.checked_add(value_len) else {
        return false;
    };
    let Some(entry) = pair.checked_add(SLOT_BYTES) else {
        return false;
    };
    let by_line = entry > line && value_len >= line / 2;
    let by_bound = pair > ENTRY_MOST && key_len <= KEY_MOST;
    (by_line || by_bound) && entry <= DATA_BYTES
}
pub const SLOT_BYTES: usize = 12;
#[must_use]
pub fn kept_inline(line: usize, key_len: usize, value_len: usize) -> bool {
    key_len.checked_add(value_len).is_some_and(|pair| {
        pair <= ENTRY_MOST
            && pair
                .checked_add(SLOT_BYTES)
                .is_some_and(|entry| entry <= line && entry <= DATA_BYTES)
    })
}
pub mod offsets {
    pub const CHECKSUM: usize = 0;
    pub const COUNT: usize = 4;
    pub const SPACE_USED: usize = 6;
    #[allow(dead_code)]
    pub const DATA_OFFSET: usize = 8;
    pub const PREFIX_LEN: usize = 10;
    pub const KIND: usize = 12;
    #[allow(dead_code)]
    pub const PADDING: usize = 13;
    pub const LOWER_FENCE: usize = 16;
    pub const UPPER_FENCE: usize = 20;
    pub const UPPER: usize = 24;
    pub const RIGHT: usize = 32;
    pub const GSN: usize = 40;
    pub const HINTS: usize = 48;
    pub const DATA: usize = super::HEADER_BYTES;
}
pub mod slot_layout {
    pub const OFFSET: (usize, usize) = (0, 2);
    pub const KEY_LEN: (usize, usize) = (2, 2);
    pub const PAYLOAD_LEN: (usize, usize) = (4, 2);
    pub const FLAGS: (usize, usize) = (6, 2);
    pub const HEAD: (usize, usize) = (8, 4);
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PageKind {
    Inner = 0,
    Leaf = 1,
    Value = 2,
    Blob = 3,
}
pub mod flags {
    pub const SEPARATED: u16 = 1;
    pub const BLOB: u16 = 2;
    pub const DEFINED: u16 = SEPARATED | BLOB;
    pub const OUT_OF_LINE: u16 = SEPARATED | BLOB;
}
pub mod separated {
    pub const REFERENCE_BYTES: usize = 8;
    pub const LOCAL_MOST: usize = 11;
    pub const PAYLOAD_MOST: usize = REFERENCE_BYTES + LOCAL_MOST;
    #[must_use]
    pub const fn well_formed_len(len: usize) -> bool {
        len >= REFERENCE_BYTES && len <= PAYLOAD_MOST
    }
    #[must_use]
    pub const fn local_len(keep: usize, value_len: usize) -> usize {
        let most = if keep < LOCAL_MOST { keep } else { LOCAL_MOST };
        if most < value_len { most } else { value_len }
    }
    #[must_use]
    pub fn encode(page: u64, value: &[u8], keep: usize) -> ([u8; PAYLOAD_MOST], usize) {
        let mut out = [0_u8; PAYLOAD_MOST];
        let local = local_len(keep, value.len());
        out[..REFERENCE_BYTES].copy_from_slice(&page.to_le_bytes());
        out[REFERENCE_BYTES..REFERENCE_BYTES + local].copy_from_slice(&value[..local]);
        (out, REFERENCE_BYTES + local)
    }
    #[must_use]
    pub fn decode(payload: &[u8]) -> Option<(u64, &[u8])> {
        if !well_formed_len(payload.len()) {
            return None;
        }
        let (reference, local) = payload.split_at(REFERENCE_BYTES);
        let mut raw = [0_u8; REFERENCE_BYTES];
        raw.copy_from_slice(reference);
        Some((u64::from_le_bytes(raw), local))
    }
}
pub mod blob {
    use super::DATA_BYTES;
    pub const REFERENCE_BYTES: usize = 24;
    pub const LOCAL_MOST: usize = super::separated::LOCAL_MOST;
    pub const PAYLOAD_MOST: usize = REFERENCE_BYTES + LOCAL_MOST;
    pub const PAGE_BYTES: usize = DATA_BYTES;
    #[must_use]
    pub const fn well_formed_len(len: usize) -> bool {
        len >= REFERENCE_BYTES && len <= PAYLOAD_MOST
    }
    pub const TOKEN_TAG: u8 = 3;
    pub const TOKEN_MOST: usize = 1 + PAYLOAD_MOST;
    #[must_use]
    pub fn token(r: Ref, kept: &[u8]) -> ([u8; TOKEN_MOST], usize) {
        let mut out = [0_u8; TOKEN_MOST];
        out[0] = TOKEN_TAG;
        let (payload, n) = encode(r, kept, kept.len());
        out[1..=n].copy_from_slice(&payload[..n]);
        (out, n + 1)
    }
    #[must_use]
    pub fn of_token(stored: &[u8]) -> Option<(Ref, &[u8])> {
        match stored.split_first() {
            Some((&TOKEN_TAG, payload)) => decode(payload),
            _ => None,
        }
    }
    #[must_use]
    pub const fn needed(key_len: usize, value_len: usize) -> bool {
        match key_len.checked_add(value_len) {
            Some(n) => match n.checked_add(super::SLOT_BYTES) {
                Some(entry) => entry > DATA_BYTES,
                None => true,
            },
            None => true,
        }
    }
    pub fn write_page(out: &mut [u8; super::PAGE_SIZE], serial: u64, index: u64, bytes: &[u8]) {
        use super::{HEADER_BYTES, PAGE_SIZE, PageKind, offsets};
        assert!(bytes.len() <= DATA_BYTES && serial != 0, "a run page holds at most a data area");
        out[..HEADER_BYTES].fill(0);
        let put16 = |out: &mut [u8; PAGE_SIZE], at: usize, v: u16| {
            out[at..at + 2].copy_from_slice(&v.to_le_bytes());
        };
        put16(out, offsets::SPACE_USED, bytes.len() as u16);
        put16(out, offsets::DATA_OFFSET, HEADER_BYTES as u16);
        out[offsets::KIND] = PageKind::Blob as u8;
        out[offsets::UPPER..offsets::UPPER + 8].copy_from_slice(&serial.to_le_bytes());
        out[offsets::RIGHT..offsets::RIGHT + 8].copy_from_slice(&index.to_le_bytes());
        out[HEADER_BYTES..HEADER_BYTES + bytes.len()].copy_from_slice(bytes);
        out[HEADER_BYTES + bytes.len()..].fill(0);
    }
    #[must_use]
    pub const fn pages_for(rest: usize) -> u64 {
        let pages = rest.div_ceil(PAGE_BYTES);
        (if pages == 0 { 1 } else { pages }) as u64
    }
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Ref {
        pub first: u64,
        pub len: u64,
        pub serial: u64,
    }
    impl Ref {
        #[must_use]
        pub fn rest(&self, local: usize) -> usize {
            usize::try_from(self.len).unwrap_or(usize::MAX).saturating_sub(local)
        }
        #[must_use]
        pub fn span_from(&self, local: usize, page: crate::PageId) -> usize {
            let pages = pages_for(self.rest(local));
            let index = page.get().wrapping_sub(self.first);
            usize::try_from(pages.saturating_sub(index)).unwrap_or(usize::MAX).max(1)
        }
    }
    #[must_use]
    pub fn encode(r: Ref, value: &[u8], local: usize) -> ([u8; PAYLOAD_MOST], usize) {
        let mut out = [0_u8; PAYLOAD_MOST];
        out[..8].copy_from_slice(&r.first.to_le_bytes());
        out[8..16].copy_from_slice(&r.len.to_le_bytes());
        out[16..24].copy_from_slice(&r.serial.to_le_bytes());
        out[REFERENCE_BYTES..REFERENCE_BYTES + local].copy_from_slice(&value[..local]);
        (out, REFERENCE_BYTES + local)
    }
    #[must_use]
    pub fn decode(payload: &[u8]) -> Option<(Ref, &[u8])> {
        if !well_formed_len(payload.len()) {
            return None;
        }
        let word = |at: usize| {
            let mut raw = [0_u8; 8];
            raw.copy_from_slice(&payload[at..at + 8]);
            u64::from_le_bytes(raw)
        };
        let r = Ref { first: word(0), len: word(8), serial: word(16) };
        let local = &payload[REFERENCE_BYTES..];
        if r.first == 0 || r.serial == 0 || (local.len() as u64) > r.len {
            return None;
        }
        Some((r, local))
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct Fence {
    offset: u16,
    len: u16,
}
impl Fence {
    pub const UNBOUNDED: Self = Self { offset: 0, len: 0 };
}
#[must_use]
#[inline]
#[allow(clippy::option_option)]
pub fn fence_extent(offset: usize, len: usize, end: usize) -> Option<Option<(usize, usize)>> {
    if offset == 0 && len == 0 {
        Some(None)
    } else if offset >= HEADER_BYTES && offset.checked_add(len).is_some_and(|e| e <= end) {
        Some(Some((offset, len)))
    } else {
        None
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    pub offset: u16,
    pub key_len: u16,
    pub payload_len: u16,
    pub flags: u16,
    pub head: u32,
}
impl Slot {
    fn encode(self) -> [u8; SLOT_BYTES] {
        use slot_layout::{FLAGS, HEAD, KEY_LEN, OFFSET, PAYLOAD_LEN};
        let mut b = [0_u8; SLOT_BYTES];
        b[OFFSET.0..OFFSET.0 + OFFSET.1].copy_from_slice(&self.offset.to_le_bytes());
        b[KEY_LEN.0..KEY_LEN.0 + KEY_LEN.1].copy_from_slice(&self.key_len.to_le_bytes());
        b[PAYLOAD_LEN.0..PAYLOAD_LEN.0 + PAYLOAD_LEN.1]
            .copy_from_slice(&self.payload_len.to_le_bytes());
        b[FLAGS.0..FLAGS.0 + FLAGS.1].copy_from_slice(&self.flags.to_le_bytes());
        b[HEAD.0..HEAD.0 + HEAD.1].copy_from_slice(&self.head.to_le_bytes());
        b
    }
    fn decode(b: &[u8]) -> Self {
        use slot_layout::{FLAGS, HEAD, KEY_LEN, OFFSET, PAYLOAD_LEN};
        let u16_at = |at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
        Self {
            offset: u16_at(OFFSET.0),
            key_len: u16_at(KEY_LEN.0),
            payload_len: u16_at(PAYLOAD_LEN.0),
            flags: u16_at(FLAGS.0),
            head: u32::from_le_bytes([b[HEAD.0], b[HEAD.0 + 1], b[HEAD.0 + 2], b[HEAD.0 + 3]]),
        }
    }
}
fn shared_len(lower: &[u8], upper: &[u8]) -> usize {
    lower.iter().zip(upper.iter()).take_while(|(a, b)| a == b).count()
}
fn fences_share(lower: Option<&[u8]>, upper: Option<&[u8]>) -> usize {
    match (lower, upper) {
        (Some(lower), Some(upper)) => shared_len(lower, upper),
        _ => 0,
    }
}
#[must_use]
pub fn head_of(key: &[u8]) -> u32 {
    let mut h = [0_u8; 4];
    let n = key.len().min(4);
    h[..n].copy_from_slice(&key[..n]);
    u32::from_be_bytes(h)
}
fn head_of_parts(head: &[u8], tail: &[u8]) -> u32 {
    let mut h = [0_u8; 4];
    let from_head = head.len().min(4);
    h[..from_head].copy_from_slice(&head[..from_head]);
    if from_head < 4 {
        let from_tail = tail.len().min(4 - from_head);
        h[from_head..from_head + from_tail].copy_from_slice(&tail[..from_tail]);
    }
    u32::from_be_bytes(h)
}
fn cmp_parts(stored: &[u8], head: &[u8], tail: &[u8]) -> core::cmp::Ordering {
    let n = stored.len().min(head.len());
    match stored[..n].cmp(&head[..n]) {
        core::cmp::Ordering::Equal => {}
        other => return other,
    }
    if stored.len() <= head.len() {
        return stored.len().cmp(&(head.len() + tail.len()));
    }
    let rest = &stored[head.len()..];
    let m = rest.len().min(tail.len());
    match rest[..m].cmp(&tail[..m]) {
        core::cmp::Ordering::Equal => rest.len().cmp(&tail.len()),
        other => other,
    }
}
#[derive(Clone, Copy)]
#[repr(C)]
pub struct Node {
    checksum: u32,
    count: u16,
    space_used: u16,
    data_offset: u16,
    prefix_len: u16,
    kind: u8,
    _pad: [u8; 3],
    lower_fence: Fence,
    upper_fence: Fence,
    upper: u64,
    right: u64,
    gsn: u64,
    hints: [u32; HINT_COUNT],
    data: [u8; DATA_BYTES],
}
unsafe impl AnyBits for Node {}
const _: () = assert!(size_of::<Node>() == PAGE_SIZE, "a node is exactly one page");
impl Node {
    #[must_use]
    pub fn from_page_bytes(bytes: &[u8; PAGE_SIZE]) -> Self {
        unsafe { core::ptr::read_unaligned(bytes.as_ptr().cast::<Self>()) }
    }
    #[must_use]
    pub fn to_page_bytes(&self) -> [u8; PAGE_SIZE] {
        unsafe { core::ptr::read_unaligned(core::ptr::from_ref(self).cast::<[u8; PAGE_SIZE]>()) }
    }
    #[must_use]
    pub fn new(kind: PageKind, lower: Option<&[u8]>, upper: Option<&[u8]>) -> Self {
        Self::empty(kind as u8, lower, upper)
    }
    pub(crate) fn empty(kind: u8, lower: Option<&[u8]>, upper: Option<&[u8]>) -> Self {
        let mut node = Self {
            checksum: 0,
            count: 0,
            space_used: 0,
            data_offset: PAGE_SIZE as u16,
            prefix_len: 0,
            kind,
            _pad: [0; 3],
            lower_fence: Fence::default(),
            upper_fence: Fence::default(),
            upper: 0,
            right: 0,
            gsn: 0,
            hints: [0; HINT_COUNT],
            data: [0; DATA_BYTES],
        };
        node.lower_fence = node.store_fence(lower);
        node.upper_fence = node.store_fence(upper);
        node.prefix_len = fences_share(lower, upper) as u16;
        node
    }
    #[allow(clippy::used_underscore_binding)]
    pub(crate) fn reset_empty(&mut self, kind: u8, lower: Option<&[u8]>, upper: Option<&[u8]>) {
        self.checksum = 0;
        self.count = 0;
        self.space_used = 0;
        self.data_offset = PAGE_SIZE as u16;
        self.prefix_len = 0;
        self.kind = kind;
        self._pad = [0; 3];
        self.lower_fence = Fence::default();
        self.upper_fence = Fence::default();
        self.upper = 0;
        self.right = 0;
        self.gsn = 0;
        self.hints = [0; HINT_COUNT];
        self.lower_fence = self.store_fence(lower);
        self.upper_fence = self.store_fence(upper);
        self.prefix_len = fences_share(lower, upper) as u16;
    }
    #[must_use]
    pub fn blob_page(serial: u64, index: u64, bytes: &[u8]) -> Self {
        let mut page = [0_u8; PAGE_SIZE];
        blob::write_page(&mut page, serial, index, bytes);
        Self::from_page_bytes(&page)
    }
    #[must_use]
    pub fn blob_header(&self) -> (u64, u64, usize) {
        (self.upper, self.right, self.space_used as usize)
    }
    #[must_use]
    pub fn blob_bytes(&self) -> &[u8] {
        &self.data[..(self.space_used as usize).min(DATA_BYTES)]
    }
    #[must_use]
    pub fn kind(&self) -> u8 {
        self.kind
    }
    #[must_use]
    pub fn is_leaf(&self) -> bool {
        self.kind == PageKind::Leaf as u8
    }
    #[must_use]
    pub fn is_inner(&self) -> bool {
        self.kind == PageKind::Inner as u8
    }
    #[must_use]
    pub fn dirty_ranges(&self, before: (usize, usize), compacted: bool) -> [(usize, usize); 2] {
        let (before_len, before_data) = before;
        let slots_end = HEADER_BYTES + self.len().max(before_len) * SLOT_BYTES;
        let now = self.data_offset as usize;
        let heap = if compacted {
            (now.min(before_data), PAGE_SIZE)
        } else {
            (now.min(before_data), before_data.max(now))
        };
        [(0, slots_end.min(PAGE_SIZE)), heap]
    }
    #[must_use]
    pub fn extent(&self) -> (usize, usize) {
        (self.len(), self.data_offset as usize)
    }
    #[must_use]
    pub fn len(&self) -> usize {
        self.count as usize
    }
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
    #[must_use]
    pub fn prefix(&self) -> &[u8] {
        self.lower_fence().map_or(&[], |lower| &lower[..self.prefix_len as usize])
    }
    #[must_use]
    pub fn lower_fence(&self) -> Option<&[u8]> {
        self.fence(self.lower_fence)
    }
    #[must_use]
    pub fn upper_fence(&self) -> Option<&[u8]> {
        self.fence(self.upper_fence)
    }
    #[must_use]
    pub fn covers(&self, key: &[u8]) -> bool {
        let (lower, upper) = (self.lower_fence(), self.upper_fence());
        crate::calc::covers_by(
            lower.is_none(),
            lower.is_some_and(|lower| key > lower),
            upper.is_none(),
            upper.is_some_and(|upper| key <= upper),
        )
    }
    #[must_use]
    pub fn upper(&self) -> u64 {
        self.upper
    }
    pub fn set_upper(&mut self, child: u64) {
        self.upper = child;
    }
    #[must_use]
    pub fn right(&self) -> u64 {
        self.right
    }
    pub fn set_right(&mut self, next: u64) {
        self.right = next;
    }
    #[must_use]
    pub fn gsn(&self) -> u64 {
        self.gsn
    }
    pub fn set_gsn(&mut self, gsn: u64) {
        self.gsn = gsn;
    }
    #[must_use]
    pub fn is_well_formed(&self) -> bool {
        let count = self.count as usize;
        let data_offset = self.data_offset as usize;
        if HEADER_BYTES + count * SLOT_BYTES > data_offset || data_offset > PAGE_SIZE {
            return false;
        }
        if self.prefix_len > self.lower_fence.len {
            return false;
        }
        let within = |offset: u16, len: u16| {
            let o = offset as usize;
            o >= HEADER_BYTES && o + len as usize <= PAGE_SIZE
        };
        let fence = |f: Fence| fence_extent(f.offset as usize, f.len as usize, PAGE_SIZE).is_some();
        if !fence(self.lower_fence) || !fence(self.upper_fence) {
            return false;
        }
        if self.prefix_len as usize != fences_share(self.lower_fence(), self.upper_fence()) {
            return false;
        }
        let leaf = match self.kind {
            k if k == PageKind::Inner as u8 => false,
            k if k == PageKind::Leaf as u8 => true,
            k if k == PageKind::Value as u8 => {
                if self.lower_fence != Fence::UNBOUNDED
                    || self.upper_fence != Fence::UNBOUNDED
                    || self.prefix_len != 0
                    || self.upper != 0
                    || self.right != 0
                {
                    return false;
                }
                false
            }
            k if k == PageKind::Blob as u8 => {
                return count == 0
                    && self.lower_fence == Fence::UNBOUNDED
                    && self.upper_fence == Fence::UNBOUNDED
                    && self.prefix_len == 0
                    && self.upper != 0
                    && data_offset == HEADER_BYTES
                    && self.space_used as usize <= DATA_BYTES;
            }
            _ => return false,
        };
        (0..count).all(|i| {
            let slot = self.slot(i);
            if !within(slot.offset, slot.key_len.saturating_add(slot.payload_len)) {
                return false;
            }
            match slot.flags {
                0 => true,
                flags::SEPARATED
                    if leaf && separated::well_formed_len(slot.payload_len as usize) =>
                {
                    let at = Self::rel(slot.offset) + slot.key_len as usize;
                    self.data[at..at + 8] != [0; 8]
                }
                flags::BLOB if leaf && blob::well_formed_len(slot.payload_len as usize) => {
                    let at = Self::rel(slot.offset) + slot.key_len as usize;
                    blob::decode(&self.data[at..at + slot.payload_len as usize]).is_some()
                }
                _ => false,
            }
        })
    }
    #[must_use]
    pub fn check_page_bytes(bytes: &[u8; PAGE_SIZE]) -> Option<u64> {
        let u16_at = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
        let u64_at = |at: usize| {
            u64::from_le_bytes([
                bytes[at],
                bytes[at + 1],
                bytes[at + 2],
                bytes[at + 3],
                bytes[at + 4],
                bytes[at + 5],
                bytes[at + 6],
                bytes[at + 7],
            ])
        };
        let count = u16_at(offsets::COUNT) as usize;
        let space_used = u16_at(offsets::SPACE_USED) as usize;
        let data_offset = u16_at(offsets::DATA_OFFSET) as usize;
        let prefix_len = u16_at(offsets::PREFIX_LEN);
        let kind = bytes[offsets::KIND];
        let lower_offset = u16_at(offsets::LOWER_FENCE);
        let lower_len = u16_at(offsets::LOWER_FENCE + 2);
        let upper_offset = u16_at(offsets::UPPER_FENCE);
        let upper_len = u16_at(offsets::UPPER_FENCE + 2);
        let upper = u64_at(offsets::UPPER);
        let right = u64_at(offsets::RIGHT);
        let gsn = u64_at(offsets::GSN);
        let slots_end = HEADER_BYTES + count * SLOT_BYTES;
        if slots_end > data_offset || data_offset > PAGE_SIZE {
            return None;
        }
        if prefix_len > lower_len {
            return None;
        }
        let within = |offset: u16, len: u16| {
            let o = offset as usize;
            o >= HEADER_BYTES && o + len as usize <= PAGE_SIZE
        };
        let fence = |offset: u16, len: u16| -> Option<Option<&[u8]>> {
            let extent = fence_extent(offset as usize, len as usize, PAGE_SIZE)?;
            Some(extent.map(|(at, len)| &bytes[at..at + len]))
        };
        let lower = fence(lower_offset, lower_len)?;
        let upper_fence = fence(upper_offset, upper_len)?;
        if prefix_len as usize != fences_share(lower, upper_fence) {
            return None;
        }
        let unbounded = lower.is_none() && upper_fence.is_none();
        let leaf = match kind {
            k if k == PageKind::Inner as u8 => false,
            k if k == PageKind::Leaf as u8 => true,
            k if k == PageKind::Value as u8 => {
                if !unbounded || prefix_len != 0 || upper != 0 || right != 0 {
                    return None;
                }
                false
            }
            k if k == PageKind::Blob as u8 => {
                let ok = count == 0
                    && unbounded
                    && prefix_len == 0
                    && upper != 0
                    && data_offset == HEADER_BYTES
                    && space_used <= DATA_BYTES;
                return ok.then_some(gsn);
            }
            _ => return None,
        };
        for raw in bytes[HEADER_BYTES..slots_end].as_chunks::<SLOT_BYTES>().0 {
            let offset =
                u16::from_le_bytes([raw[slot_layout::OFFSET.0], raw[slot_layout::OFFSET.0 + 1]]);
            let key_len =
                u16::from_le_bytes([raw[slot_layout::KEY_LEN.0], raw[slot_layout::KEY_LEN.0 + 1]]);
            let payload_len = u16::from_le_bytes([
                raw[slot_layout::PAYLOAD_LEN.0],
                raw[slot_layout::PAYLOAD_LEN.0 + 1],
            ]);
            let flags =
                u16::from_le_bytes([raw[slot_layout::FLAGS.0], raw[slot_layout::FLAGS.0 + 1]]);
            if !within(offset, key_len.saturating_add(payload_len)) {
                return None;
            }
            match flags {
                0 => {}
                flags::SEPARATED if leaf && separated::well_formed_len(payload_len as usize) => {
                    let at = offset as usize + key_len as usize;
                    if bytes[at..at + 8] == [0; 8] {
                        return None;
                    }
                }
                flags::BLOB if leaf && blob::well_formed_len(payload_len as usize) => {
                    let at = offset as usize + key_len as usize;
                    blob::decode(&bytes[at..at + payload_len as usize])?;
                }
                _ => return None,
            }
        }
        Some(gsn)
    }
    #[must_use]
    pub fn free_space(&self) -> usize {
        let slots_end = HEADER_BYTES + self.len() * SLOT_BYTES;
        (self.data_offset as usize).saturating_sub(slots_end)
    }
    fn fence(&self, f: Fence) -> Option<&[u8]> {
        let Some(extent) = fence_extent(f.offset as usize, f.len as usize, PAGE_SIZE) else {
            Self::a_fence_outside_the_page(f)
        };
        extent.map(|(at, len)| &self.data[at - HEADER_BYTES..at - HEADER_BYTES + len])
    }
    #[cold]
    #[inline(never)]
    fn a_fence_outside_the_page(f: Fence) -> ! {
        panic!("a fence outside the page: {f:?}");
    }
    pub(crate) fn rel(offset: u16) -> usize {
        offset as usize - HEADER_BYTES
    }
    #[must_use]
    pub fn prefix_len(&self) -> u16 {
        self.prefix_len
    }
    #[must_use]
    pub fn flags_at(&self, i: usize) -> u16 {
        self.slot(i).flags
    }
    #[must_use]
    pub fn head_at(&self, i: usize) -> u32 {
        self.slot(i).head
    }
    fn slot(&self, i: usize) -> Slot {
        let at = i * SLOT_BYTES;
        Slot::decode(&self.data[at..at + SLOT_BYTES])
    }
    pub(crate) fn make_hints(&mut self) {
        let n = self.len();
        if n > 2 * HINT_COUNT {
            let dist = n / (HINT_COUNT + 1);
            for i in 0..HINT_COUNT {
                self.hints[i] = self.slot(dist * (i + 1)).head;
            }
        }
    }
    fn set_slot(&mut self, i: usize, s: Slot) {
        let at = i * SLOT_BYTES;
        self.data[at..at + SLOT_BYTES].copy_from_slice(&s.encode());
    }
    #[must_use]
    pub fn key_at(&self, i: usize) -> &[u8] {
        let s = self.slot(i);
        &self.data[Self::rel(s.offset)..Self::rel(s.offset) + s.key_len as usize]
    }
    #[must_use]
    pub fn payload_at(&self, i: usize) -> &[u8] {
        let s = self.slot(i);
        let start = Self::rel(s.offset) + s.key_len as usize;
        &self.data[start..start + s.payload_len as usize]
    }
    #[must_use]
    pub fn replace_payload(&mut self, i: usize, payload: &[u8]) -> bool {
        if i >= self.len() {
            return false;
        }
        let s = self.slot(i);
        if s.payload_len as usize != payload.len() {
            return false;
        }
        let start = Self::rel(s.offset) + s.key_len as usize;
        self.data[start..start + payload.len()].copy_from_slice(payload);
        true
    }
    #[must_use]
    pub fn replaces_in_place(old: (u16, usize), flags: u16, len: usize) -> bool {
        old.0 == flags && old.1 == len
    }
    fn store_fence(&mut self, fence: Option<&[u8]>) -> Fence {
        fence.map_or(Fence::UNBOUNDED, |key| self.store(key))
    }
    fn store(&mut self, bytes: &[u8]) -> Fence {
        let len = bytes.len() as u16;
        self.data_offset -= len;
        let at = Self::rel(self.data_offset);
        self.data[at..at + bytes.len()].copy_from_slice(bytes);
        self.space_used += len;
        Fence { offset: self.data_offset, len }
    }
    #[must_use]
    pub fn lower_bound(&self, key: &[u8]) -> (usize, bool) {
        let p = self.prefix_len as usize;
        if key.len() < p {
            let prefix = self.prefix();
            return if key <= &prefix[..key.len()] { (0, false) } else { (self.len(), false) };
        }
        debug_assert!(
            key[..p] == *self.prefix(),
            "lower_bound on a node that does not cover the key"
        );
        let suffix = &key[p..];
        let head = head_of(suffix);
        let found = crate::calc::lower_bound_by(self.len(), |mid| {
            Ok::<_, core::convert::Infallible>(match self.slot(mid).head.cmp(&head) {
                core::cmp::Ordering::Equal => self.key_at(mid).cmp(suffix),
                other => other,
            })
        });
        match found {
            Ok(answer) => answer,
            Err(never) => match never {},
        }
    }
    #[must_use]
    pub fn get(&self, key: &[u8]) -> Option<&[u8]> {
        match self.lower_bound(key) {
            (i, true) => Some(self.payload_at(i)),
            _ => None,
        }
    }
    #[must_use]
    pub fn has_room_for(&self, key: &[u8], payload: &[u8]) -> bool {
        self.room_parts(key, b"", payload.len()).is_some()
    }
    pub fn insert(&mut self, key: &[u8], payload: &[u8]) -> bool {
        self.insert_reporting(key, payload, 0).0
    }
    pub fn insert_reporting(&mut self, key: &[u8], payload: &[u8], flags: u16) -> (bool, bool) {
        self.insert_parts_reporting(key, b"", payload, flags)
    }
}
impl core::fmt::Debug for Node {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Node")
            .field("kind", &self.kind)
            .field("count", &self.count)
            .field("prefix_len", &self.prefix_len)
            .field("free", &self.free_space())
            .finish_non_exhaustive()
    }
}
pub mod parts;
pub mod reader;
pub mod remove;
pub mod structure;
