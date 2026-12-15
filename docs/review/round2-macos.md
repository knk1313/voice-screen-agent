# Round 2 review: macOS platform code

Scope: `crates/macos`, `crates/macos-ax`, `crates/overlay` and the process
parts of `crates/cli` (`threads.rs`, `killswitch.rs`, `input.rs`,
`confirm.rs`, `run.rs`, `wiring.rs`, `main.rs`, `build.rs`, `Info.plist`),
at commit `8c736df`. Read in full and compared with the Freefall Swift client
and pyobjc code and with the crate sources in `~/.cargo/registry`
(objc2 0.6.5, objc2-* 0.3.2, block2 0.6.2, dispatch2 0.3.1,
core-foundation 0.10.1, libc 0.2.191). Nothing was run on a Mac: every
finding is from reading. No source file was changed.

Overall: the round-1 fixes are in and the new FFI is declared correctly. I
found no signature, ownership, constant or link error in the hand-written
declarations, and nothing that I can prove crashes. The problems are in
behaviour around the new code: the terminal-focus guard compares localized
app names, the input-source switch for typing is global and is put back
late, a worker panic leaves the process running for ever, and three of the
new mechanisms (our windows in `SCShareableContent`, restoring a Japanese
input mode, the engine's configuration-change notification) rest on
assumptions that only a Mac can confirm.

Severity: critical = crash, UB or never works; high = wrong in the common
case; medium; low. "Check" marks what a person should confirm on a Mac.
Line numbers are for the files at `8c736df`.

## 1. Round-1 findings: status of each fix

| Id | Finding | Status |
| --- | --- | --- |
| H1 | Overlay in our own screenshots | Verified in code: own windows are excluded one by one (`sck.rs:208-227`), the filter is rebuilt on a changed own-window count and through `FilterInvalidator`, and the CLI refuses `--overlay --capture cli`. Not provable here: see M3. |
| H2 | 250 ms AX walk budget | Verified: one batched read per node after role and subrole, 1 s budget, focused window first, subtrees off the display skipped. |
| M1 | Core Graphics initialised by accident | Verified: `CGMainDisplayID()` first in `ScreenshotGrabber::new`. |
| M2 | Preflights as hard gates, nothing asks | Verified: a failed preflight calls the matching request; ScreenCaptureKit's own answer decides; `vsa doctor --request`. Leftovers: M7, L8, L10. |
| M3 | No autorelease pools on long-lived threads | Verified: `grab_into`, each tap slice, `apps.rs` entry points, the tap block, `on_main` closures. |
| M4 | Microphone first run and denial | Verified: `requestAccessForMediaType` with a 60 s wait, denial and a zero format map to a permission error. The configuration-change part is fixed in a way that may be wrong: M4. |
| M5 | Typed text goes through the input method | Fixed, with new problems: H2. |
| M6 | Layout table not refreshed without the overlay | Verified: `run_main_queue`, the distributed notification, the 100 ms stale wait. Small leftover: L4. |
| M7 | Dead tap spins, kill switch silent | Verified: `TapHealth`, `on_lost` to `StopFlag`, `watch_health`. |
| M8 | Hit test and node reads unbounded | Verified: deadline and node cap in `deepest_at`, `NotAnswering` count in `walk`, 1 s messaging timeout. |
| M9 | `CliGrabber` cannot tell a denied capture | Verified: preflight plus request in `CliGrabber::new`. |
| M10 | Objective-C exceptions end the process | Overlay: verified (`catch` around every AppKit step). Microphone: fixed differently (nil tap format and guards, no `catch`); the remaining throwing calls still abort: M5. |
| M11 | No pacing for typed text | Verified: 4 ms per text event, 20 UTF-16 units per event. |
| M12 | Display geometry read once | Verified: refreshed on every filter rebuild; the capturer reads `display()` after each grab. |
| L1 | Overlay loop wakes 30 times a second | Verified: sleeps until the next expiry or the 1 s screen check; woken by `postEvent:atStart:`. |
| L2 | Usage description for a bare binary | Verified: the link argument has the right form. What it does and does not do: section 5. |
| L3 | ScreenCaptureKit linked strongly | Not changed (documented as macOS 14 or later). Accepted. |
| L4 | Running-app list stale without a run loop | Verified: the main run loop always runs; `frontmost_app` uses the window list. New issue: M2. |
| L5 | Dead keys in the layout table | Verified: second `UCKeyTranslate` call without the mask, entry dropped when the dead-key state is set. |
| L6 | Unverified CGEvent layout fallback | Verified: removed; a missing table is a clear error. |
| L7 | Fewer window fallbacks than the reference | Verified: focused element's `AXWindow` and `AXWindow` children added. |
| L8 | Chromium and Electron opt-in | Verified: `AXManualAccessibility` only. Note: L7. |
| L9 | A grab can hold the capture thread 10 s | Verified: 2 s per wait, bounded join on drop. |
| L10 | `screencapture -R` with negative origins | Unchanged: still a Mac check. |
| L11 | Resampler without a low-pass | Declined in round 1. |
| L12 | Accessibility request in drive mode | Verified: `request_accessibility()` for both acting modes. Ordering: L10. |

## 2. Critical

None found. Three assumptions would be critical if they fail, so check
them first (section 6, steps 2, 4 and 5):

- TIS calls only on the main thread, key events created and posted off
  it. The Swift reference works this way (`KeyboardLayout.swift:22-74`,
  `Executor` posts from a background queue), so I believe it holds.
- `AXUIElementCopyMultipleAttributeValues` with options 0 answers with one
  slot per attribute. Every table read and every stale check depends on it.
- `SCShareableContent.windows` lists our own overlay windows (M3).

## 3. High

### H1. The terminal-focus guard compares localized app names

- Where: `crates/cli/src/confirm.rs:60-78` (`host_terminal_apps`),
  `:92-107` (`focus_check`), `:146-170` (`wait_for_other_app`);
  `crates/cli/src/run.rs:457-475`; `crates/macos/src/imp/apps.rs:28-30`
  (`app_name` is `localizedName`), `:162-164`.
- What happens: `TERM_PROGRAM=Apple_Terminal` maps to the name `Terminal`,
  and it is compared with `NSRunningApplication.localizedName`. On a
  Japanese system that name is `ターミナル` (the window list's owner name is
  localized too). The check answers `Focus::Clear`, so a live drive run
  starts with the terminal in front, and an approved risky command runs at
  once with its keys going into the shell. Both safeguards from S-C1 are
  off exactly on the system round 1 called the common case. iTerm2, VS Code
  and Ghostty keep their names, so only Apple's Terminal is affected (and
  any terminal with a localized name).
