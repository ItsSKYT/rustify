//! The GPUI front-end.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::channel::mpsc::UnboundedReceiver;
use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Entity, FocusHandle, Focusable, FontWeight, Hsla,
    KeyBinding, MouseButton, MouseDownEvent, MouseMoveEvent, ObjectFit, Pixels,
    SharedString, Subscription, Task, UniformListScrollHandle, Window, actions, canvas, div, img,
    prelude::*, px, relative, rgb, svg, uniform_list, ScrollStrategy, WindowBounds, Animation, AnimationExt as _, ease_in_out, ease_out_quint,
};
use tokio::sync::mpsc::UnboundedSender;

use crate::backend::{AuthStatus, Cmd, EngineInfo, EngineState, Event};
use crate::icons::Icon;
use crate::input::{InputEvent, TextInput};
use crate::model::*;

actions!(rustify, [TogglePlay, NextTrack, PrevTrack, VolUp, VolDown, FocusSearch, GoBack, Quit]);

pub fn bind_keys(cx: &mut App) {
    let ctx = Some("Rustify");
    cx.bind_keys([
        KeyBinding::new("space", TogglePlay, ctx),
        KeyBinding::new("ctrl-right", NextTrack, ctx),
        KeyBinding::new("ctrl-left", PrevTrack, ctx),
        KeyBinding::new("ctrl-up", VolUp, ctx),
        KeyBinding::new("ctrl-down", VolDown, ctx),
        KeyBinding::new("ctrl-l", FocusSearch, ctx),
        KeyBinding::new("ctrl-k", FocusSearch, ctx),
        KeyBinding::new("alt-left", GoBack, ctx),
        KeyBinding::new("ctrl-q", Quit, ctx),
    ]);
}

// ------------------------------------------------------------------ colors

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}
const BG: u32 = 0x000000;
const PANEL: u32 = 0x121212;
const ELEV: u32 = 0x1f1f1f;
const HOVER: u32 = 0x2a2a2a;
const TEXT: u32 = 0xffffff;
const SUB: u32 = 0xb3b3b3;
const DIM: u32 = 0x6f6f6f;
const ACCENT: u32 = 0xf0743b;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ListSrc {
    Page,
    Recent,
    Top,
    Search,
    ArtistTop,
    Filtered,
}

enum ImgState {
    Loading,
    Failed(Instant),
    Ready(Arc<gpui::RenderImage>, u64),
}

pub struct Rustify {
    cmd: UnboundedSender<Cmd>,
    focus: FocusHandle,
    auth: AuthStatus,
    user: Str,
    route: Route,
    back: Vec<Route>,
    fwd: Vec<Route>,
    pages: HashMap<Route, PageData>,
    playback: PlaybackState,
    pb_at: Instant,
    saved: HashMap<Str, bool>,
    images: HashMap<Str, ImgState>,
    /// Incremented every render; covers remember the last frame they were drawn in.
    frame: u64,
    /// Sidebar entries (None = Liked Songs), rendered lazily by a virtual list.
    side_items: Arc<Vec<Option<Card>>>,
    search: Entity<TextInput>,
    search_debounce: Option<Task<()>>,
    error: Option<(String, Instant)>,
    show_queue: bool,
    seek_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    vol_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    muted_from: Option<u16>,
    list_scroll: UniformListScrollHandle,
    _subs: Vec<Subscription>,
    _tasks: Vec<Task<()>>,
    solo_path: Entity<TextInput>,
    solo_key: Entity<TextInput>,
    engine: EngineInfo,
    /// Settings: the saved key is being replaced.
    key_editing: bool,
    /// Settings: validation messages and the result of "Save and restart".
    path_error: Option<Str>,
    key_error: Option<Str>,
    save_result: Option<(bool, Str)>,
    save_pending: bool,
    /// Width available to page content (computed from the window each frame).
    content_w: f32,
    /// Shelves the user expanded with "Pokaż wszystko".
    expanded: HashSet<&'static str>,
    /// Right-click menu: position + track.
    ctx_menu: Option<(gpui::Point<Pixels>, Track)>,
    /// Sidebar library filter.
    lib_filter: Option<CardKind>,
    /// Lyrics cache by track id (None = no lyrics available).
    lyrics: HashMap<Str, Option<LyricsData>>,
    lyrics_scroll: UniformListScrollHandle,
    lyrics_line: Option<usize>,
    /// Right "Now playing" panel.
    show_now_playing: bool,
    ticks: u32,
    /// Context menu shows the playlist picker instead of the main items.
    ctx_sub: bool,
    /// "Szukaj w playliście" input and the filtered view it produces.
    list_filter: Entity<TextInput>,
    filtered: Option<Arc<Vec<Track>>>,
    /// Rename-playlist mode + its input.
    renaming: bool,
    rename_input: Entity<TextInput>,
    /// Two-step delete confirmation (time of the first click).
    delete_armed: Option<Instant>,
    /// Rows can be dragged to reorder (own playlist, no filter).
    drag_enabled: bool,
    /// Recent search queries, newest first.
    recent_searches: Vec<String>,
    /// Track ids present in one of the user's own playlists.
    in_playlist: HashSet<Str>,
    friends: Vec<FriendActivity>,
    show_friends: bool,
    devices: Vec<ConnectDevice>,
    show_devices: bool,
    /// Playlist sort: 0 custom order, 1 title, 2 artist, 3 album, 4 duration.
    sort_mode: u8,
    /// Window placement seen last frame / last saved (saved once it stops changing).
    win_seen: Option<([f32; 4], bool)>,
    win_saved: Option<([f32; 4], bool)>,
}

/// Payload while dragging a track row.
#[derive(Clone)]
struct DragTrack {
    from: usize,
    name: SharedString,
}

struct DragView(SharedString);

impl Render for DragView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(12.))
            .py(px(6.))
            .rounded(px(4.))
            .bg(c(0x2e77d0))
            .text_color(c(TEXT))
            .text_size(px(13.))
            .child(self.0.clone())
    }
}

