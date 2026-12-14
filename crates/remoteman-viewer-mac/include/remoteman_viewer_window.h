// The Mac viewer's GPUI window (crates/remoteman-viewer-mac/src/lib.rs), for the Swift viewer app.
#pragma once
#include <stdbool.h>

// Runs the GPUI application until it quits.
// - `width`, `height`: initial window size in points (e.g. 1180x760, or 1376x1032 when automated).
// - `launched(context)`: called once the GPUI app has started, before the window opens.
// - `on_shown(ns_view)`: called on the main thread with GPUI's NSView* once the window is created.
// - `snapshot()`: returns the viewer's full JSON state as a strdup'd UTF-8 C string (freed by Rust).
// - `act(json)`: receives a UTF-8 JSON command from the UI; handle asynchronously on the main queue.
// - `on_close()`: called when the main window is closing; returns the desired process exit code.
void rm_viewer_window_run(
    float width,
    float height,
    void (*launched)(void *context),
    void *context,
    void (*on_shown)(void *ns_view),
    char *(*snapshot)(void),
    void (*act)(const char *json),
    int (*on_close)(void));

// The viewer's state changed: redraw on the next tick. Safe to call from any thread.
void rm_viewer_window_changed(void);

// Updates whether the pointer is near the top edge / floating session pill. Main thread only.
void rm_viewer_window_set_hover(bool near);

// Queries the current session overlay state for AppKit hitTest: and resetCursorRects.
// Main thread only.
// - `session`: true while a live streaming video session is displayed under GPUI.
// - `captures_all`: true while a GPUI menu, dialog, waiting screen, or report captures all clicks.
// - `pill_x/y/w/h`: window-local top-left-origin rect of the interactive pill (w <= 0 if hidden).
void rm_viewer_window_overlay_state(
    bool *session,
    bool *captures_all,
    double *pill_x,
    double *pill_y,
    double *pill_w,
    double *pill_h);

// True while GPUI draws any visible overlay (pill, figures, menu, dialog, toast, or banner).
// When false during a live session, hiding GPUI's view lets the video CAMetalLayer scan out
// directly to the display without WindowServer compositing. Main thread only.
bool rm_viewer_window_overlay_visible(void);

// Quits the GPUI application cleanly. Main thread only.
void rm_viewer_window_quit(void);
