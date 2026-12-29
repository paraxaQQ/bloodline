# extensions

Shell-managed code that runs beside pages. `bloodline` owns manifests, consent, storage and policy; the engine owns documents, JavaScript execution and network I/O. Nothing in this spec is implemented yet. The first target is shell-hosted userscripts and content scripts over the existing CDP connection. A useful Manifest V3 subset needs engine protocol work.

## what exists today

### shell

- `src/cdp.rs` owns one browser websocket, one flat CDP session per tab, and the `Cmd` / `Event` split described in `AGENTS.md`. `Conn::on_attached` registers the focus-ring preload through `Page.addScriptToEvaluateOnNewDocument` and runs it once with `Runtime.evaluate`; shell scripts such as find, favicon probing and copy already use `Runtime.evaluate`.
- `src/app.rs` owns all chrome: tabs, toolbar, menus, dialogs, panels, shortcuts and the page surface. `src/store.rs` writes shell JSON files atomically through `write_json`.
- There is no extension code in the shell. `README.md` lists extensions as a limit.
- `src/cdp.rs` drops every target whose type is not `page`, and turns every `page` target into a tab. Extension pages and workers need explicit routing before they can exist.

### engine 0.1.12

- Source inspection at tag `v0.1.12` shows handlers for `Page.createIsolatedWorld`, `Page.addScriptToEvaluateOnNewDocument` with `worldName`, `Page.removeScriptToEvaluateOnNewDocument`, `Runtime.addBinding` with `executionContextName`, `Fetch.enable` and its continue / fulfill / fail family, `Network.setBlockedURLs`, `Target.createBrowserContext` and `Page.setBypassCSP`. Upstream docs describe isolated worlds with separate globals over the same DOM. Handlers are partial and some CDP commands acknowledge without applying their effect, so probe the installed binary before depending on one. This spec uses source inspection, not a live probe.
- The engine has its own unpacked extension path in `pkg/app/control_extensions.blood` and `pkg/engine/web/worker_extensions.blood`. It is gated in `pkg/app/cdp_cli.blood`: addons are enabled only for a local, token-free automation launch over a pipe or `--remote-debugging-port=0` with `--enable-automation`. `serve --cdp --port 9222` disables addons and the `Extensions.*` commands fail there. Bloodline connects in serve mode, often through a tunnel.
- That engine path accepts up to 16 unpacked MV3 directories. It injects `content_scripts` (`matches`, `exclude_matches`, `js`, `all_frames`, no CSS) into an isolated world per extension, starts `background.service_worker` as a worker target whose globals are `ServiceWorkerGlobalScope`, and opens `action.default_popup` as a page target through `Extensions.triggerAction`. Limits: content scripts get no `chrome.*` APIs; the worker gets only `chrome.runtime.id`, `chrome.runtime.getURL` and `chrome.action.onClicked`; there is no storage, messaging, tabs, declarative rules, icons, options page, commands or `web_accessible_resources`; `chrome-extension://` is not served as a resource scheme, only the entry source is loaded; addons live in engine memory and vanish on engine exit.
- The engine addon path is not usable for bloodline today and is not the foundation of this design. It is a reference for ID derivation and for how an engine worker can run isolated from pages, and a possible upstream base if serve mode later permits per-client extensions.

## tiers

- bookmarklets: one-shot JavaScript evaluated in the page's main world on an explicit user action. Useful on its own, but not an extension: no isolation, no storage, no matching, and page code shares the world. Not covered by this spec.
- tier 1, userscripts: one script file with a metadata header, matched against the document URL, run in a per-script isolated world. One script can be installed from a file, disabled, removed, and is re-injected after navigation. No popup, background, messaging or network blocking.
- tier 2, Manifest V3 subset: an unpacked directory with `manifest.json`, content scripts, an optional action popup, options page, `chrome.storage.local`, one-shot runtime messaging, static declarative blocking rules, and later a service-worker subset. Compatibility is explicitly partial; `chrome.*` exists only where listed here.

## manifest subset

Structural errors reject install: not `manifest_version` 3, missing `name` or `version`, bad match patterns, missing files, paths escaping the package, symlinks inside the package. Unsupported API permissions reject install and name the entries. Unsupported manifest keys are reported at install and in the manager, and the extension loads without that capability.

