"""
the object pywebview hands to javascript. every public method here is callable
from the ui as window.pywebview.api.<name>(...) and returns plain json.

pushes going the other way (travel progress, status changes) use
window.evaluate_js so the ui updates live without polling.
"""

import json
import threading

from device import DeviceManager, DeviceError
import device
from store import Spots, Settings
from schedule import Schedule, Scheduler
import background
import geo
import logbuf
from iphone import IphoneSetup

# speed presets in m/s. drive is ~30mph city-ish.
SPEEDS = {"walk": 1.4, "run": 3.3, "bike": 6.0, "drive": 13.4}
TICK = 0.3  # seconds between position updates while travelling


class Api:
    def __init__(self):
        self.dev = DeviceManager()
        self.spots = Spots()
        self._window = None
        self._travel_stop = threading.Event()
        self._travel_thread = None
        self._last = None  # last coords we set, so "save current" works
        self.iphone = IphoneSetup(lambda ev: self._push("decoy.onIphone", ev))
        self.settings = Settings()
        self.schedule = Schedule()
        self.tray = None   # set by main.py on windows
        Scheduler(self.schedule, self._fire_scheduled).start()

    def bind(self, window):
        self._window = window

    # ---- connection ----

    def status(self):
        return self.dev.status()

    # ---- one-time background tunnel service (so no password every connect) ----

    def tunnel_service_status(self):
        return {"installed": device.tunnel_service_installed()}

    def install_tunnel_service(self):
        try:
            device.install_tunnel_service()
            # give launchd a moment to bring it up
            import time
            for _ in range(30):
                if self.dev._tunnel_up():
                    break
                time.sleep(0.5)
            return {"ok": True, "up": self.dev._tunnel_up()}
        except DeviceError as e:
            return {"ok": False, "error": str(e)}
        except Exception as e:
            return {"ok": False, "error": f"unexpected: {e}"}

    def remove_tunnel_service(self):
        try:
            device.remove_tunnel_service()
            return {"ok": True}
        except DeviceError as e:
            return {"ok": False, "error": str(e)}
        except Exception as e:
            return {"ok": False, "error": f"unexpected: {e}"}

    def logs(self, since=0):
        # Logs tab polls this for new python-side lines
        return logbuf.get_logs(since)

    def connect(self):
        try:
            info = self.dev.connect()
            return {"ok": True, "info": info}
        except DeviceError as e:
            return {"ok": False, "error": str(e)}
        except Exception as e:
            return {"ok": False, "error": f"unexpected: {e}"}

    # ---- single position ----

    def set_location(self, lat, lon):
        self._stop_travel()
        try:
            self.dev.set(lat, lon)
            self._last = (lat, lon)
            return {"ok": True}
        except DeviceError as e:
            return {"ok": False, "error": str(e)}
        except Exception as e:
            return {"ok": False, "error": f"couldn't set position: {e}"}

    def jitter(self, lat, lon):
        # like set_location but quiet - used by the gps-drift wobble, fires often
        try:
            self.dev.set(lat, lon)
            self._last = (lat, lon)
            return {"ok": True}
        except Exception:
            return {"ok": False}

    def clear_location(self):
        self._stop_travel()
        try:
            self.dev.clear()
            self._last = None
            return {"ok": True}
        except Exception as e:
            return {"ok": False, "error": f"couldn't restore gps: {e}"}

    # ---- spots ----

    def list_spots(self):
        return self.spots.all()

    def add_spot(self, name, lat, lon):
        return self.spots.add(name, lat, lon)

    def rename_spot(self, spot_id, name):
        self.spots.rename(spot_id, name)
        return {"ok": True}

    def remove_spot(self, spot_id):
        self.spots.remove(spot_id)
        return {"ok": True}

    def last_location(self):
        if self._last:
            return {"lat": self._last[0], "lon": self._last[1]}
        return None

    # ---- travel mode ----

    def start_travel(self, waypoints, mode):
        """waypoints: [[lat,lon],...]  mode: walk|run|bike|drive"""
        self._stop_travel()
        pts = [(w[0], w[1]) for w in waypoints]
        if len(pts) < 2:
            return {"ok": False, "error": "drop at least two points for a route"}

        speed = SPEEDS.get(mode, SPEEDS["walk"])
        self._travel_stop.clear()
        self._travel_thread = threading.Thread(
            target=self._run_travel, args=(pts, speed), daemon=True
        )
        self._travel_thread.start()
        return {"ok": True}

    def stop_travel(self):
        self._stop_travel()
        return {"ok": True}

    def _stop_travel(self):
        if self._travel_thread and self._travel_thread.is_alive():
            self._travel_stop.set()
            self._travel_thread.join(timeout=2)
        self._travel_thread = None

    def _run_travel(self, pts, speed):
        import time
        try:
            for lat, lon, done in geo.walk(pts, speed, TICK):
                if self._travel_stop.is_set():
                    self._push("decoy.onTravel", {"lat": lat, "lon": lon, "done": done, "stopped": True})
                    return
                self.dev.set(lat, lon)
                self._last = (lat, lon)
                self._push("decoy.onTravel", {"lat": lat, "lon": lon, "done": done, "stopped": False})
                time.sleep(TICK)
            self._push("decoy.onTravel", {"done": 1.0, "finished": True})
        except Exception as e:
            self._push("decoy.onToast", {"msg": f"travel stopped: {e}", "kind": "error"})

    # ---- iPhone app tab (install + set up Decoy's iPhone app over USB) ----

    def iphone_status(self):
        return self.iphone.status()

    def iphone_install(self, apple_id):
        apple_id = (apple_id or "").strip()
        if "@" not in apple_id:
            return {"ok": False, "error": "enter the email of your Apple ID"}
        if not self.iphone.ipa:
            return {"ok": False, "error": "choose the Decoy.ipa file first"}
        return self._iphone_job("install", "{udid}", self.iphone.ipa, apple_id)

    def iphone_pair(self):
        return self._iphone_job("pair", "{udid}")

    def iphone_launch(self):
        return self._iphone_job("launch", "{udid}")

    def iphone_answer(self, payload):
        try:
            self.iphone.answer(payload)
            return {"ok": True}
        except Exception as e:
            return {"ok": False, "error": str(e)}

    def iphone_cancel(self):
        self.iphone.cancel()
        return {"ok": True}

    def iphone_forget(self, apple_id):
        try:
            self.iphone.forget(apple_id)
            return {"ok": True}
        except Exception as e:
            return {"ok": False, "error": str(e)}

    def iphone_choose_ipa(self):
        import webview
        if not self._window:
            return {"ok": False, "error": "no window"}
        picked = self._window.create_file_dialog(
            webview.OPEN_DIALOG, file_types=("iPhone app (*.ipa)",))
        if not picked:
            return {"ok": False, "error": "no file picked"}
        self.iphone.ipa = picked[0] if isinstance(picked, (list, tuple)) else picked
        return {"ok": True, "ipa": self.iphone.ipa}

    def _iphone_job(self, *args):
        try:
            st = self.iphone.status()
            phone = next((d for d in st["devices"] if d.get("trusted")), None)
            if not phone:
                return {"ok": False, "error": st.get("error") or "plug in your iPhone, unlock it, and tap Trust"}
            self.iphone.start(*[a.replace("{udid}", phone["udid"]) for a in args])
            return {"ok": True}
        except Exception as e:
            return {"ok": False, "error": str(e)}

    # ---- schedule ----

    def list_schedule(self):
        return self.schedule.all()

    def add_schedule(self, item):
        try:
            return {"ok": True, "item": self.schedule.add(item or {})}
        except (ValueError, KeyError) as e:
            return {"ok": False, "error": str(e) or "check the time"}

    def toggle_schedule(self, item_id, on):
        self.schedule.set_enabled(item_id, on)
        return {"ok": True}

    def remove_schedule(self, item_id):
        self.schedule.remove(item_id)
        return {"ok": True}

    def _fire_scheduled(self, item):
        name = item.get("name") or "scheduled move"
        print(f"[schedule] firing '{name}'")
        if not self.dev.status().get("state") == "connected":
            try:
                self.dev.connect()
            except Exception as e:
                self._notify(f"{name}: couldn't reach the iPhone ({e})", error=True)
                return
        if item.get("action") == "restore":
            res = self.clear_location()
        else:
            res = self.set_location(item["lat"], item["lon"])
        if res.get("ok"):
            self._push("decoy.onScheduled", item)
            self._notify(f"{name}: done")
        else:
            self._notify(f"{name}: {res.get('error')}", error=True)

    # ---- app settings (background / start with windows) ----

    def app_settings(self):
        import sys
        return {
            "platform": sys.platform,
            "background": bool(self.settings.get("background")),
            "startup": background.startup_enabled(),
        }

    def set_app_setting(self, key, value):
        try:
            if key == "background":
                self.settings.set("background", bool(value))
            elif key == "startup":
                background.set_startup(bool(value))
            else:
                return {"ok": False, "error": f"unknown setting {key}"}
            return {"ok": True}
        except Exception as e:
            return {"ok": False, "error": str(e)}

    # ---- helpers ----

    def _notify(self, msg, error=False):
        self._push("decoy.onToast", {"msg": msg, "kind": "error" if error else "info"})
        if self.tray and self._window and getattr(self, "_hidden", False):
            self.tray.notify(msg)

    def _push(self, fn, payload):
        if not self._window:
            return
        try:
            self._window.evaluate_js(f"{fn}({json.dumps(payload)})")
        except Exception:
            pass
