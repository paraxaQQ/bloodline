use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use base64::Engine as _;
use eframe::egui::{
    self, Color32, ColorImage, CornerRadius, CursorIcon, Event, Key, Margin, Modifiers,
    PointerButton, Pos2, Rect, Stroke, TextureHandle, TextureOptions, ViewportCommand, pos2,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

use crate::cdp::{Cmd, Event as CdpEvent, TabId};
use crate::nav::normalize_input;
use crate::perf::{PerfCounter, Usage, format_usage};
use crate::store::{Bookmark, HistoryEntry, SessionState, SessionTab, Store};

const LINE_PX: f32 = 53.0;
const NOTICE_DURATION: Duration = Duration::from_secs(2);
const COPY_OVERLAY_DURATION: Duration = Duration::from_millis(1100);
const TAB_LABEL_CHARS: usize = 22;
const FAVICON_SIZE: usize = 16;
const FAVICON_CACHE_MAX: usize = 64;
const FAVICON_SETTLE: Duration = Duration::from_millis(350);
const FAVICON_MAX_WAIT: Duration = Duration::from_millis(1500);
const FAVICON_RETRY: Duration = Duration::from_millis(800);
const FAVICON_MAX_TRIES: u8 = 2;
const MAX_CLEAR_ORIGINS: usize = 200;
const COLOR_CHROME: Color32 = Color32::from_rgb(0x18, 0x19, 0x1c);
const COLOR_TAB_STRIP: Color32 = Color32::from_rgb(0x15, 0x16, 0x19);
const COLOR_TAB_ACTIVE: Color32 = Color32::from_rgb(0x2c, 0x2f, 0x34);
const COLOR_TAB_HOVER: Color32 = Color32::from_rgb(0x24, 0x27, 0x2b);
const COLOR_TOOLBAR: Color32 = Color32::from_rgb(0x27, 0x29, 0x2e);
const COLOR_OMNIBOX: Color32 = Color32::from_rgb(0x17, 0x18, 0x1b);
const COLOR_MENU: Color32 = Color32::from_rgb(0x24, 0x26, 0x2b);
const COLOR_BORDER: Color32 = Color32::from_rgb(0x3a, 0x3d, 0x44);
const COLOR_TEXT: Color32 = Color32::from_rgb(0xe6, 0xe8, 0xeb);
const COLOR_MUTED: Color32 = Color32::from_rgb(0x9a, 0xa0, 0xa6);
const COLOR_ICON: Color32 = Color32::from_rgb(0xd5, 0xd9, 0xde);
const COLOR_ICON_DISABLED: Color32 = Color32::from_rgb(0x5e, 0x63, 0x6b);
const COLOR_ACCENT: Color32 = Color32::from_rgb(0x7f, 0xb0, 0xff);
const COLOR_DANGER: Color32 = Color32::from_rgb(0xf2, 0x8b, 0x82);
const ICON_PX: f32 = 20.0;
const FOCUS_RING_COLOR: Color32 = Color32::from_rgb(0x1a, 0x73, 0xe8);
// #5b7cf0 at 107/255 alpha, stored premultiplied so it can be a const
const COPY_OVERLAY_COLOR: Color32 = Color32::from_rgba_premultiplied(38, 52, 101, 107);
const ZOOM_STEPS: [f32; 13] = [
    0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0,
];
const COPY_SELECTION_SCRIPT: &str = r#"(() => {
  try {
    const box = (r) => [r.x, r.y, r.width, r.height];
    const visible = (r) => r && r.width > 0 && r.height > 0;
    const sel = window.getSelection ? window.getSelection() : null;
    let text = sel ? String(sel) : '';
    let rects = [];
    try {
      if (sel && sel.rangeCount > 0) {
        const range = sel.getRangeAt(0);
        const list = range.getClientRects ? range.getClientRects() : [];
        for (let i = 0; i < list.length; i++) {
          if (visible(list[i])) rects.push(box(list[i]));
        }
      }
    } catch (_) {}
    const el = document.activeElement;
    const tag = el && el.tagName ? el.tagName : '';
    try {
      if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') {
        if (!text) {
          if (tag === 'SELECT') {
            text = Array.from(el.selectedOptions || []).map((o) => o.text).join('\n');
          } else if (typeof el.selectionStart === 'number' && typeof el.selectionEnd === 'number' && el.selectionEnd > el.selectionStart) {
            text = String(el.value || '').slice(el.selectionStart, el.selectionEnd);
          }
        }
        if (!rects.length && text) {
          const cr = el.getBoundingClientRect();
          if (visible(cr)) {
            const cs = window.getComputedStyle ? window.getComputedStyle(el) : null;
            const num = (v) => { const n = parseFloat(v); return isFinite(n) ? n : 0; };
            const bl = cs ? num(cs.borderLeftWidth) : 0;
            const br = cs ? num(cs.borderRightWidth) : 0;
            const bt = cs ? num(cs.borderTopWidth) : 0;
            const bb = cs ? num(cs.borderBottomWidth) : 0;
            const pl = cs ? num(cs.paddingLeft) : 0;
            const pr = cs ? num(cs.paddingRight) : 0;
            const pt = cs ? num(cs.paddingTop) : 0;
            const pb = cs ? num(cs.paddingBottom) : 0;
            let rect = null;
            if (tag === 'INPUT' || tag === 'TEXTAREA') {
              try {
                const value = String(el.value || '');
                const start = typeof el.selectionStart === 'number' ? el.selectionStart : 0;
                const end = typeof el.selectionEnd === 'number' && el.selectionEnd > start ? el.selectionEnd : value.length;
                const singleLine = tag === 'INPUT' || (value.indexOf('\n') < 0 && el.scrollWidth <= el.clientWidth + 1);
                const canvas = document.createElement('canvas');
                const g = canvas.getContext ? canvas.getContext('2d') : null;
                if (singleLine && g && cs) {
                  g.font = [cs.fontStyle, cs.fontVariant, cs.fontWeight, cs.fontSize, cs.fontFamily].join(' ');
                  const before = g.measureText(value.slice(0, start)).width;
                  const chosen = g.measureText(value.slice(start, end)).width;
                  const fontSize = num(cs.fontSize) || 14;
                  let lineHeight = num(cs.lineHeight);
                  if (!(lineHeight > 0)) lineHeight = fontSize * 1.2;
                  const contentH = Math.max(1, cr.height - bt - bb - pt - pb);
                  const lineH = Math.min(Math.max(fontSize, lineHeight), contentH);
                  const left = cr.left + bl + pl;
                  const right = cr.right - br - pr;
                  const x = left + before - (el.scrollLeft || 0);
                  const y = cr.top + bt + pt + Math.max(0, (contentH - lineH) / 2);
                  if (isFinite(before) && isFinite(chosen) && chosen > 0 && x >= left - 0.5 && x + chosen <= right + 0.5) {
                    const x0 = Math.max(x, left);
                    rect = [x0, y, Math.max(1, Math.min(x + chosen, right) - x0), lineH];
                  }
                }
              } catch (_) {}
            }
            if (!rect) {
              rect = [
                cr.left + bl + pl,
                cr.top + bt + pt,
                Math.max(1, cr.width - bl - br - pl - pr),
                Math.max(1, cr.height - bt - bb - pt - pb),
              ];
            }
            rects.push(rect);
          }
        }
      }
    } catch (_) {}
    if (!text) return JSON.stringify({ text: '', rects: [] });
    return JSON.stringify({ text: text, rects: rects });
  } catch (e) {
    return JSON.stringify({ text: '', rects: [] });
  }
})()"#;
const BLUR_ACTIVE_SCRIPT: &str = "(() => { const a = document.activeElement; if (a && a !== document.body && typeof a.blur === 'function') a.blur(); return ''; })()";
const FAVICON_SCRIPT: &str = r#"(async () => {
  try {
    const size = 16;
    const none = () => JSON.stringify({ none: true });
    const links = Array.from(document.querySelectorAll('link[rel~="icon" i], link[rel~="apple-touch-icon" i], link[rel~="apple-touch-icon-precomposed" i]'));
    const icons = [];
    const touches = [];
    const add = (list, value) => {
      if (!value) return;
      try {
        const url = new URL(value, document.baseURI).href;
        if (!/^(https?:|data:image\/)/i.test(url) || url.length > 8192) return;
        if (!list.includes(url)) list.push(url);
      } catch (_) {}
    };
    for (const l of links) {
      const rel = (l.getAttribute('rel') || '').toLowerCase().split(/\s+/);
      if (rel.includes('icon')) add(icons, l.getAttribute('href'));
      else add(touches, l.getAttribute('href'));
    }
    const page = new URL(location.href);
    if (page.protocol === 'http:' || page.protocol === 'https:') {
      add(touches, page.origin + '/favicon.ico');
    }
    const candidates = icons.concat(touches);
    const load = (src, cors) => new Promise((resolve) => {
      const img = new Image();
      let done = false;
      const finish = (v) => { if (!done) { done = true; resolve(v); } };
      if (cors) img.crossOrigin = 'anonymous';
      img.onload = () => finish(img);
      img.onerror = () => finish(null);
      setTimeout(() => finish(null), 3000);
      img.src = src;
    });
    for (const src of candidates) {
      let img = await load(src, true);
      if (!img || !img.naturalWidth) img = await load(src, false);
      if (!img || !img.naturalWidth) continue;
      try {
        const w = img.naturalWidth;
        const h = img.naturalHeight;
        if (w < 1 || h < 1 || w > 1024 || h > 1024) continue;
        const canvas = document.createElement('canvas');
        canvas.width = size;
        canvas.height = size;
        const g = canvas.getContext('2d');
        if (!g) return none();
        g.imageSmoothingEnabled = true;
        if ('imageSmoothingQuality' in g) g.imageSmoothingQuality = 'high';
        const scale = Math.min(size / w, size / h);
        const dw = Math.max(1, Math.round(w * scale));
        const dh = Math.max(1, Math.round(h * scale));
        g.drawImage(img, Math.floor((size - dw) / 2), Math.floor((size - dh) / 2), dw, dh);
        const data = g.getImageData(0, 0, size, size).data;
        let visible = false;
        for (let i = 3; i < data.length; i += 4) {
          if (data[i] > 0) { visible = true; break; }
        }
        if (!visible) continue;
        let bin = '';
        for (let i = 0; i < data.length; i++) bin += String.fromCharCode(data[i]);
        return JSON.stringify({ rgba: btoa(bin) });
      } catch (_) {}
    }
    return none();
  } catch (_) {
    return JSON.stringify({ none: true });
  }
})()"#;

fn link_hit_script(x: f32, y: f32) -> String {
    format!(
        r#"(() => {{ const el = document.elementFromPoint({x}, {y}); if (!el || !el.closest) return ''; const a = el.closest('a[href]'); if (!a || !a.href) return ''; const list = Array.from(a.getClientRects ? a.getClientRects() : []); const src = list.length ? list : [a.getBoundingClientRect()]; const rects = src.filter((r) => r && r.width > 0 && r.height > 0).map((r) => [r.x, r.y, r.width, r.height]); return JSON.stringify({{ href: a.href, rects: rects }}); }})()"#
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuEntry {
    Back,
    Reload,
    CopyLink,
    OpenLink,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuNav {
    Next,
    Prev,
    First,
    Last,
}

fn menu_enabled_entries(can_back: bool, can_reload: bool, link: Option<&str>) -> Vec<MenuEntry> {
    let mut out = Vec::new();
    if can_back {
        out.push(MenuEntry::Back);
    }
    if can_reload {
        out.push(MenuEntry::Reload);
    }
    if let Some(href) = link {
        out.push(MenuEntry::CopyLink);
        if is_http_url(href) {
            out.push(MenuEntry::OpenLink);
        }
    }
    out
}

fn clamp_menu_focus(current: Option<MenuEntry>, enabled: &[MenuEntry]) -> Option<MenuEntry> {
    match current {
        Some(entry) if enabled.contains(&entry) => Some(entry),
        _ => enabled.first().copied(),
    }
}

fn menu_focus_step(
    current: Option<MenuEntry>,
    enabled: &[MenuEntry],
    nav: MenuNav,
) -> Option<MenuEntry> {
    if enabled.is_empty() {
        return None;
    }
    match nav {
        MenuNav::First => Some(enabled[0]),
        MenuNav::Last => enabled.last().copied(),
        MenuNav::Next => match current.and_then(|c| enabled.iter().position(|e| *e == c)) {
            Some(i) => Some(enabled[(i + 1) % enabled.len()]),
            None => Some(enabled[0]),
        },
        MenuNav::Prev => match current.and_then(|c| enabled.iter().position(|e| *e == c)) {
            Some(i) => Some(enabled[(i + enabled.len() - 1) % enabled.len()]),
            None => enabled.last().copied(),
        },
    }
}

fn cycle_focus_id(
    current: Option<egui::Id>,
    items: &[egui::Id],
    backwards: bool,
) -> Option<egui::Id> {
    if items.is_empty() {
        return None;
    }
    let pos = current.and_then(|c| items.iter().position(|id| *id == c));
    let idx = match pos {
        Some(i) if backwards => (i + items.len() - 1) % items.len(),
        Some(i) => (i + 1) % items.len(),
        None if backwards => items.len() - 1,
        None => 0,
    };
    Some(items[idx])
}

fn draw_focus_ring(painter: &egui::Painter, rect: Rect) {
    painter.rect_stroke(
        rect.expand(1.5),
        3.0,
        egui::Stroke::new(2.0, FOCUS_RING_COLOR),
        egui::StrokeKind::Middle,
    );
}

fn apply_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.override_text_color = Some(COLOR_TEXT);
    visuals.panel_fill = COLOR_CHROME;
    visuals.window_fill = COLOR_MENU;
    visuals.window_stroke = Stroke::new(1.0, COLOR_BORDER);
    visuals.extreme_bg_color = COLOR_OMNIBOX;
    visuals.faint_bg_color = Color32::from_rgb(0x22, 0x24, 0x28);
    visuals.selection.bg_fill = Color32::from_rgb(0x2d, 0x4f, 0x82);
    visuals.selection.stroke = Stroke::new(1.0, COLOR_TEXT);
    visuals.widgets.noninteractive.bg_fill = COLOR_CHROME;
    visuals.widgets.noninteractive.weak_bg_fill = COLOR_CHROME;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, COLOR_BORDER);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, COLOR_TEXT);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(6);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(0x30, 0x33, 0x39);
    visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(0x30, 0x33, 0x39);
    visuals.widgets.inactive.bg_stroke = Stroke::NONE;
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, COLOR_TEXT);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(6);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(0x3b, 0x3f, 0x46);
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x3b, 0x3f, 0x46);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, COLOR_BORDER);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, COLOR_TEXT);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(6);
    visuals.widgets.active.bg_fill = Color32::from_rgb(0x46, 0x4a, 0x52);
    visuals.widgets.active.weak_bg_fill = Color32::from_rgb(0x46, 0x4a, 0x52);
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, COLOR_BORDER);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, COLOR_TEXT);
    visuals.widgets.active.corner_radius = CornerRadius::same(6);
    visuals.widgets.open.bg_fill = Color32::from_rgb(0x3b, 0x3f, 0x46);
    visuals.widgets.open.weak_bg_fill = Color32::from_rgb(0x3b, 0x3f, 0x46);
    visuals.widgets.open.bg_stroke = Stroke::new(1.0, COLOR_BORDER);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0, COLOR_TEXT);
    visuals.widgets.open.corner_radius = CornerRadius::same(6);
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.set_visuals(visuals);
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(6.0, 4.0);
        style.spacing.button_padding = egui::vec2(8.0, 4.0);
        style.spacing.window_margin = Margin::same(6);
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Glyph {
    Back,
    Forward,
    Reload,
    Stop,
    Bookmark,
    Menu,
    Plus,
}

