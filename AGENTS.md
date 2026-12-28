# bloodline

a lightweight desktop browser shell in rust around the blood-browser engine (CDP over websocket).

## build / run / test

- build: `cargo build --release`
- test: `cargo test`
- run: `target\release\bloodline.exe [--connect host:port | --engine "<cmd>"] [url]`
- engine probe (on the machine hosting the engine): `node tools/m0-probe.mjs <path-to-blood-browser>`
- engine server for local use: `blood-browser serve --cdp --port 9222 --process-per-page --user-data-dir <profile>` (wsl on windows)

## conventions that differ from global

- ui events never block the tokio task: ui -> engine via `Cmd`, engine -> ui via `std::sync::mpsc` `Event`.
- frames are decoded on a dedicated thread; ack after decode so the engine waits for slow clients.
- see docs/CONVENTIONS.md for tree and docs.

## never touch

- do not reimplement page rendering, layout or js in the shell; the engine owns that.
- do not drive the owner's desktop (mouse, keyboard, screenshots) without explicit permission.

## open questions

- local WSL2 install for real latency numbers; M0 numbers so far come from the vps over loopback.
- windows native engine server is upstream issue #303; until then the engine runs in wsl.
- no media, extensions, ime composition or security sandbox yet (see docs/CONVENTIONS.md limits note).
