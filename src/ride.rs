//! Turns a recorded track into what the ride view shows: per-point series,
//! a summary, and an estimate of power for rides without a power meter.
//!
//! The power estimate is physics, not measurement. At every point it adds
//! up what it takes to move rider and bike at the recorded speed:
//!
//!   climbing     mass x gravity x slope x speed
//!   rolling      mass x gravity x rolling resistance x speed
//!   air          half x air density x drag area x speed cubed
//!   speeding up  mass x acceleration x speed
//!
//! and divides by the drivetrain's efficiency. It knows nothing about
//! wind, drafting or braking, so it is good on climbs, where gravity
//! dominates, and rough on fast flat roads. Use it to compare your own
//! rides, not as a substitute for a power meter.

use crate::fit::{Point, Track};

const GRAVITY: f64 = 9.806_65;
/// Below this speed the rider counts as stopped.
const MOVING_MPS: f64 = 1.0;
/// A gap longer than this between two points is a pause, not riding.
const PAUSE_S: f64 = 10.0;

/// What the power estimate assumes about rider and bike.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PowerModel {
    pub rider_kg: f64,
    pub bike_kg: f64,
    /// Drag area in square meters: about 0.40 upright, 0.32 on the hoods,
    /// 0.28 in the drops.
    pub cda: f64,
    /// Rolling resistance: about 0.005 for road tires on ordinary
    /// asphalt, 0.010 for gravel.
    pub crr: f64,
    pub drivetrain_efficiency: f64,
}

impl Default for PowerModel {
    fn default() -> Self {
        PowerModel { rider_kg: 75.0, bike_kg: 9.0, cda: 0.32, crr: 0.005, drivetrain_efficiency: 0.97 }
    }
}

impl PowerModel {
    pub fn total_kg(&self) -> f64 {
        self.rider_kg + self.bike_kg
    }

    /// Watts at the pedals for one moment. `grade` is rise over run.
    pub fn watts(&self, speed_mps: f64, grade: f64, accel: f64, air_density: f64) -> f64 {
        let mass = self.total_kg();
        let slope = grade.atan();
        let gravity = mass * GRAVITY * slope.sin();
        let rolling = mass * GRAVITY * self.crr * slope.cos();
        let air = 0.5 * air_density * self.cda * speed_mps * speed_mps;
        let inertia = mass * accel;
        ((gravity + rolling + air + inertia) * speed_mps / self.drivetrain_efficiency).max(0.0)
    }
}

/// Air density in kg/m3 from altitude, and temperature when known.
pub fn air_density(alt_m: f64, temp_c: Option<f64>) -> f64 {
    let pressure = 101_325.0 * (1.0 - 2.255_77e-5 * alt_m.clamp(-400.0, 9000.0)).powf(5.255_88);
    let kelvin = 273.15 + temp_c.unwrap_or(15.0 - 0.0065 * alt_m).clamp(-30.0, 50.0);
    pressure / (287.05 * kelvin)
}

/// The measures a ride can be charted or colored by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Measure {
    Elevation,
    Speed,
    HeartRate,
    Breathing,
    Power,
    Cadence,
    Grade,
    Temperature,
}

