//! Query evaluation (contract §4.2, §4.3, D05 to D07, D43, D50): builds a
//! tree of [`Scorer`]s from a parsed [`Query`] and runs it through a collector.
//!
//! `TOP_k` prunes with the block-max bounds of the index ([`pruning`]) and
//! returns the same hits as the exhaustive top-k. `COUNT` and `TOP_k_COUNT`
//! take the fast paths of [`counting`] (D06, D51): windows of 4 096 documents
//! as bitsets for disjunctions, intersections on doc ids alone for
//! conjunctions, and one scored pass with the heap and the count. The
//! exhaustive collectors stay as the reference of the tests.

pub mod collector;
pub mod counting;
pub mod pruning;
pub mod scorer;

pub use collector::{Hit, count_exhaustive, top_k, top_k_count_exhaustive, top_k_exhaustive};
pub use counting::{count, top_k_count};
pub use scorer::{BoxedScorer, Scorer};

use crate::index::Index;
use crate::query::{Clause, Leaf, Query};
use crate::scoring::{self, Bm25};
use scorer::{
    ConjunctionScorer, DisjunctionScorer, EmptyScorer, ExclusionScorer, PhraseScorer,
    RequiredOptionalScorer, TermScorer,
};

/// Leaf scorers of a query, each list in clause order.
pub struct Leaves<'a> {
    pub must: Vec<BoxedScorer<'a>>,
    pub should: Vec<BoxedScorer<'a>>,
    /// Disjunction of the MUST_NOT clauses, if any.
    pub excluded: Option<BoxedScorer<'a>>,
}

/// Leaves of `query`, or `None` if it matches nothing.
///
/// A leaf with a term that is not in the dictionary matches nothing: a MUST
/// one empties the whole query, SHOULD and MUST_NOT ones are dropped. A query
/// without MUST or SHOULD clauses matches nothing.
pub fn leaves<'a>(index: &'a Index, query: &Query) -> Option<Leaves<'a>> {
    let mut must = Vec::new();
    let mut should = Vec::new();
    let mut must_not = Vec::new();
    for clause in &query.clauses {
        match clause {
            Clause::Must(leaf) => must.push(leaf_scorer(index, leaf)?),
            Clause::Should(leaf) => should.extend(leaf_scorer(index, leaf)),
            Clause::MustNot(leaf) => must_not.extend(leaf_scorer(index, leaf)),
        }
    }
    if must.is_empty() && should.is_empty() {
        return None;
    }
    let excluded = (!must_not.is_empty()).then(|| disjunction(must_not));
    Some(Leaves {
        must,
        should,
        excluded,
    })
}

/// Scorer of `query`. With `scores == false` the SHOULD clauses next to a
/// MUST are left out, since they do not change which documents match.
pub fn build<'a>(index: &'a Index, query: &Query, scores: bool) -> BoxedScorer<'a> {
    let Some(Leaves {
        must,
        should,
        excluded,
    }) = leaves(index, query)
    else {
        return Box::new(EmptyScorer);
    };
    let matching: BoxedScorer<'a> = if !must.is_empty() {
        let required = conjunction(must);
        if scores && !should.is_empty() {
            Box::new(RequiredOptionalScorer::new(required, disjunction(should)))
        } else {
            required
        }
    } else {
        disjunction(should)
    };
    match excluded {
        None => matching,
        Some(excluded) => Box::new(ExclusionScorer::new(matching, excluded)),
    }
}

fn conjunction(mut scorers: Vec<BoxedScorer<'_>>) -> BoxedScorer<'_> {
    if scorers.len() == 1 {
        scorers.pop().unwrap()
    } else {
        Box::new(ConjunctionScorer::new(scorers))
    }
}

fn disjunction(mut scorers: Vec<BoxedScorer<'_>>) -> BoxedScorer<'_> {
    if scorers.len() == 1 {
        scorers.pop().unwrap()
    } else {
        Box::new(DisjunctionScorer::new(scorers))
    }
}

/// `None` if some term of the leaf is not in the dictionary.
fn leaf_scorer<'a>(index: &'a Index, leaf: &Leaf) -> Option<BoxedScorer<'a>> {
    let num_docs = u64::from(index.num_docs());
    match leaf {
        Leaf::Term(term) => {
            let info = index.find_term(term.as_bytes())?;
            let bm25 = Bm25::new(scoring::idf(u64::from(info.df), num_docs), index.avgdl());
            let scorer: BoxedScorer<'a> = Box::new(TermScorer::new(index, &info, bm25));
            Some(scorer)
        }
        Leaf::Phrase(terms) => {
            let scorer: BoxedScorer<'a> = Box::new(phrase_scorer(index, terms)?);
            Some(scorer)
        }
    }
}

/// Scorer of the phrase `terms` (at least two), or `None` if some term is not
/// in the dictionary.
pub(crate) fn phrase_scorer<'a>(index: &'a Index, terms: &[String]) -> Option<PhraseScorer<'a>> {
    let num_docs = u64::from(index.num_docs());
    let mut infos = Vec::with_capacity(terms.len());
    for term in terms {
        infos.push(index.find_term(term.as_bytes())?);
    }
    // The idf of a phrase is the sum of the idf of its terms, in order.
    let mut idf = 0.0f32;
    for info in &infos {
        idf += scoring::idf(u64::from(info.df), num_docs);
    }
    let cursors = infos.iter().map(|info| index.postings(info)).collect();
    let dfs: Vec<u32> = infos.iter().map(|info| info.df).collect();
    let bm25 = Bm25::new(idf, index.avgdl());
    Some(PhraseScorer::new(cursors, &dfs, bm25, index.norms()))
}
