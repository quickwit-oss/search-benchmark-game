//! Query evaluation against a brute-force evaluator over a seeded synthetic
//! corpus: documents are token lists and the scores use the same `scoring`
//! functions, summed in the same order (MUST clauses in clause order, then
//! the matching SHOULD clauses in clause order).

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use lince::index::{Index, IndexWriter};
use lince::query::{self, Clause, Leaf, Query};
use lince::scoring::{self, Bm25, int_to_byte4};
use lince::search::{Hit, count, top_k, top_k_count};
use lince::tokenizer::tokenize;

const NUM_DOCS: usize = 3000;
const VOCAB: u64 = 30;
const SEED: u64 = 0x6b31_2d30_33;
const RANDOM_QUERIES: usize = 600;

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
        // Minimum of two draws: small K is frequent, so lists span blocks.
        format!("w{}", self.below(VOCAB).min(self.below(VOCAB)))
    }
}

/// Texts of the corpus; some documents are empty and some repeat a short
/// pattern so phrases with repeated terms occur.
fn corpus(rng: &mut Rng) -> Vec<String> {
    (0..NUM_DOCS)
        .map(|i| {
            if i % 101 == 0 {
                return String::new();
            }
            let len = 1 + rng.below(60);
            let mut words: Vec<String> = (0..len).map(|_| rng.word()).collect();
            if i % 37 == 0 {
                words.extend(["w1", "w1", "w1", "w2"].map(String::from));
            }
            words.join(" ")
        })
        .collect()
}

struct Brute {
    docs: Vec<Vec<String>>,
    norms: Vec<u8>,
    df: HashMap<String, u64>,
    num_docs: u64,
    avgdl: f32,
}

impl Brute {
    fn new(texts: &[String]) -> Brute {
        let docs: Vec<Vec<String>> = texts
            .iter()
            .map(|t| tokenize(t).into_iter().map(|t| t.text).collect())
            .collect();
        let mut df: HashMap<String, u64> = HashMap::new();
        for doc in &docs {
            let mut seen: Vec<&String> = doc.iter().collect();
            seen.sort();
            seen.dedup();
            for term in seen {
                *df.entry(term.clone()).or_default() += 1;
            }
        }
        let total_tokens: u64 = docs.iter().map(|d| d.len() as u64).sum();
        let num_docs = docs.len() as u64;
        Brute {
            norms: docs.iter().map(|d| int_to_byte4(d.len() as u32)).collect(),
            docs,
            df,
            num_docs,
            avgdl: scoring::avgdl(total_tokens, num_docs),
        }
    }

    fn idf(&self, term: &str) -> Option<f32> {
        self.df.get(term).map(|&df| scoring::idf(df, self.num_docs))
    }

    /// `(matches, score)` of one leaf in document `d`.
    fn leaf(&self, leaf: &Leaf, d: usize) -> (bool, f32) {
        let doc = &self.docs[d];
        let (terms, idf) = match leaf {
            Leaf::Term(t) => (std::slice::from_ref(t), self.idf(t)),
            Leaf::Phrase(ts) => {
                let mut idf = Some(0.0f32);
                for t in ts {
                    idf = idf.and_then(|sum| self.idf(t).map(|i| sum + i));
                }
                (ts.as_slice(), idf)
            }
        };
        let Some(idf) = idf else {
            return (false, 0.0);
        };
        let freq = if terms.len() > doc.len() {
            0
        } else {
            doc.windows(terms.len()).filter(|w| *w == terms).count() as u32
        };
        if freq == 0 {
            return (false, 0.0);
        }
        (true, Bm25::new(idf, self.avgdl).score(self.norms[d], freq))
    }

    /// Matching documents with their scores, in doc id order.
    fn eval(&self, query: &Query) -> Vec<Hit> {
        let has_must = query.clauses.iter().any(|c| matches!(c, Clause::Must(_)));
        let mut out = Vec::new();
        'docs: for d in 0..self.docs.len() {
            let mut must_score = 0.0f32;
            let mut should_score = 0.0f32;
            let mut any_should = false;
            for clause in &query.clauses {
                match clause {
                    Clause::Must(leaf) => {
                        let (m, s) = self.leaf(leaf, d);
                        if !m {
                            continue 'docs;
                        }
                        must_score += s;
                    }
                    Clause::MustNot(leaf) => {
                        if self.leaf(leaf, d).0 {
                            continue 'docs;
                        }
                    }
                    Clause::Should(_) => {}
                }
            }
            for clause in &query.clauses {
                if let Clause::Should(leaf) = clause {
                    let (m, s) = self.leaf(leaf, d);
                    if m {
                        any_should = true;
                        should_score += s;
                    }
                }
            }
            if has_must || any_should {
                out.push(Hit {
                    doc: d as u32,
                    score: must_score + should_score,
                });
            }
        }
        out
    }
}

