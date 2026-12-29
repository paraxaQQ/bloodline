use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

const MAX_HISTORY: usize = 5000;
const MAX_BOOKMARKS: usize = 1000;
const MAX_DOWNLOADS: usize = 200;

#[derive(Clone, Debug)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    pub visited_ms: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Bookmark {
    pub url: String,
    pub title: String,
    pub added_ms: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionTab {
    pub url: String,
    pub title: String,
    pub zoom: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionState {
    pub tabs: Vec<SessionTab>,
    pub active: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DownloadRecord {
    pub filename: String,
    pub path: String,
    pub state: String,
    pub received: u64,
    pub total: u64,
    pub added_ms: u64,
}

pub struct Store {
    dir: PathBuf,
    pub history: Vec<HistoryEntry>,
    pub session: SessionState,
    pub bookmarks: Vec<Bookmark>,
    pub downloads: Vec<DownloadRecord>,
    history_dirty: bool,
    bookmarks_dirty: bool,
    downloads_dirty: bool,
}

impl Store {
    pub fn open(dir: PathBuf) -> Self {
        if let Err(e) = fs::create_dir_all(&dir) {
            eprintln!("bloodline: cannot create data dir {}: {e}", dir.display());
        }
        let history = load_history(&dir.join("history.json"));
        let session = load_session(&dir.join("session.json"));
        let bookmarks = load_bookmarks(&dir.join("bookmarks.json"));
        let downloads = load_downloads(&dir.join("downloads.json"));
        Self {
            dir,
            history,
            session,
            bookmarks,
            downloads,
            history_dirty: false,
            bookmarks_dirty: false,
            downloads_dirty: false,
        }
    }

    pub fn record(&mut self, url: &str, title: &str) {
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return;
        }
        let now = now_ms();
        if let Some(last) = self.history.last_mut() {
            if last.url == url {
                if !title.is_empty() && last.title != title {
                    last.title = title.to_string();
                }
                last.visited_ms = now;
                self.history_dirty = true;
                return;
            }
        }
        self.history.push(HistoryEntry {
            url: url.to_string(),
            title: title.to_string(),
            visited_ms: now,
        });
        if self.history.len() > MAX_HISTORY {
            let excess = self.history.len() - MAX_HISTORY;
            self.history.drain(..excess);
        }
        self.history_dirty = true;
    }

    pub fn flush(&mut self) {
        if self.history_dirty {
            self.history_dirty = false;
            write_history(&self.dir.join("history.json"), &self.history);
        }
        if self.bookmarks_dirty {
            self.bookmarks_dirty = false;
            write_bookmarks(&self.dir.join("bookmarks.json"), &self.bookmarks);
        }
        if self.downloads_dirty {
            self.downloads_dirty = false;
            write_downloads(&self.dir.join("downloads.json"), &self.downloads);
        }
    }

    pub fn clear_history(&mut self) -> bool {
        let had = !self.history.is_empty();
        self.history.clear();
        self.history_dirty = false;
        write_history(&self.dir.join("history.json"), &self.history);
        had
    }

    pub fn clear_bookmarks(&mut self) -> bool {
        let had = !self.bookmarks.is_empty();
        self.bookmarks.clear();
        self.bookmarks_dirty = false;
        write_bookmarks(&self.dir.join("bookmarks.json"), &self.bookmarks);
        had
    }

    pub fn clear_downloads(&mut self) -> bool {
        let had = !self.downloads.is_empty();
        self.downloads.clear();
        self.downloads_dirty = false;
        write_downloads(&self.dir.join("downloads.json"), &self.downloads);
        had
    }

    pub fn record_download(
        &mut self,
        filename: &str,
        path: &str,
        received: u64,
        total: u64,
        state: &str,
    ) -> bool {
        if path.is_empty() {
            return false;
        }
        if let Some(d) = self.downloads.iter_mut().find(|d| d.path == path) {
            if d.state == state && d.received == received && d.total == total {
                return false;
            }
            d.filename = filename.to_string();
            d.state = state.to_string();
            d.received = received;
            d.total = total;
        } else {
            self.downloads.push(DownloadRecord {
                filename: filename.to_string(),
                path: path.to_string(),
                state: state.to_string(),
                received,
                total,
                added_ms: now_ms(),
            });
            if self.downloads.len() > MAX_DOWNLOADS {
                let excess = self.downloads.len() - MAX_DOWNLOADS;
                self.downloads.drain(..excess);
            }
        }
        self.downloads_dirty = true;
        true
    }

    pub fn is_bookmarked(&self, url: &str) -> bool {
        self.bookmarks.iter().any(|b| b.url == url)
    }

    pub fn add_bookmark(&mut self, url: &str, title: &str) -> bool {
        if !is_http(url) {
            return false;
        }
        let now = now_ms();
        if let Some(idx) = self.bookmarks.iter().position(|b| b.url == url) {
            let mut existing = self.bookmarks.remove(idx);
            existing.title = title.to_string();
            existing.added_ms = now;
            self.bookmarks.insert(0, existing);
        } else {
            self.bookmarks.insert(
                0,
                Bookmark {
                    url: url.to_string(),
                    title: title.to_string(),
                    added_ms: now,
                },
            );
            self.bookmarks.truncate(MAX_BOOKMARKS);
        }
        self.bookmarks_dirty = true;
        true
    }

    pub fn toggle_bookmark(&mut self, url: &str, title: &str) -> bool {
        if !is_http(url) {
            return false;
        }
        if self.remove_bookmark(url) {
            return false;
        }
        self.add_bookmark(url, title)
    }

    pub fn remove_bookmark(&mut self, url: &str) -> bool {
        let Some(idx) = self.bookmarks.iter().position(|b| b.url == url) else {
            return false;
        };
        self.bookmarks.remove(idx);
        self.bookmarks_dirty = true;
        true
    }

    pub fn save_session(&mut self, state: &SessionState) {
        if self.session == *state {
            return;
        }
        self.session = state.clone();
        let tabs: Vec<Value> = state
            .tabs
            .iter()
            .map(|t| json!({ "url": t.url, "title": t.title, "zoom": t.zoom }))
            .collect();
        write_json(
            &self.dir.join("session.json"),
            &json!({ "version": 2, "tabs": tabs, "active": state.active }),
        );
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn is_http(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

fn load_history(path: &Path) -> Vec<HistoryEntry> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            eprintln!("bloodline: cannot read {}: {e}", path.display());
            return Vec::new();
        }
    };
    let value: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            eprintln!(
                "bloodline: {} is corrupt ({e}); starting with empty history",
                path.display()
            );
            let _ = fs::rename(path, path.with_extension("json.bak"));
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    if let Some(items) = value["history"].as_array() {
        for item in items {
            if let (Some(url), Some(title)) = (item["url"].as_str(), item["title"].as_str()) {
                out.push(HistoryEntry {
                    url: url.to_string(),
                    title: title.to_string(),
                    visited_ms: item["visited_ms"].as_u64().unwrap_or(0),
                });
            }
        }
    }
    out
}

fn load_session(path: &Path) -> SessionState {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return SessionState::default(),
        Err(e) => {
            eprintln!("bloodline: cannot read {}: {e}", path.display());
            return SessionState::default();
        }
    };
    let value: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            eprintln!(
                "bloodline: {} is corrupt ({e}); ignoring saved session",
                path.display()
            );
            let _ = fs::rename(path, path.with_extension("json.bak"));
            return SessionState::default();
        }
    };
    if let Some(items) = value["tabs"].as_array() {
        let mut tabs = Vec::new();
        for item in items {
            let Some(url) = item["url"].as_str() else {
                continue;
            };
            let zoom = item["zoom"]
                .as_f64()
                .map(|z| z as f32)
                .filter(|z| z.is_finite() && *z >= 0.25 && *z <= 5.0)
                .unwrap_or(1.0);
            tabs.push(SessionTab {
                url: url.to_string(),
                title: item["title"].as_str().unwrap_or("").to_string(),
                zoom,
            });
        }
        let active = value["active"]
            .as_u64()
            .map(|i| i as usize)
            .filter(|i| *i < tabs.len());
        return SessionState { tabs, active };
    }
    // version 1 stored a plain url list with no title, zoom or active tab
    let tabs = value["urls"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str())
                .map(|url| SessionTab {
                    url: url.to_string(),
                    title: String::new(),
                    zoom: 1.0,
                })
                .collect()
        })
        .unwrap_or_default();
    SessionState { tabs, active: None }
}

