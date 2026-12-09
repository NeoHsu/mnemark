use std::fs;
use std::io;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use tantivy::collector::TopDocs;
use tantivy::directory::error::{DeleteError, LockError, OpenReadError, OpenWriteError};
use tantivy::directory::{
    Directory, DirectoryLock, FileHandle, Lock, MmapDirectory, WatchCallback, WatchHandle, WritePtr,
};
use tantivy::query::{
    AllQuery, BooleanQuery, BoostQuery, FuzzyTermQuery, Occur, PhraseQuery, Query, QueryParser,
    RangeQuery, TermQuery,
};
use tantivy::schema::{
    FAST, Field, INDEXED, IndexRecordOption, STORED, STRING, Schema, TextFieldIndexing,
    TextOptions, Value as TantivyValue,
};
use tantivy::tokenizer::TextAnalyzer;
use tantivy::{
    Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument, TantivyError, Term, doc,
};

use crate::atomic_file::atomic_write;
use crate::error;
use crate::search_tokenizer;

// Version 7: Chinese is indexed in simplified characters, and each searchable
// text field has a companion that holds the bigrams of its Chinese and
// Japanese text.
pub(crate) const INDEX_SCHEMA_VERSION: i64 = 7;
const INDEX_VERSION_MARKER: &str = ".mnemark-index-version";

// Tantivy requires at least 15 MB. Interleaved 10k import measurements showed
// that 20 MB preserves throughput while substantially reducing peak RSS.
const INDEX_WRITER_MEMORY_BUDGET_BYTES: usize = 20_000_000;

#[derive(Debug)]
pub(crate) struct IndexCompatibilityError {
    marker_path: PathBuf,
    expected: i64,
    found: IndexVersionFound,
}

#[derive(Debug)]
enum IndexVersionFound {
    Missing,
    Invalid(String),
    Different(i64),
}

impl std::fmt::Display for IndexCompatibilityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.found {
            IndexVersionFound::Missing => write!(
                f,
                "index schema version mismatch: expected {}, found missing marker at {}",
                self.expected,
                self.marker_path.display()
            ),
            IndexVersionFound::Invalid(value) => write!(
                f,
                "index schema version mismatch: expected {}, found invalid marker {:?} at {}",
                self.expected,
                value,
                self.marker_path.display()
            ),
            IndexVersionFound::Different(version) => write!(
                f,
                "index schema version mismatch: expected {}, found {} at {}",
                self.expected,
                version,
                self.marker_path.display()
            ),
        }
    }
}

impl std::error::Error for IndexCompatibilityError {}

/// Which lifecycle states a search may return.
#[derive(Debug, Clone, Copy, Default)]
pub enum SearchLifecycle {
    #[default]
    Active,
    IncludeSuperseded,
    Expired,
}

/// Exact-match filters the index applies next to the text query.
#[derive(Debug, Clone, Copy, Default)]
pub struct SearchFilters<'a> {
    pub memory_type: Option<&'a str>,
    pub scopes: Option<&'a [&'a str]>,
    pub tag: Option<&'a str>,
    pub lifecycle: SearchLifecycle,
}

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub id: String,
    /// BM25 score divided by the best score of this result set, in `0..=1`.
    pub score: f64,
    /// BM25 score as the index returned it. It is comparable only between
    /// hits of one query against one index.
    pub raw_score: f64,
}

/// Splits text into the terms the index stores, for callers that compare
/// text outside a search, such as duplicate detection.
pub struct TermAnalyzer {
    analyzer: TextAnalyzer,
}

impl TermAnalyzer {
    pub fn new() -> Result<Self> {
        Ok(Self {
            analyzer: search_tokenizer::analyzer()?,
        })
    }

    /// Terms of `text` that carry a letter or digit, in document order.
    pub fn terms(&mut self, text: &str) -> Vec<String> {
        search_tokenizer::terms(&mut self.analyzer, text)
    }
}

#[derive(Debug, Clone)]
pub struct IndexedMemory {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub content: Option<String>,
    pub tags: String,
    pub exact_tags: Vec<String>,
    pub scope: String,
    pub r#type: String,
    pub valid: bool,
    pub expires_at: i64,
}

pub(crate) struct IndexFields {
    id: Field,
    name: Field,
    description: Field,
    content: Field,
    tags: Field,
    name_bigrams: Field,
    description_bigrams: Field,
    content_bigrams: Field,
    tags_bigrams: Field,
    exact_tag: Field,
    scope: Field,
    r#type: Field,
    valid: Field,
    expires_at: Field,
}

/// One change to apply to the index.
pub enum IndexChange {
    Upsert(IndexedMemory),
    Delete(String),
}

/// Replace the index with `memories` and record that it reflects `revision`.
pub fn rebuild(index_path: &Path, memories: &[IndexedMemory], revision: &str) -> Result<()> {
    if validate_index_directory(index_path)? {
        fs::remove_dir_all(index_path)?;
    }
    fs::create_dir_all(index_path)?;
    let (schema, fields) = build_schema();
    let index = Index::create_in_dir(index_path, schema)?;
    register_tokenizers(&index)?;
    let mut writer = index.writer(INDEX_WRITER_MEMORY_BUDGET_BYTES)?;
    for memory in memories {
        add_memory_doc(&mut writer, &fields, memory)?;
    }
    commit_at(&mut writer, revision)?;
    write_index_version(index_path)?;
    Ok(())
}

