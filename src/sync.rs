//! Downloads new data from Garmin into the database, on a background
//! thread, reporting progress to the UI.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;

use chrono::{Duration, Local, NaiveDate};
use serde_json::Value;

use crate::api::{self, Api, ApiError};
use crate::db::Db;
use crate::extract::items as entries;
use crate::model::{Activity, Day, Hrv, Sleep, Weight};

/// Days fetched the first time, before any history is asked for.
pub const FIRST_SYNC_DAYS: i64 = 90;
/// Recent days re-fetched on every sync, because Garmin keeps revising
/// them (today is incomplete; sleep and HRV land in the morning).
const OVERLAP_DAYS: i64 = 3;
const ACTIVITY_PAGE: usize = 50;
/// Safety stop for the activity list: 400 pages is 20,000 activities.
const MAX_ACTIVITY_PAGES: usize = 400;

pub type Wake = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Range {
    /// From the last synced day (minus a small overlap) to today.
    Recent,
    /// The last N days, however much is already stored.
    LastDays(i64),
}

#[derive(Debug, Clone, PartialEq)]
pub enum SyncEvent {
    Started { from: NaiveDate, to: NaiveDate },
    Progress { label: String, done: usize, total: usize },
    /// A part failed but the sync carried on.
    Warning(String),
    Finished(Result<Summary, String>),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    pub days: usize,
    pub nights: usize,
    pub hrv: usize,
    pub activities: usize,
    pub weights: usize,
    pub requests: u32,
    pub warnings: usize,
}

/// Splits `[from, to]` into consecutive windows of at most `max_days`
/// days, both ends inclusive.
pub fn windows(from: NaiveDate, to: NaiveDate, max_days: i64) -> Vec<(NaiveDate, NaiveDate)> {
    let mut out = Vec::new();
    let mut start = from;
    while start <= to {
        let end = (start + Duration::days(max_days.max(1) - 1)).min(to);
        out.push((start, end));
        start = end + Duration::days(1);
    }
    out
}

/// The dates a sync should cover.
pub fn date_range(range: Range, last_synced: Option<NaiveDate>, today: NaiveDate) -> (NaiveDate, NaiveDate) {
    let from = match (range, last_synced) {
        (Range::LastDays(days), _) => today - Duration::days(days.max(1) - 1),
        (Range::Recent, Some(last)) => (last - Duration::days(OVERLAP_DAYS)).min(today),
        (Range::Recent, None) => today - Duration::days(FIRST_SYNC_DAYS - 1),
    };
    (from, today)
}

/// Starts a sync on a new thread. Setting `cancel` stops it between
/// requests. Events arrive on `events`; `wake` is called after each.
pub fn spawn(db_path: PathBuf, range: Range, events: Sender<SyncEvent>, wake: Wake, cancel: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let send = |event: SyncEvent| {
            let _ = events.send(event);
            wake();
        };
        let result = run(&db_path, range, &send, &cancel);
        send(SyncEvent::Finished(result));
    });
}

fn run(
    db_path: &std::path::Path,
    range: Range,
    send: &dyn Fn(SyncEvent),
    cancel: &AtomicBool,
) -> Result<Summary, String> {
    let (key, _source) = api::find_key().map_err(|e| e.to_string())?;
    let base = api::base_url().map_err(|e| e.to_string())?;
    let mut api = Api::new(base, key);
    let mut db = Db::open(db_path)?;

    let today = Local::now().date_naive();
    let last_synced = db
        .meta("last_synced_date")?
        .and_then(|text| NaiveDate::parse_from_str(&text, "%Y-%m-%d").ok());
    let (from, to) = date_range(range, last_synced, today);
    send(SyncEvent::Started { from, to });

    let mut sync = Job { api: &mut api, db: &mut db, send, cancel, summary: Summary::default() };
    sync.all(from, to)?;
    let mut summary = sync.summary;
    summary.requests = api.requests;

    db.set_meta("last_synced_date", &to.to_string())?;
    db.set_meta("last_sync_unix", &chrono::Utc::now().timestamp().to_string())?;
    let earliest = db
        .meta("earliest_synced_date")?
        .and_then(|text| NaiveDate::parse_from_str(&text, "%Y-%m-%d").ok());
    if earliest.is_none_or(|earliest| from < earliest) {
        db.set_meta("earliest_synced_date", &from.to_string())?;
    }
    Ok(summary)
}

struct Job<'a> {
    api: &'a mut Api,
    db: &'a mut Db,
    send: &'a dyn Fn(SyncEvent),
    cancel: &'a AtomicBool,
    summary: Summary,
}

