# connection

Connection settings, the owned tunnel process and reconnect supervision. `src/settings.rs`, `src/engine.rs` and `src/cdp.rs` are the source of truth for parsing, ownership and retry timing.

## modes

- `connect`: attach to an existing endpoint (`--connect host:port` or a `ws://` / `wss://` URL). the shell owns no process.
- `tunnel`: start and own the command from `--tunnel "<command>"` (normally `ssh -N ... -L <port>:127.0.0.1:9222 root@host`) and connect to `127.0.0.1:<port>`. if something already answers on that port, the shell attaches without spawning or owning anything.
- `engine`: local engine command from `--engine`, `BLOODLINE_ENGINE`, saved settings or the default `blood-browser ...` command. if the port already answers, the shell attaches as external.

precedence when more than one is set: `connect` > `tunnel` > `engine`. only a child process started by bloodline is stopped on exit or replaced on reconnect. `Browser.close` is sent only to a shell-owned engine; tunnel and connect clients never send it, so closing the shell does not stop a shared engine.

## settings

- file: `settings.json` in the data dir, next to `history.json`, `bookmarks.json` and `session.json`.
- written by `--save-settings` after the first successful connection handshake (the `Browser.getVersion` response), atomically through a temp file and rename.
- shape:

```json
{
  "version": 1,
  "connect": null,
  "tunnel": ["ssh", "-N", "-o", "ExitOnForwardFailure=yes", "-i", "C:\\Users\\you\\.ssh\\id_ed25519", "-L", "9222:127.0.0.1:9222", "root@host"],
  "engine": null,
  "port": 9222,
  "profile_dir": "C:\\Users\\you\\AppData\\Local\\bloodline\\profile",
  "download_dir": "C:\\Users\\you\\AppData\\Local\\bloodline\\downloads"
}
```

- `connect`, `tunnel`, `engine`: connection mode. `tunnel` and `engine` store the command as an argument array. at least one must be non-null in a saved file.
- `port`: local cdp port. defaults to `9222` when omitted.
- `profile_dir`, `download_dir`: resolved values used on relaunch.

startup rules:

- any connection flag on the command line (`--connect`, `--tunnel`, `--engine`, `--port`, `--profile`, `--download-dir`) or `BLOODLINE_ENGINE` uses that configuration for this run and leaves `settings.json` untouched unless `--save-settings` is also passed.
- with no connection flags, an existing `settings.json` is loaded; without it the app falls back to the default local engine configuration.
- `--data-dir` still selects where settings and other shell files live.
- missing file: silent. corrupt JSON or invalid shape: warning, `settings.json.bak` backup, start without saved settings. unsupported `version`: warning, file left untouched, start without saved settings.

## supervision

- the connection task stays alive across disconnects while the app is open and retries about every second until connected or the app exits (`CloseBrowser` or a closed command channel). commands received while disconnected are discarded.
- tunnel startup waits up to 6 seconds for the endpoint and checks the child for early exit. before every tunnel spawn the port is probed; an existing listener is attached without ownership. an owned tunnel is killed and reaped before a replacement is spawned.
- liveness check: while connected, a blocked probe of the endpoint every 2 seconds breaks the connection after 2 consecutive failures so a dead tunnel is replaced. direct `ws://` / `wss://` connect URLs skip this probe.
- status values: `connecting`, `connected: <rev>`, `offline: <reason>; retrying`. only a status starting with `connected` enables page input in the shell.
- reconnect handshake: blood-browser scopes page targets to one browser websocket connection, so a reconnect starts from a fresh `about:blank` target and the old page targets are gone. before dropping a lost connection the supervisor snapshots the tab list (url, title, order, active tab). on reconnect it reuses the fresh target for the first tab, creates targets for the remaining tabs, suppresses target events while restoring, then sends one `TabsRestored` event. the app replaces its tab list from that event, keeps per-tab zoom by tab position, re-activates the saved active tab and resends viewport size. only the first connection performs initial URL navigation or opens the first tab.

## limits

- reconnect and engine restart restore tab URLs, order, active tab and zoom, not page state: scroll position, form input, JavaScript state and back/forward history inside each tab are lost when the connection drops.
- if the engine restarts, the same tab restoration runs once the connection comes back; if the engine stays down, tabs stay offline until it returns.
- only the direct child process is tracked and killed; grandchildren of a custom tunnel or engine command are not.
- one instance per data dir: `instance.lock` is held through an OS file lock for the life of the process. a second launch for the same data dir prints a message and exits without spawning anything. the lock is released automatically on exit or crash.
- the liveness probe uses `GET /json/version` on the endpoint; engines that do not serve that path over the tunnel rely on websocket close for reconnect.
