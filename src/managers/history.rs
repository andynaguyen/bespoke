use crate::app_handle::AppHandle;
use anyhow::{Result, anyhow};
use chrono::{DateTime, Local, Utc};
use log::{debug, error, info};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use rusqlite_migration::{HookResult, M, Migrations};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

fn migrations() -> Migrations<'static> {
    Migrations::new(vec![
        M::up(
            "CREATE TABLE IF NOT EXISTS transcription_history (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            file_name TEXT NOT NULL,
            timestamp INTEGER NOT NULL,
            saved BOOLEAN NOT NULL DEFAULT 0,
            title TEXT NOT NULL,
            transcription_text TEXT NOT NULL
        );",
        ),
        M::up("ALTER TABLE transcription_history ADD COLUMN post_processed_text TEXT;"),
        M::up("ALTER TABLE transcription_history ADD COLUMN post_process_prompt TEXT;"),
        M::up(
            "ALTER TABLE transcription_history ADD COLUMN post_process_requested BOOLEAN NOT NULL DEFAULT 0;",
        ),
        M::up_with_hook(
            "CREATE TABLE usage_stats (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            timestamp INTEGER NOT NULL,
            word_count INTEGER NOT NULL,
            duration_ms INTEGER NOT NULL
        );",
            backfill_usage_stats,
        ),
        M::up("ALTER TABLE usage_stats ADD COLUMN app_name TEXT;"),
        M::up(
            "CREATE TABLE annotate_usage (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            timestamp INTEGER NOT NULL,
            duration_ms INTEGER NOT NULL,
            mark_count INTEGER NOT NULL,
            app_name TEXT
        );",
        ),
        M::up("ALTER TABLE usage_stats ADD COLUMN bundle_id TEXT;"),
        M::up_with_hook(
            "ALTER TABLE transcription_history ADD COLUMN app_name TEXT;
             ALTER TABLE transcription_history ADD COLUMN bundle_id TEXT;
             CREATE INDEX idx_usage_stats_timestamp ON usage_stats(timestamp);",
            backfill_history_apps,
        ),
        M::up("ALTER TABLE transcription_history DROP COLUMN saved;"),
    ])
}

const USAGE_RECORDED_SECONDS_BEFORE_ENTRY: i64 = 1;

fn backfill_history_apps(tx: &Transaction) -> HookResult {
    tx.execute(
        "UPDATE transcription_history AS h
         SET (app_name, bundle_id) = (
             SELECT u.app_name, u.bundle_id FROM usage_stats AS u
             WHERE u.timestamp BETWEEN h.timestamp - ?1 AND h.timestamp
               AND (u.app_name IS NOT NULL OR u.bundle_id IS NOT NULL)
             ORDER BY u.timestamp DESC
             LIMIT 1
         )
         WHERE h.transcription_text != ''",
        params![USAGE_RECORDED_SECONDS_BEFORE_ENTRY],
    )?;
    Ok(())
}

fn backfill_usage_stats(tx: &Transaction) -> HookResult {
    let mut stmt = tx.prepare(
        "SELECT timestamp, transcription_text FROM transcription_history WHERE transcription_text != ''",
    )?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (timestamp, text) in rows {
        let word_count = count_words(&text);
        if word_count > 0 {
            tx.execute(
                "INSERT INTO usage_stats (timestamp, word_count, duration_ms) VALUES (?1, ?2, 0)",
                params![timestamp, word_count],
            )?;
        }
    }
    Ok(())
}

/// Words in `text`, counting each CJK character as a word, the way Stats counts them.
pub(crate) fn count_words(text: &str) -> i64 {
    let mut count = 0;
    let mut in_word = false;
    for c in text.chars() {
        if is_cjk(c) {
            count += 1;
            in_word = false;
        } else if c.is_alphanumeric() {
            if !in_word {
                count += 1;
                in_word = true;
            }
        } else if c.is_whitespace() {
            in_word = false;
        }
    }
    count
}

