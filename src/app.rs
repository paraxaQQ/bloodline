use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Color32, ColorImage, Event, Key, Modifiers, PointerButton, Pos2, Rect, TextureHandle,
    TextureOptions, ViewportCommand, pos2,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

use crate::cdp::{Cmd, Event as CdpEvent, TabId};
use crate::nav::normalize_input;
use crate::store::{SessionState, SessionTab, Store};

const LINE_PX: f32 = 53.0;
const TAB_LABEL_CHARS: usize = 22;
const ZOOM_STEPS: [f32; 13] = [
    0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0,
];
const COPY_SELECTION_SCRIPT: &str = "String(window.getSelection())";
const FIND_CLEAR_SCRIPT: &str = "(() => { window.__blf = null; const s = window.getSelection(); if (s) s.removeAllRanges(); return ''; })()";

struct DownloadItem {
    guid: String,
    filename: String,
    received: u64,
    total: u64,
    state: String,
    path: Option<String>,
}

struct FindState {
    open: bool,
    query: String,
    status: String,
    tag: Option<u64>,
}

struct Tab {
    id: TabId,
    title: String,
    url: String,
    tex: Option<TextureHandle>,
    css_w: f32,
    css_h: f32,
    zoom: f32,
    hist_index: i64,
    hist_len: i64,
    loading: bool,
    load_error: Option<String>,
}

struct DialogState {
    kind: String,
    message: String,
    input: String,
    focus_init: bool,
}

struct ClosedTab {
    url: String,
    zoom: f32,
}

