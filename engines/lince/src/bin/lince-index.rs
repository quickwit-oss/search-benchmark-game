//! Builds the index in the directory given as argument from the corpus JSON
//! lines on stdin (`id`, `text`); doc ids follow the line order from 0. One
//! thread reads stdin and up to `MAX_INDEX_THREADS` build segments (D11).

use std::io::{self, BufReader};
use std::path::PathBuf;
use std::process::ExitCode;

use lince::index::{DEFAULT_MEMORY_BUDGET, MAX_INDEX_THREADS, index_jsonl};

fn main() -> ExitCode {
    let Some(dir) = std::env::args_os().nth(1).map(PathBuf::from) else {
        eprintln!("usage: lince-index <index-dir> < corpus.json");
        return ExitCode::FAILURE;
    };
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(MAX_INDEX_THREADS);
    let input = BufReader::with_capacity(1 << 20, io::stdin().lock());
    match index_jsonl(input, &dir, DEFAULT_MEMORY_BUDGET, threads) {
        Ok(stats) => {
            eprintln!(
                "lince-index: {} documents, {} tokens, {} terms, {} segments, {} threads",
                stats.num_docs, stats.total_tokens, stats.num_terms, stats.segments, threads
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("lince-index: {}: {e}", dir.display());
            ExitCode::FAILURE
        }
    }
}
