# Round 2 review: design and safety

Scope: `crates/{types,grammar,act,safety,capture,models,voice,brain,cli}` at commit `8c736df`, plus the platform-free logic of `macos-ax/src/exec.rs` and `plan.rs` (routing only). The FFI internals of `macos`, `macos-ax` and `overlay` belong to the other reviewer. No source file was changed.

How findings were confirmed:

- **read**: followed the code path.
- **ran**: a scratch crate outside the repo (`/tmp/vsa-r2/tests/{gate,brain,rules}.rs`, path dependencies on the workspace crates) or the built `vsa` binary on Linux.
- Nothing ran on a Mac. Claims about how macOS delivers a posted event are marked **unverified on macOS**.

`cargo test --workspace` passes (827 tests, about 10 s). Every command line in the README parses and behaves as described on Linux (see section 5).

## 1. Summary

The library-side fixes are solid: stop and interrupt latency, release on stop, `Confirm` never running live, the truncated tail, the held-modifier rules for `press` and `type`, the parser tightening and the one session plan all hold up under test. The confirmation path is not finished. Three of the four top findings are in it, and the fourth is the "local decider" workaround:

1. Background live runs target the terminal that runs `vsa` by default (F1).
2. In live drive mode a confirmed command never runs, or runs into the terminal (F2).
3. The terminal-in-front check exists only at start and after an approval; `press cmd+tab` is unchecked and brings the terminal back (F3).
4. The blind-decider protection depends on the decider spec being spelled exactly `local` (F4).

## 2. Round-1 findings: status

"Fixed" means the code path was read and, where marked, a test was run. Details for "partly" and "not fixed" are in section 3.

### round1-safety.md

| Id | Status | How |
| --- | --- | --- |
| C1 agent answers its own prompt | **Partly.** Flush, shared reader, prompt guard and tty check are in. Still open: F1, F2, F3 | read, ran |
| C2 `hold` and held modifiers | Fixed for `hold KEY` (parser and gate) and for `press`/`type` with cmd, control or option held. Residue: F8, F9 | ran |
| H1 command runs after stop or interrupt | Verified fixed | read, ran |
| H2 held keys stay down after stop | Verified fixed (stop during a pending prompt released cmd in 2 ms) | ran |
| H3 exit with keys down | Verified fixed for Ctrl-C, SIGTERM, SIGHUP, panic (`panic = "abort"` is gone). Residue: F13 | read |
| H4 kill switch only checked at start | **Partly.** A dead tap stops the run. Secure Input only prints a line: F5 | read |
| H5 `space`, `tab`, `escape`, `cmd+a` | Verified fixed (`space` and `cmd+a` are risk-checked; `tab`/`escape` stay unchecked by documented choice) | ran |
| H6 slow or failing decider fails open | Fixed for the failure path. The "only a local decider" path is a workaround with a hole: F4 | ran |
| M1 `Confirm` executed live | Verified fixed | read |
| M2 truncated tail runs | Verified fixed for `max_tokens` / `length`. Residue: F14 | ran |
| M3 lenient lines | Verified fixed (all listed lines reject or parse as written) | ran |
| M4 control characters in `type` | Verified fixed (parser rejects, gate asks on tab) | ran |
| M5 dangerous shell text | Improved, still a list. The structural terminal rule was not done: F10 and decision L5 | ran |
| M6 benign text hard-denied | Verified fixed (mentions ask instead of deny) | ran |
| M7 escape sequences reach the terminal | Verified fixed for the terminal. Parser part open: decision L1 | ran |
| M8 stale screenshot | **Partly.** Only when capture reports an error: F6 | ran |
| M9 piped stdin | Verified fixed | ran |
| M10 `--frames` with `--live` | Verified fixed | ran |
| M11 stopped run reported as done | Verified fixed | read |
| M12 held button forgotten | Verified fixed (plan refuses, tracker compares the button) | read |
| M13 agent hears itself | Verified fixed | read |
| M14 interrupt does not cancel the running command | Verified fixed | read |
| M15 prompt details | (a) (b) (c) fixed. (d) regressed into F2 | read, ran |

### round1-architecture.md

