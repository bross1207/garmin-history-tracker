"""A stand-in for the Garmin Connect Personal API, with made-up data.

Lets you run and work on the dashboard without touching your real account:

    python3 tools/mock_garmin.py                 # listens on 127.0.0.1:8765
    GARMIN_PERSONAL_API_BASE_URL=http://127.0.0.1:8765 \
    GARMIN_PERSONAL_API_KEY=mock \
    GARMIN_DASH_DB=/tmp/garmin-mock.db cargo run

Responses follow the shapes in Garmin's Personal API specification
(version 1.0.0) for the endpoints the dashboard calls. The data is
generated from the date, so every run returns the same history.
"""

import base64
import io
import json
import math
import random
import struct
import sys
import time
import zipfile
from datetime import date, datetime, timedelta
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

EPOCH = date(2024, 1, 1)
PAGE_CAP = 45  # the real service has been seen returning fewer than asked


def rng(day, salt):
    return random.Random(f"{day.isoformat()}-{salt}")


def fitness(day):
    """Slow drift: fitter in summer, a bit less in winter."""
    n = (day - EPOCH).days
    return 0.5 + 0.5 * math.sin((n - 80) / 365.0 * 2 * math.pi) + n / 3000.0


def rides_on(day):
    r = rng(day, "act")
    out = []
    weekday = day.weekday()
    if weekday in (1, 3) and r.random() < 0.8:
        out.append("indoor_cycling")
    if weekday == 5 and r.random() < 0.85:
        out.append("road_biking")
    if weekday == 6 and r.random() < 0.35:
        out.append("road_biking")
    if weekday in (0, 2, 4) and r.random() < 0.3:
        out.append("walking")
    if weekday == 2 and r.random() < 0.25:
        out.append("strength_training")
    return out


def activity(day, index, kind):
    r = rng(day, f"a{index}")
    fit = fitness(day)
    start = datetime(day.year, day.month, day.day, r.choice([6, 7, 12, 16, 17]), r.randint(0, 59), r.randint(0, 59))
    base = {
        "activityId": int(day.strftime("%Y%m%d")) * 100 + index,
        "startTimeLocal": start.strftime("%Y-%m-%d %H:%M:%S"),
        "startTimeGMT": (start + timedelta(hours=5)).strftime("%Y-%m-%d %H:%M:%S"),
        "activityType": {"typeId": 2, "typeKey": kind, "parentTypeId": 17},
        "locationName": "Greer" if kind in ("road_biking", "walking") else None,
    }
    if kind == "road_biking":
        minutes = r.uniform(50, 110)
        speed = r.uniform(5.9, 6.9) + 0.3 * fit
        hr = r.uniform(138, 150)
        base.update(activityName="Greer Road Cycling", duration=minutes * 60, movingDuration=minutes * 58,
                    distance=speed * minutes * 60, averageSpeed=speed, maxSpeed=speed * 2.0,
                    elevationGain=minutes * r.uniform(4.5, 6.5), averageHR=hr, maxHR=hr + r.uniform(16, 26),
                    calories=minutes * 9.6, aerobicTrainingEffect=round(r.uniform(3.2, 4.4), 1),
                    anaerobicTrainingEffect=round(r.uniform(0.5, 2.6), 1), activityTrainingLoad=minutes * r.uniform(2.6, 3.4),
                    vO2MaxValue=round(39.5 + 2.5 * fit + r.uniform(-0.4, 0.4)), moderateIntensityMinutes=int(minutes * 0.15),
                    vigorousIntensityMinutes=int(minutes * 0.8), differenceBodyBattery=-int(minutes * 0.25),
                    trainingEffectLabel=r.choice(["TEMPO", "AEROBIC_BASE", "LACTATE_THRESHOLD"]))
    elif kind == "indoor_cycling":
        minutes = r.choice([30, 45, 45, 60])
        hr = r.uniform(132, 146)
        base.update(activityName="Indoor Cycling", duration=minutes * 60, movingDuration=minutes * 60,
                    distance=minutes * 60 * r.uniform(7.5, 8.6), averageSpeed=8.0, averageHR=hr, maxHR=hr + r.uniform(14, 24),
                    calories=minutes * 10.5, averageBikingCadenceInRevPerMinute=r.uniform(78, 88), avgPower=r.uniform(135, 175),
                    aerobicTrainingEffect=round(r.uniform(2.8, 3.9), 1), anaerobicTrainingEffect=round(r.uniform(0.2, 1.8), 1),
                    activityTrainingLoad=minutes * r.uniform(2.2, 3.0), moderateIntensityMinutes=int(minutes * 0.2),
                    vigorousIntensityMinutes=int(minutes * 0.7), differenceBodyBattery=-int(minutes * 0.22),
                    trainingEffectLabel="TEMPO")
    elif kind == "walking":
        minutes = r.uniform(25, 55)
        base.update(activityName="Greer Walking", duration=minutes * 60, movingDuration=minutes * 57,
                    distance=minutes * 60 * 1.45, averageSpeed=1.45, elevationGain=minutes * 0.8, averageHR=r.uniform(92, 108),
                    maxHR=r.uniform(112, 126), calories=minutes * 4.6, aerobicTrainingEffect=round(r.uniform(0.6, 1.6), 1),
                    anaerobicTrainingEffect=0.0, activityTrainingLoad=minutes * 0.5, moderateIntensityMinutes=int(minutes * 0.5),
                    vigorousIntensityMinutes=0, differenceBodyBattery=-int(minutes * 0.08))
    else:
        minutes = r.uniform(25, 45)
        base.update(activityName="Strength", duration=minutes * 60, averageHR=r.uniform(98, 116), maxHR=r.uniform(128, 146),
                    calories=minutes * 5.5, aerobicTrainingEffect=round(r.uniform(1.0, 2.0), 1), anaerobicTrainingEffect=0.4,
                    activityTrainingLoad=minutes * 0.9, moderateIntensityMinutes=int(minutes * 0.4), vigorousIntensityMinutes=2,
                    differenceBodyBattery=-int(minutes * 0.12))
    return base


