//! Decoy: move your iPhone's location from your computer. Made by slizsy.
//!
//! One native window (tao + wry) showing the same web UI as the iPhone app,
//! a tray icon, and the Rust core that talks to the phone over USB.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod ddi;
mod device;
mod geo;
mod logs;
mod schedule;
mod setup;
mod startup;
mod store;

use std::{borrow::Cow, sync::Arc, sync::atomic::Ordering, time::Duration};

use serde_json::{Value, json};
use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    window::{Icon as WindowIcon, WindowBuilder},
};
use tray_icon::{
    MouseButton, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};
use wry::{
    WebViewBuilder,
    http::{Request, Response, header::CONTENT_TYPE},
};

#[cfg(bundled_ipa)]
pub static BUNDLED_IPA: Option<&[u8]> = Some(include_bytes!(env!("DECOY_IPA")));
#[cfg(not(bundled_ipa))]
pub static BUNDLED_IPA: Option<&[u8]> = None;

/// The UI, baked into the exe.
fn asset(path: &str) -> Option<(&'static [u8], &'static str)> {
    Some(match path.trim_start_matches('/') {
        "" | "index.html" => (include_bytes!("../../web/index.html"), "text/html; charset=utf-8"),
        "app.js" => (include_bytes!("../../web/app.js"), "text/javascript; charset=utf-8"),
        "style.css" => (include_bytes!("../../web/style.css"), "text/css; charset=utf-8"),
        "icon.png" => (ICON_PNG, "image/png"),
        _ => return None,
    })
}
const ICON_PNG: &[u8] = include_bytes!("../../web/icon.png");

#[cfg(windows)]
const START_URL: &str = "http://decoy.localhost/index.html";
#[cfg(not(windows))]
const START_URL: &str = "decoy://localhost/index.html";

enum UserEvent {
    Js(String),
    Menu(MenuEvent),
    TrayClick,
}

fn rgba_icon() -> Option<(Vec<u8>, u32, u32)> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(ICON_PNG));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = dec.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    buf.truncate(info.buffer_size());
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    Some((buf, info.width, info.height))
}

