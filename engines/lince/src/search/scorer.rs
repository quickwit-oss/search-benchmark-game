//! Document iterators that score (contract §4.2, §4.3, D07).
//!
//! Every [`Scorer`] walks an *approximation* of its matching documents in
//! ascending doc id order. Exact scorers match on every document they stop at;
//! two-phase ones (phrases and anything containing a phrase in a conjunction)
//! must be confirmed with [`Scorer::matches`] before scoring. Conjunctions
//! align the approximations of all their clauses first and only then run the
//! verifications, so positions are read only for documents that already
//! matched every other required clause.

use crate::index::{Index, PostingCursor, SkipReader, TERMINATED, TermInfo};
use crate::scoring::Bm25;

pub trait Scorer {
    /// Current doc id of the approximation, or [`TERMINATED`].
    fn doc(&self) -> u32;

    /// Moves to the next document of the approximation and returns it.
    fn next(&mut self) -> u32;

    /// Moves to the first document `>= target` and returns it; does not move
    /// if the current document already is.
    fn advance(&mut self, target: u32) -> u32;

    /// Whether the current document really matches. Always true for exact
    /// scorers; two-phase scorers cache the answer per document.
    fn matches(&mut self) -> bool {
        true
    }

    /// Whether [`Scorer::matches`] can return false.
    fn is_two_phase(&self) -> bool {
        false
    }

    /// Score of the current document; only valid after `matches()` is true.
    fn score(&mut self) -> f32;

    /// Upper bound on the number of documents of the approximation.
    fn cost(&self) -> u64;

    /// Upper bound of the score of every document. Without one it is
    /// infinite and nothing is pruned.
    fn max_score(&self) -> f32 {
        f32::INFINITY
    }

    /// Prepares [`Scorer::block_max_score`] for the documents from `target`
    /// on and returns the last doc id `end` it covers: no document in
    /// `[target, end]` scores more. Does not move the documents.
    fn shallow_advance(&mut self, _target: u32) -> u32 {
        TERMINATED
    }

    /// Bound of the range of the last [`Scorer::shallow_advance`].
    fn block_max_score(&self) -> f32 {
        self.max_score()
    }
}

pub type BoxedScorer<'a> = Box<dyn Scorer + 'a>;

/// One term: the documents of its posting list. Its bounds are the block-max
/// scores stored in the index, computed with the same [`Bm25`], so they are
/// exact maxima of the `f32` scores.
pub struct TermScorer<'a> {
    cursor: PostingCursor<'a>,
    skips: SkipReader<'a>,
    bm25: Bm25,
    norms: &'a [u8],
    df: u32,
    max_score: f32,
    block_max: f32,
}

impl<'a> TermScorer<'a> {
    pub fn new(index: &'a Index, info: &TermInfo, bm25: Bm25) -> Self {
        TermScorer {
            cursor: index.postings(info),
            skips: index.skips(info),
            bm25,
            norms: index.norms(),
            df: info.df,
            max_score: info.max_score,
            block_max: info.max_score,
        }
    }
}

impl Scorer for TermScorer<'_> {
    fn doc(&self) -> u32 {
        self.cursor.doc()
    }

    fn next(&mut self) -> u32 {
        self.cursor.next()
    }

    fn advance(&mut self, target: u32) -> u32 {
        self.cursor.advance(target)
    }

    fn score(&mut self) -> f32 {
        let norm = self.norms[self.cursor.doc() as usize];
        self.bm25.score(norm, self.cursor.freq())
    }

    fn cost(&self) -> u64 {
        u64::from(self.df)
    }

    fn max_score(&self) -> f32 {
        self.max_score
    }

    fn shallow_advance(&mut self, target: u32) -> u32 {
        let end = self.skips.seek(target);
        // The skip reader never moves back: if an earlier call left it past
        // `target`, the range `[target, end]` spans several blocks and only
        // the term maximum bounds it.
        self.block_max = if self.skips.first_doc() <= target {
            self.skips.block_max_score()
        } else {
            self.max_score
        };
        end
    }

    fn block_max_score(&self) -> f32 {
        self.block_max
    }
}

