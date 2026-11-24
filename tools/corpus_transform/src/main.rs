//! Transform raw Wikipedia JSONL into the enriched benchmark corpus JSONL.
//!
//! Reads raw Wikipedia documents (`url`, `title`, `body`) from stdin and writes
//! JSONL documents to stdout with:
//! - original `search-benchmark-game` fields (`id`, `title`, `body`, `sort_field`)
//! - deterministic synthetic fields ported from `tantivy-query-benchmark`
//!   (`log_message`, numeric/date ranges, bounded uniform/Zipfian strings,
//!   independent nested-filter strings, and partial-presence exists columns).

use std::io::{self, BufRead, BufReader, BufWriter, Write};

use serde::{Deserialize, Serialize};

const LOG_MESSAGE: &str = "java lang nullpointerexception at com";
const LOG_MESSAGE_DOCUMENTS: u64 = 1_000_000;
const EXTRA_UNION_STREAM_BASE: u64 = 100;
const NESTED_FILTER_STREAM_BASE: u64 = 1_000;
const EXISTS_STREAM_BASE: u64 = 2_000;
const SORT_FIELD_STREAM: u64 = 99;
const STRING_VALUE_WIDTH: usize = 4;

#[derive(Deserialize)]
struct WikiDoc {
    #[serde(default)]
    url: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    body: String,
}

#[derive(Serialize)]
#[serde(untagged)]
enum MultipleColumnsValue {
    Optional { optional: u64 },
    Multivalued { multivalued: [u64; 2] },
}