#[derive(Clone)]
struct Icons {
    back: TextureHandle,
    forward: TextureHandle,
    reload: TextureHandle,
    stop: TextureHandle,
    bookmark: TextureHandle,
    bookmark_filled: TextureHandle,
    menu: TextureHandle,
    close: TextureHandle,
    plus: TextureHandle,
}

fn decode_icon(bytes: &[u8]) -> ColorImage {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().expect("embedded icon png");
    let mut buf = vec![0; reader.output_buffer_size().expect("icon buffer")];
    let info = reader.next_frame(&mut buf).expect("icon frame");
    assert_eq!(info.color_type, png::ColorType::Rgba);
    assert_eq!(info.bit_depth, png::BitDepth::Eight);
    ColorImage::from_rgba_unmultiplied(
        [info.width as usize, info.height as usize],
        &buf[..info.buffer_size()],
    )
}

impl Icons {
    fn load(ctx: &egui::Context) -> Self {
        let load = |name: &str, bytes: &[u8]| {
            ctx.load_texture(
                format!("icon-{name}"),
                decode_icon(bytes),
                TextureOptions::LINEAR,
            )
        };
        Self {
            back: load("back", include_bytes!("../assets/icons/back.png")),
            forward: load("forward", include_bytes!("../assets/icons/forward.png")),
            reload: load("reload", include_bytes!("../assets/icons/reload.png")),
            stop: load("stop", include_bytes!("../assets/icons/stop.png")),
            bookmark: load("bookmark", include_bytes!("../assets/icons/bookmark.png")),
            bookmark_filled: load(
                "bookmark_filled",
                include_bytes!("../assets/icons/bookmark_filled.png"),
            ),
            menu: load("menu", include_bytes!("../assets/icons/menu.png")),
            close: load("close", include_bytes!("../assets/icons/close.png")),
            plus: load("plus", include_bytes!("../assets/icons/plus.png")),
        }
    }

    fn texture(&self, glyph: Glyph, filled: bool) -> &TextureHandle {
        match glyph {
            Glyph::Back => &self.back,
            Glyph::Forward => &self.forward,
            Glyph::Reload => &self.reload,
            Glyph::Stop => &self.stop,
            Glyph::Bookmark if filled => &self.bookmark_filled,
            Glyph::Bookmark => &self.bookmark,
            Glyph::Menu => &self.menu,
            Glyph::Plus => &self.plus,
        }
    }
}

fn icon_button(
    ui: &mut egui::Ui,
    icons: &Icons,
    glyph: Glyph,
    enabled: bool,
    active: bool,
    tooltip: &str,
    size: f32,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(size, size),
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    let hovered = enabled && resp.hovered();
    if active || hovered {
        let bg = if active {
            Color32::from_rgb(0x3a, 0x3e, 0x46)
        } else {
            COLOR_TAB_HOVER
        };
        ui.painter().rect_filled(rect.shrink(2.0), 7.0, bg);
    }
    let color = if !enabled {
        COLOR_ICON_DISABLED
    } else if active && glyph == Glyph::Bookmark {
        COLOR_ACCENT
    } else {
        COLOR_ICON
    };
    let tex = icons.texture(glyph, active && glyph == Glyph::Bookmark);
    let icon_rect = Rect::from_center_size(rect.center(), egui::vec2(ICON_PX, ICON_PX));
    ui.painter().image(
        tex.id(),
        icon_rect,
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        color,
    );
    let resp = if enabled {
        resp.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        resp
    };
    if tooltip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tooltip)
    }
}

fn is_landing_url(url: &str) -> bool {
    url.is_empty() || url == "about:blank"
}

fn display_url(url: &str) -> String {
    if is_landing_url(url) {
        String::new()
    } else {
        url.to_string()
    }
}

struct LandingCard {
    title: String,
    url: String,
    host: String,
    favicon: Option<TextureHandle>,
}

fn landing_cards(
    bookmarks: &[Bookmark],
    history: &[HistoryEntry],
    favicons: &FaviconCache,
    max: usize,
) -> Vec<LandingCard> {
    let mut cards: Vec<LandingCard> = Vec::new();
    let mut origins: Vec<String> = Vec::new();
    let mut push = |title: &str, url: &str| {
        if cards.len() >= max || !is_http_url(url) {
            return;
        }
        let origin = site_origin(url).unwrap_or_else(|| url.to_string());
        if origins.contains(&origin) {
            return;
        }
        let title = if title.is_empty() {
            url.to_string()
        } else {
            title.to_string()
        };
        let host = origin
            .split("://")
            .nth(1)
            .unwrap_or(origin.as_str())
            .to_string();
        let favicon = favicons.get(&origin).flatten();
        cards.push(LandingCard {
            title,
            url: url.to_string(),
            host,
            favicon,
        });
        origins.push(origin);
    };
    for b in bookmarks {
        push(&b.title, &b.url);
    }
    for h in history.iter().rev() {
        push(&h.title, &h.url);
    }
    cards
}

fn render_landing(
    ui: &mut egui::Ui,
    rect: Rect,
    query: &mut String,
    search_id: egui::Id,
    cards: &[LandingCard],
    navigate: &mut Option<String>,
) {
    let width = (rect.width() - 48.0).clamp(280.0, 620.0);
    let max_rect = Rect::from_center_size(rect.center(), egui::vec2(width, rect.height()));
    let mut submit = false;
    ui.scope_builder(egui::UiBuilder::new().max_rect(max_rect), |ui| {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space((rect.height() * 0.16).clamp(32.0, 130.0));
                    ui.label(
                        egui::RichText::new("bloodline")
                            .size(36.0)
                            .color(COLOR_TEXT),
                    );
                    ui.add_space(20.0);
                    let search_w = width.min(560.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(search_w, 46.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            egui::Frame::new()
                                .fill(COLOR_OMNIBOX)
                                .stroke(Stroke::new(1.0, COLOR_BORDER))
                                .corner_radius(23.0)
                                .inner_margin(Margin {
                                    left: 18,
                                    right: 18,
                                    top: 0,
                                    bottom: 0,
                                })
                                .show(ui, |ui| {
                                    let inner_w = ui.available_width();
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(inner_w, 44.0),
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            let resp = ui.add(
                                                egui::TextEdit::singleline(query)
                                                    .id(search_id)
                                                    .frame(egui::Frame::NONE)
                                                    .margin(Margin::same(0))
                                                    .font(egui::FontId::proportional(16.0))
                                                    .text_color(COLOR_TEXT)
                                                    .desired_width(f32::INFINITY)
                                                    .hint_text(
                                                        egui::RichText::new(
                                                            "search or enter address",
                                                        )
                                                        .color(COLOR_MUTED),
                                                    ),
                                            );
                                            if resp.lost_focus()
                                                && ui.input(|i| i.key_pressed(Key::Enter))
                                            {
                                                submit = true;
                                            }
                                        },
                                    );
                                });
                        },
                    );
                    if !cards.is_empty() {
                        ui.add_space(30.0);
                        ui.label(
                            egui::RichText::new("shortcuts")
                                .size(11.5)
                                .color(COLOR_MUTED),
                        );
                        ui.add_space(10.0);
                        let cols = if search_w < 420.0 { 2 } else { 3 };
                        let gap = 10.0;
                        let card_w = (search_w - gap * (cols as f32 - 1.0)) / cols as f32;
                        egui::Grid::new("landing-shortcuts")
                            .num_columns(cols)
                            .spacing([gap, gap])
                            .show(ui, |ui| {
                                for (i, card) in cards.iter().enumerate() {
                                    let (card_rect, resp) = ui.allocate_exact_size(
                                        egui::vec2(card_w, 56.0),
                                        egui::Sense::click(),
                                    );
                                    let hovered = resp.hovered();
                                    let painter = ui.painter();
                                    let bg = if hovered {
                                        Color32::from_rgb(0x2a, 0x2e, 0x34)
                                    } else {
                                        Color32::from_rgb(0x21, 0x24, 0x29)
                                    };
                                    painter.rect_filled(card_rect, 10.0, bg);
                                    painter.rect_stroke(
                                        card_rect,
                                        10.0,
                                        Stroke::new(1.0, Color32::from_rgb(0x2f, 0x33, 0x3a)),
                                        egui::StrokeKind::Inside,
                                    );
                                    let icon_rect = Rect::from_center_size(
                                        pos2(card_rect.left() + 27.0, card_rect.center().y),
                                        egui::vec2(20.0, 20.0),
                                    );
                                    if let Some(tex) = &card.favicon {
                                        painter.image(
                                            tex.id(),
                                            icon_rect,
                                            Rect::from_min_max(
                                                pos2(0.0, 0.0),
                                                pos2(1.0, 1.0),
                                            ),
                                            Color32::WHITE,
                                        );
                                    } else {
                                        painter.circle_filled(
                                            icon_rect.center(),
                                            10.0,
                                            Color32::from_rgb(0x33, 0x38, 0x40),
                                        );
                                        let letter = card
                                            .title
                                            .chars()
                                            .find(|c| c.is_alphanumeric())
                                            .unwrap_or('?')
                                            .to_ascii_uppercase()
                                            .to_string();
                                        painter.text(
                                            icon_rect.center(),
                                            egui::Align2::CENTER_CENTER,
                                            letter,
                                            egui::FontId::proportional(11.0),
                                            COLOR_MUTED,
                                        );
                                    }
                                    let title_x = card_rect.left() + 48.0;
                                    let max_text_w =
                                        (card_rect.right() - 10.0 - title_x).max(20.0);
                                    let title_g = fit_galley(
                                        ui,
                                        &card.title,
                                        &egui::FontId::proportional(13.0),
                                        COLOR_TEXT,
                                        max_text_w,
                                    );
                                    let host_g = fit_galley(
                                        ui,
                                        &card.host,
                                        &egui::FontId::proportional(11.0),
                                        COLOR_MUTED,
                                        max_text_w,
                                    );
                                    let center_y = card_rect.center().y;
                                    painter.galley(
                                        pos2(title_x, center_y - 13.0),
                                        title_g,
                                        COLOR_TEXT,
                                    );
                                    painter.galley(
                                        pos2(title_x, center_y + 2.0),
                                        host_g,
                                        COLOR_MUTED,
                                    );
                                    let resp = resp
                                        .on_hover_cursor(CursorIcon::PointingHand)
                                        .on_hover_text(card.url.clone());
                                    if resp.clicked() {
                                        *navigate = Some(card.url.clone());
                                    }
                                    if (i + 1) % cols == 0 {
                                        ui.end_row();
                                    }
                                }
                            });
                    }
                });
            });
    });
    if submit {
        if !query.trim().is_empty() {
            *navigate = Some(query.trim().to_string());
        }
        query.clear();
    }
}

fn fit_galley(
    ui: &egui::Ui,
    text: &str,
    font: &egui::FontId,
    color: Color32,
    max_w: f32,
) -> std::sync::Arc<egui::Galley> {
    let full = ui
        .painter()
        .layout_no_wrap(text.to_string(), font.clone(), color);
    if full.size().x <= max_w || text.is_empty() {
        return full;
    }
    let total = text.chars().count();
    let mut lo = 0;
    let mut hi = total;
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let candidate: String = text.chars().take(mid).collect::<String>() + "…";
        let w = ui
            .painter()
            .layout_no_wrap(candidate, font.clone(), color)
            .size()
            .x;
        if w <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let text: String = text.chars().take(lo).collect::<String>() + "…";
    ui.painter().layout_no_wrap(text, font.clone(), color)
}

fn chrome_menu_item(ui: &mut egui::Ui, label: &str, shortcut: &str, width: f32) -> bool {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 28.0), egui::Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, 6.0, Color32::from_rgb(0x34, 0x37, 0x3d));
    }
    let font = egui::FontId::proportional(12.5);
    ui.painter().text(
        pos2(rect.left() + 10.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        font.clone(),
        COLOR_TEXT,
    );
    if !shortcut.is_empty() {
        ui.painter().text(
            pos2(rect.right() - 10.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            shortcut,
            egui::FontId::proportional(11.0),
            COLOR_MUTED,
        );
    }
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    resp.clicked()
}

fn parse_rects(value: Option<&Value>) -> Vec<[f32; 4]> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let coords = item.as_array()?;
            if coords.len() != 4 {
                return None;
            }
            let mut out = [0.0f32; 4];
            for (slot, coord) in out.iter_mut().zip(coords) {
                *slot = coord.as_f64()? as f32;
                if !slot.is_finite() {
                    return None;
                }
            }
            (out[2] > 0.0 && out[3] > 0.0).then_some(out)
        })
        .collect()
}

#[derive(Debug, PartialEq)]
struct CopyPayload {
    text: String,
    rects: Vec<[f32; 4]>,
}

fn parse_copy_payload(raw: &str) -> CopyPayload {
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(map)) => match map.get("text").and_then(Value::as_str) {
            Some(text) => CopyPayload {
                text: text.to_string(),
                rects: if text.is_empty() {
                    Vec::new()
                } else {
                    parse_rects(map.get("rects"))
                },
            },
            None => CopyPayload {
                text: String::new(),
                rects: Vec::new(),
            },
        },
        // an old plain-string probe or malformed payload copies the raw selection as before
        _ => CopyPayload {
            text: raw.to_string(),
            rects: Vec::new(),
        },
    }
}

fn parse_link_hit(raw: &str) -> Option<(String, Vec<[f32; 4]>)> {
    let value = serde_json::from_str::<Value>(raw).ok()?;
    let href = value
        .get("href")?
        .as_str()
        .filter(|s| !s.is_empty())?
        .to_string();
    Some((href, parse_rects(value.get("rects"))))
}

fn favicon_origin(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or(authority);
    if host.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{}", host.to_ascii_lowercase()))
}

enum FaviconOutcome {
    Icon(ColorImage),
    None,
    Invalid,
}

fn parse_favicon_payload(raw: &str) -> FaviconOutcome {
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return FaviconOutcome::Invalid;
    };
    if value.get("none").and_then(Value::as_bool) == Some(true) {
        return FaviconOutcome::None;
    }
    let Some(encoded) = value.get("rgba").and_then(Value::as_str) else {
        return FaviconOutcome::Invalid;
    };
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded) else {
        return FaviconOutcome::Invalid;
    };
    if bytes.len() != FAVICON_SIZE * FAVICON_SIZE * 4 {
        return FaviconOutcome::Invalid;
    }
    let image = ColorImage::from_rgba_unmultiplied([FAVICON_SIZE, FAVICON_SIZE], &bytes);
    if !image.pixels().iter().any(|p| p.a() > 0) {
        return FaviconOutcome::None;
    }
    FaviconOutcome::Icon(image)
}

struct FaviconCache {
    entries: HashMap<String, Option<TextureHandle>>,
    order: VecDeque<String>,
}

impl FaviconCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(&self, origin: &str) -> Option<Option<TextureHandle>> {
        self.entries.get(origin).cloned()
    }

    fn insert(&mut self, origin: String, tex: Option<TextureHandle>) {
        if let Some(slot) = self.entries.get_mut(&origin) {
            *slot = tex;
            return;
        }
        while self.entries.len() >= FAVICON_CACHE_MAX {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
        self.order.push_back(origin.clone());
        self.entries.insert(origin, tex);
    }
}

struct FaviconProbe {
    tab: TabId,
    origin: String,
}

