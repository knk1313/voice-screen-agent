# Round 1 review: macOS platform code

Scope: `crates/macos`, `crates/macos-ax`, `crates/overlay`, and how
`crates/cli` drives them. Read in full and compared with the Freefall Swift
client and pyobjc code, and with the crate sources in `~/.cargo/registry`
(objc2 0.6.5, objc2-* 0.3.2, block2 0.6.2, dispatch2 0.3.1,
core-foundation 0.10.1). Nothing was run: every finding is from reading.

Overall: the FFI is careful. Ownership (Create/Copy/Get), struct layouts,
constants and callback lifetimes all check out, and the input, tap and layout
code is a faithful port of the Swift reference. I found no bug that I can
prove crashes or never works. The real risks are in behaviour the references
do not cover: the overlay leaking into screenshots, the accessibility walk's
time budget, permissions on a first run, and long-running threads without
autorelease pools.

Severity: critical = crash, UB or never works; high = wrong in the common
case; medium; low. "Check" marks what a person should confirm on a Mac.

## Critical

None found. Two things would be critical if an assumption fails, so confirm
them first on a Mac: M1 (Core Graphics must be initialised before
`SCContentFilter`) and M2 (the `CGPreflightScreenCaptureAccess` gate).

## High

### H1. The overlay appears in the agent's own screenshots on macOS 15.4+

- Where: `crates/overlay/src/imp.rs:219` (`setSharingType(None)`),
  `crates/macos/src/imp/sck.rs:136-176` (`build_filter`), `:28` (`FILTER_TTL`),
  `crates/macos/src/cli_grab.rs` (whole grabber).
