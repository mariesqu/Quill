#![allow(dead_code)] // Some query helpers are only reached from the History tab UI path
use anyhow::{Context, Result};
use dirs::home_dir;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

fn db_path() -> PathBuf {
    home_dir()
        .unwrap_or_default()
        .join(".quill")
        .join("history.db")
}

/// How long a statement waits for another process holding the write lock.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The history database, reached through one connection that is opened on first
/// use and then kept.
///
/// The public functions below all go through [`store`]. Tests build their own
/// `Store` on a temporary path so they never touch the real `~/.quill`.
struct Store {
    path: PathBuf,
    usable: &'static AtomicBool,
    /// Callers run on tokio's blocking pool, so they queue here. `None` until
    /// the first call and after a failure that made the connection suspect.
    conn: Mutex<Option<Connection>>,
}

/// The process-wide store on `~/.quill/history.db`.
fn store() -> &'static Store {
    static STORE: OnceLock<Store> = OnceLock::new();
    STORE.get_or_init(|| Store::new(db_path(), &HISTORY_USABLE))
}

/// Tracks whether `init_db` has succeeded. `false` short-circuits every
/// history call so we don't repeatedly hammer a dead filesystem / locked
/// file. Set to false by `main.rs` on `init_db` failure.
pub static HISTORY_USABLE: AtomicBool = AtomicBool::new(true);

pub fn init_db() -> Result<()> {
    store().init()
}

pub fn save_entry(
    original: &str,
    output: &str,
    mode: &str,
    language: &str,
    app_hint: &str,
    persona_tone: &str,
    max_entries: usize,
) -> Result<i64> {
    store().save_entry(
        original,
        output,
        mode,
        language,
        app_hint,
        persona_tone,
        max_entries,
    )
}

pub fn get_entry(id: i64) -> Result<HistoryEntry> {
    store().get_entry(id)
}

pub fn save_tutor_explanation(entry_id: i64, explanation: &str) -> Result<()> {
    store().save_tutor_explanation(entry_id, explanation)
}

pub fn get_recent(limit: usize) -> Result<Vec<HistoryEntry>> {
    store().get_recent(limit)
}

pub fn get_by_id(id: i64) -> Result<Option<HistoryEntry>> {
    store().get_by_id(id)
}

pub fn get_all_entries() -> Result<Vec<HistoryEntry>> {
    store().get_all_entries()
}

pub fn toggle_favorite(entry_id: i64) -> Result<bool> {
    store().toggle_favorite(entry_id)
}

pub fn get_stats(days: usize) -> Result<HistoryStats> {
    store().get_stats(days)
}

