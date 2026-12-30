# parity

Strategy for moving bloodline and the blood-browser engine toward Chromium parity as a desktop browser. `README.md` and `docs/CONVENTIONS.md` hold current behavior and engine limits; this spec covers direction, options, costs and measurement.

## definition

Parity means web-platform parity for a person browsing real sites: pages render and behave like they do in Chrome, forms and input work, cookies and storage persist, media plays, extensions install, DevTools and CDP clients behave, and the security model (TLS, sandbox, site isolation, prompt patching of exploits) holds. It does not mean cloning Chrome code.

Tiers used below:

- T0 scrape/automation: HTML/CSS/JS enough to load pages and extract content. Blood is here today.
- T1 basic desktop browsing: trusted sites, forms, cookies, downloads, PDF, find/zoom, TLS that is audited, no sandbox requirement met yet.
- T2 mainstream sites: complex apps log in and work, media plays, IME works, sandbox and site isolation, security patches ship on a short cadence, extensions from a store install.
- T3 full Chrome equivalence: every web platform feature, DRM, enterprise policy, extension ecosystem, performance within noise of Chrome.

## current position

- Engine is Blood, written from scratch, MIT. Upstream self-reported conformance for v0.1.1: WPT harness 15,151 / 21,686 files, test262 99,224 / 103,970, crash tests 1,682 / 1,682. Harness pass requires every subtest to pass, so 70 percent of harness files still leaves many broken subtests in layout, forms and DOM behavior.
- Upstream limits: JS is an interpreter with no JIT, video and audio do not play, CDP and WebDriver are partial with some commands acknowledged without effect, isolated worlds and storage snapshots are incomplete, TLS is unaudited, workers are not a security boundary, no sandbox.
- Shell limits (`README.md` limits, `docs/CONVENTIONS.md`): no media, extensions, IME composition or sandbox; `Page.startScreencast` is whole-viewport JPEG at about 30 fps; several engine workarounds exist because Blood diverges from Chromium CDP.
- Shell already owns a real UI: tabs, omnibox, history, bookmarks, session restore, downloads list, file pickers, PDF export, find, zoom, clear-data, dialogs (`src/app.rs`, `src/cdp.rs`). That UI is the asset worth keeping.

## options

### A. keep Blood, grind to parity with WPT

- Effort: T1 subset roughly 6 to 12 months with 2 to 4 engineers, mostly TLS audit, forms/input, CSS layout, DOM APIs, cookies/network. T2 is 3 to 5+ years: sandbox and site isolation 1 to 3 engineer-years, IME and input stack 6 to 12 person-months, media including codec licensing 1 to 2 years, extension API surface 5 to 10+ engineer-years, JIT performance another multi-year track. T3 is not realistically reachable.
- Pros: keeps the differentiator (small, fast, low memory, MIT, no Chromium). Blood benchmark claims are real on scraping workloads.
- Cons: every calendar quarter Chrome and Safari ship new platform surface; parity is a moving target. Security criticality for a human-facing browser (sandbox, exploit response) is a permanent cost.
- Verdict: correct for the scraping/automation product, wrong as the only path to a desktop browser.

### B. replace engine with Chromium/Blink

- Paths: WebView2 (Windows 10+, Evergreen runtime, free, small package, host-owned UI, CDP via remote debugging, extension support not a supported feature), CEF (bundled, roughly 150 to 300 MB, full control, windowed or offscreen rendering, partial extension support), or embedding full Chromium/Electron (heaviest, full extension support).
- Effort: 4 to 8 person-weeks to T1 over the existing shell, 2 to 4 person-months to T2 polish (native rendering path, packaging, signing, updater).
- Pros: immediate T2, security and patches follow upstream, media, IME and extensions come almost free, CDP becomes native so shell workarounds disappear.
- Cons: loses the lightweight differentiator and the Blood dependency in the product identity; package size and RAM jump; WebView2 ties Windows and runtime version; codec builds carry licensing obligations.
- Verdict: fastest honest route to T2. Choose WebView2 if Windows-only and no extensions; choose CEF or Chromium if extensions and cross-platform matter.

### C. hybrid behind the shell's engine boundary

- Keep one shell UI over two backends: Blood for headless/scrape/automation and optional lightweight mode; a Chromium-class or WebView2 backend for interactive desktop browsing. Normalize on the CDP subset the shell already uses (see `src/cdp.rs` `Cmd` and `Event`), not on a new protocol.
- Native backend should present pixels directly (WebView2 controller or CEF windowed) and reserve CDP for automation and state events. Screencast JPEG at 30 fps is a performance ceiling T3 cannot cross.
- Effort: 4 to 6 person-weeks for backend abstraction and a spike, 4 to 8 person-weeks for native embedding and input/focus bridging, 4 to 8 person-weeks for feature parity and packaging. Ongoing cost is per-milestone regression (about 1 to 2 person-weeks per quarter).
- Cons: two backends to test, two security stories, user-visible behavior differs between modes. Only worth it if Blood's speed/size remains a shipped product feature.
- Verdict: recommended if bloodline is a product for people and Blood stays a product for automation.

