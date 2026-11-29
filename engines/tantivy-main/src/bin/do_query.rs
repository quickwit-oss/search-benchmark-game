#![macro_use]
extern crate tantivy;

use tantivy::collector::{Collector, Count, SegmentCollector, TopDocs};
use tantivy::query::{BooleanQuery, ExistsQuery, FuzzyTermQuery, Query, QueryParser, Weight};
use tantivy::schema::Schema;
use tantivy::{DocId, Index, Order, Score, SegmentReader, Term, TERMINATED};

use std::collections::BinaryHeap;
use std::env;
use std::io::BufRead;
use std::path::Path;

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

fn parse_query(
    schema: &Schema,
    query_parser: &QueryParser,
    expression: &str,
) -> tantivy::Result<Box<dyn Query>> {
    if let Some(parsed) = parse_compatible_exists_expression(schema, query_parser, expression)? {
        return Ok(parsed);
    }
    if let Some(parsed) = parse_compatible_fuzzy_expression(schema, query_parser, expression)? {
        return Ok(parsed);
    }
    Ok(query_parser.parse_query(expression)?)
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
        let fields: Vec<&str> = line.split("\t").collect();
        assert_eq!(
            fields.len(),
            2,
            "Expected a line in the format <COMMAND> query."
        );
        let command = fields[0];
        let query = parse_query(&schema, &query_parser, fields[1])?;
        let count;
        match command {
            "COUNT" => {
                count = query.count(&searcher)?;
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
