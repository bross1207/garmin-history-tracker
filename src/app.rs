//! The egui user interface. Five tabs:
//!
//! * Overview: where you stand today against your own recent baseline.
//! * Trends: one chart per health measure on a shared date axis.
//! * Training: weekly volume by sport, year-to-date totals, VO2 max.
//! * Activities: every recorded activity, filterable, with details, and
//!   for each one a ride view: its route and second-by-second charts.
//! * Sync: connection status, what is stored, and history downloads.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

use chrono::{Datelike, Duration, Local, NaiveDate};
use eframe::egui::{self, Color32, RichText};
use egui_extras::{Column, TableBuilder};
use egui_plot::{Bar, BarChart, GridMark, HoverPosition, Legend, Line, Plot, PlotPoints, Points};

use crate::api;
use crate::axis;
use crate::db::{Coverage, Db};
use crate::model::{Activity, Day, Hrv, Sleep, Sport, Weight};
use crate::ride::{self, PowerModel, Ride};
use crate::ride_loader::{self, Loaded};
use crate::ride_view::{self, RidePrefs};
use crate::stats::{self, Point};
use crate::sync::{self, Range, Summary, SyncEvent, Wake};
use crate::units::{clock, hours_minutes, thousands, type_label, Units};

const GOOD: Color32 = Color32::from_rgb(110, 200, 120);
const BAD: Color32 = Color32::from_rgb(235, 90, 80);
const WARN: Color32 = Color32::from_rgb(240, 180, 60);
const BLUE: Color32 = Color32::from_rgb(90, 160, 245);
const PURPLE: Color32 = Color32::from_rgb(190, 140, 235);
const TEAL: Color32 = Color32::from_rgb(80, 200, 210);
const RED: Color32 = Color32::from_rgb(240, 110, 110);
const GRAY: Color32 = Color32::from_rgb(150, 150, 160);

const AUTO_SYNC_EVERY: StdDuration = StdDuration::from_secs(3600);