fn load_bookmarks(path: &Path) -> Vec<Bookmark> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            eprintln!("bloodline: cannot read {}: {e}", path.display());
            return Vec::new();
        }
    };
    let value: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            eprintln!(
                "bloodline: {} is corrupt ({e}); starting with empty bookmarks",
                path.display()
            );
            let _ = fs::rename(path, path.with_extension("json.bak"));
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    if let Some(items) = value["bookmarks"].as_array() {
        for item in items {
            if let (Some(url), Some(title)) = (item["url"].as_str(), item["title"].as_str())
                && is_http(url)
            {
                out.push(Bookmark {
                    url: url.to_string(),
                    title: title.to_string(),
                    added_ms: item["added_ms"].as_u64().unwrap_or(0),
                });
            }
        }
    }
    out.truncate(MAX_BOOKMARKS);
    out
}

fn load_downloads(path: &Path) -> Vec<DownloadRecord> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            eprintln!("bloodline: cannot read {}: {e}", path.display());
            return Vec::new();
        }
    };
    let value: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            eprintln!(
                "bloodline: {} is corrupt ({e}); starting with empty downloads",
                path.display()
            );
            let _ = fs::rename(path, path.with_extension("json.bak"));
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    if let Some(items) = value["downloads"].as_array() {
        for item in items {
            let (Some(filename), Some(path)) = (item["filename"].as_str(), item["path"].as_str())
            else {
                continue;
            };
            out.push(DownloadRecord {
                filename: filename.to_string(),
                path: path.to_string(),
                state: item["state"].as_str().unwrap_or("completed").to_string(),
                received: item["received"].as_u64().unwrap_or(0),
                total: item["total"].as_u64().unwrap_or(0),
                added_ms: item["added_ms"].as_u64().unwrap_or(0),
            });
        }
    }
    if out.len() > MAX_DOWNLOADS {
        let excess = out.len() - MAX_DOWNLOADS;
        out.drain(..excess);
    }
    out
}

