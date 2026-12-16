# First hour on a Mac

Nothing in this repository has run on a Mac yet. The macOS crates are only
type-checked for `aarch64-apple-darwin`. This is the ordered plan for the
first hour on a real machine. It merges the checks from the macOS reviews
in `docs/review/` (round 1 "Checks to run first on a Mac", round 2 section
6, round 3), updated for the fixes since. Each step names the finding it
confirms in brackets. Stop at the first step that fails badly: later steps
build on it.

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
- Live runs in sections 1 to 8 use the scripted planner `fake:demo` with
  `--fake-reply`, so they need `--allow-fake-live` (a live run refuses a
  scripted planner without it), and they check the confirmations, so they
  run with `--autonomy ask` (the default is `auto`, which never asks). The
  scripted planner gets the offline `local` decider, which cannot see the
  screen: in `--autonomy ask` every click, drag and key press other than
  arrows, Tab, Escape and a few safe shortcuts is unjudged and asks `[y/N]`
  in the terminal. Steps say when they use `--autonomy auto` instead.
  `L="$V run --live --allow-fake-live --autonomy ask --provider fake:demo --text t"`
  saves typing. Section 9 checks `--autonomy auto` with a real model.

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
   [round 2: H1]
5. `$P apps 3`. Expect `host terminal:` to name this terminal with its
   bundle identifier (`com.apple.Terminal`, not the name `ターミナル`), also
   inside tmux started from it if the parent chain reaches it, and `none`
   over ssh. `frontmost:` is the terminal; `default target:` is the app
   behind it. [round 2: H1, F1]
6. `printf 'press cmd+a\ntype "x"\n' | $V parse`. Expect the planned
   events.

## 2. Permissions (10 min)

1. `$V doctor --request`. Expect three system dialogs that name the
   terminal, not `vsa`, then the microphone prompt; the command waits up
   to 60 s for that answer and prints it. [round 2: M7]
2. Grant everything, quit and reopen the terminal, and run `$V doctor`.
   Expect every line to be yes.
3. `$P perms`. Expect `nothing missing`. Revoke Accessibility and Input
   Monitoring and run it again. Expect both to be listed in one go, each
   with its System Settings pane. Then start a live run
   (`$L --fake-reply 'done "ok"'`): it must name both at once and stop
   before "Type yes to start". [round 2: L10]
4. Screen Recording is decided by ScreenCaptureKit, not by the preflight:
   if `$P perms` lists Screen Recording in a terminal where `$P grab
   /tmp/s.png` works, a live run (`$L --fake-reply 'done "ok"'`) must not
   list it and must start. If `$P grab` fails with a permission error, the
   live run must list Screen Recording. [round 3: M4]
5. With Input Monitoring revoked, run the dry-run demo of the README
   (`$V run --provider fake:demo --text t --fake-reply 'done "ok"'`).
   Expect "kill switch off in this dry run" and no Input Monitoring prompt.
   [round 2: L8]

## 3. Capture (5 min)

1. `$V capture --seconds 10 --save /tmp/frames`. Expect about 4 grabs a
   second, the last grab under 100 ms, no errors, and one
   `frame-NNNNNN.jpg` per kept frame in `/tmp/frames` (what the planner
   gets). [round 2: L12]
2. `$P grab /tmp/shot.png` and open it. Expect the display under the
   pointer at 1280 px, with the pointer drawn and correct colours. Compare
   a saturated red or green with the screen. The colours must not be
   shifted towards P3 (oversaturated). [round 2: L1] Also check that the bitmap is
   still read (no "unsupported screenshot pixel format" error).
