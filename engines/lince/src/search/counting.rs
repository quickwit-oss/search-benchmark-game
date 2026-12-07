//! Fast paths of `COUNT` and `TOP_k_COUNT` (contract D06, D07, D12, D51).
//!
//! - Disjunction (no MUST): windows of [`WINDOW`] documents as a bitset of
//!   `u64`. Every SHOULD clause ORs its documents of the window into the
//!   bitset, the MUST_NOT clauses fill a second one that is subtracted in the
//!   same window, and the window adds its `count_ones`.
//! - Conjunction (MUST): leapfrog of the MUST clauses with `advance` over the
//!   skip headers, the rarest first; terms decode only the doc ids of each
//!   block. Phrases join with their approximation and their positions are
//!   checked only on documents that already matched every other MUST clause
//!   and no exact MUST_NOT clause.
//! - `TOP_k_COUNT` is exhaustive and scored in one pass, with the heap of `k`
//!   and the count, and allocates nothing per document: a disjunction adds the
//!   scores of its clauses into a per-window array next to the bitset; a
//!   conjunction scores each match in place.
//!
//! Scores are summed exactly as in the scorer tree (MUST clauses in clause
//! order, plus `0.0` and then the matching SHOULD clauses in clause order), so
//! hits and scores are those of [`super::top_k_count_exhaustive`]. The loops
//! over whole windows have fixed bounds and no branches, so LLVM vectorizes
//! them with `-C target-cpu=native` (D12).

use super::collector::{Hit, TopK};
use super::phrase_scorer;
use super::scorer::{PhraseScorer, Scorer, leapfrog};
use crate::index::{Index, PostingCursor, TERMINATED};
use crate::query::{Clause, Leaf, Query};
use crate::scoring::{self, Bm25};

/// Documents per window of the disjunction bitsets.
pub const WINDOW: u32 = 4096;
const WORDS: usize = WINDOW as usize / 64;

type Bits = [u64; WORDS];

/// One leaf of the query, without the dynamic dispatch of the scorer tree.
enum Node<'a> {
    Term {
        cursor: PostingCursor<'a>,
        df: u32,
        /// Only for scored terms.
        bm25: Option<Bm25>,
    },
    Phrase(PhraseScorer<'a>),
}

impl Node<'_> {
    fn doc(&self) -> u32 {
        match self {
            Node::Term { cursor, .. } => cursor.doc(),
            Node::Phrase(p) => p.doc(),
        }
    }

    fn advance(&mut self, target: u32) -> u32 {
        match self {
            Node::Term { cursor, .. } => cursor.advance(target),
            Node::Phrase(p) => p.advance(target),
        }
    }

    fn cost(&self) -> u64 {
        match self {
            Node::Term { df, .. } => u64::from(*df),
            Node::Phrase(p) => p.cost(),
        }
    }

    fn is_two_phase(&self) -> bool {
        matches!(self, Node::Phrase(_))
    }

    /// Whether the current document really matches; a term always does.
    fn matches(&mut self) -> bool {
        match self {
            Node::Term { .. } => true,
            Node::Phrase(p) => p.matches(),
        }
    }

    /// Score of the current document, as [`super::scorer::TermScorer`] and
    /// [`PhraseScorer`] compute it.
    fn score(&mut self, norms: &[u8]) -> f32 {
        match self {
            Node::Term { cursor, bm25, .. } => bm25
                .as_ref()
                .expect("scored term")
                .score(norms[cursor.doc() as usize], cursor.freq()),
            Node::Phrase(p) => p.score(),
        }
    }

    /// Sets in `bits` the matching documents of `[base, end)`; with `only`,
    /// a two-phase node verifies just the documents set there. Leaves the
    /// node on its first document `>= end`.
    fn fill(&mut self, bits: &mut Bits, base: u32, end: u32, only: Option<&Bits>) {
        match self {
            Node::Term { cursor, .. } => {
                cursor.drain_until(end, |docs, _| {
                    for &d in docs {
                        set(bits, (d - base) as usize);
                    }
                });
            }
            Node::Phrase(p) => {
                while p.doc() < end {
                    let i = (p.doc() - base) as usize;
                    if only.is_none_or(|o| is_set(o, i)) && p.matches() {
                        set(bits, i);
                    }
                    p.next();
                }
            }
        }
    }
}

