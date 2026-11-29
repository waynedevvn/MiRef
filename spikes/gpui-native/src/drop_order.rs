//! Submission-order application of drops and cross-board transfers prepared on worker threads.
use std::collections::BTreeMap;

/// Completed drop results held until every earlier submission is applied, so a fast small drop never
/// lands (and takes the selection and the undo slot) ahead of the large drop submitted before it.
///
/// Stale, unissued or replayed sequence numbers are rejected on arrival so a duplicated or late
/// completion from a previous generation cannot stall the queue, leak memory, or apply twice.
#[derive(Debug)]
pub struct DropOrder<T> {
    next_seq: u64,
    next_apply: u64,
    ready: BTreeMap<u64, T>,
}

impl<T> Default for DropOrder<T> {
    fn default() -> Self {
        Self { next_seq: 0, next_apply: 0, ready: BTreeMap::new() }
    }
}

impl<T> DropOrder<T> {
    /// Reserve the sequence number of a new submission.
    pub fn submit(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        seq
    }

    /// File a finished result and take every result that is now next in submission order. A submission
    /// whose worker failed must still be filed, or the drops after it would wait forever.
    ///
    /// Stale (`seq < next_apply`), unissued (`seq >= next_seq`) or duplicate completions are dropped
    /// immediately (so any RAII staging files inside `value` clean up) and yield an empty list.
    pub fn complete(&mut self, seq: u64, value: T) -> Vec<T> {
        self.try_complete(seq, value).unwrap_or_default()
    }

    /// Like [`Self::complete`], returning `Err(value)` when `seq` is stale, unissued or already filed.
    #[allow(dead_code)]
    pub fn try_complete(&mut self, seq: u64, value: T) -> Result<Vec<T>, T> {
        if !self.is_pending(seq) {
            return Err(value);
        }
        self.ready.insert(seq, value);
        let mut ready = Vec::new();
        while let Some(value) = self.ready.remove(&self.next_apply) {
            ready.push(value);
            self.next_apply = self.next_apply.wrapping_add(1);
        }
        Ok(ready)
    }

    /// Whether `seq` is an outstanding submission that has not yet been filed or applied.
    pub fn is_pending(&self, seq: u64) -> bool {
        seq >= self.next_apply && seq < self.next_seq && !self.ready.contains_key(&seq)
    }

    /// Number of submitted drops that have not yet been released in order.
    #[allow(dead_code)]
    pub fn pending_count(&self) -> usize {
        self.next_seq.saturating_sub(self.next_apply) as usize
    }

    /// Next sequence number waiting to be released.
    #[allow(dead_code)]
    pub fn next_apply(&self) -> u64 {
        self.next_apply
    }

    /// Discard all buffered completions and invalidate every outstanding submission.
    ///
    /// Called when a session closes or replaces its board so buffered `StagedTransfer`s immediately
    /// clean up their staging temp files and late worker replies are rejected as stale.
    pub fn clear(&mut self) {
        self.ready.clear();
        self.next_apply = self.next_seq;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

    #[test]
    fn a_later_drop_lands_after_the_one_submitted_before_it() {
        let mut order = DropOrder::default();
        let (first, second, third) = (order.submit(), order.submit(), order.submit());
        assert_eq!(order.pending_count(), 3);
        // The small second drop finishes first: it must not land before the large first one.
        assert!(order.complete(second, "small").is_empty());
        assert!(order.complete(third, "tiny").is_empty());
        assert_eq!(order.complete(first, "large"), ["large", "small", "tiny"]);
        assert_eq!(order.pending_count(), 0);
        // A later drop needs no earlier one: it applies immediately.
        let fourth = order.submit();
        assert_eq!(order.complete(fourth, "next"), ["next"]);
    }

    #[test]
    fn stale_duplicate_and_unissued_completions_are_rejected() {
        let mut order = DropOrder::default();
        let first = order.submit();
        let second = order.submit();

        // Unissued sequence is rejected.
        assert_eq!(order.try_complete(second + 1, "future"), Err("future"));

        // Duplicate buffered sequence is rejected without overwriting the original.
        assert_eq!(order.try_complete(second, "real-second"), Ok(vec![]));
        assert_eq!(order.try_complete(second, "replayed-second"), Err("replayed-second"));

        // Completing first drains both in order.
        assert_eq!(order.complete(first, "real-first"), ["real-first", "real-second"]);

        // Replaying an already-applied sequence is rejected and leaves the queue clean.
        assert_eq!(order.try_complete(first, "replay-first"), Err("replay-first"));
        assert_eq!(order.try_complete(second, "replay-second"), Err("replay-second"));
        assert_eq!(order.pending_count(), 0);
    }

    #[test]
    fn clear_drops_buffered_values_and_rejects_in_flight_completions() {
        struct DropCounter(Arc<AtomicUsize>);
        impl Drop for DropCounter {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        let dropped = Arc::new(AtomicUsize::new(0));
        let mut order = DropOrder::default();
        let first = order.submit();
        let second = order.submit();

        assert!(order.complete(second, DropCounter(dropped.clone())).is_empty());
        assert_eq!(dropped.load(Ordering::Relaxed), 0);

        order.clear();
        assert_eq!(dropped.load(Ordering::Relaxed), 1, "buffered entry dropped immediately on clear");
        assert_eq!(order.pending_count(), 0);

        // Late completion for `first` is dropped immediately rather than stored or applied.
        assert!(order.complete(first, DropCounter(dropped.clone())).is_empty());
        assert_eq!(dropped.load(Ordering::Relaxed), 2);
    }
}
