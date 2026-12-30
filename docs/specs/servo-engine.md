# servo engine

Decision and plan for replacing the Blood engine with a fork of Servo. `docs/specs/parity.md` holds the parity definition and matrix; this spec owns engine choice, architecture, the shell transition, budgets and gates. Facts below were checked on 2026-12-29 against Servo `v0.9.0` (released 2026-12-11) and its documentation; items marked spike are unverified on our Windows machine.

## decision and scope

Decision (2026-12-29): bloodline is a human-facing desktop browser. It adopts a fork of Servo (MPL-2.0) as its long-term engine, embedded through `libservo` in a separate `bloodline-engine` process, and stops depending on Blood once the gates below pass. Blood-browser stays reference only during the transition.

- take Servo, improve performance and memory in the layers we control, and keep conformance as the gate. Never trade a passing test or a working site for a lower memory number.
- parity gate: no regression against the pinned Servo baseline on the WPT and test262 subsets we run, the shell parity matrix (`tools/browse-check.mjs`, `tools/fixture-site.mjs` plus the categories in `parity.md`), and a fixed list of real sites. Compare against Chrome on the same tests where possible; a feature that works in Blood and not in Servo is a regression until explicitly dropped by the owner.
- non-goals: writing a CSS engine, JS engine, layout or network stack from scratch; embedding Chromium, WebView2 or CEF; DRM/EME, enterprise policy, mobile, WebXR product work; matching Blood's 26 MB binary or 29 MB crawl footprint; browser-chrome UI written in HTML.
- accepted realities: Servo carries C++ internals (SpiderMonkey/mozjs, and GStreamer on Windows for media); that is acceptable because avoiding it means not using Servo. The shell keeps its Rust/egui chrome. The engine floor is hundreds of MB, not tens.

## what is confirmed today

