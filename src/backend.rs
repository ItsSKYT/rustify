//! Backend: runs on a small tokio runtime in its own thread.
//! Owns Rustify's own Spotify core (login + internal API), the Soloist player, the queue and the Web API client.
//! The UI talks to it only through `Cmd` (in) and `Event` (out).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Result, anyhow};
use futures::channel::mpsc::UnboundedSender;
use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};
use tokio::sync::{Semaphore, mpsc};

use crate::api::Api;
use crate::core::Core;
use crate::model::*;



#[derive(Debug)]
pub enum Cmd {
    Login,
    Logout,
    Load(Route),
    Search(String),
    PlayTracks { tracks: Arc<Vec<Track>>, index: usize, context: Option<Str> },
    TogglePlay,
    Pause,
    Next,
    Prev,
    Seek(u32),
    SetVolume(u16),
    ToggleShuffle,
    CycleRepeat,
    Enqueue(Track),
    /// Jump to the i-th entry of the combined "next up" list (user queue first).
    JumpInQueue(usize),
    SetSaved(Str, bool),
    Follow(CardKind, Str, bool),
    /// Download a cover and shrink it to at most `px` x `px` (decoded off the UI thread).
    FetchImage(Str, u32),
    /// Remember the UI language.
    SetLanguage(String),
    /// Rebuild the liked / in-playlist index.
    RefreshIndex,
    /// Fetch friend activity.
    LoadFriends,
    /// Restart the playback engine (after Soloist crashed).
    RestartEngine,
    /// Retry the automatic login (network was down).
    RetryLogin,
    /// Let Spotify play a whole context itself (used for the AI DJ).
    PlayContext(String),
    /// Move playback from another device to Rustify ("listen here").
    TakeOver,
    /// Fetch the account's Spotify Connect devices.
    LoadDevices,
    /// Remove everything added with "Add to queue".
    ClearQueue,
    /// Remember the window placement: x, y, width, height, maximized.
    SaveWindow([f32; 4], bool),
    /// Move playback to a Connect device (device id).
    TransferTo(Str),
    /// Smart shuffle recommendations arrived for queue generation `gen`.
    SmartRecs { generation: u64, recs: Vec<Track> },
    /// Load a playlist / album / artist / liked songs and start playing it from the top.
    PlayRoute(Route),
    /// Start a radio (inspired-by mix) from a track.
    PlayRadio(Track),
    RenamePlaylist(Str, String),
    DeletePlaylist(Str),
    RemoveFromPlaylist(Str, Track),
    /// Move a track inside a playlist: (playlist id, from index, insert-before index).
    MovePlaylistItem(Str, usize, usize),
    /// Fetch lyrics for a track id (base62).
    LoadLyrics(Str),
    /// Create a playlist (name) and optionally add a first track.
    CreatePlaylist(String, Option<Track>),
    /// Add a track to an existing playlist (playlist id, track).
    AddToPlaylist(Str, Track),
    /// Save Soloist settings and (re)start the playback engine.
    ConfigureSoloist { path: String, key: String },
    /// Soloist cache size in MB (applies when the player restarts).
    SetSoloistCache(u32),
    // internal
    /// Interactive login finished: refresh token or error text.
    LoginFinished(Result<String, String>),
    /// Event from the Soloist started as generation `.0` (older generations are ignored).
    Solo(u64, crate::soloist::SoloEvent),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthStatus {
    Connecting,
    NeedLogin,
    WaitingForBrowser,
    LoggedIn,
}

pub enum Event {
    Auth(AuthStatus),
    User(Str),
    Error(String),
    Playback(PlaybackState),
    Page(Route, PageData),
    Saved(Str, bool),
    /// Cover key, then BGRA pixels (width, height, data) or None on failure.
    Image(Str, Option<(u32, u32, Vec<u8>)>),
    /// Playback engine state for the Settings page.
    Engine(EngineInfo),
    /// Lyrics for a track id; None = Spotify has no lyrics for it.
    Lyrics(Str, Option<LyricsData>),
    /// Liked track ids and ids of tracks that are in the user's own playlists.
    LibraryIndex { liked: Vec<Str>, in_playlists: Vec<Str> },
    Friends(Vec<FriendActivity>),
    Devices(Vec<ConnectDevice>),
}

/// Coarse state of the playback engine (drives the status badge in Settings).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum EngineState {
    /// Not started yet (not logged in).
    #[default]
    Stopped,
    Starting,
    Ready,
    /// Running, but Spotify has not paired the device with the account yet.
    NotPaired,
    MissingFile,
    MissingKey,
    Error,
}

#[derive(Clone, Debug, Default)]
pub struct EngineInfo {
    pub state: EngineState,
    /// Human readable status / error text.
    pub status: Str,
    /// Soloist executable that will be used (found or configured).
    pub path: Str,
    pub key_set: bool,
    /// Soloist cache size in MB.
    pub cache_mb: u32,
}

/// Soloist cache sizes offered in Settings (MB).
pub const CACHE_SIZES: [u32; 4] = [300, 1024, 2048, 5120];

#[derive(Serialize, Deserialize, Default)]
struct Settings {
    volume: Option<u16>,
    shuffle: bool,
    repeat: u8,
    refresh_token: Option<String>,
    /// Canonical Spotify username (cached after the first login).
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    soloist_path: Option<String>,
    #[serde(default)]
    soloist_key: Option<String>,
    /// 0 = off, 1 = shuffle, 2 = smart shuffle (replaces `shuffle`).
    #[serde(default)]
    shuffle_mode: Option<u8>,
    /// Window placement: [x, y, width, height] and maximized flag.
    #[serde(default)]
    window: Option<([f32; 4], bool)>,
    /// UI language code ("pl", "en", "de", "es").
    #[serde(default)]
    language: Option<String>,
    /// Soloist audio cache size in MB.
    #[serde(default)]
    soloist_cache_mb: Option<u32>,
}

enum Engine {
    None,
    Soloist(SoloState),
}

struct SoloState {
    s: crate::soloist::Soloist,
    logged_in: bool,
    active: bool,
    /// URI we asked Soloist to play; `confirmed` once Soloist reports it as the current item.
    expect: Option<Str>,
    confirmed: bool,
    status: String,
    /// Soloist reported its login state at least once.
    auth_seen: bool,
    /// The daemon or its socket went away.
    closed: bool,
    /// Soloist's own shuffle/repeat are switched off while Rustify runs the queue.
    neutral: bool,
}

struct Conn {
    session: Arc<Core>,
    connect: Arc<crate::connect::Connect>,
    api: Arc<Api>,
    user: Str,
}

struct Backend {
    ev: UnboundedSender<Event>,
    cmd_tx: mpsc::UnboundedSender<Cmd>,
    dir: PathBuf,
    settings: Settings,
    conn: Option<Conn>,
    img_sem: Arc<Semaphore>,
    // queue
    ctx: Arc<Vec<Track>>,
    order: Vec<usize>,
    pos: usize,
    user_queue: VecDeque<Track>,
    current: Option<Track>,
    context_name: Option<Str>,
    playing: bool,
    loading: bool,
    position_ms: u32,
    position_at: Instant,
    history: Vec<Track>,
    engine: Engine,
    /// Why the playback engine isn't running (shown in the UI).
    engine_error: Option<String>,
    /// Kind of `engine_error` (MissingFile / MissingKey / Error).
    engine_error_state: EngineState,
    engine_restarts: u32,
    /// Bumped on every engine start; events from an older Soloist are dropped.
    engine_gen: u64,
    /// Spotify drives playback (see `PlaybackState::native`).
    native: bool,
    native_queue: Vec<Track>,
    native_context: Option<String>,
    elsewhere: bool,
    /// Smart shuffle bookkeeping.
    recommended: std::collections::HashSet<Str>,
    ctx_gen: u64,
}

pub fn spawn(ev: UnboundedSender<Event>) -> mpsc::UnboundedSender<Cmd> {
    let (tx, rx) = mpsc::unbounded_channel();
    let tx2 = tx.clone();
    std::thread::Builder::new()
        .name("rustify-backend".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_stack_size(1024 * 1024)
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(run(ev, tx2, rx));
        })
        .expect("backend thread");
    tx
}

