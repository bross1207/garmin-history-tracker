//! The ride view: one activity's route and its second-by-second data.
//!
//! Left: the route, drawn from the recorded positions and colored by a
//! measure you pick. Right: a chart per measure on a shared distance (or
//! time) axis. Pointing at the route or at any chart marks the same moment
//! on all of them and lists its values.
//!
//! The route is drawn on a plain background with a scale bar, north up.
//! There are no map tiles, so nothing about where you ride is sent anywhere.

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use egui_plot::{GridInput, GridMark, HoverPosition, Line, Plot, PlotPoints, VLine};

use crate::model::Activity;
use crate::ride::{self, Measure, PowerModel, Ride};
use crate::units::{clock, thousands, type_label, Units};

/// What the view remembers between frames and between rides.
pub struct RidePrefs {
    pub color_by: Measure,
    /// Charts against time instead of distance.
    pub by_time: bool,
    /// The point under the pointer, on the route or a chart.
    pub hover: Option<usize>,
}

impl Default for RidePrefs {
    fn default() -> Self {
        RidePrefs { color_by: Measure::Speed, by_time: false, hover: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    Back,
    /// The power settings changed: work the ride out again.
    ModelChanged,
    DownloadAgain,
}

const CHARTED: [Measure; 7] = [
    Measure::Elevation,
    Measure::Speed,
    Measure::HeartRate,
    Measure::Breathing,
    Measure::Power,
    Measure::Cadence,
    Measure::Temperature,
];

fn measure_color(measure: Measure) -> Color32 {
    match measure {
        Measure::Elevation => Color32::from_rgb(150, 170, 150),
        Measure::Speed => Color32::from_rgb(90, 160, 245),
        Measure::HeartRate => Color32::from_rgb(240, 110, 110),
        Measure::Breathing => Color32::from_rgb(80, 200, 210),
        Measure::Power => Color32::from_rgb(240, 180, 60),
        Measure::Cadence => Color32::from_rgb(190, 140, 235),
        Measure::Grade => Color32::from_rgb(200, 200, 120),
        Measure::Temperature => Color32::from_rgb(235, 150, 90),
    }
}

/// A measure's unit and its value converted for display.
fn unit(measure: Measure, units: Units) -> &'static str {
    match measure {
        Measure::Elevation => units.elevation_unit(),
        Measure::Speed => units.speed_unit(),
        Measure::HeartRate => "bpm",
        Measure::Breathing => "breaths/min",
        Measure::Power => "W",
        Measure::Cadence => "rpm",
        Measure::Grade => "%",
        Measure::Temperature => units.temperature_unit(),
    }
}

fn shown(measure: Measure, units: Units, value: f64) -> f64 {
    match measure {
        Measure::Elevation => units.elevation_value(value),
        Measure::Speed => units.speed_value(value),
        Measure::Temperature => units.temperature_value(value),
        _ => value,
    }
}

fn decimals(measure: Measure) -> usize {
    match measure {
        Measure::Speed | Measure::Grade | Measure::Breathing => 1,
        _ => 0,
    }
}

fn format_value(measure: Measure, units: Units, value: f64) -> String {
    format!("{:.*} {}", decimals(measure), shown(measure, units, value), unit(measure, units))
}

/// What the power measure is called for this ride.
fn label(measure: Measure, ride: &Ride) -> &'static str {
    match measure {
        Measure::Power if !ride.power_is_measured => "Estimated power",
        other => other.label(),
    }
}

/// Blue (low) through green and yellow to red (high). `t` is 0 to 1.
pub fn scale_color(t: f64) -> Color32 {
    const STOPS: [(f64, f64, f64); 5] =
        [(70.0, 120.0, 245.0), (60.0, 200.0, 220.0), (100.0, 210.0, 110.0), (240.0, 210.0, 70.0), (235.0, 80.0, 70.0)];
    let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
    let position = t * (STOPS.len() - 1) as f64;
    let index = (position.floor() as usize).min(STOPS.len() - 2);
    let mix = position - index as f64;
    let (a, b) = (STOPS[index], STOPS[index + 1]);
    let blend = |x: f64, y: f64| (x + (y - x) * mix).round() as u8;
    Color32::from_rgb(blend(a.0, b.0), blend(a.1, b.1), blend(a.2, b.2))
}

