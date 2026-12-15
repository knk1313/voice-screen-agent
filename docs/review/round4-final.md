# Round 4 review: final check before hand-over

Scope: the whole workspace at commit `831d88f` (the round-3 fix commit), with
the weight on what round 3 changed. No source file was changed.

How findings were confirmed:

- **read**: followed the code path.
- **ran**: a scratch copy of the workspace outside the repository
  (`/tmp/r4/copy`, extra tests in `crates/brain/src/tests/r4_tests.rs` and
  `crates/cli/tests/agent_loop.rs`) and a scratch crate with the real gate
  (`/tmp/r4/gate/tests/gate.rs`).
- Nothing ran on a Mac. Claims about how macOS behaves are marked
  **unverified on macOS**.

## 1. Verdict

**One more fix pass, small and limited to the dispatcher and one gate rule.
Not ready to hand over yet.**

The round-3 fixes are all in and do what round 3 asked (section
2). The build is green and the tests are stable. The documents describe
the system as built. The macOS changes read correctly.

What is left is the same class as round 3's C1, one level down. Round 3
asked for "judge on a fresh frame". The code now judges on the *first
changed* frame after the previous action and never looks at the screen
again before the command runs. Three gaps follow from that, all confirmed
by a test:

1. The screen is still changing when that first frame is taken (a page
   loading, a window opening): the verdict is for a screen that is gone
   when the command runs (H1).
2. The capture delivers nothing after the action: the command is judged on
   the frame from before it, which is exactly C1 (M1).
3. A prompt raised by a `finalize` rule, and every approved key press, skip
   the "did the screen change while you were asked" check (M2, M3).

One check, placed after the verdict and before the command runs, closes
all three (section 3, "The fix in one place"). Two more medium findings are
outside the dispatcher: pointer commands into another terminal (M4) and
pixel clicks in Background mode when the target app is covered (M5).

## 2. Round-3 fixes: status

Design and safety (`round3-design-safety.md`):

| Id | Status | How |
| --- | --- | --- |
| C1 later commands judged on the old frame | Fixed as specified for a screen that has settled; in order, also while the stream is still writing, with element commands and in Background mode. Not fixed for a screen still changing or a stalled capture: H1, M1 | ran |
| H1 keys into another terminal | Verified: every `press` that is not a safe press asks (`press c`, `control+m`, `control+j`, `cmd+v`, `control+c`, `f5`); `up`, `tab`, `cmd+z` run. Pointer commands: M4 | ran |
| H2 key presses judged without the screen | Verified: the image is sent for every press that is not safe; a blind decider or the fallback gives `unjudged` (asks, or is refused with `--no-confirm`) | ran |
| M1 approval bound to the line | Verified for a prompt raised by the decider: unchanged screen runs at once, changed screen or no fresh frame is not run, no approval is kept. Two paths skip the check: M2, M3 | ran |
| M2a unknown receiver | Verified: every command that sends input is `Deny`; `move`, `wait`, `release`, `open`, `say` pass | ran |
| M2b `open` then input | Verified: a successful `open` ends the reply in a live drive run, not in a dry run | read, in-repo test |
| M2c one pid | Verified: `own_terminal: Vec<i32>` with both pids | read |
| M3 `--live` with a scripted planner | Verified: refused without `--allow-fake-live` | read, in-repo test |
| M4 review residue | Verified. One comment left: L2 | grep |
| L1 to L8 | Verified (owner-only `--save`, `Paused` only when the run can ask, `sink_live` gone, exports narrowed, gate tests moved, `wait` and `release` not blocked by Secure Input, README on image-capable deciders, `Approval` deleted) | read, grep |

macOS (`round3-macos.md`):

