//! Tokenization: maximal runs of Unicode alphanumeric characters, lowercased,
//! split into chunks of at most 255 characters, with consecutive positions from 0.

/// Maximum token length in characters, as Lucene's StandardTokenizer default.
pub const MAX_TOKEN_CHARS: usize = 255;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub text: String,
    pub position: u32,
}

/// Calls `f` with each token and its position, reusing one buffer.
pub fn for_each_token<F: FnMut(&str, u32)>(text: &str, mut f: F) {
    let mut buf = String::new();
    let mut chars = 0usize;
    let mut position = 0u32;
    for c in text.chars() {
        if c.is_alphanumeric() {
            if chars == MAX_TOKEN_CHARS {
                f(&buf, position);
                position += 1;
                buf.clear();
                chars = 0;
            }
            buf.extend(c.to_lowercase());
            chars += 1;
        } else if chars > 0 {
            f(&buf, position);
            position += 1;
            buf.clear();
            chars = 0;
        }
    }
    if chars > 0 {
        f(&buf, position);
    }
}

pub fn tokenize(text: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    for_each_token(text, |t, position| {
        tokens.push(Token {
            text: t.to_string(),
            position,
        })
    });
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(text: &str) -> Vec<String> {
        tokenize(text).into_iter().map(|t| t.text).collect()
    }

    #[test]
    fn corpus_text_splits_on_spaces() {
        assert_eq!(
            tokenize("the  who "),
            vec![
                Token {
                    text: "the".to_string(),
                    position: 0
                },
                Token {
                    text: "who".to_string(),
                    position: 1
                },
            ]
        );
    }

    #[test]
    fn lowercases() {
        assert_eq!(texts("The WHO Rock"), vec!["the", "who", "rock"]);
        assert_eq!(texts("ÉCOLE"), vec!["école"]);
    }

    #[test]
    fn keeps_digits() {
        assert_eq!(texts("route 66 a1b2"), vec!["route", "66", "a1b2"]);
    }

    #[test]
    fn splits_on_punctuation() {
        assert_eq!(
            texts("rock'n'roll, e-mail: (u.k.)!"),
            vec!["rock", "n", "roll", "e", "mail", "u", "k"]
        );
        assert!(tokenize(" .,;-+\"").is_empty());
        assert!(tokenize("").is_empty());
    }

    #[test]
    fn long_token_is_split_in_chunks_of_255() {
        let long = "x".repeat(600);
        let tokens = tokenize(&format!("a {long} b"));
        let lens: Vec<usize> = tokens.iter().map(|t| t.text.len()).collect();
        assert_eq!(lens, vec![1, 255, 255, 90, 1]);
        let positions: Vec<u32> = tokens.iter().map(|t| t.position).collect();
        assert_eq!(positions, vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn exact_multiple_of_255_has_no_empty_chunk() {
        let tokens = tokenize(&"y".repeat(510));
        assert_eq!(tokens.len(), 2);
        assert!(tokens.iter().all(|t| t.text.len() == 255));
    }

    #[test]
    fn positions_are_consecutive() {
        let tokens = tokenize("  one two,, three\tfour\nfive ");
        let positions: Vec<u32> = tokens.iter().map(|t| t.position).collect();
        assert_eq!(positions, vec![0, 1, 2, 3, 4]);
    }
}
