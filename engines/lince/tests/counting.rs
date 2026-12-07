//! Fast `COUNT` and `TOP_k_COUNT` against the exhaustive scorer tree over a
//! seeded synthetic corpus that spans several windows of 4 096 documents,
//! with dense lists (in most documents), skewed ones, sparse ones and lists
//! clustered in a few windows, so whole windows are empty for some clauses.
//! Every query form of §4.2 must give the same count, and `TOP_k_COUNT` the
//! same hits, scores, order and count.

use std::fs;
use std::path::PathBuf;

use lince::index::{Index, IndexWriter, TERMINATED};
use lince::query;
use lince::search::counting::WINDOW;
use lince::search::{count, count_exhaustive, top_k_count, top_k_count_exhaustive};

const NUM_DOCS: usize = 20_000;
const SEED: u64 = 0x6b32_2d30_33;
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

    /// Skewed vocabulary: small K is frequent.
    fn word(&mut self) -> String {
        format!("w{}", self.below(30).min(self.below(30)))
    }
}

/// Short documents of skewed words plus: `d0` in about 90 % of them and `d1`
/// in half (dense), `s0`..`s49` with 1 % each (sparse), `c0` only in
/// documents 9 000..9 200 and `c1` only in the first and last 100 (clustered),
/// some empty documents and a repeated pattern for phrases with repeated terms.
fn corpus(rng: &mut Rng) -> Vec<String> {
    (0..NUM_DOCS)
        .map(|i| {
            if i % 211 == 0 {
                return String::new();
            }
            let len = 1 + rng.below(10);
            let mut words: Vec<String> = (0..len).map(|_| rng.word()).collect();
            if rng.below(10) != 0 {
                words.insert(rng.below(words.len() as u64 + 1) as usize, "d0".into());
            }
            if rng.below(2) == 0 {
                words.push("d1".into());
            }
            if rng.below(2) == 0 {
                words.push(format!("s{}", rng.below(50)));
            }
            if (9000..9200).contains(&i) {
                words.push("c0".into());
            }
            if !(100..NUM_DOCS - 100).contains(&i) {
                words.push("c1".into());
            }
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
    match rng.below(20) {
        0..=3 => ["d0", "d1"][rng.below(2) as usize].to_string(),
        4..=6 => format!("s{}", rng.below(50)),
        7 | 8 => ["c0", "c1"][rng.below(2) as usize].to_string(),
        9 => "absent".to_string(),
        _ => rng.word(),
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

/// Shapes written by hand: dense, sparse and clustered terms, unions and
/// intersections of them, exclusions of every kind, phrases (two-phase-critic
/// `+"a b" +c` included) and queries that match nothing.
const FIXED_QUERIES: &[&str] = &[
    "d0",
    "s7",
    "c0",
    "\"w1 w1\"",
    "\"w1 w1 w2\"",
    "d0 d1",
    "d0 s3 c0",
    "c0 c1",
    "s1 s2 s3 s4",
    "d0 d0",
    "d0 -d1",
    "d1 -d0",
    "d0 -c0 -c1",
    "c1 -\"w1 w2\"",
    "d1 \"w1 w2\"",
    "\"w1 w2\" -d0",
    "+d0",
    "+d0 +d1",
    "+d0 +d0",
    "+d0 +s5",
    "+c0 +d1",
    "+c0 +c1",
    "+d0 -d1",
    "+d1 -\"w1 w2\"",
    "+d0 s1 s2",
    "+d0 +d1 w0 -c0",
    "+\"w1 w2\" +d0",
    "+\"w1 w1\" +\"w1 w2\"",
    "+\"d0 d1\" +c1",
    "+\"w0 w1\" w2 -s3",
    "+d0 absent",
    "+absent d0",
    "absent",
    "-d0",
    "-d0 -d1",
];

/// Returns the count of the query.
fn check(index: &Index, text: &str) -> u64 {
    let query = query::parse(text).unwrap_or_else(|_| panic!("unsupported: {text:?}"));
    let expected = count_exhaustive(index, &query);
    assert_eq!(count(index, &query), expected, "COUNT {text:?}");
    for k in [10, 100, 1000] {
        let (hits, total) = top_k_count(index, &query, k);
        let (expected_hits, expected_total) = top_k_count_exhaustive(index, &query, k);
        assert_eq!(total, expected, "TOP_{k}_COUNT count {text:?}");
        assert_eq!(
            expected_total, expected,
            "exhaustive TOP_{k}_COUNT {text:?}"
        );
        assert_eq!(hits.len(), expected_hits.len(), "TOP_{k}_COUNT {text:?}");
        for (h, e) in hits.iter().zip(&expected_hits) {
            assert_eq!(h.doc, e.doc, "TOP_{k}_COUNT {text:?}");
            assert_eq!(
                h.score.to_bits(),
                e.score.to_bits(),
                "TOP_{k}_COUNT {text:?}"
            );
        }
    }
    expected
}

#[test]
fn fast_counts_equal_exhaustive() {
    let mut rng = Rng(SEED);
    let texts = corpus(&mut rng);
    let (index, dir) = build_index(&texts, "counting");

    for text in FIXED_QUERIES {
        check(&index, text);
    }
    let mut with_hits = 0;
    let mut multi_window = 0;
    for _ in 0..RANDOM_QUERIES {
        let text = random_query(&mut rng, &texts);
        let n = check(&index, &text);
        if n > 0 {
            with_hits += 1;
        }
        if n > u64::from(WINDOW) {
            multi_window += 1;
        }
    }
    // The queries must match documents, many of them across several windows.
    assert!(with_hits > RANDOM_QUERIES / 3, "{with_hits}");
    assert!(multi_window > RANDOM_QUERIES / 10, "{multi_window}");
    drop(index);
    fs::remove_dir_all(dir).unwrap();
}

/// A cursor without frequencies walks the same documents as a full one,
/// with `next`, `advance` and `drain_until` over window boundaries.
#[test]
fn doc_only_cursor_walks_the_same_documents() {
    let mut rng = Rng(SEED ^ 1);
    let texts = corpus(&mut rng);
    let (index, dir) = build_index(&texts, "counting-docs");
    for ord in 0..index.num_terms() {
        let info = index.term_info(ord);
        let mut full = index.postings(&info);
        let mut expected = Vec::new();
        while full.doc() != TERMINATED {
            expected.push(full.doc());
            full.next();
        }
        assert_eq!(expected.len(), info.df as usize);

        let mut docs = index.doc_postings(&info);
        let mut walked = Vec::new();
        while docs.doc() != TERMINATED {
            walked.push(docs.doc());
            docs.next();
        }
        assert_eq!(walked, expected);

        // Odd window ends so they fall inside blocks too.
        for step in [WINDOW, 1000, 37] {
            let mut docs = index.doc_postings(&info);
            let mut drained = Vec::new();
            let mut end = 0u32;
            while docs.doc() != TERMINATED {
                end = end.saturating_add(step);
                let next = docs.drain_until(end, |ds, _| drained.extend_from_slice(ds));
                assert!(next >= end);
                assert_eq!(next, docs.doc());
            }
            assert_eq!(drained, expected);
        }

        let mut docs = index.doc_postings(&info);
        for target in (0..NUM_DOCS as u32).step_by(777) {
            let expect = expected
                .iter()
                .copied()
                .find(|&d| d >= target)
                .unwrap_or(TERMINATED);
            assert_eq!(docs.advance(target), expect);
        }
    }
    drop(index);
    fs::remove_dir_all(dir).unwrap();
}
