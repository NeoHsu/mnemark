use anyhow::Result;
use tantivy::Index;
use tantivy::tokenizer::{LowerCaser, TextAnalyzer, Token, TokenStream, Tokenizer};

#[cfg(feature = "cjk")]
use anyhow::Context;
#[cfg(feature = "cjk")]
use std::borrow::Cow;

#[cfg(feature = "cjk")]
use lindera::dictionary::load_dictionary;
#[cfg(feature = "cjk")]
use lindera::mode::Mode;
#[cfg(feature = "cjk")]
use lindera::segmenter::Segmenter;
#[cfg(feature = "cjk")]
use lindera::token::Token as SegmentedToken;

/// Name of the analyzer that every searchable text field is indexed with.
pub(crate) const ANALYZER_NAME: &str = "multilingual";

/// Name of the analyzer of the fields that hold the bigrams of Chinese and
/// Japanese text.
pub(crate) const BIGRAM_ANALYZER_NAME: &str = "unspaced_bigrams";

pub(crate) fn register(index: &Index) -> Result<()> {
    let tokenizers = index.tokenizers();
    tokenizers.register(ANALYZER_NAME, analyzer()?);
    tokenizers.register(BIGRAM_ANALYZER_NAME, bigram_analyzer()?);
    Ok(())
}

/// The analyzer shared by indexing, query construction, and duplicate
/// detection. Segmentation is followed by case folding, so `CLI`, `Cli`, and
/// `cli` are one term, and Chinese words are written in simplified
/// characters, so `資料庫` and `资料库` are one term too. Changing this
/// pipeline changes indexed terms and requires an `INDEX_SCHEMA_VERSION` bump.
pub(crate) fn analyzer() -> Result<TextAnalyzer> {
    #[cfg(feature = "cjk")]
    {
        Ok(TextAnalyzer::builder(LinderaTokenizer::new(segmenter()?))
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

/// The analyzer of the bigram fields: every pair of adjacent characters in a
/// run of Chinese or Japanese text, in the simplified characters that
/// [`analyzer`] writes. A word found as consecutive bigrams occurs verbatim,
/// however the segmenter split the text around it. Pairs never span two
/// runs, and a run of one character has none. Changing it requires an
/// `INDEX_SCHEMA_VERSION` bump.
pub(crate) fn bigram_analyzer() -> Result<TextAnalyzer> {
    #[cfg(feature = "cjk")]
    {
        Ok(TextAnalyzer::from(BigramTokenizer {
            segmenter: segmenter()?,
        }))
    }
    #[cfg(not(feature = "cjk"))]
    {
        Ok(TextAnalyzer::from(BigramTokenizer))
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
    text.chars().any(is_unspaced_script)
}

/// Whether `c` is a Han ideograph or kana.
pub(crate) fn is_unspaced_script(c: char) -> bool {
    matches!(
        c,
        '\u{3040}'..='\u{30FF}' // Hiragana and Katakana
            | '\u{3400}'..='\u{4DBF}' // CJK Unified Ideographs Extension A
            | '\u{4E00}'..='\u{9FFF}' // CJK Unified Ideographs
            | '\u{F900}'..='\u{FAFF}' // CJK Compatibility Ideographs
            | '\u{20000}'..='\u{3FFFF}' // ideographs of planes 2 and 3
    )
}

#[cfg(feature = "cjk")]
fn segmenter() -> Result<Segmenter> {
    let dictionary = load_dictionary("embedded://cc-cedict").context("load embedded CC-CEDICT")?;
    Ok(Segmenter::new(Mode::Normal, dictionary, None))
}

/// The token's text with a Chinese word in the simplified characters that
/// the dictionary records for it, so traditional and simplified text index
/// the same terms. A word the dictionary does not know keeps its text, as
/// does one whose simplified form has another length, so that each character
/// of the result still stands for one character of the text.
#[cfg(feature = "cjk")]
fn simplified_text(token: &mut SegmentedToken) -> String {
    let surface = token.surface.to_string();
    match token.get("simplified") {
        Some(simplified)
            if simplified != "*"
                && simplified != surface
                && simplified.chars().count() == surface.chars().count() =>
        {
            simplified.to_string()
        }
        _ => surface,
    }
}

/// Bigrams of each run of Chinese or Japanese characters in `chars`, which
/// holds each character of the text with its byte range. A position is left
/// out between runs, so a phrase of bigrams never spans two of them.
fn unspaced_bigrams(chars: impl IntoIterator<Item = (char, usize, usize)>) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut run: Vec<(char, usize, usize)> = Vec::new();
    let mut position = 0;
    let mut flush = |run: &mut Vec<(char, usize, usize)>, position: &mut usize| {
        if run.len() > 1 {
            for pair in run.windows(2) {
                let (first, offset_from, _) = pair[0];
                let (second, _, offset_to) = pair[1];
                tokens.push(Token {
                    offset_from,
                    offset_to,
                    position: *position,
                    text: [first, second].iter().collect(),
                    position_length: 1,
                });
                *position += 1;
            }
            *position += 1;
        }
        run.clear();
    };
    for character in chars {
        if is_unspaced_script(character.0) {
            run.push(character);
        } else {
            flush(&mut run, &mut position);
        }
    }
    flush(&mut run, &mut position);
    tokens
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
    type TokenStream<'a> = VecTokenStream;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        let tokens = self
            .segmenter
            .segment(Cow::Borrowed(text))
            .unwrap_or_default()
            .into_iter()
            .enumerate()
            .map(|(position, mut token)| Token {
                offset_from: token.byte_start,
                offset_to: token.byte_end,
                position,
                text: simplified_text(&mut token),
                position_length: token.position_length,
            })
            .collect();
        VecTokenStream::new(tokens)
    }
}

#[cfg(feature = "cjk")]
#[derive(Clone)]
struct BigramTokenizer {
    segmenter: Segmenter,
}

#[cfg(feature = "cjk")]
impl Tokenizer for BigramTokenizer {
    type TokenStream<'a> = VecTokenStream;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        if !written_without_spaces(text) {
            return VecTokenStream::new(Vec::new());
        }
        let mut chars = Vec::new();
        let mut end = 0;
        for mut token in self
            .segmenter
            .segment(Cow::Borrowed(text))
            .unwrap_or_default()
        {
            if token.byte_start != end {
                // Text the segmenter skipped still separates two runs.
                chars.push((' ', end, token.byte_start));
            }
            end = token.byte_end;
            let simplified = simplified_text(&mut token);
            let surface = &text[token.byte_start..token.byte_end];
            chars.extend(simplified.chars().zip(surface.char_indices()).map(
                |(character, (start, original))| {
                    let start = token.byte_start + start;
                    (character, start, start + original.len_utf8())
                },
            ));
        }
        VecTokenStream::new(unspaced_bigrams(chars))
    }
}

