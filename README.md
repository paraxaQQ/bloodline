# bloodline

a lightweight desktop browser shell in rust (egui) around [blood-browser](https://bloodbrowser.context.dev) as the engine, driven over the Chrome DevTools Protocol.

## status

**unmaintained.** i am not maintaining this project anymore and i am not working on it currently. this repository is published as a snapshot for reference. the design specs under `docs/specs/` cover planned browser extensions, media playback, parity work and a possible servo-based engine; none of those are implemented here.

## what works

- dark chrome, tab strip with favicons, omnibox, landing page for new tabs, context menu, dialogs and a three-bar menu
- back / forward / reload / stop, popups as tabs, per-tab zoom, find in page
- history, bookmarks, downloads, clear browsing data (cookies, cache, site data, history, downloads, bookmarks)
- session restore, saved connection settings and reconnect recovery
- native file picker uploads and PDF export through `Page.printToPDF`
- mouse, wheel, keyboard, selection, copy and paste input forwarding
- combined tunnel, direct CDP connect and owned local engine launch modes
- footer status and shell cpu / memory counter

shell-owned files live in `--data-dir` (`%LOCALAPPDATA%\bloodline` or `~/.local/share/bloodline`): `history.json`, `bookmarks.json`, `session.json`, `settings.json`, `downloads.json`. downloads and exported pdfs use `--download-dir` as the engine sees it.

## build and run

```powershell
cargo build --release
target\release\bloodline.exe --help
# attach to a CDP endpoint
target\release\bloodline.exe --connect 127.0.0.1:9222 https://example.com
# start a local engine through wsl
target\release\bloodline.exe --engine "wsl.exe --exec /home/you/.local/bin/blood-browser serve --cdp --port 9222 --process-per-page --user-data-dir /home/you/.local/share/bloodline/profile" https://example.com
```

`--save-settings` stores the connection command in `settings.json`; `--tunnel "<command>"` owns an ssh tunnel; `BLOODLINE_ENGINE` works like `--engine`. one instance runs per data dir.

## checks

- `cargo test`
- `node tools/fixture-site.mjs [port]` serves the local fixture site on `127.0.0.1:8765`
- `node tools/browse-check.mjs [host:port] [fixture-base-url]` drives a throwaway engine through the browsing matrix. do not point it at a live shell engine.

## limits

this is a shell around a pre-alpha engine, not a full browser. no media, extensions, IME composition or sandbox. engine tls is unaudited; use trusted sites only. viewport frames come from `Page.startScreencast` jpeg at about 30 fps. file uploads are single-file. after reconnect or engine restart, tabs restore by url, order, active tab and zoom, not page state. see `docs/CONVENTIONS.md` and `docs/specs/` for detailed limits, engine workarounds and design notes.