/// Moves every scorer of `order` to the first document `>= target` on which
/// all of their approximations stop; returns it or [`TERMINATED`].
pub(crate) fn leapfrog<S, F>(
    items: &mut [S],
    order: &[usize],
    mut target: u32,
    mut advance: F,
) -> u32
where
    F: FnMut(&mut S, u32) -> u32,
{
    'outer: loop {
        if target == TERMINATED {
            return TERMINATED;
        }
        for &i in order {
            let doc = advance(&mut items[i], target);
            if doc != target {
                target = doc;
                continue 'outer;
            }
        }
        return target;
    }
}

/// Exact phrase (slop 0): the approximation is the conjunction of its terms
/// (rarest first) and the verification intersects the shifted positions.
pub struct PhraseScorer<'a> {
    /// Cursors in phrase order; the term at index `i` must be at `start + i`.
    cursors: Vec<PostingCursor<'a>>,
    /// Indices of `cursors` by ascending `df`.
    order: Vec<usize>,
    bm25: Bm25,
    norms: &'a [u8],
    cost: u64,
    doc: u32,
    /// Document whose phrase frequency is in `freq`.
    checked: u32,
    freq: u32,
    /// Start positions of the phrase still possible in the current document.
    starts: Vec<u32>,
}

impl<'a> PhraseScorer<'a> {
    /// `cursors` and `dfs` in phrase order; `bm25` uses the sum of the idf of
    /// the terms.
    pub fn new(cursors: Vec<PostingCursor<'a>>, dfs: &[u32], bm25: Bm25, norms: &'a [u8]) -> Self {
        assert_eq!(cursors.len(), dfs.len());
        assert!(cursors.len() >= 2, "a phrase has at least two terms");
        let mut order: Vec<usize> = (0..cursors.len()).collect();
        order.sort_by_key(|&i| (dfs[i], i));
        let cost = u64::from(dfs[order[0]]);
        let mut scorer = PhraseScorer {
            cursors,
            order,
            bm25,
            norms,
            cost,
            doc: TERMINATED,
            checked: TERMINATED,
            freq: 0,
            starts: Vec::new(),
        };
        let first = scorer.cursors[scorer.order[0]].doc();
        scorer.align(first);
        scorer
    }

    fn align(&mut self, target: u32) -> u32 {
        self.doc = leapfrog(&mut self.cursors, &self.order, target, |c, t| c.advance(t));
        self.doc
    }

    /// Number of occurrences of the phrase in the current document.
    fn phrase_freq(&mut self) -> u32 {
        if self.checked == self.doc {
            return self.freq;
        }
        let lead = self.order[0];
        let offset = lead as u32;
        self.starts.clear();
        self.starts.extend(
            self.cursors[lead]
                .positions()
                .iter()
                .filter(|&&p| p >= offset)
                .map(|&p| p - offset),
        );
        for &i in &self.order[1..] {
            if self.starts.is_empty() {
                break;
            }
            let positions = self.cursors[i].positions();
            intersect_shifted(&mut self.starts, positions, i as u32);
        }
        self.checked = self.doc;
        self.freq = self.starts.len() as u32;
        self.freq
    }
}

/// Keeps the starts `s` of `starts` (ascending) such that `s + offset` is in
/// `positions` (ascending).
pub(crate) fn intersect_shifted(starts: &mut Vec<u32>, positions: &[u32], offset: u32) {
    let mut kept = 0;
    let mut j = 0;
    for k in 0..starts.len() {
        let want = starts[k] + offset;
        while j < positions.len() && positions[j] < want {
            j += 1;
        }
        if j == positions.len() {
            break;
        }
        if positions[j] == want {
            starts[kept] = starts[k];
            kept += 1;
        }
    }
    starts.truncate(kept);
}