/// Apply `changes` to an existing index in one commit that records `revision`.
/// A crash or a failure before the commit leaves the previous revision, so
/// the index then reads as stale rather than as current.
pub fn apply_changes(
    index_path: &Path,
    changes: impl IntoIterator<Item = Result<Vec<IndexChange>>>,
    revision: &str,
) -> Result<()> {
    let index = open_existing_index(index_path)?;
    let fields = fields_from_schema(index.schema())?;
    let mut writer = index.writer(INDEX_WRITER_MEMORY_BUDGET_BYTES)?;
    for batch in changes {
        for change in batch? {
            match change {
                IndexChange::Upsert(memory) => {
                    writer.delete_term(Term::from_field_text(fields.id, &memory.id));
                    add_memory_doc(&mut writer, &fields, &memory)?;
                }
                IndexChange::Delete(id) => {
                    writer.delete_term(Term::from_field_text(fields.id, &id));
                }
            }
        }
    }
    commit_at(&mut writer, revision)
}

/// The memories revision the index reflects, or `None` for an index whose
/// commit records none (one built before revisions existed).
pub fn indexed_revision(index_path: &Path) -> Result<Option<String>> {
    let index = open_existing_index(index_path)?;
    Ok(index.load_metas()?.payload)
}

fn commit_at(writer: &mut IndexWriter, revision: &str) -> Result<()> {
    let mut commit = writer.prepare_commit()?;
    commit.set_payload(revision);
    commit.commit()?;
    Ok(())
}