- Servo repo is a Cargo workspace: `components/` (servo embedder crate, constellation, script, layout, style, paint/WebRender, net, media, devtools), `ports/servoshell/` (the reference browser, winit + egui_glow), `ffi/capi/` (C API), `python/` (mach tooling), `tests/wpt/` (in-tree WPT with `include.ini` and `meta` expectations). Servo is developed on 64-bit Windows, macOS, Linux, Android and OpenHarmony.
- the `servo` crate is on crates.io at `0.9.0`, MPL-2.0, edition 2024, `rust-version = 1.88.0`. Default features include `bundled`, `clipboard`, `default_tooling` (devtools), `js_jit`, `multiprocess`, `aws-lc-rs`, `harfrust`. Optional features include `media-gstreamer`, `webgl`, `webgpu`, `webxr`, `tracing`, `no-wgl` (ANGLE on Windows). Pointing Cargo at a fork path overrides the crates.io package without changing the shell crate.
- embedding API (`components/servo/lib.rs`, `examples/winit_minimal.rs`): `ServoBuilder` builds `Servo`; `WebViewBuilder::new(&servo, Rc<dyn RenderingContext>)` builds `WebView`; delegates are `WebViewDelegate` (per view: url, title, load status, history, favicon, new frame, cursor, crash, fullscreen, navigation and unload requests, new webview/popups, permissions, auth, embedder controls for alert/confirm/prompt, file picker, select, color picker, context menu, tooltip, IME control) and `ServoDelegate` (errors, devtools server). `Servo::spin_event_loop()` must be called after API calls and wakes; `EventLoopWaker` is the embedder hook. `WebView` exposes `load`, `reload`, `go_back`/`go_forward`, `resize`, `set_hidpi_scale_factor`, `set_page_zoom`, `evaluate_javascript`, `take_screenshot`, `paint`, `favicon`, `set_focused`, `notify_input_event`, `exit_fullscreen`, `set_accessibility_active`, `clear_session_history`. `Servo` exposes `site_data_manager()`, `network_manager()`, `create_memory_report`, `execute_webdriver_command`, `set_preference`. `UserContentManager` adds scripts/styles.
- rendering contexts: `WindowRenderingContext` (surfman surface on a window handle, ANGLE/`no-wgl` on Windows), `OffscreenRenderingContext` (child surface of a window context), `SoftwareRenderingContext` (software GL, headless). servoshell already combines winit, egui_glow and Servo: it gives the winit window to `WindowRenderingContext`, creates an `OffscreenRenderingContext` per area for Servo, drives egui through the same GL context, and composites the WebView with an egui `PaintCallback` from Servo's GL texture. It has a headless/software window path for tests.
- Windows build (book + mozjs CI): rustup, `uv`, Visual Studio 2022 C++ x64 tools, Windows 10/11 SDK, C++ ATL, `clang-cl`, `lld-link`, Python 3.11+ via uv, `\mach bootstrap`, `\mach build --release` (or `--profile production`). SpiderMonkey builds from prebuilt mozjs artifacts by default; offline builds need `MOZTOOLS_PATH` and `MOZJS_ARCHIVE`. `.cargo/config.toml` sets `clang-cl` and `lld-link` for Windows targets and `RUSTC_BOOTSTRAP` for crown/script crates. Release profiles: `production` (LTO, codegen-units 1, opt-level=s) and `production-stripped`. jemalloc is enabled in servoshell everywhere except Windows and OHOS.
- multiprocess: compiled by default in the `servo` crate but runtime `Opts.multiprocess` defaults false; servoshell needs `--multiprocess`. Content scripts run in content processes (`run_content_process`). `create_sandbox()` panics on Windows; there is no OS sandbox on Windows. Site isolation, cross-tab process reuse and redirect process switching are active third-party patch work, not assumptions we can make about upstream `v0.9.0` (spike).
- media: optional `media-gstreamer` feature; GStreamer is the only backend. servoshell enables it by default and ships GStreamer DLLs on Windows (its list includes FFmpeg libraries). Without the feature there is no decode. H.264/AAC through Windows codecs via GStreamer plugins is plausible but unverified (spike, see licensing).
- automation: Servo has a WebDriver server and WebDriver tests; it also has a devtools server, which is not CDP. There is no CDP server.
- tools: `mach test-wpt` (in-tree WPT, test262 wrapped as WPT tests, `--multiprocess`, `--update-expectations`), `mach test-unit`, `mach test-tidy`, `mach try linux-wpt`; perf tooling is `mach test-perf` (tp5-style page loads), Bencher CI, `servo/perf-analysis-tools` with Perfetto traces (`--features tracing tracing-perfetto`, `SERVO_TRACING`), profiling builds (`--profile profiling --with-frame-pointer`), interval/TSV profiling with `-p`, WebRender overlay, `about:memory`, memory reports from `Servo::create_memory_report`, and `about:memory` categories. Third-party `jschwe/servo-perf` does startup A/B traces.
- published numbers, not our hardware: Servo 0.9.0 blog reports Speedometer 3.1 11.84 (7.66 in 0.6.0) with average memory 1,063 MB and peak 1,255 MB during that benchmark. A third-party Linux headless measurement (browser-engine-experiments PR 468, 2026-12-23) reports about 206 MB peak and 116 ms to first paint for a blank page, 175 MB binary without symbols, 75 MB gzip tarball, and 586 to 609 MB peak for an image page in multiprocess mode. Treat both as orders of magnitude; Windows desktop numbers need measuring.
- Verso is unmaintained (archived October 2025, note on its README). `servoshell` plus `components/servo/examples/winit_minimal.rs` are the reference embedders. `tauri-runtime-verso` and `servo-gtk` exist but are not a base for us.
- Servo's contribution policy bans AI-generated content in upstream issues, PRs, code, comments and PR text (human-minimized test cases excepted). Upstream patches must be human-authored and human-owned; our fork is not bound by that policy for local code, but fork patches we intend to upstream must be written or rewritten by a person.

## architecture