| Id | Status | How |
| --- | --- | --- |
| H1 brain runs `Confirm` | Verified fixed | read |
| H2 capture cost | Verified fixed (`grab_into`, reused buffers, idle rate, heartbeat reuses the JPEG) | read |
| H3 overlay wake-ups | Not checked here (overlay reviewer) | - |
| H4 agent logic in the CLI | Verified fixed (voice routing and instant commands are in `vsa-brain`). Small residue: `MuteTail` in `cli/presenters.rs` | read |
| M1 terminal output parsed from log events | Verified fixed | read |
| M2 instant commands as strings | Verified fixed | read |
| M3 vendor names in the CLI | Verified fixed (only in tests and help text) | read |
| M4 one string per planner | Verified fixed | ran |
| M5 typed `ExecError` | Verified fixed. Residue: F19 | read |
| M6 polled flags | Verified fixed. Remaining polls: F21 | read |
| M7 dry run meanings | Verified fixed | read, ran |
| M8 canonical lines | Verified fixed | read |
| M9 table read twice | Verified fixed. Side effect: decision L9 | read |
| M10 two threading models | Verified fixed | read |
| M11 HTTP client, screenshot per risk check | Verified fixed | read |
| M12 final transcription stalls audio | Verified fixed | read |
| M13 public surface | Mostly fixed. Leftovers: F18 | read |

## 3. Findings

### Critical

