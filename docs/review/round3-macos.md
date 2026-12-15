# Round 3 review: macOS platform code

Scope: `crates/macos`, `crates/macos-ax`, `crates/overlay` and the process
parts of `crates/cli`, at commit `922ad2a`. Every line of the files added or
changed in round 2 was read, the rest of the three crates once more, and
`docs/MAC-TESTPLAN.md` as a user would follow it. Compared with the crate
sources in `~/.cargo/registry` (objc2 0.6.5, objc2-* 0.3.2, block2 0.6.2,
dispatch2 0.3.1, libc 0.2.191) and with the Freefall client where it uses
the same API. `scripts/check-macos.sh -p vsa-macos -p vsa-macos-ax
-p vsa-overlay -p vsa-cli --all-targets` passes. Nothing was run on a Mac.
No source file was changed.

## Verdict

The code is in good shape. I found nothing critical and nothing high in
the code: no wrong signature, struct layout, constant, ownership or link
error in the new FFI, and no deadlock in the release and signal paths.
There are four medium code findings, all small. The test plan has five
steps that cannot pass as written; fix those before the Mac session, or
the first hour is spent on false alarms.

A further read-only round will not find much more. After one small fix
round (sections 2 to 4), the next step is the Mac.

The Freefall reference has no input-source switch, no parent-process walk,
no activation of another app and no engine restart, so those four parts
could only be checked against Apple's documented contracts, not against
code known to work. They are the residual risk (section 7).

## 1. Critical and high

None.

## 2. Medium (code)

### M1. The input source stays on ASCII when the process ends or sleeps without a settle

- Where: `crates/cli/src/input.rs:97-100` (`release_all` returns early
  when nothing is held), `crates/cli/src/killswitch.rs:151-157` (Ctrl-\
  and Ctrl-Z call `release_all`, then `default_action`), `:176-183` (the
  panic hook).
- What happens: `release_all` only settles the backend when it posted a
  release. During a `type` command with a Japanese input method, nothing
  is held but the system input source is switched to ASCII. Ctrl-\ then
  ends the process with the user's keyboard left on ABC. Ctrl-Z suspends
  it in that state: the 400 ms idle restore is a main-queue timer and
  cannot run in a stopped process. A panic that ends in an abort is the
  same.
- How I know: `post_all` is the only caller of `settle` on this path, and
  it is not reached when `events.is_empty()`.
- Fix: settle even when nothing is held, and drop the backend before
  quitting.

  ```rust
  // input.rs, release_all
  if events.is_empty() {
      if let Some(mut slot) = try_lock_for(&self.backend, wait)
          && let Some(backend) = slot.as_mut()
      {
          backend.settle();
      }
      return 0;
  }
  ```

  In `watch_signals`, for `Sig::Quit` call `input.shutdown(RELEASE_WAIT)`
  instead of `release_all` (dropping the backend restores the source).
- Check on a Mac: add to MAC-TESTPLAN 5 a step "hiragana selected, run a
  long `type`, press Ctrl-\ while it types: the input menu must be back on
  hiragana".

### M2. Non-Latin keyboard layouts are treated as composing input methods

- Where: `crates/macos/src/ime.rs:28-31` (`needs_ascii_switch`), used by
  `TypingSource::before_text` in `crates/macos/src/imp/layout.rs`.
- What happens: `plain` needs `ascii_capable`, so a plain keyboard layout
  that is not ASCII-capable (Russian, Greek, Hebrew, Arabic, Thai) counts
  as "may compose". In Background mode every event-posted `type` is then
  refused with "the active input method would compose this text", which is
  false. In drive mode the keyboard is switched to ABC and back for no
  reason (the input menu flickers on every `type`).
- How I know: text is posted as key events that carry their own Unicode
  string; a keyboard layout (`TISTypeKeyboardLayout`) has no input method
  that could take the event, only input modes do. The test
  `m5_composing_input_methods_switch_to_ascii` asserts the Russian case on
  purpose, so this is a rule to change, not a slip.
- Fix: `let plain = current.kind == KEYBOARD_LAYOUT_TYPE;` and flip the
  Russian assertion.
- I am fairly sure, not certain. Check on a Mac: with the fix and the
  Russian layout selected, `$P type "abc"` types `abc` in TextEdit and
  `$P type-to <pid> "abc"` is not refused. Add this to MAC-TESTPLAN 5.

### M3. The microphone restart reuses the engine, and its end is silent

- Where: `crates/macos/src/imp/mic.rs:374-421` (`run_engine`), `:176`
  (`TapState::handle` drops buffers at another rate), `:236-238`
  (`outputFormatForBus(0)` read again on the same engine);
  `crates/cli/src/run.rs` (`voice`).