```
bloodline shell (eframe/egui, owns window, tabs, chrome)
    |  BLENG/1 control: named pipe (JSON), frames: shared memory ring
    v
bloodline-engine process (hosts libservo, owns no visible window)
    |  WebView(s) per tab on OffscreenRenderingContext
    |  hidden native window only if surfman needs one for the GL device
    v
ANGLE/OpenGL offscreen surface per tab -> BGRA pixels + damage rects -> shared memory
```

Chosen shape: separate process, out-of-process embed. Reasons:

- no winit or GL ownership fight. eframe owns the event loop, window and GL context; Servo's `WindowRenderingContext` and servoshell's egui_glow loop each assume they own both. In-process embedding would mean replacing `eframe::run_native` with a custom winit + egui_glow host that also owns a surfman window context, or writing a custom `RenderingContext` over eframe's private GL context. Both are fragile and tie the shell to Servo paint internals on day one.
- crash and memory containment. A page crash or engine OOM kills `bloodline-engine`, not the shell; the supervisor restarts it and restores tabs. Windows has no Servo sandbox, so process separation is the only isolation we can ship now.
- the current shell already owns supervision, tab snapshots and a `Cmd`/`Event` boundary. One child process maps onto `src/engine.rs` and `docs/specs/connection.md` with fewer changes than an in-process rewrite.
- headless and CI use fall back to `SoftwareRenderingContext` inside the same process shape.

The cost is a pixel copy per damaged frame. A 1280x800 BGRA frame is 4 MB before zoom; sending only damage rects and using a double-buffered shared memory ring keeps this cheap, and it is still far cheaper than JPEG encode, websocket base64 and decode. Later work can try an in-process direct-GL host or a D3D11 shared texture if measurements justify it; v1 does not depend on either.

- event loop and threads: the engine host has one Servo thread (Servo types are `Rc`, not `Send`) that owns `Servo`, `WebView`s and delegates. A control thread reads the pipe into a channel; the Servo thread drains commands, calls `WebView` methods, calls `spin_event_loop()`, and runs a `ServoDelegate` event pump. `EventLoopWaker` writes a byte to a wake pipe. Frame copy/readback runs on a separate thread when the rendering context allows it (spike); input commands are never dropped behind a frame copy. The shell's tokio task only does pipe IO; egui never blocks on the engine.
- window, surface and compositing: engine creates an `OffscreenRenderingContext` per WebView sized to the page area in device pixels. If surfman needs a real HWND for a hardware device, use a hidden, never-shown popup window; `SoftwareRenderingContext` covers headless. Each presented frame is copied (or rendered) into the next shared-memory slot with tab id, frame sequence, pixel size, CSS size, scale and damage rectangles; the shell uploads only damaged regions to an egui texture and paints it in the page rect. Frame acks return the slot. No jpeg, no websocket, no base64.
- input and focus: shell owns keyboard focus and the native window; while the page widget holds focus it forwards normalized pointer, wheel, key and text events. Engine maps them to `servo::InputEvent` (`MouseButton`, `MouseMove`, `Wheel`, `Keyboard`, touch) and `ImeEvent`. Tab/Shift+Tab traversal stays in Servo once focus is set; shell shortcuts not consumed by the page keep working. Clicking the page calls `set_focused(true)` on the target WebView and `set_focused(false)` on the previous one. Context menu requests come from Servo's `ContextMenu` embedder control; the shell decides whether to use its own menu or forward.
- IME: the winit window stays the IME owner. Servo reports `InputMethodControl` (allowed, cursor area); shell calls `set_ime_allowed` and `set_ime_cursor_area` on the winit window, sends composition updates and commits to the engine. This replaces the Blood `Input.insertText` limitation.
- resize and zoom: shell sends page rect, device pixel ratio and viewport; engine calls `WebView::resize` and `set_hidpi_scale_factor`. Per-tab zoom uses `WebView::set_page_zoom` instead of viewport emulation; CSS pixel size and pointer mapping come from the engine. Zoom state stays in shell session data.
- navigation lifecycle: shell `Cmd` -> engine `WebView::load`/`load_request` or history call; engine emits url, title, load status (started/complete), history entries and current index, favicon and fullscreen changes. `request_navigation` and `request_unload` go to the shell when policy or a prompt is needed. New-window and `target=_blank` arrive as `request_create_new`; shell creates a tab and asks the engine for a new WebView.
- process model and crash recovery: default is one `bloodline-engine` process with one Servo process. Enabling `Opts.multiprocess` gives Servo content processes per script thread, its own crash handling and `notify_crashed`. The shell kills the whole engine process tree on exit and on restart, restores tabs from its snapshot as today (URL, title, zoom, active tab), and reports a crashed content process in the affected tab without losing other tabs when Servo supports it (spike). One engine per data dir, instance lock unchanged.
- shutdown: shell sends `Shutdown`, engine closes WebViews, drops `Servo`, exits; shell waits briefly then kills the process tree. Never rely on Servo's own exit path alone.