fn main() {
    logs::init();
    let _ = rustls::crypto::ring::default_provider().install_default();
    let _ = isideload::init();
    tracing::info!("Decoy {} starting", env!("CARGO_PKG_VERSION"));

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio runtime");
    let _guard = rt.enter();

    // `Decoy --check`: exercise the real phone end to end without the window
    if std::env::args().any(|a| a == "--check") {
        std::process::exit(rt.block_on(self_check()));
    }

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let js_proxy = proxy.clone();
    let app = api::App::new(Arc::new(move |js: String| {
        let _ = js_proxy.send_event(UserEvent::Js(js));
    }));

    let start_hidden = std::env::args().any(|a| a == "--background");
    app.hidden.store(start_hidden, Ordering::Relaxed);
    let icon = rgba_icon();

    let window = WindowBuilder::new()
        .with_title("Decoy")
        .with_inner_size(LogicalSize::new(1240.0, 820.0))
        .with_min_inner_size(LogicalSize::new(960.0, 640.0))
        .with_visible(!start_hidden)
        .with_window_icon(icon.as_ref().and_then(|(b, w, h)| WindowIcon::from_rgba(b.clone(), *w, *h).ok()))
        .build(&event_loop)
        .expect("window");

    // ---- web view: serves web/ from memory, calls go through window.ipc ----
    let ipc_app = app.clone();
    let ipc_proxy = proxy.clone();
    let handle = rt.handle().clone();
    let builder = WebViewBuilder::new()
        .with_background_color((14, 17, 22, 255))
        .with_initialization_script("window.__DECOY_RUST__ = true;")
        .with_custom_protocol("decoy".into(), |_id, req: Request<Vec<u8>>| {
            match asset(req.uri().path()) {
                Some((body, mime)) => Response::builder()
                    .header(CONTENT_TYPE, mime)
                    .body(Cow::Borrowed(body))
                    .unwrap(),
                None => Response::builder().status(404).body(Cow::Borrowed(&b"not found"[..])).unwrap(),
            }
        })
        .with_ipc_handler(move |req: Request<String>| {
            // {"id": 7, "name": "set_location", "args": [..]}
            let Ok(msg) = serde_json::from_str::<Value>(req.body()) else { return };
            let id = msg["id"].as_u64().unwrap_or(0);
            let name = msg["name"].as_str().unwrap_or("").to_string();
            let args = msg["args"].as_array().cloned().unwrap_or_default();
            let app = ipc_app.clone();
            let proxy = ipc_proxy.clone();
            handle.spawn(async move {
                let result = app.call(&name, &args).await;
                let _ = proxy.send_event(UserEvent::Js(format!("window.__decoyReply({id}, {result})")));
            });
        })
        .with_url(START_URL);
    #[cfg(not(target_os = "linux"))]
    let webview = builder.build(&window).expect("webview");
    // Linux: the web view goes in the window's GTK box (works on X11 and Wayland)
    #[cfg(target_os = "linux")]
    let webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        builder.build_gtk(window.default_vbox().expect("gtk box")).expect("webview")
    };

    // ---- tray ----
    let open_item = MenuItem::new("Open Decoy", true, None);
    let restore_item = MenuItem::new("Restore real GPS", true, None);
    let quit_item = MenuItem::new("Quit Decoy", true, None);
    let menu = Menu::new();
    let _ = menu.append_items(&[&open_item, &restore_item, &PredefinedMenuItem::separator(), &quit_item]);
    let menu_proxy = proxy.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
        let _ = menu_proxy.send_event(UserEvent::Menu(e));
    })));
    let tray_proxy = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
        if let TrayIconEvent::Click { button: MouseButton::Left, .. } | TrayIconEvent::DoubleClick { .. } = e {
            let _ = tray_proxy.send_event(UserEvent::TrayClick);
        }
    }));
    let mut tray_builder = TrayIconBuilder::new().with_menu(Box::new(menu)).with_tooltip("Decoy");
    if let Some((b, w, h)) = icon {
        if let Ok(i) = tray_icon::Icon::from_rgba(b, w, h) {
            tray_builder = tray_builder.with_icon(i);
        }
    }
    let tray = tray_builder.build().map_err(|e| tracing::warn!("tray unavailable: {e}")).ok();

    let (open_id, restore_id, quit_id) = (open_item.id().clone(), restore_item.id().clone(), quit_item.id().clone());
    let mut told_about_tray = false;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        let show = |window: &tao::window::Window| {
            app.hidden.store(false, Ordering::Relaxed);
            window.set_visible(true);
            window.set_minimized(false);
            window.set_focus();
        };
        let quit = |control_flow: &mut ControlFlow| {
            // hand the real GPS back before leaving
            let app = app.clone();
            let _ = rt.block_on(async move { tokio::time::timeout(Duration::from_secs(3), app.clear_location()).await });
            *control_flow = ControlFlow::Exit;
        };
        match event {
            Event::UserEvent(UserEvent::Js(js)) => {
                let _ = webview.evaluate_script(&js);
            }
            Event::UserEvent(UserEvent::TrayClick) => show(&window),
            Event::UserEvent(UserEvent::Menu(e)) => {
                if e.id == open_id {
                    show(&window);
                } else if e.id == restore_id {
                    let app = app.clone();
                    rt.spawn(async move {
                        let r = app.clear_location().await;
                        let msg = if r["ok"] == true { "back on real GPS".to_string() } else { r["error"].as_str().unwrap_or("failed").to_string() };
                        app.push("decoy.onRestored", json!({"ok": r["ok"], "msg": msg}));
                    });
                } else if e.id == quit_id {
                    quit(control_flow);
                }
            }
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                if tray.is_some() && app.settings.get_bool("background") {
                    window.set_visible(false);
                    app.hidden.store(true, Ordering::Relaxed);
                    if !told_about_tray {
                        told_about_tray = true;
                        tracing::info!("window hidden; Decoy keeps running in the tray");
                    }
                } else {
                    quit(control_flow);
                }
            }
            _ => {}
        }
    });
}

/// Connects, moves the phone briefly, restores real GPS, and checks the
/// iPhone-tab queries. Prints each step; exit code 0 when everything passed.
async fn self_check() -> i32 {
    use std::io::Write;
    let say = |ok: bool, what: &str, detail: String| {
        println!("{} {what}: {detail}", if ok { "PASS" } else { "FAIL" });
        let _ = std::io::stdout().flush();
        ok
    };
    let app = api::App::new(Arc::new(|js: String| {
        if js.starts_with("decoy.onToast") {
            println!("     ui: {js}");
        }
    }));
    let mut all = true;

    let r = app.call("iphone_status", &[]).await;
    all &= say(r["devices"].as_array().is_some_and(|d| !d.is_empty()), "find iPhone", r["devices"].to_string());
    all &= say(r["app"]["installed"].is_boolean(), "look up Decoy app", r["app"].to_string());

    let r = app.call("connect", &[]).await;
    all &= say(r["ok"] == true, "connect", r.to_string());
    if r["ok"] == true {
        let r = app.call("set_location", &[json!(48.8584), json!(2.2945)]).await;
        all &= say(r["ok"] == true, "set location (Eiffel Tower)", r.to_string());
        let r = app.call("status", &[]).await;
        all &= say(r["state"] == "connected", "status while spoofing", r.to_string());
        tokio::time::sleep(Duration::from_secs(6)).await; // past one keep-alive resend
        let r = app.call("jitter", &[json!(48.8585), json!(2.2946)]).await;
        all &= say(r["ok"] == true, "move again after resend", r.to_string());
        let r = app.call("clear_location", &[]).await;
        all &= say(r["ok"] == true, "restore real GPS", r.to_string());
        let r = app.call("status", &[]).await;
        all &= say(r["state"] == "disconnected", "disconnected after restore", r.to_string());
    }
    println!("{}", if all { "ALL PASSED" } else { "SOME CHECKS FAILED" });
    if all { 0 } else { 1 }
}
