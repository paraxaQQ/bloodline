# bloodline conventions

```toml
[repolint]
version = 1
banned_names = ["status.md", "notes.md", "todo.md", "summary.md"]
banned_dirs = []
doc_dirs = ["docs"]
max_doc_lines = 400
generated = ["target"]
required = ["AGENTS.md", "docs/CONVENTIONS.md"]
```

## tree

- `src/`: the rust shell. `main.rs` cli and startup, `settings.rs` saved connection settings, `app.rs` egui ui, input mapping, zoom and bookmark controls, `cdp.rs` websocket client, connection supervision and tab/frame state, `engine.rs` engine discovery, owned child processes and launch, `nav.rs` omnibox input normalization, `store.rs` history, bookmark and session files in the data dir. `docs/specs/connection.md` covers connection modes, settings and reconnect behavior.
- `tools/`: probe and dev scripts that talk to the engine directly. `m0-probe.mjs` measures screencast and input latency, `m2-engine-check.mjs` checks popups, downloads and find/selection support.
- `docs/`: conventions and specs. no task logs.
- `Cargo.toml` / `Cargo.lock`: crate manifest and pinned deps. `target/` is generated, never committed.

## naming

files and dirs lowercase; rust modules `snake_case`; types `CamelCase`. commits plain imperative, no prefix required.

## docs

Create a spec under `docs/specs/` before a new shell subsystem (profile storage, downloads, history). Record a decision only for a durable architecture choice. Limits and protocol notes belong in this file or the relevant spec, not in a status file.

## doc rule

- one home per fact; link to code instead of restating it.
- extend an existing doc before creating another.
- banned here: `status.md`, `notes.md`, `todo.md`, `summary.md`.

## generated

`target/` is cargo output and stays out of git. Engine profiles and probe outputs live outside the repo.

## engine limits the shell cannot fix

- no audio or video decode.
- no IME composition in the engine input protocol; committed text goes through `Input.insertText`.
- `Page.startScreencast` is whole-viewport jpeg at about 30 fps max, damage-driven.
- engine is pre-alpha, tls unaudited; use trusted sites only.