fn sport_color(sport: Sport) -> Color32 {
    match sport {
        Sport::Cycling => BLUE,
        Sport::Running => GOOD,
        Sport::Walking => TEAL,
        Sport::Swimming => PURPLE,
        Sport::Strength => WARN,
        Sport::Other => GRAY,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Overview,
    Trends,
    Training,
    Activities,
    Sync,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VolumeMetric {
    Time,
    Distance,
    Load,
}

/// Everything read from the database, oldest first.
#[derive(Default)]
struct Data {
    days: Vec<Day>,
    sleeps: Vec<Sleep>,
    hrvs: Vec<Hrv>,
    activities: Vec<Activity>,
    weights: Vec<Weight>,
    coverage: Vec<Coverage>,
    /// Recorded activity files stored: how many, and their size in bytes.
    ride_files: (i64, i64),
    last_sync_unix: Option<i64>,
}

/// The activity open in the ride view.
struct OpenRide {
    activity_id: i64,
    status: RideStatus,
}

enum RideStatus {
    Loading,
    Ready(Box<Ride>),
    Failed(String),
}

struct SyncState {
    running: bool,
    cancel: Arc<AtomicBool>,
    events: Receiver<SyncEvent>,
    events_tx: Sender<SyncEvent>,
    progress: Option<(String, usize, usize)>,
    log: Vec<String>,
    last: Option<Result<Summary, String>>,
    auto: bool,
    last_started: Option<Instant>,
}

pub struct DashApp {
    db_path: PathBuf,
    db: Result<Db, String>,
    data: Data,
    units: Units,
    wake: Wake,
    sync: SyncState,
    /// Where the key was found, or why it wasn't.
    key: Result<String, String>,

    tab: Tab,
    /// Days shown on the Trends tab; 0 means everything.
    trend_days: i64,
    volume_metric: VolumeMetric,
    volume_weeks: i64,
    activity_filter: String,
    activity_sport: Option<Sport>,
    selected_activity: Option<i64>,

    ride: Option<OpenRide>,
    ride_prefs: RidePrefs,
    /// Rider and bike, for estimating power on rides without a meter.
    power_model: PowerModel,
    ride_events: Receiver<Loaded>,
    ride_events_tx: Sender<Loaded>,
}

fn day_number(date: NaiveDate) -> f64 {
    date.num_days_from_ce() as f64
}

fn date_of(day_number: f64) -> Option<NaiveDate> {
    NaiveDate::from_num_days_from_ce_opt(day_number.round() as i32)
}

fn plot_points(points: &[Point]) -> PlotPoints<'static> {
    PlotPoints::from(points.iter().map(|(date, value)| [day_number(*date), *value]).collect::<Vec<_>>())
}

impl DashApp {
    pub fn new(cc: &eframe::CreationContext<'_>, db_path: PathBuf) -> Self {
        let ctx = cc.egui_ctx.clone();
        let wake: Wake = Arc::new(move || ctx.request_repaint());
        let (events_tx, events) = mpsc::channel();
        let (ride_events_tx, ride_events) = mpsc::channel();
        let mut app = DashApp {
            db: Db::open(&db_path),
            db_path,
            data: Data::default(),
            units: Units::Imperial,
            wake,
            sync: SyncState {
                running: false,
                cancel: Arc::new(AtomicBool::new(false)),
                events,
                events_tx,
                progress: None,
                log: Vec::new(),
                last: None,
                auto: true,
                last_started: None,
            },
            key: api::find_key().map(|(_, source)| source).map_err(|e| e.to_string()),
            tab: Tab::Overview,
            trend_days: 90,
            volume_metric: VolumeMetric::Time,
            volume_weeks: 16,
            activity_filter: String::new(),
            activity_sport: None,
            selected_activity: None,
            ride: None,
            ride_prefs: RidePrefs::default(),
            power_model: PowerModel::default(),
            ride_events,
            ride_events_tx,
        };
        app.reload();
        app.power_model = app.stored_power_model();
        if app.key.is_ok() {
            app.start_sync(Range::Recent);
        } else {
            app.tab = Tab::Sync;
        }
        app
    }

    /// Reads everything from the database again.
    fn reload(&mut self) {
        let Ok(db) = &self.db else { return };
        self.data = Data {
            days: db.load().unwrap_or_default(),
            sleeps: db.load().unwrap_or_default(),
            hrvs: db.load().unwrap_or_default(),
            activities: db.load().unwrap_or_default(),
            weights: db.load().unwrap_or_default(),
            coverage: db.coverage().unwrap_or_default(),
            ride_files: db.activity_file_totals().unwrap_or_default(),
            last_sync_unix: db.meta("last_sync_unix").ok().flatten().and_then(|v| v.parse().ok()),
        };
        let chosen = db.meta("units").ok().flatten();
        self.units = match chosen.as_deref() {
            Some("metric") => Units::Metric,
            Some("imperial") => Units::Imperial,
            _ => Units::from_garmin(db.meta("measurement_system").ok().flatten().as_deref()),
        };
    }

    /// The saved power settings. The rider's weight defaults to the latest
    /// weigh-in from Garmin until it is changed by hand.
    fn stored_power_model(&self) -> PowerModel {
        let mut model = PowerModel::default();
        if let Some(kg) = self.data.weights.iter().rev().find_map(|w| w.kg) {
            model.rider_kg = kg;
        }
        let Ok(db) = &self.db else { return model };
        let stored = |key: &str| db.meta(key).ok().flatten().and_then(|v| v.parse::<f64>().ok()).filter(|v| *v > 0.0);
        model.rider_kg = stored("power_rider_kg").unwrap_or(model.rider_kg);
        model.bike_kg = stored("power_bike_kg").unwrap_or(model.bike_kg);
        model.cda = stored("power_cda").unwrap_or(model.cda);
        model.crr = stored("power_crr").unwrap_or(model.crr);
        model
    }

    fn save_power_model(&self) {
        let Ok(db) = &self.db else { return };
        let model = &self.power_model;
        for (key, value) in [
            ("power_rider_kg", model.rider_kg),
            ("power_bike_kg", model.bike_kg),
            ("power_cda", model.cda),
            ("power_crr", model.crr),
        ] {
            let _ = db.set_meta(key, &format!("{value:.4}"));
        }
    }

    /// Opens the ride view for an activity and starts getting its file.
    fn open_ride(&mut self, activity_id: i64, fresh: bool) {
        self.ride = Some(OpenRide { activity_id, status: RideStatus::Loading });
        self.ride_prefs.hover = None;
        ride_loader::spawn(self.db_path.clone(), activity_id, fresh, self.ride_events_tx.clone(), self.wake.clone());
    }

    fn set_units(&mut self, units: Units) {
        self.units = units;
        if let Ok(db) = &self.db {
            let _ = db.set_meta("units", if units == Units::Metric { "metric" } else { "imperial" });
        }
    }

    fn start_sync(&mut self, range: Range) {
        if self.sync.running {
            return;
        }
        self.key = api::find_key().map(|(_, source)| source).map_err(|e| e.to_string());
        self.sync.running = true;
        self.sync.cancel = Arc::new(AtomicBool::new(false));
        self.sync.progress = None;
        self.sync.log.clear();
        self.sync.last_started = Some(Instant::now());
        sync::spawn(
            self.db_path.clone(),
            range,
            self.sync.events_tx.clone(),
            self.wake.clone(),
            self.sync.cancel.clone(),
        );
    }

    fn receive(&mut self) {
        let loaded: Vec<Loaded> = self.ride_events.try_iter().collect();
        for Loaded { activity_id, result } in loaded {
            // A file that arrives after the view moved on is still stored; just not shown.
            if let Some(open) = &mut self.ride
                && open.activity_id == activity_id
            {
                open.status = match result {
                    Ok(track) => RideStatus::Ready(Box::new(ride::analyse(track, &self.power_model))),
                    Err(message) => RideStatus::Failed(message),
                };
            }
            if let Ok(db) = &self.db {
                self.data.ride_files = db.activity_file_totals().unwrap_or_default();
            }
        }

        let events: Vec<SyncEvent> = self.sync.events.try_iter().collect();
        for event in events {
            match event {
                SyncEvent::Started { from, to } => {
                    self.sync.log.push(format!("Syncing {from} to {to}"));
                }
                SyncEvent::Progress { label, done, total } => {
                    self.sync.progress = Some((label, done, total));
                }
                SyncEvent::Warning(message) => self.sync.log.push(format!("Skipped: {message}")),
                SyncEvent::Finished(result) => {
                    self.sync.running = false;
                    self.sync.progress = None;
                    match &result {
                        Ok(summary) => self.sync.log.push(format!(
                            "Done: {} days, {} nights, {} HRV readings, {} activities, {} weigh-ins in {} requests",
                            summary.days, summary.nights, summary.hrv, summary.activities, summary.weights, summary.requests
                        )),
                        Err(message) => self.sync.log.push(format!("Failed: {message}")),
                    }
                    self.sync.last = Some(result);
                    self.reload();
                }
            }
        }

        let due = self.sync.last_started.is_none_or(|started| started.elapsed() >= AUTO_SYNC_EVERY);
        if self.sync.auto && due && !self.sync.running && self.key.is_ok() && self.sync.last_started.is_some() {
            self.start_sync(Range::Recent);
        }
    }

    fn today(&self) -> NaiveDate {
        Local::now().date_naive()
    }

    // -----------------------------------------------------------------
    // Top bar
    // -----------------------------------------------------------------

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Garmin Dash");
            ui.separator();
            for (tab, label) in [
                (Tab::Overview, "Overview"),
                (Tab::Trends, "Trends"),
                (Tab::Training, "Training"),
                (Tab::Activities, "Activities"),
                (Tab::Sync, "Sync"),
            ] {
                ui.selectable_value(&mut self.tab, tab, label);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mut units = self.units;
                egui::ComboBox::from_id_salt("units")
                    .selected_text(units.label())
                    .width(80.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut units, Units::Imperial, Units::Imperial.label());
                        ui.selectable_value(&mut units, Units::Metric, Units::Metric.label());
                    });
                if units != self.units {
                    self.set_units(units);
                }
                if self.sync.running {
                    let label = match &self.sync.progress {
                        Some((label, done, total)) => format!("{label} ({done}/{total})"),
                        None => "Starting sync…".to_string(),
                    };
                    ui.label(RichText::new(label).color(BLUE));
                    ui.spinner();
                } else {
                    if ui.add_enabled(self.key.is_ok(), egui::Button::new("Sync now")).clicked() {
                        self.start_sync(Range::Recent);
                    }
                    match (&self.sync.last, self.data.last_sync_unix) {
                        (Some(Err(_)), _) => {
                            ui.label(RichText::new("Last sync failed (see Sync tab)").color(BAD));
                        }
                        (_, Some(unix)) => {
                            ui.label(RichText::new(format!("Synced {}", ago(unix))).weak());
                        }
                        _ => {
                            ui.label(RichText::new("Not synced yet").weak());
                        }
                    }
                }
            });
        });
    }

    // -----------------------------------------------------------------
    // Overview
    // -----------------------------------------------------------------

    fn overview(&mut self, ui: &mut egui::Ui) {
        if self.data.days.is_empty() && self.data.activities.is_empty() {
            self.empty_state(ui);
            return;
        }
        let today = self.today();
        let units = self.units;
        let data = &self.data;
        // "Today" for health numbers is the latest day that has any.
        let as_of = data.days.last().map(|d| d.date).unwrap_or(today).min(today);

        ui.label(RichText::new(as_of.format("%A, %B %-d").to_string()).size(18.0).strong());
        ui.add_space(4.0);

        let resting = stats::series(&data.days, |d| d.date, |d| d.resting_hr);
        let stress = stats::series(&data.days, |d| d.date, |d| d.stress_avg);
        let steps = stats::series(&data.days, |d| d.date, |d| d.steps);
        let sleep_hours = stats::series(&data.sleeps, |s| s.date, |s| s.total_s.map(|t| t / 3600.0));
        let hrv = stats::series(&data.hrvs, |h| h.date, |h| h.last_night_avg);
        let latest_day = data.days.iter().rev().find(|d| d.date <= as_of);
        let latest_sleep = data.sleeps.iter().rev().find(|s| s.date <= as_of);
        let latest_hrv = data.hrvs.iter().rev().find(|h| h.date <= as_of);

        ui.label(RichText::new("Recovery").strong());
        ui.horizontal_wrapped(|ui| {
            // Lower resting heart rate is the good direction.
            card(ui, "Resting heart rate", &stats::latest_on_or_before(&resting, as_of).map(|(_, v)| format!("{v:.0} bpm")), &trend_note(&resting, as_of, "bpm", 0, false), None);
            let hrv_color = latest_hrv.and_then(|h| h.status.as_deref()).map(|status| match status {
                "BALANCED" => GOOD,
                "UNBALANCED" => WARN,
                _ => BAD,
            });
            let hrv_note = match latest_hrv {
                Some(Hrv { status, baseline_low: Some(low), baseline_high: Some(high), .. }) => format!(
                    "{} · your range {low:.0}–{high:.0}",
                    status.as_deref().map(|s| s.to_lowercase()).unwrap_or_else(|| "no status".into())
                ),
                _ => trend_note(&hrv, as_of, "ms", 0, true).0,
            };
            card(ui, "HRV last night", &latest_hrv.and_then(|h| h.last_night_avg).map(|v| format!("{v:.0} ms")), &(hrv_note, None), hrv_color);
            let sleep_note = match latest_sleep.and_then(|s| s.score) {
                Some(score) => format!("score {score:.0} · {}", trend_note(&sleep_hours, as_of, "h", 1, true).0),
                None => trend_note(&sleep_hours, as_of, "h", 1, true).0,
            };
            card(ui, "Sleep last night", &latest_sleep.and_then(|s| s.total_s).map(hours_minutes), &(sleep_note, None), None);
            let battery = latest_day.and_then(|d| Some((d.body_battery_high?, d.body_battery_low?)));
            card(ui, "Body Battery", &battery.map(|(high, low)| format!("{high:.0} → {low:.0}")), &("high → low for the day".to_string(), None), None);
            card(ui, "Stress", &stats::latest_on_or_before(&stress, as_of).map(|(_, v)| format!("{v:.0}")), &trend_note(&stress, as_of, "", 0, false), None);
        });
        ui.add_space(8.0);

        ui.label(RichText::new("Activity").strong());
        let week_start = stats::week_start(today);
        let week_days: Vec<&Day> = data.days.iter().filter(|d| d.date >= week_start && d.date <= today).collect();
        let intensity: f64 = week_days.iter().filter_map(|d| d.intensity_minutes()).sum();
        let intensity_goal = latest_day.and_then(|d| d.intensity_goal_min).unwrap_or(150.0);
        let this_week = stats::totals_between(&data.activities, week_start, today);
        let week_total = this_week.values().fold((0usize, 0.0, 0.0), |acc, t| (acc.0 + t.count, acc.1 + t.duration_s, acc.2 + t.distance_m));
        let year_start = NaiveDate::from_ymd_opt(today.year(), 1, 1).unwrap_or(today);
        let year = stats::totals_between(&data.activities, year_start, today);
        let vo2 = data.activities.iter().rev().find_map(|a| Some((a.date, a.vo2max?)));
        let weights = stats::series(&data.weights, |w| w.date, |w| w.kg);

        ui.horizontal_wrapped(|ui| {
            let step_note = match latest_day.and_then(|d| d.step_goal) {
                Some(goal) => format!("goal {} · {}", thousands(goal as i64), trend_note(&steps, as_of, "", 0, true).0),
                None => trend_note(&steps, as_of, "", 0, true).0,
            };
            card(ui, "Steps", &latest_day.and_then(|d| d.steps).map(|s| thousands(s as i64)), &(step_note, None), None);
            card(
                ui,
                "Intensity minutes this week",
                &Some(format!("{intensity:.0} / {intensity_goal:.0}")),
                &("vigorous minutes count double".to_string(), None),
                (intensity >= intensity_goal).then_some(GOOD),
            );
            card(
                ui,
                "Training this week",
                &Some(hours_minutes(week_total.1)),
                &(format!("{} activities · {}", week_total.0, units.distance(week_total.2)), None),
                None,
            );
            if let Some(cycling) = year.get(&Sport::Cycling) {
                card(
                    ui,
                    &format!("Cycling in {}", today.year()),
                    &Some(units.distance(cycling.distance_m)),
                    &(format!("{} rides · {}", cycling.count, hours_minutes(cycling.duration_s)), None),
                    None,
                );
            }
            if let Some((date, value)) = vo2 {
                card(ui, "VO2 max", &Some(format!("{value:.0}")), &(format!("from {}", date.format("%b %-d")), None), None);
            }
            if let Some((date, kg)) = stats::latest_on_or_before(&weights, today) {
                let change = stats::latest_on_or_before(&weights, date - Duration::days(28))
                    .map(|(_, before)| units.weight_value(kg) - units.weight_value(before));
                let note = match change {
                    Some(change) => format!("{change:+.1} {} in 4 weeks", units.weight_unit()),
                    None => format!("on {}", date.format("%b %-d")),
                };
                card(ui, "Weight", &Some(units.weight(kg)), &(note, None), None);
            }
        });
        ui.add_space(8.0);

        // Two small 4-week charts next to the latest activities.
        let from = as_of - Duration::days(27);
        let width = ui.available_width();
        let chart_width = (width * 0.5 - 8.0).max(300.0);
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(chart_width);
                ui.label(RichText::new("Last 4 weeks").strong());
                mini_chart(ui, "ov_rhr", "Resting heart rate (bpm)", RED, &resting, from, as_of, chart_width);
                mini_chart(ui, "ov_hrv", "HRV (ms)", PURPLE, &hrv, from, as_of, chart_width);
                mini_chart(ui, "ov_sleep", "Sleep (hours)", BLUE, &sleep_hours, from, as_of, chart_width);
            });
            ui.vertical(|ui| {
                ui.label(RichText::new("Latest activities").strong());
                if data.activities.is_empty() {
                    ui.label(RichText::new("No activities stored yet.").weak());
                }
                egui::Grid::new("latest_activities").num_columns(5).spacing([14.0, 6.0]).striped(true).show(ui, |ui| {
                    for activity in data.activities.iter().rev().take(9) {
                        ui.label(RichText::new(activity.date.format("%a %b %-d").to_string()).weak());
                        ui.label(RichText::new(type_label(&activity.type_key)).color(sport_color(activity.sport())));
                        ui.label(activity.duration_s.map(clock).unwrap_or_default());
                        ui.label(activity.distance_m.map(|m| units.distance(m)).unwrap_or_default());
                        ui.label(activity.avg_hr.map(|hr| format!("{hr:.0} bpm")).unwrap_or_default());
                        ui.end_row();
                    }
                });
            });
        });
    }

    fn empty_state(&mut self, ui: &mut egui::Ui) {
        ui.add_space(40.0);
        ui.vertical_centered(|ui| {
            ui.heading("No data yet");
            ui.add_space(8.0);
            match (&self.key, self.sync.running) {
                (Err(message), _) => {
                    ui.label(RichText::new(message).color(WARN));
                    ui.label("The Sync tab has the steps.");
                }
                (Ok(_), true) => {
                    ui.spinner();
                    ui.label("Downloading your last 90 days from Garmin…");
                }
                (Ok(_), false) => {
                    if let Some(Err(message)) = &self.sync.last {
                        ui.label(RichText::new(message).color(BAD));
                    }
                    if ui.button("Sync now").clicked() {
                        self.start_sync(Range::Recent);
                    }
                }
            }
        });
    }

    // -----------------------------------------------------------------
    // Trends
    // -----------------------------------------------------------------

    fn trends(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Show");
            for (label, days) in [("30 days", 30), ("90 days", 90), ("6 months", 182), ("1 year", 365), ("Everything", 0)] {
                ui.selectable_value(&mut self.trend_days, days, label);
            }
            ui.label(RichText::new("Thin line or bars: each day. Bold line: 7-day average.").weak());
        });
        ui.separator();

        let today = self.today();
        let data = &self.data;
        let earliest = [
            data.days.first().map(|d| d.date),
            data.sleeps.first().map(|s| s.date),
            data.hrvs.first().map(|h| h.date),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(today);
        let from = if self.trend_days == 0 { earliest } else { today - Duration::days(self.trend_days - 1) };
        let within = |points: Vec<Point>| -> Vec<Point> {
            // Keep a week before the window so the average is right at its left edge.
            points.into_iter().filter(|(date, _)| *date >= from - Duration::days(7)).collect()
        };
        let units = self.units;

        let resting = within(stats::series(&data.days, |d| d.date, |d| d.resting_hr));
        let hrv = within(stats::series(&data.hrvs, |h| h.date, |h| h.last_night_avg));
        let hrv_low = within(stats::series(&data.hrvs, |h| h.date, |h| h.baseline_low));
        let hrv_high = within(stats::series(&data.hrvs, |h| h.date, |h| h.baseline_high));
        let sleep_hours = within(stats::series(&data.sleeps, |s| s.date, |s| s.total_s.map(|t| t / 3600.0)));
        let sleep_score = within(stats::series(&data.sleeps, |s| s.date, |s| s.score));
        let battery_high = within(stats::series(&data.days, |d| d.date, |d| d.body_battery_high));
        let battery_low = within(stats::series(&data.days, |d| d.date, |d| d.body_battery_low));
        let stress = within(stats::series(&data.days, |d| d.date, |d| d.stress_avg));
        let steps = within(stats::series(&data.days, |d| d.date, |d| d.steps));
        let weight = within(stats::series(&data.weights, |w| w.date, |w| w.kg.map(|kg| units.weight_value(kg))));

        if resting.is_empty() && hrv.is_empty() && sleep_hours.is_empty() && steps.is_empty() {
            ui.label(RichText::new("No health data stored for this period.").weak());
            return;
        }

        let link = ui.scope_id().with("trend_dates");
        let x_range = (day_number(from) - 0.5, day_number(today) + 0.5);
        let width = ui.available_width() - 12.0;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let chart = |ui: &mut egui::Ui, title: &str, id: &'static str, zero: bool, draw: &dyn Fn(&mut egui_plot::PlotUi)| {
                ui.label(RichText::new(title).strong());
                let mut plot = date_plot(id, x_range).height(170.0).width(width).link_axis(link, [true, false]);
                if zero {
                    plot = plot.include_y(0.0);
                }
                plot.show(ui, |plot_ui| draw(plot_ui));
                ui.add_space(6.0);
            };
            let daily_and_average = |plot_ui: &mut egui_plot::PlotUi, name: &str, points: &[Point], color: Color32| {
                plot_ui.line(Line::new(format!("{name}, daily"), plot_points(points)).color(color.gamma_multiply(0.45)).width(1.0));
                plot_ui.line(Line::new(format!("{name}, 7-day average"), plot_points(&stats::rolling_mean(points, 7, 3))).color(color).width(2.5));
            };

            if !resting.is_empty() {
                chart(ui, "Resting heart rate (bpm)", "t_rhr", false, &|p| daily_and_average(p, "Resting HR", &resting, RED));
            }
            if !hrv.is_empty() {
                chart(ui, "Overnight HRV (ms)", "t_hrv", false, &|p| {
                    p.line(Line::new("Your balanced range", plot_points(&hrv_low)).color(GRAY.gamma_multiply(0.6)).width(1.0));
                    p.line(Line::new("Your balanced range", plot_points(&hrv_high)).color(GRAY.gamma_multiply(0.6)).width(1.0));
                    daily_and_average(p, "HRV", &hrv, PURPLE);
                });
            }
            if !sleep_hours.is_empty() {
                chart(ui, "Sleep (hours)", "t_sleep", true, &|p| {
                    let bars = sleep_hours.iter().map(|(d, v)| solid_bar(day_number(*d), *v, 0.8, BLUE.gamma_multiply(0.5))).collect();
                    p.bar_chart(BarChart::new("Hours asleep", bars).color(BLUE.gamma_multiply(0.5)));
                    p.line(Line::new("7-day average", plot_points(&stats::rolling_mean(&sleep_hours, 7, 3))).color(BLUE).width(2.5));
                });
            }
            if !sleep_score.is_empty() {
                chart(ui, "Sleep score", "t_score", false, &|p| daily_and_average(p, "Sleep score", &sleep_score, TEAL));
            }
            if !battery_high.is_empty() {
                chart(ui, "Body Battery (daily high and low)", "t_bb", true, &|p| {
                    p.line(Line::new("High", plot_points(&battery_high)).color(GOOD).width(2.0));
                    p.line(Line::new("Low", plot_points(&battery_low)).color(WARN).width(2.0));
                });
            }
            if !stress.is_empty() {
                chart(ui, "Stress (daily average, 0–100)", "t_stress", true, &|p| daily_and_average(p, "Stress", &stress, WARN));
            }
            if !steps.is_empty() {
                chart(ui, "Steps", "t_steps", true, &|p| {
                    let bars = steps.iter().map(|(d, v)| solid_bar(day_number(*d), *v, 0.8, GOOD.gamma_multiply(0.5))).collect();
                    p.bar_chart(BarChart::new("Steps", bars).color(GOOD.gamma_multiply(0.5)));
                    p.line(Line::new("7-day average", plot_points(&stats::rolling_mean(&steps, 7, 3))).color(GOOD).width(2.5));
                });
            }
            if !weight.is_empty() {
                chart(ui, &format!("Weight ({})", units.weight_unit()), "t_weight", false, &|p| {
                    p.points(Points::new("Weigh-ins", plot_points(&weight)).color(TEAL).radius(3.0));
                    p.line(Line::new("Weight", plot_points(&weight)).color(TEAL.gamma_multiply(0.6)).width(1.5));
                });
            }
        });
    }

    // -----------------------------------------------------------------
    // Training
    // -----------------------------------------------------------------

    fn training(&mut self, ui: &mut egui::Ui) {
        if self.data.activities.is_empty() {
            ui.label(RichText::new("No activities stored yet.").weak());
            return;
        }
        let today = self.today();
        let units = self.units;
        ui.horizontal(|ui| {
            ui.label("Weekly");
            ui.selectable_value(&mut self.volume_metric, VolumeMetric::Time, "hours");
            ui.selectable_value(&mut self.volume_metric, VolumeMetric::Distance, units.distance_unit());
            ui.selectable_value(&mut self.volume_metric, VolumeMetric::Load, "training load");
            ui.separator();
            ui.label("over");
            for (label, weeks) in [("12 weeks", 12), ("16 weeks", 16), ("26 weeks", 26), ("1 year", 52)] {
                ui.selectable_value(&mut self.volume_weeks, weeks, label);
            }
        });

        let data = &self.data;
        let from = stats::week_start(today) - Duration::weeks(self.volume_weeks - 1);
        let weeks = stats::weekly(&data.activities, from, today);
        let metric = self.volume_metric;
        let value = |totals: &stats::Totals| match metric {
            VolumeMetric::Time => totals.duration_s / 3600.0,
            VolumeMetric::Distance => units.distance_value(totals.distance_m),
            VolumeMetric::Load => totals.load,
        };

        // Stacked bars: one chart per sport, each stacked on the previous.
        let mut charts: Vec<BarChart> = Vec::new();
        for sport in Sport::ALL {
            if !weeks.iter().any(|week| week.by_sport.contains_key(&sport)) {
                continue;
            }
            let bars = weeks
                .iter()
                .map(|week| {
                    let height = week.by_sport.get(&sport).map(&value).unwrap_or(0.0);
                    solid_bar(day_number(week.start) + 3.0, height, 5.6, sport_color(sport))
                })
                .collect();
            let chart = BarChart::new(sport.label(), bars).color(sport_color(sport));
            let chart = {
                let below: Vec<&BarChart> = charts.iter().collect();
                chart.stack_on(&below)
            };
            charts.push(chart);
        }
        let x_range = (day_number(from) - 1.0, day_number(today) + 4.0);
        date_plot("volume", x_range)
            .height(230.0)
            .include_y(0.0)
            .legend(Legend::default().position(egui_plot::Corner::LeftTop))
            .show(ui, |plot_ui| {
                for chart in charts {
                    plot_ui.bar_chart(chart);
                }
            });
        ui.add_space(6.0);

        let this_week = weeks.last().map(|w| w.total()).unwrap_or_default();
        let previous: Vec<stats::Totals> = weeks.iter().rev().skip(1).take(4).map(|w| w.total()).collect();
        let average = |f: &dyn Fn(&stats::Totals) -> f64| {
            if previous.is_empty() { 0.0 } else { previous.iter().map(f).sum::<f64>() / previous.len() as f64 }
        };
        ui.horizontal_wrapped(|ui| {
            card(ui, "This week", &Some(hours_minutes(this_week.duration_s)), &(format!("{} activities · {}", this_week.count, units.distance(this_week.distance_m)), None), None);
            card(ui, "Previous 4 weeks, per week", &Some(hours_minutes(average(&|t| t.duration_s))), &(format!("{:.1} activities · {}", average(&|t| t.count as f64), units.distance(average(&|t| t.distance_m))), None), None);
            if this_week.load > 0.0 || average(&|t| t.load) > 0.0 {
                card(ui, "Training load this week", &Some(format!("{:.0}", this_week.load)), &(format!("previous 4 weeks averaged {:.0}", average(&|t| t.load)), None), None);
            }
        });
        ui.add_space(8.0);

        let width = ui.available_width();
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width((width * 0.5).max(380.0));
                ui.label(RichText::new(format!("{} so far", today.year())).strong());
                let year_start = NaiveDate::from_ymd_opt(today.year(), 1, 1).unwrap_or(today);
                let totals = stats::totals_between(&data.activities, year_start, today);
                egui::Grid::new("year_totals").num_columns(5).spacing([18.0, 6.0]).striped(true).show(ui, |ui| {
                    for title in ["Sport", "Activities", "Time", "Distance", "Climbing"] {
                        ui.label(RichText::new(title).weak());
                    }
                    ui.end_row();
                    for (sport, total) in &totals {
                        ui.label(RichText::new(sport.label()).color(sport_color(*sport)));
                        ui.label(total.count.to_string());
                        ui.label(hours_minutes(total.duration_s));
                        ui.label(if total.distance_m > 0.0 { units.distance(total.distance_m) } else { "–".into() });
                        ui.label(if total.elevation_m > 0.0 { units.elevation(total.elevation_m) } else { "–".into() });
                        ui.end_row();
                    }
                });
                if totals.is_empty() {
                    ui.label(RichText::new("Nothing recorded this year in the stored data.").weak());
                }
            });
            ui.vertical(|ui| {
                let vo2: Vec<Point> = data.activities.iter().filter_map(|a| Some((a.date, a.vo2max?))).collect();
                ui.label(RichText::new("VO2 max, from activities that reported one").strong());
                if vo2.is_empty() {
                    ui.label(RichText::new("None of the stored activities include a VO2 max estimate.").weak());
                    return;
                }
                let first = vo2.first().map(|p| p.0).unwrap_or(today);
                date_plot("vo2", (day_number(first) - 2.0, day_number(today) + 2.0))
                    .height(200.0)
                    .show(ui, |plot_ui| {
                        // Whole-number estimates that step up and down: dots read
                        // better than a line zig-zagging between them.
                        plot_ui.points(Points::new("VO2 max", plot_points(&vo2)).color(GOOD).radius(3.0));
                    });
            });
        });
    }

    // -----------------------------------------------------------------
    // Activities
    // -----------------------------------------------------------------

    /// One activity's route and charts, in place of the activity list.
    fn ride(&mut self, ui: &mut egui::Ui) {
        let Some(open) = &self.ride else { return };
        let activity_id = open.activity_id;
        let Some(activity) = self.data.activities.iter().find(|a| a.id == activity_id) else {
            self.ride = None;
            return;
        };
        let mut action = ride_view::Action::None;
        match &open.status {
            RideStatus::Ready(ride) => {
                action = ride_view::show(ui, activity, ride, &mut self.ride_prefs, &mut self.power_model, self.units);
            }
            status => {
                ui.horizontal(|ui| {
                    if ui.button("← Activities").clicked() {
                        action = ride_view::Action::Back;
                    }
                    ui.label(RichText::new(&activity.name).strong().size(16.0));
                    ui.label(RichText::new(&activity.start_local).weak());
                });
                ui.add_space(12.0);
                match status {
                    RideStatus::Failed(message) => {
                        ui.label(RichText::new("This activity's recording could not be shown.").color(WARN));
                        ui.label(message);
                        if ui.button("Try again").clicked() {
                            action = ride_view::Action::DownloadAgain;
                        }
                    }
                    _ => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Getting the recorded file…");
                        });
                    }
                }
            }
        }
        match action {
            ride_view::Action::None => {}
            ride_view::Action::Back => self.ride = None,
            ride_view::Action::DownloadAgain => self.open_ride(activity_id, true),
            ride_view::Action::ModelChanged => {
                self.save_power_model();
                if let Some(OpenRide { status: RideStatus::Ready(ride), .. }) = &mut self.ride {
                    **ride = ride::analyse(ride.track.clone(), &self.power_model);
                }
            }
        }
    }

    fn activities(&mut self, ui: &mut egui::Ui) {
        if self.ride.is_some() {
            self.ride(ui);
            return;
        }
        let units = self.units;
        let mut open_ride: Option<i64> = None;
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.activity_filter).hint_text("Filter by name, type or place").desired_width(260.0));
            ui.selectable_value(&mut self.activity_sport, None, "All");
            for sport in Sport::ALL {
                if self.data.activities.iter().any(|a| a.sport() == sport) {
                    ui.selectable_value(&mut self.activity_sport, Some(sport), sport.label());
                }
            }
        });
        let needle = self.activity_filter.trim().to_lowercase();
        let sport = self.activity_sport;
        let visible: Vec<&Activity> = self
            .data
            .activities
            .iter()
            .rev()
            .filter(|a| sport.is_none_or(|s| a.sport() == s))
            .filter(|a| {
                needle.is_empty()
                    || a.name.to_lowercase().contains(&needle)
                    || a.type_key.replace('_', " ").contains(&needle)
                    || a.location.as_deref().is_some_and(|l| l.to_lowercase().contains(&needle))
            })
            .collect();
        ui.label(RichText::new(format!("{} activities", visible.len())).weak());
        ui.separator();

        if let Some(activity) = self.selected_activity.and_then(|id| self.data.activities.iter().find(|a| a.id == id)) {
            egui::Panel::bottom("activity_detail").resizable(true).default_size(150.0).show(ui, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&activity.name).strong().size(15.0));
                    ui.label(RichText::new(type_label(&activity.type_key)).color(sport_color(activity.sport())));
                    ui.label(RichText::new(&activity.start_local).weak());
                    if let Some(place) = &activity.location {
                        ui.label(RichText::new(place).weak());
                    }
                    if ui
                        .button("View ride")
                        .on_hover_text("The route and second-by-second charts, from the activity's recorded file. Double-clicking the row does the same.")
                        .clicked()
                    {
                        open_ride = Some(activity.id);
                    }
                });
                let field = |label: &str, value: Option<String>| value.map(|value| (label.to_string(), value));
                let fields: Vec<(String, String)> = [
                    field("Time", activity.duration_s.map(clock)),
                    field("Moving time", activity.moving_s.map(clock)),
                    field("Distance", activity.distance_m.map(|m| units.distance(m))),
                    field("Average speed", activity.avg_speed_mps.map(|s| units.speed(s))),
                    field("Top speed", activity.max_speed_mps.map(|s| units.speed(s))),
                    field("Climbing", activity.elevation_gain_m.map(|m| units.elevation(m))),
                    field("Average heart rate", activity.avg_hr.map(|v| format!("{v:.0} bpm"))),
                    field("Max heart rate", activity.max_hr.map(|v| format!("{v:.0} bpm"))),
                    field("Average power", activity.avg_power.map(|v| format!("{v:.0} W"))),
                    field("Normalized power", activity.norm_power.map(|v| format!("{v:.0} W"))),
                    field("Cadence", activity.avg_cadence.map(|v| format!("{v:.0}"))),
                    field("Calories", activity.calories.map(|v| thousands(v as i64))),
                    field("Aerobic effect", activity.aerobic_te.map(|v| format!("{v:.1}"))),
                    field("Anaerobic effect", activity.anaerobic_te.map(|v| format!("{v:.1}"))),
                    field("Training load", activity.training_load.map(|v| format!("{v:.0}"))),
                    field("Benefit", activity.te_label.as_deref().map(|l| type_label(&l.to_lowercase()))),
                    field("VO2 max", activity.vo2max.map(|v| format!("{v:.0}"))),
                    field("Body Battery", activity.body_battery_change.map(|v| format!("{v:+.0}"))),
                ]
                .into_iter()
                .flatten()
                .collect();
                ui.horizontal_wrapped(|ui| {
                    for (label, value) in fields {
                        ui.vertical(|ui| {
                            ui.label(RichText::new(label).small().weak());
                            ui.label(RichText::new(value).size(15.0));
                        });
                        ui.add_space(14.0);
                    }
                });
            });
        }

        if visible.is_empty() {
            ui.label(RichText::new("No activities match.").weak());
            return;
        }
        let row_height = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
        let mut clicked: Option<i64> = None;
        let this_year = self.today().year();
        // Text can normally be selected with the mouse, which makes each piece
        // of text claim the pointer: rows would only highlight and take clicks
        // in the gaps between words. Turn that off so the whole row responds.
        ui.style_mut().interaction.selectable_labels = false;
        TableBuilder::new(ui)
            .striped(true)
            .sense(egui::Sense::click())
            .column(Column::exact(104.0))
            .column(Column::exact(130.0))
            .column(Column::initial(230.0).at_least(100.0).clip(true).resizable(true))
            .columns(Column::exact(82.0), 8)
            .column(Column::remainder())
            .header(22.0, |mut header| {
                for title in ["Date", "Type", "Name", "Time", "Distance", "Speed", "Avg HR", "Max HR", "Climbing", "Effect", "Load", "Calories"] {
                    header.col(|ui| {
                        ui.strong(title);
                    });
                }
            })
            .body(|body| {
                body.rows(row_height, visible.len(), |mut row| {
                    let activity = visible[row.index()];
                    row.set_selected(self.selected_activity == Some(activity.id));
                    let dash = || "–".to_string();
                    row.col(|ui| {
                        let format = if activity.date.year() == this_year { "%a %b %-d" } else { "%b %-d, %Y" };
                        ui.label(activity.date.format(format).to_string());
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(type_label(&activity.type_key)).color(sport_color(activity.sport())));
                    });
                    row.col(|ui| {
                        ui.label(&activity.name);
                    });
                    for text in [
                        activity.duration_s.map(clock),
                        activity.distance_m.map(|m| units.distance(m)),
                        activity.avg_speed_mps.map(|s| units.speed(s)),
                        activity.avg_hr.map(|v| format!("{v:.0}")),
                        activity.max_hr.map(|v| format!("{v:.0}")),
                        activity.elevation_gain_m.filter(|&m| m > 0.0).map(|m| units.elevation(m)),
                        activity.aerobic_te.map(|v| format!("{v:.1}")),
                        activity.training_load.map(|v| format!("{v:.0}")),
                        activity.calories.map(|v| thousands(v as i64)),
                    ] {
                        row.col(|ui| {
                            ui.label(text.unwrap_or_else(dash));
                        });
                    }
                    let response = row.response();
                    if response.double_clicked() {
                        open_ride = Some(activity.id);
                    } else if response.clicked() {
                        clicked = Some(activity.id);
                    }
                });
            });
        if let Some(id) = clicked {
            self.selected_activity = if self.selected_activity == Some(id) { None } else { Some(id) };
        }
        if let Some(id) = open_ride {
            self.selected_activity = Some(id);
            self.open_ride(id, false);
        }
    }

    // -----------------------------------------------------------------
    // Sync
    // -----------------------------------------------------------------

    fn sync_tab(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Connection").strong());
        match &self.key {
            Ok(source) => {
                ui.label(RichText::new(format!("API key found in {source}")).color(GOOD));
            }
            Err(message) => {
                ui.label(RichText::new(message).color(WARN));
                ui.label("To set it up:");
                ui.label("1. In Garmin Connect on the web, open Settings, then Personal API Key, and create a key.");
                ui.label("2. Copy the key, then run this in Terminal:");
                ui.label(RichText::new("mkdir -p ~/.garmin-dash && pbpaste > ~/.garmin-dash/api-key && chmod 600 ~/.garmin-dash/api-key").monospace());
                if ui.button("I've saved the key").clicked() {
                    self.key = api::find_key().map(|(_, source)| source).map_err(|e| e.to_string());
                    if self.key.is_ok() {
                        self.start_sync(Range::Recent);
                    }
                }
            }
        }
        if let Ok(base) = api::base_url()
            && base != api::DEFAULT_BASE_URL {
                ui.label(RichText::new(format!("Using a non-standard server: {base}")).color(WARN));
            }
        ui.label(RichText::new("Keys expire (you chose how long when creating it). When Garmin rejects the key, create a new one and save it to the same file.").weak());
        ui.add_space(10.0);

        ui.label(RichText::new("Sync").strong());
        ui.horizontal(|ui| {
            if self.sync.running {
                if ui.button("Stop").clicked() {
                    self.sync.cancel.store(true, Ordering::Relaxed);
                }
                if let Some((label, done, total)) = &self.sync.progress {
                    ui.add(egui::ProgressBar::new(*done as f32 / (*total).max(1) as f32).desired_width(260.0).text(label.clone()));
                } else {
                    ui.spinner();
                }
            } else {
                let ready = self.key.is_ok();
                if ui.add_enabled(ready, egui::Button::new("Sync recent days")).clicked() {
                    self.start_sync(Range::Recent);
                }
                ui.label("or load history:");
                for (label, days) in [("6 months", 183), ("1 year", 365), ("2 years", 730), ("5 years", 1826)] {
                    if ui.add_enabled(ready, egui::Button::new(label)).clicked() {
                        self.start_sync(Range::LastDays(days));
                    }
                }
            }
        });
        ui.checkbox(&mut self.sync.auto, "Sync automatically every hour while the app is open");
        ui.label(RichText::new("Requests are spaced out and history is fetched in chunks, so a 5-year download takes a few minutes.").weak());
        if let Some(unix) = self.data.last_sync_unix {
            ui.label(format!("Last successful sync: {}", ago(unix)));
        }
        ui.add_space(4.0);
        for line in self.sync.log.iter().rev().take(12).rev() {
            let color = if line.starts_with("Failed") {
                BAD
            } else if line.starts_with("Skipped") {
                WARN
            } else {
                ui.visuals().text_color()
            };
            ui.label(RichText::new(line).color(color));
        }
        ui.add_space(10.0);

        ui.label(RichText::new("Stored data").strong());
        match &self.db {
            Err(message) => {
                ui.label(RichText::new(message).color(BAD));
            }
            Ok(_) => {
                ui.label(RichText::new(self.db_path.display().to_string()).monospace().weak());
                egui::Grid::new("coverage").num_columns(4).spacing([24.0, 6.0]).striped(true).show(ui, |ui| {
                    for title in ["Table", "Rows", "From", "To"] {
                        ui.label(RichText::new(title).weak());
                    }
                    ui.end_row();
                    for coverage in &self.data.coverage {
                        ui.label(RichText::new(coverage.table).monospace());
                        ui.label(thousands(coverage.rows));
                        ui.label(coverage.first.as_deref().unwrap_or("–"));
                        ui.label(coverage.last.as_deref().unwrap_or("–"));
                        ui.end_row();
                    }
                });
                let (files, bytes) = self.data.ride_files;
                if files > 0 {
                    ui.label(format!(
                        "Recorded files for {} {} are stored ({:.1} MB), downloaded when you first open a ride.",
                        thousands(files),
                        if files == 1 { "activity" } else { "activities" },
                        bytes as f64 / 1_048_576.0
                    ));
                }
                ui.label(RichText::new("It is a normal SQLite file. Every response from Garmin is also kept as-is in the `raw` table.").weak());
            }
        }
    }
}