pub struct App {
    tx: UnboundedSender<Cmd>,
    rx: Receiver<CdpEvent>,
    tabs: Vec<Tab>,
    active: Option<TabId>,
    status: String,
    connected: bool,
    requested_initial: bool,
    initial_url: Option<String>,
    restoring: bool,
    restore_deadline: Option<Instant>,
    omnibox: String,
    last_error: Option<String>,
    page_id: egui::Id,
    omnibox_id: egui::Id,
    find_id: egui::Id,
    pending_activate: bool,
    pending_focus_omnibox: bool,
    last_viewport: Option<(u32, u32, f32)>,
    buttons: u8,
    last_click: Option<(Instant, Pos2, u32)>,
    window_title: String,
    store: Store,
    show_side_panel: bool,
    downloads: Vec<DownloadItem>,
    find: FindState,
    next_eval_tag: u64,
    copy_tag: Option<u64>,
    dialog: Option<DialogState>,
    closed: Vec<ClosedTab>,
    reopen_zoom: Option<f32>,
    restore_zooms: Vec<f32>,
    restore_active: Option<usize>,
    restore_remaining: usize,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        tx: UnboundedSender<Cmd>,
        rx: Receiver<CdpEvent>,
        initial_url: Option<String>,
        data_dir: std::path::PathBuf,
    ) -> Self {
        cc.egui_ctx.set_visuals(egui::Visuals::light());
        Self {
            tx,
            rx,
            tabs: Vec::new(),
            active: None,
            status: "connecting".to_string(),
            connected: false,
            requested_initial: false,
            initial_url,
            restoring: false,
            restore_deadline: None,
            omnibox: String::new(),
            last_error: None,
            page_id: egui::Id::unique("bloodline-page"),
            omnibox_id: egui::Id::unique("bloodline-omnibox"),
            find_id: egui::Id::unique("bloodline-find"),
            pending_activate: false,
            pending_focus_omnibox: false,
            last_viewport: None,
            buttons: 0,
            last_click: None,
            window_title: String::new(),
            store: Store::open(data_dir),
            show_side_panel: false,
            downloads: Vec::new(),
            find: FindState {
                open: false,
                query: String::new(),
                status: String::new(),
                tag: None,
            },
            next_eval_tag: 1,
            copy_tag: None,
            dialog: None,
            closed: Vec::new(),
            reopen_zoom: None,
            restore_zooms: Vec::new(),
            restore_active: None,
            restore_remaining: 0,
        }
    }

    fn run_find(&mut self, direction: i32) {
        if !self.find.open {
            return;
        }
        let Some(tab) = self.active.clone() else {
            return;
        };
        let query = self.find.query.clone();
        if query.is_empty() {
            self.find.status.clear();
            return;
        }
        let tag = self.next_eval_tag;
        self.next_eval_tag += 1;
        self.find.tag = Some(tag);
        let script = find_script(&query, direction);
        self.send(Cmd::Eval { tab, tag, script });
    }

    fn close_find(&mut self, ctx: &egui::Context) {
        self.find.open = false;
        self.find.tag = None;
        self.find.status.clear();
        if let Some(tab) = self.active.clone() {
            let tag = self.next_eval_tag;
            self.next_eval_tag += 1;
            self.send(Cmd::Eval {
                tab,
                tag,
                script: FIND_CLEAR_SCRIPT.to_string(),
            });
        }
        ctx.memory_mut(|m| m.request_focus(self.page_id));
    }

    fn send(&self, cmd: Cmd) {
        if self.tx.send(cmd).is_err() {
            eprintln!("bloodline: engine connection is gone, dropping command");
        }
    }

    fn active_tab(&self) -> Option<&Tab> {
        let id = self.active.as_deref()?;
        self.tabs.iter().find(|t| t.id == id)
    }

    fn activate_tab(&mut self, ctx: &egui::Context, id: &str, focus_page: bool) {
        self.active = Some(id.to_string());
        self.last_viewport = None;
        self.buttons = 0;
        if let Some(t) = self.tabs.iter().find(|t| t.id == id) {
            self.omnibox = t.url.clone();
        }
        self.send(Cmd::Activate {
            tab: id.to_string(),
        });
        if focus_page {
            ctx.memory_mut(|m| m.request_focus(self.page_id));
        } else {
            ctx.memory_mut(|m| m.request_focus(self.omnibox_id));
        }
    }

    fn new_tab(&mut self, ctx: &egui::Context, url: String, focus_omnibox: bool) {
        if !self.connected {
            return;
        }
        self.pending_activate = true;
        self.pending_focus_omnibox = focus_omnibox;
        self.send(Cmd::NewTab { url });
        if focus_omnibox {
            ctx.memory_mut(|m| m.request_focus(self.omnibox_id));
        }
    }

    fn close_tab(&mut self, id: &str) {
        if let Some(t) = self.tabs.iter().find(|t| t.id == id)
            && is_http_url(&t.url)
        {
            self.closed.push(ClosedTab {
                url: t.url.clone(),
                zoom: t.zoom,
            });
            if self.closed.len() > 20 {
                self.closed.remove(0);
            }
        }
        self.send(Cmd::CloseTab {
            tab: id.to_string(),
        });
    }

    fn reopen_closed_tab(&mut self, ctx: &egui::Context) {
        if !self.connected {
            return;
        }
        if let Some(closed) = self.closed.pop() {
            self.reopen_zoom = Some(closed.zoom);
            self.new_tab(ctx, closed.url, false);
        }
    }

    fn maybe_finish_initial_restore(&mut self, ctx: &egui::Context, force: bool) {
        if !self.restoring || (!force && self.restore_remaining > 0) {
            return;
        }
        self.restoring = false;
        self.restore_deadline = None;
        self.restore_remaining = 0;
        let active = self.restore_active.take();
        if let Some(i) = active
            && i > 0
            && let Some(id) = self.tabs.get(i).map(|t| t.id.clone())
        {
            self.activate_tab(ctx, &id, true);
        }
    }

    fn navigate_input(&mut self, ctx: &egui::Context, input: &str) {
        if !self.connected {
            return;
        }
        let url = normalize_input(input);
        self.omnibox = url.clone();
        match self.active.clone() {
            Some(tab) => {
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab) {
                    t.load_error = None;
                }
                self.send(Cmd::Navigate { tab, url });
                ctx.memory_mut(|m| m.request_focus(self.page_id));
            }
            None => self.new_tab(ctx, url, false),
        }
    }

    fn cycle_tab(&mut self, ctx: &egui::Context) {
        if self.tabs.len() < 2 {
            return;
        }
        let Some(active) = self.active.as_deref() else {
            return;
        };
        let Some(pos) = self.tabs.iter().position(|t| t.id == active) else {
            return;
        };
        let next = self.tabs[(pos + 1) % self.tabs.len()].id.clone();
        self.activate_tab(ctx, &next, true);
    }

    fn reload_active(&mut self) {
        if let Some(tab) = self.active.clone() {
            if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab) {
                t.load_error = None;
            }
            self.send(Cmd::Reload { tab });
        }
    }

    fn stop_active(&mut self) {
        if let Some(tab) = self.active.clone() {
            if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab) {
                t.loading = false;
            }
            self.send(Cmd::StopLoading { tab });
        }
    }

    fn zoom_active(&mut self, direction: i32) {
        let Some(id) = self.active.clone() else {
            return;
        };
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
            t.zoom = zoom_step(t.zoom, direction);
            self.last_viewport = None;
        }
    }

    fn reset_zoom_active(&mut self) {
        let Some(id) = self.active.clone() else {
            return;
        };
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
            t.zoom = 1.0;
            self.last_viewport = None;
        }
    }

    fn toggle_bookmark_active(&mut self) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        if !is_http_url(&tab.url) {
            return;
        }
        let url = tab.url.clone();
        let title = tab.title.clone();
        self.store.toggle_bookmark(&url, &title);
        self.store.flush();
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if self.dialog.is_some() {
            return;
        }
        let find_open = self.find.open;
        let (
            ctrl_l,
            ctrl_shift_t,
            ctrl_t,
            ctrl_w,
            ctrl_r,
            ctrl_h,
            ctrl_f,
            f5,
            alt_left,
            alt_right,
            ctrl_tab,
            esc_find,
            ctrl_equals,
            ctrl_plus,
            ctrl_minus,
            ctrl_zero,
            ctrl_d,
        ) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::CTRL, Key::L),
                i.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::T),
                i.consume_key(Modifiers::CTRL, Key::T),
                i.consume_key(Modifiers::CTRL, Key::W),
                i.consume_key(Modifiers::CTRL, Key::R),
                i.consume_key(Modifiers::CTRL, Key::H),
                i.consume_key(Modifiers::CTRL, Key::F),
                i.consume_key(Modifiers::NONE, Key::F5),
                i.consume_key(Modifiers::ALT, Key::ArrowLeft),
                i.consume_key(Modifiers::ALT, Key::ArrowRight),
                i.consume_key(Modifiers::CTRL, Key::Tab),
                find_open && i.consume_key(Modifiers::NONE, Key::Escape),
                i.consume_key(Modifiers::CTRL, Key::Equals),
                i.consume_key(Modifiers::CTRL, Key::Plus),
                i.consume_key(Modifiers::CTRL, Key::Minus),
                i.consume_key(Modifiers::CTRL, Key::Num0),
                i.consume_key(Modifiers::CTRL, Key::D),
            )
        });
        if ctrl_l {
            ctx.memory_mut(|m| m.request_focus(self.omnibox_id));
        }
        if ctrl_h {
            self.show_side_panel = !self.show_side_panel;
        }
        let online = self.connected;
        if online && ctrl_f {
            self.find.open = true;
            ctx.memory_mut(|m| m.request_focus(self.find_id));
        }
        if esc_find {
            self.close_find(ctx);
        }
        if ctrl_shift_t {
            self.reopen_closed_tab(ctx);
        }
        if online && ctrl_t {
            self.new_tab(ctx, "about:blank".to_string(), true);
        }
        if online && ctrl_w {
            if let Some(id) = self.active.clone() {
                self.close_tab(&id);
            }
        }
        if online && (ctrl_r || f5) {
            self.reload_active();
        }
        if online && alt_left {
            if let Some(tab) = self.active.clone() {
                self.send(Cmd::Back { tab });
            }
        }
        if online && alt_right {
            if let Some(tab) = self.active.clone() {
                self.send(Cmd::Forward { tab });
            }
        }
        if ctrl_tab {
            self.cycle_tab(ctx);
        }
        if ctrl_equals || ctrl_plus {
            self.zoom_active(1);
        }
        if ctrl_minus {
            self.zoom_active(-1);
        }
        if ctrl_zero {
            self.reset_zoom_active();
        }
        if ctrl_d {
            self.toggle_bookmark_active();
        }
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                CdpEvent::Status(s) => {
                    let was_connected = self.connected;
                    self.connected = s.starts_with("connected");
                    if self.connected {
                        self.last_error = None;
                        if !was_connected {
                            self.last_viewport = None;
                            self.buttons = 0;
                            self.copy_tag = None;
                            self.find.tag = None;
                            if let Some(tab) = self.active.clone() {
                                self.send(Cmd::Activate { tab });
                            }
                        }
                    } else if was_connected {
                        self.buttons = 0;
                        self.copy_tag = None;
                        self.find.tag = None;
                        self.dialog = None;
                        for t in &mut self.tabs {
                            t.loading = false;
                        }
                    }
                    self.status = s;
                }
                CdpEvent::TargetCreated {
                    id,
                    url,
                    title,
                    opener,
                } => {
                    if self.tabs.iter().any(|t| t.id == id) {
                        continue;
                    }
                    let blank = url.is_empty() || url == "about:blank";
                    let mut zoom = 1.0;
                    if self.restoring
                        && let Some(z) = self.restore_zooms.get(self.tabs.len())
                    {
                        zoom = *z;
                    }
                    if let Some(z) = self.reopen_zoom.take() {
                        zoom = z;
                    }
                    self.tabs.push(Tab {
                        id: id.clone(),
                        title,
                        url: url.clone(),
                        tex: None,
                        css_w: 0.0,
                        css_h: 0.0,
                        zoom,
                        hist_index: 0,
                        hist_len: 0,
                        loading: false,
                        load_error: None,
                    });
                    let user_new = self.pending_activate;
                    if user_new {
                        self.pending_activate = false;
                    }
                    let wants = opener.is_some() || self.active.is_none() || user_new;
                    if wants {
                        let startup_url = self.active.is_none()
                            && self
                                .initial_url
                                .as_deref()
                                .is_some_and(|u| !u.is_empty() && u != "about:blank");
                        let focus_omnibox = opener.is_none()
                            && if user_new {
                                self.pending_focus_omnibox
                            } else {
                                blank && !startup_url
                            };
                        self.pending_focus_omnibox = false;
                        self.activate_tab(ctx, &id, !focus_omnibox);
                    }
                    if self.restoring && !user_new {
                        self.restore_remaining = self.restore_remaining.saturating_sub(1);
                        self.maybe_finish_initial_restore(ctx, false);
                    }
                }
                CdpEvent::TabsRestored { tabs, active } => {
                    let prior_zooms: Vec<f32> = self.tabs.iter().map(|t| t.zoom).collect();
                    let restored: Vec<Tab> = tabs
                        .into_iter()
                        .enumerate()
                        .map(|(i, rt)| Tab {
                            id: rt.id,
                            title: rt.title,
                            url: rt.url,
                            tex: None,
                            css_w: 0.0,
                            css_h: 0.0,
                            zoom: prior_zooms.get(i).copied().unwrap_or(1.0),
                            hist_index: 0,
                            hist_len: 0,
                            loading: false,
                            load_error: None,
                        })
                        .collect();
                    self.dialog = None;
                    self.restoring = false;
                    self.restore_deadline = None;
                    self.tabs = restored;
                    self.active = active
                        .filter(|id| self.tabs.iter().any(|t| &t.id == id))
                        .or_else(|| self.tabs.first().map(|t| t.id.clone()));
                    self.last_viewport = None;
                    self.buttons = 0;
                    self.pending_activate = false;
                    self.pending_focus_omnibox = false;
                    if let Some(tab) = self.active.clone() {
                        if let Some(t) = self.tabs.iter().find(|t| t.id == tab) {
                            self.omnibox = t.url.clone();
                        }
                        self.send(Cmd::Activate { tab });
                    }
                }
                CdpEvent::TargetUpdated { id, url, title } => {
                    let placeholder = (url.is_empty() || url == "about:blank")
                        && (title.is_empty() || title == "about:blank");
                    let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) else {
                        continue;
                    };
                    if placeholder && t.load_error.is_some() {
                        continue;
                    }
                    t.url = url.clone();
                    t.title = title.clone();
                    t.load_error = None;
                    self.store.record(&url, &title);
                    self.store.flush();
                    if self.active.as_deref() == Some(id.as_str())
                        && !ctx.memory(|m| m.has_focus(self.omnibox_id))
                    {
                        self.omnibox = url;
                    }
                }
                CdpEvent::DownloadStarted { guid, filename } => {
                    self.downloads.push(DownloadItem {
                        guid,
                        filename,
                        received: 0,
                        total: 0,
                        state: "starting".to_string(),
                        path: None,
                    });
                }
                CdpEvent::DownloadProgress {
                    guid,
                    received,
                    total,
                    state,
                    path,
                } => {
                    if let Some(d) = self.downloads.iter_mut().find(|d| d.guid == guid) {
                        d.received = received;
                        d.total = total;
                        d.state = state;
                        if path.is_some() {
                            d.path = path;
                        }
                    }
                }
                CdpEvent::Eval { tag, value, error } => {
                    if self.copy_tag == Some(tag) {
                        self.copy_tag = None;
                        match (error, value.as_str()) {
                            (Some(e), _) => self.last_error = Some(format!("copy failed: {e}")),
                            (None, Some(text)) if !text.is_empty() => {
                                ctx.copy_text(text.to_string())
                            }
                            _ => {}
                        }
                    } else if self.find.tag == Some(tag) {
                        self.find.tag = None;
                        if let Some(e) = error {
                            self.find.status = "find failed".to_string();
                            self.last_error = Some(format!("find failed: {e}"));
                        } else {
                            let s = value.as_str().unwrap_or("0 0");
                            let mut it = s.split_whitespace();
                            let i: i64 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
                            let n: i64 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
                            self.find.status = if n == 0 {
                                "no matches".to_string()
                            } else {
                                format!("{i} of {n}")
                            };
                        }
                    }
                }
                CdpEvent::TargetDestroyed { id } => {
                    let Some(pos) = self.tabs.iter().position(|t| t.id == id) else {
                        continue;
                    };
                    self.tabs.remove(pos);
                    if self.active.as_deref() == Some(id.as_str()) {
                        self.active = None;
                        self.last_viewport = None;
                        self.buttons = 0;
                        if !self.tabs.is_empty() {
                            let next = self.tabs[pos.min(self.tabs.len() - 1)].id.clone();
                            self.activate_tab(ctx, &next, true);
                        } else if self.connected && self.requested_initial {
                            self.pending_activate = true;
                            self.pending_focus_omnibox = true;
                            self.send(Cmd::NewTab {
                                url: "about:blank".to_string(),
                            });
                        }
                    }
                }
                CdpEvent::Frame {
                    id,
                    width,
                    height,
                    css_width,
                    css_height,
                    rgba,
                } => {
                    if !self.tabs.iter().any(|t| t.id == id) {
                        continue;
                    }
                    let image = ColorImage::from_rgba_unmultiplied(
                        [width as usize, height as usize],
                        &rgba,
                    );
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                        match &mut t.tex {
                            Some(tex) => tex.set(image, TextureOptions::LINEAR),
                            None => {
                                t.tex = Some(ctx.load_texture(
                                    format!("page-{}", t.id),
                                    image,
                                    TextureOptions::LINEAR,
                                ));
                            }
                        }
                        t.css_w = if css_width > 0.0 {
                            css_width
                        } else {
                            width as f32
                        };
                        t.css_h = if css_height > 0.0 {
                            css_height
                        } else {
                            height as f32
                        };
                    }
                }
                CdpEvent::History { id, index, len } => {
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                        t.hist_index = index;
                        t.hist_len = len;
                    }
                }
                CdpEvent::NavigateFailed { id, url, error } => {
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                        t.url = url.clone();
                        t.title.clear();
                        t.tex = None;
                        t.loading = false;
                        t.load_error = Some(error);
                    }
                    if self.active.as_deref() == Some(id.as_str())
                        && !ctx.memory(|m| m.has_focus(self.omnibox_id))
                    {
                        self.omnibox = url;
                    }
                }
                CdpEvent::Loading { id, loading } => {
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                        t.loading = loading;
                    }
                }
                CdpEvent::DialogOpened {
                    kind,
                    message,
                    default_prompt,
                } => {
                    self.dialog = Some(DialogState {
                        kind,
                        message,
                        input: default_prompt,
                        focus_init: false,
                    });
                }
                CdpEvent::DialogClosed => {
                    self.dialog = None;
                }
                CdpEvent::Error(msg) => {
                    self.last_error = Some(msg);
                }
            }
        }
    }

    fn handle_page_input(&mut self, ctx: &egui::Context, rect: Rect) {
        if !self.connected || self.dialog.is_some() {
            return;
        }
        let Some(tab_id) = self.active.clone() else {
            return;
        };
        let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) else {
            return;
        };
        let css_w = if tab.css_w > 0.0 {
            tab.css_w
        } else {
            rect.width()
        };
        let css_h = if tab.css_h > 0.0 {
            tab.css_h
        } else {
            rect.height()
        };
        let page_focused = ctx.memory(|m| m.focused()) == Some(self.page_id);
        if page_focused {
            ctx.memory_mut(|m| {
                m.set_focus_lock_filter(
                    self.page_id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: true,
                    },
                );
            });
        }
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        let ppp = ctx.pixels_per_point();
        let to_css = |pos: Pos2| -> (f32, f32) {
            (
                (pos.x - rect.min.x) / rect.width() * css_w,
                (pos.y - rect.min.y) / rect.height() * css_h,
            )
        };
        let events = ctx.input(|i| i.events.clone());
        let now_mods = ctx.input(|i| i.modifiers);
        let mouse = |params: Value| Cmd::Call {
            tab: tab_id.clone(),
            method: "Input.dispatchMouseEvent",
            params,
        };
        let mut cmds: Vec<Cmd> = Vec::new();

        for ev in &events {
            match ev {
                Event::PointerMoved(pos) => {
                    if rect.contains(*pos) || self.buttons != 0 {
                        let (x, y) = to_css(*pos);
                        cmds.push(mouse(json!({
                            "type": "mouseMoved", "x": x, "y": y, "button": "none",
                            "buttons": self.buttons, "modifiers": modifiers_bits(now_mods),
                        })));
                    }
                }
                Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers,
                    ..
                } => {
                    let in_page = rect.contains(*pos);
                    if !in_page && self.buttons == 0 {
                        continue;
                    }
                    let Some((bname, bit)) = pointer_button(*button) else {
                        continue;
                    };
                    let (x, y) = to_css(*pos);
                    if *pressed {
                        if !in_page {
                            continue;
                        }
                        ctx.memory_mut(|m| m.request_focus(self.page_id));
                        let count = match self.last_click {
                            Some((at, prev, c))
                                if at.elapsed() < Duration::from_millis(400)
                                    && (prev - *pos).length() < 6.0 =>
                            {
                                (c + 1).min(3)
                            }
                            _ => 1,
                        };
                        self.last_click = Some((Instant::now(), *pos, count));
                        self.buttons |= bit;
                        cmds.push(mouse(json!({
                            "type": "mousePressed", "x": x, "y": y, "button": bname,
                            "buttons": self.buttons, "clickCount": count,
                            "modifiers": modifiers_bits(*modifiers),
                        })));
                    } else {
                        if self.buttons & bit == 0 {
                            continue;
                        }
                        self.buttons &= !bit;
                        let count = self.last_click.map(|(_, _, c)| c).unwrap_or(1);
                        cmds.push(mouse(json!({
                            "type": "mouseReleased", "x": x, "y": y, "button": bname,
                            "buttons": self.buttons, "clickCount": count,
                            "modifiers": modifiers_bits(*modifiers),
                        })));
                    }
                }
                Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                    ..
                } => {
                    let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else {
                        continue;
                    };
                    if !rect.contains(pos) {
                        continue;
                    }
                    let scale = match unit {
                        egui::MouseWheelUnit::Point => ppp,
                        egui::MouseWheelUnit::Line => LINE_PX,
                        egui::MouseWheelUnit::Page => rect.height(),
                    };
                    let (x, y) = to_css(pos);
                    cmds.push(mouse(json!({
                        "type": "mouseWheel", "x": x, "y": y,
                        "deltaX": delta.x * scale, "deltaY": delta.y * scale,
                        "modifiers": modifiers_bits(*modifiers),
                    })));
                }
                Event::Key {
                    key,
                    pressed: true,
                    repeat,
                    modifiers,
                    ..
                } if page_focused => {
                    if modifiers.ctrl || modifiers.alt || modifiers.command {
                        if let Some(k) = combo_key(*key) {
                            cmds.push(key_cmd(&tab_id, "rawKeyDown", &k, *modifiers, *repeat));
                            cmds.push(key_cmd(&tab_id, "keyUp", &k, *modifiers, false));
                        }
                    } else if let Some(k) = special_key(*key) {
                        let kind = if k.text.is_empty() {
                            "rawKeyDown"
                        } else {
                            "keyDown"
                        };
                        cmds.push(key_cmd(&tab_id, kind, &k, *modifiers, *repeat));
                        cmds.push(key_cmd(&tab_id, "keyUp", &k, *modifiers, false));
                    }
                }
                Event::Text(s) if page_focused => {
                    if !s.is_empty() {
                        cmds.push(Cmd::Call {
                            tab: tab_id.clone(),
                            method: "Input.insertText",
                            params: json!({ "text": s }),
                        });
                    }
                }
                Event::Copy if page_focused => {
                    let tag = self.next_eval_tag;
                    self.next_eval_tag += 1;
                    self.copy_tag = Some(tag);
                    cmds.push(Cmd::Eval {
                        tab: tab_id.clone(),
                        tag,
                        script: COPY_SELECTION_SCRIPT.to_string(),
                    });
                }
                Event::Paste(text) if page_focused => {
                    if !text.is_empty() {
                        cmds.push(Cmd::Call {
                            tab: tab_id.clone(),
                            method: "Input.insertText",
                            params: json!({ "text": text }),
                        });
                    }
                }
                _ => {}
            }
        }
        for c in cmds {
            self.send(c);
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = root.ctx().clone();
        let ctx = &ctx;
        self.drain_events(ctx);

        if self.connected && !self.requested_initial {
            self.requested_initial = true;
            if self.initial_url.is_none() {
                let mut saved: Vec<SessionTab> = Vec::new();
                let mut active: Option<usize> = None;
                for (i, t) in self.store.session.tabs.iter().enumerate() {
                    if is_http_url(&t.url) {
                        if self.store.session.active == Some(i) {
                            active = Some(saved.len());
                        }
                        saved.push(t.clone());
                    }
                }
                if !saved.is_empty() {
                    let first = saved[0].url.clone();
                    let blank = self
                        .tabs
                        .iter()
                        .find(|t| t.url == "about:blank" || t.url.is_empty())
                        .map(|t| t.id.clone());
                    let had_blank = blank.is_some();
                    if let Some(id) = blank {
                        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                            t.zoom = saved[0].zoom;
                        }
                        self.activate_tab(ctx, &id, true);
                        self.send(Cmd::Navigate {
                            tab: id,
                            url: first,
                        });
                    } else {
                        self.send(Cmd::NewTab { url: first });
                    }
                    for t in saved.iter().skip(1) {
                        self.send(Cmd::NewTab { url: t.url.clone() });
                    }
                    self.restoring = true;
                    self.restore_zooms = saved.iter().map(|t| t.zoom).collect();
                    self.restore_active = active;
                    self.restore_remaining = if had_blank {
                        saved.len().saturating_sub(1)
                    } else {
                        saved.len()
                    };
                    self.restore_deadline = Some(Instant::now() + Duration::from_millis(2500));
                    if self.restore_remaining == 0 {
                        self.maybe_finish_initial_restore(ctx, false);
                    }
                }
            }
        }
        if self.restoring && self.restore_deadline.is_some_and(|d| Instant::now() >= d) {
            self.maybe_finish_initial_restore(ctx, true);
        }

        self.handle_shortcuts(ctx);

        let mut omnibox = std::mem::take(&mut self.omnibox);
        let omnibox_id = self.omnibox_id;
        let active_id = self.active.clone();
        let tab_items: Vec<(TabId, String, bool)> = self
            .tabs
            .iter()
            .map(|t| {
                (
                    t.id.clone(),
                    tab_label(t),
                    active_id.as_deref() == Some(t.id.as_str()),
                )
            })
            .collect();
        let (can_back, can_forward) = self
            .active_tab()
            .map(|t| (t.hist_index > 0, t.hist_index + 1 < t.hist_len))
            .unwrap_or((false, false));
        let active_url = self.active_tab().map(|t| t.url.clone());
        let active_loading = self.active_tab().is_some_and(|t| t.loading);
        let can_bookmark = active_url.as_deref().is_some_and(is_http_url);
        let is_bookmarked = active_url
            .as_deref()
            .is_some_and(|u| self.store.is_bookmarked(u));

        let mut want_activate: Option<TabId> = None;
        let mut want_close: Option<TabId> = None;
        let mut want_new_tab = false;
        let mut want_back = false;
        let mut want_forward = false;
        let mut want_reload = false;
        let mut want_stop = false;
        let mut want_toggle_panel = false;
        let mut want_toggle_bookmark = false;
        let mut navigate_input: Option<String> = None;
        let show_side_panel = self.show_side_panel;

        egui::Panel::top("chrome").show(root, |ui| {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                for (id, label, is_active) in &tab_items {
                    if ui.selectable_label(*is_active, label).clicked() {
                        want_activate = Some(id.clone());
                    }
                    if ui.small_button("x").clicked() {
                        want_close = Some(id.clone());
                    }
                    ui.add_space(2.0);
                }
                if ui.button("+").clicked() {
                    want_new_tab = true;
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(can_back, egui::Button::new("back"))
                    .clicked()
                {
                    want_back = true;
                }
                if ui
                    .add_enabled(can_forward, egui::Button::new("fwd"))
                    .clicked()
                {
                    want_forward = true;
                }
                let stop_or_reload = if active_loading { "stop" } else { "reload" };
                if ui
                    .add_enabled(
                        active_id.is_some(),
                        egui::Button::new(stop_or_reload).selected(active_loading),
                    )
                    .clicked()
                {
                    if active_loading {
                        want_stop = true;
                    } else {
                        want_reload = true;
                    }
                }
                if ui.selectable_label(show_side_panel, "history").clicked() {
                    want_toggle_panel = true;
                }
                if ui
                    .add_enabled_ui(can_bookmark, |ui| {
                        ui.selectable_label(is_bookmarked, "bookmark")
                            .on_hover_text("ctrl+d")
                    })
                    .inner
                    .clicked()
                {
                    want_toggle_bookmark = true;
                }
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut omnibox)
                        .id(omnibox_id)
                        .desired_width(f32::INFINITY)
                        .hint_text("search or enter address"),
                );
                if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    navigate_input = Some(omnibox.clone());
                }
            });
            ui.add_space(2.0);
        });
        self.omnibox = omnibox;

        let mut status_line = match &self.last_error {
            Some(e) => format!("{} | {}", self.status, e),
            None => self.status.clone(),
        };
        if let Some(d) = self.downloads.last() {
            let name = if d.filename.is_empty() {
                "download"
            } else {
                d.filename.as_str()
            };
            let text = if d.state == "inProgress" {
                if d.total > 0 {
                    format!("{name}: {} of {} bytes", d.received, d.total)
                } else {
                    format!("{name}: {} bytes", d.received)
                }
            } else {
                format!("{name}: {}", d.state)
            };
            status_line = format!("{status_line} | {text}");
        }
        if let Some(label) = self.active_tab().and_then(|t| zoom_label(t.zoom)) {
            status_line = format!("{status_line} | {label}");
        }
        if active_loading && self.connected {
            status_line = format!("{status_line} | loading");
        }
        let status_color = if self.connected {
            Color32::DARK_GRAY
        } else {
            Color32::from_rgb(180, 40, 40)
        };
        egui::Panel::bottom("status").show(root, |ui| {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(status_line)
                        .size(11.0)
                        .color(status_color),
                )
                .truncate(),
            );
        });

        if self.show_side_panel {
            let bookmark_items: Vec<(String, String)> = self
                .store
                .bookmarks
                .iter()
                .map(|b| (b.title.clone(), b.url.clone()))
                .collect();
            let history_items: Vec<(String, String)> = self
                .store
                .history
                .iter()
                .rev()
                .take(300)
                .map(|e| (e.title.clone(), e.url.clone()))
                .collect();
            let downloads: Vec<(String, String, String)> = self
                .downloads
                .iter()
                .rev()
                .map(|d| {
                    (
                        d.filename.clone(),
                        d.state.clone(),
                        d.path.clone().unwrap_or_default(),
                    )
                })
                .collect();
            let mut open_url: Option<String> = None;
            egui::Panel::right("history")
                .resizable(false)
                .default_size(330.0)
                .show(root, |ui| {
                    ui.add_space(6.0);
                    ui.strong("downloads");
                    if downloads.is_empty() {
                        ui.add(egui::Label::new(
                            egui::RichText::new("none this session")
                                .size(11.0)
                                .color(Color32::GRAY),
                        ));
                    }
                    for (name, state, path) in &downloads {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(format!("{name}  [{state}]")).size(12.0),
                            )
                            .truncate(),
                        );
                        if !path.is_empty() {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(path).size(10.0).color(Color32::GRAY),
                                )
                                .truncate(),
                            );
                        }
                    }
                    ui.separator();
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.strong("bookmarks");
                            if bookmark_items.is_empty() {
                                ui.add(egui::Label::new(
                                    egui::RichText::new("empty").size(11.0).color(Color32::GRAY),
                                ));
                            }
                            for (title, url) in &bookmark_items {
                                let label = if title.is_empty() {
                                    url.clone()
                                } else {
                                    title.clone()
                                };
                                if ui
                                    .selectable_label(false, truncate_chars(&label, 42))
                                    .on_hover_text(url)
                                    .clicked()
                                {
                                    open_url = Some(url.clone());
                                }
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(truncate_chars(url, 50))
                                            .size(10.0)
                                            .color(Color32::GRAY),
                                    )
                                    .truncate(),
                                );
                                ui.add_space(2.0);
                            }
                            ui.separator();
                            ui.strong("history");
                            if history_items.is_empty() {
                                ui.add(egui::Label::new(
                                    egui::RichText::new("empty").size(11.0).color(Color32::GRAY),
                                ));
                            }
                            for (title, url) in &history_items {
                                let label = if title.is_empty() {
                                    url.clone()
                                } else {
                                    title.clone()
                                };
                                if ui
                                    .selectable_label(false, truncate_chars(&label, 42))
                                    .on_hover_text(url)
                                    .clicked()
                                {
                                    open_url = Some(url.clone());
                                }
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(truncate_chars(url, 50))
                                            .size(10.0)
                                            .color(Color32::GRAY),
                                    )
                                    .truncate(),
                                );
                                ui.add_space(2.0);
                            }
                        });
                });
            if let Some(url) = open_url {
                self.navigate_input(ctx, &url);
            }
        }

        let central = egui::CentralPanel::no_frame().show(root, |ui| {
            let rect = ui.available_rect_before_wrap();
            let _ = ui.allocate_rect(rect, egui::Sense::hover());
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 0.0, Color32::WHITE);
            if let Some(tab) = self
                .active
                .as_ref()
                .and_then(|id| self.tabs.iter().find(|t| &t.id == id))
            {
                if let Some(err) = &tab.load_error {
                    painter.rect_filled(rect, 0.0, Color32::from_rgb(250, 248, 245));
                    painter.text(
                        pos2(rect.center().x, rect.center().y - 34.0),
                        egui::Align2::CENTER_CENTER,
                        "This page could not be loaded",
                        egui::FontId::proportional(20.0),
                        Color32::from_rgb(35, 35, 35),
                    );
                    painter.text(
                        pos2(rect.center().x, rect.center().y),
                        egui::Align2::CENTER_CENTER,
                        &tab.url,
                        egui::FontId::proportional(14.0),
                        Color32::from_rgb(60, 60, 60),
                    );
                    painter.text(
                        pos2(rect.center().x, rect.center().y + 26.0),
                        egui::Align2::CENTER_CENTER,
                        err,
                        egui::FontId::proportional(13.0),
                        Color32::from_rgb(170, 45, 45),
                    );
                } else {
                    match &tab.tex {
                        Some(tex) => {
                            painter.image(
                                tex.id(),
                                rect,
                                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                                Color32::WHITE,
                            );
                        }
                        None => {
                            painter.text(
                                rect.center(),
                                egui::Align2::CENTER_CENTER,
                                if tab.loading {
                                    "loading"
                                } else if tab.url.is_empty() || tab.url == "about:blank" {
                                    "new tab"
                                } else {
                                    "loading"
                                },
                                egui::FontId::proportional(14.0),
                                Color32::GRAY,
                            );
                        }
                    }
                }
            }
            if !self.connected {
                painter.rect_filled(rect, 0.0, Color32::from_rgb(252, 250, 248));
                let headline = if self.tabs.is_empty() {
                    "connecting to the engine..."
                } else {
                    "connection lost, reconnecting..."
                };
                painter.text(
                    pos2(rect.center().x, rect.center().y - 12.0),
                    egui::Align2::CENTER_CENTER,
                    headline,
                    egui::FontId::proportional(19.0),
                    Color32::from_rgb(150, 40, 40),
                );
                painter.text(
                    pos2(rect.center().x, rect.center().y + 18.0),
                    egui::Align2::CENTER_CENTER,
                    &self.status,
                    egui::FontId::proportional(12.0),
                    Color32::from_rgb(90, 90, 90),
                );
            }
            rect
        });
        let rect = central.inner;

        if self.find.open {
            let find_id = self.find_id;
            let mut changed = false;
            let mut step = 0;
            let mut close_find = false;
            egui::Area::new(egui::Id::unique("bloodline-find-area"))
                .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-24.0, 100.0))
                .show(ctx, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut self.find.query)
                                    .id(find_id)
                                    .desired_width(170.0)
                                    .hint_text("find in page"),
                            );
                            if resp.changed() {
                                changed = true;
                            }
                            if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                                step = if ui.input(|i| i.modifiers.shift) {
                                    -1
                                } else {
                                    1
                                };
                                ui.memory_mut(|m| m.request_focus(find_id));
                            }
                            ui.label(egui::RichText::new(&self.find.status).size(12.0));
                            if ui.small_button("<").clicked() {
                                step = -1;
                            }
                            if ui.small_button(">").clicked() {
                                step = 1;
                            }
                            if ui.small_button("x").clicked() {
                                close_find = true;
                            }
                        });
                    });
                });
            if changed || step != 0 {
                self.run_find(if step != 0 { step } else { 1 });
            }
            if close_find {
                self.close_find(ctx);
            }
        }

        if self.dialog.is_some() {
            let (esc, enter) =
                ctx.input(|i| (i.key_pressed(Key::Escape), i.key_pressed(Key::Enter)));
            let mut action: Option<(bool, Option<String>)> = None;
            let dialog = self.dialog.as_mut();
            egui::Modal::new(egui::Id::unique("bloodline-dialog")).show(ctx, |ui| {
                let Some(d) = dialog else { return };
                ui.set_max_width(440.0);
                let title = match d.kind.as_str() {
                    "confirm" => "Confirm",
                    "prompt" => "Prompt",
                    "beforeunload" => "Leave site?",
                    _ => "Alert",
                };
                ui.heading(title);
                ui.add_space(8.0);
                if d.kind == "beforeunload" {
                    ui.label(if d.message.is_empty() {
                        "Leave this page?".to_string()
                    } else {
                        d.message.clone()
                    });
                } else if !d.message.is_empty() {
                    ui.label(&d.message);
                }
                ui.add_space(8.0);
                if d.kind == "prompt" {
                    let resp = ui
                        .add(egui::TextEdit::singleline(&mut d.input).desired_width(f32::INFINITY));
                    if !d.focus_init {
                        resp.request_focus();
                        d.focus_init = true;
                    }
                    ui.add_space(8.0);
                }
                ui.horizontal(|ui| match d.kind.as_str() {
                    "alert" => {
                        if ui.button("OK").clicked() {
                            action = Some((true, None));
                        }
                    }
                    "beforeunload" => {
                        if ui.button("Leave").clicked() {
                            action = Some((true, None));
                        }
                        if ui.button("Stay").clicked() {
                            action = Some((false, None));
                        }
                    }
                    "prompt" => {
                        if ui.button("OK").clicked() {
                            action = Some((true, Some(d.input.clone())));
                        }
                        if ui.button("Cancel").clicked() {
                            action = Some((false, None));
                        }
                    }
                    _ => {
                        if ui.button("OK").clicked() {
                            action = Some((true, None));
                        }
                        if ui.button("Cancel").clicked() {
                            action = Some((false, None));
                        }
                    }
                });
            });
            if action.is_none() && (enter || esc) {
                action = match self.dialog.as_ref().map(|d| d.kind.as_str()) {
                    Some("alert") => Some((true, None)),
                    Some("prompt") if enter => {
                        Some((true, self.dialog.as_ref().map(|d| d.input.clone())))
                    }
                    _ => Some((false, None)),
                };
            }
            if let Some((accept, text)) = action {
                self.send(Cmd::HandleDialog {
                    accept,
                    prompt_text: text,
                });
                self.dialog = None;
            }
        }

        if want_toggle_panel {
            self.show_side_panel = !self.show_side_panel;
        }
        if want_toggle_bookmark {
            self.toggle_bookmark_active();
        }
        if let Some(id) = want_activate {
            if self.active.as_deref() != Some(id.as_str()) {
                self.activate_tab(ctx, &id, true);
            }
        }
        if let Some(id) = want_close {
            self.close_tab(&id);
        }
        if want_new_tab {
            self.new_tab(ctx, "about:blank".to_string(), true);
        }
        if want_back {
            if let Some(tab) = self.active.clone() {
                self.send(Cmd::Back { tab });
            }
        }
        if want_forward {
            if let Some(tab) = self.active.clone() {
                self.send(Cmd::Forward { tab });
            }
        }
        if want_reload {
            self.reload_active();
        }
        if want_stop {
            self.stop_active();
        }
        let mut submitted_omnibox = false;
        if let Some(input) = navigate_input {
            self.navigate_input(ctx, &input);
            submitted_omnibox = true;
        }

        if self.connected && self.active.is_some() && rect.width() > 0.0 && rect.height() > 0.0 {
            let zoom = self.active_tab().map(|t| t.zoom).unwrap_or(1.0);
            let (width, height, scale) =
                viewport_metrics(rect.width(), rect.height(), ctx.pixels_per_point(), zoom);
            if self.last_viewport != Some((width, height, scale)) {
                self.last_viewport = Some((width, height, scale));
                self.send(Cmd::Resize {
                    width,
                    height,
                    scale,
                });
            }
        }

        // the Enter that submits the omnibox is still in this frame's events; do not also send it to the page
        if !submitted_omnibox {
            self.handle_page_input(ctx, rect);
        }

        if self.connected && self.requested_initial && !self.restoring && !self.tabs.is_empty() {
            let mut tabs = Vec::new();
            let mut active = None;
            for t in &self.tabs {
                if is_http_url(&t.url) {
                    if self.active.as_deref() == Some(t.id.as_str()) {
                        active = Some(tabs.len());
                    }
                    tabs.push(SessionTab {
                        url: t.url.clone(),
                        title: t.title.clone(),
                        zoom: t.zoom,
                    });
                }
            }
            self.store.save_session(&SessionState { tabs, active });
        }

        let title = self
            .active_tab()
            .map(|t| {
                if t.title.is_empty() {
                    t.url.clone()
                } else {
                    t.title.clone()
                }
            })
            .filter(|t| !t.is_empty())
            .map(|t| format!("{t} - bloodline"))
            .unwrap_or_else(|| "bloodline".to_string());
        if title != self.window_title {
            self.window_title = title.clone();
            ctx.send_viewport_cmd(ViewportCommand::Title(title));
        }

        let wait = if self.connected { 16 } else { 100 };
        ctx.request_repaint_after(Duration::from_millis(wait));
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.store.flush();
        let _ = self.tx.send(Cmd::CloseBrowser);
    }
}

