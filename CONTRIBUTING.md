# Contributing

Issues and pull requests are welcome, in English or Italian. For large changes, open an issue
first. Ideas to start from are in [TODO.md](TODO.md) (Italian).

## Layout

| Path | What it is |
|---|---|
| `src/lib.rs` | code shared by relay and streamer |
| `src/bin/lynx-server.rs` | relay (Linux, also runs on Windows) |
| `src/bin/lynx-stream.rs` | streamer, shipped as Lynx Studio (Windows and macOS) |
| `src/gui.rs` | Lynx Studio window (Windows and macOS) |
| `src/mac.rs` | macOS screen capture, pipes and system dialogs |
| `package.ps1`, `package.sh`, `macos/` | build the Windows exe and the macOS app |
| `assets/icon.png` | `macos/icon.svg` as shown inside Lynx Studio |
| `static/index.html` | viewer page (served at `/watch`), embedded in the relay |
| `site/` | public presentation page (root of the site); the name is set in `site/render.sh` |
| `deploy/` | Docker Compose files and deploy script |

## Why the relay is our own

`lynx-server` is already an SFU: it takes each simulcast layer once and forwards it per viewer
without re-encoding. LiveKit and mediasoup do that over WebRTC, so adopting one would mean
replacing the transport end to end: the streamer's publisher, the viewer's player, passcodes and
the room list, plus a second service to run. The gain would be viewers on browsers without
WebTransport and WebCodecs, and bandwidth estimation. Revisit if one of those becomes necessary.

## Build and test

You need stable Rust (edition 2024). On Windows also the Visual Studio C++ Build Tools, and
`ffmpeg` in `PATH` to actually stream. On macOS, `ffmpeg` from Homebrew is enough.

```sh
cargo test
```

Run everything locally:

```sh
cargo run --bin lynx-server -- --token test --http-port 8080
```

```sh
cargo run --bin lynx-stream -- --server https://127.0.0.1:4433 --room test --token test --cert-hash <hash printed by the server>
```

Then open `http://localhost:8080/?room=test` in Chrome or Edge.

## Pull requests

- Keep each pull request about one thing, and run `cargo test` first.
- Add a test for new logic.
- If you change the protocol between streamer, relay and viewer, say so: they are updated together.
- A deliberate simplification gets a `shortcut:` comment saying its limit and when to revisit it.
- The Lynx Studio window is currently in Italian.
- Never commit tokens, passcodes, `.config` files or your own server addresses.

By contributing you agree that your work is released under the [MIT license](LICENSE).
