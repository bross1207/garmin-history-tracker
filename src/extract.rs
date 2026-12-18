//! Turns Garmin's JSON into the dashboard's rows.
//!
//! Field names follow Garmin's published Personal API specification
//! (version 1.0.0). Extraction is deliberately forgiving: a missing or
//! oddly typed field becomes "no value" instead of an error, and where
//! Garmin has two shapes for the same data both are tried. The original
//! JSON is always kept in the database, so rows can be rebuilt if this
//! mapping is improved later.

use chrono::NaiveDate;
use serde_json::Value;

use crate::model::{Activity, Day, Hrv, Sleep, Weight};

/// Bump when the mapping below changes, so stored rows are rebuilt.
pub const VERSION: i64 = 1;

/// Follows a dotted path ("heartRate.restingValue") into a JSON value.
fn at<'a>(value: &'a Value, path: &str) -> &'a Value {
    path.split('.').fold(value, |current, key| &current[key])
}

/// First path that holds a usable number. Garmin uses negative numbers
/// (-1, -2) for "not measured" in several wellness fields.
fn num(value: &Value, paths: &[&str]) -> Option<f64> {
    paths.iter().find_map(|path| {
        let found = at(value, path);
        let number = found.as_f64().or_else(|| found.as_str()?.parse().ok())?;
        (number.is_finite() && number >= 0.0).then_some(number)
    })
}

/// Like `num`, but allows negative values (for changes and temperatures).
fn signed(value: &Value, paths: &[&str]) -> Option<f64> {
    paths.iter().find_map(|path| at(value, path).as_f64()).filter(|n| n.is_finite())
}

