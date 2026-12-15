# First hour on a Mac

Nothing in this repository has run on a Mac yet. The macOS crates are only
type-checked for `aarch64-apple-darwin`. This is the ordered plan for the
first hour on a real machine. It merges the checks from both macOS reviews
(`docs/review/round1-macos.md`, "Checks to run first on a Mac", and
`docs/review/round2-macos.md`, section 6), updated for the round-2 fixes.
Each step names the finding it confirms in brackets. Stop at the first
step that fails badly: later steps build on it.

Set-up:

- Build the debug binary. In debug builds objc2 checks every message
  signature at run time, so a wrong binding panics with a clear message
  instead of misbehaving.
- `V=./target/debug/vsa`, and `P="cargo run -q -p vsa-macos --example mac_probe --"`
  for library probes the CLI does not show (the frontmost app, the host
  terminal, activation, typing outside a run, one saved screenshot).
- Use Apple's Terminal on a system whose language is Japanese for at least
  one pass, with the Japanese input method (Kotoeri, hiragana mode)
  installed. Have TextEdit open with an empty document.

## 1. Link and launch (5 min)

1. `cargo build -p vsa-cli 2>&1 | tail -20`. Expect no undefined symbols
   (`_LMGetKbdType`, `_UCKeyTranslate`, `_TIS*`, `_AX*`,
   `_IsSecureEventInputEnabled`, `_proc_pidinfo`) and the objc2 exception
   helper compiled. [round 1: link; M5]
2. `otool -l $V | grep -B2 -A6 __info_plist` shows the section.
   `otool -L $V | grep framework` lists ScreenCaptureKit, AVFAudio,
   AVFoundation, AppKit, Carbon, ApplicationServices, CoreServices.
3. `$V doctor`. Expect four permission lines and the display list, and no
   prompt.
4. `env | grep -E '__CFBundleIdentifier|TERM_PROGRAM'` in each terminal you
   use (Terminal, iTerm2, VS Code, Ghostty, inside tmux). Note the values.
   [H1]
5. `$P apps 3`. Expect `host terminal:` to name this terminal with its
   bundle identifier (`com.apple.Terminal`, not the name `ターミナル`), also
   inside tmux started from it if the parent chain reaches it, and `none`
   over ssh. `frontmost:` is the terminal; `default target:` is the app
   behind it. [H1, F1]
6. `printf 'press cmd+a\ntype "x"\n' | $V parse`. Expect the planned
   events.

## 2. Permissions (10 min)

1. `$V doctor --request`. Expect three system dialogs that name the
   terminal, not `vsa`, then the microphone prompt; the command waits up
   to 60 s for that answer and prints it. [M7]
2. Grant everything, quit and reopen the terminal, and run `$V doctor`.
   Expect every line to be yes.
3. `$P perms`. Expect `nothing missing`. Revoke Accessibility and Input
   Monitoring and run it again. Expect both to be listed in one go, each
   with its System Settings pane. Then start a live run
   (`$V run --live --provider fake:demo --text t --fake-reply 'done "ok"'`):
   it must name both at once and stop before "Type yes to start". [L10]
4. With Input Monitoring revoked, run the dry-run demo of the README
   (`$V run --provider fake:demo --text t --fake-reply 'done "ok"'`).
   Expect "kill switch off in this dry run" and no Input Monitoring prompt.
   [L8]

## 3. Capture (5 min)

1. `$V capture --seconds 10 --save /tmp/frames`. Expect about 4 grabs a
   second, the last grab under 100 ms, no errors, and one
   `frame-NNNNNN.jpg` per kept frame in `/tmp/frames` (what the planner
   gets). [L12]
2. `$P grab /tmp/shot.png` and open it. Expect the display under the
   pointer at 1280 px, with the pointer drawn and correct colours. Compare
   a saturated red or green with the screen. The colours must not be
   shifted towards P3 (oversaturated). [L1] Also check that the bitmap is
   still read (no "unsupported screenshot pixel format" error).
3. Revoke Screen Recording for the terminal, then run
   `$V capture --seconds 5` and `$P grab /tmp/x.png`. Expect a permission
   message, not "timed out". [L2]
4. `$V capture --seconds 5 --capture cli`. Expect it to work, but slower.
   With a second display left of or above the main one, move the pointer
   there and repeat. The frame must show that display (`screencapture -R`
   with a negative origin). [round 1: L10]
