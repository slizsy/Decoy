"""
windows: keep Decoy running in the system tray when the window is closed
(so the decoy, travel and scheduled moves keep going), and optionally start
it with windows, hidden in the tray.
"""

import os
import sys
import threading

IS_WIN = sys.platform == "win32"
RUN_KEY = r"Software\Microsoft\Windows\CurrentVersion\Run"
RUN_NAME = "Decoy"


# ---------- start with windows ----------

def _launch_command():
    if getattr(sys, "frozen", False):
        return f'"{sys.executable}" --background'
    # from source: pythonw so no console window pops up at login
    py = sys.executable
    pyw = os.path.join(os.path.dirname(py), "pythonw.exe")
    main = os.path.join(os.path.dirname(os.path.abspath(__file__)), "main.py")
    return f'"{pyw if os.path.exists(pyw) else py}" "{main}" --background'


def startup_enabled():
    if not IS_WIN:
        return False
    import winreg
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, RUN_KEY) as k:
            winreg.QueryValueEx(k, RUN_NAME)
            return True
    except OSError:
        return False


def set_startup(on):
    if not IS_WIN:
        raise RuntimeError("only on Windows")
    import winreg
    with winreg.OpenKey(winreg.HKEY_CURRENT_USER, RUN_KEY, 0, winreg.KEY_SET_VALUE) as k:
        if on:
            winreg.SetValueEx(k, RUN_NAME, 0, winreg.REG_SZ, _launch_command())
        else:
            try:
                winreg.DeleteValue(k, RUN_NAME)
            except FileNotFoundError:
                pass


# ---------- tray ----------

class Tray:
    """tray icon with Open / Restore real GPS / Quit. no-op if pystray is missing."""

    def __init__(self, icon_path, on_open, on_restore, on_quit):
        self.icon = None
        self._args = (icon_path, on_open, on_restore, on_quit)

    def start(self):
        if not IS_WIN or self.icon:
            return
        try:
            import pystray
            from PIL import Image
        except Exception as e:
            print(f"[decoy] tray unavailable: {e}")
            return
        icon_path, on_open, on_restore, on_quit = self._args
        menu = pystray.Menu(
            pystray.MenuItem("Open Decoy", lambda: on_open(), default=True),
            pystray.MenuItem("Restore real GPS", lambda: on_restore()),
            pystray.Menu.SEPARATOR,
            pystray.MenuItem("Quit", lambda: on_quit()),
        )
        self.icon = pystray.Icon("Decoy", Image.open(icon_path), "Decoy", menu)
        threading.Thread(target=self.icon.run, daemon=True, name="decoy-tray").start()

    def notify(self, msg):
        try:
            if self.icon:
                self.icon.notify(msg, "Decoy")
        except Exception:
            pass

    def stop(self):
        if self.icon:
            try:
                self.icon.stop()
            except Exception:
                pass
            self.icon = None