| field | behavior |
| --- | --- |
| `manifest_version`, `name`, `version`, `description` | required as in MV3 except `description`; `version` is 1 to 4 dot-separated integers. |
| `icons`, `action.default_icon` | PNG files in the package. The shell picks the nearest size from 16, 32, 48 and 128; no SVG and no remote URLs. |
| `action` | `default_title`, `default_icon`, `default_popup`. Without a popup, clicking fires `chrome.action.onClicked`. No badge, title update or enable APIs in v1. |
| `content_scripts` | `matches`, `exclude_matches`, `js`, `run_at` (`document_start`, `document_end`, `document_idle`). `all_frames: true`, `css` and `world: "MAIN"` are rejected in v1; top frame only, isolated world only. |
| `background.service_worker`, `background.type` | accepted for phase 4 onward. Before then, install warns and the extension has no background; `type: "module"` is supported only if the worker target loads modules. |
| `options_ui.page`, `options_page` | extension page opened in a tab. |
| `permissions` | `storage` only, from phase 3. Any other API permission rejects install. |
| `host_permissions` | accepted with a warning, not used. Host access comes only from `content_scripts.matches`; no cross-origin fetch or CORS bypass in this design. |
| `commands` | `_execute_action` only. Other commands are reported as unsupported. |
| `declarative_net_request.rule_resources` | phase 2. Static rulesets with `block`, `allow`, `urlFilter`, `resourceTypes`, `priority`. Regex filters, redirects, header edits and dynamic rules are rejected. |
| everything else | reported as unsupported and left off. This includes `web_accessible_resources`, `side_panel`, `devtools_page`, `sandbox`, `chrome_url_overrides`, `externally_connectable`, `optional_permissions`, `oauth2` and `storage.sync`. |

Match patterns are the usual scheme, host and path form plus `<all_urls>`. Schemes are `http`, `https` and `*` (both). Hosts are `*`, `*.example.com` (the domain and its subdomains) or an exact host; ports are not matched. Paths are globs where `*` matches any characters, and the query string is part of the path. `<all_urls>` means http and https only. `file:`, `ftp:`, `data:` and `about:` patterns are rejected. Scheme and host compare case-insensitively; path comparison is case-sensitive. Matching runs in the shell against the document URL when each document starts and again before any shell-to-content delivery.

Extension IDs use the upstream engine derivation so they can line up with engine addons later: the first 16 bytes of SHA-256 over the decoded manifest `key` when present, otherwise over the absolute source path, mapped to the letters a to p.

## architecture

### modules

- `src/ext/`: pure extension logic with no egui or websocket dependency.
  - `manifest.rs`: parse and validate the subset, collect warnings and unsupported entries.
  - `match.rs`: match-pattern parser and matcher, shared by content scripts and userscripts.
  - `package.rs`: copy and read an unpacked directory with canonical-path checks, symlink rejection, regular-file checks and size limits.
  - `bridge.rs`: static JavaScript prelude for the `chrome.*` surface and the wrapper source registered per extension.
  - `store.rs`: installed index and `storage.local` files. Same atomic temp-file-and-rename pattern as `src/store.rs`, corrupt-file backup policy included.
  - `rules.rs`: compile static declarative rules and userscript match sets into an engine rule list; fallback matching for CDP interception.
  - `runtime.rs`: extension state machine, event routing, pending requests, quotas and background lifecycle.
- `src/cdp.rs`: owns the connected `ext::Runtime`, turns runtime actions into CDP requests, forwards `Runtime.bindingCalled`, context, target and paused-request events, and emits extension events to the app. Blocking file work (package copy, storage flush) runs off the tokio task on a worker thread and returns through a channel; the connection task only owns protocol and in-memory state.
- `src/app.rs`: extension manager, consent modal, toolbar action buttons, popup surface and options tab. It sends `Cmd::Ext(...)` and renders snapshots from `Event::Ext(...)`; it never reads extension files or storage directly.
- `src/main.rs`: add the module; phases 1 to 3 need no new crate dependency (`serde_json`, `png` and `jpeg-decoder` are already present). No JavaScript engine is added to the shell.

### lifecycle