- What happens, if the input node still reports the old format after a
  configuration change (I cannot tell from here; it is a known complaint
  when the device changes sample rate, built-in 48 kHz to AirPods 24 kHz):
  either `installTapOnBus` raises (caught, counted as a failed restart,
  the stream ends about 3.4 s later: failures at 0, 1.7 and 3.4 s), or
  the tap installs and every buffer is dropped by the rate check, so the
  session is silent with no error. In both cases the user only reads "no
  request addressed to the agent was heard".
- Fix:
  1. Restart with a fresh engine, which cannot carry a stale format: make
     `engine` and `watch` mutable in `run_engine`, and before `start_tap`
     in the loop do `drop(watch); engine = AVAudioEngine::new(); watch =
     ChangeWatch::new(&engine);` (stop and remove the tap on the old
     engine first, as now).
  2. In `handle`, rebuild instead of dropping:
     `if (rate - self.device_rate).abs() > 0.5 { self.resampler =
     Resampler::new(rate.round() as u32, self.resampler.output_rate());
     self.device_rate = rate; }`.
  3. Raise `RETRY_AFTER_S` to 3.0 so three failures take about 6 s (a
     Bluetooth profile switch can take longer than 3 s).
- Check: MAC-TESTPLAN 8.2 covers it. 8.3 expects "a clear message", which
  the code cannot print: see T5.

### M4. Screen Recording is a hard gate on the preflight again

- Where: `crates/cli/src/session.rs:234-239` (`request_missing` ends the
  build), `crates/macos/src/permits.rs` (`missing_permissions` reads
  `Permissions::screen_recording`, which is
  `CGPreflightScreenCaptureAccess`).
- What happens: round 1 (M2) made the preflight a hint because it may
  disagree with ScreenCaptureKit for a tool run under a terminal;
  `ScreenshotGrabber::new` still works that way. The round-2 "name every
  missing grant at once" check runs before the grabber and refuses a live
  run on the preflight alone. If the preflight is ever wrong, no live run
  can start and there is no flag around it.
- Fix: let ScreenCaptureKit decide. Build the grabber before the check
  (`wiring::grabber` asks and probes already), and remove
  `PermissionKind::ScreenRecording` from `missing` when the grabber was
  created; keep it when the grabber failed with a permission error.
- I do not know that the preflight is ever wrong. MAC-TESTPLAN 2.3
  decides: if `$P perms` lists Screen Recording in a terminal where
  `$P grab` works, apply the fix; if not, leave the code as it is.

## 3. Medium (MAC-TESTPLAN.md steps that cannot work as written)

- **T1. Step 5.1 and 5.11: `press return`, `click` and `drag` are refused.**
  `--provider fake:demo` gives the `local` decider
  (`vsa-models/src/spec.rs:72-79`), which cannot see the screen, and with
  `--no-confirm` every command judged on screen (click, double, drag,
  mouse hold, `press return`, `press space`) is denied
  (`vsa-safety/src/rules.rs:649-669`, gate `unjudged` to deny). So "Return
  adds a line" and "the selection follows the drag" never happen, and the
  tester reports two bugs that are the gate working. Fix: run 5.1 and
  5.11 with a real decider (`--decider structured:<vendor:model>` and its
  key), or without `--no-confirm` and answer `y` (that also exercises
  section 7), and say which in the step. 5.7 is affected the same way:
  say that either denial reason is right.
- **T2. Step 7.2, second half: closing TextEdit's window does not make the
  return fail.** `activate_app` succeeds for a running app without
  windows (`NSWorkspace` reports it frontmost), so the click runs. Write
  "quit TextEdit (cmd+Q) before answering `y`" to get "could not return
  to ...: not run".
- **T3. Step 4.2 cannot show whether the run's own grabber leaves the
  overlay out.** The second process shows what macOS captures, and the
  refusal shows only the "unsure" path. A filter that was built but
  misses a window is invisible: `vsa run` cannot save frames. This was
  the deciding check for round 1's H1. Fix: add `--save-frames DIR` to
  `vsa run` (reuse `capture_cmd::Saver`), and in 4.2 open those frames.
- **T4. Step 5.5 and 6.2 with the probe.** They work, but `$P type-to`
  prints "click the app that should receive it" while the point of 6.2 is
  that the app is not in front. Change the probe's line for
  `PostTarget::Process` or the step's text.
- **T5. Step 8.3 expects "a clear message".** The stream just ends and the
  CLI prints "no request addressed to the agent was heard". Either change
  the expectation, or print "the microphone stopped" in `run::voice` when
  the audio ended and the stop flag is not set.

