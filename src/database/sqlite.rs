/*
Chronokeep Portal - RFID Tag Reading Software
Copyright (C) 2026 James Sentinella

This program is free software: you can redistribute it and/or modify
it under the terms of the GNU Affero General Public License as published by
the Free Software Foundation, either version 3 of the License, or
(at your option) any later version.

This program is distributed in the hope that it will be useful,
but WITHOUT ANY WARRANTY; without even the implied warranty of
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
GNU Affero General Public License for more details.

You should have received a copy of the GNU Affero General Public License
along with this program.  If not, see <https://www.gnu.org/licenses/>.
 */

use crate::control::SETTING_AUTO_REMOTE;
use crate::objects::{setting, read};
use crate::network::api::{self, API_TYPE_CHRONOKEEP_REMOTE, API_TYPE_CHRONOKEEP_REMOTE_SELF};
use crate::database::DBError;
use crate::reader;

use std::env;
use std::path::PathBuf;
use std::str::FromStr;

#[cfg(test)]
pub(crate) mod tests;

const DATABASE_URI: &str = "./chronokeep-portal.sqlite";

const DATABASE_VERSION_SETTING: &str = "PORTAL_DATABASE_VERSION";
const DATABASE_VERSION: u16 = 9;

/// The chip_reads columns read_from_row expects, in order.
const READ_COLUMNS: &str = "chip_id, chip, seconds, milliseconds, reader_seconds, reader_milliseconds, antenna, reader, rssi, uploaded, ident_type, kind";

fn read_from_row(row: &rusqlite::Row) -> rusqlite::Result<read::Read> {
    Ok(read::Read::new(
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
    ).with_type(row.get(10)?, row.get(11)?))
}

const DATABASE_PATH_ENV: &str = "PORTAL_DATABASE_PATH";

/// Which Remote API each read has been sent to: one row per read and API.
const READ_UPLOADS_TABLE: &str = "CREATE TABLE IF NOT EXISTS read_uploads (
        chip_id INTEGER NOT NULL,
        api_id INTEGER NOT NULL,
        PRIMARY KEY (chip_id, api_id)
    ) WITHOUT ROWID;";
const READ_UPLOADS_INDEX: &str = "CREATE INDEX IF NOT EXISTS read_uploads_api ON read_uploads (api_id);";

/// When uploading to each Remote API was on, which is while auto upload and the API
/// were both turned on. A period has the reads saved after `after_chip_id`, up to and
/// including `through_chip_id`, or every later one while it's still NULL. It goes by ids since
/// portal's clock can be wrong, or be set during a race. The times are only for people.
const UPLOAD_PERIODS_TABLE: &str = "CREATE TABLE IF NOT EXISTS upload_periods (
        period_id INTEGER PRIMARY KEY AUTOINCREMENT,
        api_id INTEGER NOT NULL,
        after_chip_id INTEGER NOT NULL,
        through_chip_id INTEGER,
        started_at BIGINT NOT NULL,
        ended_at BIGINT
    );";
const UPLOAD_PERIODS_INDEX: &str = "CREATE INDEX IF NOT EXISTS upload_periods_api ON upload_periods (api_id);";

/// True for a read in `c` that was saved while uploading to the API in ?1 was on.
const IN_UPLOAD_PERIOD: &str = "EXISTS (SELECT 1 FROM upload_periods p WHERE p.api_id = ?1
        AND c.chip_id > p.after_chip_id AND (p.through_chip_id IS NULL OR c.chip_id <= p.through_chip_id))";

/// The id of the newest read there's been, even if it was deleted.
const NEWEST_READ: &str = "COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'chip_reads'), 0)";

/// Sets chip_reads.uploaded to 1 for reads sent to at least one Remote API and to
/// every Remote API that is turned on and was being uploaded to when they were saved, and
/// to 0 for the rest. Has no WHERE, so one can be added.
const REFRESH_UPLOADED: &str = "UPDATE chip_reads SET uploaded = CASE
        WHEN EXISTS (SELECT 1 FROM read_uploads u WHERE u.chip_id = chip_reads.chip_id)
            AND NOT EXISTS (
                SELECT 1 FROM results_api a WHERE a.enabled = 1 AND EXISTS (
                    SELECT 1 FROM upload_periods p WHERE p.api_id = a.api_id AND chip_reads.chip_id > p.after_chip_id
                    AND (p.through_chip_id IS NULL OR chip_reads.chip_id <= p.through_chip_id)
                ) AND NOT EXISTS (
                    SELECT 1 FROM read_uploads u WHERE u.chip_id = chip_reads.chip_id AND u.api_id = a.api_id
                )
            )
        THEN 1 ELSE 0 END";

fn path_or_default(path: Option<String>) -> PathBuf {
    PathBuf::from(path.filter(|p| !p.trim().is_empty()).unwrap_or(String::from(DATABASE_URI)))
}

pub struct SQLite {
    conn: rusqlite::Connection,
}

/// Run VACUUM at startup once at least this percent of the database is unused.
const COMPACT_FREE_PERCENT: i64 = 10;

/// What SQLite::compact did.
#[derive(Debug)]
pub struct CompactResult {
    pub removed_upload_records: usize,
    pub vacuumed: bool,
    /// Database size in bytes before and after.
    pub size_before: i64,
    pub size_after: i64,
}

struct TempReader {
    id: i64,
    nickname: String,
    kind: String,
    ip_address: String,
    port: u16,
    auto_connect: u8,
}

impl SQLite {
    pub fn new() -> Result<SQLite, DBError> {
        match rusqlite::Connection::open(SQLite::path()) {
            Ok(c) => Ok(SQLite { conn: c }),
            Err(e) => Err(DBError::ConnectionError(e.to_string()))
        }
    }

    /// Where the database is: PORTAL_DATABASE_PATH, or DATABASE_URI if that isn't set.
    pub fn path() -> PathBuf {
        path_or_default(env::var(DATABASE_PATH_ENV).ok())
    }

