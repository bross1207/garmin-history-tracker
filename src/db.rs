//! SQLite storage.
//!
//! Two layers:
//!
//! * `raw` keeps every response from Garmin exactly as it arrived, one row
//!   per day, night or activity. It is the source of truth.
//! * `daily`, `sleep`, `hrv`, `activities` and `weight` are tidy tables
//!   built from `raw`, one column per value, which the dashboard reads and
//!   which are convenient to query yourself:
//!
//!       sqlite3 garmin.db "select date, resting_hr from daily order by date desc limit 7"
//!
//! The tidy tables can be rebuilt from `raw` at any time, so improving
//! how a field is read never needs a new download.

use std::path::Path;

use rusqlite::types::{Value as Sql, ValueRef};
use rusqlite::{params, Connection, OptionalExtension};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::extract;
use crate::model::{Activity, Day, Hrv, Sleep, Weight};

pub type DbResult<T> = Result<T, String>;

fn err(error: impl std::fmt::Display) -> String {
    format!("database: {error}")
}

/// A struct stored as one table. Columns are the struct's field names.
pub trait Table: Serialize + DeserializeOwned + Default {
    const NAME: &'static str;
    /// The primary-key field.
    const KEY: &'static str;
    /// The `raw.kind` this table is built from.
    const KIND: &'static str;
    fn from_raw(value: &Value) -> Option<Self>;
}

macro_rules! table {
    ($type:ty, $name:literal, $key:literal, $kind:literal, $extract:path) => {
        impl Table for $type {
            const NAME: &'static str = $name;
            const KEY: &'static str = $key;
            const KIND: &'static str = $kind;
            fn from_raw(value: &Value) -> Option<Self> {
                $extract(value)
            }
        }
    };
}
table!(Day, "daily", "date", "daily", extract::day);
table!(Sleep, "sleep", "date", "sleep", extract::sleep);
table!(Hrv, "hrv", "date", "hrv", extract::hrv);
table!(Activity, "activities", "id", "activity", extract::activity);
table!(Weight, "weight", "date", "weight", extract::weight);

/// Column names of a table, from the fields of its struct.
fn columns<T: Table>() -> Vec<String> {
    match serde_json::to_value(T::default()) {
        Ok(Value::Object(map)) => map.keys().cloned().collect(),
        _ => Vec::new(),
    }
}

fn to_sql(value: &Value) -> Sql {
    match value {
        Value::Null => Sql::Null,
        Value::Bool(flag) => Sql::Integer(*flag as i64),
        Value::Number(number) => match number.as_i64() {
            Some(integer) => Sql::Integer(integer),
            None => Sql::Real(number.as_f64().unwrap_or(0.0)),
        },
        Value::String(text) => Sql::Text(text.clone()),
        other => Sql::Text(other.to_string()),
    }
}

fn from_sql(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(integer) => Value::from(integer),
        ValueRef::Real(real) => Value::from(real),
        ValueRef::Text(text) => Value::from(String::from_utf8_lossy(text).into_owned()),
        ValueRef::Blob(_) => Value::Null,
    }
}

pub struct Db {
    conn: Connection,
}

/// How many rows each table holds, and the dates they span.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Coverage {
    pub table: &'static str,
    pub rows: i64,
    pub first: Option<String>,
    pub last: Option<String>,
}

