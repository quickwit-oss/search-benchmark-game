//! Benchmark protocol (contract §3.2): reads `<COMMAND>\t<query>` lines and
//! writes exactly one line per input line, flushed: the count for `COUNT` and
//! `TOP_k_COUNT`, `1` for `TOP_k`, `UNSUPPORTED` for anything else.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use lince::index::Index;
use lince::query;
use lince::search::{count, top_k, top_k_count};

enum Command {
    Count,
    TopK(usize),
    TopKCount(usize),
}

fn command(name: &str) -> Option<Command> {
    Some(match name {
        "COUNT" => Command::Count,
        "TOP_10" => Command::TopK(10),
        "TOP_100" => Command::TopK(100),
        "TOP_1000" => Command::TopK(1000),
        "TOP_10_COUNT" => Command::TopKCount(10),
        "TOP_100_COUNT" => Command::TopKCount(100),
        "TOP_1000_COUNT" => Command::TopKCount(1000),
        _ => return None,
    })
}

fn respond(index: &Index, line: &[u8]) -> String {
    const UNSUPPORTED: &str = "UNSUPPORTED";
    let Ok(line) = std::str::from_utf8(line) else {
        return UNSUPPORTED.to_string();
    };
    let Some((name, text)) = line.split_once('\t') else {
        return UNSUPPORTED.to_string();
    };
    let Some(command) = command(name) else {
        return UNSUPPORTED.to_string();
    };
    let Ok(query) = query::parse(text) else {
        return UNSUPPORTED.to_string();
    };
    match command {
        Command::Count => count(index, &query).to_string(),
        Command::TopK(k) => {
            top_k(index, &query, k);
            "1".to_string()
        }
        Command::TopKCount(k) => top_k_count(index, &query, k).1.to_string(),
    }
}

fn serve(index: &Index) -> io::Result<()> {
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        if stdin.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        if line.last() == Some(&b'\n') {
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
        }
        let response = respond(index, &line);
        stdout.write_all(response.as_bytes())?;
        stdout.write_all(b"\n")?;
        stdout.flush()?;
    }
}

fn main() -> ExitCode {
    let Some(dir) = std::env::args_os().nth(1).map(PathBuf::from) else {
        eprintln!("usage: lince-serve <index-dir>");
        return ExitCode::FAILURE;
    };
    let index = match Index::open(&dir) {
        Ok(index) => index,
        Err(e) => {
            eprintln!("lince-serve: {}: {e}", dir.display());
            return ExitCode::FAILURE;
        }
    };
    match serve(&index) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("lince-serve: {e}");
            ExitCode::FAILURE
        }
    }
}