- How I know: Apple documents `localizedName` as the name for display;
  Terminal ships a localized display name.
- Fix: compare bundle identifiers, never names.
  1. Add `bundle_id: Option<String>` to `vsa_macos::AppInfo`, filled from
     `NSRunningApplication.bundleIdentifier` in `frontmost()` and `find_app`.
  2. In `focus_now`, take the host terminal's identifier from the
     environment variable `__CFBundleIdentifier` (LaunchServices sets it for
     every app it starts and the shell inherits it:
     `com.apple.Terminal`, `com.googlecode.iterm2`, `com.microsoft.VSCode`).
     Keep a `TERM_PROGRAM` table as the fallback, but of bundle identifiers.
  3. `focus_check(host_id, front_id)` with a case-insensitive compare.
- Check: `env | grep __CFBundleIdentifier` in each terminal you use.

### H2. The input-source switch for typing is global, put back late, and restoring a Japanese mode may not take

- Where: `crates/macos/src/imp/input.rs:200-230` (`unicode`), `:233-238`
  (`restore_source`), `:275-278` (restore only before the next non-text
  event), `:322-326` (or on drop); `layout.rs:381-425`; `mod.rs:57-69`
  (`on_main`).
- What happens:
  1. The switch is restored only when the backend posts its next non-text
     event or is dropped. After a `type` that ends a command list, the
     user's keyboard stays on the ASCII source while the model thinks, while
     a confirmation waits, and for the whole idle time of a voice session.
     The user types and gets Latin letters.
  2. Background mode (`PostTarget::Process`) switches the system-wide
     source too, while the user is typing in another app. This is the
     fallback path only (AX insert comes first), but it is the mode that
     promises not to disturb the user.
  3. Check: `TISSelectInputSource` back to a Chinese, Japanese or Korean
     input mode is reported to change only the menu-bar icon until focus
     changes (<https://developer.apple.com/forums/thread/748791>; the
     `macism` tool exists to work around it,
     <https://github.com/laishulu/macism>). If that holds, every `type` on
     a Japanese Mac leaves the user with an IME that looks selected and
     types Latin letters.
  4. The restore runs 30 ms after the last text event. Events are handled
     by the target app later than they are posted; a slow app can still
     have text events queued, which then go through the input method.
  5. `on_main` gives up after 500 ms but the closure still runs later.
     For `select_ascii_on_main` that means the source is switched with
     nobody holding the `SavedSource`: it is never restored. The `type`
     command has failed half-way by then.
- Fix:
  1. Restore at the end of every command, not at the next event: add
     `fn settle(&mut self) {}` to `InputBackend` (default no-op), call it
     from `EventExecutor` after the last event of a command and from
     `SharedInput`'s handle, and implement it as `restore_source()`.
  2. For `PostTarget::Process`, do not switch: return
     `InputError::Failed("the active input method would compose this text")`
     when `needs_ascii_switch` is true, so the background executor reports
     it instead of changing the user's keyboard.
  3. Late closure: give `select_ascii_on_main` a shared
     `Arc<AtomicBool>` "abandoned" flag set by the waiter on timeout; when
     the closure finds it set after selecting, it selects `current` again
     before returning.
  4. Wait longer before restoring (about 150 ms), and call
     `store(build_with_tis())` in the restore closure (L4).
  5. If the check in point 3 fails on a Mac, stop switching sources and
     type through the pasteboard when a composing source is active
     (`NSPasteboard.generalPasteboard`: save, `setString`, post cmd+v,
     restore after about 200 ms). It is also faster for long text.
- Check: section 6, step 5.

## 4. Medium

### M1. A panic on the worker thread leaves the process running for ever

- Where: `crates/cli/src/threads.rs:52-57`, `:65-74`.
- What happens: `flag.store(true)` and `on_done()` run only when `work()`
  returns. `rt.block_on` re-raises a panic of the run's own future (anything
  awaited directly in `run_inner`, including `brain.run_request`), the
  thread unwinds past both lines, and the main thread stays in
  `OverlayApp::run` or `run_main_queue`. The panic hook has released the
  keys, but the overlay stays on screen and the tap keeps running until the
  user kills the process. `println!()` in `StdinLines::ask` and the
  `println!`/`eprintln!` calls in `main.rs` and `run.rs:129` panic when the
  terminal is gone (SIGHUP), which is one way to get there.
