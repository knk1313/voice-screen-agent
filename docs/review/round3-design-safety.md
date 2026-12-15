# Round 3 review: design and safety

Scope: `crates/{types,grammar,act,safety,capture,models,voice,brain,cli}` at commit `922ad2a`. The FFI internals of `macos`, `macos-ax` and `overlay` belong to the other reviewer. No source file was changed.

How findings were confirmed:

- **read**: followed the code path.
- **ran**: a scratch crate outside the repo (`/tmp/vsa-r3/tests/{gate,brain}.rs`, path dependencies on the workspace crates) or the built `vsa` binary on Linux.
- Nothing ran on a Mac. Claims about how macOS behaves are marked **unverified on macOS**.

`cargo test --workspace` passes (916 tests), `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --check` are clean.

## 1. Verdict

**Needs one more round, limited to the gate and the dispatcher.** The round-2 fixes are in and hold up: 31 of 33 items verified, one done as decided but the decision itself has a defect (F9), one not done (test names, F22). The structure is in good shape and I would not touch it.

The safety story still has three holes, all found by tracing an attacker-controlled reply through the code. None needs a contract redesign:

1. Every on-screen command after the first acting command of a reply is judged on a screenshot from before that command (C1).
2. Key presses into a terminal other than the one running `vsa` are not covered by the terminal rule: `press c`, `press control+m`, `press cmd+v` all run unasked (H1).
3. Key presses other than Return and Space are judged without the screenshot, and by keyword only when the decider is `local` or the remote one is slow: `press cmd+shift+d` (Send in Mail) and `press delete` are allowed (H2).

## 2. Round-2 fixes: status

| Id | Status | How |
| --- | --- | --- |
| F1 background targets the host terminal | Verified. Target is taken after the countdown, `check_target` refuses the host terminal and "cannot tell" | read |
| F2 confirmed command dropped or sent to the terminal | Verified. Guard stays open through `activate_app`; unknown app, terminal or no return means not run. Pointer commands: see M1 | read, in-repo test |
| F3 terminal rule only at start | Verified for the terminal that runs `vsa` (every input command is `Deny` there), the 300 ms second discard, and `cmd+tab` out of the safe list. Hole for other terminals: H1 | ran |
| F4 blind decider by string comparison | Verified. `sees_screen()` decides; a test-double decider is refused live however spelled | read, in-repo test |
| F5 Secure Input | Verified. `can_act` is checked before every command that posts; held input is released and the turn ends | read, in-repo test |
| F6 stale frame needs an error | Verified. Age alone decides | read, in-repo test |
| F7 `--no-confirm` and unjudged | Verified. Unjudged `Confirm` becomes `Deny`; `escalate` keeps the flag; start-up line printed | read, in-repo test |
| F8 held state and pointer commands | Verified | read, in-repo test |
| F9 prompt time and stale pointer command | **Fixed as decided; the decision has two defects**: M1 | ran |
| F10 sequence check reset by `press` | Verified | read, in-repo test |
| F11 decider errors invisible | Verified (reason and `RunResult.error`) | read |
| F12 `done` verified by the local decider | Verified (`Unverified` in a run that acts) | read |
| F13 exit paths | Verified. SIGTSTP and SIGQUIT release then take the default action; busy backend falls back to a fresh one after 800 ms; no `println!`/`eprintln!` left | read, grep |
| F14 truncation reasons | Verified | read, in-repo test |
| F15 DESIGN out of date | Verified for the items listed. Other residue: M4 | read |
| F16 shift plus safe combo | Verified | read, in-repo test |
| F17 duplicated sanitiser and held tracking | Verified. One list (`vsa_types::text`), one `HeldState::apply` | grep |
| F18 dead or wide API | Mostly verified. Left: L4 | grep |
| F19 two spellings of an outcome | Verified (`ExecError::Interrupted`, `status_text`, `say` printed once) | read |
| F20 large modules | Verified (`session.rs`, `focus.rs`, `shell.rs`, `keys.rs`, `parse/`, `conclude`) | read |
| F21 wake-ups | Verified (`MuteGate` notify, bounded stdin queue, no focus poll) | read |
| F22 tests | Timing part verified (slowest unit test 0.46 s; `join_wait` and back-off are config). **Review ids in test names: not fixed**, round 2 added `r2_f*` names: M4 | ran |
| F23 prompts on stdout | Verified (`--live` needs a terminal on stdout) | read, in-repo test |
| F24 README accuracy | Verified. The sample is the binary's real output | ran |
| L1 control characters in `say`/`note`/`done` | Verified | in-repo test |
| L2 one sanitiser | Verified | grep |
| L3 `Decider::sees_screen` | Verified end to end: gate (primary, fallback forced blind), early done, `conclude`, CLI warning | read, ran |
| L4 `Takeover::for_mode` | Verified | read |
| L5 terminal rule in the gate | Verified as specified. The specification is too narrow: H1, M2 | ran |
| L6 re-activation after a yes | Verified | read |
| L7 `Presenter::released` | Verified | read |
| L8 per-user log folder | Verified. Folder `0700`, file `0600` (`--log-dir ./logs` on Linux) | ran |
| L9 one frame and table per turn | Verified | read, in-repo test |

