//! Gets one activity's recorded file, on a background thread: from the
//! database if it was downloaded before, otherwise from Garmin (and then
//! it is stored, so each file is only ever downloaded once).

use std::path::PathBuf;
use std::sync::mpsc::Sender;

use crate::api::{self, Api};
use crate::db::Db;
use crate::fit::{self, Track};
use crate::sync::Wake;

pub struct Loaded {
    pub activity_id: i64,
    pub result: Result<Track, String>,
}

pub fn download_path(activity_id: i64) -> String {
    format!("/download-service/files/activity/{activity_id}")
}

/// `fresh` ignores a stored copy and downloads again.
pub fn spawn(db_path: PathBuf, activity_id: i64, fresh: bool, events: Sender<Loaded>, wake: Wake) {
    std::thread::spawn(move || {
        let result = load(&db_path, activity_id, fresh);
        let _ = events.send(Loaded { activity_id, result });
        wake();
    });
}

fn load(db_path: &std::path::Path, activity_id: i64, fresh: bool) -> Result<Track, String> {
    let db = Db::open(db_path)?;
    if !fresh && let Some(stored) = db.activity_file(activity_id)? {
        return fit::decode(&stored);
    }
    let (key, _source) = api::find_key().map_err(|e| e.to_string())?;
    let base = api::base_url().map_err(|e| e.to_string())?;
    let mut api = Api::new(base, key);
    let download = api
        .download(&download_path(activity_id))
        .map_err(|e| e.to_string())?
        .ok_or("Garmin has no recorded file for this activity. Activities typed in by hand don't have one.")?;
    let file = fit::unpack(&download)?;
    let track = fit::decode(&file)?;
    db.store_activity_file(activity_id, &file)?;
    Ok(track)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fit::testing::{fit_file, zipped};

    #[test]
    fn stored_files_are_read_without_the_network() {
        let folder = std::env::temp_dir().join(format!("garmin-dash-test-{}", std::process::id()));
        let path = folder.join("ride.db");
        let fit = fit_file(&[(0, 35.0, -82.0, 0.0, 5.0, 200.0, 120, 22.0), (1, 35.0001, -82.0, 5.0, 5.0, 200.5, 121, 22.0)]);
        // What Garmin sends is a ZIP; what is stored is the file inside it.
        let unpacked = fit::unpack(&zipped("1_ACTIVITY.fit", &fit)).unwrap();
        {
            let db = Db::open(&path).unwrap();
            assert_eq!(db.activity_file(7).unwrap(), None);
            db.store_activity_file(7, &unpacked).unwrap();
            assert_eq!(db.activity_file_totals().unwrap(), (1, fit.len() as i64));
        }
        let track = load(&path, 7, false).unwrap();
        assert_eq!(track.points.len(), 2);
        assert_eq!(download_path(7), "/download-service/files/activity/7");
        let _ = std::fs::remove_dir_all(folder);
    }
}
