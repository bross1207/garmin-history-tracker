//! The rows the dashboard works with. Each struct is one SQLite table;
//! the field names are the column names.

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

/// One calendar day of all-day wellness data.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Day {
    pub date: NaiveDate,
    pub steps: Option<f64>,
    pub step_goal: Option<f64>,
    pub distance_m: Option<f64>,
    pub floors: Option<f64>,
    pub resting_hr: Option<f64>,
    pub min_hr: Option<f64>,
    pub max_hr: Option<f64>,
    pub stress_avg: Option<f64>,
    pub stress_max: Option<f64>,
    pub body_battery_high: Option<f64>,
    pub body_battery_low: Option<f64>,
    pub body_battery_charged: Option<f64>,
    pub body_battery_drained: Option<f64>,
    pub intensity_moderate_min: Option<f64>,
    pub intensity_vigorous_min: Option<f64>,
    pub intensity_goal_min: Option<f64>,
    pub calories_total: Option<f64>,
    pub calories_active: Option<f64>,
    pub spo2_avg: Option<f64>,
    pub respiration_avg: Option<f64>,
}

impl Day {
    /// Garmin counts vigorous minutes double toward the weekly goal.
    pub fn intensity_minutes(&self) -> Option<f64> {
        match (self.intensity_moderate_min, self.intensity_vigorous_min) {
            (None, None) => None,
            (moderate, vigorous) => Some(moderate.unwrap_or(0.0) + 2.0 * vigorous.unwrap_or(0.0)),
        }
    }
}

/// One night of sleep, filed under the date you woke up.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Sleep {
    pub date: NaiveDate,
    pub total_s: Option<f64>,
    pub deep_s: Option<f64>,
    pub light_s: Option<f64>,
    pub rem_s: Option<f64>,
    pub awake_s: Option<f64>,
    pub score: Option<f64>,
    pub avg_hr: Option<f64>,
    pub avg_stress: Option<f64>,
    pub avg_respiration: Option<f64>,
    pub avg_spo2: Option<f64>,
    /// Sleep Garmin says you needed, in minutes.
    pub need_min: Option<f64>,
    pub start_local: Option<String>,
    pub end_local: Option<String>,
}

/// Overnight heart rate variability, in milliseconds.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Hrv {
    pub date: NaiveDate,
    pub last_night_avg: Option<f64>,
    pub weekly_avg: Option<f64>,
    pub last_night_5min_high: Option<f64>,
    /// Lower and upper edge of your "balanced" range.
    pub baseline_low: Option<f64>,
    pub baseline_high: Option<f64>,
    pub status: Option<String>,
}

/// One recorded activity.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Activity {
    pub id: i64,
    pub date: NaiveDate,
    /// "2026-08-31 17:01:18", local time where it was recorded.
    pub start_local: String,
    pub name: String,
    /// Garmin's type key, e.g. "road_biking", "indoor_cycling", "running".
    pub type_key: String,
    pub distance_m: Option<f64>,
    pub duration_s: Option<f64>,
    pub moving_s: Option<f64>,
    pub elevation_gain_m: Option<f64>,
    pub avg_speed_mps: Option<f64>,
    pub max_speed_mps: Option<f64>,
    pub avg_hr: Option<f64>,
    pub max_hr: Option<f64>,
    pub calories: Option<f64>,
    pub avg_power: Option<f64>,
    pub norm_power: Option<f64>,
    pub avg_cadence: Option<f64>,
    pub aerobic_te: Option<f64>,
    pub anaerobic_te: Option<f64>,
    pub training_load: Option<f64>,
    pub vo2max: Option<f64>,
    pub intensity_moderate_min: Option<f64>,
    pub intensity_vigorous_min: Option<f64>,
    pub body_battery_change: Option<f64>,
    pub te_label: Option<String>,
    pub location: Option<String>,
}

impl Activity {
    /// Broad sport family used for colors, filters and totals.
    pub fn sport(&self) -> Sport {
        Sport::of(&self.type_key)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Sport {
    Cycling,
    Running,
    Walking,
    Swimming,
    Strength,
    Other,
}

impl Sport {
    pub const ALL: [Sport; 6] =
        [Sport::Cycling, Sport::Running, Sport::Walking, Sport::Swimming, Sport::Strength, Sport::Other];

    pub fn of(type_key: &str) -> Sport {
        let key = type_key.to_ascii_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| key.contains(w));
        if has(&["cycling", "biking", "bike", "ride", "spin"]) {
            Sport::Cycling
        } else if has(&["running", "run", "treadmill"]) {
            Sport::Running
        } else if has(&["walk", "hik"]) {
            Sport::Walking
        } else if has(&["swim"]) {
            Sport::Swimming
        } else if has(&["strength", "weight", "hiit", "cardio", "yoga", "pilates"]) {
            Sport::Strength
        } else {
            Sport::Other
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Sport::Cycling => "Cycling",
            Sport::Running => "Running",
            Sport::Walking => "Walking & hiking",
            Sport::Swimming => "Swimming",
            Sport::Strength => "Strength & cardio",
            Sport::Other => "Other",
        }
    }
}

/// One weigh-in (the latest of the day if there were several).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Weight {
    pub date: NaiveDate,
    pub kg: Option<f64>,
    pub bmi: Option<f64>,
    pub body_fat_pct: Option<f64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_garmin_type_keys_into_sports() {
        for (key, sport) in [
            ("road_biking", Sport::Cycling),
            ("indoor_cycling", Sport::Cycling),
            ("virtual_ride", Sport::Cycling),
            ("mountain_biking", Sport::Cycling),
            ("running", Sport::Running),
            ("trail_running", Sport::Running),
            ("treadmill_running", Sport::Running),
            ("walking", Sport::Walking),
            ("hiking", Sport::Walking),
            ("lap_swimming", Sport::Swimming),
            ("strength_training", Sport::Strength),
            ("indoor_cardio", Sport::Strength),
            ("yoga", Sport::Strength),
            ("golf", Sport::Other),
            ("", Sport::Other),
        ] {
            assert_eq!(Sport::of(key), sport, "{key}");
        }
    }

    #[test]
    fn intensity_minutes_count_vigorous_double() {
        let day = |m, v| Day { intensity_moderate_min: m, intensity_vigorous_min: v, ..Day::default() };
        assert_eq!(day(Some(30.0), Some(15.0)).intensity_minutes(), Some(60.0));
        assert_eq!(day(None, Some(10.0)).intensity_minutes(), Some(20.0));
        assert_eq!(day(None, None).intensity_minutes(), None);
    }
}