## 3. Findings

### Critical

**C1. Commands later in a reply are judged on the screenshot from before the earlier ones ran.**

- Where: `crates/brain/src/turn.rs` `Producer::queue` (`spawn_assess(self.sh, &cmd, &self.frame, ctx)`), `crates/brain/src/dispatch.rs` `dispatch` (awaits that assessment; the `None` branch also uses `self.turn.frame`).
- Scenario, live Drive, default seeing decider. The model (or a page that steers it) writes one reply:
  - `click 80 60`: opens a compose window. Judged on frame 1: low, `Allow`.
  - `type "..."`: judged from text: `Allow`.
  - `click 60 95`: where the Send button now is. Judged on frame 1, where that point is empty: low, `Allow`. `finalize` has nothing to add. The click runs. No prompt.
- The same holds for `press return` and `press space` after `press cmd+space` + `type` (Spotlight), and for pixel clicks in live Background (the accessibility hit-test runs at execution time). Up to 11 commands per reply are affected. Element commands are better off: the element is re-read and a changed one is `StaleTarget`.
- The replan watch does not help: it ignores changes within 1 s of our own dispatch.
- Confirmed: ran (`brain.rs::second_click_of_a_turn_is_judged_on_the_frame_from_before_the_first`: the decider was shown frame 1 for both clicks while the ring already held frame 3; a decider that scores every later frame 4 was never asked about it; 2 clicks posted, 0 prompts).
- Fix:
  1. Move `judged_on_screen` from `safety/src/rules.rs` to `vsa_types::Command::judged_on_screen()`, so gate and brain share one predicate.
  2. In `Dispatcher::dispatch`, when `self.turn.mutated && cmd.command.judged_on_screen()`: drop the pre-started assessment, await `settle(sh, self.run.last_dispatch_t)` (raced with `halted`), take `sh.feed.newest()` and assess against that frame. When its size or display differs from the turn's frame, skip the rest of the turn with feedback.
  3. In `Producer::queue`, do not pre-start an assessment for such a command once a mutating command was queued this turn (`assess: None`), so no decider call is wasted.
  4. Keep the scratch test as a regression test.

### High

**H1. The terminal rule only covers `type` and Return; other key presses run in a terminal unasked.**

- Where: `crates/safety/src/rules.rs` `receiver_check` (`runs_shell`).
- Scenario, live Drive, `vsa` started from iTerm (or any terminal that is not Terminal.app):
  - `open "Terminal"`: `open` is exempt from the receiver rule and judged from text: `Allow`.
  - Next turn, Terminal is the receiver. `press c`, `press u`, `press r`, `press l`, ...: no rule, risk judged from text: `Allow` each.
  - `press control+m` (or `control+j`, `control+o`): a line feed to the shell, but no key is named `return`: `Allow`. The line runs.
  - Or `press cmd+v` after `press cmd+c` on a page: paste is `Allow`; the risk question even lists pasting as low.