async fn run(ev: UnboundedSender<Event>, cmd_tx: mpsc::UnboundedSender<Cmd>, mut rx: mpsc::UnboundedReceiver<Cmd>) {
    let dir = dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("rustify");
    let _ = std::fs::create_dir_all(&dir);
    let settings: Settings = std::fs::read(dir.join("settings.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();

    let mut b = Backend {
        ev,
        cmd_tx,
        dir,
        settings,
        conn: None,
        img_sem: Arc::new(Semaphore::new(6)),
        ctx: Arc::new(Vec::new()),
        order: Vec::new(),
        pos: 0,
        user_queue: VecDeque::new(),
        current: None,
        context_name: None,
        playing: false,
        loading: false,
        position_ms: 0,
        position_at: Instant::now(),
        history: Vec::new(),
        engine: Engine::None,
        engine_error: None,
        engine_error_state: EngineState::Stopped,
        engine_gen: 0,
        engine_restarts: 0,
        native: false,
        native_queue: Vec::new(),
        native_context: None,
        elsewhere: false,
        recommended: std::collections::HashSet::new(),
        ctx_gen: 0,
    };

    b.try_auto_login().await;

    let mut tick = tokio::time::interval(std::time::Duration::from_millis(400));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = tick.tick() => b.solo_tick(),
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { break };
                b.handle(cmd).await;
            }
        }
    }
}

impl Backend {
    fn send(&self, e: Event) {
        let _ = self.ev.unbounded_send(e);
    }

    fn save_settings(&self) {
        if let Ok(b) = serde_json::to_vec_pretty(&self.settings) {
            let _ = std::fs::write(self.dir.join("settings.json"), b);
        }
    }

