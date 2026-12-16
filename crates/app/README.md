# VoiceScreenAgent (menu bar app)

`vsa-menubar` is the macOS menu bar app of the voice and screen agent. Click
the icon, type what you want done, press Return. The panel closes, the app
you were in comes back to the front, and the agent works there with the
real mouse and keyboard. Press Esc (or Stop in the panel) to stop it.

Requires macOS 14 or later. On other systems the binary only prints that it
needs macOS.

## Build

```sh
cargo build --release -p vsa-app   # target/release/vsa-menubar
scripts/bundle-app.sh              # target/VoiceScreenAgent.app
open target/VoiceScreenAgent.app
```

The agent comes from `vsa-runtime` through the default `runtime` feature.
With `--no-default-features` the app builds without it and every task
fails with a message that says so (for UI work only).

`scripts/bundle-app.sh` builds the release binary, writes `Info.plist`
(`com.knk1313.voice-screen-agent`, `LSUIElement`, macOS 14) and signs the
bundle ad hoc. An ad-hoc signature changes on every build, so macOS may ask
for the permissions again after a rebuild. To avoid that, sign with a stable
self-signed certificate: `VSA_SIGN_IDENTITY="<certificate name>"
scripts/bundle-app.sh`.

## First run

1. Click the icon, then the gear (or right-click the icon > Settings…).
2. Paste your API key and press Save.
3. Press "Request…" and turn on, for "VoiceScreenAgent", in System Settings >
   Privacy & Security:
   - Screen Recording (Screen & System Audio Recording)
   - Accessibility
   - Input Monitoring (the Esc stop key)
4. Quit (right-click the icon > Quit) and open the app again: Screen
   Recording and Input Monitoring take effect after a restart.

## Where things are stored

- The API key: the login Keychain, as a generic password with service
  `com.knk1313.voice-screen-agent` and account the key's variable name
  (`ANTHROPIC_API_KEY` for the default model). It is never written to a file
  or a log. "Remove Key" in Settings deletes it.
- Other settings (model, autonomy, max turns, max seconds): the app's user
  defaults (`defaults read com.knk1313.voice-screen-agent`).
- Run logs: `~/Library/Logs/vsa` (right-click the icon > Open Logs Folder).
  They contain what the agent read and typed.

## Stopping

- Esc, once, anywhere while a task runs (the input tap; needs Input
  Monitoring).
- Stop in the panel (click the icon while a task runs), or Esc in the panel.
- Quitting the app stops the task and releases held keys.

Autonomy "Auto" (default) acts without asking; the hard safety rules still
apply. "Ask before risky steps" shows an alert for risky commands; the
default answer is Don't Run, and no answer within 60 s is no.

## What to test first on a real Mac

In this order (most likely to be wrong first). Run the binary from a
terminal (`target/VoiceScreenAgent.app/Contents/MacOS/vsa-menubar`) to see
its error output while testing.

1. The icon appears in the menu bar (an SF Symbol; "VSA" if the symbol is
   missing) and there is no Dock icon.
2. Left click opens the panel right under the icon; the text field takes
   typing at once, Cmd+V pastes, and clicking elsewhere hides the panel.
3. Right click (or Control-click) shows the menu (Settings…, Open Logs
   Folder, Quit), and a left click afterwards still opens the panel.
4. Settings: Save a key, reopen Settings: it says a key is saved; Keychain
   Access shows the item under `com.knk1313.voice-screen-agent`. Remove Key
   removes it. Bad values (empty model, Max turns 0) show a message and do
   not save.
5. "Request…" lists VoiceScreenAgent in the three Privacy & Security panes;
   after granting and reopening, Settings shows all three as on.
6. With a TextEdit document in front, open the panel and run the task
   "type hello into this document": the panel
   closes, TextEdit comes back to the front before anything is typed, the
   icon shows the running symbol, and the text lands in TextEdit.
7. During a longer task: clicking the icon shows progress and Stop; Stop
   ends it; Esc (once, in any app) ends it; the panel then says "Stopped.".
8. When a task ends the panel line shows the result, the icon shows a check
   for a few seconds, and no window steals focus. Without a key the panel
   says "Add your API key in Settings" and the icon shows an exclamation
   mark until the panel is opened.
9. Ask mode: a risky command shows the alert on the panel, Return answers
   Don't Run, Run It brings the target app back and runs the command; with
   no answer the alert closes after 60 s.
10. Quit while a task holds a key or the mouse button: everything is
    released.
11. Rebuild and reopen: note whether macOS asks for the permissions or the
    Keychain again (expected with the ad-hoc signature).