## engine protocol boundary

Replace CDP in the shell with a versioned internal protocol, `BLENG/1`, over a Windows named pipe (`\\.\pipe\bloodline-engine-<session>`), with a Unix socket fallback for portable tests.

- handshake: shell sends `hello { protocol: 1, shell_version }`; engine replies `hello { protocol: 1, engine: "servo", engine_version, servo_commit, features, shm }`. Unknown protocol or missing required feature fails loudly; no silent fallback, no remote mode over tunnels. The engine is always local for Servo.
- messages: length-prefixed JSON control frames in both directions; frames travel in shared memory described by control messages (`frame_ready { tab, seq, slot, width, height, css_w, css_h, scale, damage, acks }`). One request id per command, one response or typed error.
- shell boundary: keep `Cmd`/`Event` as the UI-facing vocabulary, split into `src/backend/mod.rs` (types, trait `EngineBackend`, supervisor) with `src/backend/blood.rs` (current `src/cdp.rs` transport, kept until gates pass) and `src/backend/servo.rs` (BLENG client). Typed commands replace raw `Call { method, params }`; `Call` stays only inside the Blood backend.
- CDP for automation: keep CDP in the Blood engine and its automation product; do not build a CDP compatibility layer in Servo. Shell tests and the parity matrix talk to the shell (a headless/test mode of the protocol or shell automation hook), and Servo's own WebDriver is used for engine tests. DevTools stays Servo's own protocol behind the existing tools/DevTools UI, not CDP.

### command mapping

| current `Cmd` (`src/cdp.rs`) | Servo handler | status |
| --- | --- | --- |
| `NewTab`, `CloseTab`, `Activate` | create/drop `WebView` on a per-tab `OffscreenRenderingContext`; focus and `show`/`hide` | direct; tab id is shell-owned, engine maps to `WebViewId` |
| `Navigate`, `Back`, `Forward`, `Reload` | `load`/`load_request`, `go_back`, `go_forward`, `reload`; `can_go_back`/`forward`, `notify_history_changed`, `notify_traversal_complete` | direct |
| `StopLoading` | no `WebView` stop method in 0.9.0 | gap, engine patch |
| `HandleDialog` | `AlertDialog`, `ConfirmDialog`, `PromptDialog` embedder controls with responses; `request_unload` for beforeunload | direct |
| `SetFileInputFiles` | `FilePicker` embedder control; shell opens native picker and answers with paths; no node id | direct, drops backend node id |
| `PrintPdf` | no print or PDF API in `components/servo` 0.9.0 | gap, engine patch or product decision |
| `Resize`, per-tab zoom | `resize`, `set_hidpi_scale_factor`, `set_page_zoom` | direct |
| `Call` input (`Input.dispatchMouseEvent`, `dispatchKeyEvent`, `insertText`) | `notify_input_event` with mouse/wheel/key events and `ImeEvent::Commit`; `InputMethodControl` for IME | direct, typed commands |
| `Call` / `Eval` find, selection rects, link hit, copy overlay | `evaluate_javascript(script, callback)`; find-in-page has no native API in 0.9.0 | works if scripts run; native find is a gap |
| `Eval` favicon probe | `notify_favicon_changed` and `WebView::favicon()`; no canvas eval or cross-origin taint problem | better than current |
| `ClearBrowsingData` | `SiteDataManager::clear_site_data`, `clear_cookies`, `NetworkManager::clear_cache`; cache clear is global, site data per origin | direct; callback reported as Event |
| `CloseBrowser` | protocol `Shutdown`, drop `Servo`, exit; supervisor kills tree | direct |

