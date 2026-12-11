//! Transform raw Wikipedia JSONL into the enriched benchmark corpus JSONL.
//!
//! Reads raw Wikipedia documents (`url`, `title`, `body`) from stdin and writes
//! JSONL documents to stdout with:
//! - original `search-benchmark-game` fields (`id`, `title`, `body`, `sort_field`)
//! - deterministic synthetic fields ported from `tantivy-query-benchmark`
//!   (`log_message`, numeric/date ranges, bounded uniform/Zipfian strings,
//!   independent nested-filter strings, and partial-presence exists columns).

use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

const WIKI_VOCAB_RAW: &str = include_str!("../../wiki_vocab_100k.txt");

fn wiki_vocab() -> &'static [&'static str] {
    static VOCAB: OnceLock<Vec<&'static str>> = OnceLock::new();
    VOCAB.get_or_init(|| {
        let words: Vec<&'static str> = WIKI_VOCAB_RAW.lines().collect();
        assert_eq!(words.len(), 100_000, "expected 100,000 Wikipedia vocab words");
        words
    })
}

const LOG_MESSAGE: &str = "java lang nullpointerexception at com";
const LOG_MESSAGE_DOCUMENTS: u64 = 1_000_000;
const EXTRA_UNION_STREAM_BASE: u64 = 100;
const NESTED_FILTER_STREAM_BASE: u64 = 1_000;
const EXISTS_STREAM_BASE: u64 = 2_000;
const HITRATE_UNIFORM_STREAM_BASE: u64 = 3_000;
const HITRATE_CLUSTERED_STREAM_BASE: u64 = 4_000;
const ALNUM_STREAM_BASE: u64 = 5_000;
const ALNUM_CARDINALITY: u64 = 1_000_000;
const UUID_V7_STREAM_BASE: u64 = 6_000;
const UUID_V7_EPOCH_MS: u64 = 1_735_689_600_000; // 2025-01-01T00:00:00Z
const LOG_TEXT_STREAM_BASE: u64 = 7_000;
const SORT_FIELD_STREAM: u64 = 99;
const STRING_VALUE_WIDTH: usize = 4;

const LOG_SERVICES: [&str; 12] = [
    "auth", "billing", "catalog", "checkout", "edge", "indexer", "ingest", "metrics", "payments",
    "query", "router", "searcher",
];
const LOG_REGIONS: [&str; 8] = [
    "us-east-1", "us-west-2", "eu-west-1", "eu-central-1", "ap-northeast-1", "ap-southeast-1",
    "ca-central-1", "sa-east-1",
];
const LOG_ENDPOINTS: [&str; 10] = [
    "v2/search/logs", "v2/orders/checkout", "v1/auth/token", "v2/metrics/query",
    "v1/catalog/items", "v2/ingest/batch", "v1/billing/invoice", "v2/users/profile",
    "v1/health/ready", "v2/traces/spans",
];
const LOG_PATHS: [&str; 8] = [
    "/var/log/datadog/searcher/segment-04/index",
    "/opt/quickwit/src/postings/block-decoder:418",
    "/srv/app/workers/query-executor/pipeline:214",
    "/etc/service/config/cluster-routing/shards:88",
    "/var/lib/storage/cache/disk-eviction/lru:109",
    "/usr/local/bin/ingestor/wal/compactor:532",
    "/tmp/runtime/grpc/connection-pool/client:76",
    "/home/deploy/release/api-gateway/middleware:301",
];
const LOG_EXCEPTIONS: [&str; 8] = [
    "NullPointerException: upstream timeout at com/datadog/search/QueryExecutor/execute(214) caused by StatusRuntimeException",
    "TimeoutException: deadline exceeded at com/datadog/ingest/BatchWriter/flush(189) caused by SocketTimeoutException",
    "OutOfMemoryError: heap exhausted at com/datadog/index/SegmentMerger/merge(512) caused by AllocationFailure",
    "IllegalStateException: closed reader at com/datadog/cache/BlockStore/read(94) caused by IOException",
    "ConnectException: connection refused at com/datadog/rpc/GrpcChannel/dial(307) caused by NetworkUnreachable",
    "ParseException: invalid syntax at com/datadog/query/Parser/parse(142) caused by UnexpectedToken",
    "ChecksumException: corrupt block at com/datadog/storage/SstableReader/load(276) caused by DataIntegrityError",
    "RateLimitException: quota exceeded at com/datadog/gateway/Limiter/acquire(63) caused by BackpressureError",
];
const LOG_UNICODE_SNIPPETS: [&str; 10] = [
    "münchen café résumé naïve",
    "zürich straße über größer",
    "são paulo coração ação",
    "montréal élève château français",
    "ошибка сервис запрос подключение",
    "таймаут кластер поиск индекс",
    "σφάλμα δίκτυο υπηρεσία αναζήτηση",
    "español mañana niño cañón",
    "łódź żółć gdańsk kraków",
    "reykjavík fjörður þórðarson",
];

