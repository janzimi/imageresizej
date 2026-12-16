#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::env;
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use resizer_core::{AppConfig, ResolvedLanguage, ToastPayload, detect_system_language};
use serde::{Deserialize, Serialize};
use tao::dpi::{LogicalSize, PhysicalPosition};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::{Icon, Window, WindowBuilder};
use wry::{WebContext, WebView, WebViewBuilder};

const SETTINGS_HTML: &str = include_str!("../assets/settings.html");
const TOAST_HTML: &str = include_str!("../assets/toast.html");
const APP_ICON_BYTES: &[u8] = include_bytes!("../../../assets/icon.ico");
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const GITHUB_REPO_URL: &str = "https://github.com/janzimi/imageresizej";
const GITVERSE_REPO_URL: &str = "https://gitverse.ru/1oblivka/imageresizej";
const GITHUB_LATEST_RELEASE_URL: &str = "https://github.com/janzimi/imageresizej/releases/latest";
const GITHUB_LATEST_API_URL: &str =
    "https://api.github.com/repos/janzimi/imageresizej/releases/latest";

// Порядок полей критичен для drop: WebView -> Window -> WebContext
struct ManagedWebView {
    webview: WebView,
    window: Window,
    _web_context: WebContext,
}

#[derive(Serialize)]
struct SettingsState {
    config: AppConfig,
    config_path: String,
    system_language: ResolvedLanguage,
    app_version: &'static str,
    github_url: &'static str,
    gitverse_url: &'static str,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum IpcMessage {
    Ready {
        #[serde(default)]
        height: f64,
    },
    Resize {
        height: f64,
    },
    Save {
        config: AppConfig,
    },
    Drag,
    Minimize,
    Close,
    OpenLog {
        path: String,
    },
    OpenUrl {
        url: String,
    },
    CheckUpdate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum UpdateResultPayload {
    UpToDate,
    Available { latest: String, url: String },
    Error,
}

enum UserEvent {
    Ready(f64),
    FallbackReady(f64),
    Resize(f64),
    Drag,
    Minimize,
    Close,
    OpenLog(String),
    OpenUrl(String),
    CheckUpdate,
    UpdateResult(UpdateResultPayload),
}

fn load_window_icon() -> Option<Icon> {
    let img = image::load_from_memory(APP_ICON_BYTES).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    Icon::from_rgba(img.into_raw(), w, h).ok()
}

fn escape_inline_json(json: &str) -> String {
    json.replace("</", "<\\/")
}

fn open_file_in_os(path: &str) {
    #[cfg(target_os = "windows")]
    let _ = Command::new("notepad.exe")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();

    #[cfg(target_os = "linux")]
    let _ = Command::new("xdg-open")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn is_allowed_external_url(url: &str) -> bool {
    if url.is_empty()
        || url.len() > 512
        || url
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>'))
    {
        return false;
    }
    for base in [GITHUB_REPO_URL, GITVERSE_REPO_URL] {
        if url == base {
            return true;
        }
        if let Some(rest) = url.strip_prefix(base)
            && rest.starts_with('/')
        {
            return true;
        }
    }
    false
}

fn open_url_in_os(url: &str) {
    if !is_allowed_external_url(url) {
        return;
    }

    #[cfg(target_os = "windows")]
    {
        const SW_SHOWNORMAL: i32 = 1;

        #[link(name = "shell32")]
        unsafe extern "system" {
            fn ShellExecuteW(
                hwnd: isize,
                operation: *const u16,
                file: *const u16,
                parameters: *const u16,
                directory: *const u16,
                show_cmd: i32,
            ) -> isize;
        }

        let op: Vec<u16> = "open\0".encode_utf16().collect();
        let target: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            ShellExecuteW(
                0,
                op.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    #[cfg(target_os = "linux")]
    let _ = Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn parse_semver(raw: &str) -> Option<(u32, u32, u32)> {
    let trimmed = raw.trim();
    let body = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    if body.contains('-') {
        return None;
    }
    let clean = body.split('+').next().unwrap_or(body);
    let mut parts = clean.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts.next()?.parse::<u32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn extract_tag_from_release_url(location: &str) -> Option<String> {
    let marker = "/releases/tag/";
    let idx = location.find(marker)?;
    let tail = &location[idx + marker.len()..];
    let tag = tail.split(['/', '?', '#']).next()?.trim();
    if tag.is_empty() {
        None
    } else {
        Some(tag.to_string())
    }
}

#[derive(Deserialize)]
struct GithubLatestRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
}

fn fetch_latest_tag_via_redirect(ua: &str) -> Option<(String, String)> {
    let cfg = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(6)))
        .max_redirects(0)
        .http_status_as_error(false)
        .build();
    let agent = ureq::Agent::new_with_config(cfg);
    let resp = agent
        .get(GITHUB_LATEST_RELEASE_URL)
        .header("User-Agent", ua)
        .call()
        .ok()?;
    let status = resp.status().as_u16();
    if !(300..400).contains(&status) {
        return None;
    }
    let location = resp.headers().get("location")?.to_str().ok()?;
    let tag = extract_tag_from_release_url(location)?;
    let url = if is_allowed_external_url(location) {
        location.to_string()
    } else {
        format!("{GITHUB_REPO_URL}/releases/tag/{tag}")
    };
    Some((tag, url))
}

fn fetch_latest_tag_via_api(ua: &str) -> Option<(String, String)> {
    let cfg = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(6)))
        .build();
    let agent = ureq::Agent::new_with_config(cfg);
    let resp = agent
        .get(GITHUB_LATEST_API_URL)
        .header("User-Agent", ua)
        .header("Accept", "application/vnd.github+json")
        .call()
        .ok()?;
    let body = resp
        .into_body()
        .with_config()
        .limit(64 * 1024)
        .read_to_string()
        .ok()?;
    let parsed: GithubLatestRelease = serde_json::from_str(&body).ok()?;
    let url = if is_allowed_external_url(&parsed.html_url) {
        parsed.html_url
    } else {
        format!("{GITHUB_REPO_URL}/releases/tag/{}", parsed.tag_name.trim())
    };
    Some((parsed.tag_name, url))
}

fn check_latest_release(current_version: &str) -> UpdateResultPayload {
    let Some(current) = parse_semver(current_version) else {
        return UpdateResultPayload::Error;
    };
    let ua = format!("ImageResizerJ/{current_version}");
    let fetched =
        fetch_latest_tag_via_redirect(&ua).or_else(|| fetch_latest_tag_via_api(&ua));
    let Some((tag, url)) = fetched else {
        return UpdateResultPayload::Error;
    };
    let Some(latest) = parse_semver(&tag) else {
        return UpdateResultPayload::Error;
    };

    if latest > current {
        let latest_str = format!("{}.{}.{}", latest.0, latest.1, latest.2);
        let safe_url = if is_allowed_external_url(&url) {
            url
        } else {
            format!("{GITHUB_REPO_URL}/releases")
        };
        UpdateResultPayload::Available {
            latest: latest_str,
            url: safe_url,
        }
    } else {
        UpdateResultPayload::UpToDate
    }
}

fn log_ui_error(msg: &str) {
    let log_path = AppConfig::webview_data_dir("logs").join("ui_error.log");
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = writeln!(file, "{msg}");
    }
}

