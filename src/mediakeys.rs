//! System media controls.
//! * Windows: global media keys (Play/Pause, Next, Previous, Stop) via RegisterHotKey.
//! * Linux: MPRIS over D-Bus (media keys, desktop player widgets, `playerctl`), including
//!   the current track's title, artist and cover.
//! * macOS: not wired up yet (no-op).

use tokio::sync::mpsc::UnboundedSender;

use crate::backend::Cmd;
use crate::model::Track;

/// Now-playing info pushed to the OS (only used where the platform shows it).
#[derive(Clone, PartialEq, Default)]
pub struct NowPlaying {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub cover: Option<String>,
    pub duration_ms: u32,
    pub playing: bool,
}

impl NowPlaying {
    pub fn from_track(t: Option<&Track>, playing: bool) -> Self {
        match t {
            Some(t) => NowPlaying {
                title: t.name.to_string(),
                artist: t.artists.to_string(),
                album: t.album.to_string(),
                cover: t.image.as_ref().map(|s| s.to_string()),
                duration_ms: t.duration_ms,
                playing,
            },
            None => NowPlaying::default(),
        }
    }
}

// ------------------------------------------------------------------ Windows

#[cfg(windows)]
pub fn spawn(cmd: UnboundedSender<Cmd>) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY};

    let _ = std::thread::Builder::new().name("rustify-mediakeys".into()).spawn(move || {
        let keys = [
            (1, VK_MEDIA_PLAY_PAUSE),
            (2, VK_MEDIA_NEXT_TRACK),
            (3, VK_MEDIA_PREV_TRACK),
            (4, VK_MEDIA_STOP),
        ];
        let mut any = false;
        for (id, vk) in keys {
            // hwnd = null: WM_HOTKEY is posted to this thread's message queue.
            let ok = unsafe { RegisterHotKey(std::ptr::null_mut(), id, 0, vk as u32) } != 0;
            if !ok {
                log::warn!("media key {vk:#x} already taken by another app");
            }
            any |= ok;
        }
        if !any {
            return;
        }
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
            if msg.message == WM_HOTKEY {
                let c = match msg.wParam {
                    1 => Cmd::TogglePlay,
                    2 => Cmd::Next,
                    3 => Cmd::Prev,
                    4 => Cmd::Pause,
                    _ => continue,
                };
                if cmd.send(c).is_err() {
                    break;
                }
            }
        }
    });
}

#[cfg(windows)]
pub fn update(_np: NowPlaying) {}

// ------------------------------------------------------------------ Linux (MPRIS)

#[cfg(target_os = "linux")]
static MPRIS: std::sync::OnceLock<std::sync::mpsc::Sender<NowPlaying>> = std::sync::OnceLock::new();

#[cfg(target_os = "linux")]
pub fn spawn(cmd: UnboundedSender<Cmd>) {
    use souvlaki::{MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, PlatformConfig};

    let (tx, rx) = std::sync::mpsc::channel::<NowPlaying>();
    let _ = MPRIS.set(tx);
    let _ = std::thread::Builder::new().name("rustify-mpris".into()).spawn(move || {
        let config = PlatformConfig { dbus_name: "rustify", display_name: "Rustify", hwnd: None };
        let mut controls = match MediaControls::new(config) {
            Ok(c) => c,
            Err(e) => {
                log::warn!("MPRIS unavailable: {e:?}");
                return;
            }
        };
        let attached = controls.attach(move |event: MediaControlEvent| {
            let c = match event {
                MediaControlEvent::Play | MediaControlEvent::Pause | MediaControlEvent::Toggle => Cmd::TogglePlay,
                MediaControlEvent::Next => Cmd::Next,
                MediaControlEvent::Previous => Cmd::Prev,
                MediaControlEvent::Stop => Cmd::Pause,
                _ => return,
            };
            let _ = cmd.send(c);
        });
        if let Err(e) = attached {
            log::warn!("MPRIS attach failed: {e:?}");
            return;
        }
        // Keep `controls` alive on this thread and forward now-playing updates.
        let mut last = NowPlaying::default();
        while let Ok(np) = rx.recv() {
            if np == last {
                continue;
            }
            if np.title != last.title || np.cover != last.cover {
                let _ = controls.set_metadata(MediaMetadata {
                    title: Some(&np.title),
                    artist: Some(&np.artist),
                    album: Some(&np.album),
                    cover_url: np.cover.as_deref(),
                    duration: Some(std::time::Duration::from_millis(np.duration_ms as u64)),
                });
            }
            let _ = controls.set_playback(if np.title.is_empty() {
                MediaPlayback::Stopped
            } else if np.playing {
                MediaPlayback::Playing { progress: None }
            } else {
                MediaPlayback::Paused { progress: None }
            });
            last = np;
        }
    });
}

#[cfg(target_os = "linux")]
pub fn update(np: NowPlaying) {
    if let Some(tx) = MPRIS.get() {
        let _ = tx.send(np);
    }
}

// ------------------------------------------------------------------ other (macOS)

#[cfg(not(any(windows, target_os = "linux")))]
pub fn spawn(_cmd: UnboundedSender<Cmd>) {}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn update(_np: NowPlaying) {}