fn ranked(mut hits: Vec<Hit>, k: usize) -> Vec<Hit> {
    hits.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.doc.cmp(&b.doc)));
    hits.truncate(k);
    hits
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

/// A term of the vocabulary, or now and then one that is not in the index.
fn random_term(rng: &mut Rng) -> String {
    if rng.below(12) == 0 {
        "absent".to_string()
    } else {
        rng.word()
    }
}

/// A phrase of 2 to 4 tokens, usually taken from a document so it matches.
fn random_phrase(rng: &mut Rng, docs: &[Vec<String>]) -> String {
    let len = 2 + rng.below(3) as usize;
    let doc = &docs[rng.below(docs.len() as u64) as usize];
    let words: Vec<String> = if rng.below(4) != 0 && doc.len() >= len {
        let start = rng.below((doc.len() - len + 1) as u64) as usize;
        doc[start..start + len].to_vec()
    } else {
        (0..len).map(|_| random_term(rng)).collect()
    };
    format!("\"{}\"", words.join(" "))
}

/// Queries of every form of §4.2: terms, phrases, MUST, SHOULD, MUST_NOT,
/// mixed, only MUST_NOT and absent terms.
fn random_query(rng: &mut Rng, docs: &[Vec<String>]) -> String {
    let n = 1 + rng.below(4);
    let mut clauses = Vec::new();
    for _ in 0..n {
        let prefix = match rng.below(10) {
            0..=3 => "",
            4..=7 => "+",
            _ => "-",
        };
        let leaf = if rng.below(3) == 0 {
            random_phrase(rng, docs)
        } else {
            random_term(rng)
        };
        clauses.push(format!("{prefix}{leaf}"));
    }
    clauses.join(" ")
}

/// Queries written by hand for each case of the semantics.
const FIXED_QUERIES: &[&str] = &[
    "w0",
    "w29",
    "absent",
    "+w0 +w1",
    "+w3 +w7 +w12",
    "w0 w1",
    "w5 w17 w25",
    "\"w0 w1\"",
    "\"w1 w1\"",
    "\"w1 w1 w1 w2\"",
    "\"w0 absent\"",
    "w0 +w1",
    "w20 w21 +w2",
    "+w0 -w1",
    "+w0 -w1 -w2",
    "w4 w5 -w0",
    "+\"w0 w1\" +w2",
    "+\"w1 w1\" +w0 -w3",
    "\"w0 w1\" \"w1 w0\"",
    "+w0 \"w1 w2\"",
    "-w0",
    "-w0 -\"w1 w2\"",
    "+absent w0",
    "+w0 absent",
    "w0 -absent",
    "absent -w0",
    "+w0 +w0",
    "w0 w0",
    "+w0 -w0",
    "+\"w0 w1\" -\"w0 w1 w2\"",
];

fn check(index: &Index, brute: &Brute, text: &str) {
    let query = query::parse(text).unwrap_or_else(|_| panic!("unsupported: {text:?}"));
    let all = brute.eval(&query);
    assert_eq!(count(index, &query), all.len() as u64, "COUNT {text:?}");
    for k in [10, 100, 1000] {
        let expected = ranked(all.clone(), k);
        assert_eq!(top_k(index, &query, k), expected, "TOP_{k} {text:?}");
        let (hits, total) = top_k_count(index, &query, k);
        assert_eq!(hits, expected, "TOP_{k}_COUNT hits {text:?}");
        assert_eq!(total, all.len() as u64, "TOP_{k}_COUNT count {text:?}");
    }
}

#[test]
fn engine_matches_brute_force() {
    let mut rng = Rng(SEED);
    let texts = corpus(&mut rng);
    let brute = Brute::new(&texts);
    let (index, dir) = build_index(&texts, "search-random");
    assert_eq!(u64::from(index.num_docs()), brute.num_docs);
    assert_eq!(index.avgdl(), brute.avgdl);

    for text in FIXED_QUERIES {
        check(&index, &brute, text);
    }
    let mut forms_with_hits = 0;
    for _ in 0..RANDOM_QUERIES {
        let text = random_query(&mut rng, &brute.docs);
        check(&index, &brute, &text);
        if !brute.eval(&query::parse(&text).unwrap()).is_empty() {
            forms_with_hits += 1;
        }
    }
    // The random queries must not be mostly empty, or they test little.
    assert!(forms_with_hits > RANDOM_QUERIES / 3, "{forms_with_hits}");
    drop(index);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn large_result_sets_fill_top_1000() {
    let mut rng = Rng(SEED ^ 1);
    let texts = corpus(&mut rng);
    let brute = Brute::new(&texts);
    let (index, dir) = build_index(&texts, "search-large");
    for text in ["w0", "w0 w1 w2", "+w0 w1", "w0 -w28"] {
        let query = query::parse(text).unwrap();
        assert!(brute.eval(&query).len() > 1000, "{text:?}");
        check(&index, &brute, text);
    }
    drop(index);
    fs::remove_dir_all(dir).unwrap();
}
