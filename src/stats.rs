//! Calculations over the stored rows: averages, weekly totals, comparisons.
//! Pure functions, no UI and no database.

use std::collections::BTreeMap;

use chrono::{Datelike, Duration, NaiveDate};

use crate::model::{Activity, Sport};

/// A dated value: one point on a chart.
pub type Point = (NaiveDate, f64);

/// The dated values of one field, skipping days without one.
pub fn series<T>(rows: &[T], date: impl Fn(&T) -> NaiveDate, value: impl Fn(&T) -> Option<f64>) -> Vec<Point> {
    rows.iter().filter_map(|row| Some((date(row), value(row)?))).collect()
}

/// Trailing average over `window_days` calendar days, one point per input
/// point. Needs at least `min_points` values in the window, so a single
/// reading after a gap doesn't pose as a trend.
pub fn rolling_mean(points: &[Point], window_days: i64, min_points: usize) -> Vec<Point> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut sum = 0.0;
    for (index, &(date, value)) in points.iter().enumerate() {
        sum += value;
        while (date - points[start].0).num_days() >= window_days {
            sum -= points[start].1;
            start += 1;
        }
        let count = index + 1 - start;
        if count >= min_points.max(1) {
            out.push((date, sum / count as f64));
        }
    }
    out
}

/// Mean of the values dated within `[from, to]`.
pub fn mean_between(points: &[Point], from: NaiveDate, to: NaiveDate) -> Option<f64> {
    let values: Vec<f64> = points.iter().filter(|(d, _)| *d >= from && *d <= to).map(|(_, v)| *v).collect();
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

/// The most recent point on or before `day`.
pub fn latest_on_or_before(points: &[Point], day: NaiveDate) -> Option<Point> {
    points.iter().rev().find(|(date, _)| *date <= day).copied()
}

/// A recent average against the longer run before it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Comparison {
    /// Mean of the last 7 days up to and including `as_of`.
    pub recent: f64,
    /// Mean of the 28 days before those.
    pub baseline: Option<f64>,
}

impl Comparison {
    pub fn delta(&self) -> Option<f64> {
        self.baseline.map(|baseline| self.recent - baseline)
    }
}

pub fn compare(points: &[Point], as_of: NaiveDate) -> Option<Comparison> {
    let recent = mean_between(points, as_of - Duration::days(6), as_of)?;
    let baseline = mean_between(points, as_of - Duration::days(34), as_of - Duration::days(7));
    Some(Comparison { recent, baseline })
}

/// Monday of the week containing `date`.
pub fn week_start(date: NaiveDate) -> NaiveDate {
    date - Duration::days(date.weekday().num_days_from_monday() as i64)
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Totals {
    pub count: usize,
    pub duration_s: f64,
    pub distance_m: f64,
    pub elevation_m: f64,
    pub load: f64,
    pub calories: f64,
}

impl Totals {
    fn add(&mut self, activity: &Activity) {
        self.count += 1;
        self.duration_s += activity.duration_s.unwrap_or(0.0);
        self.distance_m += activity.distance_m.unwrap_or(0.0);
        self.elevation_m += activity.elevation_gain_m.unwrap_or(0.0);
        self.load += activity.training_load.unwrap_or(0.0);
        self.calories += activity.calories.unwrap_or(0.0);
    }
}

/// One week of training, split by sport.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Week {
    pub start: NaiveDate,
    pub by_sport: BTreeMap<Sport, Totals>,
}

impl Week {
    pub fn total(&self) -> Totals {
        self.by_sport.values().fold(Totals::default(), |mut sum, t| {
            sum.count += t.count;
            sum.duration_s += t.duration_s;
            sum.distance_m += t.distance_m;
            sum.elevation_m += t.elevation_m;
            sum.load += t.load;
            sum.calories += t.calories;
            sum
        })
    }
}

/// Every week from `from` to `to` inclusive, oldest first, including
/// weeks with no activity (so a chart shows the gaps).
pub fn weekly(activities: &[Activity], from: NaiveDate, to: NaiveDate) -> Vec<Week> {
    let mut weeks: BTreeMap<NaiveDate, Week> = BTreeMap::new();
    let mut start = week_start(from);
    while start <= to {
        weeks.insert(start, Week { start, by_sport: BTreeMap::new() });
        start += Duration::days(7);
    }
    for activity in activities {
        if let Some(week) = weeks.get_mut(&week_start(activity.date)) {
            week.by_sport.entry(activity.sport()).or_default().add(activity);
        }
    }
    weeks.into_values().collect()
}

