# bloodline

a lightweight desktop browser shell in rust around [blood-browser](https://bloodbrowser.context.dev) as the engine, driven over the Chrome DevTools Protocol.

## what works

- window, tab strip, omnibox, back / forward / reload / stop; popups and target=_blank open as tabs; new tabs show a landing page with search plus bookmark and recent-page shortcuts instead of about:blank
- tab favicons to the left of the tab title (declared `link[rel~="icon"]` / `shortcut icon` / `apple-touch-icon`, falling back to `/favicon.ico`; plain text when none loads), cached per origin
- live viewport frames from `Page.startScreencast`, decoded off the ui thread
- mouse, wheel, keyboard and text input forwarded through `Input.*`; clicking the page or tabbing from the omnibox keeps page keyboard focus, so typing, space, Backspace, Enter, Tab / Shift+Tab traversal with a visible focus outline on page controls (including pages that reset outlines and controls inside open shadow roots), Shift+arrows selection, ctrl+a, ctrl+c (page or input selection, with a short blue highlight over the copied text and a copied notice in the status bar) and ctrl+v work without clicking again
- right-click inside the page opens a context menu: Back, Reload, and for links Copy link and Open link in new tab; unavailable entries are disabled, link entries appear only over a link, Tab / Shift+Tab / arrow keys move between enabled entries, Enter or Space activates, Escape or a click outside dismisses it, it returns focus to the page, and it stays inside the window. a click outside still reaches the page; Copy link highlights the link briefly and ignores page keys while open
- loading state in the status bar and reload button turning into stop; a failed navigation shows an error page with the url and the engine error code instead of leaving the old page up, and reload retries it
- page `alert`, `confirm` and `prompt` dialogs open a modal in the shell and return the answer to the page; leave-page prompts use the same modal if the engine sends one. Tab / Shift+Tab cycle the dialog controls with a visible ring, the default button or prompt field is focused immediately, the closing key or click does not fall through to the page, and focus returns to the page afterwards
- omnibox: full urls pass through, bare hosts default to https, and localhost, ip literals and bare host:port names default to http; everything else searches
- history log in `history.json` (data dir) with a side panel (menu or ctrl+h), click an entry to open it; the side panel also has clear buttons for cookies, cache and site data, history, downloads and bookmarks, each updating its list and file immediately
- downloads through `Browser.setDownloadBehavior`, listed in the side panel and status bar, finished entries kept in `downloads.json`
- file inputs open a native windows file picker through `Page.setInterceptFileChooserDialog` and return the chosen file with `DOM.setFileInputFiles`; cancelling clears the selection, and chosen windows drive paths are translated to `/mnt/<drive>/...` for a wsl engine
- ctrl+p or the menu exports the active page with `Page.printToPDF` into the download dir; the file name comes from the page title or url with `-2`, `-3` suffixes on collisions, and the status bar shows the saved path
- dark chrome with rounded tabs, icon toolbar buttons for back, forward, reload / stop and bookmark, and a three-bar menu holding new tab, history and bookmarks, find in page and save as PDF
- the omnibox shows `secure` for https pages and `not secure` for http pages
- status bar shows connection and loading state on the left and cpu plus working-set memory of the shell process on the right
- bookmarks in `bookmarks.json` with a toolbar toggle (ctrl+d) and the side panel, click an entry to open it
- per-tab zoom (ctrl+= / ctrl+- / ctrl+0), shown in the status bar when not at 100%
- ctrl+f find in page: focus starts in the input, enter / shift+enter or the `<` / `>` buttons cycle matches, the counter shows `n of m` or `no matches`, and esc closes it without leaking to the page; ctrl+c copies the selection, ctrl+v pastes text
- session restore in `session.json` (version 2: url, title, zoom and active tab per entry; version 1 url lists are still read): open tabs come back in order with the active tab and its zoom on the next launch unless a url is passed on the command line
- when the connection drops, the page area shows an offline overlay until the same tabs are restored
- connection settings in `settings.json` (`--save-settings`): after a first run with `--tunnel "..."` plus `--save-settings`, later launches need no connection flags and reuse the saved tunnel or endpoint; a dropped connection is retried and the same tabs resume, and only a tunnel or engine the shell started itself is stopped on exit
- other shortcuts: ctrl+l, ctrl+t, ctrl+w, ctrl+shift+t (reopen the last closed tab url), ctrl+r, ctrl+tab, alt+left/right, ctrl+d, ctrl+p, ctrl+=, ctrl+-, ctrl+0
- cookies and localStorage persist through the engine's `--user-data-dir`

shell-owned files live in the data dir (`--data-dir`, default `%LOCALAPPDATA%\bloodline` or `~/.local/share/bloodline`): `history.json`, `bookmarks.json`, `session.json`, `settings.json`, `downloads.json`. downloads go to `--download-dir` as the engine sees that path (wsl needs a linux path like `/mnt/c/Users/you/Downloads`); pdf export writes to the same dir from the shell, translating `/mnt/<drive>/...` to the matching windows drive.

## run

```powershell
cargo build --release
# first run: let bloodline own the ssh tunnel to an engine on another host and save it
target\release\bloodline.exe --tunnel "ssh -N -o ExitOnForwardFailure=yes -o BatchMode=yes -o ServerAliveInterval=5 -o ServerAliveCountMax=3 -i C:\Users\you\.ssh\id_ed25519 -L 9222:127.0.0.1:9222 root@host" --port 9222 --save-settings https://example.com
# later runs need no connection flags
target\release\bloodline.exe
# attach to an endpoint someone else is forwarding (nothing is owned or stopped on exit)
target\release\bloodline.exe --connect 127.0.0.1:9222 https://example.com
# or let bloodline start a local engine itself (wsl on windows)
target\release\bloodline.exe --engine "wsl.exe --exec /home/you/.local/bin/blood-browser serve --cdp --port 9222 --process-per-page --user-data-dir /home/you/.local/share/bloodline/profile" https://example.com
```

`BLOODLINE_ENGINE` does the same as `--engine`. Connection flags on the command line replace saved settings for that run; `--save-settings` writes `settings.json` in the data dir after the first successful connection. With no connection flags, the saved file is loaded. One instance runs per data dir; a second launch exits without starting anything. `--help` lists the rest.

## measured

`tools/m0-probe.mjs` against engine 0.1.12 in WSL2 on the dev machine (1280x800 viewport, 12968 px tall page):

- scroll wheel to next frame: p50 5.8 ms, p95 6.6 ms; 12 of 12 wheel events produced a frame
- jpeg frame size: about 225 KB
- `Input.insertText` to frame: 6.6 ms
- click that repaints the body background: 58.1 ms
- idle: 0 frames in 2 s

## checks

- `cargo test` runs the shell unit tests.
- `node tools/fixture-site.mjs [port]` serves the local fixture site on 127.0.0.1 (static pages, js app, forms, redirect, token page that changes on every load, long page, dialogs, popup, slow page, download, cut-off response).
- `node tools/browse-check.mjs [host:port] [fixture-base-url]` drives a throwaway engine over CDP through the browsing matrix: static, redirect, history, js input, get and post forms, alert/confirm/prompt, failed navigation, stop loading, https, popup, tabs, download, scroll and selection. run it against a throwaway engine, never the engine a live shell instance is using.

## limits

file uploads select one file at a time; path translation assumes wsl's `/mnt/<drive>` mount, so a download dir on another machine that is not reachable from windows cannot receive pdf exports and windows paths are passed through unchanged to a non-wsl engine. no media, extensions, IME composition or sandbox yet; those are engine-level or later work. after a connection drop or engine restart, tabs are restored by URL and order with the active tab and zoom, not by page state: scroll, form input, page JavaScript state and back/forward history inside each tab are lost. only the direct owned tunnel or engine process is stopped on exit. reopening a closed tab with ctrl+shift+t only reopens its url. the context menu is the shell's own: right-click is not forwarded to page scripts (sites with custom context menus do not see it), and there are no cut/copy/paste entries in the menu itself (use the keyboard shortcuts). the focus outline is a default layered stylesheet plus an inline fallback when the computed style has no outline or box-shadow, so author outline resets and open shadow roots are covered, while closed shadow roots cannot be reached and a transparent outline or box-shadow counts as an existing indicator and is left alone. copied-text highlights use the selection rectangles; wrapped multi-line textarea selections fall back to the textarea content box. tab favicons are decoded inside the page to a 16x16 image and cached per origin for the session (up to 64 origins); icons that fail to load, taint the canvas across origins or are fully transparent fall back to plain tab text.

engine behaviors the shell works around or reports: a failed navigation returns `errorText` and leaves the previous page in place (the shell shows its own error page), new page targets are first announced with an empty url before `targetInfoChanged` fills it in, a title set during initial page load can lag until the next title change, stopping a load leaves the partial document in place, and a leave-page prompt was not observed for `beforeunload` in the matrix. clearing browsing data uses engine 0.1.12's `Network.clearBrowserCookies` for cookies, `Network.clearBrowserCache` on a page session for the http cache, and `Storage.clearDataForOrigin` on a page session (local and session storage) for the origins of open tabs and history entries; the engine does not support `Browser.clearBrowsingData` or browser-target `Storage.clearDataForOrigin`, `Storage.clearDataForOrigin` rejects `cookies`, and clearing cache or site data needs an open page.
