#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod backend;
mod collection;
mod connect;
mod core;
mod i18n;
mod icons;
mod input;
mod internal;
mod mediakeys;
mod model;
mod platform;
mod proto;
mod single;
mod soloist;
mod ui;

use gpui::{
    App, AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};

fn main() {
    // Linux: some Wayland compositors (e.g. WSLg's) lack protocol versions GPUI needs and make
    // it panic at start. Fall back to X11 (XWayland) under WSL or when RUSTIFY_X11=1 is set.
    // Done first, before any other thread exists, so changing the environment is sound.
    #[cfg(target_os = "linux")]
    {
        let wsl = std::env::var_os("WSL_DISTRO_NAME").is_some()
            || std::fs::read_to_string("/proc/version").is_ok_and(|v| v.to_lowercase().contains("microsoft"));
        if wsl || std::env::var_os("RUSTIFY_X11").is_some() {
            unsafe { std::env::remove_var("WAYLAND_DISPLAY") };
        }
    }

    // A second Rustify would fight over Soloist's data dir; focus the running one instead.
    if !single::acquire_single_instance() {
        return;
    }

    let log_dir = dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("rustify");
    let _ = std::fs::create_dir_all(&log_dir);
    let mut logger = env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("rustify=debug,librespot=info"),
    );
    if let Ok(f) = std::fs::File::create(log_dir.join("rustify.log")) {
        logger.target(env_logger::Target::Pipe(Box::new(f)));
    }
    logger.init();

    // Language: saved choice → Windows UI language → English.
    let saved_lang = std::fs::read(log_dir.join("settings.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v.get("language").and_then(|l| l.as_str()).and_then(i18n::Lang::from_code));
    i18n::set(saved_lang.unwrap_or_else(i18n::detect));
    log::info!("Rustify {} starting", env!("CARGO_PKG_VERSION"));

    let (ev_tx, ev_rx) = futures::channel::mpsc::unbounded();
    let cmd_tx = backend::spawn(ev_tx);
    mediakeys::spawn(cmd_tx.clone());

    Application::new().with_assets(icons::Assets).run(move |cx: &mut App| {
        input::bind_keys(cx);
        ui::bind_keys(cx);

        let bounds = Bounds::centered(None, size(px(1280.), px(820.)), cx);
        // Restore the last window placement (if it still looks sane).
        let saved_window = std::fs::read(dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("rustify").join("settings.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .and_then(|v| serde_json::from_value::<([f32; 4], bool)>(v.get("window")?.clone()).ok())
            .filter(|(r, _)| r[2] >= 900. && r[3] >= 560. && r[0] > -2000. && r[1] > -200.);
        let window_bounds = match saved_window {
            Some((r, maximized)) => {
                let b = Bounds::new(gpui::point(px(r[0]), px(r[1])), size(px(r[2]), px(r[3])));
                if maximized { WindowBounds::Maximized(b) } else { WindowBounds::Windowed(b) }
            }
            None => WindowBounds::Windowed(bounds),
        };
        let mut ev_rx = Some(ev_rx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(window_bounds),
                window_min_size: Some(size(px(900.), px(560.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Rustify".into()),
                    ..Default::default()
                }),
                app_id: Some("rustify".into()),
                ..Default::default()
            },
            move |window, cx| {
                let rx = ev_rx.take().expect("window opened once");
                cx.new(|cx| ui::Rustify::new(cmd_tx.clone(), rx, window, cx))
            },
        )
        .expect("open window");
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}