#[cfg(any(target_os = "linux", test))]
fn format_desktop_exec_bin(path: &str) -> String {
    if path.chars().any(|c| c.is_whitespace() || c == '"' || c == '\\') {
        let escaped = path.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        path.to_string()
    }
}

#[cfg(any(target_os = "linux", test))]
fn render_linux_image_servicemenu(worker_path: &str, enable_images_to_pdf: bool) -> String {
    let exec_bin = format_desktop_exec_bin(worker_path);
    let actions = if enable_images_to_pdf {
        "resize;images_to_pdf;"
    } else {
        "resize;"
    };
    let mut out = format!(
        "[Desktop Entry]\n\
Type=Service\n\
MimeType=image/jpeg;image/png;image/webp;image/heif;image/heic;image/avif;image/bmp;image/tiff;\n\
TryExec={worker_path}\n\
Actions={actions}\n\
X-KDE-Priority=TopLevel\n\
\n\
[Desktop Action resize]\n\
Name=Compress with ImageResizerJ\n\
Name[ru]=Сжать с ImageResizerJ\n\
Icon=imageresizej\n\
Exec={exec_bin} %F\n"
    );
    if enable_images_to_pdf {
        out.push_str(&format!(
            "\n\
[Desktop Action images_to_pdf]\n\
Name=Merge to PDF (ImageResizerJ)\n\
Name[ru]=Собрать в PDF (ImageResizerJ)\n\
Icon=imageresizej-pdf\n\
Exec={exec_bin} --images-to-pdf %F\n"
        ));
    }
    out
}