#[derive(Serialize)]
struct CorpusDoc<'a> {
    id: &'a str,
    title: &'a str,
    body: &'a str,
    sort_field: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    log_message: Option<&'static str>,
    num_rand: u64,
    num_asc: u64,
    num_rand_fast: u64,
    num_asc_fast: u64,
    date_asc: String,
    date_noisy_asc: String,
    str_unique: String,
    str_uniform_card10: String,
    str_zipf_card10: String,
    str_uniform_card100: String,
    str_uniform_card1000: String,
    str_uniform_card10000: String,
    str_zipf_card10000: String,
    nested_filter_card1: String,
    nested_filter_card2: String,
    nested_filter_card10: String,
    nested_filter_card100: String,
    nested_filter_card1000: String,
    nested_filter_card10000: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    optional_0d1pct: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    multivalued_0d1pct: Option<[u64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    multiple_columns_0d1pct: Option<MultipleColumnsValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    optional_10pct: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    multivalued_10pct: Option<[u64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    multiple_columns_10pct: Option<MultipleColumnsValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    optional_90pct: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    multivalued_90pct: Option<[u64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    multiple_columns_90pct: Option<MultipleColumnsValue>,
}

#[derive(Clone, Copy)]
enum ValueDistribution {
    Uniform,
    Zipfian,
}

fn deterministic_hash(value: u64, stream: u64) -> u64 {
    // SplitMix64 with a fixed seed. Stream IDs isolate generated dimensions so
    // adding a field does not perturb any existing field.
    let mut z = value
        .wrapping_add(0x0707_0707_0707_0707)
        .wrapping_add(stream.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn scenario_value(
    distribution: ValueDistribution,
    doc_id: u64,
    cardinality: u64,
    stream: u64,
) -> u64 {
    // Cover the complete vocabulary before sampling so the field has exactly
    // the requested cardinality whenever the corpus contains enough documents.
    if doc_id < cardinality {
        return doc_id;
    }

    let hash = deterministic_hash(doc_id, 100 + stream);
    match distribution {
        ValueDistribution::Uniform => hash % cardinality,
        // Inverse sampling gives a deliberately skewed, Zipf-like vocabulary:
        // v0000 receives roughly half the sampled values and the tail is bounded.
        ValueDistribution::Zipfian => {
            let rank = ((u64::MAX as u128 + 1) / (hash as u128 + 1)).saturating_sub(1);
            rank.min((cardinality - 1) as u128) as u64
        }
    }
}

fn format_string_value(value: u64) -> String {
    format!("v{value:0>width$}", width = STRING_VALUE_WIDTH)
}

fn normalize_text(input: &str, out: &mut String) {
    out.clear();
    out.reserve(input.len());
    let mut in_non_alpha = false;
    for &b in input.as_bytes() {
        if b.is_ascii_alphabetic() {
            out.push(b.to_ascii_lowercase() as char);
            in_non_alpha = false;
        } else if !in_non_alpha {
            out.push(' ');
            in_non_alpha = true;
        }
    }
}

fn format_utc_date_from_2000(day_offset: i64) -> String {
    // Civil date from days since 1970-01-01 (2000-01-01 is day 10957).
    let z = 10_957 + day_offset + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T00:00:00Z")
}

fn exists_columns(
    present: bool,
    doc_id: u64,
) -> (Option<u64>, Option<[u64; 2]>, Option<MultipleColumnsValue>) {
    if !present {
        return (None, None, None);
    }
    let multi = [doc_id, doc_id + 1];
    let multiple_columns = if doc_id % 2 == 0 {
        MultipleColumnsValue::Optional { optional: doc_id }
    } else {
        MultipleColumnsValue::Multivalued { multivalued: multi }
    };
    (Some(doc_id), Some(multi), Some(multiple_columns))
}

fn build_corpus_doc<'a>(doc: &'a WikiDoc, body: &'a str, doc_id: u64) -> CorpusDoc<'a> {
    let random_value = deterministic_hash(doc_id, 0) % 1_000;
    let noise = (deterministic_hash(doc_id, 1) >> 63) * 500;
    let ascending_value = doc_id / 10_000 + noise;
    let ascending_day = (doc_id / 10_000) as i64;
    let noisy_ascending_day = ascending_day + (deterministic_hash(doc_id, 2) % 31) as i64;

    let (optional_0d1pct, multivalued_0d1pct, multiple_columns_0d1pct) =
        exists_columns(deterministic_hash(doc_id, EXISTS_STREAM_BASE) % 1_000 == 0, doc_id);
    let (optional_10pct, multivalued_10pct, multiple_columns_10pct) = exists_columns(
        deterministic_hash(doc_id, EXISTS_STREAM_BASE + 1) % 10 == 0,
        doc_id,
    );
    let (optional_90pct, multivalued_90pct, multiple_columns_90pct) = exists_columns(
        deterministic_hash(doc_id, EXISTS_STREAM_BASE + 2) % 10 != 0,
        doc_id,
    );

    CorpusDoc {
        id: &doc.url,
        title: &doc.title,
        body,
        sort_field: deterministic_hash(doc_id, SORT_FIELD_STREAM) & 0xFFFF_FFFF,
        log_message: (doc_id < LOG_MESSAGE_DOCUMENTS).then_some(LOG_MESSAGE),
        num_rand: random_value,
        num_asc: ascending_value,
        num_rand_fast: random_value,
        num_asc_fast: ascending_value,
        date_asc: format_utc_date_from_2000(ascending_day),
        date_noisy_asc: format_utc_date_from_2000(noisy_ascending_day),
        str_unique: format_string_value(doc_id),
        str_uniform_card10: format_string_value(scenario_value(
            ValueDistribution::Uniform,
            doc_id,
            10,
            0,
        )),
        str_zipf_card10: format_string_value(scenario_value(
            ValueDistribution::Zipfian,
            doc_id,
            10,
            0,
        )),
        str_uniform_card100: format_string_value(scenario_value(
            ValueDistribution::Uniform,
            doc_id,
            100,
            EXTRA_UNION_STREAM_BASE,
        )),
        str_uniform_card1000: format_string_value(scenario_value(
            ValueDistribution::Uniform,
            doc_id,
            1_000,
            EXTRA_UNION_STREAM_BASE + 1,
        )),
        str_uniform_card10000: format_string_value(scenario_value(
            ValueDistribution::Uniform,
            doc_id,
            10_000,
            1,
        )),
        str_zipf_card10000: format_string_value(scenario_value(
            ValueDistribution::Zipfian,
            doc_id,
            10_000,
            1,
        )),
        nested_filter_card1: format_string_value(scenario_value(
            ValueDistribution::Uniform,
            doc_id,
            1,
            NESTED_FILTER_STREAM_BASE,
        )),
        nested_filter_card2: format_string_value(scenario_value(
            ValueDistribution::Uniform,
            doc_id,
            2,
            NESTED_FILTER_STREAM_BASE + 1,
        )),
        nested_filter_card10: format_string_value(scenario_value(
            ValueDistribution::Uniform,
            doc_id,
            10,
            NESTED_FILTER_STREAM_BASE + 2,
        )),
        nested_filter_card100: format_string_value(scenario_value(
            ValueDistribution::Uniform,
            doc_id,
            100,
            NESTED_FILTER_STREAM_BASE + 3,
        )),
        nested_filter_card1000: format_string_value(scenario_value(
            ValueDistribution::Uniform,
            doc_id,
            1_000,
            NESTED_FILTER_STREAM_BASE + 4,
        )),
        nested_filter_card10000: format_string_value(scenario_value(
            ValueDistribution::Uniform,
            doc_id,
            10_000,
            NESTED_FILTER_STREAM_BASE + 5,
        )),
        optional_0d1pct,
        multivalued_0d1pct,
        multiple_columns_0d1pct,
        optional_10pct,
        multivalued_10pct,
        multiple_columns_10pct,
        optional_90pct,
        multivalued_90pct,
        multiple_columns_90pct,
    }
}

fn main() -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::with_capacity(1 << 20, stdin.lock());
    let mut writer = BufWriter::with_capacity(1 << 20, stdout.lock());

    let mut line = String::new();
    let mut normalized = String::new();
    let mut doc_id = 0u64;

    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(doc) = serde_json::from_str::<WikiDoc>(trimmed) else {
            continue;
        };
        if doc.url.is_empty() {
            continue;
        }

        normalize_text(&doc.body, &mut normalized);
        let out_doc = build_corpus_doc(&doc, &normalized, doc_id);
        serde_json::to_writer(&mut writer, &out_doc)
            .map_err(|err| io::Error::new(io::ErrorKind::Other, err))?;
        writer.write_all(b"\n")?;

        doc_id += 1;
        if doc_id % 500_000 == 0 {
            eprintln!("transformed {doc_id} documents");
        }
    }

    writer.flush()?;
    eprintln!("done: transformed {doc_id} documents");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn normalize_text_matches_python_regex() {
        let mut out = String::new();
        normalize_text("\nJeon Hye-jin (actress, born 1988) — café!", &mut out);
        assert_eq!(out, " jeon hye jin actress born caf ");
        normalize_text("HelloWorld", &mut out);
        assert_eq!(out, "helloworld");
        normalize_text("", &mut out);
        assert_eq!(out, "");
    }

    #[test]
    fn utc_dates_handle_leap_years() {
        assert_eq!(format_utc_date_from_2000(0), "2000-01-01T00:00:00Z");
        assert_eq!(format_utc_date_from_2000(59), "2000-02-29T00:00:00Z");
        assert_eq!(format_utc_date_from_2000(60), "2000-03-01T00:00:00Z");
        assert_eq!(format_utc_date_from_2000(366), "2001-01-01T00:00:00Z");
        assert_eq!(format_utc_date_from_2000(366 + 59), "2001-03-01T00:00:00Z");
    }

    #[test]
    fn bounded_string_fields_cover_their_vocabulary() {
        for cardinality in [10u64, 100, 1_000, 10_000] {
            for distribution in [ValueDistribution::Uniform, ValueDistribution::Zipfian] {
                let values = (0..cardinality)
                    .map(|doc_id| scenario_value(distribution, doc_id, cardinality, 0))
                    .collect::<HashSet<_>>();
                assert_eq!(values.len() as u64, cardinality);
                assert!(scenario_value(distribution, cardinality, cardinality, 0) < cardinality);
            }
        }
    }

    #[test]
    fn two_term_unions_have_expected_hit_rates() {
        const NUM_DOCS: u64 = 1_000_000;
        let scenarios = [
            (10, 0, 0.20),
            (100, EXTRA_UNION_STREAM_BASE, 0.02),
            (1_000, EXTRA_UNION_STREAM_BASE + 1, 0.002),
            (10_000, 1, 0.0002),
        ];

        for (cardinality, stream, expected) in scenarios {
            let matches = (0..NUM_DOCS)
                .filter(|&doc_id| {
                    scenario_value(ValueDistribution::Uniform, doc_id, cardinality, stream) < 2
                })
                .count();
            let actual = matches as f64 / NUM_DOCS as f64;
            let tolerance = (expected * 0.15_f64).max(0.00005_f64);
            assert!(
                (actual - expected).abs() < tolerance,
                "cardinality {cardinality}: expected hit rate {expected}, got {actual}"
            );
        }
    }

    #[test]
    fn nested_filters_have_independent_expected_selectivity() {
        const NUM_DOCS: u64 = 1_000_000;
        let parent_docs = (0..NUM_DOCS)
            .filter(|&doc_id| scenario_value(ValueDistribution::Uniform, doc_id, 10, 0) < 2)
            .collect::<Vec<_>>();

        let expected_retention = [1.0, 0.5, 0.1, 0.01, 0.001, 0.0001];
        for ((offset, cardinality), expected) in [1u64, 2, 10, 100, 1_000, 10_000]
            .into_iter()
            .enumerate()
            .zip(expected_retention)
        {
            let retained = parent_docs
                .iter()
                .filter(|&&doc_id| {
                    scenario_value(
                        ValueDistribution::Uniform,
                        doc_id,
                        cardinality,
                        NESTED_FILTER_STREAM_BASE + offset as u64,
                    ) == 0
                })
                .count();
            let actual = retained as f64 / parent_docs.len() as f64;
            let tolerance = (expected * 0.15_f64).max(0.00005_f64);
            assert!(
                (actual - expected).abs() < tolerance,
                "cardinality {cardinality}: expected retention {expected}, got {actual}"
            );
        }
    }

    #[test]
    fn exists_columns_have_expected_selectivities() {
        const NUM_DOCS: u64 = 1_000_000;
        let p_0d1 = (0..NUM_DOCS)
            .filter(|&doc_id| deterministic_hash(doc_id, EXISTS_STREAM_BASE) % 1_000 == 0)
            .count() as f64
            / NUM_DOCS as f64;
        let p_10 = (0..NUM_DOCS)
            .filter(|&doc_id| deterministic_hash(doc_id, EXISTS_STREAM_BASE + 1) % 10 == 0)
            .count() as f64
            / NUM_DOCS as f64;
        let p_90 = (0..NUM_DOCS)
            .filter(|&doc_id| deterministic_hash(doc_id, EXISTS_STREAM_BASE + 2) % 10 != 0)
            .count() as f64
            / NUM_DOCS as f64;
        assert!((p_0d1 - 0.001).abs() < 0.00015, "0.1%: {p_0d1}");
        assert!((p_10 - 0.1).abs() < 0.005, "10%: {p_10}");
        assert!((p_90 - 0.9).abs() < 0.005, "90%: {p_90}");
    }
}