### event mapping

| current `Event` | Servo source | status |
| --- | --- | --- |
| `Status` | supervisor handshake, process exit, protocol errors; engine version and commit | direct |
| `TargetCreated`, `TargetUpdated`, `TargetDestroyed` | `request_create_new`, `notify_url_changed`, `notify_page_title_changed`, `notify_closed`, `notify_crashed` | direct; shell ignores non-tab webviews |
| `TabsRestored` | shell-owned restore: shell reissues NewTab/Navigate and zoom; engine has no connection-scoped target list | simplified |
| `Frame` | `notify_new_frame_ready` + `paint` + shared-memory frame with damage | replaced, no jpeg |
| `History` | `notify_history_changed(entries, current)`, `can_go_back`/`forward` | direct |
| `DownloadStarted`, `DownloadProgress` | no download hook in `WebViewDelegate` 0.9.0 | gap, engine patch and shell download store |
| `Eval` | `evaluate_javascript` callback with shell tag; errors surfaced | direct |
| `NavigateFailed` | load status, `ServoError` and status text only; error code and failed-navigation page need a spike and probably a patch | gap |
| `Loading` | `notify_load_status_changed(LoadStatus)` | direct |
| `DialogOpened`, `DialogClosed` | embedder controls and `servoshell`-style response; shell keeps its modal UI | direct |
| `FileDialogResult` | no async result; FilePicker response is the answer | removed |
| `PdfSaved` | blocked on print gap | gap |
| `BrowsingDataCleared` | async callbacks from `SiteDataManager`/`NetworkManager` | direct |
| `Error` | `ServoDelegate::notify_error`, protocol errors, delegate errors | direct |

Loading through `libservo` already exposes hooks for navigation, history, load status, title, URL, favicon, dialogs, file picker, permissions, unload prompts, popups, IME, zoom, clipboard, accessibility and site data. Gaps needing engine work before a default switch: stop loading, downloads, print/PDF, failed-navigation error detail, and native find-in-page if the JS find script is not good enough. Extensions (`chrome.*`) are not provided by the Servo embedder; the shell-hosted tier of `docs/specs/extensions.md` is the only near-term path.

## bloodline shell disposition

Bloodline stays the product shell and the main repo. It keeps its identity and chrome; only the engine transport changes.