/// A round length for a scale bar: 1, 2 or 5 times a power of ten, at
/// most `max`.
pub fn nice_length(max: f64) -> f64 {
    if max <= 0.0 || !max.is_finite() {
        return 1.0;
    }
    let power = 10f64.powf(max.log10().floor());
    [5.0, 2.0, 1.0].into_iter().map(|m| m * power).find(|v| *v <= max).unwrap_or(power)
}

pub fn show(
    ui: &mut egui::Ui,
    activity: &Activity,
    ride: &Ride,
    prefs: &mut RidePrefs,
    model: &mut PowerModel,
    units: Units,
) -> Action {
    let mut action = Action::None;
    ui.horizontal(|ui| {
        if ui.button("← Activities").clicked() {
            action = Action::Back;
        }
        ui.label(RichText::new(&activity.name).strong().size(16.0));
        ui.label(RichText::new(type_label(&activity.type_key)).weak());
        ui.label(RichText::new(&activity.start_local).weak());
        if let Some(place) = &activity.location {
            ui.label(RichText::new(place).weak());
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .small_button("Download again")
                .on_hover_text("Fetch this activity's file from Garmin again, replacing the stored copy.")
                .clicked()
            {
                action = Action::DownloadAgain;
            }
            ui.label(RichText::new(format!("{} points", thousands(ride.track.points.len() as i64))).weak());
        });
    });
    ui.add_space(2.0);
    summary(ui, activity, ride, units);
    if !ride.power_is_measured && ride.has(Measure::Power) && power_settings(ui, model, units) {
        action = Action::ModelChanged;
    }
    ui.separator();

    let hover_before = prefs.hover;
    let mut hover_now: Option<usize> = None;
    let area = ui.available_rect_before_wrap();
    if ride.has_position {
        let map_width = (area.width() * 0.42).clamp(260.0, 620.0).min(area.width() - 200.0);
        let (map_rect, chart_rect) = area.split_left_right_at_x(area.left() + map_width);
        ui.scope_builder(egui::UiBuilder::new().max_rect(map_rect.shrink2(Vec2::new(4.0, 0.0))), |ui| {
            if let Some(index) = route(ui, ride, prefs, units, hover_before) {
                hover_now = Some(index);
            }
        });
        let chart_rect = Rect::from_min_max(chart_rect.min + Vec2::new(4.0, 0.0), chart_rect.max - Vec2::new(12.0, 0.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(chart_rect), |ui| {
            if let Some(index) = charts(ui, ride, prefs, units, hover_before) {
                hover_now = Some(index);
            }
        });
    } else {
        ui.label(RichText::new("No positions were recorded (an indoor activity?), so there is no route to draw.").weak());
        if let Some(index) = charts(ui, ride, prefs, units, hover_before) {
            hover_now = Some(index);
        }
    }
    prefs.hover = hover_now;
    action
}