fn is_http_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

fn truncate_chars(s: &str, max: usize) -> String {
    let mut out: String = s.chars().take(max).collect();
    if s.chars().count() > max {
        out.push_str("...");
    }
    out
}

fn find_script(query: &str, direction: i32) -> String {
    let q = serde_json::to_string(query).unwrap_or_else(|_| "\"\"".to_string());
    let dir = if direction < 0 { -1 } else { 1 };
    format!(
        r#"(() => {{
  const q = {q};
  const st = window.__blf || (window.__blf = {{ q: null, ranges: [], i: -1 }});
  if (st.q !== q) {{
    st.q = q; st.ranges = []; st.i = -1;
    if (q) {{
      const lower = q.toLowerCase();
      const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT, null);
      let n;
      while ((n = walker.nextNode())) {{
        const text = n.nodeValue.toLowerCase();
        let from = 0;
        while (true) {{
          const at = text.indexOf(lower, from);
          if (at < 0) break;
          const r = document.createRange();
          r.setStart(n, at); r.setEnd(n, at + q.length);
          st.ranges.push(r);
          from = at + Math.max(1, q.length);
        }}
      }}
    }}
  }}
  if (!st.ranges.length) return '0 0';
  if (st.i < 0) st.i = {dir} > 0 ? 0 : st.ranges.length - 1;
  else st.i = (st.i + {dir} + st.ranges.length) % st.ranges.length;
  const r = st.ranges[st.i];
  const sel = window.getSelection();
  sel.removeAllRanges();
  sel.addRange(r);
  const el = r.startContainer.parentElement || r.startContainer;
  if (el && el.scrollIntoView) el.scrollIntoView({{ block: 'center' }});
  return (st.i + 1) + ' ' + st.ranges.length;
}})()"#
    )
}