1. the user picks an unpacked directory in the manager. The shell reads `manifest.json`, validates the subset, checks file limits and computes the extension ID.
2. the consent modal lists name, version, source path, every host pattern that can be read or changed, requested permissions, unsupported fields and the no-sandbox warning. Nothing is copied or enabled without confirmation.
3. on accept the package is copied to the data dir. The record is written to `extensions/index.json` and the manager shows the enabled extension.
4. on every page attach, and on every fresh page after reconnect, the cdp task registers one preload per enabled extension with content scripts or userscripts. Enabling for already open tabs creates the isolated world with `Page.createIsolatedWorld` and evaluates the same wrapper once.
5. disabling removes the preloads from every attached session and clears extension targets and rules. Code already executed in a live document stays until that document navigates; the manager says so.
6. re-enabling or reloading bumps a package generation. Existing documents keep the old world until navigation; new documents get the new wrapper. Pending requests from the old generation fail.

Reconnect and engine restart drop all engine targets. The shell re-registers preloads on the fresh sessions that `on_attached` sees during tab restoration, re-pushes network rules, and forgets popup and worker targets. Storage, installed packages and enabled flags are shell state and survive.

### content injection

- Each extension or userscript gets its own CDP world name, `bloodline-ext-<id>` or `bloodline-user-<n>`. `Page.addScriptToEvaluateOnNewDocument` receives `{ "worldName": world, "source": wrapper }`; the returned identifier is stored so disable can call `Page.removeScriptToEvaluateOnNewDocument`.
- The wrapper runs for every new http or https document in the tab, checks the world's match list against `location.href`, and only on a match installs the bridge prelude and runs the matching files in declared order. Running the guard on every document is cheap and closes the race between navigation and shell-side URL tracking.
- `run_at` is implemented inside the wrapper: `document_start` runs immediately, `document_end` waits for `DOMContentLoaded`, `document_idle` waits for `load` or readyState completion. A match that happens in a subframe is not reached in v1 because the engine preload frame scope is unverified; top frame only.
- The preload executes from the engine, not a page `<script>` element, so page CSP does not block it and `Page.setBypassCSP` is not used. The prelude and user code share the isolated world's globals; the page's main world never sees them. DOM is shared, so page scripts can see DOM changes and extension code must not hold secrets.
- Limits at install: 32 enabled extensions with scripts, 512 KiB total content script source per extension, 2 MiB total preload source across enabled extensions. A wrapper larger than that is rejected rather than slowing every document in every tab.

### messaging and bindings

- The prelude in a content world calls `Runtime.addBinding` with `name: "bloodlineExtSend"` and `executionContextName` set to the world. Calls arrive as `Runtime.bindingCalled` carrying the context id and a JSON payload from the extension world.
- The payload is `{ ext, generation, kind, id, body }`. The shell rejects payloads whose extension does not own the world, over 1 MiB, with unknown kind, or from a stale generation. The world name and context id come from the CDP event, not from the payload.
- Shell-to-world replies and deliveries use `Runtime.evaluate` with the recorded `executionContextId`, calling an internal resolver installed by the prelude. `contextId` comes from the binding event or from `Runtime.executionContextCreated`; ids are dropped on `Runtime.executionContextDestroyed`, `Page.frameNavigated` and target loss, and pending requests fail with a disconnected error instead of hanging.
- `chrome.runtime.sendMessage` is one-shot request and response with JSON bodies. A content script message goes to the extension's background worker when phase 4 exists, otherwise to open extension pages of the same extension. `chrome.runtime.onMessage` replies through the sendResponse callback or a resolved promise; `return true` keeps the reply channel open until the reply or timeout (5 s). No `runtime.connect`, ports, cross-extension messaging or `externally_connectable` in v1.
- `chrome.tabs.sendMessage(tabId, message)` needs an extension-visible integer tab id. The shell maps stable integer ids for the connection to engine target ids and invalidates them on reconnect. Content scripts get no tab id except through messages. No other `chrome.tabs` methods in v1.

### storage

- `chrome.storage.local.get`, `set`, `remove`, `clear` with both callback and promise forms. Keys are strings; values are JSON values. Backed by `<data-dir>/extensions/<id>/storage.local.json` under a 10 MiB per-extension quota; exceeding it rejects with a quota error and writes nothing.
- Writes go through the same atomic temp-file-and-rename path as other store files on a worker thread. The runtime applies a write to its in-memory copy only after the rename succeeds. `storage.sync` and `storage.session` are absent; a missing namespace throws a clear error rather than silently pretending to sync.