impl eframe::App for DashApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.receive();
        // Wake up now and then for the hourly sync and "synced 5 min ago".
        ui.ctx().request_repaint_after(StdDuration::from_secs(30));

        egui::Panel::top("top_bar").show(ui, |ui| self.top_bar(ui));
        egui::CentralPanel::default().show(ui, |ui| match self.tab {
            Tab::Overview => self.overview(ui),
            Tab::Trends => self.trends(ui),
            Tab::Training => self.training(ui),
            Tab::Activities => self.activities(ui),
            Tab::Sync => self.sync_tab(ui),
        });
    }
}

// ---------------------------------------------------------------------------
// Shared pieces
// ---------------------------------------------------------------------------

/// A readout card: small title, large value, small note. The note may
/// carry its own color (for better/worse comparisons).
fn card(ui: &mut egui::Ui, title: &str, value: &Option<String>, note: &(String, Option<Color32>), value_color: Option<Color32>) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_min_width(150.0);
        ui.vertical(|ui| {
            ui.label(RichText::new(title).small().weak());
            let text = RichText::new(value.as_deref().unwrap_or("–")).size(22.0);
            ui.label(match value_color {
                Some(color) => text.color(color),
                None => text,
            });
            let note_text = RichText::new(&note.0).small();
            ui.label(match note.1 {
                Some(color) => note_text.color(color),
                None => note_text.weak(),
            });
        });
    });
}

