//! Spotify Connect devices: list the account's devices and move playback between them.
//!
//! Works like Spotify's web player: keep a WebSocket to Spotify's "dealer" (push service) open to
//! get a connection id, register as a *hidden observer* device, and read the "cluster" (all
//! devices + which one is active). Transfers use the same connect-state service.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use futures::{SinkExt, StreamExt};
use tokio::sync::Mutex;
use tokio_tungstenite::tungstenite::Message;

use crate::core::Core;
use crate::model::{ConnectDevice, Str};

const FALLBACK_DEALER: &str = "gew4-dealer.spotify.com:443";
const FALLBACK_SPCLIENT: &str = "gew4-spclient.spotify.com:443";

pub struct Connect {
    core: Arc<Core>,
    /// Our hidden observer device id (random per run).
    observer_id: String,
    conn_id: Arc<Mutex<Option<String>>>,
    spclient: String,
}

impl Connect {
    /// Starts the dealer connection in the background (reconnecting forever).
    pub async fn start(core: Arc<Core>) -> Arc<Connect> {
        let (dealer, spclient) = resolve(&core).await;
        let observer_id = {
            use rand::Rng;
            let mut rng = rand::rng();
            (0..32).map(|_| format!("{:x}", rng.random_range(0..16u8))).collect()
        };
        let me = Arc::new(Connect { core, observer_id, conn_id: Arc::new(Mutex::new(None)), spclient });
        let bg = me.clone();
        tokio::spawn(async move {
            loop {
                if let Err(e) = bg.dealer_session(&dealer).await {
                    log::debug!("dealer connection ended: {e}");
                }
                *bg.conn_id.lock().await = None;
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
        me
    }

    async fn dealer_session(&self, dealer: &str) -> Result<()> {
        let token = self.core.token().await?;
        let host = dealer.split(':').next().unwrap_or(dealer);
        let (ws, _) = tokio_tungstenite::connect_async(format!("wss://{host}/?access_token={token}")).await?;
        let (mut sink, mut stream) = ws.split();
        let mut ping = tokio::time::interval(Duration::from_secs(30));
        ping.tick().await;
        loop {
            tokio::select! {
                _ = ping.tick() => {
                    sink.send(Message::text(r#"{"type":"ping"}"#)).await?;
                }
                msg = stream.next() => {
                    let Some(msg) = msg else { return Ok(()) };
                    if let Message::Text(t) = msg? {
                        // The first message carries the connection id needed for connect-state calls.
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(t.as_str()) {
                            if let Some(id) = v.get("headers").and_then(|h| h.get("Spotify-Connection-Id")).and_then(|i| i.as_str()) {
                                *self.conn_id.lock().await = Some(id.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    async fn conn_id(&self) -> Result<String> {
        for _ in 0..30 {
            if let Some(id) = self.conn_id.lock().await.clone() {
                return Ok(id);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Err(anyhow!("brak połączenia z usługą Spotify Connect"))
    }

    /// All devices of the account and the id of the active one.
    pub async fn devices(&self) -> Result<(Vec<ConnectDevice>, Option<String>)> {
        let conn = self.conn_id().await?;
        let body = serde_json::json!({
            "member_type": "CONNECT_STATE",
            "device": { "device_info": { "capabilities": {
                "can_be_player": false, "hidden": true, "needs_full_player_state": true
            }}}
        });
        let bytes = self
            .core
            .request_with_headers(
                reqwest::Method::PUT,
                &format!("https://{}/connect-state/v1/devices/hobs_{}", self.spclient, self.observer_id),
                Some("application/json"),
                Some("application/json"),
                Some(serde_json::to_vec(&body)?),
                &[("X-Spotify-Connection-Id", conn)],
            )
            .await?;
        let cluster: serde_json::Value = serde_json::from_slice(&bytes)?;
        let active = cluster.get("active_device_id").and_then(|a| a.as_str()).map(str::to_string);
        let mut list: Vec<ConnectDevice> = cluster
            .get("devices")
            .and_then(|d| d.as_object())
            .map(|m| {
                m.values()
                    .filter(|d| !d.get("is_hidden").and_then(|h| h.as_bool()).unwrap_or(false))
                    .map(|d| {
                        let s = |k: &str| d.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let id = s("device_id");
                        ConnectDevice {
                            is_active: active.as_deref() == Some(id.as_str()),
                            id: id.into(),
                            name: Str::from(s("name")),
                            kind: Str::from(s("device_type")),
                            volume: d.get("volume").and_then(|v| v.as_u64()).map(|v| (v * 100 / 65535) as u8),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        // Active first, then by name.
        list.sort_by(|a, b| b.is_active.cmp(&a.is_active).then(a.name.cmp(&b.name)));
        Ok((list, active))
    }

    /// Moves playback from the active device to `to`.
    pub async fn transfer(&self, from: &str, to: &str) -> Result<()> {
        let body = serde_json::json!({ "transfer_options": { "restore_paused": "restore" } });
        self.core
            .request(
                reqwest::Method::POST,
                &format!("https://{}/connect-state/v1/connect/transfer/from/{from}/to/{to}", self.spclient),
                Some("application/json"),
                Some("application/json"),
                Some(serde_json::to_vec(&body)?),
            )
            .await?;
        Ok(())
    }
}

/// Nearest dealer / spclient hosts (falls back to the EU ones).
async fn resolve(core: &Core) -> (String, String) {
    let res = async {
        let v: serde_json::Value = core
            .http()
            .get("https://apresolve.spotify.com/?type=dealer&type=spclient")
            .send()
            .await?
            .json()
            .await?;
        let first = |k: &str| v.get(k).and_then(|a| a.as_array()).and_then(|a| a.first()).and_then(|s| s.as_str()).map(str::to_string);
        Ok::<_, anyhow::Error>((first("dealer"), first("spclient")))
    }
    .await;
    let (d, s) = res.unwrap_or((None, None));
    let host = |h: Option<String>, fb: &str| h.unwrap_or_else(|| fb.to_string());
    let spclient = host(s, FALLBACK_SPCLIENT);
    (host(d, FALLBACK_DEALER), spclient.trim_end_matches(":443").to_string())
}
