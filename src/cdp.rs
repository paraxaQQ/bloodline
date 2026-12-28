use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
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
}

impl Restore {
    fn new(saved: SavedTabs) -> Self {
        let slots = vec![None; saved.tabs.len()];
        Restore { saved, slots }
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
                        self.request(
                            "Runtime.evaluate",
                            json!({ "expression": script, "returnByValue": true }),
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
            Cmd::CloseBrowser => {}
        }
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
                    let _ = self
                        .events
                        .send(Event::Error(format!("{method} failed: {msg}")));
                    if self.restoring {
                        self.abort_restore(format!("cannot attach restored tab: {msg}"));
                    } else {
                        self.request(
                            "Target.closeTarget",
                            json!({ "targetId": tab }),
                            None,
                            Pending::None,
                        );
                    }
                }
                Some(Pending::RestoreCreate { .. }) => {
                    self.abort_restore(format!("cannot create restored tab: {msg}"));
                }
                Some(Pending::Eval { tag }) => {
                    let _ = self.events.send(Event::Eval {
                        tag,
                        value: Value::Null,
                        error: Some(format!("{method} failed: {msg}")),
                    });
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
            Some(Pending::RestoreCreate { index }) => {
                if let Some(id) = result["targetId"].as_str() {
                    self.begin_restore_target(index, id);
                } else {
                    self.abort_restore("createTarget returned no targetId".to_string());
                }
            }
            Some(Pending::Startup { url, reconnect }) => {
                self.on_startup(url.as_deref(), reconnect, &result)
            }
            Some(Pending::Eval { tag }) => self.on_eval(tag, &result),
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
                    .filter(|info| info["type"] == "page")
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if reconnect {
            if let Some(saved) = self.restore.as_ref().map(|r| r.saved.clone()) {
                eprintln!("bloodline: restoring {} tabs", saved.tabs.len());
                let start = match pages.first().and_then(|info| info["targetId"].as_str()) {
                    Some(id) => {
                        self.begin_restore_target(0, id);
                        1
                    }
                    None => 0,
                };
                for index in start..saved.tabs.len() {
                    self.request(
                        "Target.createTarget",
                        json!({ "url": "about:blank" }),
                        None,
                        Pending::RestoreCreate { index },
                    );
                }
                return;
            }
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

    fn begin_restore_target(&mut self, index: usize, id: &str) {
        let Some(saved) = self
            .restore
            .as_ref()
            .and_then(|r| r.saved.tabs.get(index))
            .cloned()
        else {
            return;
        };
        let url = if saved.url.is_empty() {
            "about:blank".to_string()
        } else {
            saved.url.clone()
        };
        let id = id.to_string();
        if let Some(restore) = self.restore.as_mut() {
            restore.slots[index] = Some(RestoredTab {
                id: id.clone(),
                url: url.clone(),
                title: saved.title.clone(),
            });
        }
        self.hidden.insert(id.clone());
        self.tabs.insert(
            id.clone(),
            Tab {
                title: saved.title,
                url: url.clone(),
                session: None,
                casting: false,
                main_frame: None,
                restore_pending: url != "about:blank",
                nav_failed: false,
            },
        );
        self.request(
            "Target.attachToTarget",
            json!({ "targetId": id, "flatten": true }),
            None,
            Pending::Attach(id.clone()),
        );
        if url != "about:blank" {
            self.navigate(&id, url);
        }
    }

    fn maybe_finish_restore(&mut self) {
        let ready = self
            .restore
            .as_ref()
            .is_some_and(|r| r.slots.iter().all(Option::is_some))
            && self.hidden.is_empty();
        if !ready {
            return;
        }
        let Some(restore) = self.restore.take() else {
            return;
        };
        let mut tabs = Vec::new();
        let mut active = None;
        for (index, slot) in restore.slots.into_iter().enumerate() {
            let Some(slot) = slot else {
                continue;
            };
            let (url, title) = self
                .tabs
                .get(&slot.id)
                .map(|t| (t.url.clone(), t.title.clone()))
                .unwrap_or((slot.url, slot.title));
            if restore.saved.active_index == Some(index) {
                active = Some(slot.id.clone());
            }
            tabs.push(RestoredTab {
                id: slot.id,
                url,
                title,
            });
        }
        self.order = tabs.iter().map(|t| t.id.clone()).collect();
        self.active = active.clone();
        self.restoring = false;
        self.hidden.clear();
        eprintln!("bloodline: restored {} tabs", tabs.len());
        let _ = self.events.send(Event::TabsRestored { tabs, active });
    }

    fn abort_restore(&mut self, reason: String) {
        eprintln!("bloodline: restore failed: {reason}");
        let _ = self.events.send(Event::Error(reason));
        self.restoring = false;
        self.restore = None;
        self.hidden.clear();
    }

    fn on_target_created(&mut self, info: &Value) {
        let Some(id) = info["targetId"].as_str() else {
            return;
        };
        if info["type"].as_str() != Some("page") {
            return;
        }
        if self.restoring {
            return;
        }
        let url = info["url"].as_str().unwrap_or("").to_string();
        let title = info["title"].as_str().unwrap_or("").to_string();
        let opener = info
            .get("openerId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(t) = self.tabs.get_mut(id) {
            t.url = url.clone();
            t.title = title.clone();
            let _ = self.events.send(Event::TargetUpdated {
                id: id.to_string(),
                url,
                title,
            });
            return;
        }
        let id = id.to_string();
        self.order.push(id.clone());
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
        let _ = self.events.send(Event::TargetCreated {
            id: id.clone(),
            url,
            title,
            opener,
        });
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
        if self.restoring && self.hidden.contains(id) {
            return;
        }
        let _ = self.events.send(Event::TargetUpdated {
            id: id.to_string(),
            url,
            title,
        });
    }

    fn on_target_destroyed(&mut self, id: &str) {
        if self.restoring && self.hidden.remove(id) {
            self.abort_restore("a tab closed before it finished restoring".to_string());
            return;
        }
        self.tabs.remove(id);
        self.by_session.retain(|_, tab| tab != id);
        self.queued.remove(id);
        self.order.retain(|t| t != id);
        if self.active.as_deref() == Some(id) {
            self.active = None;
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
            self.hidden.remove(&tab);
            self.maybe_finish_restore();
            return;
        }
        if self.active.as_deref() == Some(tab.as_str()) {
            self.start_cast(&tab, &sid);
        }
        self.request_history(&tab, 0);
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
    fn reconnect_restores_saved_tabs_in_order_and_announces_once() {
        let (mut conn, mut out_rx, ev_rx) = test_conn();
        conn.restoring = true;
        conn.restore = Some(Restore::new(SavedTabs {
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
                    title: "".to_string(),
                },
            ],
            active_index: Some(1),
        }));
        conn.on_startup(
            None,
            true,
            &json!({ "targetInfos": [
                { "targetId": "f1", "type": "page", "url": "about:blank", "title": "" }
            ] }),
        );
        let sent = drain(&mut out_rx);
        assert!(
            sent.iter()
                .any(|m| m.contains("Target.attachToTarget") && m.contains("f1"))
        );
        assert_eq!(
            sent.iter()
                .filter(|m| m.contains("Target.createTarget"))
                .count(),
            2
        );
        assert!(!sent.iter().any(|m| m.contains("Page.navigate")));

        conn.on_target_created(&json!({
            "targetId": "n2", "type": "page", "url": "about:blank", "title": ""
        }));
        conn.on_target_created(&json!({
            "targetId": "n3", "type": "page", "url": "about:blank", "title": ""
        }));
        assert!(drain(&mut out_rx).is_empty());
        assert!(matches!(
            ev_rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));

        conn.on_response(2, &json!({ "result": { "targetId": "n2" } }), &mut None);
        conn.on_response(3, &json!({ "result": { "targetId": "n3" } }), &mut None);
        conn.on_response(1, &json!({ "result": { "sessionId": "s1" } }), &mut None);
        conn.on_response(4, &json!({ "result": { "sessionId": "s2" } }), &mut None);
        assert!(matches!(
            ev_rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        conn.on_response(5, &json!({ "result": { "sessionId": "s3" } }), &mut None);

        match ev_rx.try_recv() {
            Ok(Event::TabsRestored { tabs, active }) => {
                let ids: Vec<&str> = tabs.iter().map(|t| t.id.as_str()).collect();
                assert_eq!(ids, vec!["f1", "n2", "n3"]);
                assert_eq!(active.as_deref(), Some("n2"));
            }
            other => panic!("expected TabsRestored, got {other:?}"),
        }
        assert!(!conn.restoring);
        assert!(conn.restore.is_none());
        assert_eq!(conn.order, vec!["f1", "n2", "n3"]);
        assert_eq!(conn.active.as_deref(), Some("n2"));
        assert_eq!(conn.tabs.len(), 3);

        let sent = drain(&mut out_rx);
        let joined = sent.join("\n");
        assert!(joined.contains("Page.navigate") && joined.contains("https://a.test"));
        assert!(joined.contains("Page.navigate") && joined.contains("https://b.test"));
        assert!(
            sent.iter()
                .any(|m| m.contains("Page.enable") && m.contains("s2"))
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
}