**F1. Background live mode targets the terminal that runs `vsa` unless `--target-app` is given.**
- Where: `crates/cli/src/wiring.rs:345` `target_app` (`None => vsa_macos::frontmost_app()`), `crates/cli/src/run.rs:446` (`start_live` returns before the focus check when the mode is not Drive), `run.rs:337` (`refocus` only for Drive).
- Scenario: `vsa run --mode background --live --text "..."` (the README's documented default). The target is resolved while the user is typing in the terminal, so the target pid is the terminal. Every `type` and `press return` goes into the tty: into the shell after exit, and into `vsa`'s own stdin while it runs. A `y` + Return posted just before a prompt can be its answer (see F3 for the timing). Events posted to a pid probably never pass the session tap, so `PromptGuard::agent_typed` stays false (unverified on macOS).
- Confirmed: read. `frontmost_app` only skips `vsa`'s own pid (`macos/src/imp/apps.rs:158`).
- Fix: in `run_inner`, after `target_app`, refuse a live background run whose target is the host terminal (same test as drive; see L5 for a test that does not depend on `TERM_PROGRAM`). Without `--target-app`, take the frontmost app after the same 3 s countdown as drive, not at process start.

### High

**F2. Live drive: a confirmed command is dropped, or goes into the terminal.**
- Where: `crates/cli/src/confirm.rs:187` (`drop(guard)` before `wait_for_other_app`), `:162` (`Focus::Unknown` returns true at once), `crates/brain/src/dispatch.rs` (finalize raced against `halted`, then `if sh.halted() { skip }`).
- Scenario A (known terminal): the user answers `y`, the confirmer prints "switch back to the app within 10 s". The user's cmd+tab or click is seen by the arbiter after the guard is gone, sets the interrupt flag, and the brain skips the command it just got approval for. The model proposes it again next turn and the loop repeats.
- Scenario B (`TERM_PROGRAM` unknown: tmux, kitty, Alacritty, ssh): the wait returns at once and the approved command is posted while the terminal still has focus. An approved multi-line `type` runs as shell lines (round-1 C1, second effect).
- Confirmed: ran (`brain.rs::confirmed_command_is_dropped_when_the_user_switches_back`: two approvals, zero events posted; with a plain yes 3 events).
- Fix: decision L6 (re-activate the previous app by pid and keep the guard open until it is in front). Treat "cannot tell" as "terminal in front", never as clear.

**F3. The terminal-in-front rule is checked at start and after an approval only; `press cmd+tab` brings the terminal back unchecked.**
- Where: `crates/safety/src/rules.rs` `SAFE_COMBOS` (`cmd+tab` skips the risk check), `crates/cli/src/run.rs:457` (the only start check), `crates/cli/src/term.rs` `StdinLines::ask` (flush, drain, print, read).
- Scenario: the user starts from the terminal and switches to the app, so the terminal is the previous app. The planner writes `press cmd+tab` (no check, ran), then `type "y"`, `press return`, then a risky command. Commands run strictly in order, but key delivery is not synchronous: the prompt's `tcflush` runs microseconds after the Return was posted, the keystroke reaches the tty some milliseconds later and is read as the answer. Agent keys seen by the tap before `open_prompt` do not count as "typed while asking". With Secure Keyboard Entry on in the terminal, the tap sees no keys at all, so that guard is blind exactly when the terminal is in front (unverified on macOS).
- Confirmed: read; gate verdicts ran (`["press cmd+tab", "type \"y\"", "press return"]` all allowed).
- Fix: (1) decision L5: the gate refuses commands whose input would land in the host terminal, at every dispatch. (2) In `ask`: after printing, wait 300 ms, flush and drain again, and only then accept a line. No person answers faster, and it needs no tap. (3) Take `cmd+tab` and `cmd+shift+tab` out of `SAFE_COMBOS`.

**F4. The blind-decider protection depends on a string comparison.**
- Where: `crates/cli/src/wiring.rs:242` and `run.rs:215` (`decider_spec == LOCAL_DECIDER`); `crates/models/src/spec.rs` `split_spec` trims and lowercases.
- Scenario: `--decider LOCAL`, `--decider " local"`, `--decider local:x` all build `LocalDecider`, do not equal `"local"`, and so a live run gets the keyword heuristic as primary: `click 640 360`, `press return`, `press cmd+return`, `double` score 0.00 and run unprompted, with no warning. `--decider fake` (a test double that scores everything 0) is also accepted live.
- Confirmed: ran (`gate.rs::local_primary_spelled_differently`; `vsa run --decider LOCAL ...` is accepted and prints `decider LOCAL`).
- Fix: decision L3 (`Decider::sees_screen`). Refuse `fake` deciders when `--live`.

**F5. Secure Input: the kill switch is blind and the agent keeps acting.**
- Where: `crates/cli/src/killswitch.rs:158` (`Health::SecureInputOn` only prints), `run.rs` `start_live` (prints).
- Scenario: a password field or a terminal with Secure Keyboard Entry gets focus mid-run. Esc twice does nothing; Ctrl-C needs the terminal in front, which in drive mode it is not. DESIGN's rule is "no kill switch, no acting", and round-1 H4 asked for it.
- Confirmed: read.
- Fix: a `BrainDeps` hook `can_act: Option<Arc<dyn Fn() -> Result<(), String> + Send + Sync>>` checked in `dispatch` right before `perform` for commands that reach the sink; on `Err` release held input, skip the command with that reason and end the turn. The CLI returns `Err("Secure Input hides keys from the kill switch")` while `secure_input_active()`.

### Medium

**F6. The stale-screen refusal needs a capture error to exist.**
- Where: `crates/brain/src/brain.rs:634` (`let error = sh.feed.last_error()?;`).
- Scenario: the grabber hangs or stops delivering without an error (the capturer already expects stuck grabs: `JOIN_WAIT`). The ring clears its error on every good grab, so there is none. The brain plans and posts on a frame of any age.
- Confirmed: ran (`brain.rs::stale_frame_without_a_capture_error`: a 60 s old frame, live, 1 event posted; with an error set it refuses).
- Fix: when live, refuse on age alone (`now - max(frame.t, verified_t) > stale_frame_limit`); use `last_error()` only for the message. A healthy capturer verifies every 250 ms, so 5 s leaves room.

**F7. `--no-confirm` turns "nobody could judge this" into Allow, and the printed warning is then false.**
- Where: `crates/safety/src/gate.rs:140` (`resolve`), `crates/cli/src/run.rs:216`.
- Scenario: `--live --no-confirm` with the local decider, or with a remote decider that is down. "risk model unavailable" and "no risk assessment available" become Allow: fail-open on the fail-closed path. `LOCAL_LIVE_WARNING` still says clicks "will ask you every time". There is no start-up line for `--no-confirm`.
- Confirmed: read.
- Fix: give `Assessment` a flag `unjudged: bool` (set for those two reasons). With `confirmations == false`, `resolve` turns an unjudged `Confirm` into `Deny` and the rest into `Allow`. Print one start-up line for `--live --no-confirm` and drop the "will ask" sentence in that case.

**F8. Held state is ignored for pointer commands: a drag built from unchecked parts, and modified clicks judged as plain clicks.**
- Where: `crates/safety/src/rules.rs:416` `held_check` (only `Press`, `Type`, `TypeElement`), `needs_risk_check` (`Move`, `Release` never checked).
- Scenario: `move 100 100`, `hold mouse left` (judged without a position), `move 1200 780`, `release mouse`: a drag-and-drop whose drop target no rule or model sees. `hold cmd` + `click`, `hold option` + `drag`: the decider is asked about a plain click (the context has no held keys).
- Confirmed: ran (`gate.rs::held_sequences`: `move` and `release mouse` allowed with no risk; `click` with cmd held allowed by a decider that was not told).
- Fix: in `held_check`: `Move` and `Scroll` while `held.button.is_some()`, and `Click`/`Double`/`Drag`/`Hold(Mouse)`/`PressElement` while cmd, control or option is held, return `Confirm` ("drag in progress: drops at X Y" / "click with cmd held").

**F9. Time at a prompt counts against the run, and a confirmed pointer command runs on the frame from before the prompt.**
- Where: `crates/brain/src/brain.rs` (`timeout_at(deadline, step_turn(..))`), `dispatch.rs` (`perform` uses `self.turn.frame`).
- Scenario: `max_seconds` is 120 and a prompt waits up to 60 s. Two slow answers end the run as `timeout`; the cut prompt prints nothing. An approved `click X Y` is posted at coordinates from a screenshot up to 60 s old, after the user moved between apps.
- Confirmed: read.
- Fix: measure the time spent in `finalize` when the verdict was `Confirm` and add it to the deadline. After an approval that took longer than `app_response_timeout`, do not run a pointer command: record `(skipped: the screen may have changed while you were asked)`, keep the approval for the same line in the next turn (one-shot, same canonical line).

**F10. The cross-`type` shell check resets on any `press`.**
- Where: `crates/safety/src/gate.rs:128` (`None if cmd.is_mutating() => typed.clear()`).
- Scenario: `type "su"`, `press right`, `type "do reboot"`: allowed. `find ~ -delete`, `git clean -fdx`, `echo ... | base64 -d | bash`, `truncate -s 0 ~/.zshrc` pass the list too.
- Confirmed: ran (`gate.rs`, `rules.rs`).
- Fix: do not extend the list further. Decision L5 gives the structural rule. Until then clear `typed` only on click, double, drag, open and element commands, not on `press`.

**F11. Decider failures are invisible.**
- Where: `crates/safety/src/gate.rs:176` (`.ok()?.ok()?` drops the error), `crates/brain/src/decide.rs` (errors go to the JSONL log only).
- Scenario: a wrong or expired key, or a model that cannot do structured output. Every on-screen command asks with "did not answer", every `done` ends `unverified ... no verdict`, and the HTTP 401 is nowhere on the terminal.
- Confirmed: read.
- Fix: `ask` returns `Result<Scored, String>`; put the (already scrubbed, cut to 120 chars) error into the reason: `risk model unavailable (structured:x: HTTP 401 ...)`. In the brain, put the last `DECISION_ERROR` text into `RunResult.error` when the run ends `Unverified` for lack of a verdict.

**F12. With the local decider every `done` is "verified".**
- Where: `crates/models/src/local.rs:131` (`_ => 0.5`), `crates/brain/src/brain.rs` (`p < done_threshold`, threshold 0.5).
- Scenario: a live run without a decider key ends `result: done`, exit 0, on a coin-flip constant. Scripts that trust exit 0 are misled.
- Confirmed: read; the dry-run demo prints `result: done` the same way.
- Fix: with L3 in place, the brain skips `step_done` when `!decider.sees_screen()` and reports `Unverified` ("no model that can see the screen") in live runs.

**F15. `DESIGN.md` states things the code no longer does.**
- 4.1: `instant::plan` returns `Result<Vec<String>, _>` (code: `Vec<ParsedCommand>`); the grammar block still shows `hold KEY` for any key and says nothing of the quote requirement for `type`/`open`/`done` or of `wait N unit`.
- 4.2: "`Sleep` events are skipped" (they stay in `events`, only the wait is skipped); the hover pause is listed under live only (it is in the plan); `with_interrupt` and `ExecError::Interrupted` are missing.
- 4.3: lists `TerminalConfirmer` (gone); "`held` is not used yet"; rule (1) says hard deny for `sudo` and friends (mentions now ask); `open_prompt`, `PromptGuard`, `confirmation_prompt`, `parse_yes`, `Takeover::for_mode` are missing; the takeover comment disagrees with the code (see L4).
- 4.4: `set_active`, `idle_fps`, `FrameRing::set_error` are missing.
- 4.5: `DEFAULT_DECIDER` is listed and unused.
- 4.7: `run_lines` (now `run_commands`, `run_instant`, `run_request`, `run_voice`, `RunSummary`); the `BrainConfig` comment misses six fields; "checked on every chunk" (the flags are awaited).
- 4.8, 4.10: `InputTap::start` (code: `start_with_lost`, `is_alive`), `OverlayApp::run -> !-like` (returns a `Result`), `run_main_queue`, `secure_input_active`, `request_accessibility` missing.
- Section 3 still tells implementers that `vsa-types` is frozen.
- `docs/contract-requests/brain.md` item 4 describes the workaround that `ElementSource::latest` replaced.
- Fix: update in the same change as the decisions in section 4; delete answered contract requests.

### Low

**F13. Exit paths that still leave input down or exit wrongly.** (read)
- `crates/cli/src/killswitch.rs`: SIGTSTP (Ctrl-Z) suspends the process with keys held; SIGQUIT kills it without a release. Add both: release, then re-raise the default action.
- `input.rs` `release_all` gives up after 200 ms when the executor holds the backend lock (a post can wait 1.5 s for the keyboard layout): the module doc's "never exits with keys down" is not strictly true. On the exit path wait up to the grace period.
- `term.rs:211` `println!()` and the `eprintln!` calls in `run.rs`, `main.rs`, `threads.rs` panic when the terminal is gone (SIGHUP) or stdout is a closed pipe; the exit code becomes 101 instead of 3. Write through `Printer`, which ignores errors.
- README: "A crash also releases them" holds for a panic only.

**F14. Only `max_tokens` and `length` count as truncation.** (read) `crates/models/src/anthropic.rs:162`, `openai_compat.rs:229`. A reply cut by `content_filter`, `model_context_window_exceeded`, `pause_turn` or `refusal` still flushes its unterminated tail. Fix: treat every stop reason other than `end_turn`, `stop_sequence`, `stop` (and a null reason) as `Truncated`.

**F16. Shift held plus a "safe" combo is never looked at.** (ran) `rules.rs:433`: `chord` only counts held cmd, control, option. `hold shift` + `press cmd+z` (redo), `cmd+c`, `cmd+f`, `cmd+l` run with no rule and no risk check. Fix: compute `chord` from held and pressed keys together, so the combined set must itself be a safe combo.

**F17. Five copies of the format-character list, two copies of held tracking.** (read) The list: `safety/src/confirm.rs`, `cli/src/term.rs`, `macos-ax/src/text.rs`, `macos/src/untrusted.rs`, `overlay/src/scene.rs`. Held tracking: `act/src/executor.rs:96` `track` and `cli/src/input.rs:31` `track` (round-1 M12 was a bug in exactly this logic). Fix: decision L2, and `impl HeldState { pub fn apply(&mut self, event: &OsEvent) }` in `vsa-types`, used by both.

**F18. Dead or over-wide API.** (read, grep)
- No caller outside its own crate: `Brain::run_commands`, `Brain::run_from_partial`, `Brain::last_scroll`, `vsa_models::DEFAULT_DECIDER`, `vsa_safety::{rule_check, needs_risk_check, EscDetector}`, `vsa_grammar::{format_command, parse_all}`. Make them `pub(crate)` or remove them.
- `SessionPlan.sink_live` always equals `acts()` and `show_targets` always equals `mode == Guide` (the test asserts both): make them methods.
- `Takeover::for_mode(mode, _live)` ignores its second argument (see L4).
- `Capturer::last_error` (sticky, for the summary) and `FrameFeed::last_error` (cleared on success) share a name with different meanings: rename the first `last_failure`.

**F19. Two spellings of the same outcome.** (read) `dispatch.rs:283` builds `ExecError::Failed("interrupted: the user took over")` while `ExecError::Interrupted` exists and the executor uses it. The status text is derived twice with different words (`dispatch.rs:307` "would ask user", `cli/src/presenters.rs:83` "would ask you"). `say` lines print twice (`say: ...` and `> say "..."`). Fix: use the variant; add `pub fn status_text(verdict: &Assessment, outcome: &ExecOutcome) -> String` to `vsa-brain` and call it from both; skip `Presenter::command` for `say`.

**F20. Modules that mix concerns or grew too large.** (read)
- `cli/src/run.rs` `run_inner` (about 230 lines: models, tap, target, prompts, log, presenters, capture, sink, gate, brain, input source, teardown). Split into `Session::build(args, source) -> Result<Session, String>` and `Session::run(self) -> u8`.
- `cli/src/confirm.rs`: the confirmer and host-terminal detection. Move detection to `focus.rs` (it shrinks with L5).
- `cli/src/presenters.rs`: terminal presenter, fan-out and the mute timing rule. Move `MuteTail` next to `MuteGate` in `vsa-voice` (`MuteGate::unmute_after(is_speaking: impl Fn() -> bool, tail)`).
- `safety/src/rules.rs` (510 lines before tests): shell-text classification and key rules. Split into `shell.rs` and `keys.rs`.
- `grammar/src/parse.rs` (953 lines, one file): split by family (`pointer.rs`, `keys.rs`, `strings.rs`, `guide.rs`).
- `brain/src/brain.rs` `run_task` (about 200 lines): extract the `done` verification into `conclude(end) -> Next { Continue, Finish }`.

**F21. Wake-ups and blocking calls with no need.** (read)
- `cli/src/presenters.rs:258`: a 50 ms tick for the whole voice session, also when nothing is muted. Wake on `mute()` (a `Notify` in `MuteGate`).
- `cli/src/confirm.rs:150`: `focus_now()` (a window-list query) every 100 ms on an async worker. Goes away with L6.
- `term.rs` `StdinLines`: unbounded channel; lines typed while no prompt is open pile up until the next one. Use a bounded channel and drop when full.

**F22. Tests that wait in real time or assert timing.** (ran with `--report-time`)
- `capture::capturer::tests::x_l9_drop_does_not_wait_forever_for_a_stuck_grab` 2.0 s, `permission_error_is_reported_once_with_the_fix` 1.0 s: `JOIN_WAIT` and the 1 s back-off are constants. Put both in `CaptureConfig` and use 50 ms in tests.
- `h2_set_active_switches_rate_and_wakes_at_once` sleeps 100 ms and 300 ms and compares grab counts: load-sensitive.
- Many tests carry review ids in their names (`s_h6_live_local_gate_asks_about_clicks`, `a_m4_...`, `x_l9_...`): the ids mean nothing once the review files are gone. Name the behaviour.
- `cli` `presenters` test asserts the exact string `"[confirm] error: interrupted, would ask you"`: an implementation detail that F19 changes.

**F23. Prompts go to stdout.** (read) `Printer::prompt`. `vsa run --live ... > out.txt` passes the tty check (stdin) and asks questions nobody sees; both time out as "no". Fix: require stdout to be a terminal for `--live`, or write prompts to `/dev/tty`.

**F24. README accuracy.** (ran)
- The sample output is not what the binary prints: the real run adds `kill switch off`, `capture:`, `task:`, `state:` and `turn` lines, prints `say` twice, and shows three events for a click. Paste the real output or say it is abridged.
- "background ... default: the frontmost" is F1.
- "clicks ... ask you every time" is false with `--no-confirm` (F7) and with other spellings of `local` (F4).
- "A crash also releases them": a panic does (F13).

## 4. Leftovers and open points: decisions

| # | Item | Decision |
| --- | --- | --- |
| L1 | Control characters in `say`/`note`/`done` | **Do.** `grammar/src/parse.rs` `string_line` and `task_line`: reject with `has_bad_control` (keeps `\n`, `\r`, `\t`) for `say`, `note`, `done`, `task add`. Every sink already cleans its own copy; this stops the raw text at the source. Format characters stay (emoji joiners must pass); sinks handle them. |
| L2 | Duplicated sanitiser list | **Do.** New `vsa_types::text`: `pub fn is_hidden_format(c: char) -> bool`, `pub fn is_hidden_or_control(c: char) -> bool`, `pub fn escape_hidden(text: &str) -> String` (the `\u{..}` form). Delete the five copies (F17). |
| L3 | "Local decider in a live run" workaround | **Replace it.** `vsa_types::decide::Decider` gets `fn sees_screen(&self) -> bool { true }`; `LocalDecider` returns false; `FakeDecider::with_sees_screen(bool)` (default true). `RuleGate::risk`: when the answer came from a decider with `!sees_screen()` (primary or fallback) and `judged_on_screen(cmd)`, the verdict is `Confirm` with "no model that can see the screen judged this". Apply it live or not, so a dry run shows what live does. Delete `NoScreenModel` and both string comparisons; the CLI prints the warning when `!decider.sees_screen()`. No `GateConfig` flag is needed. |
| L4 | `Takeover::for_mode(Drive, false)` | **Change to `Ignore`.** `match (mode, live) { (Mode::Drive, true) => Interrupt, _ => Ignore }`. A dry run posts nothing, so there is no pointer to share; today the user's own typing stalls a preview, and only when Input Monitoring happens to be granted. Esc twice still stops it. Fix the doc comment, DESIGN 4.3 and the wiring test. |
| L5 | "Terminal is frontmost" rule in the gate | **Do**, as one contract change. In `vsa-types`: `pub struct AppRef { pub pid: i32, pub name: String, pub bundle_id: Option<String> }`, `pub struct Situation<'a> { pub held: &'a HeldState, pub receiver: Option<&'a AppRef> }`, and `SafetyGate::finalize(&self, cmd: &ParsedCommand, assessment: Assessment, now: &Situation<'_>) -> Assessment`. `receiver` is the app the input would reach: the frontmost app in Drive, the target app in Background. `BrainDeps.receiver: Option<Arc<dyn Fn() -> Option<AppRef> + Send + Sync>>`, read by `dispatch` right before `finalize`. `GateConfig.own_terminal: Option<i32>`. Rules: receiver pid equals `own_terminal` -> `Deny` for every mutating command ("this would go into the terminal that runs vsa"; `--allow-terminal-focus` clears `own_terminal`); receiver is a terminal emulator (bundle-id list in `rules.rs`) -> `type`, `type #N` and any `press` with `return` ask. The CLI learns `own_terminal` without `TERM_PROGRAM`: the frontmost pid at the moment the start-up "yes" line arrives (skip when `SSH_CONNECTION` is set). `vsa_macos::AppInfo` gains `bundle_id`. Closes F1, F3 and the bulk of F10. |
| L6 | Re-activate the previous app after a confirmation | **Do.** Needs `vsa_macos::activate_app(pid: i32) -> bool`. `TtyConfirmer`: record `frontmost_app()` before the prompt; after a yes keep the `PromptGuard` open, call `activate_app`, wait up to 2 s for that pid to be frontmost, then drop the guard and return true; otherwise "could not return to <app>: not run". Remove the 10 s wait and its poll. Closes F2. |
| L7 | `Presenter` hook for "released held input" | **Do.** `fn released(&self, _events: &[OsEvent]) {}` (default no-op). `brain::util::release` calls it when `cfg.live` and the list is not empty; the terminal prints `released: cmd, left button`. |
| L8 | Default log directory | **Do** (round 1 declined; the reason to revisit: the current directory is often a git repository or an iCloud-synced Desktop or Documents folder, and the logs hold typed text). Default `~/Library/Application Support/vsa/runs` on macOS, `${XDG_STATE_HOME:-~/.local/state}/vsa/runs` elsewhere, `./runs` only when there is no home; `vsa replay` uses the same default. |
| L9 | `app_state` rarely has a table as new as the frame | **Do.** `step_turn` takes `frame = feed.newest()` and `table = read_table(..)` once and passes both to `play_turn` and `early_done` (one read, one frame, no second walk mid-turn). `verify_done` reads a fresh table after `settle` (the turn is over, no `#N` is pending). `step_done(sh, task, expected, frame: &SharedFrame, table: Option<&ElementTable>)`; replace the `frame_seq < frame.seq` test with `table.fits(frame)`. |
| L10 | `Activity` has no awaitable | **Decline.** `wait_for_idle` sleeps exactly until the user could be idle and checks once; an awaitable would add a notify per input event on the tap thread to save one wake-up per 1.5 s. |
| L11 | Over-limit `run_commands` | **Decline truncation.** Refusing the whole list is right for a caller-built batch (running the first 12 of 20 changes its meaning). The method has no caller: make it `pub(crate)` until a front end needs it (F18). |
| - | Leftover 6: context lines repeat key names for `LocalDecider` | **Decline.** With L3 the local score no longer decides on-screen commands; over-asking on "delete" in the context is the safe side. |

## 5. README command lines (ran on Linux)

| Command | Result |
| --- | --- |
| `vsa doctor`, `vsa doctor --request` | run, exit 0 |
| `vsa run --provider fake:demo --text "search for Jev" --frames a.png b.png` | runs, exit 0 (output differs from the sample, F24) |
| `vsa parse` (stdin) | runs; ESC bytes shown as `\u{1b}` |
| `vsa capture --seconds 10` | parses; "needs macOS", exit 1 |
| `vsa replay runs/` | runs, exit 0 |
| the five `--provider ...` lines | parse; stop at the missing key or at "screen capture needs macOS" |
| `--voice --stt openai:...`, `--voice --stt "command:..."` | parse; stop at the missing planner key |
| `--live` with guide, with `--frames`, without a tty, with `--mode dry-run` | refused with a clear message |

## 6. Checked and fine

- `plan_session(mode, live)`: no flag combination posts input while the header says dry run. `Hid` and a live backend exist only for `(Drive, true)`; Background passes one `live` to the AX executor and its fallback; Guide with `--live` is an error in both `validate_run` and `plan_session`.
- Background dry run: every AX action sits behind `Acting::next()`, `open` is `check_only`, the fallback uses `RecordingBackend`, results are `Via::DryRun`.
- `Confirm` in a live run is denied in `dispatch` whatever gate is wired; a gate that cannot ask never runs the command.
- Stop: every wait in the turn, the dispatcher, the confirmer and the executor is raced against the flags; held keys were released 2 ms after a stop during a pending prompt (ran).
- A stopped run always reports `Stopped` and exits 3.
- Held cmd, control or option across commands and across turns: `press` and `type` are judged as the combined shortcut (`hold cmd` + `press delete`, `type "q"`, `hold cmd` + `hold shift` + `press delete` all ask; after `release all` a plain `press delete` is plain) (ran).
- `hold` and `release` of non-modifier keys are rejected by the parser and denied by the gate (ran).
- Typed text never carries cmd, control or option flags (`type_events`).
- Text split over consecutive `type` lines is judged joined, also across `wait` (ran).
- Truncated replies: complete lines run, the cut tail does not, and the model is told (ran).
- Per-turn command limit (12) and the 16 KiB pending-line cap.
- Late answers: one reader thread, every prompt flushes the tty and drains the queue first; a line typed after a timeout cannot answer the next prompt.
- A prompt needs a terminal on stdin; end of input, timeout and stop are all "no".
- Terminal output: every untrusted value passes `shown`, and `Printer` escapes again.
- Signals and panics: stop flag first, 2 s grace, release through `SharedInput`, exit 3; `Teardown` releases on every return path of `run_inner`.
- Dependency direction still matches DESIGN section 2 (checked from every `Cargo.toml`).
- No vendor name outside `vsa-models` except tests and help text.
- No `TODO`, `todo!`, `unimplemented!` or `allow(dead_code)` in the workspace.