fn tab_label(tab: &Tab) -> String {
    let raw = if !tab.title.is_empty() {
        tab.title.as_str()
    } else if !tab.url.is_empty() {
        tab.url.as_str()
    } else {
        "new tab"
    };
    let mut out: String = raw.chars().take(TAB_LABEL_CHARS).collect();
    if raw.chars().count() > TAB_LABEL_CHARS {
        out.push_str("...");
    }
    out
}

fn pointer_button(button: PointerButton) -> Option<(&'static str, u8)> {
    match button {
        PointerButton::Primary => Some(("left", 1)),
        PointerButton::Secondary => Some(("right", 2)),
        PointerButton::Middle => Some(("middle", 4)),
        PointerButton::Extra1 | PointerButton::Extra2 => None,
    }
}

fn modifiers_bits(m: Modifiers) -> u32 {
    let mut bits = 0;
    if m.alt {
        bits |= 1;
    }
    if m.ctrl {
        bits |= 2;
    }
    if m.mac_cmd || (m.command && !m.ctrl) {
        bits |= 4;
    }
    if m.shift {
        bits |= 8;
    }
    bits
}

struct KeyPress {
    key: &'static str,
    code: &'static str,
    vk: u32,
    text: &'static str,
}

const fn kp(key: &'static str, code: &'static str, vk: u32, text: &'static str) -> KeyPress {
    KeyPress {
        key,
        code,
        vk,
        text,
    }
}

