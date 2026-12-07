//! Top-k with dynamic pruning (contract D05, D43, D50).
//!
//! Documents are visited in ascending doc id order, so a document enters the
//! heap only if its score is strictly above [`TopK::threshold`]: on a tie the
//! kept hit has the lower doc id. Any range whose bound is `<=` the threshold
//! is skipped. The hits, scores and order are those of the exhaustive top-k:
//! scores are summed exactly as there (MUST clauses in clause order, plus the
//! matching SHOULD clauses in clause order) and only documents that could not
//! enter the heap are skipped.
//!
//! - Without MUST: Block-Max WAND over the SHOULD clauses. With a single
//!   clause it reduces to skipping the blocks whose bound is not above the
//!   threshold.
//! - With MUST: block-max AND. The MUST clauses drive the iteration and skip
//!   the ranges where the sum of the block bounds of every clause, MUST and
//!   SHOULD, is not above the threshold; on a candidate the SHOULD clauses add
//!   their bound until they are evaluated.
//! - MUST_NOT clauses are checked on the candidates that survive the bounds.
//! - A phrase has no block bounds: its bound is `idf · (k1 + 1)` everywhere.

use super::Leaves;
use super::collector::{Hit, TopK};
use super::scorer::{BoxedScorer, leapfrog};
use crate::index::TERMINATED;

/// Relative margin per summand of [`widen`]: `2^-20`.
const MARGIN: f32 = 1.0 / (1u32 << 20) as f32;

/// Upper bound of the `f32` score of a document that matches at most `n`
/// clauses whose bounds add up to `sum`, in any order.
///
/// Every clause score is at most its `f32` bound and `f32` rounding is
/// monotonic, but the score and the bound are sums in different orders, each
/// with up to `n - 1` roundings of relative error `2^-24`. Their ratio stays
/// below `1 + n · 2^-22`, far under the margin `(n + 8) · 2^-20`, whose `+ 8`
/// also covers the rounding of this product. A single clause is its own score
/// bound and needs no margin, so a bound equal to the threshold prunes.
fn widen(sum: f32, n: usize) -> f32 {
    if n <= 1 {
        sum
    } else {
        sum * (1.0 + (n as f32 + 8.0) * MARGIN)
    }
}

/// The `k` best documents (`k > 0`) of the query with these leaves.
pub fn top_k(leaves: Leaves<'_>, k: usize) -> Vec<Hit> {
    let Leaves {
        must,
        should,
        excluded,
    } = leaves;
    let mut top = TopK::new(k);
    if must.is_empty() {
        block_max_wand(should, excluded, &mut top);
    } else {
        block_max_and(must, should, excluded, &mut top);
    }
    top.into_sorted()
}

/// Whether a MUST_NOT clause matches `doc`; called on ascending documents.
fn is_excluded(excluded: &mut Option<BoxedScorer<'_>>, doc: u32) -> bool {
    excluded
        .as_mut()
        .is_some_and(|e| e.advance(doc) == doc && e.matches())
}

/// Block-Max WAND over the SHOULD clauses.
fn block_max_wand(
    mut clauses: Vec<BoxedScorer<'_>>,
    mut excluded: Option<BoxedScorer<'_>>,
    top: &mut TopK,
) {
    let n = clauses.len();
    let max: Vec<f32> = clauses.iter().map(|c| c.max_score()).collect();
    let mut order: Vec<usize> = (0..n).collect();
    loop {
        order.sort_unstable_by_key(|&i| (clauses[i].doc(), i));
        let threshold = top.threshold();

        // Pivot: the first clause, in doc order, at which the bounds of the
        // clauses up to it beat the threshold. A document before its doc only
        // matches clauses before it, whose bounds do not.
        let mut sum = 0.0f32;
        let mut pivot = None;
        for (p, &i) in order.iter().enumerate() {
            if clauses[i].doc() == TERMINATED {
                break;
            }
            sum += max[i];
            if widen(sum, n) > threshold {
                pivot = Some(p);
                break;
            }
        }
        let Some(mut pivot) = pivot else {
            return;
        };
        let doc = clauses[order[pivot]].doc();
        // The clauses on the pivot document join it: no clause after the
        // pivot is on a document before `next`.
        while pivot + 1 < n && clauses[order[pivot + 1]].doc() == doc {
            pivot += 1;
        }
        let next = order
            .get(pivot + 1)
            .map_or(TERMINATED, |&i| clauses[i].doc());

        if threshold > f32::NEG_INFINITY {
            let mut end = TERMINATED;
            let mut sum = 0.0f32;
            for &i in &order[..=pivot] {
                end = end.min(clauses[i].shallow_advance(doc));
                sum += clauses[i].block_max_score();
            }
            if widen(sum, n) <= threshold {
                // In `[doc, end]` the blocks of these clauses cannot beat the
                // threshold, and before `next` no other clause matches.
                let target = next.min(end.saturating_add(1));
                if target == TERMINATED {
                    return;
                }
                for &i in &order[..=pivot] {
                    clauses[i].advance(target);
                }
                continue;
            }
        }

        if clauses[order[0]].doc() != doc {
            for &i in &order[..pivot] {
                clauses[i].advance(doc);
            }
            continue;
        }

        // Exactly the clauses of `order[..=pivot]` are on `doc`.
        if !is_excluded(&mut excluded, doc) {
            let mut score = 0.0f32;
            let mut matched = false;
            for c in &mut clauses {
                if c.doc() == doc && c.matches() {
                    score += c.score();
                    matched = true;
                }
            }
            if matched {
                top.push(Hit { doc, score });
            }
        }
        for &i in &order[..=pivot] {
            clauses[i].next();
        }
    }
}