### D. Gecko or WebKit embedding

- Gecko is MPL, embedding is hard outside Firefox (GeckoView is Android), and Windows desktop embedding is not a supported shape. WebKit's Windows port is weak. Neither buys anything over Chromium for this shell.
- Verdict: reject.

## recommendation

Decision (2026-12-29): bloodline adopts a fork of Servo (MPL-2.0) as its long-term engine, embedded through libservo in a separate `bloodline-engine` process. Blood-browser is the transitional backend and reference only. Architecture, protocol, shell changes, budgets, gates and kill criteria are in `docs/specs/servo-engine.md`. Shell parity and the swappable engine boundary below still hold; the Blood upstream and fork lane applies only while Blood remains the transitional backend.

1. Shell parity (now): close the desktop-browser gaps owned by the Rust shell (clear data, input/focus, downloads/history/bookmarks/session, find, PDF, profile state, UI parity). Keep the engine behind the existing `Cmd` / `Event` boundary so the backend stays swappable.
2. Engine parity upstream first: track releases (`v0.1.12` current; `main` carries unreleased input, storage and PDF fixes), file or link issues for shell-relevant gaps, and upgrade when a release lands. Verify each upgrade against `docs/specs/connection.md` workarounds and the parity matrix.
3. Fork lane: when a fix is needed faster than upstream or upstream will not take it, maintain a fork of blood-browser (branch `parity` cut from release tags) with minimal per-issue patches, rebased onto upstream releases. Build and verify it with `tools/browse-check.mjs`, `tools/m2-engine-check.mjs` and `tools/m0-probe.mjs`; keep the patch list and send upstream PRs where possible.
4. Trust boundary: until the engine has an audited TLS stack and a sandbox, treat it as trusted-sites and fixtures only. `secure` in the omnibox is a transport label, not a safety claim. The shell boundary keeps a later backend swap cheap if security needs outgrow the fork.
5. Gates: the Servo path gates on WPT/test262 subsets, the parity matrix, real sites and the perf budgets in `docs/specs/servo-engine.md`, with no feature regression against Blood. Option B/C above remain fallbacks only if the Servo spike or parity gates fail.

