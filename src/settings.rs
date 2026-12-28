use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::engine::LaunchConfig;

const VERSION: u64 = 1;
const DEFAULT_PORT: u16 = 9222;

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub connect: Option<String>,
    pub tunnel: Option<Vec<String>>,
    pub engine: Option<Vec<String>>,
    pub port: u16,
    pub profile_dir: String,
    pub download_dir: String,
}

enum LoadError {
    Invalid(String),
    Unsupported(String),
}

impl Settings {
    pub fn from_launch(cfg: &LaunchConfig) -> Settings {
        Settings {
            connect: cfg.connect.clone(),
            tunnel: cfg.tunnel.clone(),
            engine: cfg.engine.clone(),
            port: cfg.port,
            profile_dir: cfg.profile_dir.to_string_lossy().into_owned(),
            download_dir: cfg.download_dir.clone(),
        }
    }

    pub fn to_launch(&self, initial_url: Option<String>) -> LaunchConfig {
        LaunchConfig {
            connect: self.connect.clone(),
            tunnel: self.tunnel.clone(),
            engine: self.engine.clone(),
            port: self.port,
            profile_dir: PathBuf::from(&self.profile_dir),
            download_dir: self.download_dir.clone(),
            initial_url,
        }
    }

    pub fn load(path: &Path) -> Option<Settings> {
        let bytes = match fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(e) => {
                eprintln!(
                    "bloodline: cannot read {}: {e}; ignoring saved settings",
                    path.display()
                );
                return None;
            }
        };
        let value: Value = match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(e) => {
                eprintln!(
                    "bloodline: {} is corrupt ({e}); ignoring saved settings",
                    path.display()
                );
                move_aside(path);
                return None;
            }
        };
        match parse(&value) {
            Ok(s) => Some(s),
            Err(LoadError::Invalid(why)) => {
                eprintln!(
                    "bloodline: {} is invalid ({why}); ignoring saved settings",
                    path.display()
                );
                move_aside(path);
                None
            }
            Err(LoadError::Unsupported(why)) => {
                eprintln!(
                    "bloodline: {} has {why}; leaving it untouched",
                    path.display()
                );
                None
            }
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let value = json!({
            "version": VERSION,
            "connect": self.connect,
            "tunnel": self.tunnel,
            "engine": self.engine,
            "port": self.port,
            "profile_dir": self.profile_dir,
            "download_dir": self.download_dir,
        });
        let text = serde_json::to_string_pretty(&value)
            .map_err(|e| format!("cannot encode {}: {e}", path.display()))?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, text).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
        if let Err(e) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("cannot replace {}: {e}", path.display()));
        }
        Ok(())
    }
}

fn parse(value: &Value) -> Result<Settings, LoadError> {
    let obj = value
        .as_object()
        .ok_or_else(|| LoadError::Invalid("top level is not an object".to_string()))?;
    match obj.get("version") {
        Some(v) => match v.as_i64() {
            Some(n) if n as u64 == VERSION => {}
            Some(n) => return Err(LoadError::Unsupported(format!("version {n}"))),
            None => return Err(LoadError::Invalid("version is not an integer".to_string())),
        },
        None => return Err(LoadError::Invalid("missing version".to_string())),
    }

    let connect = mode_connect(obj)?;
    let tunnel = mode_command(obj, "tunnel")?;
    let engine = mode_command(obj, "engine")?;
    if connect.is_none() && tunnel.is_none() && engine.is_none() {
        return Err(LoadError::Invalid(
            "none of connect, tunnel or engine is set".to_string(),
        ));
    }

    let port = match obj.get("port") {
        None => DEFAULT_PORT,
        Some(v) => match v.as_u64() {
            Some(n) if (1..=u64::from(u16::MAX)).contains(&n) => n as u16,
            _ => {
                return Err(LoadError::Invalid(
                    "port is not a number in 1..=65535".to_string(),
                ));
            }
        },
    };

    Ok(Settings {
        connect,
        tunnel,
        engine,
        port,
        profile_dir: required_string(obj, "profile_dir")?,
        download_dir: required_string(obj, "download_dir")?,
    })
}

fn mode_connect(obj: &Map<String, Value>) -> Result<Option<String>, LoadError> {
    match obj.get("connect") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(Some(s.clone())),
        Some(Value::String(_)) => Err(LoadError::Invalid("connect is empty".to_string())),
        Some(_) => Err(LoadError::Invalid("connect is not a string".to_string())),
    }
}