Steps to add (from section 2): the Ctrl-\ check of M1, the Russian-layout
check of M2. Also add to 5.2: "if the first one or two characters arrive
as kana, the 30 ms `SOURCE_SETTLE` in `layout.rs` is too short: note it"
(the app learns of the new input source asynchronously; 30 ms is a guess).

## 4. Low (one-line fixes)

- **L1. The gate's own-terminal pid ignores where the "yes" was typed.**
  `crates/cli/src/focus.rs:64-69`: `own_pid` prefers the host found from
  the environment. With tmux started from one terminal and attached from
  another, `__CFBundleIdentifier` names the wrong app, and the per-command
  rule guards that one. The start check and the return target use both
  pids already. Fix: make `GateConfig::own_terminal` a `Vec<i32>` and pass
  both.
- **L2. An approved command runs the instant the app is in front.**
  `crates/cli/src/confirm.rs` (`return_to`): add
  `tokio::time::sleep(Duration::from_millis(150)).await` after `back` is
  true, so the app's key window is ready for a `type`.
- **L3. A failed restore is silent.** `layout.rs`, `TypingSource::restore`
  and the idle timer drop the `TISSelectInputSource` status. Return it
  from `restore` and let the CLI print "could not give your input source
  back" once.
- **L4. `mac_probe` hangs if its worker panics.** `examples/mac_probe.rs:156-159`:
  set the flag from a drop guard, as `threads.rs` does.
- **L5. The overlay stays on screen, frozen, during Ctrl-Z.** Call the
  overlay's quit (or clear) before `default_action(Sig::Suspend)` in
  `watch_signals`.
- **L6. `-Xlinker` needs a compiler driver as the linker.** Correct for
  the default (`cc`); with `-C linker=ld` or `rust-lld` the build fails on
  an unknown argument. One sentence in `build.rs`'s comment is enough.

## 5. Answers to the specific questions

- **Parent walk.** `proc_bsdshortinfo` in libc 0.2.191 is 64 bytes with
  `pbsi_ppid` second, `PROC_PIDT_SHORTBSDINFO` is 13, the return value is
  compared with the struct size, and this flavour is readable for other
  users' processes (`login` is root). Terminal: vsa, zsh, login, Terminal
  (regular) is found. VS Code: the pty helper is not a regular app, the
  main process is. iTerm2 and tmux: the chain ends at launchd and
  `__CFBundleIdentifier` answers (stale under tmux: L1). ssh: `None`,
  which every caller treats as "cannot tell". launchd or a GUI parent: the
  GUI app is the host, or `None`; live runs are refused earlier because
  stdin and stdout are not terminals.
- **`activate_app`.** `activateWithOptions(ActivateAllWindows)` is safe
  off the main thread and returns at once; the function blocks at most
  0.4 + 2 + 0.4 s and is called through `spawn_blocking` with a 3.5 s
  limit. Whether the first try is honoured on macOS 14 or later from a
  process that is not the active app I cannot say; the `open` fallback
  covers it (it may reopen a window in an app that has none).
