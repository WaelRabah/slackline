//! The daemon's local store.
//!
//! Everything a client reads comes from here first, so opening a conversation is
//! instant and works offline. Sources refresh the store; clients never talk to a
//! source directly.
//!
//! Two rules keep the cache honest when slow requests and live events race:
//!
//! - Every write carries the time its data was observed. A write observed earlier than
//!   what is already stored changes nothing.
//! - A deletion leaves a tombstone, so an older copy fetched later cannot bring an item
//!   back. Only an observation newer than the deletion revives it.

#![forbid(unsafe_code)]

mod schema;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde::de::DeserializeOwned;
use slackline_core::{
    Account, AccountId, AccountState, Activity, Draft, Item, Key, Person, PluginStatus, Relevance,
    SourceId, Space, Summary, SummaryKind,
};

pub use schema::SCHEMA_VERSION;

/// The file name inside the Slackline home directory.
pub const DATABASE_FILE: &str = "slackline.db";

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("cannot open the store: {0}")]
    Open(&'static str),
    #[error("the store was written by a newer version (schema {0})")]
    TooNew(u32),
    #[error("store query failed")]
    Query(#[from] rusqlite::Error),
    #[error("cannot encode {0} for the store")]
    Encode(&'static str),
    #[error("stored {0} is unreadable")]
    Decode(&'static str),
    #[error("nothing is stored under {0}")]
    NotFound(String),
}

/// How many rows changed in a write.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Upserted {
    pub inserted: usize,
    pub updated: usize,
    /// Older than what was stored, or deleted more recently.
    pub skipped: usize,
}

/// Which spaces a listing returns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpaceFilter {
    pub account: Option<AccountId>,
    pub unread_only: bool,
    pub include_muted: bool,
}

/// A conversation composer or one thread of a conversation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Position {
    pub space: Key,
    /// `None` for the conversation itself.
    pub thread: Option<String>,
}

impl Position {
    pub fn conversation(space: Key) -> Self {
        Self {
            space,
            thread: None,
        }
    }

    pub fn thread(space: Key, thread: impl Into<String>) -> Self {
        Self {
            space,
            thread: Some(thread.into()),
        }
    }

    pub fn new(space: Key, thread: Option<String>) -> Self {
        Self { space, thread }
    }

    fn thread_text(&self) -> &str {
        self.thread.as_deref().unwrap_or("")
    }
}

/// Where a conversation or thread was read to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadMarker {
    /// The last item read, by the source's own id.
    pub last_item: String,
    pub at: DateTime<Utc>,
    /// The source has acknowledged this position.
    pub synced: bool,
}

