use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::mpsc::{Sender as EventSender, SyncSender, TrySendError};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::engine::{self, LaunchConfig};
use crate::settings::Settings;

pub type TabId = String;

/// Restores a visible keyboard focus ring in pages whose engine default outline is `none`, as a
/// low-priority author layer so any focus style the page itself defines still wins. Pages that
/// erase outlines with unlayered or `!important` rules, and controls inside open shadow roots that
/// the document layer cannot reach, get an inline `!important` fallback on focus instead. Existing
/// visible indicators are left alone, and any inline outline we add is restored on blur.
const FOCUS_RING_SCRIPT: &str = r#"(() => {
  if (globalThis.__bloodlineFocusRing) return;
  const css = '@layer bloodline-focus { :focus-visible { outline: 2px solid #1a73e8; outline-offset: 2px; } }';
  const fallbackOutline = '2px solid #1a73e8';
  const fallbackOffset = '2px';
  const mark = () => { try { Object.defineProperty(globalThis, '__bloodlineFocusRing', { value: true }); } catch (e) {} };
  const styled = new Map();
  const deepActive = () => {
    let active = document.activeElement;
    while (active && active.shadowRoot && active.shadowRoot.activeElement) {
      active = active.shadowRoot.activeElement;
    }
    return active;
  };
  const hasVisibleIndicator = (el) => {
    const computed = getComputedStyle(el);
    const width = parseFloat(computed.outlineWidth) || 0;
    if (computed.outlineStyle && computed.outlineStyle !== 'none' && width > 0) return true;
    return Boolean(computed.boxShadow) && computed.boxShadow !== 'none';
  };
  const snapshot = (el) => ({
    hadStyleAttribute: el.hasAttribute('style'),
    outline: el.style.getPropertyValue('outline'),
    outlinePriority: el.style.getPropertyPriority('outline'),
    offset: el.style.getPropertyValue('outline-offset'),
    offsetPriority: el.style.getPropertyPriority('outline-offset'),
  });
  const restore = (el) => {
    const previous = styled.get(el);
    if (!previous) return;
    styled.delete(el);
    try {
      if (previous.outline !== '' || previous.outlinePriority !== '') {
        el.style.setProperty('outline', previous.outline, previous.outlinePriority);
      } else {
        el.style.removeProperty('outline');
      }
      if (previous.offset !== '' || previous.offsetPriority !== '') {
        el.style.setProperty('outline-offset', previous.offset, previous.offsetPriority);
      } else {
        el.style.removeProperty('outline-offset');
      }
      if (!previous.hadStyleAttribute && el.getAttribute('style') === '') el.removeAttribute('style');
    } catch (e) {}
  };
  const clearStyledExcept = (keep) => {
    for (const el of Array.from(styled.keys())) {
      if (el !== keep) restore(el);
    }
  };
  const apply = (el) => {
    if (!(el instanceof Element)) return;
    if (deepActive() !== el) return;
    if (!el.matches(':focus-visible')) return;
    if (styled.has(el)) return;
    if (hasVisibleIndicator(el)) return;
    styled.set(el, snapshot(el));
    el.style.setProperty('outline', fallbackOutline, 'important');
    el.style.setProperty('outline-offset', fallbackOffset, 'important');
  };
  const watched = new WeakSet();
  const watchRoot = (root) => {
    if (!root || watched.has(root)) return;
    watched.add(root);
    root.addEventListener('focusin', onFocusIn, true);
    root.addEventListener('focusout', onFocusOut, true);
  };
  const watchRootsInPath = (path) => {
    if (!path) return;
    for (const node of path) {
      if (node instanceof ShadowRoot) watchRoot(node);
    }
  };
  const watchActiveRoots = () => {
    let active = document.activeElement;
    while (active && active.shadowRoot) {
      watchRoot(active.shadowRoot);
      active = active.shadowRoot.activeElement;
    }
  };
  const eventPath = (event) => (event.composedPath ? event.composedPath() : null);
  const targetOf = (event, path) => (path && path.length ? path[0] : event.target);
  const onFocusIn = (event) => {
    try {
      const path = eventPath(event);
      watchRootsInPath(path);
      const el = targetOf(event, path);
      clearStyledExcept(el instanceof Element ? el : null);
      apply(el);
    } catch (e) {}
  };
  const onFocusOut = (event) => {
    try {
      const path = eventPath(event);
      watchRootsInPath(path);
      const el = targetOf(event, path);
      if (styled.has(el)) restore(el);
    } catch (e) {}
  };
  let cssInstalled = false;
  try {
    const sheet = new CSSStyleSheet();
    sheet.replaceSync(css);
    document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
    cssInstalled = true;
  } catch (e) {}
  const installFallbackStylesheet = () => {
    if (cssInstalled) return;
    try {
      const root = document.documentElement;
      if (!root) return;
      const style = document.createElement('style');
      style.textContent = css;
      root.appendChild(style);
      cssInstalled = true;
    } catch (e) {}
  };
  const applyToDeepActive = () => {
    watchActiveRoots();
    clearStyledExcept(null);
    apply(deepActive());
  };
  try {
    installFallbackStylesheet();
    document.addEventListener('focusin', onFocusIn, true);
    document.addEventListener('focusout', onFocusOut, true);
    applyToDeepActive();
    mark();
  } catch (e) {}
  if (document.readyState === 'loading') {
    try {
      document.addEventListener('DOMContentLoaded', () => {
        try {
          installFallbackStylesheet();
          applyToDeepActive();
        } catch (e) {}
      }, { once: true });
    } catch (e) {}
  }
})()"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoredTab {
    pub id: TabId,
    pub url: String,
    pub title: String,
}

#[derive(Debug)]
pub enum Event {
    Status(String),
    TargetCreated {
        id: TabId,
        url: String,
        title: String,
        opener: Option<TabId>,
    },
    TargetUpdated {
        id: TabId,
        url: String,
        title: String,
    },
    TargetDestroyed {
        id: TabId,
    },
    TabsRestored {
        tabs: Vec<RestoredTab>,
        active: Option<TabId>,
    },
    Frame {
        id: TabId,
        width: u32,
        height: u32,
        css_width: f32,
        css_height: f32,
        rgba: Vec<u8>,
    },
    History {
        id: TabId,
        index: i64,
        len: i64,
    },
    DownloadStarted {
        guid: String,
        filename: String,
    },
    DownloadProgress {
        guid: String,
        received: u64,
        total: u64,
        state: String,
        path: Option<String>,
    },
    Eval {
        tag: u64,
        value: Value,
        error: Option<String>,
    },
    NavigateFailed {
        id: TabId,
        url: String,
        error: String,
    },
    Loading {
        id: TabId,
        loading: bool,
    },
    DialogOpened {
        kind: String,
        message: String,
        default_prompt: String,
    },
    DialogClosed,
    FileDialogResult {
        tab: TabId,
        backend_node_id: u64,
        path: Option<String>,
    },
    PdfSaved {
        path: String,
    },
    BrowsingDataCleared {
        origins: usize,
        cache: bool,
        error: Option<String>,
    },
    Error(String),
}

#[derive(Debug)]
pub enum Cmd {
    NewTab {
        url: String,
    },
    CloseTab {
        tab: TabId,
    },
    Activate {
        tab: TabId,
    },
    Navigate {
        tab: TabId,
        url: String,
    },
    Back {
        tab: TabId,
    },
    Forward {
        tab: TabId,
    },
    Reload {
        tab: TabId,
    },
    StopLoading {
        tab: TabId,
    },
    HandleDialog {
        accept: bool,
        prompt_text: Option<String>,
    },
    SetFileInputFiles {
        tab: TabId,
        backend_node_id: u64,
        paths: Vec<String>,
    },
    PrintPdf {
        tab: TabId,
    },
    Resize {
        width: u32,
        height: u32,
        scale: f32,
    },
    Call {
        tab: TabId,
        method: &'static str,
        params: Value,
    },
    Eval {
        tab: TabId,
        tag: u64,
        script: String,
    },
    ClearBrowsingData {
        origins: Vec<String>,
    },
    CloseBrowser,
}

struct AckCmd {
    tab: TabId,
    session_id: u64,
}

struct RawFrame {
    tab: TabId,
    css_w: f32,
    css_h: f32,
    ack: u64,
    jpeg: Vec<u8>,
}