### declarative blocking

- Target design: the shell compiles all enabled static rulesets into one flat rule list and pushes it to the engine per connection. The engine enforces it in the page's network layer before sending, with no per-request shell round-trip. Rules die with the connection and are re-pushed on reconnect. The engine side is a proposed protocol addition, not present in 0.1.12.
- Rules support `block` and `allow`, `urlFilter`, `resourceTypes`, `priority`, and match on request URL plus resource type. Allow wins over block at the same priority; higher priority wins. Navigation, subresource, fetch and XHR requests are in scope. WebSocket, workers, redirect hops and cache behavior need explicit engine tests before being claimed.
- CDP-only fallback: per-tab `Fetch.enable` plus `Fetch.requestPaused`, with the shell matching and calling `Fetch.failRequest` or `Fetch.continueRequest`. Every matched request pays a websocket round-trip, and upstream documents that a script or layout waiting more than about half a second while requests are held causes them to be released. Blocking is therefore best-effort and can stall pages; not a default.
- `Network.setBlockedURLs` exists but only blocks plain URL patterns: no resource types, no allow rules, no priorities. It is a possible stopgap for a simple host blocklist, not a declarative rule engine.

### background execution

- Shell-hosted event loop only, no JavaScript: the shell can own queues, timers, wake policy and routing, but executing `background.service_worker` needs a JS runtime. Adding one to the shell (QuickJS, Boa, V8) duplicates the engine, adds a dependency and a second API surface, and breaks the rule that the engine owns JavaScript. Rejected.
- Recommended execution: an engine extension worker target under the proposed package protocol. It runs with `ServiceWorkerGlobalScope`, no `window`, `document` or DOM, bounded by the engine's normal page process limits. The shell installs the bridge prelude before the worker script, routes events into it and evaluates listeners there.
- Lifecycle: the shell starts a worker lazily on the first event that has a registered listener. The prelude records listener registrations through the binding, so the shell knows which events wake the worker. The worker suspends after 30 s without pending work or events. In-memory state is lost on suspension, crash or engine restart; only `storage.local` persists. Events that arrive while the worker starts are queued in order; events for extensions with no background are dropped with an error to the sender.
- Event subset: `runtime.onInstalled`, `action.onClicked`, `runtime.onMessage`, `storage.onChanged`. `tabs.onUpdated` is a phase 4 stretch item. No persistent background pages, `chrome.alarms`, notifications or ports.
- A hidden page target used as a worker is rejected as a shipped mechanism: it has a window and DOM, appears to target discovery, needs screencast suppression and has the wrong globals. It is not a service worker and will mislead extension authors.

### extension pages, popup and options

- Extension pages need a real origin. Proposed engine support registers a package from the shell connection and serves `chrome-extension://<id>/...` from it, with a distinct origin per extension, package-only path resolution, MIME types, and a CSP header (`script-src 'self'; object-src 'self'`) on extension documents. Without this, popup and options pages do not ship.
- A loopback HTTP server in the shell serving package files is rejected: it exposes package files to other local processes, gives pages an http origin that is not `chrome-extension://`, and breaks origin and CSP assumptions.
- The toolbar action opens `action.default_popup` as an extension page target. The shell attaches, starts its own screencast, and draws frames in an egui popup anchored under the action button. It measures content size once (`scrollWidth` / `scrollHeight`) and clamps to 160 to 800 px wide and 60 to 600 px high. Pointer, wheel and keyboard input go to the popup session, not the tab; Escape, a click outside, tab switch, extension disable or navigation closes the target.
- `cdp.rs` changes for this: per-target viewport in place of the single `Conn.viewport`, cast and decode routing per target, an auxiliary-target table, and target classification before `on_target_created` adds a tab. Current `on_target_created` / `on_target_updated` reject types other than `page` and treat every page target as a tab, which would put popups and extension pages into the tab strip and session restore.
- Options pages open as a tab marked extension-owned. They are not written to history or `session.json`, and are not restored after exit. `chrome-extension://` URLs in the omnibox open only installed, enabled extensions or fail with an error page.

### toolbar, commands and permissions

