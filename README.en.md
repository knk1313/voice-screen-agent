[日本語](README.md)

# voice-screen-agent

`vsa` is a voice and screen agent for macOS, written in Rust. You type or say
what you want; a planner model looks at the screen and writes one command per
line (`click 640 360`, `type "hello"`, `press cmd+t`); each line passes a
safety gate and runs as soon as it is complete; fresh screenshots flow back
until the task is done.

It is an independent implementation of the behaviour of
[Freefall](https://github.com/walidboulanouar/freefall) (MIT): the command
grammar, the planner prompt, the decision questions, the safety rules and the
default thresholds follow it. See [NOTICE](NOTICE). The design is in
[docs/DESIGN.md](docs/DESIGN.md).

## Status

Be clear about what has been checked:

- The logic is unit-tested on Linux (parser, event planning, safety gate,
  planner loop with fake models, capture pipeline, voice routing, command
  line rules) and the binary is tested end to end on Linux with replayed
  screenshots.
- The macOS code (screen capture, input posting, the input tap, accessibility,
  the overlay, the microphone) is type-checked and linted for
  `aarch64-apple-darwin`, but **nothing has been run on a Mac yet**. Expect
  bugs there. Start with `vsa doctor` and dry runs.

## Build and run

Requires macOS 14 or later and a Rust toolchain (1.90 or later).

```sh
cargo build --release
./target/release/vsa doctor
```

The binary embeds an `Info.plist` (bundle identifier and the microphone
usage text), so macOS can ask for the microphone even when it is not started
from a terminal.

### A first dry run (no API key, no permissions)

```sh
vsa run --provider fake:demo --text "search for Jev" --frames a.png b.png
```

`fake:demo` is a scripted planner and `--frames` replays saved screenshots
(any PNG or JPEG, ideally 1280x800), so this works offline and on any OS.
The output shows each command, its safety verdict and the exact input
events it *would* post. This is the real output on Linux, without the
timing table and the two closing lines (capture statistics, log path):

```
[  0.000] vsa 0.1.0 | mode drive, dry run (nothing reaches the OS; add --live to act)
[  0.000] planner fake:demo | decider local
[  0.000] kill switch off in this dry run (there is no input tap on this system; nothing is posted)
[  0.038] capture: replay, 1280x800 pt @1x
[  0.038] task: search for Jev
[  0.406] state: thinking (turn 1)
[  0.406] turn 1 (frame #1)
[  0.407] state: working (turn 1)
[  0.411] say: This is a dry run. I plan every click and key, and post nothing.
[  0.411] > move 640 360  [allow] ok, simulated
[  0.411]     would post: mouse_move(640.5,360.5)
[  0.411] > click 640 360 left  [confirm] ok, simulated, would ask user (risk 0.00)
[  0.411]     would post: mouse_move(640.5,360.5)
[  0.411]     would post: mouse_down(640.5,360.5) left
[  0.411]     would post: mouse_up(640.5,360.5) left
[  0.424] > type "hello from the demo"  [allow] ok, simulated (risk 0.00)
[  0.424]     would post: unicode("hello from the demo")
[  0.424] > done "dry run finished, nothing was sent to your apps"  [allow] ok
[  0.425] state: done (done: dry run finished, nothing was sent to your apps)
[  0.425] result: done after 1 turn(s), 5 command(s): dry run finished, nothing was sent to your apps
```

The click says `would ask user`: the offline `local` decider cannot see the
screen, so nobody could judge the click, and a live run would ask you.

Add `--save-frames DIR` to `vsa run` to keep every frame the planner could
see as a JPEG file (owner-only), to check what the model was shown.

Other tools: `vsa parse` (command lines on stdin -> events),
`vsa capture --seconds 10` (capture statistics; add `--save frames/` to
keep every kept frame as a JPEG file and see what the model sees),
`vsa replay` (outcome and timing table of the last run; pass a folder if
you used `--log-dir`).

## Picking models: one string each

```sh
vsa run --provider anthropic:claude-haiku-5-5 --text "..."   # the default
vsa run --provider openai:gpt-5-mini --text "..."
vsa run --provider openrouter:google/gemini-2.5-flash --text "..."
vsa run --provider ollama:qwen3-vl:8b --text "..."            # local, no key
vsa run --provider ollama:qwen3-vl:8b --base-url ollama=http://gpu-box:11434/v1 --text "..."
```

- The decision model (risk, "is it done", "is this for me") follows the
  planner (`structured:<planner>`) unless you pass `--decider`. Without its
  key it falls back to the offline keyword heuristic `local`, with a notice.
  The decider must be a model that accepts images: risk checks for clicks
  and key presses send it the screenshot, and `vsa` cannot tell whether a
  model behind `structured:` actually looks at it (only `local` is known
  to be blind).
- `--key-env VENDOR=ENV` reads a key from another variable;
  `--base-url VENDOR=URL` points a vendor at another endpoint
  (`openai-compatible:<model>` needs one).
- `--coords pixels|norm1000` overrides how the planner writes coordinates.
- Voice: `--voice --stt openai:gpt-4o-mini-transcribe`, or a local whisper
  with `--stt "command:whisper-cli -m model.bin -nt -f"`.

## Modes and `--live`

| Mode | What it does |
| --- | --- |
| `drive` (default) | Moves your real pointer and types on your keyboard. |
| `background` | Works inside one app (`--target-app NAME`; without it, the app you bring to the front during a 3 s countdown, never the terminal running `vsa`) through accessibility; your pointer does not move. Clicks at screen coordinates run only while that app is in front (the screenshot shows what is in front); otherwise the model uses its controls (`press #N`). |
| `guide` | Only points and draws (`--overlay`); never acts. |

**`--live` is the only switch that lets anything reach the OS.** Without it
every mode is a dry run of that mode: it plans, asks the safety gate and shows
what it would post. A live run:

- needs a real terminal on stdin and stdout, asks for every missing
  permission at once, and asks you to type `yes`;
- in drive mode, waits 3 s for you to bring the target app to the front and
  refuses to start while the terminal running `vsa` is in front, or while
  it cannot tell (`--allow-terminal-focus` overrides). The terminal is
  recognised by its process and bundle identifier, so a translated name
  (`ターミナル`) does not fool it;
- never sends input to the terminal that runs `vsa`: every command is
  checked against the app it would reach, and asks first when that app is
  another terminal (typed text, clicks too, and every key press except
  arrows, Tab, Escape and a few safe shortcuts: `press c` or `press
  control+m` reach a shell as surely as Return, and a middle click or a
  Paste menu item pastes). When it cannot tell which app would receive
  the input, the command is refused. Apps with a built-in terminal (VS
  Code, JetBrains IDEs, Zed) are not treated as terminals: listing them
  would ask on every keystroke in the editor;
- judges each click or key press on a screenshot taken after the previous
  command of the same reply took effect, and runs it only while the screen
  still looks as it did when it was judged: if it changed in between, the
  command is judged again on the new screen (twice at most) or dropped with
  the rest of the reply. It ends the reply after `open`, so the next
  command sees the app that opened;
- asks `[y/N]` in the terminal before risky actions (60 s, default no;
  pending input is discarded before the question and again just after it,
  and an answer is ignored if the agent typed while the question was open).
  In drive mode, after a yes `vsa` brings back the app you were in; if it
  cannot, the command does not run. A click or key press you approved runs
  at once if the screen (around a click's target) still looks as it did
  when it was judged; if it changed while you were asked, it and the rest
  of the reply are skipped, and asked about again if the model writes it
  again;
- refuses to start without the kill switch, and posts nothing while the
  kill switch is blind (Secure Input).

`--live` is refused with `guide`, with `--frames` (saved images must never
drive real input), without a terminal, and with a test-double decider
(`--decider fake`). A scripted planner or speech-to-text (`fake:`, and the
hidden `--fake-reply`) is refused too unless you add `--allow-fake-live`,
for testing the input path on purpose. When the decider cannot see the
screen (the offline `local` one, however you spell it), a live run says so:
risk checks are keyword-only, and clicks, drags, element presses and every
key press except arrows, Tab, Escape and a few safe shortcuts ask you every
time. With `--no-confirm` nothing asks: commands a model judged run, and
commands nobody could judge (those same clicks and keys, or anything while
the decider is down) are refused.

## The kill switch

- **Esc twice** within one second stops everything. It works through a
  listen-only input tap (Input Monitoring permission). A live run will not
  start without it, and stops if the tap dies.
- While a password field or a terminal's Secure Keyboard Entry has focus,
  macOS hides keys from the tap: `vsa` tells you, and posts no input until
  it is off. Ctrl-C in the terminal still works.
- **Ctrl-C, SIGTERM, SIGHUP** stop the run and give it 2 s to release held
  keys and buttons; after that, or on a second Ctrl-C, `vsa` releases them
  itself and exits. **SIGQUIT and Ctrl-Z** stop the run and release at
  once, then quit or suspend. A panic releases them too; a hard crash
  (killed with SIGKILL, a crash in system code) cannot.
- Exit codes: 0 done, 2 asked a question or not verified, 3 stopped, 1 error,
  out of turns or time.

## What leaves the machine

- The planner and decider get the screenshot (JPEG, long edge 1280 px), the
  task, recent transcripts, notes and the commands so far, and in background
  mode the names and values of the target app's controls (never password
  fields). Risk questions send the screenshot only for commands judged on
  screen.
- Speech-to-text gets the recorded audio of each utterance.
- With `ollama:`, `lmstudio:` or a `command:` speech model, nothing leaves the
  machine.
- API keys are read from the environment when a request is made and are
  never printed or logged.
- **Run logs** (JSON lines) hold what the agent read and typed, including
  text it typed into fields. They go to a folder only you can read:
  `~/Library/Logs/vsa` on macOS, `$XDG_STATE_HOME/vsa` or
  `~/.local/state/vsa` elsewhere, or `--log-dir DIR`. Keep them out of
  synced or shared folders and delete them when you are done.

## Permissions

Grant them to the terminal app you run `vsa` from (System Settings >
Privacy & Security), then reopen the terminal:

| Permission | Needed for |
| --- | --- |
| Screen & System Audio Recording | screenshots |
| Accessibility | posting input (live), background mode |
| Input Monitoring | the Esc-twice kill switch (live runs) |
| Microphone | `--voice` |

`vsa doctor` says what is missing and how to fix it; `vsa doctor --request`
asks macOS for each one so the terminal shows up in those lists (it waits up
to 60 s for your answer to the microphone prompt). A first live run also
asks for every missing one at once. Dry runs do not ask for Input
Monitoring.

## Verification scripts

```sh
scripts/verify.sh        # fmt check, clippy -D warnings, all tests, macOS type-check and clippy
scripts/check-macos.sh   # type-check for aarch64-apple-darwin from another OS (no linking)
```

No licence has been chosen yet for this project's own code; [NOTICE](NOTICE) carries the Freefall attribution.

The repository is maintained by `knk1313`.
