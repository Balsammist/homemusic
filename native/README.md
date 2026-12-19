# HomeMusic Native

Linux desktop client written in Rust with GTK4 and GStreamer.

From the repository root, build and launch it with:

```sh
cargo build --release --locked --manifest-path native/Cargo.toml
./native/run.sh
```

The launcher uses the repository root as `HOMEMUSIC_ROOT` and expects the release binary under `native/target`. The app uses the server configured for this copy of HomeMusic. Keep local credentials in `.env` and machine-specific settings in `native/settings.json`.

Build requirements include Rust, a C linker, `pkg-config`, GTK 4.16+, Pango 1.56+, and GStreamer 1.x development libraries. Runtime audio needs GStreamer playback, HTTPS, and codec plugins.

## RuTracker

On the machine running the native Hub, set `RUTRACKER_WORKER` to the absolute path to
`tools/flac-loader-demo/hub_worker.py` and keep `HUB_SECRET_KEY` set. The worker uses
`/usr/bin/python3` with libtorrent, plus ffmpeg, curl and iproute2. It expects a running
Marauder service. Set `MARAUDER_URL` and `MARAUDER_AUTH_FILE` in the Hub environment
if the desktop defaults do not apply. See the options in `.env.example`.
The Compose Hub image also includes the worker at
`/opt/homemusic/rutracker/hub_worker.py` and its runtime libraries. Enable it by setting
`RUTRACKER_WORKER` in the Hub's environment and configuring access to your Marauder
service. For transfers, the worker's network must support the direct IPv4 route.

In HomeMusic, open **Settings → Downloads → RuTracker** as an administrator. Sign in
with the RuTracker login and password and enter the code if the tracker asks for one.
Marauder stores the resulting account and uses it for the server's searches and downloads.
Choose **Refresh login** when the saved RuTracker session is no longer accepted.
Choose **Disconnect account** before switching to another RuTracker account.

The BitTorrent transfer still uses the configured direct IPv4 interface
(`HOMEMUSIC_TORRENT_INTERFACE`). Signing in checks the RuTracker account. The worker
checks the transfer route separately when it needs to connect to peers.

To use a configured desktop Hub on another Linux machine, run
`bash native/run-over-ssh.sh SSH_HOST`, where `SSH_HOST` is an alias from your SSH
configuration. The connection and library stay on the desktop. This launcher
uses a separate client profile and closes the tunnel when the client exits.