fn special_key(key: Key) -> Option<KeyPress> {
    use Key::*;
    Some(match key {
        Enter => kp("Enter", "Enter", 13, "\r"),
        Backspace => kp("Backspace", "Backspace", 8, ""),
        Tab => kp("Tab", "Tab", 9, ""),
        Escape => kp("Escape", "Escape", 27, ""),
        Delete => kp("Delete", "Delete", 46, ""),
        Insert => kp("Insert", "Insert", 45, ""),
        Home => kp("Home", "Home", 36, ""),
        End => kp("End", "End", 35, ""),
        PageUp => kp("PageUp", "PageUp", 33, ""),
        PageDown => kp("PageDown", "PageDown", 34, ""),
        ArrowLeft => kp("ArrowLeft", "ArrowLeft", 37, ""),
        ArrowUp => kp("ArrowUp", "ArrowUp", 38, ""),
        ArrowRight => kp("ArrowRight", "ArrowRight", 39, ""),
        ArrowDown => kp("ArrowDown", "ArrowDown", 40, ""),
        _ => return None,
    })
}

fn combo_key(key: Key) -> Option<KeyPress> {
    use Key::*;
    Some(match key {
        A => kp("a", "KeyA", 65, ""),
        B => kp("b", "KeyB", 66, ""),
        C => kp("c", "KeyC", 67, ""),
        D => kp("d", "KeyD", 68, ""),
        E => kp("e", "KeyE", 69, ""),
        F => kp("f", "KeyF", 70, ""),
        G => kp("g", "KeyG", 71, ""),
        H => kp("h", "KeyH", 72, ""),
        I => kp("i", "KeyI", 73, ""),
        J => kp("j", "KeyJ", 74, ""),
        K => kp("k", "KeyK", 75, ""),
        L => kp("l", "KeyL", 76, ""),
        M => kp("m", "KeyM", 77, ""),
        N => kp("n", "KeyN", 78, ""),
        O => kp("o", "KeyO", 79, ""),
        P => kp("p", "KeyP", 80, ""),
        Q => kp("q", "KeyQ", 81, ""),
        R => kp("r", "KeyR", 82, ""),
        S => kp("s", "KeyS", 83, ""),
        T => kp("t", "KeyT", 84, ""),
        U => kp("u", "KeyU", 85, ""),
        V => kp("v", "KeyV", 86, ""),
        W => kp("w", "KeyW", 87, ""),
        X => kp("x", "KeyX", 88, ""),
        Y => kp("y", "KeyY", 89, ""),
        Z => kp("z", "KeyZ", 90, ""),
        Num0 => kp("0", "Digit0", 48, ""),
        Num1 => kp("1", "Digit1", 49, ""),
        Num2 => kp("2", "Digit2", 50, ""),
        Num3 => kp("3", "Digit3", 51, ""),
        Num4 => kp("4", "Digit4", 52, ""),
        Num5 => kp("5", "Digit5", 53, ""),
        Num6 => kp("6", "Digit6", 54, ""),
        Num7 => kp("7", "Digit7", 55, ""),
        Num8 => kp("8", "Digit8", 56, ""),
        Num9 => kp("9", "Digit9", 57, ""),
        Minus => kp("-", "Minus", 189, ""),
        Equals | Plus => kp("=", "Equal", 187, ""),
        Comma => kp(",", "Comma", 188, ""),
        Period => kp(".", "Period", 190, ""),
        Slash => kp("/", "Slash", 191, ""),
        Semicolon => kp(";", "Semicolon", 186, ""),
        Quote => kp("'", "Quote", 222, ""),
        OpenBracket => kp("[", "BracketLeft", 219, ""),
        CloseBracket => kp("]", "BracketRight", 221, ""),
        Backslash => kp("\\", "Backslash", 220, ""),
        Backtick => kp("`", "Backquote", 192, ""),
        other => special_key(other)?,
    })
}

