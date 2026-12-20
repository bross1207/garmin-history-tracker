//! Reads an activity's recorded file (Garmin's FIT format) into a track:
//! one point per recording interval, usually a second, with position,
//! altitude, speed, heart rate and whatever else the devices recorded.
//!
//! Garmin's API delivers the file inside a ZIP archive; `unpack` gets it out.

use std::io::Read;

use fitparser::profile::MesgNum;
use fitparser::Value;

/// One recorded moment. Every measure is optional: an indoor ride has no
/// position, a ride without a strap has no heart rate, and so on.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Point {
    /// Seconds since the first point.
    pub t: f64,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    /// Distance travelled so far, meters.
    pub dist_m: Option<f64>,
    pub alt_m: Option<f64>,
    pub speed_mps: Option<f64>,
    pub hr: Option<f64>,
    pub cadence: Option<f64>,
    /// Watts from a power meter, when there is one.
    pub power: Option<f64>,
    /// Breaths per minute.
    pub breathing: Option<f64>,
    pub temp_c: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Track {
    pub points: Vec<Point>,
    /// "cycling", "running"... as written by the device.
    pub sport: Option<String>,
}

/// Returns the FIT file from what Garmin's download gave: a ZIP archive
/// holding it, or the bare file.
pub fn unpack(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if is_fit(bytes) {
        return Ok(bytes.to_vec());
    }
    if !bytes.starts_with(b"PK") {
        return Err("The download is neither a ZIP archive nor a FIT file.".into());
    }
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| format!("ZIP archive: {e}"))?;
    let mut other = Vec::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(|e| format!("ZIP archive: {e}"))?;
        let name = entry.name().map(|n| n.into_owned()).unwrap_or_else(|_| format!("entry {index}"));
        if entry.size() > 256 * 1024 * 1024 {
            return Err(format!("{name} in the download is unreasonably large."));
        }
        let mut data = Vec::new();
        entry.read_to_end(&mut data).map_err(|e| format!("{name}: {e}"))?;
        if is_fit(&data) {
            return Ok(data);
        }
        other.push(name);
    }
    Err(if other.is_empty() {
        "The download is an empty archive.".to_string()
    } else {
        format!("No FIT file in the download (it holds {}).", other.join(", "))
    })
}

/// A FIT file has ".FIT" at bytes 8 to 12 of its header.
fn is_fit(bytes: &[u8]) -> bool {
    bytes.len() >= 14 && &bytes[8..12] == b".FIT"
}

fn number(value: &Value) -> Option<f64> {
    let n = match value {
        Value::Byte(v) | Value::UInt8(v) | Value::UInt8z(v) => *v as f64,
        Value::SInt8(v) => *v as f64,
        Value::SInt16(v) => *v as f64,
        Value::UInt16(v) | Value::UInt16z(v) => *v as f64,
        Value::SInt32(v) => *v as f64,
        Value::UInt32(v) | Value::UInt32z(v) => *v as f64,
        Value::SInt64(v) => *v as f64,
        Value::UInt64(v) | Value::UInt64z(v) => *v as f64,
        Value::Float32(v) => *v as f64,
        Value::Float64(v) => *v,
        _ => return None,
    };
    n.is_finite().then_some(n)
}

/// Positions are stored as 32-bit fractions of a half turn.
fn degrees(semicircles: f64) -> f64 {
    semicircles * 180.0 / 2_147_483_648.0
}

/// Great-circle distance in meters.
pub fn haversine_m(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (lat1, lat2) = (a.0.to_radians(), b.0.to_radians());
    let (dlat, dlon) = (lat2 - lat1, (b.1 - a.1).to_radians());
    let h = (dlat / 2.0).sin().powi(2) + lat1.cos() * lat2.cos() * (dlon / 2.0).sin().powi(2);
    2.0 * 6_371_000.0 * h.sqrt().min(1.0).asin()
}