- keep: egui chrome, tab strip, omnibox, landing page, context menu, history, bookmarks, downloads UI, session restore, settings, clear-data panel, find bar, zoom, dialogs, file picker, PDF entry (disabled until print exists), status bar and perf counter, `src/store.rs`, `src/nav.rs`, `src/perf.rs`, data-dir layout and instance lock.
- refactor: `src/cdp.rs` splits into shell state (tabs, downloads, dialogs, find, zoom, clear data, restore, tab snapshot) and transports (`src/backend/mod.rs`, `backend/blood.rs`, `backend/servo.rs`). The focus ring moves to a `UserContentManager` script or stays an `evaluate_javascript` inject if Servo's default outlines need it; re-test rather than assume it is needed. `src/engine.rs` becomes generic supervision: spawn `bloodline-engine` (the new default), keep legacy `--engine`/`--connect` Blood paths behind the `blood` backend during transition. `src/settings.rs` gets `backend: "servo" | "blood"` and version 2, with v1 files read and migrated. `main.rs` help text, `--connect`/`--tunnel` become Blood-only legacy flags.
- delete when Servo gates pass: Blood default launcher and WSL assumptions, path translation helpers (`translated_download_dir`, wsl file picker translation), `tokio-tungstenite`, `base64`, `jpeg-decoder`, screencast ack plumbing and its decode thread, and every workaround listed in `README.md` limits that exists only for Blood CDP bugs (error page via `errorText`, delayed `targetInfoChanged`, title lag, stop partial document, clear-data workarounds, favicon canvas probe, missing beforeunload prompt). Remove them as each is confirmed unnecessary on Servo, not before.
- keep building in parallel during transition: shell-owned parity work that does not depend on the engine (clear-data UI, session state, history/bookmark/session store polish, landing page, keyboard/focus UX, downloads list, find bar, PDF entry wiring, tests). Do not build new Blood-only engine features; media and IME work in `docs/specs/media.md` is superseded by Servo's GStreamer and input stack and should be re-planned after the spike.

## perf and memory program

Blood's 26 MB binary / 29 MB crawl is the benchmark flavor, not the target. Servo's floor is higher; budgets are per state and provisional until the spike measures this machine. Targets are for the combined shell + engine process tree on a 1280x800 window, cold start, after 5 s idle settle.

| state | budget (gate) | target | measure |
| --- | --- | --- | --- |
| shell only, no engine | 90 MB | 60 MB | private bytes |
| blank tab, engine running, landing shown | 400 MB | 300 MB | private bytes, all processes |
| simple fixture (static HTML/CSS, small JS) | 500 MB | 350 MB | private bytes, peak after load |
| heavy page (news app or docs app, single tab) | 800 MB | 600 MB | private bytes, peak after load; also about:memory breakdown |
| each extra same-site tab | 70 MB | 40 MB | marginal private bytes |
| each extra cross-site tab | 160 MB | 100 MB | marginal private bytes |
| cold start to first paint, blank | 800 ms | 450 ms | wall clock, process spawn to frame ack |
| local fixture navigation to first paint | 250 ms | 150 ms | wall clock, navigate to frame ack |
| input-to-frame p95 (scroll, click, typing) | 50 ms | 33 ms | injected timestamp to presented frame ack |
| installed engine size | 220 MB | 150 MB | stripped binaries plus DLLs |
| idle CPU, settled | 1 percent | 0.5 percent | 10 s average, no animation |

Measurement method: record RSS/working set and private bytes per process (shell, engine, each Servo content process) with Windows process memory counters; take idle plus peak per state; keep shell and engine separate as `parity.md` requires. Startup and input-to-frame use timestamps inside the protocol and ETW/WPR traces for attribution; page-load marks use Servo's perfetto/interval profiling (`--profile profiling`, `tracing`, `-p`) and fixture-server request logs. `about:memory` and `create_memory_report` show where engine bytes are. Run A/B on one machine, same profile, fixed frequency, 20 repetitions, report median and p95, never the best run. Conformance runs before and after every optimization; a patch that changes WPT expectations is a parity change and needs a reason.

Candidate optimizations, ranked by return over risk:

