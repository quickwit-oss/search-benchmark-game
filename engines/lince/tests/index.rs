//! Index writer and reader against a brute-force inverted index of a seeded
//! synthetic corpus.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use lince::codec::BLOCK_LEN;
use lince::index::{Index, IndexStats, IndexWriter, PostingCursor, TERMINATED, index_jsonl};
use lince::scoring::{self, Bm25, int_to_byte4};
use lince::tokenizer::for_each_token;

const NUM_DOCS: usize = 3000;
const VOCAB: u64 = 40;
const SEED: u64 = 0x6c69_6e63_6531;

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
}

/// (url, text) pairs. Word `wK` with small K is frequent (minimum of two
/// uniform draws), so many lists span several blocks and others fit in one
/// incomplete block; some documents are empty and some words are unique.
fn corpus() -> Vec<(String, String)> {
    let mut rng = Rng(SEED);
    (0..NUM_DOCS)
        .map(|i| {
            let len = if i % 97 == 0 { 0 } else { rng.below(80) };
            let mut words: Vec<String> = (0..len)
                .map(|_| format!("w{}", rng.below(VOCAB).min(rng.below(VOCAB))))
                .collect();
            if i % 500 == 7 {
                words.push(format!("unique{i}"));
            }
            let sep = if i % 3 == 0 { "  " } else { " " };
            (
                format!("https://en.wikipedia.org/wiki/Doc_{i}"),
                words.join(sep),
            )
        })
        .collect()
}

/// Per term: (doc, tf, positions) in doc order.
type Postings = Vec<(u32, u32, Vec<u32>)>;

struct Expected {
    terms: BTreeMap<String, Postings>,
    lengths: Vec<u32>,
    total_tokens: u64,
}

