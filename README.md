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
events it *would* post:

```
[  0.000] vsa 0.1.0 | mode drive, dry run (nothing reaches the OS; add --live to act)
[  0.000] planner fake:demo | decider local
[  0.465] > move 640 360  [allow] ok, simulated
[  0.465]     would post: mouse_move(640.5,360.5)
[  0.471] > click 640 360 left  [allow] ok, simulated (risk 0.00)
[  0.471]     would post: mouse_down(640.5,360.5) left
[  0.486] > type "hello from the demo"  [allow] ok, simulated (risk 0.00)
[  0.486]     would post: unicode("hello from the demo")
[  0.487] result: done after 1 turn(s), 5 command(s): dry run finished, nothing was sent to your apps
```

Other tools: `vsa parse` (command lines on stdin -> events),
`vsa capture --seconds 10` (capture statistics), `vsa replay runs/`
(outcome and timing table of the last run).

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
| `background` | Works inside one app (`--target-app`, default: the frontmost) through accessibility; your pointer does not move. |
| `guide` | Only points and draws (`--overlay`); never acts. |

**`--live` is the only switch that lets anything reach the OS.** Without it
every mode is a dry run of that mode: it plans, asks the safety gate and shows
what it would post. A live run:

- needs a real terminal on stdin and asks you to type `yes`;
- in drive mode, waits 3 s for you to bring the target app to the front and
  refuses to start while the terminal running `vsa` is in front
  (`--allow-terminal-focus` overrides);
- asks `[y/N]` in the terminal before risky actions (60 s, default no;
  pending input is discarded first, and an answer is ignored if the agent
  typed while the question was open);
- refuses to start without the kill switch.

`--live` is refused with `guide`, with `--frames` (saved images must never
drive real input) and without a terminal. With only the offline `local`
decider, a live run says so: risk checks are keyword-only, and clicks, drags,
Return/Enter/Space and element presses ask you every time.

## The kill switch

- **Esc twice** within one second stops everything. It works through a
  listen-only input tap (Input Monitoring permission). A live run will not
  start without it, and stops if the tap dies.
- While a password field or a terminal's Secure Keyboard Entry has focus,
  macOS hides keys from the tap: `vsa` tells you when that happens. Ctrl-C
  in the terminal still works.
- **Ctrl-C, SIGTERM, SIGHUP** stop the run and give it 2 s to release held
  keys and buttons; after that, or on a second Ctrl-C, `vsa` releases them
  itself and exits. A crash also releases them.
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
- **Run logs** (`--log-dir`, default `./runs`, JSON lines) hold what the
  agent read and typed, including text it typed into fields. Keep them out of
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
asks macOS for each one so the terminal shows up in those lists.

## Verification scripts

```sh
scripts/verify.sh        # fmt check, clippy -D warnings, all tests, macOS type-check and clippy
scripts/check-macos.sh   # type-check for aarch64-apple-darwin from another OS (no linking)
```

The repository is maintained by `knk1313`.