- Fix: a drop guard in the worker closure.

  ```rust
  struct Done<F: FnOnce()>(Arc<AtomicBool>, Option<F>);
  impl<F: FnOnce()> Drop for Done<F> {
      fn drop(&mut self) {
          self.0.store(true, Ordering::SeqCst);
          if let Some(f) = self.1.take() { f(); }
      }
  }
  // in the closure: let _done = Done(flag, Some(on_done)); work()
  ```

  Replace the bare `println!()` in `ask` with `let _ = writeln!(...)`.

### M2. `frontmost_app` trusts the first layer-0 window, and the background default target is the terminal

- Where: `crates/macos/src/windows.rs:28-32` (`frontmost`),
  `imp/apps.rs:158-173`; `crates/cli/src/wiring.rs` (`target_app`),
  `run.rs:249-261`.
- What happens:
  1. The first on-screen window with layer 0 and a side of 8 points or more
     wins, whatever its alpha. Full-screen transparent helper windows at
     layer 0 (annotation and recording tools, some menu-bar apps) make that
     app "frontmost". The terminal-focus guard, the brain's
     `frontmost_app` and the default target all use this answer.
  2. `--mode background` without `--target-app` resolves the target before
     the "yes" prompt, when the frontmost app is by definition the terminal
     the user just typed the command in. There is no countdown in
     background mode, so the default target is always the terminal.