impl Db {
    pub fn open(path: &Path) -> DbResult<Db> {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder).map_err(err)?;
        }
        let conn = Connection::open(path).map_err(err)?;
        // WAL lets the dashboard read while a sync is writing.
        conn.pragma_update(None, "journal_mode", "WAL").map_err(err)?;
        conn.busy_timeout(std::time::Duration::from_secs(10)).map_err(err)?;
        Db::init(conn)
    }

    #[cfg(test)]
    pub fn in_memory() -> Db {
        Db::init(Connection::open_in_memory().unwrap()).unwrap()
    }

    fn init(conn: Connection) -> DbResult<Db> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS raw (
                 kind TEXT NOT NULL,
                 key TEXT NOT NULL,
                 json TEXT NOT NULL,
                 fetched_at INTEGER NOT NULL,
                 PRIMARY KEY (kind, key)
             );
             CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS activity_files (
                 activity_id INTEGER PRIMARY KEY,
                 fit BLOB NOT NULL,
                 fetched_at INTEGER NOT NULL
             );",
        )
        .map_err(err)?;
        let mut db = Db { conn };
        db.ensure_tables()?;
        Ok(db)
    }

    /// Creates the tidy tables, and rebuilds them from `raw` when their
    /// columns or the extraction rules have changed since they were built.
    fn ensure_tables(&mut self) -> DbResult<()> {
        let stale = self.meta("extract_version")?.and_then(|v| v.parse::<i64>().ok())
            != Some(extract::VERSION)
            || !self.schema_matches::<Day>()?
            || !self.schema_matches::<Sleep>()?
            || !self.schema_matches::<Hrv>()?
            || !self.schema_matches::<Activity>()?
            || !self.schema_matches::<Weight>()?;
        if stale {
            self.rebuild()?;
        }
        Ok(())
    }

    fn schema_matches<T: Table>(&self) -> DbResult<bool> {
        let mut statement =
            self.conn.prepare(&format!("PRAGMA table_info({})", T::NAME)).map_err(err)?;
        let existing: Vec<String> = statement
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(err)?
            .filter_map(Result::ok)
            .collect();
        Ok(existing == columns::<T>())
    }

    /// Drops and recreates every tidy table from the stored responses.
    pub fn rebuild(&mut self) -> DbResult<()> {
        self.rebuild_table::<Day>()?;
        self.rebuild_table::<Sleep>()?;
        self.rebuild_table::<Hrv>()?;
        self.rebuild_table::<Activity>()?;
        self.rebuild_table::<Weight>()?;
        self.set_meta("extract_version", &extract::VERSION.to_string())
    }

    fn rebuild_table<T: Table>(&mut self) -> DbResult<()> {
        let column_list: Vec<String> = columns::<T>()
            .into_iter()
            .map(|column| if column == T::KEY { format!("{column} PRIMARY KEY") } else { column })
            .collect();
        self.conn
            .execute_batch(&format!(
                "DROP TABLE IF EXISTS {name}; CREATE TABLE {name} ({columns});",
                name = T::NAME,
                columns = column_list.join(", ")
            ))
            .map_err(err)?;

        let rows: Vec<T> = {
            let mut statement =
                self.conn.prepare("SELECT json FROM raw WHERE kind = ?1").map_err(err)?;
            let mapped = statement.query_map([T::KIND], |row| row.get::<_, String>(0)).map_err(err)?;
            mapped
                .filter_map(Result::ok)
                .filter_map(|json| serde_json::from_str::<Value>(&json).ok())
                .filter_map(|value| T::from_raw(&value))
                .collect()
        };
        self.upsert(&rows)
    }

    /// Inserts rows, replacing any with the same key.
    fn upsert<T: Table>(&mut self, rows: &[T]) -> DbResult<()> {
        let columns = columns::<T>();
        let sql = format!(
            "INSERT OR REPLACE INTO {} ({}) VALUES ({})",
            T::NAME,
            columns.join(", "),
            vec!["?"; columns.len()].join(", ")
        );
        let transaction = self.conn.transaction().map_err(err)?;
        {
            let mut statement = transaction.prepare(&sql).map_err(err)?;
            for row in rows {
                let Ok(Value::Object(map)) = serde_json::to_value(row) else { continue };
                let values: Vec<Sql> =
                    columns.iter().map(|column| to_sql(map.get(column).unwrap_or(&Value::Null))).collect();
                statement.execute(rusqlite::params_from_iter(values)).map_err(err)?;
            }
        }
        transaction.commit().map_err(err)
    }

    /// Stores responses from Garmin: each entry is kept verbatim in `raw`
    /// under `key_of(entry)` and its tidy row is inserted or replaced.
    /// Returns how many entries produced a row.
    pub fn store<T: Table>(
        &mut self,
        entries: &[&Value],
        key_of: impl Fn(&T) -> String,
        fetched_at: i64,
    ) -> DbResult<usize> {
        let mut rows = Vec::new();
        {
            let transaction = self.conn.transaction().map_err(err)?;
            {
                let mut statement = transaction
                    .prepare("INSERT OR REPLACE INTO raw (kind, key, json, fetched_at) VALUES (?1, ?2, ?3, ?4)")
                    .map_err(err)?;
                for entry in entries {
                    let Some(row) = T::from_raw(entry) else { continue };
                    statement
                        .execute(params![T::KIND, key_of(&row), entry.to_string(), fetched_at])
                        .map_err(err)?;
                    rows.push(row);
                }
            }
            transaction.commit().map_err(err)?;
        }
        self.upsert(&rows)?;
        Ok(rows.len())
    }

    /// Every row of a table, ordered by its key.
    pub fn load<T: Table>(&self) -> DbResult<Vec<T>> {
        let columns = columns::<T>();
        let sql = format!("SELECT {} FROM {} ORDER BY {}", columns.join(", "), T::NAME, T::KEY);
        let mut statement = self.conn.prepare(&sql).map_err(err)?;
        let mapped = statement
            .query_map([], |row| {
                let mut map = Map::new();
                for (index, column) in columns.iter().enumerate() {
                    map.insert(column.clone(), from_sql(row.get_ref(index)?));
                }
                Ok(Value::Object(map))
            })
            .map_err(err)?;
        Ok(mapped
            .filter_map(Result::ok)
            .filter_map(|value| serde_json::from_value::<T>(value).ok())
            .collect())
    }

    pub fn meta(&self, key: &str) -> DbResult<Option<String>> {
        self.conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| row.get(0))
            .optional()
            .map_err(err)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> DbResult<()> {
        self.conn
            .execute("INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)", params![key, value])
            .map(|_| ())
            .map_err(err)
    }

    /// The recorded file of an activity (FIT format), if it has been downloaded.
    pub fn activity_file(&self, activity_id: i64) -> DbResult<Option<Vec<u8>>> {
        self.conn
            .query_row("SELECT fit FROM activity_files WHERE activity_id = ?1", [activity_id], |row| row.get(0))
            .optional()
            .map_err(err)
    }

    pub fn store_activity_file(&self, activity_id: i64, fit: &[u8]) -> DbResult<()> {
        self.conn
            .execute(
                "INSERT OR REPLACE INTO activity_files (activity_id, fit, fetched_at) VALUES (?1, ?2, ?3)",
                params![activity_id, fit, chrono::Utc::now().timestamp()],
            )
            .map(|_| ())
            .map_err(err)
    }

    /// How many activity files are stored, and their total size in bytes.
    pub fn activity_file_totals(&self) -> DbResult<(i64, i64)> {
        self.conn
            .query_row("SELECT COUNT(*), COALESCE(SUM(LENGTH(fit)), 0) FROM activity_files", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .map_err(err)
    }

    pub fn coverage(&self) -> DbResult<Vec<Coverage>> {
        let mut out = Vec::new();
        for (table, column) in [
            (Day::NAME, "date"),
            (Sleep::NAME, "date"),
            (Hrv::NAME, "date"),
            (Activity::NAME, "date"),
            (Weight::NAME, "date"),
        ] {
            let coverage = self
                .conn
                .query_row(
                    &format!("SELECT COUNT(*), MIN({column}), MAX({column}) FROM {table}"),
                    [],
                    |row| Ok(Coverage { table, rows: row.get(0)?, first: row.get(1)?, last: row.get(2)? }),
                )
                .map_err(err)?;
            out.push(coverage);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use serde_json::json;

    fn day_json(date: &str, resting: i64, steps: i64) -> Value {
        json!({"calendarDate": date, "heartRate": {"restingValue": resting},
               "movement": {"steps": {"value": steps, "goal": 10000}}})
    }

    #[test]
    fn stores_and_loads_rows_in_key_order() {
        let mut db = Db::in_memory();
        let entries = [day_json("2026-12-16", 51, 8000), day_json("2026-12-14", 53, 4000), json!({"no": "date"})];
        let refs: Vec<&Value> = entries.iter().collect();
        let stored = db.store::<Day>(&refs, |d| d.date.to_string(), 100).unwrap();
        assert_eq!(stored, 2);

        let days: Vec<Day> = db.load().unwrap();
        assert_eq!(days.len(), 2);
        assert_eq!(days[0].date, NaiveDate::from_ymd_opt(2026, 12, 14).unwrap());
        assert_eq!(days[1].resting_hr, Some(51.0));
        assert_eq!(days[1].steps, Some(8000.0));
        assert_eq!(days[1].stress_avg, None);

        // Storing the same day again replaces it instead of duplicating.
        let update = day_json("2026-12-16", 50, 9500);
        db.store::<Day>(&[&update], |d| d.date.to_string(), 200).unwrap();
        let days: Vec<Day> = db.load().unwrap();
        assert_eq!(days.len(), 2);
        assert_eq!(days[1].resting_hr, Some(50.0));
        assert_eq!(days[1].steps, Some(9500.0));
    }

    #[test]
    fn stores_every_kind_of_row() {
        let mut db = Db::in_memory();
        let activity = json!({"activityId": 77, "activityName": "Ride", "startTimeLocal": "2026-12-16 14:31:02",
                              "activityType": {"typeKey": "road_biking"}, "distance": 21769.35, "duration": 3435.1});
        db.store::<Activity>(&[&activity], |a| a.id.to_string(), 1).unwrap();
        let sleep = json!({"calendarDate": "2026-12-16", "sleepTimeSeconds": 26040, "sleepScores": {"overall": {"value": 82}}});
        db.store::<Sleep>(&[&sleep], |s| s.date.to_string(), 1).unwrap();
        let hrv = json!({"calendarDate": "2026-12-16", "lastNightAvg": 47, "status": "BALANCED"});
        db.store::<Hrv>(&[&hrv], |h| h.date.to_string(), 1).unwrap();
        let weight = json!({"calendarDate": "2026-12-16", "weight": 76.2});
        db.store::<Weight>(&[&weight], |w| w.date.to_string(), 1).unwrap();

        let rides: Vec<Activity> = db.load().unwrap();
        assert_eq!((rides[0].id, rides[0].name.as_str(), rides[0].type_key.as_str()), (77, "Ride", "road_biking"));
        assert_eq!(rides[0].start_local, "2026-12-16 14:31:02");
        assert_eq!(rides[0].distance_m, Some(21769.35));
        assert_eq!(db.load::<Sleep>().unwrap()[0].score, Some(82.0));
        assert_eq!(db.load::<Hrv>().unwrap()[0].status.as_deref(), Some("BALANCED"));
        assert_eq!(db.load::<Weight>().unwrap()[0].kg, Some(76.2));

        let coverage = db.coverage().unwrap();
        let activities = coverage.iter().find(|c| c.table == "activities").unwrap();
        assert_eq!((activities.rows, activities.first.as_deref()), (1, Some("2026-12-16")));
        assert_eq!(coverage.iter().find(|c| c.table == "daily").unwrap().rows, 0);
    }

    #[test]
    fn rebuilds_tidy_tables_from_raw_responses() {
        let mut db = Db::in_memory();
        let entry = day_json("2026-12-16", 51, 8000);
        db.store::<Day>(&[&entry], |d| d.date.to_string(), 1).unwrap();

        // Simulate an older build that created the table with other columns.
        db.conn.execute_batch("DROP TABLE daily; CREATE TABLE daily (date PRIMARY KEY, old_column);").unwrap();
        assert!(!db.schema_matches::<Day>().unwrap());
        db.ensure_tables().unwrap();
        assert!(db.schema_matches::<Day>().unwrap());
        assert_eq!(db.load::<Day>().unwrap()[0].resting_hr, Some(51.0));

        // A changed extraction version also triggers a rebuild.
        db.conn.execute("DELETE FROM daily", []).unwrap();
        db.set_meta("extract_version", "0").unwrap();
        db.ensure_tables().unwrap();
        assert_eq!(db.load::<Day>().unwrap().len(), 1);
    }

    #[test]
    fn meta_values_round_trip() {
        let db = Db::in_memory();
        assert_eq!(db.meta("last_sync").unwrap(), None);
        db.set_meta("last_sync", "123").unwrap();
        db.set_meta("last_sync", "456").unwrap();
        assert_eq!(db.meta("last_sync").unwrap().as_deref(), Some("456"));
    }

    #[test]
    fn opens_a_file_database_and_keeps_data_between_opens() {
        let folder = std::env::temp_dir().join(format!("garmin-dash-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let path = folder.join("nested").join("garmin.db");
        {
            let mut db = Db::open(&path).unwrap();
            let entry = day_json("2026-12-16", 51, 8000);
            db.store::<Day>(&[&entry], |d| d.date.to_string(), 1).unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(db.load::<Day>().unwrap().len(), 1);
        drop(db);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
