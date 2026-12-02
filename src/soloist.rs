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
        cache_mb: u32,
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

        // Pick a free local port ourselves instead of reading Soloist's `ws.port` file, which can be
        // stale or written before the socket is actually listening.
        let port = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();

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
            .arg(cache_mb.to_string())
            .arg("--initial-volume")
            .arg(volume.to_string())
            .arg("--ws")
            .arg(format!("127.0.0.1:{port}"))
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

        // Wait until Soloist accepts WebSocket connections (it needs a moment to start).
        let started = std::time::Instant::now();
        let ws = loop {
            if let Ok(Some(status)) = child.try_wait() {
                tokio::time::sleep(Duration::from_millis(200)).await;
                let tail = stderr_tail.lock().unwrap().join(" | ");
                let why = match status.code() {
                    Some(10) => crate::i18n::tr("kompilacja Soloist wygasła (90 dni) – pobierz nową wersję").to_string(),
                    _ => crate::i18n::trf("Soloist zakończył się ({}): {}", &[&status, &tail]),
                };
                bail!(why);
            }
            match tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}")).await {
                Ok((ws, _)) => break ws,
                Err(e) if started.elapsed() < Duration::from_secs(15) => {
                    log::debug!("soloist not listening yet ({e}), retrying");
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                Err(_) => bail!("{}", crate::i18n::tr("Soloist nie otworzył WebSocket API w ciągu 15 s")),
            }
        };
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
    pub fn skip_next(&self) {
        self.cmd(json!({"type":"command","command":"skip_next"}));
    }
    pub fn skip_prev(&self) {
        self.cmd(json!({"type":"command","command":"skip_prev"}));
    }
    pub fn add_to_queue(&self, uri: &str) {
        self.cmd(json!({"type":"command","command":"add_to_queue","uri":uri}));
    }
    pub fn get_queue(&self) {
        self.cmd(json!({"type":"command","command":"get_queue","limit":50}));
    }
    pub fn set_shuffle(&self, on: bool) {
        self.cmd(json!({"type":"command","command":"set_shuffle","enabled":on}));
    }
    /// Repeat for Spotify-driven playback. Order of the two commands follows the Soloist docs.
    pub fn set_repeat(&self, r: crate::model::Repeat) {
        use crate::model::Repeat;
        match r {
            Repeat::Off => {
                self.cmd(json!({"type":"command","command":"set_repeat_track","enabled":false}));
                self.cmd(json!({"type":"command","command":"set_repeat_context","enabled":false}));
            }
            Repeat::All => {
                self.cmd(json!({"type":"command","command":"set_repeat_track","enabled":false}));
                self.cmd(json!({"type":"command","command":"set_repeat_context","enabled":true}));
            }
            Repeat::One => {
                self.cmd(json!({"type":"command","command":"set_repeat_context","enabled":false}));
                self.cmd(json!({"type":"command","command":"set_repeat_track","enabled":true}));
            }
        }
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

/// Converts a Soloist entity (track, episode, DJ voice segment…) into our `Track`.
pub fn entity_track(e: &Value) -> Option<crate::model::Track> {
    use crate::model::Track;
    let uri = entity_uri(e)?.to_string();
    let deco = e.get("decorations");
    let s = |v: Option<&Value>| v.and_then(Value::as_str).unwrap_or("").to_string();
    let name = s(deco.and_then(|d| d.get("identity")).and_then(|i| i.get("name")));
    let artists: Vec<String> = deco
        .and_then(|d| d.get("creators"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|c| c.get("entity")?.get("decorations")?.get("identity")?.get("name")?.as_str())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let artist_id = deco
        .and_then(|d| d.get("creators"))
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|c| c.get("entity"))
        .and_then(entity_uri)
        .and_then(|u| u.strip_prefix("spotify:artist:"))
        .map(Into::into);
    let parent = deco.and_then(|d| d.get("parent")).and_then(|p| p.get("entity"));
    let album = s(parent.and_then(|p| p.get("decorations")).and_then(|d| d.get("identity")).and_then(|i| i.get("name")));
    let album_id = parent.and_then(entity_uri).and_then(|u| u.strip_prefix("spotify:album:")).map(Into::into);
    let covers = deco.and_then(|d| d.get("visual_identity")).and_then(|v| v.get("cover")).and_then(Value::as_array);
    let cover = |size: &str| {
        covers.and_then(|c| c.iter().find(|x| x.get("size").and_then(Value::as_str) == Some(size)))
            .and_then(|x| x.get("url"))
            .and_then(Value::as_str)
            .map(Into::into)
    };
    let image = cover("small").or_else(|| cover("default")).or_else(|| {
        covers.and_then(|c| c.first()).and_then(|x| x.get("url")).and_then(Value::as_str).map(Into::into)
    });
    let playback = deco.and_then(|d| d.get("playback"));
    let duration_ms = playback.and_then(|p| p.get("duration_ms")).and_then(Value::as_f64).unwrap_or(0.) as u32;
    let explicit = playback
        .and_then(|p| p.get("content_ratings"))
        .and_then(Value::as_array)
        .is_some_and(|r| r.iter().any(|x| x.as_str().is_some_and(|x| x.eq_ignore_ascii_case("explicit"))));
    let is_music = uri.starts_with("spotify:track:") || uri.starts_with("spotify:episode:");
    let id = uri.rsplit(':').next().unwrap_or("").to_string();
    Some(Track {
        id: id.into(),
        uri: uri.clone().into(),
        // DJ voice segments have no title: show them as the DJ talking.
        name: if name.is_empty() && !is_music { crate::i18n::tr("DJ").into() } else { name.into() },
        artists: if artists.is_empty() && !is_music { "Spotify DJ".into() } else { artists.join(", ").into() },
        artist_id,
        album: album.into(),
        album_id,
        duration_ms,
        image,
        explicit,
    })
}