struct Tab {
    title: String,
    url: String,
    session: Option<String>,
    casting: bool,
    main_frame: Option<String>,
    restore_pending: bool,
    nav_failed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SavedTab {
    url: String,
    title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SavedTabs {
    tabs: Vec<SavedTab>,
    active_index: Option<usize>,
}

struct Restore {
    saved: SavedTabs,
    slots: Vec<Option<RestoredTab>>,
    next_create: usize,
}

impl Restore {
    fn new(saved: SavedTabs) -> Self {
        let slots = vec![None; saved.tabs.len()];
        Restore {
            saved,
            slots,
            next_create: 0,
        }
    }
}

enum Pending {
    None,
    Attach(TabId),
    History {
        tab: TabId,
        go: i32,
    },
    Startup {
        url: Option<String>,
        reconnect: bool,
    },
    RestoreCreate {
        index: usize,
    },
    Eval {
        tag: u64,
    },
    Navigate {
        tab: TabId,
        url: String,
    },
    PrintPdf {
        stem: String,
    },
    ClearCookies {
        op: u64,
    },
    ClearSite {
        op: u64,
        origin: String,
    },
    ClearCache {
        op: u64,
    },
}

struct ClearState {
    op: u64,
    pending: usize,
    origins: usize,
    cache: bool,
    errors: Vec<String>,
}

struct Conn {
    out: UnboundedSender<String>,
    events: EventSender<Event>,
    next_id: u64,
    tabs: HashMap<TabId, Tab>,
    order: Vec<TabId>,
    active: Option<TabId>,
    by_session: HashMap<String, TabId>,
    queued: HashMap<TabId, Vec<(&'static str, Value)>>,
    viewport: Option<(u32, u32, f32)>,
    pending: HashMap<u64, Pending>,
    methods: HashMap<u64, &'static str>,
    connected: bool,
    last_status: Option<String>,
    restoring: bool,
    restore: Option<Restore>,
    hidden: HashSet<TabId>,
    dialog_session: Option<String>,
    download_dir: String,
    download_dir_shell: Option<PathBuf>,
    unix_paths: bool,
    clear_op: u64,
    clear: Option<ClearState>,
}

fn snapshot_tabs(
    order: &[TabId],
    tabs: &HashMap<TabId, Tab>,
    active: Option<&str>,
) -> Option<SavedTabs> {
    let mut saved = Vec::new();
    let mut active_index = None;
    for id in order {
        let Some(tab) = tabs.get(id) else {
            continue;
        };
        if active == Some(id.as_str()) {
            active_index = Some(saved.len());
        }
        saved.push(SavedTab {
            url: tab.url.clone(),
            title: tab.title.clone(),
        });
    }
    if saved.is_empty() {
        None
    } else {
        Some(SavedTabs {
            tabs: saved,
            active_index,
        })
    }
}

const PROBE_BRIEF_TIMEOUT: Duration = Duration::from_millis(500);
const CONNECT_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);
const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const TUNNEL_START_TIMEOUT: Duration = Duration::from_secs(6);
const ENGINE_START_TIMEOUT: Duration = Duration::from_secs(20);
const RETRY_BACKOFF: Duration = Duration::from_millis(800);
const HEALTH_PROBE_INTERVAL: Duration = Duration::from_secs(2);
const HEALTH_PROBE_TIMEOUT: Duration = Duration::from_millis(1200);
const HEALTH_PROBE_FAILS: u32 = 2;
const BROWSER_CLOSE_GRACE: Duration = Duration::from_millis(150);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    External,
    Tunnel,
    Engine,
}

fn mode_of(cfg: &LaunchConfig) -> Mode {
    if cfg.connect.is_some() {
        Mode::External
    } else if cfg.tunnel.is_some() {
        Mode::Tunnel
    } else {
        Mode::Engine
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ConnectTarget {
    Ws(String),
    HostPort(String, u16),
}

fn parse_connect(raw: &str, default_port: u16) -> Result<ConnectTarget, String> {
    if raw.starts_with("ws://") || raw.starts_with("wss://") {
        return Ok(ConnectTarget::Ws(raw.to_string()));
    }
    if raw.is_empty() {
        return Err("empty --connect address".to_string());
    }
    match raw.rsplit_once(':') {
        Some((host, port)) => {
            if host.is_empty() {
                return Err(format!("bad --connect address '{raw}'"));
            }
            let port = port
                .parse::<u16>()
                .map_err(|_| format!("bad --connect address '{raw}'"))?;
            Ok(ConnectTarget::HostPort(host.to_string(), port))
        }
        None => Ok(ConnectTarget::HostPort(raw.to_string(), default_port)),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ownership {
    External,
    OwnedTunnel,
    OwnedEngine,
}

fn ownership_after_probe(mode: Mode, already_answering: bool) -> Ownership {
    match mode {
        Mode::External => Ownership::External,
        Mode::Tunnel if already_answering => Ownership::External,
        Mode::Tunnel => Ownership::OwnedTunnel,
        Mode::Engine if already_answering => Ownership::External,
        Mode::Engine => Ownership::OwnedEngine,
    }
}

fn probe_endpoint(cfg: &LaunchConfig) -> Option<(String, u16)> {
    match &cfg.connect {
        Some(raw) => match parse_connect(raw, cfg.port) {
            Ok(ConnectTarget::HostPort(host, port)) => Some((host, port)),
            Ok(ConnectTarget::Ws(_)) | Err(_) => None,
        },
        None => Some(("127.0.0.1".to_string(), cfg.port)),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OwnedKind {
    Tunnel,
    Engine,
}

impl OwnedKind {
    fn label(self) -> &'static str {
        match self {
            OwnedKind::Tunnel => "tunnel",
            OwnedKind::Engine => "engine",
        }
    }
}

struct Owned {
    kind: OwnedKind,
    child: Child,
}

fn stop_owned(owned: &mut Option<Owned>) {
    if let Some(mut o) = owned.take() {
        let _ = o.child.kill();
        let _ = o.child.wait();
        eprintln!("bloodline: stopped owned {}", o.kind.label());
    }
}

fn emit_status(events: &EventSender<Event>, last: &mut Option<String>, status: String) {
    if last.as_deref() == Some(status.as_str()) {
        return;
    }
    eprintln!("bloodline: {status}");
    let _ = events.send(Event::Status(status.clone()));
    *last = Some(status);
}

enum Probed {
    Exit,
    Ready(Result<String, String>),
}

enum Flow {
    Continue,
    Exit,
}

async fn wait_probe(
    cmds: &mut UnboundedReceiver<Cmd>,
    host: String,
    port: u16,
    timeout: Duration,
) -> Probed {
    let task = tokio::task::spawn_blocking(move || engine::wait_for_ws(&host, port, timeout));
    tokio::pin!(task);
    loop {
        tokio::select! {
            res = &mut task => {
                return Probed::Ready(
                    res.map_err(|e| format!("discovery task: {e}")).and_then(|r| r),
                );
            }
            cmd = cmds.recv() => match cmd {
                Some(Cmd::CloseBrowser) | None => return Probed::Exit,
                Some(_) => {}
            },
        }
    }
}

async fn wait_spawned_ready(
    cmds: &mut UnboundedReceiver<Cmd>,
    owned: &mut Option<Owned>,
    port: u16,
    timeout: Duration,
) -> Probed {
    let deadline = Instant::now() + timeout;
    loop {
        let label = match owned.as_mut() {
            Some(o) => match o.child.try_wait() {
                Ok(Some(status)) => {
                    return Probed::Ready(Err(format!(
                        "{} exited early: {status}",
                        o.kind.label()
                    )));
                }
                Ok(None) => o.kind.label(),
                Err(e) => {
                    return Probed::Ready(Err(format!("cannot check {}: {e}", o.kind.label())));
                }
            },
            None => return Probed::Ready(Err("no owned process to wait for".to_string())),
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Probed::Ready(Err(format!(
                "{label} did not open 127.0.0.1:{port} within {}ms",
                timeout.as_millis()
            )));
        }
        let step = left.min(Duration::from_millis(200));
        let task =
            tokio::task::spawn_blocking(move || engine::wait_for_ws("127.0.0.1", port, step));
        tokio::pin!(task);
        loop {
            tokio::select! {
                res = &mut task => {
                    match res {
                        Ok(Ok(ws)) => return Probed::Ready(Ok(ws)),
                        Ok(Err(_)) => break,
                        Err(e) => return Probed::Ready(Err(format!("discovery task: {e}"))),
                    }
                }
                cmd = cmds.recv() => match cmd {
                    Some(Cmd::CloseBrowser) | None => return Probed::Exit,
                    Some(_) => {}
                },
            }
        }
    }
}

async fn spawn_owned(
    cfg: &LaunchConfig,
    cmds: &mut UnboundedReceiver<Cmd>,
    owned: &mut Option<Owned>,
    kind: OwnedKind,
    command: &[String],
    timeout: Duration,
) -> Result<Option<String>, String> {
    stop_owned(owned);
    let child = match kind {
        OwnedKind::Engine => engine::start_engine(command)?,
        OwnedKind::Tunnel => engine::start_process(command, kind.label())?,
    };
    eprintln!("bloodline: spawned owned {}", kind.label());
    *owned = Some(Owned { kind, child });
    match wait_spawned_ready(cmds, owned, cfg.port, timeout).await {
        Probed::Exit => {
            stop_owned(owned);
            Ok(None)
        }
        Probed::Ready(Ok(url)) => Ok(Some(url)),
        Probed::Ready(Err(e)) => {
            stop_owned(owned);
            Err(e)
        }
    }
}

async fn prepare(
    cfg: &LaunchConfig,
    mode: Mode,
    cmds: &mut UnboundedReceiver<Cmd>,
    owned: &mut Option<Owned>,
) -> Result<Option<String>, String> {
    if let Some(connect) = &cfg.connect {
        return match parse_connect(connect, cfg.port)? {
            ConnectTarget::Ws(url) => Ok(Some(url)),
            ConnectTarget::HostPort(host, port) => {
                match wait_probe(cmds, host, port, CONNECT_DISCOVERY_TIMEOUT).await {
                    Probed::Exit => Ok(None),
                    Probed::Ready(Ok(url)) => Ok(Some(url)),
                    Probed::Ready(Err(e)) => Err(e),
                }
            }
        };
    }
    let answering =
        match wait_probe(cmds, "127.0.0.1".to_string(), cfg.port, PROBE_BRIEF_TIMEOUT).await {
            Probed::Exit => return Ok(None),
            Probed::Ready(r) => r.ok(),
        };
    match ownership_after_probe(mode, answering.is_some()) {
        Ownership::External => match answering {
            Some(url) => Ok(Some(url)),
            None => Err("engine answered the probe without a websocket url".to_string()),
        },
        Ownership::OwnedTunnel => {
            let command = cfg
                .tunnel
                .clone()
                .ok_or_else(|| "tunnel mode without a tunnel command".to_string())?;
            spawn_owned(
                cfg,
                cmds,
                owned,
                OwnedKind::Tunnel,
                &command,
                TUNNEL_START_TIMEOUT,
            )
            .await
        }
        Ownership::OwnedEngine => {
            if cfg.engine.is_none() {
                std::fs::create_dir_all(&cfg.profile_dir).map_err(|e| {
                    format!(
                        "cannot create profile dir {}: {e}",
                        cfg.profile_dir.display()
                    )
                })?;
            }
            let command = cfg
                .engine
                .clone()
                .unwrap_or_else(|| engine::default_engine_command(cfg.port, &cfg.profile_dir));
            spawn_owned(
                cfg,
                cmds,
                owned,
                OwnedKind::Engine,
                &command,
                ENGINE_START_TIMEOUT,
            )
            .await
        }
    }
}

#[allow(clippy::large_enum_variant)]
enum ConnectOutcome {
    Exit,
    Ready(Result<WebSocketStream<MaybeTlsStream<TcpStream>>, String>),
}

async fn connect_ws(url: &str, cmds: &mut UnboundedReceiver<Cmd>) -> ConnectOutcome {
    let fut = tokio::time::timeout(WS_CONNECT_TIMEOUT, tokio_tungstenite::connect_async(url));
    tokio::pin!(fut);
    loop {
        tokio::select! {
            res = &mut fut => {
                let out = match res {
                    Ok(Ok((ws, _))) => Ok(ws),
                    Ok(Err(e)) => Err(format!("websocket handshake failed: {e}")),
                    Err(_) => Err(format!(
                        "websocket handshake timed out after {}s",
                        WS_CONNECT_TIMEOUT.as_secs()
                    )),
                };
                return ConnectOutcome::Ready(out);
            }
            cmd = cmds.recv() => match cmd {
                Some(Cmd::CloseBrowser) | None => return ConnectOutcome::Exit,
                Some(_) => {}
            },
        }
    }
}

async fn backoff(cmds: &mut UnboundedReceiver<Cmd>) -> Flow {
    let sleep = tokio::time::sleep(RETRY_BACKOFF);
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            _ = &mut sleep => return Flow::Continue,
            cmd = cmds.recv() => match cmd {
                Some(Cmd::CloseBrowser) | None => return Flow::Exit,
                Some(_) => {}
            },
        }
    }
}

pub async fn run(
    cfg: LaunchConfig,
    save_settings: Option<(PathBuf, Settings)>,
    mut cmds: UnboundedReceiver<Cmd>,
    events: EventSender<Event>,
) {
    let mode = mode_of(&cfg);
    let mut last_status: Option<String> = None;
    emit_status(&events, &mut last_status, "connecting".to_string());
    let mut save = save_settings;
    let mut connected_once = false;
    let mut owned: Option<Owned> = None;
    let mut saved: Option<SavedTabs> = None;

    loop {
        let ws_url = match prepare(&cfg, mode, &mut cmds, &mut owned).await {
            Ok(Some(url)) => url,
            Ok(None) => {
                stop_owned(&mut owned);
                return;
            }
            Err(e) => {
                stop_owned(&mut owned);
                emit_status(&events, &mut last_status, format!("offline: {e}; retrying"));
                if let Flow::Exit = backoff(&mut cmds).await {
                    return;
                }
                continue;
            }
        };
        let ws = match connect_ws(&ws_url, &mut cmds).await {
            ConnectOutcome::Exit => {
                stop_owned(&mut owned);
                return;
            }
            ConnectOutcome::Ready(Ok(ws)) => ws,
            ConnectOutcome::Ready(Err(e)) => {
                stop_owned(&mut owned);
                emit_status(&events, &mut last_status, format!("offline: {e}; retrying"));
                if let Flow::Exit = backoff(&mut cmds).await {
                    return;
                }
                continue;
            }
        };
        let (mut sink, mut stream) = ws.split();
        let (out_tx, mut out_rx) = unbounded_channel::<String>();
        let writer = tokio::spawn(async move {
            while let Some(text) = out_rx.recv().await {
                if sink.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
            }
        });

        let (ack_tx, mut ack_rx) = unbounded_channel::<AckCmd>();
        let (frame_tx, frame_rx) = std::sync::mpsc::sync_channel::<RawFrame>(1);
        let decode_events = events.clone();
        let decode_acks = ack_tx.clone();
        let decoder = thread::Builder::new()
            .name("bloodline-jpeg".to_string())
            .spawn(move || {
                for raw in frame_rx {
                    match decode_jpeg(&raw.jpeg) {
                        Ok((width, height, rgba)) => {
                            let _ = decode_events.send(Event::Frame {
                                id: raw.tab.clone(),
                                width,
                                height,
                                css_width: raw.css_w,
                                css_height: raw.css_h,
                                rgba,
                            });
                        }
                        Err(e) => {
                            let _ = decode_events.send(Event::Error(format!("frame decode: {e}")));
                        }
                    }
                    let _ = decode_acks.send(AckCmd {
                        tab: raw.tab,
                        session_id: raw.ack,
                    });
                }
            });
        let decoder = match decoder {
            Ok(handle) => handle,
            Err(e) => {
                drop(out_tx);
                writer.abort();
                stop_owned(&mut owned);
                emit_status(
                    &events,
                    &mut last_status,
                    format!("offline: cannot start decoder thread: {e}; retrying"),
                );
                if let Flow::Exit = backoff(&mut cmds).await {
                    return;
                }
                continue;
            }
        };

        let mut conn = Conn {
            out: out_tx,
            events: events.clone(),
            next_id: 1,
            tabs: HashMap::new(),
            order: Vec::new(),
            active: None,
            by_session: HashMap::new(),
            queued: HashMap::new(),
            viewport: None,
            pending: HashMap::new(),
            methods: HashMap::new(),
            connected: false,
            last_status: last_status.clone(),
            restoring: saved.is_some(),
            restore: saved.clone().map(Restore::new),
            hidden: HashSet::new(),
            dialog_session: None,
            download_dir: cfg.download_dir.clone(),
            download_dir_shell: engine_path_to_shell(&cfg.download_dir),
            unix_paths: engine_uses_unix_paths(&cfg),
            clear_op: 0,
            clear: None,
        };
        let reconnect = connected_once;
        conn.request(
            "Target.setDiscoverTargets",
            json!({ "discover": true }),
            None,
            Pending::None,
        );
        conn.request("Browser.getVersion", json!({}), None, Pending::None);
        conn.request(
            "Browser.setDownloadBehavior",
            json!({ "behavior": "allow", "downloadPath": cfg.download_dir, "eventsEnabled": true }),
            None,
            Pending::None,
        );
        conn.request(
            "Target.getTargets",
            json!({}),
            None,
            Pending::Startup {
                url: cfg.initial_url.clone(),
                reconnect,
            },
        );

        let probe_addr = probe_endpoint(&cfg);
        let mut probe_tick = tokio::time::interval(HEALTH_PROBE_INTERVAL);
        probe_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        probe_tick.tick().await;
        let (probe_tx, mut probe_rx) = unbounded_channel::<bool>();
        let mut probe_in_flight = false;
        let mut probe_fails: u32 = 0;
        let mut exit = false;
        let mut reason: Option<String> = None;

        loop {
            tokio::select! {
                cmd = cmds.recv() => match cmd {
                    Some(Cmd::CloseBrowser) | None => {
                        exit = true;
                        break;
                    }
                    Some(c) => conn.on_cmd(c),
                },
                ack = ack_rx.recv() => {
                    if let Some(a) = ack {
                        conn.on_ack(a);
                    }
                }
                msg = stream.next() => match msg {
                    Some(Ok(Message::Text(text))) => {
                        conn.on_message(text.as_str(), &frame_tx, &ack_tx, &mut save);
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        reason = Some("engine closed the connection".to_string());
                        break;
                    }
                    Some(Ok(_)) => {}
                    Some(Err(e)) => {
                        reason = Some(format!("websocket error: {e}"));
                        break;
                    }
                },
                _ = probe_tick.tick(), if probe_addr.is_some() => {
                    if !probe_in_flight {
                        probe_in_flight = true;
                        if let Some((host, port)) = probe_addr.clone() {
                            let tx = probe_tx.clone();
                            tokio::task::spawn_blocking(move || {
                                let ok =
                                    engine::wait_for_ws(&host, port, HEALTH_PROBE_TIMEOUT).is_ok();
                                let _ = tx.send(ok);
                            });
                        }
                    }
                }
                Some(ok) = probe_rx.recv() => {
                    probe_in_flight = false;
                    if ok {
                        probe_fails = 0;
                    } else {
                        probe_fails += 1;
                        if probe_fails >= HEALTH_PROBE_FAILS {
                            reason = Some("engine stopped answering the health check".to_string());
                            break;
                        }
                    }
                }
            }
        }

        if conn.connected {
            connected_once = true;
        }
        let prev_status = conn.last_status.take();
        if exit {
            if mode == Mode::Engine && owned.is_some() {
                conn.request("Browser.close", json!({}), None, Pending::None);
                tokio::time::sleep(BROWSER_CLOSE_GRACE).await;
            }
            drop(conn);
            drop(stream);
            drop(frame_tx);
            let _ = decoder.join();
            stop_owned(&mut owned);
            return;
        }
        if conn.restore.is_none() {
            saved = snapshot_tabs(&conn.order, &conn.tabs, conn.active.as_deref());
        }
        let reason = reason.unwrap_or_else(|| "connection lost".to_string());
        drop(conn);
        writer.abort();
        drop(stream);
        drop(frame_tx);
        let _ = decoder.join();
        last_status = prev_status;
        emit_status(
            &events,
            &mut last_status,
            format!("offline: {reason}; retrying"),
        );
        stop_owned(&mut owned);
        if let Flow::Exit = backoff(&mut cmds).await {
            return;
        }
    }
}

impl Conn {
    fn request(
        &mut self,
        method: &'static str,
        params: Value,
        session: Option<&str>,
        pending: Pending,
    ) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.methods.insert(id, method);
        if !matches!(pending, Pending::None) {
            self.pending.insert(id, pending);
        }
        self.write(
            json!({ "id": id, "method": method, "params": params }),
            session,
        );
        id
    }

    fn write(&self, mut msg: Value, session: Option<&str>) {
        if let Some(sid) = session {
            msg["sessionId"] = json!(sid);
        }
        let _ = self.out.send(msg.to_string());
    }

    fn on_cmd(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::NewTab { url } => {
                self.request(
                    "Target.createTarget",
                    json!({ "url": url }),
                    None,
                    Pending::None,
                );
            }
            Cmd::CloseTab { tab } => {
                self.request(
                    "Target.closeTarget",
                    json!({ "targetId": tab }),
                    None,
                    Pending::None,
                );
            }
            Cmd::Activate { tab } => self.activate(&tab),
            Cmd::Navigate { tab, url } => {
                if let Some(t) = self.tabs.get_mut(&tab) {
                    t.restore_pending = false;
                    t.nav_failed = false;
                }
                self.navigate(&tab, url);
            }
            Cmd::Back { tab } => {
                if let Some(t) = self.tabs.get_mut(&tab) {
                    t.restore_pending = false;
                    t.nav_failed = false;
                }
                self.request_history(&tab, -1);
            }
            Cmd::Forward { tab } => {
                if let Some(t) = self.tabs.get_mut(&tab) {
                    t.restore_pending = false;
                    t.nav_failed = false;
                }
                self.request_history(&tab, 1);
            }
            Cmd::Reload { tab } => {
                let retry = self
                    .tabs
                    .get(&tab)
                    .and_then(|t| t.nav_failed.then(|| t.url.clone()));
                if let Some(t) = self.tabs.get_mut(&tab) {
                    t.restore_pending = false;
                    t.nav_failed = false;
                }
                match retry {
                    // reloading a page that never loaded retries the url the user asked for
                    Some(url) => self.navigate(&tab, url),
                    None => self.page_call(&tab, "Page.reload", json!({ "ignoreCache": false })),
                }
            }
            Cmd::StopLoading { tab } => self.page_call(&tab, "Page.stopLoading", json!({})),
            Cmd::HandleDialog {
                accept,
                prompt_text,
            } => {
                if let Some(sid) = self.dialog_session.clone() {
                    let mut params = json!({ "accept": accept });
                    if let Some(text) = prompt_text {
                        params["promptText"] = json!(text);
                    }
                    self.request(
                        "Page.handleJavaScriptDialog",
                        params,
                        Some(&sid),
                        Pending::None,
                    );
                }
            }
            Cmd::SetFileInputFiles {
                tab,
                backend_node_id,
                paths,
            } => {
                match self.tabs.get(&tab).and_then(|t| t.session.clone()) {
                    Some(sid) => {
                        let files: Vec<String> = paths
                            .iter()
                            .map(|p| shell_path_to_engine(p, self.unix_paths))
                            .collect();
                        self.request(
                            "DOM.setFileInputFiles",
                            json!({ "files": files, "backendNodeId": backend_node_id }),
                            Some(&sid),
                            Pending::None,
                        );
                    }
                    None if !paths.is_empty() => {
                        let _ = self.events.send(Event::Error(
                            "file upload failed: tab is not ready".to_string(),
                        ));
                    }
                    None => {}
                }
            }
            Cmd::PrintPdf { tab } => {
                let Some(sid) = self.tabs.get(&tab).and_then(|t| t.session.clone()) else {
                    let _ = self.events.send(Event::Error(
                        "print to pdf failed: tab is not ready".to_string(),
                    ));
                    return;
                };
                let stem = self
                    .tabs
                    .get(&tab)
                    .map(|t| pdf_stem(&t.title, &t.url))
                    .unwrap_or_else(|| "page".to_string());
                self.request(
                    "Page.printToPDF",
                    json!({ "printBackground": true }),
                    Some(&sid),
                    Pending::PrintPdf { stem },
                );
            }
            Cmd::Resize {
                width,
                height,
                scale,
            } => {
                self.viewport = Some((width, height, scale));
                let sessions: Vec<String> = self
                    .tabs
                    .values()
                    .filter_map(|t| t.session.clone())
                    .collect();
                for sid in sessions {
                    set_metrics(self, &sid, width, height, scale);
                }
            }
            Cmd::Call {
                tab,
                method,
                params,
            } => self.page_call(&tab, method, params),
            Cmd::Eval { tab, tag, script } => {
                match self.tabs.get(&tab).and_then(|t| t.session.clone()) {
                    Some(sid) => {
                        // favicon probing resolves an async promise; synchronous evals are unaffected
                        self.request(
                            "Runtime.evaluate",
                            json!({ "expression": script, "returnByValue": true, "awaitPromise": true }),
                            Some(&sid),
                            Pending::Eval { tag },
                        );
                    }
                    None => {
                        let _ = self.events.send(Event::Eval {
                            tag,
                            value: Value::Null,
                            error: Some("tab is not ready".to_string()),
                        });
                    }
                }
            }
            Cmd::ClearBrowsingData { origins } => self.clear_browsing_data(origins),
            Cmd::CloseBrowser => {}
        }
    }

    fn clear_browsing_data(&mut self, origins: Vec<String>) {
        self.clear_op += 1;
        let op = self.clear_op;
        let mut errors = Vec::new();
        let had_origins = !origins.is_empty();
        let session = self.tabs.values().find_map(|t| t.session.clone());
        let targets: Vec<(String, String)> = if origins.is_empty() {
            Vec::new()
        } else {
            match &session {
                Some(sid) => origins
                    .into_iter()
                    .map(|origin| (sid.clone(), origin))
                    .collect(),
                None => {
                    errors.push("cache and site data need an open page".to_string());
                    Vec::new()
                }
            }
        };
        let cache = session.is_some();
        if session.is_none() && !had_origins {
            errors.push("cache needs an open page".to_string());
        }
        let origins_count = targets.len();
        self.clear = Some(ClearState {
            op,
            pending: 1 + targets.len() + usize::from(cache),
            origins: origins_count,
            cache,
            errors,
        });
        self.request(
            "Network.clearBrowserCookies",
            json!({}),
            None,
            Pending::ClearCookies { op },
        );
        for (sid, origin) in targets {
            self.request(
                "Storage.clearDataForOrigin",
                json!({ "origin": origin, "storageTypes": "all" }),
                Some(&sid),
                Pending::ClearSite { op, origin },
            );
        }
        if let Some(sid) = session {
            self.request(
                "Network.clearBrowserCache",
                json!({}),
                Some(&sid),
                Pending::ClearCache { op },
            );
        }
    }

    fn on_clear_step(&mut self, op: u64, error: Option<String>) {
        let Some(state) = self.clear.as_mut() else {
            return;
        };
        if state.op != op {
            return;
        }
        if let Some(e) = error {
            state.errors.push(e);
        }
        state.pending = state.pending.saturating_sub(1);
        if state.pending > 0 {
            return;
        }
        let Some(state) = self.clear.take() else {
            return;
        };
        let error = (!state.errors.is_empty()).then(|| state.errors.join("; "));
        let _ = self.events.send(Event::BrowsingDataCleared {
            origins: state.origins,
            cache: state.cache,
            error,
        });
    }

    fn on_ack(&mut self, ack: AckCmd) {
        if let Some(sid) = self.tabs.get(&ack.tab).and_then(|t| t.session.clone()) {
            self.request(
                "Page.screencastFrameAck",
                json!({ "sessionId": ack.session_id }),
                Some(&sid),
                Pending::None,
            );
        }
    }

    fn navigate(&mut self, tab: &str, url: String) {
        match self.tabs.get(tab).and_then(|t| t.session.clone()) {
            Some(sid) => {
                self.request(
                    "Page.navigate",
                    json!({ "url": url }),
                    Some(&sid),
                    Pending::Navigate {
                        tab: tab.to_string(),
                        url,
                    },
                );
            }
            None => {
                // ponytail: a navigate queued before attach reports no errorText; the page
                // is blank at that point so the load either paints or shows loading
                self.queued
                    .entry(tab.to_string())
                    .or_default()
                    .push(("Page.navigate", json!({ "url": url })));
            }
        }
    }

    fn page_call(&mut self, tab: &str, method: &'static str, params: Value) {
        match self.tabs.get(tab).and_then(|t| t.session.clone()) {
            Some(sid) => {
                self.request(method, params, Some(&sid), Pending::None);
            }
            None => {
                self.queued
                    .entry(tab.to_string())
                    .or_default()
                    .push((method, params));
            }
        }
    }

    fn set_status(&mut self, status: String) {
        if self.last_status.as_deref() == Some(status.as_str()) {
            return;
        }
        eprintln!("bloodline: {status}");
        let _ = self.events.send(Event::Status(status.clone()));
        self.last_status = Some(status);
    }

    fn activate(&mut self, tab: &str) {
        let old = self.active.replace(tab.to_string());
        if let Some(old) = old {
            if old != tab {
                let old_session = self
                    .tabs
                    .get(&old)
                    .and_then(|t| if t.casting { t.session.clone() } else { None });
                if let Some(t) = self.tabs.get_mut(&old) {
                    t.casting = false;
                }
                if let Some(sid) = old_session {
                    self.request("Page.stopScreencast", json!({}), Some(&sid), Pending::None);
                }
            }
        }
        let current = self.tabs.get(tab).map(|t| (t.session.clone(), t.casting));
        if let Some((Some(sid), false)) = current {
            self.start_cast(tab, &sid);
        }
        self.request_history(tab, 0);
    }

    fn start_cast(&mut self, tab: &str, sid: &str) {
        self.request(
            "Page.startScreencast",
            json!({ "format": "jpeg", "quality": 80, "everyNthFrame": 1, "maxFramesInFlight": 2 }),
            Some(sid),
            Pending::None,
        );
        if let Some(t) = self.tabs.get_mut(tab) {
            t.casting = true;
        }
    }

    fn request_history(&mut self, tab: &str, go: i32) {
        let Some(sid) = self.tabs.get(tab).and_then(|t| t.session.clone()) else {
            return;
        };
        self.request(
            "Page.getNavigationHistory",
            json!({}),
            Some(&sid),
            Pending::History {
                tab: tab.to_string(),
                go,
            },
        );
    }

    fn on_message(
        &mut self,
        text: &str,
        frame_tx: &SyncSender<RawFrame>,
        ack_tx: &UnboundedSender<AckCmd>,
        save: &mut Option<(PathBuf, Settings)>,
    ) {
        let Ok(v) = serde_json::from_str::<Value>(text) else {
            let _ = self.events.send(Event::Error(
                "engine sent a message that is not JSON".to_string(),
            ));
            return;
        };
        if let Some(id) = v.get("id").and_then(Value::as_u64) {
            self.on_response(id, &v, save);
            return;
        }
        let Some(method) = v.get("method").and_then(Value::as_str) else {
            return;
        };
        let params = v.get("params").cloned().unwrap_or(Value::Null);
        let sid = v.get("sessionId").and_then(Value::as_str);
        match method {
            "Target.targetCreated" => self.on_target_created(&params["targetInfo"]),
            "Target.targetInfoChanged" => self.on_target_updated(&params["targetInfo"]),
            "Target.targetDestroyed" => {
                if let Some(id) = params["targetId"].as_str() {
                    self.on_target_destroyed(id);
                }
            }
            "Page.screencastFrame"
            | "Page.frameNavigated"
            | "Page.navigatedWithinDocument"
            | "Page.frameStartedLoading"
            | "Page.frameStoppedLoading" => {
                self.on_page_event(method, sid, &params, frame_tx, ack_tx);
            }
            "Page.javascriptDialogOpening" => {
                self.dialog_session = sid.map(str::to_string);
                let _ = self.events.send(Event::DialogOpened {
                    kind: params["type"].as_str().unwrap_or("alert").to_string(),
                    message: params["message"].as_str().unwrap_or("").to_string(),
                    default_prompt: params["defaultPrompt"].as_str().unwrap_or("").to_string(),
                });
            }
            "Page.javascriptDialogClosed" => {
                self.dialog_session = None;
                let _ = self.events.send(Event::DialogClosed);
            }
            "Page.fileChooserOpened" => {
                let Some(tab) = sid.and_then(|s| self.by_session.get(s)).cloned() else {
                    return;
                };
                let Some(backend_node_id) = params["backendNodeId"].as_u64() else {
                    return;
                };
                let events = self.events.clone();
                let thread_tab = tab.clone();
                let spawned = thread::Builder::new()
                    .name("bloodline-file-dialog".to_string())
                    .spawn(move || {
                        let path = match dialog::open_file() {
                            Ok(path) => path.map(|p| p.to_string_lossy().into_owned()),
                            Err(e) => {
                                let _ = events.send(Event::Error(format!("file dialog: {e}")));
                                None
                            }
                        };
                        let _ = events.send(Event::FileDialogResult {
                            tab: thread_tab,
                            backend_node_id,
                            path,
                        });
                    });
                if let Err(e) = spawned {
                    let _ = self
                        .events
                        .send(Event::Error(format!("file dialog thread: {e}")));
                    let _ = self.events.send(Event::FileDialogResult {
                        tab,
                        backend_node_id,
                        path: None,
                    });
                }
            }
            "Browser.downloadWillBegin" => {
                let _ = self.events.send(Event::DownloadStarted {
                    guid: params["guid"].as_str().unwrap_or("").to_string(),
                    filename: params["suggestedFilename"]
                        .as_str()
                        .unwrap_or("download")
                        .to_string(),
                });
            }
            "Browser.downloadProgress" => {
                let _ = self.events.send(Event::DownloadProgress {
                    guid: params["guid"].as_str().unwrap_or("").to_string(),
                    received: params["receivedBytes"].as_u64().unwrap_or(0),
                    total: params["totalBytes"].as_u64().unwrap_or(0),
                    state: params["state"].as_str().unwrap_or("unknown").to_string(),
                    path: params
                        .get("filePath")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                });
            }
            _ => {}
        }
    }

    fn on_response(&mut self, id: u64, v: &Value, save: &mut Option<(PathBuf, Settings)>) {
        let method = self.methods.remove(&id).unwrap_or("?");
        if let Some(err) = v.get("error") {
            let msg = err["message"].as_str().unwrap_or("unknown error");
            match self.pending.remove(&id) {
                Some(Pending::Attach(tab)) => {
                    if !self.hidden.contains(&tab) {
                        let _ = self
                            .events
                            .send(Event::Error(format!("{method} failed: {msg}")));
                        if !self.restoring {
                            self.request(
                                "Target.closeTarget",
                                json!({ "targetId": tab }),
                                None,
                                Pending::None,
                            );
                        }
                    }
                }
                Some(Pending::RestoreCreate { .. }) => {
                    let _ = self
                        .events
                        .send(Event::Error(format!("restore tab failed: {msg}")));
                    self.advance_restore();
                }
                Some(Pending::Eval { tag }) => {
                    let _ = self.events.send(Event::Eval {
                        tag,
                        value: Value::Null,
                        error: Some(format!("{method} failed: {msg}")),
                    });
                }
                Some(Pending::ClearCookies { op }) => {
                    self.on_clear_step(op, Some(format!("{method} failed: {msg}")));
                }
                Some(Pending::ClearSite { op, origin }) => {
                    self.on_clear_step(op, Some(format!("clear {origin}: {msg}")));
                }
                Some(Pending::ClearCache { op }) => {
                    self.on_clear_step(op, Some(format!("clear cache: {msg}")));
                }
                Some(Pending::Navigate { tab, url }) => {
                    if let Some(t) = self.tabs.get_mut(&tab) {
                        t.url = url.clone();
                        t.title.clear();
                        t.nav_failed = true;
                    }
                    let _ = self.events.send(Event::NavigateFailed {
                        id: tab,
                        url,
                        error: msg.to_string(),
                    });
                }
                Some(Pending::PrintPdf { .. }) => {
                    let _ = self
                        .events
                        .send(Event::Error(format!("print to pdf failed: {msg}")));
                }
                _ => {
                    let _ = self
                        .events
                        .send(Event::Error(format!("{method} failed: {msg}")));
                }
            }
            return;
        }
        let result = v.get("result").cloned().unwrap_or(Value::Null);
        match self.pending.remove(&id) {
            Some(Pending::Attach(tab)) => self.on_attached(tab, &result),
            Some(Pending::History { tab, go }) => self.on_history(&tab, go, &result),
            Some(Pending::RestoreCreate { index }) => match result["targetId"].as_str() {
                Some(id) => self.on_restore_created(index, id),
                None => {
                    let _ = self.events.send(Event::Error(
                        "restore tab failed: Target.createTarget returned no targetId".to_string(),
                    ));
                    self.advance_restore();
                }
            },
            Some(Pending::Startup { url, reconnect }) => {
                self.on_startup(url.as_deref(), reconnect, &result)
            }
            Some(Pending::Eval { tag }) => self.on_eval(tag, &result),
            Some(Pending::ClearCookies { op }) => self.on_clear_step(op, None),
            Some(Pending::ClearSite { op, .. }) => self.on_clear_step(op, None),
            Some(Pending::ClearCache { op }) => self.on_clear_step(op, None),
            Some(Pending::Navigate { tab, url }) => {
                if let Some(err) = result["errorText"].as_str().filter(|s| !s.is_empty()) {
                    if let Some(t) = self.tabs.get_mut(&tab) {
                        t.url = url.clone();
                        t.title.clear();
                        t.nav_failed = true;
                    }
                    let _ = self.events.send(Event::NavigateFailed {
                        id: tab,
                        url,
                        error: err.to_string(),
                    });
                }
            }
            Some(Pending::PrintPdf { stem }) => self.on_print_pdf(&stem, &result),
            _ => {
                if method == "Browser.getVersion" {
                    let rev = result["revision"].as_str().unwrap_or("unknown");
                    self.connected = true;
                    self.set_status(format!("connected: {rev}"));
                    if let Some((path, settings)) = save.take()
                        && let Err(e) = settings.save(&path)
                    {
                        let _ = self
                            .events
                            .send(Event::Error(format!("cannot save settings: {e}")));
                    }
                }
            }
        }
    }

    fn on_eval(&mut self, tag: u64, result: &Value) {
        if let Some(ex) = result.get("exceptionDetails") {
            let text = ex["exception"]["description"]
                .as_str()
                .or_else(|| ex["text"].as_str())
                .unwrap_or("page exception")
                .to_string();
            let _ = self.events.send(Event::Eval {
                tag,
                value: Value::Null,
                error: Some(text),
            });
            return;
        }
        let value = result["result"]
            .get("value")
            .cloned()
            .unwrap_or(Value::Null);
        let _ = self.events.send(Event::Eval {
            tag,
            value,
            error: None,
        });
    }

    fn on_startup(&mut self, url: Option<&str>, reconnect: bool, result: &Value) {
        let pages: Vec<Value> = result["targetInfos"]
            .as_array()
            .map(|all| {
                all.iter()
                    .filter(|info| info["type"] == "page" && info["targetId"].is_string())
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if self.restoring {
            self.begin_restore(&pages);
            return;
        }
        if reconnect {
            for info in &pages {
                self.on_target_created(info);
            }
            return;
        }
        match pages.first() {
            Some(info) => {
                let id = info["targetId"].as_str().unwrap_or("");
                let current = info["url"].as_str().unwrap_or("");
                if let Some(url) = url {
                    if url != "about:blank" && !id.is_empty() && current != url {
                        self.navigate(id, url.to_string());
                    }
                }
            }
            None => {
                let url = url.unwrap_or("about:blank");
                self.request(
                    "Target.createTarget",
                    json!({ "url": url }),
                    None,
                    Pending::None,
                );
            }
        }
        for info in &pages {
            self.on_target_created(info);
        }
    }

    fn begin_restore(&mut self, pages: &[Value]) {
        let Some(mut restore) = self.restore.take() else {
            self.restoring = false;
            return;
        };
        eprintln!("bloodline: restoring {} tabs", restore.saved.tabs.len());
        for info in pages {
            self.on_target_created(info);
        }
        let total = restore.saved.tabs.len();
        let reused = pages.len().min(total);
        for i in 0..reused {
            let Some(id) = pages[i]["targetId"].as_str().map(str::to_string) else {
                continue;
            };
            let saved = restore.saved.tabs[i].clone();
            let fresh_url = pages[i]["url"].as_str().unwrap_or("").to_string();
            let want_url = if saved.url.is_empty() {
                "about:blank".to_string()
            } else {
                saved.url.clone()
            };
            let fresh_blank = fresh_url.is_empty() || fresh_url == "about:blank";
            let want_blank = want_url == "about:blank";
            if !(want_blank && fresh_blank) && want_url != fresh_url {
                self.page_call(&id, "Page.navigate", json!({ "url": want_url }));
            }
            if let Some(t) = self.tabs.get_mut(&id) {
                t.url = saved.url.clone();
                t.title = saved.title.clone();
                t.restore_pending = !want_blank;
                t.nav_failed = false;
            }
            restore.slots[i] = Some(RestoredTab {
                id,
                url: saved.url,
                title: saved.title,
            });
        }
        for info in pages.iter().skip(reused) {
            if let Some(id) = info["targetId"].as_str() {
                self.close_hidden_target(id);
            }
        }
        restore.next_create = reused;
        let more = restore.next_create < total;
        self.restore = Some(restore);
        if more {
            self.advance_restore();
        } else {
            self.finish_restore();
        }
    }

    fn close_hidden_target(&mut self, id: &str) {
        let id = id.to_string();
        self.tabs.remove(&id);
        self.order.retain(|t| t != &id);
        self.by_session.retain(|_, tab| tab != &id);
        self.queued.remove(&id);
        if self.active.as_deref() == Some(id.as_str()) {
            self.active = None;
        }
        self.hidden.insert(id.clone());
        self.request(
            "Target.closeTarget",
            json!({ "targetId": id }),
            None,
            Pending::None,
        );
    }

    fn advance_restore(&mut self) {
        let next = match self.restore.as_mut() {
            Some(restore) => {
                let total = restore.saved.tabs.len();
                let mut next = None;
                while restore.next_create < total {
                    let index = restore.next_create;
                    restore.next_create += 1;
                    if restore.slots[index].is_some() {
                        continue;
                    }
                    next = Some((index, restore.saved.tabs[index].url.clone()));
                    break;
                }
                next
            }
            None => return,
        };
        match next {
            Some((index, url)) => {
                self.request(
                    "Target.createTarget",
                    json!({ "url": url }),
                    None,
                    Pending::RestoreCreate { index },
                );
            }
            None => self.finish_restore(),
        }
    }

    fn on_restore_created(&mut self, index: usize, id: &str) {
        let saved = self
            .restore
            .as_ref()
            .and_then(|r| r.saved.tabs.get(index))
            .cloned();
        if let Some(saved) = saved {
            let want_url = if saved.url.is_empty() {
                "about:blank".to_string()
            } else {
                saved.url.clone()
            };
            let id = id.to_string();
            if let Some(t) = self.tabs.get_mut(&id) {
                t.url = saved.url.clone();
                t.title = saved.title.clone();
                t.restore_pending = want_url != "about:blank";
                t.nav_failed = false;
            } else {
                if !self.order.contains(&id) {
                    self.order.push(id.clone());
                }
                self.tabs.insert(
                    id.clone(),
                    Tab {
                        title: saved.title.clone(),
                        url: saved.url.clone(),
                        session: None,
                        casting: false,
                        main_frame: None,
                        restore_pending: want_url != "about:blank",
                        nav_failed: false,
                    },
                );
                self.request(
                    "Target.attachToTarget",
                    json!({ "targetId": id.clone(), "flatten": true }),
                    None,
                    Pending::Attach(id.clone()),
                );
            }
            if let Some(restore) = self.restore.as_mut()
                && let Some(slot) = restore.slots.get_mut(index)
            {
                *slot = Some(RestoredTab {
                    id,
                    url: saved.url,
                    title: saved.title,
                });
            }
        }
        self.advance_restore();
    }

    fn finish_restore(&mut self) {
        let Some(restore) = self.restore.take() else {
            self.restoring = false;
            return;
        };
        self.restoring = false;
        let mut tabs = Vec::new();
        let mut active = None;
        for (index, slot) in restore.slots.into_iter().enumerate() {
            let Some(rt) = slot else {
                continue;
            };
            if restore.saved.active_index == Some(index) {
                active = Some(rt.id.clone());
            }
            tabs.push(rt);
        }
        if active.is_none() {
            active = tabs.first().map(|t| t.id.clone());
        }
        self.order = tabs.iter().map(|t| t.id.clone()).collect();
        self.active = active.clone();
        eprintln!("bloodline: restored {} tabs", tabs.len());
        let _ = self.events.send(Event::TabsRestored { tabs, active });
    }

    fn on_target_created(&mut self, info: &Value) {
        let Some(id) = info["targetId"].as_str() else {
            return;
        };
        if info["type"].as_str() != Some("page") {
            return;
        }
        if self.hidden.contains(id) {
            return;
        }
        let url = info["url"].as_str().unwrap_or("").to_string();
        let title = info["title"].as_str().unwrap_or("").to_string();
        let opener = info
            .get("openerId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let placeholder = (url.is_empty() || url == "about:blank")
            && (title.is_empty() || title == "about:blank");
        if let Some(t) = self.tabs.get_mut(id) {
            if placeholder && (t.restore_pending || t.nav_failed) {
                return;
            }
            if !placeholder {
                t.restore_pending = false;
                t.nav_failed = false;
            }
            t.url = url.clone();
            t.title = title.clone();
            if !self.restoring {
                let _ = self.events.send(Event::TargetUpdated {
                    id: id.to_string(),
                    url,
                    title,
                });
            }
            return;
        }
        let id = id.to_string();
        if !self.order.contains(&id) {
            self.order.push(id.clone());
        }
        self.tabs.insert(
            id.clone(),
            Tab {
                title: title.clone(),
                url: url.clone(),
                session: None,
                casting: false,
                main_frame: None,
                restore_pending: false,
                nav_failed: false,
            },
        );
        if !self.restoring {
            let _ = self.events.send(Event::TargetCreated {
                id: id.clone(),
                url,
                title,
                opener,
            });
        }
        let target = id.clone();
        self.request(
            "Target.attachToTarget",
            json!({ "targetId": target, "flatten": true }),
            None,
            Pending::Attach(id),
        );
    }

    fn on_target_updated(&mut self, info: &Value) {
        let Some(id) = info["targetId"].as_str() else {
            return;
        };
        if info["type"].as_str() != Some("page") {
            return;
        }
        if self.hidden.contains(id) {
            return;
        }
        let url = info["url"].as_str().unwrap_or("").to_string();
        let title = info["title"].as_str().unwrap_or("").to_string();
        let placeholder = (url.is_empty() || url == "about:blank")
            && (title.is_empty() || title == "about:blank");
        let Some(t) = self.tabs.get_mut(id) else {
            return;
        };
        if placeholder && (t.restore_pending || t.nav_failed) {
            // a restored tab's fresh target, or one whose first navigation failed, still reports
            // about:blank; keep the url the user asked for until something really commits
            return;
        }
        if !placeholder {
            t.restore_pending = false;
            t.nav_failed = false;
        }
        t.url = url.clone();
        t.title = title.clone();
        if self.restoring {
            return;
        }
        let _ = self.events.send(Event::TargetUpdated {
            id: id.to_string(),
            url,
            title,
        });
    }

    fn on_target_destroyed(&mut self, id: &str) {
        if self.hidden.remove(id) {
            return;
        }
        self.tabs.remove(id);
        self.by_session.retain(|_, tab| tab != id);
        self.queued.remove(id);
        self.order.retain(|t| t != id);
        if self.active.as_deref() == Some(id) {
            self.active = None;
        }
        if self.restoring {
            return;
        }
        let _ = self
            .events
            .send(Event::TargetDestroyed { id: id.to_string() });
    }

    fn on_attached(&mut self, tab: TabId, result: &Value) {
        let Some(sid) = result["sessionId"].as_str().map(str::to_string) else {
            let _ = self
                .events
                .send(Event::Error("attach returned no sessionId".to_string()));
            self.request(
                "Target.closeTarget",
                json!({ "targetId": tab }),
                None,
                Pending::None,
            );
            return;
        };
        let Some(t) = self.tabs.get_mut(&tab) else {
            return;
        };
        t.session = Some(sid.clone());
        self.by_session.insert(sid.clone(), tab.clone());
        self.request("Page.enable", json!({}), Some(&sid), Pending::None);
        self.request(
            "Page.setInterceptFileChooserDialog",
            json!({ "enabled": true }),
            Some(&sid),
            Pending::None,
        );
        self.request(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": FOCUS_RING_SCRIPT }),
            Some(&sid),
            Pending::None,
        );
        self.request(
            "Runtime.evaluate",
            json!({ "expression": FOCUS_RING_SCRIPT }),
            Some(&sid),
            Pending::None,
        );
        if let Some((w, h, scale)) = self.viewport {
            set_metrics(self, &sid, w, h, scale);
        }
        let queued = self.queued.remove(&tab).unwrap_or_default();
        for (method, params) in queued {
            if method == "Page.navigate" {
                let url = params["url"].as_str().unwrap_or("").to_string();
                self.request(
                    method,
                    params,
                    Some(&sid),
                    Pending::Navigate {
                        tab: tab.clone(),
                        url,
                    },
                );
            } else {
                self.request(method, params, Some(&sid), Pending::None);
            }
        }
        if self.restoring {
            return;
        }
        if self.active.as_deref() == Some(tab.as_str()) {
            self.start_cast(&tab, &sid);
        }
        self.request_history(&tab, 0);
    }

    fn on_print_pdf(&mut self, stem: &str, result: &Value) {
        let Some(data) = result["data"].as_str() else {
            let _ = self.events.send(Event::Error(
                "print to pdf failed: engine returned no data".to_string(),
            ));
            return;
        };
        let bytes = match decode_pdf_base64(data) {
            Ok(bytes) => bytes,
            Err(e) => {
                let _ = self
                    .events
                    .send(Event::Error(format!("print to pdf failed: {e}")));
                return;
            }
        };
        let Some(dir) = self.download_dir_shell.clone() else {
            let _ = self.events.send(Event::Error(format!(
                "print to pdf failed: download dir {} is not a path this machine can write",
                self.download_dir
            )));
            return;
        };
        match write_pdf_file(&dir, stem, &bytes) {
            Ok(path) => {
                let _ = self.events.send(Event::PdfSaved {
                    path: path.to_string_lossy().into_owned(),
                });
            }
            Err(e) => {
                let _ = self
                    .events
                    .send(Event::Error(format!("print to pdf failed: {e}")));
            }
        }
    }

    fn on_history(&mut self, tab: &str, go: i32, result: &Value) {
        let index = result["currentIndex"].as_i64().unwrap_or(0);
        let len = result["entries"]
            .as_array()
            .map(|a| a.len() as i64)
            .unwrap_or(0);
        let _ = self.events.send(Event::History {
            id: tab.to_string(),
            index,
            len,
        });
        if go != 0 {
            let target = index + i64::from(go);
            if target >= 0 && target < len {
                self.page_call(
                    tab,
                    "Page.navigateToHistoryEntry",
                    json!({ "entryId": target }),
                );
            }
        }
    }

    fn on_page_event(
        &mut self,
        method: &str,
        sid: Option<&str>,
        params: &Value,
        frame_tx: &SyncSender<RawFrame>,
        ack_tx: &UnboundedSender<AckCmd>,
    ) {
        let Some(tab) = sid.and_then(|s| self.by_session.get(s)).cloned() else {
            return;
        };
        match method {
            "Page.screencastFrame" => {
                let Some(data) = params["data"].as_str() else {
                    return;
                };
                let Ok(jpeg) = base64::engine::general_purpose::STANDARD.decode(data) else {
                    let _ = self
                        .events
                        .send(Event::Error("screencast frame is not base64".to_string()));
                    return;
                };
                let meta = &params["metadata"];
                let css_w = meta["deviceWidth"].as_f64().unwrap_or(0.0) as f32;
                let css_h = meta["deviceHeight"].as_f64().unwrap_or(0.0) as f32;
                let ack = params["sessionId"].as_u64().unwrap_or(0);
                let raw = RawFrame {
                    tab,
                    css_w,
                    css_h,
                    ack,
                    jpeg,
                };
                if let Err(TrySendError::Full(raw)) = frame_tx.try_send(raw) {
                    let _ = ack_tx.send(AckCmd {
                        tab: raw.tab,
                        session_id: raw.ack,
                    });
                }
            }
            "Page.frameNavigated" => {
                let main_frame = params["frame"]
                    .get("parentId")
                    .and_then(Value::as_str)
                    .is_none_or(str::is_empty);
                if main_frame {
                    if let Some(id) = params["frame"]["id"].as_str()
                        && let Some(t) = self.tabs.get_mut(&tab)
                    {
                        t.main_frame = Some(id.to_string());
                    }
                    self.request_history(&tab, 0);
                }
            }
            "Page.navigatedWithinDocument" => self.request_history(&tab, 0),
            "Page.frameStartedLoading" | "Page.frameStoppedLoading" => {
                let frame = params["frameId"].as_str().unwrap_or("");
                let known = self.tabs.get(&tab).and_then(|t| t.main_frame.as_deref());
                // before the first committed frame there is no main frame id to filter on; a failed
                // navigation never commits one, so its stop event must still get through
                let matches_main = match known {
                    Some(main) => main == frame,
                    None => true,
                };
                if matches_main {
                    let _ = self.events.send(Event::Loading {
                        id: tab,
                        loading: method == "Page.frameStartedLoading",
                    });
                }
            }
            _ => {}
        }
    }
}

fn engine_uses_unix_paths(cfg: &LaunchConfig) -> bool {
    cfg.download_dir.starts_with('/')
        || cfg
            .engine
            .as_ref()
            .is_some_and(|cmd| cmd.iter().any(|arg| arg.to_ascii_lowercase().contains("wsl")))
}

fn windows_drive_to_wsl(path: &str) -> Option<String> {
    let bytes = path.as_bytes();
    if bytes.len() < 3
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || (bytes[2] != b'\\' && bytes[2] != b'/')
    {
        return None;
    }
    let drive = (bytes[0] as char).to_ascii_lowercase();
    let rest = path[3..].replace('\\', "/");
    if rest.is_empty() {
        Some(format!("/mnt/{drive}"))
    } else {
        Some(format!("/mnt/{drive}/{rest}"))
    }
}

fn shell_path_to_engine(path: &str, unix: bool) -> String {
    if unix {
        if let Some(path) = windows_drive_to_wsl(path) {
            return path;
        }
    }
    path.to_string()
}

fn wsl_path_to_windows(path: &str) -> Option<PathBuf> {
    let rest = path.strip_prefix("/mnt/")?;
    let mut chars = rest.chars();
    let drive = chars.next()?;
    if !drive.is_ascii_alphabetic() {
        return None;
    }
    let tail = match chars.next() {
        None => String::new(),
        Some('/') => chars.collect::<String>(),
        Some(_) => return None,
    };
    let drive = drive.to_ascii_uppercase();
    if tail.is_empty() {
        Some(PathBuf::from(format!("{drive}:\\")))
    } else {
        Some(PathBuf::from(format!("{drive}:\\{}", tail.replace('/', "\\"))))
    }
}

fn engine_path_to_shell(path: &str) -> Option<PathBuf> {
    if let Some(path) = wsl_path_to_windows(path) {
        return Some(path);
    }
    if path.is_empty() || path.starts_with('/') {
        return None;
    }
    Some(PathBuf::from(path))
}

fn decode_pdf_base64(data: &str) -> Result<Vec<u8>, String> {
    base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|e| format!("invalid pdf data: {e}"))
}

fn is_windows_reserved(stem: &str) -> bool {
    if matches!(stem, "con" | "prn" | "aux" | "nul") {
        return true;
    }
    let Some(rest) = stem
        .strip_prefix("com")
        .or_else(|| stem.strip_prefix("lpt"))
    else {
        return false;
    };
    rest.len() == 1 && matches!(rest.as_bytes()[0], b'1'..=b'9')
}

fn sanitize_stem(raw: &str) -> String {
    let mut out = String::new();
    let mut pending_dash = false;
    for c in raw.chars() {
        if c.is_alphanumeric() {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            out.extend(c.to_lowercase().filter(|ch| ch.is_alphanumeric()));
        } else {
            pending_dash = true;
        }
    }
    let mut stem: String = out.chars().take(80).collect();
    while stem.ends_with('-') {
        stem.pop();
    }
    if stem.is_empty() {
        return String::new();
    }
    if is_windows_reserved(&stem) {
        return format!("page-{stem}");
    }
    stem
}

fn pdf_stem(title: &str, url: &str) -> String {
    let stem = sanitize_stem(title);
    if !stem.is_empty() {
        return stem;
    }
    let stem = sanitize_stem(url);
    if !stem.is_empty() {
        return stem;
    }
    "page".to_string()
}

fn pdf_file_name(stem: &str, n: u32) -> String {
    if n <= 1 {
        format!("{stem}.pdf")
    } else {
        format!("{stem}-{n}.pdf")
    }
}

fn write_pdf_file(dir: &Path, stem: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    for n in 1..=9999u32 {
        let path = dir.join(pdf_file_name(stem, n));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                if let Err(e) = file.write_all(bytes) {
                    let _ = fs::remove_file(&path);
                    return Err(format!("cannot write {}: {e}", path.display()));
                }
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("cannot create {}: {e}", path.display())),
        }
    }
    Err(format!("too many pdf files named {stem}"))
}

#[cfg(windows)]
mod dialog {
    use std::ffi::{c_void, OsString};
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;
    use std::ptr;

    #[repr(C)]
    #[allow(dead_code)]
    struct OpenFileNameW {
        struct_size: u32,
        hwnd_owner: *mut c_void,
        h_instance: *mut c_void,
        filter: *const u16,
        custom_filter: *mut u16,
        max_cust_filter: u32,
        filter_index: u32,
        file: *mut u16,
        max_file: u32,
        file_title: *mut u16,
        max_file_title: u32,
        initial_dir: *const u16,
        title: *const u16,
        flags: u32,
        file_offset: u16,
        file_extension: u16,
        def_ext: *const u16,
        cust_data: isize,
        hook: *mut c_void,
        template_name: *const u16,
        reserved: *mut c_void,
        reserved2: u32,
        flags_ex: u32,
    }

    #[link(name = "comdlg32")]
    unsafe extern "system" {
        fn GetOpenFileNameW(ofn: *mut OpenFileNameW) -> i32;
        fn CommDlgExtendedError() -> u32;
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, co_init: u32) -> i32;
        fn CoUninitialize();
    }

    const OFN_HIDEREADONLY: u32 = 0x0000_0004;
    const OFN_NOCHANGEDIR: u32 = 0x0000_0008;
    const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
    const OFN_FILEMUSTEXIST: u32 = 0x0000_1000;
    const OFN_EXPLORER: u32 = 0x0008_0000;
    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const COINIT_DISABLE_OLE1DDE: u32 = 0x4;

    pub fn open_file() -> Result<Option<PathBuf>, String> {
        let filter: Vec<u16> = "all files\0*.*\0\0".encode_utf16().collect();
        let title: Vec<u16> = "select file to upload\0".encode_utf16().collect();
        let mut buf = vec![0u16; 32768];
        let mut ofn = OpenFileNameW {
            struct_size: size_of::<OpenFileNameW>() as u32,
            hwnd_owner: ptr::null_mut(),
            h_instance: ptr::null_mut(),
            filter: filter.as_ptr(),
            custom_filter: ptr::null_mut(),
            max_cust_filter: 0,
            filter_index: 1,
            file: buf.as_mut_ptr(),
            max_file: buf.len() as u32,
            file_title: ptr::null_mut(),
            max_file_title: 0,
            initial_dir: ptr::null(),
            title: title.as_ptr(),
            flags: OFN_EXPLORER
                | OFN_FILEMUSTEXIST
                | OFN_PATHMUSTEXIST
                | OFN_NOCHANGEDIR
                | OFN_HIDEREADONLY,
            file_offset: 0,
            file_extension: 0,
            def_ext: ptr::null(),
            cust_data: 0,
            hook: ptr::null_mut(),
            template_name: ptr::null(),
            reserved: ptr::null_mut(),
            reserved2: 0,
            flags_ex: 0,
        };
        let hr = unsafe {
            CoInitializeEx(
                ptr::null_mut(),
                COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE,
            )
        };
        let ok = unsafe { GetOpenFileNameW(&mut ofn) };
        let ext_err = if ok == 0 {
            unsafe { CommDlgExtendedError() }
        } else {
            0
        };
        if hr >= 0 {
            unsafe { CoUninitialize() };
        }
        if ok != 0 {
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let path = OsString::from_wide(&buf[..len]);
            return Ok(Some(PathBuf::from(path)));
        }
        if ext_err == 0 {
            Ok(None)
        } else {
            Err(format!("open file dialog failed (0x{ext_err:x})"))
        }
    }
}

#[cfg(not(windows))]
mod dialog {
    use std::path::PathBuf;