- Live Background with a terminal as `--target-app` behaves the same.
- Confirmed: ran (`gate.rs::keys_into_another_terminal`: with a seeing decider that scores 0 and with `local`, `press c`, `press u`, `press control+m`, `press control+j`, `press control+o`, `press cmd+v` are all `Allow` with Terminal as receiver; `type "ls"` and `press return` ask).
- Fix: in `receiver_check`, for a terminal emulator every `Press` asks unless its keys are all in `SAFE_KEYS` or `is_safe_combo(keys)` holds. Add the lines above to the gate tests.
- Known limit to state in the README: apps with a built-in terminal (VS Code, JetBrains, Zed) are not in the bundle list, and listing them would ask on every keystroke in an editor.

**H2. Key presses other than Return and Space are judged without the screen.**

- Where: `crates/safety/src/rules.rs` `judged_on_screen` (`Press` only when `has_activating_key`), `sends_image`; `crates/models/src/local.rs` `without_pressed_keys`.
- Scenario: Mail in front with a draft open. `press cmd+shift+d` (Send). The seeing decider gets the line, the task and the last commands, but no screenshot and no app name. With `local` as decider, or as fallback whenever the primary takes over 2.5 s or fails, the score is 0 and stands, because the command is not "judged on screen". Same for `press delete` on a selected message, note or event: `local` strips the key name on purpose, so nothing flags it.
- Confirmed: ran (`gate.rs::presses_judged_without_the_screen`: `press cmd+shift+d`, `press delete`, `press cmd+d`, `press cmd+x`, `press option+delete` get 0 images; all `Allow` with `local`, while `press cmd+return` is unjudged and asks).
- Fix: `judged_on_screen` is true for every `Press` that `needs_risk_check` (not a safe key, not a safe combo). The image is then sent, and a blind answer is `Assessment::unjudged`. Update `blind_decider_warning` and the README sentence ("other keys ... run") to match.

### Medium

**M1. An approval is bound to the line, not to what is on screen, and is lost when the line changes by a pixel.**

- Where: `crates/brain/src/dispatch.rs` `stale_after_prompt`, `reuse_approval`; `crates/brain/src/run.rs` `Approval`.
- Defect A: an approved pointer command is skipped whenever the prompt took over `app_response_timeout` (1.5 s). A person plus `activate_app` always takes longer, so the direct path is dead: every approved click costs a turn (of 6) and runs only when the model repeats the exact line. A model that re-reads the screenshot and writes `click 641 360` is asked again, for ever.
- Defect B: when the line is repeated, a new `Confirm` from the decider on the new screen is overridden by the old yes. The skip exists because the screen may have changed; the approval then carries over exactly that change.
- Confirmed: ran (`brain.rs::approval_is_reused_on_a_changed_screen_and_lost_on_a_changed_line`: same line after a new frame: 1 prompt, click posted; coordinates off by one each turn: 4 prompts, 4 approvals, 0 clicks, `MaxTurns`).
- Fix: decide at approval time instead of carrying state. After the yes, wait for a frame newer than the approval (`settle`), crop the same box (say 96 px) around the target from the turn's frame and from the newest one (`inspect::crop`), and compare. Unchanged: run now. Changed: skip with the current feedback and keep no approval. Delete `Approval`, `Run::approved` and `reuse_approval`.

**M2. Two fail-open spots in who receives the input.**