- What happens: since macOS 15.4, ScreenCaptureKit captures windows whose
  sharing type is `none`; Apple's reply is that no public API prevents
  capture (<https://developer.apple.com/forums/thread/792152>). So only the
  content filter keeps the overlay out.
  - `CliGrabber` cannot filter. With `--overlay --capture cli` every frame
    shows the marker and pills. The change gate then fires on our own state
    line, and `wait_change_after` is satisfied by the overlay, not the app.
  - `ScreenshotGrabber` builds the filter from `content.applications()`
    matched by pid. The first filter is usually built before the overlay
    windows exist, and it is reused for 5 s. Whether an unbundled binary is
    listed in `applications` at all is unverified (the Swift reference does
    the same match, but from a bundled app).
- Fix:
  1. In `build_filter`, also collect our own windows and exclude them when
     the app match is empty:
     `content.windows()` filtered by
     `w.owningApplication().is_some_and(|a| a.processID() == own)`, then
     `SCContentFilter::initWithDisplay_excludingWindows` (only possible when
     `exclude_bundle_ids` is empty; otherwise keep the app form).
  2. Rebuild the filter when our on-screen window count changes: store
     `on_screen_windows().iter().filter(|w| w.pid == own).count()` with the
     cached filter and compare in `filter()` (one cheap window-list call per
     grab), instead of waiting out the 5 s TTL.
  3. In `vsa-cli`, refuse `--overlay` with the `screencapture` grabber, or
     say clearly that the model will see the overlay.
- Check: on macOS 15.4+, run with `--overlay`, save a few frames, and look
  for the marker. Print `content.applications()` pids and confirm ours is
  there.

### H2. The accessibility walk's 250 ms budget truncates tables in real apps

- Where: `crates/macos-ax/src/table.rs:37-46` (`WalkLimits::default`),
  `:253-296` (`walk`), `:221-249` (`candidate`).
- What happens: every listed node costs 11 cross-process calls (role,
  subrole, position, size, title, description, placeholder, identifier,
  value, enabled, children) and every other node 3. At roughly 0.1 ms per
  call in a fast native app, 250 ms covers a few hundred nodes. Safari,
  Xcode, Finder and any Electron app have thousands, so the depth-first walk
  stops inside the first window and the table lists only what came first.
  The reference walks 4000 nodes with no time limit
  (`LiveSupport.swift` `collect`).
- Fix, in order of value:
  1. Fetch a node's attributes in one call with
     `AXUIElementCopyMultipleAttributeValues(element, CFArrayRef attributes, 0, &values)`
     (missing attributes come back as an `AXValue` of type
     `kAXValueAXErrorType` = 5; skip those). This cuts the calls per node
     from 11 to 1.
  2. Raise `max_time` to about 1 s. The read already runs in
     `spawn_blocking`.
  3. Put `AXFocusedWindow` and `AXMainWindow` first in `app_windows`, and
     skip a subtree whose frame does not intersect the frame's display.
- Check: log `cut_short`, nodes seen and elapsed time for Safari, Finder and
  one Electron app.

## Medium

### M1. `ScreenshotGrabber` depends on someone else having initialised Core Graphics

- Where: `crates/macos/src/imp/sck.rs:118-134`, `:167-174`.
- What happens: in a command line tool, creating an `SCContentFilter` before
  Core Graphics is initialised aborts with
  `Assertion failed: (did_initialize), function CGS_REQUIRE_INIT`; calling
  `CGMainDisplayID()` first avoids it
  (<https://developer.apple.com/forums/thread/743615>). Today
  `wiring::grabber` calls `displays()` (which calls `CGMainDisplayID`) before
  it builds the grabber, so this holds by accident.
- Fix: call `let _ = CGMainDisplayID();` at the top of
  `ScreenshotGrabber::new`.

### M2. Permission preflights are hard gates, and nothing ever asks for access

- Where: `sck.rs:126`, `input.rs:66`, `apps.rs:174-181`,
  `crates/cli/src/doctor.rs`.
- What happens: `ScreenshotGrabber::new` and `CgEventBackend::new` fail when
  `CGPreflight…Access()` is false. Nothing calls
  `CGRequestScreenCaptureAccess` or `CGRequestPostEventAccess`, so on a first
  run the terminal is not in the System Settings lists and the user has to
  add it by hand. If the preflight is wrong for a tool run under a terminal
  (I am not sure it is always right), capture never starts even though
  ScreenCaptureKit would work; the pyobjc reference does not preflight, it
  tries and reports the error.
- Fix: when a preflight is false, call the matching `CGRequest…Access()` once
  (it registers the responsible app and shows the prompt), then return the
  permission error. For screen capture, treat the preflight as a hint: try
  `shareable_content()` once and trust its error (`-3801`). Add both request
  calls to `vsa doctor --fix` or similar.
- Check: on a Mac where Terminal has Screen Recording, print
  `CGPreflightScreenCaptureAccess()` from the `vsa` binary.

### M3. No autorelease pool on the capture thread and other long-lived threads

- Where: `crates/capture` thread calling `ScreenshotGrabber::grab`
  (`sck.rs:277`); `tap.rs:112` (`run_tap`); `mic.rs:138` (`run_engine`);
  the `frontmost_app` closure on tokio workers (`run.rs:399`).
- What happens: these are plain Rust threads. Anything a framework
  autoreleases on them is freed only when the thread exits. objc2 avoids
  most autoreleases for return values, but ScreenCaptureKit, AppKit and
  Foundation autorelease internally. At 4 grabs a second for hours this is
  an unbounded, slow leak.
- Fix: wrap the body of `grab` (and `build_filter`), each iteration of the
  tap loop, and `find_running` / `frontmost_app` in
  `objc2::rc::autoreleasepool(|_| …)`, as the overlay loop already does.
- Check: run `vsa capture --seconds 600` and watch memory in Activity
  Monitor or `leaks`/`heap`.

### M4. Microphone: first-run and denied cases are not handled

- Where: `mic.rs:40-49`, `:138-157`; `apps.rs:161-172`.
- What happens: only `Denied`/`Restricted` is checked. With `NotDetermined`
  the engine starts, the system prompt appears, and the stream delivers
  silence until the user answers; if they deny, it stays silent with no
  error. When the format comes back with rate 0 the error says "no usable
  audio input device", which hides a permission problem. The reference asks
  first with `AVCaptureDevice.requestAccess(for: .audio)`.
- Fix: in `MicSource::start`, when the status is `NotDetermined`, call
  `AVCaptureDevice::requestAccessForMediaType_completionHandler` (add the
  `block2` feature to `objc2-av-foundation`), wait for the answer on a
  channel with a 60 s timeout, and return `AudioError::Permission` on no.
- Also: nothing observes `AVAudioEngineConfigurationChangeNotification`.
  Plugging in headphones stops the engine and the stream goes quiet for
  good. Either observe it and restart, or end the stream so the caller sees
  it (low).

### M5. Typed text goes through the active input method

- Where: `input.rs:178-199` (`unicode`).
- What happens: `CGEventKeyboardSetUnicodeString` events are still key
  events. With a Japanese (or any composing) input method active, the text
  is treated as typing and can be composed into kana or left in an
  uncommitted composition. The references share this; it is listed because
  it is the common case on a Japanese Mac. I have not confirmed how the
  current macOS IME treats these events.
- Fix options: prefer the AX insert path where it exists (already done in
  background mode); for drive mode, select the ASCII-capable source on the
  main thread before typing and restore it after
  (`TISCopyCurrentASCIICapableKeyboardInputSource` + `TISSelectInputSource`),
  or paste through the pasteboard for long text.
- Check: with the Japanese IME in hiragana mode, run
  `type "hello world"` into TextEdit in drive mode.

### M6. The keyboard layout table is not refreshed without the overlay

- Where: `layout.rs:219-226` (`request_main_rebuild`), `:229-262`
  (`stroke_for`); `crates/cli/src/main.rs:32`, `:67-70`.
- What happens: without `--overlay` the main thread sits in
  `rt.block_on` and never services the main dispatch queue. The first stale
  lookup queues a rebuild that never runs, `pending` stays true, and every
  later lookup uses the table built at startup. Switching layout mid-run
  then sends wrong key codes (`cmd+a` on AZERTY becomes `cmd+q`, the case
  the module comment warns about). With the overlay, the first key after a
  switch still uses the old table, because the stale path does not wait.
- Fix: in the no-overlay path run the async work on a worker thread and let
  the main thread loop on `CFRunLoop::run_in_mode(default, 0.25, false)`
  until the worker finishes (same shape as the overlay path). In
  `stroke_for`, when the table is stale and a rebuild was requested, wait a
  short time (about 100 ms) for it before answering.

### M7. A dead tap makes the tap thread spin and the kill switch silent

- Where: `tap.rs:163-165`.
- What happens: the result of `CFRunLoop::run_in_mode` is ignored. If the
  tap's mach port is invalidated (window server restart, permission
  revoked), the mode has no sources, the call returns `Finished` at once,
  and the loop burns a core while Esc twice no longer works. Nobody is told.
- Fix: if the result is `CFRunLoopRunResult::Finished`, or
  `!CFMachPort::is_valid(&tap)`, sleep 200 ms and report it once through a
  shared flag that `vsa-cli` turns into `StopFlag::trigger("input tap lost")`
  in acting modes.
- Note (not fixable here): while Secure Input is on (a focused password
  field, or Terminal's Secure Keyboard Entry) taps receive no key events,
  so Esc twice does not stop the agent. Say so in the start-up line.

### M8. Hit-test refinement and node reads have no time bound

- Where: `crates/macos-ax/src/plan.rs:111-144` (`deepest_at`),
  `imp.rs:39` (`MESSAGING_TIMEOUT_S`), `table.rs:263-270`.
- What happens: a click on web or Electron content usually hits an
  `AXGroup`, so `deepest_at` walks up to 3000 nodes with 5 calls each
  (position, size, role, subrole, children) and no deadline: seconds per
  click. The walk's deadline is only checked between nodes, and one node can
  take 11 calls of up to 1 s each when the app hangs.
- Fix: pass a deadline (about 300 ms) into `deepest_at` and return the best
  node so far; in `walk`, stop reading a node as soon as one call fails with
  `kAXErrorCannotComplete` (-25204), and count a few of those as "app not
  answering" for the whole read.

### M9. `CliGrabber` cannot tell a denied capture from a real one

- Where: `cli_grab.rs:68-78`, `:104-136`.
- What happens: without Screen Recording, `screencapture` still succeeds on
  current macOS and writes the wallpaper and menu bar without app windows.
  The grabber reports success and the model plans against an empty desktop.
- Fix: in `CliGrabber::new`, check `CGPreflightScreenCaptureAccess()` (behind
  the platform module) and return `CaptureError::Permission`, with the same
  request call as M2.

### M10. Objective-C exceptions end the process

- Where: `mic.rs:177-186` (`installTapOnBus`, `startAndReturnError`),
  `overlay/src/imp.rs` (window and view calls), `sck.rs`.
- What happens: objc2 does not catch exceptions unless asked. AVAudioEngine
  raises `NSException` for a format mismatch (for example the input device
  changes between `outputFormatForBus` and `installTap`). With
  `panic = "abort"` that kills the run while keys may be held.
- Fix: enable objc2's `exception` feature and wrap the engine set-up in
  `objc2::exception::catch(|| …)`, mapping an exception to
  `AudioError::Failed`. The other call sites are low risk.

### M11. Fast typing has no pacing

- Where: `input.rs:178-199`; `crates/act/src/executor.rs:159`.
- What happens: a long `type` posts up to 100 down/up pairs back to back.
  The pyobjc backend sleeps 4 ms after each chunk (`quartz.py`, `unicode`);
  the Swift poster does not. Some apps drop or reorder chunks at full speed.
- Fix: `std::thread::sleep(Duration::from_millis(4))` after the key-up in
  `unicode`, or a `Sleep { ms: 4 }` between chunks in the plan.
- Check: type 500 characters into TextEdit, Safari's address bar and a
  terminal, in drive and background mode.

### M12. Display geometry is read once

- Where: `wiring.rs:123-125`, `sck.rs:58-61`, `:277-283`.
- What happens: the grabber keeps the `DisplayGeometry` from start-up. A
  resolution or arrangement change leaves a wrong mapping (clicks land off
  target); an unplugged display gives `NoDisplay` on every grab.
- Fix: in `grab`, when a filter is rebuilt, refresh with
  `displays::geometry(self.display.display_id)` and return the new geometry
  from `display()`; the capturer should re-read `grabber.display()` per
  frame rather than once.

## Low

### L1. The overlay loop wakes 30 times a second when idle
`overlay/src/imp.rs:36`, `:110-124`. It works, but costs a little CPU and
keeps the process from napping for a session of hours. Fix: wait up to
250 ms when the scene has no pending expiry and the queue is empty, and have
`OverlayHandle::push` call `CFRunLoopWakeUp(CFRunLoopGetMain())` (plain
CoreFoundation, safe from any thread) so messages are still drawn at once.

### L2. Usage descriptions for a bare binary
Under Terminal or iTerm the terminal is the responsible process and its
`NSMicrophoneUsageDescription` applies. Started another way (launchd, a
scheduler, some editors' terminals) the process is killed at first
microphone use because the binary has no Info.plist. Fix: embed one with
`cargo:rustc-link-arg=-Wl,-sectcreate,__TEXT,__info_plist,<path>` from a
`build.rs` in `vsa-cli` (`CFBundleIdentifier`, `NSMicrophoneUsageDescription`).

### L3. ScreenCaptureKit is linked strongly
`objc2-screen-capture-kit` adds a normal framework link, so the binary does
not launch before macOS 12.3. The run-time class check in `sck.rs:119` then
covers 12.3 to 13. Fine if the README says "macOS 14 or later"; otherwise
weak-link with `-Wl,-weak_framework,ScreenCaptureKit`.

### L4. Running-app lists go stale without a main run loop
`apps.rs:31-46`. `NSWorkspace.runningApplications` only updates when the
main run loop runs. `find_app` at start-up is fine; `running_app_bundle`
(used by `open` for an app that was started later) can miss it in the
no-overlay path. The M6 fix (run loop on main) also fixes this.

### L5. Dead keys enter the layout table
`layout.rs:104-128`, `keycodes.rs:137-168`. With `kUCKeyTranslateNoDeadKeysMask`
a dead key returns its own accent, so `´`, `` ` ``, `ˆ`, `˜`, `¨` map to
Option+key strokes that start a dead-key state in the target app instead of
typing the character. Same as the reference. Fix: call `UCKeyTranslate` a
second time without the mask and drop the entry when `dead != 0` afterwards.

### L6. The CGEvent layout fallback is unverified and nearly unreachable
`layout.rs:173-194`. It runs only when no one warmed the table on the main
thread. It covers the plain layer only, and I could not confirm that
`CGEventKeyboardGetUnicodeString` on a freshly created event is safe off the
main thread on macOS 14+ (the pyobjc reference uses
`NSEvent.eventWithCGEvent` instead). Check on a Mac or remove the path and
fail with a clear error.

### L7. `app_windows` has fewer fallbacks than the reference
`table.rs:204-218` versus `AX.swift` `allWindows`. Missing: the focused
element's `AXWindow`, and `AXWindow` children of the application. Apps whose
windows sit on another Space can return no table. Add both.

### L8. Chromium and Electron apps expose little without opt-in
Not in the reference either. Setting `AXManualAccessibility` (Electron) or
`AXEnhancedUserInterface` (Chrome) to true on the application element in
`AxElementSource::new` makes their trees readable. Check that it does not
change the app's behaviour before adopting it.

### L9. A grab can hold the capture thread for 10 s
`sck.rs:25`. A filter rebuild plus a capture each wait up to 5 s, and
`Capturer` joins on drop. Use 2 s, and skip the join after a short wait on
shutdown.

### L10. `screencapture -R` with negative origins
`cli_grab.rs:21-37`. `-R-1440,0,1440,900` is the attached form, so option
parsing is fine; confirm on a Mac with a display left of or above main that
the rectangle is honoured.

### L11. Linear resampling without a low-pass
`dsp.rs:66-101`. 48 kHz to 16 kHz aliases content above 8 kHz into the
speech band. Usually harmless for speech-to-text; average each group of
three samples before decimating if recognition is poor.

### L12. Request calls for accessibility in drive mode
`run.rs:331` prompts for Accessibility only in background mode. Drive mode
fails in `CgEventBackend::new` with text only. Call `is_trusted(true)` for
both acting modes.

## Checks to run first on a Mac

1. `cargo build` (first real link): confirm `Carbon`, `CoreServices` and
   `ApplicationServices` resolve `LMGetKbdType`, `UCKeyTranslate`, the TIS
   and AX symbols.
2. `vsa doctor`, then `vsa capture --seconds 10` (M1, M2).
3. `vsa run --overlay` in guide mode: do the windows draw with the custom
   loop, on every display, above a full-screen app, and stay out of frames
   (H1)?
4. Drive mode in TextEdit: click, drag, scroll direction, `press cmd+a`,
   `type` with the Japanese IME on (M5, M11); Esc twice stops it.
5. Background mode against Safari and Finder: table size and timing (H2),
   `press #N`, `type #N`, a click on web content (M8).
6. `--voice` on a terminal that has never had microphone access (M4).

## Checked and believed correct

- CoreFoundation ownership everywhere: TIS `Copy` results wrapped at +1,
  `TISGetInputSourceProperty` borrowed and copied out, AX `Copy`/`Create`
  results wrapped under the create rule even on error, array elements
  retained under the get rule, `kAXTrustedCheckOptionPrompt` retained.
  No double release or leak found in the loops.
- Event tap: listen-only session tap, head insert; mask values; re-enable on
  `0xFFFFFFFE`/`0xFFFFFFFF`; callback signature matches
  `CGEventTapCallBack` in objc2-core-graphics; `TapState` outlives the tap
  (disabled, source removed, both invalidated, then dropped); panics are
  caught before returning to Quartz; stop by flag with 0.2 s slices and join
  cannot deadlock; a refused tap maps to `InputError::Permission`.
- Constants: event types, `CGEventField` 1 (click state), 9 (keycode), 42
  (user data), 91 and 92 (window under pointer), modifier flag masks, every
  named key code and modifier code, `kUCKeyActionDown`, the no-dead-keys
  mask, UC modifier bytes, AX value types 1 and 2, `-3801`, the `BGRA`
  FourCC, bitmap-info masks and alpha cases.
- Posting: private-state source with the tag on source and event, zero
  suppression interval, `set_flags` then post, click state on down and up,
  window-number fields only for per-process targets, key up with the stroke
  it went down with, UTF-16 length for unicode strings, scroll in line units
  with wheel1 = dy and wheel2 = dx, location set. All match
  `EventPoster.swift`.
- `UCKeyTranslate` declaration and arguments (keyboard type from
  `LMGetKbdType`, aligned copy of the `uchr` data, 4-unit buffer), the layer
  scan order, and the merge of the ASCII-capable layout.
- ScreenCaptureKit: block types match the generated signatures; blocks are
  heap blocks (`RcBlock`) and the framework copies them; results are
  retained inside the handler before it returns; both waits have timeouts;
  denial maps to a permission error; the class check covers macOS 13.
- Pixels: bytes-per-row padding handled, byte order and alpha position
  decoded from the image's own bitmap info, alpha forced to 255, short
  buffers rejected. The image's real size is used, so the mapping stays
  right if the system returns a different size.
- Coordinates: Quartz global points throughout `vsa-macos` and `vsa-macos-ax`
  (displays, cursor, window bounds, AX frames, event positions); the only
  AppKit conversion is `screens_from_appkit`, which uses `NSScreen.screens[0]`
  for the flip and handles negative origins; Retina is handled by mapping to
  points; the overlay view is flipped so local = global minus screen origin.
- Microphone: tap installed with the node's own output format, zero-rate and
  channel-count guards before `installTap`, planar and interleaved float
  both handled, block kept alive by the engine and released after
  `removeTapOnBus`, the engine thread stops when the stream is dropped, a
  full queue drops chunks instead of blocking the audio thread.
- Accessibility: hand-written extern signatures (`float` positions, `Boolean`
  as `u8`, `AXValueType` as `u32`), type-ID checks before treating a value as
  an element or `AXValue`, `CGPoint`/`CGSize` layouts, the process-wide
  messaging timeout through the system-wide element, secure fields detected
  by role or subrole and never read or descended into, stale handles
  failing soft, `AXPress`/`AXConfirm`/`AXCancel` only when the element lists
  the action, `AXFocused`, `AXSelectedText` then `AXValue` with read-back.
  `Send`/`Sync` on `AxRef` is justified.
- Overlay: borderless, non-opaque, clear background, ignores the mouse,
  screen-saver level, joins all Spaces, stationary, full-screen auxiliary,
  accessory activation policy, `releasedWhenClosed` off before any close.
  The loop has an autorelease pool per iteration, draws through
  `displayIfNeeded`, services the main run loop (so the main dispatch queue
  runs), and rebuilds windows when screen frames change. `define_class!`
  overrides have the right signatures; the handle never touches AppKit.
- Subprocesses: `open`, `say` and `screencapture` are run by absolute path
  with argument vectors, no shell; text for `say` goes on stdin; every child
  is waited for, with a timeout and kill where it can hang; `say` is killed
  on a new utterance and on drop.
- CLI threading: `warm_keyboard_layout` runs on the main thread before the
  runtime; with the overlay the agent runs on a worker and the main thread
  runs AppKit; `quit` is always sent when the worker's future ends.
