# Contract requests from vsa-macos

## `PostTarget` could derive `Hash`

`vsa_types::event::PostTarget` derives `Clone, Copy, Debug, PartialEq, Eq` but
not `Hash`. The CGEvent backend keeps the last pointer position per target
and would key a map by it. Worked around locally with an `Option<i32>` key
(`None` = HID). Low priority.

## Keyboard layout table and the main thread (no contract change, wiring note)

The Text Input Sources API that maps characters to key codes must run on the
main thread on recent macOS. `vsa-macos` builds the table through the main
dispatch queue and caches it. When the main thread never services its queue
(the CLI without `--overlay`, where tokio owns the main thread), the backend
waits 1.5 s once and then falls back to a degraded table (plain layer only).
Calling `vsa_macos::warm_keyboard_layout()` on the main thread at startup,
before the runtime starts, avoids that. This is for `vsa-cli` to wire up.
