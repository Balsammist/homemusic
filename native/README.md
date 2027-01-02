# HomeMusic Native

Linux desktop client written in Rust with GTK4 and GStreamer.

From the repository root, build and launch it with:

```sh
cargo build --release --locked --manifest-path native/Cargo.toml
./native/run.sh
```

The launcher uses the repository root as `HOMEMUSIC_ROOT` and expects the release binary under `native/target`. The app uses the server configured for this copy of HomeMusic. Keep local credentials in `.env` and machine-specific settings in `native/settings.json`.

Build requirements include Rust, a C linker, `pkg-config`, GTK 4.16+, Pango 1.56+, and GStreamer 1.x development libraries. Runtime audio needs GStreamer playback, HTTPS, and codec plugins.

To use a configured desktop Hub on another Linux machine, run
`bash native/run-over-ssh.sh SSH_HOST`, where `SSH_HOST` is an alias from your SSH
configuration. The connection and library stay on the desktop. This launcher
uses a separate client profile and closes the tunnel when the client exits.

## Playback volume

«Воспроизведение → Звук → Выравнивание громкости» enables per-stream EBU R128 measurement before the user volume control. It defaults to off and takes effect on the next track or source load. Each new stream starts with a fresh meter. Gain approaches −16 LUFS as audio arrives. The filter caps gain at +12 dB and limits output samples to 0.89 of full scale. Silence, short clips and recordings with high peaks may stay below the target.

## Lyrics

In «Тексты песен», the arrows set the priority of all six automatic sources. Disabling a source keeps its place. With word timing preferred, the client compares enabled sources in parallel and breaks quality ties by priority. Otherwise it tries them in order until it finds synced lyrics. Saved lyrics and explicit track choices keep their existing precedence.

Optional local romanization uses ICU `uconv`. When romanization is the main text, timed fragments keep their timestamps if they produce the same spelling as the entire line. A mismatch falls back to line timing.

## Home playback

The personal wave keeps its track, position and queue when you play another source. Press the home wave button to resume. Changing the wave settings while away discards the saved session. The next launch uses the new settings.

Home previews try alternate artwork and retry failed requests while the card is visible. A mix can use another track from the same mix. Wave previews stay tied to the respective current and next tracks.

## Linux tray

With a StatusNotifier host, closing the main window (including the compositor's close command) hides it and keeps playback running. Click the tray icon to bring it back or hide the active window. Middle-click toggles playback. The context menu includes transport controls and Quit. Ctrl+Shift+Q in the main window and MPRIS Quit also exit the player. Ctrl+Q opens the queue by default. Existing custom shortcuts take precedence.

Under Settings → Keyboard shortcuts, choose an action and press a new combination to save it immediately. Esc or clicking away cancels recording. The shortcut editor rejects conflicts. Shortcuts leave text entry to the focused field. Esc leaves the catalog search and keeps the query.

Run `./native/run.sh --background` to start in the tray. Without a tray the window opens normally and closing it exits. If the panel disappears while HomeMusic is hidden, the window returns.

Run `python native/verify_tray.py` after a debug build to exercise the tray on a private Xvfb display with PyGObject, a private D-Bus session, synthetic audio and a fixture backend.