# ---------------------------------------------------------------------------
# Recorded activity files (FIT), for the ride view
# ---------------------------------------------------------------------------

FIT_EPOCH = 631065600  # FIT timestamps count seconds from 1989-12-31 UTC
START_LAT, START_LON = 34.9387, -82.2271  # downtown Greer; the routes are invented

# name: (field number, struct format, FIT base type, scale, offset)
FIT_FIELDS = {
    "timestamp": (253, "I", 0x86, 1, 0),
    "lat": (0, "i", 0x85, 2 ** 31 / 180, 0),
    "lon": (1, "i", 0x85, 2 ** 31 / 180, 0),
    "distance": (5, "I", 0x86, 100, 0),
    "speed": (73, "I", 0x86, 1000, 0),         # enhanced_speed
    "altitude": (78, "I", 0x86, 5, 500),       # enhanced_altitude
    "heart_rate": (3, "B", 0x02, 1, 0),
    "cadence": (4, "B", 0x02, 1, 0),
    "power": (7, "H", 0x84, 1, 0),
    "temperature": (13, "b", 0x01, 1, 0),
    "breathing": (108, "H", 0x84, 100, 0),     # breaths per minute
}
SPORTS = {"road_biking": 2, "indoor_cycling": 2, "walking": 11, "strength_training": 10}


def fit_crc(data):
    table = [0x0000, 0xCC01, 0xD801, 0x1400, 0xF001, 0x3C00, 0x2800, 0xE401,
             0xA001, 0x6C00, 0x7800, 0xB401, 0x5000, 0x9C01, 0x8801, 0x4400]
    crc = 0
    for byte in data:
        for nibble in (byte & 0xF, byte >> 4):
            tmp = table[crc & 0xF]
            crc = ((crc >> 4) & 0x0FFF) ^ tmp ^ table[nibble]
    return crc


def fit_file(rows, sport):
    """rows: dicts that all have the same keys, taken from FIT_FIELDS."""
    names = list(rows[0])
    data = bytearray()
    # Local message 1 = "sport" (global 12): which sport this is.
    data += bytes([0x41, 0, 0]) + struct.pack("<H", 12) + bytes([1, 0, 1, 0x00])
    data += bytes([0x01, sport])
    # Local message 0 = "record" (global 20): one per second.
    data += bytes([0x40, 0, 0]) + struct.pack("<H", 20) + bytes([len(names)])
    for name in names:
        number, fmt, base, _, _ = FIT_FIELDS[name]
        data += bytes([number, struct.calcsize(fmt), base])
    for row in rows:
        data.append(0x00)
        for name in names:
            _, fmt, _, scale, offset = FIT_FIELDS[name]
            data += struct.pack("<" + fmt, round((row[name] + offset) * scale))
    header = bytes([14, 0x20]) + struct.pack("<HI", 2140, len(data)) + b".FIT"
    header += struct.pack("<H", fit_crc(header))
    body = header + bytes(data)
    return body + struct.pack("<H", fit_crc(body))


