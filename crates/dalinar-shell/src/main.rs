//! The Dalinar desktop shell (ticket 20): a native window wrapping the web
//! UI served by the local service, plus a tray icon. X hides the window to
//! the tray; quitting the shell leaves the service and every Instance
//! running — the shell never starts, stops, or restarts the service.

use std::time::Duration;

use dalinar_shell::readiness;
use dalinar_shell::service;
use dalinar_shell::single_instance::{self, Claim};
use dalinar_shell::tray::{Item, Shown, items};
use dalinar_shell::window_state;
use serde_json::json;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};

/// The medallion: gold ring, blue glyph on leather black
/// (`docs/design/visual-style.md`).
const MEDALLION: &[u8] = include_bytes!("../icons/medallion.png");

fn main() {
    let base = service::base_url();

    // One shell per session (SPEC-C-19): a second launch shows the running
    // shell's window instead of opening another window and tray icon.
    let runtime = single_instance::runtime_dir();
    let guard = match single_instance::claim(&runtime) {
        Ok(Claim::First(guard)) => Some(guard),
        Ok(Claim::Running) => {
            if let Err(e) = single_instance::show_running(&runtime) {
                eprintln!("dalinar-shell: another shell is running, but it did not answer: {e}");
            }
            return;
        }
        // No runtime dir to claim in: run anyway rather than not at all.
        Err(e) => {
            eprintln!("dalinar-shell: can't check for a running shell: {e}");
            None
        }
    };

    tauri::Builder::default()
        // Ticket 37: the not-running page, and the page its Retry button
        // loads, are served by the shell itself under this URI scheme:
        // they appear with no service running to serve anything.
        .register_uri_scheme_protocol(readiness::PAGE_SCHEME, move |_context, request| {
            readiness::serve(request)
        })
        .setup(move |app| {
            let app = app.handle().clone();
            if let Some(guard) = guard {
                let shower = app.clone();
                guard.on_show(move || {
                    let app = shower.clone();
                    let _ = shower.run_on_main_thread(move || show_main(&app));
                });
                // Managed state lives as long as the app: the claim is held
                // until the shell exits.
                app.manage(guard);
            }
            // Ticket 37: which page the window opens on is decided before
            // the window is built: the web UI at the service address when
            // a service answers a GET inside 5 s, and the page bundled
            // in the shell that says the service isn't running when
            // nothing answers. Never a blank window; never waiting past
            // the budget on a service that is not there.
            let check = readiness::Check::shell(&base);
            let page = tauri::async_runtime::block_on(readiness::wait_for_service(&check));
            let (start, showing_page) = match page {
                readiness::Page::WebUi(at) => (tauri::Url::parse(&at)?, false),
                readiness::Page::ServiceDown => {
                    (tauri::Url::parse(readiness::SERVICE_DOWN_URL)?, true)
                }
            };
            let target = if showing_page {
                WebviewUrl::CustomProtocol(start)
            } else {
                WebviewUrl::External(start)
            };
            let window = WebviewWindowBuilder::new(&app, "main", target)
                .title("Dalinar")
                .inner_size(1280.0, 860.0)
                .visible(!dalinar_shell::starts_hidden(std::env::args()))
                .build()?;

            // Ticket 35: reopen where the last launch left the window.
            // The saved numbers are physical client-area px — the units
            // Tauri reads (`inner_*`) and writes (`set_*`) — and the
            // saved place is vetted against the screens that exist now;
            // Tauri can list the screens only once a window exists, so
            // the application runs just after the build. Nothing usable
            // was stored: ticket 20's placement and size stand.
            let state_file = window_state::state_path();
            let screens = match window.available_monitors() {
                Ok(monitors) => monitors
                    .iter()
                    .map(|m| window_state::Monitor {
                        x: m.position().x,
                        y: m.position().y,
                        width: m.size().width,
                        height: m.size().height,
                    })
                    .collect(),
                Err(e) => {
                    eprintln!("dalinar-shell: window screens: {e}");
                    vec![]
                }
            };
            let placed = window_state::load(&state_file, &screens);
            if placed != window_state::Placement::default_placement() {
                if placed.maximized {
                    // Left maximized: the window fills the screen it
                    // opens on; the stored size and place are what
                    // un-maximizing after a restart comes back to.
                    window.maximize().ok();
                } else {
                    if let Some((x, y)) = placed.position {
                        window.set_position(tauri::PhysicalPosition { x, y }).ok();
                    }
                    window
                        .set_size(tauri::PhysicalSize {
                            width: placed.width,
                            height: placed.height,
                        })
                        .ok();
                }
            }

            // Ticket 37: with the page up the shell keeps asking the
            // service once every 2 s: a service that comes up switches
            // this same window to the web UI, without restarting the
            // shell — and the shell starts, stops or restarts nothing.
            if showing_page {
                let reconnect_app = app.clone();
                let reconnect_check = check;
                tauri::async_runtime::spawn(async move {
                    let at = readiness::await_service(&reconnect_check).await;
                    let shown = reconnect_app.clone();
                    let _ = reconnect_app.run_on_main_thread(move || show_web_ui(&shown, at));
                });
            }

            let base_menu = base.clone();
            let base_loop = base.clone();
            let tray = TrayIconBuilder::new()
                .tooltip("Dalinar")
                .icon(tauri::image::Image::from_bytes(MEDALLION)?)
                .menu(&build_menu(&app, &items(&json!({"instances": []})))?)
                .on_menu_event(move |api, event| {
                    let id = event.id().as_ref().to_owned();
                    if id == "quit" {
                        // Ticket 35: store the window's place before the
                        // shell exits, so the next launch opens at it.
                        if let Some(w) = api.get_webview_window("main") {
                            let stored = window_state::save(
                                &window_state::state_path(),
                                window_state::Geometry {
                                    position: w.inner_position().ok().map(|p| (p.x, p.y)),
                                    size: w.inner_size().ok().map(|s| (s.width, s.height)),
                                    maximized: w.is_maximized().unwrap_or(false),
                                },
                            );
                            if let Err(e) = stored {
                                eprintln!("dalinar-shell: window geometry: {e}");
                            }
                        }
                        api.exit(0); // the service and Instances keep running
                    } else if id == "kill_all" {
                        let base = base_menu.clone();
                        tauri::async_runtime::spawn(async move {
                            let _ = service::kill_all(&base).await;
                        });
                    } else if id == "open" || id.starts_with("inst:") {
                        show_main(api);
                    }
                })
                .build(&app)?;

            // The tray shows the running Instances with their state: the
            // shell subscribes to the service's `instances` stream (UI rules:
            // live data comes from the stream, never polling). When the
            // stream ends, it reconnects; the retained state replays.
            // SPEC-C-19: the menu is rebuilt only when its entries change
            // (a rebuild closes a menu the user has open), and a failed
            // build keeps the old menu rather than panicking the shell.
            tauri::async_runtime::spawn(async move {
                let mut shown = Shown::default();
                loop {
                    if let Ok(mut events) = service::Instances::open(&base_loop).await {
                        while let Some(payload) = events.next_instances().await {
                            let Some(entries) = shown.update(&payload) else {
                                continue;
                            };
                            match build_menu(&app, &entries) {
                                Ok(menu) => {
                                    if tray.set_menu(Some(menu)).is_err() {
                                        shown.forget();
                                    }
                                }
                                Err(e) => {
                                    eprintln!("dalinar-shell: tray menu: {e}");
                                    shown.forget();
                                }
                            }
                        }
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            });
            Ok(())
        })
        // X minimizes to the tray rather than quitting.
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                // Ticket 35: store the window's place before it hides to
                // the tray, so the next window reopens at it.
                let stored = window_state::save(
                    &window_state::state_path(),
                    window_state::Geometry {
                        position: window.inner_position().ok().map(|p| (p.x, p.y)),
                        size: window.inner_size().ok().map(|s| (s.width, s.height)),
                        maximized: window.is_maximized().unwrap_or(false),
                    },
                );
                if let Err(e) = stored {
                    eprintln!("dalinar-shell: window geometry: {e}");
                }
                window.hide().ok();
            }
        })
        .run(tauri::generate_context!())
        .expect("Dalinar shell");
}