- Fix: in `frontmost()`, ask `NSWorkspace.sharedWorkspace().frontmostApplication()`
  first (it is current now that the main run loop always runs, which was the
  only reason for the window list) and keep the window list as the fallback,
  skipping windows whose `kCGWindowAlpha` is 0. In `target_app(None)`, skip
  the host terminal (H1's bundle identifier) and take the next app in the
  window list, or require `--target-app` when the frontmost app is the host
  terminal.
- Check: print `frontmost_app()` once a second while switching between
  apps, with a screen-annotation tool running.

### M3. Keeping the overlay out of frames depends on what `SCShareableContent` lists

- Where: `crates/macos/src/imp/sck.rs:203-227`, `:261-287`;
  `crates/overlay/src/imp.rs:373`.
- What happens: the filter excludes the `SCWindow`s whose owning pid is
  ours, and it is cached while our on-screen window count (from
  `CGWindowListCopyWindowInfo`) is unchanged. Two cases are not covered.
  1. If `SCShareableContent` returns fewer of our windows than the window
     server shows (a new window not yet listed right after
     `orderFrontRegardless`, or windows with `sharingType = none` left out
     of the list on some macOS versions while 15.4 and later still capture
     them), the filter excludes too little and is cached for 5 s with a
     matching count, again and again.
  2. `owningApplication` can be nil; such windows are never excluded.
  I cannot tell from here whether either happens.
- Fix: in `build_filter`, compare `mine.len()` with the own-window count.
  When it is smaller, look for our pid in `content.applications()` and use
  `initWithDisplay:excludingApplications:exceptingWindows:` (the reference's
  form, `Capture.swift:166-167`); when that is empty too, return the
  window form but store `built` as already expired so the next grab
  rebuilds, and put "own windows not excluded" in the capturer's last
  error after three tries.
- Check: section 6, step 4. There is no way to look at a captured frame
  today (L12).

### M4. A hardware change ends the microphone stream for good

- Where: `crates/macos/src/imp/mic.rs:255-274`, `:291-296`.
- What happens: any `AVAudioEngineConfigurationChangeNotification` ends
  the stream, and `run_voice` then reports that nothing was heard. Check:
  with Bluetooth headphones as the input, starting the engine switches the
  headset profile, and the notification can arrive right after
  `startAndReturnError`: the session would end in its first second.
  Plugging in headphones mid-session ends it too.
- Fix: restart instead of ending. On the flag: `removeTapOnBus(0)`, read
  `outputFormatForBus(0)` again, rebuild the `Resampler` when the rate
  changed, install the tap, `startAndReturnError`; end the stream only
  after three failed restarts within 10 s.

### M5. AVAudioEngine exceptions still abort

- Where: `crates/macos/src/imp/mic.rs:207-209` (`inputNode`,
  `outputFormatForBus`), `:251` (`installTapOnBus`), `:276`
  (`startAndReturnError`); `crates/macos/Cargo.toml` (objc2 without the
  `exception` feature).
- What happens: the nil tap format removes the usual cause, but
  `installTapOnBus` still raises when the input format becomes invalid
  between the read and the call (device unplugged), and `inputNode` raises
  on some systems with no input device. An exception that reaches a Rust
  frame ends the process, with keys possibly held.
- Fix: `objc2 = { version = "0.6", features = ["exception"] }` in
  `vsa-macos`, and wrap lines 207-276 in
  `objc2::exception::catch(AssertUnwindSafe(|| ...))`, mapping `Err` to
  `AudioError::Failed("the audio engine raised an exception")`. The
  workspace builds with unwinding panics, so `catch` works.

### M6. Held input can outlive a timed-out release

- Where: `crates/cli/src/input.rs:66-86`, `:95-107`;
  `crates/cli/src/killswitch.rs:101-108`.
- What happens: `release_all` gives up after 200 ms when the lock is held.
  The holder can be inside `CgEventBackend::post`, which now sleeps 30 ms
  and waits up to 500 ms for the main thread per input-source switch. In
  the panic hook the panicking thread itself may hold the lock (a panic
  inside `post`): nothing is released, and after M1's hang nothing will be.
  In the signal path the 2 s grace usually hides this.
- Fix: keep a copy of what is held outside the backend's lock (a second
  `Mutex<Vec<(PostTarget, HeldState)>>` in `SharedInput`, updated after
  each post and only ever locked to copy it). When `try_lock_for` fails,
  post the releases for that copy through a fresh `CgEventBackend::new()`.
  Raise `RELEASE_WAIT` in `killswitch.rs` to 800 ms so it covers one
  `on_main` wait.