pub fn search_hits(
    index_path: &Path,
    query: &str,
    fuzzy: bool,
    raw_query: bool,
    limit: usize,
    filters: SearchFilters<'_>,
) -> Result<Vec<SearchHit>> {
    let (index, reader) = open_index_reader(index_path)?;
    let fields = fields_from_schema(index.schema())?;
    let searcher = reader.searcher();
    let query_text = if raw_query {
        query.trim().to_string()
    } else {
        literal_query_text(query)
    };

    let text_clause: Option<Box<dyn Query>> = if query_text.is_empty() {
        None
    } else if fuzzy {
        build_fuzzy_query(&index, &query_text, &fields)?
    } else if raw_query {
        let mut parser = QueryParser::for_index(&index, default_search_fields(&fields));
        apply_field_boosts(&mut parser, &fields);
        let parsed = parser
            .parse_query(&query_text)
            .map_err(|source| error::usage(format!("invalid --raw-query syntax: {source}")))?;
        Some(Box::new(parsed))
    } else {
        build_literal_query(&index, &query_text, &fields)?
    };
    let type_clause = filters.memory_type.map(|memory_type| {
        Box::new(TermQuery::new(
            Term::from_field_text(fields.r#type, memory_type),
            IndexRecordOption::Basic,
        )) as Box<dyn Query>
    });
    let scope_clause = filters.scopes.and_then(|scopes| {
        if scopes.is_empty() {
            return None;
        }
        let terms = scopes
            .iter()
            .map(|scope| {
                (
                    Occur::Should,
                    Box::new(TermQuery::new(
                        Term::from_field_text(fields.scope, scope),
                        IndexRecordOption::Basic,
                    )) as Box<dyn Query>,
                )
            })
            .collect();
        Some(Box::new(BooleanQuery::new(terms)) as Box<dyn Query>)
    });
    let tag_clause = filters.tag.map(|tag| {
        Box::new(TermQuery::new(
            Term::from_field_text(fields.exact_tag, tag),
            IndexRecordOption::Basic,
        )) as Box<dyn Query>
    });
    let valid_clause = match filters.lifecycle {
        SearchLifecycle::Active | SearchLifecycle::Expired => Some(Box::new(TermQuery::new(
            Term::from_field_text(fields.valid, "true"),
            IndexRecordOption::Basic,
        )) as Box<dyn Query>),
        SearchLifecycle::IncludeSuperseded => None,
    };
    let now = jiff::Timestamp::now().as_second();
    let expiration_clause = match filters.lifecycle {
        SearchLifecycle::Expired => Box::new(RangeQuery::new(
            Bound::Unbounded,
            Bound::Excluded(Term::from_field_i64(fields.expires_at, now)),
        )) as Box<dyn Query>,
        SearchLifecycle::Active | SearchLifecycle::IncludeSuperseded => Box::new(RangeQuery::new(
            Bound::Included(Term::from_field_i64(fields.expires_at, now)),
            Bound::Unbounded,
        ))
            as Box<dyn Query>,
    };

    let mut must_clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
    for clause in [
        text_clause,
        type_clause,
        scope_clause,
        tag_clause,
        valid_clause,
        Some(expiration_clause),
    ]
    .into_iter()
    .flatten()
    {
        must_clauses.push((Occur::Must, clause));
    }
    let boxed_query: Box<dyn Query> = if must_clauses.is_empty() {
        Box::new(AllQuery)
    } else {
        Box::new(BooleanQuery::new(must_clauses))
    };

    let docs = searcher.search(&boxed_query, &TopDocs::with_limit(limit).order_by_score())?;
    let max_score = docs
        .first()
        .map(|(score, _)| *score)
        .unwrap_or(1.0)
        .max(0.000_001);
    let mut hits = Vec::new();
    for (score, address) in docs {
        let retrieved = searcher.doc::<TantivyDocument>(address)?;
        if let Some(value) = retrieved
            .get_first(fields.id)
            .and_then(|value| value.as_str())
        {
            hits.push(SearchHit {
                id: value.to_string(),
                score: f64::from(score / max_score),
                raw_score: f64::from(score),
            });
        }
    }
    Ok(hits)
}

pub(crate) fn is_compatibility_error(err: &anyhow::Error) -> bool {
    err.downcast_ref::<IndexCompatibilityError>().is_some()
}

fn build_schema() -> (Schema, IndexFields) {
    let mut builder = Schema::builder();
    let id = builder.add_text_field("id", STRING | STORED);
    let text_options = TextOptions::default().set_indexing_options(
        TextFieldIndexing::default()
            .set_tokenizer(search_tokenizer::ANALYZER_NAME)
            .set_index_option(IndexRecordOption::WithFreqsAndPositions),
    );
    let name = builder.add_text_field("name", text_options.clone());
    let description = builder.add_text_field("description", text_options.clone());
    let content = builder.add_text_field("content", text_options.clone());
    let tags = builder.add_text_field("tags", text_options);
    let bigram_options = TextOptions::default().set_indexing_options(
        TextFieldIndexing::default()
            .set_tokenizer(search_tokenizer::BIGRAM_ANALYZER_NAME)
            .set_index_option(IndexRecordOption::WithFreqsAndPositions),
    );
    let name_bigrams = builder.add_text_field("name_bigrams", bigram_options.clone());
    let description_bigrams = builder.add_text_field("description_bigrams", bigram_options.clone());
    let content_bigrams = builder.add_text_field("content_bigrams", bigram_options.clone());
    let tags_bigrams = builder.add_text_field("tags_bigrams", bigram_options);
    let exact_tag = builder.add_text_field("exact_tag", STRING);
    let scope = builder.add_text_field("scope", STRING);
    let r#type = builder.add_text_field("type", STRING);
    let valid = builder.add_text_field("valid", STRING);
    let expires_at = builder.add_i64_field("expires_at", INDEXED | FAST);
    let schema = builder.build();
    let fields = IndexFields {
        id,
        name,
        description,
        content,
        tags,
        name_bigrams,
        description_bigrams,
        content_bigrams,
        tags_bigrams,
        exact_tag,
        scope,
        r#type,
        valid,
        expires_at,
    };
    (schema, fields)
}

fn open_existing_index(path: &Path) -> Result<Index> {
    open_existing_index_with(path, |path| Index::open_in_dir(path))
}

/// Open a reader, falling back to a lock-free read-only view only when the
/// index directory cannot be written.
fn open_index_reader(path: &Path) -> Result<(Index, IndexReader)> {
    let index = open_existing_index(path)?;
    match index.reader() {
        Ok(reader) => Ok((index, reader)),
        Err(error) if is_read_only_lock_failure(&error) => {
            let index = open_existing_index_with(path, |path| {
                Index::open(ReadOnlyDirectory(MmapDirectory::open(path)?))
            })?;
            let reader = index
                .reader_builder()
                .reload_policy(ReloadPolicy::Manual)
                .try_into()?;
            Ok((index, reader))
        }
        Err(error) => Err(error.into()),
    }
}

/// Tantivy takes its meta lock by creating `.tantivy-meta.lock` with write
/// access, which fails this way on a read-only mount or after `chmod a-w`.
fn is_read_only_lock_failure(error: &TantivyError) -> bool {
    matches!(
        error,
        TantivyError::LockFailure(LockError::IoError(io_error), _)
            if matches!(
                io_error.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
            )
    )
}

fn open_existing_index_with(
    path: &Path,
    open: impl FnOnce(&Path) -> tantivy::Result<Index>,
) -> Result<Index> {
    if !validate_index_directory(path)? {
        return Err(IndexCompatibilityError {
            marker_path: index_version_marker_path(path),
            expected: INDEX_SCHEMA_VERSION,
            found: IndexVersionFound::Missing,
        }
        .into());
    }
    let index = open(path).map_err(|error| IndexCompatibilityError {
        marker_path: index_version_marker_path(path),
        expected: INDEX_SCHEMA_VERSION,
        found: IndexVersionFound::Invalid(format!("unreadable Tantivy index: {error}")),
    })?;
    read_index_version(path)?;
    register_tokenizers(&index)?;
    Ok(index)
}

/// A view of an index directory that this process cannot write.
///
/// The meta lock keeps a writer's garbage collection from deleting segments
/// while a reader opens them. A directory nothing can write through this view
/// has no such writer here, so the view grants the lock without a file and
/// refuses every write. Like the SQLite immutable read, it assumes a snapshot
/// that no other view changes while it is read.
#[derive(Clone, Debug)]
struct ReadOnlyDirectory(MmapDirectory);

impl Directory for ReadOnlyDirectory {
    fn get_file_handle(&self, path: &Path) -> Result<Arc<dyn FileHandle>, OpenReadError> {
        self.0.get_file_handle(path)
    }

    fn delete(&self, path: &Path) -> Result<(), DeleteError> {
        Err(DeleteError::IoError {
            io_error: Arc::new(read_only_index_error()),
            filepath: path.to_path_buf(),
        })
    }

    fn exists(&self, path: &Path) -> Result<bool, OpenReadError> {
        self.0.exists(path)
    }

    fn open_write(&self, path: &Path) -> Result<WritePtr, OpenWriteError> {
        Err(OpenWriteError::wrap_io_error(
            read_only_index_error(),
            path.to_path_buf(),
        ))
    }

    fn atomic_read(&self, path: &Path) -> Result<Vec<u8>, OpenReadError> {
        self.0.atomic_read(path)
    }

    fn atomic_write(&self, _path: &Path, _data: &[u8]) -> io::Result<()> {
        Err(read_only_index_error())
    }

    fn sync_directory(&self) -> io::Result<()> {
        Ok(())
    }

    fn acquire_lock(&self, _lock: &Lock) -> Result<DirectoryLock, LockError> {
        Ok(DirectoryLock::from(Box::new(())))
    }

    fn watch(&self, _callback: WatchCallback) -> tantivy::Result<WatchHandle> {
        Ok(WatchHandle::empty())
    }
}

fn read_only_index_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "the search index directory is not writable",
    )
}

