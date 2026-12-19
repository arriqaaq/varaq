use crate::Optimistic;
use crate::linebuf::LineBuf;
use crate::node::reader::NodeRef;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Included,
    Excluded,
    Unbounded,
}
impl Edge {
    #[must_use]
    pub fn of(bound: core::ops::Bound<&[u8]>) -> (&[u8], Self) {
        match bound {
            core::ops::Bound::Included(key) => (key, Self::Included),
            core::ops::Bound::Excluded(key) => (key, Self::Excluded),
            core::ops::Bound::Unbounded => (&[], Self::Unbounded),
        }
    }
}
pub static ABOVE_EVERY_KEY: [u8; crate::PAGE_SIZE] = [0xFF; crate::PAGE_SIZE];
const _: () = assert!(crate::node::DATA_BYTES < ABOVE_EVERY_KEY.len());
pub trait Order: Copy + Default + Send + Sync + 'static {
    const HOPS: bool;
    fn target(key: &[u8], edge: Edge) -> &[u8];
    fn open<const W: usize>(
        leaf: &NodeRef<'_, '_, W>,
        key: &[u8],
        edge: Edge,
    ) -> Optimistic<(usize, usize)>;
    fn pass(range: (usize, usize), skip: usize) -> (usize, usize);
    fn chunk(rest: (usize, usize), chunk: usize) -> (usize, usize);
    fn nth(range: (usize, usize), k: usize) -> usize;
    fn after_chunk(rest: (usize, usize), chunk: (usize, usize)) -> (usize, usize);
    fn after(rest: (usize, usize), i: usize) -> (usize, usize);
    fn from_entry(rest: (usize, usize), i: usize) -> (usize, usize);
    fn fence_into<const W: usize>(
        leaf: &NodeRef<'_, '_, W>,
        out: &mut LineBuf<u8>,
    ) -> Optimistic<bool>;
    fn beyond(fence: &[u8], bounded: bool, next: &mut LineBuf<u8>) -> Option<Edge>;
    fn past(edge: &mut Edge, push: impl FnOnce(u8));
    fn advanced(next: (&[u8], Edge), seek: (&[u8], Edge)) -> bool;
}
#[derive(Clone, Copy, Debug, Default)]
pub struct Asc;
#[derive(Clone, Copy, Debug, Default)]
pub struct Desc;
impl Order for Asc {
    const HOPS: bool = true;
    #[inline(always)]
    #[allow(clippy::inline_always)]
    fn target(key: &[u8], _: Edge) -> &[u8] {
        key
    }
    #[inline(always)]
    #[allow(clippy::inline_always)]
    fn open<const W: usize>(
        leaf: &NodeRef<'_, '_, W>,
        key: &[u8],
        edge: Edge,
    ) -> Optimistic<(usize, usize)> {
        let (at, found) = leaf.lower_bound(key)?;
        let n = leaf.len()?;
        let lo = (at + usize::from(found && edge == Edge::Excluded)).min(n);
        Ok((lo, n))
    }
    #[inline(always)]
    #[allow(clippy::inline_always)]
    fn pass((lo, hi): (usize, usize), skip: usize) -> (usize, usize) {
        (lo + skip, hi)
    }
    #[inline(always)]
    #[allow(clippy::inline_always)]
    fn chunk((lo, hi): (usize, usize), chunk: usize) -> (usize, usize) {
        (lo, crate::calc::chunk_end(lo, hi, chunk))
    }
    #[inline(always)]
    #[allow(clippy::inline_always)]
    fn nth((from, _): (usize, usize), k: usize) -> usize {
        from + k
    }
    #[inline(always)]
    #[allow(clippy::inline_always)]
    fn after_chunk((_, hi): (usize, usize), (_, to): (usize, usize)) -> (usize, usize) {
        (to, hi)
    }
    #[inline(always)]
    #[allow(clippy::inline_always)]
    fn after((_, hi): (usize, usize), i: usize) -> (usize, usize) {
        (i + 1, hi)
    }
    #[inline(always)]
    #[allow(clippy::inline_always)]
    fn from_entry((_, hi): (usize, usize), i: usize) -> (usize, usize) {
        (i, hi)
    }
    #[inline(always)]
    #[allow(clippy::inline_always)]
    fn fence_into<const W: usize>(
        leaf: &NodeRef<'_, '_, W>,
        out: &mut LineBuf<u8>,
    ) -> Optimistic<bool> {
        leaf.upper_fence_into(out)
    }
    #[inline(always)]
    #[allow(clippy::inline_always)]
    fn beyond(fence: &[u8], bounded: bool, next: &mut LineBuf<u8>) -> Option<Edge> {
        if !bounded {
            return None;
        }
        next.clear();
        next.extend_from_slice(fence);
        next.push(0);
        Some(Edge::Included)
    }
    #[inline(always)]
    #[allow(clippy::inline_always)]
    fn past(edge: &mut Edge, push: impl FnOnce(u8)) {
        push(0);
        *edge = Edge::Included;
    }
    #[inline(always)]
    #[allow(clippy::inline_always)]
    fn advanced((next, _): (&[u8], Edge), (seek, _): (&[u8], Edge)) -> bool {
        next > seek
    }
}
impl Order for Desc {
    const HOPS: bool = false;
    #[inline]
    fn target(key: &[u8], edge: Edge) -> &[u8] {
        if edge == Edge::Unbounded { &ABOVE_EVERY_KEY } else { key }
    }
    #[inline]
    fn open<const W: usize>(
        leaf: &NodeRef<'_, '_, W>,
        key: &[u8],
        edge: Edge,
    ) -> Optimistic<(usize, usize)> {
        let n = leaf.len()?;
        if edge == Edge::Unbounded {
            return Ok((0, n));
        }
        let (at, found) = leaf.lower_bound(key)?;
        let hi = (at + usize::from(found && edge == Edge::Included)).min(n);
        Ok((0, hi))
    }
    #[inline]
    fn pass((lo, hi): (usize, usize), skip: usize) -> (usize, usize) {
        (lo, hi - skip)
    }
    #[inline]
    fn chunk((lo, hi): (usize, usize), chunk: usize) -> (usize, usize) {
        (crate::calc::chunk_start(lo, hi, chunk), hi)
    }
    #[inline]
    fn nth((_, to): (usize, usize), k: usize) -> usize {
        to - 1 - k
    }
    #[inline]
    fn after_chunk((lo, _): (usize, usize), (from, _): (usize, usize)) -> (usize, usize) {
        (lo, from)
    }
    #[inline]
    fn after((lo, _): (usize, usize), i: usize) -> (usize, usize) {
        (lo, i)
    }
    #[inline]
    fn from_entry((lo, _): (usize, usize), i: usize) -> (usize, usize) {
        (lo, i + 1)
    }
    #[inline]
    fn fence_into<const W: usize>(
        leaf: &NodeRef<'_, '_, W>,
        out: &mut LineBuf<u8>,
    ) -> Optimistic<bool> {
        leaf.lower_fence_into(out)
    }
    #[inline]
    fn beyond(fence: &[u8], bounded: bool, next: &mut LineBuf<u8>) -> Option<Edge> {
        if !bounded {
            return None;
        }
        next.clear();
        next.extend_from_slice(fence);
        Some(Edge::Included)
    }
    #[inline]
    fn past(edge: &mut Edge, _: impl FnOnce(u8)) {
        *edge = Edge::Excluded;
    }
    #[inline]
    fn advanced(next: (&[u8], Edge), seek: (&[u8], Edge)) -> bool {
        below(next, seek)
    }
}
#[inline]
#[must_use]
pub fn below((next, next_edge): (&[u8], Edge), (seek, seek_edge): (&[u8], Edge)) -> bool {
    match (next_edge, seek_edge) {
        (Edge::Unbounded, _) => false,
        (_, Edge::Unbounded) => true,
        _ => match next.cmp(seek) {
            core::cmp::Ordering::Less => true,
            core::cmp::Ordering::Equal => {
                next_edge == Edge::Excluded && seek_edge == Edge::Included
            }
            core::cmp::Ordering::Greater => false,
        },
    }
}
