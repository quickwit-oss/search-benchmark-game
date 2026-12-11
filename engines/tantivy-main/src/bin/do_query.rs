#![macro_use]
extern crate tantivy;

use tantivy::collector::sort_key::SortByStaticFastValue;
use tantivy::collector::{Collector, Count, SegmentCollector, TopDocs};
use tantivy::query::{
    AutomatonWeight, BooleanQuery, ConstScoreQuery, EnableScoring, ExistsQuery, FuzzyTermQuery,
    Occur, Query, QueryParser, Weight,
};
use tantivy::schema::{Field, Schema};
use tantivy::{
    DateTime, DocId, DocSet, Index, Order, Score, SegmentReader, Searcher, TantivyError, Term,
    TERMINATED,
};
use tantivy_fst::{Automaton, Regex};

use std::collections::BinaryHeap;
use std::env;
use std::io::BufRead;
use std::path::Path;
use std::sync::Arc;

fn main() {
    let args: Vec<String> = env::args().collect();
    main_inner(Path::new(&args[1])).unwrap()
}

struct Float(Score);

use std::cmp::Ordering;

impl Eq for Float {}

impl PartialEq for Float {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl PartialOrd for Float {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Float {
    fn cmp(&self, other: &Self) -> Ordering {
        other.0.partial_cmp(&self.0).unwrap_or(Ordering::Equal)
    }
}

fn checkpoints_pruning(
    weight: &dyn Weight,
    reader: &SegmentReader,
    n: usize,
) -> tantivy::Result<Vec<(DocId, Score, Score)>> {
    let mut heap: BinaryHeap<Float> = BinaryHeap::with_capacity(n);
    let mut checkpoints: Vec<(DocId, Score, Score)> = Vec::new();
    let mut limit: Score = 0.0;
    weight.for_each_pruning(Score::MIN, reader, &mut |doc, score| {
        checkpoints.push((doc, score, score));
        // println!("pruning doc={} score={} limit={}", doc, score, limit);
        heap.push(Float(score));
        if heap.len() > n {
            heap.pop().unwrap();
        }
        limit = heap.peek().unwrap().0;
        limit
    })?;
    Ok(checkpoints)
}

fn checkpoints_no_pruning(
    weight: &dyn Weight,
    reader: &SegmentReader,
    n: usize,
) -> tantivy::Result<Vec<(DocId, Score, Score)>> {
    let mut heap: BinaryHeap<Float> = BinaryHeap::with_capacity(n);
    let mut checkpoints: Vec<(DocId, Score, Score)> = Vec::new();
    let mut scorer = weight.scorer(reader, 1.0)?;
    let mut limit = Score::MIN;
    loop {
        if scorer.doc() == TERMINATED {
            break;
        }
        let doc = scorer.doc();
        let score = scorer.score();
        if score > limit {
            // println!("nopruning doc={} score={} limit={}", doc, score, limit);
            checkpoints.push((doc, limit, score));
            heap.push(Float(score));
            if heap.len() > n {
                heap.pop().unwrap();
            }
            limit = heap.peek().unwrap().0;
        }
        scorer.advance();
    }
    Ok(checkpoints)
}

/// Unordered, unscored `LIMIT n`: the first `n` live matches in doc order,
/// stopping as soon as they are found (SQL `... LIMIT 10` with no ORDER BY).
/// Returns the number of docs collected, i.e. min(n, total hits).
fn first_n(searcher: &Searcher, query: &dyn Query, n: usize) -> tantivy::Result<usize> {
    let weight = query.weight(EnableScoring::disabled_from_searcher(searcher))?;
    let mut collected = 0;
    for reader in searcher.segment_readers() {
        if collected >= n {
            break;
        }
        let alive_bitset = reader.alive_bitset();
        let mut scorer = weight.scorer(reader, 1.0)?;
        let mut doc = scorer.doc();
        while doc != TERMINATED && collected < n {
            if alive_bitset.map_or(true, |alive| alive.is_alive(doc)) {
                collected += 1;
            }
            doc = scorer.advance();
        }
    }
    Ok(collected)
}

fn assert_nearly_equals(left: Score, right: Score) -> bool {
    (left - right).abs() * 2.0 / (left + right).abs() < 0.000001
}

struct UnoptimizedCount;

struct UnoptimizedCountSegmentCollector(u64);

impl SegmentCollector for UnoptimizedCountSegmentCollector {
    type Fruit = u64;