- Enabled extensions with `action` show a 16 px PNG icon next to existing toolbar buttons; tooltips use `default_title`. Overflow goes into the menu. Icons are decoded by the existing image path in `src/app.rs`. Extensions without `action` get no toolbar button.
- `commands._execute_action` is the only command. Its default suggestion is shown in the manager; the shell assigns the shortcut only if it does not collide with an existing shell shortcut or another extension. No user shortcut editor in v1, and no `chrome.commands` API.
- Consent grants all `content_scripts.matches` hosts at install. There are no optional hosts and no per-site toggle. While enabled, code runs on every matching top-level document, including before the user interacts. A manifest change or package reload that adds hosts or permissions requires a new consent prompt; changing only code or an already granted host does not.
- Unsupported manifest keys and rejected permissions appear in the manager for as long as the extension is installed. There is no hidden partial grant.

### data dir

```
<data-dir>/extensions/
  index.json
  <id>/package/manifest.json, scripts, icons, pages
  <id>/storage.local.json
```

`index.json` shape:

```json
{
  "version": 1,
  "extensions": [
    {
      "id": "lkhibglpipabmpokebebeanofnkocccd",
      "name": "Example",
      "version": "1.4.0",
      "source_path": "C:\\src\\example-ext",
      "enabled": true,
      "granted_hosts": ["https://*.example.com/*"],
      "package_sha256": "<64 hex chars>"
    }
  ]
}
```

`source_path` is only used by explicit reload to recopy the package. Runtime reads always come from the immutable package copy. Reinstalling the same ID replaces the package and keeps `storage.local.json`. Missing files start empty; corrupt files are backed up as `.bak` and loaded as empty with a warning, matching `src/store.rs`.

## protocol additions

### `src/cdp.rs`

- new `Cmd` variants: `Ext(ext::Cmd)` for install, load, enable, disable, remove, reload, consent answers, popup open and close; world-aware `Preload` registration and removal; `EvalInWorld { tab, frame_id, world, context_id, tag, script }`; `Binding` add and remove; `ExtRules { rules }` once the engine supports it.
- new `Event` variants: `BindingCalled { tab, context_id, world, payload }`, `ContextCreated`, `ContextDestroyed`, `PreloadChanged`, `RequestPaused` for the fallback, and `Ext(...)` snapshot and error updates for the app.
- `on_attached` registers extension preloads and bindings next to the focus-ring registration, including while the connection is restoring tabs. `on_message` routes the new events instead of dropping them in the `_ => {}` arm.
- new methods are string literals passed to `Conn::request`; no dynamic method plumbing is required. `Runtime.evaluate` for shell UI keeps its existing path and never runs extension code.

### engine (proposed, upstream or a documented local fork)

1. package hosting: register and unregister a package for the calling client, serve `chrome-extension://<id>/...` with per-extension origins and CSP, enforce `web_accessible_resources` once that field is supported, and scope pages, workers and rules to that client's context. A shared or token-protected engine must not accept packages that affect other clients.
2. extension worker targets: create, wake and suspend a DOM-less worker target for a registered package, visible only to the owning client, with a prelude hook before the worker script runs.
3. declarative rules: install and clear a compiled rule list per client, enforced in the page network layer with resource types, allow rules and priority.
4. confirm preload behavior: `Page.addScriptToEvaluateOnNewDocument` with `worldName` applies only in that world, `Runtime.addBinding` with `executionContextName` reaches only that world and disappears with the document, and `Runtime.executionContextCreated` identifies frames. Subframe preload scope is needed before `all_frames`.

Using upstream `Extensions.loadUnpacked` as a shortcut is not enough: in 0.1.12 it reads paths on the engine host, is disabled in serve mode, and provides none of storage, messaging, rules, extension resources or persistent state.

## security model