impl Rustify {
    pub fn new(
        cmd: UnboundedSender<Cmd>,
        mut events: UnboundedReceiver<Event>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| TextInput::new(crate::i18n::tr("Czego chcesz posłuchać?"), cx));
        let list_filter = cx.new(|cx| TextInput::new(crate::i18n::tr("Szukaj w playliście"), cx));
        let rename_input = cx.new(|cx| TextInput::new(crate::i18n::tr("Nowa nazwa playlisty"), cx));
        let solo_path = cx.new(|cx| TextInput::new(crate::i18n::tr("Puste = wykryj automatycznie"), cx));
        let solo_key = cx.new(|cx| {
            let mut i = TextInput::new(crate::i18n::tr("Wklej klucz API Soloist"), cx);
            i.set_masked(true, cx);
            i
        });
        let sub = cx.subscribe(&search, |this, input, ev: &InputEvent, cx| {
            let q = input.read(cx).content.trim().to_string();
            match ev {
                InputEvent::Changed => {
                    if this.route != Route::Search && !q.is_empty() {
                        this.navigate(Route::Search, cx);
                    }
                    this.search_debounce = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(Duration::from_millis(350)).await;
                        let _ = this.update(cx, |this, _| {
                            if !q.is_empty() {
                                let _ = this.cmd.send(Cmd::Search(q));
                            }
                        });
                    }));
                }
                InputEvent::Submit => {
                    if !q.is_empty() {
                        this.recent_searches.retain(|r| r != &q);
                        this.recent_searches.insert(0, q.clone());
                        this.recent_searches.truncate(8);
                        let _ = this.cmd.send(Cmd::Search(q));
                        this.navigate(Route::Search, cx);
                    }
                }
            }
        });

        let filter_sub = cx.subscribe(&list_filter, |_, _, _: &InputEvent, cx| cx.notify());
        let pump = cx.spawn(async move |this, cx| {
            while let Some(ev) = events.next().await {
                if this.update(cx, |this, cx| this.on_event(ev, cx)).is_err() {
                    break;
                }
            }
        });
        // Re-render once per second while playing so the progress bar moves.
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                let alive = this.update(cx, |this, cx| {
                    this.ticks = this.ticks.wrapping_add(1);
                    if this.show_friends && this.ticks % 240 == 0 {
                        this.send(Cmd::LoadFriends);
                    }
                    if this.show_devices && this.ticks % 40 == 0 {
                        this.send(Cmd::LoadDevices);
                    }
                    // Save the window placement once per ~2 s when it changed.
                    if this.ticks % 8 == 0 && this.win_seen.is_some() && this.win_seen != this.win_saved {
                        if let Some((rect, max)) = this.win_seen {
                            this.send(Cmd::SaveWindow(rect, max));
                        }
                        this.win_saved = this.win_seen;
                    }
                    // Progress bar: once a second. Lyrics view: every tick (line highlight).
                    let mut dirty = this.playback.playing && (this.route == Route::Lyrics || this.ticks % 4 == 0);
                    if let Some((_, at)) = &this.error {
                        if at.elapsed() > Duration::from_secs(6) {
                            this.error = None;
                            dirty = true;
                        }
                    }
                    if dirty {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });

        let focus = cx.focus_handle();
        window.focus(&focus);

        Self {
            cmd,
            focus,
            auth: AuthStatus::Connecting,
            user: "".into(),
            route: Route::Home,
            back: Vec::new(),
            fwd: Vec::new(),
            pages: HashMap::new(),
            playback: PlaybackState { volume: u16::MAX / 2, ..Default::default() },
            pb_at: Instant::now(),
            saved: HashMap::new(),
            images: HashMap::new(),
            frame: 0,
            side_items: Arc::new(Vec::new()),
            search,
            search_debounce: None,
            error: None,
            show_queue: false,
            seek_bounds: Rc::new(Cell::new(None)),
            vol_bounds: Rc::new(Cell::new(None)),
            muted_from: None,
            list_scroll: UniformListScrollHandle::new(),
            _subs: vec![sub, filter_sub],
            _tasks: vec![pump, tick],
            solo_path,
            solo_key,
            engine: EngineInfo::default(),
            key_editing: false,
            path_error: None,
            key_error: None,
            save_result: None,
            save_pending: false,
            content_w: 900.,
            expanded: HashSet::new(),
            ctx_menu: None,
            lib_filter: None,
            lyrics: HashMap::new(),
            lyrics_scroll: UniformListScrollHandle::new(),
            lyrics_line: None,
            show_now_playing: false,
            ticks: 0,
            ctx_sub: false,
            list_filter,
            filtered: None,
            renaming: false,
            rename_input,
            delete_armed: None,
            drag_enabled: false,
            recent_searches: Vec::new(),
            in_playlist: HashSet::new(),
            friends: Vec::new(),
            show_friends: false,
            devices: Vec::new(),
            show_devices: false,
            sort_mode: 0,
            win_seen: None,
            win_saved: None,
        }
    }

    fn send(&self, c: Cmd) {
        let _ = self.cmd.send(c);
    }

    fn on_event(&mut self, ev: Event, cx: &mut Context<Self>) {
        match ev {
            Event::Auth(s) => {
                let was = self.auth;
                self.auth = s;
                if s == AuthStatus::LoggedIn && was != AuthStatus::LoggedIn {
                    self.pages.clear();
                    self.route = Route::Home;
                    self.back.clear();
                    self.fwd.clear();
                    self.send(Cmd::Load(Route::Home));
                    self.send(Cmd::Load(Route::Library));
                }
            }
            Event::User(u) => self.user = u,
            Event::Friends(f) => self.friends = f,
            Event::Devices(d) => self.devices = d,
            Event::LibraryIndex { liked, in_playlists } => {
                // The index is authoritative for "liked"; explicit toggles arrive later anyway.
                self.saved.retain(|_, v| !*v);
                for id in liked {
                    self.saved.insert(id, true);
                }
                self.in_playlist = in_playlists.into_iter().collect();
            }
            Event::Lyrics(id, data) => {
                if self.lyrics.len() > 20 {
                    self.lyrics.clear();
                }
                self.lyrics.insert(id, data);
                self.lyrics_line = None;
            }
            Event::Engine(info) => {
                if self.solo_path.read(cx).content.is_empty() && !info.path.is_empty() {
                    let path = info.path.clone();
                    self.solo_path.update(cx, |i, cx| i.set_text(&path, cx));
                }
                if self.save_pending {
                    let result = match info.state {
                        EngineState::Starting => None,
                        EngineState::Stopped => Some((true, crate::i18n::tr("Zapisano. Odtwarzacz uruchomi się po zalogowaniu.").into())),
                        EngineState::Ready => Some((true, crate::i18n::tr("Zapisano. Odtwarzacz działa.").into())),
                        EngineState::NotPaired => Some((true, crate::i18n::tr("Zapisano. Odtwarzacz działa – sparuj go z kontem (kroki poniżej).").into())),
                        EngineState::MissingFile | EngineState::MissingKey | EngineState::Error => Some((false, info.status.clone())),
                    };
                    if let Some(r) = result {
                        self.save_result = Some(r);
                        // Soloist reports "not logged in" for a moment before "ready": keep
                        // listening so a later Ready replaces the pairing hint.
                        self.save_pending = info.state == EngineState::NotPaired;
                    }
                }
                self.engine = info;
            }
            Event::Error(e) => {
                log::warn!("{e}");
                self.error = Some((e, Instant::now()));
            }
            Event::Playback(p) => {
                self.playback = p;
                self.pb_at = Instant::now();
            }
            Event::Page(route, data) => {
                if self.pages.len() > 24 {
                    let keep: Vec<Route> = self.back.iter().rev().take(6).cloned().collect();
                    let cur = self.route.clone();
                    self.pages.retain(|r, _| {
                        *r == cur || *r == Route::Home || *r == Route::Library || keep.contains(r)
                    });
                }
                self.pages.insert(route, data);
            }
            Event::Saved(id, s) => {
                self.saved.insert(id, s);
                // The cached Liked Songs page is now out of date.
                self.pages.remove(&Route::Liked);
                if self.route == Route::Liked {
                    self.send(Cmd::Load(Route::Liked));
                }
            }
            Event::Image(key, pixels) => {
                let state = match pixels.and_then(|(w, h, data)| image::RgbaImage::from_raw(w, h, data)) {
                    Some(buf) => {
                        let frame = image::Frame::new(buf);
                        ImgState::Ready(Arc::new(gpui::RenderImage::new(smallvec::smallvec![frame])), self.frame)
                    }
                    None => ImgState::Failed(Instant::now()),
                };
                self.images.insert(key, state);
                self.evict_images(cx);
            }
        }
        cx.notify();
    }

    /// Keeps decoded covers bounded: drops the least recently used half when over budget.
    /// Keeps decoded covers bounded. Only covers that were not drawn in the last few frames are
    /// dropped (oldest first), so what is on screen is never evicted and re-downloaded.
    fn evict_images(&mut self, cx: &mut Context<Self>) {
        const MAX: usize = 220;
        const KEEP_FRAMES: u64 = 3;
        let ready = self.images.values().filter(|s| matches!(s, ImgState::Ready(..))).count();
        if ready <= MAX {
            return;
        }
        let frame = self.frame;
        let mut stale: Vec<(u64, Str)> = self
            .images
            .iter()
            .filter_map(|(k, s)| match s {
                ImgState::Ready(_, t) if frame.saturating_sub(*t) > KEEP_FRAMES => Some((*t, k.clone())),
                _ => None,
            })
            .collect();
        stale.sort_unstable_by_key(|(t, _)| *t);
        let excess = ready - MAX;
        for (_, k) in stale.into_iter().take(excess) {
            if let Some(ImgState::Ready(img, _)) = self.images.remove(&k) {
                cx.drop_image(img, None);
            }
        }
    }

    fn image(&mut self, url: &Option<Str>, display: f32) -> Option<Arc<gpui::RenderImage>> {
        let url = url.as_ref()?;
        // Two size buckets: small thumbnails (lists, sidebar) and cards/headers.
        let bucket: u32 = if display <= 64. { 96 } else if display <= 210. { 200 } else { 300 };
        let key: Str = format!("{bucket}|{url}").into();
        let clock = self.frame;
        match self.images.get_mut(&key) {
            Some(ImgState::Ready(i, t)) => {
                *t = clock;
                Some(i.clone())
            }
            Some(ImgState::Failed(at)) if at.elapsed() > Duration::from_secs(30) => {
                self.images.insert(key.clone(), ImgState::Loading);
                self.send(Cmd::FetchImage(key, bucket));
                None
            }
            Some(_) => None,
            None => {
                self.images.insert(key.clone(), ImgState::Loading);
                self.send(Cmd::FetchImage(key, bucket));
                None
            }
        }
    }

    fn cover(&mut self, url: &Option<Str>, size: f32, round: bool, icon: Icon) -> AnyElement {
        let radius = if round { px(size / 2.) } else { px(4.) };
        match self.image(url, size) {
            Some(i) => img(i)
                .size(px(size))
                .flex_shrink_0()
                .rounded(radius)
                .object_fit(ObjectFit::Cover)
                .into_any_element(),
            None => div()
                .size(px(size))
                .flex_shrink_0()
                .rounded(radius)
                .bg(c(0x333333))
                .flex()
                .items_center()
                .justify_center()
                .child(svg().path(icon.path()).size(px(size * 0.4)).text_color(c(DIM)))
                .into_any_element(),
        }
    }

    fn navigate(&mut self, route: Route, cx: &mut Context<Self>) {
        if route == self.route {
            return;
        }
        let prev = std::mem::replace(&mut self.route, route.clone());
        self.back.push(prev);
        if self.back.len() > 50 {
            self.back.remove(0);
        }
        self.fwd.clear();
        self.renaming = false;
        self.filtered = None;
        self.sort_mode = 0;
        self.ensure_loaded(&route);
        self.list_scroll = UniformListScrollHandle::new();
        cx.notify();
    }

    fn ensure_loaded(&mut self, route: &Route) {
        let always = matches!(route, Route::Home | Route::Library);
        if always || !self.pages.contains_key(route) {
            self.send(Cmd::Load(route.clone()));
        }
    }

    fn go_back(&mut self, cx: &mut Context<Self>) {
        if let Some(r) = self.back.pop() {
            let cur = std::mem::replace(&mut self.route, r.clone());
            self.fwd.push(cur);
            self.ensure_loaded(&r);
            self.list_scroll = UniformListScrollHandle::new();
            cx.notify();
        }
    }

    fn go_fwd(&mut self, cx: &mut Context<Self>) {
        if let Some(r) = self.fwd.pop() {
            let cur = std::mem::replace(&mut self.route, r.clone());
            self.back.push(cur);
            self.ensure_loaded(&r);
            self.list_scroll = UniformListScrollHandle::new();
            cx.notify();
        }
    }

    fn list_for(&self, route: &Route, src: ListSrc) -> Option<(Arc<Vec<Track>>, Option<Str>)> {
        if src == ListSrc::Filtered {
            let name = match self.pages.get(route) {
                Some(PageData::Tracks(p)) => Some(p.title.clone()),
                _ => None,
            };
            return self.filtered.clone().map(|f| (f, name));
        }
        let page = self.pages.get(route)?;
        Some(match (page, src) {
            (PageData::Tracks(p), _) => (p.tracks.clone(), Some(p.title.clone())),
            (PageData::Home(h), ListSrc::Recent) => (Arc::new(h.recent.clone()), Some(crate::i18n::tr("Ostatnio odtwarzane").into())),
            (PageData::Home(h), _) => (Arc::new(h.top_tracks.clone()), Some(crate::i18n::tr("Twoje topowe utwory").into())),
            (PageData::Search(s), _) => (Arc::new(s.tracks.clone()), Some(crate::i18n::trf("Wyniki: {}", &[&s.query]).into())),
            (PageData::Artist(a), _) => (Arc::new(a.top_tracks.clone()), Some(a.name.clone())),
            _ => return None,
        })
    }

    fn play_from(&mut self, route: Route, src: ListSrc, index: usize) {
        if let Some((tracks, context)) = self.list_for(&route, src) {
            self.send(Cmd::PlayTracks { tracks, index, context });
        }
    }

    fn position_ms(&self) -> u32 {
        let p = &self.playback;
        let mut pos = p.position_ms;
        if p.playing && !p.loading {
            pos += self.pb_at.elapsed().as_millis() as u32;
        }
        p.track.as_ref().map(|t| pos.min(t.duration_ms)).unwrap_or(0)
    }

    fn set_volume(&mut self, v: u16, cx: &mut Context<Self>) {
        self.playback.volume = v;
        self.muted_from = None;
        self.send(Cmd::SetVolume(v));
        cx.notify();
    }

    // ============================================================ views

    fn icon_btn(
        &self,
        id: impl Into<gpui::ElementId>,
        icon: Icon,
        size: f32,
        color: u32,
        cx: &mut Context<Self>,
        f: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        div()
            .id(id.into())
            .p(px(4.))
            .rounded(px(4.))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .child(svg().path(icon.path()).size(px(size)).text_color(c(color)))
            .hover(|s| s.bg(c(HOVER)))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                f(this, cx);
                cx.notify();
            }))
            .into_any_element()
    }

    fn render_login(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let (msg, btn) = match self.auth {
            AuthStatus::Connecting => (crate::i18n::tr("Łączenie ze Spotify…"), false),
            AuthStatus::WaitingForBrowser => (crate::i18n::tr("Dokończ logowanie w przeglądarce, która się otworzyła…"), true),
            _ => (crate::i18n::tr("Zaloguj się kontem Spotify (wymagane Premium)"), true),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(24.))
            .bg(c(PANEL))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(svg().path(Icon::music.path()).size(px(48.)).text_color(c(ACCENT)))
                    .child(div().text_size(px(48.)).font_weight(FontWeight::BOLD).child("Rustify")),
            )
            .child(div().text_color(c(SUB)).child(msg))
            .when(btn, |d| {
                d.child(
                    div()
                        .id("login")
                        .px(px(32.))
                        .py(px(12.))
                        .rounded_full()
                        .bg(c(ACCENT))
                        .text_color(c(0x000000))
                        .font_weight(FontWeight::BOLD)
                        .cursor_pointer()
                        .hover(|s| s.bg(c(0xff8a52)))
                        .child(if self.auth == AuthStatus::WaitingForBrowser {
                            crate::i18n::tr("Otwórz ponownie przeglądarkę")
                        } else {
                            crate::i18n::tr("Zaloguj się przez Spotify")
                        })
                        .on_click(cx.listener(|this, _, _, _| this.send(Cmd::Login))),
                )
            })
            .children(self.error.as_ref().map(|(e, _)| div().text_color(c(0xff6b6b)).max_w(px(600.)).child(e.clone())))
            .into_any_element()
    }

    fn nav_item(&self, id: &'static str, icon: Icon, label: &'static str, route: Route, cx: &mut Context<Self>) -> AnyElement {
        let active = self.route == route;
        div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(16.))
            .px(px(12.))
            .py(px(8.))
            .rounded(px(6.))
            .cursor_pointer()
            .text_color(c(if active { TEXT } else { SUB }))
            .font_weight(FontWeight::BOLD)
            .hover(|s| s.text_color(c(TEXT)))
            .child(svg().path(icon.path()).size(px(22.)).text_color(c(if active { TEXT } else { SUB })))
            .child(label)
            .on_click(cx.listener(move |this, _, window, cx| {
                if route == Route::Search {
                    window.focus(&this.search.focus_handle(cx));
                }
                this.navigate(route.clone(), cx);
            }))
            .into_any_element()
    }

    /// One sidebar row (fixed 56px height, required by the virtual list).
    fn side_row(&mut self, i: usize, entry: Option<&Card>, cx: &mut Context<Self>) -> AnyElement {
        let (route, title, subtitle, cover) = match entry {
            None => (
                Route::Liked,
                crate::i18n::tr("Polubione utwory").to_string(),
                crate::i18n::tr("Playlista").to_string(),
                div()
                    .size(px(44.))
                    .flex_shrink_0()
                    .rounded(px(4.))
                    .bg(gpui::linear_gradient(
                        135.,
                        gpui::linear_color_stop(c(0x4a2bd8), 0.),
                        gpui::linear_color_stop(c(0x9ec5c0), 1.),
                    ))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(svg().path(Icon::heart.path()).size(px(18.)).text_color(c(TEXT)))
                    .into_any_element(),
            ),
            Some(card) => (
                card_route(card),
                card.title.to_string(),
                card.subtitle.to_string(),
                self.cover(&card.image, 44., card.kind == CardKind::Artist, Icon::music),
            ),
        };
        let active = self.route == route;
        div()
            .id(("side", i))
            .h(px(56.))
            .w_full()
            .flex()
            .items_center()
            .gap(px(12.))
            .px(px(6.))
            .rounded(px(6.))
            .cursor_pointer()
            .when(active, |d| d.bg(c(HOVER)))
            .hover(|s| s.bg(c(ELEV)))
            .child(cover)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(div().truncate().text_color(c(if active { ACCENT } else { TEXT })).child(title))
                    .child(div().truncate().text_size(px(12.)).text_color(c(SUB)).child(subtitle)),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.navigate(route.clone(), cx)))
            .into_any_element()
    }

    fn render_sidebar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let lib = match self.pages.get(&Route::Library) {
            Some(PageData::Library(l)) => Some(l.clone()),
            _ => None,
        };
        let filter = self.lib_filter;
        let mut entries: Vec<Option<Card>> = Vec::new();
        if filter.is_none() || filter == Some(CardKind::Playlist) {
            entries.push(None); // Liked Songs
        }
        if let Some(lib) = lib {
            entries.extend(
                lib.playlists
                    .iter()
                    .chain(lib.albums.iter())
                    .chain(lib.artists.iter())
                    .chain(lib.shows.iter())
                    .filter(|c| filter.is_none_or(|f| c.kind == f))
                    .cloned()
                    .map(Some),
            );
        }
        self.side_items = Arc::new(entries);
        let side_count = self.side_items.len();
        let side_list = uniform_list(
            "lib-list",
            side_count,
            cx.processor(|this, range: std::ops::Range<usize>, _w, cx| {
                let items = this.side_items.clone();
                range.filter_map(|i| items.get(i).map(|e| this.side_row(i, e.as_ref(), cx))).collect::<Vec<_>>()
            }),
        )
        .flex_1()
        .px(px(8.))
        .pb(px(8.));

        div()
            .w(px(300.))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .bg(c(PANEL))
                    .rounded(px(8.))
                    .p(px(12.))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(self.nav_item("nav-home", Icon::home, crate::i18n::tr("Strona główna"), Route::Home, cx))
                    .child(self.nav_item("nav-search", Icon::search, crate::i18n::tr("Szukaj"), Route::Search, cx))
                    .child(self.nav_item("nav-dj", Icon::dj, crate::i18n::tr("DJ"), Route::Dj, cx)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .bg(c(PANEL))
                    .rounded(px(8.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("lib-header")
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .px(px(24.))
                            .py(px(16.))
                            .cursor_pointer()
                            .text_color(c(SUB))
                            .font_weight(FontWeight::BOLD)
                            .hover(|s| s.text_color(c(TEXT)))
                            .child(svg().path(Icon::library.path()).size(px(22.)).text_color(c(SUB)))
                            .child(div().flex_1().child(crate::i18n::tr("Twoja biblioteka")))
                            .child(
                                div()
                                    .id("new-playlist")
                                    .p(px(4.))
                                    .rounded_full()
                                    .hover(|s| s.bg(c(HOVER)))
                                    .child(svg().path(Icon::plus.path()).size(px(18.)).text_color(c(SUB)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        let n = this.own_playlists().len() + 1;
                                        this.send(Cmd::CreatePlaylist(crate::i18n::trf("Moja playlista nr {}", &[&n]), None));
                                    })),
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.navigate(Route::Library, cx))),
                    )
                    .child({
                        let chip = |id: &'static str, label: &'static str, kind: CardKind, cx: &mut Context<Self>| {
                            let on = filter == Some(kind);
                            div()
                                .id(id)
                                .px(px(10.))
                                .py(px(5.))
                                .rounded_full()
                                .text_size(px(12.))
                                .cursor_pointer()
                                .bg(c(if on { TEXT } else { 0x2a2a2a }))
                                .text_color(c(if on { BG } else { TEXT }))
                                .hover(move |s| if on { s } else { s.bg(c(0x3a3a3a)) })
                                .child(label)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.lib_filter = if this.lib_filter == Some(kind) { None } else { Some(kind) };
                                    cx.notify();
                                }))
                        };
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(6.))
                            .px(px(16.))
                            .pb(px(10.))
                            .child(chip("chip-pl", crate::i18n::tr("Playlisty"), CardKind::Playlist, cx))
                            .child(chip("chip-ar", crate::i18n::tr("Wykonawcy"), CardKind::Artist, cx))
                            .child(chip("chip-al", crate::i18n::tr("Albumy"), CardKind::Album, cx))
                            .child(chip("chip-sh", crate::i18n::tr("Podcasty"), CardKind::Show, cx))
                    })
                    .child(side_list),
            )
            .into_any_element()
    }

    fn render_topbar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let can_back = !self.back.is_empty();
        let can_fwd = !self.fwd.is_empty();
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(16.))
            .py(px(12.))
            .child(self.icon_btn("back", Icon::back, 24., if can_back { TEXT } else { DIM }, cx, |this, cx| this.go_back(cx)))
            .child(self.icon_btn("fwd", Icon::forward, 24., if can_fwd { TEXT } else { DIM }, cx, |this, cx| this.go_fwd(cx)))
            .child(
                div()
                    .id("searchbox")
                    .ml(px(8.))
                    .w(px(380.))
                    .h(px(44.))
                    .px(px(14.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .rounded_full()
                    .bg(c(ELEV))
                    .border_1()
                    .border_color(c(if self.route == Route::Search { 0x555555 } else { ELEV }))
                    .hover(|s| s.bg(c(HOVER)))
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                        window.focus(&this.search.focus_handle(cx));
                        cx.stop_propagation();
                    }))
                    .child(svg().path(Icon::search.path()).size(px(20.)).text_color(c(SUB)))
                    .child(self.search.clone()),
            )
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded_full()
                    .bg(c(ELEV))
                    .child(svg().path(Icon::person.path()).size(px(18.)).text_color(c(SUB)))
                    .child(div().text_size(px(13.)).child(self.user.to_string())),
            )
            .child(self.icon_btn(
                "friends",
                Icon::friends,
                20.,
                if self.show_friends { ACCENT } else { SUB },
                cx,
                |this, _| {
                    this.show_friends = !this.show_friends;
                    if this.show_friends {
                        this.show_queue = false;
                        this.show_now_playing = false;
                        this.show_devices = false;
                        this.send(Cmd::LoadFriends);
                    }
                },
            ))
            .child(self.icon_btn("settings", Icon::settings, 20., if self.route == Route::Settings { ACCENT } else { SUB }, cx, |this, cx| this.navigate(Route::Settings, cx)))
            .child(self.icon_btn("logout", Icon::logout, 20., SUB, cx, |this, _| this.send(Cmd::Logout)))
            .into_any_element()
    }

    fn section_title(title: &str) -> gpui::Div {
        div()
            .text_size(px(22.))
            .font_weight(FontWeight::BOLD)
            .mt(px(24.))
            .mb(px(12.))
            .child(title.to_string())
    }

    /// Number of card columns that fit the content width, and the width of one card.
    fn grid(&self) -> (usize, f32) {
        let cols = ((self.content_w / 200.).floor() as usize).clamp(2, 9);
        (cols, self.content_w / cols as f32)
    }

    fn play_fab(id: impl Into<gpui::ElementId>, size: f32, route: Route, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id.into())
            .size(px(size))
            .rounded_full()
            .bg(c(ACCENT))
            .shadow_lg()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|s| s.bg(c(0xff8a52)))
            .child(svg().path(Icon::play.path()).size(px(size * 0.5)).text_color(c(BG)))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.send(Cmd::PlayRoute(route.clone()));
            }))
    }

    /// Cards laid out in rows that exactly fill the content width.
    /// `limit_rows`: Some(1) for a home shelf, None for a full grid.
    fn render_cards(&mut self, prefix: &'static str, cards: &[Card], limit_rows: Option<usize>, cx: &mut Context<Self>) -> AnyElement {
        let (cols, card_w) = self.grid();
        let max = limit_rows.map(|r| r * cols).unwrap_or(usize::MAX);
        let cover_size = (card_w - 24.).max(80.);
        let mut els = Vec::new();
        for (i, card) in cards.iter().take(max).enumerate() {
            let route = card_route(card);
            let round = card.kind == CardKind::Artist;
            let cover = self.cover(&card.image, cover_size, round, if round { Icon::person } else { Icon::music });
            let group: SharedString = format!("{prefix}-card-{i}").into();
            els.push(
                div()
                    .id((prefix, i))
                    .group(group.clone())
                    .w(px(card_w))
                    .p(px(12.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .hover(|s| s.bg(c(0x1a1a1a)))
                    .child(
                        div().relative().child(cover).child(
                            div()
                                .absolute()
                                .right(px(8.))
                                .bottom(px(8.))
                                .opacity(0.)
                                .group_hover(group, |s| s.opacity(1.))
                                .child(Self::play_fab((SharedString::from(format!("{prefix}-play")), i), 48., route.clone(), cx)),
                        ),
                    )
                    .child(div().truncate().font_weight(FontWeight::SEMIBOLD).child(card.title.to_string()))
                    .child(div().truncate().text_size(px(13.)).text_color(c(SUB)).child(card.subtitle.to_string()))
                    .on_click(cx.listener(move |this, _, _, cx| this.navigate(route.clone(), cx)))
                    .into_any_element(),
            );
        }
        div().flex().flex_wrap().mx(px(-12.)).children(els).into_any_element()
    }

    /// A titled shelf: one row of cards plus "Pokaż wszystko" that expands it.
    fn shelf(&mut self, key: &'static str, title: &str, cards: &[Card], cx: &mut Context<Self>) -> AnyElement {
        if cards.is_empty() {
            return div().into_any_element();
        }
        let (cols, _) = self.grid();
        let expanded = self.expanded.contains(key);
        let can_expand = cards.len() > cols;
        let header = div()
            .flex()
            .items_end()
            .justify_between()
            .mt(px(28.))
            .mb(px(8.))
            .child(div().text_size(px(22.)).font_weight(FontWeight::BOLD).child(title.to_string()))
            .when(can_expand, |d| {
                d.child(
                    div()
                        .id((key, 9999usize))
                        .text_size(px(13.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(c(SUB))
                        .cursor_pointer()
                        .hover(|s| s.text_color(c(TEXT)).underline())
                        .child(if expanded { crate::i18n::tr("Pokaż mniej") } else { crate::i18n::tr("Pokaż wszystko") })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.expanded.remove(key) {
                                this.expanded.insert(key);
                            }
                            cx.notify();
                        })),
                )
            });
        let grid = self.render_cards(key, cards, if expanded { None } else { Some(1) }, cx);
        div().flex().flex_col().child(header).child(grid).into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn track_row(
        &mut self,
        route: &Route,
        src: ListSrc,
        ix: usize,
        t: &Track,
        show_album: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_current = self.playback.track.as_ref().is_some_and(|c| c.id == t.id);
        let saved = self.saved.get(&t.id).copied().unwrap_or(false);
        let in_pl = !saved && self.in_playlist.contains(&t.id);
        let group: SharedString = format!("row-{ix}").into();
        let cover = self.cover(&t.image, 40., false, Icon::music);
        let route_play = route.clone();
        let artist_route = t.artist_id.clone().map(Route::Artist);
        let album_route = t.album_id.clone().map(Route::Album);
        let enqueue = t.clone();
        let id_saved = t.id.clone();
        let t_menu = t.clone();

        let draggable = self.drag_enabled && src == ListSrc::Page;
        let drag_pid = match route {
            Route::Playlist(id) => Some(id.clone()),
            _ => None,
        };
        div()
            .id((SharedString::from(format!("{src:?}")), ix))
            .group(group.clone())
            .when(draggable, |d| {
                d.on_drag(DragTrack { from: ix, name: t.name.to_string().into() }, |dt, _, _, cx| {
                    cx.new(|_| DragView(dt.name.clone()))
                })
                .drag_over::<DragTrack>(|s, _, _, _| s.border_t_2().border_color(c(0x2e77d0)))
                .on_drop(cx.listener(move |this, dt: &DragTrack, _, cx| {
                    let Some(pid) = drag_pid.clone() else { return };
                    let (from, to) = (dt.from, ix);
                    if from == to {
                        return;
                    }
                    // Optimistic local move, then tell Spotify.
                    if let Some(PageData::Tracks(p)) = this.pages.get_mut(&Route::Playlist(pid.clone())) {
                        let mut v = (*p.tracks).clone();
                        if from < v.len() && to < v.len() {
                            let item = v.remove(from);
                            v.insert(to, item);
                            p.tracks = Arc::new(v);
                        }
                    }
                    let before = if from < to { to + 1 } else { to };
                    this.send(Cmd::MovePlaylistItem(pid, from, before));
                    cx.notify();
                }))
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.ctx_menu = Some((e.position, t_menu.clone()));
                    this.ctx_sub = false;
                    cx.notify();
                }),
            )
            .w_full()
            .h(px(56.))
            .flex()
            .items_center()
            .gap(px(16.))
            .px(px(16.))
            .rounded(px(4.))
            .hover(|s| s.bg(c(HOVER)))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.play_from(route_play.clone(), src, ix);
                cx.notify();
            }))
            .child(
                div()
                    .w(px(28.))
                    .flex_shrink_0()
                    .text_right()
                    .text_color(c(if is_current { ACCENT } else { SUB }))
                    .child(if is_current && self.playback.playing { "♪".to_string() } else { (ix + 1).to_string() }),
            )
            .child(cover)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_color(c(if is_current { ACCENT } else { TEXT }))
                            .child(t.name.to_string()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .min_w_0()
                            .when(t.explicit, |d| {
                                d.child(
                                    div()
                                        .px(px(4.))
                                        .rounded(px(2.))
                                        .bg(c(SUB))
                                        .text_color(c(BG))
                                        .text_size(px(9.))
                                        .child("E"),
                                )
                            })
                            .child(
                                div()
                                    .id(("artist-link", ix))
                                    .truncate()
                                    .text_size(px(13.))
                                    .text_color(c(SUB))
                                    .hover(|s| s.text_color(c(TEXT)).underline())
                                    .child(t.artists.to_string())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        if let Some(r) = artist_route.clone() {
                                            this.navigate(r, cx);
                                        }
                                    })),
                            ),
                    ),
            )
            .when(show_album, |d| {
                d.child(
                    div()
                        .id(("album-link", ix))
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(13.))
                        .text_color(c(SUB))
                        .hover(|s| s.text_color(c(TEXT)).underline())
                        .child(t.album.to_string())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if let Some(r) = album_route.clone() {
                                this.navigate(r, cx);
                            }
                        })),
                )
            })
            .child(
                div()
                    .id(("enqueue", ix))
                    .opacity(0.)
                    .group_hover(group.clone(), |s| s.opacity(1.))
                    .p(px(4.))
                    .rounded_full()
                    .hover(|s| s.bg(c(ELEV)))
                    .child(svg().path(Icon::queue.path()).size(px(18.)).text_color(c(SUB)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.send(Cmd::Enqueue(enqueue.clone()));
                        this.error = Some((crate::i18n::tr("Dodano do kolejki").into(), Instant::now()));
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id(("like", ix))
                    .when(!saved && !in_pl, |d| d.opacity(0.).group_hover(group, |s| s.opacity(1.)))
                    .p(px(4.))
                    .child(
                        svg()
                            .path(if saved {
                                Icon::heart.path()
                            } else if in_pl {
                                Icon::check.path()
                            } else {
                                Icon::heart_outline.path()
                            })
                            .size(px(18.))
                            .text_color(c(if saved || in_pl { ACCENT } else { SUB })),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.saved.insert(id_saved.clone(), !saved);
                        this.send(Cmd::SetSaved(id_saved.clone(), !saved));
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .w(px(48.))
                    .flex_shrink_0()
                    .text_right()
                    .text_size(px(13.))
                    .text_color(c(SUB))
                    .child(fmt_duration(t.duration_ms)),
            )
            .into_any_element()
    }

    fn render_track_section(
        &mut self,
        src: ListSrc,
        tracks: &[Track],
        limit: usize,
        show_album: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let route = self.route.clone();
        let rows: Vec<AnyElement> = tracks
            .iter()
            .take(limit)
            .enumerate()
            .map(|(i, t)| self.track_row(&route, src, i, t, show_album, cx))
            .collect();
        div().flex().flex_col().children(rows).into_any_element()
    }

    fn scroll_page(&self, id: &'static str) -> gpui::Stateful<gpui::Div> {
        div().id(id).size_full().overflow_y_scroll().px(px(24.)).pb(px(32.))
    }

    fn loading() -> AnyElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_color(c(SUB))
            .child(crate::i18n::tr("Ładowanie…"))
            .into_any_element()
    }

    fn render_home(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(PageData::Home(h)) = self.pages.get(&Route::Home).cloned() else {
            return Self::loading();
        };
        let hour = local_hour();
        let greet = match hour {
            5..=11 => crate::i18n::tr("Dzień dobry"),
            12..=17 => crate::i18n::tr("@afternoon"),
            _ => crate::i18n::tr("Dobry wieczór"),
        };
        let _ = &h.greeting_name;
        let mut page = self.scroll_page("home").child(
            div()
                .text_size(px(32.))
                .font_weight(FontWeight::BOLD)
                .mt(px(8.))
                .child(greet),
        );
        // Quick-access tiles: recently played first, then your playlists (like the official client).
        let mut tile_cards: Vec<Card> = h.recent_contexts.iter().take(8).cloned().collect();
        for p in &h.playlists {
            if tile_cards.len() >= 8 {
                break;
            }
            if !tile_cards.iter().any(|c| c.id == p.id) {
                tile_cards.push(p.clone());
            }
        }
        if !tile_cards.is_empty() {
            // quick-access tiles
            let mut tiles = Vec::new();
            let tile_cols = if self.content_w > 1000. { 4. } else { 2. };
            let tile_w = (self.content_w - 8. * (tile_cols - 1.)) / tile_cols;
            for (i, card) in tile_cards.iter().enumerate() {
                let route = card_route(card);
                let cover = self.cover(&card.image, 64., false, Icon::music);
                let group: SharedString = format!("tile-{i}").into();
                let fab = div()
                    .mr(px(8.))
                    .flex_shrink_0()
                    .opacity(0.)
                    .group_hover(group.clone(), |s| s.opacity(1.))
                    .child(Self::play_fab(("tile-play", i), 36., route.clone(), cx));
                tiles.push(
                    div()
                        .id(("tile", i))
                        .group(group)
                        .w(px(tile_w))
                        .h(px(64.))
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .rounded(px(4.))
                        .overflow_hidden()
                        .bg(c(0x2a2a2a))
                        .hover(|s| s.bg(c(0x3a3a3a)))
                        .cursor_pointer()
                        .child(cover)
                        .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::BOLD).child(card.title.to_string()))
                        .child(fab)
                        .on_click(cx.listener(move |this, _, _, cx| this.navigate(route.clone(), cx))),
                );
            }
            page = page.child(div().mt(px(20.)).flex().flex_wrap().gap(px(8.)).children(tiles));
        }
        if !h.recent_contexts.is_empty() {
            page = page.child(self.shelf("recent-ctx", crate::i18n::tr("Ostatnio odtwarzane"), &h.recent_contexts, cx));
        }
        if !h.recent.is_empty() {
            page = page
                .child(Self::section_title(crate::i18n::tr("Ostatnio odtwarzane utwory")))
                .child(self.render_track_section(ListSrc::Recent, &h.recent, 10, true, cx));
        }
        if !h.top_tracks.is_empty() {
            page = page
                .child(Self::section_title(crate::i18n::tr("Twoje topowe utwory w tym miesiącu")))
                .child(self.render_track_section(ListSrc::Top, &h.top_tracks, 10, true, cx));
        }
        if !h.top_artists.is_empty() {
            page = page
                .child(self.shelf("top-artist", crate::i18n::tr("Obserwowani wykonawcy"), &h.top_artists, cx));
        }
        if !h.playlists.is_empty() {
            page = page
                .child(self.shelf("home-pl", crate::i18n::tr("Twoje playlisty"), &h.playlists, cx));
        }
        if !h.new_releases.is_empty() {
            page = page
                .child(self.shelf("new-rel", crate::i18n::tr("Twoje albumy"), &h.new_releases, cx));
        }
        page.into_any_element()
    }

    fn render_library(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(PageData::Library(l)) = self.pages.get(&Route::Library).cloned() else {
            return Self::loading();
        };
        let liked = Card {
            kind: CardKind::Playlist,
            id: "".into(),
            title: crate::i18n::tr("Polubione utwory").into(),
            subtitle: crate::i18n::tr("Playlista").into(),
            image: None,
        };
        let _ = liked;
        self.scroll_page("library")
            .child(div().text_size(px(32.)).font_weight(FontWeight::BOLD).child(crate::i18n::tr("Twoja biblioteka")))
            .when(!l.playlists.is_empty(), |d| d.child(Self::section_title(crate::i18n::tr("Playlisty"))))
            .child(self.render_cards("lib-pl", &l.playlists, None, cx))
            .when(!l.albums.is_empty(), |d| d.child(Self::section_title(crate::i18n::tr("Albumy"))))
            .child(self.render_cards("lib-al", &l.albums, None, cx))
            .when(!l.artists.is_empty(), |d| d.child(Self::section_title(crate::i18n::tr("Wykonawcy"))))
            .child(self.render_cards("lib-ar", &l.artists, None, cx))
            .when(!l.shows.is_empty(), |d| d.child(Self::section_title(crate::i18n::tr("Podcasty"))))
            .child(self.render_cards("lib-sh", &l.shows, None, cx))
            .into_any_element()
    }

    fn render_search(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let empty_query = self.search.read(cx).content.trim().is_empty();
        if empty_query && !self.recent_searches.is_empty() {
            let chips: Vec<AnyElement> = self
                .recent_searches
                .clone()
                .into_iter()
                .enumerate()
                .map(|(i, q)| {
                    div()
                        .id(("recent", i))
                        .px(px(16.))
                        .py(px(10.))
                        .rounded_full()
                        .bg(c(0x2a2a2a))
                        .cursor_pointer()
                        .hover(|s| s.bg(c(0x3a3a3a)))
                        .child(q.clone())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.search.update(cx, |i, cx| i.set_text(&q, cx));
                            this.send(Cmd::Search(q.clone()));
                            cx.notify();
                        }))
                        .into_any_element()
                })
                .collect();
            return self
                .scroll_page("search-empty")
                .child(Self::section_title(crate::i18n::tr("Ostatnie wyszukiwania")))
                .child(div().flex().flex_wrap().gap(px(8.)).children(chips))
                .into_any_element();
        }
        let Some(PageData::Search(s)) = self.pages.get(&Route::Search).cloned() else {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .child(svg().path(Icon::search.path()).size(px(64.)).text_color(c(DIM)))
                .child(div().text_color(c(SUB)).child(crate::i18n::tr("Wpisz nazwę utworu, wykonawcy, albumu lub playlisty")))
                .into_any_element();
        };
        // Remember queries that produced results (also when typed without Enter).
        if !s.query.is_empty() && self.recent_searches.first().map(|r| r.as_str()) != Some(&*s.query) {
            let q = s.query.to_string();
            self.recent_searches.retain(|r| r != &q && !q.starts_with(r.as_str()));
            self.recent_searches.insert(0, q);
            self.recent_searches.truncate(8);
        }
        let mut page = self.scroll_page("search");
        if let Some(top) = s.artists.first().cloned() {
            let route = card_route(&top);
            let cover = self.cover(&top.image, 96., true, Icon::person);
            page = page.child(Self::section_title(crate::i18n::tr("Najlepszy wynik"))).child(
                div()
                    .id("top-result")
                    .w(px(420.))
                    .p(px(20.))
                    .rounded(px(8.))
                    .bg(c(ELEV))
                    .hover(|s| s.bg(c(HOVER)))
                    .cursor_pointer()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(cover)
                    .child(div().text_size(px(28.)).font_weight(FontWeight::BOLD).child(top.title.to_string()))
                    .child(div().text_color(c(SUB)).child(crate::i18n::tr("Wykonawca")))
                    .on_click(cx.listener(move |this, _, _, cx| this.navigate(route.clone(), cx))),
            );
        }
        if !s.tracks.is_empty() {
            page = page
                .child(Self::section_title(crate::i18n::tr("Utwory")))
                .child(self.render_track_section(ListSrc::Search, &s.tracks, 10, true, cx));
        }
        if !s.artists.is_empty() {
            page = page.child(self.shelf("s-ar", crate::i18n::tr("Wykonawcy"), &s.artists, cx));
        }
        if !s.albums.is_empty() {
            page = page.child(self.shelf("s-al", crate::i18n::tr("Albumy"), &s.albums, cx));
        }
        if !s.playlists.is_empty() {
            page = page.child(self.shelf("s-pl", crate::i18n::tr("Playlisty"), &s.playlists, cx));
        }
        if !s.shows.is_empty() {
            page = page.child(self.shelf("s-sh", crate::i18n::tr("Podcasty"), &s.shows, cx));
        }
        page.into_any_element()
    }

    fn big_play_button(&self, route: Route, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("big-play")
            .flex_shrink_0()
            .mr(px(8.))
            .size(px(56.))
            .rounded_full()
            .bg(c(ACCENT))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|s| s.bg(c(0xff8a52)))
            .child(svg().path(Icon::play.path()).size(px(28.)).text_color(c(BG)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.play_from(route.clone(), ListSrc::Page, 0);
                cx.notify();
            }))
            .into_any_element()
    }

    /// Dark, saturated tint of a cover's average colour (header gradient like the official client).
    fn cover_tint(&self, url: &Option<Str>) -> Hsla {
        let fallback = c(0x3d2a20);
        let Some(url) = url else { return fallback };
        let key: Str = format!("300|{url}").into();
        let Some(ImgState::Ready(img, _)) = self.images.get(&key) else { return fallback };
        let Some(bytes) = img.as_bytes(0) else { return fallback };
        let (mut r, mut g, mut b, mut n) = (0u64, 0u64, 0u64, 0u64);
        // BGRA; sample every 7th pixel, that's plenty for an average.
        for px in bytes.chunks_exact(4).step_by(7) {
            b += px[0] as u64;
            g += px[1] as u64;
            r += px[2] as u64;
            n += 1;
        }
        if n == 0 {
            return fallback;
        }
        let rgb_avg = gpui::Rgba { r: r as f32 / n as f32 / 255., g: g as f32 / n as f32 / 255., b: b as f32 / n as f32 / 255., a: 1. };
        let mut h: Hsla = rgb_avg.into();
        h.s = (h.s * 1.1).min(0.75);
        h.l = h.l.clamp(0.18, 0.32);
        h
    }

    fn render_tracklist(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let route = self.route.clone();
        let Some(PageData::Tracks(p)) = self.pages.get(&route).cloned() else {
            return Self::loading();
        };
        let is_liked = route == Route::Liked;
        let cover = if is_liked {
            div()
                .size(px(192.))
                .rounded(px(6.))
                .bg(gpui::linear_gradient(
                    135.,
                    gpui::linear_color_stop(c(0x4a2bd8), 0.),
                    gpui::linear_color_stop(c(0x9ec5c0), 1.),
                ))
                .flex()
                .items_center()
                .justify_center()
                .child(svg().path(Icon::heart.path()).size(px(72.)).text_color(c(TEXT)))
                .into_any_element()
        } else {
            self.cover(&p.image, 192., false, Icon::music)
        };
        let tint = if is_liked { c(0x3b2a7a) } else { self.cover_tint(&p.image) };
        let show_album = !matches!(route, Route::Album(_));
        let count = p.tracks.len();
        let follow = match &route {
            Route::Album(id) => Some((CardKind::Album, id.clone())),
            Route::Playlist(id) if !self.is_own_playlist(id) => Some((CardKind::Playlist, id.clone())),
            Route::Show(id) => Some((CardKind::Show, id.clone())),
            _ => None,
        };
        let header = div()
            .flex()
            .items_end()
            .gap(px(24.))
            .p(px(24.))
            .bg(gpui::linear_gradient(
                180.,
                gpui::linear_color_stop(tint, 0.),
                gpui::linear_color_stop(c(PANEL), 1.),
            ))
            .child(cover)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .min_w_0()
                    .child(div().text_size(px(13.)).child(p.kind_label.to_string()))
                    .child(div().text_size(px(48.)).font_weight(FontWeight::BOLD).truncate().child(p.title.to_string()))
                    .child(
                        div().text_size(px(14.)).text_color(c(SUB)).child(format!(
                            "{}{}",
                            p.subtitle,
                            if p.loading_more { crate::i18n::trf("  •  ładowanie… ({})", &[&count]) } else { String::new() }
                        )),
                    ),
            );
        let controls = div()
            .flex()
            .items_center()
            .gap(px(20.))
            .px(px(24.))
            .py(px(12.))
            .child(self.big_play_button(route.clone(), cx))
            .children(follow.map(|(kind, id)| {
                div()
                    .id("follow")
                    .flex_shrink_0()
                    .ml(px(8.))
                    .px(px(14.))
                    .py(px(6.))
                    .rounded_full()
                    .border_1()
                    .border_color(c(DIM))
                    .text_size(px(13.))
                    .cursor_pointer()
                    .hover(|s| s.border_color(c(TEXT)))
                    .child(crate::i18n::tr("Zapisz w bibliotece"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.send(Cmd::Follow(kind, id.clone(), true));
                        this.send(Cmd::Load(Route::Library));
                        this.error = Some((crate::i18n::tr("Zapisano w bibliotece").into(), Instant::now()));
                        cx.notify();
                    }))
            }));
        // Filter ("Szukaj w playliście").
        let q = self.list_filter.read(cx).content.trim().to_lowercase();
        self.filtered = if q.is_empty() && self.sort_mode == 0 {
            None
        } else {
            let mut v: Vec<Track> = p
                .tracks
                .iter()
                .filter(|t| {
                    q.is_empty()
                        || t.name.to_lowercase().contains(&q)
                        || t.artists.to_lowercase().contains(&q)
                        || t.album.to_lowercase().contains(&q)
                })
                .cloned()
                .collect();
            let key = |s: &str| s.to_lowercase();
            match self.sort_mode {
                1 => v.sort_by_key(|t| key(&t.name)),
                2 => v.sort_by(|a, b| key(&a.artists).cmp(&key(&b.artists)).then(key(&a.album).cmp(&key(&b.album)))),
                3 => v.sort_by(|a, b| key(&a.album).cmp(&key(&b.album)).then(key(&a.name).cmp(&key(&b.name)))),
                4 => v.sort_by_key(|t| t.duration_ms),
                _ => {}
            }
            Some(Arc::new(v))
        };
        let own = matches!(&route, Route::Playlist(id) if self.is_own_playlist(id));
        self.drag_enabled = own && self.filtered.is_none();
        let src = if self.filtered.is_some() { ListSrc::Filtered } else { ListSrc::Page };
        let count = self.filtered.as_ref().map(|f| f.len()).unwrap_or(count);

        let filter_box = div()
            .w(px(240.))
            .h(px(34.))
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(8.))
            .rounded(px(4.))
            .bg(c(0x2a2a2a))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                window.focus(&this.list_filter.focus_handle(cx));
                cx.stop_propagation();
            }))
            .child(svg().path(Icon::search.path()).size(px(16.)).text_color(c(SUB)))
            .child(self.list_filter.clone());
        let mut controls = controls;
        if let (true, Route::Playlist(pid)) = (own, route.clone()) {
            let pid_rename = pid.clone();
            let pid_delete = pid.clone();
            let armed = self.delete_armed.is_some_and(|t| t.elapsed() < Duration::from_secs(4));
            let pill = |id: &'static str, label: String| {
                div()
                    .id(id)
                    .flex_shrink_0()
                    .ml(px(8.))
                    .px(px(14.))
                    .py(px(6.))
                    .rounded_full()
                    .border_1()
                    .border_color(c(DIM))
                    .text_size(px(13.))
                    .cursor_pointer()
                    .hover(|s| s.border_color(c(TEXT)))
                    .child(label)
            };
            if self.renaming {
                controls = controls
                    .child(
                        div()
                            .w(px(260.))
                            .h(px(34.))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .rounded(px(4.))
                            .bg(c(0x2a2a2a))
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                                window.focus(&this.rename_input.focus_handle(cx));
                                cx.stop_propagation();
                            }))
                            .child(self.rename_input.clone()),
                    )
                    .child(pill("rename-save", crate::i18n::tr("Zapisz").into()).on_click(cx.listener(move |this, _, _, cx| {
                        let name = this.rename_input.read(cx).content.trim().to_string();
                        if !name.is_empty() {
                            this.send(Cmd::RenamePlaylist(pid_rename.clone(), name));
                        }
                        this.renaming = false;
                        cx.notify();
                    })))
                    .child(pill("rename-cancel", crate::i18n::tr("Anuluj").into()).on_click(cx.listener(|this, _, _, cx| {
                        this.renaming = false;
                        cx.notify();
                    })));
            } else {
                let title = p.title.to_string();
                controls = controls
                    .child(pill("rename", crate::i18n::tr("Zmień nazwę").into()).on_click(cx.listener(move |this, _, window, cx| {
                        this.rename_input.update(cx, |i, cx| i.set_text(&title, cx));
                        window.focus(&this.rename_input.focus_handle(cx));
                        this.renaming = true;
                        cx.notify();
                    })))
                    .child(
                        pill("delete-pl", if armed { crate::i18n::tr("Kliknij ponownie, aby usunąć").into() } else { crate::i18n::tr("Usuń playlistę").into() })
                            .when(armed, |d| d.border_color(c(0xe5534b)).text_color(c(0xff8a80)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.delete_armed.is_some_and(|t| t.elapsed() < Duration::from_secs(4)) {
                                    this.delete_armed = None;
                                    this.send(Cmd::DeletePlaylist(pid_delete.clone()));
                                    this.go_back(cx);
                                } else {
                                    this.delete_armed = Some(Instant::now());
                                }
                                cx.notify();
                            })),
                    );
            }
        }
        let sort_label = match self.sort_mode {
            1 => crate::i18n::tr("Tytuł"),
            2 => crate::i18n::tr("Wykonawca"),
            3 => crate::i18n::tr("Album"),
            4 => crate::i18n::tr("Czas"),
            _ => crate::i18n::tr("Własna kolejność"),
        };
        let sort_chip = div()
            .id("sort")
            .ml_auto()
            .flex_shrink_0()
            .px(px(12.))
            .py(px(6.))
            .rounded_full()
            .text_size(px(13.))
            .text_color(c(if self.sort_mode == 0 { SUB } else { ACCENT }))
            .cursor_pointer()
            .hover(|x| x.bg(c(HOVER)))
            .child(crate::i18n::trf("Sortuj: {}", &[&sort_label]))
            .on_click(cx.listener(|this, _, _, cx| {
                this.sort_mode = (this.sort_mode + 1) % 5;
                cx.notify();
            }));
        let controls = controls.child(sort_chip).child(filter_box.ml(px(8.)));

        let list_route = route.clone();
        let list = uniform_list(
            "tracklist",
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                let tracks = match (&this.filtered, this.pages.get(&list_route)) {
                    (Some(f), _) => f.clone(),
                    (None, Some(PageData::Tracks(p))) => p.tracks.clone(),
                    _ => return Vec::new(),
                };
                range
                    .filter_map(|i| tracks.get(i).map(|t| (i, t)))
                    .map(|(i, t)| this.track_row(&list_route, src, i, t, show_album, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.list_scroll.clone())
        .flex_1()
        .px(px(8.));

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .child(controls)
            .child(
                div()
                    .flex()
                    .gap(px(16.))
                    .px(px(24.))
                    .py(px(6.))
                    .mx(px(8.))
                    .border_b_1()
                    .border_color(c(0x2a2a2a))
                    .text_size(px(12.))
                    .text_color(c(SUB))
                    .child(div().w(px(28.)).text_right().child("#"))
                    .child(div().w(px(40.)))
                    .child(div().flex_1().child(crate::i18n::tr("Tytuł")))
                    .when(show_album, |d| d.child(div().flex_1().child(crate::i18n::tr("Album"))))
                    .child(div().w(px(110.)).text_right().child(crate::i18n::tr("Czas"))),
            )
            .child(list)
            .into_any_element()
    }

    fn render_artist(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let route = self.route.clone();
        let Route::Artist(artist_id) = route.clone() else { return Self::loading() };
        let Some(PageData::Artist(a)) = self.pages.get(&route).cloned() else {
            return Self::loading();
        };
        let cover = self.cover(&a.image, 192., true, Icon::person);
        self.scroll_page("artist")
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap(px(24.))
                    .py(px(24.))
                    .child(cover)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .child(div().text_size(px(13.)).child(crate::i18n::tr("Wykonawca")))
                            .child(div().text_size(px(56.)).font_weight(FontWeight::BOLD).child(a.name.to_string()))
                            .child(
                                div()
                                    .text_color(c(SUB))
                                    .child(crate::i18n::trf("{} obserwujących", &[&fmt_thousands(a.followers)])),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(20.))
                    .child(self.big_play_button(route.clone(), cx))
                    .child(
                        div()
                            .id("follow-artist")
                            .px(px(14.))
                            .py(px(6.))
                            .rounded_full()
                            .border_1()
                            .border_color(c(DIM))
                            .text_size(px(13.))
                            .cursor_pointer()
                            .hover(|s| s.border_color(c(TEXT)))
                            .child(crate::i18n::tr("Obserwuj"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.send(Cmd::Follow(CardKind::Artist, artist_id.clone(), true));
                                this.error = Some((crate::i18n::tr("Obserwujesz wykonawcę").into(), Instant::now()));
                                cx.notify();
                            })),
                    ),
            )
            .child(Self::section_title(crate::i18n::tr("Popularne")))
            .child(self.render_track_section(ListSrc::ArtistTop, &a.top_tracks, 10, false, cx))
            .child(self.shelf("ar-al", crate::i18n::tr("Albumy"), &a.albums, cx))
            .child(self.shelf("ar-sg", crate::i18n::tr("Single i EP"), &a.singles, cx))
            .child(self.shelf("ar-rel", crate::i18n::tr("Fani lubią też"), &a.related, cx))
            .when(!a.bio.is_empty(), |d| {
                d.child(Self::section_title(crate::i18n::tr("O wykonawcy"))).child(
                    div()
                        .max_w(px(820.))
                        .p(px(24.))
                        .rounded(px(8.))
                        .bg(c(0x242424))
                        .text_color(c(0xd0d0d0))
                        .line_height(px(22.))
                        .child(a.bio.to_string()),
                )
            })
            .into_any_element()
    }

    fn queue_row(&mut self, i: usize, t: &Track, cx: &mut Context<Self>) -> AnyElement {
        let cover = self.cover(&t.image, 40., false, Icon::music);
        let rec = self.playback.recommended.iter().any(|r| r == &t.id);
        div()
            .id(("q", i))
            .flex()
            .items_center()
            .gap(px(10.))
            .p(px(6.))
            .rounded(px(4.))
            .cursor_pointer()
            .hover(|s| s.bg(c(HOVER)))
            .child(cover)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .min_w_0()
                            .when(rec, |d| d.child(svg().path(Icon::smart_shuffle.path()).size(px(13.)).flex_shrink_0().text_color(c(ACCENT))))
                            .child(div().truncate().child(t.name.to_string())),
                    )
                    .child(div().truncate().text_size(px(12.)).text_color(c(SUB)).child(if rec {
                        format!("{} • {}", crate::i18n::tr("Rekomendacja"), t.artists)
                    } else {
                        t.artists.to_string()
                    })),
            )
            .on_click(cx.listener(move |this, _, _, _| this.send(Cmd::JumpInQueue(i))))
            .into_any_element()
    }

    fn render_queue(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = self.playback.clone();
        let mut col = div()
            .id("queue")
            .w(px(320.))
            .flex_shrink_0()
            .bg(c(PANEL))
            .rounded(px(8.))
            .p(px(16.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().font_weight(FontWeight::BOLD).text_size(px(18.)).child(crate::i18n::tr("Kolejka")))
                    .child(self.icon_btn("close-q", Icon::close, 18., SUB, cx, |this, _| this.show_queue = false)),
            );
        if let Some(t) = &p.track {
            let cover = self.cover(&t.image, 48., false, Icon::music);
            col = col.child(div().mt(px(12.)).font_weight(FontWeight::BOLD).child(crate::i18n::tr("Teraz odtwarzane"))).child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .p(px(6.))
                    .child(cover)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(div().truncate().text_color(c(ACCENT)).child(t.name.to_string()))
                            .child(div().truncate().text_size(px(12.)).text_color(c(SUB)).child(t.artists.to_string())),
                    ),
            );
        }
        let mut idx = 0;
        if !p.user_queue.is_empty() {
            col = col.child(
                div()
                    .mt(px(12.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().font_weight(FontWeight::BOLD).child(crate::i18n::tr("Następne w kolejce")))
                    .child(
                        div()
                            .id("clear-queue")
                            .text_size(px(13.))
                            .text_color(c(SUB))
                            .cursor_pointer()
                            .hover(|x| x.text_color(c(TEXT)).underline())
                            .child(crate::i18n::tr("Wyczyść"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.send(Cmd::ClearQueue);
                                this.playback.user_queue.clear();
                                cx.notify();
                            })),
                    ),
            );
            for t in &p.user_queue {
                col = col.child(self.queue_row(idx, t, cx));
                idx += 1;
            }
        }
        if !p.upcoming.is_empty() {
            col = col.child(div().mt(px(12.)).font_weight(FontWeight::BOLD).truncate().child(crate::i18n::trf("Następne z: {}", &[&p.context_name.as_deref().unwrap_or(if p.native { "Spotify" } else { crate::i18n::tr("kolejki") })])));
            for t in &p.upcoming {
                col = col.child(self.queue_row(idx, t, cx));
                idx += 1;
            }
        }
        if p.track.is_none() {
            col = col.child(div().mt(px(24.)).text_color(c(SUB)).child(crate::i18n::tr("Kolejka jest pusta")));
        }
        col.into_any_element()
    }

    fn render_lyrics(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(t) = self.playback.track.clone() else {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(c(SUB))
                .child(crate::i18n::tr("Nic teraz nie gra"))
                .into_any_element();
        };
        let bg = c(0x5b2a14);
        let data = match self.lyrics.get(&t.id) {
            None => {
                self.lyrics.insert(t.id.clone(), None);
                self.send(Cmd::LoadLyrics(t.id.clone()));
                return Self::loading();
            }
            Some(None) => {
                return div()
                    .size_full()
                    .bg(bg)
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .child(div().text_size(px(28.)).font_weight(FontWeight::BOLD).child(crate::i18n::tr("Brak tekstu")))
                    .child(div().text_color(c(0xe0b8a4)).child(crate::i18n::tr("Spotify nie ma tekstu dla tego utworu.")))
                    .into_any_element();
            }
            Some(Some(d)) => d.clone(),
        };
        let pos = self.position_ms();
        let current = if data.synced {
            data.lines.iter().rposition(|(start, _)| *start <= pos)
        } else {
            None
        };
        if current != self.lyrics_line {
            if let Some(i) = current {
                self.lyrics_scroll.scroll_to_item(i, ScrollStrategy::Center);
            }
            self.lyrics_line = current;
        }
        let synced = data.synced;
        let count = data.lines.len();
        let lines = Arc::new(data.lines.clone());
        let list = uniform_list(
            "lyrics",
            count,
            cx.processor(move |_this, range: std::ops::Range<usize>, _w, cx| {
                range
                    .map(|i| {
                        let (start, words) = lines[i].clone();
                        let color = match current {
                            Some(cur) if i == cur => c(TEXT),
                            Some(cur) if i < cur => c(0xd9a58c),
                            _ if !synced => c(TEXT),
                            _ => c(0x1c0d06),
                        };
                        div()
                            .id(("lyric", i))
                            .h(px(54.))
                            .w_full()
                            .flex()
                            .items_center()
                            .px(px(32.))
                            .text_size(px(28.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(color)
                            .truncate()
                            .when(synced, |d| {
                                d.cursor_pointer().hover(|s| s.underline()).on_click(cx.listener(move |this, _, _, cx| {
                                    this.send(Cmd::Seek(start));
                                    this.playback.position_ms = start;
                                    this.pb_at = Instant::now();
                                    cx.notify();
                                }))
                            })
                            .child(words.to_string())
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.lyrics_scroll.clone())
        .flex_1();
        div()
            .size_full()
            .bg(bg)
            .flex()
            .flex_col()
            .pt(px(16.))
            .child(list)
            .child(
                div()
                    .px(px(32.))
                    .py(px(12.))
                    .text_size(px(12.))
                    .text_color(c(0xe0b8a4))
                    .child(crate::i18n::trf("Tekst: {}", &[&if data.provider.is_empty() { "Spotify" } else { &data.provider }])),
            )
            .into_any_element()
    }

    fn render_now_playing(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = self.playback.clone();
        let mut col = div()
            .id("now-playing")
            .w(px(320.))
            .flex_shrink_0()
            .bg(c(PANEL))
            .rounded(px(8.))
            .p(px(16.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .truncate()
                            .child(p.context_name.as_deref().unwrap_or(crate::i18n::tr("Teraz odtwarzane")).to_string()),
                    )
                    .child(self.icon_btn("close-np", Icon::close, 18., SUB, cx, |this, _| this.show_now_playing = false)),
            );
        let Some(t) = p.track.clone() else {
            return col.child(div().text_color(c(SUB)).child(crate::i18n::tr("Nic teraz nie gra"))).into_any_element();
        };
        let cover = self.cover(&t.image.as_ref().map(|u| u.clone()), 288., false, Icon::music);
        // Use the big variant of the album cover when we have the album page cached.
        let big = t
            .album_id
            .as_ref()
            .and_then(|a| match self.pages.get(&Route::Album(a.clone())) {
                Some(PageData::Tracks(pg)) => pg.image.clone(),
                _ => None,
            })
            .map(|u| self.cover(&Some(u), 288., false, Icon::music));
        let saved = self.saved.get(&t.id).copied().unwrap_or(false);
        let id = t.id.clone();
        let album = t.album_id.clone().map(Route::Album);
        let artist = t.artist_id.clone().map(Route::Artist);
        col = col
            .child(div().rounded(px(8.)).overflow_hidden().child(big.unwrap_or(cover)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(
                                div()
                                    .id("np-big-title")
                                    .text_size(px(22.))
                                    .font_weight(FontWeight::BOLD)
                                    .truncate()
                                    .cursor_pointer()
                                    .hover(|s| s.underline())
                                    .child(t.name.to_string())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(r) = album.clone() {
                                            this.navigate(r, cx);
                                        }
                                    })),
                            )
                            .child(
                                div()
                                    .id("np-big-artist")
                                    .truncate()
                                    .text_color(c(SUB))
                                    .cursor_pointer()
                                    .hover(|s| s.underline().text_color(c(TEXT)))
                                    .child(t.artists.to_string())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(r) = artist.clone() {
                                            this.navigate(r, cx);
                                        }
                                    })),
                            ),
                    )
                    .child(self.icon_btn(
                        "np-big-like",
                        if saved { Icon::heart } else { Icon::heart_outline },
                        22.,
                        if saved { ACCENT } else { SUB },
                        cx,
                        move |this, _| {
                            this.saved.insert(id.clone(), !saved);
                            this.send(Cmd::SetSaved(id.clone(), !saved));
                        },
                    )),
            )
            .child(
                div()
                    .id("np-lyrics-card")
                    .p(px(16.))
                    .rounded(px(8.))
                    .bg(c(0x5b2a14))
                    .cursor_pointer()
                    .hover(|s| s.bg(c(0x6b3219)))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(svg().path(Icon::mic.path()).size(px(20.)).text_color(c(TEXT)))
                    .child(div().font_weight(FontWeight::BOLD).child(crate::i18n::tr("Pokaż tekst")))
                    .on_click(cx.listener(|this, _, _, cx| this.navigate(Route::Lyrics, cx))),
            );
        let next = p.user_queue.first().or(p.upcoming.first()).cloned();
        if let Some(n) = next {
            let row = self.queue_row(0, &n, cx);
            col = col
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .mt(px(8.))
                        .child(div().font_weight(FontWeight::BOLD).child(crate::i18n::tr("Następne w kolejce")))
                        .child(
                            div()
                                .id("np-open-queue")
                                .text_size(px(13.))
                                .text_color(c(SUB))
                                .cursor_pointer()
                                .hover(|s| s.underline().text_color(c(TEXT)))
                                .child(crate::i18n::tr("Otwórz kolejkę"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_now_playing = false;
                                    this.show_queue = true;
                                    cx.notify();
                                })),
                        ),
                )
                .child(row);
        }
        col.into_any_element()
    }

    fn render_devices(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let devices = self.devices.clone();
        let icon_for = |kind: &str| match kind {
            "SMARTPHONE" | "TABLET" => Icon::phone,
            "SPEAKER" | "AVR" | "STB" | "AUDIO_DONGLE" => Icon::speaker,
            "TV" | "CAST_VIDEO" | "GAME_CONSOLE" => Icon::tv,
            _ => Icon::computer,
        };
        let mut col = div()
            .id("devices")
            .w(px(320.))
            .flex_shrink_0()
            .bg(c(PANEL))
            .rounded(px(8.))
            .p(px(16.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().font_weight(FontWeight::BOLD).text_size(px(18.)).child(crate::i18n::tr("Połącz z urządzeniem")))
                    .child(self.icon_btn("close-devices", Icon::close, 18., SUB, cx, |this, _| this.show_devices = false)),
            );
        if devices.is_empty() {
            col = col.child(div().mt(px(12.)).text_color(c(SUB)).text_size(px(13.)).child(crate::i18n::tr(
                "Brak innych urządzeń. Otwórz Spotify na telefonie lub komputerze zalogowanym na to samo konto.",
            )));
        }
        for (i, d) in devices.iter().enumerate() {
            let this_device = &*d.name == "Rustify";
            let id = d.id.clone();
            let label = if this_device {
                format!("{} ({})", d.name, crate::i18n::tr("To urządzenie"))
            } else {
                d.name.to_string()
            };
            col = col.child(
                div()
                    .id(("device", i))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .p(px(10.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(d.is_active, |x| x.bg(c(0x23201d)))
                    .hover(|x| x.bg(c(HOVER)))
                    .child(
                        svg()
                            .path(icon_for(&d.kind).path())
                            .size(px(26.))
                            .flex_shrink_0()
                            .text_color(c(if d.is_active { ACCENT } else { SUB })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(div().truncate().text_color(c(if d.is_active { ACCENT } else { TEXT })).child(label))
                            .child(div().text_size(px(12.)).text_color(c(SUB)).child(if d.is_active {
                                crate::i18n::tr("Odtwarzanie").to_string()
                            } else {
                                d.volume.map(|v| format!("{v}%")).unwrap_or_default()
                            })),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.send(Cmd::TransferTo(id.clone()));
                        cx.notify();
                    })),
            );
        }
        col.into_any_element()
    }

    fn render_friends(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let friends = self.friends.clone();
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let mut col = div()
            .id("friends")
            .w(px(320.))
            .flex_shrink_0()
            .bg(c(PANEL))
            .rounded(px(8.))
            .p(px(16.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().font_weight(FontWeight::BOLD).text_size(px(18.)).child(crate::i18n::tr("Aktywność znajomych")))
                    .child(self.icon_btn("close-friends", Icon::close, 18., SUB, cx, |this, _| this.show_friends = false)),
            );
        if friends.is_empty() {
            col = col.child(
                div()
                    .text_color(c(SUB))
                    .text_size(px(13.))
                    .child(crate::i18n::tr("Brak aktywności. Obserwuj znajomych w Spotify, aby zobaczyć, czego słuchają.")),
            );
        }
        for (i, f) in friends.iter().enumerate() {
            let avatar = self.cover(&f.image, 40., true, Icon::person);
            let ago_min = now_ms.saturating_sub(f.timestamp_ms) / 60_000;
            let ago = if ago_min < 5 {
                crate::i18n::tr("teraz").to_string()
            } else if ago_min < 60 {
                crate::i18n::trf("{} min", &[&ago_min])
            } else if ago_min < 60 * 24 {
                crate::i18n::trf("{} godz.", &[&(ago_min / 60)])
            } else {
                crate::i18n::trf("{} dni", &[&(ago_min / 1440)])
            };
            let track = f.track_uri.strip_prefix("spotify:track:").map(|id| Track {
                id: id.into(),
                uri: f.track_uri.clone(),
                name: f.track_name.clone(),
                artists: f.artist_name.clone(),
                artist_id: None,
                album: f.context_name.clone(),
                album_id: None,
                duration_ms: 0,
                image: None,
                explicit: false,
            });
            col = col.child(
                div()
                    .id(("friend", i))
                    .flex()
                    .gap(px(10.))
                    .p(px(6.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|s| s.bg(c(HOVER)))
                    .child(avatar)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .gap(px(6.))
                                    .child(div().truncate().font_weight(FontWeight::BOLD).child(f.name.to_string()))
                                    .child(div().flex_shrink_0().text_size(px(12.)).text_color(c(SUB)).child(ago)),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(13.))
                                    .child(format!("{} • {}", f.track_name, f.artist_name)),
                            )
                            .child(div().truncate().text_size(px(12.)).text_color(c(SUB)).child(f.context_name.to_string())),
                    )
                    .on_click(cx.listener(move |this, _, _, _| {
                        if let Some(t) = track.clone() {
                            this.send(Cmd::PlayTracks { tracks: Arc::new(vec![t]), index: 0, context: None });
                        }
                    })),
            );
        }
        col.into_any_element()
    }

    /// Switches the UI language immediately and reloads translated data.
    fn set_language(&mut self, lang: crate::i18n::Lang, cx: &mut Context<Self>) {
        if lang == crate::i18n::current() {
            return;
        }
        crate::i18n::set(lang);
        self.send(Cmd::SetLanguage(lang.code().to_string()));
        use crate::i18n::tr;
        self.search.update(cx, |i, cx| i.set_placeholder(tr("Czego chcesz posłuchać?"), cx));
        self.list_filter.update(cx, |i, cx| i.set_placeholder(tr("Szukaj w playliście"), cx));
        self.rename_input.update(cx, |i, cx| i.set_placeholder(tr("Nowa nazwa playlisty"), cx));
        self.solo_path.update(cx, |i, cx| i.set_placeholder(tr("Puste = wykryj automatycznie"), cx));
        self.solo_key.update(cx, |i, cx| i.set_placeholder(tr("Wklej klucz API Soloist"), cx));
        // Page subtitles ("12 songs", "Playlist • …") come translated from the backend: reload.
        self.pages.clear();
        self.send(Cmd::Load(Route::Home));
        self.send(Cmd::Load(Route::Library));
        if !matches!(self.route, Route::Home | Route::Library | Route::Settings | Route::Search | Route::Lyrics | Route::Queue) {
            self.send(Cmd::Load(self.route.clone()));
        }
        cx.notify();
    }

    fn render_dj(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = self.playback.clone();
        let on_air = p.is_dj && p.track.is_some();
        let button_label = if on_air && p.playing {
            crate::i18n::tr("Wstrzymaj")
        } else if on_air {
            crate::i18n::tr("Wznów")
        } else {
            crate::i18n::tr("Uruchom DJ")
        };
        let header = div()
            .flex()
            .items_end()
            .gap(px(24.))
            .p(px(24.))
            .bg(gpui::linear_gradient(
                160.,
                gpui::linear_color_stop(c(0x0f6b73), 0.),
                gpui::linear_color_stop(c(PANEL), 1.),
            ))
            .child(
                div()
                    .size(px(192.))
                    .flex_shrink_0()
                    .rounded(px(8.))
                    .bg(gpui::linear_gradient(
                        135.,
                        gpui::linear_color_stop(c(0x18c3b0), 0.),
                        gpui::linear_color_stop(c(0x3b3fd8), 1.),
                    ))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(svg().path(Icon::dj.path()).size(px(96.)).text_color(c(TEXT))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .min_w_0()
                    .child(div().text_size(px(13.)).child(crate::i18n::tr("Playlista")))
                    .child(div().text_size(px(56.)).font_weight(FontWeight::BOLD).child(crate::i18n::tr("DJ")))
                    .child(div().text_color(c(0xd6f5f1)).max_w(px(560.)).child(crate::i18n::tr(
                        "Twój osobisty DJ od Spotify: dobiera muzykę pod Ciebie i zapowiada ją głosem.",
                    ))),
            );
        let button = div()
            .id("dj-start")
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(22.))
            .py(px(12.))
            .rounded_full()
            .bg(c(ACCENT))
            .text_color(c(BG))
            .font_weight(FontWeight::BOLD)
            .cursor_pointer()
            .hover(|s| s.bg(c(0xff8a52)))
            .child(
                svg()
                    .path(if on_air && p.playing { Icon::pause.path() } else { Icon::play.path() })
                    .size(px(20.))
                    .text_color(c(BG)),
            )
            .child(button_label)
            .on_click(cx.listener(move |this, _, _, cx| {
                if on_air {
                    this.send(Cmd::TogglePlay);
                } else {
                    this.send(Cmd::PlayContext(DJ_URI.to_string()));
                    this.error = Some((crate::i18n::tr("Uruchamiam DJ…").into(), Instant::now()));
                }
                cx.notify();
            }));
        let mut page = self.scroll_page("dj").px(px(0.)).child(header).child(div().px(px(24.)).py(px(16.)).child(button));
        if on_air {
            let t = p.track.clone().unwrap();
            let cover = self.cover(&t.image, 64., false, Icon::dj);
            let mut body = div()
                .px(px(24.))
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(Self::section_title(crate::i18n::tr("Teraz gra")))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(14.))
                        .child(cover)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .child(div().text_size(px(18.)).font_weight(FontWeight::BOLD).truncate().child(t.name.to_string()))
                                .child(div().text_color(c(SUB)).truncate().child(t.artists.to_string())),
                        ),
                );
            let upcoming: Vec<Track> = p.upcoming.iter().take(15).cloned().collect();
            if !upcoming.is_empty() {
                body = body.child(Self::section_title(crate::i18n::tr("Następne")));
                for (i, u) in upcoming.iter().enumerate() {
                    body = body.child(self.queue_row(i, u, cx));
                }
            }
            page = page.child(body);
        } else {
            page = page.child(
                div()
                    .px(px(24.))
                    .text_color(c(SUB))
                    .max_w(px(640.))
                    .child(crate::i18n::tr(
                        "DJ gra przez odtwarzacz Spotify (Soloist) i sam wybiera kolejne utwory. Przyciski „następny” i „poprzedni” sterują wtedy DJ-em.",
                    )),
            );
        }
        page.into_any_element()
    }

    /// Small secondary button used on the Settings page.
    fn settings_btn(id: impl Into<SharedString>, label: impl Into<SharedString>) -> gpui::Stateful<gpui::Div> {
        div()
            .id(gpui::ElementId::Name(id.into()))
            .flex_shrink_0()
            .px(px(14.))
            .py(px(7.))
            .rounded_full()
            .border_1()
            .border_color(c(0x5a5a5a))
            .text_size(px(13.))
            .font_weight(FontWeight::BOLD)
            .cursor_pointer()
            .hover(|s| s.border_color(c(TEXT)).bg(c(HOVER)))
            .child(label.into())
    }

    /// A rounded card holding one Settings section.
    fn settings_card() -> gpui::Div {
        div().max_w(px(760.)).p(px(20.)).rounded(px(10.)).bg(c(PANEL)).flex().flex_col().gap(px(14.))
    }

    /// Text field frame (input plus optional buttons on the right).
    fn settings_field(input: Entity<TextInput>, error: bool) -> gpui::Div {
        div()
            .h(px(40.))
            .pl(px(12.))
            .pr(px(4.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(px(6.))
            .bg(c(ELEV))
            .border_1()
            .border_color(c(if error { 0xe5534b } else { 0x3a3a3a }))
            .child(div().flex().flex_1().min_w_0().overflow_hidden().child(input))
    }

    /// Checks the Settings fields, then saves them and restarts the player.
    fn save_soloist(&mut self, cx: &mut Context<Self>) {
        use crate::i18n::tr;
        let path = self.solo_path.read(cx).content.trim().trim_matches('"').trim().to_string();
        let key = self.solo_key.read(cx).content.trim().to_string();
        self.path_error = None;
        self.key_error = None;
        self.save_result = None;
        if path.is_empty() {
            if crate::soloist::Soloist::find_exe(None).is_none() {
                self.path_error = Some(tr("Nie znaleziono Soloist – wskaż plik programu").into());
            }
        } else if !std::path::Path::new(&path).is_file() {
            self.path_error = Some(tr("Ten plik nie istnieje – sprawdź ścieżkę").into());
        }
        let editing_key = !self.engine.key_set || self.key_editing;
        if editing_key && key.is_empty() {
            self.key_error = Some(tr("Klucz API nie może być pusty").into());
        }
        if self.path_error.is_some() || self.key_error.is_some() {
            cx.notify();
            return;
        }
        self.solo_path.update(cx, |i, cx| i.set_text(&path, cx));
        self.send(Cmd::ConfigureSoloist { path, key: if editing_key { key } else { String::new() } });
        self.solo_key.update(cx, |i, cx| {
            i.set_text("", cx);
            i.set_masked(true, cx);
        });
        self.key_editing = false;
        self.save_pending = true;
        cx.notify();
    }

    fn render_settings(&mut self, cx: &mut Context<Self>) -> AnyElement {
        use crate::i18n::tr;
        let info = self.engine.clone();

        // ---- status badge
        let (badge, fg, bg) = match info.state {
            EngineState::Ready => (tr("Gotowy"), 0x1ed760, 0x123b22),
            EngineState::Starting => (tr("Uruchamianie…"), 0xd0d0d0, 0x2f2f2f),
            EngineState::Stopped => (tr("Zatrzymany"), 0xd0d0d0, 0x2f2f2f),
            EngineState::NotPaired => (tr("Nie sparowany"), 0xffc861, 0x3b2a12),
            EngineState::MissingFile => (tr("Brak pliku"), 0xff7b72, 0x3d1614),
            EngineState::MissingKey => (tr("Brak klucza"), 0xff7b72, 0x3d1614),
            EngineState::Error => (tr("Błąd"), 0xff7b72, 0x3d1614),
        };
        let status_row = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(div().text_color(c(SUB)).child(tr("Stan odtwarzacza:")))
            .child(
                div()
                    .px(px(10.))
                    .py(px(3.))
                    .rounded_full()
                    .bg(c(bg))
                    .text_color(c(fg))
                    .text_size(px(13.))
                    .font_weight(FontWeight::BOLD)
                    .child(badge),
            );
        let show_detail = !matches!(info.state, EngineState::Ready | EngineState::Starting) && !info.status.is_empty();

        // ---- path field
        let path_text = self.solo_path.read(cx).content.trim().trim_matches('"').to_string();
        let live_path_error: Option<Str> = if !path_text.is_empty() && !std::path::Path::new(&path_text).is_file() {
            Some(tr("Ten plik nie istnieje – sprawdź ścieżkę").into())
        } else {
            None
        };
        let path_error = live_path_error.or_else(|| self.path_error.clone().filter(|_| path_text.is_empty()));
        let path_block = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(div().text_size(px(13.)).text_color(c(SUB)).child(tr("Ścieżka do programu Soloist")))
            .child(Self::settings_field(self.solo_path.clone(), path_error.is_some()))
            .children(path_error.map(|e| div().text_size(px(13.)).text_color(c(0xff7b72)).child(e.to_string())))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(Self::settings_btn("pick-soloist", tr("Wybierz plik…")).on_click(cx.listener(|_, _, _, cx| {
                        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                            files: true,
                            directories: false,
                            multiple: false,
                            prompt: Some(crate::i18n::tr("Wybierz").into()),
                        });
                        cx.spawn(async move |this, cx| {
                            if let Ok(Ok(Some(paths))) = rx.await {
                                if let Some(p) = paths.into_iter().next() {
                                    let _ = this.update(cx, |this, cx| {
                                        let p = p.display().to_string();
                                        this.solo_path.update(cx, |i, cx| i.set_text(&p, cx));
                                        this.path_error = None;
                                        cx.notify();
                                    });
                                }
                            }
                        })
                        .detach();
                    })))
                    .child(Self::settings_btn("detect-soloist", tr("Wykryj automatycznie")).on_click(cx.listener(|this, _, _, cx| {
                        match crate::soloist::Soloist::find_exe(None) {
                            Some(p) => {
                                let p = p.display().to_string();
                                this.solo_path.update(cx, |i, cx| i.set_text(&p, cx));
                                this.path_error = None;
                            }
                            None => {
                                this.solo_path.update(cx, |i, cx| i.set_text("", cx));
                                this.path_error = Some(crate::i18n::tr("Nie znaleziono Soloist – wskaż plik programu").into());
                            }
                        }
                        cx.notify();
                    }))),
            );

        // ---- API key
        let key_block = if info.key_set && !self.key_editing {
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(div().text_size(px(13.)).text_color(c(SUB)).child(tr("Klucz API Soloist")))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(div().text_color(c(0x1ed760)).font_weight(FontWeight::BOLD).child(tr("Klucz zapisany ✓")))
                        .child(Self::settings_btn("change-key", tr("Zmień")).on_click(cx.listener(|this, _, window, cx| {
                            this.key_editing = true;
                            this.key_error = None;
                            let fh = this.solo_key.read(cx).focus_handle(cx);
                            window.focus(&fh);
                            cx.notify();
                        }))),
                )
        } else {
            let masked = self.solo_key.read(cx).is_masked();
            let key_empty = self.solo_key.read(cx).content.trim().is_empty();
            let key_error = self.key_error.clone().filter(|_| key_empty);
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(div().text_size(px(13.)).text_color(c(SUB)).child(tr("Klucz API Soloist")))
                .child(
                    Self::settings_field(self.solo_key.clone(), key_error.is_some())
                        .child(
                            div()
                                .id("toggle-key")
                                .flex_shrink_0()
                                .px(px(10.))
                                .py(px(4.))
                                .rounded(px(4.))
                                .text_size(px(12.))
                                .text_color(c(SUB))
                                .cursor_pointer()
                                .hover(|s| s.text_color(c(TEXT)).bg(c(HOVER)))
                                .child(if masked { tr("Pokaż") } else { tr("Ukryj") })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.solo_key.update(cx, |i, cx| {
                                        let m = i.is_masked();
                                        i.set_masked(!m, cx);
                                    });
                                })),
                        )
                        .child(
                            div()
                                .id("paste-key")
                                .flex_shrink_0()
                                .px(px(10.))
                                .py(px(4.))
                                .rounded(px(4.))
                                .text_size(px(12.))
                                .text_color(c(SUB))
                                .cursor_pointer()
                                .hover(|s| s.text_color(c(TEXT)).bg(c(HOVER)))
                                .child(tr("Wklej"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(t) = cx.read_from_clipboard().and_then(|i| i.text()) {
                                        let t = t.trim().to_string();
                                        this.solo_key.update(cx, |i, cx| i.set_text(&t, cx));
                                        this.key_error = None;
                                    }
                                    let fh = this.solo_key.read(cx).focus_handle(cx);
                                    window.focus(&fh);
                                    cx.notify();
                                })),
                        ),
                )
                .children(key_error.map(|e| div().text_size(px(13.)).text_color(c(0xff7b72)).child(e.to_string())))
                .when(info.key_set, |d| {
                    d.child(div().flex().child(Self::settings_btn("cancel-key", tr("Anuluj")).on_click(cx.listener(|this, _, _, cx| {
                        this.key_editing = false;
                        this.key_error = None;
                        this.solo_key.update(cx, |i, cx| i.set_text("", cx));
                        cx.notify();
                    }))))
                })
        };

        // ---- save button + persistent result
        let save_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(10.))
            .child(
                div()
                    .id("save-soloist")
                    .px(px(20.))
                    .py(px(10.))
                    .rounded_full()
                    .bg(c(ACCENT))
                    .text_color(c(BG))
                    .font_weight(FontWeight::BOLD)
                    .cursor_pointer()
                    .hover(|s| s.bg(c(0xff8a52)))
                    .child(tr("Zapisz i uruchom ponownie odtwarzacz"))
                    .on_click(cx.listener(|this, _, _, cx| this.save_soloist(cx))),
            )
            .child(Self::settings_btn("soloist-site", tr("Otwórz stronę Soloist")).on_click(cx.listener(|_, _, _, cx| {
                cx.open_url("https://developer.spotify.com/documentation/soloist");
            })));
        let result: Option<gpui::Div> = if self.save_pending && self.save_result.is_none() {
            Some(div().text_color(c(SUB)).child(tr("Uruchamianie odtwarzacza…")))
        } else {
            self.save_result.clone().map(|(ok, msg)| {
                div()
                    .px(px(14.))
                    .py(px(10.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(c(if ok { 0x1ed760 } else { 0xe5534b }))
                    .bg(c(if ok { 0x10291a } else { 0x2d1211 }))
                    .text_color(c(if ok { 0x9ff0bb } else { 0xffb3ad }))
                    .text_size(px(13.))
                    .child(format!("{} {}", if ok { "✓" } else { "✕" }, msg))
            })
        };

        // ---- pairing steps
        let steps = [
            tr("Pobierz Soloist dla swojego systemu i wygeneruj klucz API (przycisk „Otwórz stronę Soloist”)."),
            tr("Wskaż plik programu, wklej klucz i kliknij „Zapisz i uruchom ponownie odtwarzacz”."),
            tr("Otwórz Spotify na telefonie lub komputerze w tej samej sieci."),
            tr("Kliknij ikonę urządzeń i wybierz „Rustify”. Stan zmieni się na „Gotowy”."),
            tr("Parowanie robisz tylko raz – sesja zostanie zapamiętana."),
        ];
        let steps_block = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(div().font_weight(FontWeight::BOLD).child(tr("Jak sparować Rustify ze Spotify")))
            .children(steps.iter().enumerate().map(|(i, t)| {
                div()
                    .flex()
                    .gap(px(10.))
                    .text_size(px(13.))
                    .text_color(c(SUB))
                    .child(div().flex_shrink_0().w(px(18.)).text_color(c(ACCENT)).font_weight(FontWeight::BOLD).child(format!("{}.", i + 1)))
                    .child(div().flex_1().child(*t))
            }));

        // ---- cache size
        let cache = div().flex().flex_wrap().gap(px(8.)).children(crate::backend::CACHE_SIZES.iter().map(|&mb| {
            let on = mb == info.cache_mb;
            let label = if mb >= 1024 { format!("{} GB", mb / 1024) } else { format!("{mb} MB") };
            div()
                .id(SharedString::from(format!("cache-{mb}")))
                .px(px(16.))
                .py(px(8.))
                .rounded_full()
                .cursor_pointer()
                .bg(c(if on { TEXT } else { 0x2a2a2a }))
                .text_color(c(if on { BG } else { TEXT }))
                .hover(move |s| if on { s } else { s.bg(c(0x3a3a3a)) })
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.engine.cache_mb = mb;
                    this.send(Cmd::SetSoloistCache(mb));
                    cx.notify();
                }))
        }));

        // ---- info
        let data_dir = dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("rustify");
        let data_dir_text = data_dir.display().to_string();
        let info_row = |label: &'static str, value: gpui::AnyElement| {
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .child(div().w(px(150.)).flex_shrink_0().text_color(c(SUB)).child(label))
                .child(value)
        };

        self.scroll_page("settings")
            .child(div().text_size(px(32.)).font_weight(FontWeight::BOLD).mt(px(8.)).child(tr("Ustawienia")))
            // ---------------------------------------------------------------- account
            .child(Self::section_title(tr("Konto")))
            .child(
                Self::settings_card().child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(div().text_size(px(13.)).text_color(c(SUB)).child(tr("Zalogowano jako")))
                                .child(div().font_weight(FontWeight::BOLD).child(if self.user.is_empty() { "—".to_string() } else { self.user.to_string() })),
                        )
                        .child(Self::settings_btn("logout-settings", tr("Wyloguj")).on_click(cx.listener(|this, _, _, _| this.send(Cmd::Logout)))),
                ),
            )
            // ---------------------------------------------------------------- playback
            .child(Self::section_title(tr("Odtwarzanie (Soloist)")))
            .child(
                Self::settings_card()
                    .child(div().text_color(c(SUB)).text_size(px(13.)).child(tr(
                        "Soloist to oficjalny odtwarzacz Spotify bez interfejsu. Rustify uruchamia go w tle i nim steruje.",
                    )))
                    .child(status_row)
                    .when(show_detail, |d| d.child(div().text_size(px(13.)).text_color(c(fg)).child(info.status.to_string())))
                    .child(path_block)
                    .child(key_block)
                    .child(save_row)
                    .children(result)
                    .child(div().h(px(1.)).bg(c(0x2a2a2a)))
                    .child(steps_block),
            )
            // ---------------------------------------------------------------- cache
            .child(Self::section_title(tr("Pamięć podręczna")))
            .child(
                Self::settings_card()
                    .child(div().text_color(c(SUB)).text_size(px(13.)).child(tr(
                        "Ile miejsca na dysku Soloist może zająć na zapisane utwory. Zmiana działa po ponownym uruchomieniu odtwarzacza.",
                    )))
                    .child(cache),
            )
            // ---------------------------------------------------------------- language
            .child(Self::section_title(tr("Język")))
            .child({
                let current = crate::i18n::current();
                Self::settings_card().child(div().flex().flex_wrap().gap(px(8.)).children(crate::i18n::Lang::ALL.iter().map(|&lang| {
                    let on = lang == current;
                    div()
                        .id(SharedString::from(format!("lang-{}", lang.code())))
                        .px(px(16.))
                        .py(px(8.))
                        .rounded_full()
                        .cursor_pointer()
                        .bg(c(if on { TEXT } else { 0x2a2a2a }))
                        .text_color(c(if on { BG } else { TEXT }))
                        .hover(move |s| if on { s } else { s.bg(c(0x3a3a3a)) })
                        .child(lang.native_name())
                        .on_click(cx.listener(move |this, _, _, cx| this.set_language(lang, cx)))
                })))
            })
            // ---------------------------------------------------------------- about
            .child(Self::section_title(tr("Informacje")))
            .child(
                Self::settings_card()
                    .child(info_row(tr("Wersja"), div().child(format!("Rustify {}", env!("CARGO_PKG_VERSION"))).into_any_element()))
                    .child(info_row(
                        "GitHub",
                        div()
                            .id("github-link")
                            .text_color(c(ACCENT))
                            .cursor_pointer()
                            .hover(|s| s.underline())
                            .child("github.com/ItsSKYT/rustify")
                            .on_click(cx.listener(|_, _, _, cx| cx.open_url("https://github.com/ItsSKYT/rustify")))
                            .into_any_element(),
                    ))
                    .child(info_row(tr("Licencja"), div().child("GPL-3.0").into_any_element()))
                    .child(info_row(
                        tr("Folder danych"),
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(10.))
                            .child(div().flex_1().min_w_0().truncate().text_size(px(13.)).child(data_dir_text))
                            .child(Self::settings_btn("open-data-dir", tr("Otwórz folder")).on_click(cx.listener(move |_, _, _, cx| {
                                cx.open_with_system(&data_dir);
                            })))
                            .into_any_element(),
                    )),
            )
            .child(div().h(px(24.)))
            .into_any_element()
    }

    fn render_player(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = self.playback.clone();
        let pos = self.position_ms();
        let dur = p.track.as_ref().map(|t| t.duration_ms).unwrap_or(0);
        let frac = if dur > 0 { pos as f32 / dur as f32 } else { 0. };
        let vol_frac = p.volume as f32 / u16::MAX as f32;

        // ---- left: now playing
        let left = match &p.track {
            Some(t) => {
                let cover = div()
                    .child(self.cover(&t.image, 56., false, Icon::music))
                    .with_animation(
                        SharedString::from(format!("np-cover-{}", t.id)),
                        Animation::new(Duration::from_millis(350)).with_easing(ease_in_out),
                        |d, t| d.opacity(0.2 + 0.8 * t),
                    );
                let album = t.album_id.clone().map(Route::Album);
                let artist = t.artist_id.clone().map(Route::Artist);
                let saved = self.saved.get(&t.id).copied().unwrap_or(false);
                let id = t.id.clone();
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .min_w_0()
                    .child(cover)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(
                                div()
                                    .id("np-title")
                                    .truncate()
                                    .text_size(px(14.))
                                    .cursor_pointer()
                                    .hover(|s| s.underline())
                                    .child(t.name.to_string())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(r) = album.clone() {
                                            this.navigate(r, cx);
                                        }
                                    })),
                            )
                            .child(
                                div()
                                    .id("np-artist")
                                    .truncate()
                                    .text_size(px(12.))
                                    .text_color(c(SUB))
                                    .cursor_pointer()
                                    .hover(|s| s.underline().text_color(c(TEXT)))
                                    .child(t.artists.to_string())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(r) = artist.clone() {
                                            this.navigate(r, cx);
                                        }
                                    })),
                            ),
                    )
                    .child(div().child(self.icon_btn(
                        "np-like",
                        if saved { Icon::heart } else { Icon::heart_outline },
                        18.,
                        if saved { ACCENT } else { SUB },
                        cx,
                        move |this, _| {
                            this.saved.insert(id.clone(), !saved);
                            this.send(Cmd::SetSaved(id.clone(), !saved));
                        },
                    )).with_animation(
                        SharedString::from(format!("np-like-{}-{saved}", t.id)),
                        Animation::new(Duration::from_millis(300)).with_easing(ease_out_quint()),
                        |d, t| d.opacity(0.35 + 0.65 * t),
                    ))
                    .into_any_element()
            }
            None => div().into_any_element(),
        };

        // ---- center: controls + progress
        let seek_bounds = self.seek_bounds.clone();
        let center = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(6.))
            .w(px(560.))
            .flex_shrink()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(18.))
                    .child(self.icon_btn(
                        "shuffle",
                        if p.shuffle_mode == 2 { Icon::smart_shuffle } else { Icon::shuffle },
                        20.,
                        if p.shuffle_mode > 0 { ACCENT } else { SUB },
                        cx,
                        |this, _| {
                            this.playback.shuffle_mode = (this.playback.shuffle_mode + 1) % 3;
                            this.playback.shuffle = this.playback.shuffle_mode > 0;
                            this.send(Cmd::ToggleShuffle)
                        },
                    ))
                    .child(self.icon_btn("prev", Icon::prev, 22., SUB, cx, |this, _| this.send(Cmd::Prev)))
                    .child(
                        div()
                            .id("playpause")
                            .size(px(36.))
                            .rounded_full()
                            .bg(c(TEXT))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(c(0xdddddd)))
                            .child(
                                svg()
                                    .path(if p.playing { Icon::pause.path() } else { Icon::play.path() })
                                    .size(px(20.))
                                    .text_color(c(BG)),
                            )
                            .on_click(cx.listener(|this, _, _, _| this.send(Cmd::TogglePlay))),
                    )
                    .child(self.icon_btn("next", Icon::next, 22., SUB, cx, |this, _| this.send(Cmd::Next)))
                    .child(self.icon_btn(
                        "repeat",
                        if p.repeat == Repeat::One { Icon::repeat_one } else { Icon::repeat },
                        20.,
                        if p.repeat == Repeat::Off { SUB } else { ACCENT },
                        cx,
                        |this, _| {
                            this.playback.repeat = this.playback.repeat.cycle();
                            this.send(Cmd::CycleRepeat)
                        },
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .w_full()
                    .text_size(px(11.))
                    .text_color(c(SUB))
                    .child(div().w(px(40.)).text_right().child(fmt_duration(pos)))
                    .child(
                        div()
                            .id("seek")
                            .flex_1()
                            .h(px(14.))
                            .flex()
                            .items_center()
                            .relative()
                            .cursor_pointer()
                            .group("seek")
                            .child(
                                div()
                                    .w_full()
                                    .h(px(4.))
                                    .rounded_full()
                                    .bg(c(0x4d4d4d))
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(frac))
                                            .rounded_full()
                                            .bg(c(TEXT))
                                            .group_hover("seek", |s| s.bg(c(ACCENT))),
                                    ),
                            )
                            .child(
                                canvas(move |b, _, _| seek_bounds.set(Some(b)), |_, _, _, _| {})
                                    .absolute()
                                    .size_full(),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                    if let (Some(b), Some(t)) = (this.seek_bounds.get(), &this.playback.track) {
                                        let f = frac_in(b, e.position.x);
                                        let ms = (f * t.duration_ms as f32) as u32;
                                        this.playback.position_ms = ms;
                                        this.pb_at = Instant::now();
                                        this.send(Cmd::Seek(ms));
                                        cx.notify();
                                    }
                                }),
                            ),
                    )
                    .child(div().w(px(40.)).child(fmt_duration(dur))),
            );

        // ---- right: queue + volume
        let vol_bounds = self.vol_bounds.clone();
        let right = div()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(8.))
            .child(self.icon_btn(
                "toggle-np",
                Icon::nowplaying,
                20.,
                if self.show_now_playing { ACCENT } else { SUB },
                cx,
                |this, _| {
                    this.show_now_playing = !this.show_now_playing;
                    if this.show_now_playing {
                        this.show_queue = false;
                        this.show_friends = false;
                        this.show_devices = false;
                    }
                },
            ))
            .child(self.icon_btn(
                "toggle-lyrics",
                Icon::mic,
                20.,
                if self.route == Route::Lyrics { ACCENT } else { SUB },
                cx,
                |this, cx| {
                    if this.route == Route::Lyrics {
                        this.go_back(cx);
                    } else {
                        this.navigate(Route::Lyrics, cx);
                    }
                },
            ))
            .child(self.icon_btn(
                "toggle-devices",
                Icon::devices,
                20.,
                if self.show_devices || p.elsewhere { ACCENT } else { SUB },
                cx,
                |this, _| {
                    this.show_devices = !this.show_devices;
                    if this.show_devices {
                        this.show_queue = false;
                        this.show_now_playing = false;
                        this.show_friends = false;
                        this.send(Cmd::LoadDevices);
                    }
                },
            ))
            .child(self.icon_btn("toggle-queue", Icon::queue, 20., if self.show_queue { ACCENT } else { SUB }, cx, |this, _| {
                this.show_queue = !this.show_queue;
                if this.show_queue {
                    this.show_now_playing = false;
                    this.show_friends = false;
                        this.show_devices = false;
                }
            }))
            .child(self.icon_btn(
                "mute",
                if p.volume == 0 { Icon::mute } else { Icon::volume },
                20.,
                SUB,
                cx,
                |this, cx| {
                    if let Some(v) = this.muted_from.take() {
                        this.set_volume(v, cx);
                    } else {
                        let v = this.playback.volume;
                        this.set_volume(0, cx);
                        this.muted_from = Some(v);
                    }
                },
            ))
            .child(
                div()
                    .id("volume")
                    .w(px(110.))
                    .h(px(14.))
                    .flex()
                    .items_center()
                    .relative()
                    .cursor_pointer()
                    .group("vol")
                    .child(
                        div().w_full().h(px(4.)).rounded_full().bg(c(0x4d4d4d)).child(
                            div()
                                .h_full()
                                .w(relative(vol_frac))
                                .rounded_full()
                                .bg(c(TEXT))
                                .group_hover("vol", |s| s.bg(c(ACCENT))),
                        ),
                    )
                    .child(canvas(move |b, _, _| vol_bounds.set(Some(b)), |_, _, _, _| {}).absolute().size_full())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, e: &MouseDownEvent, _, cx| {
                            if let Some(b) = this.vol_bounds.get() {
                                let v = (frac_in(b, e.position.x) * u16::MAX as f32) as u16;
                                this.set_volume(v, cx);
                            }
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                        if e.pressed_button == Some(MouseButton::Left) {
                            if let Some(b) = this.vol_bounds.get() {
                                let v = (frac_in(b, e.position.x) * u16::MAX as f32) as u16;
                                this.set_volume(v, cx);
                            }
                        }
                    })),
            );

        div()
            .h(px(80.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .px(px(16.))
            .gap(px(16.))
            .bg(c(BG))
            .child(div().w(px(320.)).flex_shrink_0().child(left))
            .child(center)
            .child(div().w(px(320.)).flex_shrink_0().child(right))
            .into_any_element()
    }
}