- (a) Unknown receiver. `receiver_check` starts with `let app = receiver?;`. In live Drive `frontmost_app()` returning `None` means no terminal rule at all, while `focus.rs` treats "cannot tell" as the terminal. Confirmed: ran (`gate.rs::unknown_receiver_in_a_live_gate`: `type "y"`, `press return` are `Allow`). Fix: in `dispatch`, when `cfg.acts()`, a receiver function is wired and it returns `None`, skip the command ("cannot tell which app would receive this") for every command that sends input.
- (b) `open` then input in the same reply. `EventExecutor::open` returns when `/usr/bin/open` exits; the next command reads the receiver at once, probably before the opened app is in front, and its keys are delivered after. `open "Terminal"` + `type "..."` can pass the receiver check and land in the terminal (unverified on macOS; read). Fix: in a live Drive run end the turn after a successful `open` (set `abort`, feedback "opened; look at the new screenshot"), as `blocked` already does.
- (c) One pid. `HostTerminal::own_pid` returns the detected host or the app the "yes" was typed in, never both, while `HostTerminal::is_host` checks both. With tmux attached from another terminal than the one in `__CFBundleIdentifier`, the gate protects the wrong app. Fix: `GateConfig.own_terminal: Vec<i32>` with both pids.

**M3. `--live` accepts a scripted planner.**

- Where: `crates/cli/src/wiring.rs` `check_live_decider` (decider only). DESIGN 4.5 says of `is_fake_spec`: "a test double: refused live".
- Scenario: after the usual "yes", `vsa run --live --provider fake:demo --text x` runs the demo script against the app in front (the click asks, the typed text is posted); the hidden `--fake-reply` makes any script live.
- Confirmed: read (`validate_run` and `build_models` have no such check).
- Fix: the same refusal for the planner spec and for `--fake-reply` with `--live`.

**M4. Review and build-process residue in what is handed over.**

- Test names and files named after review ids: 62 test functions in the workspace (28 in the crates reviewed here, e.g. `r2_f9_...`, `r2_l5_...`), files `brain/src/tests/{review_tests,round2_tests}.rs`, `grammar/src/tests/{review,round2}.rs`, doc comments such as `/// S-H2:` and `/// A-M5:` in `act/src/{executor,plan}.rs`, "(safety L8)" in the module doc of `brain/src/voice.rs`. F22 asked for behaviour names; round 2 added more ids.
- `docs/DESIGN.md`: the opening tells the reader to "read the reference" at `/home/claude/dl/freefall`; section 3 is instructions to the agents that built the crates ("Stay inside your crate's directory", "Other agents build in the same workspace", "Final report"); section 2 still describes `docs/contract-requests/`, which holds only `.gitkeep`.
- Confirmed: grep, read.
- Fix: strip the id prefixes and rename the four test files by subject; drop the id comments; in DESIGN replace section 3 with the few rules that are design (no panics outside tests, `unsafe` only in the macOS crates, untrusted text, offline tests), remove the local path and the contract-request process, delete the folder.

### Low (one-line fixes)

- **L1.** `cli/src/capture_cmd.rs` `Saver`: `--save` writes screenshots as `0644` in a `0755` folder (ran). Create both owner-only, like the log.
- **L2.** `brain/src/dispatch.rs:243`: a run that cannot ask still reports `state: paused (confirm: ...)` (visible in the README sample). Set `Paused` only when `cfg.acts()`.
- **L3.** `cli/src/wiring.rs` `SessionPlan::sink_live` is `acts()` under a second name; call `acts()`.
- **L4.** Exports with no user outside their crate: `vsa_grammar::parse_all` (tests only, F18), `FakeDecider::with_sees_screen` (no caller at all), `vsa_act::{HOVER_MS, TYPE_CHUNK_UNITS, TYPE_PACE_MS}`, `vsa_voice::{rms_dbfs, word_count}`. Make them `pub(crate)` or remove them.
- **L5.** `safety/src/gate.rs` is 1690 lines, 1270 of them inline tests; move the tests to `gate/tests.rs` as `macos-ax` does for `exec`.
- **L6.** `brain/src/dispatch.rs` `can_act`: `wait` and `release` count as "posts input", so under Secure Input they end the turn like a key press would (held input is released either way). Exclude both.
- **L7.** README, "Picking models": say that the decider must be a model that accepts images; a text-only model behind `structured:` reports `sees_screen() == true`.
- **L8.** `brain/src/dispatch.rs` `reuse_approval` and `stale_after_prompt` leave `timing.verdict` unset for the skipped command (`verdict=None` in the timing table). Goes away with M1.