impl Scorer for PhraseScorer<'_> {
    fn doc(&self) -> u32 {
        self.doc
    }

    fn next(&mut self) -> u32 {
        if self.doc == TERMINATED {
            return TERMINATED;
        }
        self.align(self.doc + 1)
    }

    fn advance(&mut self, target: u32) -> u32 {
        if self.doc >= target {
            return self.doc;
        }
        self.align(target)
    }

    fn matches(&mut self) -> bool {
        self.doc != TERMINATED && self.phrase_freq() > 0
    }

    fn is_two_phase(&self) -> bool {
        true
    }

    fn score(&mut self) -> f32 {
        let freq = self.phrase_freq();
        self.bm25.score(self.norms[self.doc as usize], freq)
    }

    fn cost(&self) -> u64 {
        self.cost
    }

    /// The phrase is not bounded by blocks: its bound is `idf · (k1 + 1)`,
    /// with the summed idf, over every document.
    fn max_score(&self) -> f32 {
        self.bm25.max_score()
    }
}

/// Documents that match every clause (MUST). The score is the sum of the
/// clause scores in clause order.
pub struct ConjunctionScorer<'a> {
    /// In clause order.
    scorers: Vec<BoxedScorer<'a>>,
    /// Leapfrog order: ascending cost.
    order: Vec<usize>,
    /// Two-phase clauses by ascending cost: verified after alignment.
    two_phase: Vec<usize>,
    doc: u32,
}

impl<'a> ConjunctionScorer<'a> {
    pub fn new(scorers: Vec<BoxedScorer<'a>>) -> Self {
        assert!(!scorers.is_empty());
        let mut order: Vec<usize> = (0..scorers.len()).collect();
        order.sort_by_key(|&i| (scorers[i].cost(), i));
        let two_phase = order
            .iter()
            .copied()
            .filter(|&i| scorers[i].is_two_phase())
            .collect();
        let mut scorer = ConjunctionScorer {
            scorers,
            order,
            two_phase,
            doc: TERMINATED,
        };
        let first = scorer.scorers[scorer.order[0]].doc();
        scorer.align(first);
        scorer
    }

    fn align(&mut self, target: u32) -> u32 {
        self.doc = leapfrog(&mut self.scorers, &self.order, target, |s, t| s.advance(t));
        self.doc
    }
}

impl Scorer for ConjunctionScorer<'_> {
    fn doc(&self) -> u32 {
        self.doc
    }

    fn next(&mut self) -> u32 {
        if self.doc == TERMINATED {
            return TERMINATED;
        }
        self.align(self.doc + 1)
    }

    fn advance(&mut self, target: u32) -> u32 {
        if self.doc >= target {
            return self.doc;
        }
        self.align(target)
    }

    fn matches(&mut self) -> bool {
        if self.doc == TERMINATED {
            return false;
        }
        for &i in &self.two_phase {
            if !self.scorers[i].matches() {
                return false;
            }
        }
        true
    }

    fn is_two_phase(&self) -> bool {
        !self.two_phase.is_empty()
    }

    fn score(&mut self) -> f32 {
        let mut score = 0.0f32;
        for scorer in &mut self.scorers {
            score += scorer.score();
        }
        score
    }

    fn cost(&self) -> u64 {
        self.scorers[self.order[0]].cost()
    }
}

/// Documents that match at least one clause (SHOULD). Exact: it only stops
/// on documents where some clause is confirmed. The score is the sum of the
/// scores of the matching clauses in clause order.
pub struct DisjunctionScorer<'a> {
    /// In clause order.
    scorers: Vec<BoxedScorer<'a>>,
    doc: u32,
}

impl<'a> DisjunctionScorer<'a> {
    pub fn new(scorers: Vec<BoxedScorer<'a>>) -> Self {
        assert!(!scorers.is_empty());
        let mut scorer = DisjunctionScorer {
            scorers,
            doc: TERMINATED,
        };
        scorer.settle();
        scorer
    }

    /// Moves to the smallest approximation document confirmed by a clause.
    fn settle(&mut self) -> u32 {
        loop {
            let doc = self.scorers.iter().map(|s| s.doc()).min().unwrap();
            if doc == TERMINATED {
                self.doc = TERMINATED;
                return TERMINATED;
            }
            let confirmed = self
                .scorers
                .iter_mut()
                .any(|s| s.doc() == doc && s.matches());
            if confirmed {
                self.doc = doc;
                return doc;
            }
            for s in &mut self.scorers {
                if s.doc() == doc {
                    s.next();
                }
            }
        }
    }
}