fn summary(ui: &mut egui::Ui, activity: &Activity, ride: &Ride, units: Units) {
    let s = &ride.summary;
    let estimated = !ride.power_is_measured;
    let name = |measured: &str, guess: &str| if estimated { guess.to_string() } else { measured.to_string() };
    let field = |label: String, value: Option<String>| value.map(|value| (label, value));
    // Garmin's own climbing figure, when it gave one, is what Connect shows.
    let climbing = activity.elevation_gain_m.or(s.ascent_m);
    let fields: Vec<(String, String)> = [
        field("Distance".into(), Some(units.distance(s.distance_m))),
        field("Moving time".into(), Some(clock(s.moving_s))),
        field("Elapsed".into(), Some(clock(s.elapsed_s))),
        field("Average speed".into(), s.avg_moving_speed.map(|v| units.speed(v))),
        field("Top speed".into(), s.max_speed.map(|v| units.speed(v))),
        field("Climbing".into(), climbing.map(|m| units.elevation(m))),
        field("Steepest".into(), s.max_grade.filter(|g| *g > 0.005).map(|g| format!("{:.0}%", g * 100.0))),
        field("Heart rate".into(), s.avg_hr.zip(s.max_hr).map(|(a, m)| format!("{a:.0} avg, {m:.0} max"))),
        field("Breathing".into(), s.avg_breathing.zip(s.max_breathing).map(|(a, m)| format!("{a:.0} avg, {m:.0} max"))),
        field(name("Average power", "Est. average power"), s.avg_power.map(|w| format!("{w:.0} W"))),
        field(name("Normalized power", "Est. normalized power"), s.normalized_power.map(|w| format!("{w:.0} W"))),
        field(name("Work", "Est. work"), s.work_kj.map(|kj| format!("{} kJ", thousands(kj.round() as i64)))),
        field("Cadence".into(), s.avg_cadence.map(|c| format!("{c:.0} rpm"))),
        field("Temperature".into(), s.avg_temp_c.map(|c| format_value(Measure::Temperature, units, c))),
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
}

/// The rider and bike settings behind the estimate. Returns true when one changed.
fn power_settings(ui: &mut egui::Ui, model: &mut PowerModel, units: Units) -> bool {
    let mut changed = false;
    egui::CollapsingHeader::new(RichText::new("Power is estimated. Settings").weak()).id_salt("power_settings").show(
        ui,
        |ui| {
            ui.horizontal_wrapped(|ui| {
                let per_kg = units.weight_value(1.0);
                let mut weight = |ui: &mut egui::Ui, label: &str, kg: &mut f64, range: std::ops::RangeInclusive<f64>| {
                    ui.label(label);
                    let mut value = *kg * per_kg;
                    let range = range.start() * per_kg..=range.end() * per_kg;
                    if ui.add(egui::DragValue::new(&mut value).range(range).speed(0.5).fixed_decimals(1).suffix(format!(" {}", units.weight_unit()))).changed() {
                        *kg = value / per_kg;
                        changed = true;
                    }
                };
                weight(ui, "Rider", &mut model.rider_kg, 30.0..=200.0);
                weight(ui, "Bike", &mut model.bike_kg, 4.0..=40.0);
                ui.separator();
                ui.label("Position");
                for (name, cda) in [("Drops", 0.28), ("Hoods", 0.32), ("Upright", 0.40)] {
                    if ui.selectable_label((model.cda - cda).abs() < 0.005, name).clicked() {
                        model.cda = cda;
                        changed = true;
                    }
                }
                changed |= ui
                    .add(egui::DragValue::new(&mut model.cda).range(0.18..=0.70).speed(0.005).fixed_decimals(2).prefix("drag area "))
                    .on_hover_text("Frontal area times drag coefficient, in square meters.")
                    .changed();
                ui.separator();
                ui.label("Surface");
                for (name, crr) in [("Smooth road", 0.005), ("Rough road", 0.007), ("Gravel", 0.010)] {
                    if ui.selectable_label((model.crr - crr).abs() < 0.0005, name).clicked() {
                        model.crr = crr;
                        changed = true;
                    }
                }
            });
            ui.label(
                RichText::new(
                    "Worked out from speed, slope and weight. Wind, drafting and braking are not known, so it is \
                     close on climbs and rough on fast flat roads. Good for comparing your own rides.",
                )
                .small()
                .weak(),
            );
        },
    );
    changed
}

// ---------------------------------------------------------------------------
// The route
// ---------------------------------------------------------------------------

/// Draws the route. Returns the point under the pointer, if any.
fn route(ui: &mut egui::Ui, ride: &Ride, prefs: &mut RidePrefs, units: Units, hover: Option<usize>) -> Option<usize> {
    let points = &ride.track.points;
    ui.horizontal(|ui| {
        ui.label("Color by");
        egui::ComboBox::from_id_salt("route_color").selected_text(label(prefs.color_by, ride)).show_ui(ui, |ui| {
            for measure in Measure::ALL {
                if ride.has(measure) {
                    ui.selectable_value(&mut prefs.color_by, measure, label(measure, ride));
                }
            }
        });
    });
    if !ride.has(prefs.color_by) {
        prefs.color_by = Measure::ALL.into_iter().find(|m| ride.has(*m)).unwrap_or(Measure::Speed);
    }
    let values = ride.series(prefs.color_by);
    let range = ride::color_range(&values);
    if let Some((low, high)) = range {
        legend(ui, prefs.color_by, units, low, high);
    }

    let size = ui.available_size();
    let (response, painter) = ui.allocate_painter(Vec2::new(size.x, size.y.max(160.0)), Sense::hover());
    let rect = response.rect;
    painter.rect_filled(rect, 6.0, ui.visuals().extreme_bg_color);

    // Project: a degree of longitude is shorter than one of latitude by cos(latitude).
    let located: Vec<(usize, f64, f64)> =
        points.iter().enumerate().filter_map(|(i, p)| Some((i, p.lat?, p.lon?))).collect();
    let mid_lat = located.iter().map(|p| p.1).sum::<f64>() / located.len() as f64;
    let shrink = mid_lat.to_radians().cos().max(0.01);
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
    for &(_, lat, lon) in &located {
        min_x = min_x.min(lon * shrink);
        max_x = max_x.max(lon * shrink);
        min_y = min_y.min(lat);
        max_y = max_y.max(lat);
    }
    let inner = rect.shrink(26.0);
    let span_x = (max_x - min_x).max(1e-6);
    let span_y = (max_y - min_y).max(1e-6);
    let pixels_per_degree = (inner.width() as f64 / span_x).min(inner.height() as f64 / span_y);
    let offset_x = inner.center().x as f64 - (min_x + max_x) / 2.0 * pixels_per_degree;
    let offset_y = inner.center().y as f64 + (min_y + max_y) / 2.0 * pixels_per_degree;
    let place = |lat: f64, lon: f64| {
        Pos2::new((offset_x + lon * shrink * pixels_per_degree) as f32, (offset_y - lat * pixels_per_degree) as f32)
    };

    // Long rides have more points than pixels: draw every nth.
    let step = located.len().div_ceil(3000).max(1);
    let drawn: Vec<(usize, Pos2)> =
        located.iter().step_by(step).chain(located.last()).map(|&(i, lat, lon)| (i, place(lat, lon))).collect();
    let is_jump = |a: usize, b: usize| points[b].t - points[a].t > 120.0;
    for pair in drawn.windows(2) {
        if !is_jump(pair[0].0, pair[1].0) {
            painter.line_segment([pair[0].1, pair[1].1], Stroke::new(6.0, Color32::from_black_alpha(110)));
        }
    }
    for pair in drawn.windows(2) {
        if is_jump(pair[0].0, pair[1].0) {
            continue;
        }
        let color = match (range, values[pair[1].0].or(values[pair[0].0])) {
            (Some((low, high)), Some(value)) => scale_color((value - low) / (high - low)),
            _ => Color32::GRAY,
        };
        painter.line_segment([pair[0].1, pair[1].1], Stroke::new(3.0, color));
    }

    // Start and finish.
    let text_color = ui.visuals().text_color();
    let font = FontId::proportional(12.0);
    if let (Some(first), Some(last)) = (drawn.first(), drawn.last()) {
        let together = first.1.distance(last.1) < 26.0;
        painter.circle_filled(last.1, 6.0, Color32::from_rgb(230, 230, 235));
        painter.circle_stroke(last.1, 6.0, Stroke::new(2.0, Color32::from_rgb(40, 40, 45)));
        painter.circle_filled(first.1, 6.0, Color32::from_rgb(90, 200, 110));
        painter.circle_stroke(first.1, 6.0, Stroke::new(2.0, Color32::from_rgb(20, 60, 30)));
        if together {
            painter.text(first.1 + Vec2::new(10.0, -10.0), Align2::LEFT_BOTTOM, "Start and finish", font.clone(), text_color);
        } else {
            painter.text(first.1 + Vec2::new(10.0, -8.0), Align2::LEFT_BOTTOM, "Start", font.clone(), text_color);
            painter.text(last.1 + Vec2::new(10.0, -8.0), Align2::LEFT_BOTTOM, "Finish", font.clone(), text_color);
        }
    }

    // Scale bar and north.
    let meters_per_pixel = 111_320.0 / pixels_per_degree;
    let per_unit = match units {
        Units::Imperial => 1609.344,
        Units::Metric => 1000.0,
    };
    let bar_units = nice_length(inner.width() as f64 * 0.3 * meters_per_pixel / per_unit);
    let bar_pixels = (bar_units * per_unit / meters_per_pixel) as f32;
    let bar_left = rect.left_bottom() + Vec2::new(14.0, -14.0);
    let weak = ui.visuals().weak_text_color();
    painter.line_segment([bar_left, bar_left + Vec2::new(bar_pixels, 0.0)], Stroke::new(2.0, weak));
    for x in [0.0, bar_pixels] {
        painter.line_segment([bar_left + Vec2::new(x, -4.0), bar_left + Vec2::new(x, 0.0)], Stroke::new(2.0, weak));
    }
    painter.text(
        bar_left + Vec2::new(bar_pixels + 6.0, 0.0),
        Align2::LEFT_BOTTOM,
        format!("{bar_units} {}", units.distance_unit()),
        font.clone(),
        weak,
    );
    painter.text(rect.right_top() + Vec2::new(-12.0, 8.0), Align2::RIGHT_TOP, "N ↑", font.clone(), weak);

    // The point under the pointer, or the one a chart is pointing at.
    let mut under_pointer = None;
    if let Some(pointer) = response.hover_pos() {
        let nearest = drawn.iter().min_by(|a, b| a.1.distance_sq(pointer).total_cmp(&b.1.distance_sq(pointer)));
        // Anywhere over the route picks the nearest point: no need to trace the line.
        under_pointer = nearest.map(|&(index, _)| index);
    }
    if let Some(index) = under_pointer.or(hover)
        && let (Some(lat), Some(lon)) = (points[index].lat, points[index].lon)
    {
        let at = place(lat, lon);
        painter.circle_filled(at, 7.0, Color32::WHITE);
        painter.circle_stroke(at, 7.0, Stroke::new(2.5, Color32::from_rgb(30, 30, 35)));
        readout(&painter, rect, ride, units, index, ui.visuals());
    }
    under_pointer
}

fn legend(ui: &mut egui::Ui, measure: Measure, units: Units, low: f64, high: f64) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(format_value(measure, units, low)).small().weak());
        let (rect, _) = ui.allocate_exact_size(Vec2::new(150.0, 8.0), Sense::hover());
        let slices = 40;
        for i in 0..slices {
            let left = rect.left() + rect.width() * i as f32 / slices as f32;
            let slice = Rect::from_min_max(
                Pos2::new(left, rect.top()),
                Pos2::new(left + rect.width() / slices as f32 + 0.5, rect.bottom()),
            );
            ui.painter().rect_filled(slice, 0.0, scale_color(i as f64 / (slices - 1) as f64));
        }
        ui.label(RichText::new(format_value(measure, units, high)).small().weak());
    });
}