Blood-specific work worth funding only while Blood is the transitional backend: TLS audit, sandbox/site isolation, forms and IME input, shell workaround bugs (see `README.md` engine limits), and a Windows-native engine server (upstream issue #303) if local WSL packaging stays a burden.

## consequences for the shell

- engine abstraction: `src/engine.rs` already owns launch config, `src/cdp.rs` owns supervision and state. Introduce a backend kind in `settings.json` (version bump) and keep the UI talking to `Cmd`/`Event` only, per `AGENTS.md`. Native embedding adds a host surface (HWND/controller, input and focus forwarding, file dialogs, permission prompts) that the shell owns instead of the engine.
- CDP contract: Chromium CDP is a superset of what the shell uses, so the subset stays. Remove workaround branches per backend (`errorText` navigation, delayed `targetInfoChanged`, title lag, `beforeunload`) instead of carrying them to the native path. Verify each `Cmd` against the native backend before deleting anything.
- Windows packaging: WebView2 adds almost nothing to package size but depends on the Evergreen runtime and a bootstrapper; CEF or Chromium bundles its own runtime and grows the installer to hundreds of MB. Signing, an updater and a stable data-dir migration plan become required, not optional.
- per-process model: today the shell spawns one engine and uses `--process-per-page`; the native backend manages its own browser, GPU and renderer processes. Supervision, one-instance locking and reconnect tab restore stay, but crash recovery must also handle renderer crashes inside a live connection.
- licensing: Blood is MIT, Chromium is BSD-3, Gecko is MPL-2.0, WebKit is LGPL/BSD. All are compatible with shipping. Codec builds (H.264/AAC) and Widevine carry separate licensing and are the real constraint on media at T2/T3; plan to ship open codecs first or take a commercial codec license.
- security model: Blood has no sandbox and unaudited TLS, so `secure` in the omnibox is a transport label, not a safety claim. A native backend brings the Chromium sandbox and site isolation and shifts exploit response to upstream patch cadence (Chromium ships roughly every 4 weeks plus urgent fixes). Blood needs its own disclosure and patch process before it is offered for untrusted sites; keep the README warning until then.
- media, GPU, VR: media comes with the native backend. GPU and hardware video follow it. VR and WebXR are not worth shell work; treat as not supported.
- update cadence: pin the native backend to a Chromium milestone, test the parity matrix per bump, and ship security bumps within days. Blood versions move with upstream releases.

## realistic tiers by horizon

- 6 months: T1 on a native backend (trusted sites, forms, cookies, downloads, PDF, find/zoom, IME basics, sandbox on), T0 on Blood. T2 not reached from scratch.
- 2 years: T2 on the native backend (mainstream sites, media, extensions if the CEF or Chromium path is chosen). Blood still T0 and a partial T1 if the grind is funded (TLS audited, better layout/DOM, still no sandbox by default).
- never, on Blood alone: T3, JIT-class JS performance, full extension API surface, DRM, Chrome release cadence. On Chromium: T3 minus DRM and enterprise policy, unless those are explicitly funded.

## measurement

- conformance: run WPT by area (dom, html, css, forms, fetch, cookies, storage, shadow-dom, events, input) with a fixed WPT revision and record harness files passed over files run, matching upstream's method. Run test262 for JS. Track Interop focus areas yearly. Baseline Blood against upstream v0.1.1 numbers above; do not compare pass rates across suites.
- parity matrix: extend `tools/browse-check.mjs` and `tools/fixture-site.mjs`, which already cover static pages, redirects, forms, dialogs, downloads, scroll and selection, with categories for TLS (expired, self-signed, mixed content), cookies/storage, sessions, IME and composition, RTL and CJK, file upload multiple, PDF, find, zoom, history, permissions, WebSocket/fetch/CORS, service workers, and a fixed list of 50 to 100 real public sites checked for load, login-free interaction, layout sanity and console errors. Keep outputs outside the repo per `docs/CONVENTIONS.md`.
- performance budgets: keep `tools/m0-probe.mjs` for the CDP screencast path (current baseline: scroll p50 5.8 ms, p95 6.6 ms, insertText 6.6 ms, repaint click 58.1 ms, about 225 KB JPEG frames). Add budgets per backend: startup to first paint, input-to-frame p95, memory per open tab, load time on fixture pages. Record engine and shell CPU and working set separately. Native backend budgets must be measured on its direct rendering path, not screencast.
- bug baseline: one tracking list of engine-distinct bugs and workarounds found by the matrix and real-site list, reviewed weekly, with a gate on open count per backend. Every shell workaround in `README.md` limits maps to an entry.
- security: TLS audit report before Blood is offered for untrusted sites; sandbox verification (renderer escape checks, site isolation smoke test) for the native backend; patch turnaround tracked per security release.

## priority gaps for desktop users

1. TLS audit, sandbox, site isolation, fast security patching.
2. Forms and input: IME composition, multi-file upload, clipboard, focus and selection fidelity, native context menu with cut/copy/paste.
3. Layout and CSS correctness, JS/DOM APIs, so real sites render and run.
4. Cookies, storage and network: clear-data including HTTP cache, `beforeunload`, CSP, redirects, service workers.
5. Shell-completable desktop features: downloads reliability, PDF, find, zoom, full session and page state restore, password manager/autofill (optional, after T1).
6. Media, extensions, performance: native backend or never.

## non-goals

- Writing a rendering engine, JS engine, sandbox or extension platform to Chrome equivalence from scratch.
- Forking or copying Chromium source; integrating a released runtime is fine.
- DRM, enterprise policy, mobile, VR/WebXR, matching Chrome's release cadence on Blood.
- Making Blood the default engine for untrusted sites before TLS audit and sandbox exist.
- Reimplementing page behavior in the shell (`AGENTS.md`: engine owns rendering, layout and JS).

## risks

- Two backends double testing and split behavior; users see different results per mode.
- Native runtime size (CEF/Chromium) or runtime dependency (WebView2) breaks the lightweight promise.
- Codec and DRM licensing cost and terms.
- Upstream Blood pace or API changes; the Blood diverge list in `README.md` grows.
- Security incident on the Blood path before a patch process exists.
- Team capacity: every tier above T0 needs dedicated engineering, not spare cycles.

## open questions

- Resolved (2026-12-29): bloodline is a human-facing browser and adopts a fork of Servo as its long-term engine; Blood is transitional. See `docs/specs/servo-engine.md`.
- Open questions for the Servo path (offscreen rendering on Windows, real memory budgets, missing hooks, multiprocess default, media packaging, WPT baseline) live in `docs/specs/servo-engine.md`.
- Who owns security response for the Blood engine and the TLS audit budget during the transition?
- Does Blood remain maintained as a separate automation engine, and does it need a Windows-native server (issue #303)?