#[cfg(target_os = "linux")]
fn user_kio_servicemenu_path() -> Option<std::path::PathBuf> {
    let data_home = env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local").join("share"))
        })?;
    Some(
        data_home
            .join("kio")
            .join("servicemenus")
            .join("imageresizej.desktop"),
    )
}

#[cfg(target_os = "linux")]
fn sync_linux_image_servicemenu(enable_images_to_pdf: bool) {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    let Some(worker_path) = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("resizer-worker")))
        .filter(|p| p.is_file())
    else {
        return;
    };
    let Some(worker_str) = worker_path.to_str() else {
        return;
    };
    let Some(user_menu) = user_kio_servicemenu_path() else {
        return;
    };

    let is_system_worker = worker_path == Path::new("/usr/bin/resizer-worker")
        || worker_path == Path::new("/usr/local/bin/resizer-worker");
    let has_system_menu = Path::new("/usr/share/kio/servicemenus/imageresizej.desktop").is_file()
        || Path::new("/usr/local/share/kio/servicemenus/imageresizej.desktop").is_file();

    if enable_images_to_pdf && is_system_worker && has_system_menu {
        if user_menu.exists()
            && let Err(e) = fs::remove_file(&user_menu)
        {
            log_ui_error(&format!("Failed to remove user servicemenu override: {e}"));
        }
        return;
    }

    if let Some(parent) = user_menu.parent()
        && let Err(e) = fs::create_dir_all(parent)
    {
        log_ui_error(&format!("Failed to create servicemenus dir: {e}"));
        return;
    }

    let content = render_linux_image_servicemenu(worker_str, enable_images_to_pdf);
    if let Err(e) = fs::write(&user_menu, content) {
        log_ui_error(&format!("Failed to write user servicemenu: {e}"));
        return;
    }
    let _ = fs::set_permissions(&user_menu, fs::Permissions::from_mode(0o755));
}

#[cfg(target_os = "windows")]
fn enable_minimize_box(window: &Window) {
    use tao::platform::windows::WindowExtWindows;

    const GWL_STYLE: i32 = -16;
    const WS_MINIMIZEBOX: i32 = 0x0002_0000;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_FRAMECHANGED: u32 = 0x0020;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetWindowLongW(hwnd: isize, index: i32) -> i32;
        fn SetWindowLongW(hwnd: isize, index: i32, new_long: i32) -> i32;
        fn SetWindowPos(
            hwnd: isize,
            insert_after: isize,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
    }

    let hwnd = window.hwnd();
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        if style != 0 && (style & WS_MINIMIZEBOX) == 0 {
            SetWindowLongW(hwnd, GWL_STYLE, style | WS_MINIMIZEBOX);
            SetWindowPos(
                hwnd,
                0,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED,
            );
        }
    }
}

#[cfg(target_os = "windows")]
fn show_window_no_activate(window: &Window) {
    use tao::platform::windows::WindowExtWindows;

    const SW_SHOWNOACTIVATE: i32 = 4;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn ShowWindow(hwnd: isize, cmd_show: i32) -> i32;
    }

    unsafe {
        ShowWindow(window.hwnd(), SW_SHOWNOACTIVATE);
    }
}

