//! Display formatting, in imperial or metric units.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Units {
    Imperial,
    Metric,
}

impl Units {
    /// From Garmin's `measurementSystem` setting ("metric", "statute_us",
    /// "statute_uk"); anything that isn't metric is shown in miles.
    pub fn from_garmin(system: Option<&str>) -> Units {
        match system {
            Some(system) if system.eq_ignore_ascii_case("metric") => Units::Metric,
            _ => Units::Imperial,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Units::Imperial => "mi / lb",
            Units::Metric => "km / kg",
        }
    }

    pub fn distance_unit(self) -> &'static str {
        match self {
            Units::Imperial => "mi",
            Units::Metric => "km",
        }
    }

    /// Meters to miles or kilometers.
    pub fn distance_value(self, meters: f64) -> f64 {
        match self {
            Units::Imperial => meters / 1609.344,
            Units::Metric => meters / 1000.0,
        }
    }

    pub fn distance(self, meters: f64) -> String {
        let value = self.distance_value(meters);
        let decimals = if value >= 100.0 { 0 } else { 1 };
        format!("{value:.decimals$} {}", self.distance_unit())
    }

    pub fn speed(self, meters_per_second: f64) -> String {
        match self {
            Units::Imperial => format!("{:.1} mph", meters_per_second * 2.236_936),
            Units::Metric => format!("{:.1} km/h", meters_per_second * 3.6),
        }
    }

    pub fn speed_unit(self) -> &'static str {
        match self {
            Units::Imperial => "mph",
            Units::Metric => "km/h",
        }
    }

    pub fn speed_value(self, meters_per_second: f64) -> f64 {
        match self {
            Units::Imperial => meters_per_second * 2.236_936,
            Units::Metric => meters_per_second * 3.6,
        }
    }

    pub fn elevation_unit(self) -> &'static str {
        match self {
            Units::Imperial => "ft",
            Units::Metric => "m",
        }
    }

    pub fn elevation_value(self, meters: f64) -> f64 {
        match self {
            Units::Imperial => meters * 3.280_84,
            Units::Metric => meters,
        }
    }

    pub fn temperature_unit(self) -> &'static str {
        match self {
            Units::Imperial => "°F",
            Units::Metric => "°C",
        }
    }

    pub fn temperature_value(self, celsius: f64) -> f64 {
        match self {
            Units::Imperial => celsius * 9.0 / 5.0 + 32.0,
            Units::Metric => celsius,
        }
    }

    pub fn elevation(self, meters: f64) -> String {
        match self {
            Units::Imperial => format!("{} ft", thousands((meters * 3.280_84).round() as i64)),
            Units::Metric => format!("{} m", thousands(meters.round() as i64)),
        }
    }

    pub fn weight_unit(self) -> &'static str {
        match self {
            Units::Imperial => "lb",
            Units::Metric => "kg",
        }
    }

    pub fn weight_value(self, kilograms: f64) -> f64 {
        match self {
            Units::Imperial => kilograms * 2.204_623,
            Units::Metric => kilograms,
        }
    }

    pub fn weight(self, kilograms: f64) -> String {
        format!("{:.1} {}", self.weight_value(kilograms), self.weight_unit())
    }
}

/// 26040 s -> "7h 14m"; under an hour -> "57m".
pub fn hours_minutes(seconds: f64) -> String {
    let minutes = (seconds / 60.0).round() as i64;
    if minutes >= 60 {
        format!("{}h {:02}m", minutes / 60, minutes % 60)
    } else {
        format!("{minutes}m")
    }
}

/// 3435 s -> "57:15"; over an hour -> "1:02:05".
pub fn clock(seconds: f64) -> String {
    let total = seconds.round() as i64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// 1234567 -> "1,234,567"
pub fn thousands(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    if n < 0 {
        out.push('-');
    }
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// "road_biking" -> "Road biking"
pub fn type_label(type_key: &str) -> String {
    let spaced = type_key.replace('_', " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => "Other".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_units_from_garmin_settings() {
        assert_eq!(Units::from_garmin(Some("metric")), Units::Metric);
        assert_eq!(Units::from_garmin(Some("statute_us")), Units::Imperial);
        assert_eq!(Units::from_garmin(Some("statute_uk")), Units::Imperial);
        assert_eq!(Units::from_garmin(None), Units::Imperial);
    }

    #[test]
    fn formats_in_both_systems() {
        assert_eq!(Units::Imperial.distance(21769.35), "13.5 mi");
        assert_eq!(Units::Metric.distance(21769.35), "21.8 km");
        assert_eq!(Units::Imperial.distance(2_574_950.0), "1600 mi");
        assert_eq!(Units::Imperial.speed(6.337), "14.2 mph");
        assert_eq!(Units::Metric.speed(6.337), "22.8 km/h");
        assert_eq!(Units::Imperial.elevation(307.0), "1,007 ft");
        assert_eq!(Units::Metric.elevation(1307.4), "1,307 m");
        assert_eq!(Units::Imperial.weight(76.2), "168.0 lb");
        assert_eq!(Units::Metric.weight(76.2), "76.2 kg");
    }

    #[test]
    fn formats_times_numbers_and_labels() {
        assert_eq!(hours_minutes(26040.0), "7h 14m");
        assert_eq!(hours_minutes(3420.0), "57m");
        assert_eq!(hours_minutes(3600.0), "1h 00m");
        assert_eq!(clock(3435.1), "57:15");
        assert_eq!(clock(3725.0), "1:02:05");
        assert_eq!(clock(9.0), "0:09");
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(8421), "8,421");
        assert_eq!(thousands(-1234567), "-1,234,567");
        assert_eq!(type_label("road_biking"), "Road biking");
        assert_eq!(type_label("running"), "Running");
        assert_eq!(type_label(""), "Other");
    }
}