    pub fn open_file() -> Result<Option<PathBuf>, String> {
        Err("native file dialog is only available on windows".to_string())
    }
}

fn set_metrics(conn: &mut Conn, sid: &str, width: u32, height: u32, scale: f32) {
    conn.request(
        "Emulation.setDeviceMetricsOverride",
        json!({ "width": width, "height": height, "deviceScaleFactor": scale, "mobile": false }),
        Some(sid),
        Pending::None,
    );
}

fn decode_jpeg(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut decoder = jpeg_decoder::Decoder::new(std::io::Cursor::new(bytes));
    let pixels = decoder.decode().map_err(|e| format!("jpeg decode: {e}"))?;
    let info = decoder
        .info()
        .ok_or_else(|| "jpeg has no frame info".to_string())?;
    let width = u32::from(info.width);
    let height = u32::from(info.height);
    let rgba = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => {
            let mut out = Vec::with_capacity((width * height * 4) as usize);
            for px in pixels.chunks_exact(3) {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        }
        jpeg_decoder::PixelFormat::L8 => {
            let mut out = Vec::with_capacity((width * height * 4) as usize);
            for &v in &pixels {
                out.extend_from_slice(&[v, v, v, 255]);
            }
            out
        }
        other => return Err(format!("unsupported jpeg pixel format {other:?}")),
    };
    Ok((width, height, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    fn launch_cfg(connect: Option<&str>, tunnel: bool, engine: bool, port: u16) -> LaunchConfig {
        LaunchConfig {
            connect: connect.map(str::to_string),
            tunnel: tunnel.then(|| vec!["tunnel-cmd".to_string()]),
            engine: engine.then(|| vec!["engine-cmd".to_string()]),
            port,
            profile_dir: PathBuf::from("profile"),
            download_dir: "downloads".to_string(),
            initial_url: None,
        }
    }

    fn test_conn() -> (
        Conn,
        UnboundedReceiver<String>,
        std::sync::mpsc::Receiver<Event>,
    ) {
        let (out_tx, out_rx) = unbounded_channel::<String>();
        let (ev_tx, ev_rx) = channel();
        let conn = Conn {
            out: out_tx,
            events: ev_tx,
            next_id: 1,
            tabs: HashMap::new(),
            order: Vec::new(),
            active: None,
            by_session: HashMap::new(),
            queued: HashMap::new(),
            viewport: None,
            pending: HashMap::new(),
            methods: HashMap::new(),
            connected: false,
            last_status: None,
            restoring: false,
            restore: None,
            hidden: HashSet::new(),
            dialog_session: None,
            download_dir: "downloads".to_string(),
            download_dir_shell: Some(PathBuf::from("downloads")),
            unix_paths: false,
            clear_op: 0,
            clear: None,
        };
        (conn, out_rx, ev_rx)
    }

    fn drain(rx: &mut UnboundedReceiver<String>) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(s) = rx.try_recv() {
            out.push(s);
        }
        out
    }

    fn sent_json(rx: &mut UnboundedReceiver<String>) -> Vec<Value> {
        drain(rx)
            .into_iter()
            .map(|s| serde_json::from_str::<Value>(&s).expect("sent message is json"))
            .collect()
    }

    fn find_sent<'a>(sent: &'a [Value], method: &str) -> Vec<&'a Value> {
        sent.iter().filter(|m| m["method"] == method).collect()
    }