fn brute_force(docs: &[(String, String)]) -> Expected {
    let mut terms: BTreeMap<String, Postings> = BTreeMap::new();
    let mut lengths = Vec::new();
    for (doc, (_, text)) in docs.iter().enumerate() {
        let mut in_doc: BTreeMap<String, Vec<u32>> = BTreeMap::new();
        let mut len = 0;
        for_each_token(text, |token, position| {
            in_doc.entry(token.to_string()).or_default().push(position);
            len = position + 1;
        });
        for (term, positions) in in_doc {
            terms
                .entry(term)
                .or_default()
                .push((doc as u32, positions.len() as u32, positions));
        }
        lengths.push(len);
    }
    let total_tokens = lengths.iter().map(|&l| u64::from(l)).sum();
    Expected {
        terms,
        lengths,
        total_tokens,
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lince-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

fn build(docs: &[(String, String)], dir: &Path, budget: usize) -> IndexStats {
    let mut writer = IndexWriter::create(dir, budget).unwrap();
    for (i, (url, text)) in docs.iter().enumerate() {
        assert_eq!(writer.add_document(url, text).unwrap(), i as u32);
    }
    writer.finish().unwrap()
}

/// Index of the synthetic corpus with the default budget.
fn fixture(name: &str) -> (Expected, Index, PathBuf) {
    let docs = corpus();
    let dir = temp_dir(name);
    build(&docs, &dir, lince::index::DEFAULT_MEMORY_BUDGET);
    (brute_force(&docs), Index::open(&dir).unwrap(), dir)
}

fn read_all(cursor: &mut PostingCursor) -> Postings {
    let mut out = Vec::new();
    while cursor.doc() != TERMINATED {
        out.push((cursor.doc(), cursor.freq(), cursor.positions().to_vec()));
        cursor.next();
    }
    out
}

#[test]
fn postings_match_brute_force() {
    let (expected, index, dir) = fixture("postings");
    assert_eq!(index.num_docs() as usize, NUM_DOCS);
    assert_eq!(index.total_tokens(), expected.total_tokens);
    assert_eq!(
        index.avgdl(),
        scoring::avgdl(expected.total_tokens, NUM_DOCS as u64)
    );
    assert_eq!(index.num_terms(), expected.terms.len());

    // The corpus exercises multi-block lists, with and without a tail block.
    let dfs: Vec<usize> = expected.terms.values().map(Vec::len).collect();
    assert!(
        dfs.iter()
            .any(|&df| df > 2 * BLOCK_LEN && df % BLOCK_LEN != 0)
    );
    assert!(dfs.iter().any(|&df| df < BLOCK_LEN));
    assert!(dfs.contains(&1));

    for (ord, (term, postings)) in expected.terms.iter().enumerate() {
        assert_eq!(index.term(ord), term.as_bytes());
        let info = index.find_term(term.as_bytes()).unwrap();
        assert_eq!(info, index.term_info(ord));
        assert_eq!(info.df as usize, postings.len(), "df of {term}");
        let mut cursor = index.postings(&info);
        assert_eq!(&read_all(&mut cursor), postings, "postings of {term}");
        assert_eq!(cursor.next(), TERMINATED);
        assert_eq!(cursor.advance(0), TERMINATED);
    }
    for absent in ["", "a", "w", "w40", "w9x", "zzz", "unique8"] {
        assert_eq!(index.find_term(absent.as_bytes()), None, "{absent}");
    }

    for (doc, &len) in expected.lengths.iter().enumerate() {
        assert_eq!(index.norm(doc as u32), int_to_byte4(len));
        assert_eq!(
            index.url(doc as u32),
            format!("https://en.wikipedia.org/wiki/Doc_{doc}")
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn advance_reaches_random_targets() {
    let (expected, index, dir) = fixture("advance");
    let mut rng = Rng(SEED ^ 1);
    for (term, postings) in &expected.terms {
        let info = index.find_term(term.as_bytes()).unwrap();
        for _ in 0..4 {
            let mut cursor = index.postings(&info);
            let mut k = 0;
            let mut targets: Vec<u32> = (0..rng.below(40) + 1)
                .map(|_| rng.below(NUM_DOCS as u64 + 20) as u32)
                .collect();
            targets.sort_unstable();
            for target in targets {
                if rng.below(4) == 0 && k < postings.len() {
                    k += 1;
                    let doc = cursor.next();
                    assert_eq!(doc, postings.get(k).map_or(TERMINATED, |p| p.0));
                }
                k = k.max(postings.partition_point(|p| p.0 < target));
                let doc = cursor.advance(target);
                match postings.get(k) {
                    Some((d, tf, positions)) => {
                        assert_eq!(doc, *d, "{term}: advance({target})");
                        assert_eq!(cursor.doc(), *d);
                        assert_eq!(cursor.freq(), *tf);
                        assert_eq!(cursor.positions(), &positions[..]);
                        assert!(cursor.block_last_doc() >= doc);
                        // Advancing to the current document does not move.
                        assert_eq!(cursor.advance(doc), doc);
                    }
                    None => assert_eq!(doc, TERMINATED, "{term}: advance({target})"),
                }
            }
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

/// Positions are decoded per document from the 128-value chunks of the
/// block's stream: documents whose positions span several chunks or end in
/// the VByte tail, read in any subset and more than once, must match.
#[test]
fn positions_decode_per_document_across_chunks() {
    let mut rng = Rng(SEED ^ 2);
    let docs: Vec<(String, String)> = (0..300)
        .map(|i| {
            let len = match i % 5 {
                0 => 300 + rng.below(200),
                1 => 0,
                _ => rng.below(60),
            };
            let words: Vec<&str> = (0..len)
                .map(|_| if rng.below(3) == 0 { "y" } else { "x" })
                .collect();
            (format!("u{i}"), words.join(" "))
        })
        .collect();
    let expected = brute_force(&docs);
    let dir = temp_dir("lazy-positions");
    build(&docs, &dir, lince::index::DEFAULT_MEMORY_BUDGET);
    let index = Index::open(&dir).unwrap();
    for term in ["x", "y"] {
        let postings = &expected.terms[term];
        let info = index.find_term(term.as_bytes()).unwrap();
        for stride in [1, 2, 3, 7, 50] {
            let mut cursor = index.postings(&info);
            for (k, (doc, tf, positions)) in postings.iter().enumerate() {
                assert_eq!(cursor.doc(), *doc);
                if k % stride == 0 {
                    assert_eq!(cursor.positions(), &positions[..], "{term} doc {doc}");
                    assert_eq!(cursor.freq(), *tf);
                    assert_eq!(cursor.positions(), &positions[..], "{term} doc {doc} again");
                }
                cursor.next();
            }
            assert_eq!(cursor.doc(), TERMINATED);
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn block_max_bounds_every_document() {
    let (expected, index, dir) = fixture("blockmax");
    let num_docs = u64::from(index.num_docs());
    for (term, postings) in &expected.terms {
        let info = index.find_term(term.as_bytes()).unwrap();
        let bm25 = Bm25::new(scoring::idf(u64::from(info.df), num_docs), index.avgdl());
        let mut cursor = index.postings(&info);
        // (last doc, bound, true maximum) of each block.
        let mut blocks: Vec<(u32, f32, f32)> = Vec::new();
        for (doc, tf, _) in postings {
            assert_eq!(cursor.doc(), *doc);
            let score = bm25.score(index.norm(*doc), *tf);
            let bound = cursor.block_max_score();
            assert!(score <= bound, "{term}: doc {doc} scores {score} > {bound}");
            assert!(*doc <= cursor.block_last_doc());
            let last = cursor.block_last_doc();
            if blocks.last().is_some_and(|b| b.0 == last) {
                let block = blocks.last_mut().unwrap();
                block.2 = block.2.max(score);
            } else {
                blocks.push((last, bound, score));
            }
            cursor.next();
        }
        assert_eq!(blocks.len(), postings.len().div_ceil(BLOCK_LEN));
        for &(last, bound, max) in &blocks {
            assert_eq!(bound, max, "{term}: block ending at {last} is not exact");
        }
        let term_max = blocks.iter().map(|b| b.1).fold(f32::NEG_INFINITY, f32::max);
        assert_eq!(info.max_score, term_max, "{term}: term max score");
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn multi_segment_index_is_byte_identical_to_single_segment() {
    let docs = corpus();
    let single = temp_dir("single");
    let multi = temp_dir("multi");
    let single_stats = build(&docs, &single, usize::MAX);
    let multi_stats = build(&docs, &multi, 16 << 10);
    assert_eq!(single_stats.segments, 1);
    assert!(multi_stats.segments > 3, "{multi_stats:?}");
    assert_eq!(
        IndexStats {
            segments: 1,
            ..multi_stats
        },
        single_stats
    );

    let files = |dir: &Path| {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    let names = files(&single);
    assert_eq!(names, files(&multi));
    assert!(names.iter().all(|n| !n.ends_with(".tmp")), "{names:?}");
    assert_eq!(names.len(), 8);
    for name in &names {
        let a = fs::read(single.join(name)).unwrap();
        let b = fs::read(multi.join(name)).unwrap();
        assert!(a == b, "{name} differs");
    }
    fs::remove_dir_all(single).unwrap();
    fs::remove_dir_all(multi).unwrap();
}

#[test]
fn jsonl_assigns_doc_ids_in_line_order() {
    let dir = temp_dir("jsonl");
    let input = concat!(
        "{\"id\": \"u0\", \"text\": \"hello world\", \"sort_field\": 3}\n",
        "{\"id\": \"u1\", \"text\": \"\", \"sort_field\": 1}\n",
        "{\"sort_field\": 2, \"text\": \"world hello hello\", \"id\": \"u2\"}\n",
    );
    let stats = index_jsonl(input.as_bytes(), &dir, 1, 2).unwrap();
    assert_eq!(stats.num_docs, 3);
    assert_eq!(stats.total_tokens, 5);
    assert_eq!(stats.num_terms, 2);

    let index = Index::open(&dir).unwrap();
    assert_eq!(
        (0..3).map(|d| index.url(d)).collect::<Vec<_>>(),
        ["u0", "u1", "u2"]
    );
    assert_eq!(index.norms(), &[2, 0, 3]);
    let mut hello = index.postings(&index.find_term(b"hello").unwrap());
    assert_eq!(
        read_all(&mut hello),
        vec![(0, 1, vec![0]), (2, 2, vec![1, 2])]
    );
    drop(index);
    fs::remove_dir_all(&dir).unwrap();

    for bad in [
        "not json\n",
        "{\"text\": \"a\"}\n",
        "{\"id\": \"x\"}\n",
        "\n",
    ] {
        assert!(index_jsonl(bad.as_bytes(), &dir, 1, 2).is_err(), "{bad:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn empty_corpus_gives_empty_index() {
    let dir = temp_dir("empty");
    let stats = build(&[], &dir, 1);
    assert_eq!(stats.num_docs, 0);
    assert_eq!(stats.segments, 0);
    let index = Index::open(&dir).unwrap();
    assert_eq!(index.num_docs(), 0);
    assert_eq!(index.num_terms(), 0);
    assert_eq!(index.avgdl(), 0.0);
    assert_eq!(index.find_term(b"w0"), None);
    drop(index);
    fs::remove_dir_all(dir).unwrap();
}
