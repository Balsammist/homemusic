# HomeMusic Native

Linux desktop client written in Rust with GTK4 and GStreamer.

From the repository root, build and launch it with:

```sh
cargo build --release --locked --manifest-path native/Cargo.toml
./native/run.sh
```

The launcher uses the repository root as `HOMEMUSIC_ROOT` and expects the release binary under `native/target`. The app uses the server configured for this copy of HomeMusic. Keep local credentials in `.env` and machine-specific settings in `native/settings.json`.

Build requirements include Rust, a C linker, `pkg-config`, GTK 4.16+, Pango 1.56+, and GStreamer 1.x development libraries. Runtime audio needs GStreamer playback, HTTPS, and codec plugins.