fn key_cmd(tab: &TabId, kind: &'static str, k: &KeyPress, mods: Modifiers, repeat: bool) -> Cmd {
    let mut params = json!({
        "type": kind,
        "key": k.key,
        "code": k.code,
        "windowsVirtualKeyCode": k.vk,
        "modifiers": modifiers_bits(mods),
        "autoRepeat": repeat,
        "location": 0,
    });
    if !k.text.is_empty() && kind != "keyUp" {
        params["text"] = json!(k.text);
    }
    Cmd::Call {
        tab: tab.clone(),
        method: "Input.dispatchKeyEvent",
        params,
    }
}

fn zoom_index(factor: f32) -> usize {
    let mut best = 0;
    let mut best_diff = f32::INFINITY;
    for (i, step) in ZOOM_STEPS.iter().enumerate() {
        let diff = (step - factor).abs();
        if diff < best_diff {
            best = i;
            best_diff = diff;
        }
    }
    best
}

fn zoom_step(factor: f32, direction: i32) -> f32 {
    let i = zoom_index(factor);
    let next = if direction > 0 {
        (i + 1).min(ZOOM_STEPS.len() - 1)
    } else if direction < 0 {
        i.saturating_sub(1)
    } else {
        i
    };
    ZOOM_STEPS[next]
}