fn text(value: &Value, paths: &[&str]) -> Option<String> {
    paths
        .iter()
        .find_map(|path| at(value, path).as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Reads "2026-12-17", or the date part of a longer timestamp.
fn date(value: &Value, paths: &[&str]) -> Option<NaiveDate> {
    paths.iter().find_map(|path| {
        let raw = at(value, path).as_str()?;
        NaiveDate::parse_from_str(raw.get(..10)?, "%Y-%m-%d").ok()
    })
}

/// A day from `/usersummary-service/v2/dailysummaries` (nested) or the
/// older single-day summary (flat).
pub fn day(value: &Value) -> Option<Day> {
    Some(Day {
        date: date(value, &["calendarDate"])?,
        steps: num(value, &["movement.steps.value", "totalSteps"]),
        step_goal: num(value, &["movement.steps.goal", "dailyStepGoal"]),
        distance_m: num(value, &["movement.steps.distanceInMeters", "totalDistanceMeters"]),
        floors: num(value, &["movement.floorsAscended.value", "floorsAscended"]),
        resting_hr: num(value, &["heartRate.restingValue", "restingHeartRate"]).filter(|&v| v > 0.0),
        min_hr: num(value, &["heartRate.minValue", "minHeartRate"]).filter(|&v| v > 0.0),
        max_hr: num(value, &["heartRate.maxValue", "maxHeartRate"]).filter(|&v| v > 0.0),
        stress_avg: num(value, &["stress.avgLevel", "averageStressLevel"]),
        stress_max: num(value, &["stress.maxLevel", "maxStressLevel"]),
        body_battery_high: num(value, &["bodyBattery.maxValue", "bodyBatteryHighestValue"]),
        body_battery_low: num(value, &["bodyBattery.minValue", "bodyBatteryLowestValue"]),
        body_battery_charged: num(value, &["bodyBattery.chargedValue", "bodyBatteryChargedValue"]),
        body_battery_drained: num(value, &["bodyBattery.drainedValue", "bodyBatteryDrainedValue"]),
        intensity_moderate_min: num(value, &["intensityMinutes.moderate", "moderateIntensityMinutes"]),
        intensity_vigorous_min: num(value, &["intensityMinutes.vigorous", "vigorousIntensityMinutes"]),
        intensity_goal_min: num(value, &["intensityMinutes.goal", "intensityMinutesGoal"]),
        calories_total: num(value, &["calories.burnedTotal", "totalKilocalories"]),
        calories_active: num(value, &["calories.burnedActive", "activeKilocalories"]),
        spo2_avg: num(value, &["pulseOx.avgValue", "averageSpo2"]).filter(|&v| v > 0.0),
        respiration_avg: num(value, &["respiration.avgValue", "avgWakingRespirationValue"]).filter(|&v| v > 0.0),
    })
}

#[cfg(test)]
fn days(response: &Value) -> Vec<Day> {
    items(response, &["data"]).into_iter().filter_map(day).collect()
}

/// A night from `/sleep-service/sleep/dailySleepSummariesByDate`. Some
/// responses wrap the night in `dailySleepDTO`.
pub fn sleep(value: &Value) -> Option<Sleep> {
    let night = if value["dailySleepDTO"].is_object() { &value["dailySleepDTO"] } else { value };
    let total_s = num(night, &["sleepTimeSeconds"]).filter(|&s| s > 0.0);
    Some(Sleep {
        date: date(night, &["calendarDate"])?,
        total_s,
        deep_s: num(night, &["deepSleepSeconds"]),
        light_s: num(night, &["lightSleepSeconds"]),
        rem_s: num(night, &["remSleepSeconds"]),
        awake_s: num(night, &["awakeSleepSeconds"]),
        score: num(night, &["sleepScores.overall.value", "sleepScores.overallScore.value", "sleepScore"])
            .filter(|&v| v > 0.0),
        avg_hr: num(night, &["avgHeartRate"]).filter(|&v| v > 0.0),
        avg_stress: num(night, &["avgSleepStress"]),
        avg_respiration: num(night, &["averageRespirationValue"]).filter(|&v| v > 0.0),
        avg_spo2: num(night, &["averageSpO2Value"]).filter(|&v| v > 0.0),
        need_min: num(night, &["sleepNeed.actual", "sleepNeed.baseline"]).filter(|&v| v > 0.0),
        start_local: text(night, &["sleepStartTimestampLocal"]),
        end_local: text(night, &["sleepEndTimestampLocal"]),
    })
    // A date with no sleep recorded comes back as an empty shell: skip it.
    .filter(|sleep| sleep.total_s.is_some())
}

#[cfg(test)]
fn sleeps(response: &Value) -> Vec<Sleep> {
    items(response, &["dailySleepSummaries", "data"]).into_iter().filter_map(sleep).collect()
}

/// One entry of `hrvSummaries` from `/hrv-service/hrv/daily/{from}/{to}`.
pub fn hrv(value: &Value) -> Option<Hrv> {
    Some(Hrv {
        date: date(value, &["calendarDate"])?,
        last_night_avg: num(value, &["lastNightAvg"]).filter(|&v| v > 0.0),
        weekly_avg: num(value, &["weeklyAvg"]).filter(|&v| v > 0.0),
        last_night_5min_high: num(value, &["lastNight5MinHigh"]).filter(|&v| v > 0.0),
        baseline_low: num(value, &["baseline.balancedLow"]).filter(|&v| v > 0.0),
        baseline_high: num(value, &["baseline.balancedUpper"]).filter(|&v| v > 0.0),
        status: text(value, &["status"]).filter(|s| s != "NONE" && s != "INVALID"),
    })
    .filter(|hrv| hrv.last_night_avg.is_some() || hrv.weekly_avg.is_some())
}

#[cfg(test)]
fn hrvs(response: &Value) -> Vec<Hrv> {
    items(response, &["hrvSummaries"]).into_iter().filter_map(hrv).collect()
}

/// One entry of the activity search list.
pub fn activity(value: &Value) -> Option<Activity> {
    let start_local = text(value, &["startTimeLocal"])?;
    Some(Activity {
        id: value["activityId"].as_i64()?,
        date: date(value, &["startTimeLocal"])?,
        start_local,
        name: text(value, &["activityName"]).unwrap_or_else(|| "Untitled".into()),
        type_key: text(value, &["activityType.typeKey"]).unwrap_or_else(|| "other".into()),
        distance_m: num(value, &["distance"]).filter(|&v| v > 0.0),
        duration_s: num(value, &["duration"]),
        moving_s: num(value, &["movingDuration"]),
        elevation_gain_m: num(value, &["elevationGain"]),
        avg_speed_mps: num(value, &["averageSpeed"]).filter(|&v| v > 0.0),
        max_speed_mps: num(value, &["maxSpeed"]).filter(|&v| v > 0.0),
        avg_hr: num(value, &["averageHR"]).filter(|&v| v > 0.0),
        max_hr: num(value, &["maxHR"]).filter(|&v| v > 0.0),
        calories: num(value, &["calories"]),
        avg_power: num(value, &["avgPower"]).filter(|&v| v > 0.0),
        norm_power: num(value, &["normPower"]).filter(|&v| v > 0.0),
        avg_cadence: num(
            value,
            &["averageBikingCadenceInRevPerMinute", "averageRunningCadenceInStepsPerMinute"],
        )
        .filter(|&v| v > 0.0),
        aerobic_te: num(value, &["aerobicTrainingEffect"]),
        anaerobic_te: num(value, &["anaerobicTrainingEffect"]),
        training_load: num(value, &["activityTrainingLoad"]),
        vo2max: num(value, &["vO2MaxValue"]).filter(|&v| v > 0.0),
        intensity_moderate_min: num(value, &["moderateIntensityMinutes"]),
        intensity_vigorous_min: num(value, &["vigorousIntensityMinutes"]),
        body_battery_change: signed(value, &["differenceBodyBattery"]),
        te_label: text(value, &["trainingEffectLabel"]),
        location: text(value, &["locationName"]),
    })
}

#[cfg(test)]
fn activities(response: &Value) -> Vec<Activity> {
    items(response, &["activities", "data"]).into_iter().filter_map(activity).collect()
}

/// One weigh-in from `/weight-service/weight/all/{start}/{end}`.
pub fn weight(value: &Value) -> Option<Weight> {
    // The specification says kilograms; Garmin's older services used
    // grams. Nobody weighs 1,000 kg, so large values must be grams.
    let kg = num(value, &["weight"]).filter(|&w| w > 0.0).map(|w| if w > 1000.0 { w / 1000.0 } else { w });
    Some(Weight {
        date: date(value, &["calendarDate", "date", "summaryDate"])?,
        kg,
        bmi: num(value, &["bmi"]).filter(|&v| v > 0.0),
        body_fat_pct: num(value, &["bodyFat"]).filter(|&v| v > 0.0),
    })
    .filter(|weight| weight.kg.is_some())
}

#[cfg(test)]
fn weights(response: &Value) -> Vec<Weight> {
    items(response, &["dateWeightList", "data"]).into_iter().filter_map(weight).collect()
}

/// The array of entries in a response: the response itself if it is an
/// array, else the first of `wrappers` that holds one, else the response
/// as a single entry.
pub fn items<'a>(response: &'a Value, wrappers: &[&str]) -> Vec<&'a Value> {
    if let Some(list) = response.as_array() {
        return list.iter().collect();
    }
    for wrapper in wrappers {
        if let Some(list) = response[*wrapper].as_array() {
            return list.iter().collect();
        }
    }
    if response.is_object() {
        vec![response]
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ymd(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn reads_a_v2_daily_summary() {
        let response = json!({"data": [{
            "uuid": "u", "calendarDate": "2026-12-16", "includesWellnessData": true,
            "movement": {"steps": {"goal": 10000, "value": 8421, "distanceInMeters": 6410.5},
                         "floorsAscended": {"value": 12, "goal": 10}},
            "calories": {"burnedResting": 1810, "burnedActive": 640, "burnedTotal": 2450},
            "heartRate": {"minValue": 47, "maxValue": 168, "restingValue": 51, "alertCount": 0},
            "intensityMinutes": {"goal": 150, "moderate": 12, "vigorous": 41},
            "stress": {"avgLevel": 27, "maxLevel": 88},
            "bodyBattery": {"minValue": 22, "maxValue": 91, "chargedValue": 63, "drainedValue": 69},
            "respiration": {"avgValue": 14}, "pulseOx": {"avgValue": 95}
        }]});
        let days = days(&response);
        assert_eq!(days.len(), 1);
        let day = &days[0];
        assert_eq!(day.date, ymd(2026, 12, 16));
        assert_eq!(day.steps, Some(8421.0));
        assert_eq!(day.step_goal, Some(10000.0));
        assert_eq!(day.distance_m, Some(6410.5));
        assert_eq!(day.floors, Some(12.0));
        assert_eq!((day.resting_hr, day.min_hr, day.max_hr), (Some(51.0), Some(47.0), Some(168.0)));
        assert_eq!((day.stress_avg, day.stress_max), (Some(27.0), Some(88.0)));
        assert_eq!((day.body_battery_high, day.body_battery_low), (Some(91.0), Some(22.0)));
        assert_eq!(day.intensity_minutes(), Some(94.0));
        assert_eq!(day.calories_total, Some(2450.0));
        assert_eq!((day.spo2_avg, day.respiration_avg), (Some(95.0), Some(14.0)));
    }

    #[test]
    fn reads_the_flat_single_day_summary_and_skips_sentinels() {
        let value = json!({
            "calendarDate": "2026-12-15", "totalSteps": 5000, "dailyStepGoal": 9000,
            "restingHeartRate": 52, "minHeartRate": 0, "averageStressLevel": -1,
            "bodyBatteryHighestValue": 80, "moderateIntensityMinutes": 20,
            "totalKilocalories": 2200.0
        });
        let day = day(&value).unwrap();
        assert_eq!(day.steps, Some(5000.0));
        assert_eq!(day.resting_hr, Some(52.0));
        assert_eq!(day.min_hr, None); // 0 is not a heart rate
        assert_eq!(day.stress_avg, None); // -1 means "not measured"
        assert_eq!(day.body_battery_high, Some(80.0));
        assert_eq!(day.intensity_minutes(), Some(20.0));
        // No date, no row.
        assert!(super::day(&json!({"totalSteps": 1})).is_none());
        assert!(days(&json!(null)).is_empty());
    }

    #[test]
    fn reads_sleep_nights_and_skips_empty_ones() {
        let response = json!([
            {"calendarDate": "2026-12-16", "sleepTimeSeconds": 26040, "deepSleepSeconds": 4800,
             "lightSleepSeconds": 15000, "remSleepSeconds": 6240, "awakeSleepSeconds": 900,
             "avgSleepStress": 14.0, "avgHeartRate": 49.0, "averageRespirationValue": 13.0,
             "averageSpO2Value": 94.0,
             "sleepScores": {"overall": {"value": 82, "qualifierKey": "GOOD"}},
             "sleepNeed": {"baseline": 480, "actual": 500},
             "sleepStartTimestampLocal": "2026-12-15T22:41:00.0", "sleepEndTimestampLocal": "2026-12-16T06:10:00.0"},
            {"calendarDate": "2026-12-17", "sleepTimeSeconds": null},
            {"dailySleepDTO": {"calendarDate": "2026-12-18", "sleepTimeSeconds": 21600}}
        ]);
        let nights = sleeps(&response);
        assert_eq!(nights.len(), 2);
        let night = &nights[0];
        assert_eq!(night.date, ymd(2026, 12, 16));
        assert_eq!(night.total_s, Some(26040.0));
        assert_eq!(night.score, Some(82.0));
        assert_eq!(night.need_min, Some(500.0));
        assert_eq!(night.rem_s, Some(6240.0));
        assert_eq!(night.avg_hr, Some(49.0));
        assert_eq!(nights[1].date, ymd(2026, 12, 18));
    }

    #[test]
    fn reads_hrv_summaries() {
        let response = json!({"userProfilePk": 1, "hrvSummaries": [
            {"calendarDate": "2026-12-16", "weeklyAvg": 44, "lastNightAvg": 47, "lastNight5MinHigh": 71,
             "baseline": {"lowUpper": 34, "balancedLow": 38, "balancedUpper": 52, "markerValue": 0.46},
             "status": "BALANCED", "feedbackPhrase": "HRV_BALANCED_2"},
            {"calendarDate": "2026-12-17", "status": "NONE"}
        ]});
        let rows = hrvs(&response);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].last_night_avg, Some(47.0));
        assert_eq!((rows[0].baseline_low, rows[0].baseline_high), (Some(38.0), Some(52.0)));
        assert_eq!(rows[0].status.as_deref(), Some("BALANCED"));
    }

    #[test]
    fn reads_activities() {
        let response = json!([{
            "activityId": 25418132907i64, "activityName": "Greer Road Cycling",
            "startTimeLocal": "2026-12-16 14:31:02", "startTimeGMT": "2026-12-16 19:31:02",
            "activityType": {"typeId": 10, "typeKey": "road_biking", "parentTypeId": 2},
            "distance": 21769.35, "duration": 3435.1, "movingDuration": 3421.0, "elevationGain": 307.0,
            "averageSpeed": 6.337, "maxSpeed": 13.0, "averageHR": 146.0, "maxHR": 168.0, "calories": 553.0,
            "averageBikingCadenceInRevPerMinute": 0.0, "aerobicTrainingEffect": 4.2,
            "anaerobicTrainingEffect": 2.5, "activityTrainingLoad": 187.4, "vO2MaxValue": 41.0,
            "moderateIntensityMinutes": 4, "vigorousIntensityMinutes": 52, "differenceBodyBattery": -14,
            "trainingEffectLabel": "TEMPO", "locationName": "Greer"
        }, {"activityName": "no id"}, {"activityId": 5, "startTimeLocal": "garbage"}]);
        let rows = activities(&response);
        assert_eq!(rows.len(), 1);
        let ride = &rows[0];
        assert_eq!(ride.id, 25418132907);
        assert_eq!(ride.date, ymd(2026, 12, 16));
        assert_eq!(ride.type_key, "road_biking");
        assert_eq!(ride.sport(), crate::model::Sport::Cycling);
        assert_eq!(ride.distance_m, Some(21769.35));
        assert_eq!(ride.avg_cadence, None); // 0 means no cadence sensor
        assert_eq!(ride.training_load, Some(187.4));
        assert_eq!(ride.vo2max, Some(41.0));
        assert_eq!(ride.body_battery_change, Some(-14.0));
        assert_eq!(ride.te_label.as_deref(), Some("TEMPO"));
    }

    #[test]
    fn reads_weights_in_kilograms_or_grams() {
        let response = json!([
            {"calendarDate": "2026-12-10", "weight": 76.2, "bmi": 26.3, "bodyFat": 21.5},
            {"date": "2026-12-12T07:00:00.0", "weight": 75900.0},
            {"calendarDate": "2026-12-13", "weight": null}
        ]);
        let rows = weights(&response);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].kg, Some(76.2));
        assert_eq!(rows[0].body_fat_pct, Some(21.5));
        assert_eq!(rows[1].date, ymd(2026, 12, 12));
        assert_eq!(rows[1].kg, Some(75.9));
        assert_eq!(weights(&json!({"dateWeightList": [{"calendarDate": "2026-12-01", "weight": 77000}]}))[0].kg, Some(77.0));
    }
}