impl Render for Rustify {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.frame = self.frame.wrapping_add(1);
        {
            let (b, maximized) = match window.window_bounds() {
                WindowBounds::Windowed(b) => (b, false),
                WindowBounds::Maximized(b) | WindowBounds::Fullscreen(b) => (b, true),
            };
            let rect = [f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height)];
            self.win_seen = Some((rect, maximized));
        }
        // Content width = window − outer padding − sidebar − gaps − (queue panel) − page padding.
        let vw = f32::from(window.viewport_size().width);
        let queue_w = if self.show_queue || self.show_now_playing || self.show_friends || self.show_devices { 328. } else { 0. };
        self.content_w = (vw - 16. - 300. - 8. - queue_w - 48.).max(320.);
        let root = div()
            .size_full()
            .key_context("Rustify")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &TogglePlay, _, _| this.send(Cmd::TogglePlay)))
            .on_action(cx.listener(|this, _: &NextTrack, _, _| this.send(Cmd::Next)))
            .on_action(cx.listener(|this, _: &PrevTrack, _, _| this.send(Cmd::Prev)))
            .on_action(cx.listener(|this, _: &VolUp, _, cx| {
                let v = this.playback.volume.saturating_add(u16::MAX / 20);
                this.set_volume(v, cx)
            }))
            .on_action(cx.listener(|this, _: &VolDown, _, cx| {
                let v = this.playback.volume.saturating_sub(u16::MAX / 20);
                this.set_volume(v, cx)
            }))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                window.focus(&this.search.focus_handle(cx));
                this.navigate(Route::Search, cx);
            }))
            .on_action(cx.listener(|this, _: &GoBack, _, cx| this.go_back(cx)))
            .on_action(cx.listener(|_, _: &Quit, _, cx| cx.quit()))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                // Clicking outside the search box returns keyboard shortcuts to the app.
                window.focus(&this.focus);
                if this.ctx_menu.take().is_some() {
                    cx.notify();
                }
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(|this, _, _, cx| {
                if this.ctx_menu.take().is_some() {
                    cx.notify();
                }
            }))
            .bg(c(BG))
            .text_color(c(TEXT))
            .text_size(px(14.))
            .font_family("Segoe UI");

        if self.auth != AuthStatus::LoggedIn {
            return root.child(self.render_login(cx));
        }

        let content = match self.route.clone() {
            Route::Home => self.render_home(cx),
            Route::Search => self.render_search(cx),
            Route::Library => self.render_library(cx),
            Route::Liked | Route::Playlist(_) | Route::Album(_) | Route::Show(_) => self.render_tracklist(cx),
            Route::Artist(_) => self.render_artist(cx),
            Route::Queue => self.render_queue(cx),
            Route::Settings => self.render_settings(cx),
            Route::Dj => self.render_dj(cx),
            Route::Lyrics => self.render_lyrics(cx),
        };
        let sidebar = self.render_sidebar(cx);
        let topbar = self.render_topbar(cx);
        let panel = |kind: &'static str, el: AnyElement| {
            div()
                .flex()
                .relative()
                .child(el)
                .with_animation(
                    kind,
                    Animation::new(Duration::from_millis(240)).with_easing(ease_out_quint()),
                    |d, t| d.opacity(t).left(px((1. - t) * 40.)),
                )
                .into_any_element()
        };
        let queue = if self.show_queue {
            Some(panel("panel-queue", self.render_queue(cx)))
        } else if self.show_now_playing {
            Some(panel("panel-np", self.render_now_playing(cx)))
        } else if self.show_friends {
            Some(panel("panel-friends", self.render_friends(cx)))
        } else if self.show_devices {
            Some(panel("panel-devices", self.render_devices(cx)))
        } else {
            None
        };
        let player = self.render_player(cx);
        let toast = self.error.as_ref().map(|(e, at)| {
            let key = SharedString::from(format!("toast-{e}-{:?}", at));
            div()
                .absolute()
                .bottom(px(96.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .px(px(16.))
                        .py(px(10.))
                        .rounded(px(8.))
                        .bg(c(0x3b82f6))
                        .text_color(c(TEXT))
                        .max_w(px(700.))
                        .shadow_lg()
                        .child(e.clone()),
                )
                .with_animation(
                    key,
                    Animation::new(Duration::from_millis(220)).with_easing(ease_out_quint()),
                    |d, t| d.opacity(t).bottom(px(80. + 16. * t)),
                )
        });

        root.relative()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .gap(px(8.))
                    .p(px(8.))
                    .child(sidebar)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .bg(c(PANEL))
                            .rounded(px(8.))
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .child(topbar)
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .relative()
                                    .child(content)
                                    .with_animation(
                                        SharedString::from(format!("page-{:?}", self.route)),
                                        Animation::new(Duration::from_millis(260)).with_easing(ease_out_quint()),
                                        |d, t| d.opacity(t).top(px((1. - t) * 14.)),
                                    ),
                            ),
                    )
                    .children(queue),
            )
            .when(self.playback.elsewhere, |d| {
                let what = self.playback.track.as_ref().map(|t| format!(" – {} • {}", t.name, t.artists)).unwrap_or_default();
                d.child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .px(px(16.))
                        .py(px(6.))
                        .bg(c(0x14324a))
                        .text_color(c(0xbfe3ff))
                        .text_size(px(13.))
                        .child(svg().path(Icon::devices.path()).size(px(18.)).text_color(c(0xbfe3ff)))
                        .child(div().flex_1().truncate().child(format!("{}{}", crate::i18n::tr("Słuchasz na innym urządzeniu"), what)))
                        .child(
                            div()
                                .id("take-over")
                                .px(px(12.))
                                .py(px(4.))
                                .rounded_full()
                                .bg(c(TEXT))
                                .text_color(c(BG))
                                .font_weight(FontWeight::BOLD)
                                .cursor_pointer()
                                .child(crate::i18n::tr("Słuchaj tutaj"))
                                .on_click(cx.listener(|this, _, _, _| this.send(Cmd::TakeOver))),
                        ),
                )
            })
            .when(self.engine.state == EngineState::NotPaired, |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .px(px(16.))
                        .py(px(8.))
                        .bg(c(0x3b2a12))
                        .text_color(c(0xffd28a))
                        .text_size(px(13.))
                        .child(self.engine.status.to_string()),
                )
            })
            .child(player)
            .children(toast)
            .children(self.render_ctx_menu(cx))
    }
}

