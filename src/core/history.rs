#![allow(dead_code)] // Some query helpers are only reached from the History tab UI path
use anyhow::{Context, Result};
use dirs::home_dir;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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

/// How many entries a search looks at before it lets others use the connection.
/// That takes well under a millisecond with usual texts.
const SEARCH_BATCH: usize = 64;

/// Creates what is missing and leaves the rest alone.
const SCHEMA: &str = "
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
";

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
    /// Callers that wait for `conn`.
    waiting: AtomicUsize,
    /// Takes other users' access to a file away. Replaced in tests.
    restrict: fn(&Path) -> io::Result<()>,
}

/// The process-wide store on `~/.quill/history.db`.
#[cfg(not(test))]
fn store() -> &'static Store {
    static STORE: OnceLock<Store> = OnceLock::new();
    STORE.get_or_init(|| Store::new(db_path(), &HISTORY_USABLE))
}
#[cfg(test)]
use test_store::store;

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

/// The newest entries whose text contains `query`, after the page that ended at
/// `after`. An empty query finds all of them. `wanted` is asked for every entry
/// looked at: once it says no, the search ends early.
pub fn search(
    query: &str,
    after: Option<&Cursor>,
    limit: usize,
    wanted: &dyn Fn() -> bool,
) -> Result<HistoryPage> {
    store().search(query, after, limit, wanted)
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

/// What a list shows of an entry.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryRow {
    pub id: i64,
    /// In local time and in words: "Today, 14:32".
    pub when: String,
    pub mode: String,
    pub language: String,
    /// The beginning of the result, on one line.
    pub preview: String,
    pub favorited: bool,
}

/// The last entry of a page.
#[derive(Debug, Clone, PartialEq)]
pub struct Cursor {
    timestamp: String,
    id: i64,
}

