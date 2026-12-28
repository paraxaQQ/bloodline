use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

const MAX_HISTORY: usize = 5000;

#[derive(Clone, Debug)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    pub visited_ms: u64,
}

pub struct Store {
    dir: PathBuf,
    pub history: Vec<HistoryEntry>,
    pub session: Vec<String>,
    history_dirty: bool,
}

impl Store {
    pub fn open(dir: PathBuf) -> Self {
        if let Err(e) = fs::create_dir_all(&dir) {
            eprintln!("bloodline: cannot create data dir {}: {e}", dir.display());
        }
        let history = load_history(&dir.join("history.json"));
        let session = load_urls(&dir.join("session.json"));
        Self {
            dir,
            history,
            session,
            history_dirty: false,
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

fn write_history(path: &Path, history: &[HistoryEntry]) {
    let items: Vec<Value> = history
        .iter()
        .map(|h| json!({ "url": h.url, "title": h.title, "visited_ms": h.visited_ms }))
        .collect();
    write_json(path, &json!({ "version": 1, "history": items }));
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
    use super::Store;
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
}
