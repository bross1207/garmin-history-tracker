//! Where to put grid lines and labels on chart axes.
//!
//! The plotting library's default spacing uses powers of ten, which gives
//! a date axis labels like "day 739,960" and a heart-rate axis a single
//! label at 50. These pick calendar-friendly dates and 1-2-5 steps.

use chrono::{Datelike, Duration, NaiveDate, Weekday};
use egui_plot::{GridInput, GridMark};

fn date_of(day_number: f64) -> Option<NaiveDate> {
    NaiveDate::from_num_days_from_ce_opt(day_number.round() as i32)
}

fn day_number(date: NaiveDate) -> f64 {
    date.num_days_from_ce() as f64
}

/// Marks for an axis whose values are day numbers: every day for short
/// spans, Mondays for a few months, then the first of every 1, 2, 3, 6 or
/// 12 months.
pub fn date_marks(min: f64, max: f64) -> Vec<GridMark> {
    let (Some(first), Some(last)) = (date_of(min.ceil()), date_of(max.floor())) else {
        return Vec::new();
    };
    let span = (last - first).num_days();
    let mut marks = Vec::new();

    if span <= 16 {
        let mut day = first;
        while day <= last {
            marks.push(GridMark { value: day_number(day), step_size: 1.0 });
            day += Duration::days(1);
        }
    } else if span <= 130 {
        let every = if span <= 65 { 7 } else { 14 };
        let mut day = first;
        while day.weekday() != Weekday::Mon {
            day += Duration::days(1);
        }
        while day <= last {
            marks.push(GridMark { value: day_number(day), step_size: every as f64 });
            day += Duration::days(every);
        }
    } else {
        let months = match span {
            ..=400 => 1,
            401..=800 => 2,
            801..=1300 => 3,
            1301..=2600 => 6,
            _ => 12,
        };
        let (mut year, mut month) = (first.year(), first.month());
        loop {
            let Some(day) = NaiveDate::from_ymd_opt(year, month, 1) else { break };
            if day > last {
                break;
            }
            if day >= first && (month - 1) % months == 0 {
                marks.push(GridMark { value: day_number(day), step_size: 30.0 * months as f64 });
            }
            month += 1;
            if month > 12 {
                month = 1;
                year += 1;
            }
        }
    }
    marks
}

/// How a date mark should read, given how much time the axis covers.
pub fn date_label(day_number_value: f64, span_days: f64) -> String {
    // Only whole days get a label.
    if (day_number_value - day_number_value.round()).abs() > 0.01 {
        return String::new();
    }
    match date_of(day_number_value) {
        Some(date) if span_days > 130.0 => {
            if date.month() == 1 || span_days > 800.0 {
                date.format("%b %Y").to_string()
            } else {
                date.format("%b").to_string()
            }
        }
        Some(date) => date.format("%b %-d").to_string(),
        None => String::new(),
    }
}

/// Marks at multiples of 1, 2 or 5 (times a power of ten), about five
/// across the range.
pub fn nice_marks(min: f64, max: f64) -> Vec<GridMark> {
    let span = max - min;
    if !span.is_finite() || span <= 0.0 {
        return Vec::new();
    }
    let raw = span / 5.0;
    let magnitude = 10f64.powf(raw.log10().floor());
    let step = match raw / magnitude {
        n if n <= 1.0 => 1.0,
        n if n <= 2.0 => 2.0,
        n if n <= 5.0 => 5.0,
        _ => 10.0,
    } * magnitude;

    let mut marks = Vec::new();
    let mut index = (min / step).ceil() as i64;
    while (index as f64) * step <= max + step * 1e-9 && marks.len() < 100 {
        marks.push(GridMark { value: index as f64 * step, step_size: step });
        index += 1;
    }
    marks
}

pub fn date_spacer(input: GridInput) -> Vec<GridMark> {
    date_marks(input.bounds.0, input.bounds.1)
}