pub fn decode(bytes: &[u8]) -> Result<Track, String> {
    let records = fitparser::from_bytes(bytes).map_err(|e| format!("Could not read the activity file: {e}"))?;
    let mut track = Track::default();
    let mut start: Option<i64> = None;
    for record in &records {
        match record.kind() {
            MesgNum::Session | MesgNum::Sport if track.sport.is_none() => {
                for field in record.fields() {
                    if field.name() == "sport"
                        && let Value::String(sport) = field.value()
                    {
                        track.sport = Some(sport.clone());
                    }
                }
            }
            MesgNum::Record => {
                let mut point = Point::default();
                let mut time: Option<i64> = None;
                // "enhanced" fields carry the same measure with more range; prefer them.
                let (mut speed, mut altitude, mut breathing) = (None, None, None);
                for field in record.fields() {
                    let value = number(field.value());
                    match field.name() {
                        "timestamp" => {
                            if let Value::Timestamp(at) = field.value() {
                                time = Some(at.timestamp());
                            }
                        }
                        "position_lat" => point.lat = value.map(degrees),
                        "position_long" => point.lon = value.map(degrees),
                        "distance" => point.dist_m = value,
                        "enhanced_speed" => point.speed_mps = value,
                        "speed" => speed = value,
                        "enhanced_altitude" => point.alt_m = value,
                        "altitude" => altitude = value,
                        "heart_rate" => point.hr = value.filter(|v| *v > 0.0),
                        "cadence" => point.cadence = value,
                        "power" => point.power = value,
                        "temperature" => point.temp_c = value,
                        "enhanced_respiration_rate" => point.breathing = value,
                        "respiration_rate" => breathing = value,
                        // Field 108 is the breathing rate in hundredths of a breath
                        // per minute; older FIT profiles don't name it.
                        "unknown_field_108" => point.breathing = value.map(|v| v / 100.0),
                        _ => {}
                    }
                }
                point.speed_mps = point.speed_mps.or(speed);
                point.alt_m = point.alt_m.or(altitude);
                point.breathing = point.breathing.or(breathing).filter(|v| *v > 0.0 && *v < 120.0);
                if point.lat.is_some() != point.lon.is_some() {
                    (point.lat, point.lon) = (None, None);
                }
                let Some(time) = time else { continue };
                let start = *start.get_or_insert(time);
                point.t = (time - start) as f64;
                if point.t >= 0.0 {
                    track.points.push(point);
                }
            }
            _ => {}
        }
    }
    if track.points.is_empty() {
        return Err("The activity file has no recorded points.".into());
    }
    fill_gaps(&mut track.points);
    Ok(track)
}

/// Works out distance from positions when the device did not record it,
/// and speed from distance when it did not record that.
fn fill_gaps(points: &mut [Point]) {
    if points.iter().all(|p| p.dist_m.is_none()) && points.iter().any(|p| p.lat.is_some()) {
        let mut total = 0.0;
        let mut last: Option<(f64, f64)> = None;
        for point in points.iter_mut() {
            if let (Some(lat), Some(lon)) = (point.lat, point.lon) {
                if let Some(previous) = last {
                    total += haversine_m(previous, (lat, lon));
                }
                last = Some((lat, lon));
                point.dist_m = Some(total);
            }
        }
    }
    if points.iter().all(|p| p.speed_mps.is_none()) {
        for i in 1..points.len() {
            let (a, b) = (&points[i - 1], &points[i]);
            if let (Some(d0), Some(d1)) = (a.dist_m, b.dist_m) {
                let dt = b.t - a.t;
                if dt > 0.0 && dt <= 30.0 {
                    points[i].speed_mps = Some(((d1 - d0) / dt).max(0.0));
                }
            }
        }
    }
}

#[cfg(test)]
pub mod testing {
    //! Writes small FIT files for tests, the same way `tools/mock_garmin.py` does.

    fn crc(data: &[u8]) -> u16 {
        const TABLE: [u16; 16] = [
            0x0000, 0xCC01, 0xD801, 0x1400, 0xF001, 0x3C00, 0x2800, 0xE401, 0xA001, 0x6C00, 0x7800, 0xB401, 0x5000,
            0x9C01, 0x8801, 0x4400,
        ];
        let mut crc: u16 = 0;
        for &byte in data {
            for nibble in [byte & 0xF, byte >> 4] {
                let tmp = TABLE[(crc & 0xF) as usize];
                crc = (crc >> 4) & 0x0FFF;
                crc ^= tmp ^ TABLE[nibble as usize];
            }
        }
        crc
    }

    /// (seconds, lat, lon, distance m, speed m/s, altitude m, heart rate, breaths/min)
    pub type Row = (u32, f64, f64, f64, f64, f64, u8, f64);