/// The values at one point, listed in the corner of the route.
fn readout(painter: &egui::Painter, rect: Rect, ride: &Ride, units: Units, index: usize, visuals: &egui::Visuals) {
    let point = &ride.track.points[index];
    let mut lines: Vec<(String, String)> = Vec::new();
    if let Some(distance) = point.dist_m {
        lines.push(("Distance".into(), units.distance(distance)));
    }
    lines.push(("Time".into(), clock(point.t)));
    for measure in [Measure::Elevation, Measure::Grade, Measure::Speed, Measure::HeartRate, Measure::Breathing, Measure::Power, Measure::Cadence] {
        if let Some(value) = ride.series_value(measure, index) {
            lines.push((label(measure, ride).to_string(), format_value(measure, units, value)));
        }
    }
    let font = FontId::proportional(12.0);
    let (row, label_width, value_width, pad) = (16.0, 108.0, 92.0, 8.0);
    let size = Vec2::new(label_width + value_width + pad * 2.0, row * lines.len() as f32 + pad * 2.0);
    let corner = rect.left_top() + Vec2::new(10.0, 10.0);
    let panel = Rect::from_min_size(corner, size);
    painter.rect_filled(panel, 6.0, visuals.window_fill().gamma_multiply(0.94));
    painter.rect_stroke(panel, 6.0, Stroke::new(1.0, visuals.widgets.noninteractive.bg_stroke.color), egui::StrokeKind::Inside);
    for (i, (name, value)) in lines.iter().enumerate() {
        let y = corner.y + pad + row * i as f32;
        painter.text(Pos2::new(corner.x + pad, y), Align2::LEFT_TOP, name, font.clone(), visuals.weak_text_color());
        painter.text(Pos2::new(corner.x + pad + label_width, y), Align2::LEFT_TOP, value, font.clone(), visuals.text_color());
    }
}