fn zoom_label(factor: f32) -> Option<String> {
    let percent = (factor * 100.0).round() as i32;
    if percent == 100 {
        None
    } else {
        Some(format!("{percent}%"))
    }
}

fn viewport_metrics(width: f32, height: f32, ppp: f32, zoom: f32) -> (u32, u32, f32) {
    let scale = ppp * zoom;
    let css_w = (width / zoom).round().max(1.0) as u32;
    let css_h = (height / zoom).round().max(1.0) as u32;
    (css_w, css_h, scale)
}

#[cfg(test)]
mod tests {
    use super::{ZOOM_STEPS, viewport_metrics, zoom_index, zoom_label, zoom_step};

    #[test]
    fn zoom_index_finds_exact_and_nearest_steps() {
        for (i, &step) in ZOOM_STEPS.iter().enumerate() {
            assert_eq!(zoom_index(step), i);
        }
        assert_eq!(ZOOM_STEPS[zoom_index(1.0)], 1.0);
        assert_eq!(ZOOM_STEPS[zoom_index(1.2)], 1.25);
        assert_eq!(ZOOM_STEPS[zoom_index(1.95)], 2.0);
    }

    #[test]
    fn zoom_step_walks_steps_and_clamps() {
        let mut z = 1.0;
        for expected in [1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 3.0] {
            z = zoom_step(z, 1);
            assert_eq!(z, expected);
        }
        for expected in [
            2.5, 2.0, 1.75, 1.5, 1.25, 1.1, 1.0, 0.9, 0.8, 0.75, 0.67, 0.5, 0.5,
        ] {
            z = zoom_step(z, -1);
            assert_eq!(z, expected);
        }
        assert_eq!(zoom_step(0.4, -1), 0.5);
        assert_eq!(zoom_step(5.0, 1), 3.0);
        assert_eq!(zoom_step(1.25, 0), 1.25);
    }