impl Scorer for DisjunctionScorer<'_> {
    fn doc(&self) -> u32 {
        self.doc
    }

    fn next(&mut self) -> u32 {
        if self.doc == TERMINATED {
            return TERMINATED;
        }
        let doc = self.doc;
        for s in &mut self.scorers {
            if s.doc() == doc {
                s.next();
            }
        }
        self.settle()
    }

    fn advance(&mut self, target: u32) -> u32 {
        if self.doc >= target {
            return self.doc;
        }
        for s in &mut self.scorers {
            if s.doc() < target {
                s.advance(target);
            }
        }
        self.settle()
    }

    fn score(&mut self) -> f32 {
        let doc = self.doc;
        let mut score = 0.0f32;
        for s in &mut self.scorers {
            if s.doc() == doc && s.matches() {
                score += s.score();
            }
        }
        score
    }

    fn cost(&self) -> u64 {
        self.scorers.iter().map(|s| s.cost()).sum()
    }
}

/// Required clauses that decide the match plus optional ones (SHOULD next to
/// a MUST) that only add to the score.
pub struct RequiredOptionalScorer<'a> {
    required: BoxedScorer<'a>,
    optional: BoxedScorer<'a>,
}

impl<'a> RequiredOptionalScorer<'a> {
    pub fn new(required: BoxedScorer<'a>, optional: BoxedScorer<'a>) -> Self {
        RequiredOptionalScorer { required, optional }
    }
}

impl Scorer for RequiredOptionalScorer<'_> {
    fn doc(&self) -> u32 {
        self.required.doc()
    }

    fn next(&mut self) -> u32 {
        self.required.next()
    }

    fn advance(&mut self, target: u32) -> u32 {
        self.required.advance(target)
    }

    fn matches(&mut self) -> bool {
        self.required.matches()
    }

    fn is_two_phase(&self) -> bool {
        self.required.is_two_phase()
    }

    /// Called on ascending documents, so the optional side only moves forward.
    fn score(&mut self) -> f32 {
        let doc = self.required.doc();
        let required = self.required.score();
        let optional = if self.optional.advance(doc) == doc && self.optional.matches() {
            self.optional.score()
        } else {
            0.0
        };
        required + optional
    }

    fn cost(&self) -> u64 {
        self.required.cost()
    }
}

/// Documents of `included` that do not match `excluded` (MUST_NOT). Exact.
pub struct ExclusionScorer<'a> {
    included: BoxedScorer<'a>,
    excluded: BoxedScorer<'a>,
}

impl<'a> ExclusionScorer<'a> {
    pub fn new(included: BoxedScorer<'a>, excluded: BoxedScorer<'a>) -> Self {
        let mut scorer = ExclusionScorer { included, excluded };
        scorer.settle();
        scorer
    }

    fn settle(&mut self) -> u32 {
        let mut doc = self.included.doc();
        while doc != TERMINATED {
            let hit = self.excluded.advance(doc) == doc;
            // An exact exclusion skips the document before any verification.
            let keep = if hit && !self.excluded.is_two_phase() {
                false
            } else {
                self.included.matches() && !(hit && self.excluded.matches())
            };
            if keep {
                break;
            }
            doc = self.included.next();
        }
        doc
    }
}

impl Scorer for ExclusionScorer<'_> {
    fn doc(&self) -> u32 {
        self.included.doc()
    }

    fn next(&mut self) -> u32 {
        if self.included.doc() == TERMINATED {
            return TERMINATED;
        }
        self.included.next();
        self.settle()
    }

    fn advance(&mut self, target: u32) -> u32 {
        if self.included.doc() >= target {
            return self.included.doc();
        }
        self.included.advance(target);
        self.settle()
    }

    fn score(&mut self) -> f32 {
        self.included.score()
    }

    fn cost(&self) -> u64 {
        self.included.cost()
    }
}

/// Matches nothing.
pub struct EmptyScorer;

impl Scorer for EmptyScorer {
    fn doc(&self) -> u32 {
        TERMINATED
    }

    fn next(&mut self) -> u32 {
        TERMINATED
    }

    fn advance(&mut self, _target: u32) -> u32 {
        TERMINATED
    }

    fn matches(&mut self) -> bool {
        false
    }

    fn score(&mut self) -> f32 {
        0.0
    }