fn set(bits: &mut Bits, i: usize) {
    bits[i / 64] |= 1 << (i % 64);
}

fn is_set(bits: &Bits, i: usize) -> bool {
    bits[i / 64] >> (i % 64) & 1 != 0
}

/// `bits &= !excluded`, word by word.
fn and_not(bits: &mut Bits, excluded: &Bits) {
    for (b, e) in bits.iter_mut().zip(excluded) {
        *b &= !e;
    }
}

/// Number of set bits.
fn popcount(bits: &Bits) -> u64 {
    bits.iter().map(|w| u64::from(w.count_ones())).sum()
}

/// Leaves of a query, each list in clause order.
struct Nodes<'a> {
    must: Vec<Node<'a>>,
    should: Vec<Node<'a>>,
    must_not: Vec<Node<'a>>,
}

/// Same rules as [`super::leaves`]: a MUST leaf with a term absent from the
/// dictionary empties the query, SHOULD and MUST_NOT ones are dropped, and a
/// query without MUST nor SHOULD matches nothing. With `scores`, MUST and
/// SHOULD terms decode their frequencies; without `scores` the SHOULD leaves
/// next to a MUST clause are not built, since they do not change the count.
fn nodes<'a>(index: &'a Index, query: &Query, scores: bool) -> Option<Nodes<'a>> {
    let has_must = query.clauses.iter().any(|c| matches!(c, Clause::Must(_)));
    let mut must = Vec::new();
    let mut should = Vec::new();
    let mut must_not = Vec::new();
    for clause in &query.clauses {
        match clause {
            Clause::Must(leaf) => must.push(node(index, leaf, scores)?),
            // Next to a MUST, a SHOULD clause only adds to the score.
            Clause::Should(leaf) if scores || !has_must => {
                should.extend(node(index, leaf, scores));
            }
            Clause::Should(_) => {}
            Clause::MustNot(leaf) => must_not.extend(node(index, leaf, false)),
        }
    }
    if must.is_empty() && should.is_empty() {
        return None;
    }
    Some(Nodes {
        must,
        should,
        must_not,
    })
}

fn node<'a>(index: &'a Index, leaf: &Leaf, scores: bool) -> Option<Node<'a>> {
    match leaf {
        Leaf::Term(term) => {
            let info = index.find_term(term.as_bytes())?;
            let (cursor, bm25) = if scores {
                let idf = scoring::idf(u64::from(info.df), u64::from(index.num_docs()));
                (index.postings(&info), Some(Bm25::new(idf, index.avgdl())))
            } else {
                (index.doc_postings(&info), None)
            };
            Some(Node::Term {
                cursor,
                df: info.df,
                bm25,
            })
        }
        Leaf::Phrase(terms) => phrase_scorer(index, terms).map(Node::Phrase),
    }
}

/// Number of matching documents; nothing is scored.
pub fn count(index: &Index, query: &Query) -> u64 {
    let Some(Nodes {
        must,
        should,
        must_not,
    }) = nodes(index, query, false)
    else {
        return 0;
    };
    let lead = if must.is_empty() { &should } else { &must };
    // A single term without exclusions matches its `df` documents.
    if let ([Node::Term { df, .. }], true) = (lead.as_slice(), must_not.is_empty()) {
        return u64::from(*df);
    }
    if must.is_empty() {
        count_disjunction(should, must_not)
    } else {
        count_conjunction(must, must_not)
    }
}

