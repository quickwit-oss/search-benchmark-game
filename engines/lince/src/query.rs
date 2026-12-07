//! Parser of the query grammar:
//!
//! ```text
//! query  := clause (" "+ clause)*
//! clause := ("+" | "-")? (term | "\"" term (" "+ term)* "\"")
//! ```
//!
//! Any other Lucene syntax is `Unsupported`.

use crate::tokenizer::tokenize;

/// A term or a phrase, already tokenized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Leaf {
    Term(String),
    Phrase(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Clause {
    Must(Leaf),
    Should(Leaf),
    MustNot(Leaf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    pub clauses: Vec<Clause>,
}

/// The query is outside the supported grammar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unsupported;

/// Characters of Lucene syntax the grammar does not support.
const RESERVED: &[char] = &[
    '(', ')', ':', '~', '^', '*', '?', '!', '&', '|', '{', '}', '[', ']', '\\', '/',
];

const OPERATORS: &[&str] = &["AND", "OR", "NOT"];

pub fn parse(input: &str) -> Result<Query, Unsupported> {
    if input.contains(RESERVED) {
        return Err(Unsupported);
    }
    let mut clauses = Vec::new();
    let mut rest = input.trim_start_matches(' ');
    while !rest.is_empty() {
        let (make, body): (fn(Leaf) -> Clause, &str) = match rest.as_bytes()[0] {
            b'+' => (Clause::Must, &rest[1..]),
            b'-' => (Clause::MustNot, &rest[1..]),
            _ => (Clause::Should, rest),
        };
        let (leaf, after) = if let Some(inner) = body.strip_prefix('"') {
            let end = inner.find('"').ok_or(Unsupported)?;
            (phrase_leaf(&inner[..end])?, &inner[end + 1..])
        } else {
            let end = body.find(' ').unwrap_or(body.len());
            (term_leaf(&body[..end])?, &body[end..])
        };
        if !(after.is_empty() || after.starts_with(' ')) {
            return Err(Unsupported);
        }
        clauses.push(make(leaf));
        rest = after.trim_start_matches(' ');
    }
    if clauses.is_empty() {
        return Err(Unsupported);
    }
    Ok(Query { clauses })
}

/// A bare term must tokenize into exactly one token.
fn term_leaf(word: &str) -> Result<Leaf, Unsupported> {
    if word.contains(['+', '-', '"']) || OPERATORS.contains(&word) {
        return Err(Unsupported);
    }
    let mut tokens = tokenize(word);
    if tokens.len() != 1 {
        return Err(Unsupported);
    }
    Ok(Leaf::Term(tokens.pop().unwrap().text))
}

/// A phrase of one token is a term; a phrase without tokens is unsupported.
fn phrase_leaf(content: &str) -> Result<Leaf, Unsupported> {
    let mut tokens: Vec<String> = tokenize(content).into_iter().map(|t| t.text).collect();
    match tokens.len() {
        0 => Err(Unsupported),
        1 => Ok(Leaf::Term(tokens.pop().unwrap())),
        _ => Ok(Leaf::Phrase(tokens)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(t: &str) -> Leaf {
        Leaf::Term(t.to_string())
    }

    fn phrase(ts: &[&str]) -> Leaf {
        Leaf::Phrase(ts.iter().map(|t| t.to_string()).collect())
    }

    fn clauses(input: &str) -> Vec<Clause> {
        parse(input).expect(input).clauses
    }

    #[test]
    fn single_term() {
        assert_eq!(clauses("the"), vec![Clause::Should(term("the"))]);
    }

    #[test]
    fn intersection() {
        assert_eq!(
            clauses("+a +b"),
            vec![Clause::Must(term("a")), Clause::Must(term("b"))]
        );
    }

    #[test]
    fn union() {
        assert_eq!(
            clauses("a b"),
            vec![Clause::Should(term("a")), Clause::Should(term("b"))]
        );
    }

    #[test]
    fn phrase_query() {
        assert_eq!(
            clauses("\"a b\""),
            vec![Clause::Should(phrase(&["a", "b"]))]
        );
    }

    #[test]
    fn intersection_union() {
        assert_eq!(
            clauses("remote +work"),
            vec![Clause::Should(term("remote")), Clause::Must(term("work"))]
        );
    }

    #[test]
    fn negated() {
        assert_eq!(
            clauses("+python -snake -monty"),
            vec![
                Clause::Must(term("python")),
                Clause::MustNot(term("snake")),
                Clause::MustNot(term("monty")),
            ]
        );
    }

    #[test]
    fn phrase_inside_intersection() {
        assert_eq!(
            clauses("+\"the who\" +uk"),
            vec![
                Clause::Must(phrase(&["the", "who"])),
                Clause::Must(term("uk")),
            ]
        );
    }

    #[test]
    fn single_token_phrase_is_a_term() {
        assert_eq!(clauses("\"who\""), vec![Clause::Should(term("who"))]);
        assert_eq!(clauses("-\" who \""), vec![Clause::MustNot(term("who"))]);
    }

    #[test]
    fn terms_are_tokenized() {
        assert_eq!(clauses("Who"), vec![Clause::Should(term("who"))]);
        assert_eq!(
            clauses("\"The  WHO\""),
            vec![Clause::Should(phrase(&["the", "who"]))]
        );
    }

    #[test]
    fn extra_spaces_between_clauses() {
        assert_eq!(
            clauses("a   +b"),
            vec![Clause::Should(term("a")), Clause::Must(term("b"))]
        );
    }

    fn unsupported(input: &str) {
        assert_eq!(parse(input), Err(Unsupported), "{input:?}");
    }

    #[test]
    fn parentheses_are_unsupported() {
        unsupported("(a b)");
        unsupported("+a +(b c)");
    }

    #[test]
    fn field_is_unsupported() {
        unsupported("text:a");
    }

    #[test]
    fn fuzzy_and_slop_are_unsupported() {
        unsupported("a~");
        unsupported("a~2");
        unsupported("\"a b\"~2");
    }

    #[test]
    fn boost_is_unsupported() {
        unsupported("a^2");
    }

    #[test]
    fn wildcards_are_unsupported() {
        unsupported("a*");
        unsupported("a?c");
    }

    #[test]
    fn unclosed_quote_is_unsupported() {
        unsupported("\"a b");
        unsupported("+a \"b");
    }

    #[test]
    fn empty_phrase_is_unsupported() {
        unsupported("\"\"");
        unsupported("\"  \"");
        unsupported("a +\"\"");
    }

    #[test]
    fn boolean_operators_are_unsupported() {
        unsupported("a AND b");
        unsupported("a OR b");
        unsupported("NOT a");
        unsupported("a && b");
        unsupported("a || b");
        unsupported("!a");
    }

    #[test]
    fn bare_term_without_one_token_is_unsupported() {
        unsupported("a.b");
        unsupported("+.");
        unsupported("+");
        unsupported("-");
        unsupported("+ a");
        unsupported("++a");
        unsupported("a-b");
    }

    #[test]
    fn text_glued_to_phrase_is_unsupported() {
        unsupported("\"a b\"c");
    }

    #[test]
    fn empty_query_is_unsupported() {
        unsupported("");
        unsupported("   ");
    }
}