- Installed extensions are trusted code, like the shell itself. Pages are untrusted input. Content script worlds isolate JavaScript globals but share the DOM; the page can observe, mutate or replace anything the script touches. Do not put credentials or tokens in content scripts.
- Extension API calls cross a narrow bridge: validated JSON messages over `Runtime.addBinding`, answered by the shell. Extension code gets no filesystem, process, shell-settings, history, bookmark, download, cookie or dialog API, no native messaging and no sockets beyond normal page `fetch`.
- Host access is fail-closed: a world is only evaluated on a URL matching that extension's approved patterns and only in http or https documents. Pages cannot ask the shell for package files, storage or script evaluation.
- Extension pages get a distinct origin through the engine package scheme, never the shell file system or a loopback server. The engine enforces CSP for those pages; extension code still has no native privileges.
- There is no sandbox. The engine is pre-alpha, has no OS sandbox and its TLS is unaudited. Extension JavaScript runs in the same JS engine as page JavaScript inside an engine page process; an engine bug reachable from a page is reachable from an extension, and vice versa. Process-per-page limits a hang or crash to one target, not memory-safety failures. Workers are not a security boundary upstream either.
- Without sandboxing or process isolation these are out of reach and must not be promised: safe execution of untrusted store extensions, signed or verified automatic updates, per-extension privilege separation, secrets held away from page processes, blocking a malicious extension from reading or changing any page it matches, CPU or memory isolation inside a page, and `webRequest`-style blocking or native messaging.

## milestones

Estimates assume one engineer familiar with the Rust shell and the Blood engine. Engine items are upstream work done alongside the shell; they dominate the calendar and can slip independently.

### 1. userscripts and content injection

- scope: `ext` manifest subset for `content_scripts` and userscripts (`@name`, `@match`, `@exclude-match`, `@run-at`), install from file or folder, manager and consent modal, per-extension isolated worlds, preload registration in `on_attached`, enable/disable/remove, wrapper matching and `run_at`.
- effort: 2 to 3 weeks including UI and tests. Core injection is about 3 to 5 days.
- risk: medium-low. Depends on isolated-world preloads behaving in the installed engine; probe `worldName`, `Runtime.addBinding` and context events on day one and stop if they do not hold. Per-document wrapper cost grows with enabled extensions and is capped.
- verification: unit tests for manifest, match patterns, wrapper generation and corruption handling; fake-socket tests in `cdp.rs` asserting preload world names, bindings and registration during attach and restore; a throwaway-engine fixture script (like `tools/browse-check.mjs`) proving a match changes the DOM, an exclude or different host does not, page globals never see extension state, strict-CSP pages still get the script, navigation runs it once, disable removes it, and an engine restart restores it.
- non-goals: popups, storage, messaging, background, network blocking, CSS injection, subframes, `world: "MAIN"`, bookmarklets, updates.

### 2. declarative blocking

- scope: static `declarative_net_request.rule_resources`, compiled in the shell, enforced by an engine network rule hook per client, manager display of rule counts and errors. Optional stopgap using `Network.setBlockedURLs` for plain URL patterns only if labeled as such.
- effort: 5 to 9 weeks end to end (engine rule hook and tests 3 to 5 weeks, shell compiler and UI 2 to 4 weeks). The stopgap is 3 to 5 days.
- risk: high. Request paths include navigations, redirects, subresources, preflights, workers and cache. Wrong allow handling breaks pages; the HTTP cache can hide blocked requests. The CDP fallback is too slow and too easy to deadlock for general use.
- verification: fixture server logs what arrives; blocked image, script, XHR, subframe and navigation produce no request; allow rules override at equal priority and priority ordering holds; unrelated hosts and types pass untouched; redirect hops are checked against rules; slow pages never stall; disabling clears rules immediately; reconnect re-pushes rules; engine restart without the shell has no rules.
- non-goals: `webRequest` API, regex filters, redirects, header or body changes, dynamic rules, per-request shell round-trips as the default, cosmetic filtering, userscript network blocking.

### 3. action pages, storage and messaging

- scope: toolbar action, popup surface, options tab, `chrome.storage.local`, one-shot runtime messaging between content scripts and extension pages, engine package hosting with `chrome-extension://` origins, extension target routing and per-target viewports. No background.
- effort: 5 to 8 weeks (engine package hosting and origin 2 to 3 weeks, popup surface and target routing 2 to 3 weeks, storage and messages 1 to 2 weeks).
- risk: high. Popup focus and input routing, extension origin and CSP enforcement, navigation destroying contexts and pending replies, and reconnect behavior are all easy to get subtly wrong.
- verification: fixture extension with popup and options page; popup sets storage and a content script reads it after reload; storage persists across shell exit and engine restart; quota rejection writes nothing; messages reach only the same extension and reject on unknown receiver, timeout or navigation; page scripts cannot call the extension binding or load non-public extension files; inline script in a popup is blocked by extension CSP; popup closes on Escape, outside click and tab switch; options tab never appears in history or session.
- non-goals: background worker, `runtime.connect` ports, cross-extension messaging, `storage.sync` or `session`, `host_permissions` fetch and CORS bypass, `chrome.tabs` beyond `sendMessage`, cookies/scripting/bookmarks/downloads APIs, badges or dynamic action state, `web_accessible_resources` until a later packaging step.