    /// The most recently saved reads, newest first, with their database id.
    /// Used by the web page.
    pub fn get_recent_reads(&self, limit: usize) -> Result<Vec<read::Read>, DBError> {
        let mut stmt = match self.conn.prepare(&format!("SELECT {READ_COLUMNS} FROM chip_reads ORDER BY chip_id DESC LIMIT ?1;")) {
            Ok(stmt) => stmt,
            Err(e) => return Err(DBError::ConnectionError(e.to_string()))
        };
        let results = match stmt.query_map(
            [limit as i64],
            read_from_row) {
                Ok(r) => r,
                Err(e) => return Err(DBError::DataRetrievalError(e.to_string()))
            };
        let mut output: Vec<read::Read> = Vec::new();
        for row in results {
            match row {
                Ok(r) => output.push(r),
                Err(e) => return Err(DBError::DataRetrievalError(e.to_string()))
            }
        }
        Ok(output)
    }

    /// Startup upkeep, run once the database is set up and before anything else uses
    /// it. Removes upload records whose read or API is gone, switches the database
    /// to auto vacuum if it isn't already (which needs a full VACUUM once), and
    /// otherwise runs VACUUM only when at least COMPACT_FREE_PERCENT of the file is
    /// unused, to spare the SD card a full rewrite on every start.
    pub fn compact(&mut self) -> Result<CompactResult, DBError> {
        let removed = self.conn.execute(
            "DELETE FROM read_uploads
                WHERE chip_id NOT IN (SELECT chip_id FROM chip_reads)
                OR api_id NOT IN (SELECT api_id FROM results_api);",
            []
        ).map_err(|e| DBError::DataDeletionError(e.to_string()))?;
        let before = self.file_size()?;
        let auto_vacuum: i64 = self.conn.pragma_query_value(None, "auto_vacuum", |r| r.get(0))
            .map_err(|e| DBError::DataRetrievalError(e.to_string()))?;
        let free_pages: i64 = self.conn.pragma_query_value(None, "freelist_count", |r| r.get(0))
            .map_err(|e| DBError::DataRetrievalError(e.to_string()))?;
        let pages: i64 = self.conn.pragma_query_value(None, "page_count", |r| r.get(0))
            .map_err(|e| DBError::DataRetrievalError(e.to_string()))?;
        // 1 is FULL.
        let switch = auto_vacuum != 1;
        let vacuum = switch || (pages > 0 && free_pages * 100 >= pages * COMPACT_FREE_PERCENT);
        if switch {
            self.conn.pragma_update(None, "auto_vacuum", "FULL")
                .map_err(|e| DBError::ConnectionError(e.to_string()))?;
        }
        if vacuum {
            self.conn.execute_batch("VACUUM;")
                .map_err(|e| DBError::DataInsertionError(e.to_string()))?;
        }
        Ok(CompactResult {
            removed_upload_records: removed,
            vacuumed: vacuum,
            size_before: before,
            size_after: self.file_size()?,
        })
    }

    /// Size of the database in bytes.
    fn file_size(&self) -> Result<i64, DBError> {
        let pages: i64 = self.conn.pragma_query_value(None, "page_count", |r| r.get(0))
            .map_err(|e| DBError::DataRetrievalError(e.to_string()))?;
        let page_size: i64 = self.conn.pragma_query_value(None, "page_size", |r| r.get(0))
            .map_err(|e| DBError::DataRetrievalError(e.to_string()))?;
        Ok(pages * page_size)
    }

    /// Whether the database was there before portal opened it. Before, this always
    /// looked for it at DATABASE_URI, so with PORTAL_DATABASE_PATH set every start
    /// looked like the first one, and restored the backup over the real database.
    pub fn already_exists() -> bool {
        SQLite::path().try_exists().unwrap_or(false)
    }

    fn update(&mut self, old_version: u16, new_version: u16) -> Result<(), DBError> {
        if old_version < new_version {
            if old_version < 2 && new_version >= 2 {
                if let Err(e) = self.update_to_v2() {
                    return Err(e)
                }
            }
            if old_version < 3 && new_version >= 3 {
                if let Err(e) = self.update_to_v3() {
                    return Err(e)
                }
            }
            if old_version < 4 && new_version >= 4 {
                if let Err(e) = self.update_to_v4() {
                    return Err(e)
                }
            }
            if old_version < 5 && new_version >= 5 {
                if let Err(e) = self.update_to_v5() {
                    return Err(e)
                }
            }
            if old_version < 6 && new_version >= 6 {
                if let Err(e) = self.update_to_v6() {
                    return Err(e)
                }
            }
            if old_version < 7 && new_version >= 7 {
                if let Err(e) = self.update_to_v7() {
                    return Err(e)
                }
            }
            if old_version < 8 && new_version >= 8 {
                self.update_to_v8()?;
            }
            if old_version < 9 && new_version >= 9 {
                self.update_to_v9()?;
            }
        } else if new_version < old_version {
            return Err(DBError::DatabaseTooNew(String::from("database version is newer than our known version")))
        }
        return Ok(())
    }

    /// Adds upload_periods. Reads from before this aren't in one, so they're only
    /// uploaded when someone asks for a time range. If uploading is on, a period starts now.
    fn update_to_v9(&mut self) -> Result<(), DBError> {
        let tx = self.conn.transaction().map_err(|e| DBError::ConnectionError(e.to_string()))?;
        for update in [UPLOAD_PERIODS_TABLE, UPLOAD_PERIODS_INDEX] {
            tx.execute(update, ()).map_err(|e| DBError::DataInsertionError(e.to_string()))?;
        }
        SQLite::refresh_upload_periods(&tx)?;
        tx.execute(
            "INSERT INTO settings (setting, value) VALUES (?1, ?2);",
            (DATABASE_VERSION_SETTING, "9")
        ).map_err(|e| DBError::DataInsertionError(e.to_string()))?;
        tx.commit().map_err(|e| DBError::DataInsertionError(e.to_string()))
    }

