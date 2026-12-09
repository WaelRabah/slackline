//! The store's schema, one migration per version.
//!
//! Version 1 creates every table. Later versions append a migration instead of
//! editing an earlier one, so a store made by an older daemon keeps working.

/// The schema version this build writes.
pub const SCHEMA_VERSION: u32 = 1;

/// Migration `n` moves the store from version `n - 1` to version `n`.
pub const MIGRATIONS: &[&str] = &[SCHEMA_1];

const SCHEMA_1: &str = r#"
CREATE TABLE accounts (
    id          TEXT PRIMARY KEY,
    json        TEXT NOT NULL,
    observed_at INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE people (
    account TEXT NOT NULL,
    id      TEXT NOT NULL,
    name    TEXT NOT NULL,
    json    TEXT NOT NULL,
    PRIMARY KEY (account, id)
) WITHOUT ROWID;

CREATE TABLE spaces (
    account           TEXT NOT NULL,
    id                TEXT NOT NULL,
    kind              TEXT NOT NULL,
    name              TEXT NOT NULL,
    muted             INTEGER NOT NULL,
    unread            INTEGER NOT NULL,
    unread_more       INTEGER NOT NULL,
    last_activity_ns  INTEGER,
    json              TEXT NOT NULL,
    observed_at       INTEGER NOT NULL,
    PRIMARY KEY (account, id)
) WITHOUT ROWID;

CREATE INDEX spaces_by_activity ON spaces (last_activity_ns DESC);

CREATE TABLE items (
    account      TEXT NOT NULL,
    id           TEXT NOT NULL,
    space_id     TEXT NOT NULL,
    thread_id    TEXT,
    author_id    TEXT,
    created_ns   INTEGER NOT NULL,
    relevance    INTEGER NOT NULL,
    json         TEXT NOT NULL,
    observed_at  INTEGER NOT NULL,
    PRIMARY KEY (account, id)
) WITHOUT ROWID;

CREATE INDEX items_by_time ON items (account, space_id, created_ns);
CREATE INDEX items_by_thread ON items (account, space_id, thread_id, created_ns);

CREATE TABLE item_tombstones (
    account     TEXT NOT NULL,
    id          TEXT NOT NULL,
    deleted_at  INTEGER NOT NULL,
    PRIMARY KEY (account, id)
) WITHOUT ROWID;

CREATE TABLE read_markers (
    account     TEXT NOT NULL,
    space       TEXT NOT NULL,
    thread      TEXT NOT NULL,
    last_item   TEXT NOT NULL,
    at_ns       INTEGER NOT NULL,
    synced      INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (account, space, thread)
) WITHOUT ROWID;

CREATE TABLE drafts (
    account       TEXT NOT NULL,
    space         TEXT NOT NULL,
    thread        TEXT NOT NULL,
    text          TEXT NOT NULL,
    updated_ns    INTEGER NOT NULL,
    PRIMARY KEY (account, space, thread)
) WITHOUT ROWID;

CREATE TABLE summaries (
    account  TEXT NOT NULL,
    space    TEXT NOT NULL,
    thread   TEXT NOT NULL,
    kind     TEXT NOT NULL,
    json     TEXT NOT NULL,
    PRIMARY KEY (account, space, thread, kind)
) WITHOUT ROWID;

CREATE TABLE activity (
    account  TEXT NOT NULL,
    id       TEXT NOT NULL,
    at_ns    INTEGER NOT NULL,
    json     TEXT NOT NULL,
    PRIMARY KEY (account, id)
) WITHOUT ROWID;

CREATE INDEX activity_by_time ON activity (at_ns DESC);

CREATE TABLE plugins (
    id          TEXT PRIMARY KEY,
    state       TEXT NOT NULL,
    json        TEXT NOT NULL,
    updated_ns  INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE plugin_cursors (
    plugin      TEXT PRIMARY KEY,
    cursor      TEXT NOT NULL,
    updated_ns  INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE kv (
    key    TEXT PRIMARY KEY,
    value  TEXT NOT NULL
) WITHOUT ROWID;
"#;