#[cfg(not(target_os = "windows"))]
fn show_window_no_activate(window: &Window) {
    window.set_visible(true);
}

fn build_webview(builder: WebViewBuilder<'_>, window: &Window) -> Option<WebView> {
    let res = {
        #[cfg(not(target_os = "linux"))]
        {
            builder.build(window)
        }
        #[cfg(target_os = "linux")]
        {
            use tao::platform::unix::WindowExtUnix;
            use wry::WebViewBuilderExtUnix;
            let Some(vbox) = window.default_vbox() else {
                log_ui_error("GTK default_vbox unavailable");
                return None;
            };
            builder.build_gtk(vbox)
        }
    };

    match res {
        Ok(wv) => Some(wv),
        Err(e) => {
            log_ui_error(&format!("WebView init error: {e}"));
            None
        }
    }
}

fn clamp_window_height(window: &Window, content_h: f64) -> f64 {
    let mut win_h = if content_h.is_finite() {
        content_h.ceil().clamp(320.0, 920.0)
    } else {
        600.0
    };
    if let Some(monitor) = window.current_monitor().or_else(|| window.primary_monitor()) {
        let scale = monitor.scale_factor();
        let screen_h = monitor.size().height as f64 / scale;
        win_h = win_h.min((screen_h - 56.0).max(320.0));
    }
    win_h
}

fn center_and_resize(window: &Window, win_w: f64, win_h: f64) {
    if let Some(monitor) = window.primary_monitor() {
        let scale = monitor.scale_factor();
        let mon_pos = monitor.position();
        let mon_size = monitor.size();

        let win_w_phys = (win_w * scale).round() as i32;
        let win_h_phys = (win_h * scale).round() as i32;
        let x = mon_pos.x + ((mon_size.width as i32 - win_w_phys) / 2).max(0);
        let y = mon_pos.y + ((mon_size.height as i32 - win_h_phys) / 2).max(0);

        window.set_inner_size(LogicalSize::new(win_w, win_h));
        window.set_outer_position(PhysicalPosition::new(x, y));
    } else {
        window.set_inner_size(LogicalSize::new(win_w, win_h));
    }
}

fn refresh_after_restore(managed: &ManagedWebView, win_w: f64, win_h: f64) {
    managed
        .window
        .set_inner_size(LogicalSize::new(win_w, win_h));
    managed.window.request_redraw();
    let _ = managed.webview.evaluate_script(
        "document.documentElement.style.transform='translateZ(0)';requestAnimationFrame(()=>{document.documentElement.style.transform='';});",
    );
}