pub fn save_lesson(period: &str, lesson_md: &str, language: &str) -> Result<()> {
    store().save_lesson(period, lesson_md, language)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: i64,
    pub timestamp: String,
    pub app_hint: Option<String>,
    pub mode: Option<String>,
    pub language: Option<String>,
    pub persona_tone: Option<String>,
    pub original_text: String,
    pub output_text: String,
    pub word_count_before: Option<i64>,
    pub word_count_after: Option<i64>,
    pub tutor_explanation: Option<String>,
    pub favorited: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct HistoryStats {
    pub count: usize,
    pub days: usize,
    pub mode_counts: std::collections::HashMap<String, usize>,
    pub lang_counts: std::collections::HashMap<String, usize>,
    pub avg_reduction: f64,
    pub top_mode: Option<String>,
    pub top_language: Option<String>,
    pub sample_originals: Vec<String>,
    pub sample_outputs: Vec<String>,
}

impl Store {
    fn new(path: PathBuf, usable: &'static AtomicBool) -> Self {
        Self {
            path,
            usable,
            conn: Mutex::new(None),
        }
    }

    fn connect(&self) -> Result<Connection> {
        std::fs::create_dir_all(self.path.parent().unwrap())?;
        let conn = Connection::open(&self.path).context("opening history.db")?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        // `foreign_keys` is connection-scoped and defaults to OFF in SQLite.
        conn.execute_batch("PRAGMA foreign_keys=ON;")?;
        Ok(conn)
    }

    /// Skip the fsync on every commit when the database is in WAL mode.
    ///
    /// Trade-off: a power cut or OS crash can lose the entries saved since the
    /// last checkpoint. The database itself stays consistent, and a crash of
    /// Quill alone loses nothing. That is acceptable for a history of texts the
    /// user already has. Without WAL (some network filesystems refuse it)
    /// NORMAL could corrupt the file, so the default FULL stays.
    fn relax_sync_under_wal(conn: &Connection) -> Result<()> {
        let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
        if mode.eq_ignore_ascii_case("wal") {
            conn.execute_batch("PRAGMA synchronous=NORMAL;")?;
        }
        Ok(())
    }

    /// Run `op` on the shared connection.
    fn with<T>(&self, op: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        // Short-circuit if init_db previously failed. Without this, every call
        // site (save_entry, get_recent, toggle_favorite, …) opens, fails,
        // and spams the log. HISTORY_USABLE is set to false by `main.rs` on
        // `init_db` failure.
        if !self.usable.load(Ordering::Acquire) {
            return Err(anyhow::anyhow!(
                "history unavailable: init_db failed earlier in this session"
            ));
        }
        let mut slot = self.conn.lock().unwrap_or_else(PoisonError::into_inner);
        // Taken out while in use: if `op` panics, the connection is closed,
        // which rolls back whatever it had started.
        let mut conn = match slot.take() {
            Some(conn) => conn,
            None => {
                let conn = self.connect()?;
                Self::relax_sync_under_wal(&conn)?;
                conn
            }
        };
        let result = op(&mut conn);
        // Keep the connection unless SQLite itself failed (the file may be gone
        // or damaged) or `op` left a transaction open. Dropping it rolls back,
        // and the next call starts from a fresh one.
        let sqlite_failed = matches!(
            result.as_ref().map_err(|e| e.downcast_ref()),
            Err(Some(rusqlite::Error::SqliteFailure(..)))
        );
        if conn.is_autocommit() && !sqlite_failed {
            *slot = Some(conn);
        }
        result
    }

    fn init(&self) -> Result<()> {
        // Open directly — we can't go through `with()` here because that
        // short-circuits on !HISTORY_USABLE, and init_db is the thing that
        // decides usability in the first place.
        let conn = self.connect()?;
        // Set WAL here (once) — it's persistent in the file header.
        conn.execute_batch("PRAGMA journal_mode=WAL;")?;
        Self::relax_sync_under_wal(&conn)?;
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS history (
                id                INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp         DATETIME DEFAULT CURRENT_TIMESTAMP,
                app_hint          TEXT,
                mode              TEXT,
                language          TEXT,
                persona_tone      TEXT,
                original_text     TEXT NOT NULL,
                output_text       TEXT NOT NULL,
                word_count_before INTEGER,
                word_count_after  INTEGER,
                tutor_explanation TEXT,
                favorited         INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_history_ts   ON history(timestamp);
            CREATE INDEX IF NOT EXISTS idx_history_mode ON history(mode);
            CREATE INDEX IF NOT EXISTS idx_history_lang ON history(language);
            CREATE INDEX IF NOT EXISTS idx_history_fav  ON history(favorited);

            CREATE TABLE IF NOT EXISTS tutor_lessons (
                id         INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                period     TEXT NOT NULL,
                language   TEXT,
                lesson_md  TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_lessons_period ON tutor_lessons(period, created_at);
        ",
        )?;
        // The `favorited` column is already created by `CREATE TABLE IF NOT
        // EXISTS history` above, so the old `ALTER TABLE ... ADD COLUMN
        // favorited` migration was a guaranteed failure on every fresh DB (it
        // always logged "duplicate column"). The true pre-column-era databases
        // this targeted never existed in the wild.
        *self.conn.lock().unwrap_or_else(PoisonError::into_inner) = Some(conn);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn save_entry(
        &self,
        original: &str,
        output: &str,
        mode: &str,
        language: &str,
        app_hint: &str,
        persona_tone: &str,
        max_entries: usize,
    ) -> Result<i64> {
        self.with(|conn| {
            let wc_before = original.split_whitespace().count() as i64;
            let wc_after = output.split_whitespace().count() as i64;

            // Insert + prune MUST be atomic. Previously they were two separate
            // statements outside any transaction, which meant a crash between the
            // INSERT and the prune DELETE could leave us past `max_entries` until
            // the next save pushed us back in range. Worse, a concurrent reader
            // could observe a transient state with N+1 rows. `rusqlite::transaction`
            // wraps both statements in a BEGIN/COMMIT so either both happen or
            // neither does.
            let tx = conn.transaction()?;
            tx.execute(
                "INSERT INTO history
                 (app_hint, mode, language, persona_tone, original_text, output_text, word_count_before, word_count_after)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![app_hint, mode, language, persona_tone, original, output, wc_before, wc_after],
            )?;
            let id = tx.last_insert_rowid();

            // Enforce `max_entries` cap — delete the oldest rows that exceed the limit.
            // This walks the whole timestamp index on every insert. Measured at
            // 10,000 rows that is about 40 µs, too little to justify a more
            // complicated query.
            if max_entries > 0 {
                tx.execute(
                    "DELETE FROM history WHERE id IN (
                        SELECT id FROM history
                        ORDER BY timestamp DESC, id DESC
                        LIMIT -1 OFFSET ?1
                    )",
                    params![max_entries as i64],
                )?;
            }

            tx.commit()?;
            Ok(id)
        })
    }

    fn get_entry(&self, id: i64) -> Result<HistoryEntry> {
        self.with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, timestamp, app_hint, mode, language, persona_tone,
                        original_text, output_text, word_count_before, word_count_after,
                        tutor_explanation, favorited
                 FROM history WHERE id = ?1",
            )?;
            let entry = stmt.query_row(params![id], |row| {
                Ok(HistoryEntry {
                    id: row.get(0)?,
                    timestamp: row.get(1)?,
                    app_hint: row.get(2)?,
                    mode: row.get(3)?,
                    language: row.get(4)?,
                    persona_tone: row.get(5)?,
                    original_text: row.get(6)?,
                    output_text: row.get(7)?,
                    word_count_before: row.get(8)?,
                    word_count_after: row.get(9)?,
                    tutor_explanation: row.get(10)?,
                    favorited: row.get::<_, i64>(11)? != 0,
                })
            })?;
            Ok(entry)
        })
    }

    fn save_tutor_explanation(&self, entry_id: i64, explanation: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE history SET tutor_explanation = ?1 WHERE id = ?2",
                params![explanation, entry_id],
            )?;
            Ok(())
        })
    }

    fn get_recent(&self, limit: usize) -> Result<Vec<HistoryEntry>> {
        self.with(|conn| {
            let mut stmt =
                conn.prepare("SELECT * FROM history ORDER BY timestamp DESC, id DESC LIMIT ?1")?;
            let mapped = stmt.query_map(params![limit as i64], row_to_entry)?;
            let mut out = Vec::new();
            for row in mapped {
                out.push(row?);
            }
            Ok(out)
        })
    }

    fn get_by_id(&self, id: i64) -> Result<Option<HistoryEntry>> {
        self.with(|conn| {
            let result = conn.query_row(
                "SELECT * FROM history WHERE id = ?1",
                params![id],
                row_to_entry,
            );
            match result {
                Ok(entry) => Ok(Some(entry)),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(e.into()),
            }
        })
    }

    fn get_all_entries(&self) -> Result<Vec<HistoryEntry>> {
        self.with(|conn| {
            let mut stmt =
                conn.prepare("SELECT * FROM history ORDER BY timestamp DESC, id DESC")?;
            let rows = stmt
                .query_map([], row_to_entry)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    fn toggle_favorite(&self, entry_id: i64) -> Result<bool> {
        self.with(|conn| {
            let mut stmt = conn.prepare(
                "UPDATE history SET favorited = (favorited = 0) WHERE id = ?1 RETURNING favorited",
            )?;
            let mut rows = stmt.query(params![entry_id])?;
            let favorited = rows
                .next()?
                .ok_or(rusqlite::Error::QueryReturnedNoRows)?
                .get(0)?;
            // Step to the end: the update commits there, and only then is a
            // commit error reported.
            rows.next()?;
            Ok(favorited)
        })
    }

    fn get_stats(&self, days: usize) -> Result<HistoryStats> {
        self.with(|conn| {
            let since = format!("-{days} days");
            let mut stmt = conn.prepare(
                "SELECT mode, language, word_count_before, word_count_after, original_text, output_text
                 FROM history WHERE timestamp >= datetime('now', ?1)
                 ORDER BY timestamp DESC, id DESC",
            )?;
            let rows: Vec<(String, String, i64, i64, String, String)> = stmt
                .query_map(params![since], |r| {
                    Ok((
                        r.get::<_, String>(0).unwrap_or_default(),
                        r.get::<_, String>(1).unwrap_or_default(),
                        r.get::<_, i64>(2).unwrap_or(0),
                        r.get::<_, i64>(3).unwrap_or(0),
                        r.get::<_, String>(4).unwrap_or_default(),
                        r.get::<_, String>(5).unwrap_or_default(),
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            let mut mode_counts: std::collections::HashMap<String, usize> = Default::default();
            let mut lang_counts: std::collections::HashMap<String, usize> = Default::default();
            let (mut total_before, mut total_after) = (0i64, 0i64);
            let mut sample_originals = vec![];
            let mut sample_outputs = vec![];

            for (i, (mode, lang, wc_b, wc_a, orig, out)) in rows.iter().enumerate() {
                // Skip empty-string keys — they represent rows with no recorded
                // mode/language (legacy / import artefacts). Including them
                // poisons the "top mode" / "top language" picks with a nameless
                // bucket that can't be displayed meaningfully.
                if !mode.is_empty() {
                    *mode_counts.entry(mode.clone()).or_default() += 1;
                }
                if !lang.is_empty() {
                    *lang_counts.entry(lang.clone()).or_default() += 1;
                }
                total_before += wc_b;
                total_after += wc_a;
                if i < 5 {
                    sample_originals.push(orig.chars().take(200).collect());
                    sample_outputs.push(out.chars().take(200).collect());
                }
            }

            // Deterministic tie-breaking: `max_by_key` on a HashMap is order-
            // dependent when two keys tie, so the same data can produce different
            // "top" picks across runs. Break ties by preferring the lexicographi-
            // cally-smaller key (the `b.0.cmp(a.0)` arm flips the usual ordering
            // because `max_by` keeps the rightmost element on equal ordering).
            let top_mode = mode_counts
                .iter()
                .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
                .map(|(k, _)| k.clone());
            let top_language = lang_counts
                .iter()
                .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
                .map(|(k, _)| k.clone());
            let avg_reduction = if total_before > 0 {
                1.0 - (total_after as f64 / total_before as f64)
            } else {
                0.0
            };

            Ok(HistoryStats {
                count: rows.len(),
                days,
                mode_counts,
                lang_counts,
                avg_reduction,
                top_mode,
                top_language,
                sample_originals,
                sample_outputs,
            })
        })
    }

    fn save_lesson(&self, period: &str, lesson_md: &str, language: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "INSERT INTO tutor_lessons (period, language, lesson_md) VALUES (?1,?2,?3)",
                params![period, language, lesson_md],
            )?;
            Ok(())
        })
    }
}

fn row_to_entry(r: &rusqlite::Row) -> rusqlite::Result<HistoryEntry> {
    Ok(HistoryEntry {
        id: r.get("id")?,
        timestamp: r.get("timestamp")?,
        app_hint: r.get("app_hint")?,
        mode: r.get("mode")?,
        language: r.get("language")?,
        persona_tone: r.get("persona_tone")?,
        original_text: r.get("original_text")?,
        output_text: r.get("output_text")?,
        word_count_before: r.get("word_count_before")?,
        word_count_after: r.get("word_count_after")?,
        tutor_explanation: r.get("tutor_explanation")?,
        favorited: r.get::<_, i64>("favorited").map(|v| v == 1)?,
    })
}

/// A fresh temporary directory, removed on drop.
#[cfg(test)]
pub(crate) struct TestDir(pub(crate) PathBuf);

#[cfg(test)]
impl TestDir {
    pub(crate) fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("quill-{}-{nanos}-{n}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

#[cfg(test)]
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static USABLE: AtomicBool = AtomicBool::new(true);

    fn new_store(dir: &TestDir) -> Store {
        let store = Store::new(dir.0.join("history.db"), &USABLE);
        store.init().unwrap();
        store
    }

    fn save(store: &Store, text: &str) -> i64 {
        store
            .save_entry(text, "out", "rewrite", "en", "app", "natural", 0)
            .unwrap()
    }

    fn ids(entries: Vec<HistoryEntry>) -> Vec<i64> {
        entries.into_iter().map(|e| e.id).collect()
    }

    fn exec(store: &Store, sql: &str) {
        store.with(|c| Ok(c.execute_batch(sql)?)).unwrap();
    }

    // ── connection ──────────────────────────────────────────────────────────

    #[test]
    fn calls_share_one_connection() {
        let dir = TestDir::new();
        let store = new_store(&dir);
        // Temporary tables exist only on the connection that created them.
        exec(&store, "CREATE TEMP TABLE probe (x)");
        save(&store, "a");
        store
            .with(|c| Ok(c.execute("INSERT INTO probe VALUES (1)", [])?))
            .expect("the next call must run on the same connection");
    }

    #[test]
    fn connection_settings() {
        let dir = TestDir::new();
        let store = new_store(&dir);
        let pragma = |name: &str| -> String {
            store
                .with(|c| {
                    Ok(c.query_row(&format!("PRAGMA {name}"), [], |r| {
                        r.get::<_, rusqlite::types::Value>(0)
                    })?)
                })
                .map(|v| format!("{v:?}"))
                .unwrap()
        };
        assert_eq!(pragma("journal_mode"), "Text(\"wal\")");
        assert_eq!(pragma("synchronous"), "Integer(1)", "1 = NORMAL");
        assert_eq!(pragma("busy_timeout"), "Integer(5000)");
        assert_eq!(pragma("foreign_keys"), "Integer(1)");
    }

    #[test]
    fn synchronous_stays_full_without_wal() {
        let dir = TestDir::new();
        let store = new_store(&dir);
        exec(&store, "PRAGMA journal_mode=DELETE");
        drop(store);
        let store = Store::new(dir.0.join("history.db"), &USABLE);
        let sync: i64 = store
            .with(|c| Ok(c.query_row("PRAGMA synchronous", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(sync, 2, "NORMAL can corrupt a rollback-journal database");
    }

    #[test]
    fn unusable_history_fails_without_touching_the_disk() {
        static OFF: AtomicBool = AtomicBool::new(false);
        let dir = TestDir::new();
        let store = Store::new(dir.0.join("sub").join("history.db"), &OFF);
        assert_eq!(
            store.get_recent(1).unwrap_err().to_string(),
            "history unavailable: init_db failed earlier in this session"
        );
        assert!(!dir.0.join("sub").exists());
    }

    #[test]
    fn failed_save_rolls_back_and_the_next_call_works() {
        let dir = TestDir::new();
        let store = new_store(&dir);
        let first = save(&store, "a");
        // Fails in the prune step, after the INSERT.
        exec(
            &store,
            "CREATE TRIGGER no_prune BEFORE DELETE ON history
             BEGIN SELECT RAISE(ABORT, 'no prune'); END",
        );
        assert!(store.save_entry("b", "", "", "", "", "", 1).is_err());
        assert_eq!(ids(store.get_all_entries().unwrap()), [first]);
        exec(&store, "DROP TRIGGER no_prune");
        let third = store.save_entry("c", "", "", "", "", "", 1).unwrap();
        assert_eq!(ids(store.get_all_entries().unwrap()), [third]);
    }

    #[test]
    fn a_transaction_left_open_is_rolled_back() {
        let dir = TestDir::new();
        let store = new_store(&dir);
        let first = save(&store, "a");
        let failed: Result<()> = store.with(|c| {
            c.execute_batch("BEGIN; DELETE FROM history;")?;
            anyhow::bail!("stopped half way")
        });
        assert!(failed.is_err());
        assert_eq!(ids(store.get_all_entries().unwrap()), [first]);
        store.save_entry("b", "", "", "", "", "", 0).unwrap();
    }

    #[test]
    fn concurrent_saves_all_land() {
        let dir = TestDir::new();
        let store = new_store(&dir);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for _ in 0..10 {
                        save(&store, "x");
                    }
                });
            }
        });
        assert_eq!(store.get_all_entries().unwrap().len(), 80);
    }

    // ── order ───────────────────────────────────────────────────────────────

    #[test]
    fn same_second_entries_are_newest_first() {
        let dir = TestDir::new();
        let store = new_store(&dir);
        let mut expected: Vec<i64> = (0..8).map(|i| save(&store, &format!("t{i}"))).collect();
        expected.reverse();
        exec(&store, "UPDATE history SET timestamp = datetime('now')");

        assert_eq!(ids(store.get_recent(3).unwrap()), expected[..3]);
        assert_eq!(ids(store.get_all_entries().unwrap()), expected);
        assert_eq!(
            store.get_stats(7).unwrap().sample_originals,
            ["t7", "t6", "t5", "t4", "t3"]
        );
    }

    #[test]
    fn same_second_order_does_not_depend_on_the_index() {
        let dir = TestDir::new();
        let store = new_store(&dir);
        let mut expected: Vec<i64> = (0..8).map(|i| save(&store, &format!("t{i}"))).collect();
        expected.reverse();
        // With the index SQLite happens to walk equal timestamps by id. Without
        // it only the ORDER BY clause decides.
        exec(
            &store,
            "UPDATE history SET timestamp = datetime('now'); DROP INDEX idx_history_ts",
        );
        let recent = ids(store.get_recent(3).unwrap());
        let all = ids(store.get_all_entries().unwrap());
        assert_eq!((&recent[..], all), (&expected[..3], expected.clone()));
    }

    #[test]
    fn timestamp_still_wins_over_id() {
        let dir = TestDir::new();
        let store = new_store(&dir);
        let (a, b) = (save(&store, "a"), save(&store, "b"));
        exec(
            &store,
            "UPDATE history SET timestamp = datetime('now', '-1 day') WHERE original_text = 'b'",
        );
        assert_eq!(ids(store.get_recent(10).unwrap()), [a, b]);
        assert_eq!(ids(store.get_all_entries().unwrap()), [a, b]);
        assert_eq!(store.get_stats(7).unwrap().sample_originals, ["a", "b"]);
    }

    #[test]
    fn save_keeps_only_the_newest_max_entries() {
        let dir = TestDir::new();
        let store = new_store(&dir);
        let all: Vec<i64> = (0..5)
            .map(|_| store.save_entry("x", "", "", "", "", "", 3).unwrap())
            .collect();
        assert_eq!(
            ids(store.get_all_entries().unwrap()),
            [all[4], all[3], all[2]]
        );
    }

    // ── favourites ──────────────────────────────────────────────────────────

    #[test]
    fn toggle_favorite_flips_one_entry_and_rejects_a_missing_id() {
        let dir = TestDir::new();
        let store = new_store(&dir);
        let (a, b) = (save(&store, "a"), save(&store, "b"));
        assert!(store.toggle_favorite(a).unwrap());
        assert!(store.get_entry(a).unwrap().favorited);
        assert!(!store.get_entry(b).unwrap().favorited);
        assert!(!store.toggle_favorite(a).unwrap());
        assert!(!store.get_entry(a).unwrap().favorited);

        assert_eq!(
            store.toggle_favorite(999).unwrap_err().to_string(),
            "Query returned no rows"
        );
        assert_eq!(store.get_all_entries().unwrap().len(), 2);
    }

    #[test]
    fn toggle_favorite_loses_no_update_between_processes() {
        const TOGGLES: usize = 300;
        let dir = TestDir::new();
        let store = new_store(&dir);
        let id = save(&store, "a");
        // Separate stores have separate connections, like two processes.
        let run = || {
            let store = Store::new(dir.0.join("history.db"), &USABLE);
            (0..TOGGLES)
                .filter(|_| store.toggle_favorite(id).unwrap())
                .count()
        };
        let turned_on = std::thread::scope(|s| {
            let (x, y) = (s.spawn(run), s.spawn(run));
            x.join().unwrap() + y.join().unwrap()
        });
        // Every toggle must see the one before it, so exactly half turn it on.
        assert_eq!(turned_on, TOGGLES);
        assert!(!store.get_entry(id).unwrap().favorited);
    }

    // ── existing databases ──────────────────────────────────────────────────

    #[test]
    fn opens_a_database_written_by_an_earlier_version() {
        let dir = TestDir::new();
        let path = dir.0.join("history.db");
        // Schema and pragmas copied from the release before the shared
        // connection. Keep this text frozen.
        let old = Connection::open(&path).unwrap();
        old.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE history (
                id                INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp         DATETIME DEFAULT CURRENT_TIMESTAMP,
                app_hint          TEXT,
                mode              TEXT,
                language          TEXT,
                persona_tone      TEXT,
                original_text     TEXT NOT NULL,
                output_text       TEXT NOT NULL,
                word_count_before INTEGER,
                word_count_after  INTEGER,
                tutor_explanation TEXT,
                favorited         INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX idx_history_ts   ON history(timestamp);
             CREATE INDEX idx_history_mode ON history(mode);
             CREATE INDEX idx_history_lang ON history(language);
             CREATE INDEX idx_history_fav  ON history(favorited);
             CREATE TABLE tutor_lessons (
                id         INTEGER PRIMARY KEY AUTOINCREMENT,
                created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
                period     TEXT NOT NULL,
                language   TEXT,
                lesson_md  TEXT NOT NULL
             );
             CREATE INDEX idx_lessons_period ON tutor_lessons(period, created_at);
             INSERT INTO history VALUES
                (3, '2024-01-02 03:04:05', 'Mail', 'rewrite', 'en', 'witty', 'été', 'summer', 1, 2, 'why', 1),
                (7, '2024-01-02 03:04:05', NULL, NULL, NULL, NULL, 'b', 'c', NULL, NULL, NULL, 0);
             INSERT INTO tutor_lessons (period, language, lesson_md) VALUES ('week', 'fr', '# L');",
        )
        .unwrap();
        let schema = |c: &Connection| -> Vec<String> {
            c.prepare("SELECT name || coalesce(sql, '') FROM sqlite_master ORDER BY name")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let before = schema(&old);
        drop(old);

        let store = new_store(&dir);
        assert_eq!(store.with(|c| Ok(schema(c))).unwrap(), before);
        assert_eq!(ids(store.get_all_entries().unwrap()), [7, 3]);
        let e = store.get_by_id(3).unwrap().unwrap();
        assert_eq!(
            format!("{e:?}"),
            "HistoryEntry { id: 3, timestamp: \"2024-01-02 03:04:05\", app_hint: Some(\"Mail\"), \
             mode: Some(\"rewrite\"), language: Some(\"en\"), persona_tone: Some(\"witty\"), \
             original_text: \"été\", output_text: \"summer\", word_count_before: Some(1), \
             word_count_after: Some(2), tutor_explanation: Some(\"why\"), favorited: true }"
        );
        assert!(store.get_by_id(4).unwrap().is_none());

        assert_eq!(save(&store, "new"), 8);
        store.save_tutor_explanation(8, "because").unwrap();
        store.save_lesson("day", "# M", "en").unwrap();
        assert_eq!(
            store.get_entry(8).unwrap().tutor_explanation.as_deref(),
            Some("because")
        );
        let lessons: i64 = store
            .with(|c| Ok(c.query_row("SELECT count(*) FROM tutor_lessons", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(lessons, 2);
    }
}