### 4. background worker subset

- scope: engine worker target and shell lifecycle, listener-gated wake, 30 s idle suspend, queued events, `runtime.onInstalled`, `action.onClicked`, `runtime.onMessage`, `storage.onChanged`, and optionally a minimal `tabs.query` and `tabs.onUpdated`.
- effort: 7 to 12 weeks (engine worker target 3 to 5 weeks, shell lifecycle and event APIs 3 to 5 weeks, integration and compatibility fixes the rest).
- risk: high. Worker lifecycle, event loss while waking, reentrancy with storage writes, crash and reconnect handling, and upstream acceptance of per-client workers are unresolved until built.
- verification: click wakes a worker and `onClicked` receives tab URL; message wakes and replies; worker suspends when idle and timers stop; an unregistered event does not wake; events during startup arrive in order; disabling kills the worker and clears targets; engine restart leaves storage intact and the next event starts a fresh worker; no worker or popup target appears in the tab strip, screencast or session.
- non-goals: persistent background pages, DOM in the worker, `chrome.alarms`, notifications, ports, `webRequest` blocking, native messaging, exact Chrome idle or quota semantics, per-extension processes or sandboxing.

### 5. packaging and compatibility

- scope: zip import in addition to unpacked folders, reload and manual update flow with consent on permission or host changes, machine-readable compatibility report for an extension, and a fixture corpus of small real extensions covering the supported API subset.
- effort: 4 to 8 weeks plus ongoing compatibility work; risk high because scope grows with every API request.
- verification: corpus runs in CI against a throwaway engine; each extension reports pass, partial or unsupported API; reinstall keeps storage and updates only after consent; malformed archives and path-traversal entries are rejected; removing an extension removes scripts, rules and targets.
- non-goals: Chrome Web Store installs, CRX signature verification and automatic remote updates, MV2, enterprise policy, native messaging, OAuth helper, i18n `_locales`, cross-extension APIs, and broad `chrome.*` parity. These stay out until signing, origins and sandboxing exist.

## limits and open questions

- engine 0.1.12 was inspected at source level only. Before phase 1, run a live probe of `Page.addScriptToEvaluateOnNewDocument` (`worldName`), `Runtime.addBinding` (`executionContextName`), `Runtime.executionContextCreated`, `Fetch` and `Network.setBlockedURLs` against the installed binary; upstream docs list handlers that may be partial.
- reconnect and engine restart lose worker, popup and extension page state and invalidate tab and context ids. Content scripts are re-registered on fresh sessions; pending messages fail; storage is the only durable state. Extension code must treat everything else as ephemeral.
- tunnel and remote engines: shell-hosted content scripts, storage and messaging work because scripts and bridge traffic travel over the existing websocket. Engine-side package hosting, workers and rules need per-client scoping so one user's extension never affects another client of a shared engine. Until then, those phases should be limited to a shell-owned local engine.
- WSL/Windows path differences do not affect shell-hosted scripts because the shell reads files and sends source. Engine-native package loading from an engine filesystem path would need WSL path translation and is avoided by the package-streaming proposal.
- popup sizing and focus, extension target ordering, whether options pages should be ordinary tabs, and how extension pages interact with zoom are UI details to settle in phase 3.
- open: should extension packages and workers be an upstream engine feature (relaxing the addon gate with per-client packages) or a separate documented protocol? Upstream reuse is preferred if it keeps the security gates and per-client scope.
- open: reject `storage.sync` or alias it to local? This spec rejects it so an extension cannot believe data is synced when it is not.
- open: how much per-site permission control is needed before recommending extensions to non-developer users? This spec ships all-or-nothing host consent with a visible host list.
- open: whether `all_frames`, CSS injection, `web_accessible_resources`, badges and `chrome.tabs` URL access are worth their engine and permission cost. None are assumed by earlier phases.
