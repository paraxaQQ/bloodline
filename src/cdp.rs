use std::collections::HashMap;
use std::process::Child;
use std::sync::mpsc::{Sender as EventSender, SyncSender, TrySendError};
use std::thread;
use std::time::Duration;

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio_tungstenite::tungstenite::Message;

use crate::engine::{self, LaunchConfig};

pub type TabId = String;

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
}

enum Pending {
    None,
    Attach(TabId),
    History { tab: TabId, go: i32 },
    Startup { url: Option<String> },
    Eval { tag: u64 },
}

struct Conn {
    out: UnboundedSender<String>,
    events: EventSender<Event>,
    next_id: u64,
    tabs: HashMap<TabId, Tab>,
    active: Option<TabId>,
    by_session: HashMap<String, TabId>,
    queued: HashMap<TabId, Vec<(&'static str, Value)>>,
    viewport: Option<(u32, u32, f32)>,
    pending: HashMap<u64, Pending>,
    methods: HashMap<u64, &'static str>,
}

pub async fn run(cfg: LaunchConfig, mut cmds: UnboundedReceiver<Cmd>, events: EventSender<Event>) {
    let _ = events.send(Event::Status("connecting".to_string()));
    let mut child: Option<Child> = None;
    let ws_url = match resolve(&cfg, &mut child).await {
        Ok(url) => url,
        Err(e) => {
            let _ = events.send(Event::Status(format!("offline: {e}")));
            while cmds.recv().await.is_some() {}
            return;
        }
    };
    let (ws, _) = match tokio_tungstenite::connect_async(ws_url.as_str()).await {
        Ok(pair) => pair,
        Err(e) => {
            let _ = events.send(Event::Status(format!(
                "offline: websocket handshake failed: {e}"
            )));
            stop_child(&mut child);
            while cmds.recv().await.is_some() {}
            return;
        }
    };
    let (mut sink, mut stream) = ws.split();
    let (out_tx, mut out_rx) = unbounded_channel::<String>();
    tokio::spawn(async move {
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
    if let Err(e) = decoder {
        let _ = events.send(Event::Status(format!(
            "offline: cannot start decoder thread: {e}"
        )));
        stop_child(&mut child);
        return;
    }

    let mut conn = Conn {
        out: out_tx,
        events: events.clone(),
        next_id: 1,
        tabs: HashMap::new(),
        active: None,
        by_session: HashMap::new(),
        queued: HashMap::new(),
        viewport: None,
        pending: HashMap::new(),
        methods: HashMap::new(),
    };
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
        },
    );

    loop {
        tokio::select! {
            cmd = cmds.recv() => match cmd {
                Some(Cmd::CloseBrowser) | None => {
                    conn.request("Browser.close", json!({}), None, Pending::None);
                    tokio::time::sleep(Duration::from_millis(150)).await;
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
                Some(Ok(Message::Text(text))) => conn.on_message(text.as_str(), &frame_tx, &ack_tx),
                Some(Ok(Message::Close(_))) | None => {
                    let _ = events.send(Event::Status("offline: engine closed the connection".to_string()));
                    break;
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => {
                    let _ = events.send(Event::Status(format!("offline: websocket error: {e}")));
                    break;
                }
            }
        }
    }
    drop(conn);
    stop_child(&mut child);
}

async fn resolve(cfg: &LaunchConfig, child: &mut Option<Child>) -> Result<String, String> {
    if let Some(connect) = &cfg.connect {
        if connect.starts_with("ws://") || connect.starts_with("wss://") {
            return Ok(connect.clone());
        }
        let (host, port) = match connect.rsplit_once(':') {
            Some((h, p)) => (
                h.to_string(),
                p.parse::<u16>()
                    .map_err(|_| format!("bad --connect address '{connect}'"))?,
            ),
            None => (connect.clone(), cfg.port),
        };
        return tokio::task::spawn_blocking(move || {
            engine::wait_for_ws(&host, port, Duration::from_secs(5))
        })
        .await
        .map_err(|e| format!("discovery task: {e}"))?;
    }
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
    *child = Some(engine::start_engine(&command)?);
    let port = cfg.port;
    tokio::task::spawn_blocking(move || {
        engine::wait_for_ws("127.0.0.1", port, Duration::from_secs(20))
    })
    .await
    .map_err(|e| format!("discovery task: {e}"))?
}

fn stop_child(child: &mut Option<Child>) {
    if let Some(mut c) = child.take() {
        let _ = c.kill();
        let _ = c.wait();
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
                self.page_call(&tab, "Page.navigate", json!({ "url": url }))
            }
            Cmd::Back { tab } => self.request_history(&tab, -1),
            Cmd::Forward { tab } => self.request_history(&tab, 1),
            Cmd::Reload { tab } => {
                self.page_call(&tab, "Page.reload", json!({ "ignoreCache": false }))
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

    fn activate(&mut self, tab: &str) {
        if !self.tabs.contains_key(tab) {
            return;
        }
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
    ) {
        let Ok(v) = serde_json::from_str::<Value>(text) else {
            let _ = self.events.send(Event::Error(
                "engine sent a message that is not JSON".to_string(),
            ));
            return;
        };
        if let Some(id) = v.get("id").and_then(Value::as_u64) {
            self.on_response(id, &v);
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
            "Page.screencastFrame" | "Page.frameNavigated" | "Page.navigatedWithinDocument" => {
                self.on_page_event(method, sid, &params, frame_tx, ack_tx);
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

    fn on_response(&mut self, id: u64, v: &Value) {
        let method = self.methods.remove(&id).unwrap_or("?");
        if let Some(err) = v.get("error") {
            let msg = err["message"].as_str().unwrap_or("unknown error");
            match self.pending.remove(&id) {
                Some(Pending::Attach(tab)) => {
                    let _ = self
                        .events
                        .send(Event::Error(format!("{method} failed: {msg}")));
                    self.request(
                        "Target.closeTarget",
                        json!({ "targetId": tab }),
                        None,
                        Pending::None,
                    );
                }
                Some(Pending::Eval { tag }) => {
                    let _ = self.events.send(Event::Eval {
                        tag,
                        value: Value::Null,
                        error: Some(format!("{method} failed: {msg}")),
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
            Some(Pending::Startup { url }) => self.on_startup(url.as_deref(), &result),
            Some(Pending::Eval { tag }) => self.on_eval(tag, &result),
            _ => {
                if method == "Browser.getVersion" {
                    let rev = result["revision"].as_str().unwrap_or("unknown");
                    let _ = self.events.send(Event::Status(format!("connected: {rev}")));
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

    fn on_startup(&mut self, url: Option<&str>, result: &Value) {
        let existing = result["targetInfos"]
            .as_array()
            .and_then(|all| all.iter().find(|info| info["type"] == "page"));
        match existing {
            Some(info) => {
                let id = info["targetId"].as_str().unwrap_or("");
                let current = info["url"].as_str().unwrap_or("");
                if let Some(url) = url {
                    if url != "about:blank" && !id.is_empty() && current != url {
                        self.page_call(id, "Page.navigate", json!({ "url": url }));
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
    }

    fn on_target_created(&mut self, info: &Value) {
        let Some(id) = info["targetId"].as_str() else {
            return;
        };
        if info["type"].as_str() != Some("page") {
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
        self.tabs.insert(
            id.clone(),
            Tab {
                title: title.clone(),
                url: url.clone(),
                session: None,
                casting: false,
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
        let Some(t) = self.tabs.get_mut(id) else {
            return;
        };
        t.url = url.clone();
        t.title = title.clone();
        let _ = self.events.send(Event::TargetUpdated {
            id: id.to_string(),
            url,
            title,
        });
    }

    fn on_target_destroyed(&mut self, id: &str) {
        self.tabs.remove(id);
        self.by_session.retain(|_, tab| tab != id);
        self.queued.remove(id);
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
            self.request(method, params, Some(&sid), Pending::None);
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
                    self.request_history(&tab, 0);
                }
            }
            "Page.navigatedWithinDocument" => self.request_history(&tab, 0),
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