5. `$V capture --seconds 600 &`, then after a minute run `leaks $!`.
   Expect no growth. Then run `kill %1`.

## 4. Overlay and the main thread (10 min)

1. Run this:

   ```sh
   $V run --mode guide --overlay --provider fake:demo --text t \
     --fake-reply $'point 400 300 "here"\ncircle 700 400 60\nwait 8000\ndone "ok"'
   ```

   Expect a marker with a label and a circle on the right display. The
   overlay is click-through, sits above a full-screen app and shows on
   every Space. Idle CPU stays under 1 %. The windows close at the end.
   Plug in or unplug a display while it runs. [round 1: H1, H3, M12]
2. Is the overlay in the frames? While the step-1 command runs, run
   `$V capture --seconds 5 --save /tmp/o` (or `$P grab /tmp/o.png`) from a
   second terminal and open the frames. That capture runs in another
   process, so it shows whether this macOS captures `sharingType = none`
   windows at all (expected on 15.4 or later). The run's own grabber
   excludes them by window, by app, or refuses after three attempts with
   "our own overlay windows are not listed by ScreenCaptureKit". If a
   guide run with `--overlay` prints that error, M3's fallback fired: note
   the macOS version. [M3, L12, round 1: H1]
3. Kill switch. During the `wait 8000`, press Esc twice. Expect
   "stopped" and exit code 3 (`echo $?`). Repeat with Ctrl-C, and with two
   quick Ctrl-C. Repeat with Ctrl-Z: expect "Ctrl-Z: the run is stopped and
   held input released", the shell's job-stopped message, and after `fg`
   the run ends with exit code 3. Repeat with Ctrl-\ (SIGQUIT): the
   release line, then the process quits. [F13]

## 5. Drive mode in TextEdit (15 min)

Start each run, then click TextEdit during the 3 s countdown.

1. Run this with the ABC layout:

   ```sh
   $V run --live --no-confirm --provider fake:demo --text t \
     --fake-reply $'type "hello world 0123456789 the quick brown fox jumps over the lazy dog"\npress return\npress cmd+a\ndone "ok"'
   ```

   Expect the text complete and in order, Return to add a line, and
   everything selected. [round 1: M11]
2. The same with the Japanese input method in hiragana mode. Expect the
   text as Latin letters, not kana and not an open composition. [round 1:
   M5]
3. Right after that run ends, type into TextEdit yourself. Expect kana at
   once (the switch was given back when the command ended or at the
   latest 400 ms after the last text event), and the menu bar to show the
   Japanese mode. If the menu bar shows the Japanese mode but you get
   Latin letters until you click elsewhere, restoring a CJK input mode
   does not take on this macOS (H2.3). Note it: the fallback is typing
   through the pasteboard. [H2.1, H2.3, L4]
4. Run `--fake-reply $'type "abc"\nwait 10000\ndone "ok"'` and watch the
   input menu during the wait. Expect it back on the Japanese mode within
   half a second of the text, not after 10 s. [H2.1]
5. `$P type "kana test"` with hiragana selected, then type yourself. Expect
   the same as in item 3. With only the Japanese input source installed (no
   ABC), check whether the text passes through the IME's Romaji mode
   unchanged, with live conversion and auto-correction on and off. [L6]
6. Leave the terminal in front (do not click TextEdit). Expect the run to
   refuse to start, naming the terminal. On a Japanese system this is the
   localized-name case. Inside tmux, expect a refusal too ("cannot tell"
   counts as the terminal). [H1, F2]
7. Run `--fake-reply $'press cmd+tab\ntype "y"\npress return\ndone "ok"'`
   after starting from the terminal (so the terminal is the previous app).
   Expect `press cmd+tab` to ask or run, and the `type` and `press return`
   that would land in the terminal to be denied with "this would go into
   the terminal that runs vsa". [F3, L5]
8. During `--fake-reply $'wait 10000\ntype "x"\ndone "ok"'`, click into a
   password field (Safari's login page, or Terminal with Secure Keyboard
   Entry on) so Secure Input turns on. Expect "Secure Input is on" and the
   `type` to be skipped with that reason. [F5]
9. Run `--fake-reply $'wait 10000\npress cmd+a\ndone "ok"'` and switch the
   layout (ABC to French or Dvorak) during the wait. Expect select-all
   anyway. [round 1: M6]