const ALNUM_PREFIXES: [&str; 25] = [
    "api", "app", "auth", "cache", "db", "edge", "env", "gw", "host", "idx", "job", "k8s", "log",
    "mem", "net", "node", "pod", "req", "rpc", "svc", "tag", "uid", "url", "usr", "web",
];
const ALNUM_MIDS: [&str; 25] = [
    "alpha", "beta", "core", "data", "east", "fast", "grid", "hash", "init", "join", "kern",
    "link", "main", "norm", "open", "pool", "quad", "root", "sync", "task", "unit", "view", "west",
    "xmit", "zone",
];

const CLUSTERED_CORPUS_DOCS: f64 = 5_000_000.0;
const CLUSTERED_DRIFT_SCALE: f64 = 0.001;
const CLUSTERED_OCTAVES: usize = 3;
const CLUSTERED_SIGNAL_FRAC: f64 = 0.3;

const HITRATE_TERMS: [(&str, f64); 7] = [
    ("p0d01pct", 0.0001),
    ("p0d1pct", 0.001),
    ("p1pct", 0.01),
    ("p10pct", 0.1),
    ("p18pct", 0.18),
    ("p50pct", 0.5),
    ("p70pct", 0.7),
];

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
struct StructuredFields {
    num_rand: u64,
    num_asc: u64,
    num_rand_fast: u64,
    num_asc_fast: u64,
    str_unique: String,
    str_alnum: String,
    str_uniform_card10: String,
    str_zipf_card10: String,
    str_uniform_card100: String,
    str_uniform_card1000: String,
    str_uniform_card10000: &'static str,
    str_zipf_card10000: &'static str,
    str_uniform_card100000: &'static str,
    str_zipf_card100000: &'static str,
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

#[derive(Serialize)]
struct JsonFields<'a> {
    #[serde(flatten)]
    structured: &'a StructuredFields,
    #[serde(skip_serializing_if = "Option::is_none")]
    term_uniform: Option<Vec<&'a str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    term_clustered: Option<Vec<&'a str>>,
}

#[derive(Serialize)]
struct CorpusDoc<'a> {
    id: &'a str,
    title: &'a str,
    body: &'a str,
    sort_field: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    log_message: Option<&'static str>,
    log_text: String,
    date_asc: String,
    date_noisy_asc: String,
    #[serde(flatten)]
    structured: &'a StructuredFields,
    #[serde(skip_serializing_if = "Option::is_none")]
    term_uniform: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    term_clustered: Option<&'a str>,
    json: JsonFields<'a>,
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

/// Deterministic RFC 9562 UUIDv7 (`xxxxxxxx-xxxx-7xxx-[89ab]xxx-xxxxxxxxxxxx`)
/// with a ~10 ms/doc time-ordered prefix (~14 hours across 5M docs) and
/// 74 bits of deterministic random hex payload.
fn format_uuid_v7(doc_id: u64) -> String {
    let jitter = deterministic_hash(doc_id, UUID_V7_STREAM_BASE) % 20;
    let ts_ms = UUID_V7_EPOCH_MS + doc_id * 10 + jitter;
    let h1 = deterministic_hash(doc_id, UUID_V7_STREAM_BASE + 1);
    let h2 = deterministic_hash(doc_id, UUID_V7_STREAM_BASE + 2);
    let ts_hi = (ts_ms >> 16) as u32;
    let ts_lo = (ts_ms & 0xffff) as u16;
    let ver_rand_a = 0x7000 | ((h1 & 0x0fff) as u16);
    let var_rand_b_hi = 0x8000 | (((h1 >> 12) & 0x3fff) as u16);
    let rand_b_lo = h2 & 0x0000_ffff_ffff_ffff;
    format!("{ts_hi:08x}-{ts_lo:04x}-{ver_rand_a:04x}-{var_rand_b_hi:04x}-{rand_b_lo:012x}")
}