// ---------------------------------------------------------------------------
// The charts
// ---------------------------------------------------------------------------

/// One chart per recorded measure. Returns the point under the pointer.
fn charts(ui: &mut egui::Ui, ride: &Ride, prefs: &mut RidePrefs, units: Units, hover: Option<usize>) -> Option<usize> {
    let points = &ride.track.points;
    let measures: Vec<Measure> = CHARTED.into_iter().filter(|m| ride.has(*m)).collect();
    let has_distance = points.iter().any(|p| p.dist_m.is_some());
    if !has_distance {
        prefs.by_time = true;
    }
    ui.horizontal(|ui| {
        ui.label("Along");
        ui.add_enabled_ui(has_distance, |ui| ui.selectable_value(&mut prefs.by_time, false, "Distance"));
        ui.selectable_value(&mut prefs.by_time, true, "Time");
        ui.label(RichText::new("Drag to pan, scroll or pinch to zoom, double-click to reset.").small().weak());
    });
    if measures.is_empty() {
        ui.label(RichText::new("Nothing was recorded along this activity.").weak());
        return None;
    }
    let by_time = prefs.by_time;
    let x_of = |index: usize| -> Option<f64> {
        let point = &points[index];
        if by_time { Some(point.t / 60.0) } else { point.dist_m.map(|d| units.distance_value(d)) }
    };
    let x_unit = if by_time { "min" } else { units.distance_unit() };
    let hover_x = hover.and_then(x_of);

    let spacing = ui.spacing().item_spacing.y;
    let title_height = ui.text_style_height(&egui::TextStyle::Body) + spacing;
    let count = measures.len() as f32;
    let available = ui.available_height();
    let plot_height = ((available - count * (title_height + spacing)) / count).max(86.0);
    let link = ui.scope_id().with("ride_x");
    let step = points.len().div_ceil(4000).max(1);
    let mut pointed_x: Option<f64> = None;

    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        for measure in measures {
            let values = ride.series(measure);
            let color = measure_color(measure);
            let series: Vec<[f64; 2]> = (0..points.len())
                .step_by(step)
                .filter_map(|i| Some([x_of(i)?, shown(measure, units, values[i]?)]))
                .collect();
            let present: Vec<f64> = values.iter().flatten().copied().collect();
            let average = present.iter().sum::<f64>() / present.len().max(1) as f64;
            let highest = present.iter().copied().fold(f64::MIN, f64::max);
            let note = match measure {
                Measure::Elevation => format!(
                    "{} to {}",
                    format_value(measure, units, present.iter().copied().fold(f64::MAX, f64::min)),
                    format_value(measure, units, highest)
                ),
                _ => format!(
                    "average {}, highest {}",
                    format_value(measure, units, average),
                    format_value(measure, units, highest)
                ),
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{} ({})", label(measure, ride), unit(measure, units))).color(color).strong());
                ui.label(RichText::new(note).small().weak());
            });
            let name = label(measure, ride);
            let digits = decimals(measure);
            let measure_unit = unit(measure, units);
            let floor = series.iter().map(|p| p[1]).fold(f64::MAX, f64::min);
            let mut line = Line::new(name, PlotPoints::from(series)).color(color).width(1.6);
            if measure == Measure::Elevation && floor.is_finite() {
                line = line.fill(floor as f32);
            }
            Plot::new(("ride_chart", measure))
                .height(plot_height)
                .y_axis_min_width(44.0)
                .link_axis(link, [true, false])
                .link_cursor(link, [true, false])
                .allow_zoom([true, false])
                .allow_drag([true, false])
                .allow_scroll(false)
                .allow_boxed_zoom(false)
                .y_grid_spacer(few_marks)
                .x_axis_formatter(move |mark: GridMark, _range| {
                    if by_time { clock(mark.value * 60.0) } else { format!("{}", (mark.value * 100.0).round() / 100.0) }
                })
                .label_formatter(move |hover| match hover {
                    HoverPosition::NearDataPoint { position, .. } => {
                        let along = if by_time { clock(position.x * 60.0) } else { format!("{:.2} {x_unit}", position.x) };
                        Some(format!("{name}\n{:.digits$} {measure_unit}\nat {along}", position.y))
                    }
                    _ => None,
                })
                .show(ui, |plot_ui| {
                    plot_ui.line(line);
                    if let Some(x) = hover_x {
                        plot_ui.vline(VLine::new("", x).color(Color32::from_white_alpha(70)).width(1.0));
                    }
                    if plot_ui.response().hovered()
                        && let Some(pointer) = plot_ui.pointer_coordinate()
                    {
                        pointed_x = Some(pointer.x);
                    }
                });
        }
    });
    pointed_x.and_then(|x| if by_time { ride.index_at_time(x * 60.0) } else { ride.index_at_distance(x * distance_factor(units)) })
}