    /// For when auto upload or a Remote API changes: starts a period for each API that
    /// uploading just turned on for, and ends the ones of those it turned off for.
    fn refresh_upload_periods(conn: &rusqlite::Connection) -> Result<(), DBError> {
        let now = chrono::Utc::now().timestamp();
        let on = "SELECT api_id FROM results_api WHERE enabled = 1
            AND EXISTS (SELECT 1 FROM settings WHERE setting = ?2 AND lower(value) = 'true')";
        conn.execute(
            &format!("UPDATE upload_periods SET through_chip_id = {NEWEST_READ}, ended_at = ?1
                WHERE through_chip_id IS NULL AND api_id NOT IN ({on});"),
            (now, SETTING_AUTO_REMOTE)
        ).map_err(|e| DBError::DataInsertionError(e.to_string()))?;
        conn.execute(
            &format!("INSERT INTO upload_periods (api_id, after_chip_id, started_at)
                SELECT api_id, {NEWEST_READ}, ?1 FROM ({on})
                WHERE api_id NOT IN (SELECT api_id FROM upload_periods WHERE through_chip_id IS NULL);"),
            (now, SETTING_AUTO_REMOTE)
        ).map_err(|e| DBError::DataInsertionError(e.to_string()))?;
        Ok(())
    }

    /// The reads saved while uploading to the API was on, oldest first, whether or not
    /// it has them.
    pub fn get_reads_while_uploading(&self, api_id: i64) -> Result<Vec<read::Read>, DBError> {
        let mut stmt = self.conn.prepare(&format!("SELECT {READ_COLUMNS} FROM chip_reads c WHERE {IN_UPLOAD_PERIOD} ORDER BY chip_id;"))
            .map_err(|e| DBError::ConnectionError(e.to_string()))?;
        let rows = stmt.query_map([api_id], read_from_row)
            .map_err(|e| DBError::DataRetrievalError(e.to_string()))?;
        rows.collect::<rusqlite::Result<Vec<read::Read>>>()
            .map_err(|e| DBError::DataRetrievalError(e.to_string()))
    }

    /// Stores each read's identifier type (chip or bib) and kind (reader or
    /// manual), which were lost before, so manual bib reads uploaded as chip reads.
    /// Existing reads keep the old values, chip and reader.
    fn update_to_v8(&mut self) -> Result<(), DBError> {
        let tx = self.conn.transaction().map_err(|e| DBError::ConnectionError(e.to_string()))?;
        for update in [
            "ALTER TABLE chip_reads ADD COLUMN ident_type VARCHAR(10) NOT NULL DEFAULT 'chip';",
            "ALTER TABLE chip_reads ADD COLUMN kind VARCHAR(10) NOT NULL DEFAULT 'reader';",
        ] {
            tx.execute(update, ()).map_err(|e| DBError::DataInsertionError(e.to_string()))?;
        }
        tx.execute(
            "INSERT INTO settings (setting, value) VALUES (?1, ?2);",
            (DATABASE_VERSION_SETTING, "8")
        ).map_err(|e| DBError::DataInsertionError(e.to_string()))?;
        tx.commit().map_err(|e| DBError::DataInsertionError(e.to_string()))?;
        Ok(())
    }

    /// Adds read_uploads, which records each Remote API a read was sent to. Reads
    /// already marked uploaded count as sent to every Remote API that is turned on;
    /// any that are turned off get every read once turned back on.
    fn update_to_v7(&mut self) -> Result<(), DBError> {
        if let Ok(tx) = self.conn.transaction() {
            let updates = [
                READ_UPLOADS_TABLE,
                READ_UPLOADS_INDEX,
                "INSERT OR IGNORE INTO read_uploads (chip_id, api_id)
                    SELECT r.chip_id, a.api_id FROM chip_reads r, results_api a
                    WHERE r.uploaded = 1 AND a.enabled = 1;",
            ];
            for table in updates {
                if let Err(e) = tx.execute(table, ()) {
                    return Err(DBError::DataInsertionError(e.to_string()))
                }
            }
            if let Err(e) = tx.execute(
                "INSERT INTO settings (setting, value) VALUES (?1, ?2);",
                (DATABASE_VERSION_SETTING, "7")
            ) {
                return Err(DBError::DataInsertionError(e.to_string()))
            }
            if let Err(e) = tx.commit() {
                return Err(DBError::DataInsertionError(e.to_string()))
            }
            return Ok(())
        }
        Err(DBError::ConnectionError(String::from("unable to start transaction")))
    }

    /// For when the Remote APIs change: forgets what was sent to APIs that no longer
    /// exist and when uploading to them was on, then recomputes every read's uploaded flag.
    fn forget_removed_apis(&mut self) -> Result<(), DBError> {
        self.conn.execute("DELETE FROM read_uploads WHERE api_id NOT IN (SELECT api_id FROM results_api);", [])
            .map_err(|e| DBError::DataDeletionError(e.to_string()))?;
        self.conn.execute("DELETE FROM upload_periods WHERE api_id NOT IN (SELECT api_id FROM results_api);", [])
            .map_err(|e| DBError::DataDeletionError(e.to_string()))?;
        self.conn.execute(&format!("{REFRESH_UPLOADED};"), [])
            .map_err(|e| DBError::DataInsertionError(e.to_string()))?;
        Ok(())
    }

    /// Saving an API as new replaces one with the same address and key, so the new one
    /// keeps when uploading to it was on. Otherwise reads still waiting for it would
    /// never be sent.
    fn keep_upload_periods(&self, replaced: Option<i64>, id: i64) -> Result<(), DBError> {
        let Some(replaced) = replaced else { return Ok(()) };
        self.conn.execute("UPDATE upload_periods SET api_id=?1 WHERE api_id=?2;", [id, replaced])
            .map_err(|e| DBError::DataInsertionError(e.to_string()))?;
        Ok(())
    }

    fn update_to_v6(&mut self) -> Result<(), DBError> {
        if let Ok(tx) = self.conn.transaction() {
            let updates = [
                "ALTER TABLE results_api ADD COLUMN enabled INTEGER NOT NULL DEFAULT 1;",
                "ALTER TABLE results_api ADD COLUMN heartbeat INTEGER NOT NULL DEFAULT 0;",
                "ALTER TABLE results_api ADD COLUMN device_name VARCHAR(10) NOT NULL DEFAULT '';",
            ];
            for table in updates {
                if let Err(e) = tx.execute(table, ()) {
                    return Err(DBError::DataInsertionError(e.to_string()))
                }
            }
            if let Err(e) = tx.execute(
                "INSERT INTO settings (setting, value) VALUES (?1, ?2);",
                (DATABASE_VERSION_SETTING, "6")
            ) {
                return Err(DBError::DataInsertionError(e.to_string()))
            }
            if let Err(e) = tx.commit() {
                return Err(DBError::DataInsertionError(e.to_string()))
            }
            return Ok(())
        }
        Err(DBError::ConnectionError(String::from("unable to start transaction")))
    }

    fn update_to_v5(&mut self) -> Result<(), DBError> {
        if let Ok(tx) = self.conn.transaction() {
            let updates = [
                "DROP TABLE participants;",
                "DROP TABLE bibchip;",
                "DROP TABLE sightings;",
            ];
            for table in updates {
                if let Err(e) = tx.execute(table, ()) {
                    return Err(DBError::DataInsertionError(e.to_string()))
                }
            }
            if let Err(e) = tx.execute(
                "DELETE FROM results_api WHERE kind <> ?1 AND kind <> ?2;",
                (API_TYPE_CHRONOKEEP_REMOTE, API_TYPE_CHRONOKEEP_REMOTE_SELF
            )) {
                    return Err(DBError::DataInsertionError(e.to_string()))
            }
            if let Err(e) = tx.execute(
                "INSERT INTO settings (setting, value) VALUES (?1, ?2);",
                (DATABASE_VERSION_SETTING, "5")
            ) {
                return Err(DBError::DataInsertionError(e.to_string()))
            }
            if let Err(e) = tx.commit() {
                return Err(DBError::DataInsertionError(e.to_string()))
            }
            return Ok(())
        }
        Err(DBError::ConnectionError(String::from("unable to start transaction")))
    }

    fn update_to_v4(&mut self) -> Result<(), DBError> {
        if let Ok(tx) = self.conn.transaction() {
            let updates = [
                "ALTER TABLE participants DROP COLUMN age;",
                "ALTER TABLE participants ADD COLUMN birthdate VARCHAR(50) NOT NULL DEFAULT '';",
            ];
            for table in updates {
                if let Err(e) = tx.execute(table, ()) {
                    return Err(DBError::DataInsertionError(e.to_string()))
                }
            }
            if let Err(e) = tx.execute(
                "INSERT INTO settings (setting, value) VALUES (?1, ?2);",
                (DATABASE_VERSION_SETTING, "4")
            ) {
                return Err(DBError::DataInsertionError(e.to_string()))
            }
            if let Err(e) = tx.commit() {
                return Err(DBError::DataInsertionError(e.to_string()))
            }
            return Ok(())
        }
        Err(DBError::ConnectionError(String::from("unable to start transaction")))
    }

    fn update_to_v3(&mut self) -> Result<(), DBError> {
        if let Ok(tx) = self.conn.transaction() {
            let updates = [
                "CREATE TABLE IF NOT EXISTS bibchip (
                    bib VARCHAR(50),
                    chip VARCHAR(100),
                    UNIQUE (bib, chip) ON CONFLICT REPLACE,
                    UNIQUE (chip) ON CONFLICT REPLACE
                );",
                "CREATE TABLE IF NOT EXISTS participants_new (
                    part_id INTEGER PRIMARY KEY AUTOINCREMENT,
                    bib VARCHAR(50) NOT NULL,
                    first VARCHAR(50) NOT NULL,
                    last VARCHAR(75) NOT NULL,
                    age INTEGER NOT NULL DEFAULT 0,
                    gender VARCHAR(10) NOT NULL DEFAULT 'u',
                    age_group VARCHAR(100) NOT NULL,
                    distance VARCHAR(75) NOT NULL,
                    anonymous SMALLINT NOT NULL DEFAULT 0,
                    UNIQUE (bib) ON CONFLICT REPLACE
                );",
                "INSERT INTO bibchip SELECT bib, part_chip FROM participants;",
                "INSERT INTO participants_new SELECT part_id, bib, first, last, age, gender, age_group, distance, anonymous FROM participants;",
                "DROP TABLE participants;",
                "ALTER TABLE participants_new RENAME TO participants;"
            ];
            for table in updates {
                if let Err(e) = tx.execute(table, ()) {
                    return Err(DBError::DataInsertionError(e.to_string()))
                }
            }
            if let Err(e) = tx.execute(
                "INSERT INTO settings (setting, value) VALUES (?1, ?2);",
                (DATABASE_VERSION_SETTING, "3")
            ) {
                return Err(DBError::DataInsertionError(e.to_string()))
            }
            if let Err(e) = tx.commit() {
                return Err(DBError::DataInsertionError(e.to_string()))
            }
            return Ok(())
        }
        Err(DBError::ConnectionError(String::from("unable to start transaction")))
    }

