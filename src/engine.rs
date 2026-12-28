use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

pub struct LaunchConfig {
    pub connect: Option<String>,
    pub tunnel: Option<Vec<String>>,
    pub engine: Option<Vec<String>>,
    pub port: u16,
    pub profile_dir: PathBuf,
    pub download_dir: String,
    pub initial_url: Option<String>,
}

pub fn default_data_dir() -> PathBuf {
    if let Ok(base) = std::env::var("LOCALAPPDATA") {
        PathBuf::from(base).join("bloodline")
    } else if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        PathBuf::from(xdg).join("bloodline")
    } else if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home).join(".local/share/bloodline")
    } else {
        std::env::temp_dir().join("bloodline")
    }
}

pub fn default_profile_dir() -> PathBuf {
    default_data_dir().join("profile")
}

pub fn default_engine_command(port: u16, profile: &Path) -> Vec<String> {
    vec![
        "blood-browser".to_string(),
        "serve".to_string(),
        "--cdp".to_string(),
        "--port".to_string(),
        port.to_string(),
        "--process-per-page".to_string(),
        "--user-data-dir".to_string(),
        profile.to_string_lossy().into_owned(),
    ]
}

pub fn start_engine(cmd: &[String]) -> Result<Child, String> {
    start_process(cmd, "engine")
}

pub fn start_process(cmd: &[String], what: &str) -> Result<Child, String> {
    let Some(program) = cmd.first() else {
        return Err(format!("empty {what} command"));
    };
    Command::new(program)
        .args(&cmd[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("cannot start {what} '{program}': {e}"))
}

pub fn wait_for_ws(host: &str, port: u16, timeout: Duration) -> Result<String, String> {
    let deadline = Instant::now() + timeout;
    let mut last: String;
    loop {
        match http_get(host, port, "/json/version") {
            Ok(v) => match v.get("webSocketDebuggerUrl").and_then(Value::as_str) {
                Some(ws) => return Ok(ws.to_string()),
                None => last = "no webSocketDebuggerUrl in /json/version".to_string(),
            },
            Err(e) => last = e,
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "engine did not answer on {host}:{port} within {}s: {last}",
                timeout.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn http_get(host: &str, port: u16, path: &str) -> Result<Value, String> {
    let addr = format!("{host}:{port}")
        .to_socket_addrs()
        .map_err(|e| format!("resolve {host}:{port}: {e}"))?
        .next()
        .ok_or_else(|| format!("no address for {host}:{port}"))?;
    let mut sock = TcpStream::connect_timeout(&addr, Duration::from_millis(800))
        .map_err(|e| format!("connect: {e}"))?;
    sock.set_read_timeout(Some(Duration::from_millis(1500)))
        .map_err(|e| e.to_string())?;
    sock.set_write_timeout(Some(Duration::from_millis(800)))
        .map_err(|e| e.to_string())?;
    write!(
        sock,
        "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n"
    )
    .map_err(|e| format!("write: {e}"))?;

    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(i) = find(&buf, b"\r\n\r\n") {
            break i + 4;
        }
        let n = sock
            .read(&mut chunk)
            .map_err(|e| format!("read headers: {e}"))?;
        if n == 0 {
            return Err("connection closed before headers".to_string());
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let status = headers.lines().next().unwrap_or("");
    if !status.contains(" 200") {
        return Err(format!("unexpected answer: {status}"));
    }
    let content_length = headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if name.trim().eq_ignore_ascii_case("content-length") {
            value.trim().parse::<usize>().ok()
        } else {
            None
        }
    });
    let mut body = buf[header_end..].to_vec();
    match content_length {
        Some(len) => {
            while body.len() < len {
                let n = sock
                    .read(&mut chunk)
                    .map_err(|e| format!("read body: {e}"))?;
                if n == 0 {
                    return Err("connection closed early".to_string());
                }
                body.extend_from_slice(&chunk[..n]);
            }
            body.truncate(len);
        }
        None => {
            sock.read_to_end(&mut body)
                .map_err(|e| format!("read body: {e}"))?;
        }
    }
    let text = String::from_utf8(body).map_err(|e| format!("answer is not UTF-8: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("answer is not JSON: {e}"))
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_process_rejects_empty_command() {
        let err = start_process(&[], "tunnel").expect_err("empty command must fail");
        assert_eq!(err, "empty tunnel command");
    }

    #[test]
    fn default_engine_command_has_port_and_profile() {
        let cmd = default_engine_command(9333, Path::new("/tmp/profile"));
        assert_eq!(cmd[0], "blood-browser");
        assert!(cmd.windows(2).any(|w| w[0] == "--port" && w[1] == "9333"));
        assert!(
            cmd.windows(2)
                .any(|w| w[0] == "--user-data-dir" && w[1] == "/tmp/profile")
        );
    }
}