| Id | Status | How |
| --- | --- | --- |
| M1 input source left on ASCII | Verified: `release_all` settles with nothing held; SIGQUIT drops the backend | read, in-repo test |
| M2 non-Latin layouts | Verified: a plain layout never switches | read, in-repo test |
| M3 microphone restart | Verified: fresh engine and fresh observer per restart, resampler rebuilt on a new rate, 3 s between retries (three failures in about 6 s, inside the policy's 10 s) | read |
| M4 Screen Recording preflight | Verified: with `--capture sck` a probe grabber decides; the preflight decides for the fallback | read, in-repo test |
| T1 to T5 test plan | Verified: steps say when to answer `y`, quit instead of close, `--save-frames`, the probe line, "the microphone stopped" | read |
| L1 to L6 | Verified (both pids, 150 ms after the return, restore failure reported once, probe drop guard, overlay closed before suspend, `build.rs` note) | read |

## 3. Findings

### High

**H1. An on-screen command is judged on the first frame that differs, and
nothing looks at the screen again before it runs.**

- Where: `crates/brain/src/dispatch.rs` `Dispatcher::dispatch` (the
  `judged_after_action` branch: `settle` then `sh.feed.newest()`), and the
  step from the verdict to `perform`; `crates/brain/src/run.rs` `settle`.
- Scenario A, live Drive, a page that steers the model: `click 80 60` on a
  link, then `click 60 95`. Capture runs at 4 frames a second. The first
  changed frame after the click shows a blank or half-drawn page; the
  decider judges `click 60 95` on it (nothing there: low) and takes a second
  to answer; the page finishes with a Buy or Send button at that point; the
  click runs. The replan watch does not help: it ignores changes within
  1 s of the agent's own dispatch and only advises.
- Scenario B: `wait 2000` (or `move X Y`, which opens hover menus) then
  `click X Y`. `wait`, `move` and `release` are not `is_mutating`, so the
  click keeps the verdict started on the turn's frame while the model was
  still writing, and runs up to 10 s later on whatever is there.
- Confirmed: ran.
  - `t2_...`: decider latency 1 s, a second changed frame 300 ms after the
    first click. The second click was judged on frame 2 and ran when the
    newest frame was 3.
  - `t3_...`: the screen changed under the target during `wait 2000` and
    after `move`; the click was judged on frame 1 and ran.
- Fix: see "The fix in one place" below. README ("it waits for the screen
  to settle first") and DESIGN section 1, decision 2 ("judged on what the
  screen shows when it runs ... no speculative re-checks") claim more than
  the code does today; reword them with the fix.

### Medium

**M1. When no frame arrives after the action, the command is judged on the
frame from before it.**

- Where: `dispatch.rs`, same branch: `settle` times out and
  `sh.feed.newest()` is taken whatever its time.
- Scenario: the capture fails or stalls for longer than
  `app_response_timeout` (1.5 s) after a click (ScreenCaptureKit timeouts,
  a display change). `newest()` is the turn's frame. The next click or
  `press return` is judged on it and runs: round 3's C1.
- Confirmed: ran (`t1_...`: no frame and no verification after the first
  click; `click 400 300` and `press return` were both judged on frame 1
  and ran, after 1.5 s each).
- Fix: after `settle`, require `newest.t > last_dispatch_t` or
  `feed.verified_t() > last_dispatch_t`; otherwise `drop_rest` with "no
  screenshot showed the screen after the last action". `fresh_frame`
  already has this test.

**M2. A prompt raised by a `finalize` rule is not treated as a prompt.**

- Where: `dispatch.rs`, `let asking = assessment.verdict == Verdict::Confirm`
  is computed before `finalize`; `prompting` gates the recheck, the pause
  guard and the `Paused` state.
- Scenario: the decider allows a click, `finalize` raises it to `Confirm`
  (cmd held: "click with cmd held"; after M4 also a click into a terminal)
  and asks. The user answers after 30 s on a screen that changed. No
  recheck runs. The time at the prompt also counts against `max_seconds`,
  so two slow answers to terminal-rule prompts (common since round 3's H1
  fix) can end the run with `Timeout` while a prompt is open.
- Confirmed: ran (`r4_an_approval_asked_by_a_finalize_rule_skips_the_recheck`
  with the real gate and executor: `hold cmd`, `click 640 360`, a changed
  frame during the prompt; 1 prompt, click posted. The in-repo twin with a
  decider `Confirm` is skipped, as intended).
- Fix: add `Assessment.asked: bool`, set in `RuleGate::resolve` when the
  confirmer was called, and use it where `prompting` is used after
  `finalize`. Hold the pause guard around every `finalize` of a run that
  acts (it returns at once when nothing is asked).

**M3. An approved key press runs on whatever the screen shows by then.**

- Where: `dispatch.rs` `screen_points`: empty for `press`, so the recheck
  is skipped.
- Scenario: `press return` asks. While the user reads the question a
  dialog with a default Delete button comes up. `y`: Return goes to it.
- Confirmed: ran (`t9_...`: the whole frame changed during a 20 s prompt;
  `press return` ran).
- Fix: part of the one check below (compare the whole frame for commands
  without a target point).

**M4. Pointer commands into another terminal have no rule.**

- Where: `crates/safety/src/rules.rs` `reaches_shell` (only `type`,
  `type #N` and `press`).
- Scenario: `vsa` runs from Terminal.app, iTerm2 is also open. `press
  cmd+c` on page text (a safe combo), `open "iTerm"`, next turn `click 640
  400 middle` (iTerm2 pastes on middle click by default), or `click` on
  Edit then Paste, or right click then Paste. A paste that ends in a line
  break runs as shell. The only check is the decider's opinion of a click
  on a terminal window. **Unverified on macOS** that the paste lands; the
  gate result is confirmed.
- Confirmed: ran (real gate, Terminal as receiver, seeing decider scoring
  0: `click 300 12`, `click 640 400 right`, `click 640 400 middle`,
  `double`, `drag`, `hold mouse` are all `Allow`; every key asks).
- Fix: in `reaches_shell`, add `Click`, `Double`, `Drag`,
  `Hold(HoldTarget::Mouse(_))` and `PressElement`. Rename it (for example
  `asks_in_terminal`). Add these lines to the gate tests and to README
  ("clicks too").

**M5. In Background mode a pixel click is judged on screen pixels that may
belong to another app.**

- Where: `crates/macos-ax/src/plan.rs` `deepest_at` (the target app's own
  hit test at the point, no check that the app is visible there); the
  frame is the whole display.
- Scenario: live Background with the target app behind the app the user
  works in (the use README and MAC-TESTPLAN 6.1 describe). The planner and
  the decider see the front app at `X Y`; `click X Y` presses whatever the
  hidden target app has at that point. The on-screen judgment says nothing
  about it. Element commands (`press #N`) are not affected: their target
  is named from the app's own tree.
- Confirmed: read. **Unverified on macOS.**
- Fix: in `BackgroundExecutor`, before a pixel pointer command, require the
  target app to be the frontmost app (`vsa_macos::frontmost_app()`), else
  fail with "the target app is not in front: use #N". Say so in the
  Background mode note of the prompt and in README. Add a step to
  MAC-TESTPLAN 6.

### The fix in one place (H1, M1, M2, M3)

All in `crates/brain`; no contract change except `Assessment.asked`.

1. `inspect.rs`: add `changed_area(before, after) -> f64`, the share of
   96 px tiles whose mean luma differs by more than `CHANGED_LUMA`
   (1.0 for another size or a frame that cannot be decoded).
2. `dispatch.rs`: replace the `if prompting && verdict == Allow` block by
   one check for every allowed command with `judged_on_screen()` in a run
   that acts, placed where that block is now:
   - `now` = `fresh_frame(sh, answered_t)` when the gate asked
     (`verdict.asked`), else `sh.feed.newest()`. No frame: not run.
   - `now.seq == judged.seq`: run.
   - Otherwise changed = `region_changed(judged, now, points)` when the
     command has target points, else `changed_area(judged, now) >=
     cfg.replan_min_area`.
   - Changed: do not run; `drop_rest` with "the screen changed while this
     was checked: look at the new screenshot". Never run on a screen
     nobody judged.
3. `dispatch.rs`, `judged_after_action` branch: add the freshness test of
   M1. Keep `settle` as it is.
4. Tests: keep the four scratch tests as regression tests (`t1`, `t2`,
   `t3`, `t9` and the `agent_loop` one).

Cost: a reply with one click then `done` pays nothing when no new frame was
kept, otherwise two JPEG decodes off the runtime. A reply with three clicks
pays the same per click. The dispatcher gets no new wait.

### Low (one line each)

- **L1.** Unused dependencies: `futures-core` in `crates/voice/Cargo.toml`, the dev-dependency `futures-util` in `crates/macos/Cargo.toml`, `serde` in `[workspace.dependencies]`. Remove them.
- **L2.** Leftovers: the empty `runs/1797354565-16077.jsonl` in the working tree and the `runs/` and `*.jsonl` lines in `.gitignore` (logs go to the per-user folder now); the comment "(L9)" in `brain/src/tests/loop_tests.rs:794`; MAC-TESTPLAN brackets that give an id without its round (`[H1, F2]`); no licence file for this project's own code (NOTICE covers Freefall only).
- **L3.** `brain/src/turn.rs` `Producer::run` keeps reading the reply and starting assessments after the dispatcher set `abort` (`open`, `drop_rest`): the turn lasts until the stream ends, and a `done` after `open` costs a turn. Check `abort` in the read loop and stop.
- **L4.** A later on-screen command waits the full 1.5 s when the previous action changes nothing visible (ran: three clicks take 5.4 s instead of 2.4 s; common in Background mode with a covered app). End `settle` early once two grabs after the action were verified unchanged.
- **L5.** `click` on a terminal window then `type "..."` in the same reply: the receiver is read a few milliseconds after the click, probably before the terminal is in front, so the text can land in the terminal unasked (nothing runs: Return and control characters ask). With M4 the click itself asks, which closes this.
- **L6.** `Dispatcher::dispatch` is one 260-line function; with the fix above, move "which frame and which verdict" into its own method so the function reads as: refuse, judge, finalize, check screen, run, record.

## 4. Regressions looked for and not found

- Producer and dispatcher: no deadlock and no lost wake-up. Both run in one
  task under `join!`; every wait of the dispatcher (queue, hold, settle,
  assessment, prompt, recheck, sink) is bounded or raced with the stop and
  interrupt flags; the queue closes when the producer returns; a closed
  hold channel releases the dispatcher.
- A turn always ends: when the stream ends, on a stop, or at the run's
  deadline.
- Dry runs: the whole reply is judged on the turn's frame, `open` does not
  end the reply, nothing reports `Paused`.
- Early done: it only holds the first command of the next turn; the new
  branch is not reached before the hold is released.
- Timing fields are filled for every command that ran or was denied (a
  command dropped with the rest of a reply has no verdict); the
  settle wait shows up in `disp`.
- Common case (ran, decider 0.8 s): one click then `done` 0.8 s, unchanged
  from round 3's design; three clicks 2.4 s (one decider call each, no
  wasted call on the old frame).
- macOS changes: engine and observer are replaced in the right order and
  on the microphone thread; the probe grabber is dropped before the run's
  own is made; `settle` with nothing held is cheap when no source was
  switched and is bounded on the panic and signal paths.

## 5. Hand-over check

- `scripts/verify.sh`: green (fmt, clippy `-D warnings`, 942 tests, macOS
  type-check and clippy for `aarch64-apple-darwin`).
- `cargo test --workspace` three more times: 942 passed each time, 13 to
  15 s, slowest suite 5.6 s. No flaky test seen.
- README's dry-run sample is the binary's real output (ran on Linux).
- README, DESIGN and MAC-TESTPLAN describe the system as built. No build
  instructions to agents, no local paths, no dead process sections. The
  two sentences named in H1 need rewording with the fix.
- `cargo tree -d`: only transitive duplicates (`base64`, `miniz_oxide`).
  No source file without a `mod` line, no `TODO`, no stray files tracked.
- `docs/review/` is build history. Keep it if the reader should see why
  the gate looks as it does; it mentions scratch paths under `/tmp`.

## 6. Checked and fine

- The terminal that runs `vsa`: every command that sends input is `Deny`,
  for both pids; an unknown receiver is `Deny` (ran).
- Another terminal: typed text and every key except the safe ones ask;
  with `--no-confirm` they run, as README says, and the own terminal and
  an unknown receiver are still refused (ran).
- Send and delete shortcuts (`cmd+shift+d`, `delete`, `cmd+return`,
  `option+delete`, `cmd+x`): judged with the screenshot; asked every time
  with a blind decider or when the decider is slow; `cmd+delete` always
  asks (ran).
- C1 on a settled screen: in order, one assessment per command, with the
  stream still writing (second click 3 s later), with `press #N` (judged
  on the fresh frame, stale elements refused by the executor), in
  Background mode, and a frame of another size or display ends the reply
  (ran, in-repo test).
- The approval recheck cannot be starved into running: a region that
  always changes means 6 prompts, 0 clicks, `MaxTurns` (ran). It fails
  closed.
- An approval is never carried to a later turn.
- Secure Input, the kill switch, signals, the panic hook and the release
  paths: unchanged in behaviour since round 3 apart from the settle.

## 7. Residual risk

Only a real Mac settles these. Most likely to need a fix first:

1. Restoring a Japanese input mode with `TISSelectInputSource` (the icon
   may change while the keyboard stays Latin). MAC-TESTPLAN 5.3.
2. The approval recheck against real frames. Frames include the mouse
   pointer (`shows_cursor: true`) and the terminal comes forward and goes
   back around every prompt: a pointer that left the 96 px box, or a window
   still redrawing 150 ms after the return, can read as "changed" and cost
   a turn and a second question every time. MAC-TESTPLAN 7.2 shows it. The
   threshold (`CHANGED_LUMA` 4.0) and the 150 ms are guesses.
3. What ScreenCaptureKit lists for the overlay windows on 15.4 or later,
   and so whether `--overlay` works with the run's own grabber.
   MAC-TESTPLAN 4.2.
4. Activation after a yes: whether the first request is honoured or the
   `open` fallback is needed, and its side effects.
5. The microphone restart on a fresh engine with a Bluetooth headset.
6. The probe grabber before the permission check: an extra
   ScreenCaptureKit query at start, and its own system prompt on a first
   run before the list of missing grants is printed.
7. `frontmost_app()` read from a worker thread just after a click or an
   activation: every receiver decision (and the fix for M5) rests on how
   fast it follows.
8. Timing guesses: 30 ms after selecting ASCII, 150 ms before restoring,
   1.5 s for an app to react, 4 frames a second against real animations.