impl Job<'_> {
    fn check_cancelled(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) {
            Err("Sync stopped.".into())
        } else {
            Ok(())
        }
    }

    /// A failed request either stops the sync (bad key, no network) or is
    /// noted and skipped (one endpoint Garmin won't serve).
    fn tolerate(&mut self, what: &str, result: Result<Value, ApiError>) -> Result<Option<Value>, String> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.is_fatal() => Err(error.to_string()),
            Err(error) => {
                self.summary.warnings += 1;
                (self.send)(SyncEvent::Warning(format!("{what}: {error}")));
                Ok(None)
            }
        }
    }

    fn all(&mut self, from: NaiveDate, to: NaiveDate) -> Result<(), String> {
        let now = chrono::Utc::now().timestamp();
        let daily = windows(from, to, 90);
        let sleep = windows(from, to, 28);
        let hrv = windows(from, to, 28);
        let weight = windows(from, to, 180);
        // The activity list is paged, so its request count isn't known yet.
        let total = 1 + daily.len() + sleep.len() + hrv.len() + weight.len() + 1;
        let mut done = 0;
        let mut step = |sync: &Job, label: String| {
            (sync.send)(SyncEvent::Progress { label, done, total });
            done += 1;
        };

        // Profile settings: only the measurement system is used.
        step(self, "Profile settings".into());
        self.check_cancelled()?;
        let reply = self.api.get("/userprofile-service/userprofile/settings", &[]);
        if let Some(settings) = self.tolerate("Profile settings", reply)?
            && let Some(system) = settings["measurementSystem"].as_str() {
                self.db.set_meta("measurement_system", system)?;
            }

        for (start, end) in daily {
            step(self, format!("Daily summaries {start} to {end}"));
            self.check_cancelled()?;
            let reply = self.api.get(
                "/usersummary-service/v2/dailysummaries",
                &[("startDate", start.to_string()), ("endDate", end.to_string())],
            );
            if let Some(response) = self.tolerate("Daily summaries", reply)? {
                self.summary.days +=
                    self.db.store::<Day>(&entries(&response, &["data"]), |d| d.date.to_string(), now)?;
            }
        }

        for (start, end) in sleep {
            step(self, format!("Sleep {start} to {end}"));
            self.check_cancelled()?;
            let reply = self.api.get(
                "/sleep-service/sleep/dailySleepSummariesByDate",
                &[("startDate", start.to_string()), ("endDate", end.to_string())],
            );
            if let Some(response) = self.tolerate("Sleep", reply)? {
                self.summary.nights += self.db.store::<Sleep>(
                    &entries(&response, &["dailySleepSummaries", "data"]),
                    |s| s.date.to_string(),
                    now,
                )?;
            }
        }

        for (start, end) in hrv {
            step(self, format!("HRV {start} to {end}"));
            self.check_cancelled()?;
            let reply = self.api.get(&format!("/hrv-service/hrv/daily/{start}/{end}"), &[]);
            if let Some(response) = self.tolerate("HRV", reply)? {
                self.summary.hrv +=
                    self.db.store::<Hrv>(&entries(&response, &["hrvSummaries"]), |h| h.date.to_string(), now)?;
            }
        }

        for (start, end) in weight {
            step(self, format!("Weight {start} to {end}"));
            self.check_cancelled()?;
            let reply = self.api.get(&format!("/weight-service/weight/all/{start}/{end}"), &[]);
            if let Some(response) = self.tolerate("Weight", reply)? {
                self.summary.weights += self.db.store::<Weight>(
                    &entries(&response, &["dateWeightList", "data"]),
                    |w| w.date.to_string(),
                    now,
                )?;
            }
        }

        step(self, "Activities".into());
        let mut offset = 0;
        for page in 0..MAX_ACTIVITY_PAGES {
            self.check_cancelled()?;
            if page > 0 {
                (self.send)(SyncEvent::Progress {
                    label: format!("Activities ({} so far)", self.summary.activities),
                    done: total - 1,
                    total,
                });
            }
            let reply = self.api.get(
                "/activitylist-service/activities/search/activities",
                &[
                    ("start", offset.to_string()),
                    ("limit", ACTIVITY_PAGE.to_string()),
                    ("startDate", from.to_string()),
                    ("endDate", to.to_string()),
                ],
            );
            let Some(response) = self.tolerate("Activities", reply)? else { break };
            let page_entries = entries(&response, &["activities", "data"]);
            // Garmin may return fewer than asked for mid-list, so only an
            // empty page means the end.
            if page_entries.is_empty() {
                break;
            }
            offset += page_entries.len();
            self.summary.activities +=
                self.db.store::<Activity>(&page_entries, |a| a.id.to_string(), now)?;
        }
        (self.send)(SyncEvent::Progress { label: "Done".into(), done: total, total });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, month, day).unwrap()
    }

    #[test]
    fn splits_ranges_into_inclusive_windows() {
        assert_eq!(windows(d(12, 1), d(12, 1), 28), [(d(12, 1), d(12, 1))]);
        assert_eq!(windows(d(12, 1), d(12, 28), 28), [(d(12, 1), d(12, 28))]);
        assert_eq!(windows(d(12, 1), d(12, 29), 28), [(d(12, 1), d(12, 28)), (d(12, 29), d(12, 29))]);
        let many = windows(d(1, 1), d(12, 17), 28);
        assert_eq!(many.len(), 13);
        assert_eq!(many[0].0, d(1, 1));
        assert_eq!(many.last().unwrap().1, d(12, 17));
        for pair in many.windows(2) {
            assert_eq!(pair[1].0, pair[0].1 + Duration::days(1)); // no gaps, no overlap
            assert!((pair[0].1 - pair[0].0).num_days() <= 27);
        }
        assert!(windows(d(12, 2), d(12, 1), 28).is_empty());
    }

    #[test]
    fn chooses_the_dates_to_sync() {
        let today = d(12, 17);
        // First ever sync: the last 90 days, counting today.
        assert_eq!(date_range(Range::Recent, None, today), (d(9, 19), today));
        // Later syncs: from the last synced day, minus the overlap.
        assert_eq!(date_range(Range::Recent, Some(d(12, 15)), today), (d(12, 12), today));
        assert_eq!(date_range(Range::Recent, Some(today), today), (d(12, 14), today));
        // Asking for history ignores what is already stored.
        assert_eq!(date_range(Range::LastDays(365), Some(d(12, 15)), today).0, NaiveDate::from_ymd_opt(2025, 12, 18).unwrap());
        assert_eq!(date_range(Range::LastDays(1), None, today), (today, today));
    }
}