    fn update_to_v2(&mut self) -> Result<(), DBError> {
        if let Ok(tx) = self.conn.transaction() {
            let updates = [
                "ALTER TABLE chip_reads ADD COLUMN reader_seconds BIGINT NOT NULL DEFAULT 0;",
                "ALTER TABLE chip_reads ADD COLUMN reader_milliseconds INTEGER NOT NULL DEFAULT 0;"
            ];
            for table in updates {
                if let Err(e) = tx.execute(table, ()) {
                    return Err(DBError::DataInsertionError(e.to_string()))
                }
            }
            if let Err(e) = tx.execute(
                "INSERT INTO settings (setting, value) VALUES (?1, ?2);",
                (DATABASE_VERSION_SETTING, "2")
            ) {
                return Err(DBError::DataInsertionError(e.to_string()))
            }
            if let Err(e) = tx.commit() {
                return Err(DBError::DataInsertionError(e.to_string()))
            }
            return Ok(())
        }
        Err(DBError::ConnectionError(String::from("unable to start transaction")))
    }

    fn make_tables(&mut self) -> Result<(), DBError> {
        if let Ok(tx) = self.conn.transaction() {
            let database_tables = [
                "CREATE TABLE IF NOT EXISTS results_api (
                    api_id INTEGER PRIMARY KEY AUTOINCREMENT,
                    nickname VARCHAR(75),
                    kind VARCHAR(50),
                    token VARCHAR(100),
                    uri VARCHAR(150),
                    enabled INTEGER NOT NULL DEFAULT 1,
                    heartbeat INTEGER NOT NULL DEFAULT 0,
                    device_name VARCHAR(10) NOT NULL DEFAULT '',
                    UNIQUE (nickname) ON CONFLICT REPLACE,
                    UNIQUE (uri, token) ON CONFLICT REPLACE
                );",
                "CREATE TABLE IF NOT EXISTS readers (
                    reader_id INTEGER PRIMARY KEY AUTOINCREMENT,
                    nickname VARCHAR(75) NOT NULL,
                    kind VARCHAR(50) NOT NULL,
                    ip_address VARCHAR(100) NOT NULL,
                    port INTEGER NOT NULL,
                    auto_connect INTEGER NOT NULL DEFAULT 0,
                    UNIQUE (nickname) ON CONFLICT REPLACE
                );",
                "CREATE TABLE IF NOT EXISTS chip_reads (
                    chip_id INTEGER PRIMARY KEY AUTOINCREMENT,
                    chip VARCHAR(100) NOT NULL,
                    seconds BIGINT NOT NULL,
                    milliseconds INTEGER NOT NULL,
                    reader_seconds BIGINT NOT NULL,
                    reader_milliseconds INTEGER NOT NULL,
                    antenna INTEGER,
                    reader VARCHAR(75),
                    rssi VARCHAR(10),
                    uploaded SMALLINT NOT NULL DEFAULT 0,
                    ident_type VARCHAR(10) NOT NULL DEFAULT 'chip',
                    kind VARCHAR(10) NOT NULL DEFAULT 'reader',
                    UNIQUE (chip, seconds, milliseconds) ON CONFLICT IGNORE
                );",
                READ_UPLOADS_TABLE,
                READ_UPLOADS_INDEX,
                UPLOAD_PERIODS_TABLE,
                UPLOAD_PERIODS_INDEX,
            ];
            for table in database_tables {
                if let Err(e) = tx.execute(table, ()) {
                    return Err(DBError::DataInsertionError(e.to_string()))
                }
            }
            if let Err(e) = tx.execute(
                "INSERT INTO settings (setting, value) VALUES (?1, ?2);",
                (DATABASE_VERSION_SETTING, DATABASE_VERSION.to_string())
            ) {
                return Err(DBError::DataInsertionError(e.to_string()))
            }
            if let Err(e) = tx.commit() {
                return Err(DBError::DataInsertionError(e.to_string()))
            }
            return Ok(())
        }
        Err(DBError::ConnectionError(String::from("unable to start transaction")))
    }
}

