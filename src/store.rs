use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

const MAX_HISTORY: usize = 5000;
const MAX_BOOKMARKS: usize = 1000;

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

pub struct Store {
    dir: PathBuf,
    pub history: Vec<HistoryEntry>,
    pub session: Vec<String>,
    pub bookmarks: Vec<Bookmark>,
    history_dirty: bool,
    bookmarks_dirty: bool,
}

impl Store {
    pub fn open(dir: PathBuf) -> Self {
        if let Err(e) = fs::create_dir_all(&dir) {
            eprintln!("bloodline: cannot create data dir {}: {e}", dir.display());
        }
        let history = load_history(&dir.join("history.json"));
        let session = load_urls(&dir.join("session.json"));
        let bookmarks = load_bookmarks(&dir.join("bookmarks.json"));
        Self {
            dir,
            history,
            session,
            bookmarks,
            history_dirty: false,
            bookmarks_dirty: false,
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

    pub fn save_session(&mut self, urls: &[String]) {
        if self.session == urls {
            return;
        }
        self.session = urls.to_vec();
        write_json(
            &self.dir.join("session.json"),
            &json!({ "version": 1, "urls": urls }),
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

fn load_urls(path: &Path) -> Vec<String> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            eprintln!("bloodline: cannot read {}: {e}", path.display());
            return Vec::new();
        }
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(v) => v["urls"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
        Err(e) => {
            eprintln!(
                "bloodline: {} is corrupt ({e}); ignoring saved session",
                path.display()
            );
            Vec::new()
        }
    }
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
    use super::{Bookmark, Store};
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
    fn session_round_trips() {
        let dir = temp_dir("session");
        let mut store = Store::open(dir.clone());
        store.save_session(&[
            "https://a.example/".to_string(),
            "https://b.example/".to_string(),
        ]);
        let reloaded = Store::open(dir.clone());
        assert_eq!(
            reloaded.session,
            vec!["https://a.example/", "https://b.example/"]
        );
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
}