#[cfg(not(feature = "cjk"))]
#[derive(Clone)]
struct BigramTokenizer;

#[cfg(not(feature = "cjk"))]
impl Tokenizer for BigramTokenizer {
    type TokenStream<'a> = VecTokenStream;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        let chars = text
            .char_indices()
            .map(|(start, character)| (character, start, start + character.len_utf8()));
        VecTokenStream::new(unspaced_bigrams(chars))
    }
}

/// A token stream over tokens produced up front.
struct VecTokenStream {
    tokens: Vec<Token>,
    current: Token,
    next_index: usize,
}

impl VecTokenStream {
    fn new(tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            current: Token::default(),
            next_index: 0,
        }
    }
}

impl TokenStream for VecTokenStream {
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

    fn bigrams(text: &str) -> Vec<(usize, String)> {
        let mut analyzer = bigram_analyzer().expect("bigram analyzer");
        let mut stream = analyzer.token_stream(text);
        let mut tokens = Vec::new();
        while stream.advance() {
            let token = stream.token();
            assert_eq!(
                token.text.chars().count(),
                text[token.offset_from..token.offset_to].chars().count(),
                "{text}: {token:?}"
            );
            tokens.push((token.position, token.text.clone()));
        }
        tokens
    }

    #[cfg(feature = "cjk")]
    #[test]
    fn analyzer_segments_chinese_and_folds_embedded_latin_words() {
        assert_eq!(
            searchable_terms("驗證備份、Checksum 與回滾流程"),
            ["验证", "备份", "checksum", "与", "回", "滚", "流程"]
        );
    }

    #[cfg(feature = "cjk")]
    #[test]
    fn analyzer_writes_chinese_in_simplified_characters() {
        assert_eq!(searchable_terms("資料庫部署"), ["资料库", "部署"]);
        assert_eq!(searchable_terms("资料库部署"), ["资料库", "部署"]);
        assert_eq!(
            searchable_terms("乾淨的頭髮"),
            searchable_terms("干净的头发")
        );
        // Words the dictionary does not know keep their text.
        assert_eq!(searchable_terms("SQLite部署"), ["sqlite", "部署"]);
        assert_eq!(searchable_terms("ひらがな"), all_tokens("ひらがな"));
    }

    #[cfg(feature = "cjk")]
    #[test]
    fn bigrams_cover_each_run_of_unspaced_text_in_simplified_characters() {
        let pairs = |text| {
            bigrams(text)
                .into_iter()
                .map(|(_, text)| text)
                .collect::<Vec<_>>()
        };
        // Segmented as 以降/低/風險, but every pair of characters is there.
        assert_eq!(pairs("以降低風險"), ["以降", "降低", "低风", "风险"]);
        assert_eq!(pairs("以降低風險"), pairs("以降低风险"));
    }

    #[test]
    fn bigrams_never_span_two_runs() {
        assert_eq!(
            bigrams("部署 SQLite 部署"),
            [(0, "部署".to_string()), (2, "部署".to_string())]
        );
        assert_eq!(
            bigrams("ひらがな"),
            [
                (0, "ひら".to_string()),
                (1, "らが".to_string()),
                (2, "がな".to_string())
            ]
        );
        assert!(bigrams("低 risk").is_empty());
        assert!(bigrams("rust_tests_env").is_empty());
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