### M7. `vsa doctor --request` exits while the microphone prompt is open

- Where: `crates/cli/src/doctor.rs:139` (`request_microphone(Duration::ZERO)`).
- What happens: the request is asynchronous and the process ends a few
  milliseconds later. Check: I expect the system to withdraw the prompt
  when the requesting process is gone, so the user never gets to answer.
- Fix: `request_microphone(Duration::from_secs(60))` as the last request,
  after printing "answer the microphone prompt".

## 5. Low

- **L1. Screenshots are not converted to sRGB.** `sck.rs:296-303` sets no
  colour space, so pixels arrive in the display's space (Display P3 on
  built-in panels) and are sent to the model as if sRGB. Colours shift
  slightly. Fix: `cfg.setColorSpaceName(kCGColorSpaceSRGB)`. Check that the
  bitmap info is still 8-bit BGRA afterwards.
- **L2. A first-run capture reports "timed out" instead of a permission
  error.** `sck.rs:165-169`: when the preflight is false and the system
  holds the completion handler while its prompt is open, the 2 s wait ends
  with `Failed`. Fix: when the preflight was false, map a timeout to
  `CaptureError::Permission`.
- **L3. `NonNull<CGEvent>` may be null for the tap-disabled pseudo
  events.** `tap.rs:60-82`. The type comes from objc2-core-graphics; the
  code never dereferences it on that path, which is the right handling.
  Keep it that way: read fields only after `is_tap_disabled`.
- **L4. The first key after a restore uses the ASCII source's table.**
  `layout.rs:419-425`: the restore closure does not rebuild the table; the
  rebuild arrives later with the notification. It matters only when the two
  sources sit on different layouts. Fix: `store(build_with_tis())` after
  `TISSelectInputSource` in the restore closure.
