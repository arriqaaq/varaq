use super::{Descent, Fresh, Leaf, RETRY_BOUND, Stop, Tree};
use crate::Error;
use crate::bufmgr::pool::PageGuard;
use crate::child::ChildRef;
use crate::node::structure::Split;
use crate::node::{Node, PageKind};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Attempt {
    Inserted,
    Full,
    Mismatch,
    Separated,
    NeedsPage,
}
#[derive(Debug, Clone, Copy)]
pub(super) enum Expect<'a> {
    Anything,
    Exactly(Option<&'a [u8]>),
    Head(&'a [u8]),
    Blob(crate::node::blob::Ref, &'a [u8]),
}
impl Expect<'_> {
    pub(super) fn matches_entry<const W: usize>(
        self,
        entry: Option<(&crate::node::reader::NodeRef<'_, '_, W>, usize)>,
    ) -> crate::Optimistic<bool> {
        Ok(match (self, entry) {
            (Self::Anything, _) => true,
            (Self::Exactly(want), None) => want.is_none(),
            (Self::Exactly(None), Some(_)) | (Self::Head(_), None) | (Self::Blob(..), _) => false,
            (Self::Exactly(Some(want)), Some((node, at))) => node.payload_equals(at, want)?,
            (Self::Head(head), Some((node, at))) => node.payload_starts_with(at, head)?,
        })
    }
    pub(super) fn matches_split<const W: usize>(
        self,
        local: &[u8],
        page: &crate::node::reader::NodeRef<'_, '_, W>,
        at: usize,
    ) -> crate::Optimistic<bool> {
        Ok(match self {
            Self::Anything => true,
            Self::Exactly(None) | Self::Blob(..) => false,
            Self::Exactly(Some(want)) => {
                want.len() >= local.len()
                    && &want[..local.len()] == local
                    && page.payload_equals(at, &want[local.len()..])?
            }
            Self::Head(head) => {
                let here = head.len().min(local.len());
                head[..here] == local[..here]
                    && (head.len() <= local.len()
                        || page.payload_starts_with(at, &head[local.len()..])?)
            }
        })
    }
    pub(super) fn holds(self, node: &Node, key: &[u8]) -> bool {
        match self {
            Self::Anything => true,
            Self::Exactly(want) => {
                let (at, hit) = node.lower_bound(key);
                let current = if hit { Some(node.payload_at(at)) } else { None };
                current == want
            }
            Self::Head(head) => {
                let (at, hit) = node.lower_bound(key);
                hit && node.payload_at(at).starts_with(head)
            }
            Self::Blob(..) => false,
        }
    }
}
impl Tree {
    pub fn insert(&self, key: &[u8], value: &[u8]) -> Result<(), Error> {
        self.modifying(|| self.insert_inner(key, value))
    }
    fn insert_inner(&self, key: &[u8], value: &[u8]) -> Result<(), Error> {
        self.insert_expecting(key, value, Expect::Anything, None).map(|_| ())
    }
    pub fn compare_and_insert(
        &self,
        key: &[u8],
        expected: Option<&[u8]>,
        value: &[u8],
    ) -> Result<bool, Error> {
        self.modifying(|| self.insert_expecting(key, value, Expect::Exactly(expected), None))
    }
    pub fn compare_and_insert_logged(
        &self,
        key: &[u8],
        expected: Option<&[u8]>,
        value: &[u8],
        undo: super::TxnUndo<'_>,
    ) -> Result<bool, Error> {
        self.modifying(|| self.insert_expecting(key, value, Expect::Exactly(expected), Some(undo)))
    }
    pub fn compare_head_and_insert(
        &self,
        key: &[u8],
        head: &[u8],
        value: &[u8],
    ) -> Result<bool, Error> {
        self.modifying(|| self.insert_expecting(key, value, Expect::Head(head), None))
    }
    pub(super) fn insert_expecting(
        &self,
        key: &[u8],
        value: &[u8],
        expect: Expect<'_>,
        undo: Option<super::TxnUndo<'_>>,
    ) -> Result<bool, Error> {
        crate::node::admit_key(key.len())?;
        let staged = self.stage_blob(key, value)?;
        let done = self.insert_staged(key, value, expect, undo, staged);
        if let Some(staged) = staged
            && !matches!(done, Ok(true))
        {
            self.unstage(staged);
        }
        done
    }
    pub(super) fn insert_staged(
        &self,
        key: &[u8],
        value: &[u8],
        expect: Expect<'_>,
        undo: Option<super::TxnUndo<'_>>,
        staged: Option<super::blob::Staged>,
    ) -> Result<bool, Error> {
        match self.retrying(|| self.try_insert(key, value, expect, undo, staged))? {
            Attempt::Inserted => return Ok(true),
            Attempt::Mismatch => return Ok(false),
            Attempt::Full | Attempt::Separated | Attempt::NeedsPage => {}
        }
        self.insert_splitting(key, value, expect, undo, staged)
    }
    fn try_insert(
        &self,
        key: &[u8],
        value: &[u8],
        expect: Expect<'_>,
        undo: Option<super::TxnUndo<'_>>,
        staged: Option<super::blob::Staged>,
    ) -> Descent<Attempt> {
        if staged.is_some() || crate::node::separates(self.separate_above, key.len(), value.len()) {
            return self.try_insert_value(key, value, expect, undo, staged);
        }
        let Leaf { frame, latch, guard, .. } = self.descend_from(key, undo.and_then(|u| u.from))?;
        if self.separate_above != usize::MAX {
            let node = crate::node::reader::NodeRef::new(&guard);
            let (at, hit) = node.lower_bound(key)?;
            if hit && node.slot(at)?.4 & crate::node::flags::OUT_OF_LINE != 0 {
                guard.recheck()?;
                return self.try_insert_value(key, value, expect, undo, None);
            }
        }
        let mut exclusive = guard.upgrade().inspect_err(|_| Self::refused_by(latch))?;
        let held = Self::overwrite_in_place(&mut exclusive, key, value, expect)?;
        let outcome = held.map_or_else(
            || {
                exclusive.update_ranges(|node: &mut Node| {
                    let (at, hit) = node.lower_bound(key);
                    if hit && node.flags_at(at) & crate::node::flags::OUT_OF_LINE != 0 {
                        return ((Attempt::Separated, false), [(0, 0); 2]);
                    }
                    if !expect.holds(node, key) {
                        return ((Attempt::Mismatch, false), [(0, 0); 2]);
                    }
                    let before = node.extent();
                    let (inserted, compacted) = node.insert_reporting(key, value, 0);
                    let ranges =
                        if inserted { node.dirty_ranges(before, compacted) } else { [(0, 0); 2] };
                    let added = node.len() > before.0;
                    ((if inserted { Attempt::Inserted } else { Attempt::Full }, added), ranges)
                })
            },
            |held| (held, false),
        );
        let (outcome, added) = outcome;
        if outcome == Attempt::Inserted {
            let op = super::Op::put(added, key, value, 0);
            let logged = self.logged_op(frame, &exclusive, &op);
            let image = || Self::image_of(&exclusive);
            let part = super::Part::logged(frame, &logged, &image);
            match undo {
                Some(undo) => self.mark_change(&[part], undo),
                None => self.mark_part(&part),
            }
        }
        if outcome == Attempt::Separated {
            drop(exclusive);
            return self.try_insert_value(key, value, expect, undo, None);
        }
        Ok(outcome)
    }
    fn overwrite_in_place<const W: usize>(
        exclusive: &mut crate::latch::ExclusiveGuard<'_, Node, W>,
        key: &[u8],
        value: &[u8],
        expect: Expect<'_>,
    ) -> crate::Optimistic<Option<Attempt>> {
        let node = crate::node::reader::NodeRef::held(exclusive);
        let (at, hit) = node.lower_bound(key)?;
        if !hit {
            return Ok(None);
        }
        let (offset, key_len, payload_len, _, flags) = node.slot(at)?;
        if !Node::replaces_in_place((flags, payload_len), 0, value.len()) {
            return Ok(None);
        }
        if !expect.matches_entry(Some((&node, at)))? {
            return Ok(Some(Attempt::Mismatch));
        }
        let written = exclusive.write_at(offset + key_len, value);
        debug_assert!(written, "a payload inside its page was refused");
        Ok(Some(Attempt::Inserted))
    }
    fn abandon_split(&self, frames: &[u32]) {
        for &frame in frames {
            self.retire(frame, None);
        }
    }
    fn insert_splitting(
        &self,
        key: &[u8],
        value: &[u8],
        expect: Expect<'_>,
        undo: Option<super::TxnUndo<'_>>,
        staged: Option<super::blob::Staged>,
    ) -> Result<bool, Error> {
        let mut refusals = super::Refusals::new();
        loop {
            let kept = crate::node::separated::local_len(self.keep_local, value.len());
            let in_leaf: &[u8] = if let Some(staged) = staged {
                &[0_u8; crate::node::blob::PAYLOAD_MOST]
                    [..crate::node::blob::REFERENCE_BYTES + staged.local]
            } else if crate::node::separates(self.separate_above, key.len(), value.len()) {
                &[0_u8; crate::node::separated::PAYLOAD_MOST]
                    [..crate::node::separated::REFERENCE_BYTES + kept]
            } else {
                value
            };
            let (spent, refused) = match self.split_toward(
                key,
                in_leaf,
                refusals.counted < 2,
                refusals.counted == 0,
            ) {
                Ok(()) => match self.try_insert(key, value, expect, undo, staged) {
                    Ok(Attempt::Inserted) => return Ok(true),
                    Ok(Attempt::Mismatch) => return Ok(false),
                    Ok(Attempt::Full | Attempt::Separated | Attempt::NeedsPage) => {
                        (refusals.other(), false)
                    }
                    Err(Stop::Retry) => {
                        refusals.retry()?;
                        (false, true)
                    }
                    Err(Stop::Misrouted) => (refusals.other(), true),
                    Err(Stop::Refuse(e)) => return Err(e),
                },
                Err(Stop::Retry) => {
                    self.smo_restarts.add(1);
                    refusals.retry()?;
                    (false, true)
                }
                Err(Stop::Misrouted) => {
                    self.smo_restarts.add(1);
                    (refusals.other(), true)
                }
                Err(Stop::Refuse(e)) => return Err(e),
            };
            if spent {
                return Err(Error::Livelocked { attempts: RETRY_BOUND });
            }
            if refused {
                self.between_attempts(&refusals)?;
            }
        }
    }
    fn split_toward(
        &self,
        key: &[u8],
        value: &[u8],
        allow_rebalance: bool,
        allow_fault_sibling: bool,
    ) -> Descent<()> {
        let _in_smo = self.enter_smo();
        let mut path: Vec<super::Level<'_>> = Vec::with_capacity(8);
        self.descend_trailed(key, &mut path)?;
        let last = path.len().checked_sub(1).ok_or(Stop::Retry)?;
        let mut node = path[last].guard.read()?;
        if node.has_room_for(key, value) {
            return Ok(());
        }
        if allow_rebalance && last > 0 && !Self::is_edge_skew(&node, key) {
            let parent = path[last - 1].guard.read()?;
            if let Some(split) = node.split_separator(Some(key))
                && parent.has_room_for(&split.separator, &[0_u8; 8])
                && self.try_rebalance_below(
                    &path[last - 1],
                    &path[last],
                    &parent,
                    key,
                    value,
                    allow_fault_sibling,
                )?
            {
                return Ok(());
            }
        }
        let mut at = last;
        loop {
            let split = node.split_separator(Some(key)).ok_or(Error::EntryTooLarge)?;
            if at == 0 {
                return self.split_root(&path[0], key);
            }
            let parent = path[at - 1].guard.read()?;
            if parent.has_room_for(&split.separator, &[0_u8; 8]) {
                return self.split_below(&path[at - 1], &path[at], key);
            }
            node = parent;
            at -= 1;
        }
    }
    fn is_edge_skew(node: &Node, key: &[u8]) -> bool {
        match node.lower_bound(key) {
            (i, false) if i >= node.len() => true,
            (0, false) => true,
            _ => false,
        }
    }
    fn with_split_scratch<R>(f: impl FnOnce(&mut Node, &mut Node) -> R) -> R {
        std::thread_local! {
            static SCRATCH : core::cell::RefCell < (Node, Node) > =
            core::cell::RefCell::new((Node::new(PageKind::Leaf, None, None),
            Node::new(PageKind::Leaf, None, None),));
        }
        SCRATCH.with(|cell| {
            if let Ok(mut pair) = cell.try_borrow_mut() {
                let (lhs, rhs) = &mut *pair;
                f(lhs, rhs)
            } else {
                let mut lhs = Node::new(PageKind::Leaf, None, None);
                let mut rhs = Node::new(PageKind::Leaf, None, None);
                f(&mut lhs, &mut rhs)
            }
        })
    }
    fn with_rebalance_scratch<R>(
        f: impl FnOnce(&mut Node, &mut Node, &mut Node, &mut Node) -> R,
    ) -> R {
        std::thread_local! {
            static REBALANCE_SCRATCH : core::cell::RefCell < [Node; 4] > =
            core::cell::RefCell::new([Node::new(PageKind::Leaf, None, None),
            Node::new(PageKind::Leaf, None, None), Node::new(PageKind::Leaf, None, None),
            Node::new(PageKind::Inner, None, None),]);
        }
        REBALANCE_SCRATCH.with(|cell| {
            if let Ok(mut arr) = cell.try_borrow_mut() {
                let [left, mid, right, parent] = &mut *arr;
                f(left, mid, right, parent)
            } else {
                let mut left = Node::new(PageKind::Leaf, None, None);
                let mut mid = Node::new(PageKind::Leaf, None, None);
                let mut right = Node::new(PageKind::Leaf, None, None);
                let mut parent = Node::new(PageKind::Inner, None, None);
                f(&mut left, &mut mid, &mut right, &mut parent)
            }
        })
    }
    fn with_rebalance_images<R>(
        f: impl FnOnce(&mut Vec<u8>, &mut Vec<u8>, &mut Vec<u8>) -> R,
    ) -> R {
        std::thread_local! {
            static REBALANCE_IMGS : core::cell::RefCell < [Vec < u8 >; 3] > = const {
            core::cell::RefCell::new([Vec::new(), Vec::new(), Vec::new()]) };
        }
        REBALANCE_IMGS.with(|cell| {
            if let Ok(mut arr) = cell.try_borrow_mut() {
                let [left, right, parent] = &mut *arr;
                f(left, right, parent)
            } else {
                let (mut left, mut right, mut parent) = (Vec::new(), Vec::new(), Vec::new());
                f(&mut left, &mut right, &mut parent)
            }
        })
    }
    fn sibling_under(
        parent_node: &Node,
        child: ChildRef,
        key: &[u8],
    ) -> Option<(usize, ChildRef, bool, bool)> {
        if parent_node.is_empty() {
            return None;
        }
        let pos = parent_node.lower_bound(key).0;
        if pos < parent_node.len() {
            let raw: [u8; 8] = parent_node.payload_at(pos).try_into().ok()?;
            if u64::from_le_bytes(raw) != child.raw() {
                return None;
            }
            let right_was_upper = pos + 1 >= parent_node.len();
            let right_raw = if right_was_upper {
                parent_node.upper()
            } else {
                let b: [u8; 8] = parent_node.payload_at(pos + 1).try_into().ok()?;
                u64::from_le_bytes(b)
            };
            Some((pos, ChildRef::from_raw(right_raw), true, right_was_upper))
        } else {
            if parent_node.upper() != child.raw() {
                return None;
            }
            let left_pos = parent_node.len() - 1;
            let b: [u8; 8] = parent_node.payload_at(left_pos).try_into().ok()?;
            Some((left_pos, ChildRef::from_raw(u64::from_le_bytes(b)), false, true))
        }
    }
    fn try_rebalance_below(
        &self,
        parent: &super::Level<'_>,
        child: &super::Level<'_>,
        parent_snapshot: &Node,
        key: &[u8],
        value: &[u8],
        allow_fault_sibling: bool,
    ) -> Descent<bool> {
        enum Plan {
            Redistribute,
            TwoToThree { new_right_hint: usize },
        }
        let Some((_, cand_sib, _, _)) = Self::sibling_under(parent_snapshot, child.child, key)
        else {
            return Ok(false);
        };
        let Some(cand_sib_page) = cand_sib.page_id() else {
            return Ok(false);
        };
        if self.translation.lookup(cand_sib_page).ok().flatten().is_none() {
            if !allow_fault_sibling || self.pool.len() < 16 {
                return Ok(false);
            }
            let route = crate::bufmgr::fault::Route::Parent {
                frame: parent.resolved.frame,
                version: parent.guard.sampled(),
            };
            if self.fault_predictive(cand_sib_page, route).is_err() {
                return Ok(false);
            }
        }
        let Some(cand_sib_frame) = self.translation.lookup(cand_sib_page).ok().flatten() else {
            return Ok(false);
        };
        if self.pool.slot(cand_sib_frame).is_some_and(|s| s.page.is_abandoned()) {
            return Ok(false);
        }
        let mut parent_guard = parent
            .guard
            .clone()
            .upgrade()
            .inspect_err(|_| Self::refused_by(parent.resolved.latch))?;
        self.confirm(&parent.resolved)?;
        let mut child_guard = child
            .guard
            .clone()
            .upgrade()
            .inspect_err(|_| Self::refused_by(child.resolved.latch))?;
        self.confirm(&child.resolved)?;
        let parent_node = parent_guard.get();
        let child_node = child_guard.get();
        if !child_node.is_leaf() {
            return Err(Stop::Retry);
        }
        let Some((left_pos, sib_child, sib_is_right, right_was_upper)) =
            Self::sibling_under(&parent_node, child.child, key)
        else {
            return Err(Stop::Retry);
        };
        let Some(sib_page) = sib_child.page_id() else {
            return Err(Stop::Retry);
        };
        let Some(sib_frame) = self.translation.lookup(sib_page).ok().flatten() else {
            return Err(Stop::Retry);
        };
        if sib_frame == child.resolved.frame || sib_frame == parent.resolved.frame {
            return Err(Stop::Retry);
        }
        let Some(sib_slot) = self.pool.slot(sib_frame) else {
            return Err(Stop::Retry);
        };
        let Ok(mut sib_guard) = sib_slot.page.try_exclusive() else {
            if !sib_slot.page.is_abandoned() {
                Self::refused_by(&sib_slot.page);
            }
            return Err(Stop::Retry);
        };
        if !self.holds_named(sib_frame, sib_page) {
            return Err(Stop::Retry);
        }
        let sib_node = sib_guard.get();
        if !sib_node.is_leaf() {
            return Err(Stop::Retry);
        }
        let (left_node, right_node, left_child, right_child, left_frame, right_frame) =
            if sib_is_right {
                (&child_node, &sib_node, child.child, sib_child, child.resolved.frame, sib_frame)
            } else {
                (&sib_node, &child_node, sib_child, child.child, sib_frame, child.resolved.frame)
            };
        if !left_node.is_left_of(right_node) || left_node.right() != right_child.raw() {
            return Err(Stop::Retry);
        }
        let outcome = Self::with_rebalance_scratch(
            |out_left,
             out_mid,
             out_right,
             new_parent|
             -> Descent<Option<(Plan, Option<Fresh<'_>>, Vec<u8>)>> {
                if let Some(new_sep) =
                    left_node.redistribute_two(right_node, key, value, out_left, out_right)
                {
                    *new_parent = parent_node;
                    let parent_ok = new_parent.remove_slot(left_pos)
                        && new_parent.insert(&new_sep, &left_child.raw().to_le_bytes())
                        && new_parent.len() == parent_node.len()
                        && new_parent.payload_at(left_pos) == left_child.raw().to_le_bytes();
                    if parent_ok {
                        let _ = sib_slot.frame.warm();
                        out_left.set_right(left_node.right());
                        out_right.set_right(right_node.right());
                        if sib_is_right {
                            child_guard.overwrite(out_left);
                            sib_guard.overwrite(out_right);
                        } else {
                            sib_guard.overwrite(out_left);
                            child_guard.overwrite(out_right);
                        }
                        parent_guard.overwrite(new_parent);
                        return Ok(Some((Plan::Redistribute, None, Vec::new())));
                    }
                }
                if let Some((sep1, sep2)) =
                    left_node.split_two_to_three(right_node, out_left, out_mid, out_right)
                {
                    let target_fits = if key <= sep1.as_slice() {
                        out_left.has_room_for(key, value)
                    } else if key <= sep2.as_slice() {
                        out_mid.has_room_for(key, value)
                    } else {
                        out_right.has_room_for(key, value)
                    };
                    if !target_fits {
                        return Ok(None);
                    }
                    *new_parent = parent_node;
                    let parent_ok = new_parent.remove_slot(left_pos)
                        && new_parent.insert(&sep1, &left_child.raw().to_le_bytes())
                        && new_parent.insert(&sep2, &right_child.raw().to_le_bytes())
                        && new_parent.len() == parent_node.len() + 1
                        && (right_was_upper
                            || new_parent.payload_at(left_pos + 2)
                                == right_child.raw().to_le_bytes());
                    if !parent_ok {
                        return Ok(None);
                    }
                    out_right.set_right(right_node.right());
                    let fresh = match self.allocate(out_right) {
                        Ok(fresh) => fresh,
                        Err(Error::Full { .. } | Error::Livelocked { .. }) => return Ok(None),
                        Err(e) => return Err(Stop::Refuse(e)),
                    };
                    let new_raw = fresh.child().raw();
                    if right_was_upper {
                        new_parent.set_upper(new_raw);
                    } else if !new_parent.replace_payload(left_pos + 2, &new_raw.to_le_bytes()) {
                        self.abandon_split(&[fresh.frame()]);
                        return Err(Stop::Refuse(Error::Corrupt));
                    }
                    let _ = sib_slot.frame.warm();
                    out_mid.set_right(new_raw);
                    out_left.set_right(right_child.raw());
                    if sib_is_right {
                        sib_guard.overwrite(out_mid);
                        child_guard.overwrite(out_left);
                    } else {
                        child_guard.overwrite(out_mid);
                        sib_guard.overwrite(out_left);
                    }
                    parent_guard.overwrite(new_parent);
                    let alloc_img = Self::image_of_node(out_right);
                    let hint_slot = if right_was_upper { new_parent.len() } else { left_pos + 2 };
                    return Ok(Some((
                        Plan::TwoToThree { new_right_hint: hint_slot },
                        Some(fresh),
                        alloc_img,
                    )));
                }
                Ok(None)
            },
        )?;
        let Some((plan, fresh, alloc_img)) = outcome else {
            return Err(Stop::Retry);
        };
        Self::with_rebalance_images(|left_img, right_img, parent_img| {
            if sib_is_right {
                Self::image_of_into(&child_guard, left_img);
                Self::image_of_into(&sib_guard, right_img);
            } else {
                Self::image_of_into(&sib_guard, left_img);
                Self::image_of_into(&child_guard, right_img);
            }
            Self::image_of_into(&parent_guard, parent_img);
            match plan {
                Plan::Redistribute => {
                    self.mark_smo(
                        &[
                            (left_frame, left_img.as_slice()),
                            (right_frame, right_img.as_slice()),
                            (parent.resolved.frame, parent_img.as_slice()),
                        ],
                        0,
                    );
                    drop(sib_guard);
                    drop(child_guard);
                    drop(parent_guard);
                    Ok(true)
                }
                Plan::TwoToThree { new_right_hint } => {
                    let fresh = fresh.ok_or(Stop::Refuse(Error::Corrupt))?;
                    let new_page = fresh.child();
                    self.mark_smo(
                        &[
                            (left_frame, left_img.as_slice()),
                            (right_frame, right_img.as_slice()),
                            (fresh.frame(), &alloc_img),
                            (parent.resolved.frame, parent_img.as_slice()),
                        ],
                        0,
                    );
                    drop(fresh);
                    drop(sib_guard);
                    drop(child_guard);
                    drop(parent_guard);
                    self.record_parent_hint(parent.child, new_page, new_right_hint);
                    Ok(true)
                }
            }
        })
    }
    fn split_root(&self, root: &super::Level<'_>, key: &[u8]) -> Descent<()> {
        let root_ref = root.child;
        let root_node = root.guard.read()?;
        let is_leaf = root_node.is_leaf();
        let (split, allocated_page, kept, allocated_image) =
            Self::with_split_scratch(|lhs, rhs| -> Descent<_> {
                let split = root_node.split_for(Some(key), lhs, rhs).ok_or(Error::EntryTooLarge)?;
                let (allocated, kept, allocated_image) = if is_leaf {
                    rhs.set_right(root_node.right());
                    let right = self.allocate(rhs)?;
                    lhs.set_right(right.child().raw());
                    (right, *lhs, Self::image_of_node(rhs))
                } else {
                    (self.allocate(lhs)?, *rhs, Self::image_of_node(lhs))
                };
                Ok((split, allocated, kept, allocated_image))
            })?;
        let allocated = allocated_page.child();
        let mut parent =
            Node::new(PageKind::Inner, root_node.lower_fence(), root_node.upper_fence());
        let (below, above) = if is_leaf { (root_ref, allocated) } else { (allocated, root_ref) };
        if !parent.insert(&split.separator, &below.raw().to_le_bytes()) {
            self.abandon_split(&[allocated_page.frame()]);
            return Err(Stop::Refuse(Error::EntryTooLarge));
        }
        parent.set_upper(above.raw());
        let new_root_page = match self.allocate(&parent) {
            Ok(page) => page,
            Err(e) => {
                self.abandon_split(&[allocated_page.frame()]);
                return Err(Stop::Refuse(e));
            }
        };
        let new_root = new_root_page.child();
        let Ok(mut root_pointer) = self.root.exclusive() else {
            Self::refused_by(&self.root);
            self.abandon_split(&[allocated_page.frame(), new_root_page.frame()]);
            return Err(Stop::Retry);
        };
        if root_pointer.get() != root_ref {
            drop(root_pointer);
            self.abandon_split(&[allocated_page.frame(), new_root_page.frame()]);
            return Err(Stop::Retry);
        }
        let Ok(mut root_holder) = root.guard.clone().upgrade() else {
            Self::refused_by(root.resolved.latch);
            drop(root_pointer);
            self.abandon_split(&[allocated_page.frame(), new_root_page.frame()]);
            return Err(Stop::Retry);
        };
        if self.confirm(&root.resolved).is_err() {
            drop(root_holder);
            drop(root_pointer);
            self.abandon_split(&[allocated_page.frame(), new_root_page.frame()]);
            return Err(Stop::Retry);
        }
        root_holder.set(kept);
        let kept_image = Self::image_of(&root_holder);
        let new_root_image = Self::image_of_node(&parent);
        self.mark_smo(
            &[
                (root.resolved.frame, &kept_image),
                (allocated_page.frame(), &allocated_image),
                (new_root_page.frame(), &new_root_image),
            ],
            new_root.page_id().map_or(0, crate::PageId::get),
        );
        drop(allocated_page);
        drop(new_root_page);
        drop(root_holder);
        root_pointer.set(new_root);
        drop(root_pointer);
        self.record_parent_hint(new_root, below, 0);
        self.record_parent_hint(new_root, above, 1);
        Ok(())
    }
    fn split_inner(
        &self,
        parent_guard: &mut PageGuard<'_>,
        child_guard: &mut PageGuard<'_>,
        _child: ChildRef,
        split: &Split,
        lhs: &Node,
        rhs: &Node,
    ) -> Descent<(Fresh<'_>, usize)> {
        let left = self.allocate(lhs)?;
        child_guard.overwrite(rhs);
        if !parent_guard
            .update(|n: &mut Node| n.insert(&split.separator, &left.child().raw().to_le_bytes()))
        {
            return Err(Stop::Refuse(Error::Corrupt));
        }
        let at = parent_guard.get().lower_bound(&split.separator).0;
        Ok((left, at))
    }
    fn split_leaf(
        &self,
        parent_guard: &mut PageGuard<'_>,
        child_guard: &mut PageGuard<'_>,
        child: ChildRef,
        key: &[u8],
        split: &Split,
        lhs: &mut Node,
        rhs: &mut Node,
    ) -> Descent<(Fresh<'_>, usize)> {
        let named_at = parent_guard.get().lower_bound(key).0;
        let was_upper = named_at >= parent_guard.get().len();
        rhs.set_right(child_guard.get().right());
        let right = self.allocate(rhs)?;
        lhs.set_right(right.child().raw());
        child_guard.overwrite(lhs);
        if !parent_guard
            .update(|n: &mut Node| n.insert(&split.separator, &child.raw().to_le_bytes()))
        {
            return Err(Stop::Refuse(Error::Corrupt));
        }
        let repointed = parent_guard.update(|n: &mut Node| {
            if was_upper {
                n.set_upper(right.child().raw());
                true
            } else {
                n.replace_payload(named_at + 1, &right.child().raw().to_le_bytes())
            }
        });
        if !repointed {
            return Err(Stop::Refuse(Error::Corrupt));
        }
        Ok((right, named_at))
    }
    fn split_below(
        &self,
        parent: &super::Level<'_>,
        child: &super::Level<'_>,
        key: &[u8],
    ) -> Descent<()> {
        let mut parent_guard = parent
            .guard
            .clone()
            .upgrade()
            .inspect_err(|_| Self::refused_by(parent.resolved.latch))?;
        self.confirm(&parent.resolved)?;
        let mut child_guard = child
            .guard
            .clone()
            .upgrade()
            .inspect_err(|_| Self::refused_by(child.resolved.latch))?;
        self.confirm(&child.resolved)?;
        let node = parent_guard.get();
        let child_node = child_guard.get();
        let (fresh, at, allocated_image) = Self::with_split_scratch(|lhs, rhs| -> Descent<_> {
            let split = child_node.split_for(Some(key), lhs, rhs).ok_or(Error::EntryTooLarge)?;
            if !node.has_room_for(&split.separator, &[0_u8; 8]) {
                return Err(Stop::Retry);
            }
            let (fresh, at) = if child_node.is_leaf() {
                self.split_leaf(
                    &mut parent_guard,
                    &mut child_guard,
                    child.child,
                    key,
                    &split,
                    lhs,
                    rhs,
                )?
            } else {
                self.split_inner(
                    &mut parent_guard,
                    &mut child_guard,
                    child.child,
                    &split,
                    lhs,
                    rhs,
                )?
            };
            let allocated_image = if child_node.is_leaf() {
                Self::image_of_node(rhs)
            } else {
                Self::image_of_node(lhs)
            };
            Ok((fresh, at, allocated_image))
        })?;
        let new_page = fresh.child();
        let (child_image, parent_image) =
            (Self::image_of(&child_guard), Self::image_of(&parent_guard));
        self.mark_smo(
            &[
                (child.resolved.frame, &child_image),
                (fresh.frame(), &allocated_image),
                (parent.resolved.frame, &parent_image),
            ],
            0,
        );
        drop(fresh);
        drop(child_guard);
        drop(parent_guard);
        self.record_parent_hint(parent.child, new_page, at);
        Ok(())
    }
}