/// The SQLite store. Methods take `&self`, so it can sit behind one lock or on one
/// blocking thread. It is not `Sync` on its own.
pub struct Store {
    conn: Connection,
    path: Option<PathBuf>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Opens or creates the database at `path` and applies pending migrations.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        if let Some(parent) = path.parent() {
            create_private_dir(parent)?;
        }
        // The cache holds message text: create the file owner-only before SQLite opens it.
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options
            .open(path)
            .map_err(|_| StoreError::Open("file cannot be created"))?;
        let conn = Connection::open(path).map_err(|_| StoreError::Open("file cannot be opened"))?;
        Self::initialize(conn, Some(path.to_path_buf()))
    }

    /// A store that never touches the disk, for tests and the offline demo.
    pub fn open_memory() -> Result<Self, StoreError> {
        let conn = Connection::open_in_memory()
            .map_err(|_| StoreError::Open("memory cannot be opened"))?;
        Self::initialize(conn, None)
    }

    /// The file this store keeps, when it has one.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn initialize(conn: Connection, path: Option<PathBuf>) -> Result<Self, StoreError> {
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(|_| StoreError::Open("busy timeout cannot be set"))?;
        if path.is_some() {
            // WAL lets clients read while a sync writes; NORMAL is safe with it.
            conn.pragma_update(None, "journal_mode", "WAL")
                .map_err(|_| StoreError::Open("journal mode cannot be set"))?;
            conn.pragma_update(None, "synchronous", "NORMAL")
                .map_err(|_| StoreError::Open("sync mode cannot be set"))?;
        }
        let store = Self { conn, path };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&self) -> Result<(), StoreError> {
        let version: u32 = self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?;
        let target = u32::try_from(schema::MIGRATIONS.len()).unwrap_or(u32::MAX);
        if version > target {
            return Err(StoreError::TooNew(version));
        }
        if version == target {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;
        for migration in schema::MIGRATIONS.iter().skip(version as usize) {
            tx.execute_batch(migration)?;
        }
        tx.pragma_update(None, "user_version", target)?;
        tx.commit()?;
        Ok(())
    }

    /// Runs `work` inside one transaction: either all of it is stored or none is.
    fn write<T>(
        &self,
        work: impl FnOnce(&Connection) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let result = work(&self.conn)?;
        tx.commit()?;
        Ok(result)
    }

    // ----- Accounts ---------------------------------------------------------

    pub fn put_account(
        &self,
        account: &Account,
        observed_at: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        self.write(|conn| {
            conn.execute(
                "INSERT INTO accounts (id, json, observed_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET json = excluded.json, observed_at = excluded.observed_at
                 WHERE excluded.observed_at >= accounts.observed_at",
                params![
                    account.id.as_str(),
                    encode(account, "account")?,
                    nanos(observed_at)
                ],
            )?;
            Ok(())
        })
    }

    pub fn accounts(&self) -> Result<Vec<Account>, StoreError> {
        self.list("SELECT json FROM accounts ORDER BY id", [], "account")
    }

    /// Changes only an account's connection state, leaving its other fields alone.
    pub fn set_account_state(
        &self,
        account: &AccountId,
        state: AccountState,
    ) -> Result<(), StoreError> {
        let stored = self
            .account(account)?
            .ok_or_else(|| StoreError::NotFound(account.to_string()))?;
        let updated = Account { state, ..stored };
        self.put_account(&updated, Utc::now())
    }

    /// Every account that is signed in.
    pub fn account(&self, account: &AccountId) -> Result<Option<Account>, StoreError> {
        let json: Option<String> = self
            .conn
            .query_row(
                "SELECT json FROM accounts WHERE id = ?1",
                [account.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        json.map(|json| decode(json, "account")).transpose()
    }

    /// Removes an account and everything stored under it.
    pub fn remove_account(&self, account: &AccountId) -> Result<(), StoreError> {
        const TABLES: [&str; 8] = [
            "items",
            "item_tombstones",
            "spaces",
            "people",
            "activity",
            "read_markers",
            "drafts",
            "summaries",
        ];
        self.write(|conn| {
            for table in TABLES {
                conn.execute(
                    &format!("DELETE FROM {table} WHERE account = ?1"),
                    [account.as_str()],
                )?;
            }
            conn.execute("DELETE FROM accounts WHERE id = ?1", [account.as_str()])?;
            Ok(())
        })
    }

    // ----- People -----------------------------------------------------------

    pub fn put_people(&self, people: &[Person]) -> Result<(), StoreError> {
        self.write(|conn| {
            let mut statement = conn.prepare(
                "INSERT INTO people (account, id, name, json) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(account, id) DO UPDATE SET name = excluded.name, json = excluded.json",
            )?;
            for person in people {
                statement.execute(params![
                    person.key.account.as_str(),
                    person.key.id,
                    person.display_name,
                    encode(person, "person")?
                ])?;
            }
            Ok(())
        })
    }

    pub fn people(&self, account: &AccountId) -> Result<Vec<Person>, StoreError> {
        self.list(
            "SELECT json FROM people WHERE account = ?1 ORDER BY name, id",
            [account.as_str()],
            "person",
        )
    }

    pub fn person(&self, key: &Key) -> Result<Option<Person>, StoreError> {
        self.one("people", key, "person")
    }

    // ----- Spaces -----------------------------------------------------------

    pub fn put_spaces(
        &self,
        spaces: &[Space],
        observed_at: DateTime<Utc>,
    ) -> Result<Upserted, StoreError> {
        self.write(|conn| {
            let mut statement = conn.prepare(
                "INSERT INTO spaces (account, id, kind, name, muted, unread, unread_more,
                                     last_activity_ns, json, observed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(account, id) DO UPDATE SET kind = excluded.kind, name = excluded.name,
                     muted = excluded.muted, unread = excluded.unread,
                     unread_more = excluded.unread_more,
                     last_activity_ns = excluded.last_activity_ns, json = excluded.json,
                     observed_at = excluded.observed_at
                 WHERE excluded.observed_at >= spaces.observed_at",
            )?;
            let observed = nanos(observed_at);
            let mut stats = Upserted::default();
            for space in spaces {
                let existed = self.exists("spaces", &space.key)?;
                let changed = statement
                    .execute(params![
                        space.key.account.as_str(),
                        space.key.id,
                        tag(&space.kind),
                        space.name,
                        space.muted,
                        space.unread.lower_bound as i64,
                        space.unread.has_more,
                        space.last_activity.map(nanos),
                        encode(space, "space")?,
                        observed
                    ])
                    .is_ok_and(|rows| rows > 0);
                count(&mut stats, existed, changed);
            }
            Ok(stats)
        })
    }

    /// Spaces with the most recent activity first.
    pub fn spaces(&self, filter: &SpaceFilter) -> Result<Vec<Space>, StoreError> {
        self.list(
            "SELECT json FROM spaces
             WHERE (?1 IS NULL OR account = ?1)
               AND (?2 = 0 OR unread > 0 OR unread_more > 0)
               AND (?3 = 1 OR muted = 0)
             ORDER BY last_activity_ns DESC, name COLLATE NOCASE, id",
            params![
                filter.account.as_ref().map(AccountId::as_str),
                filter.unread_only,
                filter.include_muted
            ],
            "space",
        )
    }

    pub fn space(&self, key: &Key) -> Result<Option<Space>, StoreError> {
        self.one("spaces", key, "space")
    }

    /// Every space of an account, muted or not.
    pub fn spaces_of(&self, account: &AccountId) -> Result<Vec<Space>, StoreError> {
        self.spaces(&SpaceFilter {
            account: Some(account.clone()),
            include_muted: true,
            unread_only: false,
        })
    }

    /// Replaces one space's stored copy regardless of observation times, for a local
    /// change such as an unread badge cleared before the source confirms it.
    pub fn replace_space(&self, space: &Space) -> Result<(), StoreError> {
        self.write(|conn| {
            conn.execute(
                "UPDATE spaces SET muted = ?3, unread = ?4, unread_more = ?5, json = ?6,
                     observed_at = MAX(observed_at, ?7)
                 WHERE account = ?1 AND id = ?2",
                params![
                    space.key.account.as_str(),
                    space.key.id,
                    space.muted,
                    space.unread.lower_bound as i64,
                    space.unread.has_more,
                    encode(space, "space")?,
                    nanos(Utc::now())
                ],
            )?;
            Ok(())
        })
    }

    // ----- Items ------------------------------------------------------------

    /// Inserts or updates items. A copy observed earlier than the stored one is skipped,
    /// and so is any copy of a deleted item.
    pub fn put_items(
        &self,
        items: &[Item],
        observed_at: DateTime<Utc>,
    ) -> Result<Upserted, StoreError> {
        self.write(|conn| {
            let mut statement = conn.prepare(
                "INSERT INTO items (account, id, space_id, thread_id, author_id, created_ns,
                                    relevance, json, observed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(account, id) DO UPDATE SET space_id = excluded.space_id,
                     thread_id = excluded.thread_id, author_id = excluded.author_id,
                     created_ns = excluded.created_ns, relevance = excluded.relevance,
                     json = excluded.json, observed_at = excluded.observed_at
                 WHERE excluded.observed_at >= items.observed_at",
            )?;
            let observed = nanos(observed_at);
            let mut stats = Upserted::default();
            for item in items {
                if item.is_reply == item.thread.is_none() {
                    // A reply always names its root; a root item never does.
                    stats.skipped += 1;
                    continue;
                }
                // A deletion is final: a copy of an item that existed before it was
                // deleted is never stored again, however recently it was observed.
                let buried: bool = self.conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM item_tombstones
                                    WHERE account = ?1 AND id = ?2 AND deleted_at > ?3)",
                    params![item.key.account.as_str(), item.key.id, nanos(item.created)],
                    |row| row.get(0),
                )?;
                if buried {
                    stats.skipped += 1;
                    continue;
                }
                let existed = self.exists("items", &item.key)?;
                let changed = statement
                    .execute(params![
                        item.key.account.as_str(),
                        item.key.id,
                        item.space.id,
                        item.thread,
                        item.author.as_ref().map(|author| author.id.as_str()),
                        nanos(item.created),
                        relevance_rank(item.relevance),
                        encode(item, "item")?,
                        observed
                    ])
                    .is_ok_and(|rows| rows > 0);
                count(&mut stats, existed, changed);
            }
            Ok(stats)
        })
    }

    /// Records deletions and removes the items for good. Returns how many were stored.
    pub fn delete_items(
        &self,
        keys: &[Key],
        observed_at: DateTime<Utc>,
    ) -> Result<usize, StoreError> {
        self.write(|conn| {
            let mut removed = 0;
            for key in keys {
                // A deletion never erases a newer one.
                conn.execute(
                    "INSERT INTO item_tombstones (account, id, deleted_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT(account, id) DO UPDATE SET deleted_at = excluded.deleted_at
                     WHERE excluded.deleted_at >= item_tombstones.deleted_at",
                    params![key.account.as_str(), key.id, nanos(observed_at)],
                )?;
                removed += conn.execute(
                    "DELETE FROM items WHERE account = ?1 AND id = ?2",
                    params![key.account.as_str(), key.id],
                )?;
            }
            Ok(removed)
        })
    }

    pub fn item(&self, key: &Key) -> Result<Option<Item>, StoreError> {
        self.one("items", key, "item")
    }

    /// The top-level items of a conversation, oldest first.
    ///
    /// `before` is the id of the newest item the caller already has; the page ends just
    /// older than it. An id that is not stored places no boundary, so the page is empty.
    pub fn history(
        &self,
        space: &Key,
        before: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Item>, StoreError> {
        self.page(
            "SELECT json, created_ns, id FROM items WHERE account = ?1 AND space_id = ?2 AND thread_id IS NULL
               AND (created_ns < ?3 OR (created_ns = ?3 AND id < ?6))
             ORDER BY created_ns DESC, id DESC LIMIT ?4",
            space,
            before,
            limit,
            None,
        )
    }

    /// A thread's first item and its replies, oldest first.
    ///
    /// The first item is always included; `before` pages through the replies.
    pub fn thread(
        &self,
        space: &Key,
        root: &str,
        before: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Item>, StoreError> {
        self.page(
            "SELECT json, created_ns, id FROM items WHERE account = ?1 AND space_id = ?2 AND id = ?5
             UNION ALL
             SELECT json, created_ns, id FROM (
                 SELECT json, created_ns, id FROM items
                 WHERE account = ?1 AND space_id = ?2 AND thread_id = ?5
                   AND (created_ns < ?3 OR (created_ns = ?3 AND id < ?6))
                 ORDER BY created_ns DESC, id DESC LIMIT ?4
             )
             ORDER BY created_ns DESC, id DESC",
            space,
            before,
            limit,
            Some(root),
        )
    }

    /// Runs a page query that selects the newest rows first and returns them oldest first.
    ///
    /// `?3` and `?6` are the cursor's time and id; rows at or after the cursor are left
    /// out. A cursor that is not stored selects nothing.
    fn page(
        &self,
        sql: &str,
        space: &Key,
        before: Option<&str>,
        limit: usize,
        fifth: Option<&str>,
    ) -> Result<Vec<Item>, StoreError> {
        let cursor = match before {
            None => (i64::MAX, String::new()),
            Some(id) => self
                .conn
                .query_row(
                    "SELECT created_ns FROM items WHERE account = ?1 AND id = ?2",
                    params![space.account.as_str(), id],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?
                .map(|created_ns| (created_ns, id.to_string()))
                .unwrap_or((i64::MIN, String::new())),
        };
        let mut statement = self.conn.prepare(sql)?;
        let rows = statement.query_map(
            params![
                space.account.as_str(),
                space.id,
                cursor.0,
                limit as i64,
                fifth,
                cursor.1
            ],
            |row| row.get::<_, String>(0),
        )?;
        let mut items = Vec::new();
        for row in rows {
            items.push(decode(row?, "item")?);
        }
        items.reverse();
        Ok(items)
    }

    /// How many top-level items at or above `min_relevance` were created after `after`.
    pub fn count_since(
        &self,
        space: &Key,
        after: Option<DateTime<Utc>>,
        min_relevance: Relevance,
        except_author: Option<&Key>,
    ) -> Result<u32, StoreError> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM items WHERE account = ?1 AND space_id = ?2 AND thread_id IS NULL
               AND relevance >= ?3 AND created_ns > ?4
               AND (?5 IS NULL OR author_id IS NULL OR author_id <> ?5)",
            params![
                space.account.as_str(),
                space.id,
                relevance_rank(min_relevance),
                after.map(nanos).unwrap_or(i64::MIN),
                except_author.map(|author| author.id.as_str())
            ],
            |row| row.get(0),
        )?;
        Ok(u32::try_from(count).unwrap_or(u32::MAX))
    }

    /// How many replies were written after `after`.
    pub fn count_replies_since(
        &self,
        space: &Key,
        root: &str,
        after: Option<DateTime<Utc>>,
        except_author: Option<&Key>,
    ) -> Result<u32, StoreError> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM items WHERE account = ?1 AND space_id = ?2 AND thread_id = ?3
               AND created_ns > ?4 AND (?5 IS NULL OR author_id IS NULL OR author_id <> ?5)",
            params![
                space.account.as_str(),
                space.id,
                root,
                after.map(nanos).unwrap_or(i64::MIN),
                except_author.map(|author| author.id.as_str())
            ],
            |row| row.get(0),
        )?;
        Ok(u32::try_from(count).unwrap_or(u32::MAX))
    }

    /// Removes everything cached for an account's spaces, keeping accounts and people.
    pub fn clear_items(&self, account: &AccountId) -> Result<(), StoreError> {
        self.write(|conn| {
            for table in ["items", "item_tombstones"] {
                conn.execute(
                    &format!("DELETE FROM {table} WHERE account = ?1"),
                    [account.as_str()],
                )?;
            }
            Ok(())
        })
    }

    // ----- Read positions ---------------------------------------------------

    /// Records that everything up to `item` has been read and awaits the source.
    pub fn mark_read(
        &self,
        position: &Position,
        item: &str,
        at: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        self.write(|conn| {
            conn.execute(
                "INSERT INTO read_markers (account, space, thread, last_item, at_ns, synced)
                 VALUES (?1, ?2, ?3, ?4, ?5, 0)
                 ON CONFLICT(account, space, thread) DO UPDATE SET last_item = excluded.last_item,
                     at_ns = excluded.at_ns, synced = 0
                 WHERE excluded.at_ns >= read_markers.at_ns",
                params![
                    position.space.account.as_str(),
                    position.space.id,
                    position.thread_text(),
                    item,
                    nanos(at)
                ],
            )?;
            Ok(())
        })
    }

    pub fn read_marker(&self, position: &Position) -> Result<Option<ReadMarker>, StoreError> {
        let row: Option<(String, i64, bool)> = self
            .conn
            .query_row(
                "SELECT last_item, at_ns, synced FROM read_markers
                 WHERE account = ?1 AND space = ?2 AND thread = ?3",
                params![
                    position.space.account.as_str(),
                    position.space.id,
                    position.thread_text()
                ],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        Ok(row.map(|(last_item, at, synced)| ReadMarker {
            last_item,
            at: from_nanos(at),
            synced,
        }))
    }

    /// Positions recorded but not yet acknowledged by their source, oldest first.
    ///
    /// Positions recorded but not yet acknowledged by their source, oldest first.
    ///
    /// A daemon that stopped before the read debounce ended sends these when it starts.
    pub fn unsynced_markers(
        &self,
        account: &AccountId,
    ) -> Result<Vec<(Position, ReadMarker)>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT space, thread, last_item, at_ns FROM read_markers
             WHERE account = ?1 AND synced = 0 ORDER BY at_ns",
        )?;
        let rows = statement.query_map([account.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
        rows.map(|row| {
            let (space, thread, last_item, at_ns) = row?;
            Ok((
                Position::new(
                    Key::new(account.clone(), space),
                    (!thread.is_empty()).then_some(thread),
                ),
                ReadMarker {
                    last_item,
                    at: from_nanos(at_ns),
                    synced: false,
                },
            ))
        })
        .collect()
    }

    /// The source acknowledged the current position.
    pub fn mark_synced(&self, position: &Position) -> Result<(), StoreError> {
        let _ = self.write(|conn| {
            conn.execute(
                "UPDATE read_markers SET synced = 1 WHERE account = ?1 AND space = ?2 AND thread = ?3",
                params![
                    position.space.account.as_str(),
                    position.space.id,
                    position.thread_text()
                ],
            )?;
            Ok(())
        });
        Ok(())
    }

    // ----- Drafts -----------------------------------------------------------

    /// Saves a draft. A draft with no text is removed.
    pub fn save_draft(&self, draft: &Draft) -> Result<(), StoreError> {
        if draft.text.trim().is_empty() {
            return self.delete_draft(&Position::new(draft.space.clone(), draft.thread.clone()));
        }
        self.write(|conn| {
            conn.execute(
                "INSERT INTO drafts (account, space, thread, text, updated_ns) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(account, space, thread) DO UPDATE SET text = excluded.text,
                     updated_ns = excluded.updated_ns",
                params![
                    draft.space.account.as_str(),
                    draft.space.id,
                    draft.thread.as_deref().unwrap_or(""),
                    draft.text,
                    nanos(draft.updated_at)
                ],
            )?;
            Ok(())
        })
    }

    pub fn draft(&self, position: &Position) -> Result<Option<Draft>, StoreError> {
        let row: Option<(String, i64)> = self
            .conn
            .query_row(
                "SELECT text, updated_ns FROM drafts WHERE account = ?1 AND space = ?2 AND thread = ?3",
                params![
                    position.space.account.as_str(),
                    position.space.id,
                    position.thread_text()
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(row.map(|(text, updated_ns)| Draft {
            space: position.space.clone(),
            thread: position.thread.clone(),
            text,
            updated_at: from_nanos(updated_ns),
        }))
    }

    pub fn drafts(&self) -> Result<Vec<Draft>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT account, space, thread, text, updated_ns FROM drafts ORDER BY updated_ns DESC",
        )?;
        let rows = statement.query_map([], |row| {
            let account: String = row.get(0)?;
            Ok((
                account,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?;
        let mut drafts = Vec::new();
        for row in rows {
            let (account, space, thread, text, updated_ns) = row?;
            let Some(account) = AccountId::parse(&account).ok() else {
                continue;
            };
            drafts.push(Draft {
                space: Key::new(account, space),
                thread: (!thread.is_empty()).then_some(thread),
                text,
                updated_at: from_nanos(updated_ns),
            });
        }
        Ok(drafts)
    }

    pub fn delete_draft(&self, position: &Position) -> Result<(), StoreError> {
        self.write(|conn| {
            conn.execute(
                "DELETE FROM drafts WHERE account = ?1 AND space = ?2 AND thread = ?3",
                params![
                    position.space.account.as_str(),
                    position.space.id,
                    position.thread_text()
                ],
            )?;
            Ok(())
        })
    }

    // ----- Summaries --------------------------------------------------------

    /// Saves or replaces the summary of a conversation or thread.
    pub fn save_summary(&self, position: &Position, summary: &Summary) -> Result<(), StoreError> {
        self.write(|conn| {
            conn.execute(
                "INSERT INTO summaries (account, space, thread, kind, json) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(account, space, thread, kind) DO UPDATE SET json = excluded.json",
                params![
                    position.space.account.as_str(),
                    position.space.id,
                    position.thread_text(),
                    tag(&summary.kind),
                    encode(summary, "summary")?
                ],
            )?;
            Ok(())
        })
    }

    pub fn summary(
        &self,
        position: &Position,
        kind: SummaryKind,
    ) -> Result<Option<Summary>, StoreError> {
        let json: Option<String> = self
            .conn
            .query_row(
                "SELECT json FROM summaries WHERE account = ?1 AND space = ?2 AND thread = ?3 AND kind = ?4",
                params![
                    position.space.account.as_str(),
                    position.space.id,
                    position.thread_text(),
                    tag(&kind)
                ],
                |row| row.get(0),
            )
            .optional()?;
        json.map(|json| decode(json, "summary")).transpose()
    }

    pub fn delete_summary(&self, position: &Position, kind: SummaryKind) -> Result<(), StoreError> {
        self.write(|conn| {
            conn.execute(
                "DELETE FROM summaries WHERE account = ?1 AND space = ?2 AND thread = ?3 AND kind = ?4",
                params![
                    position.space.account.as_str(),
                    position.space.id,
                    position.thread_text(),
                    tag(&kind)
                ],
            )?;
            Ok(())
        })
    }

    // ----- Activity ---------------------------------------------------------

    /// Records activity. An entry whose id is already stored is ignored.
    pub fn add_activity(&self, activity: &[Activity]) -> Result<usize, StoreError> {
        self.write(|conn| {
            let mut statement = conn.prepare(
                "INSERT OR IGNORE INTO activity (account, id, at_ns, json) VALUES (?1, ?2, ?3, ?4)",
            )?;
            let mut added = 0;
            for entry in activity {
                added += statement.execute(params![
                    entry.account.as_str(),
                    entry.id,
                    nanos(entry.at),
                    encode(entry, "activity")?
                ])?;
            }
            Ok(added)
        })
    }

    /// The newest activity first.
    pub fn activity(
        &self,
        account: Option<&AccountId>,
        before: Option<DateTime<Utc>>,
        limit: usize,
    ) -> Result<Vec<Activity>, StoreError> {
        self.list(
            "SELECT json FROM activity WHERE (?1 IS NULL OR account = ?1) AND at_ns < ?2
             ORDER BY at_ns DESC, id DESC LIMIT ?3",
            params![
                account.map(AccountId::as_str),
                before.map(nanos).unwrap_or(i64::MAX),
                limit as i64
            ],
            "activity",
        )
    }

    /// Drops activity older than `before`. Returns how many entries were removed.
    pub fn prune_activity(&self, before: DateTime<Utc>) -> Result<usize, StoreError> {
        Ok(self
            .conn
            .execute("DELETE FROM activity WHERE at_ns < ?1", [nanos(before)])?)
    }

    // ----- Plugins ----------------------------------------------------------

    /// Records a plugin's runtime state. Whether it is enabled is a separate setting.
    pub fn put_plugin(&self, status: &PluginStatus) -> Result<(), StoreError> {
        self.write(|conn| {
            conn.execute(
                "INSERT INTO plugins (id, state, json, updated_ns) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(id) DO UPDATE SET state = excluded.state, json = excluded.json,
                     updated_ns = excluded.updated_ns",
                params![
                    status.id.as_str(),
                    tag(&status.state),
                    encode(status, "plugin status")?,
                    nanos(Utc::now())
                ],
            )?;
            Ok(())
        })
    }

    pub fn plugins(&self) -> Result<Vec<PluginStatus>, StoreError> {
        self.list("SELECT json FROM plugins ORDER BY id", [], "plugin status")
    }

    /// Stores whether the user turned a plugin on.
    pub fn set_plugin_enabled(&self, plugin: &SourceId, enabled: bool) -> Result<(), StoreError> {
        self.set(
            &format!("plugin.{}.enabled", plugin.as_str()),
            if enabled { "1" } else { "0" },
        )
    }

    /// Plugins only run when the user turned them on; unknown means off.
    pub fn plugin_enabled(&self, plugin: &SourceId) -> Result<bool, StoreError> {
        Ok(self
            .get(&format!("plugin.{}.enabled", plugin.as_str()))?
            .as_deref()
            == Some("1"))
    }

    /// Where a plugin resumes after a restart.
    pub fn set_cursor(&self, plugin: &SourceId, cursor: &str) -> Result<(), StoreError> {
        self.write(|conn| {
            conn.execute(
                "INSERT INTO plugin_cursors (plugin, cursor, updated_ns) VALUES (?1, ?2, ?3)
                 ON CONFLICT(plugin) DO UPDATE SET cursor = excluded.cursor, updated_ns = excluded.updated_ns",
                params![plugin.as_str(), cursor, nanos(Utc::now())],
            )?;
            Ok(())
        })
    }

    pub fn cursor(&self, plugin: &SourceId) -> Result<Option<String>, StoreError> {
        Ok(self
            .conn
            .query_row(
                "SELECT cursor FROM plugin_cursors WHERE plugin = ?1",
                [plugin.as_str()],
                |row| row.get(0),
            )
            .optional()?)
    }

    // ----- Settings ---------------------------------------------------------

    /// Small named values that are not secrets, such as folded sidebar sections.
    pub fn get(&self, key: &str) -> Result<Option<String>, StoreError> {
        Ok(self
            .conn
            .query_row("SELECT value FROM kv WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?)
    }

    pub fn set(&self, key: &str, value: &str) -> Result<(), StoreError> {
        self.write(|conn| {
            conn.execute(
                "INSERT INTO kv (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [key, value],
            )?;
            Ok(())
        })
    }

    pub fn delete(&self, key: &str) -> Result<(), StoreError> {
        self.write(|conn| {
            conn.execute("DELETE FROM kv WHERE key = ?1", [key])?;
            Ok(())
        })
    }

    // ----- Helpers ----------------------------------------------------------

    fn exists(&self, table: &str, key: &Key) -> Result<bool, StoreError> {
        Ok(self.one_json(table, key)?.is_some())
    }

    fn one<T: DeserializeOwned>(
        &self,
        table: &str,
        key: &Key,
        what: &'static str,
    ) -> Result<Option<T>, StoreError> {
        self.one_json(table, key)?
            .map(|json| decode(json, what))
            .transpose()
    }

    fn one_json(&self, table: &str, key: &Key) -> Result<Option<String>, StoreError> {
        // `table` is always one of this module's own constants.
        let json: Option<String> = self
            .conn
            .query_row(
                &format!("SELECT json FROM {table} WHERE account = ?1 AND id = ?2"),
                params![key.account.as_str(), key.id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(json)
    }

    fn list<T: DeserializeOwned, P: rusqlite::Params>(
        &self,
        sql: &str,
        parameters: P,
        what: &'static str,
    ) -> Result<Vec<T>, StoreError> {
        let mut statement = self.conn.prepare(sql)?;
        let rows = statement.query_map(parameters, |row| row.get::<_, String>(0))?;
        let mut values = Vec::new();
        for row in rows {
            values.push(decode(row?, what)?);
        }
        Ok(values)
    }
}

fn count(stats: &mut Upserted, existed: bool, changed: bool) {
    if !changed {
        stats.skipped += 1;
    } else if existed {
        stats.updated += 1;
    } else {
        stats.inserted += 1;
    }
}

fn create_private_dir(dir: &Path) -> Result<(), StoreError> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .map_err(|_| StoreError::Open("directory cannot be created"))
}

/// Times are stored as whole nanoseconds since the epoch, which orders exactly.
fn nanos(at: DateTime<Utc>) -> i64 {
    at.timestamp_nanos_opt().unwrap_or(i64::MAX)
}

fn from_nanos(nanos: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_nanos(nanos)
}

/// Relevance ordered so that "more relevant" compares greater in SQL.
fn relevance_rank(relevance: Relevance) -> i64 {
    match relevance {
        Relevance::Fyi => 0,
        Relevance::Following => 1,
        Relevance::NeedsYou => 2,
    }
}

/// The JSON name of an enum value, such as `message` or `needs_you`.
fn tag<T: Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn encode<T: Serialize>(value: &T, what: &'static str) -> Result<String, StoreError> {
    serde_json::to_string(value).map_err(|_| StoreError::Encode(what))
}

fn decode<T: DeserializeOwned>(json: String, what: &'static str) -> Result<T, StoreError> {
    serde_json::from_str(&json).map_err(|_| StoreError::Decode(what))
}