    #[test]
    fn zoom_label_hides_100_percent() {
        assert_eq!(zoom_label(1.0), None);
        assert_eq!(zoom_label(0.5).as_deref(), Some("50%"));
        assert_eq!(zoom_label(0.67).as_deref(), Some("67%"));
        assert_eq!(zoom_label(1.1).as_deref(), Some("110%"));
        assert_eq!(zoom_label(1.25).as_deref(), Some("125%"));
        assert_eq!(zoom_label(3.0).as_deref(), Some("300%"));
    }

    #[test]
    fn viewport_metrics_combine_display_scale_and_zoom() {
        assert_eq!(viewport_metrics(1000.0, 700.0, 1.0, 1.0), (1000, 700, 1.0));
        assert_eq!(viewport_metrics(1000.0, 700.0, 1.5, 1.0), (1000, 700, 1.5));
        assert_eq!(
            viewport_metrics(1000.0, 700.0, 1.25, 1.0),
            (1000, 700, 1.25)
        );
        assert_eq!(
            viewport_metrics(1000.0, 700.0, 1.25, 1.5),
            (667, 467, 1.875)
        );
        assert_eq!(viewport_metrics(1000.0, 700.0, 1.0, 0.5), (2000, 1400, 0.5));
        assert_eq!(viewport_metrics(1.0, 1.0, 1.5, 3.0), (1, 1, 4.5));
        for (ppp, zoom) in [(1.0, 1.0), (1.25, 1.0), (1.5, 1.0), (1.0, 2.0), (1.25, 1.5)] {
            let (w, h, scale) = viewport_metrics(1000.0, 700.0, ppp, zoom);
            assert!((w as f32 * scale - 1000.0 * ppp).abs() <= ppp);
            assert!((h as f32 * scale - 700.0 * ppp).abs() <= ppp);
        }
    }
}