/// Point the window that is already open at the web UI (ticket 37): a
/// service that answers after the page went up moves the window this
/// shell opened — the shell never restarts, and the service is left
/// alone.
fn show_web_ui(app: &AppHandle, base: String) {
    if let Some(main_window) = app.get_webview_window("main")
        && let Ok(url) = tauri::Url::parse(&base)
    {
        main_window.navigate(url).ok();
    }
}

/// Show, unminimize and focus the main window.
fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        w.unminimize().ok();
        w.show().ok();
        w.set_focus().ok();
    }
}

/// The tray menu from its entries: Open, the running Instances with their
/// state, Kill All, Quit.
fn build_menu(app: &AppHandle, entries: &[Item]) -> tauri::Result<Menu<tauri::Wry>> {
    let menu = Menu::new(app)?;
    for item in entries {
        match item {
            Item::Open => menu.append(&item_of(app, "open", "Open")?)?,
            Item::Separator => menu.append(&PredefinedMenuItem::separator(app)?)?,
            Item::Instance { id, label } => {
                menu.append(&item_of(app, &format!("inst:{id}"), label)?)?
            }
            Item::KillAll => menu.append(&item_of(app, "kill_all", "Kill All")?)?,
            Item::Quit => menu.append(&item_of(app, "quit", "Quit")?)?,
        }
    }
    Ok(menu)
}

fn item_of(app: &AppHandle, id: &str, label: &str) -> tauri::Result<MenuItem<tauri::Wry>> {
    MenuItem::with_id(app, id, label, true, None::<&str>)
}