    pub fn fit_file(rows: &[Row]) -> Vec<u8> {
        let mut data = Vec::new();
        // Definition of local message 0 = "record" (global 20), little endian.
        // Each field: number, size, base type.
        let fields: [(u8, u8, u8); 8] = [
            (253, 4, 0x86), // timestamp, uint32
            (0, 4, 0x85),   // position_lat, sint32
            (1, 4, 0x85),   // position_long
            (5, 4, 0x86),   // distance, cm
            (73, 4, 0x86),  // enhanced_speed, mm/s
            (78, 4, 0x86),  // enhanced_altitude, (m + 500) * 5
            (3, 1, 0x02),   // heart_rate
            (108, 2, 0x84), // breathing rate * 100
        ];
        data.extend([0x40, 0, 0, 20, 0, fields.len() as u8]);
        for (number, size, base) in fields {
            data.extend([number, size, base]);
        }
        let semicircles = |degrees: f64| (degrees * 2_147_483_648.0 / 180.0).round() as i32;
        for &(t, lat, lon, dist, speed, alt, hr, breathing) in rows {
            data.push(0x00);
            data.extend((1_000_000_000u32 + t).to_le_bytes());
            data.extend(semicircles(lat).to_le_bytes());
            data.extend(semicircles(lon).to_le_bytes());
            data.extend(((dist * 100.0).round() as u32).to_le_bytes());
            data.extend(((speed * 1000.0).round() as u32).to_le_bytes());
            data.extend((((alt + 500.0) * 5.0).round() as u32).to_le_bytes());
            data.push(hr);
            data.extend(((breathing * 100.0).round() as u16).to_le_bytes());
        }
        let mut file = vec![14, 0x20];
        file.extend(2140u16.to_le_bytes());
        file.extend((data.len() as u32).to_le_bytes());
        file.extend(b".FIT");
        let header_crc = crc(&file);
        file.extend(header_crc.to_le_bytes());
        file.extend(&data);
        let file_crc = crc(&file);
        file.extend(file_crc.to_le_bytes());
        file
    }

    pub fn zipped(name: &str, content: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        writer.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        writer.write_all(content).unwrap();
        writer.finish().unwrap().into_inner()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    fn rows() -> Vec<Row> {
        (0..5).map(|i| (i, 34.9 + i as f64 * 1e-4, -82.2, i as f64 * 8.0, 8.0, 280.0 + i as f64, 120 + i as u8, 24.5)).collect()
    }

    #[test]
    fn decodes_a_track() {
        let track = decode(&fit_file(&rows())).unwrap();
        assert_eq!(track.points.len(), 5);
        let p = &track.points[3];
        assert_eq!(p.t, 3.0);
        assert!((p.lat.unwrap() - 34.9003).abs() < 1e-6);
        assert!((p.lon.unwrap() + 82.2).abs() < 1e-6);
        assert_eq!(p.dist_m, Some(24.0));
        assert_eq!(p.speed_mps, Some(8.0));
        assert!((p.alt_m.unwrap() - 283.0).abs() < 1e-9);
        assert_eq!(p.hr, Some(123.0));
        assert_eq!(p.breathing, Some(24.5));
        assert_eq!(p.power, None);
    }

    #[test]
    fn unpacks_a_zip_or_a_bare_file() {
        let fit = fit_file(&rows());
        assert_eq!(unpack(&fit).unwrap(), fit);
        assert_eq!(unpack(&zipped("123_ACTIVITY.fit", &fit)).unwrap(), fit);
        let error = unpack(&zipped("123.gpx", b"<gpx/>")).unwrap_err();
        assert!(error.contains("No FIT file") && error.contains("123.gpx"), "{error}");
        assert!(unpack(b"<html>not found</html>").is_err());
    }

    #[test]
    fn rejects_files_with_nothing_recorded() {
        assert!(decode(&fit_file(&[])).is_err());
        assert!(decode(b"not a fit file at all").is_err());
    }

    #[test]
    fn fills_in_distance_and_speed() {
        let mut points: Vec<Point> = (0..4)
            .map(|i| Point { t: i as f64, lat: Some(35.0 + i as f64 * 1e-4), lon: Some(-82.0), ..Point::default() })
            .collect();
        fill_gaps(&mut points);
        // 0.0001 degrees of latitude is about 11.1 m.
        assert!((points[3].dist_m.unwrap() - 33.36).abs() < 0.1);
        assert!((points[2].speed_mps.unwrap() - 11.12).abs() < 0.05);
        assert!((haversine_m((35.0, -82.0), (35.0, -81.0)) - 91_090.0).abs() < 200.0);
    }
}
