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
    // internal
    /// Interactive login finished: refresh token or error text.
    LoginFinished(Result<String, String>),
    Solo(crate::soloist::SoloEvent),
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
    /// Playback engine name, human readable status, Soloist path, whether a key is set.
    Engine { name: Str, status: Str, path: Str, key_set: bool },
    /// Lyrics for a track id; None = Spotify has no lyrics for it.
    Lyrics(Str, Option<LyricsData>),
    /// Liked track ids and ids of tracks that are in the user's own playlists.
    LibraryIndex { liked: Vec<Str>, in_playlists: Vec<Str> },
    Friends(Vec<FriendActivity>),
}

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
    /// UI language code ("pl", "en", "de", "es").
    #[serde(default)]
    language: Option<String>,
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
}

struct Conn {
    session: Arc<Core>,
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
    engine_restarts: u32,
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
        engine_restarts: 0,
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
        self.conn = Some(Conn { session: core, api, user: user.clone() });
        self.send(Event::User(user));
        self.send(Event::Auth(AuthStatus::LoggedIn));
        self.start_engine().await;
        let _ = self.cmd_tx.send(Cmd::RefreshIndex);
        self.emit_state();
        Ok(())
    }

    // ------------------------------------------------------------ engines

    fn engine_status(&self) {
        let (name, status) = match &self.engine {
            Engine::None => (
                "brak",
                self.engine_error.clone().unwrap_or_else(|| crate::i18n::tr("Odtwarzacz nie jest uruchomiony").to_string()),
            ),
            Engine::Soloist(st) => ("Spotify Soloist", st.status.clone()),
        };
        let path = crate::soloist::Soloist::find_exe(self.settings.soloist_path.as_deref())
            .map(|p| p.display().to_string())
            .or_else(|| self.settings.soloist_path.clone())
            .unwrap_or_default();
        self.send(Event::Engine {
            name: name.into(),
            status: status.into(),
            path: path.into(),
            key_set: self.settings.soloist_key.as_deref().is_some_and(|k| !k.trim().is_empty()),
        });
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
        if let (Some(key), Some(exe)) = (key, exe) {
            let tx = self.cmd_tx.clone();
            let vol = (self.settings.volume.unwrap_or(u16::MAX / 2) as u32 * 100 / u16::MAX as u32) as u8;
            let started = crate::soloist::Soloist::start(&exe, key.trim(), &self.dir, vol, move |e| {
                let _ = tx.send(Cmd::Solo(e));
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
                    });
                    self.engine_status();
                    return;
                }
                Err(e) => {
                    log::warn!("soloist failed: {e}");
                    self.engine_error = Some(crate::i18n::trf("Soloist nie wystartował: {}", &[&e]));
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
        if !st.confirmed || !self.playing {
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
                if st.logged_in {
                    st.s.neutral_options();
                }
                self.engine_status();
            }
            "device_changed" => {
                st.active = v.get("is_active").and_then(|b| b.as_bool()).unwrap_or(false);
            }
            "error" => {
                let m = v.get("message").and_then(|m| m.as_str()).unwrap_or(crate::i18n::tr("błąd")).to_string();
                log::warn!("soloist error: {m}");
                self.send(Event::Error(crate::i18n::trf("Soloist: {}", &[&m])));
            }
            "track_changed" | "playback_state" => {
                if let Some(u) = v.get("item").and_then(entity_uri) {
                    let expected = st.expect.as_deref() == Some(u);
                    let ours = self.current.as_ref().is_some_and(|t| &*t.uri == u);
                    if expected || (ours && st.expect.is_none()) {
                        st.confirmed = true;
                        st.expect = None;
                    } else if st.confirmed && !ours {
                        // Soloist moved on by itself (e.g. autoplay): continue with our queue.
                        st.confirmed = false;
                        self.next(true);
                        return;
                    }
                }
                let confirmed = st.confirmed;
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
                if st.confirmed {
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
        let confirmed = matches!(&self.engine, Engine::Soloist(st) if st.confirmed);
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
                self.ctx = tracks;
                self.context_name = context;
                self.build_order(index);
                self.load_current(0);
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
                self.settings.shuffle = !self.settings.shuffle;
                self.save_settings();
                let cur = self.order.get(self.pos).copied().unwrap_or(0);
                if !self.ctx.is_empty() {
                    self.build_order(cur);
                }
                self.emit_state();
            }
            Cmd::CycleRepeat => {
                let r = self.repeat().cycle();
                self.settings.repeat = r as u8;
                self.save_settings();
                self.emit_state();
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
            Cmd::ConfigureSoloist { path, key } => {
                self.settings.soloist_path = Some(path).filter(|p| !p.trim().is_empty());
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
            Cmd::Solo(e) => self.on_solo(e),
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
                    Route::Search | Route::Queue | Route::Settings | Route::Lyrics => {}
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

    fn emit_state(&self) {
        crate::mediakeys::update(crate::mediakeys::NowPlaying::from_track(self.current.as_ref(), self.playing));
        let upcoming: Vec<Track> = self
            .order
            .iter()
            .skip(self.pos + 1)
            .take(50)
            .filter_map(|&i| self.ctx.get(i).cloned())
            .collect();
        let volume = self.settings.volume.unwrap_or(u16::MAX / 2);
        self.send(Event::Playback(PlaybackState {
            track: self.current.clone(),
            playing: self.playing,
            loading: self.loading,
            position_ms: self.current_pos_ms(),
            shuffle: self.settings.shuffle,
            repeat: self.repeat(),
            volume,
            user_queue: self.user_queue.iter().take(50).cloned().collect(),
            upcoming,
            context_name: self.context_name.clone(),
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
