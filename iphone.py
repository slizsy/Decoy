"""
"iPhone app" tab: installs Decoy's iPhone app and sets it up over USB.

The work is done by decoy-helper (helper/, Rust), which signs the .ipa with
the user's Apple ID (isideload), installs it, creates the remote pairing file
and copies it into the app, then opens the app. This module runs it as a child
process, forwards its JSON events to the UI, and passes the user's answers
(password, 2FA code, ...) back on its stdin.
"""

import json
import os
import subprocess
import sys
import threading

EXE = "decoy-helper.exe" if sys.platform == "win32" else "decoy-helper"
HERE = os.path.dirname(os.path.abspath(__file__))
BUNDLED = getattr(sys, "_MEIPASS", None)
NO_WINDOW = 0x08000000 if sys.platform == "win32" else 0  # CREATE_NO_WINDOW


def helper_path():
    for p in ([os.path.join(BUNDLED, EXE)] if BUNDLED else []) + [
        os.path.join(HERE, "helper", "target", "release", EXE),
        os.path.join(HERE, "helper", "target", "debug", EXE),
    ]:
        if os.path.isfile(p):
            return p
    return None


def bundled_ipa():
    for p in ([os.path.join(BUNDLED, "Decoy.ipa")] if BUNDLED else []) + [
        os.path.join(HERE, "ios", "Decoy.ipa"),
    ]:
        if os.path.isfile(p):
            return p
    return None


class IphoneSetup:
    def __init__(self, push):
        self._push = push            # push(payload) -> ui
        self._proc = None
        self._lock = threading.Lock()
        self.ipa = bundled_ipa()

    # ---- one-shot queries ----

    def _run_once(self, *args, timeout=20):
        exe = helper_path()
        if not exe:
            raise RuntimeError("the setup helper is missing from this build")
        out = subprocess.run(
            [exe, *args], capture_output=True, text=True, encoding="utf-8",
            timeout=timeout, stdin=subprocess.DEVNULL, creationflags=NO_WINDOW,
        )
        events = [json.loads(l) for l in out.stdout.splitlines() if l.strip().startswith("{")]
        for e in events:
            if e.get("event") == "error":
                raise RuntimeError(e.get("msg") or "helper failed")
        return events

    def status(self):
        st = {"helper": bool(helper_path()), "ipa": self.ipa, "busy": self.busy(),
              "devices": [], "app": None, "account": None, "error": None}
        if not st["helper"]:
            st["error"] = "the setup helper is missing from this build"
            return st
        if st["busy"]:
            return st
        try:
            (ev,) = [e for e in self._run_once("devices") if e.get("event") == "devices"]
            st["devices"] = ev["devices"]
            phone = next((d for d in st["devices"] if d.get("trusted")), None)
            if phone:
                (app,) = [e for e in self._run_once("app-status", phone["udid"]) if e.get("event") == "app"]
                st["app"] = app
            acct = [e for e in self._run_once("saved-account") if e.get("event") == "account"]
            st["account"] = acct[0].get("apple_id") if acct else None
        except Exception as e:
            st["error"] = str(e)
        return st

    def forget(self, apple_id):
        self._run_once("forget", apple_id)

    # ---- long jobs (install / pair / launch) ----

    def busy(self):
        return self._proc is not None and self._proc.poll() is None

    def start(self, *args):
        with self._lock:
            if self.busy():
                raise RuntimeError("setup is already running")
            exe = helper_path()
            if not exe:
                raise RuntimeError("the setup helper is missing from this build")
            print(f"[iphone] decoy-helper {' '.join(a if '@' not in a else '<apple id>' for a in args)}")
            self._proc = subprocess.Popen(
                [exe, *args], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                text=True, encoding="utf-8", bufsize=1, creationflags=NO_WINDOW,
            )
            proc = self._proc
        threading.Thread(target=self._pump, args=(proc,), daemon=True).start()
        threading.Thread(target=self._drain_stderr, args=(proc,), daemon=True).start()

    def answer(self, payload):
        proc = self._proc
        if not proc or proc.poll() is not None:
            raise RuntimeError("nothing is waiting for an answer")
        proc.stdin.write(json.dumps(payload) + "\n")
        proc.stdin.flush()

    def cancel(self):
        proc = self._proc
        if proc and proc.poll() is None:
            proc.kill()

    def _pump(self, proc):
        ended = False
        for line in proc.stdout:
            line = line.strip()
            if not line.startswith("{"):
                continue
            try:
                ev = json.loads(line)
            except ValueError:
                continue
            if ev.get("event") in ("done", "error"):
                ended = True
            if ev.get("event") in ("step", "log", "error"):
                print(f"[iphone] {ev.get('msg')}")
            self._push(ev)
        proc.wait()
        if not ended:
            self._push({"event": "error", "msg": "setup stopped" if proc.returncode else "setup ended"})

    def _drain_stderr(self, proc):
        # library logs; keep them out of the UI but in the Logs tab on failure
        for line in proc.stderr:
            if " ERROR " in line or " WARN " in line:
                print(f"[helper] {line.rstrip()[:400]}", file=sys.stderr)