impl Measure {
    pub const ALL: [Measure; 8] = [
        Measure::Elevation,
        Measure::Speed,
        Measure::HeartRate,
        Measure::Breathing,
        Measure::Power,
        Measure::Cadence,
        Measure::Grade,
        Measure::Temperature,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Measure::Elevation => "Elevation",
            Measure::Speed => "Speed",
            Measure::HeartRate => "Heart rate",
            Measure::Breathing => "Breathing",
            Measure::Power => "Power",
            Measure::Cadence => "Cadence",
            Measure::Grade => "Grade",
            Measure::Temperature => "Temperature",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    pub distance_m: f64,
    pub elapsed_s: f64,
    pub moving_s: f64,
    pub avg_moving_speed: Option<f64>,
    pub max_speed: Option<f64>,
    pub ascent_m: Option<f64>,
    pub descent_m: Option<f64>,
    pub min_alt_m: Option<f64>,
    pub max_alt_m: Option<f64>,
    pub avg_hr: Option<f64>,
    pub max_hr: Option<f64>,
    pub avg_breathing: Option<f64>,
    pub max_breathing: Option<f64>,
    pub avg_cadence: Option<f64>,
    pub avg_temp_c: Option<f64>,
    /// Average over the time moving, coasting included.
    pub avg_power: Option<f64>,
    /// Weights hard efforts more, as training tools do: the fourth root of
    /// the mean fourth power of a 30-second rolling average.
    pub normalized_power: Option<f64>,
    pub max_power: Option<f64>,
    pub work_kj: Option<f64>,
    pub max_grade: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct Ride {
    pub track: Track,
    /// Rise over run at each point, from smoothed altitude.
    pub grade: Vec<Option<f64>>,
    /// Measured watts when the ride has a power meter, else the estimate.
    pub power: Vec<Option<f64>>,
    pub power_is_measured: bool,
    pub has_position: bool,
    pub summary: Summary,
}

/// The value at `i` minus the value `back` seconds before it and `ahead`
/// seconds after, as indexes into `points`.
fn window(points: &[Point], i: usize, seconds: f64) -> (usize, usize) {
    let (mut lo, mut hi) = (i, i);
    while lo > 0 && points[i].t - points[lo - 1].t <= seconds && points[lo].t - points[lo - 1].t <= PAUSE_S {
        lo -= 1;
    }
    while hi + 1 < points.len() && points[hi + 1].t - points[i].t <= seconds && points[hi + 1].t - points[hi].t <= PAUSE_S {
        hi += 1;
    }
    (lo, hi)
}

/// Rolling mean of `values` over `seconds` either side, skipping gaps.
pub fn smooth(points: &[Point], values: &[Option<f64>], seconds: f64) -> Vec<Option<f64>> {
    (0..points.len())
        .map(|i| {
            values[i]?;
            let (lo, hi) = window(points, i, seconds);
            let present: Vec<f64> = values[lo..=hi].iter().flatten().copied().collect();
            (!present.is_empty()).then(|| present.iter().sum::<f64>() / present.len() as f64)
        })
        .collect()
}

fn grades(points: &[Point]) -> Vec<Option<f64>> {
    let altitude: Vec<Option<f64>> = points.iter().map(|p| p.alt_m).collect();
    let altitude = smooth(points, &altitude, 4.0);
    (0..points.len())
        .map(|i| {
            let (lo, hi) = window(points, i, 6.0);
            let run = points[hi].dist_m? - points[lo].dist_m?;
            let rise = altitude[hi]? - altitude[lo]?;
            // Too little ground covered to trust the slope: call it flat.
            Some(if run < 8.0 { 0.0 } else { (rise / run).clamp(-0.30, 0.30) })
        })
        .collect()
}

fn estimate_power(points: &[Point], grade: &[Option<f64>], model: &PowerModel) -> Vec<Option<f64>> {
    let speed: Vec<Option<f64>> = points.iter().map(|p| p.speed_mps).collect();
    let speed = smooth(points, &speed, 2.0);
    let raw: Vec<Option<f64>> = (0..points.len())
        .map(|i| {
            let v = speed[i]?;
            let g = grade[i]?;
            if v < MOVING_MPS {
                return Some(0.0);
            }
            let (lo, hi) = window(points, i, 3.0);
            let dt = points[hi].t - points[lo].t;
            let accel = if dt > 0.0 { (speed[hi]? - speed[lo]?) / dt } else { 0.0 };
            let density = air_density(points[i].alt_m.unwrap_or(0.0), points[i].temp_c);
            Some(model.watts(v, g, accel, density))
        })
        .collect();
    // Second-by-second values jump with every bit of altitude noise.
    smooth(points, &raw, 3.0)
}

fn mean(values: impl Iterator<Item = f64>) -> Option<f64> {
    let (mut sum, mut count) = (0.0, 0usize);
    for value in values {
        sum += value;
        count += 1;
    }
    (count > 0).then(|| sum / count as f64)
}

fn maximum(values: impl Iterator<Item = f64>) -> Option<f64> {
    values.fold(None, |best, v| Some(best.map_or(v, |b: f64| b.max(v))))
}

/// Climbing and descending in meters. Altitude wobbles by a meter or so
/// even on flat ground, so a change only counts once it exceeds `step`.
pub fn ascent_descent(altitudes: impl Iterator<Item = f64>, step: f64) -> (f64, f64) {
    let (mut up, mut down) = (0.0, 0.0);
    let mut anchor: Option<f64> = None;
    for altitude in altitudes {
        match anchor {
            None => anchor = Some(altitude),
            Some(from) if altitude - from >= step => {
                up += altitude - from;
                anchor = Some(altitude);
            }
            Some(from) if from - altitude >= step => {
                down += from - altitude;
                anchor = Some(altitude);
            }
            _ => {}
        }
    }
    (up, down)
}

pub fn normalized_power(points: &[Point], power: &[Option<f64>]) -> Option<f64> {
    if points.last()?.t - points.first()?.t < 120.0 {
        return None;
    }
    let rolling = smooth(points, power, 15.0);
    let fourth = mean(rolling.iter().flatten().map(|w| w.powi(4)))?;
    Some(fourth.powf(0.25))
}

fn summarize(points: &[Point], grade: &[Option<f64>], power: &[Option<f64>]) -> Summary {
    let mut s = Summary::default();
    let (mut moving, mut work) = (0.0, 0.0);
    let (mut power_time, mut power_sum) = (0.0, 0.0);
    for i in 1..points.len() {
        let dt = points[i].t - points[i - 1].t;
        if dt <= 0.0 || dt > PAUSE_S {
            continue;
        }
        if points[i].speed_mps.is_some_and(|v| v >= MOVING_MPS) {
            moving += dt;
            if let Some(watts) = power[i] {
                power_time += dt;
                power_sum += watts * dt;
                work += watts * dt;
            }
        }
    }
    let first = points.first();
    let last = points.last();
    s.elapsed_s = last.map_or(0.0, |p| p.t);
    s.moving_s = moving;
    s.distance_m = match (first.and_then(|p| p.dist_m), points.iter().rev().find_map(|p| p.dist_m)) {
        (Some(a), Some(b)) => b - a,
        (None, Some(b)) => b,
        _ => 0.0,
    };
    s.avg_moving_speed = (moving > 0.0 && s.distance_m > 0.0).then(|| s.distance_m / moving);
    s.max_speed = maximum(points.iter().filter_map(|p| p.speed_mps));
    let altitudes: Vec<Option<f64>> = points.iter().map(|p| p.alt_m).collect();
    let smoothed: Vec<f64> = smooth(points, &altitudes, 4.0).into_iter().flatten().collect();
    if !smoothed.is_empty() {
        let (up, down) = ascent_descent(smoothed.iter().copied(), 1.0);
        s.ascent_m = Some(up);
        s.descent_m = Some(down);
        s.min_alt_m = smoothed.iter().copied().reduce(f64::min);
        s.max_alt_m = smoothed.iter().copied().reduce(f64::max);
    }
    s.avg_hr = mean(points.iter().filter_map(|p| p.hr));
    s.max_hr = maximum(points.iter().filter_map(|p| p.hr));
    s.avg_breathing = mean(points.iter().filter_map(|p| p.breathing));
    s.max_breathing = maximum(points.iter().filter_map(|p| p.breathing));
    s.avg_cadence = mean(points.iter().filter_map(|p| p.cadence).filter(|c| *c > 0.0));
    s.avg_temp_c = mean(points.iter().filter_map(|p| p.temp_c));
    if power_time > 0.0 {
        s.avg_power = Some(power_sum / power_time);
        s.max_power = maximum(power.iter().flatten().copied());
        s.work_kj = Some(work / 1000.0);
        s.normalized_power = normalized_power(points, power);
    }
    s.max_grade = maximum(
        points.iter().zip(grade).filter(|(p, _)| p.speed_mps.is_some_and(|v| v >= MOVING_MPS)).filter_map(|(_, g)| *g),
    );
    s
}

pub fn analyse(track: Track, model: &PowerModel) -> Ride {
    let points = &track.points;
    let grade = grades(points);
    let measured: Vec<Option<f64>> = points.iter().map(|p| p.power).collect();
    let power_is_measured = measured.iter().flatten().count() * 2 > points.len();
    let has_speed_and_slope = points.iter().any(|p| p.speed_mps.is_some()) && grade.iter().any(Option::is_some);
    let power = if power_is_measured {
        measured
    } else if has_speed_and_slope {
        estimate_power(points, &grade, model)
    } else {
        vec![None; points.len()]
    };
    let summary = summarize(points, &grade, &power);
    let has_position = points.iter().filter(|p| p.lat.is_some()).count() >= 2;
    Ride { grade, power, power_is_measured, has_position, summary, track }
}

impl Ride {
    /// The value of a measure at every point, in metric units (meters,
    /// m/s, beats or breaths per minute, watts, percent, Celsius).
    pub fn series(&self, measure: Measure) -> Vec<Option<f64>> {
        let points = &self.track.points;
        match measure {
            Measure::Elevation => points.iter().map(|p| p.alt_m).collect(),
            Measure::Speed => points.iter().map(|p| p.speed_mps).collect(),
            Measure::HeartRate => points.iter().map(|p| p.hr).collect(),
            Measure::Breathing => points.iter().map(|p| p.breathing).collect(),
            Measure::Power => self.power.clone(),
            Measure::Cadence => points.iter().map(|p| p.cadence).collect(),
            Measure::Grade => self.grade.iter().map(|g| g.map(|g| g * 100.0)).collect(),
            Measure::Temperature => points.iter().map(|p| p.temp_c).collect(),
        }
    }

    /// One measure at one point, in the same units as `series`.
    pub fn series_value(&self, measure: Measure, index: usize) -> Option<f64> {
        let point = self.track.points.get(index)?;
        match measure {
            Measure::Elevation => point.alt_m,
            Measure::Speed => point.speed_mps,
            Measure::HeartRate => point.hr,
            Measure::Breathing => point.breathing,
            Measure::Power => self.power[index],
            Measure::Cadence => point.cadence,
            Measure::Grade => self.grade[index].map(|g| g * 100.0),
            Measure::Temperature => point.temp_c,
        }
    }

    /// Whether the ride recorded enough of a measure to be worth showing.
    pub fn has(&self, measure: Measure) -> bool {
        let present = self.series(measure).iter().flatten().count();
        present >= 2 && present * 10 >= self.track.points.len()
    }

    /// The index of the point nearest to `distance_m` along the ride.
    pub fn index_at_distance(&self, distance_m: f64) -> Option<usize> {
        let points = &self.track.points;
        let at = points.partition_point(|p| p.dist_m.is_some_and(|d| d < distance_m) || p.dist_m.is_none());
        (!points.is_empty()).then(|| at.min(points.len() - 1))
    }

    pub fn index_at_time(&self, seconds: f64) -> Option<usize> {
        let points = &self.track.points;
        let at = points.partition_point(|p| p.t < seconds);
        (!points.is_empty()).then(|| at.min(points.len() - 1))
    }
}

/// The values that bound the middle of a series, for a color scale that a
/// single spike does not flatten: the 2nd and 98th percentiles.
pub fn color_range(values: &[Option<f64>]) -> Option<(f64, f64)> {
    let mut present: Vec<f64> = values.iter().flatten().copied().filter(|v| v.is_finite()).collect();
    if present.len() < 2 {
        return None;
    }
    present.sort_by(f64::total_cmp);
    let at = |fraction: f64| present[((present.len() - 1) as f64 * fraction).round() as usize];
    let (low, high) = (at(0.02), at(0.98));
    Some(if high - low < 1e-9 { (low - 0.5, high + 0.5) } else { (low, high) })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A steady ride: `seconds` points one second apart at `speed` up a
    /// constant `grade`.
    fn steady(seconds: usize, speed: f64, grade: f64) -> Track {
        let points = (0..seconds)
            .map(|i| {
                let dist = i as f64 * speed;
                Point {
                    t: i as f64,
                    lat: Some(35.0 + dist / 111_320.0),
                    lon: Some(-82.0),
                    dist_m: Some(dist),
                    alt_m: Some(200.0 + dist * grade),
                    speed_mps: Some(speed),
                    hr: Some(140.0),
                    breathing: Some(30.0),
                    ..Point::default()
                }
            })
            .collect();
        Track { points, sport: Some("cycling".into()) }
    }

    #[test]
    fn power_on_a_steady_climb_matches_the_physics() {
        let model = PowerModel { rider_kg: 75.0, bike_kg: 9.0, cda: 0.32, crr: 0.005, drivetrain_efficiency: 0.97 };
        // 84 kg at 4 m/s up 6%: gravity 197 W, rolling 16 W, air 12 W -> 226 W / 0.97.
        let watts = model.watts(4.0, 0.06, 0.0, 1.2);
        assert!((watts - 233.0).abs() < 3.0, "{watts}");
        let ride = analyse(steady(600, 4.0, 0.06), &model);
        let middle = ride.power[300].unwrap();
        assert!((middle - 233.0).abs() < 8.0, "{middle}");
        assert!(!ride.power_is_measured);
        let avg = ride.summary.avg_power.unwrap();
        assert!((avg - 233.0).abs() < 8.0, "{avg}");
        assert!((ride.summary.normalized_power.unwrap() - avg).abs() < 5.0);
        assert!((ride.summary.work_kj.unwrap() - avg * 599.0 / 1000.0).abs() < 2.0);
    }

    #[test]
    fn coasting_downhill_and_standing_still_are_zero_watts() {
        let model = PowerModel::default();
        assert_eq!(model.watts(12.0, -0.08, 0.0, 1.2), 0.0);
        assert_eq!(model.watts(0.0, 0.05, 0.0, 1.2), 0.0);
        let ride = analyse(steady(120, 0.0, 0.0), &model);
        assert_eq!(ride.summary.moving_s, 0.0);
        assert_eq!(ride.summary.avg_power, None);
    }

    #[test]
    fn heavier_riders_and_more_drag_need_more_power() {
        let base = PowerModel::default();
        let heavy = PowerModel { rider_kg: 95.0, ..base };
        let upright = PowerModel { cda: 0.40, ..base };
        assert!(heavy.watts(5.0, 0.05, 0.0, 1.2) > base.watts(5.0, 0.05, 0.0, 1.2) * 1.15);
        assert!(upright.watts(11.0, 0.0, 0.0, 1.2) > base.watts(11.0, 0.0, 0.0, 1.2) * 1.15);
    }

    #[test]
    fn measured_power_is_used_when_the_ride_has_it() {
        let mut track = steady(300, 8.0, 0.0);
        for point in &mut track.points {
            point.power = Some(210.0);
        }
        let ride = analyse(track, &PowerModel::default());
        assert!(ride.power_is_measured);
        assert_eq!(ride.summary.avg_power, Some(210.0));
    }

    #[test]
    fn summary_of_a_steady_ride() {
        let ride = analyse(steady(1001, 5.0, 0.02), &PowerModel::default());
        let s = &ride.summary;
        assert!((s.distance_m - 5000.0).abs() < 1e-6);
        assert_eq!(s.elapsed_s, 1000.0);
        assert_eq!(s.moving_s, 1000.0);
        assert!((s.avg_moving_speed.unwrap() - 5.0).abs() < 1e-9);
        assert!((s.ascent_m.unwrap() - 100.0).abs() < 2.0, "{:?}", s.ascent_m);
        assert!(s.descent_m.unwrap() < 0.5);
        assert_eq!(s.avg_hr, Some(140.0));
        assert_eq!(s.max_breathing, Some(30.0));
        assert!((ride.grade[500].unwrap() - 0.02).abs() < 0.002);
        assert!(ride.has_position);
        assert!(ride.has(Measure::Breathing) && ride.has(Measure::Power) && !ride.has(Measure::Cadence));
    }

    #[test]
    fn pauses_do_not_count_as_moving_time() {
        let mut track = steady(200, 5.0, 0.0);
        for point in &mut track.points[100..] {
            point.t += 600.0; // a ten-minute stop with the recording paused
        }
        let ride = analyse(track, &PowerModel::default());
        assert_eq!(ride.summary.elapsed_s, 799.0);
        assert_eq!(ride.summary.moving_s, 198.0);
    }

    #[test]
    fn altitude_noise_is_not_climbing() {
        let wobble = (0..500).map(|i| 100.0 + if i % 2 == 0 { 0.4 } else { -0.4 });
        assert_eq!(ascent_descent(wobble, 1.0), (0.0, 0.0));
        let hill = (0..=100).map(|i| 100.0 + i as f64 * 0.5).chain((0..=100).map(|i| 150.0 - i as f64 * 0.3));
        let (up, down) = ascent_descent(hill, 1.0);
        assert!((up - 50.0).abs() < 1.0 && (down - 30.0).abs() < 1.0, "{up} {down}");
    }

    #[test]
    fn finds_points_by_distance_and_time() {
        let ride = analyse(steady(100, 5.0, 0.0), &PowerModel::default());
        assert_eq!(ride.index_at_distance(250.0), Some(50));
        assert_eq!(ride.index_at_distance(-5.0), Some(0));
        assert_eq!(ride.index_at_distance(1e9), Some(99));
        assert_eq!(ride.index_at_time(42.2), Some(43));
    }

    #[test]
    fn color_range_ignores_spikes() {
        let mut values: Vec<Option<f64>> = (0..1000).map(|i| Some(100.0 + (i % 50) as f64)).collect();
        values[500] = Some(5000.0);
        let (low, high) = color_range(&values).unwrap();
        assert!(low < 105.0 && high < 160.0, "{low} {high}");
        assert_eq!(color_range(&[Some(3.0), Some(3.0)]), Some((2.5, 3.5)));
        assert_eq!(color_range(&[None, Some(1.0)]), None);
    }

    #[test]
    fn thinner_air_is_less_dense() {
        assert!((air_density(0.0, Some(15.0)) - 1.225).abs() < 0.005);
        assert!(air_density(2000.0, None) < 1.02);
        assert!(air_density(0.0, Some(35.0)) < air_density(0.0, Some(5.0)));
    }
}