3. Revoke Screen Recording for the terminal, then run
   `$V capture --seconds 5` and `$P grab /tmp/x.png`. Expect a permission
   message, not "timed out". [round 2: L2]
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
2. Is the overlay in the frames? Run the step-1 command again with
   `--save-frames /tmp/seen` and open the files in `/tmp/seen` when it
   ends: these are the frames the run's own grabber gave the planner. The
   marker and the circle must not be in any of them. Then, while the
   step-1 command runs, run `$V capture --seconds 5 --save /tmp/o` (or `$P
   grab /tmp/o.png`) from a second terminal and open those frames. That
   capture runs in another process, so it only shows whether this macOS
   captures `sharingType = none` windows at all (expected on 15.4 or
   later). The run's own grabber excludes them by window, by app, or
   refuses after three attempts with "our own overlay windows are not
   listed by ScreenCaptureKit". If a guide run with `--overlay` prints that
   error, the fallback fired: note the macOS version. [round 2: M3, L12;
   round 1: H1; round 3: T3]
3. Kill switch. During the `wait 8000`, press Esc twice. Expect
   "stopped" and exit code 3 (`echo $?`). Repeat with Ctrl-C, and with two
   quick Ctrl-C. Repeat with Ctrl-Z: expect "Ctrl-Z: the run is stopped and
   held input released", the shell's job-stopped message, and after `fg`
   the run ends with exit code 3, and the overlay closed before the shell
   stopped the job (it must not stay on screen, frozen). Repeat with Ctrl-\
   (SIGQUIT): the release line, then the process quits. [round 2: F13; round 3: L5]

## 5. Drive mode in TextEdit (15 min)

Start each run, then click TextEdit during the 3 s countdown. Unless a step
says otherwise, run it as `$L --fake-reply ...` (that is, `--autonomy ask`)
and answer `y` to every question (switch to the terminal to answer; TextEdit
comes back by itself).

1. Run this with the ABC layout:

   ```sh
   $L --fake-reply $'type "hello world 0123456789 the quick brown fox jumps over the lazy dog"\npress return\npress cmd+a\ndone "ok"'
   ```

   `press return` and `press cmd+a` ask (the offline decider cannot see
   the screen); answer `y` to both. Expect the text complete and in order,
   Return to add a line, and everything selected. With a decider that sees
   the screen (`--decider structured:anthropic:claude-haiku-5-5` and its
   key) the same reply may run without questions. [round 1: M11; round 3:
   T1]
2. The same with the Japanese input method in hiragana mode. Expect the
   text as Latin letters, not kana and not an open composition. If the
   first one or two characters arrive as kana, the 30 ms `SOURCE_SETTLE`
   in `crates/macos/src/imp/layout.rs` is too short (the app learns of the
   new input source asynchronously): note it. [round 1: M5]
3. Right after that run ends, type into TextEdit yourself. Expect kana at
   once (the switch was given back when the command ended or at the
   latest 400 ms after the last text event), and the menu bar to show the
   Japanese mode. If the menu bar shows the Japanese mode but you get
   Latin letters until you click elsewhere, restoring a CJK input mode
   does not take on this macOS (H2.3). Note it: the fallback is typing
   through the pasteboard. [round 2: H2.1, H2.3, L4]
4. Run `--fake-reply $'type "abc"\nwait 10000\ndone "ok"'` and watch the
   input menu during the wait. Expect it back on the Japanese mode within
   half a second of the text, not after 10 s. [round 2: H2.1]
5. `$P type "kana test"` with hiragana selected, then type yourself. Expect
   the same as in item 3. With only the Japanese input source installed (no
   ABC), check whether the text passes through the IME's Romaji mode
   unchanged, with live conversion and auto-correction on and off. [round 2: L6]
6. Ctrl-\ during typing: hiragana selected, run
   `$L --fake-reply $'type "a long line of text that takes a moment to type, a long line of text that takes a moment to type"\ndone "ok"'`
   and press Ctrl-\ in the terminal while it types. Expect the input
   menu back on hiragana after the process quit. [round 3: M1]
7. Russian layout: select the Russian keyboard layout (a plain layout
   that is not ASCII-capable). `$P type "abc"` must type `abc` in TextEdit
   without the input menu flickering to ABC, and `$P type-to <TextEdit pid>
   "abc"` must not be refused. [round 3: M2]
