use super::insert::Expect;
use super::{Descent, Leaf, Tree};
use crate::Error;
use crate::node::Node;
use crate::node::reader::NodeRef;
/// What `Tree::remove_run` removed from one leaf, and where the run goes on.
#[derive(Debug)]
pub(crate) struct Run {
    pub(crate) removed: usize,
    pub(crate) then: Then,
}
#[derive(Debug)]
pub(crate) enum Then {
    /// No key of the run is left past this leaf: the run reached `upto`, `most`, or an entry
    /// `take` refused.
    Done,
    /// The run goes on in the next leaf, from this key.
    Next(Vec<u8>),
    /// The run stopped at this key, whose value is out of line.
    Separated(Vec<u8>),
}
impl Tree {
    pub fn remove(&self, key: &[u8]) -> Result<bool, Error> {
        self.modifying(|| self.remove_inner(key, Expect::Anything))
    }
    pub fn compare_and_remove(&self, key: &[u8], expected: &[u8]) -> Result<bool, Error> {
        self.modifying(|| self.remove_inner(key, Expect::Exactly(Some(expected))))
    }
    /// Removes the entries of one leaf in a run of keys: those of the leaf that holds `from`
    /// with keys from `from` up to, not including, `upto`, at most `most`, in key order. One
    /// descent, one exclusive latch, one change to the node and at most one merge, for the whole
    /// run, where `remove` takes each of those per key. `take` sees each entry before it goes,
    /// under the leaf's latch, and answers whether to remove it; the run ends before the first
    /// it refuses. An entry whose value is out of line ends the run too: its value pages go with
    /// it, which `remove` does.
    ///
    /// LeanStore's `HistoryTree::purgeVersions` purges its version trees a page at a time the
    /// same way. A version store purges in key order, so its runs fill whole leaves.
    pub(crate) fn remove_run(
        &self,
        from: &[u8],
        upto: &[u8],
        most: usize,
        take: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<Run, Error> {
        let mut key = Vec::new();
        self.modifying(|| self.retrying(|| self.try_remove_run(from, upto, most, take, &mut key)))
    }
    fn try_remove_run(
        &self,
        from: &[u8],
        upto: &[u8],
        most: usize,
        take: &mut dyn FnMut(&[u8], &[u8]) -> bool,
        key: &mut Vec<u8>,
    ) -> Descent<Run> {
        let Leaf { child, frame, latch, guard, .. } = self.descend(from)?;
        let mut exclusive = guard.upgrade().inspect_err(|_| Self::refused_by(latch))?;
        let (removed, run, under_full) = exclusive.update(|node: &mut Node| {
            let (start, _) = node.lower_bound(from);
            let mut end = start;
            let mut run = None;
            while end < node.len() && end - start < most {
                key.clear();
                key.extend_from_slice(node.prefix());
                key.extend_from_slice(node.key_at(end));
                if key.as_slice() >= upto {
                    run = Some(Then::Done);
                    break;
                }
                if node.flags_at(end) & crate::node::flags::OUT_OF_LINE != 0 {
                    run = Some(Then::Separated(key.clone()));
                    break;
                }
                if !take(key, node.payload_at(end)) {
                    run = Some(Then::Done);
                    break;
                }
                end += 1;
            }
            let run = run.unwrap_or_else(|| {
                let fence = node.upper_fence();
                if end < node.len() || fence.is_empty() || fence >= upto {
                    Then::Done
                } else {
                    // The leaf holds every key up to its upper fence, which it includes: the
                    // next run starts just past it.
                    let mut next = fence.to_vec();
                    next.push(0);
                    Then::Next(next)
                }
            });
            let removed = node.remove_range(start, end);
            (end - start, run, removed && node.is_under_full())
        });
        if removed > 0 {
            // A tree without a log (a version store's) only marks the frame modified, which
            // `mark_part` does first; a logged tree records the leaf's new image.
            let image = if self.wal.is_some() { Self::image_of(&exclusive) } else { Vec::new() };
            self.mark_part(&super::Part::image(frame, &image));
        }
        drop(exclusive);
        if under_full && let Some(frame) = self.frame_index(child) {
            let _ = self.try_merge(frame);
        }
        Ok(Run { removed, then: run })
    }
    fn remove_inner(&self, key: &[u8], expect: Expect<'_>) -> Result<bool, Error> {
        self.retrying(|| self.try_remove(key, expect))
    }
    fn try_remove(&self, key: &[u8], expect: Expect<'_>) -> Descent<bool> {
        let Leaf { child, frame, latch, guard, .. } = self.descend(key)?;
        let separated = {
            let node = NodeRef::new(&guard);
            let (at, hit) = node.lower_bound(key)?;
            hit && node.slot(at)?.4 & crate::node::flags::OUT_OF_LINE != 0
        };
        if separated {
            if !matches!(expect, Expect::Anything) {
                guard.recheck()?;
                return Ok(false);
            }
            guard.recheck()?;
            let Some((under_full, child)) = self.try_remove_value(key)? else {
                return Err(super::Stop::Retry);
            };
            if under_full && let Some(frame) = self.frame_index(child) {
                let _ = self.try_merge(frame);
            }
            return Ok(true);
        }
        let mut exclusive = guard.upgrade().inspect_err(|_| Self::refused_by(latch))?;
        let (removed, under_full) = exclusive.update(|node: &mut Node| {
            let removed = expect.holds(node, key) && node.remove(key);
            (removed, removed && node.is_under_full())
        });
        if removed {
            let logged = self.logged_op(frame, &exclusive, &super::Op::remove(key));
            self.mark_part(&super::Part::logged(frame, &logged, &|| Self::image_of(&exclusive)));
        }
        drop(exclusive);
        if under_full && let Some(frame) = self.frame_index(child) {
            let _ = self.try_merge(frame);
        }
        Ok(removed)
    }
}