/// The `k` best documents and the number of matching documents, in one
/// exhaustive pass.
pub fn top_k_count(index: &Index, query: &Query, k: usize) -> (Vec<Hit>, u64) {
    let Some(Nodes {
        must,
        should,
        must_not,
    }) = nodes(index, query, true)
    else {
        return (Vec::new(), 0);
    };
    let mut top = TopK::new(k);
    let count = if must.is_empty() {
        scored_disjunction(should, must_not, index.norms(), &mut top)
    } else {
        scored_conjunction(must, should, must_not, index.norms(), &mut top)
    };
    (top.into_sorted(), count)
}

/// Start of the first window with a document of `nodes`, or `None`.
fn next_window(nodes: &[Node<'_>]) -> Option<(u32, u32)> {
    let first = nodes.iter().map(Node::doc).min().unwrap_or(TERMINATED);
    if first == TERMINATED {
        return None;
    }
    let base = first - first % WINDOW;
    Some((base, base.saturating_add(WINDOW)))
}

/// Clears from `bits` the documents of `[base, end)` that match a MUST_NOT
/// clause; phrases verify only the documents still set.
fn subtract(excluded: &mut [Node<'_>], bits: &mut Bits, scratch: &mut Bits, base: u32, end: u32) {
    if excluded.is_empty() {
        return;
    }
    scratch.fill(0);
    for node in excluded {
        node.advance(base);
        node.fill(scratch, base, end, Some(&*bits));
    }
    and_not(bits, scratch);
}

fn count_disjunction(mut should: Vec<Node<'_>>, mut excluded: Vec<Node<'_>>) -> u64 {
    let mut bits: Bits = [0; WORDS];
    let mut scratch: Bits = [0; WORDS];
    let mut total = 0;
    while let Some((base, end)) = next_window(&should) {
        bits.fill(0);
        for node in &mut should {
            node.fill(&mut bits, base, end, None);
        }
        subtract(&mut excluded, &mut bits, &mut scratch, base, end);
        total += popcount(&bits);
    }
    total
}

/// Whether a MUST_NOT clause of the requested kind matches `doc`; called on
/// ascending documents.
fn excluded_by(excluded: &mut [Node<'_>], doc: u32, two_phase: bool) -> bool {
    excluded
        .iter_mut()
        .filter(|n| n.is_two_phase() == two_phase)
        .any(|n| n.advance(doc) == doc && n.matches())
}

/// Calls `f` with every document that matches all of `must` and no clause of
/// `excluded`. Exact MUST_NOT clauses are checked before the phrase
/// verifications, phrase MUST_NOT clauses after them.
fn for_each_conjunction<F>(must: &mut [Node<'_>], excluded: &mut [Node<'_>], mut f: F)
where
    F: FnMut(&mut [Node<'_>], u32),
{
    // Leapfrog and verification order: ascending cost, then clause order.
    let mut order: Vec<usize> = (0..must.len()).collect();
    order.sort_by_key(|&i| (must[i].cost(), i));
    let two_phase: Vec<usize> = order
        .iter()
        .copied()
        .filter(|&i| must[i].is_two_phase())
        .collect();
    let mut target = must[order[0]].doc();
    loop {
        let doc = leapfrog(must, &order, target, |n, t| n.advance(t));
        if doc == TERMINATED {
            return;
        }
        if !excluded_by(excluded, doc, false)
            && two_phase.iter().all(|&i| must[i].matches())
            && !excluded_by(excluded, doc, true)
        {
            f(must, doc);
        }
        target = doc + 1;
    }
}

fn count_conjunction(mut must: Vec<Node<'_>>, mut excluded: Vec<Node<'_>>) -> u64 {
    let mut total = 0;
    for_each_conjunction(&mut must, &mut excluded, |_, _| total += 1);
    total
}

/// Pushes the hits of a window: the documents set in `bits` with their score
/// in `scores`, in ascending order. Only a score above the threshold can
/// enter, since a later document loses ties (D43).
fn collect_window(bits: &Bits, scores: &[f32], base: u32, top: &mut TopK) {
    let mut threshold = top.threshold();
    for (w, &word) in bits.iter().enumerate() {
        let mut word = word;
        while word != 0 {
            let i = w * 64 + word.trailing_zeros() as usize;
            word &= word - 1;
            let score = scores[i];
            if score > threshold {
                top.push(Hit {
                    doc: base + i as u32,
                    score,
                });
                threshold = top.threshold();
            }
        }
    }
}

fn scored_disjunction(
    mut should: Vec<Node<'_>>,
    mut excluded: Vec<Node<'_>>,
    norms: &[u8],
    top: &mut TopK,
) -> u64 {
    let mut bits: Bits = [0; WORDS];
    let mut scratch: Bits = [0; WORDS];
    // Score of each document of the window: `0.0` plus its matching clauses
    // in clause order, as the disjunction scorer sums them.
    let mut scores = vec![0f32; WINDOW as usize];
    let mut total = 0;
    while let Some((base, end)) = next_window(&should) {
        bits.fill(0);
        scores.fill(0.0);
        for node in &mut should {
            match node {
                Node::Term { cursor, bm25, .. } => {
                    let bm25 = bm25.as_ref().expect("scored term");
                    cursor.drain_until(end, |docs, freqs| {
                        for (&d, &f) in docs.iter().zip(freqs) {
                            let i = (d - base) as usize;
                            scores[i] += bm25.score(norms[d as usize], f);
                            set(&mut bits, i);
                        }
                    });
                }
                Node::Phrase(p) => {
                    while p.doc() < end {
                        if p.matches() {
                            let i = (p.doc() - base) as usize;
                            scores[i] += p.score();
                            set(&mut bits, i);
                        }
                        p.next();
                    }
                }
            }
        }
        subtract(&mut excluded, &mut bits, &mut scratch, base, end);
        total += popcount(&bits);
        collect_window(&bits, &scores, base, top);
    }
    total
}

fn scored_conjunction(
    mut must: Vec<Node<'_>>,
    mut should: Vec<Node<'_>>,
    mut excluded: Vec<Node<'_>>,
    norms: &[u8],
    top: &mut TopK,
) -> u64 {
    let mut total = 0;
    let mut threshold = top.threshold();
    for_each_conjunction(&mut must, &mut excluded, |must, doc| {
        total += 1;
        // The MUST clauses in clause order, then `0.0` plus the matching
        // SHOULD clauses in clause order, as the scorer tree sums them.
        let mut score = 0.0f32;
        for node in must.iter_mut() {
            score += node.score(norms);
        }
        let mut optional = 0.0f32;
        for node in &mut should {
            if node.advance(doc) == doc && node.matches() {
                optional += node.score(norms);
            }
        }
        let score = score + optional;
        if score > threshold {
            top.push(Hit { doc, score });
            threshold = top.threshold();
        }
    });
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_helpers() {
        let mut bits: Bits = [0; WORDS];
        for i in [0, 63, 64, 1000, WINDOW as usize - 1] {
            set(&mut bits, i);
        }
        assert!(is_set(&bits, 63) && is_set(&bits, 64) && !is_set(&bits, 65));
        assert_eq!(popcount(&bits), 5);
        let mut excluded: Bits = [0; WORDS];
        set(&mut excluded, 64);
        set(&mut excluded, 65);
        and_not(&mut bits, &excluded);
        assert_eq!(popcount(&bits), 4);
        assert!(!is_set(&bits, 64));
    }

    #[test]
    fn window_hits_enter_in_doc_order() {
        let mut bits: Bits = [0; WORDS];
        let mut scores = vec![0f32; WINDOW as usize];
        for (i, s) in [(3, 1.0), (70, 2.0), (71, 2.0), (4000, 0.5)] {
            set(&mut bits, i);
            scores[i] = s;
        }
        let mut top = TopK::new(2);
        collect_window(&bits, &scores, 8192, &mut top);
        let hits: Vec<(u32, f32)> = top.into_sorted().iter().map(|h| (h.doc, h.score)).collect();
        assert_eq!(hits, vec![(8262, 2.0), (8263, 2.0)]);
    }
}