8. Leave the terminal in front (do not click TextEdit). Expect the run to
   refuse to start, naming the terminal. On a Japanese system this is the
   localized-name case. Inside tmux, expect a refusal too ("cannot tell"
   counts as the terminal). [round 2: H1, F2]
9. Run `--fake-reply $'press cmd+tab\ntype "y"\npress return\ndone "ok"'`
   after starting from the terminal (so the terminal is the previous app).
   Expect `press cmd+tab` to ask (answer `y`), and the `type` and `press
   return` that would land in the terminal to be denied with "this would
   go into the terminal that runs vsa", without a question. With
   `--autonomy auto` instead (replace `--autonomy ask` in `$L`), `press
   cmd+tab` runs without a question, and the `type` and `press return` that
   would land in the terminal are still denied with the same reason.
   [round 2: F3, L5; round 3: T1]
10. Another terminal as the receiver: start `vsa` from iTerm2 (or any
   terminal but Terminal.app), click a Terminal.app window during the
   countdown, and run `--fake-reply $'press c\npress control+m\npress cmd+v\nclick 640 400 middle\ndone "ok"'`.
   Expect every key press to ask "Terminal is a terminal: this runs as
   shell" and the middle click to ask "Terminal is a terminal: a click
   there can paste, and a paste runs as shell"; answer `n` to all.
   [round 3: H1; round 4: M4]
11. During `--fake-reply $'wait 10000\ntype "x"\ndone "ok"'`, click into a
   password field (Safari's login page, or Terminal with Secure Keyboard
   Entry on) so Secure Input turns on. Expect "Secure Input is on" and the
   `type` to be skipped with that reason. [round 2: F5]
12. Run `--fake-reply $'wait 10000\npress cmd+a\ndone "ok"'` and switch the
   layout (ABC to French or Dvorak) during the wait; answer `y` when
   `press cmd+a` asks. Expect select-all anyway. [round 1: M6]
13. Run `--fake-reply $'hold shift\nwait 10000\nwait 10000\ndone "ok"'`,
   then press Ctrl-C. Expect "released: shift". Type in TextEdit
   afterwards. Expect lower-case letters (the hold was released on stop).
   [round 1: H2, L7]
14. Click, drag and scroll on a TextEdit document with
   `--fake-reply $'click 300 300\ndrag 300 300 500 300\nscroll 300 300 0 3\ndone "ok"'`.
   The click and the drag ask; answer `y` to both. The drag is judged on
   a screenshot taken after the click took effect. Expect the selection to
   follow the drag and the scroll to go down. [round 1: drive basics;
   round 3: T1, C1]

## 6. Background mode (10 min)

1. Run this while you keep typing in another app with the Japanese input
   method on:

   ```sh
   $V run --mode background --live --allow-fake-live --autonomy auto --target-app TextEdit \
     --provider fake:demo --text t --fake-reply $'type "background text"\ndone "ok"'
   ```

   Expect the text to land in TextEdit through accessibility, while your
   pointer and your input source stay as they are. If the run falls back
   to posting events while hiragana is active, expect the command to fail
   with "the active input method would compose this text" and the
   keyboard to be left alone. [round 2: H2.2]
2. The same with `$P type-to <TextEdit pid> "abc"`, hiragana selected,
   and another app left in front (the probe says so). Expect "refused:
   ... would compose this text". With ABC selected, expect the text in
   TextEdit even though it is not in front. [round 3: T4]
3. The same as item 1 without `--target-app`, typed in the terminal, and
   click TextEdit during the 3 s countdown. Expect "target app: TextEdit".
   Leave the terminal in front instead: expect the app behind it, or a
   refusal asking for `--target-app`. It must never target the terminal.
   [round 2: F1, M2]