- **L5. `AXValue` is read for every listed text area.** `table.rs:116-125`.
  A walk copies the whole text of every `AXTextArea` (a long document, a
  terminal's scrollback) across processes to keep 200 characters. Fix: for
  text roles, leave `AXValue` out of the batch and read
  `AXNumberOfCharacters`, then `AXStringForRange` for the first 200
  characters, or skip the value when the count is large.
- **L6. `TISCopyCurrentASCIICapableKeyboardInputSource` may be the Japanese
  IME's own Romaji mode.** `layout.rs:387`. Users with only the Japanese
  input source get the IME's Latin mode, still an input method. Check that
  typed text passes through it unchanged (auto-correction off and on).
- **L7. `AXManualAccessibility` is set on every target, in dry runs too,
  and never cleared.** `imp.rs:454-460`. Electron apps keep their full
  accessibility tree (more memory and CPU) after `vsa` exits. Acceptable;
  say so in the README, or set it back to false in `Drop` for
  `AxElementSource`.
- **L8. Dry runs start the event tap.** `run.rs:229`, `tap.rs:144-147`. A
  first dry run (the README's offline demo) makes macOS ask for Input
  Monitoring. Fix: start the tap only when `plan.acts()` or when Input
  Monitoring is already granted (`permissions().input_monitoring`).
- **L9. Ctrl-C at "Type yes to start" takes 2 s.** `run.rs:440-442` does
  not race the prompt with the stop flag. Fix: `tokio::select!` with
  `stop.stopped()` as `TtyConfirmer::confirm` does.
- **L10. Permissions are checked after the "yes" and one at a time.**
  `run.rs:264` then `:300` (Screen Recording) then `:310` (Accessibility).
  A first live run costs three starts, each ending in a different error,
  each needing the terminal reopened. Fix: before `start_live`, call
  `permissions()` and all three requests, and print every missing grant at
  once.
- **L11. A comma in the checkout path breaks the link argument.**
  `build.rs:17`: `-Wl,` splits its value on commas. Fix: emit one
  `cargo:rustc-link-arg-bins=` line per word instead:
  `-Xlinker`, `-sectcreate`, `-Xlinker`, `__TEXT`, `-Xlinker`,
  `__info_plist`, `-Xlinker`, `<path>`.
- **L12. Captured frames cannot be inspected.** Nothing writes a frame to
  disk, so M3 and L1 cannot be checked with the built binary. Add
  `vsa capture --save DIR` (PNG per kept frame).
- **L13. `exec_async` closures abort on panic.** `layout.rs:307`,
  `mod.rs:65`: dispatch2's trampoline is `extern "C"`. Nothing in the
  closures panics today; keep them free of `unwrap` and indexing.

What the user will see for permissions (answering the Info.plist
question): run from a terminal, every prompt and every entry in System
Settings names the terminal app, not `vsa`: "Terminal would like to record
this computer's screen", "... receive keystrokes from any application",
"... control this computer using accessibility features", "... access the
microphone" (with the terminal's own usage text, not ours). The grants
belong to the terminal: every program started from it has them, they
survive rebuilding `vsa`, and Screen Recording and Input Monitoring need
the terminal to be quit and reopened. On macOS 15 the system repeats a
"bypass the private window picker" consent for the terminal from time to
time, and the menu bar shows the recording indicator while capturing. The
embedded `__TEXT,__info_plist` is read only when `vsa` itself is the
responsible process (started by launchd or another non-app parent): then
its `NSMicrophoneUsageDescription` prevents the privacy kill, and grants
are tied to the binary's ad-hoc signature, so they are lost at every
rebuild unless the binary is signed with a stable identity. Under tmux the
responsible process is whatever started the tmux server.

## 6. First hour on a Mac

Build the debug binary first: objc2 checks every message signature at run
time in debug builds, so a wrong binding panics with a clear message
instead of misbehaving. `V=./target/debug/vsa` below. Use Apple's Terminal
on a system set to Japanese for at least one pass.

1. Link and launch (5 min).
   - `cargo build -p vsa-cli 2>&1 | tail -20`: expect no undefined symbols
     (`_LMGetKbdType`, `_UCKeyTranslate`, `_TIS*`, `_AX*`,
     `_IsSecureEventInputEnabled`).
   - `otool -l $V | grep -B2 -A6 __info_plist` shows the section;
     `otool -L $V | grep -c framework` lists ScreenCaptureKit, AVFAudio,
     AVFoundation, AppKit, Carbon, ApplicationServices.
   - `$V doctor`: prints four permission lines and the display list; no
     prompt appears. `env | grep __CFBundleIdentifier` (for H1).
   - `printf 'press cmd+a\ntype "x"\n' | $V parse`: planned events.
2. Permissions (10 min).
   - `$V doctor --request`: three system dialogs name the terminal; note
     whether the microphone prompt stays after the command returns (M7).
     Grant all, quit and reopen the terminal, `$V doctor` shows all yes.
3. Capture (5 min).
   - `$V capture --seconds 10`: about 4 grabs a second, last grab under
     100 ms, 0 errors. Revoke Screen Recording and run it again: a
     permission message, not "timed out" (L2).
   - `$V capture --seconds 5 --capture cli`: works, slower.
   - `$V capture --seconds 600 &` then `leaks $!` after a minute: no growth.
4. Overlay and the main thread (10 min).
   - `$V run --mode guide --overlay --provider fake:demo --text t --fake-reply $'point 400 300 "here"\ncircle 700 400 60\nwait 8000\ndone "ok"'`:
     a marker with a label and a circle on the right display, click-through,
     above a full-screen app, on every Space; idle CPU under 1 %; the
     windows close at the end. Plug or unplug a display while it runs.
   - Is the overlay in the frames? Needs L12; until then add a temporary
     `eprintln!` of `mine.len()` and `own_windows` in `build_filter`:
     expect both equal to the number of displays (M3). On macOS 15.4 or
     later this is the check that decides H1 of round 1.
   - Kill switch: during the `wait 8000`, press Esc twice: "stopped", exit
     code 3 (`echo $?`). Repeat with Ctrl-C, and with two quick Ctrl-C.
5. Drive mode in TextEdit (15 min). Start each run, then click TextEdit
   during the 3 s countdown.
   - `$V run --live --no-confirm --provider fake:demo --text t --fake-reply $'type "hello world 0123456789 the quick brown fox jumps over the lazy dog"\npress return\npress cmd+a\ndone "ok"'`
     with the ABC layout: the text arrives complete and in order, Return
     adds a line, everything is selected.
   - The same with the Japanese IME in hiragana mode: the text must arrive
     as Latin letters. Then type yourself: do you get kana at once, and
     does the menu bar show the Japanese mode (H2.3)? Remove the last two
     commands (`type` then `done`) and look at the menu bar while the run
     ends (H2.1).
   - Without clicking TextEdit (leave the terminal in front): the run must
     refuse to start. On a Japanese system this is H1.
   - `--fake-reply $'wait 10000\npress cmd+a\ndone "ok"'` and switch the
     layout (ABC to French or Dvorak) during the wait: still select-all
     (M6 of round 1).
   - `--fake-reply $'hold shift\nwait 20000\ndone "ok"'`, then Ctrl-C: type
     in TextEdit afterwards, letters must be lower case (release on stop).
6. Background mode (10 min).
   - `$V run --mode background --live --no-confirm --target-app TextEdit --provider fake:demo --text t --fake-reply $'type "background text"\ndone "ok"'`
     while you keep typing in another app with the Japanese IME on: the
     text lands in TextEdit, your pointer and your input source do not
     change (H2.2).
   - The same without `--target-app`: which app does the warning name (M2)?
   - With Safari and with one Electron app (VS Code, Slack) as the target
     and a real provider: read the log for the table size and
     `truncated`; expect more than a handful of elements within 1 s.
7. Voice (5 min).
   - `$V run --voice --stt <spec> --provider fake:demo` on a terminal that
     never had microphone access: one prompt naming the terminal, then
     "listening". Repeat with Bluetooth headphones as the input: does the
     session survive its first seconds (M4)? Unplug wired headphones
     mid-session.

## 7. Checked and believed correct

- Hand-written externs: every signature, return type and framework.
  `UCKeyTranslate` (UInt16 code and action, UInt32 modifiers and keyboard
  type, `UniCharCount` as `usize`) in CoreServices; the TIS functions,
  `LMGetKbdType -> UInt8`, `IsSecureEventInputEnabled -> Boolean` in Carbon;
  the AX functions (`float` positions and timeout, `Boolean` as `u8`,
  `AXValueType` and the multiple-attribute options as `u32`,
  `AXError` as `i32`) in ApplicationServices; `pthread_main_np`; `tcflush`
  with `TCIFLUSH` 1 on macOS and 0 on Linux (matches libc 0.2.191). The
  `kTIS*` and `kAXTrustedCheckOptionPrompt` statics are pointer variables
  and are read as such. No struct layout or `CGFloat` difference between
  Apple Silicon and Intel: both are 64-bit, and positions go through
  `AXValueGetValue` into two `f64`s.
- `AXUIElementCopyMultipleAttributeValues`: options 0 (no stop on error),
  the array owned under the create rule even on error, elements retained
  before the array is dropped, element and `AXValue` type ids checked
  before use, the error placeholder (`kAXValueAXErrorType` = 5) decoded
  with `AXValueGetValue` into an `i32`, `kAXErrorCannotComplete` counted,
  `kCFNull` and unknown types mapped to "present, unused", a short array
  padded. The messaging timeout is set once on the system-wide element
  before the first call.
- `run_main_queue`: `CFRunLoopRunInMode(default, 0.1, false)` slices on the
  main thread. The default mode of the main run loop is never empty (it
  stands for the main dispatch queue) and a block on the main queue wakes
  it at once, so `on_main` round trips cost well under a millisecond, the
  idle cost is ten wake-ups a second, and `until` is seen within 100 ms.
  No `dispatch_main`. The overlay's `nextEventMatchingMask` wait services
  the same queue.
- Waking the overlay: `postEvent:atStart:` is the documented way to post
  from another thread; the event is created inside an autorelease pool on
  the posting thread; type application-defined, subtype 0, `data1` checked
  only after the type; the waker is installed after `finishLaunching` and
  removed before the windows close; messages pushed earlier are found by
  the first drain; a wake-up between drain and sleep is not lost.
- Keyboard layout: built on the main thread only; the table comes from
  `TISCopyCurrentKeyboardLayoutInputSource` (which has `uchr` data even
  with an input method active) merged with the ASCII-capable layout;
  borrowed properties are tied to the source's lifetime and copied out;
  modifier state is `shift = 2`, `option = 8` (the `>> 8` form); a fresh
  dead-key state per call; the observer is a plain function on the
  distributed centre with the Carbon notification name, registered once
  from the main thread, the same centre and name as the Swift reference.
- Event tap: creation, the callback's panic guard, re-enable from the
  callback and from the loop, `CFMachPortIsValid` and `CGEventTapIsEnabled`
  every 0.2 s slice, "finished at once" treated as lost with no spin,
  `on_lost` called once on the tap thread after the loop (it only triggers
  the stop flag, so the join in `Drop` cannot deadlock), teardown order.
  Events posted to the HID tap carry the tag in field 42, so the tap can
  tell them from the user's.
- ScreenCaptureKit: a handler that fires after the 2 s timeout finds its
  channel closed, drops the retained object and returns; the block and its
  captured sender are kept alive by the framework's copy, so nothing is
  written into freed state. `owningApplication` is handled as optional.
  Geometry is re-read on every filter rebuild. Bitmap parsing covers byte
  order, alpha position, row padding and refuses float or non-8-bit
  formats; alpha is forced to 255. The pyobjc reference waits for the same
  two handlers from a plain thread in a command-line process.
- Microphone: the permission block is copied by AVFoundation and a late
  answer after the timeout is harmless; a nil tap format is the documented
  way to use the bus format; interleaved and planar float data are read
  with the right pointer count, length and stride; the observer token is
  removed on both exits; the stream ends when the last copy of the tap
  block is released.
- Overlay: `catch` sits directly around each AppKit call, including inside
  `drawRect:`, so no exception unwinds through AppKit's frames and no Rust
  panic can start inside the overrides (`try_borrow` only). The workspace
  profile keeps unwinding panics, which `catch` needs. `define_class!`
  ivars, `initWithFrame:` through `super`, `isFlipped` and `drawRect:`
  signatures are right. `wait_seconds` is clamped to 0..1 s and cannot
  spin. `on_windows_changed` runs on the main thread and only sets a flag.
- Shutdown and signals: tokio's signal handling does the work on a runtime
  thread, never in the handler, whichever thread received the signal;
  releases are posted from that thread with `CGEventPost`, which is safe
  off the main thread; the shared-input lock is taken with a bounded
  `try_lock`, so the signal path cannot deadlock on the executor; the
  backend is dropped (and the input source restored) while the main thread
  still services its queue; a second signal exits with code 3 after the
  releases. `tcflush(0, TCIFLUSH)` runs only on a terminal.
- `Info.plist`: the `-sectcreate` argument reaches the linker as intended
  for paths without commas, applies to the `vsa` binary only, and survives
  `strip = true`.
