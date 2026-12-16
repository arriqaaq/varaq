#![allow(unsafe_code)]
use crate::{Optimistic, Unwind};
use core::marker::PhantomData;
use core::mem::{MaybeUninit, size_of};
use core::sync::atomic::{AtomicU64, Ordering, fence};
const STATE_SHIFT: u32 = 56;
const STATE: u64 = 0xFF << STATE_SHIFT;
const EXCLUSIVE: u64 = STATE;
const ONE_SHARER: u64 = 1 << STATE_SHIFT;
const SHARED_MAX: u64 = 254;
const WAITING_SHIFT: u32 = 48;
const WAITING: u64 = 0xFF << WAITING_SHIFT;
const ONE_WAITER: u64 = 1 << WAITING_SHIFT;
const WAITING_MAX: u64 = 0xFF;
const VERSION: u64 = ONE_WAITER - 1;
const HELD: Ordering = Ordering::Relaxed;
const fn exclusive_in(word: u64) -> bool {
    word & STATE == EXCLUSIVE
}
const fn released(word: u64) -> u64 {
    let next = (word & VERSION) + 1;
    (word & WAITING) | if next >= VERSION { 0 } else { next }
}
pub unsafe trait AnyBits: Copy {}
unsafe impl AnyBits for u8 {}
unsafe impl AnyBits for u16 {}
unsafe impl AnyBits for u32 {}
unsafe impl AnyBits for u64 {}
unsafe impl AnyBits for usize {}
unsafe impl<T: AnyBits, const N: usize> AnyBits for [T; N] {}
unsafe impl AnyBits for crate::child::ChildRef {}
pub const SPIN_BUDGET: u32 = 64;
#[inline]
pub(crate) fn spin() {
    core::hint::spin_loop();
}
#[inline]
pub(crate) fn give_back() {
    spin();
    std::thread::yield_now();
}
/// `repr(C)` keeps the version word first. In a pool slot (bufmgr/pool.rs `Slot`) it then
/// shares the 64-byte line of the frame's state word and page id, which a reader samples just
/// before it, and the page's own words start on a line boundary. Left to itself, rustc puts the
/// version after the 4 KiB of words, on a line of its own (`rp_off_latchline`).
#[cfg_attr(not(rp_off_latchline), repr(C))]
pub struct HybridLatch<T: AnyBits, const W: usize> {
    version: AtomicU64,
    words: [AtomicU64; W],
    _value: PhantomData<T>,
}
impl<T: AnyBits, const W: usize> HybridLatch<T, W> {
    #[must_use]
    pub fn new(value: T) -> Self {
        const { assert!(W * 8 >= size_of::<T>()) };
        let src = to_words::<T, W>(&value);
        Self {
            version: AtomicU64::new(0),
            words: core::array::from_fn(|i| AtomicU64::new(src[i])),
            _value: PhantomData,
        }
    }
    fn load(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }
    /// Byte offsets of the version word and of the first data word, for the layout test in
    /// bufmgr/pool.rs.
    #[cfg(test)]
    pub(crate) const fn layout() -> (usize, usize) {
        (core::mem::offset_of!(Self, version), core::mem::offset_of!(Self, words))
    }
    pub fn optimistic(&self) -> Optimistic<OptimisticGuard<'_, T, W>> {
        let word = self.load();
        if exclusive_in(word) {
            return Err(Unwind);
        }
        Ok(OptimisticGuard { latch: self, version: word & VERSION })
    }
    pub fn optimistic_or_spin(&self) -> Optimistic<OptimisticGuard<'_, T, W>> {
        for _ in 0..SPIN_BUDGET {
            if let Ok(guard) = self.optimistic() {
                return Ok(guard);
            }
            spin();
        }
        Err(Unwind)
    }
    #[must_use]
    pub fn announce(&self) -> Option<Waiting<'_>> {
        let mut word = self.version.load(Ordering::Relaxed);
        loop {
            if (word & WAITING) >> WAITING_SHIFT == WAITING_MAX {
                return None;
            }
            match self.version.compare_exchange_weak(
                word,
                word + ONE_WAITER,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    return Some(Waiting { word: &self.version });
                }
                Err(now) => word = now,
            }
        }
    }
    #[must_use]
    pub fn is_announced_by(&self, waiting: &Waiting<'_>) -> bool {
        core::ptr::eq(waiting.word, core::ptr::from_ref(&self.version))
    }
    #[must_use]
    pub fn waiting(&self) -> u64 {
        (self.load() & WAITING) >> WAITING_SHIFT
    }
    pub fn claim(&self) -> Optimistic<ExclusiveGuard<'_, T, W>> {
        for _ in 0..SPIN_BUDGET {
            let word = self.load();
            if word & STATE == 0
                && self
                    .version
                    .compare_exchange_weak(
                        word,
                        word | EXCLUSIVE,
                        Ordering::Acquire,
                        Ordering::Relaxed,
                    )
                    .is_ok()
            {
                return Ok(ExclusiveGuard {
                    latch: self,
                    taken_unwinding: std::thread::panicking(),
                });
            }
            spin();
        }
        Err(Unwind)
    }
    pub fn try_exclusive(&self) -> Optimistic<ExclusiveGuard<'_, T, W>> {
        let version = self.load();
        if version & (STATE | WAITING) != 0 {
            return Err(Unwind);
        }
        if self
            .version
            .compare_exchange(version, version | EXCLUSIVE, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return Err(Unwind);
        }
        Ok(ExclusiveGuard { latch: self, taken_unwinding: std::thread::panicking() })
    }
    pub fn exclusive(&self) -> Optimistic<ExclusiveGuard<'_, T, W>> {
        for _ in 0..SPIN_BUDGET {
            let version = self.load();
            if version & (STATE | WAITING) == 0
                && self
                    .version
                    .compare_exchange_weak(
                        version,
                        version | EXCLUSIVE,
                        Ordering::Acquire,
                        Ordering::Relaxed,
                    )
                    .is_ok()
            {
                return Ok(ExclusiveGuard {
                    latch: self,
                    taken_unwinding: std::thread::panicking(),
                });
            }
            spin();
        }
        Err(Unwind)
    }
    #[must_use]
    pub fn is_abandoned(&self) -> bool {
        let word = self.load();
        exclusive_in(word) && word & VERSION == VERSION
    }
    #[must_use]
    pub fn is_held(&self) -> bool {
        exclusive_in(self.load())
    }
    #[must_use]
    pub fn sharers(&self) -> u64 {
        let word = self.load();
        if exclusive_in(word) { 0 } else { word >> STATE_SHIFT }
    }
    #[must_use]
    pub fn unchanged_since(&self, version: u64) -> bool {
        fence(Ordering::Acquire);
        let word = self.load();
        !exclusive_in(word) && word & VERSION == version
    }
    #[must_use]
    pub fn version(&self) -> u64 {
        self.load() & VERSION
    }
    fn load_words(&self, order: Ordering) -> [u64; W] {
        core::array::from_fn(|i| self.words[i].load(order))
    }
    fn load_words_held(&self) -> [u64; W] {
        let mut out = [0_u64; W];
        unsafe {
            core::ptr::copy_nonoverlapping(self.words.as_ptr().cast::<u64>(), out.as_mut_ptr(), W);
        }
        out
    }
    pub(crate) fn pair_at(&self, at: usize) -> Option<(u64, u64)> {
        let first = at / 8;
        if first + 1 >= W {
            return None;
        }
        Some((
            self.words[first].load(Ordering::Acquire),
            self.words[first + 1].load(Ordering::Acquire),
        ))
    }
    pub(crate) fn word(&self, w: usize) -> Option<u64> {
        if w >= W {
            return None;
        }
        Some(self.words[w].load(Ordering::Acquire))
    }
    /// Word `w` as `word` reads it, or 0 past the end, for loops whose indices are inside the
    /// value by construction: no branch out of the loop, and a torn read is left to the recheck.
    #[inline]
    pub(crate) fn word_or_zero(&self, w: usize) -> u64 {
        self.words.get(w).map_or(0, |word| word.load(Ordering::Acquire))
    }
    /// Whether bytes at..at + with.len() of the words are `with`, for `with` of eight bytes or
    /// more (None for a shorter one, or past the words). Eight bytes at a time, each one funnel
    /// shift of two words, and the last eight overlapping the ones before, so there is no mask
    /// and no partial word. Bytes are compared as stored, with no swap: only equality is asked.
    /// A torn read gives a wrong answer, which the caller's recheck catches.
    #[inline]
    pub(crate) fn equals_at(&self, at: usize, with: &[u8]) -> Option<bool> {
        let n = with.len();
        let end = at.checked_add(n)?;
        if n < 8 || end > W * 8 {
            return None;
        }
        #[allow(clippy::cast_possible_truncation)]
        let eight = |b: usize| {
            funnel(self.word_or_zero(b / 8), self.word_or_zero(b / 8 + 1), (b % 8) as u32 * 8)
        };
        let mut diff = 0;
        let mut i = 0;
        while i + 8 < n {
            let chunk = with.get(i..).and_then(<[u8]>::first_chunk::<8>)?;
            diff |= eight(at + i) ^ u64::from_le_bytes(*chunk);
            i += 8;
        }
        let last = with.last_chunk::<8>()?;
        diff |= eight(end - 8) ^ u64::from_le_bytes(*last);
        Some(diff == 0)
    }
    pub(crate) fn peek_fixed<const N: usize>(&self, at: usize) -> Option<[u8; N]> {
        let end = at.checked_add(N)?;
        if end > W * 8 {
            return None;
        }
        let mut out = [0_u8; N];
        let (first, last) = (at / 8, (end - 1) / 8);
        let mut byte = at % 8;
        let mut written = 0;
        for slot in &self.words[first..=last] {
            let word = slot.load(Ordering::Acquire).to_le_bytes();
            let take = (8 - byte).min(N - written);
            out[written..written + take].copy_from_slice(&word[byte..byte + take]);
            written += take;
            byte = 0;
        }
        Some(out)
    }
    /// Bytes at..at + out.len() of the words, or false past them. A value-sized copy (above
    /// SHORT, up to FUNNEL bytes) takes `peek_funnel`; the rest is `peek_any`.
    #[inline]
    pub(crate) fn peek_words(&self, at: usize, out: &mut [u8]) -> bool {
        if !cfg!(rp_off_peek) && out.len() > SHORT && out.len() <= FUNNEL {
            return match at.checked_add(out.len()) {
                Some(end) if end <= W * 8 => {
                    self.peek_funnel(at, out);
                    true
                }
                _ => false,
            };
        }
        self.peek_any(at, out)
    }
    /// peek_words' funnel path for SHORT < out.len() <= FUNNEL, inside the words.
    #[inline(always)]
    #[allow(clippy::inline_always)]
    fn peek_funnel(&self, at: usize, out: &mut [u8]) {
        // Whole output words, then at most one partial. Unaligned, each output word is one
        // funnel shift of two neighbouring covering words (`shrd` on x86-64), the high word
        // carried to the next step, so every covering word is read once and no partial head
        // is copied byte-wise.
        let words = &self.words[at / 8..(at + out.len()).div_ceil(8)];
        let skip = (at % 8) as u32 * 8;
        let (chunks, tail) = out.as_chunks_mut::<8>();
        let whole = chunks.len();
        if skip == 0 {
            for (chunk, word) in chunks.iter_mut().zip(words) {
                *chunk = word.load(Ordering::Relaxed).to_le_bytes();
            }
        } else if let Some((first, rest)) = words.split_first() {
            let mut low = first.load(Ordering::Relaxed);
            for (chunk, next) in chunks.iter_mut().zip(rest) {
                let high = next.load(Ordering::Relaxed);
                *chunk = funnel(low, high, skip).to_le_bytes();
                low = high;
            }
        }
        if !tail.is_empty() {
            let load = |w: usize| words.get(w).map_or(0, |word| word.load(Ordering::Relaxed));
            let last = funnel(load(whole), load(whole + 1), skip).to_le_bytes();
            copy_bytes(tail, &last[..tail.len()]);
        }
    }
    #[inline(never)]
    fn peek_any(&self, at: usize, out: &mut [u8]) -> bool {
        match at.checked_add(out.len()) {
            Some(e) if e <= W * 8 => {}
            _ => return false,
        }
        if out.is_empty() {
            return true;
        }
        if out.len() <= SHORT {
            let (first, skip) = (at / 8, at % 8);
            let mut covering = [0_u8; SHORT + 8];
            for (i, word) in self.words[first..(at + out.len()).div_ceil(8)].iter().enumerate() {
                covering[8 * i..8 * i + 8]
                    .copy_from_slice(&word.load(Ordering::Relaxed).to_le_bytes());
            }
            copy_bytes(out, &covering[skip..skip + out.len()]);
            return true;
        }
        let mut w = at / 8;
        let mut written = 0;
        let head = at % 8;
        if head != 0 {
            let word = self.words[w].load(Ordering::Relaxed).to_le_bytes();
            let take = 8 - head;
            copy_bytes(&mut out[..take], &word[head..]);
            written = take;
            w += 1;
        }
        let whole = (out.len() - written) / 8;
        for (chunk, word) in out[written..written + 8 * whole]
            .as_chunks_mut::<8>()
            .0
            .iter_mut()
            .zip(&self.words[w..w + whole])
        {
            *chunk = word.load(Ordering::Relaxed).to_le_bytes();
        }
        w += whole;
        written += 8 * whole;
        if written < out.len() {
            let word = self.words[w].load(Ordering::Relaxed).to_le_bytes();
            let take = out.len() - written;
            copy_bytes(&mut out[written..], &word[..take]);
        }
        true
    }
    fn store_words(&self, src: &[u64; W]) {
        for (i, w) in src.iter().enumerate() {
            self.words[i].store(*w, Ordering::Release);
        }
    }
    fn store_bytes(&self, bytes: &[u8]) {
        let Ok(chunks): Result<&[[u8; 8]; W], _> = bytes.as_chunks::<8>().0.try_into() else {
            return;
        };
        for (i, chunk) in chunks.iter().enumerate() {
            self.words[i].store(u64::from_ne_bytes(*chunk), Ordering::Release);
        }
    }
    fn extend_words(&self, at: usize, len: usize, out: &mut Vec<u8>) -> bool {
        match at.checked_add(len) {
            Some(e) if e <= W * 8 => {}
            _ => return false,
        }
        if len == 0 {
            return true;
        }
        out.reserve(len);
        let mut w = at / 8;
        let byte = at % 8;
        let mut remaining = len;
        if byte != 0 {
            let word = self.words[w].load(HELD).to_ne_bytes();
            let take = (8 - byte).min(remaining);
            out.extend_from_slice(&word[byte..byte + take]);
            remaining -= take;
            w += 1;
        }
        let mut chunk = [0_u8; 64];
        while remaining >= 64 {
            for (dst, src) in chunk.as_chunks_mut::<8>().0.iter_mut().zip(&self.words[w..w + 8]) {
                *dst = src.load(HELD).to_ne_bytes();
            }
            out.extend_from_slice(&chunk);
            w += 8;
            remaining -= 64;
        }
        while remaining >= 8 {
            out.extend_from_slice(&self.words[w].load(HELD).to_ne_bytes());
            w += 1;
            remaining -= 8;
        }
        if remaining > 0 {
            let word = self.words[w].load(HELD).to_ne_bytes();
            out.extend_from_slice(&word[..remaining]);
        }
        true
    }
    fn store_word_range(&self, src: &[u64; W], start: usize, end: usize) {
        let first = start / 8;
        let last = ((end - 1) / 8).min(W - 1);
        for (word, value) in self.words[first..=last].iter().zip(&src[first..=last]) {
            word.store(*value, Ordering::Release);
        }
    }
    fn poke_words(&self, at: usize, src: &[u8]) -> bool {
        match at.checked_add(src.len()) {
            Some(e) if e <= W * 8 => {}
            _ => return false,
        }
        if src.is_empty() {
            return true;
        }
        let end = at + src.len();
        let (first, last) = (at / 8, (end - 1) / 8);
        let mut byte = at % 8;
        let mut taken = 0;
        for slot in &self.words[first..=last] {
            let take = (8 - byte).min(src.len() - taken);
            let word = if take == 8 {
                u64::from_le_bytes(src[taken..taken + 8].try_into().unwrap_or([0; 8]))
            } else {
                let mut bytes = slot.load(HELD).to_le_bytes();
                bytes[byte..byte + take].copy_from_slice(&src[taken..taken + take]);
                u64::from_le_bytes(bytes)
            };
            slot.store(word, Ordering::Release);
            taken += take;
            byte = 0;
        }
        true
    }
}
const SHORT: usize = 16;
/// peek_words copies up to this many bytes (a value) by funnel shifts; a longer copy (a run of
/// slots or a heap) takes one partial head and then aligned words, cheaper per word.
const FUNNEL: usize = 64;
/// peek_words copies up to this many bytes through one buffer of the covering words.
#[inline]
pub(crate) fn copy_bytes(out: &mut [u8], from: &[u8]) {
    debug_assert_eq!(out.len(), from.len(), "copy_bytes copies like for like");
    let n = out.len().min(from.len());
    match n {
        0 => {}
        1..=3 => {
            out[0] = from[0];
            out[n / 2] = from[n / 2];
            out[n - 1] = from[n - 1];
        }
        4..=7 => fixed::<4>(out, from),
        8..=SHORT => fixed::<8>(out, from),
        _ => out[..n].copy_from_slice(&from[..n]),
    }
}
/// The 8 bytes from bit `skip` of `low`, continued into `high`; `skip` is below 64.
#[inline(always)]
#[allow(clippy::inline_always)]
const fn funnel(low: u64, high: u64, skip: u32) -> u64 {
    (((high as u128) << 64 | low as u128) >> (skip & 63)) as u64
}
#[inline]
fn fixed<const N: usize>(out: &mut [u8], from: &[u8]) {
    if let (Some(o), Some(f)) = (out.first_chunk_mut::<N>(), from.first_chunk::<N>()) {
        *o = *f;
    }
    if let (Some(o), Some(f)) = (out.last_chunk_mut::<N>(), from.last_chunk::<N>()) {
        *o = *f;
    }
}
fn to_words<T: AnyBits, const W: usize>(value: &T) -> [u64; W] {
    let mut buf = [0_u64; W];
    unsafe {
        core::ptr::copy_nonoverlapping(
            core::ptr::from_ref(value).cast::<u8>(),
            buf.as_mut_ptr().cast::<u8>(),
            size_of::<T>(),
        );
    }
    buf
}
fn from_words<T: AnyBits, const W: usize>(buf: &[u64; W]) -> T {
    let mut out = MaybeUninit::<T>::uninit();
    unsafe {
        core::ptr::copy_nonoverlapping(
            buf.as_ptr().cast::<u8>(),
            out.as_mut_ptr().cast::<u8>(),
            size_of::<T>(),
        );
        out.assume_init()
    }
}
pub struct OptimisticGuard<'a, T: AnyBits, const W: usize> {
    latch: &'a HybridLatch<T, W>,
    version: u64,
}
impl<T: AnyBits, const W: usize> Clone for OptimisticGuard<'_, T, W> {
    fn clone(&self) -> Self {
        Self { latch: self.latch, version: self.version }
    }
}
/// A latch's version word and the version a guard sampled from it, without the latch's value
/// type: the descent rechecks its parent through one, whether the parent is the root's latch
/// or a node's, with no match on which.
#[derive(Clone, Copy)]
pub(crate) struct Stamp<'a> {
    word: &'a AtomicU64,
    version: u64,
}
impl Stamp<'_> {
    /// `OptimisticGuard::recheck` of the guard this stamp came from.
    pub(crate) fn recheck(self) -> Optimistic<()> {
        fence(Ordering::Acquire);
        let word = self.word.load(Ordering::Acquire);
        if !exclusive_in(word) && word & VERSION == self.version { Ok(()) } else { Err(Unwind) }
    }
    pub(crate) const fn sampled(self) -> u64 {
        self.version
    }
}
impl<'a, T: AnyBits, const W: usize> OptimisticGuard<'a, T, W> {
    /// The latch this guard reads, for reads that need no per-word dispatch.
    pub(crate) const fn latch(&self) -> &'a HybridLatch<T, W> {
        self.latch
    }
    /// This guard's latch word and sampled version, for a recheck that does not name `T`.
    pub(crate) const fn stamp(&self) -> Stamp<'a> {
        Stamp { word: &self.latch.version, version: self.version }
    }
    pub fn recheck(&self) -> Optimistic<()> {
        if self.latch.unchanged_since(self.version) { Ok(()) } else { Err(Unwind) }
    }
    #[must_use]
    pub fn sampled(&self) -> u64 {
        self.version
    }
    pub fn read(&self) -> Optimistic<T> {
        let words = self.latch.load_words(Ordering::Relaxed);
        self.recheck()?;
        Ok(from_words::<T, W>(&words))
    }
    pub fn peek(&self, at: usize, out: &mut [u8]) -> Optimistic<()> {
        if self.latch.peek_words(at, out) { Ok(()) } else { Err(Unwind) }
    }
    pub fn word_at(&self, w: usize) -> Optimistic<u64> {
        self.latch.word(w).ok_or(Unwind)
    }
    pub fn read_pair(&self, at: usize) -> Optimistic<(u64, u64)> {
        self.latch.pair_at(at).ok_or(Unwind)
    }
    /// Words from..to of the value into the same bytes of `into` (bytes 8 * from..8 * to),
    /// as peek reads them, for a recheck to vouch for. False, and nothing read, when the words
    /// are not inside the value and `into`.
    #[must_use]
    pub fn words_into(&self, from: usize, to: usize, into: &mut [u8]) -> bool {
        let (Some(words), Some(out)) =
            (self.latch.words.get(from..to), into.get_mut(from * 8..to * 8))
        else {
            return false;
        };
        for (out, word) in out.as_chunks_mut::<8>().0.iter_mut().zip(words) {
            *out = word.load(Ordering::Relaxed).to_le_bytes();
        }
        true
    }
    pub fn read_bytes_unvalidated<const N: usize>(&self, at: usize) -> Optimistic<[u8; N]> {
        self.latch.peek_fixed::<N>(at).ok_or(Unwind)
    }
    pub fn read_bytes<const N: usize>(&self, at: usize) -> Optimistic<[u8; N]> {
        let mut out = [0_u8; N];
        self.peek(at, &mut out)?;
        self.recheck()?;
        Ok(out)
    }
    pub fn upgrade(self) -> Optimistic<ExclusiveGuard<'a, T, W>> {
        if self
            .latch
            .version
            .compare_exchange(
                self.version,
                self.version | EXCLUSIVE,
                Ordering::Acquire,
                Ordering::Relaxed,
            )
            .is_err()
        {
            return Err(Unwind);
        }
        Ok(ExclusiveGuard { latch: self.latch, taken_unwinding: std::thread::panicking() })
    }
    pub fn try_shared(self) -> Optimistic<SharedGuard<'a, T, W>> {
        let mut word = self.latch.version.load(Ordering::Relaxed);
        for _ in 0..SPIN_BUDGET {
            if exclusive_in(word)
                || word & VERSION != self.version
                || word >> STATE_SHIFT >= SHARED_MAX
            {
                return Err(Unwind);
            }
            match self.latch.version.compare_exchange_weak(
                word,
                word + ONE_SHARER,
                Ordering::Acquire,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    return Ok(SharedGuard { latch: self.latch });
                }
                Err(now) => {
                    word = now;
                    spin();
                }
            }
        }
        Err(Unwind)
    }
}
pub struct Waiting<'a> {
    word: &'a AtomicU64,
}
impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.word.fetch_sub(ONE_WAITER, Ordering::Relaxed);
    }
}
pub struct SharedGuard<'a, T: AnyBits, const W: usize> {
    latch: &'a HybridLatch<T, W>,
}
impl<'a, T: AnyBits, const W: usize> SharedGuard<'a, T, W> {
    /// The latch this guard reads, for reads that need no per-word dispatch.
    pub(crate) const fn latch(&self) -> &'a HybridLatch<T, W> {
        self.latch
    }
    pub fn word_at(&self, w: usize) -> Optimistic<u64> {
        self.latch.word(w).ok_or(Unwind)
    }
    #[must_use]
    pub fn get(&self) -> T {
        from_words::<T, W>(&self.latch.load_words_held())
    }
    pub fn peek(&self, at: usize, out: &mut [u8]) -> Optimistic<()> {
        if self.latch.peek_words(at, out) { Ok(()) } else { Err(Unwind) }
    }
    pub fn read_pair(&self, at: usize) -> Optimistic<(u64, u64)> {
        self.latch.pair_at(at).ok_or(Unwind)
    }
    pub fn read_bytes_unvalidated<const N: usize>(&self, at: usize) -> Optimistic<[u8; N]> {
        self.latch.peek_fixed::<N>(at).ok_or(Unwind)
    }
}
impl<T: AnyBits, const W: usize> Drop for SharedGuard<'_, T, W> {
    fn drop(&mut self) {
        self.latch.version.fetch_sub(ONE_SHARER, Ordering::Release);
    }
}
pub struct ExclusiveGuard<'a, T: AnyBits, const W: usize> {
    latch: &'a HybridLatch<T, W>,
    taken_unwinding: bool,
}
impl<'a, T: AnyBits, const W: usize> ExclusiveGuard<'a, T, W> {
    /// The latch this guard holds, for reads that need no per-word dispatch.
    pub(crate) const fn latch(&self) -> &'a HybridLatch<T, W> {
        self.latch
    }
    #[must_use]
    pub fn get(&self) -> T {
        from_words::<T, W>(&self.latch.load_words_held())
    }
    pub fn peek(&self, at: usize, out: &mut [u8]) -> Optimistic<()> {
        if self.latch.peek_words(at, out) { Ok(()) } else { Err(Unwind) }
    }
    pub fn read_pair(&self, at: usize) -> Optimistic<(u64, u64)> {
        self.latch.pair_at(at).ok_or(Unwind)
    }
    pub fn read_bytes_unvalidated<const N: usize>(&self, at: usize) -> Optimistic<[u8; N]> {
        self.latch.peek_fixed::<N>(at).ok_or(Unwind)
    }
    #[must_use]
    pub fn bytes_into(&self, into: &mut [u8]) -> bool {
        if into.len() != W * 8 {
            return false;
        }
        for (word, slot) in self.latch.load_words_held().iter().zip(into.as_chunks_mut::<8>().0) {
            slot.copy_from_slice(&word.to_ne_bytes());
        }
        true
    }
    pub fn set(&mut self, value: T) {
        self.latch.store_words(&to_words::<T, W>(&value));
    }
    pub fn overwrite(&mut self, value: &T) {
        self.latch.store_words(&to_words::<T, W>(value));
    }
    #[must_use]
    pub fn set_bytes(&mut self, bytes: &[u8]) -> bool {
        if bytes.len() != W * 8 {
            return false;
        }
        self.latch.store_bytes(bytes);
        true
    }
    #[must_use]
    pub fn extend_bytes(&self, at: usize, len: usize, out: &mut Vec<u8>) -> bool {
        self.latch.extend_words(at, len, out)
    }
    pub fn update_ranges<R, const N: usize>(
        &mut self,
        f: impl FnOnce(&mut T) -> (R, [(usize, usize); N]),
    ) -> R {
        let mut words = self.latch.load_words_held();
        const { assert!(align_of::<T>() <= align_of::<u64>()) };
        let value: &mut T = unsafe { &mut *words.as_mut_ptr().cast::<T>() };
        let (out, ranges) = f(value);
        for (start, end) in ranges {
            if start >= end {
                continue;
            }
            self.latch.store_word_range(&words, start, end);
        }
        out
    }
    pub fn write_at(&mut self, at: usize, src: &[u8]) -> bool {
        self.latch.poke_words(at, src)
    }
    #[must_use]
    pub fn word_at(&self, w: usize) -> Option<u64> {
        self.latch.word(w)
    }
    pub fn update<R>(&mut self, f: impl FnOnce(&mut T) -> R) -> R {
        let mut words = self.latch.load_words_held();
        {
            const { assert!(align_of::<T>() <= align_of::<u64>()) };
            let value: &mut T = unsafe { &mut *words.as_mut_ptr().cast::<T>() };
            let out = f(value);
            self.latch.store_words(&words);
            out
        }
    }
}
impl<T: AnyBits, const W: usize> Drop for ExclusiveGuard<'_, T, W> {
    fn drop(&mut self) {
        if std::thread::panicking() && !self.taken_unwinding {
            let mut word = self.latch.version.load(Ordering::Relaxed);
            while let Err(now) = self.latch.version.compare_exchange_weak(
                word,
                word | VERSION,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                word = now;
            }
            return;
        }
        let mut word = self.latch.version.load(Ordering::Relaxed);
        loop {
            match self.latch.version.compare_exchange_weak(
                word,
                released(word),
                Ordering::Release,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(now) => word = now,
            }
        }
    }
}
#[cfg(test)]
mod peek_tests {
    use super::HybridLatch;
    /// peek_words gives the page's bytes at..at + len for every start and length in a small
    /// page, in each of its paths (up to SHORT bytes, up to FUNNEL, and longer), against the
    /// plain bytes.
    #[test]
    fn peek_words_matches_the_bytes() {
        const W: usize = 3 * super::FUNNEL / 8;
        let page: [u8; W * 8] =
            core::array::from_fn(|i| (i as u8).wrapping_mul(37).wrapping_add(11));
        let latch = HybridLatch::<[u8; W * 8], W>::new(page);
        for at in 0..=W * 8 {
            for len in 0..=W * 8 - at {
                let mut out = vec![0xAA_u8; len];
                assert!(latch.peek_words(at, &mut out), "at {at} len {len} is inside the page");
                assert_eq!(out, page[at..at + len], "at {at} len {len}");
            }
            let mut over = vec![0_u8; W * 8 - at + 1];
            assert!(!latch.peek_words(at, &mut over), "at {at} past the page is refused");
        }
    }
    /// equals_at agrees with comparing the plain bytes, for every offset and length of eight
    /// or more inside the page, and finds a difference at any one byte; it refuses lengths
    /// under eight and ranges past the page.
    #[test]
    fn equals_at_matches_the_bytes() {
        const W: usize = 6;
        let page: [u8; W * 8] =
            core::array::from_fn(|i| (i as u8).wrapping_mul(37).wrapping_add(11));
        let latch = HybridLatch::<[u8; W * 8], W>::new(page);
        for at in 0..=W * 8 {
            for len in 0..=W * 8 - at {
                let mut with = page[at..at + len].to_vec();
                if len < 8 {
                    assert_eq!(latch.equals_at(at, &with), None, "at {at} len {len}: short");
                    continue;
                }
                assert_eq!(latch.equals_at(at, &with), Some(true), "at {at} len {len}");
                for i in 0..len {
                    with[i] ^= 0x40;
                    assert_eq!(
                        latch.equals_at(at, &with),
                        Some(false),
                        "at {at} len {len} byte {i}"
                    );
                    with[i] ^= 0x40;
                }
            }
            let over = vec![0_u8; W * 8 - at + 1];
            assert_eq!(latch.equals_at(at, &over), None, "at {at} past the page");
        }
    }
    /// words_into fills exactly bytes 8 * from..8 * to with the page's bytes, for every word
    /// range, and refuses (writing nothing) a range past the page or past `into`.
    #[test]
    fn words_into_copies_the_words_in_place() {
        const W: usize = 8;
        let page: [u8; W * 8] =
            core::array::from_fn(|i| (i as u8).wrapping_mul(37).wrapping_add(11));
        let latch = HybridLatch::<[u8; W * 8], W>::new(page);
        let guard = latch.optimistic().expect("no writer holds the latch");
        for from in 0..=W {
            for to in from..=W {
                let mut into = [0xAA_u8; W * 8];
                assert!(guard.words_into(from, to, &mut into), "words {from}..{to}");
                assert_eq!(into[8 * from..8 * to], page[8 * from..8 * to], "words {from}..{to}");
                assert!(into[..8 * from].iter().all(|&b| b == 0xAA), "before {from} untouched");
                assert!(into[8 * to..].iter().all(|&b| b == 0xAA), "after {to} untouched");
                if to > from {
                    let mut short = vec![0xAA_u8; 8 * to - 1];
                    assert!(!guard.words_into(from, to, &mut short), "into too short refused");
                    assert!(short.iter().all(|&b| b == 0xAA), "refused writes nothing");
                }
            }
            let mut into = [0xAA_u8; W * 8 + 8];
            assert!(!guard.words_into(from, W + 1, &mut into), "past the page refused");
            assert!(into.iter().all(|&b| b == 0xAA), "refused writes nothing");
        }
        guard.recheck().expect("nothing wrote the page");
    }
}