fn css_rect_to_screen(r: [f32; 4], rect: Rect, css_w: f32, css_h: f32) -> Option<Rect> {
    if css_w <= 0.0 || css_h <= 0.0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return None;
    }
    if !r.iter().all(|v| v.is_finite()) || r[2] <= 0.0 || r[3] <= 0.0 {
        return None;
    }
    let sx = rect.width() / css_w;
    let sy = rect.height() / css_h;
    let min = pos2(rect.min.x + r[0] * sx, rect.min.y + r[1] * sy);
    let max = pos2(min.x + r[2] * sx, min.y + r[3] * sy);
    Some(Rect::from_min_max(min, max))
}

/// Removes plain Tab presses before egui sees them: egui's own focus navigation would otherwise walk
/// invisible chrome widgets, or drop the page on the first Tab that enters it.
fn take_page_tab_events(events: &mut Vec<Event>) -> Vec<(Modifiers, bool)> {
    let mut taken = Vec::new();
    events.retain(|ev| match ev {
        Event::Key {
            key: Key::Tab,
            pressed: true,
            modifiers,
            repeat,
            ..
        } if !modifiers.ctrl && !modifiers.alt && !modifiers.command => {
            taken.push((*modifiers, *repeat));
            false
        }
        _ => true,
    });
    taken
}

/// Clears the visible menu and any in-flight link probe, so a late probe result cannot reopen it.
fn reset_context_menu(menu: &mut Option<ContextMenu>, probe: &mut Option<(u64, Pos2)>) {
    *menu = None;
    *probe = None;
}

/// Opens a menu for a probe result only when that exact probe is still the pending one.
fn ctx_probe_result(
    probe: &mut Option<(u64, Pos2)>,
    tag: u64,
    link: Option<String>,
    link_rects: Vec<[f32; 4]>,
    enabled: &[MenuEntry],
) -> Option<ContextMenu> {
    match *probe {
        Some((pending, pos)) if pending == tag => {
            *probe = None;
            Some(ContextMenu {
                pos,
                link,
                link_rects,
                rect: Rect::NOTHING,
                focused: enabled.first().copied(),
            })
        }
        _ => None,
    }
}
const FIND_CLEAR_SCRIPT: &str = "(() => { window.__blf = null; const s = window.getSelection(); if (s) s.removeAllRanges(); return ''; })()";

#[derive(Clone)]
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
    favicon: Option<TextureHandle>,
    favicon_origin: Option<String>,
    favicon_due: Option<Instant>,
    favicon_deadline: Option<Instant>,
    favicon_tries: u8,
    css_w: f32,
    css_h: f32,
    zoom: f32,
    hist_index: i64,
    hist_len: i64,
    loading: bool,
    load_error: Option<String>,
}