fn write_history(path: &Path, history: &[HistoryEntry]) {
    let items: Vec<Value> = history
        .iter()
        .map(|h| json!({ "url": h.url, "title": h.title, "visited_ms": h.visited_ms }))
        .collect();
    write_json(path, &json!({ "version": 1, "history": items }));
}

fn write_bookmarks(path: &Path, bookmarks: &[Bookmark]) {
    let items: Vec<Value> = bookmarks
        .iter()
        .map(|b| json!({ "url": b.url, "title": b.title, "added_ms": b.added_ms }))
        .collect();
    write_json(path, &json!({ "version": 1, "bookmarks": items }));
}

fn write_downloads(path: &Path, downloads: &[DownloadRecord]) {
    let items: Vec<Value> = downloads
        .iter()
        .map(|d| {
            json!({
                "filename": d.filename,
                "path": d.path,
                "state": d.state,
                "received": d.received,
                "total": d.total,
                "added_ms": d.added_ms
            })
        })
        .collect();
    write_json(path, &json!({ "version": 1, "downloads": items }));
}

fn write_json(path: &Path, value: &Value) {
    let text = match serde_json::to_string_pretty(value) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("bloodline: cannot encode {}: {e}", path.display());
            return;
        }
    };
    let tmp = path.with_extension("json.tmp");
    if let Err(e) = fs::write(&tmp, text) {
        eprintln!("bloodline: cannot write {}: {e}", tmp.display());
        return;
    }
    if let Err(e) = fs::rename(&tmp, path) {
        eprintln!("bloodline: cannot replace {}: {e}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::{Bookmark, SessionState, SessionTab, Store};
    use std::fs;
    use std::path::PathBuf;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "bloodline-test-{name}-{}-{}",
            std::process::id(),
            super::now_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn history_round_trips_and_skips_non_http() {
        let dir = temp_dir("history");
        let mut store = Store::open(dir.clone());
        store.record("about:blank", "blank");
        store.record("https://example.com/", "Example");
        store.record("https://example.com/", "Example Domain");
        store.record("https://docs.rs/", "");
        store.flush();
        assert_eq!(store.history.len(), 2);
        assert_eq!(store.history[0].title, "Example Domain");

        let reloaded = Store::open(dir.clone());
        assert_eq!(reloaded.history.len(), 2);
        assert_eq!(reloaded.history[1].url, "https://docs.rs/");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_history_is_moved_aside() {
        let dir = temp_dir("corrupt");
        fs::write(dir.join("history.json"), "{not json").unwrap();
        let store = Store::open(dir.clone());
        assert!(store.history.is_empty());
        assert!(dir.join("history.json.bak").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn session_round_trips_with_active_tab_and_zoom() {
        let dir = temp_dir("session");
        let mut store = Store::open(dir.clone());
        let state = SessionState {
            tabs: vec![
                SessionTab {
                    url: "https://a.example/".to_string(),
                    title: "A".to_string(),
                    zoom: 1.0,
                },
                SessionTab {
                    url: "https://b.example/".to_string(),
                    title: "B".to_string(),
                    zoom: 1.25,
                },
            ],
            active: Some(1),
        };
        store.save_session(&state);
        let reloaded = Store::open(dir.clone());
        assert_eq!(reloaded.session, state);
        let saved: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join("session.json")).unwrap()).unwrap();
        assert_eq!(saved["version"], 2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn session_reads_version_1_url_list() {
        let dir = temp_dir("session-v1");
        fs::write(
            dir.join("session.json"),
            r#"{"version":1,"urls":["https://a.example/","https://b.example/"]}"#,
        )
        .unwrap();
        let store = Store::open(dir.clone());
        assert_eq!(
            store.session,
            SessionState {
                tabs: vec![
                    super::SessionTab {
                        url: "https://a.example/".to_string(),
                        title: String::new(),
                        zoom: 1.0,
                    },
                    super::SessionTab {
                        url: "https://b.example/".to_string(),
                        title: String::new(),
                        zoom: 1.0,
                    },
                ],
                active: None,
            }
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn session_ignores_bad_zoom_and_out_of_range_active() {
        let dir = temp_dir("session-badfields");
        fs::write(
            dir.join("session.json"),
            r#"{"version":2,"tabs":[{"url":"https://a.example/","title":"A","zoom":-3}],"active":4}"#,
        )
        .unwrap();
        let store = Store::open(dir.clone());
        assert_eq!(store.session.tabs.len(), 1);
        assert_eq!(store.session.tabs[0].zoom, 1.0);
        assert_eq!(store.session.active, None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_session_is_moved_aside() {
        let dir = temp_dir("session-corrupt");
        fs::write(dir.join("session.json"), "{not json").unwrap();
        let store = Store::open(dir.clone());
        assert!(store.session.tabs.is_empty());
        assert!(dir.join("session.json.bak").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bookmarks_round_trip_across_reopen() {
        let dir = temp_dir("bookmarks");
        let mut store = Store::open(dir.clone());
        assert!(store.bookmarks.is_empty());
        assert!(!store.is_bookmarked("https://a.example/"));
        assert!(store.add_bookmark("https://a.example/", "A"));
        assert!(store.add_bookmark("http://b.example/", "B"));
        assert!(store.is_bookmarked("https://a.example/"));
        assert_eq!(store.bookmarks.len(), 2);
        let newest = store.bookmarks[0].clone();
        let oldest = store.bookmarks[1].clone();
        assert_eq!(newest.url, "http://b.example/");
        assert_eq!(oldest.url, "https://a.example/");
        store.flush();

        let saved: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join("bookmarks.json")).unwrap()).unwrap();
        assert_eq!(saved["version"], 1);
        assert_eq!(saved["bookmarks"].as_array().unwrap().len(), 2);

        let reloaded = Store::open(dir.clone());
        assert_eq!(
            reloaded.bookmarks,
            vec![
                Bookmark {
                    url: "http://b.example/".to_string(),
                    title: "B".to_string(),
                    added_ms: newest.added_ms,
                },
                Bookmark {
                    url: "https://a.example/".to_string(),
                    title: "A".to_string(),
                    added_ms: oldest.added_ms,
                },
            ]
        );
        assert!(reloaded.is_bookmarked("http://b.example/"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn toggle_bookmark_adds_then_removes() {
        let dir = temp_dir("bookmarks-toggle");
        let mut store = Store::open(dir.clone());
        assert!(store.toggle_bookmark("https://example.com/", "Example"));
        assert!(store.is_bookmarked("https://example.com/"));
        assert_eq!(store.bookmarks.len(), 1);
        assert!(!store.toggle_bookmark("https://example.com/", "Example"));
        assert!(!store.is_bookmarked("https://example.com/"));
        assert!(store.bookmarks.is_empty());
        assert!(!store.remove_bookmark("https://example.com/"));
        store.flush();
        let reloaded = Store::open(dir.clone());
        assert!(reloaded.bookmarks.is_empty());
        assert!(!reloaded.is_bookmarked("https://example.com/"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn non_http_bookmarks_are_ignored() {
        let dir = temp_dir("bookmarks-nonhttp");
        let mut store = Store::open(dir.clone());
        for url in [
            "about:blank",
            "file:///c:/x",
            "javascript:alert(1)",
            "chrome://settings",
            "example.com",
            "",
        ] {
            assert!(!store.toggle_bookmark(url, "nope"), "{url}");
            assert!(!store.add_bookmark(url, "nope"), "{url}");
            assert!(!store.remove_bookmark(url), "{url}");
        }
        assert!(store.bookmarks.is_empty());
        assert!(!store.is_bookmarked("about:blank"));
        store.flush();
        assert!(!dir.join("bookmarks.json").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn readding_bookmark_updates_title_without_duplicate() {
        let dir = temp_dir("bookmarks-readd");
        let mut store = Store::open(dir.clone());
        assert!(store.add_bookmark("https://a.example/", "Old A"));
        assert!(store.add_bookmark("https://b.example/", "B"));
        store.bookmarks[1].added_ms = 1;
        assert!(store.add_bookmark("https://a.example/", "New A"));
        assert_eq!(store.bookmarks.len(), 2);
        assert_eq!(store.bookmarks[0].url, "https://a.example/");
        assert_eq!(store.bookmarks[0].title, "New A");
        assert!(store.bookmarks[0].added_ms > 1);
        assert_eq!(store.bookmarks[1].url, "https://b.example/");
        store.flush();
        let reloaded = Store::open(dir.clone());
        assert_eq!(reloaded.bookmarks, store.bookmarks);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_bookmarks_is_moved_aside() {
        let dir = temp_dir("bookmarks-corrupt");
        let path = dir.join("bookmarks.json");
        fs::write(&path, "{not json").unwrap();
        let mut store = Store::open(dir.clone());
        assert!(store.bookmarks.is_empty());
        assert!(!path.exists());
        assert_eq!(
            fs::read_to_string(dir.join("bookmarks.json.bak")).unwrap(),
            "{not json"
        );
        assert!(store.add_bookmark("https://example.com/", "Example"));
        store.flush();
        let reloaded = Store::open(dir.clone());
        assert_eq!(reloaded.bookmarks.len(), 1);
        assert_eq!(reloaded.bookmarks[0].url, "https://example.com/");
        assert_eq!(
            fs::read_to_string(dir.join("bookmarks.json.bak")).unwrap(),
            "{not json"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bookmarks_are_capped_at_1000() {
        let dir = temp_dir("bookmarks-cap");
        let mut store = Store::open(dir.clone());
        for i in 0..1001 {
            assert!(store.add_bookmark(&format!("https://example.com/{i}"), "t"));
        }
        assert_eq!(store.bookmarks.len(), 1000);
        assert_eq!(store.bookmarks[0].url, "https://example.com/1000");
        assert!(!store.is_bookmarked("https://example.com/0"));
        assert!(store.is_bookmarked("https://example.com/1"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn downloads_round_trip_and_dedupe_by_path() {
        let dir = temp_dir("downloads");
        let mut store = Store::open(dir.clone());
        assert!(store.downloads.is_empty());
        assert!(!store.record_download("a.txt", "", 0, 0, "completed"));
        assert!(store.record_download("a.txt", "/tmp/a.txt", 10, 10, "completed"));
        assert!(!store.record_download("a.txt", "/tmp/a.txt", 10, 10, "completed"));
        assert!(store.record_download("a.txt", "/tmp/a.txt", 12, 12, "completed"));
        assert!(store.record_download("b.txt", "/tmp/b.txt", 5, 5, "completed"));
        assert_eq!(store.downloads.len(), 2);
        assert_eq!(store.downloads[0].received, 12);
        store.flush();
        let reloaded = Store::open(dir.clone());
        assert_eq!(reloaded.downloads.len(), 2);
        assert_eq!(reloaded.downloads[0].filename, "a.txt");
        assert_eq!(reloaded.downloads[1].path, "/tmp/b.txt");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_downloads_is_moved_aside() {
        let dir = temp_dir("downloads-corrupt");
        fs::write(dir.join("downloads.json"), "{not json").unwrap();
        let store = Store::open(dir.clone());
        assert!(store.downloads.is_empty());
        assert!(dir.join("downloads.json.bak").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn clear_history_empties_list_and_writes_file() {
        let dir = temp_dir("history-clear");
        let mut store = Store::open(dir.clone());
        assert!(!store.clear_history());
        store.record("https://example.com/", "Example");
        store.add_bookmark("https://example.com/", "Example");
        store.record_download("a.txt", "/tmp/a.txt", 10, 10, "completed");
        store.flush();
        assert!(store.clear_history());
        assert!(store.history.is_empty());
        assert!(!store.clear_history());
        let saved: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join("history.json")).unwrap()).unwrap();
        assert_eq!(saved["version"], 1);
        assert!(saved["history"].as_array().unwrap().is_empty());
        assert!(!dir.join("history.json.tmp").exists());
        let reloaded = Store::open(dir.clone());
        assert!(reloaded.history.is_empty());
        assert_eq!(reloaded.bookmarks.len(), 1);
        assert_eq!(reloaded.downloads.len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn clear_bookmarks_empties_list_and_writes_file() {
        let dir = temp_dir("bookmarks-clear");
        let mut store = Store::open(dir.clone());
        assert!(!store.clear_bookmarks());
        store.add_bookmark("https://example.com/", "Example");
        assert!(store.clear_bookmarks());
        assert!(store.bookmarks.is_empty());
        assert!(!store.clear_bookmarks());
        let saved: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join("bookmarks.json")).unwrap()).unwrap();
        assert_eq!(saved["version"], 1);
        assert!(saved["bookmarks"].as_array().unwrap().is_empty());
        assert!(Store::open(dir.clone()).bookmarks.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn clear_downloads_empties_list_and_writes_file() {
        let dir = temp_dir("downloads-clear");
        let mut store = Store::open(dir.clone());
        assert!(!store.clear_downloads());
        store.record_download("a.txt", "/tmp/a.txt", 10, 10, "completed");
        assert!(store.clear_downloads());
        assert!(store.downloads.is_empty());
        assert!(!store.clear_downloads());
        let saved: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join("downloads.json")).unwrap()).unwrap();
        assert_eq!(saved["version"], 1);
        assert!(saved["downloads"].as_array().unwrap().is_empty());
        assert!(Store::open(dir.clone()).downloads.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