4. Run a screen-annotation or recording tool that puts a transparent
   full-screen window up, and run `$P apps 10` while switching apps.
   Expect `frontmost:` to follow the app you click, never the annotation
   tool. [round 2: M2]
5. Use Safari, Finder and one Electron app (VS Code or Slack) as the target
   with a real provider. Read the log for the table size and `truncated`.
   Expect more than a handful of elements within 1 s, `press #N` and
   `type #N` to work, and a click on web content to land. [round 1: H2,
   M8]
6. Use Terminal or a long TextEdit document as the target. Expect the walk
   not to slow down with the length of the text (a text area's value is
   read only when it has 2,000 characters or fewer). [round 2: L5]
7. After a run against VS Code, quit `vsa` and watch VS Code's memory in
   Activity Monitor. `AXManualAccessibility` is set back to false when the
   source is dropped, so the extra tree can be released. [round 2: L7]
8. Target TextEdit and keep another app (Safari) in front, covering
   TextEdit's window. Run `--fake-reply $'click 300 300\ndone "ok"'`
   with `--mode background --target-app TextEdit` and `--autonomy ask`, and
   answer `y`. Expect "failed: the target app
   is not in front: use #N" and nothing to happen in TextEdit. Bring
   TextEdit to the front and run it again: expect the click to land.
   Note how soon after a switch the frontmost app is reported right.
   [round 4: M5]

## 7. Confirmations and activation (5 min)

1. Click TextEdit, then run `$P activate <TextEdit pid>` from the terminal.
   Expect TextEdit in front and `in front: true` within about 1 s. If it
   only comes forward after the `open` fallback, the first try (the
   activation request) is ignored for a process that is not active. Note
   which one worked. [round 2: L6 design decision, F2]
2. A live drive run with a risky command in `--autonomy ask`, e.g.
   `$L --fake-reply $'click 300 300\ndone "ok"'` (the offline decider
   makes every click ask). Click TextEdit during the countdown, switch to
   the terminal at the question and answer `y`. Expect TextEdit to come
   back by itself and the click to land there at once, in the same turn,
   not in the terminal. Run it again, and this time quit TextEdit (cmd+Q)
   before answering `y`: expect "could not return to ...: not run".
   (Closing only its window is not enough: an app without windows still
   comes to the front.) [round 2: F2, L6; round 3: T2, M1]
3. Run step 2 again, and while the question is open, change what is under
   the click target (type into the document from another window, or
   scroll it with the trackpad). Answer `y`. Expect "skipped: the screen
   around it changed while you were asked" and the next turn to ask again.
   The same with `press return` instead of the click, and a dialog brought
   up while the question is open: expect "skipped: the screen changed
   while you were asked". [round 3: F9 redesign; round 4: M2, M3]
5. The screen check against real frames: `$L --fake-reply $'click 300 300\nclick 300 340\nclick 300 380\ndone "ok"'`
   on a still TextEdit document, answering `y` each time. Expect all three
   clicks to run in one turn. Count how many end as "skipped: the screen
   ... changed" with nothing visibly changed (the pointer in the frame,
   the terminal coming forward for each question): each one costs a turn.
   Then run it on a page with a running animation (a video) under the
   clicks: expect "skipped: the screen around it changed while you were
   asked" rather than a click on a moving target. [round 4: H1, residual risk 2]
4. `$V run --live --provider fake:demo --text t` must be refused naming
   `--allow-fake-live`; `$L --decider fake` must be refused for the
   decider; and `$L --fake-reply 'done "ok"' > /tmp/out.txt` must be
   refused because the prompts would go into the file. [round 2: F4, F23; round 3:
   M3]

## 8. Voice (5 min)

1. Run `$V run --voice --stt <spec> --provider fake:demo` on a terminal
   that never had microphone access. Expect one prompt that names the
   terminal, then "listening". [round 1: M4]