fn run_settings() {
    let config = AppConfig::load_or_create();
    #[cfg(target_os = "linux")]
    let last_enable_images_to_pdf = Arc::new(AtomicBool::new(config.enable_images_to_pdf));

    let state = SettingsState {
        config,
        config_path: AppConfig::config_path().display().to_string(),
        system_language: detect_system_language(),
        app_version: APP_VERSION,
        github_url: GITHUB_REPO_URL,
        gitverse_url: GITVERSE_REPO_URL,
    };
    let raw_json = match serde_json::to_string(&state) {
        Ok(json) => json,
        Err(e) => {
            log_ui_error(&format!("Settings state serialization error: {e}"));
            return;
        }
    };
    let html = SETTINGS_HTML.replace("__INITIAL_STATE__", &escape_inline_json(&raw_json));

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let win_w = 452.0_f64;

    #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
    let mut wb = WindowBuilder::new()
        .with_title("ImageResizerJ")
        .with_inner_size(LogicalSize::new(win_w, 200.0))
        .with_decorations(false)
        .with_transparent(true)
        .with_resizable(false)
        .with_visible(false)
        .with_window_icon(load_window_icon());

    #[cfg(target_os = "windows")]
    {
        use tao::platform::windows::WindowBuilderExtWindows;
        wb = wb.with_undecorated_shadow(false);
    }

    let window = match wb.build(&event_loop) {
        Ok(w) => w,
        Err(e) => {
            log_ui_error(&format!("Settings window creation error: {e}"));
            return;
        }
    };

    #[cfg(target_os = "windows")]
    enable_minimize_box(&window);

    let mut web_context = WebContext::new(Some(AppConfig::webview_data_dir("webview")));
    let ipc_proxy = proxy.clone();
    let builder = WebViewBuilder::with_web_context(&mut web_context)
        .with_transparent(true)
        .with_background_color((0, 0, 0, 0))
        .with_html(html)
        .with_ipc_handler(move |req| {
            if let Ok(msg) = serde_json::from_str::<IpcMessage>(req.body()) {
                match msg {
                    IpcMessage::Ready { height } => {
                        let _ = ipc_proxy.send_event(UserEvent::Ready(height));
                    }
                    IpcMessage::Resize { height } => {
                        let _ = ipc_proxy.send_event(UserEvent::Resize(height));
                    }
                    IpcMessage::Save { config } => {
                        if let Err(e) = config.save() {
                            log_ui_error(&format!("Config save error: {e}"));
                        } else {
                            #[cfg(target_os = "linux")]
                            {
                                let prev = last_enable_images_to_pdf
                                    .swap(config.enable_images_to_pdf, Ordering::AcqRel);
                                if prev != config.enable_images_to_pdf {
                                    sync_linux_image_servicemenu(config.enable_images_to_pdf);
                                }
                            }
                        }
                    }
                    IpcMessage::Drag => {
                        let _ = ipc_proxy.send_event(UserEvent::Drag);
                    }
                    IpcMessage::Minimize => {
                        let _ = ipc_proxy.send_event(UserEvent::Minimize);
                    }
                    IpcMessage::Close => {
                        let _ = ipc_proxy.send_event(UserEvent::Close);
                    }
                    IpcMessage::OpenUrl { url } => {
                        let _ = ipc_proxy.send_event(UserEvent::OpenUrl(url));
                    }
                    IpcMessage::CheckUpdate => {
                        let _ = ipc_proxy.send_event(UserEvent::CheckUpdate);
                    }
                    _ => {}
                }
            }
        });

    let Some(webview) = build_webview(builder, &window) else {
        return;
    };

    let mut managed = Some(ManagedWebView {
        webview,
        window,
        _web_context: web_context,
    });

    let fallback_proxy = proxy.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(4000));
        let _ = fallback_proxy.send_event(UserEvent::FallbackReady(600.0));
    });

    let update_in_flight = Arc::new(AtomicBool::new(false));
    let mut is_shown = false;
    let mut was_minimized = false;
    let mut current_win_h = 600.0_f64;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        if matches!(event, Event::LoopDestroyed) {
            let _ = managed.take();
            return;
        }

        let Some(m) = managed.as_ref() else {
            return;
        };

        match event {
            Event::UserEvent(UserEvent::Ready(content_h)) => {
                current_win_h = clamp_window_height(&m.window, content_h);
                if !is_shown {
                    is_shown = true;
                    center_and_resize(&m.window, win_w, current_win_h);
                    m.window.set_visible(true);
                    m.window.set_focus();
                } else {
                    m.window
                        .set_inner_size(LogicalSize::new(win_w, current_win_h));
                }
            }
            Event::UserEvent(UserEvent::FallbackReady(content_h)) if !is_shown => {
                is_shown = true;
                current_win_h = clamp_window_height(&m.window, content_h);
                center_and_resize(&m.window, win_w, current_win_h);
                m.window.set_visible(true);
                m.window.set_focus();
            }
            Event::UserEvent(UserEvent::Resize(content_h)) if is_shown => {
                current_win_h = clamp_window_height(&m.window, content_h);
                m.window
                    .set_inner_size(LogicalSize::new(win_w, current_win_h));
            }
            Event::UserEvent(UserEvent::Drag) => {
                let _ = m.window.drag_window();
            }
            Event::UserEvent(UserEvent::Minimize) => {
                was_minimized = true;
                m.window.set_minimized(true);
            }
            Event::UserEvent(UserEvent::OpenUrl(url)) => {
                open_url_in_os(&url);
            }
            Event::UserEvent(UserEvent::CheckUpdate) => {
                if !update_in_flight.swap(true, Ordering::AcqRel) {
                    let update_proxy = proxy.clone();
                    let flag = Arc::clone(&update_in_flight);
                    std::thread::spawn(move || {
                        let res = check_latest_release(APP_VERSION);
                        flag.store(false, Ordering::Release);
                        let _ = update_proxy.send_event(UserEvent::UpdateResult(res));
                    });
                }
            }
            Event::UserEvent(UserEvent::UpdateResult(payload)) => {
                if let Ok(json) = serde_json::to_string(&payload) {
                    let script = format!(
                        "window.__onUpdateResult && window.__onUpdateResult({});",
                        escape_inline_json(&json)
                    );
                    let _ = m.webview.evaluate_script(&script);
                }
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(size),
                ..
            } => {
                if size.width == 0 || size.height == 0 {
                    was_minimized = true;
                } else if was_minimized && is_shown {
                    was_minimized = false;
                    refresh_after_restore(m, win_w, current_win_h);
                }
            }
            Event::WindowEvent {
                event: WindowEvent::Focused(true),
                ..
            } if was_minimized && is_shown && !m.window.is_minimized() => {
                was_minimized = false;
                refresh_after_restore(m, win_w, current_win_h);
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            }
            | Event::UserEvent(UserEvent::Close) => {
                *control_flow = ControlFlow::Exit;
            }
            _ => {}
        }
    });
}