fn validate_index_directory(path: &Path) -> Result<bool> {
    // The index lives in a subdirectory of the derived-state directory; a
    // symlink there would move both out of the store.
    if let Some(parent) = path.parent()
        && fs::symlink_metadata(parent)
            .is_ok_and(|metadata| metadata.file_type().is_symlink() || !metadata.is_dir())
    {
        return Err(error::safety_violation(format!(
            "refusing unsafe search index path: {}",
            parent.display()
        )));
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            Err(error::safety_violation(format!(
                "refusing unsafe search index path: {}",
                path.display()
            )))
        }
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn index_version_marker_path(index_path: &Path) -> PathBuf {
    index_path.join(INDEX_VERSION_MARKER)
}

fn read_index_version(index_path: &Path) -> Result<i64, IndexCompatibilityError> {
    let marker_path = index_version_marker_path(index_path);
    let contents = fs::read_to_string(&marker_path).map_err(|err| IndexCompatibilityError {
        marker_path: marker_path.clone(),
        expected: INDEX_SCHEMA_VERSION,
        found: if err.kind() == std::io::ErrorKind::NotFound {
            IndexVersionFound::Missing
        } else {
            IndexVersionFound::Invalid(err.to_string())
        },
    })?;
    let trimmed = contents.trim();
    let version = trimmed
        .parse::<i64>()
        .map_err(|_| IndexCompatibilityError {
            marker_path: marker_path.clone(),
            expected: INDEX_SCHEMA_VERSION,
            found: IndexVersionFound::Invalid(trimmed.to_string()),
        })?;
    if version == INDEX_SCHEMA_VERSION {
        Ok(version)
    } else {
        Err(IndexCompatibilityError {
            marker_path,
            expected: INDEX_SCHEMA_VERSION,
            found: IndexVersionFound::Different(version),
        })
    }
}

fn write_index_version(index_path: &Path) -> Result<()> {
    atomic_write(
        &index_version_marker_path(index_path),
        format!("{INDEX_SCHEMA_VERSION}\n").as_bytes(),
    )
    .context("write index schema version marker")
}

fn register_tokenizers(index: &Index) -> Result<()> {
    search_tokenizer::register(index)
}

fn add_memory_doc(
    writer: &mut IndexWriter,
    fields: &IndexFields,
    memory: &IndexedMemory,
) -> Result<()> {
    let description = memory.description.clone().unwrap_or_default();
    let content = memory.content.clone().unwrap_or_default();
    let mut document = doc!(
        fields.id => memory.id.clone(),
        fields.name => memory.name.clone(),
        fields.description => description.clone(),
        fields.content => content.clone(),
        fields.tags => memory.tags.clone(),
        fields.name_bigrams => memory.name.clone(),
        fields.description_bigrams => description,
        fields.content_bigrams => content,
        fields.tags_bigrams => memory.tags.clone(),
        fields.scope => memory.scope.clone(),
        fields.r#type => memory.r#type.clone(),
        fields.valid => memory.valid.to_string(),
        fields.expires_at => memory.expires_at,
    );
    for tag in &memory.exact_tags {
        document.add_text(fields.exact_tag, tag);
    }
    writer.add_document(document)?;
    Ok(())
}

fn default_search_fields(fields: &IndexFields) -> Vec<Field> {
    vec![fields.name, fields.description, fields.content, fields.tags]
}

/// Each searchable text field, the field that holds the bigrams of its
/// Chinese and Japanese text, and the boost of both.
fn searchable_fields(fields: &IndexFields) -> [(Field, Field, f32); 4] {
    [
        (fields.name, fields.name_bigrams, 4.0),
        (fields.tags, fields.tags_bigrams, 3.0),
        (fields.description, fields.description_bigrams, 2.0),
        (fields.content, fields.content_bigrams, 1.0),
    ]
}

fn boosted_search_fields(fields: &IndexFields) -> [(Field, f32); 4] {
    searchable_fields(fields).map(|(field, _, boost)| (field, boost))
}

fn boosted_bigram_fields(fields: &IndexFields) -> [(Field, f32); 4] {
    searchable_fields(fields).map(|(_, bigrams, boost)| (bigrams, boost))
}

fn apply_field_boosts(parser: &mut QueryParser, fields: &IndexFields) {
    for (field, boost) in boosted_search_fields(fields) {
        parser.set_field_boost(field, boost);
    }
}

/// Builds the query for ordinary, non-raw text without a query-syntax parser.
///
/// The text is data: words such as `AND`, `OR`, `NOT`, and `IN` are searched
/// like any other word instead of being read as operators. Each
/// whitespace-separated word matches in any searchable field, and any word may
/// match. A word that the analyzer splits into several terms matches in one of
/// two ways:
///
/// - Chinese or Japanese text, which is written without spaces between words,
///   matches when two of its distinct terms occur anywhere in the memory, in
///   any order. A memory where all of them stand next to each other ranks
///   higher. Two terms, rather than a share of them, keep a long sentence
///   whose other terms are function words matching.
/// - Any other word, such as the identifier `rust_tests_env`, matches as a
///   phrase.
///
/// A word of two or more Chinese or Japanese characters, and nothing else,
/// also matches where it occurs verbatim, found through the bigram fields.
/// The segmenter can split the same characters differently in a memory, as
/// in `以降低風險`, which it reads as 以降/低/風險 and so holds neither the
/// term 降低 of the query `降低風險` nor two of its terms.
fn build_literal_query(
    index: &Index,
    query_text: &str,
    fields: &IndexFields,
) -> Result<Option<Box<dyn Query>>> {
    let mut analyzer = registered_analyzer(index)?;
    let mut bigram_analyzer = registered_bigram_analyzer(index)?;
    let mut word_clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
    for word in query_text.split_whitespace() {
        let mut positioned_terms: Vec<(usize, String)> = Vec::new();
        let mut stream = analyzer.token_stream(word);
        while stream.advance() {
            let token = stream.token();
            positioned_terms.push((token.position, token.text.clone()));
        }
        drop(stream);
        let word_query = match positioned_terms.as_slice() {
            [] => continue,
            [(_, text)] => in_any_field(fields, |field| term_query(field, text)),
            terms if search_tokenizer::written_without_spaces(word) => {
                unspaced_word_query(fields, terms)
            }
            terms => in_any_field(fields, |field| phrase_query(field, terms)),
        };
        let word_query = match verbatim_query(&mut bigram_analyzer, fields, word) {
            Some(verbatim) => Box::new(BooleanQuery::new(vec![
                (Occur::Should, word_query),
                (Occur::Should, verbatim),
            ])),
            None => word_query,
        };
        word_clauses.push((Occur::Should, word_query));
    }
    Ok(if word_clauses.is_empty() {
        None
    } else {
        Some(Box::new(BooleanQuery::new(word_clauses)))
    })
}

/// Extra weight of the phrase match for a word written without spaces, so a
/// memory with the word's terms next to each other ranks above one with the
/// same terms apart.
const ADJACENT_TERMS_BOOST: f32 = 2.0;

/// Query for a word written without spaces between its own words: two of its
/// distinct terms, or its only one, in any fields, plus a bonus where the
/// terms form the phrase.
fn unspaced_word_query(fields: &IndexFields, terms: &[(usize, String)]) -> Box<dyn Query> {
    let mut distinct: Vec<&str> = Vec::new();
    for (_, text) in terms {
        if text.chars().any(char::is_alphanumeric) && !distinct.contains(&text.as_str()) {
            distinct.push(text);
        }
    }
    let required = distinct.len().min(2);
    let term_clauses = distinct
        .iter()
        .map(|text| {
            (
                Occur::Should,
                in_any_field(fields, |field| term_query(field, text)),
            )
        })
        .collect();
    let adjacent = in_any_field(fields, |field| phrase_query(field, terms));
    Box::new(BooleanQuery::new(vec![
        (
            Occur::Must,
            Box::new(BooleanQuery::with_minimum_required_clauses(
                term_clauses,
                required,
            )),
        ),
        (
            Occur::Should,
            Box::new(BoostQuery::new(adjacent, ADJACENT_TERMS_BOOST)),
        ),
    ]))
}

/// Query for `word` as consecutive bigrams in any bigram field, when the word
/// is two or more Chinese or Japanese characters and nothing else.
fn verbatim_query(
    bigram_analyzer: &mut TextAnalyzer,
    fields: &IndexFields,
    word: &str,
) -> Option<Box<dyn Query>> {
    if !word.chars().all(search_tokenizer::is_unspaced_script) {
        return None;
    }
    let mut bigrams: Vec<(usize, String)> = Vec::new();
    let mut stream = bigram_analyzer.token_stream(word);
    while stream.advance() {
        let token = stream.token();
        bigrams.push((token.position, token.text.clone()));
    }
    match bigrams.as_slice() {
        [] => None,
        [(_, text)] => Some(in_any_of(boosted_bigram_fields(fields), |field| {
            term_query(field, text)
        })),
        bigrams => Some(in_any_of(boosted_bigram_fields(fields), |field| {
            phrase_query(field, bigrams)
        })),
    }
}

/// `query_for` each searchable field, weighted by the field's boost; a match
/// in any field matches.
fn in_any_field(
    fields: &IndexFields,
    query_for: impl Fn(Field) -> Box<dyn Query>,
) -> Box<dyn Query> {
    in_any_of(boosted_search_fields(fields), query_for)
}

/// `query_for` each of `boosted` fields, weighted by its boost; a match in
/// any of them matches.
fn in_any_of(
    boosted: [(Field, f32); 4],
    query_for: impl Fn(Field) -> Box<dyn Query>,
) -> Box<dyn Query> {
    Box::new(BooleanQuery::new(
        boosted
            .into_iter()
            .map(|(field, boost)| {
                (
                    Occur::Should,
                    Box::new(BoostQuery::new(query_for(field), boost)) as Box<dyn Query>,
                )
            })
            .collect(),
    ))
}

fn term_query(field: Field, text: &str) -> Box<dyn Query> {
    Box::new(TermQuery::new(
        Term::from_field_text(field, text),
        IndexRecordOption::WithFreqs,
    ))
}

fn phrase_query(field: Field, terms: &[(usize, String)]) -> Box<dyn Query> {
    Box::new(PhraseQuery::new_with_offset(
        terms
            .iter()
            .map(|(position, text)| (*position, Term::from_field_text(field, text)))
            .collect(),
    ))
}

fn registered_analyzer(index: &Index) -> Result<TextAnalyzer> {
    index
        .tokenizers()
        .get(search_tokenizer::ANALYZER_NAME)
        .context("multilingual tokenizer is not registered")
}

fn registered_bigram_analyzer(index: &Index) -> Result<TextAnalyzer> {
    index
        .tokenizers()
        .get(search_tokenizer::BIGRAM_ANALYZER_NAME)
        .context("bigram tokenizer is not registered")
}

/// Builds the `--fuzzy` query: every term must match in some field, within
/// one edit, which also recovers a mistyped character of a Chinese word.
fn build_fuzzy_query(
    index: &Index,
    query_text: &str,
    fields: &IndexFields,
) -> Result<Option<Box<dyn Query>>> {
    // Fuzzy terms must be produced by the same analyzer that indexed the
    // document. Splitting on whitespace bypasses Lindera and turns an entire
    // Chinese phrase into one term that can never match the indexed tokens.
    let mut analyzer = registered_analyzer(index)?;
    let mut stream = analyzer.token_stream(query_text);
    let mut tokens = Vec::new();
    while stream.advance() {
        let token = stream.token().text.trim();
        if !token.is_empty() {
            tokens.push(token.to_string());
        }
    }

    let token_clauses = tokens
        .iter()
        .map(|token| {
            (
                Occur::Must,
                in_any_field(fields, |field| {
                    Box::new(FuzzyTermQuery::new(
                        Term::from_field_text(field, token),
                        1,
                        true,
                    ))
                }),
            )
        })
        .collect::<Vec<_>>();

    Ok(if token_clauses.is_empty() {
        None
    } else {
        Some(Box::new(BooleanQuery::new(token_clauses)))
    })
}

fn fields_from_schema(schema: Schema) -> Result<IndexFields> {
    Ok(IndexFields {
        id: schema.get_field("id").context("index missing id field")?,
        name: schema
            .get_field("name")
            .context("index missing name field")?,
        description: schema
            .get_field("description")
            .context("index missing description field")?,
        content: schema
            .get_field("content")
            .context("index missing content field")?,
        tags: schema
            .get_field("tags")
            .context("index missing tags field")?,
        name_bigrams: schema
            .get_field("name_bigrams")
            .context("index missing name_bigrams field")?,
        description_bigrams: schema
            .get_field("description_bigrams")
            .context("index missing description_bigrams field")?,
        content_bigrams: schema
            .get_field("content_bigrams")
            .context("index missing content_bigrams field")?,
        tags_bigrams: schema
            .get_field("tags_bigrams")
            .context("index missing tags_bigrams field")?,
        exact_tag: schema
            .get_field("exact_tag")
            .context("index missing exact_tag field")?,
        scope: schema
            .get_field("scope")
            .context("index missing scope field")?,
        r#type: schema
            .get_field("type")
            .context("index missing type field")?,
        valid: schema
            .get_field("valid")
            .context("index missing valid field")?,
        expires_at: schema
            .get_field("expires_at")
            .context("index missing expires_at field")?,
    })
}

fn literal_query_text(input: &str) -> String {
    let mut output = String::new();
    let mut last_was_space = false;
    for ch in input.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            output.push(ch);
            last_was_space = false;
        } else if !last_was_space {
            output.push(' ');
            last_was_space = true;
        }
    }
    output.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{ErrorCode, MnemarkError};

    fn memory(id: &str, content: &str) -> IndexedMemory {
        IndexedMemory {
            id: id.to_string(),
            name: id.to_string(),
            description: None,
            content: Some(content.to_string()),
            tags: "[]".to_string(),
            exact_tags: Vec::new(),
            scope: "global".to_string(),
            r#type: "reference".to_string(),
            valid: true,
            expires_at: i64::MAX,
        }
    }

    fn index_with(memories: &[IndexedMemory]) -> tempfile::TempDir {
        let directory = tempfile::tempdir().expect("index directory");
        rebuild(directory.path(), memories, "test-revision").expect("build index");
        directory
    }

    fn search(index: &tempfile::TempDir, query: &str, fuzzy: bool, raw: bool) -> Vec<String> {
        let mut ids = search_hits(
            index.path(),
            query,
            fuzzy,
            raw,
            10,
            SearchFilters::default(),
        )
        .unwrap_or_else(|error| panic!("search {query:?}: {error:#}"))
        .into_iter()
        .map(|hit| hit.id)
        .collect::<Vec<_>>();
        ids.sort();
        ids
    }

    /// Ids of a literal search, best match first.
    fn ranked(index: &tempfile::TempDir, query: &str) -> Vec<String> {
        search_hits(
            index.path(),
            query,
            false,
            false,
            10,
            SearchFilters::default(),
        )
        .unwrap_or_else(|error| panic!("search {query:?}: {error:#}"))
        .into_iter()
        .map(|hit| hit.id)
        .collect()
    }

    #[test]
    fn literal_queries_match_regardless_of_letter_case() {
        let index = index_with(&[
            memory("cli_note", "Use the GitHub CLI for Conventional Commits."),
            memory("other_note", "Review the deployment checklist."),
        ]);

        for query in [
            "cli",
            "CLI",
            "Cli",
            "github",
            "GITHUB",
            "conventional commits",
            "CONVENTIONAL",
        ] {
            assert_eq!(search(&index, query, false, false), ["cli_note"], "{query}");
        }
        assert_eq!(search(&index, "CHECKLIST", false, false), ["other_note"]);
        assert_eq!(search(&index, "githb", true, false), ["cli_note"]);
        assert_eq!(search(&index, "GITHB", true, false), ["cli_note"]);
    }

    #[test]
    fn literal_queries_search_operator_words_as_text() {
        let index = index_with(&[
            memory("no_emoji", "Do NOT use emoji in release notes."),
            memory("emoji_checklist", "Emoji AND release checklist."),
            memory("status_values", "Valid states: IN PROGRESS OR done."),
        ]);

        assert_eq!(
            search(&index, "do NOT use emoji", false, false),
            ["emoji_checklist", "no_emoji"]
        );
        assert_eq!(
            search(&index, "emoji AND release", false, false),
            ["emoji_checklist", "no_emoji"]
        );
        // A leading or trailing operator word used to be a syntax error.
        for query in [
            "AND",
            "OR",
            "NOT",
            "IN",
            "emoji AND",
            "NOT emoji",
            "IN PROGRESS",
            "a OR",
        ] {
            let _ = search(&index, query, false, false);
        }
        // `in` is an ordinary word of the first memory as well.
        assert_eq!(
            search(&index, "IN PROGRESS", false, false),
            ["no_emoji", "status_values"]
        );
        assert_eq!(search(&index, "PROGRESS", false, false), ["status_values"]);
        // `NOT emoji` is text, not an exclusion.
        assert_eq!(
            search(&index, "NOT emoji", false, false),
            ["emoji_checklist", "no_emoji"]
        );
    }

    #[test]
    fn raw_queries_keep_operators_and_report_syntax_errors_as_usage() {
        let index = index_with(&[
            memory("no_emoji", "Do NOT use emoji in release notes."),
            memory("emoji_checklist", "Emoji AND release checklist."),
        ]);

        assert_eq!(
            search(&index, "emoji AND checklist", false, true),
            ["emoji_checklist"]
        );
        assert_eq!(
            search(&index, "emoji NOT checklist", false, true),
            ["no_emoji"]
        );
        // Raw terms go through the same analyzer, so they fold case too.
        assert_eq!(
            search(&index, "content:CHECKLIST", false, true),
            ["emoji_checklist"]
        );

        let error = search_hits(
            index.path(),
            "emoji AND",
            false,
            true,
            10,
            SearchFilters::default(),
        )
        .expect_err("dangling operator");
        let classified = error
            .downcast_ref::<MnemarkError>()
            .expect("typed usage error");
        assert_eq!(classified.code(), ErrorCode::Usage);
        assert!(error.to_string().contains("invalid --raw-query syntax"));
    }

    #[test]
    fn identifiers_match_as_phrases() {
        let index = index_with(&[
            memory("rust_tests_env", "Unset CC before cargo test."),
            memory("scattered", "tests for the rust build env"),
        ]);

        assert_eq!(
            search(&index, "rust_tests_env", false, false),
            ["rust_tests_env"]
        );
        assert_eq!(
            search(&index, "RUST_TESTS_ENV", false, false),
            ["rust_tests_env"]
        );
        assert_eq!(
            search(&index, "rust tests env", false, false),
            ["rust_tests_env", "scattered"]
        );
    }

    #[cfg(feature = "cjk")]
    #[test]
    fn unspaced_chinese_needs_two_terms_in_any_order_and_ranks_adjacent_terms_first() {
        let index = index_with(&[
            memory("reversed", "流程部署"),
            memory("apart", "部署前先確認回滾流程"),
            memory("deploy_flow", "正式環境部署流程與回滾檢查清單"),
            memory("one_term", "部署檢查清單"),
        ]);

        assert_eq!(
            search(&index, "部署流程", false, false),
            ["apart", "deploy_flow", "reversed"]
        );
        assert_eq!(ranked(&index, "部署流程")[0], "deploy_flow");
        // Two terms of a sentence are enough, wherever they occur.
        assert_eq!(
            search(&index, "之前決定的部署流程方式", false, false),
            ["apart", "deploy_flow", "reversed"]
        );
        // Separate words still match on their own.
        assert_eq!(
            search(&index, "部署 流程", false, false),
            ["apart", "deploy_flow", "one_term", "reversed"]
        );
    }

    #[cfg(feature = "cjk")]
    #[test]
    fn traditional_and_simplified_chinese_find_each_other() {
        let index = index_with(&[
            memory("traditional", "資料庫部署前先驗證備份"),
            memory("simplified", "资料库部署前先验证备份"),
            memory("other", "部署檢查清單"),
        ]);

        for query in ["資料庫", "资料库", "驗證備份", "验证备份"] {
            assert_eq!(
                search(&index, query, false, false),
                ["simplified", "traditional"],
                "{query}"
            );
        }
        assert_eq!(
            search(&index, "资料库部署", true, false),
            ["simplified", "traditional"]
        );
    }

    #[cfg(feature = "cjk")]
    #[test]
    fn chinese_words_match_verbatim_however_the_memory_was_segmented() {
        // The segmenter reads 以降低風險 as 以降/低/風險.
        let index = index_with(&[
            memory("drill", "先在測試環境演練，以降低風險。"),
            memory("reversed", "評估風險後再降低權限。"),
            memory("risk_only", "上線前評估風險。"),
            memory("apart", "降雨機率低，風險可控。"),
        ]);

        assert_eq!(
            search(&index, "降低風險", false, false),
            ["drill", "reversed"]
        );
        // Verbatim words rank above words apart.
        assert_eq!(ranked(&index, "降低風險")[0], "drill");
        assert_eq!(search(&index, "降低", false, false), ["drill", "reversed"]);
        assert_eq!(
            search(&index, "降低风险", false, false),
            ["drill", "reversed"]
        );
    }

    #[cfg(feature = "cjk")]
    #[test]
    fn a_segmented_word_ranks_above_its_characters_across_words() {
        // 全部署名 reads as 全部/署名: the characters of 部署 meet across
        // two words there.
        let index = index_with(&[
            memory("across", "名單全部署名完成"),
            memory("word", "名單部署完成"),
        ]);

        assert_eq!(ranked(&index, "部署"), ["word", "across"]);
    }

    #[cfg(feature = "cjk")]
    #[test]
    fn mixed_words_and_single_characters_do_not_match_verbatim() {
        let index = index_with(&[
            memory("deploy_only", "單機部署"),
            memory("low", "以降低風險"),
        ]);

        // Only a word made of Chinese or Japanese characters alone matches
        // verbatim, so the Latin part of a mixed word still has to match.
        assert!(search(&index, "SQLite部署", false, false).is_empty());
        // One character has no bigram; it matches only as a term.
        assert_eq!(search(&index, "低", false, false), ["low"]);
        assert!(search(&index, "降", false, false).is_empty());
    }

    #[cfg(feature = "cjk")]
    #[test]
    fn latin_words_inside_chinese_text_count_as_its_terms() {
        let index = index_with(&[
            memory("db_choice", "使用 SQLite 作為唯一真實來源。Why: 單機部署。"),
            memory("sqlite_only", "SQLite WAL mode"),
        ]);

        assert_eq!(search(&index, "SQLite部署", false, false), ["db_choice"]);
        assert_eq!(search(&index, "部署SQLite", false, false), ["db_choice"]);
    }

    #[test]
    fn hits_carry_normalized_and_raw_scores() {
        let index = index_with(&[
            memory("strong", "release release release checklist"),
            memory(
                "weak",
                "a long note that mentions a release only once among other words",
            ),
        ]);

        let hits = search_hits(
            index.path(),
            "release",
            false,
            false,
            10,
            SearchFilters::default(),
        )
        .expect("search");

        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].id, "strong");
        assert!((hits[0].score - 1.0).abs() < f64::EPSILON);
        assert!(hits[1].score > 0.0 && hits[1].score < 1.0);
        assert!(hits[0].raw_score > hits[1].raw_score);
        assert!(hits[1].raw_score > 0.0);
    }

    #[test]
    fn text_without_searchable_terms_applies_only_the_filters() {
        let index = index_with(&[memory("note", "release checklist")]);

        // No term survives, so no text clause is added; this never fails.
        for query in ["!!! ??? ...", "   ", ""] {
            assert_eq!(search(&index, query, false, false), ["note"], "{query:?}");
        }
    }

    #[test]
    fn term_analyzer_uses_the_index_analyzer() {
        let mut analyzer = TermAnalyzer::new().expect("analyzer");
        assert_eq!(
            analyzer.terms("Trigger: Releasing v2. Action: TAG it."),
            ["trigger", "releasing", "v", "2", "action", "tag", "it"]
        );
    }
}