impl Rustify {
    fn menu_item(
        id: &'static str,
        label: impl Into<SharedString>,
        cx: &mut Context<Self>,
        f: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        div()
            .id(id)
            .px(px(12.))
            .py(px(9.))
            .rounded(px(3.))
            .text_size(px(14.))
            .cursor_pointer()
            .hover(|s| s.bg(c(0x3e3e3e)))
            .child(label.into())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.ctx_menu = None;
                f(this, cx);
                cx.notify();
            }))
            .into_any_element()
    }

    /// Playlists the user owns (can add tracks to), from the library.
    fn own_playlists(&self) -> Vec<Card> {
        let me = self.user.to_string();
        match self.pages.get(&Route::Library) {
            Some(PageData::Library(l)) => l
                .playlists
                .iter()
                .filter(|c| c.subtitle.ends_with(&me))
                .cloned()
                .collect(),
            _ => Vec::new(),
        }
    }

    fn is_own_playlist(&self, id: &Str) -> bool {
        self.own_playlists().iter().any(|c| &c.id == id)
    }

    fn render_ctx_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (pos, t) = self.ctx_menu.clone()?;
        let saved = self.saved.get(&t.id).copied().unwrap_or(false);
        let mut items: Vec<AnyElement> = Vec::new();
        if self.ctx_sub {
            let tn = t.clone();
            items.push(Self::menu_item("m-new-pl", crate::i18n::tr("+ Nowa playlista"), cx, move |this, _| {
                let n = this.own_playlists().len() + 1;
                this.send(Cmd::CreatePlaylist(crate::i18n::trf("Moja playlista nr {}", &[&n]), Some(tn.clone())));
                this.ctx_sub = false;
            }));
            items.push(div().h(px(1.)).my(px(4.)).bg(c(0x3e3e3e)).into_any_element());
            let lists: Vec<AnyElement> = self
                .own_playlists()
                .into_iter()
                .enumerate()
                .map(|(i, pl)| {
                    let tt = t.clone();
                    let pid = pl.id.clone();
                    div()
                        .id(("m-pl", i))
                        .px(px(12.))
                        .py(px(9.))
                        .rounded(px(3.))
                        .truncate()
                        .cursor_pointer()
                        .hover(|s| s.bg(c(0x3e3e3e)))
                        .child(pl.title.to_string())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.ctx_menu = None;
                            this.ctx_sub = false;
                            this.in_playlist.insert(tt.id.clone());
                            this.send(Cmd::AddToPlaylist(pid.clone(), tt.clone()));
                            cx.notify();
                        }))
                        .into_any_element()
                })
                .collect();
            items.push(div().id("m-pl-list").max_h(px(320.)).overflow_y_scroll().children(lists).into_any_element());
            return Some(Self::menu_frame(pos, items));
        }
        items.push(
            div()
                .id("m-add-pl")
                .px(px(12.))
                .py(px(9.))
                .rounded(px(3.))
                .flex()
                .justify_between()
                .cursor_pointer()
                .hover(|s| s.bg(c(0x3e3e3e)))
                .child(crate::i18n::tr("Dodaj do playlisty"))
                .child("›")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ctx_sub = true;
                    cx.notify();
                }))
                .into_any_element(),
        );
        let tq = t.clone();
        items.push(Self::menu_item("m-queue", crate::i18n::tr("Dodaj do kolejki"), cx, move |this, _| {
            this.send(Cmd::Enqueue(tq.clone()));
            this.error = Some((crate::i18n::tr("Dodano do kolejki").into(), Instant::now()));
        }));
        let tp = t.clone();
        items.push(Self::menu_item("m-play-next", crate::i18n::tr("Odtwórz teraz"), cx, move |this, _| {
            this.send(Cmd::PlayTracks { tracks: Arc::new(vec![tp.clone()]), index: 0, context: None });
        }));
        let id = t.id.clone();
        items.push(Self::menu_item(
            "m-like",
            if saved { crate::i18n::tr("Usuń z Polubionych utworów") } else { crate::i18n::tr("Zapisz w Polubionych utworach") },
            cx,
            move |this, _| {
                this.saved.insert(id.clone(), !saved);
                this.send(Cmd::SetSaved(id.clone(), !saved));
            },
        ));
        items.push(div().h(px(1.)).my(px(4.)).bg(c(0x3e3e3e)).into_any_element());
        if let Some(a) = t.artist_id.clone() {
            items.push(Self::menu_item("m-artist", crate::i18n::tr("Przejdź do wykonawcy"), cx, move |this, cx| {
                this.navigate(Route::Artist(a.clone()), cx)
            }));
        }
        if let Some(a) = t.album_id.clone() {
            items.push(Self::menu_item("m-album", crate::i18n::tr("Przejdź do albumu"), cx, move |this, cx| {
                this.navigate(Route::Album(a.clone()), cx)
            }));
        }
        items.push(div().h(px(1.)).my(px(4.)).bg(c(0x3e3e3e)).into_any_element());
        let link = format!("https://open.spotify.com/track/{}", t.id);
        if t.uri.starts_with("spotify:track:") {
            let tr = t.clone();
            items.push(Self::menu_item("m-radio", crate::i18n::tr("Przejdź do radia utworu"), cx, move |this, _| {
                this.send(Cmd::PlayRadio(tr.clone()));
                this.error = Some((crate::i18n::tr("Uruchamiam radio…").into(), Instant::now()));
            }));
        }
        if let Route::Playlist(pid) = self.route.clone() {
            if self.is_own_playlist(&pid) {
                let tr = t.clone();
                items.push(Self::menu_item("m-remove", crate::i18n::tr("Usuń z tej playlisty"), cx, move |this, _| {
                    this.send(Cmd::RemoveFromPlaylist(pid.clone(), tr.clone()));
                }));
            }
        }
        items.push(Self::menu_item("m-copy", crate::i18n::tr("Kopiuj link do utworu"), cx, move |this, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(link.clone()));
            this.error = Some((crate::i18n::tr("Skopiowano link").into(), Instant::now()));
        }));

        Some(Self::menu_frame(pos, items))
    }

    fn menu_frame(pos: gpui::Point<Pixels>, items: Vec<AnyElement>) -> AnyElement {
        {
            gpui::deferred(
                gpui::anchored().position(pos).snap_to_window().child(
                    div()
                        .id("ctx-menu")
                        .w(px(260.))
                        .p(px(4.))
                        .rounded(px(4.))
                        .bg(c(0x282828))
                        .shadow_lg()
                        .text_color(c(TEXT))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                        .children(items)
                        .with_animation(
                            SharedString::from(format!("menu-{:?}", pos)),
                            Animation::new(Duration::from_millis(140)).with_easing(ease_in_out),
                            |d, t| d.opacity(t),
                        ),
                ),
            )
            .with_priority(1)
            .into_any_element()
        }
    }
}

// ---------------------------------------------------------------- helpers

fn card_route(card: &Card) -> Route {
    match card.kind {
        CardKind::Playlist if &*card.id == DJ_PLAYLIST_ID => Route::Dj,
        CardKind::Playlist => Route::Playlist(card.id.clone()),
        CardKind::Album => Route::Album(card.id.clone()),
        CardKind::Artist => Route::Artist(card.id.clone()),
        CardKind::Show => Route::Show(card.id.clone()),
    }
}

fn frac_in(b: Bounds<Pixels>, x: Pixels) -> f32 {
    let w = f32::from(b.size.width);
    if w <= 0. {
        return 0.;
    }
    (f32::from(x - b.origin.x) / w).clamp(0., 1.)
}

fn fmt_thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(' ');
        }
        out.push(ch);
    }
    out
}

fn local_hour() -> u32 {
    // Good enough for a greeting: UTC+1 (CET) without pulling in a timezone crate.
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    (((secs / 3600) + 1) % 24) as u32
}