fn run_toast(payload_json: &str) {
    let payload: ToastPayload = match serde_json::from_str(payload_json) {
        Ok(p) => p,
        Err(_) => return,
    };

    let raw_json = match serde_json::to_string(&payload) {
        Ok(json) => json,
        Err(e) => {
            log_ui_error(&format!("Toast payload serialization error: {e}"));
            return;
        }
    };
    let html = TOAST_HTML.replace("__TOAST_DATA__", &escape_inline_json(&raw_json));

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let toast_w = 420.0_f64;
    let toast_h = 104.0_f64;

    #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
    let mut wb = WindowBuilder::new()
        .with_title("ImageResizerJ")
        .with_inner_size(LogicalSize::new(toast_w, toast_h))
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top(true)
        .with_resizable(false)
        .with_visible(false)
        .with_focused(false);

    #[cfg(target_os = "windows")]
    {
        use tao::platform::windows::WindowBuilderExtWindows;
        wb = wb.with_skip_taskbar(true).with_undecorated_shadow(false);
    }

    let window = match wb.build(&event_loop) {
        Ok(w) => w,
        Err(e) => {
            log_ui_error(&format!("Toast window creation error: {e}"));
            return;
        }
    };

    if let Some(monitor) = window.primary_monitor() {
        let scale = monitor.scale_factor();
        let mon_pos = monitor.position();
        let mon_size = monitor.size();
        let toast_w_phys = ((toast_w + 10.0) * scale).round() as i32;
        let toast_h_phys = ((toast_h + 54.0) * scale).round() as i32;
        let x = mon_pos.x + (mon_size.width as i32 - toast_w_phys).max(0);
        let y = mon_pos.y + (mon_size.height as i32 - toast_h_phys).max(0);
        window.set_outer_position(PhysicalPosition::new(x, y));
    }

    let mut web_context = WebContext::new(Some(AppConfig::webview_data_dir("webview-toast")));
    let ipc_proxy = proxy.clone();
    let builder = WebViewBuilder::with_web_context(&mut web_context)
        .with_transparent(true)
        .with_background_color((0, 0, 0, 0))
        .with_html(html)
        .with_ipc_handler(move |req| {
            if let Ok(msg) = serde_json::from_str::<IpcMessage>(req.body()) {
                match msg {
                    IpcMessage::Ready { .. } => {
                        let _ = ipc_proxy.send_event(UserEvent::Ready(0.0));
                    }
                    IpcMessage::Close => {
                        let _ = ipc_proxy.send_event(UserEvent::Close);
                    }
                    IpcMessage::OpenLog { path } => {
                        let _ = ipc_proxy.send_event(UserEvent::OpenLog(path));
                    }
                    _ => {}
                }
            }
        });

    let Some(webview) = build_webview(builder, &window) else {
        return;
    };

    let mut managed = Some(ManagedWebView {
        webview,
        window,
        _web_context: web_context,
    });

    let show_proxy = proxy.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1500));
        let _ = show_proxy.send_event(UserEvent::FallbackReady(0.0));
    });

    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(20));
        let _ = proxy.send_event(UserEvent::Close);
    });

    let mut is_shown = false;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        if matches!(event, Event::LoopDestroyed) {
            let _ = managed.take();
            return;
        }

        let Some(m) = managed.as_ref() else {
            return;
        };

        match event {
            Event::UserEvent(UserEvent::Ready(_))
            | Event::UserEvent(UserEvent::FallbackReady(_))
                if !is_shown =>
            {
                is_shown = true;
                show_window_no_activate(&m.window);
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            }
            | Event::UserEvent(UserEvent::Close) => {
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(UserEvent::OpenLog(path)) => {
                open_file_in_os(&path);
                *control_flow = ControlFlow::Exit;
            }
            _ => {}
        }
    });
}