/// Block-max AND: the MUST clauses lead, the SHOULD clauses only add.
fn block_max_and(
    mut must: Vec<BoxedScorer<'_>>,
    mut should: Vec<BoxedScorer<'_>>,
    mut excluded: Option<BoxedScorer<'_>>,
    top: &mut TopK,
) {
    let n = must.len() + should.len();
    let mut order: Vec<usize> = (0..must.len()).collect();
    order.sort_by_key(|&i| (must[i].cost(), i));
    let two_phase: Vec<usize> = order
        .iter()
        .copied()
        .filter(|&i| must[i].is_two_phase())
        .collect();
    let mut should_bounds = vec![0.0f32; should.len()];

    let mut target = must[order[0]].doc();
    'docs: while target != TERMINATED {
        let threshold = top.threshold();
        let pruning = threshold > f32::NEG_INFINITY;

        // Bounds of every clause over `[target, end]`.
        let mut end = TERMINATED;
        if pruning {
            let mut sum = 0.0f32;
            for s in &mut must {
                end = end.min(s.shallow_advance(target));
                sum += s.block_max_score();
            }
            for (s, bound) in should.iter_mut().zip(&mut should_bounds) {
                end = end.min(s.shallow_advance(target));
                *bound = s.block_max_score();
                sum += *bound;
            }
            if widen(sum, n) <= threshold {
                target = end.saturating_add(1);
                continue;
            }
        }

        let doc = leapfrog(&mut must, &order, target, |s, t| s.advance(t));
        if doc == TERMINATED {
            return;
        }
        if doc > end {
            // Past the range of the bounds: bound the new range first.
            target = doc;
            continue;
        }
        target = doc + 1;

        for &i in &two_phase {
            if !must[i].matches() {
                continue 'docs;
            }
        }
        if is_excluded(&mut excluded, doc) {
            continue;
        }
        let mut must_score = 0.0f32;
        for s in &mut must {
            must_score += s.score();
        }
        let mut should_score = 0.0f32;
        for j in 0..should.len() {
            if pruning {
                // Evaluated part plus the bounds of the clauses still to go.
                let mut bound = must_score + should_score;
                for &b in &should_bounds[j..] {
                    bound += b;
                }
                if widen(bound, n) <= threshold {
                    continue 'docs;
                }
            }
            let s = &mut should[j];
            if s.advance(doc) == doc && s.matches() {
                should_score += s.score();
            }
        }
        top.push(Hit {
            doc,
            score: must_score + should_score,
        });
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;
    use crate::search::Scorer;
    use crate::search::scorer::DisjunctionScorer;

    /// Exact scorer over `(doc, score)` postings cut into blocks of
    /// `BLOCK` postings, each bounded by its largest score. Counts the scores
    /// it computes.
    struct Listed {
        postings: Vec<(u32, f32)>,
        idx: usize,
        block_max: f32,
        scored: Rc<Cell<usize>>,
    }

    const BLOCK: usize = 3;

    impl Listed {
        fn boxed<'a>(postings: &[(u32, f32)], scored: &Rc<Cell<usize>>) -> BoxedScorer<'a> {
            Box::new(Listed {
                postings: postings.to_vec(),
                idx: 0,
                block_max: 0.0,
                scored: Rc::clone(scored),
            })
        }
    }

    impl Scorer for Listed {
        fn doc(&self) -> u32 {
            self.postings.get(self.idx).map_or(TERMINATED, |p| p.0)
        }

        fn next(&mut self) -> u32 {
            self.idx = (self.idx + 1).min(self.postings.len());
            self.doc()
        }

        fn advance(&mut self, target: u32) -> u32 {
            while self.doc() < target {
                self.idx += 1;
            }
            self.doc()
        }

        fn score(&mut self) -> f32 {
            self.scored.set(self.scored.get() + 1);
            self.postings[self.idx].1
        }

        fn cost(&self) -> u64 {
            self.postings.len() as u64
        }

        fn max_score(&self) -> f32 {
            self.postings.iter().map(|p| p.1).fold(0.0, f32::max)
        }

        fn shallow_advance(&mut self, target: u32) -> u32 {
            match self
                .postings
                .chunks(BLOCK)
                .find(|b| b.last().unwrap().0 >= target)
            {
                Some(block) => {
                    self.block_max = block.iter().map(|p| p.1).fold(0.0, f32::max);
                    block.last().unwrap().0
                }
                None => {
                    self.block_max = 0.0;
                    TERMINATED
                }
            }
        }

        fn block_max_score(&self) -> f32 {
            self.block_max
        }
    }

    type Lists = Vec<Vec<(u32, f32)>>;

    fn leaves<'a>(must: &Lists, should: &Lists, not: &Lists, c: &Rc<Cell<usize>>) -> Leaves<'a> {
        let boxed = |lists: &Lists| -> Vec<BoxedScorer<'a>> {
            lists.iter().map(|l| Listed::boxed(l, c)).collect()
        };
        let mut not = boxed(not);
        let excluded = match not.len() {
            0 => None,
            1 => not.pop(),
            _ => Some(Box::new(DisjunctionScorer::new(not)) as BoxedScorer<'a>),
        };
        Leaves {
            must: boxed(must),
            should: boxed(should),
            excluded,
        }
    }

    /// Exhaustive evaluation with the same summation order.
    fn expected(must: &Lists, should: &Lists, not: &Lists, k: usize) -> Vec<Hit> {
        let score_in = |l: &Vec<(u32, f32)>, d: u32| l.iter().find(|p| p.0 == d).map(|p| p.1);
        let mut hits = Vec::new();
        for d in 0..200u32 {
            if not.iter().any(|l| score_in(l, d).is_some()) {
                continue;
            }
            let mut must_score = 0.0f32;
            if must.iter().any(|l| score_in(l, d).is_none()) {
                continue;
            }
            for l in must {
                must_score += score_in(l, d).unwrap();
            }
            let mut should_score = 0.0f32;
            let mut any = false;
            for l in should {
                if let Some(s) = score_in(l, d) {
                    should_score += s;
                    any = true;
                }
            }
            if must.is_empty() && !any {
                continue;
            }
            hits.push(Hit {
                doc: d,
                score: must_score + should_score,
            });
        }
        hits.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.doc.cmp(&b.doc)));
        hits.truncate(k);
        hits
    }

    #[test]
    fn single_clause_skips_blocks_that_tie_the_threshold() {
        // Four blocks of score 1.0, except doc 12 (third block) with 2.0.
        let list: Vec<(u32, f32)> = (0..12)
            .map(|d| (d * 2, if d == 6 { 2.0 } else { 1.0 }))
            .collect();
        let none: Lists = Vec::new();
        let one: Lists = vec![list];
        for (must, should) in [(&one, &none), (&none, &one)] {
            let scored = Rc::new(Cell::new(0));
            let hits = top_k(leaves(must, should, &none, &scored), 3);
            assert_eq!(hits, expected(must, should, &none, 3));
            // The first block fills the heap with threshold 1.0; the second
            // and fourth blocks only tie it and are skipped.
            assert_eq!(scored.get(), 6);
        }
    }

    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: u64) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            (z ^ (z >> 31)) % n
        }

        /// Postings with scores from a small set, so sums tie often.
        fn list(&mut self) -> Vec<(u32, f32)> {
            const SCORES: [f32; 5] = [0.25, 0.5, 1.0, 1.0, 2.0];
            let density = 1 + self.below(6);
            let mut list = Vec::new();
            for d in 0..200u32 {
                if self.below(8) < density {
                    list.push((d, SCORES[self.below(5) as usize]));
                }
            }
            list
        }

        fn lists(&mut self, max: u64) -> Lists {
            (0..self.below(max + 1)).map(|_| self.list()).collect()
        }
    }

    #[test]
    fn random_shapes_match_exhaustive() {
        let mut rng = Rng(0x6b32_2d30_32);
        for _ in 0..2000 {
            let must = rng.lists(3);
            let should = rng.lists(4);
            let not = rng.lists(2);
            if must.is_empty() && should.is_empty() {
                continue;
            }
            for k in [1, 3, 10, 50] {
                let scored = Rc::new(Cell::new(0));
                let hits = top_k(leaves(&must, &should, &not, &scored), k);
                assert_eq!(hits, expected(&must, &should, &not, k));
            }
        }
    }

    #[test]
    fn widen_bounds_reordered_sums() {
        assert_eq!(widen(1.5, 1), 1.5);
        let values = [0.1f32, 3.7e-3, 12.9, 0.33, 7.0e-2, 5.5];
        let forward = values.iter().fold(0.0f32, |s, &v| s + v);
        let backward = values.iter().rev().fold(0.0f32, |s, &v| s + v);
        assert!(widen(forward, values.len()) > backward);
        assert!(widen(backward, values.len()) > forward);
    }
}