/// Three or four round values up the side of a chart. The charts are
/// short, and more marks than that crowd each other out.
fn few_marks(input: GridInput) -> Vec<GridMark> {
    let (min, max) = input.bounds;
    let span = max - min;
    if !span.is_finite() || span <= 0.0 {
        return Vec::new();
    }
    let raw = span / 3.0;
    let magnitude = 10f64.powf(raw.log10().floor());
    let step = match raw / magnitude {
        n if n <= 1.0 => 1.0,
        n if n <= 2.0 => 2.0,
        n if n <= 5.0 => 5.0,
        _ => 10.0,
    } * magnitude;
    let mut marks = Vec::new();
    let mut index = (min / step).ceil() as i64;
    while (index as f64) * step <= max + step * 1e-9 && marks.len() < 20 {
        marks.push(GridMark { value: index as f64 * step, step_size: step });
        index += 1;
    }
    marks
}

/// Meters in one display distance unit.
fn distance_factor(units: Units) -> f64 {
    match units {
        Units::Imperial => 1609.344,
        Units::Metric => 1000.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_scale_runs_blue_to_red() {
        assert_eq!(scale_color(0.0), Color32::from_rgb(70, 120, 245));
        assert_eq!(scale_color(1.0), Color32::from_rgb(235, 80, 70));
        assert_eq!(scale_color(0.5), Color32::from_rgb(100, 210, 110));
        assert_eq!(scale_color(-3.0), scale_color(0.0));
        assert_eq!(scale_color(f64::NAN), scale_color(0.0));
    }

    #[test]
    fn scale_bar_lengths_are_round() {
        assert_eq!(nice_length(7.3), 5.0);
        assert_eq!(nice_length(2.4), 2.0);
        assert_eq!(nice_length(1.9), 1.0);
        assert_eq!(nice_length(0.34), 0.2);
        assert_eq!(nice_length(48.0), 20.0);
        assert_eq!(nice_length(0.0), 1.0);
    }

    #[test]
    fn chart_sides_get_a_few_round_marks() {
        let values = |min, max| few_marks(GridInput { bounds: (min, max), base_step_size: 1.0 }).iter().map(|m| m.value).collect::<Vec<_>>();
        assert_eq!(values(96.0, 163.0), [100.0, 150.0]);
        assert_eq!(values(15.0, 36.0), [20.0, 30.0]);
        assert_eq!(values(0.0, 230.0), [0.0, 100.0, 200.0]);
        assert_eq!(values(63.0, 68.5), [64.0, 66.0, 68.0]);
        assert!(values(5.0, 5.0).is_empty());
    }

    #[test]
    fn values_are_shown_in_the_chosen_units() {
        assert_eq!(format_value(Measure::Speed, Units::Imperial, 10.0), "22.4 mph");
        assert_eq!(format_value(Measure::Speed, Units::Metric, 10.0), "36.0 km/h");
        assert_eq!(format_value(Measure::Elevation, Units::Imperial, 100.0), "328 ft");
        assert_eq!(format_value(Measure::Temperature, Units::Imperial, 20.0), "68 °F");
        assert_eq!(format_value(Measure::Breathing, Units::Metric, 28.83), "28.8 breaths/min");
        assert_eq!(format_value(Measure::Power, Units::Metric, 207.6), "208 W");
    }
}