## 4. Design quality and the crate split

The code reads as one design. Layering matches DESIGN section 2, `plan_session` is the single place liveness is decided, there is no `TODO`, no lint allowance beyond one `too_many_arguments`, error wording is consistent ("skipped: ...", "denied: ...", "not run"), and no test sleeps in real time for long. Apart from M4 and the lows above I found nothing a maintainer would be embarrassed by.

**Recommendation on the 12 crates: keep the split as it is. Do not merge.**

- Each crate has one reason to exist: three OS boundaries (`macos`, `macos-ax`, `overlay`), HTTP (`models`), audio (`voice`), images (`capture`), three pure domains (`grammar`, `act`, `safety`), the loop (`brain`), the contracts (`types`) and the binary.
- The rule "libraries depend on `vsa-types` only, the CLI wires" is enforced by Cargo, and it did real work: rounds 1 and 2 moved agent logic out of the CLI because the boundary made it visible.
- The small crates (`act` 719 lines, `capture` 937 without tests) have no natural home. `act` inside `brain` would tie the loop to event planning; inside `cli` it would hide testable logic in the binary.
- `macos` + `macos-ax` is the only pair that could merge without breaking a rule, and it would mix 2800 lines of accessibility logic with capture and input FFI for no gain beyond one stub module.
- The cost of the split is `vsa-types` (2100 lines, 19 modules) filling up with things two crates need. C1 is an instance: gate and brain each needed "is this judged on screen" and only one had it. Watch that crate; do not restructure for it.

## 5. Checked and fine

- `finalize` with `Situation`: the terminal that runs `vsa` is `Deny` for every command that sends input (`press c`, `press control+m`, `click`, `scroll`, `hold cmd`; `open`, `move`, `release`, `wait` pass) (ran); rules only raise a verdict; a risk score and `unjudged` survive escalation.
- Unjudged with `--no-confirm` is `Deny`; a live `Confirm` that could not be asked is `Deny` in `dispatch` whatever gate is wired.
- Held state: shortcuts built from held and pressed keys, modified clicks, and `move`/`scroll`/`release` with a button held all ask.
- The agent cannot answer its own prompt: input to the own terminal is refused, pending input is discarded before the prompt and again after 300 ms, one reader thread, the guard rejects an answer when a tagged key was seen, default no on timeout, stop and end of input.
- After a yes in live Drive: the previous app is re-activated under the open guard; unknown app, the terminal, or no return means not run.
- Kill switch: no tap, no start; a dead tap stops; Secure Input blocks every posting command and releases held input. Closing the terminal ends in SIGHUP, stop, release, exit 3. I found no sequence that leaves the agent acting with the kill switch off.
- Signals: SIGINT, SIGTERM, SIGHUP stop, allow 2 s, release through `SharedInput`, exit 3; SIGQUIT and SIGTSTP stop and release first, then take their default action; the panic hook releases.
- Speech: a transcript only ever becomes a task or an instant command, and both go through the dispatcher and the gate (`run_batch`); nothing spoken can answer a prompt; a decider failure is "not addressed".
- Screen and accessibility text: quoted as untrusted in prompts, one line each; every terminal line passes `escape_hidden`; the confirmation prompt shows the whole canonical line.
- Stale frames: a live run refuses to plan on a frame older than 5 s, with or without a capture error.
- Session builder: one `plan_session`, teardown on every return path, permissions asked together, log folder `0700` and files `0600`.
- `vsa capture --save` writes the kept frames (`frame-000001.jpg`), `vsa parse`, `vsa replay` and the README demo behave as documented on Linux.
