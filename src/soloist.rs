//! Playback engine backed by Spotify Soloist (official headless Spotify Connect client).
//! Rustify starts `soloist.exe` as a hidden child process and drives it through its
//! local WebSocket API (JSON frames). Docs: developer.spotify.com/documentation/soloist

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

/// Events forwarded to the backend loop.
#[derive(Debug)]
pub enum SoloEvent {
    /// Raw JSON event from the daemon.
    Json(Value),
    /// Status text for the UI (starting, connected, exited…).
    Status(String),
    /// Daemon or socket is gone.
    Closed(String),
}

pub struct Soloist {
    tx: mpsc::UnboundedSender<String>,
    _child: Child,
}

impl Soloist {
    /// Locates Soloist: explicit path, then <cache dir>/rustify/soloist, then next to the Rustify binary.
    pub fn find_exe(configured: Option<&str>) -> Option<PathBuf> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(p) = configured.filter(|p| !p.trim().is_empty()) {
            let p = PathBuf::from(p.trim().trim_matches('"'));
            if p.is_dir() {
                candidates.push(p.join(crate::platform::SOLOIST_EXE));
            } else {
                candidates.push(p);
            }
        }
        if let Some(d) = dirs::cache_dir() {
            candidates.push(d.join("rustify").join("soloist").join(crate::platform::SOLOIST_EXE));
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                candidates.push(dir.join("soloist").join(crate::platform::SOLOIST_EXE));
                candidates.push(dir.join(crate::platform::SOLOIST_EXE));
            }
        }
        candidates.into_iter().find(|p| p.is_file())
    }

    pub async fn start(
        exe: &Path,
        api_key: &str,
        base_dir: &Path,
        volume: u8,
        events: impl Fn(SoloEvent) + Send + Sync + 'static,
    ) -> Result<Self> {
        let data = base_dir.join("soloist-data");
        let cache = base_dir.join("soloist-cache");
        std::fs::create_dir_all(&data)?;
        std::fs::create_dir_all(&cache)?;
        // Stale runtime files from a previous crash would point at a dead port.
        // A soloist.exe left over from a crashed/killed Rustify keeps the data dir locked.
        crate::single::kill_stale_soloist(&data);
        let _ = std::fs::remove_file(data.join("ws.port"));

        let mut cmd = Command::new(exe);
        cmd.arg("--device-name")
            .arg("Rustify")
            .arg("--api-key")
            .arg(api_key)
            .arg("--data-dir")
            .arg(&data)
            .arg("--cache-dir")
            .arg(&cache)
            .arg("--cache-size")
            .arg("300")
            .arg("--initial-volume")
            .arg(volume.to_string())
            .arg("--ws")
            .arg("127.0.0.1:0")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let mut child = cmd.spawn().map_err(|e| anyhow!("{}", crate::i18n::trf("Nie można uruchomić {}: {}", &[&exe.display(), &e])))?;
        events(SoloEvent::Status("Uruchamianie Soloist…".into()));

        // Keep the last stderr lines for error reporting (never contains the key).
        let stderr_tail = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        if let Some(err) = child.stderr.take() {
            let tail = stderr_tail.clone();
            tokio::spawn(async move {
                use tokio::io::AsyncBufReadExt;
                let mut lines = tokio::io::BufReader::new(err).lines();
                while let Ok(Some(l)) = lines.next_line().await {
                    log::info!("soloist: {l}");
                    let mut t = tail.lock().unwrap();
                    t.push(l);
                    if t.len() > 8 {
                        t.remove(0);
                    }
                }
            });
        }

        // The daemon writes the chosen port into the data dir.
        let mut port: Option<u16> = None;
        for _ in 0..100 {
            if let Ok(s) = std::fs::read_to_string(data.join("ws.port")) {
                if let Ok(p) = s.trim().parse() {
                    port = Some(p);
                    break;
                }
            }
            if let Ok(Some(status)) = child.try_wait() {
                tokio::time::sleep(Duration::from_millis(200)).await;
                let tail = stderr_tail.lock().unwrap().join(" | ");
                let why = match status.code() {
                    Some(10) => crate::i18n::tr("kompilacja Soloist wygasła (90 dni) – pobierz nową wersję").to_string(),
                    _ => crate::i18n::trf("Soloist zakończył się ({}): {}", &[&status, &tail]),
                };
                bail!(why);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let port = port.ok_or_else(|| anyhow!("{}", crate::i18n::tr("Soloist nie otworzył WebSocket API w ciągu 10 s").to_string()))?;

        let (ws, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}")).await?;
        let (mut sink, mut stream) = ws.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();

        tokio::spawn(async move {
            while let Some(text) = rx.recv().await {
                if sink.send(Message::text(text)).await.is_err() {
                    break;
                }
            }
        });
        let events = std::sync::Arc::new(events);
        let ev2 = events.clone();
        tokio::spawn(async move {
            while let Some(msg) = stream.next().await {
                match msg {
                    Ok(Message::Text(t)) => match serde_json::from_str::<Value>(t.as_str()) {
                        Ok(v) => ev2(SoloEvent::Json(v)),
                        Err(e) => log::warn!("soloist: bad json: {e}"),
                    },
                    Ok(Message::Close(_)) | Err(_) => break,
                    _ => {}
                }
            }
            ev2(SoloEvent::Closed(crate::i18n::tr("Połączenie z Soloist zostało zamknięte").into()));
        });
        events(SoloEvent::Status(crate::i18n::tr("Soloist połączony").into()));
        Ok(Self { tx, _child: child })
    }

    fn cmd(&self, v: Value) {
        let _ = self.tx.send(v.to_string());
    }

    pub fn play_uri(&self, uri: &str) {
        self.cmd(json!({"type":"command","command":"play","uri":uri}));
    }
    pub fn resume(&self) {
        self.cmd(json!({"type":"command","command":"play"}));
    }
    pub fn pause(&self) {
        self.cmd(json!({"type":"command","command":"pause"}));
    }
    pub fn seek(&self, ms: u32) {
        self.cmd(json!({"type":"command","command":"seek","position_ms":ms}));
    }
    pub fn set_volume(&self, pct: u8) {
        self.cmd(json!({"type":"command","command":"set_volume","volume":pct}));
    }
    pub fn activate(&self) {
        self.cmd(json!({"type":"command","command":"activate"}));
    }
    /// We manage shuffle/repeat ourselves (single-track plays), so keep the daemon neutral.
    pub fn neutral_options(&self) {
        self.cmd(json!({"type":"command","command":"set_shuffle","enabled":false}));
        self.cmd(json!({"type":"command","command":"set_repeat_track","enabled":false}));
        self.cmd(json!({"type":"command","command":"set_repeat_context","enabled":false}));
    }
}

/// Helpers to read the event payloads.
pub fn entity_uri(e: &Value) -> Option<&str> {
    e.get("uri").and_then(Value::as_str).filter(|s| !s.is_empty())
}

pub fn position(v: &Value) -> Option<(u32, f64)> {
    let p = v.get("position")?;
    let ms = p.get("position_ms")?.as_f64()?;
    let ts = p.get("timestamp_ms").and_then(Value::as_f64).unwrap_or(0.);
    let speed = p.get("speed").and_then(Value::as_f64).unwrap_or(0.);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(ts);
    let est = if ts > 0. { ms + (now - ts).max(0.) * speed } else { ms };
    Some((est.max(0.) as u32, speed))
}