- **Input-source hand-off.** Select and restore always run on the main
  thread (`on_main_unless_late`, `on_main`, the timer on the main queue).
  Exactly one of `restore` and the idle timer gets the saved source (both
  take it under the slot's lock). A new text event either bumps the
  generation before the timer looks, or queues its switch behind the
  timer's restore on the serial main queue. Dropping the backend takes
  the source, so a pending timer does nothing. A late switch job never
  runs. Background typing never selects a source. The gap is M1.
- **ScreenCaptureKit.** The three forms and the "unsure" count are right;
  the version is read with `isOperatingSystemAtLeastVersion` (15.4.0), so
  there is no hand-made comparison to get wrong. sRGB is requested with
  `SCStreamConfiguration.colorSpaceName = kCGColorSpaceSRGB`; there is no
  bitmap context, so no bits-per-component or byte-order constants to
  check beyond the parser round 2 verified. A handler that fires after
  the timeout sends into a closed channel and releases its object.
- **AVAudioEngine.** The observer is removed on every exit of the thread;
  the block only sets a flag; the restart runs on the `vsa-mic` thread,
  never inside the notification; the tap is removed and installed again;
  limits are 3 failures or 8 restarts in 10 s; `inputNode`,
  `outputFormatForBus`, `installTapOnBus`, `startAndReturnError`, `stop`
  and `removeTapOnBus` are all inside `catch`, and objc2 sends messages
  through `C-unwind`.
- **`settle` and signals.** `EventExecutor` calls `settle` after each
  command and after releases; the CLI handle passes it on. Signals are
  handled by a tokio task on a runtime thread (tokio's handler only wakes
  it), so async-signal-safety is not needed. The main thread never takes
  the backend mutex, so `on_main` under that mutex cannot deadlock; a
  panic on the thread that holds it falls through to a fresh backend
  after 800 ms. `signal(SIG_DFL)` then `raise` is the right way to take
  the default action; SIGTSTP is allowed by tokio.
- **Linker arguments.** rustc hands each `cargo:rustc-link-arg-bins` value
  to `cc` as one word. `-Xlinker X` forwards exactly one word to `ld`, so
  the eight values arrive as `-sectcreate __TEXT __info_plist <path>`.
  `-Wl,` would also work but splits a path at commas. The `-Xlinker` form
  is the correct one here. `Info.plist` is well formed and has the
  microphone text.
- **Extern blocks and their links.**
  - `macos/src/imp/layout.rs:68` Carbon: the `TIS*` functions and `kTIS*`
    statics, `LMGetKbdType`. `:84` CoreServices: `UCKeyTranslate`.
  - `macos/src/imp/apps.rs:357` ApplicationServices: `AXIsProcessTrusted`,
    `AXIsProcessTrustedWithOptions`. `:363` Carbon:
    `IsSecureEventInputEnabled`.
  - `macos/src/imp/mod.rs:48` `pthread_main_np`: no `#[link]`, in
    libSystem, which is always linked.
  - `macos-ax/src/imp.rs:66` ApplicationServices: every `AX*` function and
    `kAXTrustedCheckOptionPrompt`.
  - `cli/src/term.rs:131` `tcflush`: libSystem.
  - Through the libc crate: `proc_pidinfo`, `signal`, `raise` (libSystem).
  - `vsa-overlay`: no hand-written extern.
  - Nothing is missing for a first `cargo build`. It needs Xcode's command
    line tools (clang compiles objc2's exception helper) and Rust 1.90.
- **`mac_probe`.** It type-checks for the target, runs the main queue as
  the CLI does, and each subcommand does what the plan says, except T4.

## 6. Checked and believed correct

- `proc_pidinfo` call, buffer, size check and `assume_init`.
- `regular_app` (activation policy), `running_by_bundle`, `same_bundle`
  (case-insensitive, two identifiers needed), `first_app_ancestor` (loop
  guard, stops at pid 1).
- `frontmost`: `NSWorkspace` first, the window list with alpha and size as
  the fallback, our own pid always skipped.
- `Handoff`: a job that started is delivered even past the timeout; a job
  that comes late never runs.
- `SwitchSlot` and `TypingSource`: no double restore, no lost restore
  while the process lives and the main thread runs.
- `dispatch2`: `after` with `DispatchTime::try_from(Duration)` is relative
  to now; the closures cannot panic (poisoned locks are recovered).
- `exclusion_form`, `UnsureCount`, the cache rule (`complete`, count,
  age, forced), geometry refresh on rebuild.
- `RestartPolicy`, `ChangeWatch` (token kept, removed in `Drop`), tap
  block lifetime (`Running` holds it until the tap is removed).
- `Done` guard: runs on return and on unwind, after the work's own values
  (the backends) are dropped; the main loop always ends.
- `Teardown` order: backend dropped while the main thread still services
  its queue, on the normal and on the error path.
- `SharedInput`: lock order (held copy, then backend, then held), no lock
  held across a wait except the backend's own.
- Panic hook: bounded, uses `try_lock`, safe on the thread that holds the
  backend.
- `tcflush(0, TCIFLUSH)` with 1 on macOS, only on a terminal; the tty
  checks for stdin and stdout before a live run.
- `FullTree`: reads before it writes, undoes only what it set.
- `build.rs`, `link_args.rs` and its test; bins only.

## 7. Residual risk

Most likely to need a fix on first contact with a Mac, in this order:

1. Restoring a Japanese input mode with `TISSelectInputSource` (round 2,
   H2.3): the icon may change while the keyboard stays Latin. The
   fallback is typing through the pasteboard, which is not written.
2. What `SCShareableContent` lists for our overlay windows on 15.4 or
   later, and so whether `--overlay` works with the ScreenCaptureKit
   grabber at all, or is refused (T3 makes this observable).
3. Activation after a confirmation: whether the first request is
   honoured, and whether `open` has side effects in the target app.
4. The engine restart with Bluetooth input (M3).
5. Timing constants that are guesses: 30 ms after selecting ASCII, 150 ms
   before restoring, 400 ms for each activation try.
6. `NSWorkspace.frontmostApplication` read from a worker thread in a
   process without `NSApplication`: it should follow the main run loop;
   MAC-TESTPLAN 6.4 shows it. Every terminal-focus decision rests on it.