/// "7-day avg 51 · 2 lower than usual", colored by whether that is good.
fn trend_note(points: &[Point], as_of: NaiveDate, unit: &str, decimals: usize, higher_is_better: bool) -> (String, Option<Color32>) {
    let Some(comparison) = stats::compare(points, as_of) else {
        return ("no recent data".to_string(), None);
    };
    let unit = if unit.is_empty() { String::new() } else { format!(" {unit}") };
    let average = format!("7-day avg {:.decimals$}{unit}", comparison.recent);
    let Some(delta) = comparison.delta() else {
        return (average, None);
    };
    // Changes smaller than what the display rounds to aren't worth a color.
    let threshold = 0.5 * 10f64.powi(-(decimals as i32));
    if delta.abs() < threshold {
        return (format!("{average} · same as usual"), None);
    }
    let direction = if delta > 0.0 { "higher" } else { "lower" };
    let color = if (delta > 0.0) == higher_is_better { GOOD } else { WARN };
    (format!("{average} · {:.decimals$} {direction} than usual", delta.abs()), Some(color))
}

/// A bar drawn in one flat color (the library's default is a faint fill
/// with an outline, which turns to mush when bars are narrow).
fn solid_bar(x: f64, height: f64, width: f64, color: Color32) -> Bar {
    Bar::new(x, height).width(width).fill(color).stroke(egui::Stroke::NONE)
}

