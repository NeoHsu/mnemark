//! The search index: a view of `memories` that records which revision of
//! them it reflects.
//!
//! [`MEMORIES_REVISION_KEY`] changes in the transaction of every write to a
//! memory (see `db::revision`). The index stores the revision it was built at
//! in its Tantivy commit, so it reads as current only while the two match. A
//! write that has not reached the index, for any reason, shows up as a stale
//! index instead of as a missing search result.

use std::path::Path;

use anyhow::{Context, Result, anyhow};
use rusqlite::Connection;

use crate::db::{
    self, MEMORIES_REVISION_KEY, Memory, all_memories, memories_by_ids, with_transaction,
};
use crate::error;
use crate::search_index::{self, IndexChange, IndexedMemory};
pub use crate::search_index::{SearchFilters, SearchLifecycle, TermAnalyzer};
use crate::util::{parse_string_array, rfc3339_unix_seconds};

const INDEX_CHANGE_CHUNK: usize = 500;

#[derive(Debug, Clone)]
pub struct MemorySearchHit {
    pub id: String,
    /// Lexical score relative to the best hit of the same search, in `0..=1`.
    pub score: f64,
    /// Lexical score as the index returned it; not comparable across queries.
    pub raw_score: f64,
}

/// How the index on disk relates to the memories in the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexState {
    /// The index reflects the current memories.
    Current,
    /// The index reflects another revision of the memories.
    Stale,
    /// The index is missing, unreadable, or in another format.
    Unusable(String),
}

impl IndexState {
    pub fn is_current(&self) -> bool {
        matches!(self, Self::Current)
    }
}

pub fn state(conn: &Connection, index_path: &Path) -> Result<IndexState> {
    let current = db::revision(conn, MEMORIES_REVISION_KEY)?;
    match search_index::indexed_revision(index_path) {
        Ok(Some(indexed)) if indexed == current => Ok(IndexState::Current),
        Ok(_) => Ok(IndexState::Stale),
        Err(error) if search_index::is_compatibility_error(&error) => {
            Ok(IndexState::Unusable(format!("{error:#}")))
        }
        Err(error) => Err(error),
    }
}

/// Rebuild the index from every memory, at the current revision.
pub fn rebuild(conn: &Connection, index_path: &Path) -> Result<()> {
    let (revision, memories) = read_snapshot(conn, |conn| {
        let revision = db::revision(conn, MEMORIES_REVISION_KEY)?;
        let memories = all_memories(conn)?
            .iter()
            .map(indexed_memory)
            .collect::<Vec<_>>();
        Ok((revision, memories))
    })?;
    search_index::rebuild(index_path, &memories, &revision)
        .context("rebuild the search index; run `mem reindex` to retry")
}

/// Rebuild the index unless it is current. Returns whether it rebuilt.
pub fn refresh(conn: &Connection, index_path: &Path) -> Result<bool> {
    if state(conn, index_path)?.is_current() {
        return Ok(false);
    }
    rebuild(conn, index_path)?;
    Ok(true)
}

/// Read the revision and the memories from one snapshot of the store.
fn read_snapshot<T>(conn: &Connection, read: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    if !conn.is_autocommit() {
        return read(conn);
    }
    conn.execute_batch("BEGIN DEFERRED TRANSACTION;")?;
    let result = read(conn);
    conn.execute_batch("ROLLBACK;")?;
    result
}

/// A committed write that the index has not caught up with yet.
#[must_use = "the search index reads as stale until the update is applied"]
#[derive(Debug, Clone)]
pub struct IndexUpdate {
    before: String,
    after: String,
    changed: Vec<String>,
}

impl IndexUpdate {
    /// Whether the write left every search document as it was.
    pub fn is_empty(&self) -> bool {
        self.before == self.after
    }

    /// This update followed by `next`, as one. Applying the result updates
    /// the index for both writes, so a bulk write in several transactions
    /// changes the index once.
    pub fn then(mut self, next: IndexUpdate) -> IndexUpdate {
        if self.after != next.before {
            // Another write came between the two; only a rebuild is safe.
            self.before.clear();
        }
        self.after = next.after;
        self.changed.extend(next.changed);
        self.changed.sort();
        self.changed.dedup();
        self
    }