    #[inline]
    fn collect(&mut self, _doc: DocId, _score: Score) {
        self.0 += 1;
    }

    #[inline]
    fn harvest(self) -> Self::Fruit {
        self.0
    }
}

impl Collector for UnoptimizedCount {
    type Fruit = u64;

    type Child = UnoptimizedCountSegmentCollector;

    #[inline]
    fn for_segment(
        &self,
        _segment_local_id: tantivy::SegmentOrdinal,
        _segment: &SegmentReader,
    ) -> tantivy::Result<Self::Child> {
        Ok(UnoptimizedCountSegmentCollector(0u64))
    }

    #[inline]
    fn requires_scoring(&self) -> bool {
        false
    }

    #[inline]
    fn merge_fruits(&self, segment_fruits: Vec<u64>) -> tantivy::Result<u64> {
        Ok(segment_fruits.into_iter().sum())
    }
}

const JSON_MIRRORED_FIELDS: &[&str] = &[
    "num_rand",
    "num_asc",
    "num_rand_fast",
    "num_asc_fast",
    "str_unique",
    "str_alnum",
    "str_uniform_card10",
    "str_zipf_card10",
    "str_uniform_card100",
    "str_uniform_card1000",
    "str_uniform_card10000",
    "str_zipf_card10000",
    "str_uniform_card100000",
    "str_zipf_card100000",
    "nested_filter_card1",
    "nested_filter_card2",
    "nested_filter_card10",
    "nested_filter_card100",
    "nested_filter_card1000",
    "nested_filter_card10000",
    "optional_0d1pct",
    "optional_10pct",
    "optional_90pct",
    "multivalued_0d1pct",
    "multivalued_10pct",
    "multivalued_90pct",
    "multiple_columns_0d1pct",
    "multiple_columns_10pct",
    "multiple_columns_90pct",
    "term_uniform",
    "term_clustered",
];

fn rewrite_query_for_json(expr: &str) -> String {
    let bytes = expr.as_bytes();
    let mut out = String::with_capacity(expr.len() + 32);
    let mut i = 0;
    let mut in_quote = false;
    let mut in_regex = false;
    while i < bytes.len() {
        let b = bytes[i];
        if !b.is_ascii() {
            let ch = expr[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if in_quote {
            out.push(b as char);
            if b == b'"' {
                in_quote = false;
            }
            i += 1;
            continue;
        }
        if in_regex {
            out.push(b as char);
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                let ch = expr[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                continue;
            } else if b == b'/' {
                in_regex = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_quote = true;
            out.push('"');
            i += 1;
            continue;
        }
        if b == b'/' && i > 0 && bytes[i - 1] == b':' {
            in_regex = true;
            out.push('/');
            i += 1;
            continue;
        }
        let at_boundary = i == 0 || matches!(bytes[i - 1], b' ' | b'\t' | b'+' | b'-' | b'(');
        if at_boundary && (b.is_ascii_alphabetic() || b == b'_') {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let ident = &expr[start..i];
            if i < bytes.len() && bytes[i] == b':' && JSON_MIRRORED_FIELDS.contains(&ident) {
                out.push_str("json.");
            }
            out.push_str(ident);
            continue;
        }
        out.push(b as char);
        i += 1;
    }
    out
}

struct JsonPathAutomaton {
    prefix: Vec<u8>,
    inner: Regex,
}

#[derive(Clone)]
enum JsonPathAutomatonState {
    Prefix(usize),
    Inner(<Regex as Automaton>::State),
    Dead,
}

impl Automaton for JsonPathAutomaton {
    type State = JsonPathAutomatonState;

    fn start(&self) -> Self::State {
        if self.prefix.is_empty() {
            JsonPathAutomatonState::Inner(self.inner.start())
        } else {
            JsonPathAutomatonState::Prefix(0)
        }
    }

    fn is_match(&self, state: &Self::State) -> bool {
        match state {
            JsonPathAutomatonState::Inner(s) => self.inner.is_match(s),
            _ => false,
        }
    }

    fn can_match(&self, state: &Self::State) -> bool {
        match state {
            JsonPathAutomatonState::Prefix(_) => true,
            JsonPathAutomatonState::Inner(s) => self.inner.can_match(s),
            JsonPathAutomatonState::Dead => false,
        }
    }

    fn will_always_match(&self, state: &Self::State) -> bool {
        match state {
            JsonPathAutomatonState::Inner(s) => self.inner.will_always_match(s),
            _ => false,
        }
    }

    fn accept(&self, state: &Self::State, byte: u8) -> Self::State {
        match *state {
            JsonPathAutomatonState::Prefix(idx) => {
                if byte == self.prefix[idx] {
                    if idx + 1 == self.prefix.len() {
                        JsonPathAutomatonState::Inner(self.inner.start())
                    } else {
                        JsonPathAutomatonState::Prefix(idx + 1)
                    }
                } else {
                    JsonPathAutomatonState::Dead
                }
            }
            JsonPathAutomatonState::Inner(ref s) => {
                let next = self.inner.accept(s, byte);
                if self.inner.can_match(&next) {
                    JsonPathAutomatonState::Inner(next)
                } else {
                    JsonPathAutomatonState::Dead
                }
            }
            JsonPathAutomatonState::Dead => JsonPathAutomatonState::Dead,
        }
    }
}

#[derive(Clone)]
struct JsonRegexQuery {
    field: Field,
    automaton: Arc<JsonPathAutomaton>,
}

impl std::fmt::Debug for JsonRegexQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JsonRegexQuery")
            .field("field", &self.field)
            .finish()
    }
}

impl JsonRegexQuery {
    fn new(field: Field, subpath: &str, pattern: &str) -> tantivy::Result<Self> {
        let mut term = Term::from_field_json_path(field, subpath, false);
        term.append_type_and_str("");
        let prefix = term.serialized_value_bytes().to_vec();
        let inner = Regex::new(pattern)
            .map_err(|err| TantivyError::InvalidArgument(format!("RegexQueryError: {err}")))?;
        Ok(Self {
            field,
            automaton: Arc::new(JsonPathAutomaton { prefix, inner }),
        })
    }
}

impl Query for JsonRegexQuery {
    fn weight(&self, _enabled_scoring: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        Ok(Box::new(AutomatonWeight::<JsonPathAutomaton>::new_for_json_path(
            self.field,
            self.automaton.clone(),
            &self.automaton.prefix,
        )))
    }
}

fn strip_outer_parens(expr: &str) -> &str {
    let trimmed = expr.trim();
    if !(trimmed.starts_with('(') && trimmed.ends_with(')')) {
        return trimmed;
    }
    let bytes = trimmed.as_bytes();
    let mut depth = 0i32;
    let mut in_quote = false;
    let mut in_regex = false;
    for (i, &b) in bytes.iter().enumerate() {
        if in_quote {
            if b == b'"' {
                in_quote = false;
            }
            continue;
        }
        if in_regex {
            if b == b'/' && bytes[i - 1] != b'\\' {
                in_regex = false;
            }
            continue;
        }
        match b {
            b'"' => in_quote = true,
            b'/' if i > 0 && bytes[i - 1] == b':' => in_regex = true,
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 && i + 1 < bytes.len() {
                    return trimmed;
                }
            }
            _ => {}
        }
    }
    if depth == 0 {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    }
}

fn split_top_level_clauses(expr: &str) -> Vec<&str> {
    let bytes = expr.as_bytes();
    let mut clauses = Vec::new();
    let mut start = 0usize;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut in_quote = false;
    let mut in_regex = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_quote {
            if b == b'"' {
                in_quote = false;
            }
            i += 1;
            continue;
        }
        if in_regex {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'/' {
                in_regex = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_quote = true,
            b'/' if i > 0 && bytes[i - 1] == b':' => in_regex = true,
            b'(' => paren += 1,
            b')' => paren -= 1,
            b'[' => bracket += 1,
            b']' => bracket -= 1,
            b' ' | b'\t' if paren == 0 && bracket == 0 => {
                let tok = expr[start..i].trim();
                let next_is_bracket = expr[i + 1..].trim_start().starts_with('[');
                if tok.ends_with(":IN") && next_is_bracket {
                    i += 1;
                    continue;
                }
                if !tok.is_empty() {
                    clauses.push(tok);
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = expr[start..].trim();
    if !tail.is_empty() {
        clauses.push(tail);
    }
    clauses
}

fn parse_query_with_json_regexes(
    schema: &Schema,
    query_parser: &QueryParser,
    expression: &str,
) -> tantivy::Result<Box<dyn Query>> {
    let expr = strip_outer_parens(expression);
    if !expr.contains("json.") || !expr.contains(":/") {
        return parse_query(schema, query_parser, expr);
    }
    let tokens = split_top_level_clauses(expr);
    if tokens.len() > 1 {
        if tokens.iter().any(|&t| t == "OR") {
            let mut or_subqueries = Vec::new();
            let mut cur_start = 0;
            for (idx, &tok) in tokens.iter().enumerate() {
                if tok == "OR" {
                    let sub = tokens[cur_start..idx].join(" ");
                    or_subqueries.push((
                        Occur::Should,
                        parse_query_with_json_regexes(schema, query_parser, &sub)?,
                    ));
                    cur_start = idx + 1;
                }
            }
            let tail = tokens[cur_start..].join(" ");
            or_subqueries.push((
                Occur::Should,
                parse_query_with_json_regexes(schema, query_parser, &tail)?,
            ));
            return Ok(Box::new(BooleanQuery::new(or_subqueries)));
        }
        let mut clauses = Vec::with_capacity(tokens.len());
        for tok in tokens {
            let (occur, rest) = if let Some(r) = tok.strip_prefix('+') {
                (Occur::Must, r)
            } else if let Some(r) = tok.strip_prefix('-') {
                (Occur::MustNot, r)
            } else {
                (Occur::Should, tok)
            };
            clauses.push((
                occur,
                parse_query_with_json_regexes(schema, query_parser, rest)?,
            ));
        }
        return Ok(Box::new(BooleanQuery::new(clauses)));
    }
    if let Some(rest) = expr.strip_prefix("json.") {
        if let Some((subpath, rhs)) = rest.split_once(":/") {
            if let Some(pattern) = rhs.strip_suffix('/') {
                let json_field = schema.get_field("json")?;
                return Ok(Box::new(JsonRegexQuery::new(json_field, subpath, pattern)?));
            }
        }
    }
    parse_query(schema, query_parser, expr)
}

fn parse_query(
    schema: &Schema,
    query_parser: &QueryParser,
    expression: &str,
) -> tantivy::Result<Box<dyn Query>> {
    if let Some(parsed) = parse_compatible_msm_expression(schema, query_parser, expression)? {
        return Ok(parsed);
    }
    if let Some(parsed) = parse_compatible_exists_expression(schema, query_parser, expression)? {
        return Ok(parsed);
    }
    if let Some(parsed) = parse_compatible_fuzzy_expression(schema, query_parser, expression)? {
        return Ok(parsed);
    }
    Ok(query_parser.parse_query(expression)?)
}

fn parse_compatible_msm_expression(
    schema: &Schema,
    query_parser: &QueryParser,
    expression: &str,
) -> tantivy::Result<Option<Box<dyn Query>>> {
    let trimmed = expression.trim();
    let Some(inner) = trimmed
        .strip_prefix("MSM(")
        .and_then(|rest| rest.strip_suffix(')'))
    else {
        return Ok(None);
    };
    let Some((min_str, clauses_str)) = inner.split_once(';') else {
        return Err(TantivyError::InvalidArgument(format!(
            "Invalid MSM syntax (expected MSM(k; clauses)): {expression}"
        )));
    };
    let min_should_match: usize = min_str.trim().parse().map_err(|_| {
        TantivyError::InvalidArgument(format!("Invalid MSM threshold: {min_str}"))
    })?;
    let tokens = split_top_level_clauses(clauses_str.trim());
    let mut clauses = Vec::with_capacity(tokens.len());
    for tok in tokens {
        if tok == "OR" {
            continue;
        }
        let sub = parse_query_with_json_regexes(schema, query_parser, tok)?;
        clauses.push((Occur::Should, sub));
    }
    let mut bq = BooleanQuery::new(clauses);
    bq.set_minimum_number_should_match(min_should_match);
    Ok(Some(Box::new(bq)))
}

fn parse_single_fuzzy(schema: &Schema, expr: &str) -> tantivy::Result<Option<Box<dyn Query>>> {
    if expr.chars().any(char::is_whitespace) {
        return Ok(None);
    }
    let Some((field_term, dist_str)) = expr.rsplit_once('~') else {
        return Ok(None);
    };
    let Ok(dist) = dist_str.parse::<u8>() else {
        return Ok(None);
    };
    if dist == 0 || dist > 2 {
        return Ok(None);
    }
    let Some((field_name, term_text)) = field_term.split_once(':') else {
        return Ok(None);
    };
    let field = schema.get_field(field_name)?;
    Ok(Some(Box::new(FuzzyTermQuery::new(
        Term::from_field_text(field, term_text),
        dist,
        true,
    ))))
}

fn parse_compatible_fuzzy_expression(
    schema: &Schema,
    query_parser: &QueryParser,
    expression: &str,
) -> tantivy::Result<Option<Box<dyn Query>>> {
    if let Some(fuzzy) = parse_single_fuzzy(schema, expression)? {
        return Ok(Some(fuzzy));
    }
    let Some(rest) = expression.strip_prefix('+') else {
        return Ok(None);
    };
    let Some((first_clause, second_clause)) = rest.rsplit_once(" +") else {
        return Ok(None);
    };
    let Some(fuzzy) = parse_single_fuzzy(schema, second_clause)? else {
        return Ok(None);
    };
    let first_query = parse_query(schema, query_parser, first_clause)?;
    Ok(Some(Box::new(BooleanQuery::intersection(vec![
        first_query,
        fuzzy,
    ]))))
}

fn parse_compatible_exists_expression(
    schema: &Schema,
    query_parser: &QueryParser,
    expression: &str,
) -> tantivy::Result<Option<Box<dyn Query>>> {
    if let Some(field) = expression.strip_suffix(":*") {
        if !field.is_empty() && !field.chars().any(char::is_whitespace) {
            return Ok(Some(Box::new(ExistsQuery::new(field.to_string(), true))));
        }
    }

    let required_expression = match expression.strip_prefix('+') {
        Some(rest) => rest,
        None => return Ok(None),
    };
    let (field, other_clause) = match required_expression.split_once(":* +") {
        Some(parts) => parts,
        None => return Ok(None),
    };
    if field.is_empty() || field.chars().any(char::is_whitespace) {
        return Ok(None);
    }
    let other_clause = other_clause
        .strip_prefix('(')
        .and_then(|clause| clause.strip_suffix(')'))
        .unwrap_or(other_clause);
    let other_query = parse_query(schema, query_parser, other_clause)?;
    Ok(Some(Box::new(BooleanQuery::intersection(vec![
        Box::new(ExistsQuery::new(field.to_string(), true)),
        other_query,
    ]))))
}

fn main_inner(index_dir: &Path) -> tantivy::Result<()> {
    let index = Index::open_in_dir(index_dir).expect("failed to open index");
    let schema = index.schema();
    let body_field = schema.get_field("body").expect("no body field?!");
    let mut query_parser = QueryParser::for_index(&index, vec![body_field]);
    query_parser.allow_regexes();
    let reader = index.reader()?;
    let searcher = reader.searcher();

    let stdin = std::io::stdin();
    for line_res in stdin.lock().lines() {
        let line = line_res?;
        let fields: Vec<&str> = line.split('\t').collect();
        assert!(
            fields.len() == 2 || fields.len() == 3,
            "Expected a line in the format <COMMAND>\\t<QUERY>[\\t<FILTER>]."
        );
        let raw_command = fields[0];
        let (command, use_json) = match raw_command.strip_suffix("_JSON") {
            Some(base) => (base, true),
            None => (raw_command, false),
        };
        let parse_expr = |raw: &str| -> tantivy::Result<Box<dyn Query>> {
            if use_json {
                let rewritten = rewrite_query_for_json(raw);
                parse_query_with_json_regexes(&schema, &query_parser, &rewritten)
            } else {
                parse_query(&schema, &query_parser, raw)
            }
        };
        let base_query = parse_expr(fields[1])?;
        let query: Box<dyn Query> = if fields.len() == 3 && !fields[2].trim().is_empty() {
            let filter_query = parse_expr(fields[2].trim())?;
            Box::new(BooleanQuery::new(vec![
                (Occur::Must, base_query),
                (
                    Occur::Must,
                    Box::new(ConstScoreQuery::new(filter_query, 0.0)),
                ),
            ]))
        } else {
            base_query
        };
        let count;
        match command {
            "COUNT" => {
                count = query.count(&searcher)?;
            }
            "FIRST_10" => {
                count = first_n(&searcher, query.as_ref(), 10)?;
            }
            "UNOPTIMIZED_COUNT" => {
                count = searcher.search(&query, &UnoptimizedCount)? as usize;
            }
            "TOP_10" => {
                let _top_k = searcher.search(&query, &TopDocs::with_limit(10).order_by_score())?;
                count = 1;
            }
            "TOP_100" => {
                let _top_k = searcher.search(&query, &TopDocs::with_limit(100).order_by_score())?;
                count = 1;
            }
            "TOP_1000" => {
                let _top_k =
                    searcher.search(&query, &TopDocs::with_limit(1000).order_by_score())?;
                count = 1;
            }
            "TOP_1_COUNT" => {
                let (_top_k, count_) =
                    searcher.search(&query, &(TopDocs::with_limit(1).order_by_score(), Count))?;
                count = count_;
            }
            "TOP_5_COUNT" => {
                let (_top_k, count_) =
                    searcher.search(&query, &(TopDocs::with_limit(5).order_by_score(), Count))?;
                count = count_;
            }
            "TOP_10_COUNT" => {
                let (_top_k, count_) =
                    searcher.search(&query, &(TopDocs::with_limit(10).order_by_score(), Count))?;
                count = count_;
            }
            "TOP_100_COUNT" => {
                let (_top_k, count_) =
                    searcher.search(&query, &(TopDocs::with_limit(100).order_by_score(), Count))?;
                count = count_;
            }
            "TOP_1000_COUNT" => {
                let (_top_k, count_) = searcher
                    .search(&query, &(TopDocs::with_limit(1000).order_by_score(), Count))?;
                count = count_;
            }
            "TOP_1_FF" => {
                let _top_k = searcher.search(&query, &TopDocs::with_limit(1).order_by_fast_field::<u64>("sort_field", Order::Desc))?;
                count = 1;
            }
            "TOP_10_FF" => {
                let _top_k = searcher.search(&query, &TopDocs::with_limit(10).order_by_fast_field::<u64>("sort_field", Order::Desc))?;
                count = 1;
            }
            "TOP_100_FF" => {
                let _top_k = searcher.search(&query, &TopDocs::with_limit(100).order_by_fast_field::<u64>("sort_field", Order::Desc))?;
                count = 1;
            }
            "TOP_1000_FF" => {
                let _top_k = searcher.search(&query, &TopDocs::with_limit(1000).order_by_fast_field::<u64>("sort_field", Order::Desc))?;
                count = 1;
            }
            "TOP_10_FF_COUNT" => {
                let (_top_k, count_) = searcher.search(
                    &query,
                    &(
                        TopDocs::with_limit(10).order_by_fast_field::<u64>("sort_field", Order::Desc),
                        Count,
                    ),
                )?;
                count = count_;
            }
            "TOP_100_FF_COUNT" => {
                let (_top_k, count_) = searcher.search(
                    &query,
                    &(
                        TopDocs::with_limit(100).order_by_fast_field::<u64>("sort_field", Order::Desc),
                        Count,
                    ),
                )?;
                count = count_;
            }
            "TOP_10_FF_MULTI" => {
                let multi_sort = (
                    (
                        SortByStaticFastValue::<DateTime>::for_field("date_noisy_asc"),
                        Order::Desc,
                    ),
                    (
                        SortByStaticFastValue::<u64>::for_field("sort_field"),
                        Order::Desc,
                    ),
                );
                let _top_k = searcher.search(&query, &TopDocs::with_limit(10).order_by(multi_sort))?;
                count = 1;
            }
            "TOP_100_FF_MULTI" => {
                let multi_sort = (
                    (
                        SortByStaticFastValue::<DateTime>::for_field("date_noisy_asc"),
                        Order::Desc,
                    ),
                    (
                        SortByStaticFastValue::<u64>::for_field("sort_field"),
                        Order::Desc,
                    ),
                );
                let _top_k = searcher.search(&query, &TopDocs::with_limit(100).order_by(multi_sort))?;
                count = 1;
            }
            "TOP_10_FF_MULTI_COUNT" => {
                let multi_sort = (
                    (
                        SortByStaticFastValue::<DateTime>::for_field("date_noisy_asc"),
                        Order::Desc,
                    ),
                    (
                        SortByStaticFastValue::<u64>::for_field("sort_field"),
                        Order::Desc,
                    ),
                );
                let (_top_k, count_) =
                    searcher.search(&query, &(TopDocs::with_limit(10).order_by(multi_sort), Count))?;
                count = count_;
            }
            "TOP_100_FF_MULTI_COUNT" => {
                let multi_sort = (
                    (
                        SortByStaticFastValue::<DateTime>::for_field("date_noisy_asc"),
                        Order::Desc,
                    ),
                    (
                        SortByStaticFastValue::<u64>::for_field("sort_field"),
                        Order::Desc,
                    ),
                );
                let (_top_k, count_) =
                    searcher.search(&query, &(TopDocs::with_limit(100).order_by(multi_sort), Count))?;
                count = count_;
            }
            "DEBUG_TOP_10" => {
                let weight = query.weight(tantivy::query::EnableScoring::enabled_from_searcher(
                    &searcher,
                ))?;
                for reader in searcher.segment_readers() {
                    let checkpoints_left = checkpoints_no_pruning(&*weight, reader, 10)?;
                    let checkpoints_right = checkpoints_pruning(&*weight, reader, 10)?;
                }
                count = 0;
            }
            _ => {
                println!("UNSUPPORTED");
                continue;
            }
        }
        println!("{}", count);
    }

    Ok(())
}
