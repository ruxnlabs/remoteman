#!/usr/bin/env python3
"""Moving content for tests: a fullscreen GTK 4 window, drawn on the GPU (render nodes, no
Cairo), that redraws on every frame the compositor asks for and prints frames drawn per second. It also
prints the input it receives (keys, text, clicks, pointer motion, scrolling, touches), so a test
can check that a client's input arrived."""
import math, sys, time
import gi
gi.require_version("Gtk", "4.0")
from gi.repository import Gtk, Gdk, Graphene, Pango

class Anim(Gtk.Widget):
    def __init__(self):
        super().__init__()
        self.n = 0; self.last = time.monotonic(); self.count = 0
        self.set_hexpand(True); self.set_vexpand(True)
        self.layout = self.create_pango_layout("")
        self.layout.set_font_description(Pango.FontDescription("monospace 22"))
        self.add_tick_callback(self.tick)
        self.set_focusable(True)
        self.moves = 0
        keys = Gtk.EventControllerKey()
        keys.connect("key-pressed", lambda c, val, code, state: print(f"input: key {Gdk.keyval_name(val)} unicode {Gdk.keyval_to_unicode(val):#x}", flush=True))
        self.add_controller(keys)
        motion = Gtk.EventControllerMotion()
        motion.connect("motion", self.on_motion)
        self.add_controller(motion)
        click = Gtk.GestureClick()
        click.connect("pressed", lambda g, n, x, y: print(f"input: {'touch' if g.get_current_sequence() else 'click'} at {x:.0f},{y:.0f}", flush=True))
        self.add_controller(click)
        scroll = Gtk.EventControllerScroll(flags=Gtk.EventControllerScrollFlags.BOTH_AXES)
        scroll.connect("scroll", lambda c, dx, dy: print(f"input: scroll {dx:.1f},{dy:.1f}", flush=True))
        self.add_controller(scroll)
    def on_motion(self, controller, x, y):
        self.moves += 1
        if self.moves % 10 == 1:
            print(f"input: pointer at {x:.0f},{y:.0f} ({self.moves} moves)", flush=True)
    def tick(self, widget, clock):
        self.n += 1; self.count += 1
        now = time.monotonic()
        if self.n == 60:
            print(f"window {self.get_width()}x{self.get_height()} points at scale {self.get_scale_factor()}", flush=True)
        if now - self.last >= 1:
            print(f"client drew {self.count} frames", flush=True)
            self.count = 0; self.last = now
        # --still: drawn once and left alone, for measuring what an input alone makes the
        # compositor draw (the pointer, when the host draws it into the picture).
        if "--still" not in sys.argv or self.n < 5:
            self.queue_draw()
        return True
    def do_snapshot(self, snap):
        w, h = self.get_width(), self.get_height()
        t = self.n / 120.0
        bg = Gdk.RGBA(); bg.parse("#14171f")
        snap.append_color(bg, Graphene.Rect().init(0, 0, w, h))
        for i in range(60):
            a = t * (0.5 + i * 0.07) + i
            x, y = w / 2 + math.cos(a) * w * 0.42, h / 2 + math.sin(a * 1.3) * h * 0.42
            c = Gdk.RGBA(); c.red = 0.5 + 0.5 * math.sin(i); c.green = 0.5 + 0.5 * math.cos(i * 2); c.blue = 0.8; c.alpha = 1
            snap.append_color(c, Graphene.Rect().init(x - 40, y - 40, 80, 80))
        white = Gdk.RGBA(); white.parse("white")
        self.layout.set_text("\n".join(f"frame {self.n + r} the quick brown fox jumps over the lazy dog 0123456789" for r in range(24)))
        snap.save(); snap.translate(Graphene.Point().init(30 + (self.n * 2) % 300, 30))
        snap.append_layout(self.layout, white); snap.restore()

def on_activate(app):
    import os, sys
    # Without a monitor GTK keeps a window that is never drawn, also once a monitor comes: leave,
    # for whoever started this to try again (scripts/headless-host.sh does). The same when the
    # last monitor goes, as a host's virtual one does with its client.
    monitors = Gdk.Display.get_default().get_monitors()
    if monitors.get_n_items() == 0:
        print("no monitor yet", flush=True)
        os._exit(1)
    monitors.connect("items-changed", lambda m, *a: m.get_n_items() == 0 and os._exit(1))
    win = Gtk.ApplicationWindow(application=app)
    anim = Anim()
    win.set_child(anim)
    # `--monitor NAME` (a connector such as Meta-0) puts it on that monitor; otherwise wherever
    # the compositor likes.
    target = None
    if "--monitor" in sys.argv:
        name = sys.argv[sys.argv.index("--monitor") + 1]
        monitors = Gdk.Display.get_default().get_monitors()
        target = next((m for m in monitors if m.get_connector() == name), None)
        if target is None:
            print(f"no monitor called {name}", flush=True)
            sys.exit(1)
    if target:
        win.fullscreen_on_monitor(target)
    else:
        win.fullscreen()
    win.present(); anim.grab_focus()
# `--id NAME`: a second one beside the first (GTK otherwise hands a second start to the first).
import sys as _sys
_id = "dev.remoteman.spike.animate" + ("." + _sys.argv[_sys.argv.index("--id") + 1] if "--id" in _sys.argv else "")
app = Gtk.Application(application_id=_id)
app.connect("activate", on_activate)
app.run([])