def recording(act, day, index):
    """Second-by-second data that adds up to the activity's summary."""
    r = rng(day, f"fit{index}")
    kind = act["activityType"]["typeKey"]
    start = int(datetime.strptime(act["startTimeGMT"], "%Y-%m-%d %H:%M:%S").timestamp()) - FIT_EPOCH
    seconds = int(act["duration"])
    avg_hr, max_hr = act["averageHR"], act["maxHR"]
    hr, breathing = avg_hr - 35, 16.0
    rows = []

    def body(effort):
        """Heart rate and breathing follow effort with a delay."""
        nonlocal hr, breathing
        hr += (min(max_hr, avg_hr + effort) - hr) * 0.03 + r.uniform(-0.4, 0.4)
        breathing += (14 + (hr - 85) * 0.27 - breathing) * 0.05 + r.uniform(-0.3, 0.3)
        return {"heart_rate": max(50, min(max_hr, hr)), "breathing": max(8, breathing)}

    if kind in ("road_biking", "walking"):
        total, gain = act["distance"], act.get("elevationGain", 0)
        phases = [r.uniform(0, 6.28) for _ in range(5)]

        def shape(s):  # altitude profile before scaling: a few hills of different lengths
            x = 2 * math.pi * s / total
            return math.sin(3 * x + phases[0]) + 0.6 * math.sin(7 * x + phases[1]) + 0.25 * math.sin(17 * x + phases[2])

        samples = [shape(total * i / 2000) for i in range(2001)]
        climb = sum(max(0, b - a) for a, b in zip(samples, samples[1:]))
        scale = gain / climb if climb else 0
        radius = total / (2 * math.pi) * 0.9
        flat = act["averageSpeed"] * 1.06
        stops = {int(seconds * 0.36): 25, int(seconds * 0.71): 40} if kind == "road_biking" else {}
        s, speed, waiting, t = 0.0, 0.0, 0, 0
        while s < total and t < seconds * 2:
            grade = (shape(s + 5) - shape(s - 5)) * scale / 10
            if t in stops:
                waiting = stops[t]
            if waiting:
                waiting -= 1
                target = 0.0
            else:
                target = max(1.0 if kind == "walking" else 2.2, flat * (1 - 7.5 * grade)) + r.uniform(-0.25, 0.25)
            speed += (target - speed) * (0.5 if target == 0 else 0.12)
            speed = max(0.0, speed)
            s += speed
            angle = 2 * math.pi * s / total
            wobble = 1 + 0.22 * math.sin(2 * angle + phases[3]) + 0.10 * math.sin(5 * angle + phases[4])
            north = radius * wobble * (math.cos(angle) - 1)
            east = radius * wobble * math.sin(angle)
            effort = grade * 420 + (speed - flat) * 2.0 - (25 if speed < 1 else 0)
            rows.append({
                "timestamp": start + t,
                "lat": START_LAT + north / 111_320,
                "lon": START_LON + east / (111_320 * math.cos(math.radians(START_LAT))),
                "distance": s, "speed": speed, "altitude": 285 + shape(s) * scale,
                **body(effort), "temperature": 17 + t / 1500,
            })
            t += 1
    elif kind == "indoor_cycling":
        s, watts = 0.0, act.get("avgPower", 150)
        for t in range(seconds):
            interval = 1.25 if (t // 240) % 2 else 0.85   # four minutes on, four easier
            power = max(0, watts * interval + r.uniform(-12, 12))
            speed = 8.0 * interval ** 0.4
            s += speed
            rows.append({"timestamp": start + t, "distance": s, "speed": speed, **body((interval - 1) * 60),
                         "cadence": 84 * interval ** 0.3 + r.uniform(-2, 2), "power": power, "temperature": 21})
    else:
        for t in range(seconds):
            rows.append({"timestamp": start + t, **body(18 * math.sin(t / 55)), "temperature": 21})
    return fit_file(rows, SPORTS.get(kind, 0))


def activity_download(activity_id):
    """The ZIP Garmin's download endpoint returns: one .fit file inside."""
    try:
        day = datetime.strptime(str(activity_id // 100), "%Y%m%d").date()
    except ValueError:
        return None
    index, kinds = activity_id % 100, rides_on(day)
    if index >= len(kinds):
        return None
    fit = recording(activity(day, index, kinds[index]), day, index)
    archive = io.BytesIO()
    with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr(f"{activity_id}_ACTIVITY.fit", fit)
    return archive.getvalue()


def load_on(day):
    """Training load of the day before, which shapes the next morning."""
    return sum(activity(day, i, k).get("activityTrainingLoad", 0) for i, k in enumerate(rides_on(day)))


def daily(day):
    r = rng(day, "day")
    fit = fitness(day)
    hard_yesterday = load_on(day - timedelta(days=1)) > 150
    resting = round(54 - 3.5 * fit + (1.5 if hard_yesterday else 0) + r.gauss(0, 1.0))
    acts = [activity(day, i, k) for i, k in enumerate(rides_on(day))]
    steps = int(max(1500, r.gauss(6200, 1800) + (3500 if any(a["activityType"]["typeKey"] == "walking" for a in acts) else 0)))
    stress = round(min(70, max(12, r.gauss(29, 6) + (4 if hard_yesterday else 0))))
    high = round(min(100, max(45, r.gauss(84, 8) - (8 if hard_yesterday else 0))))
    active = sum(a.get("calories", 0) for a in acts) + steps * 0.04
    return {
        "uuid": f"mock-{day}", "userProfilePk": 1, "calendarDate": day.isoformat(), "source": "garmin",
        "includesWellnessData": True, "includesActivityData": bool(acts),
        "movement": {"steps": {"goal": 7500, "value": steps, "distanceInMeters": round(steps * 0.76)},
                     "floorsAscended": {"goal": 10, "value": r.randint(2, 14)}},
        "calories": {"burnedResting": 1790, "burnedActive": round(active), "burnedTotal": round(1790 + active)},
        "heartRate": {"minValue": resting - r.randint(2, 5), "maxValue": round(max([a.get("maxHR", 0) for a in acts] + [r.uniform(105, 125)])),
                      "restingValue": resting, "alertCount": 0},
        "intensityMinutes": {"goal": 150, "moderate": sum(a.get("moderateIntensityMinutes", 0) for a in acts),
                             "vigorous": sum(a.get("vigorousIntensityMinutes", 0) for a in acts)},
        "stress": {"avgLevel": stress, "maxLevel": min(99, stress + r.randint(35, 55)), "qualifier": "balanced"},
        "bodyBattery": {"minValue": max(5, high - r.randint(45, 70)), "maxValue": high, "chargedValue": r.randint(45, 70),
                        "drainedValue": r.randint(45, 72), "latestValue": r.randint(20, 60)},
        "respiration": {"avgValue": r.randint(13, 16)}, "pulseOx": {"avgValue": r.randint(93, 97)},
    }


def sleep(day):
    r = rng(day, "sleep")
    if r.random() < 0.03:  # the watch was on the charger
        return {"calendarDate": day.isoformat(), "sleepTimeSeconds": None}
    total = int(max(4.5, min(9.2, r.gauss(7.1, 0.7))) * 3600)
    deep, rem = int(total * r.uniform(0.14, 0.22)), int(total * r.uniform(0.18, 0.25))
    start = datetime(day.year, day.month, day.day, 6, 20) - timedelta(seconds=total + 1200) + timedelta(minutes=r.randint(-30, 40))
    return {
        "id": int(day.strftime("%Y%m%d")), "userProfilePK": 1, "calendarDate": day.isoformat(), "sleepTimeSeconds": total,
        "napTimeSeconds": 0, "deepSleepSeconds": deep, "remSleepSeconds": rem, "lightSleepSeconds": total - deep - rem,
        "awakeSleepSeconds": r.randint(300, 2400), "avgSleepStress": round(r.uniform(9, 22), 1),
        "avgHeartRate": round(r.uniform(48, 55), 1), "averageRespirationValue": round(r.uniform(12.5, 14.5), 1),
        "averageSpO2Value": round(r.uniform(93, 96), 1),
        "sleepStartTimestampLocal": start.strftime("%Y-%m-%dT%H:%M:%S.0"),
        "sleepEndTimestampLocal": (start + timedelta(seconds=total + 1200)).strftime("%Y-%m-%dT%H:%M:%S.0"),
        "sleepScores": {"overall": {"value": round(min(98, max(38, 46 + total / 3600 * 5 + r.gauss(0, 6)))), "qualifierKey": "GOOD"}},
        "sleepNeed": {"baseline": 480, "actual": r.choice([470, 480, 490, 510])},
    }


def hrv(day):
    r = rng(day, "hrv")
    fit = fitness(day)
    hard_yesterday = load_on(day - timedelta(days=1)) > 150
    night = round(41 + 6 * fit - (5 if hard_yesterday else 0) + r.gauss(0, 3))
    low, high = round(37 + 5 * fit), round(49 + 6 * fit)
    status = "BALANCED" if low <= night <= high else ("UNBALANCED" if night >= low - 5 else "LOW")
    return {"calendarDate": day.isoformat(), "weeklyAvg": round(42 + 6 * fit), "lastNightAvg": night,
            "lastNight5MinHigh": night + r.randint(15, 30),
            "baseline": {"lowUpper": low - 4, "balancedLow": low, "balancedUpper": high, "markerValue": 0.5},
            "status": status, "feedbackPhrase": "HRV_" + status, "createTimeStamp": f"{day}T11:00:00.0"}


def weight(day):
    r = rng(day, "w")
    if day.weekday() != 0 or r.random() < 0.3:
        return None
    n = (day - EPOCH).days
    kilograms = 83.5 - min(7.3, n / 150.0) + r.gauss(0, 0.35)
    return {"date": f"{day}T07:10:00.0", "calendarDate": day.isoformat(), "weight": round(kilograms, 2),
            "bmi": round(kilograms / (1.70 ** 2), 1), "bodyFat": None, "timestampGMT": f"{day}T12:10:00.0"}


def days_between(start, end):
    day = start
    while day <= end:
        if EPOCH <= day <= date.today():
            yield day
        day += timedelta(days=1)


def token():
    def part(obj):
        return base64.urlsafe_b64encode(json.dumps(obj).encode()).decode().rstrip("=")
    return f"{part({'alg': 'none'})}.{part({'sub': 'mock-user', 'exp': int(time.time()) + 86400})}.mock"


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def reply(self, status, body, content_type="application/json"):
        if isinstance(body, bytes):
            data = body
        else:
            data = body.encode() if isinstance(body, str) else json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length") or 0))
        if self.path.endswith("/personal-api-key/token"):
            if not (self.headers.get("Authorization") or "").startswith("ApiKey "):
                return self.reply(401, {"message": "missing API key"})
            return self.reply(200, token(), "text/plain")
        self.reply(404, {"message": "not found"})

    def do_GET(self):
        if not (self.headers.get("Authorization") or "").startswith("Bearer "):
            return self.reply(401, {"message": "missing bearer token"})
        url = urlparse(self.path)
        query = {k: v[0] for k, v in parse_qs(url.query).items()}
        parts = url.path.strip("/").split("/")
        try:
            def span(start, end, limit):
                a, b = date.fromisoformat(start), date.fromisoformat(end)
                if (b - a).days + 1 > limit:
                    raise ValueError(f"range longer than {limit} days")
                return a, b

            if url.path == "/userprofile-service/userprofile/settings":
                return self.reply(200, {"displayName": "mock", "measurementSystem": "statute_us", "timeZone": "America/New_York"})
            if url.path == "/usersummary-service/v2/dailysummaries":
                a, b = span(query["startDate"], query["endDate"], 366)
                return self.reply(200, {"data": [daily(d) for d in days_between(a, b)]})
            if url.path == "/sleep-service/sleep/dailySleepSummariesByDate":
                a, b = span(query["startDate"], query["endDate"], 31)
                return self.reply(200, [sleep(d) for d in days_between(a, b)])
            if url.path.startswith("/hrv-service/hrv/daily/"):
                a, b = span(parts[-2], parts[-1], 365)
                return self.reply(200, {"userProfilePk": 1, "hrvSummaries": [hrv(d) for d in days_between(a, b)]})
            if url.path.startswith("/weight-service/weight/all/"):
                a, b = span(parts[-2], parts[-1], 366)
                return self.reply(200, [w for w in (weight(d) for d in days_between(a, b)) if w])
            if url.path == "/activitylist-service/activities/search/activities":
                a, b = span(query["startDate"], query["endDate"], 100000)
                found = [activity(d, i, k) for d in days_between(a, b) for i, k in enumerate(rides_on(d))]
                found.sort(key=lambda item: item["startTimeLocal"], reverse=True)
                start, limit = int(query.get("start", 0)), min(int(query.get("limit", 99)), PAGE_CAP)
                return self.reply(200, found[start:start + limit])
            if url.path.startswith("/download-service/files/activity/"):
                archive = activity_download(int(parts[-1]))
                if archive is None:
                    return self.reply(404, {"message": "no such activity"})
                return self.reply(200, archive, "application/zip")
        except (KeyError, ValueError) as error:
            return self.reply(400, {"message": str(error)})
        self.reply(404, {"message": "not found"})


if __name__ == "__main__":
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 8765
    print(f"Mock Garmin Personal API on http://127.0.0.1:{port}")
    ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
