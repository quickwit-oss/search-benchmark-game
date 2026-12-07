//! Top-k with block-max pruning against the exhaustive top-k over a seeded
//! synthetic corpus: lists span many blocks of 128 and most documents are
//! short, so scores repeat and ties at the heap threshold are common. Every
//! query form of §4.2 must give exactly the same hits, scores and order.

use std::fs;
use std::path::PathBuf;

use lince::index::{Index, IndexWriter, TERMINATED};
use lince::query;
use lince::scoring::{self, Bm25};
use lince::search::{top_k, top_k_exhaustive};

const NUM_DOCS: usize = 8000;
const VOCAB: u64 = 40;
const SEED: u64 = 0x6b32_2d30_32;
const RANDOM_QUERIES: usize = 500;

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }

    fn word(&mut self) -> String {
        // Minimum of three draws: small K is very frequent, so the lists of
        // the first words span dozens of blocks.
        let k = self
            .below(VOCAB)
            .min(self.below(VOCAB))
            .min(self.below(VOCAB));
        format!("w{k}")
    }
}

/// Mostly short documents of a few fixed lengths, so many documents share
/// norm and term frequency and score the same; a few long ones and a
/// repeated pattern for phrases with repeated terms.
fn corpus(rng: &mut Rng) -> Vec<String> {
    (0..NUM_DOCS)
        .map(|i| {
            if i % 211 == 0 {
                return String::new();
            }
            let len = match rng.below(10) {
                0..=6 => [2, 3, 4, 6][rng.below(4) as usize],
                7 | 8 => 8 + rng.below(20),
                _ => 40 + rng.below(200),
            };
            let mut words: Vec<String> = (0..len).map(|_| rng.word()).collect();
            if i % 53 == 0 {
                words.extend(["w1", "w1", "w2"].map(String::from));
            }
            words.join(" ")
        })
        .collect()
}