    async fn try_auto_login(&mut self) {
        let Some(rt) = self.settings.refresh_token.clone() else {
            self.send(Event::Auth(AuthStatus::NeedLogin));
            return;
        };
        self.send(Event::Auth(AuthStatus::Connecting));
        if let Err(e) = self.connect(&rt).await {
            log::warn!("auto login failed: {e}");
            let auth_problem = e.to_string().contains(crate::i18n::tr("zaloguj się ponownie"));
            if auth_problem {
                self.send(Event::Error(crate::i18n::trf("Sesja wygasła: {}", &[&e])));
                self.send(Event::Auth(AuthStatus::NeedLogin));
            } else {
                // Most likely no network yet (e.g. right after boot): keep trying quietly.
                self.send(Event::Error(crate::i18n::tr("Brak połączenia ze Spotify – ponawiam…").into()));
                let tx = self.cmd_tx.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(8)).await;
                    let _ = tx.send(Cmd::RetryLogin);
                });
            }
        }
    }

    async fn connect(&mut self, refresh_token: &str) -> Result<()> {
        // Persist rotated refresh tokens straight into settings.json.
        let dir = self.dir.clone();
        let on_refresh: crate::core::RefreshCallback = Arc::new(move |rt: &str| {
            let path = dir.join("settings.json");
            let mut s: Settings = std::fs::read(&path)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default();
            s.refresh_token = Some(rt.to_string());
            if let Ok(b) = serde_json::to_vec_pretty(&s) {
                let _ = std::fs::write(&path, b);
            }
        });
        // Username: cached → migrated from librespot's old credentials.json → Web API (first login).
        let known = self.settings.username.clone().or_else(|| {
            std::fs::read(self.dir.join("credentials.json"))
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                .and_then(|v| v.get("username").and_then(|u| u.as_str()).map(str::to_string))
        });
        let core = Core::connect(refresh_token, known, Some(on_refresh)).await?;
        // Keep our in-memory copy in sync with what the callback wrote.
        if let Some(saved) = std::fs::read(self.dir.join("settings.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Settings>(&b).ok())
        {
            self.settings.refresh_token = saved.refresh_token;
        }
        if self.settings.username.as_deref() != Some(core.username()) {
            self.settings.username = Some(core.username().to_string());
            self.save_settings();
        }
        let user: Str = core.display_name().into();
        log::info!("logged in (country {})", core.country());
        let api = Arc::new(Api::new(core.clone()));

        if std::env::var("RUSTIFY_SELFTEST").is_ok() {
            let s = core.clone();
            tokio::spawn(async move { selftest(s).await });
        }
        let connect = crate::connect::Connect::start(core.clone()).await;
        self.conn = Some(Conn { session: core, connect, api, user: user.clone() });
        self.send(Event::User(user));
        self.send(Event::Auth(AuthStatus::LoggedIn));
        self.start_engine().await;
        let _ = self.cmd_tx.send(Cmd::RefreshIndex);
        self.emit_state();
        Ok(())
    }

    // ------------------------------------------------------------ engines

    fn cache_mb(&self) -> u32 {
        self.settings.soloist_cache_mb.filter(|m| CACHE_SIZES.contains(m)).unwrap_or(CACHE_SIZES[0])
    }

    fn engine_status(&self) {
        let (state, status) = match &self.engine {
            Engine::None => match &self.engine_error {
                Some(e) => (self.engine_error_state, e.clone()),
                None => (EngineState::Stopped, crate::i18n::tr("Odtwarzacz nie jest uruchomiony").to_string()),
            },
            Engine::Soloist(st) => {
                let state = if st.closed {
                    EngineState::Error
                } else if st.logged_in {
                    EngineState::Ready
                } else if st.auth_seen {
                    EngineState::NotPaired
                } else {
                    EngineState::Starting
                };
                (state, st.status.clone())
            }
        };
        let path = crate::soloist::Soloist::find_exe(self.settings.soloist_path.as_deref())
            .map(|p| p.display().to_string())
            .or_else(|| self.settings.soloist_path.clone())
            .unwrap_or_default();
        self.send(Event::Engine(EngineInfo {
            state,
            status: status.into(),
            path: path.into(),
            key_set: self.settings.soloist_key.as_deref().is_some_and(|k| !k.trim().is_empty()),
            cache_mb: self.cache_mb(),
        }));
    }

    async fn start_engine(&mut self) {
        // Dropping the old engine kills a running soloist.exe (kill_on_drop).
        self.stop_engine();
        self.engine = Engine::None;
        let key = self.settings.soloist_key.clone().filter(|k| !k.trim().is_empty());
        let exe = crate::soloist::Soloist::find_exe(self.settings.soloist_path.as_deref());
        log::info!(
            "soloist config: exe={:?}, key_set={}",
            exe.as_ref().map(|p| p.display().to_string()),
            key.is_some()
        );
        self.engine_error = match (&key, &exe) {
            (None, None) => Some(crate::i18n::tr("Brak soloist.exe i klucza API – uzupełnij je w Ustawieniach").into()),
            (None, Some(_)) => Some(crate::i18n::tr("Brak klucza API Soloist – wpisz go w Ustawieniach").into()),
            (Some(_), None) => Some(crate::i18n::trf("Nie znaleziono soloist.exe ({}) – wskaż ścieżkę w Ustawieniach", &[&self.settings.soloist_path.as_deref().unwrap_or("%LOCALAPPDATA%\\rustify\\soloist")])),
            _ => None,
        };
        self.engine_error_state = if exe.is_none() { EngineState::MissingFile } else { EngineState::MissingKey };
        if let (Some(key), Some(exe)) = (key, exe) {
            let tx = self.cmd_tx.clone();
            self.engine_gen += 1;
            let gen_ = self.engine_gen;
            let vol = (self.settings.volume.unwrap_or(u16::MAX / 2) as u32 * 100 / u16::MAX as u32) as u8;
            let started = crate::soloist::Soloist::start(&exe, key.trim(), &self.dir, vol, self.cache_mb(), move |e| {
                let _ = tx.send(Cmd::Solo(gen_, e));
            })
            .await;
            match started {
                Ok(s) => {
                    log::info!("playback engine: soloist ({})", exe.display());
                    self.engine = Engine::Soloist(SoloState {
                        s,
                        logged_in: false,
                        active: false,
                        expect: None,
                        confirmed: false,
                        status: crate::i18n::tr("Łączenie z Soloist…").into(),
                        auth_seen: false,
                        closed: false,
                        neutral: false,
                    });
                    self.engine_status();
                    return;
                }
                Err(e) => {
                    log::warn!("soloist failed: {e}");
                    self.engine_error = Some(crate::i18n::trf("Soloist nie wystartował: {}", &[&e]));
                    self.engine_error_state = EngineState::Error;
                }
            }
        }
        if let (Engine::None, Some(msg)) = (&self.engine, &self.engine_error) {
            self.send(Event::Error(msg.clone()));
        }
        self.engine_status();
    }

    fn stop_engine(&self) {
        match &self.engine {
            Engine::Soloist(st) => st.s.pause(),
            Engine::None => {}
        }
    }

    fn e_pause(&self) {
        match &self.engine {
            Engine::Soloist(st) => st.s.pause(),
            Engine::None => {}
        }
    }

    fn e_resume(&self) {
        match &self.engine {
            Engine::Soloist(st) => {
                if !st.active {
                    st.s.activate();
                }
                st.s.resume()
            }
            Engine::None => {}
        }
    }

    fn e_seek(&self, ms: u32) {
        match &self.engine {
            Engine::Soloist(st) => st.s.seek(ms),
            Engine::None => {}
        }
    }

    fn e_volume(&self, v: u16) {
        match &self.engine {
            Engine::Soloist(st) => st.s.set_volume((v as u32 * 100 / u16::MAX as u32) as u8),
            Engine::None => {}
        }
    }

    /// Soloist plays one track per request; we run the queue and detect the end of each track.
    fn solo_tick(&mut self) {
        let Engine::Soloist(st) = &self.engine else { return };
        if self.native || !st.confirmed || !self.playing {
            return;
        }
        let Some(t) = &self.current else { return };
        if t.duration_ms > 0 && self.current_pos_ms() + 350 >= t.duration_ms {
            if let Engine::Soloist(st) = &mut self.engine {
                st.confirmed = false;
            }
            self.next(true);
        }
    }

    fn solo_volume(&mut self, v: &serde_json::Value) {
        if let Some(vol) = v.get("volume").and_then(|x| x.as_f64()) {
            self.settings.volume = Some((vol.clamp(0., 100.) / 100. * u16::MAX as f64) as u16);
        }
    }

    fn on_solo(&mut self, e: crate::soloist::SoloEvent) {
        use crate::soloist::{SoloEvent, entity_uri, position};
        let v = match e {
            SoloEvent::Status(s) => {
                if let Engine::Soloist(st) = &mut self.engine {
                    st.status = s;
                }
                self.engine_status();
                return;
            }
            SoloEvent::Closed(s) => {
                if let Engine::Soloist(st) = &mut self.engine {
                    st.status = s.clone();
                    st.closed = true;
                    st.logged_in = false;
                }
                self.playing = false;
                if self.engine_restarts < 3 {
                    self.engine_restarts += 1;
                    log::warn!("soloist closed ({s}), restarting (attempt {})", self.engine_restarts);
                    self.send(Event::Error(crate::i18n::tr("Odtwarzacz się zamknął – uruchamiam ponownie…").into()));
                    let tx = self.cmd_tx.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        let _ = tx.send(Cmd::RestartEngine);
                    });
                } else {
                    self.send(Event::Error(crate::i18n::trf("{} – sprawdź Ustawienia", &[&s])));
                }
                self.engine_status();
                self.emit_state();
                return;
            }
            SoloEvent::Json(v) => v,
        };
        let Engine::Soloist(st) = &mut self.engine else { return };
        let kind = v.get("type").and_then(|t| t.as_str()).unwrap_or("").to_string();
        match kind.as_str() {
            "auth_state" => {
                st.logged_in = v.get("logged_in").and_then(|b| b.as_bool()).unwrap_or(false);
                st.auth_seen = true;
                st.active = v.get("is_active").and_then(|b| b.as_bool()).unwrap_or(false);
                if st.logged_in {
                    self.engine_restarts = 0;
                }
                let Engine::Soloist(st) = &mut self.engine else { return };
                st.status = if st.logged_in {
                    crate::i18n::tr("Spotify Soloist – gotowy").into()
                } else {
                    crate::i18n::tr("Sparuj jednorazowo: otwórz Spotify (telefon lub PC w tej samej sieci), kliknij ikonę urządzeń i wybierz „Rustify”").into()
                };
                self.engine_status();
            }
            "device_changed" => {
                st.active = v.get("is_active").and_then(|b| b.as_bool()).unwrap_or(false);
                if st.active {
                    self.elsewhere = false;
                    self.emit_state();
                }
            }
            "queue_changed" => {
                if self.native {
                    self.native_queue = v
                        .get("upcoming")
                        .and_then(|u| u.as_array())
                        .map(|a| a.iter().filter_map(|q| q.get("item").and_then(crate::soloist::entity_track)).collect())
                        .unwrap_or_default();
                    self.emit_state();
                }
            }
            "context_changed" => {
                if self.native {
                    self.native_context = v.get("context").and_then(entity_uri).map(str::to_string);
                    self.context_name = v
                        .get("context")
                        .and_then(|c| c.get("decorations")?.get("identity")?.get("name")?.as_str())
                        .filter(|n| !n.is_empty())
                        .map(Into::into)
                        .or_else(|| self.is_dj().then(|| crate::i18n::tr("DJ").into()));
                    self.emit_state();
                }
            }
            "error" => {
                let m = v.get("message").and_then(|m| m.as_str()).unwrap_or(crate::i18n::tr("błąd")).to_string();
                log::warn!("soloist error: {m}");
                self.send(Event::Error(crate::i18n::trf("Soloist: {}", &[&m])));
            }
            "track_changed" | "playback_state" => {
                let item = v.get("item").cloned();
                let item_uri = item.as_ref().and_then(entity_uri).map(str::to_string);
                if kind == "playback_state" {
                    if let Some(a) = v.get("is_active").and_then(|b| b.as_bool()) {
                        st.active = a;
                    }
                    let status = v.get("status").and_then(|s| s.as_str()).unwrap_or("");
                    // Spotify reports the account's session; if we are not the active device and it
                    // is playing, it is playing somewhere else.
                    self.elsewhere = !st.active && status == "playing";
                    if self.native {
                        self.native_context = v.get("context").and_then(entity_uri).map(str::to_string);
                    }
                }
                if let (Some(u), Some(item)) = (item_uri.as_deref(), item.as_ref()) {
                    let expected = st.expect.as_deref() == Some(u);
                    let ours = self.current.as_ref().is_some_and(|t| &*t.uri == u);
                    let waiting = st.expect.is_some();
                    let was_confirmed = st.confirmed;
                    if self.native {
                        self.follow_spotify(item);
                    } else if expected || (ours && !waiting) {
                        st.confirmed = true;
                        st.expect = None;
                    } else if waiting {
                        // Still waiting for the track we asked for: ignore stale events.
                    } else if self.current.is_none() {
                        // Start-up: show the account's last session, paused where it stopped
                        // (this is also what was last playing on another device).
                        self.enter_native(item);
                    } else if was_confirmed && self.near_end() {
                        // Our track ended and Spotify moved on by itself: continue our queue.
                        if let Engine::Soloist(st) = &mut self.engine {
                            st.confirmed = false;
                        }
                        self.next(true);
                        return;
                    } else {
                        // Something else changed the track (Spotify app on the phone, DJ…): follow it.
                        self.enter_native(item);
                    }
                }
                let confirmed = matches!(&self.engine, Engine::Soloist(st) if st.confirmed) || self.native;
                if kind == "playback_state" {
                    if let Some(status) = v.get("status").and_then(|s| s.as_str()) {
                        let status = status.to_string();
                        self.apply_solo_status(&status);
                    }
                    self.solo_volume(&v);
                    if confirmed {
                        if let Some((ms, _)) = position(&v) {
                            self.set_pos(ms);
                        }
                    }
                }
                self.emit_state();
            }
            "playback_changed" => {
                if let Some(status) = v.get("status").and_then(|s| s.as_str()) {
                    let status = status.to_string();
                    self.apply_solo_status(&status);
                    self.emit_state();
                }
            }
            "position_sync" => {
                if st.confirmed || self.native {
                    if let Some((ms, _)) = position(&v) {
                        self.set_pos(ms);
                        self.emit_state();
                    }
                }
            }
            "volume_changed" => {
                self.solo_volume(&v);
                self.emit_state();
            }
            _ => {}
        }
    }

    fn apply_solo_status(&mut self, status: &str) {
        let confirmed = self.native || matches!(&self.engine, Engine::Soloist(st) if st.confirmed);
        let pos = self.current_pos_ms();
        match status {
            "playing" if confirmed => {
                self.set_pos(pos);
                self.playing = true;
                self.loading = false;
            }
            "paused" if confirmed => {
                self.set_pos(pos);
                self.playing = false;
                self.loading = false;
            }
            "buffering" => self.loading = true,
            "idle" if self.native => {
                self.playing = false;
                self.loading = false;
            }
            "idle" => {
                let near_end = self.current.as_ref().is_some_and(|t| pos + 3000 >= t.duration_ms);
                if confirmed && near_end {
                    if let Engine::Soloist(st) = &mut self.engine {
                        st.confirmed = false;
                    }
                    self.next(true);
                }
            }
            _ => {}
        }
    }

    async fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Login => {
                self.send(Event::Auth(AuthStatus::WaitingForBrowser));
                let tx = self.cmd_tx.clone();
                tokio::spawn(async move {
                    let res = Core::login_interactive().await.map_err(|e| e.to_string());
                    let _ = tx.send(Cmd::LoginFinished(res));
                });
            }
            Cmd::LoginFinished(res) => match res {
                Ok(rt) => {
                    self.send(Event::Auth(AuthStatus::Connecting));
                    self.settings.refresh_token = Some(rt.clone());
                    self.save_settings();
                    if let Err(e) = self.connect(&rt).await {
                        self.send(Event::Error(crate::i18n::trf("Logowanie nieudane: {}", &[&e])));
                        self.send(Event::Auth(AuthStatus::NeedLogin));
                    }
                }
                Err(e) => {
                    self.send(Event::Error(crate::i18n::trf("Logowanie nieudane: {}", &[&e])));
                    self.send(Event::Auth(AuthStatus::NeedLogin));
                }
            },
            Cmd::Logout => {
                self.stop_engine();
                self.engine = Engine::None;
                self.conn = None;
                self.settings.refresh_token = None;
                self.settings.username = None;
                self.save_settings();
                self.current = None;
                self.ctx = Arc::new(Vec::new());
                self.order.clear();
                self.user_queue.clear();
                self.playing = false;
                self.emit_state();
                self.send(Event::Auth(AuthStatus::NeedLogin));
            }
            Cmd::Load(route) => self.load_page(route),
            Cmd::Search(q) => {
                let Some(c) = &self.conn else { return };
                let (session, api) = (c.session.clone(), c.api.clone());
                let ev = self.ev.clone();
                tokio::spawn(async move {
                    let mut res = crate::internal::search(&session, &q).await;
                    if let Ok(page) = &mut res {
                        // Playlists only come from the Web API; add them if it isn't rate-limited.
                        if let Ok(Ok(web)) =
                            tokio::time::timeout(std::time::Duration::from_secs(3), api.search(&q)).await
                        {
                            page.playlists = web.playlists;
                            page.shows = web.shows;
                        }
                    }
                    let res = match res {
                        Ok(p) => Ok(p),
                        Err(e) => {
                            log::warn!("internal search failed: {e}");
                            api.search(&q).await
                        }
                    };
                    match res {
                        Ok(p) => {
                            let _ = ev.unbounded_send(Event::Page(Route::Search, PageData::Search(p)));
                        }
                        Err(e) => {
                            let _ = ev.unbounded_send(Event::Error(crate::i18n::trf("Wyszukiwanie: {}", &[&e])));
                        }
                    }
                });
            }
            Cmd::PlayTracks { tracks, index, context } => {
                if tracks.is_empty() {
                    return;
                }
                let index = index.min(tracks.len() - 1);
                self.leave_native();
                self.ctx = tracks;
                self.ctx_gen += 1;
                self.recommended.clear();
                self.context_name = context;
                self.build_order(index);
                self.load_current(0);
                if self.shuffle_mode() == 2 {
                    self.fetch_smart_recs();
                }
            }
            Cmd::PlayContext(uri) => self.play_context(&uri),
            Cmd::TakeOver => {
                if let Engine::Soloist(st) = &self.engine {
                    st.s.activate();
                    st.s.resume();
                }
                self.native = true;
                self.elsewhere = false;
                self.emit_state();
            }
            Cmd::SmartRecs { generation, recs } => self.apply_smart_recs(generation, recs),
            Cmd::ClearQueue => {
                self.user_queue.clear();
                self.emit_state();
            }
            Cmd::SaveWindow(rect, maximized) => {
                self.settings.window = Some((rect, maximized));
                self.save_settings();
            }
            Cmd::LoadDevices => {
                let Some(c) = &self.conn else { return };
                let connect = c.connect.clone();
                let ev = self.ev.clone();
                tokio::spawn(async move {
                    match connect.devices().await {
                        Ok((list, _)) => {
                            let _ = ev.unbounded_send(Event::Devices(list));
                        }
                        Err(e) => log::warn!("connect devices: {e}"),
                    }
                });
            }
            Cmd::TransferTo(target) => {
                let Some(c) = &self.conn else { return };
                let connect = c.connect.clone();
                let (ev, tx) = (self.ev.clone(), self.cmd_tx.clone());
                tokio::spawn(async move {
                    let res = async {
                        let (list, active) = connect.devices().await?;
                        let target_dev = list.iter().find(|d| d.id == target).cloned();
                        // Rustify itself is driven through Soloist ("listen here").
                        if target_dev.as_ref().is_some_and(|d| &*d.name == "Rustify") {
                            let _ = tx.send(Cmd::TakeOver);
                            return Ok(());
                        }
                        let from = active
                            .or_else(|| list.iter().find(|d| &*d.name == "Rustify").map(|d| d.id.to_string()))
                            .ok_or_else(|| anyhow!("{}", crate::i18n::tr("Nic teraz nie gra")))?;
                        if from == *target {
                            return Ok(());
                        }
                        connect.transfer(&from, &target).await?;
                        let name = target_dev.map(|d| d.name.to_string()).unwrap_or_default();
                        let _ = ev.unbounded_send(Event::Error(crate::i18n::trf("Przenoszę odtwarzanie na {}…", &[&name])));
                        Ok::<_, anyhow::Error>(())
                    }
                    .await;
                    if let Err(e) = res {
                        let _ = ev.unbounded_send(Event::Error(crate::i18n::trf("Urządzenia: {}", &[&e])));
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                    let _ = tx.send(Cmd::LoadDevices);
                });
            }
            Cmd::TogglePlay => {
                if self.current.is_none() {
                    return;
                }
                if self.playing {
                    self.e_pause();
                } else {
                    self.e_resume();
                }
            }
            Cmd::Next if self.native => {
                if let Engine::Soloist(st) = &self.engine {
                    st.s.skip_next();
                }
            }
            Cmd::Prev if self.native => {
                if let Engine::Soloist(st) = &self.engine {
                    st.s.skip_prev();
                }
            }
            Cmd::Next => self.next(false),
            Cmd::Prev => self.prev(),
            Cmd::Seek(ms) => {
                self.e_seek(ms);
                self.set_pos(ms);
                self.emit_state();
            }
            Cmd::SetVolume(v) => {
                self.e_volume(v);
                self.settings.volume = Some(v);
                self.save_settings();
                self.emit_state();
            }
            Cmd::ToggleShuffle => {
                // Off → shuffle → smart shuffle → off
                let mode = (self.shuffle_mode() + 1) % 3;
                self.settings.shuffle_mode = Some(mode);
                self.settings.shuffle = mode > 0;
                self.save_settings();
                if self.native {
                    if let Engine::Soloist(st) = &self.engine {
                        st.s.set_shuffle(mode > 0);
                    }
                } else {
                    match mode {
                        1 => {
                            let cur = self.order.get(self.pos).copied().unwrap_or(0);
                            if !self.ctx.is_empty() {
                                self.build_order(cur);
                            }
                        }
                        2 => self.fetch_smart_recs(),
                        _ => {
                            // Off: drop pending recommendations, back to the original order.
                            let cur = self.order.get(self.pos).copied().unwrap_or(0);
                            let rec_ids = std::mem::take(&mut self.recommended);
                            let base: Vec<usize> =
                                (0..self.ctx.len()).filter(|&i| !rec_ids.contains(&self.ctx[i].id) || i == cur).collect();
                            self.order = base;
                            self.pos = self.order.iter().position(|&i| i == cur).unwrap_or(0);
                            self.ctx_gen += 1;
                        }
                    }
                }
                let msg = match mode {
                    1 => "Odtwarzanie losowe włączone",
                    2 => "Inteligentne odtwarzanie losowe – dodaję rekomendacje",
                    _ => "Odtwarzanie losowe wyłączone",
                };
                self.send(Event::Error(crate::i18n::tr(msg).into()));
                self.emit_state();
            }
            Cmd::CycleRepeat => {
                let r = self.repeat().cycle();
                self.settings.repeat = r as u8;
                self.save_settings();
                if self.native {
                    if let Engine::Soloist(st) = &self.engine {
                        st.s.set_repeat(r);
                    }
                }
                self.emit_state();
            }
            Cmd::Enqueue(t) if self.native => {
                if let Engine::Soloist(st) = &self.engine {
                    st.s.add_to_queue(&t.uri);
                    st.s.get_queue();
                }
            }
            Cmd::JumpInQueue(i) if self.native => {
                // Spotify has no "skip to"; skipping forward reaches the same item.
                if let Engine::Soloist(st) = &self.engine {
                    for _ in 0..=i {
                        st.s.skip_next();
                    }
                }
            }
            Cmd::Enqueue(t) => {
                self.user_queue.push_back(t);
                if self.current.is_none() {
                    self.next(false);
                } else {
                    self.emit_state();
                }
            }
            Cmd::JumpInQueue(i) => {
                if i < self.user_queue.len() {
                    self.user_queue.drain(..i);
                    self.next(false);
                } else {
                    let j = i - self.user_queue.len();
                    self.user_queue.clear();
                    if self.pos + 1 + j < self.order.len() {
                        self.pos += 1 + j;
                        self.load_current(0);
                    }
                }
            }
            Cmd::SetSaved(id, saved) => {
                let Some(c) = &self.conn else { return };
                let session = c.session.clone();
                let ev = self.ev.clone();
                tokio::spawn(async move {
                    let uri = format!("spotify:track:{id}");
                    match crate::collection::write_set(&session, "collection", &[&uri], saved).await {
                        Ok(()) => {
                            let _ = ev.unbounded_send(Event::Saved(id, saved));
                        }
                        Err(e) => {
                            let _ = ev.unbounded_send(Event::Saved(id.clone(), !saved));
                            let _ = ev.unbounded_send(Event::Error(crate::i18n::trf("Polubione: {}", &[&e])));
                        }
                    }
                });
            }
            Cmd::Follow(kind, id, follow) => {
                let Some(c) = &self.conn else { return };
                let session = c.session.clone();
                let api = c.api.clone();
                let (ev, tx) = (self.ev.clone(), self.cmd_tx.clone());
                tokio::spawn(async move {
                    let res = match kind {
                        CardKind::Artist => {
                            crate::collection::write_set(&session, "artist", &[&format!("spotify:artist:{id}")], follow).await
                        }
                        CardKind::Album => {
                            crate::collection::write_set(&session, "collection", &[&format!("spotify:album:{id}")], follow)
                                .await
                        }
                        CardKind::Show => {
                            crate::collection::write_set(&session, "show", &[&format!("spotify:show:{id}")], follow).await
                        }
                        // Following someone else's playlist = adding it to your rootlist.
                        CardKind::Playlist => {
                            let res = if follow {
                                crate::internal::rootlist_add(&session, &format!("spotify:playlist:{id}")).await
                            } else {
                                crate::internal::rootlist_remove(&session, &id).await
                            };
                            match res {
                                Ok(()) => Ok(()),
                                Err(e) => {
                                    log::warn!("follow via internal API failed ({e}), trying Web API");
                                    api.set_following(kind, &id, follow).await
                                }
                            }
                        }
                    };
                    match res {
                        Ok(()) => {
                            crate::internal::invalidate_library().await;
                            let _ = tx.send(Cmd::Load(Route::Library));
                        }
                        Err(e) => {
                            let _ = ev.unbounded_send(Event::Error(crate::i18n::trf("Biblioteka: {}", &[&e])));
                        }
                    }
                });
            }
            Cmd::SetSoloistCache(mb) => {
                self.settings.soloist_cache_mb = Some(mb);
                self.save_settings();
                self.engine_status();
            }
            Cmd::ConfigureSoloist { path, key } => {
                let path = path.trim().trim_matches('"').trim().to_string();
                self.settings.soloist_path = Some(path).filter(|p| !p.is_empty());
                if !key.trim().is_empty() {
                    self.settings.soloist_key = Some(key.trim().to_string());
                }
                self.save_settings();
                if self.conn.is_some() {
                    self.start_engine().await;
                } else {
                    self.engine_status();
                }
            }
            Cmd::Solo(gen_, e) => {
                if gen_ == self.engine_gen {
                    self.on_solo(e);
                }
            }
            Cmd::Pause => self.e_pause(),
            Cmd::SetLanguage(code) => {
                self.settings.language = Some(code);
                self.save_settings();
                crate::internal::invalidate_library().await;
                self.engine_status();
            }
            Cmd::RefreshIndex => {
                let Some(c) = &self.conn else { return };
                let session = c.session.clone();
                let ev = self.ev.clone();
                tokio::spawn(async move {
                    match crate::internal::library_index(&session).await {
                        Ok((liked, in_playlists)) => {
                            log::info!("library index: {} liked, {} in own playlists", liked.len(), in_playlists.len());
                            let _ = ev.unbounded_send(Event::LibraryIndex { liked, in_playlists });
                        }
                        Err(e) => log::warn!("library index failed: {e}"),
                    }
                });
            }
            Cmd::PlayRadio(seed) => self.start_radio(seed, true),
            Cmd::RenamePlaylist(id, name) => {
                let Some(c) = &self.conn else { return };
                let (core, api) = (c.session.clone(), c.api.clone());
                let (ev, tx) = (self.ev.clone(), self.cmd_tx.clone());
                tokio::spawn(async move {
                    let res = match crate::internal::playlist_rename(&core, &id, &name).await {
                        Ok(()) => Ok(()),
                        Err(e) => {
                            log::warn!("rename via internal API failed ({e}), trying Web API");
                            api.rename_playlist(&id, &name).await
                        }
                    };
                    match res {
                        Ok(()) => {
                            let _ = tx.send(Cmd::Load(Route::Playlist(id)));
                            let _ = tx.send(Cmd::Load(Route::Library));
                        }
                        Err(e) => {
                            let _ = ev.unbounded_send(Event::Error(crate::i18n::trf("Zmiana nazwy: {}", &[&e])));
                        }
                    }
                });
            }
            Cmd::DeletePlaylist(id) => {
                let Some(c) = &self.conn else { return };
                let (core, api) = (c.session.clone(), c.api.clone());
                let (ev, tx) = (self.ev.clone(), self.cmd_tx.clone());
                tokio::spawn(async move {
                    let res = match crate::internal::rootlist_remove(&core, &id).await {
                        Ok(()) => Ok(()),
                        Err(e) => {
                            log::warn!("delete via internal API failed ({e}), trying Web API");
                            api.delete_playlist(&id).await
                        }
                    };
                    let msg = match res {
                        Ok(()) => {
                            let _ = tx.send(Cmd::Load(Route::Library));
                            let _ = tx.send(Cmd::RefreshIndex);
                            crate::i18n::tr("Usunięto playlistę z biblioteki").to_string()
                        }
                        Err(e) => crate::i18n::trf("Usuwanie playlisty: {}", &[&e]),
                    };
                    let _ = ev.unbounded_send(Event::Error(msg));
                });
            }
            Cmd::RemoveFromPlaylist(id, t) => {
                let Some(c) = &self.conn else { return };
                let (core, api) = (c.session.clone(), c.api.clone());
                let (ev, tx) = (self.ev.clone(), self.cmd_tx.clone());
                tokio::spawn(async move {
                    let res = match crate::internal::playlist_remove(&core, &id, &t.uri, None).await {
                        Ok(()) => Ok(()),
                        Err(e) => {
                            log::warn!("remove via internal API failed ({e}), trying Web API");
                            api.remove_from_playlist(&id, &t.uri).await
                        }
                    };
                    let msg = match res {
                        Ok(()) => {
                            let _ = tx.send(Cmd::Load(Route::Playlist(id)));
                            let _ = tx.send(Cmd::RefreshIndex);
                            crate::i18n::trf("Usunięto „{}” z playlisty", &[&t.name])
                        }
                        Err(e) => crate::i18n::trf("Usuwanie z playlisty: {}", &[&e]),
                    };
                    let _ = ev.unbounded_send(Event::Error(msg));
                });
            }
            Cmd::MovePlaylistItem(id, from, before) => {
                let Some(c) = &self.conn else { return };
                let (core, api) = (c.session.clone(), c.api.clone());
                let (ev, tx) = (self.ev.clone(), self.cmd_tx.clone());
                tokio::spawn(async move {
                    let res = match crate::internal::playlist_move(&core, &id, from, before).await {
                        Ok(()) => Ok(()),
                        Err(e) => {
                            log::warn!("move via internal API failed ({e}), trying Web API");
                            api.move_in_playlist(&id, from, before).await
                        }
                    };
                    if let Err(e) = res {
                        let _ = ev.unbounded_send(Event::Error(crate::i18n::trf("Przenoszenie utworu: {}", &[&e])));
                        let _ = tx.send(Cmd::Load(Route::Playlist(id)));
                    }
                });
            }
            Cmd::PlayRoute(Route::Dj) => self.play_context(DJ_URI),
            Cmd::PlayRoute(Route::Playlist(id)) if &*id == DJ_PLAYLIST_ID => self.play_context(DJ_URI),
            Cmd::PlayRoute(route) => {
                let Some(c) = &self.conn else { return };
                let session = c.session.clone();
                let tx = self.cmd_tx.clone();
                let ev = self.ev.clone();
                tokio::spawn(async move {
                    use crate::internal;
                    let mut last: Option<TrackListPage> = None;
                    let res: Result<(Arc<Vec<Track>>, Str)> = async {
                        Ok(match &route {
                            Route::Playlist(id) => {
                                internal::playlist(&session, id, |p| last = Some(p)).await?;
                                let p = last.take().ok_or_else(|| anyhow!("{}", crate::i18n::tr("pusta playlista").to_string()))?;
                                (p.tracks, p.title)
                            }
                            Route::Liked => {
                                internal::liked(&session, |p| last = Some(p)).await?;
                                let p = last.take().ok_or_else(|| anyhow!("{}", crate::i18n::tr("brak polubionych").to_string()))?;
                                (p.tracks, p.title)
                            }
                            Route::Album(id) => {
                                let p = internal::album(&session, id).await?;
                                (p.tracks, p.title)
                            }
                            Route::Artist(id) => {
                                let a = internal::artist(&session, id).await?;
                                (Arc::new(a.top_tracks), a.name)
                            }
                            Route::Show(id) => {
                                let p = internal::show(&session, id).await?;
                                (p.tracks, p.title)
                            }
                            _ => return Err(anyhow!("{}", crate::i18n::tr("nie można odtworzyć").to_string())),
                        })
                    }
                    .await;
                    match res {
                        Ok((tracks, name)) if !tracks.is_empty() => {
                            let _ = tx.send(Cmd::PlayTracks { tracks, index: 0, context: Some(name) });
                        }
                        Ok(_) => {
                            let _ = ev.unbounded_send(Event::Error(crate::i18n::tr("Brak utworów do odtworzenia").into()));
                        }
                        Err(e) => {
                            let _ = ev.unbounded_send(Event::Error(format!("{e}")));
                        }
                    }
                });
            }
            Cmd::LoadLyrics(id) => {
                let Some(c) = &self.conn else { return };
                let session = c.session.clone();
                let ev = self.ev.clone();
                tokio::spawn(async move {
                    let data = crate::internal::lyrics(&session, &id).await.ok();
                    let _ = ev.unbounded_send(Event::Lyrics(id, data));
                });
            }
            Cmd::CreatePlaylist(name, first) => {
                let Some(c) = &self.conn else { return };
                let (core, api) = (c.session.clone(), c.api.clone());
                let (ev, tx) = (self.ev.clone(), self.cmd_tx.clone());
                tokio::spawn(async move {
                    let created = match crate::internal::playlist_create(&core, &name).await {
                        Ok(id) => Ok(id),
                        Err(e) => {
                            log::warn!("create via internal API failed ({e}), trying Web API");
                            api.create_playlist(&name).await
                        }
                    };
                    match created {
                        Ok(id) => {
                            if let Some(t) = first {
                                if crate::internal::playlist_add(&core, &id, &[t.uri.to_string()]).await.is_err() {
                                    let _ = api.add_to_playlist(&id, &t.uri).await;
                                }
                            }
                            crate::internal::invalidate_library().await;
                            let _ = ev.unbounded_send(Event::Error(crate::i18n::trf("Utworzono playlistę „{}”", &[&name])));
                            let _ = tx.send(Cmd::Load(Route::Library));
                            let _ = tx.send(Cmd::RefreshIndex);
                        }
                        Err(e) => {
                            let _ = ev.unbounded_send(Event::Error(crate::i18n::trf("Nie udało się utworzyć playlisty: {}", &[&e])));
                        }
                    }
                });
            }
            Cmd::AddToPlaylist(pid, t) => {
                let Some(c) = &self.conn else { return };
                let (core, api) = (c.session.clone(), c.api.clone());
                let ev = self.ev.clone();
                tokio::spawn(async move {
                    let res = match crate::internal::playlist_add(&core, &pid, &[t.uri.to_string()]).await {
                        Ok(()) => Ok(()),
                        Err(e) => {
                            log::warn!("add via internal API failed ({e}), trying Web API");
                            api.add_to_playlist(&pid, &t.uri).await
                        }
                    };
                    let msg = match res {
                        Ok(()) => crate::i18n::trf("Dodano „{}” do playlisty", &[&t.name]),
                        Err(e) => crate::i18n::trf("Nie udało się dodać do playlisty: {}", &[&e]),
                    };
                    let _ = ev.unbounded_send(Event::Error(msg));
                });
            }
            Cmd::LoadFriends => {
                let Some(c) = &self.conn else { return };
                let core = c.session.clone();
                let ev = self.ev.clone();
                tokio::spawn(async move {
                    match crate::internal::friend_activity(&core).await {
                        Ok(f) => {
                            let _ = ev.unbounded_send(Event::Friends(f));
                        }
                        Err(e) => log::warn!("friend activity failed: {e}"),
                    }
                });
            }
            Cmd::RestartEngine => {
                if self.conn.is_some() {
                    self.start_engine().await;
                }
            }
            Cmd::RetryLogin => {
                if self.conn.is_none() {
                    self.try_auto_login().await;
                }
            }
            Cmd::FetchImage(key, size) => {
                log::debug!("image fetch {size}px");
                let Some(api) = self.api() else { return };
                let ev = self.ev.clone();
                let sem = self.img_sem.clone();
                tokio::spawn(async move {
                    let _permit = sem.acquire().await;
                    let url = key.split_once('|').map(|(_, u)| u.to_string()).unwrap_or_else(|| key.to_string());
                    let pixels = match api.fetch_bytes(&url).await {
                        Ok(bytes) => tokio::task::spawn_blocking(move || thumbnail(&bytes, size)).await.ok().flatten(),
                        Err(_) => None,
                    };
                    let _ = ev.unbounded_send(Event::Image(key, pixels));
                });
            }
        }
    }

    fn api(&self) -> Option<Arc<Api>> {
        self.conn.as_ref().map(|c| c.api.clone())
    }

    fn load_page(&self, route: Route) {
        let Some(c) = &self.conn else { return };
        let api = c.api.clone();
        let session = c.session.clone();
        let user = c.user.clone();
        let history = self.history.clone();
        let ev = self.ev.clone();
        tokio::spawn(async move {
            let r = route.clone();
            let send_page = |d: PageData| {
                let _ = ev.unbounded_send(Event::Page(r.clone(), d));
            };
            let res: Result<()> = async {
                match &route {
                    Route::Home => {
                        let _ = &api;
                        send_page(PageData::Home(crate::internal::home(&session, user.clone(), history, None).await?));
                    }
                    Route::Library => {
                        send_page(PageData::Library(crate::internal::library_cached(&session, false).await?));
                    }
                    Route::Liked => crate::internal::liked(&session, |p| send_page(PageData::Tracks(p))).await?,
                    Route::Playlist(id) => {
                        crate::internal::playlist(&session, id, |p| send_page(PageData::Tracks(p))).await?
                    }
                    Route::Album(id) => send_page(PageData::Tracks(crate::internal::album(&session, id).await?)),
                    Route::Artist(id) => send_page(PageData::Artist(crate::internal::artist(&session, id).await?)),
                    Route::Show(id) => send_page(PageData::Tracks(crate::internal::show(&session, id).await?)),
                    Route::Search | Route::Queue | Route::Settings | Route::Lyrics | Route::Dj => {}
                }
                Ok(())
            }
            .await;
            if let Err(e) = res {
                let _ = ev.unbounded_send(Event::Error(format!("{e}")));
            }
        });
    }

    // ------------------------------------------------------------ queue

    fn repeat(&self) -> Repeat {
        match self.settings.repeat {
            1 => Repeat::All,
            2 => Repeat::One,
            _ => Repeat::Off,
        }
    }

    fn build_order(&mut self, first: usize) {
        let n = self.ctx.len();
        if self.settings.shuffle {
            let mut rest: Vec<usize> = (0..n).filter(|&i| i != first).collect();
            rest.shuffle(&mut rand::rng());
            self.order = std::iter::once(first).chain(rest).collect();
            self.pos = 0;
        } else {
            self.order = (0..n).collect();
            self.pos = first;
        }
    }

    fn set_pos(&mut self, ms: u32) {
        self.position_ms = ms;
        self.position_at = Instant::now();
    }

    fn current_pos_ms(&self) -> u32 {
        if self.playing {
            self.position_ms + self.position_at.elapsed().as_millis() as u32
        } else {
            self.position_ms
        }
    }

    fn load_current(&mut self, start_ms: u32) {
        let Some(&idx) = self.order.get(self.pos) else { return };
        let Some(t) = self.ctx.get(idx).cloned() else { return };
        self.play_track(t, start_ms);
    }

    fn play_track(&mut self, t: Track, start_ms: u32) {
        let Some(c) = &self.conn else { return };
        if let Engine::Soloist(st) = &mut self.engine {
            if !st.logged_in {
                let _ = self.ev.unbounded_send(Event::Error(
                    crate::i18n::tr("Najpierw sparuj Soloist: w aplikacji Spotify wybierz urządzenie „Rustify”").into(),
                ));
                return;
            }
            if !st.active {
                st.s.activate();
            }
            if !st.neutral {
                st.s.neutral_options();
                st.neutral = true;
            }
            st.s.play_uri(&t.uri);
            if start_ms > 0 {
                st.s.seek(start_ms);
            }
            st.expect = Some(t.uri.clone());
            st.confirmed = false;
            self.after_play(t, start_ms);
            return;
        }
        let _ = c;
        self.send(Event::Error(
            self.engine_error.clone().unwrap_or_else(|| crate::i18n::tr("Odtwarzacz nie jest gotowy – sprawdź Ustawienia").into()),
        ));
    }

    fn after_play(&mut self, t: Track, start_ms: u32) {
        self.check_saved(&t.id);
        self.history.retain(|h| h.id != t.id);
        self.history.insert(0, t.clone());
        self.history.truncate(30);
        self.current = Some(t);
        self.loading = true;
        self.set_pos(start_ms);
        self.emit_state();
    }

    fn check_saved(&self, _id: &Str) {
        // Liked state comes from the library index (internal collection service).
    }

    fn next(&mut self, auto: bool) {
        if auto && self.repeat() == Repeat::One {
            if let Some(t) = self.current.clone() {
                self.play_track(t, 0);
                return;
            }
        }
        if let Some(t) = self.user_queue.pop_front() {
            self.play_track(t, 0);
            return;
        }
        if self.pos + 1 < self.order.len() {
            self.pos += 1;
            self.load_current(0);
        } else if self.repeat() != Repeat::Off && !self.order.is_empty() {
            self.pos = 0;
            self.load_current(0);
        } else if auto && self.current.is_some() && self.current.as_ref().is_some_and(|t| t.uri.starts_with("spotify:track:")) {
            let seed = self.current.clone().unwrap();
            self.start_radio(seed, false);
        } else if auto {
            self.e_pause();
            self.playing = false;
            self.set_pos(0);
            self.emit_state();
        }
    }

    fn prev(&mut self) {
        if self.current_pos_ms() > 3000 || self.pos == 0 {
            self.e_seek(0);
            self.set_pos(0);
            self.emit_state();
        } else {
            self.pos -= 1;
            self.load_current(0);
        }
    }

    /// Plays the radio mix of `seed`. `from_seed`: start with the seed track itself.
    fn start_radio(&mut self, seed: Track, from_seed: bool) {
        let Some(c) = &self.conn else { return };
        let session = c.session.clone();
        let (tx, ev) = (self.cmd_tx.clone(), self.ev.clone());
        tokio::spawn(async move {
            match crate::internal::radio(&session, &seed).await {
                Ok(mut list) => {
                    list.retain(|t| t.id != seed.id);
                    if from_seed {
                        list.insert(0, seed.clone());
                    }
                    if list.is_empty() {
                        return;
                    }
                    let _ = tx.send(Cmd::PlayTracks {
                        tracks: Arc::new(list),
                        index: 0,
                        context: Some(crate::i18n::trf("Radio: {}", &[&seed.name]).into()),
                    });
                }
                Err(e) => {
                    let _ = ev.unbounded_send(Event::Error(crate::i18n::trf("Radio: {}", &[&e])));
                }
            }
        });
    }

    fn shuffle_mode(&self) -> u8 {
        self.settings.shuffle_mode.unwrap_or(if self.settings.shuffle { 1 } else { 0 })
    }

    fn is_dj(&self) -> bool {
        self.native && self.native_context.as_deref() == Some(DJ_URI)
    }

    fn near_end(&self) -> bool {
        self.current.as_ref().is_some_and(|t| t.duration_ms > 0 && self.current_pos_ms() + 5000 >= t.duration_ms)
    }

    /// Spotify takes over: follow whatever Soloist plays.
    fn enter_native(&mut self, item: &serde_json::Value) {
        log::info!("following Spotify playback");
        self.native = true;
        self.user_queue.clear();
        self.recommended.clear();
        self.native_queue.clear();
        if let Engine::Soloist(st) = &mut self.engine {
            st.expect = None;
            st.confirmed = true;
            st.neutral = false;
            st.s.get_queue();
        }
        self.follow_spotify(item);
    }

    fn follow_spotify(&mut self, item: &serde_json::Value) {
        if let Some(t) = crate::soloist::entity_track(item) {
            let changed = self.current.as_ref().map(|c| &c.uri) != Some(&t.uri);
            if changed && t.uri.starts_with("spotify:track:") {
                self.history.retain(|h| h.id != t.id);
                self.history.insert(0, t.clone());
                self.history.truncate(30);
            }
            self.current = Some(t);
            self.loading = false;
        }
    }

    fn leave_native(&mut self) {
        self.native = false;
        self.native_queue.clear();
        self.native_context = None;
        self.elsewhere = false;
    }

    /// Spotify plays a whole context itself (AI DJ).
    fn play_context(&mut self, uri: &str) {
        let Engine::Soloist(st) = &mut self.engine else {
            self.send(Event::Error(crate::i18n::tr("Odtwarzacz nie jest gotowy – sprawdź Ustawienia").into()));
            return;
        };
        if !st.logged_in {
            let _ = self.ev.unbounded_send(Event::Error(
                crate::i18n::tr("Najpierw sparuj Soloist: w aplikacji Spotify wybierz urządzenie „Rustify”").into(),
            ));
            return;
        }
        if !st.active {
            st.s.activate();
        }
        st.s.play_uri(uri);
        st.expect = None;
        st.confirmed = true;
        st.neutral = false;
        self.native = true;
        self.native_context = Some(uri.to_string());
        self.native_queue.clear();
        self.user_queue.clear();
        self.recommended.clear();
        self.loading = true;
        self.context_name = (uri == DJ_URI).then(|| crate::i18n::tr("DJ").into());
        self.emit_state();
    }

    /// Smart shuffle: fetch songs similar to this list (radio of a few of its tracks).
    fn fetch_smart_recs(&mut self) {
        let Some(c) = &self.conn else { return };
        if self.ctx.is_empty() {
            return;
        }
        let core = c.session.clone();
        let ctx = self.ctx.clone();
        let generation = self.ctx_gen;
        let tx = self.cmd_tx.clone();
        // Seeds: the current song plus two random ones from the list.
        let mut seeds: Vec<Track> = self.current.iter().cloned().collect();
        let mut pool: Vec<&Track> = ctx.iter().filter(|t| t.uri.starts_with("spotify:track:")).collect();
        pool.shuffle(&mut rand::rng());
        seeds.extend(pool.into_iter().take(2).cloned());
        tokio::spawn(async move {
            let have: std::collections::HashSet<&str> = ctx.iter().map(|t| &*t.id).collect();
            let wanted = (ctx.len() / 3).clamp(5, 30);
            let mut recs: Vec<Track> = Vec::new();
            for seed in &seeds {
                if let Ok(list) = crate::internal::radio(&core, seed).await {
                    for t in list {
                        if !have.contains(&*t.id) && !recs.iter().any(|r| r.id == t.id) {
                            recs.push(t);
                        }
                    }
                }
            }
            recs.shuffle(&mut rand::rng());
            recs.truncate(wanted);
            let _ = tx.send(Cmd::SmartRecs { generation, recs });
        });
    }

    /// Inserts recommendations after the current song, one in every three places.
    fn apply_smart_recs(&mut self, generation: u64, recs: Vec<Track>) {
        if generation != self.ctx_gen || self.shuffle_mode() != 2 || self.native || recs.is_empty() {
            return;
        }
        let base = self.ctx.len();
        let mut all = (*self.ctx).clone();
        all.extend(recs.iter().cloned());
        self.ctx = Arc::new(all);
        for t in &recs {
            self.recommended.insert(t.id.clone());
        }
        let mut at = self.pos + 3;
        for i in 0..recs.len() {
            let at_clamped = at.min(self.order.len());
            self.order.insert(at_clamped, base + i);
            at = at_clamped + 3;
        }
        log::info!("smart shuffle: {} recommendations added", recs.len());
        self.emit_state();
    }

    fn emit_state(&self) {
        crate::mediakeys::update(crate::mediakeys::NowPlaying::from_track(self.current.as_ref(), self.playing));
        let upcoming: Vec<Track> = if self.native {
            self.native_queue.iter().take(50).cloned().collect()
        } else {
            self.order.iter().skip(self.pos + 1).take(50).filter_map(|&i| self.ctx.get(i).cloned()).collect()
        };
        let volume = self.settings.volume.unwrap_or(u16::MAX / 2);
        self.send(Event::Playback(PlaybackState {
            track: self.current.clone(),
            playing: self.playing,
            loading: self.loading,
            position_ms: self.current_pos_ms(),
            shuffle: self.shuffle_mode() > 0,
            repeat: self.repeat(),
            volume,
            user_queue: self.user_queue.iter().take(50).cloned().collect(),
            upcoming,
            context_name: self.context_name.clone(),
            native: self.native,
            is_dj: self.is_dj(),
            elsewhere: self.elsewhere,
            shuffle_mode: self.shuffle_mode(),
            recommended: self.recommended.iter().cloned().collect(),
        }));
    }
}