#[derive(Debug, Clone, Default)]
pub struct HistoryPage {
    pub rows: Vec<HistoryRow>,
    /// Where the next page starts, if there is one.
    pub next: Option<Cursor>,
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
            waiting: AtomicUsize::new(0),
            restrict: make_private,
        }
    }

    /// Open the database, creating the file and the tables if needed.
    fn open(&self) -> Result<Connection> {
        std::fs::create_dir_all(self.path.parent().unwrap())?;
        create_private(&self.path);
        let conn = Connection::open(&self.path).context("opening history.db")?;
        // Before the first statement: SQLite creates `-wal` and `-shm` there,
        // with the permissions of the database.
        self.restrict_files();
        conn.busy_timeout(BUSY_TIMEOUT)?;
        // `foreign_keys` is connection-scoped and defaults to OFF in SQLite.
        // WAL is stored in the file, so setting it again does nothing.
        conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;")?;
        conn.execute_batch(SCHEMA)?;
        Ok(conn)
    }

    /// Make the database readable by its owner only, together with the two
    /// files SQLite keeps next to it. History works without this, so a failure
    /// is only logged.
    fn restrict_files(&self) {
        // SQLite puts the other files next to the real one if this is a link.
        let path = self.path.canonicalize();
        let path = path.as_ref().unwrap_or(&self.path);
        for suffix in ["", "-wal", "-shm"] {
            let mut file = path.as_os_str().to_owned();
            file.push(suffix);
            let file = PathBuf::from(file);
            match (self.restrict)(&file) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => tracing::warn!(
                    "history: other users may be able to read {}: {e}",
                    file.display()
                ),
                _ => {}
            }
        }
    }

    /// Let go of a connection whose file is no longer at `self.path`.
    ///
    /// SQLite then leaves `-wal` and `-shm` behind, and would later apply that
    /// `-wal` to whatever file is at the path, damaging it. So first move its
    /// content into the old file, which may still exist under another name, and
    /// empty it. An empty `-wal` and a leftover `-shm` are harmless. Files that
    /// came with a replacement are not the ones this connection has open and
    /// stay as they are.
    ///
    /// Gives the connection back if the `-wal` is still in use.
    fn retire(&self, conn: Connection) -> std::result::Result<(), Connection> {
        let blocked = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0));
        // Without a database at the path, SQLite deletes the `-wal` itself.
        if matches!(blocked, Ok(false)) || !self.path.exists() {
            return Ok(());
        }
        tracing::warn!(?blocked, "history: the old -wal file could not be emptied");
        Err(conn)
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
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let mut slot = self.conn.lock().unwrap_or_else(PoisonError::into_inner);
        self.waiting.fetch_sub(1, Ordering::SeqCst);
        // Taken out while in use: if `op` panics, the connection is closed,
        // which rolls back whatever it had started.
        let mut conn = match slot.take() {
            Some(conn) if !has_moved(&conn) => conn,
            Some(conn) => {
                tracing::info!("history: history.db was deleted or replaced, reconnecting");
                if let Err(conn) = self.retire(conn) {
                    *slot = Some(conn); // the next call tries again
                    anyhow::bail!("history.db was replaced while another program was using it");
                }
                self.open()?
            }
            None => self.open()?,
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

    /// Let everybody who waits for the connection have it first. A mutex does
    /// not: whoever has just let go of it usually gets it again.
    fn give_way(&self) {
        while self.waiting.load(Ordering::SeqCst) > 0 {
            std::thread::sleep(Duration::from_micros(50));
        }
    }

    fn init(&self) -> Result<()> {
        // Open directly — we can't go through `with()` here because that
        // short-circuits on !HISTORY_USABLE, and init_db is the thing that
        // decides usability in the first place.
        let conn = self.open()?;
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

    fn search(
        &self,
        query: &str,
        after: Option<&Cursor>,
        limit: usize,
        wanted: &dyn Fn() -> bool,
    ) -> Result<HistoryPage> {
        // Compared here and not with LIKE, which gives % and _ a meaning and
        // ignores the case of the letters A to Z only.
        let needle = match query.trim() {
            "" => String::new(),
            _ => query.to_lowercase(),
        };
        let contains = |text: &str| needle.is_empty() || text.to_lowercase().contains(&needle);
        let mut page = HistoryPage::default();
        // The last entry in the page, and the last one looked at.
        let mut last = None;
        let mut position = after.cloned();
        // An answer must not wait for a search through everything before it can
        // be saved, so the connection is given back after every batch.
        loop {
            let is_finished = self.with(|conn| {
                let mut local = conn.prepare_cached(
                    "SELECT strftime('%Y-%m-%d %H:%M', ?1, 'localtime'),
                            strftime('%w', ?1, 'localtime'),
                            date('now', 'localtime'), date('now', 'localtime', '-1 day')",
                )?;
                let mut stmt = conn.prepare_cached(
                    "SELECT id, timestamp, mode, language, favorited, output_text, original_text
                     FROM history
                     WHERE timestamp <= ?1 AND (timestamp < ?1 OR id < ?2)
                     ORDER BY timestamp DESC, id DESC",
                )?;
                let (timestamp, id) = match &position {
                    Some(cursor) => (cursor.timestamp.as_str(), cursor.id),
                    None => ("9999-12-31", 0),
                };
                let mut found = stmt.query(params![timestamp, id])?;
                for looked_at in 1.. {
                    let Some(row) = found.next()? else {
                        break;
                    };
                    if !wanted() {
                        break;
                    }
                    let text = |column| -> Result<_> {
                        let bytes = row.get_ref(column)?.as_bytes()?;
                        Ok(String::from_utf8_lossy(bytes))
                    };
                    let output = text(5)?;
                    let is_match = contains(&output) || contains(&text(6)?);
                    if is_match && page.rows.len() == limit {
                        page.next = last.take();
                        break;
                    }
                    let is_last = looked_at == SEARCH_BATCH;
                    if !is_match && !is_last {
                        continue;
                    }
                    let (id, timestamp): (i64, String) = (row.get(0)?, row.get(1)?);
                    if is_match {
                        let when = local.query_row(params![timestamp], |r| {
                            let part =
                                |i| r.get::<_, Option<String>>(i).map(Option::unwrap_or_default);
                            Ok(when(&part(0)?, &part(1)?, &part(2)?, &part(3)?))
                        })?;
                        page.rows.push(HistoryRow {
                            id,
                            when,
                            mode: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                            language: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                            preview: preview(&output),
                            favorited: row.get::<_, i64>(4)? != 0,
                        });
                    }
                    let here = Cursor { timestamp, id };
                    if is_last {
                        position = Some(here.clone());
                    }
                    if is_match {
                        last = Some(here);
                    }
                    if is_last {
                        return Ok(false);
                    }
                }
                Ok(true)
            })?;
            if is_finished {
                return Ok(page);
            }
            self.give_way();
        }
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

/// Whether the file `conn` has open is no longer the one at its path. This is
/// one `stat` call. Always false on Windows, which refuses to delete or replace
/// a file that SQLite has open.
fn has_moved(conn: &Connection) -> bool {
    use rusqlite::ffi;
    let mut moved: std::ffi::c_int = 0;
    // SAFETY: the handle belongs to `conn`, which outlives the call, and this
    // operation writes one int. A null name means the main database.
    let code = unsafe {
        ffi::sqlite3_file_control(
            conn.handle(),
            std::ptr::null(),
            ffi::SQLITE_FCNTL_HAS_MOVED,
            (&mut moved as *mut std::ffi::c_int).cast(),
        )
    };
    code == ffi::SQLITE_OK && moved != 0
}

/// Create an empty file at `path` that only its owner can read, for SQLite to
/// fill, unless there is a file already. SQLite would let everyone read it.
/// If this fails, opening the database reports why.
fn create_private(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path);
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Take the permissions of other users away from `path`, and only those.
///
/// It must not open the file: closing it again would release the locks that
/// SQLite holds on it in this process.
fn make_private(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(path)?.permissions();
        if permissions.mode() & 0o077 != 0 {
            permissions.set_mode(permissions.mode() & !0o077);
            std::fs::set_permissions(path, permissions)?;
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// The first words of `text`, enough for the two lines of a list row.
fn preview(text: &str) -> String {
    const CHARS: usize = 160;
    let mut out = String::new();
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        // A word can be a whole text, for example in Japanese.
        out.extend(word.chars().take(CHARS + 1));
        if let Some((end, _)) = out.char_indices().nth(CHARS) {
            out.truncate(end);
            out.push('…');
            break;
        }
    }
    out
}

/// A local time ("2026-03-09 16:12") in words, given its weekday (0 is Sunday)
/// and the dates of today and yesterday.
fn when(local: &str, weekday: &str, today: &str, yesterday: &str) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: &str = "January February March April May June July August \
                          September October November December";
    let Some((date, time)) = local.split_once(' ') else {
        return String::new();
    };
    if date == today {
        return format!("Today, {time}");
    }
    if date == yesterday {
        return format!("Yesterday, {time}");
    }
    let number = |at: std::ops::Range<usize>| date.get(at)?.parse::<usize>().ok();
    let day = number(8..10).unwrap_or_default();
    let month = number(5..7).and_then(|n| MONTHS.split(' ').nth(n.checked_sub(1)?));
    let month = month.unwrap_or_default();
    let year = date.get(..4).unwrap_or_default();
    if today.starts_with(year) {
        let weekday = weekday.parse().ok().and_then(|n: usize| DAYS.get(n));
        format!("{} {day} {month}, {time}", weekday.unwrap_or(&""))
    } else {
        format!("{day} {month} {year}, {time}")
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

/// What the public functions work on in tests: nothing, unless the test opens a
/// store of its own. The real `~/.quill` is never touched.
#[cfg(test)]
pub(crate) mod test_store {
    use super::*;
    use std::sync::MutexGuard;

    static OFF: AtomicBool = AtomicBool::new(false);
    static ON: AtomicBool = AtomicBool::new(true);
    static CURRENT: Mutex<Option<&'static Store>> = Mutex::new(None);

    pub(super) fn store() -> &'static Store {
        static NONE: OnceLock<Store> = OnceLock::new();
        let current = *CURRENT.lock().unwrap_or_else(PoisonError::into_inner);
        current.unwrap_or_else(|| NONE.get_or_init(|| Store::new(PathBuf::new(), &OFF)))
    }

    /// An empty history, for one test at a time.
    pub(crate) struct Opened {
        pub(crate) dir: TestDir,
        _turn: Turn,
    }

    /// Keeps other tests from opening one.
    pub(crate) struct Turn(#[allow(dead_code)] MutexGuard<'static, ()>);

    /// No history, while no other test has one.
    pub(crate) fn none() -> Turn {
        static TURN: Mutex<()> = Mutex::new(());
        Turn(TURN.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub(crate) fn open() -> Opened {
        let turn = none();
        let dir = TestDir::new();
        let store = Store::new(dir.0.join("history.db"), &ON);
        store.init().unwrap();
        *CURRENT.lock().unwrap() = Some(Box::leak(Box::new(store)));
        Opened { dir, _turn: turn }
    }

    impl Opened {
        pub(crate) fn save(&self, output: &str) -> i64 {
            save_entry("original", output, "rewrite", "en", "", "", 0).unwrap()
        }

        /// Makes every call fail, or work again.
        pub(crate) fn set_broken(&self, broken: bool) {
            ON.store(!broken, Ordering::Release);
        }

        /// Adds entries of about 450 characters in each text, one per minute.
        pub(crate) fn fill(&self, count: usize) {
            let text =
                "We were hoping to confirm it by Friday, but the invoice is late. ".repeat(7);
            let sql = format!(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {count})
                 INSERT INTO history (timestamp, mode, language, original_text, output_text)
                 SELECT datetime('now', '-' || i || ' minutes'), 'rewrite', 'en',
                        'o' || i || ' {text}', 'r' || i || ' {text}' FROM n"
            );
            store().with(|c| Ok(c.execute_batch(&sql)?)).unwrap();
        }
    }

    impl Drop for Opened {
        fn drop(&mut self) {
            self.set_broken(false);
            let store = CURRENT.lock().unwrap().take();
            // The store itself is leaked, but not its open file.
            drop(store.and_then(|s| s.conn.lock().unwrap().take()));
        }
    }
}

/// Everything the crate's tests have logged since the first call, which must
/// come before the code whose messages are wanted. Tests share it, so look for
/// something unique.
#[cfg(test)]
pub(crate) fn test_log() -> String {
    static LOG: Mutex<Vec<u8>> = Mutex::new(Vec::new());
    static INSTALLED: OnceLock<()> = OnceLock::new();

    struct Sink;
    impl io::Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            LOG.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    INSTALLED.get_or_init(|| {
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(|| Sink)
            .init();
        // Another thread may have cached "nobody listens" in the meantime.
        tracing::callsite::rebuild_interest_cache();
    });
    String::from_utf8_lossy(&LOG.lock().unwrap()).into_owned()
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

    fn rows(rows: Vec<HistoryRow>) -> Vec<i64> {
        rows.into_iter().map(|r| r.id).collect()
    }

    fn get_recent(store: &Store, limit: usize) -> Result<Vec<HistoryRow>> {
        store.search("", None, limit, &|| true).map(|p| p.rows)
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
        assert_eq!(pragma("synchronous"), "Integer(2)", "2 = FULL");
        assert_eq!(pragma("busy_timeout"), "Integer(5000)");
        assert_eq!(pragma("foreign_keys"), "Integer(1)");
    }

    #[test]
    fn unusable_history_fails_without_touching_the_disk() {
        static OFF: AtomicBool = AtomicBool::new(false);
        let dir = TestDir::new();
        let store = Store::new(dir.0.join("sub").join("history.db"), &OFF);
        assert_eq!(
            get_recent(&store, 1).unwrap_err().to_string(),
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

    // ── a database deleted or replaced while in use ─────────────────────────

    /// The texts in the file at `path`, newest first, read by a new connection.
    fn texts_on_disk(path: &Path) -> Vec<String> {
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE; // do not create
        let conn = Connection::open_with_flags(path, flags).unwrap();
        let check: String = conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(check, "ok");
        let mut stmt = conn
            .prepare("SELECT original_text FROM history ORDER BY id DESC")
            .unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.collect::<rusqlite::Result<_>>().unwrap()
    }

    /// `history.db`, `history.db-wal` and `history.db-shm` in `dir`.
    fn files(dir: &Path) -> [PathBuf; 3] {
        ["", "-wal", "-shm"].map(|suffix| dir.join(format!("history.db{suffix}")))
    }

    // Windows refuses to delete or replace a database that SQLite has open.
    #[cfg(unix)]
    #[test]
    fn a_deleted_database_is_created_again() {
        for deleted in ["the database", "all three files", "the directory"] {
            let dir = TestDir::new();
            let sub = dir.0.join("quill");
            let store = Store::new(sub.join("history.db"), &USABLE);
            store.init().unwrap();
            save(&store, "old");
            match deleted {
                "the database" => std::fs::remove_file(sub.join("history.db")).unwrap(),
                "all three files" => files(&sub)
                    .iter()
                    .for_each(|f| std::fs::remove_file(f).unwrap()),
                _ => std::fs::remove_dir_all(&sub).unwrap(),
            }
            let id = store
                .save_entry("new", "", "", "", "", "", 0)
                .unwrap_or_else(|e| panic!("{deleted} deleted: {e:#}"));
            assert!(sub.join("history.db").exists(), "{deleted} deleted");
            assert_eq!(texts_on_disk(&sub.join("history.db")), ["new"]);
            store.save_lesson("day", "# L", "en").unwrap();
            assert_eq!(rows(get_recent(&store, 9).unwrap()), [id]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_database_is_used_from_the_next_call_on() {
        let (dir, other) = (TestDir::new(), TestDir::new());
        let store = new_store(&dir);
        // Enough for the leftover -wal to hold pages the new file also has.
        for i in 0..50 {
            save(&store, &format!("old {i}"));
        }
        let replacement = new_store(&other);
        save(&replacement, "restored");
        drop(replacement); // moves everything into the one file
        let path = dir.0.join("history.db");
        std::fs::rename(other.0.join("history.db"), &path).unwrap();

        let recent = get_recent(&store, 9).unwrap();
        assert_eq!(recent.len(), 1);
        let restored = store.get_entry(recent[0].id).unwrap();
        assert_eq!(restored.original_text, "restored");
        save(&store, "new");
        assert_eq!(texts_on_disk(&path), ["new", "restored"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_replacement_keeps_the_wal_it_came_with() {
        let (dir, other) = (TestDir::new(), TestDir::new());
        let store = new_store(&dir);
        save(&store, "old");
        let replacement = new_store(&other);
        save(&replacement, "only in the wal");
        for (from, to) in files(&other.0).iter().zip(files(&dir.0)) {
            std::fs::remove_file(&to).unwrap();
            if !from.ends_with("history.db-shm") {
                std::fs::copy(from, &to).unwrap();
            }
        }
        save(&store, "new");
        assert_eq!(
            texts_on_disk(&dir.0.join("history.db")),
            ["new", "only in the wal"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_database_moved_away_keeps_its_last_entries() {
        let dir = TestDir::new();
        let store = new_store(&dir);
        save(&store, "old");
        let backup = dir.0.join("backup.db");
        std::fs::rename(dir.0.join("history.db"), &backup).unwrap();
        save(&store, "new");
        assert_eq!(texts_on_disk(&backup), ["old"]);
        assert_eq!(texts_on_disk(&dir.0.join("history.db")), ["new"]);
    }

    /// While another program reads the old file, the old `-wal` cannot be
    /// emptied, and SQLite would mix it into the new file.
    #[cfg(unix)]
    #[test]
    fn a_replacement_waits_until_the_old_wal_is_free() {
        let (dir, other) = (TestDir::new(), TestDir::new());
        let store = new_store(&dir);
        save(&store, "old");
        let path = dir.0.join("history.db");
        let reader = Connection::open(&path).unwrap();
        reader
            .execute_batch("BEGIN; SELECT * FROM history;")
            .unwrap();
        save(&store, "old 2");
        let replacement = new_store(&other);
        save(&replacement, "restored");
        drop(replacement);
        store
            .with(|c| Ok(c.busy_timeout(Duration::from_millis(20))?))
            .unwrap();
        std::fs::rename(other.0.join("history.db"), &path).unwrap();

        for _ in 0..2 {
            assert_eq!(
                get_recent(&store, 9).unwrap_err().to_string(),
                "history.db was replaced while another program was using it"
            );
        }
        reader.execute_batch("COMMIT").unwrap();
        save(&store, "new");
        assert_eq!(texts_on_disk(&path), ["new", "restored"]);
    }

    // ── permissions ─────────────────────────────────────────────────────────

    #[cfg(unix)]
    mod private_files {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        fn mode(path: &Path) -> u32 {
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777
        }

        fn set_mode(path: &Path, mode: u32) {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        }

        #[test]
        fn a_new_database_is_private() {
            let dir = TestDir::new();
            let store = new_store(&dir);
            save(&store, "a");
            assert_eq!(files(&dir.0).map(|f| mode(&f)), [0o600; 3]);
            std::fs::remove_file(dir.0.join("history.db")).unwrap();
            save(&store, "b");
            assert_eq!(files(&dir.0).map(|f| mode(&f)), [0o600; 3], "recreated");
        }

        #[test]
        fn an_existing_database_is_tightened_and_nothing_else() {
            let dir = TestDir::new();
            set_mode(&dir.0, 0o755);
            let notes = dir.0.join("history.db.txt");
            std::fs::write(&notes, "").unwrap();
            set_mode(&notes, 0o644);
            // Stays open, so the -wal and -shm files exist.
            let old = new_store(&dir);
            save(&old, "old");
            for file in files(&dir.0) {
                set_mode(&file, 0o664);
            }

            let store = new_store(&dir);
            assert_eq!(files(&dir.0).map(|f| mode(&f)), [0o600; 3]);
            assert_eq!((mode(&dir.0), mode(&notes)), (0o755, 0o644));
            assert_eq!(get_recent(&store, 9).unwrap().len(), 1);
        }

        #[test]
        fn a_linked_database_is_tightened_where_it_is() {
            let (dir, real) = (TestDir::new(), TestDir::new());
            let old = new_store(&real);
            save(&old, "old");
            for file in files(&real.0) {
                set_mode(&file, 0o644);
            }
            std::os::unix::fs::symlink(real.0.join("history.db"), dir.0.join("history.db"))
                .unwrap();
            let store = new_store(&dir);
            assert_eq!(files(&real.0).map(|f| mode(&f)), [0o600; 3]);
            assert_eq!(get_recent(&store, 9).unwrap().len(), 1);
        }

        #[test]
        fn history_works_when_tightening_fails() {
            test_log();
            let dir = TestDir::new();
            let mut store = Store::new(dir.0.join("history.db"), &USABLE);
            store.restrict = |_| Err(io::Error::other("not the owner"));
            store.init().unwrap();
            save(&store, "a");
            assert_eq!(get_recent(&store, 9).unwrap().len(), 1);
            let log = test_log();
            let path = dir.0.file_name().unwrap().to_str().unwrap();
            assert!(
                log.lines()
                    .any(|l| l.contains("WARN") && l.contains(path) && l.contains("not the owner")),
                "{log}"
            );
        }
    }

    // ── order ───────────────────────────────────────────────────────────────

    #[test]
    fn same_second_entries_are_newest_first() {
        let dir = TestDir::new();
        let store = new_store(&dir);
        let mut expected: Vec<i64> = (0..8).map(|i| save(&store, &format!("t{i}"))).collect();
        expected.reverse();
        exec(&store, "UPDATE history SET timestamp = datetime('now')");

        assert_eq!(rows(get_recent(&store, 3).unwrap()), expected[..3]);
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
        let recent = rows(get_recent(&store, 3).unwrap());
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
        assert_eq!(rows(get_recent(&store, 10).unwrap()), [a, b]);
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

    // ── search ──────────────────────────────────────────────────────────────

    /// Saves (original, output) pairs, oldest first.
    fn save_all(store: &Store, texts: &[(&str, &str)]) -> Vec<i64> {
        let save = |(original, output): &(&str, &str)| {
            store.save_entry(original, output, "shorter", "fr", "", "", 0)
        };
        texts.iter().map(|t| save(t).unwrap()).collect()
    }

    fn find(store: &Store, query: &str) -> Vec<i64> {
        rows(store.search(query, None, 100, &|| true).unwrap().rows)
    }

    #[test]
    fn search_reads_the_text_literally() {
        let dir = TestDir::new();
        let store = new_store(&dir);
        let id = save_all(
            &store,
            &[
                ("", "100% sure"),
                ("", "100 sure"),
                ("", "snake_case"),
                ("", "snakeXcase"),
                ("", r"C:\temp and it's [a-z]*?"),
                ("", "\"quoted\""),
            ],
        );
        for (query, expected) in [
            ("100%", vec![id[0]]),
            ("%", vec![id[0]]),
            ("_", vec![id[2]]),
            ("e_c", vec![id[2]]),
            ("\\", vec![id[4]]),
            ("it's", vec![id[4]]),
            ("[a-z]*?", vec![id[4]]),
            ("\"", vec![id[5]]),
            ("sure ", vec![]),
            ("100", vec![id[1], id[0]]),
        ] {
            assert_eq!(find(&store, query), expected, "{query:?}");
        }
    }

    #[test]
    fn search_finds_both_texts_in_any_case_and_script() {
        let dir = TestDir::new();
        let store = new_store(&dir);
        let id = save_all(
            &store,
            &[
                ("the Original", "x"),
                ("x", "L'Été à Paris"),
                ("x", "会議は三時に始まります"),
            ],
        );
        for (query, expected) in [
            ("ORIGINAL", vec![id[0]]),
            ("ÉTÉ", vec![id[1]]),
            ("été", vec![id[1]]),
            ("paris", vec![id[1]]),
            ("三時", vec![id[2]]),
            ("nowhere", vec![]),
        ] {
            assert_eq!(find(&store, query), expected, "{query:?}");
        }
        for query in ["", "  "] {
            assert_eq!(find(&store, query), [id[2], id[1], id[0]], "{query:?}");
        }
    }

    #[test]
    fn search_covers_the_whole_history_page_by_page() {
        let dir = TestDir::new();
        let store = new_store(&dir);
        let texts: Vec<_> = (0..25).map(|i| ("", ["even", "odd"][i % 2])).collect();
        let mut all = save_all(&store, &texts);
        exec(&store, "UPDATE history SET timestamp = datetime('now')");
        all.reverse();
        let odd: Vec<i64> = all.iter().skip(1).step_by(2).copied().collect();
        for (query, expected) in [("", all), ("odd", odd)] {
            let (mut seen, mut after, mut pages) = (Vec::new(), None, 0);
            loop {
                let page = store.search(query, after.as_ref(), 4, &|| true).unwrap();
                assert!(page.rows.len() <= 4);
                seen.extend(rows(page.rows));
                pages += 1;
                // A new entry must neither repeat nor hide an older one.
                save_all(&store, &[("", "odd even")]);
                after = page.next;
                if after.is_none() {
                    break;
                }
            }
            assert_eq!(seen, expected, "{query:?}");
            assert_eq!(pages, expected.len().div_ceil(4), "{query:?}");
            exec(&store, "DELETE FROM history WHERE output_text = 'odd even'");
        }
    }

    #[test]
    fn a_search_nobody_waits_for_ends_early() {
        let dir = TestDir::new();
        let store = new_store(&dir);
        save_all(&store, &[("", "x"); 50]);
        let looked_at = std::cell::Cell::new(0);
        let page = store.search("no match", None, 100, &|| {
            looked_at.set(looked_at.get() + 1);
            looked_at.get() < 5
        });
        assert!(page.unwrap().rows.is_empty());
        assert_eq!(looked_at.get(), 5);
    }

    #[test]
    fn an_entry_is_saved_while_a_search_is_still_running() {
        let dir = TestDir::new();
        let store = new_store(&dir);
        let count = 3 * SEARCH_BATCH;
        save_all(&store, &vec![("", "x"); count]);
        std::thread::scope(|scope| {
            let (saved, is_saved) = std::sync::mpsc::channel();
            let looked_at = std::cell::Cell::new(0);
            let store = &store;
            let page = store.search("no match", None, 9, &|| {
                looked_at.set(looked_at.get() + 1);
                if looked_at.get() == 1 {
                    let saved = saved.clone();
                    scope.spawn(move || saved.send(save(store, "new")).unwrap());
                    while store.waiting.load(Ordering::SeqCst) == 0 {
                        std::thread::yield_now();
                    }
                }
                if looked_at.get() == SEARCH_BATCH + 1 {
                    // Within the search, which has the connection again.
                    let wait = Duration::from_secs(5);
                    is_saved.recv_timeout(wait).expect("the save had its turn");
                }
                true
            });
            assert!(page.unwrap().rows.is_empty());
            assert_eq!(looked_at.get(), count, "every entry once");
        });
    }

    #[test]
    fn pages_do_not_depend_on_the_batches() {
        let dir = TestDir::new();
        let store = new_store(&dir);
        let texts: Vec<_> = (0..200).map(|i| ("", ["a", "b", "c"][i % 3])).collect();
        let all = save_all(&store, &texts);
        exec(&store, "UPDATE history SET timestamp = datetime('now')");
        let expected: Vec<i64> = all.iter().step_by(3).rev().copied().collect();
        for limit in [1, 21, 22, 64, 67, 68] {
            let (mut seen, mut after) = (Vec::new(), None);
            loop {
                let page = store.search("a", after.as_ref(), limit, &|| true).unwrap();
                seen.extend(rows(page.rows));
                after = page.next;
                if after.is_none() {
                    break;
                }
            }
            assert_eq!(seen, expected, "{limit} at a time");
        }
    }

    #[test]
    fn a_row_carries_a_preview_and_not_the_text() {
        let dir = TestDir::new();
        let store = new_store(&dir);
        let id = save_all(
            &store,
            &[
                ("the original", " First\n\n  second\tthird "),
                ("", &"word ".repeat(10_000)),
                ("", &"語".repeat(10_000)),
            ],
        );
        store.toggle_favorite(id[0]).unwrap();
        let found = get_recent(&store, 9).unwrap();
        let oldest = &found[2];
        assert_eq!(oldest.preview, "First second third");
        assert_eq!((&*oldest.mode, &*oldest.language), ("shorter", "fr"));
        assert!(oldest.favorited && !found[1].favorited);
        assert_eq!(found[1].preview.chars().count(), 161);
        assert_eq!(found[0].preview, "語".repeat(160) + "…");
    }

    // ── time ────────────────────────────────────────────────────────────────

    #[test]
    fn a_time_is_written_in_words() {
        let words = |local, weekday| when(local, weekday, "2026-03-12", "2026-03-11");
        assert_eq!(words("2026-03-12 14:32", "4"), "Today, 14:32");
        assert_eq!(words("2026-03-11 00:05", "3"), "Yesterday, 00:05");
        assert_eq!(words("2026-03-09 16:12", "1"), "Mon 9 March, 16:12");
        assert_eq!(words("2025-12-31 23:59", "3"), "31 December 2025, 23:59");
        assert_eq!(words("", ""), "");
        assert_eq!(
            when("2025-12-31 23:59", "3", "2026-01-01", "2025-12-31"),
            "Yesterday, 23:59"
        );
    }

    /// Compared with `date`, once in winter and once in summer. The entries
    /// are stored in UTC, so this only says something on a computer that is
    /// set to another time zone.
    #[cfg(unix)]
    #[test]
    fn times_are_those_of_the_clock_on_the_wall() {
        let dir = TestDir::new();
        let store = new_store(&dir);
        save_all(&store, &[("", "winter"), ("", "summer"), ("", "now")]);
        exec(
            &store,
            "UPDATE history SET timestamp = '2024-01-02 20:30:00' WHERE id = 1;
             UPDATE history SET timestamp = '2024-07-02 20:30:00' WHERE id = 2;",
        );
        let date = |seconds: &str| {
            let at = match cfg!(target_os = "macos") {
                true => ["-r".to_string(), seconds.to_string()],
                false => ["-d".to_string(), format!("@{seconds}")],
            };
            let out = std::process::Command::new("date")
                .args(at)
                .arg("+%Y-%m-%d %H:%M")
                .output()
                .unwrap();
            when(
                String::from_utf8(out.stdout).unwrap().trim(),
                "",
                "2026",
                "",
            )
        };
        let found = get_recent(&store, 9).unwrap();
        assert!(found[0].when.starts_with("Today, "), "{}", found[0].when);
        assert_eq!(found[1].when, date("1719952200"));
        assert_eq!(found[2].when, date("1704227400"));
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

    fn is_busy(error: &anyhow::Error) -> bool {
        let error = error.downcast_ref::<rusqlite::Error>();
        error.and_then(rusqlite::Error::sqlite_error_code)
            == Some(rusqlite::ErrorCode::DatabaseBusy)
    }

    #[test]
    fn toggle_favorite_loses_no_update_between_processes() {
        const TOGGLES: usize = 300;
        let dir = TestDir::new();
        let store = new_store(&dir);
        let id = save(&store, "a");
        // Separate stores have separate connections, like two processes.
        let started = std::time::Instant::now();
        let run = || {
            let store = Store::new(dir.0.join("history.db"), &USABLE);
            // Without a pause between the writes, one side can wait for its turn
            // longer than `BUSY_TIMEOUT` if the disk is slow. Nothing is written
            // then, so it may try again.
            let toggle = |_: &usize| loop {
                match store.toggle_favorite(id) {
                    Ok(is_on) => return is_on,
                    Err(e) if is_busy(&e) && started.elapsed().as_secs() < 120 => {}
                    Err(e) => panic!("{e:?}"),
                }
            };
            (0..TOGGLES).filter(toggle).count()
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