1. Direct surfaces: shared-memory BGRA frames with damage rects, no JPEG, no base64, no websocket, incremental egui texture updates. Highest return, low risk, part of the protocol from day one.
2. Build profile: `production-stripped` (LTO, codegen-units 1, opt-level=s), LLD, release stripping, remove unused features from the shipped engine (webxr, bluetooth, geolocation until needed; keep webgl/webgpu/devtools unless a parity decision says otherwise), try PGO on msprof/clang-cl in a later pass. Measure binary size and startup; no conformance features dropped for size.
3. Lazy tab and process cost: create a WebView only on first navigation (a landing-page tab costs one texture and no engine view), defer content processes until a page loads, avoid duplicate frame copies. Low risk, direct idle-memory win.
4. Process model: measure single-process vs `Opts.multiprocess` vs per-tab content processes on Windows. Prefer Servo's multiprocess for crash isolation and site isolation once its tab memory cost is understood; push same-site process reuse upstream rather than turning isolation off to hit a number.
5. Allocator: measure jemalloc (not enabled on Windows in servoshell), mimalloc and the system heap for shell and engine, including tuning decay/retained memory; watch SpiderMonkey and ANGLE interactions. Medium risk, cheap to test.
6. Engine caches and GC: tune `network_http_cache_size`, disk cache size, image cache, history length, GC prefs (`js_mem_gc_*`) from about:memory data, not guesses. Never shrink caches below what page loads need; re-run load benchmarks.
7. Upstream Servo wins: incremental layout, WebRender texture cache, style sharing, process sharing, shader caching, startup work. File upstream with tests; carry in the fork only until merged.
8. Shell polish: remove tokio/tungstenite/base64/jpeg crates after the Blood backend goes, strip and LTO the shell, avoid re-uploading unchanged frame regions, keep the perf counter showing shell and engine separately.