#[derive(Debug, PartialEq, Eq)]
enum UiMode {
    Settings,
    Toast(String),
    ExitSilent,
}

fn parse_ui_mode<I>(mut args: I) -> UiMode
where
    I: Iterator<Item = OsString>,
{
    let _exe = args.next();
    let Some(flag) = args.next() else {
        return UiMode::Settings;
    };
    if flag == "--toast" {
        match args.next().and_then(|v| v.into_string().ok()) {
            Some(payload) => UiMode::Toast(payload),
            None => UiMode::ExitSilent,
        }
    } else {
        UiMode::Settings
    }
}

fn main() {
    match parse_ui_mode(env::args_os()) {
        UiMode::Toast(payload) => run_toast(&payload),
        UiMode::Settings => run_settings(),
        UiMode::ExitSilent => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_inline_json_prevents_script_breakout() {
        let input = r#"{"path":"C:\\a\\</script>\\b"}"#;
        let escaped = escape_inline_json(input);
        assert!(!escaped.contains("</script>"));
        assert!(escaped.contains("<\\/script>"));
    }

    #[test]
    fn ipc_message_parses_ready_with_and_without_height() {
        let settings_msg: IpcMessage =
            serde_json::from_str(r#"{"type":"ready","height":640.5}"#).unwrap();
        assert!(matches!(settings_msg, IpcMessage::Ready { height } if (height - 640.5).abs() < f64::EPSILON));

        let toast_msg: IpcMessage = serde_json::from_str(r#"{"type":"ready"}"#).unwrap();
        assert!(matches!(toast_msg, IpcMessage::Ready { height } if height == 0.0));
    }

    #[test]
    fn ipc_message_parses_open_log_and_close() {
        let log_msg: IpcMessage =
            serde_json::from_str(r#"{"type":"open_log","path":"C:\\tmp\\log.txt"}"#).unwrap();
        assert!(matches!(log_msg, IpcMessage::OpenLog { path } if path == r"C:\tmp\log.txt"));

        let close_msg: IpcMessage = serde_json::from_str(r#"{"type":"close"}"#).unwrap();
        assert!(matches!(close_msg, IpcMessage::Close));
    }

    #[test]
    fn parse_ui_mode_handles_settings_and_toast() {
        assert_eq!(
            parse_ui_mode([OsString::from("imageresizej")].into_iter()),
            UiMode::Settings
        );
        assert_eq!(
            parse_ui_mode(
                [
                    OsString::from("imageresizej"),
                    OsString::from("--toast"),
                    OsString::from(r#"{"succeeded":1}"#),
                ]
                .into_iter()
            ),
            UiMode::Toast(r#"{"succeeded":1}"#.to_string())
        );
        assert_eq!(
            parse_ui_mode(
                [OsString::from("imageresizej"), OsString::from("--toast")].into_iter()
            ),
            UiMode::ExitSilent
        );
    }

    #[test]
    fn render_linux_image_servicemenu_toggles_images_to_pdf_action() {
        let enabled = render_linux_image_servicemenu("/usr/bin/resizer-worker", true);
        assert!(enabled.contains("TryExec=/usr/bin/resizer-worker\n"));
        assert!(enabled.contains("Actions=resize;images_to_pdf;\n"));
        assert!(enabled.contains("[Desktop Action images_to_pdf]\n"));
        assert!(enabled.contains("Exec=/usr/bin/resizer-worker --images-to-pdf %F\n"));

        let disabled = render_linux_image_servicemenu("/home/my user/bin/resizer-worker", false);
        assert!(disabled.contains("TryExec=/home/my user/bin/resizer-worker\n"));
        assert!(disabled.contains("Actions=resize;\n"));
        assert!(disabled.contains("Exec=\"/home/my user/bin/resizer-worker\" %F\n"));
        assert!(!disabled.contains("images_to_pdf"));
    }

    #[test]
    fn parse_semver_handles_valid_and_invalid_tags() {
        assert_eq!(parse_semver("0.5.0"), Some((0, 5, 0)));
        assert_eq!(parse_semver("v1.2.10"), Some((1, 2, 10)));
        assert_eq!(parse_semver(" V0.4.0 "), Some((0, 4, 0)));
        assert_eq!(parse_semver("v0.6.0-rc.1"), None);
        assert_eq!(parse_semver("0.5"), None);
        assert_eq!(parse_semver("latest"), None);
        assert!(parse_semver("v0.5.1") > parse_semver("0.5.0"));
    }

    #[test]
    fn extract_tag_from_release_url_parses_redirect_location() {
        assert_eq!(
            extract_tag_from_release_url(
                "https://github.com/janzimi/imageresizej/releases/tag/v0.5.0"
            ),
            Some("v0.5.0".to_string())
        );
        assert_eq!(
            extract_tag_from_release_url(
                "https://github.com/janzimi/imageresizej/releases/tag/v0.6.0?tab=readme"
            ),
            Some("v0.6.0".to_string())
        );
        assert_eq!(
            extract_tag_from_release_url("https://github.com/janzimi/imageresizej/releases"),
            None
        );
    }

    #[test]
    fn allowed_external_url_enforces_strict_whitelist() {
        assert!(is_allowed_external_url(GITHUB_REPO_URL));
        assert!(is_allowed_external_url(GITVERSE_REPO_URL));
        assert!(is_allowed_external_url(
            "https://github.com/janzimi/imageresizej/releases/tag/v0.5.0"
        ));
        assert!(!is_allowed_external_url(
            "https://github.com/janzimi/imageresizej.evil.com"
        ));
        assert!(!is_allowed_external_url("file:///C:/Windows/notepad.exe"));
        assert!(!is_allowed_external_url("javascript:alert(1)"));
        assert!(!is_allowed_external_url(
            "https://github.com/janzimi/imageresizej/releases/tag/v0.5.0 & calc"
        ));
    }

    #[test]
    fn ipc_message_parses_open_url_and_check_update() {
        let url_msg: IpcMessage = serde_json::from_str(
            r#"{"type":"open_url","url":"https://github.com/janzimi/imageresizej"}"#,
        )
        .unwrap();
        assert!(matches!(url_msg, IpcMessage::OpenUrl { url } if url == GITHUB_REPO_URL));

        let upd_msg: IpcMessage = serde_json::from_str(r#"{"type":"check_update"}"#).unwrap();
        assert!(matches!(upd_msg, IpcMessage::CheckUpdate));
    }
}