/// Debug-only smoke test of the internal API (enable with RUSTIFY_SELFTEST=1).
/// Logs only counts and timings, never content.
async fn selftest(s: Arc<Core>) {
    use crate::internal;
    let t = Instant::now();
    match internal::rootlist(&s).await {
        Ok(pl) => {
            log::info!("SELFTEST rootlist: {} playlists ({:?})", pl.len(), t.elapsed());
            if let Some(first) = pl.first() {
                let mut n = 0;
                let r = internal::playlist(&s, &first.id, |p| n = p.tracks.len()).await;
                log::info!("SELFTEST playlist: {n} tracks, err={:?}", r.err());
            }
        }
        Err(e) => log::error!("SELFTEST rootlist failed: {e}"),
    }
    let mut liked: Vec<Track> = Vec::new();
    let r = internal::liked(&s, |p| liked = (*p.tracks).clone()).await;
    log::info!("SELFTEST liked: {} tracks, err={:?} ({:?})", liked.len(), r.err(), t.elapsed());
    if let Some(tr) = liked.first() {
        match internal::lyrics(&s, &tr.id).await {
            Ok(l) => log::info!("SELFTEST lyrics: {} lines, synced={}", l.lines.len(), l.synced),
            Err(e) => log::info!("SELFTEST lyrics: none ({e})"),
        }
        log::info!("SELFTEST first liked has cover: {}", tr.image.is_some());
        if let Some(al) = &tr.album_id {
            match internal::album(&s, al).await {
                Ok(a) => log::info!("SELFTEST album: {} tracks, cover={}", a.tracks.len(), a.image.is_some()),
                Err(e) => log::error!("SELFTEST album failed: {e}"),
            }
        }
        if let Some(ar) = &tr.artist_id {
            match internal::artist(&s, ar).await {
                Ok(a) => log::info!(
                    "SELFTEST artist: top {} albums {} singles {} related {} bio {} chars",
                    a.top_tracks.len(), a.albums.len(), a.singles.len(), a.related.len(), a.bio.len()
                ),
                Err(e) => log::error!("SELFTEST artist failed: {e}"),
            }
        }
        match internal::radio(&s, tr).await {
            Ok(r) => log::info!("SELFTEST radio: {} tracks", r.len()),
            Err(e) => log::error!("SELFTEST radio failed: {e}"),
        }
    }
    match internal::show(&s, "4rOoJ6Egrf8K2IrywzwOMk").await {
        Ok(p) => log::info!("SELFTEST show: {} episodes", p.tracks.len()),
        Err(e) => log::warn!("SELFTEST show failed: {e}"),
    }
    match internal::library(&s).await {
        Ok(l) => log::info!(
            "SELFTEST library: {} playlists, {} albums, {} artists, {} shows",
            l.playlists.len(), l.albums.len(), l.artists.len(), l.shows.len()
        ),
        Err(e) => log::error!("SELFTEST library failed: {e}"),
    }
    match internal::home(&s, "x".into(), Vec::new(), None).await {
        Ok(h) => log::info!("SELFTEST home: {} recent contexts, {} playlists", h.recent_contexts.len(), h.playlists.len()),
        Err(e) => log::error!("SELFTEST home failed: {e}"),
    }
    match internal::library_index(&s).await {
        Ok((l, p)) => log::info!("SELFTEST index: {} liked, {} in playlists", l.len(), p.len()),
        Err(e) => log::error!("SELFTEST index failed: {e}"),
    }
    match internal::search(&s, "daft punk").await {
        Ok(p) => log::info!("SELFTEST search: {} tracks, {} albums, {} artists", p.tracks.len(), p.albums.len(), p.artists.len()),
        Err(e) => log::error!("SELFTEST search failed: {e}"),
    }
    log::info!("SELFTEST done ({:?})", t.elapsed());
}

/// Decodes a cover and shrinks it to fit `size` x `size`, returning BGRA pixels for GPUI.
/// Keeping covers at display size is what keeps RAM/VRAM low with hundreds of thumbnails.
fn thumbnail(bytes: &[u8], size: u32) -> Option<(u32, u32, Vec<u8>)> {
    let img = image::load_from_memory(bytes).ok()?;
    let img = if img.width() > size || img.height() > size {
        img.resize_to_fill(size, size, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let mut rgba = img.to_rgba8();
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let (w, h) = rgba.dimensions();
    Some((w, h, rgba.into_raw()))
}
