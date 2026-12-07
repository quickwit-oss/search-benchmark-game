//! `lince-serve` protocol (contract §3.2) and `lince-debug` output (§3.3)
//! over a small index, through the real binaries.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use lince::index::IndexWriter;

const DOCS: &[&str] = &[
    "the quick brown fox",
    "the lazy dog",
    "quick brown dogs and the fox",
    "brown fox jumps",
    "",
];

const COMMANDS: &[&str] = &[
    "COUNT",
    "TOP_10",
    "TOP_100",
    "TOP_1000",
    "TOP_10_COUNT",
    "TOP_100_COUNT",
    "TOP_1000_COUNT",
];

/// Queries of the grammar with their number of matching documents.
const QUERIES: &[(&str, u64)] = &[
    ("the", 3),
    ("+brown +fox", 3),
    ("\"brown fox\"", 2),
    ("\"The Lazy\"", 1),
    ("quick -fox", 0),
    ("+fox -\"brown fox\"", 1),
    ("+\"quick brown\" +fox", 2),
    ("fox dog", 4),
    ("lazy +the", 3),
    ("-the", 0),
    ("zzz", 0),
    ("+zzz fox", 0),
    ("fox -zzz", 3),
];

/// Lines that must be answered `UNSUPPORTED`.
const INVALID: &[&[u8]] = &[
    b"",
    b"FOO\tthe",
    b"count\tthe",
    b"TOP_5\tthe",
    b"COUNT the",
    b"\tthe",
    b"COUNT\t",
    b"TOP_10\t   ",
    b"COUNT\tthe AND fox",
    b"COUNT\t(the fox)",
    b"TOP_10\tthe~2",
    b"TOP_10_COUNT\ttext:the",
    b"COUNT\t\"the fox",
    b"COUNT\ta.b",
    b"COUNT\tthe\tfox",
    b"COUNT\t\xff\xfe",
];

fn build_index(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lince-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let mut writer = IndexWriter::create(&dir, lince::index::DEFAULT_MEMORY_BUDGET).unwrap();
    for (i, text) in DOCS.iter().enumerate() {
        writer
            .add_document(&format!("https://example.org/{i}"), text)
            .unwrap();
    }
    writer.finish().unwrap();
    dir
}

fn spawn(binary: &str, dir: &Path) -> (Child, ChildStdin, BufReader<ChildStdout>) {
    let mut child = Command::new(binary)
        .arg(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    (child, stdin, stdout)
}

/// Sends one line and reads one line: the response must be flushed before
/// the next request is written.
fn ask(stdin: &mut ChildStdin, stdout: &mut BufReader<ChildStdout>, line: &[u8]) -> String {
    stdin.write_all(line).unwrap();
    stdin.write_all(b"\n").unwrap();
    stdin.flush().unwrap();
    let mut response = String::new();
    assert!(stdout.read_line(&mut response).unwrap() > 0, "no response");
    assert!(response.ends_with('\n'));
    response.pop();
    response
}

#[test]
fn serve_answers_one_line_per_line() {
    let dir = build_index("serve");
    let (mut child, mut stdin, mut stdout) = spawn(env!("CARGO_BIN_EXE_lince-serve"), &dir);

    for &(query, expected) in QUERIES {
        for &command in COMMANDS {
            let line = format!("{command}\t{query}");
            let want = if command.ends_with("COUNT") {
                expected.to_string()
            } else {
                "1".to_string()
            };
            assert_eq!(
                ask(&mut stdin, &mut stdout, line.as_bytes()),
                want,
                "{line:?}"
            );
        }
    }
    for &line in INVALID {
        for _ in 0..2 {
            let response = ask(&mut stdin, &mut stdout, line);
            assert_eq!(
                response,
                "UNSUPPORTED",
                "{:?}",
                String::from_utf8_lossy(line)
            );
        }
    }
    // Valid requests still work after invalid ones.
    assert_eq!(ask(&mut stdin, &mut stdout, b"COUNT\tthe"), "3");

    drop(stdin);
    let mut rest = String::new();
    stdout.read_to_string(&mut rest).unwrap();
    assert_eq!(rest, "", "output without a request");
    assert!(child.wait().unwrap().success());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn serve_fails_without_index() {
    let missing = std::env::temp_dir().join(format!("lince-test-{}-missing", std::process::id()));
    let output = Command::new(env!("CARGO_BIN_EXE_lince-serve"))
        .arg(&missing)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
}

#[test]
fn debug_writes_top_10_per_query() {
    let dir = build_index("debug");
    let (mut child, mut stdin, stdout) = spawn(env!("CARGO_BIN_EXE_lince-debug"), &dir);
    let input = concat!(
        "{\"query\": \"the\", \"tags\": [\"term\"]}\n",
        "{\"query\": \"zzz\", \"tags\": [\"term\"]}\n",
        "{\"query\": \"the AND fox\", \"tags\": []}\n",
        "{\"query\": \"+\\\"brown fox\\\" +quick\", \"tags\": [\"two-phase-critic\"]}\n",
    );
    stdin.write_all(input.as_bytes()).unwrap();
    drop(stdin);
    let lines: Vec<serde_json::Value> = stdout
        .lines()
        .map(|l| serde_json::from_str(&l.unwrap()).unwrap())
        .collect();
    assert!(child.wait().unwrap().success());
    fs::remove_dir_all(dir).unwrap();

    let queries: Vec<&str> = lines.iter().map(|l| l["query"].as_str().unwrap()).collect();
    assert_eq!(
        queries,
        ["the", "zzz", "the AND fox", "+\"brown fox\" +quick"]
    );
    let ids = |i: usize| -> Vec<String> {
        lines[i]["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["id"].as_str().unwrap().to_string())
            .collect()
    };
    // Same tf, so the shorter document scores higher: lengths 3, 4 and 6.
    assert_eq!(
        ids(0),
        [
            "https://example.org/1",
            "https://example.org/0",
            "https://example.org/2"
        ]
    );
    let scores: Vec<f64> = lines[0]["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["score"].as_f64().unwrap())
        .collect();
    assert!(scores.windows(2).all(|w| w[0] > w[1]) && scores[2] > 0.0);
    assert!(ids(1).is_empty());
    assert!(ids(2).is_empty());
    assert_eq!(ids(3), ["https://example.org/0"]);
}