    fn cost(&self) -> u64 {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intersect(starts: &[u32], positions: &[u32], offset: u32) -> Vec<u32> {
        let mut starts = starts.to_vec();
        intersect_shifted(&mut starts, positions, offset);
        starts
    }

    #[test]
    fn intersect_shifted_keeps_aligned_starts() {
        assert_eq!(intersect(&[0, 3, 7], &[1, 4, 5, 9], 1), vec![0, 3]);
        assert_eq!(intersect(&[0, 3, 7], &[9], 2), vec![7]);
        assert_eq!(intersect(&[0, 3, 7], &[], 1), Vec::<u32>::new());
        assert_eq!(intersect(&[], &[1, 2], 1), Vec::<u32>::new());
    }

    #[test]
    fn repeated_term_phrase_counts_overlapping_occurrences() {
        // "a a" in "a a a": starts 0 and 1.
        assert_eq!(intersect(&[0, 1, 2], &[0, 1, 2], 1), vec![0, 1]);
    }

    /// Exact scorer over a fixed list of documents with a constant score.
    struct Fixed {
        docs: Vec<u32>,
        idx: usize,
        score: f32,
    }

    impl Fixed {
        fn boxed(docs: &[u32], score: f32) -> BoxedScorer<'static> {
            Box::new(Fixed {
                docs: docs.to_vec(),
                idx: 0,
                score,
            })
        }
    }

    impl Scorer for Fixed {
        fn doc(&self) -> u32 {
            self.docs.get(self.idx).copied().unwrap_or(TERMINATED)
        }

        fn next(&mut self) -> u32 {
            if self.idx < self.docs.len() {
                self.idx += 1;
            }
            self.doc()
        }

        fn advance(&mut self, target: u32) -> u32 {
            while self.doc() < target {
                self.idx += 1;
            }
            self.doc()
        }

        fn score(&mut self) -> f32 {
            self.score
        }

        fn cost(&self) -> u64 {
            self.docs.len() as u64
        }
    }

    fn collect(mut s: BoxedScorer<'_>) -> Vec<(u32, f32)> {
        let mut out = Vec::new();
        while s.doc() != TERMINATED {
            if s.matches() {
                out.push((s.doc(), s.score()));
            }
            s.next();
        }
        out
    }

    #[test]
    fn conjunction_disjunction_and_exclusion() {
        let conj = ConjunctionScorer::new(vec![
            Fixed::boxed(&[1, 2, 5, 9], 1.0),
            Fixed::boxed(&[2, 3, 5, 8, 9], 2.0),
        ]);
        assert_eq!(collect(Box::new(conj)), vec![(2, 3.0), (5, 3.0), (9, 3.0)]);

        let disj =
            DisjunctionScorer::new(vec![Fixed::boxed(&[1, 5], 1.0), Fixed::boxed(&[2, 5], 2.0)]);
        assert_eq!(collect(Box::new(disj)), vec![(1, 1.0), (2, 2.0), (5, 3.0)]);

        let excl =
            ExclusionScorer::new(Fixed::boxed(&[1, 2, 3, 4], 1.0), Fixed::boxed(&[2, 4], 0.0));
        assert_eq!(collect(Box::new(excl)), vec![(1, 1.0), (3, 1.0)]);

        let req_opt = RequiredOptionalScorer::new(
            Fixed::boxed(&[1, 4, 6], 1.0),
            Fixed::boxed(&[2, 4, 7], 0.5),
        );
        assert_eq!(
            collect(Box::new(req_opt)),
            vec![(1, 1.0), (4, 1.5), (6, 1.0)]
        );
    }

    #[test]
    fn empty_lists() {
        let conj = ConjunctionScorer::new(vec![Fixed::boxed(&[1, 2], 1.0), Fixed::boxed(&[], 1.0)]);
        assert!(collect(Box::new(conj)).is_empty());
        let excl = ExclusionScorer::new(Fixed::boxed(&[1], 1.0), Fixed::boxed(&[], 0.0));
        assert_eq!(collect(Box::new(excl)), vec![(1, 1.0)]);
        assert!(collect(Box::new(EmptyScorer)).is_empty());
    }
}