/// A plot whose x-axis is calendar dates.
fn date_plot(id: &'static str, x_range: (f64, f64)) -> Plot<'static> {
    let span = x_range.1 - x_range.0;
    Plot::new(id)
        .include_x(x_range.0)
        .include_x(x_range.1)
        .y_axis_min_width(44.0)
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .x_grid_spacer(axis::date_spacer)
        .y_grid_spacer(axis::nice_spacer)
        .x_axis_formatter(move |mark: GridMark, _range| axis::date_label(mark.value, span))
        .label_formatter(|hover| match hover {
            HoverPosition::NearDataPoint { plot_name, position, .. } => {
                let date = date_of(position.x).map(|d| d.format("%a %b %-d, %Y").to_string()).unwrap_or_default();
                Some(format!("{plot_name}\n{date}\n{:.1}", position.y))
            }
            _ => None,
        })
}

#[allow(clippy::too_many_arguments)]
fn mini_chart(ui: &mut egui::Ui, id: &'static str, title: &str, color: Color32, points: &[Point], from: NaiveDate, to: NaiveDate, width: f32) {
    let window: Vec<Point> = points.iter().filter(|(date, _)| *date >= from && *date <= to).copied().collect();
    ui.label(RichText::new(title).small().weak());
    date_plot(id, (day_number(from) - 0.5, day_number(to) + 0.5))
        .height(92.0)
        .width(width)
        .show(ui, |plot_ui| {
            plot_ui.line(Line::new(title.to_string(), plot_points(&window)).color(color).width(2.0));
            plot_ui.points(Points::new(title.to_string(), plot_points(&window)).color(color).radius(2.0));
        });
}

/// "just now", "12 min ago", "3 h ago", "2 days ago".
fn ago(unix: i64) -> String {
    describe_age(chrono::Utc::now().timestamp() - unix)
}

fn describe_age(seconds: i64) -> String {
    match seconds {
        s if s < 90 => "just now".to_string(),
        s if s < 3600 => format!("{} min ago", s / 60),
        s if s < 2 * 86_400 => format!("{} h ago", s / 3600),
        s => format!("{} days ago", s / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, day).unwrap()
    }

    #[test]
    fn day_numbers_round_trip() {
        let date = d(17);
        assert_eq!(date_of(day_number(date)), Some(date));
        assert_eq!(date_of(day_number(date) + 0.4), Some(date));
        assert_eq!(day_number(d(18)) - day_number(d(17)), 1.0);
    }

    #[test]
    fn describes_ages() {
        assert_eq!(describe_age(5), "just now");
        assert_eq!(describe_age(12 * 60), "12 min ago");
        assert_eq!(describe_age(3 * 3600 + 5), "3 h ago");
        assert_eq!(describe_age(3 * 86_400), "3 days ago");
    }

    #[test]
    fn trend_notes_say_which_way_and_whether_that_is_good() {
        // 28 days at 55, then 7 days at 51, ending Dec 17.
        let start = d(17) - Duration::days(34);
        let points: Vec<Point> = (0..35).map(|i| (start + Duration::days(i), if i < 28 { 55.0 } else { 51.0 })).collect();

        // Resting heart rate: lower is better.
        let (text, color) = trend_note(&points, d(17), "bpm", 0, false);
        assert_eq!(text, "7-day avg 51 bpm · 4 lower than usual");
        assert_eq!(color, Some(GOOD));
        // The same drop in HRV would be the wrong direction.
        assert_eq!(trend_note(&points, d(17), "ms", 0, true).1, Some(WARN));

        // No change worth mentioning.
        let flat: Vec<Point> = (0..35).map(|i| (start + Duration::days(i), 55.2)).collect();
        assert_eq!(trend_note(&flat, d(17), "bpm", 0, false), ("7-day avg 55 bpm · same as usual".to_string(), None));

        // Not enough history for a baseline, and no data at all.
        assert_eq!(trend_note(&points[30..], d(17), "", 1, true), ("7-day avg 51.0".to_string(), None));
        assert_eq!(trend_note(&[], d(17), "", 0, true).0, "no recent data");
    }
}
