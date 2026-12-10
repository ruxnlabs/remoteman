// The Mac host's window (crates/remoteman-host-mac/src/lib.rs), for the Swift host app.
#pragma once
#include <stdbool.h>

// Runs the app until it quits; `launched(context)` once it has started.
void rm_host_window_run(void (*launched)(void *context), void *context);
// How the window reads the host (JSON, from strdup; the window frees it) and tells it what the
// owner did (JSON; handle it after the call returns).
void rm_host_window_connect(char *(*snapshot)(void), void (*act)(const char *what));
// Opens the window or brings it forward, at "sharing", "devices" or "about" (NULL: as it was).
void rm_host_window_show(const char *page);
// The host changed: the window is drawn again.
void rm_host_window_changed(void);
// What the menu-bar menu's first lines say, as the window's status row says it: JSON
// {"title": "...", "lines": ["..."]}. Free it with rm_string_free.
char *rm_host_window_status(void);
// Whether the window is open.
bool rm_host_window_open(void);
