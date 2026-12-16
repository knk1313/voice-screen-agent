# Phase 2: menu bar app, autonomy, speed, precision

What changed in the goal: the owner ran phase 1 on a real Mac (build, capture,
kill switch, live typing and clicking in TextEdit all worked with Claude Haiku)
and now wants a tool that feels like a product: click a menu bar icon, type an
instruction, watch it act briskly, press Esc to stop. Confirmations got in the
way; the agent should act autonomously by default. Benchmark task: "put this
event into Google Calendar" (open Chrome, go to Calendar, create the event with
title, date and time), and harder multi-step tasks after that.

## Decisions

1. **Autonomy is a setting, default `auto`.** `Autonomy::Auto`: no confirmation
   prompts, no per-command risk calls to the decider, no "judge again on a fresh
   frame", no "screen changed since the verdict" recheck. What stays in Auto:
   the hard deny rules (dangerous shell text), never typing into the terminal or
   app that hosts the agent, the kill switch, stop/interrupt handling, releasing
   held input on every exit. `Autonomy::Ask` keeps today's behaviour exactly.
   The CLI gets `--autonomy auto|ask` (default `auto`); `--no-confirm` goes away.
2. **Speed.** In Auto a command is dispatched the moment its line is parsed.
   Done verification runs once, when the model says `done` (no early-done
   overlap call per turn in Auto unless it is free). Settle waits stay but end
   early as they do today. Keep per-command timing.
3. **Longer tasks.** Defaults: 30 turns, 300 s, 12 commands per turn;
   `--max-turns`, `--max-seconds` on the CLI and in the app settings.
4. **Precision for a small model: elements in Drive mode.** The frontmost
   app's accessibility table is attached every turn in Drive mode too (today
   only Background has it). `click #N` / `press #N` in Drive mode clicks the
   element's centre with the real pointer (AXPress first when it is a plain
   pressable control and nothing is held; pointer click otherwise);
   `type #N "text"` clicks the field then types. The prompt tells the model to
   prefer `#N` when the target is in the table and pixels otherwise. Browser
   content must be in the table (Chrome/Safari web areas: links, buttons,
   text fields, with names), capped and ordered so the useful ones survive the
   150-element cap (visible, enabled, named, inside the front window; web
   content before toolbar chrome when a web area has focus).
5. **URLs.** `open "https://..."` opens a URL in the default browser (http and
   https only, length-capped, no control characters). The prompt says: when a
   web app has a direct URL for the action, prefer it (and gives Google
   Calendar's event-creation URL form as an example), otherwise drive the UI.
6. **A menu bar app** (`crates/app`, binary `vsa-menubar`, bundled as
   `VoiceScreenAgent.app` by `scripts/bundle-app.sh`). Status item icon; click
   opens a small panel with one text field; Return starts; a compact status
   line shows what the agent is doing; Esc (once, while a task runs) or a Stop
   button stops it. Settings: API key (stored in the macOS Keychain, never in a
   file), model spec (default `anthropic:claude-haiku-5-5`), autonomy, limits.
   The app runs the agent in-process through `vsa-runtime`. Permissions attach
   to the app bundle, so the "terminal is in front" problem disappears: when a
   task starts the panel closes and the previously frontmost app gets focus
   back before the first frame is taken.
7. **`vsa-runtime`** (new library crate): the session wiring that lives in
   `crates/cli` today (capture, input tap, gate, sink, brain, presenters,
   logs) moves here so the CLI and the app share it. Each task gets a fresh
   stop flag; the runtime can run many tasks in one process.
8. **Single Esc stops** when the caller asks for it (`StopKey::Esc` for the
   app; the CLI keeps Esc twice by default, `--stop-key esc|esc-twice`).
9. Small fixes: the timing table aligns with CJK text (display width), the
   unused workspace `regex` entry goes, `.gitignore` covers `.env*`.

Nothing here weakens `Autonomy::Ask`; its tests stay green.
