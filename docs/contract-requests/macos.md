# Contract requests from vsa-macos

## `PostTarget` could derive `Hash` (resolved)

Granted in vsa-types. The CGEvent backend now keys its last-pointer map by
`PostTarget` directly; the local `Option<i32>` workaround is gone (round 1,
A-L5).

## Keyboard layout table and the main thread (resolved)

The Text Input Sources API must run on the main thread. `vsa-macos` now
provides `run_main_queue(until)`, which the CLI runs on the main thread
whenever the overlay loop does not (the async work always runs on a worker,
A-M10 / X-M6). The table is rebuilt there on layout-switch notifications;
without a serviced main thread, typing a character key fails with a clear
error after a short wait instead of using a degraded table (the CGEvent
fallback was removed, X-L6). `warm_keyboard_layout()` at startup is still
useful and harmless.
