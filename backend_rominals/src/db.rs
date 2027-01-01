//! Versioned, additive changes to `news.db`.
//!
//! The older tables create themselves with `IF NOT EXISTS` and stay as they
//! are, so an older copy of Rominals can keep using the same file. New tables
//! are added here only, one numbered step at a time, and `user_version` keeps
//! count. A step is never edited once released: add another one.

use crate::api::news_store::state_dir;
use rusqlite::{Connection, TransactionBehavior};
use std::path::Path;
use std::time::Duration;

/// Each step runs once, in order. None may change or drop an existing table.
const STEPS: &[&str] = &[
    // 1: the user's own trades and theses.
    "CREATE TABLE trades (
        id INTEGER PRIMARY KEY,
        ticker TEXT NOT NULL,
        day TEXT NOT NULL,                -- 2026-12-27
        shares REAL NOT NULL,             -- negative for a sale
        price REAL NOT NULL,              -- per share, in `currency`
        fee REAL NOT NULL DEFAULT 0,
        currency TEXT NOT NULL,
        note TEXT NOT NULL DEFAULT ''
    );
    CREATE INDEX trades_ticker ON trades (ticker, day);
    CREATE TABLE theses (
        id INTEGER PRIMARY KEY,
        ticker TEXT NOT NULL,
        written_at INTEGER NOT NULL,
        price REAL,                       -- when it was written; NULL if unknown
        currency TEXT,
        thesis TEXT NOT NULL,
        catalyst TEXT NOT NULL DEFAULT '',
        catalyst_day TEXT,
        wrong_if TEXT NOT NULL DEFAULT '',
        outcome TEXT,
        closed_at INTEGER,
        closed_price REAL
    );
    CREATE INDEX theses_ticker ON theses (ticker, written_at);",
];

/// Brings the file up to date. A file from a newer Rominals is left alone.
fn migrate(db: &mut Connection) -> rusqlite::Result<i64> {
    // Immediate, so that two copies starting together can't both run a step.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let found: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    for (index, step) in STEPS.iter().enumerate().skip(found.max(0) as usize) {
        tx.execute_batch(step)?;
        tx.pragma_update(None, "user_version", index as i64 + 1)?;
    }
    tx.commit()?;
    Ok(found.max(STEPS.len() as i64))
}

/// Lets one program read while the other writes. SQLite doesn't wait for a lock
/// while it changes this on a new file, so waiting is done here.
fn use_wal(db: &Connection) -> rusqlite::Result<()> {
    let mut tries = 0;
    loop {
        match db.pragma_update(None, "journal_mode", "WAL") {
            Err(err)
                if tries < 100
                    && err.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy) =>
            {
                tries += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            result => return result,
        }
    }
}

/// Opens the file, and makes its folder first if needed. The caller adds its
/// tables.
pub(crate) fn connect(path: &Path) -> rusqlite::Result<Connection> {
    if let Some(parent) = path.parent() {
        // Opening the file reports the error if this fails.
        let _ = std::fs::create_dir_all(parent);
    }
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(10))?;
    use_wal(&db)?;
    Ok(db)
}

/// `connect`, with the versioned tables up to date.
pub(crate) fn open(path: &Path) -> rusqlite::Result<Connection> {
    let mut db = connect(path)?;
    migrate(&mut db)?;
    Ok(db)
}

pub(crate) fn open_default() -> rusqlite::Result<Connection> {
    open(&state_dir().join("news.db"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tables of the release before versioning, with a row in each.
    const OLD: &str = "
        CREATE TABLE articles (id INTEGER PRIMARY KEY, title TEXT);
        CREATE TABLE urls (url TEXT PRIMARY KEY, article INTEGER);
        CREATE TABLE feeds (url TEXT PRIMARY KEY, next_poll_at INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE analyst_ratings (id INTEGER PRIMARY KEY, symbol TEXT);
        CREATE TABLE analyst_calls (at INTEGER NOT NULL);
        CREATE TABLE fmp_calls (at INTEGER NOT NULL);
        CREATE TABLE fmp_cache (key TEXT PRIMARY KEY, body TEXT);
        CREATE TABLE ninjas_calls (at INTEGER NOT NULL);
        CREATE TABLE move_triggers (ticker TEXT, day TEXT, kind TEXT, level INTEGER);
        CREATE TABLE moves (id INTEGER PRIMARY KEY, ticker TEXT, data TEXT);
        INSERT INTO articles VALUES (1, 'kept');
        INSERT INTO urls VALUES ('u', 1);
        INSERT INTO feeds (url) VALUES ('f');
        INSERT INTO analyst_ratings VALUES (1, 'AAPL');
        INSERT INTO analyst_calls VALUES (5);
        INSERT INTO fmp_calls VALUES (6);
        INSERT INTO fmp_cache VALUES ('k', 'b');
        INSERT INTO ninjas_calls VALUES (7);
        INSERT INTO move_triggers VALUES ('AAPL', '2026-12-24', 'day', 1);
        INSERT INTO moves VALUES (1, 'AAPL', '{}');";
    const OLD_TABLES: [&str; 10] = [
        "articles",
        "urls",
        "feeds",
        "analyst_ratings",
        "analyst_calls",
        "fmp_calls",
        "fmp_cache",
        "ninjas_calls",
        "move_triggers",
        "moves",
    ];

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rominals-db-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("news.db")
    }

    fn version(db: &Connection) -> i64 {
        db.query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn an_old_database_keeps_every_row_and_gains_the_new_tables() {
        let path = temp("old");
        Connection::open(&path).unwrap().execute_batch(OLD).unwrap();
        let shape = |db: &Connection| -> Vec<String> {
            OLD_TABLES
                .iter()
                .map(|table| {
                    db.query_row(
                        "SELECT sql FROM sqlite_master WHERE name = ?1",
                        [table],
                        |row| row.get(0),
                    )
                    .unwrap()
                })
                .collect()
        };
        let before = shape(&Connection::open(&path).unwrap());
        for _ in 0..2 {
            let db = open(&path).unwrap();
            assert_eq!(version(&db), STEPS.len() as i64);
            assert_eq!(shape(&db), before);
            for table in OLD_TABLES {
                let rows: i64 = db
                    .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                        row.get(0)
                    })
                    .unwrap();
                assert_eq!(rows, 1, "{table}");
            }
            db.execute_batch("SELECT id, fee FROM trades; SELECT id, wrong_if FROM theses;")
                .unwrap();
        }
    }

    #[test]
    fn the_real_older_tables_open_before_and_after_a_migration() {
        use crate::api::news_store::NewsStore;
        for new_first in [false, true] {
            let path = temp(if new_first { "new-first" } else { "old-first" });
            if new_first {
                open(&path).unwrap();
            }
            NewsStore::open(&path).unwrap();
            assert_eq!(version(&open(&path).unwrap()), STEPS.len() as i64);
            NewsStore::open(&path).unwrap();
        }
    }

    #[test]
    fn a_file_from_a_newer_version_is_left_alone() {
        let path = temp("newer");
        let db = Connection::open(&path).unwrap();
        db.pragma_update(None, "user_version", 99).unwrap();
        drop(db);
        let db = open(&path).unwrap();
        assert_eq!(version(&db), 99);
        assert!(db.prepare("SELECT * FROM trades").is_err());
    }

    #[test]
    fn two_copies_starting_together_migrate_once() {
        let path = temp("race");
        let threads: Vec<_> = (0..12)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || open(&path).map(|db| version(&db)))
            })
            .collect();
        for thread in threads {
            assert_eq!(thread.join().unwrap().unwrap(), STEPS.len() as i64);
        }
    }
}