Fork discipline: fork point for this phase is Servo `v0.9.0` (commit hash recorded in the host crate's `Cargo.toml`); preferably consume released `servo` crates and patch only the crates that need changes via `[patch]` path entries. Branches: `bloodline-engine` tracks the pinned tag, each local patch is one commit with a written reason and a test; rebase onto each Servo release. Prefer upstream PRs for everything portable; drop local patches as they land. Keep the non-engine host (`bloodline-engine` binary in this repo) in our own crate so it is not part of the fork diff. Track patch count and age; if the rebase diff grows past a few hundred lines outside upstreamed changes, stop and redesign.

## phasing and gates

Effort estimates assume one experienced Rust engineer and a fast Windows dev machine; Servo builds are long and the first build is a half to full day.

| phase | effort | exit gate |
| --- | --- | --- |
| 0. spike | 1 to 2 weeks | Servo and servoshell build on Windows from a clean checkout with pinned steps; `winit_minimal` runs; a prototype hidden-window `OffscreenRenderingContext` renders a fixture page and copies frames to a separate test process at usable scroll rates; Windows blank/simple/heavy memory, startup, binary size and input-to-frame numbers recorded; gaps (stop, downloads, print, error page, multiprocess, allocator) confirmed against the API |
| 1. single tab embed | 2 to 4 weeks | `bloodline-engine` speaks BLENG/1, hosts one WebView, shows a fixture page in bloodline behind `--backend servo-spike`; navigation, title, url, loading, resize, zoom, mouse, wheel, keyboard, IME commit, focus and favicon work; frame transport has damage rects and acks |
| 2. backend swap behind flag | 3 to 6 weeks | `cdp.rs` split done, `EngineBackend` trait and Servo backend complete; tabs, popups, history, dialogs, file picker, clear data, find, session restore and clear-data panel work on Servo; shell state code has no Blood-only assumptions; browse-check runs against the Servo path |
| 3. parity gate and gaps | 4 to 8 weeks (engine work parallel) | full parity matrix and real-site list pass with no regression against the pinned baseline; downloads, stop loading, failed-navigation error page, crash recovery and print/PDF resolved or explicitly waived by the owner; WPT/test262 subset baseline recorded and not below the pinned tag; multiprocess decision made and documented |
| 4. default Servo | 1 to 2 weeks | default backend flips to Servo; Blood remains opt-in for one release; budgets met or each miss has a named owner and date; packaging notes (DLLs, GStreamer if enabled, signing) written |
| 5. Blood removal | 1 to 2 weeks | Blood backend, transports, WSL workarounds and default launcher deleted from bloodline; Blood automation lives separately; no regression in the release that drops it |

First milestone next week: a `--backend servo-spike` build in this repo where a separate engine process built from Servo `v0.9.0` paints `tools/fixture-site.mjs` in the bloodline window, plus a one-page measurement note with blank/simple/heavy private bytes, cold start, scroll input-to-frame, binary size and the confirmed gap list. No default change and no new dependencies in the default path until that note exists.

Kill criteria:

- spike: clean Windows build not reproducible in two working days, or blank-tab combined private bytes above 1 GB, or scroll input-to-frame p95 above 100 ms on the dev machine after the direct-surface path, or offscreen hardware rendering not viable on Windows. Then stop and revisit in-process/Chromium options instead of pushing on.
- phase 2: core matrix (static, forms, JS input, dialogs, popups, tabs, navigation) under 90 percent in four weeks; or the engine protocol needs invasive Servo changes just to show a page.
- phase 3: stop/downloads/error page/print require more than about 8 to 12 engineer-weeks with no upstream path, or WPT/test262 regressions cannot be held at the pinned baseline.
- maintenance: fork rebase takes more than a week per Servo release or upstream releases break the pinned build repeatedly; fall back to a smaller patch set or an upstream-only policy.

## risks, licensing, open questions

- maturity and compatibility risk: Servo is real and improving fast (0.9.0 notes, Speedometer and memory gains) but upstream standings on WPT/Interop are behind Chrome, and third-party forks report much higher patched scores than upstream nightlies. Baseline and gate on our own pinned build and real-site list. Real sites may still fail where Chrome works; that is the parity gap to close, not a reason to hide it.
- Windows sandbox: Servo has no OS sandbox on Windows (`create_sandbox` panics) and multiprocess is off by default. Process separation and a killed-on-exit job object are not a security sandbox. Do not market untrusted-site safety until this is solved or clearly disclosed.
- media: GStreamer on Windows means shipping DLLs, possibly FFmpeg libraries and codec patent exposure (H.264/AAC). Media is not required to start the transition; decide GStreamer bundling, Windows codec plugins and legal terms in phase 3. `docs/specs/media.md`'s helper design is retired.
- build and supply chain: SpiderMonkey via prebuilt artifacts, moztools, clang-cl/lld-link and MSVC ATL make the Windows toolchain heavy; CI needs long build caches; fork must keep mozjs ABI matched to the crate version.
- PDF, downloads, stop loading, native find and extensions are real missing pieces. Each needs an owner, an upstream or fork patch, or an explicit product waiver before default.
- upstream AI policy: no AI-generated content upstream. Budget human time to write and review upstream patches; our agents can work in the fork and in bloodline, not directly in Servo PRs.
- licensing: Servo is MPL-2.0, file-level copyleft. Keep copyright and license notices on every MPL file; modified MPL files and the fork source must be made available under MPL when we ship binaries; our new files (shell, protocol, host) stay under our license (MITNC-1.0) with a clear separation; MPL grants patent rights but no trademark rights, so do not imply Servo endorsement. GStreamer is LGPL; codec patents and any FFmpeg DLLs need review before shipping media.
- memory expectation: even optimistic Linux headless numbers put a blank Servo page near 200 MB; Windows with GPU, fonts and shell will be higher. The product promise becomes "better than Chromium-class engines on parity", not "29 MB".

Open questions:

- offscreen hardware rendering on a hidden HWND: works with surfman/ANGLE on Windows? What is `read_to_image`/texture-copy cost at 1280x800, and is a shared D3D11 texture to egui worth it later?
- what are the real Windows numbers for blank, simple and heavy states, and which budgets above survive contact with them?
- how large are the patches for stop loading, downloads, print/PDF and failed-navigation error detail, and will upstream take them?
- enable multiprocess by default for security isolation even though Windows has no sandbox, and accept the per-tab memory cost?
- media scope on Windows: GStreamer bundle with open codecs first, or ship without media until phase 3?
- do we keep a Blood backend for automation inside bloodline, or move Blood automation and `tools/*.mjs` to the Blood repo at phase 2?
- which WPT/test262 subsets and real-site list form the fixed baseline, and who runs the Windows CI jobs?
