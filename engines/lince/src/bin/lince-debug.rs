//! Debug output (contract §3.3): reads `queries.txt` JSON lines and writes,
//! per query and in the same order, `{"query": ..., "hits": [{"id", "score"}]}`
//! with the 10 best documents (score descending, ties by lower doc id). A
//! query outside the grammar gets no hits.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use lince::index::Index;
use lince::query;
use lince::search::top_k;

const K: usize = 10;

fn hits_json(index: &Index, text: &str) -> serde_json::Result<String> {
    let mut out = String::from("[");
    if let Ok(query) = query::parse(text) {
        for (i, hit) in top_k(index, &query, K).iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push_str(&format!(
                "{{\"id\": {}, \"score\": {}}}",
                serde_json::to_string(index.url(hit.doc))?,
                serde_json::to_string(&hit.score)?
            ));
        }
    }
    out.push(']');
    Ok(out)
}

fn run(index: &Index) -> io::Result<()> {
    let stdin = io::stdin().lock();
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    for line in stdin.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let value: serde_json::Value = serde_json::from_str(&line)?;
        let text = value["query"].as_str().unwrap_or_default();
        writeln!(
            stdout,
            "{{\"query\": {}, \"hits\": {}}}",
            serde_json::to_string(text)?,
            hits_json(index, text)?
        )?;
    }
    stdout.flush()
}

fn main() -> ExitCode {
    let Some(dir) = std::env::args_os().nth(1).map(PathBuf::from) else {
        eprintln!("usage: lince-debug <index-dir> < queries.txt");
        return ExitCode::FAILURE;
    };
    let index = match Index::open(&dir) {
        Ok(index) => index,
        Err(e) => {
            eprintln!("lince-debug: {}: {e}", dir.display());
            return ExitCode::FAILURE;
        }
    };
    match run(&index) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("lince-debug: {e}");
            ExitCode::FAILURE
        }
    }
}