2. Repeat with Bluetooth headphones as the input. Expect the session to
   survive its first seconds: the headset's profile switch restarts on a
   fresh engine instead of ending the stream, and speech after the switch
   is still heard (a request spoken then must be recognised; if listening
   goes on but nothing is ever heard, the tap is dropping buffers at the
   new rate). Then plug in or unplug wired headphones mid-session. Expect
   listening to go on with at most a short gap. [round 2: M4; round 3: M3]
3. Select an input device that then disappears, or unplug a USB
   microphone that is the only input. Expect "the microphone stopped: the
   input device went away or could not be restarted ..." after about 6 s
   (three failed restarts, 3 s apart), then "no request addressed to the
   agent was heard", and no crash. [round 2: M4, M5; round 3: M3, T5]

## 9. Autonomy auto with a real model (15 min)

These runs use the default planner and the default autonomy (`auto`): no
questions, no per-command risk calls. Set `ANTHROPIC_API_KEY`. Keep a hand
near Esc. `A="$V run --live"` saves typing.

1. A three-step TextEdit task. Open an empty TextEdit document, then run
   this and click TextEdit during the countdown:

   ```sh
   $A --text "In TextEdit, type a shopping list with three items, one per line, then make the first line bold"
   ```

   Expect "autonomy auto" in the header and in the start-up warning, no
   `[y/N]` question, the list typed, and the first line bold. Lines that
   press Return (`type "...\n..."`) or `press cmd+delete` print "pausing
   3.0 s before ..." and then run. Press Esc twice during such a pause in a
   second run: expect the command skipped and exit code 3. Check the timing
   table: `disp` stays in the low milliseconds (nothing waits for a
   decider), and the log has no `would_ask` events.
2. Takeover in auto. Start the same task and move the mouse or type during
   the run. Expect the turn to stop ("The user interrupted") and the run to
   go on once you are idle for 1.5 s.
3. One Esc. Run `$A --stop-key esc --text "In TextEdit, type the numbers from 1 to 200, one per line"`
   and press Esc once while it types. Expect "stopped: Esc pressed" and
   exit code 3.
4. A Chrome task with `click #N`. Open Chrome on a page with links and a
   search field (for example a Wikipedia article), then run:

   ```sh
   $A --text "In Chrome, search this site for Kyoto and open the first result"
   ```

   Open the log (`$V replay`, then the JSON lines): the `turn` events'
   `context` must list web content (`#N link "..."`, `#N text field
   "Search ..."`) before the browser's toolbar, with names, and the model
   should write `click #N` or `type #N "..."`. Expect the clicks to land
   with the real pointer (it moves). Scroll the page so a link is half
   hidden under the toolbar: it must not be listed at the toolbar's
   position. With the address bar focused (cmd+l), expect the toolbar
   first.
5. The Google Calendar benchmark. Sign in to Google Calendar in Chrome
   first (the agent never signs in). Then run:

   ```sh
   $A --text "Put this into my Google Calendar: lunch with the design team next Friday from 12:00 to 13:00 at the cafe"
   ```

   Expect `open "https://calendar.google.com/calendar/render?action=TEMPLATE&text=...&dates=..."`
   with the right local times (no `Z`), the event form filled in, and a
   click on Save (as `click #N` or pixels). Count the turns and the total
   time from the result line; note whether the event appears once on the
   right day. Then try it without the URL hint by asking for a change to
   the event ("move it to 13:00"): the agent has to drive the page step by
   step.
6. Limits: `$A --max-turns 3 --max-seconds 20 --text "In TextEdit, write a long story"`.
   Expect it to end with `max_turns` or `timeout` (exit code 1) and the
   held keys released.

## What to report

For each step, give the command, what happened, and the macOS version and
hardware. These results decide the open points:

- H2.3: does restoring a CJK input mode take? Did "could not give your
  input source back" ever appear?
- M3: does our own grabber see our overlay windows on 15.4 or later?
- The activation path: which way of activating brings an app forward?
- M7: does the microphone prompt survive the requesting process?
- Round 1, L10: does `screencapture -R` work with a negative origin?