fn build_index(texts: &[String], name: &str) -> (Index, PathBuf) {
    let dir = std::env::temp_dir().join(format!("lince-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let mut writer = IndexWriter::create(&dir, lince::index::DEFAULT_MEMORY_BUDGET).unwrap();
    for (i, text) in texts.iter().enumerate() {
        writer
            .add_document(&format!("https://en.wikipedia.org/wiki/Doc_{i}"), text)
            .unwrap();
    }
    writer.finish().unwrap();
    (Index::open(&dir).unwrap(), dir)
}

fn random_term(rng: &mut Rng) -> String {
    if rng.below(15) == 0 {
        "absent".to_string()
    } else {
        rng.word()
    }
}

/// A phrase of 2 or 3 tokens, usually taken from a document so it matches.
fn random_phrase(rng: &mut Rng, texts: &[String]) -> String {
    let len = 2 + rng.below(2) as usize;
    let doc: Vec<&str> = texts[rng.below(texts.len() as u64) as usize]
        .split(' ')
        .filter(|w| !w.is_empty())
        .collect();
    let words: Vec<String> = if rng.below(4) != 0 && doc.len() >= len {
        let start = rng.below((doc.len() - len + 1) as u64) as usize;
        doc[start..start + len]
            .iter()
            .map(|w| w.to_string())
            .collect()
    } else {
        (0..len).map(|_| random_term(rng)).collect()
    };
    format!("\"{}\"", words.join(" "))
}

/// Every form of §4.2: one term or phrase, SHOULD only, MUST only, MUST with
/// SHOULD, each with or without MUST_NOT, and only MUST_NOT.
fn random_query(rng: &mut Rng, texts: &[String]) -> String {
    let n = 1 + rng.below(5);
    let mut clauses = Vec::new();
    for _ in 0..n {
        let prefix = match rng.below(10) {
            0..=3 => "",
            4..=7 => "+",
            _ => "-",
        };
        let leaf = if rng.below(4) == 0 {
            random_phrase(rng, texts)
        } else {
            random_term(rng)
        };
        clauses.push(format!("{prefix}{leaf}"));
    }
    clauses.join(" ")
}

/// Shapes written by hand: single frequent and rare terms, ties, repeated
/// clauses, phrases next to terms.
const FIXED_QUERIES: &[&str] = &[
    "w0",
    "w1",
    "w39",
    "\"w0 w0\"",
    "\"w1 w1 w2\"",
    "w0 w1",
    "w0 w1 w2 w3 w4",
    "w0 w0",
    "w0 -w1",
    "w0 w1 -w2 -w3",
    "w0 \"w1 w2\"",
    "+w0",
    "+w0 +w1",
    "+w0 +w0",
    "+w0 +w1 +w2",
    "+w0 -w1",
    "+w0 w1",
    "+w0 w1 w2 w3",
    "+w1 w0 w0",
    "+w0 +w1 w2 -w3",
    "+\"w0 w1\" w2",
    "+\"w0 w1\" +w2",
    "+w0 \"w0 w1\"",
    "+w5 w0",
    "w0 absent",
    "+w0 absent",
    "-w0",
];

fn check(index: &Index, text: &str) -> usize {
    let query = query::parse(text).unwrap_or_else(|_| panic!("unsupported: {text:?}"));
    let mut largest = 0;
    for k in [10, 100, 1000] {
        let expected = top_k_exhaustive(index, &query, k);
        let pruned = top_k(index, &query, k);
        assert_eq!(pruned.len(), expected.len(), "TOP_{k} {text:?}");
        for (p, e) in pruned.iter().zip(&expected) {
            assert_eq!(p.doc, e.doc, "TOP_{k} {text:?}");
            assert_eq!(p.score.to_bits(), e.score.to_bits(), "TOP_{k} {text:?}");
        }
        largest = expected.len();
    }
    largest
}

#[test]
fn pruned_top_k_equals_exhaustive() {
    let mut rng = Rng(SEED);
    let texts = corpus(&mut rng);
    let (index, dir) = build_index(&texts, "pruning");

    let mut full_top_1000 = 0;
    for text in FIXED_QUERIES {
        if check(&index, text) == 1000 {
            full_top_1000 += 1;
        }
    }
    let mut with_hits = 0;
    for _ in 0..RANDOM_QUERIES {
        let text = random_query(&mut rng, &texts);
        let hits = check(&index, &text);
        if hits > 0 {
            with_hits += 1;
        }
        if hits == 1000 {
            full_top_1000 += 1;
        }
    }
    // The queries must exercise the threshold, not only fill the heap.
    assert!(with_hits > RANDOM_QUERIES / 3, "{with_hits}");
    assert!(full_top_1000 > 20, "{full_top_1000}");
    drop(index);
    fs::remove_dir_all(dir).unwrap();
}

/// Every block bound read through the skip reader bounds the scores of the
/// documents of its block, and the blocks cover the doc ids in order.
#[test]
fn skip_reader_bounds_cover_every_posting() {
    let mut rng = Rng(SEED ^ 1);
    let texts = corpus(&mut rng);
    let (index, dir) = build_index(&texts, "pruning-skips");
    let num_docs = u64::from(index.num_docs());
    let mut multi_block_terms = 0;
    for ord in 0..index.num_terms() {
        let info = index.term_info(ord);
        let bm25 = Bm25::new(scoring::idf(u64::from(info.df), num_docs), index.avgdl());
        let mut cursor = index.postings(&info);
        let mut skips = index.skips(&info);
        let mut term_max = f32::NEG_INFINITY;
        let mut blocks = 0;
        let mut prev_last = None;
        while cursor.doc() != TERMINATED {
            let doc = cursor.doc();
            let last = skips.seek(doc);
            if prev_last != Some(last) {
                blocks += 1;
                prev_last = Some(last);
            }
            assert!(skips.first_doc() <= doc && doc <= last);
            assert_eq!(last, cursor.block_last_doc());
            let score = bm25.score(index.norm(doc), cursor.freq());
            assert!(score <= skips.block_max_score());
            term_max = term_max.max(score);
            cursor.next();
        }
        assert_eq!(term_max, info.max_score);
        assert_eq!(skips.seek(TERMINATED), TERMINATED);
        assert_eq!(skips.block_max_score(), 0.0);
        if blocks > 3 {
            multi_block_terms += 1;
        }
    }
    assert!(multi_block_terms >= 5, "{multi_block_terms}");
    drop(index);
    fs::remove_dir_all(dir).unwrap();
}