/// Deterministic log-like alphanumeric key with 1M cardinality:
/// ~95% contain digits at early, middle, or late depths; ~5% contain no digits
/// (testing `[^0-9]+` automaton pruning across digit-heavy vocabularies).
fn format_alnum_value(key_id: u64) -> String {
    let h = deterministic_hash(key_id, ALNUM_STREAM_BASE + 1);
    let prefix = ALNUM_PREFIXES[(h as usize) % ALNUM_PREFIXES.len()];
    let mid = ALNUM_MIDS[((h >> 16) as usize) % ALNUM_MIDS.len()];
    if key_id % 20 == 0 {
        let mut tail = [0u8; 6];
        let mut v = key_id / 20;
        for b in tail.iter_mut().rev() {
            *b = b'a' + (v % 26) as u8;
            v /= 26;
        }
        let tail_str = std::str::from_utf8(&tail).expect("ascii letters");
        format!("{prefix}_{mid}_{tail_str}")
    } else {
        let d5 = (h >> 32) % 100_000;
        let d2 = (h >> 48) % 100;
        match key_id % 3 {
            0 => format!("{prefix}_{mid}_{d5:05}"),
            1 => format!("{prefix}_{:03}_{mid}_{d2:02}", d5 % 1_000),
            _ => format!("{prefix}{d2:02}_{mid}_x{:04x}", (h >> 20) & 0xffff),
        }
    }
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

fn uniform_f64(doc_id: u64, stream: u64) -> f64 {
    ((deterministic_hash(doc_id, stream) >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
}

fn standard_normal(doc_id: u64, stream_a: u64, stream_b: u64) -> f64 {
    let u1 = 1.0 - uniform_f64(doc_id, stream_a); // strictly in (0, 1]
    let u2 = uniform_f64(doc_id, stream_b);
    (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
}

/// Inverse standard-normal CDF via Acklam's rational approximation.
fn inverse_normal_cdf(p: f64) -> f64 {
    const A: [f64; 6] = [
        -3.969683028665376e+01,
        2.209460984245205e+02,
        -2.759285104469687e+02,
        1.383577518672690e+02,
        -3.066479806614716e+01,
        2.506628277459239e+00,
    ];
    const B: [f64; 5] = [
        -5.447609879822406e+01,
        1.615858368580409e+02,
        -1.556989798598866e+02,
        6.680131188771972e+01,
        -1.328068155288572e+01,
    ];
    const C: [f64; 6] = [
        -7.784894002430293e-03,
        -3.223964580411365e-01,
        -2.400758277161838e+00,
        -2.549732539343734e+00,
        4.374664141464968e+00,
        2.938163982698783e+00,
    ];
    const D: [f64; 4] = [
        7.784695709041462e-03,
        3.224671290700398e-01,
        2.445134137142996e+00,
        3.754408661907416e+00,
    ];
    const P_LOW: f64 = 0.02425;
    if p < P_LOW {
        let q = (-2.0 * p.ln()).sqrt();
        (((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    } else if p <= 1.0 - P_LOW {
        let q = p - 0.5;
        let r = q * q;
        (((((A[0] * r + A[1]) * r + A[2]) * r + A[3]) * r + A[4]) * r + A[5]) * q
            / (((((B[0] * r + B[1]) * r + B[2]) * r + B[3]) * r + B[4]) * r + 1.0)
    } else {
        let q = (-2.0 * (1.0 - p).ln()).sqrt();
        -(((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    }
}

struct Ar1Octave {
    rho: f64,
    innovation_sd: f64,
    state: f64,
}

struct ClusteredTermState {
    token: &'static str,
    threshold: f64,
    octave_weight: f64,
    noise_sd: f64,
    stream_base: u64,
    octaves: [Ar1Octave; CLUSTERED_OCTAVES],
}

impl ClusteredTermState {
    fn new(token: &'static str, p_a: f64, stream_base: u64, num_docs: f64) -> Self {
        let octaves = std::array::from_fn(|j| {
            let len = (CLUSTERED_DRIFT_SCALE * num_docs / 4f64.powi(j as i32)).max(1.0);
            let rho = (-1.0 / len).exp();
            Ar1Octave {
                rho,
                innovation_sd: (1.0 - rho * rho).sqrt(),
                state: 0.0,
            }
        });
        Self {
            token,
            threshold: inverse_normal_cdf(1.0 - p_a),
            octave_weight: (CLUSTERED_SIGNAL_FRAC / CLUSTERED_OCTAVES as f64).sqrt(),
            noise_sd: (1.0 - CLUSTERED_SIGNAL_FRAC).sqrt(),
            stream_base,
            octaves,
        }
    }

    fn next_hit(&mut self, doc_id: u64) -> bool {
        let mut latent =
            self.noise_sd * standard_normal(doc_id, self.stream_base, self.stream_base + 1);
        for (j, octave) in self.octaves.iter_mut().enumerate() {
            let s = self.stream_base + 2 + (j as u64) * 2;
            let noise = octave.innovation_sd * standard_normal(doc_id, s, s + 1);
            octave.state = octave.rho * octave.state + noise;
            latent += self.octave_weight * octave.state;
        }
        latent > self.threshold
    }
}

struct HitRateGenerator {
    clustered: [ClusteredTermState; HITRATE_TERMS.len()],
}

impl HitRateGenerator {
    fn new(num_docs: f64) -> Self {
        let clustered = std::array::from_fn(|i| {
            let (token, p_a) = HITRATE_TERMS[i];
            ClusteredTermState::new(
                token,
                p_a,
                HITRATE_CLUSTERED_STREAM_BASE + (i as u64) * 16,
                num_docs,
            )
        });
        Self { clustered }
    }

    fn fill(&mut self, doc_id: u64, uniform_out: &mut String, clustered_out: &mut String) {
        uniform_out.clear();
        clustered_out.clear();
        for (i, &(token, p_a)) in HITRATE_TERMS.iter().enumerate() {
            if uniform_f64(doc_id, HITRATE_UNIFORM_STREAM_BASE + i as u64) < p_a {
                if !uniform_out.is_empty() {
                    uniform_out.push(' ');
                }
                uniform_out.push_str(token);
            }
            if self.clustered[i].next_hit(doc_id) {
                if !clustered_out.is_empty() {
                    clustered_out.push(' ');
                }
                clustered_out.push_str(self.clustered[i].token);
            }
        }
    }
}

fn build_structured_fields(doc_id: u64) -> StructuredFields {
    let random_value = deterministic_hash(doc_id, 0) % 1_000;
    let noise = (deterministic_hash(doc_id, 1) >> 63) * 500;
    let ascending_value = doc_id / 10_000 + noise;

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

    StructuredFields {
        num_rand: random_value,
        num_asc: ascending_value,
        num_rand_fast: random_value,
        num_asc_fast: ascending_value,
        str_unique: format_uuid_v7(doc_id),
        str_alnum: format_alnum_value(scenario_value(
            ValueDistribution::Uniform,
            doc_id,
            ALNUM_CARDINALITY,
            ALNUM_STREAM_BASE,
        )),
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
        str_uniform_card10000: wiki_vocab()[scenario_value(
            ValueDistribution::Uniform,
            doc_id,
            10_000,
            1,
        ) as usize],
        str_zipf_card10000: wiki_vocab()[scenario_value(
            ValueDistribution::Zipfian,
            doc_id,
            10_000,
            1,
        ) as usize],
        str_uniform_card100000: wiki_vocab()[scenario_value(
            ValueDistribution::Uniform,
            doc_id,
            100_000,
            EXTRA_UNION_STREAM_BASE + 2,
        ) as usize],
        str_zipf_card100000: wiki_vocab()[scenario_value(
            ValueDistribution::Zipfian,
            doc_id,
            100_000,
            EXTRA_UNION_STREAM_BASE + 3,
        ) as usize],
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

fn split_nonempty_terms(s: &str) -> Option<Vec<&str>> {
    if s.is_empty() {
        None
    } else {
        Some(s.split(' ').collect())
    }
}

fn format_log_text(doc_id: u64) -> String {
    let h0 = deterministic_hash(doc_id, LOG_TEXT_STREAM_BASE);
    let h1 = deterministic_hash(doc_id, LOG_TEXT_STREAM_BASE + 1);
    let service = LOG_SERVICES[(h0 as usize) % LOG_SERVICES.len()];
    let region = LOG_REGIONS[((h0 >> 8) as usize) % LOG_REGIONS.len()];
    let endpoint = LOG_ENDPOINTS[((h0 >> 16) as usize) % LOG_ENDPOINTS.len()];
    let path = LOG_PATHS[((h0 >> 24) as usize) % LOG_PATHS.len()];
    let exc = LOG_EXCEPTIONS[((h1) as usize) % LOG_EXCEPTIONS.len()];
    let unicode = LOG_UNICODE_SNIPPETS[((h1 >> 8) as usize) % LOG_UNICODE_SNIPPETS.len()];
    let status = match (h1 >> 16) % 20 {
        0 => 503,
        1 => 500,
        2 => 429,
        3..=5 => 404,
        _ => 200,
    };
    let retry = (h1 >> 24) % 5;
    let level = if status >= 500 {
        "ERROR"
    } else if status >= 400 {
        "WARN"
    } else {
        "INFO"
    };
    format!(
        "{level} https://api-{service}/{endpoint}?region={region}&status={status}&retry={retry} path={path} {exc} {unicode}"
    )
}

fn build_corpus_doc<'a>(
    doc: &'a WikiDoc,
    body: &'a str,
    doc_id: u64,
    structured: &'a StructuredFields,
    term_uniform: &'a str,
    term_clustered: &'a str,
) -> CorpusDoc<'a> {
    let ascending_day = (doc_id / 10_000) as i64;
    let noisy_ascending_day = ascending_day + (deterministic_hash(doc_id, 2) % 31) as i64;

    CorpusDoc {
        id: &doc.url,
        title: &doc.title,
        body,
        sort_field: deterministic_hash(doc_id, SORT_FIELD_STREAM) & 0xFFFF_FFFF,
        log_message: (doc_id < LOG_MESSAGE_DOCUMENTS).then_some(LOG_MESSAGE),
        log_text: format_log_text(doc_id),
        date_asc: format_utc_date_from_2000(ascending_day),
        date_noisy_asc: format_utc_date_from_2000(noisy_ascending_day),
        structured,
        term_uniform: (!term_uniform.is_empty()).then_some(term_uniform),
        term_clustered: (!term_clustered.is_empty()).then_some(term_clustered),
        json: JsonFields {
            structured,
            term_uniform: split_nonempty_terms(term_uniform),
            term_clustered: split_nonempty_terms(term_clustered),
        },
    }
}

fn main() -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::with_capacity(1 << 20, stdin.lock());
    let mut writer = BufWriter::with_capacity(1 << 20, stdout.lock());

    let mut line = String::new();
    let mut normalized = String::new();
    let mut term_uniform = String::with_capacity(64);
    let mut term_clustered = String::with_capacity(64);
    let mut hitrate_gen = HitRateGenerator::new(CLUSTERED_CORPUS_DOCS);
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
        hitrate_gen.fill(doc_id, &mut term_uniform, &mut term_clustered);
        let structured = build_structured_fields(doc_id);
        let out_doc = build_corpus_doc(
            &doc,
            &normalized,
            doc_id,
            &structured,
            &term_uniform,
            &term_clustered,
        );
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

    #[test]
    fn hitrate_uniform_and_clustered_terms_match_targets_and_clustering() {
        const NUM_DOCS: u64 = 300_000;
        let mut gen = HitRateGenerator::new(NUM_DOCS as f64);
        let mut u_buf = String::new();
        let mut c_buf = String::new();
        let mut u_counts = [0usize; HITRATE_TERMS.len()];
        let mut c_counts = [0usize; HITRATE_TERMS.len()];
        let mut u_adj_10 = 0usize;
        let mut c_adj_10 = 0usize;
        let mut prev_u_10 = false;
        let mut prev_c_10 = false;

        for doc_id in 0..NUM_DOCS {
            gen.fill(doc_id, &mut u_buf, &mut c_buf);
            for (i, &(token, _)) in HITRATE_TERMS.iter().enumerate() {
                let u_hit = u_buf.split(' ').any(|t| t == token);
                let c_hit = c_buf.split(' ').any(|t| t == token);
                if u_hit {
                    u_counts[i] += 1;
                }
                if c_hit {
                    c_counts[i] += 1;
                }
                if token == "p10pct" {
                    if u_hit && prev_u_10 {
                        u_adj_10 += 1;
                    }
                    if c_hit && prev_c_10 {
                        c_adj_10 += 1;
                    }
                    prev_u_10 = u_hit;
                    prev_c_10 = c_hit;
                }
            }
        }

        for (i, &(token, expected)) in HITRATE_TERMS.iter().enumerate() {
            let u_actual = u_counts[i] as f64 / NUM_DOCS as f64;
            let c_actual = c_counts[i] as f64 / NUM_DOCS as f64;
            let u_tol = (expected * 0.25).max(0.0001);
            let c_tol = (expected * 0.45).max(0.0002);
            assert!(
                (u_actual - expected).abs() < u_tol,
                "uniform {token}: expected {expected}, got {u_actual}"
            );
            assert!(
                (c_actual - expected).abs() < c_tol,
                "clustered {token}: expected {expected}, got {c_actual}"
            );
        }

        // At p=0.10 with CLUSTERED_SIGNAL_FRAC=0.3, bivariate normal P(hit_t & hit_{t-1}) ≈ 0.0198 vs uniform 0.01.
        assert!(
            c_adj_10 * 2 > u_adj_10 * 3,
            "expected clustered p10pct to be burstier than uniform: clustered={c_adj_10}, uniform={u_adj_10}"
        );
    }

    #[test]
    fn corpus_doc_mirrors_structured_fields_into_json_without_root_text() {
        let wiki = WikiDoc {
            url: "https://example.org/1".to_string(),
            title: "Sample Title".to_string(),
            body: "sample body".to_string(),
        };
        let structured = build_structured_fields(42);
        let doc = build_corpus_doc(&wiki, "sample body", 42, &structured, "p10pct p50pct", "");
        let v = serde_json::to_value(&doc).unwrap();
        let json_obj = v["json"].as_object().unwrap();
        assert_eq!(json_obj["str_unique"], v["str_unique"]);
        assert_eq!(json_obj["str_uniform_card10000"], v["str_uniform_card10000"]);
        assert_eq!(json_obj["str_uniform_card100000"], v["str_uniform_card100000"]);
        assert!(v["str_uniform_card10000"]
            .as_str()
            .unwrap()
            .bytes()
            .all(|b| b.is_ascii_lowercase()));
        assert!(v["str_uniform_card100000"]
            .as_str()
            .unwrap()
            .bytes()
            .all(|b| b.is_ascii_lowercase()));
        assert_eq!(json_obj["num_rand"], v["num_rand"]);
        assert_eq!(json_obj["term_uniform"], serde_json::json!(["p10pct", "p50pct"]));
        assert!(!json_obj.contains_key("term_clustered"));
        for root_only in [
            "id",
            "title",
            "body",
            "log_message",
            "sort_field",
            "date_asc",
            "date_noisy_asc",
        ] {
            assert!(!json_obj.contains_key(root_only), "unexpected {root_only} in json");
        }
    }

    #[test]
    fn str_unique_is_valid_unique_uuid_v7() {
        const SAMPLE: u64 = 100_000;
        let mut unique = HashSet::with_capacity(SAMPLE as usize);
        for doc_id in 0..SAMPLE {
            let u = format_uuid_v7(doc_id);
            let b = u.as_bytes();
            assert_eq!(b.len(), 36);
            assert_eq!(b[8], b'-');
            assert_eq!(b[13], b'-');
            assert_eq!(b[14], b'7');
            assert_eq!(b[18], b'-');
            assert!(matches!(b[19], b'8' | b'9' | b'a' | b'b'));
            assert_eq!(b[23], b'-');
            assert!(unique.insert(u));
        }
    }

    #[test]
    fn str_alnum_is_mostly_digits_with_pure_alpha_slice() {
        const SAMPLE: u64 = 100_000;
        let mut without_digits = 0u64;
        let mut unique = HashSet::with_capacity(SAMPLE as usize);
        for key_id in 0..SAMPLE {
            let val = format_alnum_value(key_id);
            if !val.bytes().any(|b| b.is_ascii_digit()) {
                without_digits += 1;
            }
            unique.insert(val);
        }
        // 5% of key_ids have no generated digits; 24/25 prefixes also have no digit (all except "k8s") -> ~4.8%.
        let frac = without_digits as f64 / SAMPLE as f64;
        assert!(
            (frac - 0.048).abs() < 0.005,
            "expected ~4.8% digit-free str_alnum keys, got {frac:.4}"
        );
        assert!(
            unique.len() as u64 > SAMPLE * 95 / 100,
            "expected high uniqueness in str_alnum sample, got {}",
            unique.len()
        );
    }
}