fn mode_command(obj: &Map<String, Value>, key: &str) -> Result<Option<Vec<String>>, LoadError> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            if items.is_empty() {
                return Err(LoadError::Invalid(format!("{key} is an empty command")));
            }
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item.as_str() {
                    Some(s) => out.push(s.to_string()),
                    None => {
                        return Err(LoadError::Invalid(format!(
                            "{key} contains a non-string argument"
                        )));
                    }
                }
            }
            Ok(Some(out))
        }
        Some(_) => Err(LoadError::Invalid(format!("{key} is not an array"))),
    }
}

fn required_string(obj: &Map<String, Value>, key: &str) -> Result<String, LoadError> {
    match obj.get(key) {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.clone()),
        Some(Value::String(_)) => Err(LoadError::Invalid(format!("{key} is empty"))),
        Some(_) => Err(LoadError::Invalid(format!("{key} is not a string"))),
        None => Err(LoadError::Invalid(format!("missing {key}"))),
    }
}

fn move_aside(path: &Path) {
    let bak = path.with_extension("json.bak");
    if let Err(e) = fs::rename(path, &bak) {
        eprintln!(
            "bloodline: cannot move {} to {}: {e}",
            path.display(),
            bak.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_PORT, Settings};
    use crate::engine::LaunchConfig;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(name: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "bloodline-settings-test-{name}-{}-{ms}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample() -> Settings {
        Settings {
            connect: Some("root@host:9222".to_string()),
            tunnel: None,
            engine: None,
            port: 9222,
            profile_dir: r"C:\Users\you\AppData\Local\bloodline\profile".to_string(),
            download_dir: r"C:\Users\you\AppData\Local\bloodline\downloads".to_string(),
        }
    }

    fn valid_json(extra: &str) -> String {
        format!(
            r#"{{"version":1,"connect":"root@host:9222","tunnel":null,"engine":null,"port":9222,"profile_dir":"C:\\p","download_dir":"C:\\d"{extra}}}"#
        )
    }

    fn assert_moved_aside(dir: &Path, content: &[u8]) {
        let path = dir.join("settings.json");
        fs::write(&path, content).unwrap();
        assert!(Settings::load(&path).is_none());
        assert!(!path.exists());
        assert_eq!(fs::read(dir.join("settings.json.bak")).unwrap(), content);
    }

    #[test]
    fn connect_mode_round_trips() {
        let dir = temp_dir("connect");
        let path = dir.join("settings.json");
        let settings = sample();
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path), Some(settings.clone()));

        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains('\n'), "settings should be pretty printed");
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["version"], 1);
        assert_eq!(value["connect"], "root@host:9222");
        assert!(value["tunnel"].is_null());
        assert!(value["engine"].is_null());
        assert_eq!(value["port"], 9222);
        assert_eq!(value["profile_dir"], settings.profile_dir);
        assert_eq!(value["download_dir"], settings.download_dir);
        assert!(!path.with_extension("json.tmp").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn tunnel_mode_round_trips_with_spaced_args() {
        let dir = temp_dir("tunnel");
        let path = dir.join("settings.json");
        let settings = Settings {
            connect: None,
            tunnel: Some(vec![
                "ssh".to_string(),
                "-N".to_string(),
                "-o".to_string(),
                "ExitOnForwardFailure=yes".to_string(),
                "-o".to_string(),
                "BatchMode=yes".to_string(),
                "-i".to_string(),
                r"C:\Users\you name\.ssh\id_ed25519".to_string(),
                "-L".to_string(),
                "9222:127.0.0.1:9222".to_string(),
                "root@host".to_string(),
            ]),
            engine: None,
            port: 9333,
            profile_dir: r"C:\Users\you\profile dir".to_string(),
            download_dir: r"C:\Users\you\My Downloads".to_string(),
        };
        settings.save(&path).unwrap();
        let loaded = Settings::load(&path).unwrap();
        assert_eq!(loaded, settings);
        assert_eq!(loaded.port, 9333);
        assert_eq!(
            loaded.tunnel.as_ref().unwrap()[7],
            r"C:\Users\you name\.ssh\id_ed25519"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn engine_mode_round_trips() {
        let dir = temp_dir("engine");
        let path = dir.join("settings.json");
        let settings = Settings {
            connect: None,
            tunnel: None,
            engine: Some(vec![
                "wsl.exe".to_string(),
                "--exec".to_string(),
                "/home/you/.local/bin/blood-browser".to_string(),
                "serve".to_string(),
                "--cdp".to_string(),
                "--port".to_string(),
                "9222".to_string(),
                "--process-per-page".to_string(),
                "--user-data-dir".to_string(),
                "/home/you/my profile".to_string(),
            ]),
            port: 9222,
            profile_dir: "/home/you/my profile".to_string(),
            download_dir: "/mnt/c/Users/you/Downloads".to_string(),
        };
        settings.save(&path).unwrap();
        let loaded = Settings::load(&path).unwrap();
        assert_eq!(loaded, settings);
        let value: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert!(value["tunnel"].is_null());
        assert_eq!(value["engine"][9], "/home/you/my profile");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn from_launch_and_to_launch_round_trip() {
        let cfg = LaunchConfig {
            connect: None,
            tunnel: Some(vec![
                "ssh".to_string(),
                "-N".to_string(),
                "root@host".to_string(),
            ]),
            engine: None,
            port: 9444,
            profile_dir: PathBuf::from(r"C:\data\profile"),
            download_dir: r"C:\data\downloads".to_string(),
            initial_url: Some("https://example.com/".to_string()),
        };
        let settings = Settings::from_launch(&cfg);
        assert_eq!(settings.tunnel, cfg.tunnel);
        assert_eq!(settings.connect, None);
        assert_eq!(settings.engine, None);
        assert_eq!(settings.port, 9444);
        assert_eq!(settings.profile_dir, r"C:\data\profile");
        assert_eq!(settings.download_dir, r"C:\data\downloads");

        let launch = settings.to_launch(Some("https://example.com/".to_string()));
        assert_eq!(launch.connect, cfg.connect);
        assert_eq!(launch.tunnel, cfg.tunnel);
        assert_eq!(launch.engine, cfg.engine);
        assert_eq!(launch.port, cfg.port);
        assert_eq!(launch.profile_dir, cfg.profile_dir);
        assert_eq!(launch.download_dir, cfg.download_dir);
        assert_eq!(launch.initial_url, Some("https://example.com/".to_string()));

        let no_url = settings.to_launch(None);
        assert_eq!(no_url.initial_url, None);
    }

    #[test]
    fn missing_file_is_silent_none() {
        let dir = temp_dir("missing");
        let path = dir.join("settings.json");
        assert_eq!(Settings::load(&path), None);
        assert!(!path.exists());
        assert!(!dir.join("settings.json.bak").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_json_is_moved_aside_replacing_older_backup() {
        let dir = temp_dir("corrupt");
        fs::write(dir.join("settings.json.bak"), "{older backup").unwrap();
        assert_moved_aside(&dir, b"{not json");
        assert_eq!(
            fs::read_to_string(dir.join("settings.json.bak")).unwrap(),
            "{not json"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn non_utf8_file_is_moved_aside() {
        let dir = temp_dir("nonutf8");
        assert_moved_aside(&dir, &[0xff, 0xfe, 0x00, 0x7b]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn invalid_shapes_are_moved_aside() {
        let bad = [
            r#"{"version":1,"connect":7,"profile_dir":"C:\\p","download_dir":"C:\\d"}"#.to_string(),
            r#"{"version":1,"connect":"","profile_dir":"C:\\p","download_dir":"C:\\d"}"#.to_string(),
            r#"{"version":1,"connect":"h:1","tunnel":"ssh -N","profile_dir":"C:\\p","download_dir":"C:\\d"}"#.to_string(),
            r#"{"version":1,"tunnel":[],"profile_dir":"C:\\p","download_dir":"C:\\d"}"#.to_string(),
            r#"{"version":1,"engine":["ssh",5],"profile_dir":"C:\\p","download_dir":"C:\\d"}"#.to_string(),
            r#"{"version":1,"connect":"h:1","port":"9222","profile_dir":"C:\\p","download_dir":"C:\\d"}"#.to_string(),
            r#"{"version":1,"connect":"h:1","port":null,"profile_dir":"C:\\p","download_dir":"C:\\d"}"#.to_string(),
            r#"{"version":1,"connect":"h:1","port":0,"profile_dir":"C:\\p","download_dir":"C:\\d"}"#.to_string(),
            r#"{"version":1,"connect":"h:1","port":70000,"profile_dir":"C:\\p","download_dir":"C:\\d"}"#.to_string(),
            r#"{"version":1,"connect":"h:1","port":9222.5,"profile_dir":"C:\\p","download_dir":"C:\\d"}"#.to_string(),
            r#"{"version":1,"connect":"h:1","download_dir":"C:\\d"}"#.to_string(),
            r#"{"version":1,"connect":"h:1","profile_dir":"C:\\p"}"#.to_string(),
            r#"{"version":1,"connect":"h:1","profile_dir":5,"download_dir":"C:\\d"}"#.to_string(),
            r#"{"version":1,"connect":"h:1","profile_dir":"","download_dir":"C:\\d"}"#.to_string(),
            r#"{"version":1,"connect":"h:1","profile_dir":"C:\\p","download_dir":"  "}"#.to_string(),
            r#"{"version":"1","connect":"h:1","profile_dir":"C:\\p","download_dir":"C:\\d"}"#.to_string(),
            r#"{"connect":"h:1","profile_dir":"C:\\p","download_dir":"C:\\d"}"#.to_string(),
            r#"{"version":1,"connect":null,"tunnel":null,"engine":null,"port":9222,"profile_dir":"C:\\p","download_dir":"C:\\d"}"#.to_string(),
            r#"["version",1]"#.to_string(),
        ];
        for (i, content) in bad.iter().enumerate() {
            let dir = temp_dir(&format!("bad-{i}"));
            let path = dir.join("settings.json");
            fs::write(&path, content).unwrap();
            assert!(Settings::load(&path).is_none(), "case {i}: {content}");
            assert!(!path.exists(), "case {i} should be moved aside: {content}");
            assert_eq!(
                fs::read_to_string(dir.join("settings.json.bak")).unwrap(),
                *content,
                "case {i}"
            );
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn unsupported_version_is_left_untouched() {
        for version in ["2", "0", "-1", "99"] {
            let dir = temp_dir(&format!("version-{version}"));
            let path = dir.join("settings.json");
            let content = format!(
                r#"{{"version":{version},"connect":"h:1","tunnel":null,"engine":null,"port":9222,"profile_dir":"C:\\p","download_dir":"C:\\d"}}"#
            );
            fs::write(&path, &content).unwrap();
            assert_eq!(Settings::load(&path), None, "version {version}");
            assert!(path.exists(), "version {version} must stay in place");
            assert_eq!(fs::read_to_string(&path).unwrap(), content);
            assert!(!dir.join("settings.json.bak").exists());
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn omitted_port_defaults_to_9222() {
        let dir = temp_dir("default-port");
        let path = dir.join("settings.json");
        fs::write(&path, valid_json("").replace(r#","port":9222"#, "")).unwrap();
        let loaded = Settings::load(&path).unwrap();
        assert_eq!(loaded.port, DEFAULT_PORT);
        assert_eq!(loaded.port, 9222);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let dir = temp_dir("unknown");
        let path = dir.join("settings.json");
        fs::write(&path, valid_json(r#","future":true"#)).unwrap();
        let loaded = Settings::load(&path).unwrap();
        assert_eq!(loaded.connect.as_deref(), Some("root@host:9222"));
        assert_eq!(loaded.profile_dir, r"C:\p");
        assert_eq!(loaded.download_dir, r"C:\d");
        assert_eq!(loaded.port, 9222);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_creates_missing_parent_dirs() {
        let dir = temp_dir("parents");
        let path = dir.join("nested").join("deeper").join("settings.json");
        assert!(!path.parent().unwrap().exists());
        let settings = sample();
        settings.save(&path).unwrap();
        assert!(path.exists());
        assert_eq!(Settings::load(&path), Some(settings));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_overwrites_existing_file_and_leaves_no_temp() {
        let dir = temp_dir("overwrite");
        let path = dir.join("settings.json");
        let first = sample();
        first.save(&path).unwrap();
        let second = Settings {
            connect: Some("ws://127.0.0.1:9222/devtools/browser/abc".to_string()),
            tunnel: None,
            engine: None,
            port: 9223,
            profile_dir: r"D:\profile".to_string(),
            download_dir: r"D:\downloads".to_string(),
        };
        second.save(&path).unwrap();
        assert_eq!(Settings::load(&path), Some(second));
        assert!(!path.with_extension("json.tmp").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_reports_error_when_target_is_a_directory() {
        let dir = temp_dir("save-err");
        let path = dir.join("settings.json");
        fs::create_dir(&path).unwrap();
        let err = sample().save(&path).unwrap_err();
        assert!(err.contains("settings.json"), "{err}");
        assert!(!path.with_extension("json.tmp").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
