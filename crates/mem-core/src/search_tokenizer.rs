use anyhow::Result;
use tantivy::Index;
use tantivy::tokenizer::{LowerCaser, TextAnalyzer};

#[cfg(feature = "cjk")]
use anyhow::Context;
#[cfg(feature = "cjk")]
use std::borrow::Cow;
#[cfg(feature = "cjk")]
use tantivy::tokenizer::{Token, TokenStream, Tokenizer};

#[cfg(feature = "cjk")]
use lindera::dictionary::load_dictionary;
#[cfg(feature = "cjk")]
use lindera::mode::Mode;
#[cfg(feature = "cjk")]
use lindera::segmenter::Segmenter;

/// Name of the analyzer that every searchable text field is indexed with.
pub(crate) const ANALYZER_NAME: &str = "multilingual";

pub(crate) fn register(index: &Index) -> Result<()> {
    index.tokenizers().register(ANALYZER_NAME, analyzer()?);
    Ok(())
}

/// The analyzer shared by indexing, query construction, and duplicate
/// detection. Segmentation is followed by case folding, so `CLI`, `Cli`, and
/// `cli` are one term. Changing this pipeline changes indexed terms and
/// requires an `INDEX_SCHEMA_VERSION` bump.
pub(crate) fn analyzer() -> Result<TextAnalyzer> {
    #[cfg(feature = "cjk")]
    {
        let dictionary =
            load_dictionary("embedded://cc-cedict").context("load embedded CC-CEDICT")?;
        let segmenter = Segmenter::new(Mode::Normal, dictionary, None);
        Ok(TextAnalyzer::builder(LinderaTokenizer::new(segmenter))
            .filter(LowerCaser)
            .build())
    }
    #[cfg(not(feature = "cjk"))]
    {
        use tantivy::tokenizer::SimpleTokenizer;
        Ok(TextAnalyzer::builder(SimpleTokenizer::default())
            .filter(LowerCaser)
            .build())
    }
}

/// Searchable terms of `text`: analyzer tokens that carry at least one
/// letter or digit. Whitespace and punctuation tokens are dropped.
pub(crate) fn terms(analyzer: &mut TextAnalyzer, text: &str) -> Vec<String> {
    let mut stream = analyzer.token_stream(text);
    let mut terms = Vec::new();
    while stream.advance() {
        let token = stream.token().text.trim();
        if token.chars().any(char::is_alphanumeric) {
            terms.push(token.to_string());
        }
    }
    terms
}

/// Whether `text` holds Chinese or Japanese characters, which are written
/// without spaces between words: Han ideographs and kana.
pub(crate) fn written_without_spaces(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c,
            '\u{3040}'..='\u{30FF}' // Hiragana and Katakana
                | '\u{3400}'..='\u{4DBF}' // CJK Unified Ideographs Extension A
                | '\u{4E00}'..='\u{9FFF}' // CJK Unified Ideographs
                | '\u{F900}'..='\u{FAFF}' // CJK Compatibility Ideographs
                | '\u{20000}'..='\u{3FFFF}' // ideographs of planes 2 and 3
        )
    })
}

#[cfg(feature = "cjk")]
#[derive(Clone)]
struct LinderaTokenizer {
    segmenter: Segmenter,
}

#[cfg(feature = "cjk")]
impl LinderaTokenizer {
    fn new(segmenter: Segmenter) -> Self {
        Self { segmenter }
    }
}

#[cfg(feature = "cjk")]
impl Tokenizer for LinderaTokenizer {
    type TokenStream<'a> = LinderaTokenStream;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        let tokens = self
            .segmenter
            .segment(Cow::Borrowed(text))
            .unwrap_or_default()
            .into_iter()
            .enumerate()
            .map(|(position, token)| Token {
                offset_from: token.byte_start,
                offset_to: token.byte_end,
                position,
                text: token.surface.to_string(),
                position_length: token.position_length,
            })
            .collect();
        LinderaTokenStream {
            tokens,
            current: Token::default(),
            next_index: 0,
        }
    }
}

#[cfg(feature = "cjk")]
struct LinderaTokenStream {
    tokens: Vec<Token>,
    current: Token,
    next_index: usize,
}

#[cfg(feature = "cjk")]
impl TokenStream for LinderaTokenStream {
    fn advance(&mut self) -> bool {
        let Some(token) = self.tokens.get(self.next_index) else {
            return false;
        };
        self.current = token.clone();
        self.next_index += 1;
        true
    }

    fn token(&self) -> &Token {
        &self.current
    }

    fn token_mut(&mut self) -> &mut Token {
        &mut self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_tokens(text: &str) -> Vec<String> {
        let mut analyzer = analyzer().expect("analyzer");
        let mut stream = analyzer.token_stream(text);
        let mut tokens = Vec::new();
        while stream.advance() {
            tokens.push(stream.token().text.clone());
        }
        tokens
    }

    fn searchable_terms(text: &str) -> Vec<String> {
        terms(&mut analyzer().expect("analyzer"), text)
    }

    #[test]
    fn analyzer_folds_letter_case() {
        assert_eq!(
            searchable_terms("Do NOT use the GitHub CLI"),
            ["do", "not", "use", "the", "github", "cli"]
        );
        assert_eq!(searchable_terms("ÉCOLE Straße"), ["école", "straße"]);
    }

    #[test]
    fn analyzer_keeps_operator_words_as_ordinary_terms() {
        assert_eq!(
            searchable_terms("emoji AND release OR notes NOT IN draft"),
            [
                "emoji", "and", "release", "or", "notes", "not", "in", "draft"
            ]
        );
    }

    #[test]
    fn terms_drop_punctuation_but_keep_every_word_and_number() {
        assert_eq!(
            searchable_terms("rust_tests_env v0.10.1: run `cargo test`!"),
            [
                "rust", "tests", "env", "v", "0", "10", "1", "run", "cargo", "test"
            ]
        );
        // The index itself keeps punctuation tokens, which is what lets an
        // identifier match as a phrase.
        assert_eq!(all_tokens("rust_tests"), ["rust", "_", "tests"]);
    }

    #[cfg(feature = "cjk")]
    #[test]
    fn analyzer_segments_chinese_and_folds_embedded_latin_words() {
        assert_eq!(
            searchable_terms("驗證備份、Checksum 與回滾流程"),
            ["驗證", "備份", "checksum", "與", "回", "滾", "流程"]
        );
    }

    #[test]
    fn chinese_and_japanese_text_is_written_without_spaces() {
        for text in ["部署", "SQLite部署", "ひらがな", "カタカナ", "\u{20000}"] {
            assert!(written_without_spaces(text), "{text}");
        }
        for text in ["rust_tests_env", "École", "한국어", "、。", ""] {
            assert!(!written_without_spaces(text), "{text}");
        }
    }
}