/// Totals per sport for activities dated within `[from, to]`.
pub fn totals_between(activities: &[Activity], from: NaiveDate, to: NaiveDate) -> BTreeMap<Sport, Totals> {
    let mut totals: BTreeMap<Sport, Totals> = BTreeMap::new();
    for activity in activities.iter().filter(|a| a.date >= from && a.date <= to) {
        totals.entry(activity.sport()).or_default().add(activity);
    }
    totals
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, day).unwrap()
    }

    #[test]
    fn rolling_mean_uses_calendar_days_not_point_counts() {
        let points = vec![(d(1), 10.0), (d(2), 20.0), (d(3), 30.0), (d(10), 100.0), (d(11), 50.0)];
        let avg = rolling_mean(&points, 7, 1);
        assert_eq!(avg[0], (d(1), 10.0));
        assert_eq!(avg[2], (d(3), 20.0));
        // Dec 10 is more than a week after Dec 3: the window holds only itself.
        assert_eq!(avg[3], (d(10), 100.0));
        assert_eq!(avg[4], (d(11), 75.0));

        // Requiring 3 readings hides the thin spots.
        let strict = rolling_mean(&points, 7, 3);
        assert_eq!(strict, vec![(d(3), 20.0)]);
        assert!(rolling_mean(&[], 7, 1).is_empty());
    }

    #[test]
    fn rolling_mean_window_is_exactly_n_days() {
        // 8 consecutive days of 1..=8: the 7-day mean on day 8 covers days 2..=8.
        let points: Vec<Point> = (1..=8).map(|i| (d(i), i as f64)).collect();
        let avg = rolling_mean(&points, 7, 1);
        assert_eq!(avg[6].1, 4.0); // days 1..=7
        assert_eq!(avg[7].1, 5.0); // days 2..=8
    }

    #[test]
    fn compares_last_week_with_the_four_weeks_before() {
        // Flat 60 for 28 days, then 53 for the last 7.
        let start = NaiveDate::from_ymd_opt(2026, 11, 1).unwrap();
        let points: Vec<Point> = (0..35)
            .map(|i| (start + Duration::days(i), if i < 28 { 60.0 } else { 53.0 }))
            .collect();
        let as_of = start + Duration::days(34);
        let comparison = compare(&points, as_of).unwrap();
        assert_eq!(comparison.recent, 53.0);
        assert_eq!(comparison.baseline, Some(60.0));
        assert_eq!(comparison.delta(), Some(-7.0));

        // Only recent data: no baseline, no delta.
        let short = compare(&points[30..], as_of).unwrap();
        assert_eq!((short.baseline, short.delta()), (None, None));
        assert!(compare(&points, start - Duration::days(1)).is_none());
    }

    #[test]
    fn finds_means_and_latest_points() {
        let points = vec![(d(1), 2.0), (d(5), 4.0), (d(9), 9.0)];
        assert_eq!(mean_between(&points, d(1), d(5)), Some(3.0));
        assert_eq!(mean_between(&points, d(6), d(8)), None);
        assert_eq!(latest_on_or_before(&points, d(8)), Some((d(5), 4.0)));
        assert_eq!(latest_on_or_before(&points, d(9)), Some((d(9), 9.0)));
        assert_eq!(latest_on_or_before(&points, NaiveDate::from_ymd_opt(2026, 11, 30).unwrap()), None);
    }

    fn activity(day: u32, type_key: &str, minutes: f64, km: f64, load: f64) -> Activity {
        Activity {
            id: day as i64,
            date: d(day),
            type_key: type_key.into(),
            duration_s: Some(minutes * 60.0),
            distance_m: Some(km * 1000.0),
            training_load: Some(load),
            ..Activity::default()
        }
    }

    #[test]
    fn groups_activities_into_monday_weeks_with_empty_weeks_kept() {
        // Dec 2026: the 7th, 14th and 21st are Mondays.
        assert_eq!(week_start(d(16)), d(14));
        assert_eq!(week_start(d(14)), d(14));
        assert_eq!(week_start(d(20)), d(14));

        let activities = vec![
            activity(1, "road_biking", 60.0, 22.0, 180.0),
            activity(3, "indoor_cycling", 45.0, 0.0, 120.0),
            activity(5, "walking", 30.0, 2.5, 20.0),
            activity(16, "road_biking", 57.0, 21.8, 187.0),
        ];
        let weeks = weekly(&activities, d(1), d(16));
        assert_eq!(weeks.len(), 3); // Nov 30, Dec 7 (empty), Dec 14
        assert_eq!(weeks[0].start, NaiveDate::from_ymd_opt(2026, 11, 30).unwrap());
        let cycling = weeks[0].by_sport[&Sport::Cycling];
        assert_eq!(cycling.count, 2);
        assert_eq!(cycling.duration_s, 105.0 * 60.0);
        assert_eq!(cycling.load, 300.0);
        assert_eq!(weeks[0].total().count, 3);
        assert!(weeks[1].by_sport.is_empty());
        assert_eq!(weeks[1].total(), Totals::default());
        assert_eq!(weeks[2].total().distance_m, 21_800.0);

        let totals = totals_between(&activities, d(1), d(5));
        assert_eq!(totals[&Sport::Cycling].distance_m, 22_000.0);
        assert_eq!(totals[&Sport::Walking].count, 1);
        assert!(!totals.contains_key(&Sport::Running));
    }

    #[test]
    fn builds_series_from_rows() {
        let rows = vec![(d(1), Some(5.0)), (d(2), None), (d(3), Some(7.0))];
        assert_eq!(series(&rows, |r| r.0, |r| r.1), vec![(d(1), 5.0), (d(3), 7.0)]);
    }
}
