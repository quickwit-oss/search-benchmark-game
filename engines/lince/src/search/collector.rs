//! Collectors: count without scores, top-k with a heap (score descending,
//! ties by ascending doc id, D43) and top-k plus the total count (D06).
//! `top_k` prunes (D05, D50); the exhaustive collectors over the scorer tree
//! are the reference of the fast paths in [`super::counting`] and of the tests.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use super::{Scorer, build, leaves, pruning};
use crate::index::{Index, TERMINATED};
use crate::query::Query;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    pub doc: u32,
    pub score: f32,
}

impl Hit {
    /// Ranking order: `Less` means `self` ranks before `other`.
    fn rank_cmp(&self, other: &Hit) -> Ordering {
        other
            .score
            .total_cmp(&self.score)
            .then(self.doc.cmp(&other.doc))
    }
}

/// Heap entry ordered by rank, so the heap root is the worst kept hit.
struct Ranked(Hit);

impl PartialEq for Ranked {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Ranked {}

impl PartialOrd for Ranked {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Ranked {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.rank_cmp(&other.0)
    }
}

/// The `k` best hits seen so far.
pub struct TopK {
    k: usize,
    heap: BinaryHeap<Ranked>,
}

impl TopK {
    pub fn new(k: usize) -> TopK {
        TopK {
            k,
            heap: BinaryHeap::with_capacity(k + 1),
        }
    }

    pub fn push(&mut self, hit: Hit) {
        if self.heap.len() < self.k {
            self.heap.push(Ranked(hit));
        } else if let Some(mut worst) = self.heap.peek_mut()
            && hit.rank_cmp(&worst.0) == Ordering::Less
        {
            *worst = Ranked(hit);
        }
    }

    /// Score a new document must exceed to enter: documents arrive in
    /// ascending doc id order, so one that ties the worst kept hit loses the
    /// tie (D43). `-inf` while fewer than `k` hits are kept, `+inf` if `k == 0`.
    pub fn threshold(&self) -> f32 {
        if self.heap.len() < self.k {
            f32::NEG_INFINITY
        } else {
            self.heap
                .peek()
                .map_or(f32::INFINITY, |worst| worst.0.score)
        }
    }

    /// Best first.
    pub fn into_sorted(self) -> Vec<Hit> {
        self.heap
            .into_sorted_vec()
            .into_iter()
            .map(|r| r.0)
            .collect()
    }
}

/// Calls `f` with every matching document of `scorer`.
fn for_each_match<S, F>(scorer: &mut S, mut f: F)
where
    S: Scorer + ?Sized,
    F: FnMut(&mut S, u32),
{
    let mut doc = scorer.doc();
    while doc != TERMINATED {
        if scorer.matches() {
            f(&mut *scorer, doc);
        }
        doc = scorer.next();
    }
}

/// Number of matching documents through the scorer tree; nothing is scored.
pub fn count_exhaustive(index: &Index, query: &Query) -> u64 {
    let mut scorer = build(index, query, false);
    let mut count = 0u64;
    for_each_match(&mut *scorer, |_, _| count += 1);
    count
}

/// The `k` best documents, with block-max pruning.
pub fn top_k(index: &Index, query: &Query, k: usize) -> Vec<Hit> {
    if k == 0 {
        return Vec::new();
    }
    match leaves(index, query) {
        Some(leaves) => pruning::top_k(leaves, k),
        None => Vec::new(),
    }
}

/// The `k` best documents, scoring every matching document.
pub fn top_k_exhaustive(index: &Index, query: &Query, k: usize) -> Vec<Hit> {
    top_k_count_exhaustive(index, query, k).0
}

/// The `k` best documents and the number of matching documents, through the
/// scorer tree.
pub fn top_k_count_exhaustive(index: &Index, query: &Query, k: usize) -> (Vec<Hit>, u64) {
    let mut scorer = build(index, query, true);
    let mut top = TopK::new(k);
    let mut count = 0u64;
    for_each_match(&mut *scorer, |s, doc| {
        count += 1;
        top.push(Hit {
            doc,
            score: s.score(),
        });
    });
    (top.into_sorted(), count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(doc: u32, score: f32) -> Hit {
        Hit { doc, score }
    }

    #[test]
    fn keeps_best_with_ties_by_lower_doc() {
        let mut top = TopK::new(3);
        for h in [
            hit(0, 1.0),
            hit(1, 3.0),
            hit(2, 2.0),
            hit(3, 3.0),
            hit(4, 2.0),
            hit(5, 0.5),
        ] {
            top.push(h);
        }
        assert_eq!(
            top.into_sorted(),
            vec![hit(1, 3.0), hit(3, 3.0), hit(2, 2.0)]
        );
    }

    #[test]
    fn fewer_hits_than_k() {
        let mut top = TopK::new(10);
        top.push(hit(7, 1.0));
        top.push(hit(2, 1.0));
        assert_eq!(top.into_sorted(), vec![hit(2, 1.0), hit(7, 1.0)]);
    }

    #[test]
    fn threshold_is_the_worst_kept_score_once_full() {
        let mut top = TopK::new(2);
        assert_eq!(top.threshold(), f32::NEG_INFINITY);
        top.push(hit(0, 2.0));
        assert_eq!(top.threshold(), f32::NEG_INFINITY);
        top.push(hit(1, 1.0));
        assert_eq!(top.threshold(), 1.0);
        // A later document with the threshold score does not enter.
        top.push(hit(2, 1.0));
        assert_eq!(top.into_sorted(), vec![hit(0, 2.0), hit(1, 1.0)]);
        assert_eq!(TopK::new(0).threshold(), f32::INFINITY);
    }

    #[test]
    fn zero_k_keeps_nothing() {
        let mut top = TopK::new(0);
        top.push(hit(1, 1.0));
        assert!(top.into_sorted().is_empty());
    }
}
