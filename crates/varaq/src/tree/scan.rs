use super::order::{Asc, Desc, Edge, Order};
use super::{Announced, Descent, ReadMode, Stop, Tree};
use crate::Error;
use crate::child::ChildRef;
use crate::linebuf::LineBuf;
use crate::node::reader::NodeRef;
use crate::node::{Node, PageKind};
#[derive(Default)]
pub struct Batch {
    bytes: LineBuf<u8>,
    ends: LineBuf<(u32, u32)>,
    prefix: LineBuf<u8>,
    slots: LineBuf<u8>,
    fence: LineBuf<u8>,
    skipped: usize,
    rest: (usize, usize),
    absent: Option<Missing>,
    width: usize,
    budget: usize,
    most: usize,
    copy_most: usize,
    local: bool,
    leaf: Option<Box<Node>>,
    span: (usize, usize),
    page: LineBuf<u8>,
    snap: Option<(usize, usize)>,
}
const LOCAL_INLINE: u8 = 0;
const LOCAL_SEPARATED: u8 = 1;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Local<'a> {
    Inline(&'a [u8]),
    Separated(&'a [u8]),
}
const SUB_BATCH: usize = 8;
const FIRST_CHUNK: usize = 8;
#[derive(Default)]
struct ScanBuffers {
    batch: Batch,
    seek: LineBuf<u8>,
    next: LineBuf<u8>,
}
struct Seek<'b> {
    key: &'b mut LineBuf<u8>,
    edge: Edge,
}
std::thread_local! {
    static SCAN_BUFFERS : core::cell::Cell < ScanBuffers > =
    core::cell::Cell::new(ScanBuffers::default());
}
struct Lent(ScanBuffers);
impl Lent {
    fn take() -> Self {
        Self(SCAN_BUFFERS.with(core::cell::Cell::take))
    }
}
impl Drop for Lent {
    fn drop(&mut self) {
        let mut buffers = core::mem::take(&mut self.0);
        if buffers.batch.bytes.capacity() > super::blob::KEPT_MOST {
            buffers.batch = Batch::default();
        }
        let _ = SCAN_BUFFERS.try_with(|slot| slot.set(buffers));
    }
}
impl Batch {
    #[inline]
    fn restart(&mut self, width: usize) {
        self.bytes.clear();
        self.ends.clear();
        self.prefix.clear();
        self.fence.clear();
        self.skipped = 0;
        self.rest = (0, 0);
        self.absent = None;
        self.width = width;
        self.budget = width;
        self.snap = None;
    }
    #[inline]
    fn clear(&mut self) {
        self.bytes.clear();
        self.ends.clear();
        self.skipped = 0;
        self.absent = None;
        self.budget = self.width;
        self.snap = None;
    }
    #[inline]
    fn widen(&mut self) {
        if self.width != usize::MAX {
            self.width = (self.width * 2).min(SUB_BATCH);
        }
    }
    #[inline]
    fn narrow(&mut self) {
        if self.width != usize::MAX {
            self.width = (self.width / 2).max(1);
        }
    }
    #[inline]
    fn len(&self) -> usize {
        self.ends.len()
    }
    #[inline]
    fn get(&self, i: usize) -> (&[u8], &[u8]) {
        let ends = self.ends.as_slice();
        let start = if i == 0 { 0 } else { ends[i - 1].1 as usize };
        let (key_end, payload_end) = ends[i];
        let bytes = self.bytes.as_slice();
        (&bytes[start..key_end as usize], &bytes[key_end as usize..payload_end as usize])
    }
    #[inline]
    fn absent_key(&self) -> &[u8] {
        let start = self.ends.as_slice().last().map_or(0, |e| e.1 as usize);
        &self.bytes.as_slice()[start..]
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Continue,
    Stop,
}
impl Tree {
    pub fn scan<F>(&self, from: &[u8], visit: F) -> Result<(), Error>
    where
        F: FnMut(&[u8], &[u8]) -> Step,
    {
        self.scan_ordered::<Asc, F>((from, Edge::Included), visit)
    }
    pub fn scan_ordered<O: Order, F>(&self, from: (&[u8], Edge), visit: F) -> Result<(), Error>
    where
        F: FnMut(&[u8], &[u8]) -> Step,
    {
        self.walk::<O, F>(from, 0, true, usize::MAX, false, visit)
    }
    pub fn scan_local<F>(&self, from: &[u8], most: usize, visit: F) -> Result<(), Error>
    where
        F: FnMut(&[u8], Local<'_>) -> Step,
    {
        self.scan_local_ordered::<Asc, F>((from, Edge::Included), most, visit)
    }
    pub fn scan_local_ordered<O: Order, F>(
        &self,
        from: (&[u8], Edge),
        most: usize,
        mut visit: F,
    ) -> Result<(), Error>
    where
        F: FnMut(&[u8], Local<'_>) -> Step,
    {
        self.walk::<O, _>(from, 0, true, most, true, |key, payload| match payload.split_first() {
            Some((&LOCAL_SEPARATED, kept)) => visit(key, Local::Separated(kept)),
            Some((_, bytes)) => visit(key, Local::Inline(bytes)),
            None => visit(key, Local::Inline(&[])),
        })
    }
    pub fn scan_prefixes<F>(&self, from: &[u8], len: usize, mut visit: F) -> Result<(), Error>
    where
        F: FnMut(&[u8], &[u8]) -> Step,
    {
        self.walk::<Asc, _>((from, Edge::Included), 0, true, len, false, |key, payload| {
            visit(key, &payload[..payload.len().min(len)])
        })
    }
    pub fn scan_skipping<F>(&self, from: &[u8], skip: usize, visit: F) -> Result<(), Error>
    where
        F: FnMut(&[u8], &[u8]) -> Step,
    {
        self.walk::<Asc, F>((from, Edge::Included), skip, true, usize::MAX, false, visit)
    }
    pub fn scan_keys_skipping<F>(&self, from: &[u8], skip: usize, mut visit: F) -> Result<(), Error>
    where
        F: FnMut(&[u8]) -> Step,
    {
        self.walk::<Asc, _>((from, Edge::Included), skip, false, 0, false, |key, _| visit(key))
    }
    pub fn scan_keys<F>(&self, from: &[u8], mut visit: F) -> Result<(), Error>
    where
        F: FnMut(&[u8]) -> Step,
    {
        self.walk::<Asc, _>((from, Edge::Included), 0, false, 0, false, |key, _| visit(key))
    }
    pub fn scan_desc<F>(&self, upto: core::ops::Bound<&[u8]>, visit: F) -> Result<(), Error>
    where
        F: FnMut(&[u8], &[u8]) -> Step,
    {
        self.scan_ordered::<Desc, F>(Edge::of(upto), visit)
    }
    pub fn scan_keys_desc<F>(
        &self,
        upto: core::ops::Bound<&[u8]>,
        mut visit: F,
    ) -> Result<(), Error>
    where
        F: FnMut(&[u8]) -> Step,
    {
        self.walk::<Desc, _>(Edge::of(upto), 0, false, 0, false, |key, _| visit(key))
    }
    pub fn scan_skipping_desc<F>(
        &self,
        upto: core::ops::Bound<&[u8]>,
        skip: usize,
        visit: F,
    ) -> Result<(), Error>
    where
        F: FnMut(&[u8], &[u8]) -> Step,
    {
        self.walk::<Desc, F>(Edge::of(upto), skip, true, usize::MAX, false, visit)
    }
    pub fn scan_local_desc<F>(
        &self,
        upto: core::ops::Bound<&[u8]>,
        most: usize,
        visit: F,
    ) -> Result<(), Error>
    where
        F: FnMut(&[u8], Local<'_>) -> Step,
    {
        self.scan_local_ordered::<Desc, F>(Edge::of(upto), most, visit)
    }
    fn walk<O: Order, F>(
        &self,
        (from, edge): (&[u8], Edge),
        mut skip: usize,
        with_payload: bool,
        most: usize,
        local: bool,
        mut visit: F,
    ) -> Result<(), Error>
    where
        F: FnMut(&[u8], &[u8]) -> Step,
    {
        self.refuse_if_poisoned()?;
        let mut lent = Lent::take();
        let ScanBuffers { batch, seek, next } = &mut lent.0;
        let mut seek = Seek { key: seek, edge };
        let mut next = Seek { key: next, edge: Edge::Included };
        batch.restart(if with_payload && !local { 1 } else { usize::MAX });
        batch.most = most;
        batch.local = with_payload && local;
        batch.copy_most = match (with_payload, local) {
            (false, _) => 0,
            (true, true) => {
                most.max(crate::node::separated::PAYLOAD_MOST).max(crate::node::blob::PAYLOAD_MOST)
            }
            (true, false) => usize::MAX,
        };
        seek.key.clear();
        if edge != Edge::Unbounded {
            seek.key.extend_from_slice(from);
        }
        next.key.clear();
        let mut leaves: u32 = 0;
        let mut hops = Tally(0, &self.scan_hops);
        let mut chunks = Tally(0, &self.scan_chunks);
        let mut refused = Tally(0, &self.scan_chunks_refused);
        let mut absent = Tally(0, &self.scan_absent);
        let mut absent_after_skip = Tally(0, &self.scan_absent_after_skip);
        let mut crossings = Tally(0, &self.scan_desc_crossings);
        let mut crossed_empty = Tally(0, &self.scan_desc_empty);
        let mut link: Option<u64> = None;
        let mut left: Option<(LeafGuard<'_>, u32)> = None;
        loop {
            leaves = leaves.saturating_add(1);
            let mut tries = 0_u32;
            let hopped = match link {
                Some(l) => self.retrying_read(|mode, _| {
                    tries += 1;
                    if tries > 1 {
                        batch.narrow();
                    }
                    match mode {
                        ReadMode::Optimistic => {
                            self.read_leaf_via(l, seek.key.as_slice(), skip, with_payload, batch)
                        }
                        ReadMode::Held => Ok(None),
                    }
                })?,
                None => None,
            };
            let hopped = hopped.filter(|_| left.as_ref().is_none_or(|(g, _)| g.recheck().is_ok()));
            let (bounded, right, guard, frame) = match hopped {
                Some(v) => {
                    hops.0 += 1;
                    v
                }
                None => self.retrying_read(|mode, announced| {
                    tries += 1;
                    if tries > 1 {
                        batch.narrow();
                    }
                    let seek = (seek.key.as_slice(), seek.edge);
                    self.read_one_leaf::<O>(seek, skip, with_payload, batch, mode, announced)
                })?,
            };
            left = Some((guard, frame));
            link = (O::HOPS && right != 0).then_some(right);
            skip -= batch.skipped;
            if batch.local {
                if Self::visit_leaf::<O, F>(batch, &mut visit)? == Step::Stop {
                    return Ok(());
                }
            } else if batch.snap.is_some() {
                if Self::visit_snapshot(batch, with_payload, &mut visit)? == Step::Stop {
                    return Ok(());
                }
            } else {
                for i in 0..batch.len() {
                    let (key, payload) = batch.get(i);
                    if visit(key, payload) == Step::Stop {
                        return Ok(());
                    }
                }
            }
            batch.widen();
            if let Some(missing) = batch.absent.take() {
                absent.0 += 1;
                absent_after_skip.0 += u64::from(batch.len() == 0 && batch.skipped > 0);
                resume_at_absent(&mut next, batch);
                let (held, frame) = left.as_ref().ok_or(Error::Corrupt)?;
                if self.settle_missing::<O, F>(
                    missing,
                    (*frame, held),
                    (batch, &mut next),
                    &mut visit,
                )? == Step::Stop
                {
                    return Ok(());
                }
                core::mem::swap(&mut seek, &mut next);
                (link, left) = (None, None);
                continue;
            }
            if batch.rest.0 < batch.rest.1 {
                let (held, frame) = left.as_ref().ok_or(Error::Corrupt)?;
                match self.rest_of_leaf::<O, F>(held, with_payload, batch, &mut next, &mut visit) {
                    (Rest::Stopped, copied) => {
                        chunks.0 += copied;
                        return Ok(());
                    }
                    (Rest::Drained, copied) => chunks.0 += copied,
                    (Rest::Failed(e), copied) => {
                        chunks.0 += copied;
                        return Err(e);
                    }
                    (Rest::Absent, copied) => {
                        chunks.0 += copied;
                        absent.0 += 1;
                        let missing = batch.absent.take().ok_or(Error::Corrupt)?;
                        if self.settle_missing::<O, F>(
                            missing,
                            (*frame, held),
                            (batch, &mut next),
                            &mut visit,
                        )? == Step::Stop
                        {
                            return Ok(());
                        }
                        core::mem::swap(&mut seek, &mut next);
                        (link, left) = (None, None);
                        continue;
                    }
                    (Rest::Refused, copied) => {
                        chunks.0 += copied;
                        refused.0 += 1;
                        batch.narrow();
                        core::mem::swap(&mut seek, &mut next);
                        (link, left) = (None, None);
                        continue;
                    }
                }
            }
            let Some(edge) = O::beyond(batch.fence.as_slice(), bounded, next.key) else {
                return Ok(());
            };
            next.edge = edge;
            if !O::HOPS {
                crossings.0 += 1;
                crossed_empty.0 += u64::from(batch.fence.is_empty());
            }
            if !O::advanced((next.key.as_slice(), next.edge), (seek.key.as_slice(), seek.edge)) {
                return Err(Error::Livelocked { attempts: leaves });
            }
            core::mem::swap(&mut seek, &mut next);
        }
    }
    fn read_one_leaf<'t, O: Order>(
        &'t self,
        (seek, edge): (&[u8], Edge),
        skip: usize,
        with_payload: bool,
        batch: &mut Batch,
        mode: ReadMode,
        announced: &mut Announced<'t>,
    ) -> Descent<(bool, u64, LeafGuard<'t>, u32)> {
        batch.clear();
        let target = O::target(seek, edge);
        let super::Leaf { latch, guard, frame, .. } = match mode {
            ReadMode::Optimistic => self.descend(target)?,
            ReadMode::Held => self.descend_trailed(target, announced)?,
        };
        let held = match mode {
            ReadMode::Optimistic => None,
            ReadMode::Held => Some(guard.clone().try_shared().inspect_err(|_| {
                announced.on(latch);
                Self::refused_by(latch);
            })?),
        };
        let leaf = held.as_ref().map_or_else(|| NodeRef::new(&guard), NodeRef::shared);
        let (lo, hi) = O::open(&leaf, seek, edge)?;
        batch.skipped = skip.min(hi.saturating_sub(lo));
        let owed = O::pass((lo, hi), batch.skipped);
        if owed.0 < owed.1 {
            leaf.prefix_into(&mut batch.prefix)?;
        }
        let taken = if batch.local {
            let copy =
                batch.leaf.get_or_insert_with(|| Box::new(Node::new(PageKind::Leaf, None, None)));
            match &held {
                Some(h) => **copy = h.get(),
                None => **copy = guard.read()?,
            }
            batch.span = owed;
            batch.rest = (owed.1, owed.1);
            (owed.0, owed.0)
        } else if owed.0 < owed.1 {
            let taken = O::chunk(owed, FIRST_CHUNK);
            batch.rest = O::after_chunk(owed, taken);
            taken
        } else {
            batch.rest = (owed.1, owed.1);
            (owed.0, owed.0)
        };
        leaf.slots_into(taken.0, taken.1, &mut batch.slots)?;
        for k in 0..taken.1 - taken.0 {
            let i = O::nth(taken, k);
            let ends = leaf.entry_into(
                (batch.slots.as_slice(), i - taken.0),
                batch.prefix.as_slice(),
                &mut batch.bytes,
                batch.copy_most,
            )?;
            let holding = held.is_some().then_some(&mut *announced);
            let Some(ends) = self.value_of(batch, ends, &guard, with_payload, holding)? else {
                batch.rest = O::from_entry(owed, i);
                break;
            };
            batch.ends.push(ends);
            if batch.budget == 0 {
                batch.rest = O::after(owed, i);
                break;
            }
        }
        let bounded = O::fence_into(&leaf, &mut batch.fence)?;
        let right = if O::HOPS { leaf.right()? } else { 0 };
        if held.is_none() {
            guard.recheck()?;
        }
        drop(held);
        let _ = latch;
        Ok((bounded, right, guard, frame))
    }
    fn read_leaf_via<'t>(
        &'t self,
        link: u64,
        seek: &[u8],
        skip: usize,
        with_payload: bool,
        batch: &mut Batch,
    ) -> Descent<Option<(bool, u64, LeafGuard<'t>, u32)>> {
        batch.clear();
        let child = ChildRef::from_raw(link);
        let Ok(resolved) = self.resolve(child) else { return Ok(None) };
        let guard =
            resolved.latch.optimistic().inspect_err(|_| Self::refused_by(resolved.latch))?;
        self.confirm(&resolved)?;
        let leaf = NodeRef::new(&guard);
        let (covers, from_start) =
            if leaf.is_leaf()? { leaf.covers_from_start(seek)? } else { (false, false) };
        if !covers {
            guard.recheck()?;
            return Ok(None);
        }
        let at = if from_start { 0 } else { leaf.lower_bound(seek)?.0 };
        let n = leaf.len()?;
        batch.skipped = skip.min(n.saturating_sub(at));
        let at = at + batch.skipped;
        if at < n {
            leaf.prefix_into(&mut batch.prefix)?;
        }
        let snapshot = !batch.local && at < n && {
            use crate::node::{SLOT_BYTES, offsets};
            const { assert!(offsets::DATA_OFFSET == 8) };
            #[allow(clippy::cast_possible_truncation)]
            let heap = (guard.word_at(1)? & 0xFFFF) as usize;
            let (slots_from, slots_to) =
                (offsets::DATA + at * SLOT_BYTES, offsets::DATA + n * SLOT_BYTES);
            if batch.page.len() < crate::PAGE_SIZE {
                batch.page.extend_unfilled(crate::PAGE_SIZE);
            }
            let page = batch.page.as_mut_slice();
            if !guard.words_into(slots_from / 8, slots_to.div_ceil(8), page)
                || !guard.words_into(heap / 8, super::NODE_WORDS, page)
            {
                guard.recheck()?;
                return Err(Stop::Refuse(Error::Corrupt));
            }
            rows_in_copy(batch.page.as_slice(), (at, n), heap, with_payload)
        };
        let end = if snapshot {
            batch.snap = Some((at, n));
            n
        } else if batch.local {
            let copy =
                batch.leaf.get_or_insert_with(|| Box::new(Node::new(PageKind::Leaf, None, None)));
            **copy = guard.read()?;
            batch.span = (at, n);
            n
        } else if at < n {
            crate::calc::chunk_end(at, n, FIRST_CHUNK)
        } else {
            n
        };
        batch.rest = (end, n);
        let copy_to = if batch.local || snapshot { at } else { end };
        leaf.slots_into(at, copy_to, &mut batch.slots)?;
        for i in at..copy_to {
            let ends = leaf.entry_into(
                (batch.slots.as_slice(), i - at),
                batch.prefix.as_slice(),
                &mut batch.bytes,
                batch.copy_most,
            )?;
            let Some(ends) = self.value_of(batch, ends, &guard, with_payload, None)? else {
                batch.rest = (i, n);
                break;
            };
            batch.ends.push(ends);
            if batch.budget == 0 {
                batch.rest = (i + 1, n);
                break;
            }
        }
        let bounded = leaf.upper_fence_into(&mut batch.fence)?;
        let right = leaf.right()?;
        guard.recheck()?;
        Ok(Some((bounded, right, guard, resolved.frame)))
    }
    #[cold]
    #[inline(never)]
    fn rest_of_leaf<O: Order, F>(
        &self,
        guard: &LeafGuard<'_>,
        with_payload: bool,
        batch: &mut Batch,
        next: &mut Seek<'_>,
        visit: &mut F,
    ) -> (Rest, u64)
    where
        F: FnMut(&[u8], &[u8]) -> Step,
    {
        let mut chunk = FIRST_CHUNK;
        let mut copied = 0;
        while batch.rest.0 < batch.rest.1 {
            next.key.clear();
            next.key.extend_from_slice(batch.get(batch.len() - 1).0);
            O::past(&mut next.edge, |byte| next.key.push(byte));
            chunk = crate::calc::next_chunk(chunk);
            copied += 1;
            match self.copy_chunk::<O>(guard, chunk, with_payload, batch) {
                Ok(()) => {}
                Err(Stop::Refuse(e)) => return (Rest::Failed(e), copied),
                Err(_) => return (Rest::Refused, copied),
            }
            for i in 0..batch.len() {
                let (key, payload) = batch.get(i);
                if visit(key, payload) == Step::Stop {
                    return (Rest::Stopped, copied);
                }
            }
            batch.widen();
            if batch.absent.is_some() {
                resume_at_absent(next, batch);
                return (Rest::Absent, copied);
            }
        }
        (Rest::Drained, copied)
    }
    fn copy_chunk<O: Order>(
        &self,
        guard: &LeafGuard<'_>,
        chunk: usize,
        with_payload: bool,
        batch: &mut Batch,
    ) -> Descent<()> {
        batch.clear();
        let leaf = NodeRef::new(guard);
        let owed = batch.rest;
        let taken = O::chunk(owed, chunk);
        let mut rest = O::after_chunk(owed, taken);
        leaf.slots_into(taken.0, taken.1, &mut batch.slots)?;
        for k in 0..taken.1 - taken.0 {
            let i = O::nth(taken, k);
            let ends = leaf.entry_into(
                (batch.slots.as_slice(), i - taken.0),
                batch.prefix.as_slice(),
                &mut batch.bytes,
                batch.copy_most,
            )?;
            let Some(ends) = self.value_of(batch, ends, guard, with_payload, None)? else {
                rest = O::from_entry(owed, i);
                break;
            };
            batch.ends.push(ends);
            if batch.budget == 0 {
                rest = O::after(owed, i);
                break;
            }
        }
        batch.rest = rest;
        Ok(guard.recheck()?)
    }
    fn value_of<'t>(
        &'t self,
        batch: &mut Batch,
        (key_end, payload_end, flags): (u32, u32, u16),
        guard: &LeafGuard<'_>,
        with_payload: bool,
        held: Option<&mut Announced<'t>>,
    ) -> Descent<Option<(u32, u32)>> {
        if !with_payload || flags & crate::node::flags::OUT_OF_LINE == 0 {
            return Ok(Some((key_end, payload_end)));
        }
        let start = batch.ends.as_slice().last().map_or(0, |e| e.1 as usize);
        let (key_end, payload_end) = (key_end as usize, payload_end as usize);
        if flags & crate::node::flags::BLOB != 0 {
            return Self::blob_of(batch, (key_end, payload_end), held.is_some());
        }
        let Some(entry) =
            super::value::Separated::of(&batch.bytes.as_slice()[key_end..payload_end])
        else {
            return Err(if held.is_some() { Stop::Refuse(Error::Corrupt) } else { Stop::Retry });
        };
        let room = batch.most.min(crate::PAGE_SIZE);
        batch.bytes.resize(key_end);
        batch.bytes.extend_unfilled(key_end + room);
        let (head, tail) = batch.bytes.as_mut_slice().split_at_mut(key_end);
        let value = match held {
            Some(announced) => {
                self.separated_held(entry.page, entry.local(), &head[start..], tail, announced)?
            }
            None => self.separated_into(entry.page, entry.local(), &head[start..], guard, tail)?,
        };
        let len = match value {
            super::value::Value::Read(len) => len,
            super::value::Value::Absent(page) => {
                batch.bytes.resize(key_end);
                batch.absent = Some(Missing::Page(page));
                return Ok(None);
            }
        };
        let end = key_end + len.min(room);
        batch.bytes.resize(end);
        batch.budget = batch.budget.saturating_sub(1);
        let (Ok(key_end), Ok(end)) = (u32::try_from(key_end), u32::try_from(end)) else {
            return Err(Stop::Retry);
        };
        Ok(Some((key_end, end)))
    }
}
impl Tree {
    fn blob_of(
        batch: &mut Batch,
        (key_end, payload_end): (usize, usize),
        held: bool,
    ) -> Descent<Option<(u32, u32)>> {
        let Some((reference, kept)) =
            super::value::Blob::of(&batch.bytes.as_slice()[key_end..payload_end])
        else {
            return Err(if held { Stop::Refuse(Error::Corrupt) } else { Stop::Retry });
        };
        batch.bytes.resize(key_end);
        batch.absent = Some(Missing::Blob(reference, kept));
        Ok(None)
    }
}
impl Tree {
    fn settle_missing<O: Order, F>(
        &self,
        missing: Missing,
        (frame, leaf): (u32, &LeafGuard<'_>),
        (batch, next): (&mut Batch, &mut Seek<'_>),
        visit: &mut F,
    ) -> Result<Step, Error>
    where
        F: FnMut(&[u8], &[u8]) -> Step,
    {
        match missing {
            Missing::Page(page) => {
                self.fault_scanned(page, frame, leaf)?;
                Ok(Step::Continue)
            }
            Missing::Blob(reference, kept) => {
                let mut room = Room { bytes: &mut batch.bytes, at: 0, most: batch.most };
                match self.blob_read(next.key.as_slice(), reference, kept.bytes(), &mut room) {
                    Ok(len) => {
                        let step = visit(
                            next.key.as_slice(),
                            &batch.bytes.as_slice()[..len.min(batch.most)],
                        );
                        O::past(&mut next.edge, |byte| next.key.push(byte));
                        Ok(step)
                    }
                    Err(Stop::Refuse(e)) => Err(e),
                    Err(_) => Ok(Step::Continue),
                }
            }
        }
    }
}
struct Room<'b> {
    bytes: &'b mut crate::linebuf::LineBuf<u8>,
    at: usize,
    most: usize,
}
impl super::value::ValueSink for Room<'_> {
    fn sized(&mut self, len: usize) -> &mut [u8] {
        self.bytes.resize(self.at + len.min(self.most));
        &mut self.bytes.as_mut_slice()[self.at..]
    }
}
impl Tree {
    fn visit_snapshot<F>(
        batch: &mut Batch,
        with_payload: bool,
        visit: &mut F,
    ) -> Result<Step, Error>
    where
        F: FnMut(&[u8], &[u8]) -> Step,
    {
        use crate::node::slot_layout::{KEY_LEN, OFFSET, PAYLOAD_LEN};
        use crate::node::{SLOT_BYTES, offsets};
        const { assert!(OFFSET.0 == 0 && KEY_LEN.0 == 2 && PAYLOAD_LEN.0 == 4) };
        let Batch { page, snap, prefix, bytes: key, .. } = batch;
        let Some((from, to)) = snap.take() else { return Ok(Step::Continue) };
        let page = page.as_slice();
        key.clear();
        key.extend_from_slice(prefix.as_slice());
        let kept = key.len();
        for i in from..to {
            let slot = offsets::DATA + i * SLOT_BYTES;
            let Some(&[o0, o1, k0, k1, p0, p1]) = page.get(slot..).and_then(<[u8]>::first_chunk)
            else {
                return Err(Error::Corrupt);
            };
            let at = usize::from(u16::from_le_bytes([o0, o1]));
            let key_len = usize::from(u16::from_le_bytes([k0, k1]));
            let payload_len = usize::from(u16::from_le_bytes([p0, p1]));
            let Some(row) = page.get(at..at + key_len + payload_len) else {
                return Err(Error::Corrupt);
            };
            let (suffix, payload) = row.split_at(key_len);
            key.resize(kept);
            key.extend_unfilled(kept + key_len);
            copy_suffix(&mut key.as_mut_slice()[kept..], suffix);
            if visit(key.as_slice(), if with_payload { payload } else { &[] }) == Step::Stop {
                return Ok(Step::Stop);
            }
        }
        Ok(Step::Continue)
    }
    fn visit_leaf<O: Order, F>(batch: &mut Batch, visit: &mut F) -> Result<Step, Error>
    where
        F: FnMut(&[u8], &[u8]) -> Step,
    {
        let Batch { leaf, bytes, span, most, .. } = batch;
        let Some(node) = leaf.as_deref() else { return Ok(Step::Continue) };
        let span = (span.0, span.1.min(node.len()));
        if span.0 >= span.1 {
            return Ok(Step::Continue);
        }
        if !node.is_well_formed() {
            return Err(Error::Corrupt);
        }
        let prefix = node.prefix();
        for k in 0..span.1 - span.0 {
            let i = O::nth(span, k);
            bytes.clear();
            bytes.extend_from_slice(prefix);
            bytes.extend_from_slice(node.key_at(i));
            let key_end = bytes.len();
            let payload = node.payload_at(i);
            let flags = node.flags_at(i);
            if flags & crate::node::flags::OUT_OF_LINE == 0 {
                bytes.push(LOCAL_INLINE);
                bytes.extend_from_slice(&payload[..payload.len().min(*most)]);
            } else if flags & crate::node::flags::BLOB != 0 {
                let (_, kept) = crate::node::blob::decode(payload).ok_or(Error::Corrupt)?;
                bytes.push(LOCAL_SEPARATED);
                bytes.extend_from_slice(kept);
            } else {
                let (_, kept) = crate::node::separated::decode(payload).ok_or(Error::Corrupt)?;
                bytes.push(LOCAL_SEPARATED);
                bytes.extend_from_slice(kept);
            }
            let (key, rest) = bytes.as_slice().split_at(key_end);
            if visit(key, rest) == Step::Stop {
                return Ok(Step::Stop);
            }
        }
        Ok(Step::Continue)
    }
}
enum Missing {
    Page(crate::PageId),
    Blob(crate::node::blob::Ref, super::value::Kept),
}
enum Rest {
    Stopped,
    Drained,
    Refused,
    Absent,
    Failed(Error),
}
struct Tally<'t>(u64, &'t crate::stats::Stat);
impl Drop for Tally<'_> {
    fn drop(&mut self) {
        if self.0 > 0 {
            self.1.add(self.0);
        }
    }
}
type LeafGuard<'t> = crate::OptimisticGuard<'t, Node, { super::NODE_WORDS }>;
#[inline]
fn copy_suffix(out: &mut [u8], from: &[u8]) {
    if (16..=32).contains(&from.len()) && out.len() == from.len() {
        if let (Some(o), Some(f)) = (out.first_chunk_mut::<16>(), from.first_chunk::<16>()) {
            *o = *f;
        }
        if let (Some(o), Some(f)) = (out.last_chunk_mut::<16>(), from.last_chunk::<16>()) {
            *o = *f;
        }
        return;
    }
    crate::latch::copy_bytes(out, from);
}
fn rows_in_copy(page: &[u8], (from, to): (usize, usize), heap: usize, with_payload: bool) -> bool {
    use crate::node::{
        SLOT_BYTES, flags, offsets,
        slot_layout::{FLAGS, OFFSET},
    };
    const { assert!(OFFSET.0 == 0 && FLAGS.0 == 6) };
    (from..to).all(|i| {
        let at = offsets::DATA + i * SLOT_BYTES;
        page.get(at..).and_then(<[u8]>::first_chunk).is_some_and(|&[o0, o1, _, _, _, _, f0, f1]| {
            usize::from(u16::from_le_bytes([o0, o1])) >= heap
                && !(with_payload && u16::from_le_bytes([f0, f1]) & flags::OUT_OF_LINE != 0)
        })
    })
}
fn resume_at_absent(next: &mut Seek<'_>, batch: &Batch) {
    next.key.clear();
    next.key.extend_from_slice(batch.absent_key());
    next.edge = Edge::Included;
}
impl Tree {
    fn fault_scanned(
        &self,
        page: crate::PageId,
        frame: u32,
        leaf: &LeafGuard<'_>,
    ) -> Result<(), Error> {
        match self.fault_value(page, frame, leaf) {
            Err(Stop::Refuse(e)) => Err(e),
            _ => Ok(()),
        }
    }
}