pub fn nice_spacer(input: GridInput) -> Vec<GridMark> {
    nice_marks(input.bounds.0, input.bounds.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(year: i32, month: u32, day: u32) -> f64 {
        day_number(NaiveDate::from_ymd_opt(year, month, day).unwrap())
    }

    fn dates(marks: &[GridMark]) -> Vec<String> {
        marks.iter().map(|m| date_of(m.value).unwrap().to_string()).collect()
    }

    #[test]
    fn short_spans_mark_every_day() {
        let marks = date_marks(n(2026, 12, 10) - 0.5, n(2026, 12, 17) + 0.5);
        assert_eq!(marks.len(), 8);
        assert_eq!(dates(&marks)[0], "2026-12-10");
        assert_eq!(dates(&marks)[7], "2026-12-17");
    }

    #[test]
    fn a_month_or_three_marks_mondays() {
        let marks = date_marks(n(2026, 11, 20), n(2026, 12, 17));
        assert_eq!(dates(&marks), ["2026-11-23", "2026-11-30", "2026-12-07", "2026-12-14"]);
        assert!(marks.iter().all(|m| m.step_size == 7.0));

        // Ninety days: every second Monday keeps the labels readable.
        let marks = date_marks(n(2026, 9, 19), n(2026, 12, 17));
        assert_eq!(marks.len(), 7);
        assert!(marks.windows(2).all(|pair| pair[1].value - pair[0].value == 14.0));
    }

    #[test]
    fn long_spans_mark_month_starts() {
        let marks = date_marks(n(2026, 6, 18), n(2026, 12, 17));
        assert_eq!(dates(&marks), ["2026-07-01", "2026-08-01", "2026-09-01", "2026-10-01", "2026-11-01", "2026-12-01"]);

        // Two years: every second month.
        let marks = date_marks(n(2024, 12, 18), n(2026, 12, 17));
        assert_eq!(marks.len(), 12);
        assert_eq!(dates(&marks)[..3], ["2025-01-01", "2025-03-01", "2025-05-01"]);

        // Three years: quarter starts.
        let marks = date_marks(n(2023, 12, 18), n(2026, 12, 17));
        assert_eq!(marks.len(), 12);
        assert_eq!(dates(&marks)[..3], ["2024-01-01", "2024-04-01", "2024-07-01"]);

        // Five years: twice a year.
        let marks = date_marks(n(2021, 12, 18), n(2026, 12, 17));
        assert_eq!(marks.len(), 10);
        assert_eq!(dates(&marks)[0], "2022-01-01");
        assert_eq!(dates(&marks)[1], "2022-07-01");
    }

    #[test]
    fn labels_fit_the_span() {
        assert_eq!(date_label(n(2026, 12, 7), 28.0), "Dec 7");
        assert_eq!(date_label(n(2026, 8, 1), 182.0), "Aug");
        assert_eq!(date_label(n(2026, 1, 1), 365.0), "Jan 2026");
        assert_eq!(date_label(n(2025, 4, 1), 1000.0), "Apr 2025");
        assert_eq!(date_label(n(2026, 12, 7) + 0.5, 28.0), "");
    }

    #[test]
    fn nice_marks_use_1_2_5_steps() {
        let values = |min, max| nice_marks(min, max).iter().map(|m| m.value).collect::<Vec<_>>();
        assert_eq!(values(47.2, 56.8), [48.0, 50.0, 52.0, 54.0, 56.0]);
        assert_eq!(values(0.0, 9.6), [0.0, 2.0, 4.0, 6.0, 8.0]);
        assert_eq!(values(0.0, 12000.0), [0.0, 5000.0, 10000.0]);
        assert_eq!(values(38.6, 43.4), [39.0, 40.0, 41.0, 42.0, 43.0]);
        assert_eq!(values(0.0, 100.0), [0.0, 20.0, 40.0, 60.0, 80.0, 100.0]);
        assert_eq!(values(-0.3, 0.45).len(), 4); // -0.2, 0, 0.2, 0.4
        assert!(nice_marks(5.0, 5.0).is_empty());
        assert!(nice_marks(f64::NAN, 1.0).is_empty());
    }
}
