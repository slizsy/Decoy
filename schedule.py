"""
scheduled moves: "at 8:00 on weekdays, go to Work", "on Dec 24 at 18:00,
restore real GPS". stored next to spots.json; a background thread fires them
while Decoy is running (including hidden in the tray).

item = {
  id, name, time: "HH:MM", date: "YYYY-MM-DD" (repeat == "once" only),
  repeat: once|daily|weekdays|weekends, action: move|restore,
  lat, lon, enabled, last: "YYYY-MM-DD HH:MM" (last occurrence fired)
}
"""

import json
import os
import threading
import time
import uuid
from datetime import datetime, timedelta

from store import _data_dir

REPEATS = ("once", "daily", "weekdays", "weekends")
GRACE = timedelta(minutes=10)   # fire late (sleep, app start) up to this long, never later
TICK = 15


def _occurs_on(item, day):
    r = item.get("repeat", "once")
    if r == "once":
        return item.get("date") == day.strftime("%Y-%m-%d")
    if r == "weekdays":
        return day.weekday() < 5
    if r == "weekends":
        return day.weekday() >= 5
    return True  # daily


def _at(day, hhmm):
    h, m = (int(x) for x in hhmm.split(":"))
    return day.replace(hour=h, minute=m, second=0, microsecond=0)


def next_run(item, now=None):
    """next datetime this item will fire, or None."""
    if not item.get("enabled", True):
        return None
    now = now or datetime.now()
    for i in range(0, 8 if item.get("repeat") != "once" else 400):
        day = now + timedelta(days=i)
        if not _occurs_on(item, day):
            continue
        t = _at(day, item["time"])
        key = t.strftime("%Y-%m-%d %H:%M")
        if t >= now - GRACE and item.get("last") != key:
            return t
    return None


class Schedule:
    def __init__(self):
        self.path = _data_dir() / "schedule.json"
        self._lock = threading.Lock()
        self._items = self._load()

    def _load(self):
        try:
            return json.loads(self.path.read_text())
        except Exception:
            return []

    def _save(self):
        tmp = self.path.with_suffix(".tmp")
        tmp.write_text(json.dumps(self._items, indent=2))
        os.replace(tmp, self.path)

    def all(self):
        with self._lock:
            out = []
            for it in self._items:
                n = next_run(it)
                out.append({**it, "next": n.isoformat(timespec="minutes") if n else None})
            return out

    def add(self, item):
        clean = {
            "id": uuid.uuid4().hex[:8],
            "name": (item.get("name") or "").strip() or ("Restore real GPS" if item.get("action") == "restore" else "Scheduled move"),
            "time": item["time"][:5],
            "date": item.get("date") or datetime.now().strftime("%Y-%m-%d"),
            "repeat": item.get("repeat") if item.get("repeat") in REPEATS else "once",
            "action": "restore" if item.get("action") == "restore" else "move",
            "lat": item.get("lat"), "lon": item.get("lon"),
            "enabled": True, "last": None,
        }
        _at(datetime.now(), clean["time"])  # validates HH:MM
        if clean["action"] == "move" and (clean["lat"] is None or clean["lon"] is None):
            raise ValueError("pick where to move to")
        with self._lock:
            self._items.append(clean)
            self._save()
        return clean

    def set_enabled(self, item_id, on):
        with self._lock:
            for it in self._items:
                if it["id"] == item_id:
                    it["enabled"] = bool(on)
                    if on:
                        it["last"] = None
            self._save()

    def remove(self, item_id):
        with self._lock:
            self._items = [it for it in self._items if it["id"] != item_id]
            self._save()

    def due(self, now):
        """items to fire now; marks them fired."""
        fire = []
        with self._lock:
            for it in self._items:
                if not it.get("enabled", True) or not _occurs_on(it, now):
                    continue
                t = _at(now, it["time"])
                key = t.strftime("%Y-%m-%d %H:%M")
                if t <= now <= t + GRACE and it.get("last") != key:
                    it["last"] = key
                    if it.get("repeat") == "once":
                        it["enabled"] = False
                    fire.append(dict(it))
            if fire:
                self._save()
        return fire

    def pending(self):
        with self._lock:
            return any(it.get("enabled", True) for it in self._items)


class Scheduler(threading.Thread):
    """checks every few seconds and calls fire(item) for anything due."""

    def __init__(self, schedule, fire):
        super().__init__(daemon=True, name="decoy-scheduler")
        self.schedule = schedule
        self.fire = fire

    def run(self):
        while True:
            try:
                for item in self.schedule.due(datetime.now()):
                    try:
                        self.fire(item)
                    except Exception as e:
                        print(f"[schedule] '{item.get('name')}' failed: {e}")
            except Exception as e:
                print(f"[schedule] check failed: {e}")
            time.sleep(TICK)
