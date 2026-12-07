//! Parallel indexing (contract D09, D11, D49): the index of a seeded
//! synthetic corpus is byte-identical for any number of threads and any
//! memory budget.

use std::fs;
use std::path::{Path, PathBuf};

use lince::index::{DEFAULT_MEMORY_BUDGET, IndexStats, IndexWriter, index_jsonl};

const NUM_DOCS: usize = 1500;
const VOCAB: u64 = 60;
const SEED: u64 = 0x7061_7261_6c6c;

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

/// (url, text) pairs: frequent and rare words, empty documents, unique
/// words, upper case and non-ASCII letters, tokens longer than 255 bytes and
/// urls that need JSON escapes.
fn corpus() -> Vec<(String, String)> {
    let mut rng = Rng(SEED);
    (0..NUM_DOCS)
        .map(|i| {
            let len = if i % 89 == 0 { 0 } else { rng.below(120) };
            let mut words: Vec<String> = (0..len)
                .map(|_| format!("w{}", rng.below(VOCAB).min(rng.below(VOCAB))))
                .collect();
            if i % 300 == 11 {
                words.push(format!("Único{i}"));
            }
            if i % 400 == 5 {
                words.push("x".repeat(300 + i % 7));
            }
            let url = if i % 250 == 3 {
                format!("https://en.wikipedia.org/wiki/\"Quoted\"_\\{i}\u{e9}")
            } else {
                format!("https://en.wikipedia.org/wiki/Doc_{i}")
            };
            (url, words.join(" "))
        })
        .collect()
}

/// Corpus JSON lines with an extra field, some "\r\n" endings and no
/// newline after the last line.
fn jsonl(docs: &[(String, String)]) -> String {
    let lines: Vec<String> = docs
        .iter()
        .enumerate()
        .map(|(i, (url, text))| {
            let line = serde_json::json!({"id": url, "text": text, "sort_field": i}).to_string();
            if i % 7 == 0 { line + "\r" } else { line }
        })
        .collect();
    lines.join("\n")
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lince-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn assert_same_files(a: &Path, b: &Path) {
    let names = files(a);
    assert_eq!(names, files(b));
    assert!(names.iter().all(|n| !n.ends_with(".tmp")), "{names:?}");
    assert_eq!(names.len(), 8, "{names:?}");
    for name in &names {
        let x = fs::read(a.join(name)).unwrap();
        let y = fs::read(b.join(name)).unwrap();
        assert!(x == y, "{name} differs between {a:?} and {b:?}");
    }
}

#[test]
fn six_threads_with_tiny_budget_match_one_thread_with_large_budget() {
    let input = jsonl(&corpus());
    let single = temp_dir("par-single");
    let multi = temp_dir("par-multi");
    let single_stats = index_jsonl(input.as_bytes(), &single, DEFAULT_MEMORY_BUDGET, 1).unwrap();
    let multi_stats = index_jsonl(input.as_bytes(), &multi, 4 << 10, 6).unwrap();

    assert_eq!(single_stats.num_docs as usize, NUM_DOCS);
    assert_eq!(single_stats.segments, 1);
    // More segments than one merge reads at once, so intermediate merges run.
    assert!(multi_stats.segments > 64, "{multi_stats:?}");
    assert_eq!(
        IndexStats {
            segments: 1,
            ..multi_stats
        },
        single_stats
    );
    assert_same_files(&single, &multi);
    fs::remove_dir_all(single).unwrap();
    fs::remove_dir_all(multi).unwrap();
}

#[test]
fn any_threads_and_budget_match_the_single_threaded_writer() {
    let docs = corpus();
    let input = jsonl(&docs);
    let reference = temp_dir("par-ref");
    let mut writer = IndexWriter::create(&reference, DEFAULT_MEMORY_BUDGET).unwrap();
    for (url, text) in &docs {
        writer.add_document(url, text).unwrap();
    }
    let reference_stats = writer.finish().unwrap();

    for (budget, threads) in [
        (DEFAULT_MEMORY_BUDGET, 6),
        (64 << 10, 3),
        (1, 2),
        (usize::MAX, 4),
    ] {
        let dir = temp_dir(&format!("par-{threads}"));
        let stats = index_jsonl(input.as_bytes(), &dir, budget, threads).unwrap();
        assert_eq!(
            IndexStats {
                segments: reference_stats.segments,
                ..stats
            },
            reference_stats,
            "budget {budget}, {threads} threads"
        );
        assert_same_files(&reference, &dir);
        fs::remove_dir_all(dir).unwrap();
    }
    fs::remove_dir_all(reference).unwrap();
}

#[test]
fn first_bad_line_is_reported_with_any_threads() {
    let mut lines: Vec<String> = jsonl(&corpus()).lines().map(str::to_owned).collect();
    lines[150] = "{\"id\": \"no text\"}".to_owned();
    lines[900] = "not json".to_owned();
    let input = lines.join("\n");
    for (budget, threads) in [(DEFAULT_MEMORY_BUDGET, 1), (4 << 10, 6)] {
        let dir = temp_dir(&format!("par-bad-{threads}"));
        let err = index_jsonl(input.as_bytes(), &dir, budget, threads).unwrap_err();
        assert!(
            err.to_string().starts_with("line 151: "),
            "{threads} threads: {err}"
        );
        let _ = fs::remove_dir_all(dir);
    }
}

#[test]
fn empty_input_gives_the_same_empty_index() {
    let a = temp_dir("par-empty-1");
    let b = temp_dir("par-empty-6");
    let stats = index_jsonl(&b""[..], &a, DEFAULT_MEMORY_BUDGET, 1).unwrap();
    assert_eq!((stats.num_docs, stats.segments), (0, 0));
    index_jsonl(&b""[..], &b, 1, 6).unwrap();
    assert_same_files(&a, &b);
    fs::remove_dir_all(a).unwrap();
    fs::remove_dir_all(b).unwrap();
}
