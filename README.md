# garmin-dash

A desktop dashboard for your own Garmin health and fitness data, written in
Rust with [egui](https://github.com/emilk/egui). It downloads your data
through Garmin's official Personal API, keeps it in a SQLite file on your
computer, and charts it.
![Overview](/assets/g2.png)
![Trends](/assets/g1.png)
![Activities](/assets/g3.png)
![Training](/assets/g4.png)

## Download

**[Download for macOS](https://github.com/bross1207/garmin-history-tracker/releases/latest)**
(Apple silicon, macOS 11 or newer)

1. Get `Garmin-Dash-<version>.dmg` from the
   [latest release](https://github.com/bross1207/garmin-history-tracker/releases/latest),
   open it and drag Garmin Dash into Applications.
2. Create your own Garmin key and save it, as described under
   [Setup](#setup) (steps 1 and 2).
3. Start Garmin Dash from Launchpad or Spotlight.

The app is signed with a Developer ID and notarized by Apple, so it opens
with the usual "downloaded from the internet" prompt and nothing more.

**The download contains no Garmin account, key or data.** It shows only
your own data, fetched with a key you create in your own Garmin account.
Until that key is saved in `~/.garmin-dash/api-key` the app has nothing to
show; the Sync tab says whether it found the key. To look around first
without an account, see
[Trying it without your account](#trying-it-without-your-account), which
runs from source.

There is no download for Intel Macs, Windows or Linux. On those, build it
from source (step 3 of Setup).

## Setup

1. In Garmin Connect on the web, open Settings, then Personal API Key, and
   create a key. Garmin shows it once.
2. Copy the key and save it where only you can read it:

       mkdir -p ~/.garmin-dash && chmod 700 ~/.garmin-dash
       pbpaste > ~/.garmin-dash/api-key && chmod 600 ~/.garmin-dash/api-key

3. Start the app. If you downloaded it, open Garmin Dash. To run it from
   source instead (needs [Rust](https://rustup.rs)):

       cargo run --release

The first run downloads your last 90 days. The Sync tab has buttons for
6 months to 5 years of history. Keys expire after the period you chose; when
Garmin rejects the key, create a new one and save it to the same file.

    cargo test

## Adding to the Applications Folder

    bash scripts/bundle-macos.sh             # builds target/release/bundle/Garmin Dash.app
    bash scripts/bundle-macos.sh --install   # also copies it into /Applications
    bash scripts/bundle-macos.sh --release   # also signs, notarizes and packs it as Garmin-Dash-<version>.dmg

The result is a normal macOS app with its own icon. Run the script again
after changing the code to rebuild it.

`--release` is for publishing: it produces a disk image anyone can download
and open without a Gatekeeper warning. It needs an Apple Developer ID
certificate and the signing script in `~/dev/app_signing` (its README has
the one-time setup). The version in the file name comes from `Cargo.toml`.

## Tabs

- **Overview**: today's resting heart rate, HRV, sleep, Body Battery and
  stress, each against your own last four weeks; steps, intensity minutes,
  this week's training, year-to-date cycling, VO2 max and weight; four-week
  mini charts and your latest activities.
- **Trends**: resting heart rate, HRV with your balanced range, sleep hours
  and score, Body Battery, stress, steps and weight on a shared date axis,
  from 30 days to everything stored.
- **Training**: weekly hours, distance or training load stacked by sport;
  this week against the previous four; year totals per sport; VO2 max.
- **Activities**: every activity, filterable by sport and text. Click a row
  for its details.
- **Sync**: key status, what is stored, history downloads, and the sync log.

"Than usual" on the Overview compares the last 7 days with the 28 days
before them. Green means the change is in the direction generally considered
better (lower resting heart rate, higher HRV), amber the other way. It is a
description of your numbers, not medical advice.

## Your data

Everything is stored in one SQLite file:

    ~/Library/Application Support/garmin-dash/garmin.db

| Table | One row per | Examples of columns |
|---|---|---|
| `daily` | day | `steps`, `resting_hr`, `stress_avg`, `body_battery_high` |
| `sleep` | night | `total_s`, `deep_s`, `rem_s`, `score` |
| `hrv` | night | `last_night_avg`, `baseline_low`, `baseline_high`, `status` |
| `activities` | activity | `type_key`, `distance_m`, `duration_s`, `avg_hr`, `training_load` |
| `weight` | weigh-in day | `kg`, `bmi` |
| `raw` | response item | the JSON exactly as Garmin sent it |

You can query it directly:

    sqlite3 ~/Library/Application\ Support/garmin-dash/garmin.db \
      "select date, resting_hr from daily order by date desc limit 7"

Values are stored in metric units (meters, seconds, kilograms); the app
converts for display. The tidy tables are rebuilt from `raw` whenever the
app's field mapping changes, so nothing needs downloading twice.

Nothing leaves your computer except the requests to Garmin. The API key is
only ever sent to Garmin's token address, over HTTPS.

## How syncing behaves

- Runs at startup and then hourly while the app is open (can be turned off).
- Each sync re-fetches the last few days, because Garmin keeps revising them.
- Requests are spaced out, and the app waits and retries when Garmin asks it
  to slow down. Garmin publishes no rate limits.
- If one kind of data fails (say, weight), the sync notes it and carries on.

## Settings

| Variable | Meaning |
|---|---|
| `GARMIN_PERSONAL_API_KEY` | The key itself, instead of the key file. |
| `GARMIN_DASH_DB` | Path of the database file. |
| `GARMIN_PERSONAL_API_BASE_URL` | Another server, for testing (see below). |

An app opened from Finder does not see variables set in your shell.

## Trying it without your account

`tools/mock_garmin.py` is a stand-in for Garmin's API with made-up data:

    python3 tools/mock_garmin.py
    GARMIN_PERSONAL_API_BASE_URL=http://127.0.0.1:8765 GARMIN_PERSONAL_API_KEY=mock \
      GARMIN_DASH_DB=/tmp/garmin-mock.db cargo run

## Layout

| File | What it does |
|---|---|
| `src/main.rs` | Opens the window. |
| `src/app.rs` | The egui UI: five tabs. |
| `src/api.rs` | Garmin Personal API client: key, token, pacing, retries. |
| `src/sync.rs` | Decides what to download and stores it. |
| `src/extract.rs` | Maps Garmin's JSON to rows. |
| `src/db.rs` | SQLite storage. |
| `src/model.rs` | The row types (one per table). |
| `src/stats.rs` | Averages, weekly totals, comparisons. |
| `src/axis.rs` | Date and number spacing for chart axes. |
| `src/units.rs` | Miles/kilometers and other display formatting. |

## Ideas to extend

- Download the .FIT file of an activity and chart heart rate over the ride
- Heart-rate zone time per week, using your own zones
- Export a monthly summary
- A command-line sync for running on a schedule without the window