fn is_cjk(c: char) -> bool {
    matches!(c,
        '\u{3040}'..='\u{30FF}'
        | '\u{3400}'..='\u{4DBF}'
        | '\u{4E00}'..='\u{9FFF}'
        | '\u{F900}'..='\u{FAFF}'
    )
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PaginatedHistory {
    pub entries: Vec<HistoryEntry>,
    pub has_more: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PasteTarget {
    pub name: Option<String>,
    pub bundle_id: Option<String>,
}

impl PasteTarget {
    pub fn frontmost() -> Self {
        let Some(app) = objc2_app_kit::NSWorkspace::sharedWorkspace().frontmostApplication() else {
            return Self::default();
        };
        Self {
            name: app.localizedName().map(|name| name.to_string()),
            bundle_id: app.bundleIdentifier().map(|id| id.to_string()),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DailyUsage {
    pub date: String,
    pub words: i64,
    pub transcriptions: i64,
    pub timed_words: i64,
    pub duration_ms: i64,
    pub apps_used: i64,
    pub top_app: Option<String>,
}

#[derive(Clone, Debug)]
pub struct CaptureUsage {
    pub timestamp: i64,
    pub duration_ms: i64,
    pub marks: i64,
    pub app_name: Option<String>,
}

#[derive(Clone, Debug)]
pub struct DailyCaptures {
    pub date: String,
    pub captures: i64,
    pub duration_ms: i64,
    pub marks: i64,
    pub top_app: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action")]
pub enum HistoryUpdatePayload {
    #[serde(rename = "added")]
    Added { entry: HistoryEntry },
    #[serde(rename = "updated")]
    Updated { entry: HistoryEntry },
}

impl HistoryUpdatePayload {
    pub const EVENT: &'static str = "history-update-payload";

    pub fn emit(&self, app: &AppHandle) -> Result<(), crate::app_handle::Error> {
        app.emit(Self::EVENT, self)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: i64,
    pub file_name: String,
    pub timestamp: i64,
    pub title: String,
    pub transcription_text: String,
    pub post_processed_text: Option<String>,
    pub post_process_prompt: Option<String>,
    pub post_process_requested: bool,
    /// The app in front when the dictation finished, where its text pasted.
    pub app_name: Option<String>,
    pub bundle_id: Option<String>,
}

pub struct HistoryManager {
    app_handle: AppHandle,
    recordings_dir: PathBuf,
    db_path: PathBuf,
}

impl HistoryManager {
    pub fn new(app_handle: &AppHandle) -> Result<Self> {
        let app_data_dir = crate::portable::app_data_dir(app_handle)?;
        let recordings_dir = app_data_dir.join("recordings");
        let db_path = app_data_dir.join("history.db");

        if !recordings_dir.exists() {
            fs::create_dir_all(&recordings_dir)?;
            debug!("Created recordings directory: {:?}", recordings_dir);
        }

        let manager = Self {
            app_handle: app_handle.clone(),
            recordings_dir,
            db_path,
        };

        manager.init_database()?;

        Ok(manager)
    }

    fn init_database(&self) -> Result<()> {
        info!("Initializing database at {:?}", self.db_path);

        let mut conn = Connection::open(&self.db_path)?;

        self.migrate_from_tauri_plugin_sql(&conn)?;

        let migrations = migrations();

        #[cfg(debug_assertions)]
        migrations.validate().expect("Invalid migrations");

        let version_before: i32 =
            conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        debug!("Database version before migration: {}", version_before);

        migrations.to_latest(&mut conn)?;

        let version_after: i32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;

        if version_after > version_before {
            info!(
                "Database migrated from version {} to {}",
                version_before, version_after
            );
        } else {
            debug!("Database already at latest version {}", version_after);
        }

        Ok(())
    }

    /// Migrate from tauri-plugin-sql's migration tracking to rusqlite_migration's.
    /// tauri-plugin-sql used a _sqlx_migrations table, while rusqlite_migration uses
    /// SQLite's user_version pragma. This function checks if the old system was in use
    /// and sets the user_version accordingly so migrations don't re-run.
    fn migrate_from_tauri_plugin_sql(&self, conn: &Connection) -> Result<()> {
        let has_sqlx_migrations: bool = conn
            .query_row(
                "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='_sqlx_migrations'",
                [],
                |row| row.get(0),
            )
            .unwrap_or(false);

        if !has_sqlx_migrations {
            return Ok(());
        }

        let current_version: i32 =
            conn.pragma_query_value(None, "user_version", |row| row.get(0))?;

        if current_version > 0 {
            return Ok(());
        }

        let old_version: i32 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM _sqlx_migrations WHERE success = 1",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);

        if old_version > 0 {
            info!(
                "Migrating from tauri-plugin-sql (version {}) to rusqlite_migration",
                old_version
            );

            conn.pragma_update(None, "user_version", old_version)?;

            info!(
                "Migration tracking converted: user_version set to {}",
                old_version
            );
        }

        Ok(())
    }

    fn get_connection(&self) -> Result<Connection> {
        Ok(Connection::open(&self.db_path)?)
    }

    fn map_history_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryEntry> {
        Ok(HistoryEntry {
            id: row.get("id")?,
            file_name: row.get("file_name")?,
            timestamp: row.get("timestamp")?,
            title: row.get("title")?,
            transcription_text: row.get("transcription_text")?,
            post_processed_text: row.get("post_processed_text")?,
            post_process_prompt: row.get("post_process_prompt")?,
            post_process_requested: row.get("post_process_requested")?,
            app_name: row.get("app_name")?,
            bundle_id: row.get("bundle_id")?,
        })
    }

    pub fn recordings_dir(&self) -> &std::path::Path {
        &self.recordings_dir
    }

    /// Saves a dictation. Call `cleanup_old_entries` once the text is on its way to the front app,
    /// because deleting many expired entries takes long enough to delay the paste.
    pub fn save_entry(
        &self,
        file_name: String,
        transcription_text: String,
        post_process_requested: bool,
        post_processed_text: Option<String>,
        post_process_prompt: Option<String>,
        app: &PasteTarget,
    ) -> Result<HistoryEntry> {
        let timestamp = Utc::now().timestamp();
        let title = format_timestamp_title(timestamp);

        let conn = self.get_connection()?;
        conn.execute(
            "INSERT INTO transcription_history (
                file_name,
                timestamp,
                title,
                transcription_text,
                post_processed_text,
                post_process_prompt,
                post_process_requested,
                app_name,
                bundle_id
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                &file_name,
                timestamp,
                &title,
                &transcription_text,
                &post_processed_text,
                &post_process_prompt,
                post_process_requested,
                &app.name,
                &app.bundle_id,
            ],
        )?;

        let entry = HistoryEntry {
            id: conn.last_insert_rowid(),
            file_name,
            timestamp,
            title,
            transcription_text,
            post_processed_text,
            post_process_prompt,
            post_process_requested,
            app_name: app.name.clone(),
            bundle_id: app.bundle_id.clone(),
        };

        debug!("Saved history entry with id {}", entry.id);

        if let Err(e) = (HistoryUpdatePayload::Added {
            entry: entry.clone(),
        })
        .emit(&self.app_handle)
        {
            error!("Failed to emit history-updated event: {}", e);
        }

        Ok(entry)
    }

    pub fn update_transcription(
        &self,
        id: i64,
        transcription_text: String,
        post_processed_text: Option<String>,
        post_process_prompt: Option<String>,
    ) -> Result<HistoryEntry> {
        let conn = self.get_connection()?;
        let updated = conn.execute(
            "UPDATE transcription_history
             SET transcription_text = ?1,
                 post_processed_text = ?2,
                 post_process_prompt = ?3
             WHERE id = ?4",
            params![
                transcription_text,
                post_processed_text,
                post_process_prompt,
                id
            ],
        )?;

        if updated == 0 {
            return Err(anyhow!("History entry {} not found", id));
        }

        let entry = conn
            .query_row(
                "SELECT id, file_name, timestamp, title, transcription_text, post_processed_text, post_process_prompt, post_process_requested, app_name, bundle_id
                 FROM transcription_history WHERE id = ?1",
                params![id],
                Self::map_history_entry,
            )?;

        debug!("Updated transcription for history entry {}", id);

        if let Err(e) = (HistoryUpdatePayload::Updated {
            entry: entry.clone(),
        })
        .emit(&self.app_handle)
        {
            error!("Failed to emit history-updated event: {}", e);
        }

        Ok(entry)
    }

    pub fn cleanup_old_entries(&self) -> Result<()> {
        let retention_period = crate::settings::get_recording_retention_period(&self.app_handle);

        match retention_period {
            crate::settings::RecordingRetentionPeriod::Never => Ok(()),
            crate::settings::RecordingRetentionPeriod::PreserveLimit => {
                let limit = crate::settings::get_history_limit(&self.app_handle);
                self.cleanup_by_count(limit)
            }
            _ => self.cleanup_by_time(retention_period),
        }
    }

    fn delete_entries_and_files(&self, entries: &[(i64, String)]) -> Result<usize> {
        if entries.is_empty() {
            return Ok(0);
        }

        // One transaction, because each commit syncs to disk. The rows go first, so a locked database
        // or a full disk fails before any recording is gone. The commit goes last, so a crash leaves
        // rows without a recording, which the next cleanup deletes. The other order would leave
        // recordings that no row points to, and nothing would ever delete those.
        let mut conn = self.get_connection()?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare("DELETE FROM transcription_history WHERE id = ?1")?;
            for (id, _) in entries {
                stmt.execute(params![id])?;
            }
        }

        let mut deleted_count = 0;
        for (_, file_name) in entries {
            let file_path = self.recordings_dir.join(file_name);
            if file_path.exists() {
                if let Err(e) = fs::remove_file(&file_path) {
                    error!("Failed to delete WAV file {}: {}", file_name, e);
                } else {
                    debug!("Deleted old WAV file: {}", file_name);
                    deleted_count += 1;
                }
            }
        }
        tx.commit()?;

        Ok(deleted_count)
    }

    fn cleanup_by_count(&self, limit: usize) -> Result<()> {
        let conn = self.get_connection()?;

        let mut stmt = conn
            .prepare("SELECT id, file_name FROM transcription_history ORDER BY timestamp DESC")?;

        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, i64>("id")?, row.get::<_, String>("file_name")?))
        })?;

        let mut entries: Vec<(i64, String)> = Vec::new();
        for row in rows {
            entries.push(row?);
        }

        if entries.len() > limit {
            let entries_to_delete = &entries[limit..];
            let deleted_count = self.delete_entries_and_files(entries_to_delete)?;

            if deleted_count > 0 {
                debug!("Cleaned up {} old history entries by count", deleted_count);
            }
        }

        Ok(())
    }

    fn cleanup_by_time(
        &self,
        retention_period: crate::settings::RecordingRetentionPeriod,
    ) -> Result<()> {
        let conn = self.get_connection()?;

        let now = Utc::now().timestamp();
        let cutoff_timestamp = match retention_period {
            crate::settings::RecordingRetentionPeriod::Days3 => now - (3 * 24 * 60 * 60),
            crate::settings::RecordingRetentionPeriod::Weeks2 => now - (2 * 7 * 24 * 60 * 60),
            crate::settings::RecordingRetentionPeriod::Months3 => now - (3 * 30 * 24 * 60 * 60),
            _ => unreachable!("Should not reach here"),
        };

        let mut stmt =
            conn.prepare("SELECT id, file_name FROM transcription_history WHERE timestamp < ?1")?;

        let rows = stmt.query_map(params![cutoff_timestamp], |row| {
            Ok((row.get::<_, i64>("id")?, row.get::<_, String>("file_name")?))
        })?;

        let mut entries_to_delete: Vec<(i64, String)> = Vec::new();
        for row in rows {
            entries_to_delete.push(row?);
        }

        let deleted_count = self.delete_entries_and_files(&entries_to_delete)?;

        if deleted_count > 0 {
            debug!(
                "Cleaned up {} old history entries based on retention period",
                deleted_count
            );
        }

        Ok(())
    }

    pub async fn get_history_entries(
        &self,
        cursor: Option<i64>,
        limit: usize,
    ) -> Result<PaginatedHistory> {
        let conn = self.get_connection()?;
        let limit = limit.min(100);
        let fetch_count = (limit + 1) as i64;

        let mut entries: Vec<HistoryEntry> = match cursor {
            Some(cursor_id) => {
                let mut stmt = conn.prepare(
                    "SELECT id, file_name, timestamp, title, transcription_text, post_processed_text, post_process_prompt, post_process_requested, app_name, bundle_id
                     FROM transcription_history
                     WHERE id < ?1
                     ORDER BY id DESC
                     LIMIT ?2",
                )?;

                stmt.query_map(params![cursor_id, fetch_count], Self::map_history_entry)?
                    .collect::<std::result::Result<Vec<_>, _>>()?
            }
            None => {
                let mut stmt = conn.prepare(
                    "SELECT id, file_name, timestamp, title, transcription_text, post_processed_text, post_process_prompt, post_process_requested, app_name, bundle_id
                     FROM transcription_history
                     ORDER BY id DESC
                     LIMIT ?1",
                )?;

                stmt.query_map(params![fetch_count], Self::map_history_entry)?
                    .collect::<std::result::Result<Vec<_>, _>>()?
            }
        };

        let has_more = entries.len() > limit;
        if has_more {
            entries.pop();
        }

        Ok(PaginatedHistory { entries, has_more })
    }

    pub fn get_latest_completed_entry(&self) -> Result<Option<HistoryEntry>> {
        let conn = self.get_connection()?;
        Self::get_latest_completed_entry_with_conn(&conn)
    }

    fn get_latest_completed_entry_with_conn(conn: &Connection) -> Result<Option<HistoryEntry>> {
        let mut stmt = conn.prepare(
            "SELECT
                id,
                file_name,
                timestamp,
                title,
                transcription_text,
                post_processed_text,
                post_process_prompt,
                post_process_requested,
                app_name,
                bundle_id
             FROM transcription_history
             WHERE transcription_text != ''
             ORDER BY timestamp DESC
             LIMIT 1",
        )?;

        let entry = stmt.query_row([], Self::map_history_entry).optional()?;
        Ok(entry)
    }

    pub fn record_usage(
        &self,
        text: &str,
        duration_ms: i64,
        app: Option<&PasteTarget>,
    ) -> Result<()> {
        let conn = self.get_connection()?;
        Self::record_usage_with_conn(&conn, Utc::now().timestamp(), text, duration_ms, app)
    }

    fn record_usage_with_conn(
        conn: &Connection,
        timestamp: i64,
        text: &str,
        duration_ms: i64,
        app: Option<&PasteTarget>,
    ) -> Result<()> {
        let word_count = count_words(text);
        if word_count == 0 {
            return Ok(());
        }
        conn.execute(
            "INSERT INTO usage_stats (timestamp, word_count, duration_ms, app_name, bundle_id)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                timestamp,
                word_count,
                duration_ms,
                app.and_then(|app| app.name.as_deref()),
                app.and_then(|app| app.bundle_id.as_deref()),
            ],
        )?;
        Ok(())
    }

    pub fn get_daily_usage(&self) -> Result<Vec<DailyUsage>> {
        let conn = self.get_connection()?;
        Self::get_daily_usage_with_conn(&conn)
    }

    fn get_daily_usage_with_conn(conn: &Connection) -> Result<Vec<DailyUsage>> {
        let mut stmt = conn.prepare(
            "SELECT
                date(timestamp, 'unixepoch', 'localtime') AS day,
                SUM(word_count),
                COUNT(*),
                SUM(CASE WHEN duration_ms > 0 THEN word_count ELSE 0 END),
                SUM(duration_ms),
                COUNT(DISTINCT app_name)
             FROM usage_stats
             GROUP BY day
             ORDER BY day",
        )?;
        let mut days = stmt
            .query_map([], |row| {
                Ok(DailyUsage {
                    date: row.get(0)?,
                    words: row.get(1)?,
                    transcriptions: row.get(2)?,
                    timed_words: row.get(3)?,
                    duration_ms: row.get(4)?,
                    apps_used: row.get(5)?,
                    top_app: None,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut stmt = conn.prepare(
            "SELECT
                date(timestamp, 'unixepoch', 'localtime') AS day,
                app_name
             FROM usage_stats
             WHERE app_name IS NOT NULL
             GROUP BY day, app_name
             ORDER BY day, SUM(word_count) DESC, app_name",
        )?;
        let mut top_apps: HashMap<String, String> = HashMap::new();
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            top_apps.entry(row.get(0)?).or_insert(row.get(1)?);
        }
        for day in &mut days {
            day.top_app = top_apps.remove(&day.date);
        }
        Ok(days)
    }

    pub fn record_capture(&self, capture: &CaptureUsage) -> Result<()> {
        let conn = self.get_connection()?;
        Self::record_capture_with_conn(&conn, capture)
    }

    fn record_capture_with_conn(conn: &Connection, capture: &CaptureUsage) -> Result<()> {
        conn.execute(
            "INSERT INTO annotate_usage (timestamp, duration_ms, mark_count, app_name)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                capture.timestamp,
                capture.duration_ms,
                capture.marks,
                capture.app_name
            ],
        )?;
        Ok(())
    }

    pub fn seed_captures(&self, load: impl FnOnce() -> Vec<CaptureUsage>) -> Result<usize> {
        let mut conn = self.get_connection()?;
        Self::seed_captures_with_conn(&mut conn, load)
    }

    fn seed_captures_with_conn(
        conn: &mut Connection,
        load: impl FnOnce() -> Vec<CaptureUsage>,
    ) -> Result<usize> {
        let recorded: bool =
            conn.query_row("SELECT EXISTS (SELECT 1 FROM annotate_usage)", [], |row| {
                row.get(0)
            })?;
        if recorded {
            return Ok(0);
        }
        let captures = load();
        let tx = conn.transaction()?;
        for capture in &captures {
            Self::record_capture_with_conn(&tx, capture)?;
        }
        tx.commit()?;
        Ok(captures.len())
    }

    pub fn get_daily_captures(&self) -> Result<Vec<DailyCaptures>> {
        let conn = self.get_connection()?;
        Self::get_daily_captures_with_conn(&conn)
    }

    fn get_daily_captures_with_conn(conn: &Connection) -> Result<Vec<DailyCaptures>> {
        let mut stmt = conn.prepare(
            "SELECT
                date(timestamp, 'unixepoch', 'localtime') AS day,
                COUNT(*),
                SUM(duration_ms),
                SUM(mark_count)
             FROM annotate_usage
             GROUP BY day
             ORDER BY day",
        )?;
        let mut days = stmt
            .query_map([], |row| {
                Ok(DailyCaptures {
                    date: row.get(0)?,
                    captures: row.get(1)?,
                    duration_ms: row.get(2)?,
                    marks: row.get(3)?,
                    top_app: None,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut stmt = conn.prepare(
            "SELECT
                date(timestamp, 'unixepoch', 'localtime') AS day,
                app_name
             FROM annotate_usage
             WHERE app_name IS NOT NULL
             GROUP BY day, app_name
             ORDER BY day, COUNT(*) DESC, app_name",
        )?;
        let mut top_apps: HashMap<String, String> = HashMap::new();
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            top_apps.entry(row.get(0)?).or_insert(row.get(1)?);
        }
        for day in &mut days {
            day.top_app = top_apps.remove(&day.date);
        }
        Ok(days)
    }

    pub fn get_audio_file_path(&self, file_name: &str) -> PathBuf {
        self.recordings_dir.join(file_name)
    }

    pub async fn get_entry_by_id(&self, id: i64) -> Result<Option<HistoryEntry>> {
        let conn = self.get_connection()?;
        let mut stmt = conn.prepare(
            "SELECT
                id,
                file_name,
                timestamp,
                title,
                transcription_text,
                post_processed_text,
                post_process_prompt,
                post_process_requested,
                app_name,
                bundle_id
             FROM transcription_history
             WHERE id = ?1",
        )?;

        let entry = stmt.query_row([id], Self::map_history_entry).optional()?;

        Ok(entry)
    }

    pub async fn delete_entry(&self, id: i64) -> Result<()> {
        let conn = self.get_connection()?;

        if let Some(entry) = self.get_entry_by_id(id).await? {
            let file_path = self.get_audio_file_path(&entry.file_name);
            if file_path.exists()
                && let Err(e) = fs::remove_file(&file_path)
            {
                error!("Failed to delete audio file {}: {}", entry.file_name, e);
            }
        }

        conn.execute(
            "DELETE FROM transcription_history WHERE id = ?1",
            params![id],
        )?;

        debug!("Deleted history entry with id: {}", id);

        Ok(())
    }
}

fn format_timestamp_title(timestamp: i64) -> String {
    if let Some(utc_datetime) = DateTime::from_timestamp(timestamp, 0) {
        let local_datetime = utc_datetime.with_timezone(&Local);
        local_datetime.format("%B %e, %Y - %l:%M%p").to_string()
    } else {
        format!("Recording {}", timestamp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::{Connection, params};

    fn setup_conn() -> Connection {
        let mut conn = Connection::open_in_memory().expect("open in-memory db");
        migrations()
            .to_latest(&mut conn)
            .expect("migrate to latest");
        conn
    }

    fn insert_entry(conn: &Connection, timestamp: i64, text: &str, post_processed: Option<&str>) {
        conn.execute(
            "INSERT INTO transcription_history (
                file_name,
                timestamp,
                title,
                transcription_text,
                post_processed_text,
                post_process_prompt,
                post_process_requested
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                format!("bespoke-{}.wav", timestamp),
                timestamp,
                format!("Recording {}", timestamp),
                text,
                post_processed,
                Option::<String>::None,
                false,
            ],
        )
        .expect("insert history entry");
    }

    #[test]
    fn count_words_handles_punctuation_and_cjk() {
        assert_eq!(count_words(""), 0);
        assert_eq!(count_words("  ...  "), 0);
        assert_eq!(count_words("Hello, world! It's well-known."), 4);
        assert_eq!(count_words("你好世界"), 4);
        assert_eq!(count_words("Bespoke は すごい"), 5);
    }

    #[test]
    fn usage_stats_migration_backfills_history_without_duration() {
        let mut conn = Connection::open_in_memory().expect("open in-memory db");
        let migrations = migrations();
        migrations.to_version(&mut conn, 4).expect("migrate to v4");
        insert_entry(&conn, 100, "one two three", None);
        insert_entry(&conn, 200, "", None);
        migrations.to_latest(&mut conn).expect("migrate to latest");

        HistoryManager::record_usage_with_conn(&conn, 300, "four five six seven", 2_000, None)
            .expect("record usage");
        HistoryManager::record_usage_with_conn(&conn, 400, "  ", 1_000, None)
            .expect("record usage");

        let days = HistoryManager::get_daily_usage_with_conn(&conn).expect("daily usage");
        let sum = |field: fn(&DailyUsage) -> i64| days.iter().map(field).sum::<i64>();
        assert_eq!(sum(|d| d.words), 7);
        assert_eq!(sum(|d| d.transcriptions), 2);
        assert_eq!(sum(|d| d.timed_words), 4);
        assert_eq!(sum(|d| d.duration_ms), 2_000);
    }

    #[test]
    fn history_app_migration_copies_the_app_from_usage_recorded_with_each_entry() {
        let mut conn = Connection::open_in_memory().expect("open in-memory db");
        let migrations = migrations();
        migrations.to_version(&mut conn, 8).expect("migrate to v8");
        let slack = PasteTarget {
            name: Some("Slack".to_string()),
            bundle_id: Some("com.tinyspeck.slackmacgap".to_string()),
        };
        let codex = PasteTarget {
            name: Some("Codex".to_string()),
            bundle_id: None,
        };
        HistoryManager::record_usage_with_conn(&conn, 100, "one two", 1_000, Some(&slack))
            .expect("record usage");
        insert_entry(&conn, 100, "one two", None);
        HistoryManager::record_usage_with_conn(&conn, 199, "three four", 1_000, Some(&codex))
            .expect("record usage");
        insert_entry(&conn, 200, "three four", None);
        insert_entry(&conn, 201, "", None);
        HistoryManager::record_usage_with_conn(&conn, 298, "five", 1_000, Some(&slack))
            .expect("record usage");
        insert_entry(&conn, 300, "five", None);
        migrations.to_latest(&mut conn).expect("migrate to latest");

        let apps = conn
            .prepare("SELECT app_name, bundle_id FROM transcription_history ORDER BY id")
            .expect("prepare")
            .query_map([], |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                ))
            })
            .expect("query")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("rows");
        assert_eq!(
            apps,
            vec![
                (slack.name.clone(), slack.bundle_id.clone()),
                (codex.name.clone(), None),
                (None, None),
                (None, None),
            ]
        );
    }

    #[test]
    fn dropping_the_saved_column_keeps_starred_entries() {
        let mut conn = Connection::open_in_memory().expect("open in-memory db");
        let migrations = migrations();
        migrations.to_version(&mut conn, 9).expect("migrate to v9");
        conn.execute(
            "INSERT INTO transcription_history (file_name, timestamp, saved, title, transcription_text)
             VALUES ('starred.wav', 100, 1, 'Starred', 'keep me')",
            [],
        )
        .expect("insert starred entry");
        migrations.to_latest(&mut conn).expect("migrate to latest");

        let text: String = conn
            .query_row(
                "SELECT transcription_text FROM transcription_history WHERE file_name = 'starred.wav'",
                [],
                |row| row.get(0),
            )
            .expect("starred entry survives");
        assert_eq!(text, "keep me");
        let has_saved: bool = conn
            .query_row(
                "SELECT COUNT(*) > 0 FROM pragma_table_info('transcription_history') WHERE name = 'saved'",
                [],
                |row| row.get(0),
            )
            .expect("read columns");
        assert!(!has_saved);
    }

    #[test]
    fn daily_usage_counts_apps_and_picks_top_app_by_words() {
        let mut conn = Connection::open_in_memory().expect("open in-memory db");
        migrations()
            .to_latest(&mut conn)
            .expect("migrate to latest");
        let day = 1_788_264_000;
        let next_day = day + 2 * 86_400;
        let record = |timestamp, text, app: Option<&str>| {
            let app = app.map(|name| PasteTarget {
                name: Some(name.to_string()),
                bundle_id: None,
            });
            HistoryManager::record_usage_with_conn(&conn, timestamp, text, 1_000, app.as_ref())
                .expect("record usage");
        };
        // Slack wins on words alone: both have two dictations, and Codex sorts first.
        record(day, "one two three", Some("Slack"));
        record(day + 60, "one two three four", Some("Codex"));
        record(day + 90, "one", Some("Codex"));
        record(day + 120, "one two three", Some("Slack"));
        record(day + 180, "one two three four five", None);
        record(next_day, "one two three", None);

        let days = HistoryManager::get_daily_usage_with_conn(&conn).expect("daily usage");
        assert_eq!(days.len(), 2);
        assert_eq!(days[0].apps_used, 2);
        assert_eq!(days[0].top_app.as_deref(), Some("Slack"));
        assert_eq!(days[1].apps_used, 0);
        assert_eq!(days[1].top_app, None);
    }

    #[test]
    fn daily_captures_sum_each_day_and_pick_top_app_by_count() {
        let mut conn = Connection::open_in_memory().expect("open in-memory db");
        migrations()
            .to_latest(&mut conn)
            .expect("migrate to latest");
        let day = 1_788_264_000;
        let record = |timestamp, duration_ms, marks, app: Option<&str>| {
            let capture = CaptureUsage {
                timestamp,
                duration_ms,
                marks,
                app_name: app.map(str::to_string),
            };
            HistoryManager::record_capture_with_conn(&conn, &capture).expect("record capture");
        };
        record(day, 30_000, 2, Some("Slack"));
        // Ghostty has the longest capture and the most marks, but fewer captures.
        record(day + 60, 60_000, 9, Some("Ghostty"));
        record(day + 120, 20_000, 3, Some("Slack"));
        record(day + 2 * 86_400, 5_000, 1, None);

        let days = HistoryManager::get_daily_captures_with_conn(&conn).expect("daily captures");
        assert_eq!(days.len(), 2);
        assert_eq!(
            (days[0].captures, days[0].duration_ms, days[0].marks),
            (3, 110_000, 14)
        );
        assert_eq!(days[0].top_app.as_deref(), Some("Slack"));
        assert_eq!(days[1].top_app, None);
    }

    #[test]
    fn seed_captures_loads_only_while_none_are_recorded() {
        let mut conn = Connection::open_in_memory().expect("open in-memory db");
        migrations()
            .to_latest(&mut conn)
            .expect("migrate to latest");
        let capture = CaptureUsage {
            timestamp: 1_788_264_000,
            duration_ms: 1_000,
            marks: 1,
            app_name: None,
        };

        let seeded =
            HistoryManager::seed_captures_with_conn(&mut conn, || vec![capture.clone(); 2])
                .expect("seed captures");
        assert_eq!(seeded, 2);
        let seeded = HistoryManager::seed_captures_with_conn(&mut conn, || {
            unreachable!("the table already has captures")
        })
        .expect("seed captures");
        assert_eq!(seeded, 0);
    }

    #[test]
    fn latest_completed_entry_is_the_newest_with_text() {
        let conn = setup_conn();
        let latest = || HistoryManager::get_latest_completed_entry_with_conn(&conn).expect("fetch");
        assert!(latest().is_none());
        insert_entry(&conn, 100, "first", None);
        insert_entry(&conn, 200, "second", Some("processed"));
        insert_entry(&conn, 300, "", None);

        let entry = latest().expect("entry exists");

        assert_eq!(entry.timestamp, 200);
        assert_eq!(entry.transcription_text, "second");
        assert_eq!(entry.post_processed_text.as_deref(), Some("processed"));
    }

    /// A history in a temporary folder with one entry and one recording per timestamp.
    fn manager_with(
        timestamps: impl IntoIterator<Item = i64>,
    ) -> (tempfile::TempDir, HistoryManager) {
        let dir = tempfile::tempdir().expect("temporary folder");
        let manager = HistoryManager {
            app_handle: AppHandle::detached(),
            recordings_dir: dir.path().join("recordings"),
            db_path: dir.path().join("history.db"),
        };
        fs::create_dir(&manager.recordings_dir).expect("create recordings folder");
        let mut conn = manager.get_connection().expect("open db");
        migrations()
            .to_latest(&mut conn)
            .expect("migrate to latest");
        for timestamp in timestamps {
            insert_entry(&conn, timestamp, "text", None);
            fs::write(recording(&manager, timestamp), "audio").expect("write recording");
        }
        (dir, manager)
    }

    fn recording(manager: &HistoryManager, timestamp: i64) -> PathBuf {
        manager.get_audio_file_path(&format!("bespoke-{timestamp}.wav"))
    }

    fn rows(manager: &HistoryManager) -> Vec<String> {
        manager
            .get_connection()
            .expect("open db")
            .prepare("SELECT file_name FROM transcription_history ORDER BY file_name")
            .expect("prepare")
            .query_map([], |row| row.get(0))
            .expect("query")
            .collect::<rusqlite::Result<_>>()
            .expect("rows")
    }

    fn files(manager: &HistoryManager) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&manager.recordings_dir)
            .expect("read recordings")
            .map(|file| file.expect("file").file_name().into_string().expect("name"))
            .collect();
        names.sort();
        names
    }

    fn names(timestamps: &[i64]) -> Vec<String> {
        let mut names: Vec<String> = timestamps
            .iter()
            .map(|timestamp| format!("bespoke-{timestamp}.wav"))
            .collect();
        names.sort();
        names
    }

    /// Write transactions the database has committed, from the change counter in its header.
    fn commits(manager: &HistoryManager) -> u32 {
        let header = fs::read(&manager.db_path).expect("read db");
        u32::from_be_bytes(header[24..28].try_into().expect("four bytes"))
    }

    #[test]
    fn cleanup_by_time_deletes_only_expired_entries_in_one_commit() {
        use crate::settings::RecordingRetentionPeriod as Keep;
        for (keep, days) in [(Keep::Days3, 3), (Keep::Weeks2, 14), (Keep::Months3, 90)] {
            let cutoff = Utc::now().timestamp() - days * 86_400;
            let kept = [cutoff + 60, cutoff + 3_600, cutoff + days * 86_400];
            let expired = (1..=40).map(|i| cutoff - i * 60);
            let (_dir, manager) = manager_with(expired.chain(kept));
            let before = commits(&manager);

            manager.cleanup_by_time(keep).expect("clean up");

            assert_eq!(rows(&manager), names(&kept));
            assert_eq!(files(&manager), names(&kept));
            assert_eq!(commits(&manager), before + 1);
        }
    }

    #[test]
    fn cleanup_by_count_keeps_the_newest_entries() {
        let (_dir, manager) = manager_with([500, 100, 400, 200, 300]);
        manager.cleanup_by_count(5).expect("clean up");
        assert_eq!(rows(&manager).len(), 5);

        manager.cleanup_by_count(2).expect("clean up");
        assert_eq!(rows(&manager), names(&[400, 500]));
        assert_eq!(files(&manager), names(&[400, 500]));

        manager.cleanup_by_count(0).expect("clean up");
        assert!(rows(&manager).is_empty() && files(&manager).is_empty());
    }

    #[test]
    fn cleanup_deletes_the_entry_of_a_missing_or_undeletable_recording() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, manager) = manager_with([100, 200, 300, 400]);
        fs::remove_file(recording(&manager, 100)).expect("remove recording");
        let lock = |flag: &str| {
            let status = std::process::Command::new("/usr/bin/chflags")
                .arg(flag)
                .arg(recording(&manager, 200))
                .status();
            assert!(status.expect("run chflags").success());
        };
        lock("uchg");
        manager.cleanup_by_count(1).expect("clean up");
        lock("nouchg");
        assert_eq!(rows(&manager), names(&[400]));
        assert_eq!(files(&manager), names(&[200, 400]));

        let read_only = |mode| {
            fs::set_permissions(&manager.recordings_dir, fs::Permissions::from_mode(mode))
                .expect("set permissions");
        };
        read_only(0o555);
        manager.cleanup_by_count(0).expect("clean up");
        read_only(0o755);
        assert!(rows(&manager).is_empty());
        assert_eq!(files(&manager), names(&[200, 400]));
    }

    /// A trigger stands in for a full or locked database that fails partway through the rows.
    #[test]
    fn cleanup_keeps_every_entry_and_recording_when_the_database_fails() {
        let (_dir, manager) = manager_with([100, 200, 300, 400]);
        let conn = manager.get_connection().expect("open db");
        conn.execute_batch(
            "CREATE TRIGGER fail BEFORE DELETE ON transcription_history WHEN old.timestamp = 100
             BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        )
        .expect("create trigger");

        assert!(manager.cleanup_by_count(1).is_err());
        assert_eq!(rows(&manager), names(&[100, 200, 300, 400]));
        assert_eq!(files(&manager), names(&[100, 200, 300, 400]));

        conn.execute_batch("DROP TRIGGER fail")
            .expect("drop trigger");
        manager.cleanup_by_count(1).expect("clean up");
        assert_eq!(rows(&manager), names(&[400]));
        assert_eq!(files(&manager), names(&[400]));
    }

    #[test]
    fn cleanup_finishes_what_a_crash_before_its_commit_left() {
        let (_dir, manager) = manager_with([100, 200, 300, 400]);
        for timestamp in [100, 200, 300] {
            fs::remove_file(recording(&manager, timestamp)).expect("remove recording");
        }
        manager.cleanup_by_count(1).expect("clean up");
        assert_eq!(rows(&manager), names(&[400]));
        assert_eq!(files(&manager), names(&[400]));
    }

    #[test]
    fn save_entry_emits_the_entry_and_leaves_expired_ones_to_the_cleanup() {
        let (_dir, manager) = manager_with(1..=20);
        let added = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let heard = std::sync::Arc::clone(&added);
        manager
            .app_handle
            .listen(HistoryUpdatePayload::EVENT, move |event| {
                heard.lock().unwrap().push(event.payload.clone());
            });
        let before = commits(&manager);

        let entry = manager
            .save_entry(
                "new.wav".to_string(),
                "hello".to_string(),
                false,
                None,
                None,
                &PasteTarget::default(),
            )
            .expect("save entry");

        assert_eq!(commits(&manager), before + 1);
        assert_eq!(rows(&manager).len(), 21);
        assert_eq!(files(&manager).len(), 20);
        let added = added.lock().unwrap();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0]["action"], "added");
        assert_eq!(added[0]["entry"]["id"], entry.id);
    }

    #[test]
    fn entries_saved_while_cleanup_runs_survive() {
        let (_dir, manager) = manager_with(1..=300);
        std::thread::scope(|scope| {
            let cleanup = scope.spawn(|| {
                manager.cleanup_by_time(crate::settings::RecordingRetentionPeriod::Days3)
            });
            for i in 0..20 {
                let name = format!("new-{i:02}.wav");
                fs::write(manager.get_audio_file_path(&name), "audio").expect("write recording");
                manager
                    .save_entry(
                        name,
                        "hello".to_string(),
                        false,
                        None,
                        None,
                        &PasteTarget::default(),
                    )
                    .expect("save entry");
            }
            cleanup.join().expect("cleanup thread").expect("clean up");
        });
        let new: Vec<String> = (0..20).map(|i| format!("new-{i:02}.wav")).collect();
        assert_eq!(rows(&manager), new);
        assert_eq!(files(&manager), new);
    }
}
