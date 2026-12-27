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