    /// Bring the index up to the write. Only the touched documents change when
    /// the index reflected the store just before the write; otherwise, as
    /// after an earlier failure or a write by an older binary, it is rebuilt.
    pub fn apply(self, conn: &Connection, index_path: &Path) -> Result<()> {
        if self.is_empty() {
            return Ok(());
        }
        let incremental = db::revision(conn, MEMORIES_REVISION_KEY)? == self.after
            && matches!(
                search_index::indexed_revision(index_path),
                Ok(Some(indexed)) if indexed == self.before
            );
        if !incremental {
            return rebuild(conn, index_path);
        }
        let changes = self.changed.chunks(INDEX_CHANGE_CHUNK).map(|chunk| {
            let stored = memories_by_ids(conn, chunk)?;
            Ok(chunk
                .iter()
                .map(|id| match stored.get(id) {
                    Some(memory) => IndexChange::Upsert(indexed_memory(memory)),
                    None => IndexChange::Delete(id.clone()),
                })
                .collect())
        });
        search_index::apply_changes(index_path, changes, &self.after)
            .context("update the search index; run `mem reindex` to retry")
    }
}

/// Run `write` in one IMMEDIATE transaction and return, with its value, the
/// index update it calls for. Triggers on this connection collect the
/// memories the write touched, so no caller lists them by hand.
pub fn durable_write<T>(
    conn: &Connection,
    write: impl FnOnce(&Connection) -> Result<T>,
) -> Result<(T, IndexUpdate)> {
    db::capture_memory_changes(conn)?;
    with_transaction(conn, |conn| {
        db::take_changed_memory_ids(conn)?;
        let before = db::revision(conn, MEMORIES_REVISION_KEY)?;
        let value = write(conn)?;
        let after = db::revision(conn, MEMORIES_REVISION_KEY)?;
        let changed = db::take_changed_memory_ids(conn)?;
        Ok((
            value,
            IndexUpdate {
                before,
                after,
                changed,
            },
        ))
    })
}

#[allow(clippy::too_many_arguments)]
pub fn search_ids(
    conn: &Connection,
    index_path: &Path,
    query: &str,
    fuzzy: bool,
    raw_query: bool,
    limit: usize,
    filters: SearchFilters<'_>,
    repair: bool,
) -> Result<Vec<String>> {
    search_hits(
        conn, index_path, query, fuzzy, raw_query, limit, filters, repair,
    )
    .map(|hits| hits.into_iter().map(|hit| hit.id).collect())
}

/// Search the index. A stale or unusable index is rebuilt first when `repair`
/// allows it, and is an error otherwise: a search never answers from an index
/// that misses memories.
#[allow(clippy::too_many_arguments)]
pub fn search_hits(
    conn: &Connection,
    index_path: &Path,
    query: &str,
    fuzzy: bool,
    raw_query: bool,
    limit: usize,
    filters: SearchFilters<'_>,
    repair: bool,
) -> Result<Vec<MemorySearchHit>> {
    match state(conn, index_path)? {
        IndexState::Current => {}
        IndexState::Stale if repair => rebuild(conn, index_path)?,
        IndexState::Stale => {
            return Err(anyhow!(
                "search index is stale; run `mem reindex` or retry with `mem query --repair-index ...`"
            ));
        }
        IndexState::Unusable(_) if repair => rebuild(conn, index_path).map_err(|rebuild_err| {
            error::compatibility(format!(
                "index schema version mismatch; explicit rebuild failed; run `mem reindex`: {rebuild_err:#}"
            ))
        })?,
        IndexState::Unusable(reason) => {
            return Err(error::compatibility(format!(
                "index schema version mismatch; read-only query will not rebuild it. \
                 Run `mem reindex` or retry with --repair-index: {reason}"
            )));
        }
    }
    Ok(
        search_index::search_hits(index_path, query, fuzzy, raw_query, limit, filters)?
            .into_iter()
            .map(|hit| MemorySearchHit {
                id: hit.id,
                score: hit.score,
                raw_score: hit.raw_score,
            })
            .collect(),
    )
}

fn indexed_memory(memory: &Memory) -> IndexedMemory {
    let expires_at = match memory.expires_at.as_deref() {
        None => i64::MAX,
        Some(value) => rfc3339_unix_seconds(value).unwrap_or(i64::MIN),
    };
    IndexedMemory {
        id: memory.id.clone(),
        name: memory.name.clone(),
        description: memory.description.clone(),
        content: memory.content.clone(),
        tags: memory.tags.clone(),
        exact_tags: parse_string_array(&memory.tags).unwrap_or_default(),
        scope: memory.scope.clone(),
        r#type: memory.r#type.clone(),
        valid: memory.valid_until.is_none(),
        expires_at,
    }
}