impl super::Database for SQLite {
    // Setup
    fn setup(&mut self) -> Result<(), DBError> {
        // Give space from deleted rows back to the file system as each change is
        // saved. This only takes effect on a new, empty database; compact() switches
        // an existing one over.
        if let Err(e) = self.conn.pragma_update(None, "auto_vacuum", "FULL") {
            return Err(DBError::ConnectionError(e.to_string()))
        }
        // If our settings table doesn't exist we run into an error we
        // can't check for when we try to retrieve the database version value.
        match self.conn.execute(
            "CREATE TABLE IF NOT EXISTS settings (
                setting VARCHAR NOT NULL,
                value VARCHAR NOT NULL,
                UNIQUE (setting) ON CONFLICT REPLACE
            );",
            []
        ) {
            Ok(_) => {},
            Err(e) => return Err(DBError::DataInsertionError(e.to_string()))
        }
        // Get the results of the version check.
        // This could cause issues if the UNIQUE trait on settings.setting fails.
        match self.conn.query_row("SELECT setting, value FROM settings WHERE setting=?1;",
            [DATABASE_VERSION_SETTING],
            |row| {
                Ok(setting::Setting::new(row.get(0)?, row.get(1)?))
        }) {
            Ok(it) => {
                if let Ok(v) = u16::from_str(&it.value()) {
                    return self.update(v, DATABASE_VERSION)
                }
                return Err(DBError::DataRetrievalError(String::from("error parsing version value")))
            },
            Err(rusqlite::Error::QueryReturnedNoRows) => {
                return self.make_tables()
            },
            Err(err) => return Err(DBError::DataRetrievalError(format!("{}",err)))
        };
    }

    // Settings
    fn set_setting(&mut self, setting: &setting::Setting) -> Result<setting::Setting, DBError> {
        // Block until we can do something.
        let res = self.conn.execute(
            "INSERT INTO settings (setting, value) VALUES (?1, ?2);",
            (setting.name(), setting.value()),
        );
        match res {
            Ok(_) => {
                if setting.name() == SETTING_AUTO_REMOTE {
                    SQLite::refresh_upload_periods(&self.conn)?;
                }
                return Ok(setting::Setting::new(
                    String::from(setting.name()),
                    String::from(setting.value())))
            },
            Err(e) => return Err(DBError::DataInsertionError(e.to_string()))
        }
    }

    fn get_setting(&self, name: &str) -> Result<setting::Setting, DBError> {
        match self.conn.query_row("SELECT setting, value FROM settings WHERE setting=?1;",
            [name],
            |row| {
                Ok(setting::Setting::new(row.get(0)?, row.get(1)?))
        }) {
            Ok(it) => return Ok(it),
            Err(rusqlite::Error::QueryReturnedNoRows) => return Err(DBError::NotFound),
            Err(err) => return Err(DBError::DataRetrievalError(err.to_string())),
        };
    }

    // Readers
    fn save_reader(&mut self, reader: &reader::Reader) -> Result<i64, DBError> {
        match reader.kind() {
            reader::READER_KIND_ZEBRA => {},
            reader::READER_KIND_IMPINJ => return Err(DBError::DataInsertionError(String::from("not yet implemented"))),
            reader::READER_KIND_RFID => return Err(DBError::DataInsertionError(String::from("not yet implemented"))),
            _ => return Err(DBError::DataInsertionError(String::from("unknown reader kind specified")))
        }
        // if our id is set to a number greater than 0 we should be updating
        if reader.id() > 0 {
            match self.conn.execute(
                "UPDATE readers SET nickname=?1, kind=?2, ip_address=?3, port=?4, auto_connect=?5 WHERE reader_id=?6;",
                (reader.nickname(), reader.kind(), reader.ip_address(), reader.port(), reader.auto_connect(), reader.id()),
            ) {
                // Removed (say, by another client) since it was opened for editing. Added
                // as new: before, this said it was saved when nothing was.
                Ok(0) => {},
                Ok(_) => return Ok(reader.id()),
                Err(e) => return Err(DBError::DataInsertionError(e.to_string()))
            }
        }
        // otherwise add a new reader
        match self.conn.execute(
            "INSERT INTO readers (nickname, kind, ip_address, port, auto_connect) VALUES (?1, ?2, ?3, ?4, ?5);",
            (reader.nickname(), reader.kind(), reader.ip_address(), reader.port(), reader.auto_connect()),
        ) {
            Ok(_) => return Ok(self.conn.last_insert_rowid()),
            Err(e) => return Err(DBError::DataInsertionError(e.to_string()))
        }
    }

    fn get_reader(&self, id: &i64) -> Result<reader::Reader, DBError> {
        match self.conn.query_row("SELECT reader_id, nickname, kind, ip_address, port, auto_connect FROM readers WHERE reader_id=?1;",
            [id],
            |row| {
                Ok(TempReader {
                    id: row.get(0)?,
                    nickname: row.get(1)?,
                    kind: row.get(2)?,
                    ip_address: row.get(3)?,
                    port: row.get(4)?,
                    auto_connect: row.get(5)?,
                })
        }) {
            Ok(r) => {
                match reader::Reader::new_no_repeaters(
                    r.id,
                    r.kind,
                    r.nickname,
                    r.ip_address,
                    r.port,
                    r.auto_connect
                ) {
                    Ok(output) => return Ok(output),
                    Err(e) => return Err(DBError::DataRetrievalError(e.to_string()))
                }
            },
            Err(rusqlite::Error::QueryReturnedNoRows) => return Err(DBError::NotFound),
            Err(e) => return Err(DBError::DataRetrievalError(e.to_string())),
        };
    }

    fn get_readers(&self) -> Result<Vec<reader::Reader>, DBError> {
        let mut stmt = match self.conn.prepare("SELECT reader_id, nickname, kind, ip_address, port, auto_connect FROM readers;") {
            Ok(stmt) => stmt,
            Err(e) => return Err(DBError::ConnectionError(e.to_string()))
        };
        let results = match stmt.query_map([],
            |row| {
                Ok(TempReader {
                    id: row.get(0)?,
                    nickname: row.get(1)?,
                    kind: row.get(2)?,
                    ip_address: row.get(3)?,
                    port: row.get(4)?,
                    auto_connect: row.get(5)?
                })
            }) {
                Ok(r) => r,
                Err(e) => return Err(DBError::DataRetrievalError(e.to_string()))
            };
        let mut output: Vec<reader::Reader> = Vec::new();
        for row in results {
            match row {
                Ok(r) => {
                    match reader::Reader::new_no_repeaters(
                        r.id,
                        r.kind,
                        r.nickname,
                        r.ip_address,
                        r.port,
                        r.auto_connect
                    ) {
                        Ok(reader) => {
                            output.push(reader);
                        }
                        Err(e) => return Err(e)
                    }
                },
                Err(e) => return Err(DBError::DataRetrievalError(e.to_string()))
            }
        }
        Ok(output)
    }

    fn delete_reader(&mut self, id: &i64) -> Result<usize, DBError> {
        match self.conn.execute("DELETE FROM readers WHERE reader_id=?1", [id]) {
            Ok(num) => return Ok(num),
            Err(e) => return Err(DBError::DataDeletionError(e.to_string()))
        }
    }

    // Results API
    fn save_api(&mut self, api: &api::Api) -> Result<i64, DBError> {
        match api.kind() {
            api::API_TYPE_CHRONOKEEP_REMOTE |
            api::API_TYPE_CHRONOKEEP_REMOTE_SELF =>
            {},
            _ => return Err(DBError::DataInsertionError(String::from("invalid kind specified")))
        }
        if api.id() > 0 {
            // Pointing an API at another server (or account) means what was sent
            // before doesn't count there.
            let previous: Option<(String, String)> = self.conn.query_row(
                "SELECT uri, token FROM results_api WHERE api_id=?1",
                [api.id()],
                |row| Ok((row.get(0)?, row.get(1)?))
            ).ok();
            if let Some((uri, token)) = previous {
                if uri != api.uri() || token != api.token() {
                    self.conn.execute("DELETE FROM read_uploads WHERE api_id=?1", [api.id()])
                        .map_err(|e| DBError::DataDeletionError(e.to_string()))?;
                }
            }
            match self.conn.execute(
                "UPDATE results_api SET
                        nickname=?1, 
                        kind=?2, 
                        token=?3, 
                        uri=?4, 
                        enabled=?5,
                        heartbeat=?7,
                        device_name=?8
                    WHERE api_id=?6",
                (api.nickname(), api.kind(), api.token(), api.uri(), api.enabled(), api.id(), api.heartbeat(), api.device_name()))
            {
                // Removed since it was opened for editing, so it's added as new below.
                Ok(0) => {},
                Ok(_) => {
                    // Saving can replace another API with the same name, or the same
                    // URI and token, and turning one on or off changes which reads
                    // count as uploaded.
                    self.forget_removed_apis()?;
                    SQLite::refresh_upload_periods(&self.conn)?;
                    return Ok(api.id())
                },
                Err(e) => return Err(DBError::DataInsertionError(e.to_string()))
            }
        }
        let replaced: Option<i64> = self.conn.query_row(
            "SELECT api_id FROM results_api WHERE uri=?1 AND token=?2",
            [api.uri(), api.token()],
            |row| row.get(0)
        ).ok();
        match self.conn.execute(
            "INSERT INTO results_api (
                    nickname,
                    kind,
                    token,
                    uri,
                    enabled,
                    heartbeat,
                    device_name
                ) VALUES (?1,?2,?3,?4,?5,?6,?7);",
            (api.nickname(), api.kind(), api.token(), api.uri(), api.enabled(), api.heartbeat(), api.device_name())
        ) {
            Ok(_) => {
                let id = self.conn.last_insert_rowid();
                self.keep_upload_periods(replaced, id)?;
                self.forget_removed_apis()?;
                SQLite::refresh_upload_periods(&self.conn)?;
                return Ok(id)
            },
            Err(e) => return Err(DBError::DataInsertionError(e.to_string()))
        }
    }

    fn get_apis(&self) -> Result<Vec<api::Api>, DBError> {
        let mut stmt = match self.conn.prepare("SELECT api_id, nickname, kind, token, uri, enabled, heartbeat, device_name FROM results_api;") {
            Ok(stmt) => stmt,
            Err(e) => return Err(DBError::ConnectionError(e.to_string()))
        };
        let results = match stmt.query_map(
            [],
            |row|{
                Ok(api::Api::new(
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?
                ))
            }) {
                Ok(r) => r,
                Err(e) => return Err(DBError::DataRetrievalError(e.to_string()))
            };
        let mut output: Vec<api::Api> = Vec::new();
        for row in results {
            match row {
                Ok(r) => {
                    match r.kind() {
                        api::API_TYPE_CHRONOKEEP_REMOTE |
                        api::API_TYPE_CHRONOKEEP_REMOTE_SELF =>
                        {
                            output.push(r)
                        },
                        _ => return Err(DBError::DataRetrievalError(String::from("invalid api type")))
                    }
                },
                Err(e) => return Err(DBError::DataRetrievalError(e.to_string()))
            }
        }
        return Ok(output);
    }

    fn delete_api(&mut self, id: &i64) -> Result<usize, DBError> {
        let num = match self.conn.execute("DELETE FROM results_api WHERE api_id=?1", [id]) {
            Ok(num) => num,
            Err(e) => return Err(DBError::DataRetrievalError(e.to_string()))
        };
        self.forget_removed_apis()?;
        Ok(num)
    }

    // Reads
    fn save_reads(&mut self, reads: &Vec<read::Read>) -> Result<usize, DBError> {
        if let Ok(tx) = self.conn.transaction() {
            let mut count = 0;
            for r in reads {
                match tx.execute(
                    "INSERT INTO chip_reads (
                            chip, 
                            seconds,
                            milliseconds,
                            reader_seconds,
                            reader_milliseconds,
                            antenna,
                            reader,
                            rssi,
                            uploaded,
                            ident_type,
                            kind
                        ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11);",
                    (r.chip(), r.seconds(), r.milliseconds(), r.reader_seconds(), r.reader_milliseconds(), r.antenna(), r.reader(), r.rssi(), r.uploaded(), r.ident_type(), r.kind())
                ) {
                    Ok(val) => count = count + val,
                    Err(e) => return Err(DBError::DataInsertionError(e.to_string()))
                }
            }
            if let Err(e) = tx.commit() {
                return Err(DBError::DataInsertionError(e.to_string()));
            }
            return Ok(count);
        }
        return Err(DBError::ConnectionError(String::from("error starting transaction")));
    }

    fn get_reads(&self, start: i64, end: i64) -> Result<Vec<read::Read>, DBError> {
        let mut stmt = match self.conn.prepare(&format!("SELECT {READ_COLUMNS} FROM chip_reads WHERE seconds >= ?1 AND seconds <= ?2;")) {
            Ok(stmt) => stmt,
            Err(e) => return Err(DBError::ConnectionError(e.to_string()))
        };
        let results = match stmt.query_map(
            [start, end],
            read_from_row) {
                Ok(r) => r,
                Err(e) => return Err(DBError::DataRetrievalError(e.to_string()))
            };
        let mut output: Vec<read::Read> = Vec::new();
        for row in results {
            match row {
                Ok(r) => {
                    output.push(r);
                },
                Err(e) => return Err(DBError::DataRetrievalError(e.to_string()))
            }
        }
        return Ok(output);
    }

    fn get_all_reads(&self) -> Result<Vec<read::Read>, DBError> {
        let mut stmt = match self.conn.prepare(&format!("SELECT {READ_COLUMNS} FROM chip_reads;")) {
            Ok(stmt) => stmt,
            Err(e) => return Err(DBError::ConnectionError(e.to_string()))
        };
        let results = match stmt.query_map(
            [],
            read_from_row) {
                Ok(r) => r,
                Err(e) => return Err(DBError::DataRetrievalError(e.to_string()))
            };
        let mut output: Vec<read::Read> = Vec::new();
        for row in results {
            match row {
                Ok(r) => {
                    output.push(r);
                },
                Err(e) => return Err(DBError::DataRetrievalError(e.to_string()))
            }
        }
        return Ok(output);
    }

    fn delete_reads(&mut self, start: i64, end: i64) -> Result<usize, DBError> {
        // One transaction, so a read and its upload records always go together.
        let tx = self.conn.transaction().map_err(|e| DBError::ConnectionError(e.to_string()))?;
        tx.execute(
            "DELETE FROM read_uploads WHERE chip_id IN (SELECT chip_id FROM chip_reads WHERE seconds >= ?1 AND seconds <= ?2);",
            [start, end]
        ).map_err(|e| DBError::DataDeletionError(e.to_string()))?;
        let num = tx.execute(
            "DELETE FROM chip_reads WHERE seconds >= ?1 AND seconds <= ?2;",
            [start, end]
        ).map_err(|e| DBError::DataDeletionError(e.to_string()))?;
        tx.commit().map_err(|e| DBError::DataDeletionError(e.to_string()))?;
        Ok(num)
    }

    fn delete_all_reads(&mut self) -> Result<usize, DBError> {
        let tx = self.conn.transaction().map_err(|e| DBError::ConnectionError(e.to_string()))?;
        tx.execute("DELETE FROM read_uploads;", [])
            .map_err(|e| DBError::DataDeletionError(e.to_string()))?;
        let num = tx.execute("DELETE FROM chip_reads;", [])
            .map_err(|e| DBError::DataDeletionError(e.to_string()))?;
        tx.commit().map_err(|e| DBError::DataDeletionError(e.to_string()))?;
        Ok(num)
    }

    fn get_not_uploaded_reads(&self) -> Result<Vec<read::Read>, DBError> {       
        let mut stmt = match self.conn.prepare(&format!("SELECT {READ_COLUMNS} FROM chip_reads WHERE uploaded=?1;")) {
            Ok(stmt) => stmt,
            Err(e) => return Err(DBError::ConnectionError(e.to_string()))
        };
        let results = match stmt.query_map(
            [read::READ_UPLOADED_FALSE],
            read_from_row) {
                Ok(r) => r,
                Err(e) => return Err(DBError::DataRetrievalError(e.to_string()))
            };
        let mut output: Vec<read::Read> = Vec::new();
        for row in results {
            match row {
                Ok(r) => {
                    output.push(r);
                },
                Err(e) => return Err(DBError::DataRetrievalError(e.to_string()))
            }
        }
        return Ok(output);
    }

    fn reset_reads_upload(&mut self) -> Result<usize, DBError> {
        if let Err(e) = self.conn.execute("DELETE FROM read_uploads;", []) {
            return Err(DBError::DataDeletionError(e.to_string()))
        }
        match self.conn.execute(
            "UPDATE chip_reads SET uploaded=?1;",
            [read::READ_UPLOADED_FALSE]
        ) {
            Ok(num) => Ok(num),
            Err(e) => Err(DBError::DataInsertionError(e.to_string()))
        }
    }

    fn update_reads_status(&mut self, reads: &Vec<read::Read>) -> Result<usize, DBError> {
        if let Ok(tx) = self.conn.transaction() {
            let mut count = 0;
            for r in reads {
                match tx.execute(
                    "UPDATE chip_reads SET
                            uploaded=?1
                            WHERE chip_id=?2;",
                    (r.uploaded(), r.id())
                ) {
                    Ok(_) => count += 1,
                    Err(e) => return Err(DBError::DataInsertionError(e.to_string()))
                }
            }
            if let Err(e) = tx.commit() {
                return Err(DBError::DataInsertionError(e.to_string()));
            }
            return Ok(count);
        }
        return Err(DBError::ConnectionError(String::from("error starting transaction")));
    }

    fn get_reads_not_uploaded_to(&self, api_id: i64, limit: usize) -> Result<Vec<read::Read>, DBError> {
        self.get_reads_not_uploaded_to_after(api_id, 0, limit)
    }

    fn get_reads_not_uploaded_to_after(&self, api_id: i64, after_id: i64, limit: usize) -> Result<Vec<read::Read>, DBError> {
        // Starts at after_id on the primary key, so reads already dealt with aren't
        // looked at again.
        let mut stmt = match self.conn.prepare(&format!("SELECT {READ_COLUMNS}
                FROM chip_reads c
                WHERE c.chip_id > ?2
                AND {IN_UPLOAD_PERIOD}
                AND NOT EXISTS (SELECT 1 FROM read_uploads u WHERE u.chip_id = c.chip_id AND u.api_id = ?1)
                ORDER BY chip_id LIMIT ?3;")) {
            Ok(stmt) => stmt,
            Err(e) => return Err(DBError::ConnectionError(e.to_string()))
        };
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let results = match stmt.query_map(
            [api_id, after_id, limit],
            read_from_row) {
                Ok(r) => r,
                Err(e) => return Err(DBError::DataRetrievalError(e.to_string()))
            };
        let mut output: Vec<read::Read> = Vec::new();
        for row in results {
            match row {
                Ok(r) => output.push(r),
                Err(e) => return Err(DBError::DataRetrievalError(e.to_string()))
            }
        }
        Ok(output)
    }

    fn mark_reads_uploaded_to(&mut self, api_id: i64, reads: &Vec<read::Read>) -> Result<usize, DBError> {
        if let Ok(tx) = self.conn.transaction() {
            let mut count = 0;
            {
                let mut insert = match tx.prepare("INSERT OR IGNORE INTO read_uploads (chip_id, api_id) VALUES (?1, ?2);") {
                    Ok(stmt) => stmt,
                    Err(e) => return Err(DBError::DataInsertionError(e.to_string()))
                };
                let mut refresh = match tx.prepare(&format!("{REFRESH_UPLOADED} WHERE chip_id = ?1;")) {
                    Ok(stmt) => stmt,
                    Err(e) => return Err(DBError::DataInsertionError(e.to_string()))
                };
                for r in reads {
                    match insert.execute([r.id(), api_id]) {
                        Ok(n) => count += n,
                        Err(e) => return Err(DBError::DataInsertionError(e.to_string()))
                    }
                    if let Err(e) = refresh.execute([r.id()]) {
                        return Err(DBError::DataInsertionError(e.to_string()))
                    }
                }
            }
            if let Err(e) = tx.commit() {
                return Err(DBError::DataInsertionError(e.to_string()));
            }
            return Ok(count);
        }
        Err(DBError::ConnectionError(String::from("error starting transaction")))
    }
}
