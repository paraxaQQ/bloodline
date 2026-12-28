# bloodline

a lightweight desktop browser shell in rust around [blood-browser](https://bloodbrowser.context.dev) as the engine, driven over the Chrome DevTools Protocol.

## what works

- window, tab strip, omnibox, back / forward / reload; popups and target=_blank open as tabs
- live viewport frames from `Page.startScreencast`, decoded off the ui thread
- mouse, wheel, keyboard and text input forwarded through `Input.*`
- history log in `history.json` (data dir) with a side panel (history button or ctrl+h), click an entry to open it
- downloads through `Browser.setDownloadBehavior`, listed in the side panel and the status bar
- bookmarks in `bookmarks.json` with a toolbar toggle (ctrl+d) and the side panel, click an entry to open it
- per-tab zoom (ctrl+= / ctrl+- / ctrl+0), shown in the status bar when not at 100%
- ctrl+f find in page (enter next, shift+enter previous, esc closes), ctrl+c copies the selection, ctrl+v pastes text
- session restore: open tabs come back on the next launch unless a url is passed on the command line
- other shortcuts: ctrl+l, ctrl+t, ctrl+w, ctrl+r, ctrl+tab, alt+left/right, ctrl+d, ctrl+=, ctrl+-, ctrl+0
- cookies and localStorage persist through the engine's `--user-data-dir`

shell-owned files live in the data dir (`--data-dir`, default `%LOCALAPPDATA%\bloodline` or `~/.local/share/bloodline`): `history.json`, `bookmarks.json`, `session.json`. downloads go to `--download-dir` as the engine sees that path (wsl needs a linux path like `/mnt/c/Users/you/Downloads`).

## run

```powershell
cargo build --release
# engine already running somewhere (cdp on 9222)
target\release\bloodline.exe --connect 127.0.0.1:9222 https://example.com
# or let bloodline start the engine itself (wsl on windows)
target\release\bloodline.exe --engine "wsl.exe --exec /home/you/.local/bin/blood-browser serve --cdp --port 9222 --process-per-page --user-data-dir /home/you/.local/share/bloodline/profile" https://example.com
```

`BLOODLINE_ENGINE` does the same as `--engine`. `--help` lists the rest.

## measured

`tools/m0-probe.mjs` against engine 0.1.10 on loopback (2 vcpu hetzner box, 1280x800 viewport, 12966 px tall page):

- scroll wheel to next frame: p50 9.2 ms, p95 16 ms; 12 of 12 wheel events produced a frame
- jpeg frame size: about 213 KB
- `Input.insertText` to frame: 9.7 ms
- click that repaints the body background: 61.6 ms
- idle: 0 frames in 2 s

## limits

downloads are listed for the current session only. no media, extensions, IME composition or sandbox yet; those are engine-level or later work.