struct TabView {
    id: TabId,
    label: String,
    active: bool,
    favicon: Option<TextureHandle>,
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

struct ContextMenu {
    pos: Pos2,
    link: Option<String>,
    link_rects: Vec<[f32; 4]>,
    rect: Rect,
    focused: Option<MenuEntry>,
}

struct CopyOverlay {
    tab: TabId,
    rects: Vec<[f32; 4]>,
    until: Instant,
}

struct DialogPass {
    action: Option<(bool, Option<String>)>,
    #[cfg(test)]
    controls: Vec<egui::Id>,
}

enum MenuAction {
    Back,
    Reload,
    CopyLink(String),
    OpenLink(String),
}

fn dialog_pass(
    ctx: &egui::Context,
    dialog: &mut DialogState,
    pending_tabs: &[Modifiers],
) -> DialogPass {
    let (esc, enter) = ctx.input(|i| (i.key_pressed(Key::Escape), i.key_pressed(Key::Enter)));
    let mut action: Option<(bool, Option<String>)> = None;
    let mut controls: Vec<egui::Id> = Vec::new();
    egui::Modal::new(egui::Id::unique("bloodline-dialog")).show(ctx, |ui| {
        ui.set_max_width(440.0);
        let title = match dialog.kind.as_str() {
            "confirm" => "Confirm",
            "prompt" => "Prompt",
            "beforeunload" => "Leave site?",
            _ => "Alert",
        };
        ui.heading(title);
        ui.add_space(8.0);
        if dialog.kind == "beforeunload" {
            ui.label(if dialog.message.is_empty() {
                "Leave this page?".to_string()
            } else {
                dialog.message.clone()
            });
        } else if !dialog.message.is_empty() {
            ui.label(&dialog.message);
        }
        ui.add_space(8.0);
        let mut initial_target: Option<egui::Id> = None;
        if dialog.kind == "prompt" {
            let resp =
                ui.add(egui::TextEdit::singleline(&mut dialog.input).desired_width(f32::INFINITY));
            controls.push(resp.id);
            initial_target = Some(resp.id);
            ui.add_space(8.0);
        }
        let mut default_button: Option<egui::Id> = None;
        ui.horizontal(|ui| {
            let add_button = |ui: &mut egui::Ui, controls: &mut Vec<egui::Id>, label: &str| {
                let resp = ui.button(label);
                controls.push(resp.id);
                if resp.has_focus() {
                    draw_focus_ring(ui.painter(), resp.rect);
                }
                resp
            };
            match dialog.kind.as_str() {
                "alert" => {
                    let ok = add_button(ui, &mut controls, "OK");
                    default_button = Some(ok.id);
                    if ok.clicked() {
                        action = Some((true, None));
                    }
                }
                "beforeunload" => {
                    let leave = add_button(ui, &mut controls, "Leave");
                    let stay = add_button(ui, &mut controls, "Stay");
                    default_button = Some(stay.id);
                    if leave.clicked() {
                        action = Some((true, None));
                    }
                    if stay.clicked() {
                        action = Some((false, None));
                    }
                }
                "prompt" => {
                    let ok = add_button(ui, &mut controls, "OK");
                    let cancel = add_button(ui, &mut controls, "Cancel");
                    if ok.clicked() {
                        action = Some((true, Some(dialog.input.clone())));
                    }
                    if cancel.clicked() {
                        action = Some((false, None));
                    }
                }
                _ => {
                    let ok = add_button(ui, &mut controls, "OK");
                    let cancel = add_button(ui, &mut controls, "Cancel");
                    default_button = Some(cancel.id);
                    if ok.clicked() {
                        action = Some((true, None));
                    }
                    if cancel.clicked() {
                        action = Some((false, None));
                    }
                }
            }
        });
        if !dialog.focus_init {
            // prompt keeps its text input; alert defaults to OK, confirm to Cancel, beforeunload to Stay
            if let Some(id) = initial_target.or(default_button) {
                ui.ctx().memory_mut(|m| m.request_focus(id));
            }
            dialog.focus_init = true;
        }
    });
    if action.is_none() && (enter || esc) {
        action = match dialog.kind.as_str() {
            "alert" => Some((true, None)),
            "prompt" if enter => Some((true, Some(dialog.input.clone()))),
            _ => Some((false, None)),
        };
    }
    if action.is_none() {
        let before = ctx.memory(|m| m.focused());
        let mut target = before;
        for modifiers in pending_tabs {
            target = cycle_focus_id(target, &controls, modifiers.shift);
        }
        if target != before
            && let Some(id) = target
        {
            ctx.memory_mut(|m| m.request_focus(id));
        }
    }
    if let Some(focused) = ctx.memory(|m| m.focused())
        && controls.contains(&focused)
    {
        ctx.memory_mut(|m| {
            m.set_focus_lock_filter(
                focused,
                egui::EventFilter {
                    tab: true,
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    escape: true,
                },
            );
        });
    }
    DialogPass {
        action,
        #[cfg(test)]
        controls,
    }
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
    copy_tag: Option<(TabId, u64)>,
    copy_overlay: Option<CopyOverlay>,
    dialog: Option<DialogState>,
    closed: Vec<ClosedTab>,
    reopen_zoom: Option<f32>,
    restore_zooms: Vec<f32>,
    restore_active: Option<usize>,
    restore_remaining: usize,
    context_menu: Option<ContextMenu>,
    ctx_probe: Option<(u64, Pos2)>,
    favicons: FaviconCache,
    favicon_probes: HashMap<u64, FaviconProbe>,
    pending_page_tabs: Vec<(Modifiers, bool)>,
    pending_dialog_tabs: Vec<Modifiers>,
    notice: Option<(String, Instant)>,
    page_was_focused: bool,
    refocus_page: bool,
    perf: PerfCounter,
    perf_shown: Option<Usage>,
    menu_open: bool,
    icons: Icons,
    landing_query: String,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        tx: UnboundedSender<Cmd>,
        rx: Receiver<CdpEvent>,
        initial_url: Option<String>,
        data_dir: std::path::PathBuf,
    ) -> Self {
        apply_theme(&cc.egui_ctx);
        let icons = Icons::load(&cc.egui_ctx);
        let store = Store::open(data_dir);
        let downloads: Vec<DownloadItem> = store
            .downloads
            .iter()
            .map(|d| DownloadItem {
                guid: String::new(),
                filename: d.filename.clone(),
                received: d.received,
                total: d.total,
                state: d.state.clone(),
                path: (!d.path.is_empty()).then(|| d.path.clone()),
            })
            .collect();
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
            store,
            show_side_panel: false,
            downloads,
            find: FindState {
                open: false,
                query: String::new(),
                status: String::new(),
                tag: None,
            },
            next_eval_tag: 1,
            copy_tag: None,
            copy_overlay: None,
            dialog: None,
            closed: Vec::new(),
            reopen_zoom: None,
            restore_zooms: Vec::new(),
            restore_active: None,
            restore_remaining: 0,
            context_menu: None,
            ctx_probe: None,
            favicons: FaviconCache::new(),
            favicon_probes: HashMap::new(),
            pending_page_tabs: Vec::new(),
            pending_dialog_tabs: Vec::new(),
            notice: None,
            page_was_focused: false,
            refocus_page: false,
            perf: PerfCounter::new(),
            perf_shown: None,
            menu_open: false,
            icons,
            landing_query: String::new(),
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

    fn invalidate_context_menu(&mut self) {
        reset_context_menu(&mut self.context_menu, &mut self.ctx_probe);
    }

    fn invalidate_copy(&mut self) {
        self.copy_tag = None;
        self.copy_overlay = None;
    }

    fn sync_favicon(&mut self, tab_id: &str, url_changed: bool) {
        let now = Instant::now();
        let Some(index) = self.tabs.iter().position(|t| t.id == tab_id) else {
            return;
        };
        let url = self.tabs[index].url.clone();
        let failed = self.tabs[index].load_error.is_some();
        let origin = if failed { None } else { favicon_origin(&url) };
        if url_changed {
            let tab = &mut self.tabs[index];
            tab.favicon_tries = 0;
            tab.favicon_due = None;
            tab.favicon_deadline = None;
        }
        let Some(origin) = origin else {
            let tab = &mut self.tabs[index];
            tab.favicon = None;
            tab.favicon_origin = None;
            tab.favicon_due = None;
            tab.favicon_deadline = None;
            return;
        };
        if self.tabs[index].favicon_origin.as_deref() != Some(origin.as_str()) {
            let tab = &mut self.tabs[index];
            tab.favicon = None;
            tab.favicon_origin = Some(origin.clone());
            tab.favicon_due = None;
            tab.favicon_deadline = None;
        }
        if let Some(cached) = self.favicons.get(&origin) {
            let tab = &mut self.tabs[index];
            tab.favicon = cached;
            tab.favicon_due = None;
            tab.favicon_deadline = None;
            return;
        }
        let tab = &mut self.tabs[index];
        if tab.favicon_tries >= FAVICON_MAX_TRIES {
            tab.favicon_due = None;
            return;
        }
        let deadline = *tab.favicon_deadline.get_or_insert(now + FAVICON_MAX_WAIT);
        tab.favicon_due = Some((now + FAVICON_SETTLE).min(deadline));
    }

    fn pump_favicons(&mut self) {
        if !self.connected {
            return;
        }
        let now = Instant::now();
        let due: Vec<(TabId, String)> = self
            .tabs
            .iter()
            .filter_map(|t| {
                let due = t.favicon_due?;
                if now < due || t.load_error.is_some() {
                    return None;
                }
                let origin = favicon_origin(&t.url)?;
                Some((t.id.clone(), origin))
            })
            .collect();
        for (id, origin) in due {
            let Some(index) = self.tabs.iter().position(|t| t.id == id) else {
                continue;
            };
            if self.tabs[index].favicon_due.is_none()
                || self.tabs[index].favicon_origin.as_deref() != Some(origin.as_str())
            {
                continue;
            }
            if let Some(cached) = self.favicons.get(&origin) {
                let tab = &mut self.tabs[index];
                tab.favicon = cached;
                tab.favicon_due = None;
                tab.favicon_deadline = None;
                continue;
            }
            if self
                .favicon_probes
                .values()
                .any(|p| p.origin.as_str() == origin.as_str())
            {
                continue;
            }
            let tab = &mut self.tabs[index];
            if tab.favicon_tries >= FAVICON_MAX_TRIES {
                tab.favicon_due = None;
                continue;
            }
            tab.favicon_tries += 1;
            tab.favicon_due = None;
            let tag = self.next_eval_tag;
            self.next_eval_tag += 1;
            self.favicon_probes.insert(
                tag,
                FaviconProbe {
                    tab: id.clone(),
                    origin,
                },
            );
            self.send(Cmd::Eval {
                tab: id,
                tag,
                script: FAVICON_SCRIPT.to_string(),
            });
        }
    }

    fn apply_favicon(&mut self, origin: &str, tex: Option<TextureHandle>) {
        for tab in self.tabs.iter_mut() {
            if tab.load_error.is_none() && favicon_origin(&tab.url).as_deref() == Some(origin) {
                tab.favicon = tex.clone();
                tab.favicon_origin = Some(origin.to_string());
                tab.favicon_due = None;
                tab.favicon_deadline = None;
            }
        }
    }

    fn on_favicon_eval(
        &mut self,
        ctx: &egui::Context,
        probe: FaviconProbe,
        error: Option<String>,
        value: Value,
    ) {
        let now = Instant::now();
        let outcome = if error.is_some() {
            FaviconOutcome::Invalid
        } else {
            match value.as_str() {
                Some(raw) => parse_favicon_payload(raw),
                None => FaviconOutcome::Invalid,
            }
        };
        match outcome {
            FaviconOutcome::Icon(image) => {
                let tex = ctx.load_texture(
                    format!("favicon-{}", probe.origin),
                    image,
                    TextureOptions::LINEAR,
                );
                self.favicons
                    .insert(probe.origin.clone(), Some(tex.clone()));
                self.apply_favicon(&probe.origin, Some(tex));
            }
            FaviconOutcome::None => {
                self.favicons.insert(probe.origin.clone(), None);
                self.apply_favicon(&probe.origin, None);
            }
            FaviconOutcome::Invalid => {
                for tab in self.tabs.iter_mut() {
                    if tab.load_error.is_none()
                        && favicon_origin(&tab.url).as_deref() == Some(probe.origin.as_str())
                    {
                        tab.favicon_deadline = None;
                        tab.favicon_due =
                            (tab.favicon_tries < FAVICON_MAX_TRIES).then_some(now + FAVICON_RETRY);
                    }
                }
            }
        }
    }

    fn activate_tab(&mut self, ctx: &egui::Context, id: &str, focus_page: bool) {
        self.invalidate_context_menu();
        self.invalidate_copy();
        self.active = Some(id.to_string());
        self.last_viewport = None;
        self.buttons = 0;
        let landing = self
            .tabs
            .iter()
            .find(|t| t.id == id)
            .is_some_and(|t| is_landing_url(&t.url) && t.load_error.is_none() && !t.loading);
        if let Some(t) = self.tabs.iter().find(|t| t.id == id) {
            self.omnibox = display_url(&t.url);
        }
        self.send(Cmd::Activate {
            tab: id.to_string(),
        });
        if focus_page && !landing {
            ctx.memory_mut(|m| m.request_focus(self.page_id));
        } else {
            ctx.memory_mut(|m| m.request_focus(self.omnibox_id));
        }
    }

    fn new_tab(&mut self, ctx: &egui::Context, url: String, focus_omnibox: bool) {
        if !self.connected {
            return;
        }
        if is_landing_url(&url) {
            self.landing_query.clear();
        }
        self.pending_activate = true;
        self.pending_focus_omnibox = focus_omnibox;
        self.send(Cmd::NewTab { url });
        if focus_omnibox {
            ctx.memory_mut(|m| m.request_focus(self.omnibox_id));
        }
    }

    fn close_tab(&mut self, id: &str) {
        self.invalidate_context_menu();
        self.invalidate_copy();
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
        self.invalidate_context_menu();
        self.invalidate_copy();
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
        self.invalidate_context_menu();
        self.invalidate_copy();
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
        let find_focused = find_open && ctx.memory(|m| m.has_focus(self.find_id));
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
            find_prev,
            find_enter,
            ctrl_equals,
            ctrl_plus,
            ctrl_minus,
            ctrl_zero,
            ctrl_d,
            ctrl_p,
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
                find_focused && i.consume_key(Modifiers::SHIFT, Key::Enter),
                find_focused && i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::CTRL, Key::Equals),
                i.consume_key(Modifiers::CTRL, Key::Plus),
                i.consume_key(Modifiers::CTRL, Key::Minus),
                i.consume_key(Modifiers::CTRL, Key::Num0),
                i.consume_key(Modifiers::CTRL, Key::D),
                i.consume_key(Modifiers::CTRL, Key::P),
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
        if find_enter || find_prev {
            self.run_find(if find_prev { -1 } else { 1 });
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
            self.invalidate_context_menu();
            self.invalidate_copy();
            if let Some(tab) = self.active.clone() {
                self.send(Cmd::Back { tab });
            }
        }
        if online && alt_right {
            self.invalidate_context_menu();
            self.invalidate_copy();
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
        if online && ctrl_p {
            self.print_active_pdf(ctx);
        }
    }

    fn print_active_pdf(&mut self, ctx: &egui::Context) {
        if !self.connected {
            return;
        }
        let Some(tab) = self.active.clone() else {
            return;
        };
        self.notice = Some(("saving pdf".to_string(), Instant::now()));
        ctx.request_repaint_after(NOTICE_DURATION);
        self.send(Cmd::PrintPdf { tab });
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
                            self.invalidate_copy();
                            self.find.tag = None;
                            if let Some(tab) = self.active.clone() {
                                self.send(Cmd::Activate { tab });
                            }
                        }
                    } else if was_connected {
                        self.buttons = 0;
                        self.invalidate_copy();
                        self.find.tag = None;
                        self.dialog = None;
                        self.pending_dialog_tabs.clear();
                        self.invalidate_context_menu();
                        self.favicon_probes.clear();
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
                        favicon: None,
                        favicon_origin: None,
                        favicon_due: None,
                        favicon_deadline: None,
                        favicon_tries: 0,
                        css_w: 0.0,
                        css_h: 0.0,
                        zoom,
                        hist_index: 0,
                        hist_len: 0,
                        loading: false,
                        load_error: None,
                    });
                    self.sync_favicon(&id, true);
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
                            favicon: None,
                            favicon_origin: None,
                            favicon_due: None,
                            favicon_deadline: None,
                            favicon_tries: 0,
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
                    self.pending_dialog_tabs.clear();
                    self.invalidate_copy();
                    self.favicon_probes.clear();
                    self.restoring = false;
                    self.restore_deadline = None;
                    self.tabs = restored;
                    let restored_ids: Vec<TabId> = self.tabs.iter().map(|t| t.id.clone()).collect();
                    for id in &restored_ids {
                        self.sync_favicon(id, true);
                    }
                    self.active = active
                        .filter(|id| self.tabs.iter().any(|t| &t.id == id))
                        .or_else(|| self.tabs.first().map(|t| t.id.clone()));
                    self.last_viewport = None;
                    self.buttons = 0;
                    self.pending_activate = false;
                    self.pending_focus_omnibox = false;
                    if let Some(tab) = self.active.clone() {
                        if let Some(t) = self.tabs.iter().find(|t| t.id == tab) {
                            self.omnibox = display_url(&t.url);
                        }
                        self.send(Cmd::Activate { tab });
                    }
                }
                CdpEvent::TargetUpdated { id, url, title } => {
                    let placeholder = (url.is_empty() || url == "about:blank")
                        && (title.is_empty() || title == "about:blank");
                    let navigated = self
                        .tabs
                        .iter()
                        .find(|t| t.id == id)
                        .is_some_and(|t| t.url != url);
                    let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) else {
                        continue;
                    };
                    if placeholder && t.load_error.is_some() {
                        continue;
                    }
                    t.url = url.clone();
                    t.title = title.clone();
                    t.load_error = None;
                    if navigated {
                        self.invalidate_context_menu();
                        if self.active.as_deref() == Some(id.as_str()) {
                            self.invalidate_copy();
                        }
                    }
                    self.store.record(&url, &title);
                    self.store.flush();
                    if self.active.as_deref() == Some(id.as_str())
                        && !ctx.memory(|m| m.has_focus(self.omnibox_id))
                    {
                        self.omnibox = display_url(&url);
                    }
                    self.sync_favicon(&id, navigated);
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
                    if let Some(d) = self.downloads.iter().find(|d| d.guid == guid).cloned()
                        && matches!(d.state.as_str(), "completed" | "canceled" | "interrupted")
                        && let Some(path) = d.path.as_deref()
                        && self
                            .store
                            .record_download(&d.filename, path, d.received, d.total, &d.state)
                    {
                        self.store.flush();
                    }
                }
                CdpEvent::Eval { tag, value, error } => {
                    let copy_for = match &self.copy_tag {
                        Some((tab, pending)) if *pending == tag => Some(tab.clone()),
                        _ => None,
                    };
                    if let Some(tab) = copy_for {
                        self.copy_tag = None;
                        self.copy_overlay = None;
                        match (error, value.as_str()) {
                            (Some(e), _) => self.last_error = Some(format!("copy failed: {e}")),
                            (None, Some(raw)) => {
                                let payload = parse_copy_payload(raw);
                                if payload.text.is_empty() {
                                    self.notice =
                                        Some(("nothing selected".to_string(), Instant::now()));
                                    ctx.request_repaint_after(NOTICE_DURATION);
                                } else {
                                    let chars = payload.text.chars().count();
                                    ctx.copy_text(payload.text);
                                    self.notice =
                                        Some((format!("copied {chars} chars"), Instant::now()));
                                    ctx.request_repaint_after(NOTICE_DURATION);
                                    if self.active.as_deref() == Some(tab.as_str()) {
                                        self.copy_overlay = Some(CopyOverlay {
                                            tab,
                                            rects: payload.rects,
                                            until: Instant::now() + COPY_OVERLAY_DURATION,
                                        });
                                        ctx.request_repaint_after(COPY_OVERLAY_DURATION);
                                    }
                                }
                            }
                            (None, None) => {
                                self.notice =
                                    Some(("nothing selected".to_string(), Instant::now()));
                                ctx.request_repaint_after(NOTICE_DURATION);
                            }
                        }
                    } else if self.find.tag == Some(tag) {
                        self.find.tag = None;
                        if let Some(e) = error {
                            self.find.status = "find failed".to_string();
                            self.last_error = Some(format!("find failed: {e}"));
                        } else {
                            self.find.status = parse_find_status(value.as_str().unwrap_or("0 0"));
                        }
                    } else if let Some(probe) = self.favicon_probes.remove(&tag) {
                        self.on_favicon_eval(ctx, probe, error, value);
                    } else {
                        let hit = if error.is_none() {
                            value
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .and_then(parse_link_hit)
                        } else {
                            None
                        };
                        let (link, link_rects) = match hit {
                            Some((href, rects)) => (Some(href), rects),
                            None => (None, Vec::new()),
                        };
                        let can_back = self.active_tab().is_some_and(|t| t.hist_index > 0);
                        let enabled = menu_enabled_entries(
                            can_back,
                            self.connected && self.active.is_some(),
                            link.as_deref(),
                        );
                        // a probe invalidated by a tab switch, navigation, close or dialog has no pending tag left
                        if let Some(menu) =
                            ctx_probe_result(&mut self.ctx_probe, tag, link, link_rects, &enabled)
                            && self.connected
                        {
                            self.context_menu = Some(menu);
                        }
                    }
                }
                CdpEvent::TargetDestroyed { id } => {
                    self.invalidate_context_menu();
                    if self.active.as_deref() == Some(id.as_str()) {
                        self.invalidate_copy();
                    }
                    self.favicon_probes.retain(|_, probe| probe.tab != id);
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
                    self.sync_favicon(&id, true);
                    if self.active.as_deref() == Some(id.as_str()) {
                        self.invalidate_copy();
                        if !ctx.memory(|m| m.has_focus(self.omnibox_id)) {
                            self.omnibox = display_url(&url);
                        }
                    }
                }
                CdpEvent::Loading { id, loading } => {
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                        t.loading = loading;
                    }
                    if !loading {
                        self.sync_favicon(&id, false);
                    }
                }
                CdpEvent::DialogOpened {
                    kind,
                    message,
                    default_prompt,
                } => {
                    self.invalidate_context_menu();
                    self.invalidate_copy();
                    self.pending_dialog_tabs.clear();
                    self.dialog = Some(DialogState {
                        kind,
                        message,
                        input: default_prompt,
                        focus_init: false,
                    });
                }
                CdpEvent::DialogClosed => {
                    self.dialog = None;
                    self.pending_dialog_tabs.clear();
                }
                CdpEvent::FileDialogResult {
                    tab,
                    backend_node_id,
                    path,
                } => {
                    self.send(file_dialog_command(tab, backend_node_id, path));
                }
                CdpEvent::PdfSaved { path } => {
                    self.notice = Some((format!("pdf saved: {path}"), Instant::now()));
                    ctx.request_repaint_after(NOTICE_DURATION);
                }
                CdpEvent::BrowsingDataCleared {
                    origins,
                    cache,
                    error,
                } => {
                    if let Some(e) = error {
                        self.last_error = Some(format!("clear browsing data failed: {e}"));
                    } else {
                        let text = match (origins > 0, cache) {
                            (true, true) => "cookies, cache and site data cleared",
                            (true, false) => "cookies and site data cleared",
                            (false, true) => "cookies and cache cleared",
                            (false, false) => "cookies cleared",
                        };
                        self.notice = Some((text.to_string(), Instant::now()));
                        ctx.request_repaint_after(NOTICE_DURATION);
                    }
                }
                CdpEvent::Error(msg) => {
                    self.last_error = Some(msg);
                }
            }
        }
    }

    fn handle_page_input(&mut self, ctx: &egui::Context, rect: Rect) {
        let pending_tabs = std::mem::take(&mut self.pending_page_tabs);
        if !self.connected || self.dialog.is_some() {
            return;
        }
        let Some(tab_id) = self.active.clone() else {
            return;
        };
        let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) else {
            return;
        };
        if is_landing_url(&tab.url) && tab.load_error.is_none() && !tab.loading {
            return;
        }
        let menu_open = self.context_menu.is_some();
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
        let mut space_key_sent = false;
        let menu_rect = self.context_menu.as_ref().map(|m| m.rect);

        for ev in &events {
            match ev {
                // the open context menu owns the keyboard; pointer events still reach the page for dismissal
                Event::Key { .. } | Event::Text(_) | Event::Copy | Event::Paste(_) if menu_open => {
                }
                Event::PointerMoved(pos) => {
                    if menu_rect.is_some_and(|r| r.contains(*pos)) && self.buttons == 0 {
                        continue;
                    }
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
                    if *button == PointerButton::Secondary {
                        if *pressed
                            && rect.contains(*pos)
                            && self.connected
                            && self.dialog.is_none()
                        {
                            let (x, y) = to_css(*pos);
                            let tag = self.next_eval_tag;
                            self.next_eval_tag += 1;
                            reset_context_menu(&mut self.context_menu, &mut self.ctx_probe);
                            self.ctx_probe = Some((tag, *pos));
                            cmds.push(Cmd::Eval {
                                tab: tab_id.clone(),
                                tag,
                                script: link_hit_script(x, y),
                            });
                        }
                        continue;
                    }
                    if menu_rect.is_some_and(|r| r.contains(*pos)) {
                        continue;
                    }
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
                    if !rect.contains(pos) || menu_rect.is_some_and(|r| r.contains(pos)) {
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
                        if *key == Key::Space {
                            space_key_sent = true;
                        }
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
                    // the spacebar arrives as Key::Space plus a matching Text(" "); the key event already carries it
                    if !s.is_empty() && (!space_key_sent || s != " ") {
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
                    self.copy_tag = Some((tab_id.clone(), tag));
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
        if page_focused
            && !menu_open
            && let Some(k) = special_key(Key::Tab)
        {
            for (mods, repeat) in pending_tabs {
                cmds.push(key_cmd(&tab_id, "rawKeyDown", &k, mods, repeat));
                cmds.push(key_cmd(&tab_id, "keyUp", &k, mods, false));
            }
        }
        for c in cmds {
            self.send(c);
        }
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        self.pending_page_tabs.clear();
        self.pending_dialog_tabs.clear();
        if self.context_menu.is_some() {
            return;
        }
        if self.dialog.is_some() {
            // keep egui's own focus navigation from seeing Tab; the dialog cycles its own controls
            self.pending_dialog_tabs = take_page_tab_events(&mut raw_input.events)
                .into_iter()
                .map(|(mods, _)| mods)
                .collect();
            return;
        }
        if !self.connected || self.active.is_none() {
            return;
        }
        if self
            .active_tab()
            .is_some_and(|t| is_landing_url(&t.url) && t.load_error.is_none() && !t.loading)
        {
            return;
        }
        let taken = take_page_tab_events(&mut raw_input.events);
        if taken.is_empty() {
            return;
        }
        self.pending_page_tabs = taken;
        ctx.memory_mut(|m| m.request_focus(self.page_id));
    }

    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = root.ctx().clone();
        let ctx = &ctx;
        self.drain_events(ctx);
        self.pump_favicons();
        let dialog_open_at_start = self.dialog.is_some();
        let refocus_page_after_modal = std::mem::take(&mut self.refocus_page);

        if self.copy_overlay.as_ref().is_some_and(|o| {
            Instant::now() >= o.until || self.active.as_deref() != Some(o.tab.as_str())
        }) {
            self.copy_overlay = None;
        }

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
        let icons = self.icons.clone();
        let active_id = self.active.clone();
        let tab_items: Vec<TabView> = self
            .tabs
            .iter()
            .map(|t| TabView {
                id: t.id.clone(),
                label: tab_label(t),
                active: active_id.as_deref() == Some(t.id.as_str()),
                favicon: t.favicon.clone(),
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
        let mut want_print_pdf = false;
        let mut want_find = false;
        let mut navigate_input: Option<String> = None;
        let mut menu_anchor: Option<Rect> = None;

        egui::Panel::top("tabs")
            .frame(
                egui::Frame::NONE
                    .fill(COLOR_TAB_STRIP)
                    .inner_margin(Margin {
                        left: 6,
                        right: 6,
                        top: 5,
                        bottom: 4,
                    }),
            )
            .show(root, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(3.0, 0.0);
                    let font = egui::FontId::proportional(12.5);
                    for item in &tab_items {
                        let has_icon = item.favicon.is_some();
                        let text_w = ui
                            .painter()
                            .layout_no_wrap(item.label.clone(), font.clone(), COLOR_TEXT)
                            .size()
                            .x
                            .min(170.0);
                        let tab_w =
                            (text_w + if has_icon { 22.0 } else { 0.0 } + 46.0).clamp(92.0, 220.0);
                        let (rect, resp) =
                            ui.allocate_exact_size(egui::vec2(tab_w, 30.0), egui::Sense::click());
                        let hovered = resp.hovered();
                        let bg = if item.active {
                            COLOR_TAB_ACTIVE
                        } else if hovered {
                            COLOR_TAB_HOVER
                        } else {
                            Color32::TRANSPARENT
                        };
                        let painter = ui.painter();
                        if bg != Color32::TRANSPARENT {
                            painter.rect_filled(rect, 8.0, bg);
                        }
                        if item.active {
                            painter.rect_stroke(
                                rect,
                                8.0,
                                Stroke::new(1.0, COLOR_BORDER),
                                egui::StrokeKind::Inside,
                            );
                        }
                        let mut text_x = rect.left() + 10.0;
                        if let Some(tex) = &item.favicon {
                            let icon_rect = Rect::from_center_size(
                                pos2(rect.left() + 18.0, rect.center().y),
                                egui::vec2(14.0, 14.0),
                            );
                            painter.image(
                                tex.id(),
                                icon_rect,
                                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                                Color32::WHITE,
                            );
                            text_x = rect.left() + 29.0;
                        }
                        let close_center = pos2(rect.right() - 14.0, rect.center().y);
                        let close_rect =
                            Rect::from_center_size(close_center, egui::vec2(20.0, 20.0));
                        let show_close = item.active || hovered;
                        let pointer = ui.input(|i| i.pointer.hover_pos());
                        let close_hover =
                            show_close && pointer.is_some_and(|p| close_rect.contains(p));
                        if close_hover {
                            painter.circle_filled(
                                close_center,
                                8.0,
                                Color32::from_rgb(0x45, 0x49, 0x51),
                            );
                        }
                        let max_text_w = (rect.right() - 28.0 - text_x).max(12.0);
                        let galley = fit_galley(
                            ui,
                            &item.label,
                            &font,
                            if item.active { COLOR_TEXT } else { COLOR_MUTED },
                            max_text_w,
                        );
                        painter
                            .with_clip_rect(Rect::from_min_max(
                                pos2(text_x, rect.top()),
                                pos2(rect.right() - 24.0, rect.bottom()),
                            ))
                            .galley(
                                pos2(text_x, rect.center().y - galley.size().y / 2.0),
                                galley,
                                COLOR_TEXT,
                            );
                        if show_close {
                            let close_icon =
                                Rect::from_center_size(close_center, egui::vec2(14.0, 14.0));
                            painter.image(
                                icons.close.id(),
                                close_icon,
                                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                                if close_hover { COLOR_TEXT } else { COLOR_MUTED },
                            );
                        }
                        let resp = resp
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .on_hover_text(item.label.clone());
                        if resp.clicked() {
                            let clicked_close = show_close
                                && resp
                                    .interact_pointer_pos()
                                    .is_some_and(|p| close_rect.contains(p));
                            if clicked_close {
                                want_close = Some(item.id.clone());
                            } else {
                                want_activate = Some(item.id.clone());
                            }
                        }
                    }
                    if icon_button(ui, &icons, Glyph::Plus, true, false, "new tab (ctrl+t)", 26.0)
                        .clicked()
                    {
                        want_new_tab = true;
                    }
                });
            });

        egui::Panel::top("toolbar")
            .frame(
                egui::Frame::NONE
                    .fill(COLOR_TOOLBAR)
                    .inner_margin(Margin {
                        left: 8,
                        right: 8,
                        top: 6,
                        bottom: 6,
                    }),
            )
            .show(root, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(4.0, 0.0);
                    ui.set_min_height(30.0);
                    if icon_button(
                        ui,
                        &icons,
                        Glyph::Back,
                        can_back && self.connected,
                        false,
                        "back (alt+left)",
                        30.0,
                    )
                    .clicked()
                    {
                        want_back = true;
                    }
                    if icon_button(
                        ui,
                        &icons,
                        Glyph::Forward,
                        can_forward && self.connected,
                        false,
                        "forward (alt+right)",
                        30.0,
                    )
                    .clicked()
                    {
                        want_forward = true;
                    }
                    let reload_enabled = active_id.is_some() && self.connected;
                    let reload_glyph = if active_loading {
                        Glyph::Stop
                    } else {
                        Glyph::Reload
                    };
                    if icon_button(
                        ui,
                        &icons,
                        reload_glyph,
                        reload_enabled,
                        false,
                        if active_loading {
                            "stop"
                        } else {
                            "reload (ctrl+r)"
                        },
                        30.0,
                    )
                    .clicked()
                    {
                        if active_loading {
                            want_stop = true;
                        } else {
                            want_reload = true;
                        }
                    }
                    ui.add_space(2.0);
                    if icon_button(
                        ui,
                        &icons,
                        Glyph::Bookmark,
                        can_bookmark,
                        is_bookmarked,
                        "bookmark (ctrl+d)",
                        30.0,
                    )
                    .clicked()
                    {
                        want_toggle_bookmark = true;
                    }
                    ui.add_space(2.0);
                    let menu_w = 34.0;
                    let omni_w = (ui.available_width() - menu_w).max(120.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(omni_w, 30.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            egui::Frame::new()
                                .fill(COLOR_OMNIBOX)
                                .stroke(Stroke::new(1.0, Color32::from_rgb(0x33, 0x36, 0x3d)))
                                .corner_radius(15.0)
                                .inner_margin(Margin {
                                    left: 12,
                                    right: 10,
                                    top: 0,
                                    bottom: 0,
                                })
                                .show(ui, |ui| {
                                    let inner_w = ui.available_width();
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(inner_w, 28.0),
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                                            let row_left = ui.max_rect().left();
                                            let sec = active_url
                                                .as_deref()
                                                .and_then(security_label);
                                            let sec_font = egui::FontId::proportional(13.0);
                                            if let Some((label, color)) = sec {
                                                let w = ui
                                                    .painter()
                                                    .layout_no_wrap(
                                                        label.to_string(),
                                                        sec_font.clone(),
                                                        color,
                                                    )
                                                    .size()
                                                    .x;
                                                ui.add_space(w + 8.0);
                                            }
                                            let output = egui::TextEdit::singleline(&mut omnibox)
                                                .id(omnibox_id)
                                                .frame(egui::Frame::NONE)
                                                .margin(Margin::same(0))
                                                .font(sec_font.clone())
                                                .text_color(COLOR_TEXT)
                                                .desired_width(f32::INFINITY)
                                                .hint_text(
                                                    egui::RichText::new("search or enter address")
                                                        .color(COLOR_MUTED),
                                                )
                                                .show(ui);
                                            if let Some((label, color)) = sec {
                                                let center_y = output.galley_pos.y
                                                    + output.galley.size().y * 0.5;
                                                ui.painter().text(
                                                    pos2(row_left, center_y),
                                                    egui::Align2::LEFT_CENTER,
                                                    label,
                                                    sec_font.clone(),
                                                    color,
                                                );
                                            }
                                            if output.response.lost_focus()
                                                && ui.input(|i| i.key_pressed(Key::Enter))
                                            {
                                                navigate_input = Some(omnibox.clone());
                                            }
                                        },
                                    );
                                });
                        },
                    );
                    let menu_resp = icon_button(
                        ui,
                        &icons,
                        Glyph::Menu,
                        true,
                        self.menu_open,
                        "menu",
                        30.0,
                    );
                    if menu_resp.clicked() {
                        self.menu_open = !self.menu_open;
                    }
                    menu_anchor = Some(menu_resp.rect);
                });
            });
        self.omnibox = omnibox;

        if self.menu_open {
            let esc = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
            let width = 218.0;
            let menu_pos = menu_anchor
                .map(|r| pos2((r.right() - width - 8.0).max(8.0), r.bottom() + 6.0))
                .unwrap_or_else(|| pos2(8.0, 80.0));
            let mut menu_rect = Rect::NOTHING;
            let mut close_menu = false;
            egui::Area::new(egui::Id::unique("bloodline-chrome-menu"))
                .order(egui::Order::Foreground)
                .fixed_pos(menu_pos)
                .constrain_to(ctx.content_rect())
                .show(ctx, |ui| {
                    let inner = egui::Frame::new()
                        .fill(COLOR_MENU)
                        .stroke(Stroke::new(1.0, COLOR_BORDER))
                        .corner_radius(9.0)
                        .inner_margin(Margin::same(6))
                        .show(ui, |ui| {
                            ui.set_width(width - 12.0);
                            ui.spacing_mut().item_spacing = egui::vec2(0.0, 1.0);
                            if chrome_menu_item(ui, "New tab", "ctrl+t", width - 12.0) {
                                want_new_tab = true;
                                close_menu = true;
                            }
                            if chrome_menu_item(
                                ui,
                                "History and bookmarks",
                                "ctrl+h",
                                width - 12.0,
                            ) {
                                want_toggle_panel = true;
                                close_menu = true;
                            }
                            if chrome_menu_item(ui, "Find in page", "ctrl+f", width - 12.0) {
                                want_find = true;
                                close_menu = true;
                            }
                            if chrome_menu_item(ui, "Save as PDF", "ctrl+p", width - 12.0) {
                                want_print_pdf = true;
                                close_menu = true;
                            }
                        });
                    menu_rect = inner.response.rect;
                });
            let outside = ctx.input(|i| {
                i.pointer.any_pressed()
                    && i.pointer.interact_pos().is_some_and(|p| {
                        !menu_rect.contains(p) && !menu_anchor.is_some_and(|a| a.contains(p))
                    })
            });
            if esc || outside || close_menu {
                self.menu_open = false;
            }
        }
        if want_find {
            self.find.open = true;
            ctx.memory_mut(|m| m.request_focus(self.find_id));
        }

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
        if let Some((text, at)) = &self.notice {
            if at.elapsed() < NOTICE_DURATION {
                status_line = format!("{status_line} | {text}");
            }
        }
        if self
            .notice
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() >= NOTICE_DURATION)
        {
            self.notice = None;
        }
        if active_loading && self.connected {
            status_line = format!("{status_line} | loading");
        }
        let status_color = if self.connected {
            COLOR_MUTED
        } else {
            COLOR_DANGER
        };
        self.perf_shown = self.perf.sample();
        ctx.request_repaint_after(Duration::from_millis(500));
        egui::Panel::bottom("status").show(root, |ui| {
            let status_font = egui::FontId::proportional(11.0);
            let perf_text = self.perf_shown.map(format_usage);
            let perf_w = perf_text.as_ref().map_or(0.0, |text| {
                ui.painter()
                    .layout_no_wrap(text.clone(), status_font.clone(), COLOR_MUTED)
                    .size()
                    .x
            });
            let status_w =
                (ui.available_width() - perf_w - ui.spacing().item_spacing.x).max(0.0);
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(status_w, ui.available_height()),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(status_line)
                                    .size(11.0)
                                    .color(status_color),
                            )
                            .truncate(),
                        );
                    },
                );
                if let Some(text) = perf_text {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(text)
                                    .font(status_font)
                                    .color(COLOR_MUTED),
                            )
                            .selectable(false),
                        );
                    });
                }
            });
        });

        if self.show_side_panel {
            let mut bookmark_items: Vec<(String, String)> = self
                .store
                .bookmarks
                .iter()
                .map(|b| (b.title.clone(), b.url.clone()))
                .collect();
            let mut history_items: Vec<(String, String)> = self
                .store
                .history
                .iter()
                .rev()
                .take(300)
                .map(|e| (e.title.clone(), e.url.clone()))
                .collect();
            let mut downloads: Vec<(String, String, String)> = self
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
            let origins = collect_origins(
                self.store.history.iter().rev().map(|e| e.url.as_str()),
                self.tabs.iter().map(|t| t.url.as_str()),
            );
            let connected = self.connected;
            let mut open_url: Option<String> = None;
            egui::Panel::right("history")
                .resizable(false)
                .default_size(330.0)
                .show(root, |ui| {
                    ui.add_space(6.0);
                    ui.strong("clear browsing data");
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled_ui(connected, |ui| {
                                ui.small_button("clear cookies, cache and site data")
                            })
                            .inner
                            .clicked()
                        {
                            self.send(Cmd::ClearBrowsingData {
                                origins: origins.clone(),
                            });
                        }
                        if ui.small_button("clear history").clicked() {
                            self.store.clear_history();
                            history_items.clear();
                            self.notice = Some(("history cleared".to_string(), Instant::now()));
                            ui.ctx().request_repaint_after(NOTICE_DURATION);
                        }
                        if ui.small_button("clear downloads").clicked() {
                            self.store.clear_downloads();
                            self.downloads.clear();
                            downloads.clear();
                            self.notice = Some(("downloads cleared".to_string(), Instant::now()));
                            ui.ctx().request_repaint_after(NOTICE_DURATION);
                        }
                        if ui.small_button("clear bookmarks").clicked() {
                            self.store.clear_bookmarks();
                            bookmark_items.clear();
                            self.notice = Some(("bookmarks cleared".to_string(), Instant::now()));
                            ui.ctx().request_repaint_after(NOTICE_DURATION);
                        }
                    });
                    ui.separator();
                    ui.strong("downloads");
                    if downloads.is_empty() {
                        ui.add(egui::Label::new(
                            egui::RichText::new("no downloads")
                                .size(11.0)
                                .color(COLOR_MUTED),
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
                                    egui::RichText::new(path).size(10.0).color(COLOR_MUTED),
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
                                    egui::RichText::new("empty").size(11.0).color(COLOR_MUTED),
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
                                            .color(COLOR_MUTED),
                                    )
                                    .truncate(),
                                );
                                ui.add_space(2.0);
                            }
                            ui.separator();
                            ui.strong("history");
                            if history_items.is_empty() {
                                ui.add(egui::Label::new(
                                    egui::RichText::new("empty").size(11.0).color(COLOR_MUTED),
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
                                            .color(COLOR_MUTED),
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

        let landing_active = self.connected
            && self
                .active_tab()
                .is_some_and(|t| is_landing_url(&t.url) && t.load_error.is_none() && !t.loading);
        let shortcuts = if landing_active {
            landing_cards(&self.store.bookmarks, &self.store.history, &self.favicons, 6)
        } else {
            Vec::new()
        };
        let mut landing_query = std::mem::take(&mut self.landing_query);
        let landing_id = egui::Id::unique("bloodline-landing-search");
        let mut landing_navigate: Option<String> = None;
        let copy_overlay = self
            .copy_overlay
            .as_ref()
            .map(|o| (o.rects.clone(), o.until));
        let active_css = self.active_tab().map(|t| (t.css_w, t.css_h));
        let central = egui::CentralPanel::no_frame().show(root, |ui| {
            let rect = ui.available_rect_before_wrap();
            if !landing_active {
                // a focusable widget registered every pass, so egui's dead-man switch keeps page focus between keystrokes
                let _ = ui.interact(rect, self.page_id, egui::Sense::click());
            }
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 0.0, COLOR_CHROME);
            if let Some(tab) = self
                .active
                .as_ref()
                .and_then(|id| self.tabs.iter().find(|t| &t.id == id))
            {
                if landing_active {
                    render_landing(
                        ui,
                        rect,
                        &mut landing_query,
                        landing_id,
                        &shortcuts,
                        &mut landing_navigate,
                    );
                } else if let Some(err) = &tab.load_error {
                    painter.rect_filled(rect, 0.0, Color32::from_rgb(0x1d, 0x1f, 0x23));
                    painter.text(
                        pos2(rect.center().x, rect.center().y - 34.0),
                        egui::Align2::CENTER_CENTER,
                        "This page could not be loaded",
                        egui::FontId::proportional(20.0),
                        COLOR_TEXT,
                    );
                    painter.text(
                        pos2(rect.center().x, rect.center().y),
                        egui::Align2::CENTER_CENTER,
                        &tab.url,
                        egui::FontId::proportional(14.0),
                        COLOR_MUTED,
                    );
                    painter.text(
                        pos2(rect.center().x, rect.center().y + 26.0),
                        egui::Align2::CENTER_CENTER,
                        err,
                        egui::FontId::proportional(13.0),
                        COLOR_DANGER,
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
                                COLOR_MUTED,
                            );
                        }
                    }
                }
            }
            if let Some((rects, until)) = &copy_overlay {
                let (raw_w, raw_h) = active_css.unwrap_or((0.0, 0.0));
                let css_w = if raw_w > 0.0 { raw_w } else { rect.width() };
                let css_h = if raw_h > 0.0 { raw_h } else { rect.height() };
                let clipped = painter.with_clip_rect(rect);
                for r in rects {
                    if let Some(screen) = css_rect_to_screen(*r, rect, css_w, css_h) {
                        clipped.rect_filled(screen, 3.0, COPY_OVERLAY_COLOR);
                    }
                }
                ctx.request_repaint_after(until.saturating_duration_since(Instant::now()));
            }
            if !self.connected {
                painter.rect_filled(rect, 0.0, Color32::from_rgb(0x1d, 0x1f, 0x23));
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
                    COLOR_DANGER,
                );
                painter.text(
                    pos2(rect.center().x, rect.center().y + 18.0),
                    egui::Align2::CENTER_CENTER,
                    &self.status,
                    egui::FontId::proportional(12.0),
                    COLOR_MUTED,
                );
            }
            rect
        });
        let rect = central.inner;
        self.landing_query = landing_query;
        if let Some(input) = landing_navigate.take() {
            self.navigate_input(ctx, &input);
        }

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
                            ui.add_sized(
                                [72.0, 18.0],
                                egui::Label::new(egui::RichText::new(&self.find.status).size(12.0)),
                            );
                            if ui.small_button("<").clicked() {
                                step = -1;
                                ui.memory_mut(|m| m.request_focus(find_id));
                            }
                            if ui.small_button(">").clicked() {
                                step = 1;
                                ui.memory_mut(|m| m.request_focus(find_id));
                            }
                            if ui.small_button("x").clicked() {
                                close_find = true;
                            }
                        });
                    });
                });
            if changed && step == 0 {
                self.find.status.clear();
                self.run_find(1);
            } else if changed || step != 0 {
                self.run_find(if step != 0 { step } else { 1 });
            }
            if close_find {
                self.close_find(ctx);
            }
        }

        if self.dialog.is_some() {
            let pending_tabs = std::mem::take(&mut self.pending_dialog_tabs);
            let action = self
                .dialog
                .as_mut()
                .and_then(|d| dialog_pass(ctx, d, &pending_tabs).action);
            if let Some((accept, text)) = action {
                self.send(Cmd::HandleDialog {
                    accept,
                    prompt_text: text,
                });
                self.dialog = None;
                self.pending_dialog_tabs.clear();
                self.refocus_page = true;
                ctx.memory_mut(|m| m.request_focus(self.page_id));
            }
        } else {
            self.pending_dialog_tabs.clear();
        }

        if let Some(menu) = &self.context_menu {
            let pos = menu.pos;
            let link = menu.link.clone();
            let link_rects = menu.link_rects.clone();
            let has_tab = active_id.is_some();
            let connected = self.connected;
            let reload_enabled = connected && has_tab;
            let enabled = menu_enabled_entries(can_back, reload_enabled, link.as_deref());
            let mut focused = clamp_menu_focus(menu.focused, &enabled);
            let (shift_tab, tab, up, down, home, end, enter, space, esc) = ctx.input_mut(|i| {
                let shift_tab = i.consume_key(Modifiers::SHIFT, Key::Tab);
                let tab = i.consume_key(Modifiers::NONE, Key::Tab);
                let up = i.consume_key(Modifiers::NONE, Key::ArrowUp);
                let down = i.consume_key(Modifiers::NONE, Key::ArrowDown);
                let home = i.consume_key(Modifiers::NONE, Key::Home);
                let end = i.consume_key(Modifiers::NONE, Key::End);
                let enter = i.consume_key(Modifiers::NONE, Key::Enter);
                let space = i.consume_key(Modifiers::NONE, Key::Space);
                let esc = i.consume_key(Modifiers::NONE, Key::Escape);
                i.events.retain(|ev| {
                    !matches!(
                        ev,
                        Event::Key { .. } | Event::Text(_) | Event::Copy | Event::Paste(_)
                    )
                });
                (shift_tab, tab, up, down, home, end, enter, space, esc)
            });
            if shift_tab || up {
                focused = menu_focus_step(focused, &enabled, MenuNav::Prev);
            }
            if tab || down {
                focused = menu_focus_step(focused, &enabled, MenuNav::Next);
            }
            if home {
                focused = menu_focus_step(focused, &enabled, MenuNav::First);
            }
            if end {
                focused = menu_focus_step(focused, &enabled, MenuNav::Last);
            }
            let mut action: Option<MenuAction> = None;
            let area = egui::Area::new(egui::Id::unique("bloodline-context-menu"))
                .order(egui::Order::Foreground)
                .fixed_pos(pos)
                .constrain_to(ctx.content_rect())
                .show(ctx, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.set_min_width(190.0);
                        ui.spacing_mut().button_padding = egui::vec2(10.0, 5.0);
                        let item = |ui: &mut egui::Ui, entry: MenuEntry, label: &str, on: bool| {
                            let resp = ui.add_enabled(on, egui::Button::new(label));
                            if on && focused == Some(entry) {
                                draw_focus_ring(ui.painter(), resp.rect);
                            }
                            resp.clicked()
                        };
                        if item(ui, MenuEntry::Back, "Back", can_back) {
                            action = Some(MenuAction::Back);
                        }
                        if item(ui, MenuEntry::Reload, "Reload", reload_enabled) {
                            action = Some(MenuAction::Reload);
                        }
                        if let Some(href) = &link {
                            ui.separator();
                            if item(ui, MenuEntry::CopyLink, "Copy link", true) {
                                action = Some(MenuAction::CopyLink(href.clone()));
                            }
                            if item(
                                ui,
                                MenuEntry::OpenLink,
                                "Open link in new tab",
                                is_http_url(href),
                            ) {
                                action = Some(MenuAction::OpenLink(href.clone()));
                            }
                        }
                        if action.is_none() && (enter || space) {
                            action = match focused {
                                Some(MenuEntry::Back) if can_back => Some(MenuAction::Back),
                                Some(MenuEntry::Reload) if reload_enabled => {
                                    Some(MenuAction::Reload)
                                }
                                Some(MenuEntry::CopyLink) => link.clone().map(MenuAction::CopyLink),
                                Some(MenuEntry::OpenLink) => link
                                    .clone()
                                    .filter(|href| is_http_url(href))
                                    .map(MenuAction::OpenLink),
                                _ => None,
                            };
                        }
                    });
                });
            if let Some(m) = self.context_menu.as_mut() {
                m.rect = area.response.rect;
                m.focused = focused;
            }
            if esc {
                self.context_menu = None;
                ctx.memory_mut(|m| m.request_focus(self.page_id));
            } else if let Some(act) = action {
                match act {
                    MenuAction::Back => {
                        self.invalidate_copy();
                        if let Some(tab) = self.active.clone() {
                            if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab) {
                                t.load_error = None;
                            }
                            self.send(Cmd::Back { tab });
                        }
                    }
                    MenuAction::Reload => self.reload_active(),
                    MenuAction::CopyLink(href) => {
                        ctx.copy_text(href);
                        self.notice = Some(("link copied".to_string(), Instant::now()));
                        ctx.request_repaint_after(NOTICE_DURATION);
                        if let Some(tab) = self.active.clone() {
                            self.copy_overlay = Some(CopyOverlay {
                                tab,
                                rects: link_rects,
                                until: Instant::now() + COPY_OVERLAY_DURATION,
                            });
                            ctx.request_repaint_after(COPY_OVERLAY_DURATION);
                        }
                    }
                    MenuAction::OpenLink(href) => self.new_tab(ctx, href, false),
                }
                self.context_menu = None;
                ctx.memory_mut(|m| m.request_focus(self.page_id));
            }
            if let Some(menu) = &self.context_menu {
                let pressed_outside = ctx.input(|i| {
                    i.pointer.any_pressed()
                        && i.pointer
                            .interact_pos()
                            .is_some_and(|p| !menu.rect.contains(p))
                });
                if pressed_outside {
                    self.context_menu = None;
                    ctx.memory_mut(|m| m.request_focus(self.page_id));
                }
            }
        }

        if want_toggle_panel {
            self.show_side_panel = !self.show_side_panel;
        }
        if want_toggle_bookmark {
            self.toggle_bookmark_active();
        }
        if want_print_pdf {
            self.print_active_pdf(ctx);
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
            self.invalidate_context_menu();
            self.invalidate_copy();
            if let Some(tab) = self.active.clone() {
                self.send(Cmd::Back { tab });
            }
        }
        if want_forward {
            self.invalidate_context_menu();
            self.invalidate_copy();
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

        // egui still blocks interaction with the background for one pass after a modal closes; restore page focus after that pass's widgets ran
        if refocus_page_after_modal && self.dialog.is_none() {
            ctx.memory_mut(|m| m.request_focus(self.page_id));
        }
        // the Enter that submits the omnibox, or the click/key that answered a dialog, is still in this
        // frame's events; do not also send it through to the page
        if !submitted_omnibox && !dialog_open_at_start {
            self.handle_page_input(ctx, rect);
        }

        // leaving the page for the omnibox or toolbar releases the page's DOM focus, so its focus ring does not linger
        let page_focused = ctx.memory(|m| m.focused()) == Some(self.page_id);
        if self.page_was_focused
            && !page_focused
            && self.connected
            && self.dialog.is_none()
            && let Some(tab) = self.active.clone()
        {
            let tag = self.next_eval_tag;
            self.next_eval_tag += 1;
            self.send(Cmd::Eval {
                tab,
                tag,
                script: BLUR_ACTIVE_SCRIPT.to_string(),
            });
        }
        self.page_was_focused = page_focused;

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
                if is_landing_url(&t.url) && t.title.is_empty() {
                    String::new()
                } else if t.title.is_empty() {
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

fn file_dialog_command(tab: TabId, backend_node_id: u64, path: Option<String>) -> Cmd {
    Cmd::SetFileInputFiles {
        tab,
        backend_node_id,
        paths: path.into_iter().collect(),
    }
}

fn security_label(url: &str) -> Option<(&'static str, Color32)> {
    if url.starts_with("https://") {
        Some(("secure", Color32::from_rgb(0x81, 0xc9, 0x95)))
    } else if url.starts_with("http://") {
        Some(("not secure", Color32::from_rgb(0xe8, 0xa0, 0x5b)))
    } else {
        None
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    let mut out: String = s.chars().take(max).collect();
    if s.chars().count() > max {
        out.push_str("...");
    }
    out
}

fn site_origin(url: &str) -> Option<String> {
    for scheme in ["http://", "https://"] {
        if let Some(rest) = url.strip_prefix(scheme) {
            let authority = rest.split(['/', '?', '#']).next()?;
            let host = authority.rsplit('@').next()?;
            if host.is_empty() {
                return None;
            }
            return Some(format!("{scheme}{}", host.to_ascii_lowercase()));
        }
    }
    None
}

fn collect_origins<'a>(
    history_urls: impl Iterator<Item = &'a str>,
    tab_urls: impl Iterator<Item = &'a str>,
) -> Vec<String> {
    let mut out = Vec::new();
    for url in tab_urls.chain(history_urls) {
        if let Some(origin) = site_origin(url)
            && !out.contains(&origin)
        {
            out.push(origin);
            if out.len() >= MAX_CLEAR_ORIGINS {
                break;
            }
        }
    }
    out
}

fn parse_find_status(raw: &str) -> String {
    let mut it = raw.split_whitespace();
    let i: i64 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let n: i64 = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    if n <= 0 {
        "no matches".to_string()
    } else {
        let i = i.clamp(1, n);
        format!("{i} of {n}")
    }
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
    let raw = if is_landing_url(&tab.url) && tab.title.is_empty() || tab.title == "about:blank" {
        "new tab"
    } else if !tab.title.is_empty() {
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
        Space => kp(" ", "Space", 32, " "),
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

    #[test]
    fn page_focus_registration_keeps_egui_focus_across_passes() {
        use eframe::egui::{
            self, Event, Id, Modifiers, PointerButton, RawInput, Sense, pos2, vec2,
        };
        let ctx = egui::Context::default();
        let page_id = Id::unique("bloodline-page-test");
        let frame = |events: Vec<Event>| {
            let input = RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    pos2(0.0, 0.0),
                    vec2(800.0, 600.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |root| {
                let ctx = root.ctx().clone();
                egui::CentralPanel::default().show(root, |ui| {
                    let rect = ui.available_rect_before_wrap();
                    let _ = ui.interact(rect, page_id, Sense::click());
                    if ui.input(|i| i.pointer.any_pressed()) {
                        ctx.memory_mut(|m| m.request_focus(page_id));
                    }
                });
            });
            out.textures_delta.clear();
        };
        frame(vec![]);
        frame(vec![
            Event::PointerMoved(pos2(100.0, 100.0)),
            Event::PointerButton {
                pos: pos2(100.0, 100.0),
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ]);
        assert_eq!(ctx.memory(|m| m.focused()), Some(page_id));
        for _ in 0..4 {
            frame(vec![]);
        }
        assert_eq!(ctx.memory(|m| m.focused()), Some(page_id));
    }

    #[test]
    fn page_tabs_are_stripped_for_egui_and_keep_page_focus_across_consecutive_presses() {
        use super::take_page_tab_events;
        use eframe::egui::{
            self, Event, Id, Key, Modifiers, RawInput, Sense, TextEdit, pos2, vec2,
        };

        let key_tab = |modifiers: Modifiers| Event::Key {
            key: Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        let mut ctrl_events = vec![key_tab(Modifiers::CTRL)];
        assert!(
            take_page_tab_events(&mut ctrl_events).is_empty(),
            "ctrl+tab is the shell's tab cycler, not page focus"
        );
        assert_eq!(ctrl_events.len(), 1);

        let ctx = egui::Context::default();
        let page_id = Id::unique("bloodline-page-test");
        let omnibox_id = Id::unique("bloodline-omnibox-test");
        let mut omnibox = String::from("https://a.test");
        let mut frame = |events: Vec<Event>| -> Vec<(Modifiers, bool)> {
            let mut events = events;
            let taken = take_page_tab_events(&mut events);
            if !taken.is_empty() {
                ctx.memory_mut(|m| m.request_focus(page_id));
            }
            let input = RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    pos2(0.0, 0.0),
                    vec2(800.0, 600.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |root| {
                let ctx = root.ctx().clone();
                egui::Panel::top("chrome").show(root, |ui| {
                    ui.add(TextEdit::singleline(&mut omnibox).id(omnibox_id));
                });
                egui::CentralPanel::default().show(root, |ui| {
                    let rect = ui.available_rect_before_wrap();
                    let _ = ui.interact(rect, page_id, Sense::click());
                    if ctx.memory(|m| m.has_focus(page_id)) {
                        ctx.memory_mut(|m| {
                            m.set_focus_lock_filter(
                                page_id,
                                egui::EventFilter {
                                    tab: true,
                                    horizontal_arrows: true,
                                    vertical_arrows: true,
                                    escape: true,
                                },
                            );
                        });
                    }
                });
            });
            out.textures_delta.clear();
            taken
        };

        frame(vec![]);
        ctx.memory_mut(|m| m.request_focus(omnibox_id));
        frame(vec![]);
        assert_eq!(ctx.memory(|m| m.focused()), Some(omnibox_id));

        let taken = frame(vec![key_tab(Modifiers::NONE)]);
        assert_eq!(taken.len(), 1, "the Tab must still reach page input");
        assert_eq!(ctx.memory(|m| m.focused()), Some(page_id));
        for _ in 0..3 {
            let taken = frame(vec![key_tab(Modifiers::NONE)]);
            assert_eq!(taken.len(), 1);
            assert_eq!(
                ctx.memory(|m| m.focused()),
                Some(page_id),
                "consecutive Tab presses must not escape to chrome widgets"
            );
        }
        let taken = frame(vec![key_tab(Modifiers::SHIFT)]);
        assert_eq!(taken.len(), 1);
        assert!(taken[0].0.shift);
        assert_eq!(ctx.memory(|m| m.focused()), Some(page_id));
    }

    #[test]
    fn context_menu_drops_late_probe_results_after_invalidation() {
        use super::{ContextMenu, MenuEntry, ctx_probe_result, reset_context_menu};
        use eframe::egui::pos2;
        let enabled = [
            MenuEntry::Back,
            MenuEntry::Reload,
            MenuEntry::CopyLink,
            MenuEntry::OpenLink,
        ];
        let mut menu: Option<ContextMenu> = None;
        let mut probe = Some((4u64, pos2(50.0, 60.0)));
        // tab switch, navigation, tab close and dialog open all reset both fields the same way
        reset_context_menu(&mut menu, &mut probe);
        assert!(
            ctx_probe_result(
                &mut probe,
                4,
                Some("https://old.example/".to_string()),
                vec![],
                &enabled,
            )
            .is_none(),
            "a late result for an invalidated probe must not reopen the menu"
        );
        assert!(menu.is_none());

        probe = Some((9, pos2(10.0, 20.0)));
        assert!(ctx_probe_result(&mut probe, 8, None, vec![], &enabled).is_none());
        assert_eq!(probe, Some((9, pos2(10.0, 20.0))));

        let rects = vec![[12.0, 14.0, 80.0, 18.0]];
        let opened = ctx_probe_result(
            &mut probe,
            9,
            Some("https://new.example/".to_string()),
            rects.clone(),
            &enabled,
        )
        .expect("matching fresh probe opens the menu");
        assert_eq!(opened.link.as_deref(), Some("https://new.example/"));
        assert_eq!(opened.link_rects, rects);
        assert_eq!(opened.focused, Some(MenuEntry::Back));
        assert_eq!(opened.pos, pos2(10.0, 20.0));
        menu = Some(opened);
        assert!(probe.is_none());
        assert!(ctx_probe_result(&mut probe, 9, None, vec![], &enabled).is_none());
        assert!(menu.is_some());
    }

    #[test]
    fn escape_consumed_for_menu_is_gone_before_page_events_are_read() {
        use eframe::egui::{self, Event, Key, Modifiers, RawInput, pos2, vec2};
        let ctx = egui::Context::default();
        let input = RawInput {
            events: vec![Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
            screen_rect: Some(egui::Rect::from_min_size(
                pos2(0.0, 0.0),
                vec2(400.0, 300.0),
            )),
            focused: true,
            ..Default::default()
        };
        let mut consumed = false;
        let mut leaked = true;
        let mut still_pressed = true;
        let mut out = ctx.run_ui(input, |_root| {
            consumed = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
            let events = ctx.input(|i| i.events.clone());
            leaked = events.iter().any(|e| {
                matches!(
                    e,
                    Event::Key {
                        key: Key::Escape,
                        pressed: true,
                        ..
                    }
                )
            });
            still_pressed = ctx.input(|i| i.key_pressed(Key::Escape));
        });
        out.textures_delta.clear();
        assert!(consumed);
        assert!(
            !leaked,
            "page input reads events after the menu block, Escape must be gone"
        );
        assert!(!still_pressed);
    }

    #[test]
    fn menu_focus_step_cycles_enabled_entries_and_wraps() {
        use super::{MenuEntry, MenuNav, menu_focus_step};
        let all = [
            MenuEntry::Back,
            MenuEntry::Reload,
            MenuEntry::CopyLink,
            MenuEntry::OpenLink,
        ];
        let mut at = Some(MenuEntry::Back);
        for expected in [
            MenuEntry::Reload,
            MenuEntry::CopyLink,
            MenuEntry::OpenLink,
            MenuEntry::Back,
        ] {
            at = menu_focus_step(at, &all, MenuNav::Next);
            assert_eq!(at, Some(expected));
        }
        for expected in [
            MenuEntry::OpenLink,
            MenuEntry::CopyLink,
            MenuEntry::Reload,
            MenuEntry::Back,
        ] {
            at = menu_focus_step(at, &all, MenuNav::Prev);
            assert_eq!(at, Some(expected));
        }
        assert_eq!(
            menu_focus_step(Some(MenuEntry::CopyLink), &all, MenuNav::First),
            Some(MenuEntry::Back)
        );
        assert_eq!(
            menu_focus_step(Some(MenuEntry::CopyLink), &all, MenuNav::Last),
            Some(MenuEntry::OpenLink)
        );

        // disabled entries in the middle are skipped in both directions
        let sparse = [MenuEntry::Back, MenuEntry::OpenLink];
        assert_eq!(
            menu_focus_step(Some(MenuEntry::Back), &sparse, MenuNav::Next),
            Some(MenuEntry::OpenLink)
        );
        assert_eq!(
            menu_focus_step(Some(MenuEntry::OpenLink), &sparse, MenuNav::Next),
            Some(MenuEntry::Back)
        );
        assert_eq!(
            menu_focus_step(Some(MenuEntry::Back), &sparse, MenuNav::Prev),
            Some(MenuEntry::OpenLink)
        );
        assert_eq!(
            menu_focus_step(Some(MenuEntry::OpenLink), &sparse, MenuNav::Prev),
            Some(MenuEntry::Back)
        );

        // a single enabled entry stays put under both directions
        let one = [MenuEntry::Reload];
        assert_eq!(
            menu_focus_step(Some(MenuEntry::Reload), &one, MenuNav::Next),
            Some(MenuEntry::Reload)
        );
        assert_eq!(
            menu_focus_step(Some(MenuEntry::Reload), &one, MenuNav::Prev),
            Some(MenuEntry::Reload)
        );
    }

    #[test]
    fn menu_focus_clamps_disabled_or_missing_focus_and_handles_all_disabled() {
        use super::{MenuEntry, MenuNav, clamp_menu_focus, menu_focus_step};
        let enabled = [MenuEntry::Back, MenuEntry::Reload];
        assert_eq!(
            clamp_menu_focus(Some(MenuEntry::CopyLink), &enabled),
            Some(MenuEntry::Back),
            "focus on a since-disabled entry clamps to the first enabled one"
        );
        assert_eq!(clamp_menu_focus(None, &enabled), Some(MenuEntry::Back));
        assert_eq!(
            clamp_menu_focus(Some(MenuEntry::Reload), &enabled),
            Some(MenuEntry::Reload)
        );
        assert_eq!(clamp_menu_focus(Some(MenuEntry::Back), &[]), None);
        assert_eq!(clamp_menu_focus(None, &[]), None);

        assert_eq!(
            menu_focus_step(Some(MenuEntry::CopyLink), &enabled, MenuNav::Next),
            Some(MenuEntry::Back),
            "next from a disabled entry lands on the first enabled entry"
        );
        assert_eq!(
            menu_focus_step(Some(MenuEntry::CopyLink), &enabled, MenuNav::Prev),
            Some(MenuEntry::Reload)
        );
        for nav in [MenuNav::Next, MenuNav::Prev, MenuNav::First, MenuNav::Last] {
            assert_eq!(menu_focus_step(Some(MenuEntry::Back), &[], nav), None);
            assert_eq!(menu_focus_step(None, &[], nav), None);
        }
    }

    #[test]
    fn menu_enabled_entries_follow_button_rules() {
        use super::{MenuEntry, menu_enabled_entries};
        assert_eq!(menu_enabled_entries(false, false, None), Vec::new());
        assert_eq!(
            menu_enabled_entries(true, true, None),
            vec![MenuEntry::Back, MenuEntry::Reload]
        );
        assert_eq!(
            menu_enabled_entries(false, true, Some("javascript:void(0)")),
            vec![MenuEntry::Reload, MenuEntry::CopyLink]
        );
        assert_eq!(
            menu_enabled_entries(true, false, Some("https://example.test/a")),
            vec![MenuEntry::Back, MenuEntry::CopyLink, MenuEntry::OpenLink]
        );
    }

    #[test]
    fn copy_payload_parses_json_and_falls_back_for_legacy_strings() {
        use super::parse_copy_payload;
        let parsed = parse_copy_payload(
            r#"{"text":"hello world","rects":[[1,2,30,12],[0,0,0,5],[4,5,-2,8],"x",[3,4,5,6]]}"#,
        );
        assert_eq!(parsed.text, "hello world");
        assert_eq!(
            parsed.rects,
            vec![[1.0, 2.0, 30.0, 12.0], [3.0, 4.0, 5.0, 6.0]]
        );

        let empty = parse_copy_payload(r#"{"text":"","rects":[[1,2,3,4]]}"#);
        assert_eq!(empty.text, "");
        assert!(empty.rects.is_empty());

        let legacy = parse_copy_payload("plain old selection");
        assert_eq!(legacy.text, "plain old selection");
        assert!(legacy.rects.is_empty());

        let malformed = parse_copy_payload("{\"text\": \"cut off");
        assert_eq!(malformed.text, "{\"text\": \"cut off");
        assert!(malformed.rects.is_empty());

        let bad_shape = parse_copy_payload(r#"{"text":42,"rects":[]}"#);
        assert_eq!(bad_shape.text, "");
        assert!(bad_shape.rects.is_empty());
    }

    #[test]
    fn css_rects_map_into_the_page_rect() {
        use super::css_rect_to_screen;
        use eframe::egui::{Rect, pos2};
        let page = Rect::from_min_max(pos2(100.0, 50.0), pos2(500.0, 250.0));
        let mapped = css_rect_to_screen([10.0, 20.0, 30.0, 40.0], page, 200.0, 100.0)
            .expect("valid rect maps");
        assert_eq!(mapped.min, pos2(120.0, 90.0));
        assert_eq!(mapped.max, pos2(180.0, 170.0));

        // css size falls back to rect size when the page has not reported one
        let fallback = css_rect_to_screen([10.0, 20.0, 30.0, 40.0], page, 400.0, 200.0)
            .expect("fallback css size maps");
        assert_eq!(fallback.min, pos2(110.0, 70.0));
        assert_eq!(fallback.max, pos2(140.0, 110.0));

        assert!(css_rect_to_screen([0.0, 0.0, 0.0, 10.0], page, 200.0, 100.0).is_none());
        assert!(css_rect_to_screen([f32::NAN, 0.0, 10.0, 10.0], page, 200.0, 100.0).is_none());
        assert!(
            css_rect_to_screen([0.0, 0.0, 10.0, 10.0], page, 0.0, 100.0).is_none(),
            "missing css dimensions are rejected"
        );
    }

    #[test]
    fn link_probe_parses_href_and_rects() {
        use super::{link_hit_script, parse_link_hit};
        let (href, rects) = parse_link_hit(
            r#"{"href":"https://example.test/","rects":[[5,6,70,18],[8,24,40,16],[0,0,0,0]]}"#,
        )
        .expect("probe json parses");
        assert_eq!(href, "https://example.test/");
        assert_eq!(rects, vec![[5.0, 6.0, 70.0, 18.0], [8.0, 24.0, 40.0, 16.0]]);

        let (href, rects) = parse_link_hit(r#"{"href":"https://example.test/"}"#)
            .expect("old probe without rects still parses");
        assert_eq!(href, "https://example.test/");
        assert!(rects.is_empty());
        assert!(parse_link_hit(r#"{"href":""}"#).is_none());
        assert!(parse_link_hit("").is_none());
        assert!(parse_link_hit("not json").is_none());

        let script = link_hit_script(12.5, 34.0);
        assert!(script.contains("12.5"));
        assert!(script.contains("getClientRects"));
        assert!(script.contains("getBoundingClientRect"));
        assert!(script.contains("rects"));
    }

    type DialogCheck = (
        Option<eframe::egui::Id>,
        Vec<eframe::egui::Id>,
        Option<(bool, Option<String>)>,
    );

    fn dialog_test_pass(
        ctx: &eframe::egui::Context,
        dialog: &mut super::DialogState,
        events: Vec<eframe::egui::Event>,
        page_id: eframe::egui::Id,
    ) -> DialogCheck {
        use super::{dialog_pass, take_page_tab_events};
        use eframe::egui::{self, Modifiers, RawInput, Sense, pos2, vec2};
        let mut events = events;
        // same stripping raw_input_hook does before egui's focus navigation sees the pass
        let pending: Vec<Modifiers> = take_page_tab_events(&mut events)
            .into_iter()
            .map(|(mods, _)| mods)
            .collect();
        let input = RawInput {
            events,
            screen_rect: Some(egui::Rect::from_min_size(
                pos2(0.0, 0.0),
                vec2(800.0, 600.0),
            )),
            focused: true,
            ..Default::default()
        };
        let mut result: Option<super::DialogPass> = None;
        let mut out = ctx.run_ui(input, |root| {
            let ctx = root.ctx().clone();
            egui::Panel::top("dialog-test-chrome").show(root, |ui| {
                let _ = ui.button("chrome");
            });
            egui::CentralPanel::default().show(root, |ui| {
                let rect = ui.available_rect_before_wrap();
                let _ = ui.interact(rect, page_id, Sense::click());
            });
            result = Some(dialog_pass(&ctx, dialog, &pending));
        });
        out.textures_delta.clear();
        let pass = result.expect("dialog pass ran");
        (ctx.memory(|m| m.focused()), pass.controls, pass.action)
    }

    fn dialog_tab_event(modifiers: eframe::egui::Modifiers) -> eframe::egui::Event {
        eframe::egui::Event::Key {
            key: eframe::egui::Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn dialog_tab_focus_stays_inside_the_modal_across_passes() {
        use super::DialogState;
        use eframe::egui::{self, Id, Modifiers};
        let ctx = egui::Context::default();
        let page_id = Id::unique("bloodline-dialog-test-page");
        let mut dialog = DialogState {
            kind: "confirm".to_string(),
            message: "leave this form?".to_string(),
            input: String::new(),
            focus_init: false,
        };

        let (focused, controls, action) = dialog_test_pass(&ctx, &mut dialog, vec![], page_id);
        assert!(action.is_none());
        assert_eq!(controls.len(), 2, "confirm renders OK and Cancel");
        assert!(dialog.focus_init);
        assert_eq!(
            focused,
            Some(controls[1]),
            "confirm opens with focus on Cancel"
        );

        let (focused, controls_again, _) = dialog_test_pass(&ctx, &mut dialog, vec![], page_id);
        assert_eq!(controls_again, controls);
        assert_eq!(focused, Some(controls[1]));

        let (focused, _, _) = dialog_test_pass(
            &ctx,
            &mut dialog,
            vec![dialog_tab_event(Modifiers::NONE)],
            page_id,
        );
        assert_eq!(focused, Some(controls[0]), "Tab moves Cancel to OK");
        let (focused, _, _) = dialog_test_pass(
            &ctx,
            &mut dialog,
            vec![dialog_tab_event(Modifiers::NONE)],
            page_id,
        );
        assert_eq!(focused, Some(controls[1]), "Tab wraps OK back to Cancel");

        let (focused, _, _) = dialog_test_pass(
            &ctx,
            &mut dialog,
            vec![dialog_tab_event(Modifiers::SHIFT)],
            page_id,
        );
        assert_eq!(focused, Some(controls[0]), "Shift+Tab moves Cancel to OK");
        let (focused, _, _) = dialog_test_pass(
            &ctx,
            &mut dialog,
            vec![dialog_tab_event(Modifiers::SHIFT)],
            page_id,
        );
        assert_eq!(focused, Some(controls[1]), "Shift+Tab wraps OK to Cancel");

        // even with egui focus parked on the page, Tab must land inside the modal
        ctx.memory_mut(|m| m.request_focus(page_id));
        let (focused, _, _) = dialog_test_pass(
            &ctx,
            &mut dialog,
            vec![dialog_tab_event(Modifiers::NONE)],
            page_id,
        );
        assert!(
            focused.is_some_and(|id| controls.contains(&id)),
            "Tab must not stay on the page or move to chrome while a dialog is open"
        );
    }

    #[test]
    fn dialog_initial_focus_uses_kind_defaults() {
        use super::DialogState;
        use eframe::egui::{self, Id};
        for (kind, expected_index) in [("alert", 0usize), ("confirm", 1), ("beforeunload", 1)] {
            let ctx = egui::Context::default();
            let page_id = Id::unique("bloodline-dialog-default-page");
            let mut dialog = DialogState {
                kind: kind.to_string(),
                message: "message".to_string(),
                input: String::new(),
                focus_init: false,
            };
            let (focused, controls, action) = dialog_test_pass(&ctx, &mut dialog, vec![], page_id);
            assert!(action.is_none());
            assert!(
                expected_index < controls.len(),
                "{kind} has the expected buttons"
            );
            assert_eq!(
                focused,
                Some(controls[expected_index]),
                "{kind} focuses its default button"
            );
            assert!(dialog.focus_init);
        }

        let ctx = egui::Context::default();
        let page_id = Id::unique("bloodline-dialog-default-page");
        let mut dialog = DialogState {
            kind: "prompt".to_string(),
            message: "name?".to_string(),
            input: "default".to_string(),
            focus_init: false,
        };
        let (focused, controls, _) = dialog_test_pass(&ctx, &mut dialog, vec![], page_id);
        assert_eq!(controls.len(), 3, "prompt renders input, OK and Cancel");
        assert_eq!(
            focused,
            Some(controls[0]),
            "prompt keeps initial focus on its text input"
        );
        let (focused, _, _) = dialog_test_pass(
            &ctx,
            &mut dialog,
            vec![dialog_tab_event(eframe::egui::Modifiers::NONE)],
            page_id,
        );
        assert_eq!(
            focused,
            Some(controls[1]),
            "Tab moves from the prompt input to OK"
        );
    }

    fn page_only_pass(
        ctx: &eframe::egui::Context,
        page_id: eframe::egui::Id,
        refocus_after_layout: bool,
    ) -> Option<eframe::egui::Id> {
        use eframe::egui::{self, RawInput, Sense, pos2, vec2};
        let input = RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                pos2(0.0, 0.0),
                vec2(800.0, 600.0),
            )),
            focused: true,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |root| {
            let ctx = root.ctx().clone();
            egui::Panel::top("dialog-test-chrome").show(root, |ui| {
                let _ = ui.button("chrome");
            });
            egui::CentralPanel::default().show(root, |ui| {
                let rect = ui.available_rect_before_wrap();
                let _ = ui.interact(rect, page_id, Sense::click());
            });
            if refocus_after_layout {
                ctx.memory_mut(|m| m.request_focus(page_id));
            }
        });
        out.textures_delta.clear();
        ctx.memory(|m| m.focused())
    }

    #[test]
    fn dialog_answer_restores_page_focus_after_modal_layer_clears() {
        use super::DialogState;
        use eframe::egui::{self, Event, Id, Key, Modifiers};
        let ctx = egui::Context::default();
        let page_id = Id::unique("bloodline-dialog-return-page");
        let mut dialog = DialogState {
            kind: "alert".to_string(),
            message: "hi".to_string(),
            input: String::new(),
            focus_init: false,
        };
        let (_, _, action) = dialog_test_pass(&ctx, &mut dialog, vec![], page_id);
        assert!(action.is_none());
        let enter = Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let (_, _, action) = dialog_test_pass(&ctx, &mut dialog, vec![enter], page_id);
        assert_eq!(action, Some((true, None)), "Enter accepts an alert");
        ctx.memory_mut(|m| m.request_focus(page_id));
        assert_eq!(page_only_pass(&ctx, page_id, true), Some(page_id));
        assert_eq!(
            page_only_pass(&ctx, page_id, false),
            Some(page_id),
            "page focus must stick after the modal layer is gone"
        );
    }

    #[test]
    fn security_label_reflects_scheme() {
        use super::security_label;
        assert_eq!(security_label("https://example.com/").map(|x| x.0), Some("secure"));
        assert_eq!(security_label("http://127.0.0.1:8765/").map(|x| x.0), Some("not secure"));
        assert_eq!(security_label("about:blank"), None);
        assert_eq!(security_label(""), None);
    }

    #[test]
    fn embedded_icons_decode_to_rgba() {
        use super::decode_icon;
        for bytes in [
            include_bytes!("../assets/icons/back.png").as_slice(),
            include_bytes!("../assets/icons/reload.png").as_slice(),
            include_bytes!("../assets/icons/bookmark_filled.png").as_slice(),
            include_bytes!("../assets/icons/menu.png").as_slice(),
        ] {
            let image = decode_icon(bytes);
            assert_eq!(image.resolution(), [64, 64]);
            assert!(image.pixels().iter().any(|p| p.a() > 0));
        }
    }

    #[test]
    fn landing_page_url_detection() {
        use super::{display_url, is_landing_url};
        assert!(is_landing_url(""));
        assert!(is_landing_url("about:blank"));
        assert!(!is_landing_url("https://example.com/"));
        assert_eq!(display_url("about:blank"), "");
        assert_eq!(display_url("https://example.com/"), "https://example.com/");
    }

    #[test]
    fn landing_shortcuts_prefer_bookmarks_and_dedupe_origins() {
        use super::{FaviconCache, landing_cards};
        use crate::store::{Bookmark, HistoryEntry};
        let bookmarks = vec![Bookmark {
            url: "https://a.example/one".to_string(),
            title: "A".to_string(),
            added_ms: 1,
        }];
        let history = vec![
            HistoryEntry {
                url: "https://old.example/".to_string(),
                title: "Old".to_string(),
                visited_ms: 1,
            },
            HistoryEntry {
                url: "https://a.example/two".to_string(),
                title: "A two".to_string(),
                visited_ms: 2,
            },
            HistoryEntry {
                url: "https://b.example/".to_string(),
                title: "B".to_string(),
                visited_ms: 3,
            },
        ];
        let cards = landing_cards(&bookmarks, &history, &FaviconCache::new(), 6);
        let urls: Vec<&str> = cards.iter().map(|c| c.url.as_str()).collect();
        assert_eq!(
            urls,
            vec!["https://a.example/one", "https://b.example/", "https://old.example/"]
        );
        assert_eq!(cards[0].host, "a.example");
        assert_eq!(cards[1].title, "B");
        let capped = landing_cards(&bookmarks, &history, &FaviconCache::new(), 1);
        assert_eq!(capped.len(), 1);
    }

    #[test]
    fn file_dialog_result_maps_to_set_file_input_command() {
        use super::file_dialog_command;
        use crate::cdp::Cmd;
        match file_dialog_command("t1".to_string(), 42, Some(r"C:\tmp\a b.txt".to_string())) {
            Cmd::SetFileInputFiles {
                tab,
                backend_node_id,
                paths,
            } => {
                assert_eq!(tab, "t1");
                assert_eq!(backend_node_id, 42);
                assert_eq!(paths, vec![r"C:\tmp\a b.txt".to_string()]);
            }
            other => panic!("unexpected command {other:?}"),
        }
        match file_dialog_command("t1".to_string(), 42, None) {
            Cmd::SetFileInputFiles { paths, .. } => assert!(paths.is_empty()),
            other => panic!("unexpected command {other:?}"),
        }
    }

    #[test]
    fn favicon_origin_normalizes_cache_keys() {
        use super::favicon_origin;
        assert_eq!(
            favicon_origin("https://Example.COM/path?q=1#frag").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            favicon_origin("http://127.0.0.1:8765/page").as_deref(),
            Some("http://127.0.0.1:8765")
        );
        assert_eq!(
            favicon_origin("https://user:pass@Host.test:8443/x").as_deref(),
            Some("https://host.test:8443")
        );
        assert_eq!(favicon_origin("about:blank"), None);
        assert_eq!(favicon_origin("data:text/html,hi"), None);
        assert_eq!(favicon_origin("file:///tmp/a.html"), None);
        assert_eq!(favicon_origin("https://"), None);
        assert_eq!(favicon_origin("https:///nohost"), None);
        assert_eq!(favicon_origin(""), None);
    }

    #[test]
    fn favicon_payload_parses_icons_and_rejects_bad_data() {
        use super::{FAVICON_SIZE, FaviconOutcome, parse_favicon_payload};
        use base64::Engine as _;
        let b64 = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);

        let mut clear = vec![0u8; FAVICON_SIZE * FAVICON_SIZE * 4];
        let blank = format!(r#"{{"rgba":"{}"}}"#, b64(&clear));
        assert!(matches!(
            parse_favicon_payload(&blank),
            FaviconOutcome::None
        ));

        clear[0] = 255;
        clear[1] = 128;
        clear[2] = 0;
        clear[3] = 255;
        let payload = format!(r#"{{"rgba":"{}"}}"#, b64(&clear));
        match parse_favicon_payload(&payload) {
            FaviconOutcome::Icon(image) => {
                assert_eq!(image.resolution(), [FAVICON_SIZE, FAVICON_SIZE]);
                assert_eq!(image.pixels()[0].a(), 255);
                assert_eq!(image.pixels()[0].r(), 255);
                assert_eq!(image.pixels()[0].g(), 128);
                assert_eq!(image.pixels()[0].b(), 0);
                assert_eq!(image.pixels()[1].a(), 0);
            }
            _ => panic!("valid icon payload must parse"),
        }

        assert!(matches!(
            parse_favicon_payload(r#"{"none":true}"#),
            FaviconOutcome::None
        ));
        assert!(matches!(
            parse_favicon_payload(r#"{"rgba":42}"#),
            FaviconOutcome::Invalid
        ));
        assert!(matches!(
            parse_favicon_payload(&format!(r#"{{"rgba":"{}"}}"#, b64(&[1, 2, 3, 4]))),
            FaviconOutcome::Invalid
        ));
        assert!(matches!(
            parse_favicon_payload(r#"{"rgba":"!!!"}"#),
            FaviconOutcome::Invalid
        ));
        assert!(matches!(
            parse_favicon_payload("not json"),
            FaviconOutcome::Invalid
        ));
        assert!(matches!(parse_favicon_payload(""), FaviconOutcome::Invalid));
    }

    #[test]
    fn favicon_cache_bounds_entries_and_keeps_negative_results() {
        use super::{FAVICON_CACHE_MAX, FaviconCache};
        use eframe::egui::{self, Color32, ColorImage, TextureOptions};
        let ctx = egui::Context::default();
        let image = ColorImage::new([1, 1], vec![Color32::WHITE]);
        let tex = ctx.load_texture("favicon-test", image, TextureOptions::LINEAR);
        let mut cache = FaviconCache::new();
        assert!(cache.get("https://a.test").is_none());
        cache.insert("https://a.test".to_string(), Some(tex.clone()));
        assert!(matches!(cache.get("https://a.test"), Some(Some(_))));
        cache.insert("https://a.test".to_string(), None);
        assert!(matches!(cache.get("https://a.test"), Some(None)));
        cache.insert("https://none.test".to_string(), None);
        assert!(matches!(cache.get("https://none.test"), Some(None)));
        for i in 0..FAVICON_CACHE_MAX {
            cache.insert(format!("https://o{i}.test"), Some(tex.clone()));
        }
        assert_eq!(cache.entries.len(), FAVICON_CACHE_MAX);
        assert!(cache.get("https://a.test").is_none());
        assert!(cache.get("https://none.test").is_none());
        assert!(matches!(
            cache.get(&format!("https://o{}.test", FAVICON_CACHE_MAX - 1)),
            Some(Some(_))
        ));
    }

    #[test]
    fn favicon_script_checks_declared_icons_and_fallback() {
        use super::FAVICON_SCRIPT;
        assert!(FAVICON_SCRIPT.contains(r#"link[rel~="icon" i]"#));
        assert!(FAVICON_SCRIPT.contains("apple-touch-icon"));
        assert!(FAVICON_SCRIPT.contains("/favicon.ico"));
        assert!(FAVICON_SCRIPT.contains("new URL("));
        assert!(FAVICON_SCRIPT.contains("getImageData"));
        assert!(FAVICON_SCRIPT.contains("btoa("));
        assert!(FAVICON_SCRIPT.contains("rgba"));
        assert!(FAVICON_SCRIPT.contains("none"));
    }

    #[test]
    fn site_origin_extracts_http_origin_and_skips_other_schemes() {
        use super::site_origin;
        assert_eq!(
            site_origin("https://example.com/a?b#c").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            site_origin("http://127.0.0.1:8765/static").as_deref(),
            Some("http://127.0.0.1:8765")
        );
        assert_eq!(
            site_origin("https://user:pass@Example.COM:8443/x").as_deref(),
            Some("https://example.com:8443")
        );
        assert_eq!(site_origin("about:blank"), None);
        assert_eq!(site_origin("file:///c:/x"), None);
        assert_eq!(site_origin("https:///x"), None);
        assert_eq!(site_origin(""), None);
    }

    #[test]
    fn collect_origins_prioritizes_tabs_dedupes_and_caps() {
        use super::{MAX_CLEAR_ORIGINS, collect_origins};
        let origins = collect_origins(
            [
                "https://history.example/a",
                "https://dup.example/one",
                "about:blank",
            ]
            .into_iter(),
            [
                "https://tab.example/x",
                "https://dup.example/two",
                "https://history.example/b",
            ]
            .into_iter(),
        );
        assert_eq!(
            origins,
            vec![
                "https://tab.example",
                "https://dup.example",
                "https://history.example"
            ]
        );
        let many: Vec<String> = (0..MAX_CLEAR_ORIGINS + 5)
            .map(|i| format!("https://{i}.example/"))
            .collect();
        let urls: Vec<&str> = many.iter().map(String::as_str).collect();
        let capped = collect_origins(std::iter::empty(), urls.iter().copied());
        assert_eq!(capped.len(), MAX_CLEAR_ORIGINS);
        assert_eq!(capped[0], "https://0.example");
    }

    #[test]
    fn find_status_formats_counts_and_clears() {
        use super::parse_find_status;
        assert_eq!(parse_find_status("1 5"), "1 of 5");
        assert_eq!(parse_find_status(" 3   12 "), "3 of 12");
        assert_eq!(parse_find_status("0 0"), "no matches");
        assert_eq!(parse_find_status(""), "no matches");
        assert_eq!(parse_find_status("junk"), "no matches");
        assert_eq!(parse_find_status("0 5"), "1 of 5");
        assert_eq!(parse_find_status("9 5"), "5 of 5");
    }

    #[test]
    fn find_script_escapes_query_and_keeps_direction() {
        use super::find_script;
        let script = find_script("a\"b\nc", -1);
        assert!(script.contains(r#"const q = "a\"b\nc";"#));
        assert!(script.contains("-1 > 0"));
    }
}