10. Run `--fake-reply $'hold shift\nwait 10000\nwait 10000\ndone "ok"'`,
   then press Ctrl-C. Expect "released: shift". Type in TextEdit
   afterwards. Expect lower-case letters (the hold was released on stop).
   [round 1: H2, L7]
11. Click, drag and scroll on a TextEdit document with
   `--fake-reply $'click 300 300\ndrag 300 300 500 300\nscroll 300 300 0 3\ndone "ok"'`.
   Expect the selection to follow the drag and the scroll to go down.
   [round 1: drive basics]

## 6. Background mode (10 min)

1. Run this while you keep typing in another app with the Japanese input
   method on:

   ```sh
   $V run --mode background --live --no-confirm --target-app TextEdit \
     --provider fake:demo --text t --fake-reply $'type "background text"\ndone "ok"'
   ```

   Expect the text to land in TextEdit through accessibility, while your
   pointer and your input source stay as they are. If the run falls back
   to posting events while hiragana is active, expect the command to fail
   with "the active input method would compose this text" and the
   keyboard to be left alone. [H2.2]
2. The same with `$P type-to <TextEdit pid> "abc"`, hiragana selected.
   Expect "refused: ... would compose this text". With ABC selected,
   expect the text in TextEdit even though it is not in front.
3. The same as item 1 without `--target-app`, typed in the terminal, and
   click TextEdit during the 3 s countdown. Expect "target app: TextEdit".
   Leave the terminal in front instead: expect the app behind it, or a
   refusal asking for `--target-app`. It must never target the terminal.
   [F1, M2]
4. Run a screen-annotation or recording tool that puts a transparent
   full-screen window up, and run `$P apps 10` while switching apps.
   Expect `frontmost:` to follow the app you click, never the annotation
   tool. [M2]
5. Use Safari, Finder and one Electron app (VS Code or Slack) as the target
   with a real provider. Read the log for the table size and `truncated`.
   Expect more than a handful of elements within 1 s, `press #N` and
   `type #N` to work, and a click on web content to land. [round 1: H2,
   M8]
6. Use Terminal or a long TextEdit document as the target. Expect the walk
   not to slow down with the length of the text (a text area's value is
   read only when it has 2,000 characters or fewer). [L5]
7. After a run against VS Code, quit `vsa` and watch VS Code's memory in
   Activity Monitor. `AXManualAccessibility` is set back to false when the
   source is dropped, so the extra tree can be released. [L7]

## 7. Confirmations and activation (5 min)

1. Click TextEdit, then run `$P activate <TextEdit pid>` from the terminal.
   Expect TextEdit in front and `in front: true` within about 1 s. If it
   only comes forward after the `open` fallback, the first try (the
   activation request) is ignored for a process that is not active. Note
   which one worked. [L6 design decision, F2]
2. A live drive run with a risky command and no `--no-confirm`, e.g.
   `$V run --live --provider fake:demo --text t --fake-reply $'click 300 300\ndone "ok"'`
   (the offline decider makes every click ask). Click TextEdit during the
   countdown, switch to the terminal at the question and answer `y`.
   Expect TextEdit to come back by itself and the click to land there, not
   in the terminal. Answer `y` once more after closing TextEdit's window
   meanwhile: expect "could not return to ...: not run". [F2, L6]
3. `$V run --live --decider fake --provider fake:demo --text t` must be
   refused before the start, and `$V run --live ... > /tmp/out.txt` must be
   refused because the prompts would go into the file. [F4, F23]

## 8. Voice (5 min)

1. Run `$V run --voice --stt <spec> --provider fake:demo` on a terminal
   that never had microphone access. Expect one prompt that names the
   terminal, then "listening". [round 1: M4]
2. Repeat with Bluetooth headphones as the input. Expect the session to
   survive its first seconds: the headset's profile switch restarts the
   engine instead of ending the stream. Then plug in or unplug wired
   headphones mid-session. Expect listening to go on with at most a short
   gap. [M4]
3. Select an input device that then disappears, or unplug a USB
   microphone that is the only input. Expect the stream to end with a
   clear message after a few seconds (three failed restarts), and no
   crash. [M4, M5]

## What to report

For each step, give the command, what happened, and the macOS version and
hardware. These results decide the open points:

- H2.3: does restoring a CJK input mode take?
- M3: does our own grabber see our overlay windows on 15.4 or later?
- The activation path: which way of activating brings an app forward?
- M7: does the microphone prompt survive the requesting process?
- Round 1, L10: does `screencapture -R` work with a negative origin?