    fn drain_events(rx: &std::sync::mpsc::Receiver<Event>) -> Vec<Event> {
        let mut out = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            out.push(ev);
        }
        out
    }

    fn restore_saved() -> SavedTabs {
        SavedTabs {
            tabs: vec![
                SavedTab {
                    url: "https://a.test".to_string(),
                    title: "A".to_string(),
                },
                SavedTab {
                    url: "https://b.test".to_string(),
                    title: "B".to_string(),
                },
                SavedTab {
                    url: "about:blank".to_string(),
                    title: "C".to_string(),
                },
            ],
            active_index: Some(1),
        }
    }

    fn restore_conn(
        saved: SavedTabs,
    ) -> (
        Conn,
        UnboundedReceiver<String>,
        std::sync::mpsc::Receiver<Event>,
    ) {
        let (mut conn, out_rx, ev_rx) = test_conn();
        conn.restoring = true;
        conn.restore = Some(Restore::new(saved));
        (conn, out_rx, ev_rx)
    }

    fn assert_no_restore_tab_events(events: &[Event]) {
        for ev in events {
            assert!(
                !matches!(
                    ev,
                    Event::TargetCreated { .. }
                        | Event::TargetUpdated { .. }
                        | Event::TabsRestored { .. }
                ),
                "unexpected tab event during restore: {ev:?}"
            );
        }
    }

    #[test]
    fn connect_parsing_prefers_ws_urls_and_splits_host_port() {
        assert_eq!(
            parse_connect("ws://127.0.0.1:9222/devtools/browser/x", 1),
            Ok(ConnectTarget::Ws(
                "ws://127.0.0.1:9222/devtools/browser/x".to_string()
            ))
        );
        assert_eq!(
            parse_connect("wss://vps.example/cdp", 1),
            Ok(ConnectTarget::Ws("wss://vps.example/cdp".to_string()))
        );
        assert_eq!(
            parse_connect("vps.example:9333", 9222),
            Ok(ConnectTarget::HostPort("vps.example".to_string(), 9333))
        );
        assert_eq!(
            parse_connect("vps.example", 9222),
            Ok(ConnectTarget::HostPort("vps.example".to_string(), 9222))
        );
        assert!(parse_connect("vps.example:abc", 9222).is_err());
        assert!(parse_connect("", 9222).is_err());
        assert!(parse_connect(":9222", 9222).is_err());
    }

    #[test]
    fn mode_precedence_is_connect_then_tunnel_then_engine() {
        assert_eq!(
            mode_of(&launch_cfg(Some("h:1"), true, true, 9222)),
            Mode::External
        );
        assert_eq!(mode_of(&launch_cfg(None, true, true, 9222)), Mode::Tunnel);
        assert_eq!(mode_of(&launch_cfg(None, false, true, 9222)), Mode::Engine);
        assert_eq!(mode_of(&launch_cfg(None, false, false, 9222)), Mode::Engine);
    }

    #[test]
    fn ownership_only_spawns_when_nothing_answers() {
        assert_eq!(
            ownership_after_probe(Mode::External, false),
            Ownership::External
        );
        assert_eq!(
            ownership_after_probe(Mode::External, true),
            Ownership::External
        );
        assert_eq!(
            ownership_after_probe(Mode::Tunnel, true),
            Ownership::External
        );
        assert_eq!(
            ownership_after_probe(Mode::Tunnel, false),
            Ownership::OwnedTunnel
        );
        assert_eq!(
            ownership_after_probe(Mode::Engine, true),
            Ownership::External
        );
        assert_eq!(
            ownership_after_probe(Mode::Engine, false),
            Ownership::OwnedEngine
        );
    }

    #[test]
    fn probe_endpoint_skips_direct_websocket_urls() {
        assert_eq!(
            probe_endpoint(&launch_cfg(Some("ws://127.0.0.1:9222/x"), false, false, 1)),
            None
        );
        assert_eq!(
            probe_endpoint(&launch_cfg(Some("wss://vps.example/x"), false, false, 1)),
            None
        );
        assert_eq!(
            probe_endpoint(&launch_cfg(Some("vps.example:9333"), false, false, 9222)),
            Some(("vps.example".to_string(), 9333))
        );
        assert_eq!(
            probe_endpoint(&launch_cfg(Some("vps.example"), false, false, 9222)),
            Some(("vps.example".to_string(), 9222))
        );
        assert_eq!(
            probe_endpoint(&launch_cfg(None, true, false, 9333)),
            Some(("127.0.0.1".to_string(), 9333))
        );
        assert_eq!(
            probe_endpoint(&launch_cfg(None, false, false, 9222)),
            Some(("127.0.0.1".to_string(), 9222))
        );
    }

    #[test]
    fn activate_before_attach_is_remembered_and_starts_cast_on_attach() {
        let (mut conn, mut out_rx, _ev_rx) = test_conn();
        conn.activate("t1");
        assert_eq!(conn.active.as_deref(), Some("t1"));
        assert!(drain(&mut out_rx).is_empty());

        conn.on_target_created(&json!({
            "targetId": "t1",
            "type": "page",
            "url": "https://a.test",
            "title": "A"
        }));
        let sent = drain(&mut out_rx);
        assert!(
            sent.iter()
                .any(|m| m.contains("Target.attachToTarget") && m.contains("t1"))
        );

        conn.on_attached("t1".to_string(), &json!({ "sessionId": "s1" }));
        let sent = drain(&mut out_rx);
        assert!(
            sent.iter()
                .any(|m| m.contains("Page.startScreencast") && m.contains("\"sessionId\":\"s1\""))
        );
    }

    #[test]
    fn attach_installs_focus_ring_for_current_and_future_documents() {
        let (mut conn, mut out_rx, _ev_rx) = test_conn();
        conn.on_target_created(&json!({
            "targetId": "t1", "type": "page", "url": "https://a.test", "title": "A"
        }));
        let _ = drain(&mut out_rx);
        conn.on_attached("t1".to_string(), &json!({ "sessionId": "s1" }));
        let sent = drain(&mut out_rx);
        for (method, reason) in [
            (
                "Page.addScriptToEvaluateOnNewDocument",
                "new documents need the focus-ring script before the page script runs",
            ),
            (
                "Runtime.evaluate",
                "a restored or already loaded document needs the focus-ring script applied immediately",
            ),
        ] {
            let message = sent
                .iter()
                .find(|m| m.contains(method) && m.contains("\"sessionId\":\"s1\""))
                .unwrap_or_else(|| panic!("{method} was not sent: {reason}"));
            assert!(
                message.contains("bloodline-focus") && message.contains(":focus-visible"),
                "{method} is missing the layered focus-ring default: {reason}"
            );
            assert!(
                message.contains("focusin")
                    && message.contains("focusout")
                    && message.contains("composedPath")
                    && message.contains("boxShadow")
                    && message.contains("shadowRoot.activeElement")
                    && message.contains("ShadowRoot")
                    && message.contains("outline-offset"),
                "{method} is missing the shadow-root and explicit-outline fallback: {reason}"
            );
        }
    }

    #[test]
    fn reconnect_startup_reattaches_without_navigating_or_creating() {
        let (mut conn, mut out_rx, ev_rx) = test_conn();
        conn.on_startup(
            Some("https://start.test"),
            true,
            &json!({ "targetInfos": [
                { "targetId": "t1", "type": "page", "url": "https://a.test", "title": "A" },
                { "targetId": "w1", "type": "worker", "url": "https://a.test/w.js", "title": "" }
            ] }),
        );
        let sent = drain(&mut out_rx);
        assert!(
            sent.iter()
                .any(|m| m.contains("Target.attachToTarget") && m.contains("t1"))
        );
        assert!(!sent.iter().any(|m| m.contains("w1")));
        assert!(!sent.iter().any(|m| m.contains("Target.createTarget")));
        assert!(!sent.iter().any(|m| m.contains("Page.navigate")));
        match ev_rx.try_recv() {
            Ok(Event::TargetCreated { id, .. }) => assert_eq!(id, "t1"),
            other => panic!("expected TargetCreated for t1, got {other:?}"),
        }
    }

    #[test]
    fn reconnect_startup_with_no_pages_sends_nothing() {
        let (mut conn, mut out_rx, _ev_rx) = test_conn();
        conn.on_startup(
            Some("https://start.test"),
            true,
            &json!({ "targetInfos": [] }),
        );
        assert!(drain(&mut out_rx).is_empty());
    }

    #[test]
    fn first_startup_navigates_existing_page_after_attach() {
        let (mut conn, mut out_rx, _ev_rx) = test_conn();
        conn.on_startup(
            Some("https://start.test"),
            false,
            &json!({ "targetInfos": [
                { "targetId": "t1", "type": "page", "url": "about:blank", "title": "" }
            ] }),
        );
        let sent = drain(&mut out_rx);
        assert!(sent.iter().any(|m| m.contains("Target.attachToTarget")));
        assert!(!sent.iter().any(|m| m.contains("Target.createTarget")));

        conn.on_attached("t1".to_string(), &json!({ "sessionId": "s1" }));
        let sent = drain(&mut out_rx);
        assert!(
            sent.iter()
                .any(|m| m.contains("Page.navigate") && m.contains("https://start.test"))
        );
    }

    #[test]
    fn created_targets_keep_order_for_disconnect_snapshot() {
        let (mut conn, _out_rx, _ev_rx) = test_conn();
        conn.on_target_created(&json!({
            "targetId": "t1", "type": "page", "url": "https://a.test", "title": "A"
        }));
        conn.on_target_created(&json!({
            "targetId": "t2", "type": "page", "url": "https://b.test", "title": "B"
        }));
        conn.activate("t2");
        let saved = snapshot_tabs(&conn.order, &conn.tabs, conn.active.as_deref())
            .expect("two open tabs must be snapshotted");
        let urls: Vec<&str> = saved.tabs.iter().map(|t| t.url.as_str()).collect();
        assert_eq!(urls, vec!["https://a.test", "https://b.test"]);
        assert_eq!(saved.active_index, Some(1));
    }

    #[test]
    fn reconnect_restore_reuses_fresh_target_navigates_and_chains_creates() {
        let (mut conn, mut out_rx, ev_rx) = restore_conn(restore_saved());
        conn.on_startup(
            None,
            true,
            &json!({ "targetInfos": [
                { "targetId": "fresh0", "type": "page", "url": "about:blank", "title": "" }
            ] }),
        );

        let sent = sent_json(&mut out_rx);
        let attaches = find_sent(&sent, "Target.attachToTarget");
        assert_eq!(attaches.len(), 1);
        assert_eq!(attaches[0]["params"]["targetId"], "fresh0");
        let attach_id = attaches[0]["id"].as_u64().unwrap();
        let creates = find_sent(&sent, "Target.createTarget");
        assert_eq!(creates.len(), 1, "only one create may be in flight");
        assert_eq!(creates[0]["params"]["url"], "https://b.test");
        let create_b_id = creates[0]["id"].as_u64().unwrap();
        assert!(
            find_sent(&sent, "Page.navigate").is_empty(),
            "reused navigation queues until attach"
        );
        assert_no_restore_tab_events(&drain_events(&ev_rx));

        conn.on_response(
            attach_id,
            &json!({ "result": { "sessionId": "s0" } }),
            &mut None,
        );
        let sent = sent_json(&mut out_rx);
        let navs = find_sent(&sent, "Page.navigate");
        assert_eq!(navs.len(), 1);
        assert_eq!(navs[0]["params"]["url"], "https://a.test");
        assert_eq!(navs[0]["sessionId"], "s0");
        assert_no_restore_tab_events(&drain_events(&ev_rx));

        conn.on_target_created(&json!({
            "targetId": "t_b", "type": "page", "url": "about:blank", "title": ""
        }));
        let sent = sent_json(&mut out_rx);
        let attaches = find_sent(&sent, "Target.attachToTarget");
        assert_eq!(attaches.len(), 1);
        assert_eq!(attaches[0]["params"]["targetId"], "t_b");
        assert_no_restore_tab_events(&drain_events(&ev_rx));

        conn.on_response(
            create_b_id,
            &json!({ "result": { "targetId": "t_b" } }),
            &mut None,
        );
        let sent = sent_json(&mut out_rx);
        let creates = find_sent(&sent, "Target.createTarget");
        assert_eq!(
            creates.len(),
            1,
            "next create waits for the previous response"
        );
        assert_eq!(creates[0]["params"]["url"], "about:blank");
        let create_c_id = creates[0]["id"].as_u64().unwrap();
        assert!(
            drain_events(&ev_rx)
                .iter()
                .all(|ev| !matches!(ev, Event::TabsRestored { .. }))
        );

        conn.on_response(
            create_c_id,
            &json!({ "result": { "targetId": "t_c" } }),
            &mut None,
        );
        let sent = sent_json(&mut out_rx);
        assert!(find_sent(&sent, "Target.createTarget").is_empty());
        assert!(
            find_sent(&sent, "Target.attachToTarget")
                .iter()
                .any(|m| m["params"]["targetId"] == "t_c")
        );

        let events = drain_events(&ev_rx);
        assert!(
            events.iter().all(|ev| !matches!(
                ev,
                Event::TargetCreated { .. } | Event::TargetUpdated { .. }
            )),
            "fresh engine targets must stay hidden until TabsRestored"
        );
        let (tabs, active) = events
            .iter()
            .find_map(|ev| match ev {
                Event::TabsRestored { tabs, active } => Some((tabs.clone(), active.clone())),
                _ => None,
            })
            .expect("TabsRestored must be emitted");
        assert_eq!(
            tabs,
            vec![
                RestoredTab {
                    id: "fresh0".to_string(),
                    url: "https://a.test".to_string(),
                    title: "A".to_string(),
                },
                RestoredTab {
                    id: "t_b".to_string(),
                    url: "https://b.test".to_string(),
                    title: "B".to_string(),
                },
                RestoredTab {
                    id: "t_c".to_string(),
                    url: "about:blank".to_string(),
                    title: "C".to_string(),
                },
            ]
        );
        assert_eq!(active, Some("t_b".to_string()));
        assert!(!conn.restoring);
        assert!(conn.restore.is_none());
        assert_eq!(
            conn.order,
            vec!["fresh0".to_string(), "t_b".to_string(), "t_c".to_string()]
        );
        assert_eq!(conn.active.as_deref(), Some("t_b"));
        assert_eq!(conn.tabs.len(), 3);
    }

    #[test]
    fn reconnect_restore_closes_extra_fresh_targets_and_hides_their_events() {
        let (mut conn, mut out_rx, ev_rx) = restore_conn(SavedTabs {
            tabs: vec![SavedTab {
                url: "https://a.test".to_string(),
                title: "A".to_string(),
            }],
            active_index: None,
        });
        conn.on_startup(
            None,
            true,
            &json!({ "targetInfos": [
                { "targetId": "fresh0", "type": "page", "url": "about:blank", "title": "" },
                { "targetId": "extra1", "type": "page", "url": "about:blank", "title": "" },
                { "targetId": "extra2", "type": "page", "url": "about:blank", "title": "" }
            ] }),
        );
        let sent = sent_json(&mut out_rx);
        assert!(find_sent(&sent, "Target.createTarget").is_empty());
        assert!(find_sent(&sent, "Page.navigate").is_empty());
        let closes: Vec<&str> = find_sent(&sent, "Target.closeTarget")
            .iter()
            .filter_map(|m| m["params"]["targetId"].as_str())
            .collect();
        assert_eq!(closes, vec!["extra1", "extra2"]);
        assert_eq!(
            conn.tabs.keys().cloned().collect::<Vec<_>>(),
            vec!["fresh0".to_string()]
        );
        assert_eq!(conn.order, vec!["fresh0".to_string()]);
        assert!(conn.hidden.contains("extra1") && conn.hidden.contains("extra2"));
        let events = drain_events(&ev_rx);
        match events.as_slice() {
            [Event::TabsRestored { tabs, active }] => {
                assert_eq!(
                    tabs,
                    &vec![RestoredTab {
                        id: "fresh0".to_string(),
                        url: "https://a.test".to_string(),
                        title: "A".to_string(),
                    }]
                );
                assert_eq!(active.as_deref(), Some("fresh0"));
            }
            other => panic!("expected only TabsRestored, got {other:?}"),
        }
        assert!(!conn.restoring);

        conn.on_target_destroyed("extra1");
        assert!(drain_events(&ev_rx).is_empty());
        assert!(!conn.hidden.contains("extra1"));
        conn.on_target_created(&json!({
            "targetId": "extra2", "type": "page", "url": "about:blank", "title": ""
        }));
        assert!(sent_json(&mut out_rx).is_empty());
        assert!(drain_events(&ev_rx).is_empty());
    }

    #[test]
    fn reconnect_restore_skips_navigation_for_blank_fresh_target() {
        let (mut conn, mut out_rx, ev_rx) = restore_conn(SavedTabs {
            tabs: vec![SavedTab {
                url: "about:blank".to_string(),
                title: "New Tab".to_string(),
            }],
            active_index: None,
        });
        conn.on_startup(
            None,
            true,
            &json!({ "targetInfos": [
                { "targetId": "fresh0", "type": "page", "url": "about:blank", "title": "" }
            ] }),
        );
        let sent = sent_json(&mut out_rx);
        assert!(find_sent(&sent, "Target.createTarget").is_empty());
        let attaches = find_sent(&sent, "Target.attachToTarget");
        assert_eq!(attaches.len(), 1);
        let attach_id = attaches[0]["id"].as_u64().unwrap();
        match drain_events(&ev_rx).as_slice() {
            [Event::TabsRestored { tabs, active }] => {
                assert_eq!(tabs[0].url, "about:blank");
                assert_eq!(tabs[0].title, "New Tab");
                assert_eq!(active.as_deref(), Some("fresh0"));
            }
            other => panic!("expected TabsRestored, got {other:?}"),
        }
        conn.on_response(
            attach_id,
            &json!({ "result": { "sessionId": "s0" } }),
            &mut None,
        );
        let sent = sent_json(&mut out_rx);
        assert!(find_sent(&sent, "Page.navigate").is_empty());
    }

    #[test]
    fn restore_create_error_emits_error_and_omits_failed_slot() {
        let (mut conn, mut out_rx, ev_rx) = restore_conn(SavedTabs {
            tabs: vec![
                SavedTab {
                    url: "https://a.test".to_string(),
                    title: "A".to_string(),
                },
                SavedTab {
                    url: "https://b.test".to_string(),
                    title: "B".to_string(),
                },
            ],
            active_index: Some(0),
        });
        conn.on_startup(None, true, &json!({ "targetInfos": [] }));
        let sent = sent_json(&mut out_rx);
        let creates = find_sent(&sent, "Target.createTarget");
        assert_eq!(creates.len(), 1);
        assert_eq!(creates[0]["params"]["url"], "https://a.test");
        let first_id = creates[0]["id"].as_u64().unwrap();

        conn.on_response(
            first_id,
            &json!({ "error": { "message": "boom" } }),
            &mut None,
        );
        let events = drain_events(&ev_rx);
        assert!(
            matches!(events.as_slice(), [Event::Error(msg)] if msg == "restore tab failed: boom"),
            "{events:?}"
        );
        let sent = sent_json(&mut out_rx);
        let creates = find_sent(&sent, "Target.createTarget");
        assert_eq!(creates.len(), 1);
        assert_eq!(creates[0]["params"]["url"], "https://b.test");
        let second_id = creates[0]["id"].as_u64().unwrap();
        assert!(conn.restoring);

        conn.on_response(
            second_id,
            &json!({ "result": { "targetId": "t_b" } }),
            &mut None,
        );
        let events = drain_events(&ev_rx);
        let (tabs, active) = events
            .iter()
            .find_map(|ev| match ev {
                Event::TabsRestored { tabs, active } => Some((tabs.clone(), active.clone())),
                _ => None,
            })
            .expect("TabsRestored after a partial failure");
        assert_eq!(
            tabs,
            vec![RestoredTab {
                id: "t_b".to_string(),
                url: "https://b.test".to_string(),
                title: "B".to_string(),
            }]
        );
        assert_eq!(
            active,
            Some("t_b".to_string()),
            "failed active slot falls back to the first restored tab"
        );
        assert!(!conn.restoring);
        assert!(conn.restore.is_none());

        let (mut conn, mut out_rx, ev_rx) = restore_conn(SavedTabs {
            tabs: vec![SavedTab {
                url: "https://a.test".to_string(),
                title: "A".to_string(),
            }],
            active_index: Some(0),
        });
        conn.on_startup(None, true, &json!({ "targetInfos": [] }));
        let sent = sent_json(&mut out_rx);
        let first_id = find_sent(&sent, "Target.createTarget")[0]["id"]
            .as_u64()
            .unwrap();
        conn.on_response(
            first_id,
            &json!({ "error": { "message": "boom" } }),
            &mut None,
        );
        let events = drain_events(&ev_rx);
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, Event::Error(msg) if msg == "restore tab failed: boom"))
        );
        assert!(events.iter().any(|ev| matches!(
            ev,
            Event::TabsRestored { tabs, active } if tabs.is_empty() && active.is_none()
        )));
        assert!(!conn.restoring);
    }

    #[test]
    fn empty_snapshot_falls_back_to_reconnect_discovery() {
        let tabs: HashMap<TabId, Tab> = HashMap::new();
        assert!(snapshot_tabs(&[], &tabs, None).is_none());

        let (mut conn, mut out_rx, ev_rx) = test_conn();
        assert!(!conn.restoring);
        conn.on_startup(
            None,
            true,
            &json!({ "targetInfos": [
                { "targetId": "fresh0", "type": "page", "url": "about:blank", "title": "" }
            ] }),
        );
        let sent = sent_json(&mut out_rx);
        assert!(
            find_sent(&sent, "Target.attachToTarget")
                .iter()
                .any(|m| m["params"]["targetId"] == "fresh0")
        );
        assert!(find_sent(&sent, "Target.createTarget").is_empty());
        let events = drain_events(&ev_rx);
        assert!(
            matches!(events.as_slice(), [Event::TargetCreated { id, .. }] if id == "fresh0"),
            "{events:?}"
        );
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, Event::TabsRestored { .. }))
        );
    }

    #[test]
    fn snapshot_follows_updates_destroy_and_missing_active() {
        let (mut conn, _out_rx, _ev_rx) = test_conn();
        for (id, url, title) in [
            ("t1", "https://a.test", "A"),
            ("t2", "https://b.test", "B"),
            ("t3", "https://c.test", "C"),
        ] {
            conn.on_target_created(&json!({
                "targetId": id, "type": "page", "url": url, "title": title
            }));
        }
        conn.on_target_updated(&json!({
            "targetId": "t3", "type": "page", "url": "https://c.test/new", "title": "C2"
        }));
        conn.on_target_destroyed("t2");
        conn.activate("t3");
        let saved =
            snapshot_tabs(&conn.order, &conn.tabs, conn.active.as_deref()).expect("snapshot");
        assert_eq!(
            saved.tabs,
            vec![
                SavedTab {
                    url: "https://a.test".to_string(),
                    title: "A".to_string(),
                },
                SavedTab {
                    url: "https://c.test/new".to_string(),
                    title: "C2".to_string(),
                },
            ]
        );
        assert_eq!(saved.active_index, Some(1));
        assert_eq!(conn.order, vec!["t1".to_string(), "t3".to_string()]);

        conn.activate("gone");
        let saved =
            snapshot_tabs(&conn.order, &conn.tabs, conn.active.as_deref()).expect("snapshot");
        assert_eq!(
            saved.active_index, None,
            "active id missing from the list falls back to the first tab"
        );
    }

    #[test]
    fn first_startup_creates_target_when_no_pages_exist() {
        let (mut conn, mut out_rx, _ev_rx) = test_conn();
        conn.on_startup(
            Some("https://start.test"),
            false,
            &json!({ "targetInfos": [] }),
        );
        let sent = drain(&mut out_rx);
        assert!(
            sent.iter()
                .any(|m| m.contains("Target.createTarget") && m.contains("https://start.test"))
        );
    }

    fn tab_with_session(url: &str, sid: &str) -> Tab {
        Tab {
            title: String::new(),
            url: url.to_string(),
            session: Some(sid.to_string()),
            casting: false,
            main_frame: None,
            restore_pending: false,
            nav_failed: false,
        }
    }

    #[test]
    fn navigate_error_text_emits_navigate_failed() {
        let (mut conn, mut out_rx, ev_rx) = test_conn();
        conn.tabs
            .insert("t1".to_string(), tab_with_session("about:blank", "s1"));
        conn.by_session.insert("s1".to_string(), "t1".to_string());
        conn.navigate("t1", "http://bad.invalid/".to_string());
        let sent = drain(&mut out_rx);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].contains("Page.navigate") && sent[0].contains("http://bad.invalid/"));
        conn.on_response(
            1,
            &json!({ "result": { "frameId": "f1", "errorText": "net::ERR_NAME_NOT_RESOLVED" } }),
            &mut None,
        );
        match ev_rx.try_recv() {
            Ok(Event::NavigateFailed { id, url, error }) => {
                assert_eq!(id, "t1");
                assert_eq!(url, "http://bad.invalid/");
                assert_eq!(error, "net::ERR_NAME_NOT_RESOLVED");
            }
            other => panic!("expected NavigateFailed, got {other:?}"),
        }

        conn.navigate("t1", "http://bad.invalid/2".to_string());
        drain(&mut out_rx);
        conn.on_response(
            2,
            &json!({ "error": { "message": "navigating frame was detached" } }),
            &mut None,
        );
        match ev_rx.try_recv() {
            Ok(Event::NavigateFailed { id, url, error }) => {
                assert_eq!(id, "t1");
                assert_eq!(url, "http://bad.invalid/2");
                assert_eq!(error, "navigating frame was detached");
            }
            other => panic!("expected NavigateFailed, got {other:?}"),
        }
    }

    #[test]
    fn navigate_success_emits_no_failure() {
        let (mut conn, mut out_rx, ev_rx) = test_conn();
        conn.tabs
            .insert("t1".to_string(), tab_with_session("about:blank", "s1"));
        conn.by_session.insert("s1".to_string(), "t1".to_string());
        conn.navigate("t1", "https://ok.test/".to_string());
        drain(&mut out_rx);
        conn.on_response(
            1,
            &json!({ "result": { "frameId": "f1", "loaderId": "l1" } }),
            &mut None,
        );
        assert!(matches!(
            ev_rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
    }

    #[test]
    fn loading_events_are_filtered_to_the_main_frame() {
        let (mut conn, _out_rx, ev_rx) = test_conn();
        conn.tabs
            .insert("t1".to_string(), tab_with_session("about:blank", "s1"));
        conn.by_session.insert("s1".to_string(), "t1".to_string());
        let (frame_tx, _frame_rx) = std::sync::mpsc::sync_channel(1);
        let (ack_tx, _ack_rx) = unbounded_channel();
        conn.on_page_event(
            "Page.frameNavigated",
            Some("s1"),
            &json!({ "frame": { "id": "F1", "url": "https://a.test/" } }),
            &frame_tx,
            &ack_tx,
        );
        assert!(ev_rx.try_recv().is_err());
        conn.on_page_event(
            "Page.frameStartedLoading",
            Some("s1"),
            &json!({ "frameId": "F1" }),
            &frame_tx,
            &ack_tx,
        );
        match ev_rx.try_recv() {
            Ok(Event::Loading { id, loading }) => {
                assert_eq!(id, "t1");
                assert!(loading);
            }
            other => panic!("expected Loading, got {other:?}"),
        }
        conn.on_page_event(
            "Page.frameStartedLoading",
            Some("s1"),
            &json!({ "frameId": "SUB" }),
            &frame_tx,
            &ack_tx,
        );
        conn.on_page_event(
            "Page.frameStoppedLoading",
            Some("s1"),
            &json!({ "frameId": "SUB" }),
            &frame_tx,
            &ack_tx,
        );
        assert!(ev_rx.try_recv().is_err(), "subframe events must be ignored");
        conn.on_page_event(
            "Page.frameStoppedLoading",
            Some("s1"),
            &json!({ "frameId": "F1" }),
            &frame_tx,
            &ack_tx,
        );
        match ev_rx.try_recv() {
            Ok(Event::Loading { id, loading }) => {
                assert_eq!(id, "t1");
                assert!(!loading);
            }
            other => panic!("expected Loading, got {other:?}"),
        }
    }

    #[test]
    fn loading_events_pass_before_the_first_frame_commit() {
        let (mut conn, _out_rx, ev_rx) = test_conn();
        conn.tabs.insert(
            "t1".to_string(),
            Tab {
                title: String::new(),
                url: "https://restored.test/".to_string(),
                session: Some("s1".to_string()),
                casting: false,
                main_frame: None,
                restore_pending: true,
                nav_failed: false,
            },
        );
        conn.by_session.insert("s1".to_string(), "t1".to_string());
        let (frame_tx, _frame_rx) = std::sync::mpsc::sync_channel(1);
        let (ack_tx, _ack_rx) = unbounded_channel();
        conn.on_page_event(
            "Page.frameStartedLoading",
            Some("s1"),
            &json!({ "frameId": "F1" }),
            &frame_tx,
            &ack_tx,
        );
        conn.on_page_event(
            "Page.frameStoppedLoading",
            Some("s1"),
            &json!({ "frameId": "F1" }),
            &frame_tx,
            &ack_tx,
        );
        match ev_rx.try_recv() {
            Ok(Event::Loading { id, loading }) => {
                assert_eq!(id, "t1");
                assert!(loading);
            }
            other => panic!("expected Loading true, got {other:?}"),
        }
        match ev_rx.try_recv() {
            Ok(Event::Loading { id, loading }) => {
                assert_eq!(id, "t1");
                assert!(!loading);
            }
            other => panic!("expected Loading false, got {other:?}"),
        }
    }

    #[test]
    fn dialog_opening_is_answered_on_the_opening_session() {
        let (mut conn, mut out_rx, ev_rx) = test_conn();
        conn.on_message(
            &json!({
                "method": "Page.javascriptDialogOpening",
                "sessionId": "s1",
                "params": { "type": "prompt", "message": "type something", "defaultPrompt": "default" }
            })
            .to_string(),
            &std::sync::mpsc::sync_channel(1).0,
            &unbounded_channel().0,
            &mut None,
        );
        match ev_rx.try_recv() {
            Ok(Event::DialogOpened {
                kind,
                message,
                default_prompt,
            }) => {
                assert_eq!(kind, "prompt");
                assert_eq!(message, "type something");
                assert_eq!(default_prompt, "default");
            }
            other => panic!("expected DialogOpened, got {other:?}"),
        }
        conn.on_cmd(Cmd::HandleDialog {
            accept: true,
            prompt_text: Some("typed answer".to_string()),
        });
        let sent = drain(&mut out_rx);
        let msg: Value = serde_json::from_str(&sent[0]).unwrap();
        assert_eq!(msg["method"], "Page.handleJavaScriptDialog");
        assert_eq!(msg["sessionId"], "s1");
        assert_eq!(msg["params"]["accept"], true);
        assert_eq!(msg["params"]["promptText"], "typed answer");

        conn.on_cmd(Cmd::HandleDialog {
            accept: false,
            prompt_text: None,
        });
        let sent = drain(&mut out_rx);
        let msg: Value = serde_json::from_str(&sent[0]).unwrap();
        assert_eq!(msg["params"]["accept"], false);
        assert!(msg["params"].get("promptText").is_none());

        conn.on_message(
            &json!({
                "method": "Page.javascriptDialogClosed",
                "sessionId": "s1",
                "params": { "result": false, "userInput": "" }
            })
            .to_string(),
            &std::sync::mpsc::sync_channel(1).0,
            &unbounded_channel().0,
            &mut None,
        );
        assert!(matches!(ev_rx.try_recv(), Ok(Event::DialogClosed)));
        assert!(conn.dialog_session.is_none());
        conn.on_cmd(Cmd::HandleDialog {
            accept: true,
            prompt_text: None,
        });
        assert!(
            drain(&mut out_rx).is_empty(),
            "no dialog, nothing to answer"
        );
    }

    #[test]
    fn restored_tab_ignores_placeholder_target_updates_until_navigated() {
        let (mut conn, mut out_rx, ev_rx) = test_conn();
        conn.tabs.insert(
            "t1".to_string(),
            Tab {
                title: String::new(),
                url: "https://saved.test/".to_string(),
                session: Some("s1".to_string()),
                casting: false,
                main_frame: None,
                restore_pending: true,
                nav_failed: false,
            },
        );
        conn.by_session.insert("s1".to_string(), "t1".to_string());
        conn.on_target_updated(&json!({
            "targetId": "t1", "type": "page", "url": "about:blank", "title": ""
        }));
        assert!(ev_rx.try_recv().is_err());
        assert_eq!(conn.tabs["t1"].url, "https://saved.test/");
        assert!(conn.tabs["t1"].restore_pending);

        conn.on_target_updated(&json!({
            "targetId": "t1", "type": "page", "url": "https://saved.test/", "title": "Saved"
        }));
        match ev_rx.try_recv() {
            Ok(Event::TargetUpdated { id, url, title }) => {
                assert_eq!(id, "t1");
                assert_eq!(url, "https://saved.test/");
                assert_eq!(title, "Saved");
            }
            other => panic!("expected TargetUpdated, got {other:?}"),
        }
        assert!(!conn.tabs["t1"].restore_pending);

        conn.tabs.get_mut("t1").unwrap().restore_pending = true;
        conn.on_cmd(Cmd::Navigate {
            tab: "t1".to_string(),
            url: "about:blank".to_string(),
        });
        assert!(!conn.tabs["t1"].restore_pending);
        drain(&mut out_rx);
        conn.on_target_updated(&json!({
            "targetId": "t1", "type": "page", "url": "about:blank", "title": ""
        }));
        match ev_rx.try_recv() {
            Ok(Event::TargetUpdated { url, .. }) => assert_eq!(url, "about:blank"),
            other => panic!("expected TargetUpdated, got {other:?}"),
        }
    }

    #[test]
    fn navigate_queued_before_attach_still_reports_failure() {
        let (mut conn, mut out_rx, ev_rx) = test_conn();
        conn.tabs.insert(
            "t1".to_string(),
            Tab {
                title: String::new(),
                url: "about:blank".to_string(),
                session: None,
                casting: false,
                main_frame: None,
                restore_pending: false,
                nav_failed: false,
            },
        );
        conn.on_cmd(Cmd::Navigate {
            tab: "t1".to_string(),
            url: "https://bad.invalid/".to_string(),
        });
        assert!(
            drain(&mut out_rx).is_empty(),
            "nothing to send before attach"
        );
        conn.on_attached("t1".to_string(), &json!({ "sessionId": "s1" }));
        let sent = drain(&mut out_rx);
        let nav = sent
            .iter()
            .find(|m| m.contains("Page.navigate"))
            .expect("queued navigate flushed on attach");
        let id = serde_json::from_str::<Value>(nav).unwrap()["id"]
            .as_u64()
            .unwrap();
        conn.on_response(
            id,
            &json!({ "result": { "frameId": "f1", "errorText": "net::ERR_NAME_NOT_RESOLVED" } }),
            &mut None,
        );
        match ev_rx.try_recv() {
            Ok(Event::NavigateFailed { id, url, error }) => {
                assert_eq!(id, "t1");
                assert_eq!(url, "https://bad.invalid/");
                assert_eq!(error, "net::ERR_NAME_NOT_RESOLVED");
            }
            other => panic!("expected NavigateFailed, got {other:?}"),
        }
        assert_eq!(conn.tabs["t1"].url, "https://bad.invalid/");
        assert!(conn.tabs["t1"].nav_failed);
    }

    #[test]
    fn failed_first_navigation_keeps_url_and_reload_retries_it() {
        let (mut conn, mut out_rx, ev_rx) = test_conn();
        let mut tab = tab_with_session("about:blank", "s1");
        tab.url = "about:blank".to_string();
        conn.tabs.insert("t1".to_string(), tab);
        conn.by_session.insert("s1".to_string(), "t1".to_string());
        conn.on_cmd(Cmd::Navigate {
            tab: "t1".to_string(),
            url: "https://bad.invalid/".to_string(),
        });
        drain(&mut out_rx);
        conn.on_response(
            1,
            &json!({ "result": { "frameId": "f1", "errorText": "net::ERR_NAME_NOT_RESOLVED" } }),
            &mut None,
        );
        match ev_rx.try_recv() {
            Ok(Event::NavigateFailed { url, .. }) => assert_eq!(url, "https://bad.invalid/"),
            other => panic!("expected NavigateFailed, got {other:?}"),
        }
        conn.on_target_updated(&json!({
            "targetId": "t1", "type": "page", "url": "about:blank", "title": ""
        }));
        assert!(ev_rx.try_recv().is_err());
        assert_eq!(conn.tabs["t1"].url, "https://bad.invalid/");
        assert!(conn.tabs["t1"].nav_failed);

        conn.on_cmd(Cmd::Reload {
            tab: "t1".to_string(),
        });
        let sent = drain(&mut out_rx);
        assert_eq!(sent.len(), 1);
        assert!(
            sent[0].contains("Page.navigate") && sent[0].contains("https://bad.invalid/"),
            "{sent:?}"
        );
        assert!(!conn.tabs["t1"].nav_failed);
    }

    fn pdf_temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "bloodline-pdf-test-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn pdf_stem_prefers_title_and_falls_back_to_url() {
        assert_eq!(pdf_stem("Example Domain", "https://example.com/"), "example-domain");
        assert_eq!(pdf_stem("  ???  ", "https://example.com/a b?q=1"), "https-example-com-a-b-q-1");
        assert_eq!(pdf_stem("", ""), "page");
        assert_eq!(pdf_stem("CON", ""), "page-con");
        assert_eq!(pdf_stem("COM1", ""), "page-com1");
        assert_eq!(pdf_stem("a/b:c*d?e", ""), "a-b-c-d-e");
        let long = pdf_stem(&"word ".repeat(40), "");
        assert!(long.chars().count() <= 80);
        assert!(!long.ends_with('-'));
        assert_eq!(pdf_file_name("example-domain", 1), "example-domain.pdf");
        assert_eq!(pdf_file_name("example-domain", 2), "example-domain-2.pdf");
    }

    #[test]
    fn pdf_base64_decodes_and_rejects_bad_data() {
        let encoded = base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.7 test");
        assert_eq!(decode_pdf_base64(&encoded).unwrap(), b"%PDF-1.7 test");
        assert!(decode_pdf_base64("not base64!!").is_err());
    }

    #[test]
    fn pdf_write_avoids_overwriting_existing_files() {
        let dir = pdf_temp_dir("collision");
        let first = write_pdf_file(&dir, "page", b"one").unwrap();
        let second = write_pdf_file(&dir, "page", b"two").unwrap();
        let third = write_pdf_file(&dir, "page", b"three").unwrap();
        assert_eq!(first, dir.join("page.pdf"));
        assert_eq!(second, dir.join("page-2.pdf"));
        assert_eq!(third, dir.join("page-3.pdf"));
        assert_eq!(fs::read(&first).unwrap(), b"one");
        assert_eq!(fs::read(&second).unwrap(), b"two");
        assert_eq!(fs::read(&third).unwrap(), b"three");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_translation_maps_drive_paths_for_wsl_and_back() {
        assert_eq!(
            windows_drive_to_wsl(r"C:\Users\me\My File.txt").as_deref(),
            Some("/mnt/c/Users/me/My File.txt")
        );
        assert_eq!(windows_drive_to_wsl("D:/work/foo").as_deref(), Some("/mnt/d/work/foo"));
        assert_eq!(windows_drive_to_wsl(r"C:\").as_deref(), Some("/mnt/c"));
        assert_eq!(windows_drive_to_wsl(r"\\server\share\x"), None);
        assert_eq!(
            shell_path_to_engine(r"C:\Users\me\a.txt", true),
            "/mnt/c/Users/me/a.txt"
        );
        assert_eq!(
            shell_path_to_engine(r"C:\Users\me\a.txt", false),
            r"C:\Users\me\a.txt"
        );
        assert_eq!(
            engine_path_to_shell("/mnt/c/Users/me/x.pdf"),
            Some(PathBuf::from(r"C:\Users\me\x.pdf"))
        );
        assert_eq!(engine_path_to_shell("/mnt/d"), Some(PathBuf::from(r"D:\")));
        assert_eq!(engine_path_to_shell("/home/me/x.pdf"), None);
        assert_eq!(engine_path_to_shell(r"C:\Downloads"), Some(PathBuf::from(r"C:\Downloads")));
        let mut wsl_dir = launch_cfg(None, false, false, 9333);
        wsl_dir.download_dir = "/mnt/c/Users/me/Downloads".to_string();
        assert!(engine_uses_unix_paths(&wsl_dir), "download dir starts with /");
        let mut wsl_cmd = launch_cfg(None, false, false, 9333);
        wsl_cmd.engine = Some(vec!["wsl.exe".to_string(), "--exec".to_string()]);
        assert!(engine_uses_unix_paths(&wsl_cmd), "engine runs through wsl");
        let mut windows = launch_cfg(None, false, false, 9333);
        windows.download_dir = r"C:\Users\me\Downloads".to_string();
        assert!(!engine_uses_unix_paths(&windows));
    }

    #[test]
    fn attach_enables_file_chooser_interception() {
        let (mut conn, mut out_rx, _ev_rx) = test_conn();
        conn.tabs.insert(
            "t1".to_string(),
            tab_with_session("", "s1"),
        );
        conn.on_attached("t1".to_string(), &json!({ "sessionId": "s1" }));
        let sent = sent_json(&mut out_rx);
        let intercept = find_sent(&sent, "Page.setInterceptFileChooserDialog");
        assert_eq!(intercept.len(), 1);
        assert_eq!(intercept[0]["params"]["enabled"], true);
        assert_eq!(intercept[0]["sessionId"], "s1");
    }

    #[test]
    fn set_file_input_files_translates_path_for_wsl_engine() {
        let (mut conn, mut out_rx, _ev_rx) = test_conn();
        conn.tabs.insert("t1".to_string(), tab_with_session("", "s1"));
        conn.unix_paths = true;
        conn.on_cmd(Cmd::SetFileInputFiles {
            tab: "t1".to_string(),
            backend_node_id: 6,
            paths: vec![r"C:\Users\me\upload.txt".to_string()],
        });
        let sent = sent_json(&mut out_rx);
        let call = find_sent(&sent, "DOM.setFileInputFiles");
        assert_eq!(call.len(), 1);
        assert_eq!(call[0]["params"]["backendNodeId"], 6);
        assert_eq!(call[0]["params"]["files"], json!(["/mnt/c/Users/me/upload.txt"]));
        assert_eq!(call[0]["sessionId"], "s1");

        conn.on_cmd(Cmd::SetFileInputFiles {
            tab: "t1".to_string(),
            backend_node_id: 6,
            paths: Vec::new(),
        });
        let sent = sent_json(&mut out_rx);
        let cancel = find_sent(&sent, "DOM.setFileInputFiles");
        assert_eq!(cancel.len(), 1);
        assert_eq!(cancel[0]["params"]["files"], json!([]));
    }

    #[test]
    fn print_pdf_writes_file_and_reports_saved_path() {
        let dir = pdf_temp_dir("saved");
        let (mut conn, mut out_rx, ev_rx) = test_conn();
        conn.download_dir_shell = Some(dir.clone());
        let mut tab = tab_with_session("https://example.com/", "s1");
        tab.title = "Example Domain".to_string();
        conn.tabs.insert("t1".to_string(), tab);
        conn.on_cmd(Cmd::PrintPdf {
            tab: "t1".to_string(),
        });
        let sent = sent_json(&mut out_rx);
        let call = find_sent(&sent, "Page.printToPDF");
        assert_eq!(call.len(), 1);
        let id = call[0]["id"].as_u64().unwrap();
        assert_eq!(call[0]["sessionId"], "s1");
        let bytes = b"%PDF-1.7 test";
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        conn.on_response(id, &json!({ "result": { "data": encoded } }), &mut None);
        let expected = dir.join("example-domain.pdf");
        assert_eq!(fs::read(&expected).unwrap(), bytes);
        match ev_rx.try_recv() {
            Ok(Event::PdfSaved { path }) => assert_eq!(PathBuf::from(path), expected),
            other => panic!("expected PdfSaved, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn print_pdf_error_reports_failure() {
        let (mut conn, mut out_rx, ev_rx) = test_conn();
        conn.tabs.insert("t1".to_string(), tab_with_session("https://example.com/", "s1"));
        conn.on_cmd(Cmd::PrintPdf {
            tab: "t1".to_string(),
        });
        let sent = sent_json(&mut out_rx);
        let id = find_sent(&sent, "Page.printToPDF")[0]["id"].as_u64().unwrap();
        conn.on_response(id, &json!({ "error": { "message": "not supported" } }), &mut None);
        match ev_rx.try_recv() {
            Ok(Event::Error(msg)) => assert!(msg.contains("not supported"), "{msg}"),
            other => panic!("expected Error, got {other:?}"),
        }
    }

    #[test]
    fn clear_browsing_data_clears_cookies_and_known_origins() {
        let (mut conn, mut out_rx, ev_rx) = test_conn();
        conn.tabs
            .insert("t1".to_string(), tab_with_session("https://a.test/", "s1"));
        conn.by_session.insert("s1".to_string(), "t1".to_string());
        conn.on_cmd(Cmd::ClearBrowsingData {
            origins: vec!["https://a.test".to_string(), "https://b.test".to_string()],
        });
        let sent = sent_json(&mut out_rx);
        let cookie = find_sent(&sent, "Network.clearBrowserCookies");
        assert_eq!(cookie.len(), 1);
        assert!(cookie[0].get("sessionId").is_none());
        let site = find_sent(&sent, "Storage.clearDataForOrigin");
        assert_eq!(site.len(), 2);
        for (msg, origin) in site.iter().zip(["https://a.test", "https://b.test"]) {
            assert_eq!(msg["params"]["origin"], origin);
            assert_eq!(msg["params"]["storageTypes"], "all");
            assert_eq!(msg["sessionId"], "s1");
        }
        let cache = find_sent(&sent, "Network.clearBrowserCache");
        assert_eq!(cache.len(), 1);
        assert_eq!(cache[0]["sessionId"], "s1");
        let ids: Vec<u64> = cookie
            .iter()
            .chain(site.iter())
            .chain(cache.iter())
            .map(|m| m["id"].as_u64().unwrap())
            .collect();
        for id in ids {
            conn.on_response(id, &json!({ "result": {} }), &mut None);
        }
        match ev_rx.try_recv() {
            Ok(Event::BrowsingDataCleared {
                origins,
                cache,
                error,
            }) => {
                assert_eq!(origins, 2);
                assert!(cache);
                assert_eq!(error, None);
            }
            other => panic!("expected BrowsingDataCleared, got {other:?}"),
        }
    }

    #[test]
    fn clear_browsing_data_reports_engine_error() {
        let (mut conn, mut out_rx, ev_rx) = test_conn();
        conn.on_cmd(Cmd::ClearBrowsingData { origins: vec![] });
        let sent = sent_json(&mut out_rx);
        assert_eq!(sent.len(), 1);
        let id = sent[0]["id"].as_u64().unwrap();
        conn.on_response(
            id,
            &json!({ "error": { "message": "'Network.clearBrowserCookies' wasn't found" } }),
            &mut None,
        );
        match ev_rx.try_recv() {
            Ok(Event::BrowsingDataCleared {
                origins,
                cache,
                error,
            }) => {
                assert_eq!(origins, 0);
                assert!(!cache);
                let error = error.expect("error is reported");
                assert!(error.contains("Network.clearBrowserCookies"), "{error}");
            }
            other => panic!("expected BrowsingDataCleared, got {other:?}"),
        }
    }

    #[test]
    fn clear_browsing_data_reports_missing_page_for_site_data() {
        let (mut conn, mut out_rx, ev_rx) = test_conn();
        conn.on_cmd(Cmd::ClearBrowsingData {
            origins: vec!["https://a.test".to_string()],
        });
        let sent = sent_json(&mut out_rx);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["method"], "Network.clearBrowserCookies");
        let id = sent[0]["id"].as_u64().unwrap();
        conn.on_response(id, &json!({ "result": {} }), &mut None);
        match ev_rx.try_recv() {
            Ok(Event::BrowsingDataCleared {
                origins,
                cache,
                error,
            }) => {
                assert_eq!(origins, 0);
                assert!(!cache);
                let error = error.expect("missing page is reported");
                assert!(error.contains("open page"), "{error}");
            }
            other => panic!("expected BrowsingDataCleared, got {other:?}"),
        }
    }

    #[test]
    fn clear_browsing_data_clears_cache_without_origins() {
        let (mut conn, mut out_rx, ev_rx) = test_conn();
        conn.tabs
            .insert("t1".to_string(), tab_with_session("https://a.test/", "s1"));
        conn.on_cmd(Cmd::ClearBrowsingData { origins: vec![] });
        let sent = sent_json(&mut out_rx);
        let cookie = find_sent(&sent, "Network.clearBrowserCookies");
        let cache = find_sent(&sent, "Network.clearBrowserCache");
        assert_eq!(cookie.len(), 1);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache[0]["sessionId"], "s1");
        let ids: Vec<u64> = cookie
            .iter()
            .chain(cache.iter())
            .map(|m| m["id"].as_u64().unwrap())
            .collect();
        for id in ids {
            conn.on_response(id, &json!({ "result": {} }), &mut None);
        }
        match ev_rx.try_recv() {
            Ok(Event::BrowsingDataCleared {
                origins,
                cache,
                error,
            }) => {
                assert_eq!(origins, 0);
                assert!(cache);
                assert_eq!(error, None);
            }
            other => panic!("expected BrowsingDataCleared, got {other:?}"),
        }
    }
}
