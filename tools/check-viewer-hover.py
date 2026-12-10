#!/usr/bin/env python3
"""check-viewer-hover.py PID — Check the foreground Mac viewer's slide-in toolbar in both window modes."""
import argparse
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time


def run(*args, **kwargs):
    return subprocess.check_output(args, text=True, **kwargs).strip()


def check(pid, directory):
    helper = directory / "live-check"
    run("xcrun", "swiftc", Path(__file__).with_name("live-check.swift"), "-o", helper)
    env = dict(os.environ, RM_TEST_PID=str(pid), RM_TEST_VIEWER="viewer")

    def probe(*args):
        return run(helper, *args, env=env)

    def app_window(action):
        return run("osascript", "-e", f'tell application "System Events" to tell (first process whose unix id is {pid})',
                   "-e", 'if not frontmost or name of front window does not end with "Remoteman Viewer" then error "Focus the main viewer window"',
                   "-e", action, "-e", "end tell")

    def fullscreen():
        return app_window('get value of attribute "AXFullScreen" of front window') == "true"

    def set_fullscreen(value):
        app_window('set value of attribute "AXFullScreen" of front window to ' + str(value).lower())
        time.sleep(1.5)
        if fullscreen() != value:
            raise RuntimeError("Fullscreen transition did not finish")

    labels = {"Anzeige": "Vorschaubild speichern", "Bild": "Verbindungsstatistik",
              "Eingabe": "Nur ansehen", "Teilen": "Dateien senden …"}

    def toolbar():
        geometry = probe("window")
        if not geometry.endswith("front true"):
            raise RuntimeError("Viewer lost focus")
        shot = directory / "current.png"
        run("screencapture", "-x", "-o", "-l", geometry.split()[0], shot)
        found = {}
        for line in probe("ocr", shot).splitlines():
            x, y, label = line.split(maxsplit=2)
            for name in labels:
                if label.endswith(name) and float(y) < 0.18:
                    found[name] = (x, y)
        return found

    def wait_toolbar(visible):
        until = time.monotonic() + 4
        while time.monotonic() < until:
            buttons = toolbar()
            if (visible and len(buttons) == len(labels)) or (not visible and not buttons):
                return buttons
            time.sleep(0.1)
        raise RuntimeError("Toolbar failed to " + ("appear" if visible else "hide"))

    original = fullscreen()
    try:
        for mode in [original, not original]:
            if fullscreen() != mode:
                set_fullscreen(mode)
            height = float(re.search(r", ([0-9.]+)\) front", probe("window")).group(1))
            for label, item in labels.items():
                probe("move", ".5", ".4")
                wait_toolbar(False)
                probe("move", ".52", str(54 / height))
                coords = wait_toolbar(True)[label]
                probe("click", *coords)
                time.sleep(0.3)
                try:
                    probe("menu-item", item)
                    time.sleep(1)
                    probe("menu-item", item)
                finally:
                    # Restrict Escape to a currently open local menu, including
                    # when the expected item changed or the connection ended.
                    if subprocess.run([helper, "menu-open"], env=env).returncode == 0:
                        probe("key", "53")
                until = time.monotonic() + 2
                while subprocess.run([helper, "menu-open"], env=env).returncode == 0:
                    if time.monotonic() >= until:
                        raise RuntimeError(f"{label} menu failed to close")
                    time.sleep(0.1)
                print(f"{'Vollbild' if mode else 'Fenster'}: {label} geöffnet und geschlossen", flush=True)
            probe("move", ".5", ".4")
            wait_toolbar(False)
    finally:
        if fullscreen() != original:
            set_fullscreen(original)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pid", type=int)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="viewer-hover-") as directory:
        check(args.pid, Path(directory))
