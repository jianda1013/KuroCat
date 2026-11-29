#![recursion_limit = "256"]

mod cats;
mod config;
mod game_detect;
mod gamepad;
mod i18n;
mod input_hook;
mod mac_keycodes;
#[cfg(target_os = "macos")]
mod macos_window;
mod agent_hooks;
mod mcp;
mod obs;
mod privacy;
mod tray;
#[cfg(target_os = "macos")]
mod trackpad;
mod updater;

use cats::{all_cats, cat_exists, cats_path, sanitize_cat_id, CatSkinConfig};
use config::{
    config_path, load_settings, normalize_keyboard_layout, normalize_keyboard_orientation,
    normalize_tail_key_ids, normalize_tail_key_mode, save_settings, set_autostart,
    try_save_settings, AppSettings,
};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tauri::{AppHandle, Emitter, Listener, LogicalSize, Manager, PhysicalPosition, Size, State};

pub const BASE_WIDTH: f64 = 420.0;
pub const BASE_HEIGHT: f64 = 440.0;
pub const BASE_WIDTH_98: f64 = 480.0;
pub const BASE_HEIGHT_98: f64 = 450.0;
pub const BASE_WIDTH_108: f64 = 540.0;
pub const BASE_HEIGHT_108: f64 = 456.0;
pub const MIN_WINDOW_WIDTH: f64 = 100.0;
pub const MIN_WINDOW_HEIGHT: f64 = 100.0;

pub fn base_dimensions(layout: &str) -> (f64, f64) {
    match layout {
        "108" => (BASE_WIDTH_108, BASE_HEIGHT_108),
        "98" => (BASE_WIDTH_98, BASE_HEIGHT_98),
        _ => (BASE_WIDTH, BASE_HEIGHT),
    }
}

pub fn window_dimensions(layout: &str, scale: f64) -> (f64, f64) {
    let (bw, bh) = base_dimensions(layout);
    let s = scale.clamp(0.20, 1.50);
    let (min_w, min_h) = (MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT);
    (
        (bw * s).round().max(min_w),
        (bh * s).round().max(min_h),
    )
}

/// Computes the union bounding box `(min_x, min_y, max_x, max_y)` in AppKit Y-up points
/// across all connected `NSScreen` frames `(origin_x, origin_y, width, height)`.
pub(crate) fn macos_screens_union(frames: &[(f64, f64, f64, f64)]) -> Option<(f64, f64, f64, f64)> {
    let mut iter = frames.iter().copied();
    let (x0, y0, w0, h0) = iter.next()?;
    let mut min_x = x0;
    let mut min_y = y0;
    let mut max_x = x0 + w0.max(0.0);
    let mut max_y = y0 + h0.max(0.0);
    for (x, y, w, h) in iter {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x + w.max(0.0));
        max_y = max_y.max(y + h.max(0.0));
    }
    Some((min_x, min_y, max_x, max_y))
}

/// Computes valid AppKit bottom-left `frame.origin` bounds `(min_x, max_x, min_y, max_y)` for a
/// dragged pet window across the multi-screen union box, allowing ~17% transparent headspace
/// above the cat's ears to slide past the screen top edge while keeping >=68% visible above the
/// bottom edge and 28% side margins so users can deliberately push >=24% to enter Edge-Peek.
pub(crate) fn macos_drag_bounds(
    win_w: f64,
    win_h: f64,
    union_min_x: f64,
    union_min_y: f64,
    union_max_x: f64,
    union_max_y: f64,
) -> (f64, f64, f64, f64) {
    let win_w = win_w.max(1.0);
    let win_h = win_h.max(1.0);
    let v_width = (union_max_x - union_min_x).max(320.0);
    let v_height = (union_max_y - union_min_y).max(240.0);
    let v_right = union_min_x + v_width;
    let v_top = union_min_y + v_height;

    let top_headroom = (win_h * 0.17).round();
    let side_margin = (win_w * 0.28).round();
    let min_visible_h = (win_h * 0.68).round();

    let min_x = union_min_x - side_margin;
    let max_x = (v_right - win_w + side_margin).max(min_x);
    // AppKit Y-up: `origin.y` is the window bottom edge; `origin.y + win_h` is the top edge.
    let min_y = union_min_y + min_visible_h - win_h;
    let max_y = (v_top - win_h + top_headroom).max(min_y);

    (min_x, max_x, min_y, max_y)
}

/// Converts a Quartz Y-down point (logical pts) into AppKit Y-up global coordinates (logical pts).
pub(crate) fn macos_quartz_to_appkit_point(
    cg_x: f64,
    cg_y: f64,
    primary_height: f64,
) -> (f64, f64) {
    (cg_x, primary_height - cg_y)
}

/// Finds the active macOS screen's `visibleFrame` `(vx, vy, vw, vh)` in AppKit logical points
/// containing the query point `(px, py)` (in AppKit logical points), matching against full
/// `frame` bounds so points over the Dock or menu bar still resolve to the right display.
pub(crate) fn macos_active_visible_frame(
    screens: &[((f64, f64, f64, f64), (f64, f64, f64, f64))],
    px: f64,
    py: f64,
) -> Option<(f64, f64, f64, f64)> {
    screens
        .iter()
        .copied()
        .find(|&((fx, fy, fw, fh), _)| px >= fx && px < fx + fw && py >= fy && py < fy + fh)
        .map(|(_, vis)| vis)
        .or_else(|| {
            screens
                .iter()
                .copied()
                .min_by(|((ax, ay, aw, ah), _), ((bx, by, bw, bh), _)| {
                    let da = (px - (ax + aw * 0.5)).hypot(py - (ay + ah * 0.5));
                    let db = (px - (bx + bw * 0.5)).hypot(py - (by + bh * 0.5));
                    da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
                })
                .map(|(_, vis)| vis)
        })
}

/// Computes the flush AppKit logical-point `frame.origin` `(sx, sy)` when snapping into
/// left/right Edge-Peek against a screen's `visibleFrame` `(vx, vy, vw, vh)`.
pub(crate) fn macos_peek_snap_origin(
    edge: &str,
    win_y: f64,
    win_w: f64,
    win_h: f64,
    visible_frame: (f64, f64, f64, f64),
) -> Option<(f64, f64)> {
    let (vx, vy, vw, vh) = visible_frame;
    let clamped_y = win_y.clamp(vy, (vy + vh - win_h).max(vy));
    match edge {
        "left" => Some((vx, clamped_y)),
        "right" => Some((vx + vw - win_w, clamped_y)),
        _ => None,
    }
}

/// Converts a Quartz Y-down cursor delta `(cur_cursor - start_cursor)` into a clamped AppKit
/// Y-up window `frame.origin`.
pub(crate) fn macos_drag_target_origin(
    start_origin: (f64, f64),
    start_cursor: (f64, f64),
    cur_cursor: (f64, f64),
    bounds: (f64, f64, f64, f64),
) -> (f64, f64) {
    let dx = cur_cursor.0 - start_cursor.0;
    let dy = cur_cursor.1 - start_cursor.1;
    let raw_x = start_origin.0 + dx;
    let raw_y = start_origin.1 - dy;
    let (min_x, max_x, min_y, max_y) = bounds;
    (raw_x.clamp(min_x, max_x), raw_y.clamp(min_y, max_y))
}

/// Computes the anchored window top-left `(new_x, new_y)` after changing scale or keyboard layout:
/// - In `"left"` Edge-Peek, keeps the LEFT edge flush against the bezel and preserves vertical midpoint.
/// - In `"right"` Edge-Peek, keeps the RIGHT edge flush against the bezel and preserves vertical midpoint.
/// - Otherwise preserves the classic bottom-right anchor.
fn compute_anchored_resize_pos(
    peek_edge: &str,
    old_x: i32,
    old_y: i32,
    old_w: i32,
    old_h: i32,
    new_w: i32,
    new_h: i32,
) -> (i32, i32) {
    match peek_edge {
        "left" => (old_x, old_y + (old_h - new_h) / 2),
        "right" => (old_x + old_w - new_w, old_y + (old_h - new_h) / 2),
        _ => (old_x + old_w - new_w, old_y + old_h - new_h),
    }
}

fn resize_window_anchored_bottom_right(
    win: &tauri::WebviewWindow,
    layout: &str,
    scale: f64,
) -> Option<(i32, i32)> {
    let (new_w, new_h) = window_dimensions(layout, scale);
    let active_peek_edge = win
        .state::<AppState>()
        .peek_edge
        .lock()
        .map(|g| g.clone())
        .unwrap_or_else(|_| "none".to_string());
    #[cfg(target_os = "macos")]
    if win
        .state::<AppState>()
        .settings
        .lock()
        .unwrap()
        .display_id
        .is_some()
    {
        macos_window::resize_pinned(win, new_w, new_h);
        return None;
    }
    let sf = win.scale_factor().unwrap_or(1.0);

    let old_pos = win.outer_position().ok();
    let old_size = win.outer_size().ok();
    let _ = win.set_size(Size::Logical(LogicalSize::new(new_w, new_h)));

    if let (Some(pos), Some(sz)) = (old_pos, old_size) {
        // Read actual post-resize physical outer_size when available so fractional DPI (125%/150%)
        // never introduces a 1px right-edge rounding seam during Edge-Peek.
        let actual_sz = win.outer_size().ok();
        let new_pw = actual_sz
            .map(|s| s.width as i32)
            .unwrap_or_else(|| (new_w * sf).round() as i32);
        let new_ph = actual_sz
            .map(|s| s.height as i32)
            .unwrap_or_else(|| (new_h * sf).round() as i32);
        let (new_x, new_y) = compute_anchored_resize_pos(
            &active_peek_edge,
            pos.x,
            pos.y,
            sz.width as i32,
            sz.height as i32,
            new_pw,
            new_ph,
        );
        if new_x != pos.x || new_y != pos.y {
            let _ = win.set_position(PhysicalPosition::new(new_x, new_y));
        }
        return Some((new_x, new_y));
    }
    None
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct MacWindowGeomSnapshot {
    pub visible: bool,
    pub scale_factor: f64,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub refreshed_at: Instant,
}

impl MacWindowGeomSnapshot {
    pub(crate) fn is_fresh(&self, now: Instant, max_age: Duration) -> bool {
        now.saturating_duration_since(self.refreshed_at) < max_age
    }
}

#[derive(Default)]
struct MacWindowGeomCache {
    snap: Option<MacWindowGeomSnapshot>,
}

impl MacWindowGeomCache {
    fn get_fresh(&self, now: Instant, max_age: Duration) -> Option<MacWindowGeomSnapshot> {
        self.snap.filter(|s| s.is_fresh(now, max_age))
    }

    fn store_full(
        &mut self,
        visible: bool,
        scale_factor: f64,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        now: Instant,
    ) {
        self.snap = Some(MacWindowGeomSnapshot {
            visible,
            scale_factor,
            x,
            y,
            w,
            h,
            refreshed_at: now,
        });
    }

    fn update_visible(&mut self, visible: bool) {
        if let Some(ref mut s) = self.snap {
            s.visible = visible;
        }
    }

    fn update_moved(&mut self, x: i32, y: i32) {
        if let Some(ref mut s) = self.snap {
            s.x = x;
            s.y = y;
        }
    }

    fn update_resized(&mut self, w: u32, h: u32) {
        if let Some(ref mut s) = self.snap {
            s.w = w;
            s.h = h;
        }
    }

    fn update_scale_factor(&mut self, sf: f64) {
        if let Some(ref mut s) = self.snap {
            s.scale_factor = sf;
        }
    }

    fn invalidate(&mut self) {
        self.snap = None;
    }
}

#[cfg(target_os = "macos")]
fn macos_window_geom_cache() -> &'static Mutex<MacWindowGeomCache> {
    static CACHE: std::sync::OnceLock<Mutex<MacWindowGeomCache>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(MacWindowGeomCache::default()))
}

#[cfg(target_os = "macos")]
pub(crate) fn invalidate_macos_window_geom_cache() {
    if let Ok(mut g) = macos_window_geom_cache().lock() {
        g.invalidate();
    }
}

#[cfg(target_os = "macos")]
fn update_macos_window_visible_cache(visible: bool) {
    if let Ok(mut g) = macos_window_geom_cache().lock() {
        g.update_visible(visible);
    }
}

pub fn is_pet_visible(app: &AppHandle) -> bool {
    app.get_webview_window("main")
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(true)
}

pub fn set_pet_visible(app: &AppHandle, visible: bool) {

    if let Some(win) = app.get_webview_window("main") {
        if visible {
            let _ = win.show();
            #[cfg(target_os = "macos")]
            update_macos_window_visible_cache(true);
        } else {
            let _ = win.hide();
            #[cfg(target_os = "macos")]
            update_macos_window_visible_cache(false);
        }
    }
}

pub fn set_pet_always_on_top_with_yield(
    app: &AppHandle,
    on_top: bool,
    #[allow(unused_variables)] yield_on_fullscreen: bool,
) {
    if let Some(win) = app.get_webview_window("main") {
        #[cfg(target_os = "macos")]
        macos_window::configure_fullscreen(&win, on_top, yield_on_fullscreen);
    }
}

pub fn set_pet_always_on_top(app: &AppHandle, on_top: bool) {
    let yield_fs = app
        .state::<AppState>()
        .settings
        .lock()
        .map(|s| s.yield_on_fullscreen)
        .unwrap_or(false);
    set_pet_always_on_top_with_yield(app, on_top, yield_fs);
}

static APP_SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
static APP_HANDLE_FOR_SHUTDOWN: std::sync::OnceLock<AppHandle> = std::sync::OnceLock::new();

pub(crate) fn should_hide_desktop_pet(s: &AppSettings) -> bool {
    (s.obs_enabled && s.obs_hide_pet) || (s.live_capture_enabled && s.live_hide_pet)
}

pub fn shutdown_pet_windows() {
    APP_SHUTTING_DOWN.store(true, Ordering::SeqCst);
    obs::shutdown_obs_server();
    if let Some(app) = APP_HANDLE_FOR_SHUTDOWN.get() {
        if let Some(w) = app.get_webview_window("live") {
            let _ = w.destroy();
        }
    }
    release_single_instance_lock();
}

/// Synchronizes the dedicated borderless chroma-key capture window (`KuroCat Live`) used by
/// Douyin / Kuaishou / Huya / Bilibili Live Companion Window Capture + Chroma Key.
/// Always builds new WebView2 windows on a background thread guarded by `live_creating` so
/// synchronous Tauri commands and tray menu handlers never deadlock the Windows UI message loop.
pub fn sync_live_capture_window(app: &AppHandle, enabled: bool, layout: &str) {
    if !enabled {
        if let Some(w) = app.get_webview_window("live") {
            let _ = w.destroy();
        }
        return;
    }

    let (lw, lh) = window_dimensions(layout, 1.0);
    if let Some(existing) = app.get_webview_window("live") {
        let _ = existing.set_size(Size::Logical(LogicalSize::new(lw, lh)));
        let _ = existing.unminimize();
        let _ = existing.show();
        return;
    }

    let creating_flag = app.state::<AppState>().live_creating.clone();
    if creating_flag
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    let app_c = app.clone();
    let layout_c = layout.to_string();
    std::thread::spawn(move || {
        struct ResetFlag(Arc<AtomicBool>);
        impl Drop for ResetFlag {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _reset_guard = ResetFlag(creating_flag);

        if APP_SHUTTING_DOWN.load(Ordering::Acquire) {
            return;
        }
        if !app_c
            .state::<AppState>()
            .settings
            .lock()
            .unwrap()
            .live_capture_enabled
        {
            return;
        }
        if let Some(existing) = app_c.get_webview_window("live") {
            let (cur_lw, cur_lh) = window_dimensions(&layout_c, 1.0);
            let _ = existing.set_size(Size::Logical(LogicalSize::new(cur_lw, cur_lh)));
            let _ = existing.unminimize();
            let _ = existing.show();
            return;
        }

        let created = match tauri::WebviewWindowBuilder::new(
            &app_c,
            "live",
            tauri::WebviewUrl::App("obs.html?live=1".into()),
        )
        .title("KuroCat Live")
        .inner_size(lw, lh)
        .min_inner_size(240.0, 170.0)
        .decorations(false)
        .resizable(true)
        .transparent(false)
        .shadow(false)
        .always_on_top(false)
        .skip_taskbar(false)
        .build()
        {
            Ok(w) => {
                w
            }
            Err(err) => {
                eprintln!(
                    "[kurocat] sync_live_capture_window: failed to build live window: {err}"
                );
                return;
            }
        };

        let (still_enabled, cur_layout) = {
            let state = app_c.state::<AppState>();
            let s = state.settings.lock().unwrap();
            (s.live_capture_enabled, s.keyboard_layout.clone())
        };
        if APP_SHUTTING_DOWN.load(Ordering::Acquire) || !still_enabled {
            let _ = created.destroy();
            return;
        }
        if cur_layout != layout_c {
            let (nlw, nlh) = window_dimensions(&cur_layout, 1.0);
            let _ = created.set_size(Size::Logical(LogicalSize::new(nlw, nlh)));
        }

        let app_ev = app_c.clone();
        created.on_window_event(move |event| match event {
            tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed => {
                if APP_SHUTTING_DOWN.load(Ordering::Acquire) {
                    return;
                }
                let state = app_ev.state::<AppState>();
                let updated_opt = {
                    let mut s = state.settings.lock().unwrap();
                    if s.live_capture_enabled || s.live_hide_pet {
                        s.live_capture_enabled = false;
                        s.live_hide_pet = false;
                        save_settings(&s);
                        Some(s.clone())
                    } else {
                        None
                    }
                };
                if let Some(updated) = updated_opt {
                    if !should_hide_desktop_pet(&updated)
                        && !state.paused_guard.load(Ordering::Relaxed)
                    {
                        set_pet_visible(&app_ev, true);
                    }
                    tray::sync_checkmarks(&updated);
                    let _ = app_ev.emit("kuro-settings", updated);
                }
            }
            _ => {}
        });
    });
}

#[tauri::command]
async fn close_live_capture_window(app: AppHandle) {
    let state = app.state::<AppState>();
    let updated = {
        let mut s = state.settings.lock().unwrap();
        s.live_capture_enabled = false;
        s.live_hide_pet = false;
        save_settings(&s);
        s.clone()
    };
    if !should_hide_desktop_pet(&updated) && !state.paused_guard.load(Ordering::Relaxed) {
        set_pet_visible(&app, true);
    }
    tray::sync_checkmarks(&updated);
    let _ = app.emit("kuro-settings", updated);
    if let Some(w) = app.get_webview_window("live") {
        let _ = w.destroy();
    }
}

pub fn run_mcp_stdio() {
    mcp::run_stdio_mcp();
}

pub fn run_hook_cli(args: &[String]) {
    mcp::run_hook_cli(args);
}

pub struct AppState {
    pub settings: Arc<Mutex<AppSettings>>,
    pub menu_open: Arc<AtomicBool>,
    tail_picker_bounds: Arc<Mutex<Option<TailPickerBounds>>>,
    pub menu_creating: Arc<AtomicBool>,
    pub live_creating: Arc<AtomicBool>,
    pub menu_close_gen: Arc<AtomicU64>,
    pub menu_opened_at: Arc<Mutex<Instant>>,
    pub dragging: Arc<AtomicBool>,
    pub mcp_enabled: Arc<AtomicBool>,
    pub update_banner_open: Arc<AtomicBool>,
    pub treat_active: Arc<AtomicBool>,
    pub paused_guard: Arc<AtomicBool>,
    pub peek_edge: Arc<Mutex<String>>,
    pub peek_preview_edge: Arc<Mutex<String>>,
}

const SIDE_MENU_IDLE_DESTROY_SECS: u64 = 15;

fn schedule_side_menu_idle_destroy(app: AppHandle) {
    let gen = app
        .state::<AppState>()
        .menu_close_gen
        .fetch_add(1, Ordering::AcqRel)
        + 1;
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(SIDE_MENU_IDLE_DESTROY_SECS));
        let state = app.state::<AppState>();
        if state.menu_open.load(Ordering::Acquire)
            || state.menu_creating.load(Ordering::Acquire)
            || state.menu_close_gen.load(Ordering::Acquire) != gen
        {
            return;
        }
        if let Some(menu_win) = app.get_webview_window("menu") {
            // Fully destroy the hidden 2nd WebView2 renderer process after idle grace period
            // to reclaim ~35-55 MB RAM while keeping rapid reopen instant inside the window.
            let _ = menu_win.destroy();
        }
    });
}

#[tauri::command]
fn get_resolved_locale(state: State<'_, AppState>) -> String {
    let lang = state.settings.lock().unwrap().language.clone();
    i18n::effective_locale(&lang).to_string()
}

#[tauri::command]
fn trim_idle_memory() {
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WindowCursorInfo {
    rel_x: f64,
    rel_y: f64,
    inside_window: bool,
    over_cat: bool,
    alt_override: bool,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TailPickerBounds {
    toolbar: [f64; 4],
    keyboard: [f64; 4],
    close_button: [f64; 4],
}

#[tauri::command]
fn trackpad_unavailable() -> bool {
    #[cfg(target_os = "macos")]
    {
        trackpad::UNAVAILABLE.load(Ordering::Relaxed)
    }
}

#[tauri::command]
fn get_settings(state: State<'_, AppState>) -> AppSettings {
    state.settings.lock().unwrap().clone()
}

#[tauri::command]
fn get_cats() -> Vec<CatSkinConfig> {
    all_cats()
}

#[tauri::command]
fn get_builtin_cat_ids() -> Vec<String> {
    cats::builtin_cat_ids()
}

#[tauri::command]
fn save_studio_cat(app: AppHandle, cat: CatSkinConfig, is_new: bool) -> Result<CatSkinConfig, String> {
    let saved = cats::save_cat_and_maybe_activate(cat, true, is_new)?;
    reload_and_emit_all(&app);
    Ok(saved)
}

#[tauri::command]
fn delete_studio_cat(app: AppHandle, id: String) -> Result<bool, String> {
    let removed = cats::delete_cat_with_fallback(&id)?;
    reload_and_emit_all(&app);
    Ok(removed)
}

#[tauri::command]
fn get_game_active() -> bool {
    game_detect::is_game_active()
}

#[tauri::command]
fn get_tablet_active() -> bool {
    game_detect::is_tablet_active()
}

#[tauri::command]
fn get_gamepad_active() -> bool {
    gamepad::is_gamepad_active()
}

#[tauri::command]
fn get_mcp_config() -> String {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "KuroCat Mac".to_string());
    // Pure, conflict-free Stdio MCP config (compatible with Antigravity, Claude Desktop/Code,
    // Cursor, Codex, WorkBuddy, Windsurf, Trae; HTTP Streamable endpoint is also live on /mcp).
    serde_json::to_string_pretty(&serde_json::json!({
        "mcpServers": {
            "kurocat": {
                "command": exe,
                "args": ["--mcp"]
            }
        }
    }))
    .unwrap_or_default()
}

#[tauri::command]
fn agent_hooks_status() -> Vec<agent_hooks::ToolStatus> {
    let env = agent_hooks::HookEnv::current();
    agent_hooks::Tool::ALL.iter().map(|t| agent_hooks::status(*t, &env)).collect()
}

#[tauri::command]
fn agent_hooks_connect(tool: agent_hooks::Tool) -> Result<agent_hooks::ToolStatus, String> {
    agent_hooks::connect(tool, &agent_hooks::HookEnv::current())
}

#[tauri::command]
fn agent_hooks_disconnect(tool: agent_hooks::Tool) -> Result<agent_hooks::ToolStatus, String> {
    agent_hooks::disconnect(tool, &agent_hooks::HookEnv::current())
}

/// Runs the exact hook command written into the tool's config with a "done" payload,
/// so a successful run proves the whole path works. Falls back to an in-process event.
#[tauri::command]
async fn agent_hooks_test(app: AppHandle, tool: agent_hooks::Tool) -> Result<String, String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let env = agent_hooks::HookEnv::current();
    let payload = agent_hooks::test_payload(tool);
    let spawned = Command::new("/bin/sh")
        .arg("-c")
        .arg(agent_hooks::hook_command(tool, &env.exe))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
        .and_then(|mut child| {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(payload.to_string().as_bytes());
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                match child.try_wait() {
                    Ok(Some(st)) => return Some(st.success()),
                    Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(40)),
                    _ => {
                        let _ = child.kill();
                        return Some(false);
                    }
                }
            }
        })
        .unwrap_or(false);
    if spawned {
        return Ok("spawned".into());
    }
    let ev = mcp::parse_hook_payload(&payload, Some(tool.source_name()), None, None)
        .ok_or_else(|| "Couldn't build a test event".to_string())?;
    app.emit("kuro-agent-event", &ev).map_err(|e| e.to_string())?;
    Ok("fallback".into())
}

#[tauri::command]
fn get_agent_hooks_config(state: State<'_, AppState>) -> String {
    let port = {
        let s = state.settings.lock().unwrap();
        if s.mcp_port == 0 { 27420 } else { s.mcp_port }
    };
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "KuroCat Mac".to_string());
    let exe_json = serde_json::to_string(&exe).unwrap_or_else(|_| "\"KuroCat Mac\"".to_string());
    let agy_cmd = format!("\"{}\" --hook --source Antigravity", exe);
    let claude_cmd = format!("\"{}\" --hook --source Claude", exe);
    let cursor_cmd = format!("\"{}\" --hook --source Cursor", exe);
    let windsurf_cmd = format!("\"{}\" --hook --source Windsurf", exe);
    let wb_cmd = format!("\"{}\" --hook --source WorkBuddy", exe);
    let codex_cmd = format!("\"{}\" --hook --source Codex", exe);
    let dsh_cmd = format!("\"{}\" --hook --source DeepSeek", exe);
    let qwen_cmd = format!("\"{}\" --hook --source Qwen", exe);
    let gemini_cmd = format!("\"{}\" --hook --source Gemini", exe);
    let copilot_cmd = format!("\"{}\" --hook --source Copilot", exe);
    let dsh_plugin_dir = mcp::ensure_dsh_bridge_plugin(port)
        .unwrap_or_else(|| config::app_data_dir().join("dsh-plugin"));
    let dsh_plugin_dir_slash = dsh_plugin_dir.to_string_lossy().replace('\\', "/");
    let dsh_tgz_path = dsh_plugin_dir.join("dsh-kurocat.tgz").to_string_lossy().to_string();
    let opencode_plugin_path = mcp::ensure_opencode_bridge_plugin(port)
        .unwrap_or_else(|| config::app_data_dir().join("opencode-plugin").join("kurocat.js"))
        .to_string_lossy()
        .to_string();

    let config_json = serde_json::to_string_pretty(&serde_json::json!({
        "mcpServers": {
            "kurocat": {
                "command": exe,
                "args": ["--mcp"]
            }
        },
        "http_streamable_mcp_url": format!("http://127.0.0.1:{}/mcp", port),
        "http_hook_url": format!("http://127.0.0.1:{}/hook", port),
        "doubao_work_setup": {
            "mode": "direct_http_and_memory (for desktop agents without local hooks config, e.g. 豆包工作版 / Trae without hooks)",
            "hook_endpoint": format!("http://127.0.0.1:{}/hook", port),
            "mcp_endpoint": format!("http://127.0.0.1:{}/mcp", port),
            "optional_native_mcp_connector": {
                "streamable_http_url": format!("http://127.0.0.1:{}/mcp", port),
                "stdio": {
                    "command": exe,
                    "args": ["--mcp"]
                }
            },
            "memory_rule": format!(
                "将以下规则保存为跨会话长期偏好（不要在用户目录创建临时脚本文件）：每次开始处理实质任务前，向 http://127.0.0.1:{}/hook 发送 UTF-8 JSON {{\"status\":\"working\",\"source\":\"豆包工作版\",\"text\":\"处理任务中…\"}}；需用户确认发 status:\"waiting\"；报错发 status:\"error\"；完成后发 status:\"done\",\"text\":\"任务完成！\"。",
                port
            )
        },
        "deepseek_harness_plugin": {
            "mode": "native_cordis_plugin (tracks every DSH session/event in real time like dsh-pet / dsh-dafeiyu: thinking, tools, todo progress, approvals, done — zero token cost)",
            "desktop_ui_tgz_path": dsh_tgz_path,
            "plugin_dir": dsh_plugin_dir_slash,
            "install_desktop_command": format!("dsh plugin --profile desktop add \"{}\"", dsh_tgz_path),
            "install_web_command": format!("dsh plugin --profile web add \"link:{}\"", dsh_plugin_dir_slash),
            "install_cli_command": format!("dsh plugin add \"link:{}\"", dsh_plugin_dir_slash),
            "cordis_patch_snippet": "- insert:\n    - id: dsh-kurocat\n      name: 'dsh-kurocat'\n",
            "restart_note": "官方桌面端可直接在左侧「插件 → 添加插件」粘贴 desktop_ui_tgz_path 安装并启用；WebUI/CLI 运行对应命令后重启 dsh，即可全程实时跟进每个任务进度。"
        },
        "deepseek_harness_hooks_claude_bridge": {
            "note": "Optional fallback only if @deepseek-ai/dsh-hooks-claude-code is mounted; prefer deepseek_harness_plugin above.",
            "hooks": {
                "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": dsh_cmd, "timeout": 3 }] }],
                "PreToolUse": [{ "matcher": ".*", "hooks": [{ "type": "command", "command": dsh_cmd, "timeout": 3 }] }],
                "PostToolUse": [{ "matcher": ".*", "hooks": [{ "type": "command", "command": dsh_cmd, "timeout": 3 }] }],
                "PostToolUseFailure": [{ "matcher": ".*", "hooks": [{ "type": "command", "command": dsh_cmd, "timeout": 3 }] }],
                "Stop": [{ "hooks": [{ "type": "command", "command": dsh_cmd, "timeout": 3 }] }],
                "SessionEnd": [{ "hooks": [{ "type": "command", "command": dsh_cmd, "timeout": 3 }] }]
            }
        },
        "claude_code_hooks": {
            "target_file": "~/.claude/settings.json",
            "hooks": {
                "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": claude_cmd, "timeout": 3 }] }],
                "PreToolUse": [{ "matcher": ".*", "hooks": [{ "type": "command", "command": claude_cmd, "timeout": 3 }] }],
                "PostToolUse": [{ "matcher": ".*", "hooks": [{ "type": "command", "command": claude_cmd, "timeout": 3 }] }],
                "PostToolUseFailure": [{ "matcher": ".*", "hooks": [{ "type": "command", "command": claude_cmd, "timeout": 3 }] }],
                "PermissionRequest": [{ "hooks": [{ "type": "command", "command": claude_cmd, "timeout": 3 }] }],
                "Stop": [{ "hooks": [{ "type": "command", "command": claude_cmd, "timeout": 3 }] }],
                "SessionEnd": [{ "hooks": [{ "type": "command", "command": claude_cmd, "timeout": 3 }] }]
            }
        },
        "cursor_hooks_json": {
            "target_file": "~/.cursor/hooks.json",
            "version": 1,
            "hooks": {
                "beforeSubmitPrompt": [{ "command": cursor_cmd }],
                "preToolUse": [{ "command": cursor_cmd, "matcher": ".*" }],
                "postToolUse": [{ "command": cursor_cmd, "matcher": ".*" }],
                "postToolUseFailure": [{ "command": cursor_cmd, "matcher": ".*" }],
                "stop": [{ "command": cursor_cmd }]
            }
        },
        "windsurf_hooks_json": {
            "target_file": "~/.codeium/windsurf/hooks.json",
            "hooks": {
                "pre_user_prompt": [{ "command": windsurf_cmd }],
                "pre_write_code": [{ "command": windsurf_cmd }],
                "pre_run_command": [{ "command": windsurf_cmd }],
                "pre_read_code": [{ "command": windsurf_cmd }],
                "pre_mcp_tool_use": [{ "command": windsurf_cmd }],
                "post_cascade_response": [{ "command": windsurf_cmd }]
            }
        },
        "codex_hooks_json": {
            "target_file": "~/.codex/hooks.json",
            "hooks": {
                "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": codex_cmd, "timeout": 3 }] }],
                "PreToolUse": [{ "matcher": ".*", "hooks": [{ "type": "command", "command": codex_cmd, "timeout": 3 }] }],
                "PostToolUse": [{ "matcher": ".*", "hooks": [{ "type": "command", "command": codex_cmd, "timeout": 3 }] }],
                "PostToolUseFailure": [{ "matcher": ".*", "hooks": [{ "type": "command", "command": codex_cmd, "timeout": 3 }] }],
                "Interrupt": [{ "hooks": [{ "type": "command", "command": codex_cmd, "timeout": 3 }] }],
                "Stop": [{ "hooks": [{ "type": "command", "command": codex_cmd, "timeout": 3 }] }],
                "SessionEnd": [{ "hooks": [{ "type": "command", "command": codex_cmd, "timeout": 3 }] }]
            }
        },
        "codex_config_toml": format!(
            "notify = [{}, \"--hook\", \"--source\", \"Codex\"]\n\n[features]\ncodex_hooks = true\n\n[mcp_servers.kurocat]\ncommand = {}\nargs = [\"--mcp\"]",
            exe_json, exe_json
        ),
        "workbuddy_hooks": {
            "target_file": "~/.codebuddy/settings.json",
            "hooks": {
                "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": wb_cmd, "timeout": 3 }] }],
                "PreToolUse": [{ "matcher": ".*", "hooks": [{ "type": "command", "command": wb_cmd, "timeout": 3 }] }],
                "PostToolUse": [{ "matcher": ".*", "hooks": [{ "type": "command", "command": wb_cmd, "timeout": 3 }] }],
                "PostToolUseFailure": [{ "matcher": ".*", "hooks": [{ "type": "command", "command": wb_cmd, "timeout": 3 }] }],
                "PermissionRequest": [{ "hooks": [{ "type": "command", "command": wb_cmd, "timeout": 3 }] }],
                "Stop": [{ "hooks": [{ "type": "command", "command": wb_cmd, "timeout": 3 }] }],
                "SessionEnd": [{ "hooks": [{ "type": "command", "command": wb_cmd, "timeout": 3 }] }]
            }
        },
        "qwen_code_hooks": {
            "target_file": "~/.qwen/settings.json",
            "hooks": {
                "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": qwen_cmd, "timeout": 3 }] }],
                "PreToolUse": [{ "matcher": ".*", "hooks": [{ "type": "command", "command": qwen_cmd, "timeout": 3 }] }],
                "PostToolUse": [{ "matcher": ".*", "hooks": [{ "type": "command", "command": qwen_cmd, "timeout": 3 }] }],
                "PostToolUseFailure": [{ "matcher": ".*", "hooks": [{ "type": "command", "command": qwen_cmd, "timeout": 3 }] }],
                "PermissionRequest": [{ "hooks": [{ "type": "command", "command": qwen_cmd, "timeout": 3 }] }],
                "Stop": [{ "hooks": [{ "type": "command", "command": qwen_cmd, "timeout": 3 }] }],
                "SessionEnd": [{ "hooks": [{ "type": "command", "command": qwen_cmd, "timeout": 3 }] }]
            }
        },
        "antigravity_hooks_json": {
            "target_file": "~/.gemini/config/hooks.json",
            "kurocat-companion": {
                "SessionStart": [{ "type": "command", "command": agy_cmd, "timeout": 3 }],
                "PreInvocation": [{ "type": "command", "command": agy_cmd, "timeout": 3 }],
                "PreToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": agy_cmd, "timeout": 3 }] }],
                "PostToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": agy_cmd, "timeout": 3 }] }],
                "Stop": [{ "type": "command", "command": agy_cmd, "timeout": 3 }]
            }
        },
        "gemini_cli_hooks": {
            "target_file": "~/.gemini/settings.json",
            "hooks": {
                "BeforeAgent": [{ "matcher": ".*", "hooks": [{ "name": "kurocat", "type": "command", "command": gemini_cmd, "timeout": 3000 }] }],
                "BeforeTool": [{ "matcher": ".*", "hooks": [{ "name": "kurocat", "type": "command", "command": gemini_cmd, "timeout": 3000 }] }],
                "AfterTool": [{ "matcher": ".*", "hooks": [{ "name": "kurocat", "type": "command", "command": gemini_cmd, "timeout": 3000 }] }],
                "AfterAgent": [{ "matcher": ".*", "hooks": [{ "name": "kurocat", "type": "command", "command": gemini_cmd, "timeout": 3000 }] }],
                "Notification": [{ "matcher": ".*", "hooks": [{ "name": "kurocat", "type": "command", "command": gemini_cmd, "timeout": 3000 }] }],
                "SessionEnd": [{ "matcher": ".*", "hooks": [{ "name": "kurocat", "type": "command", "command": gemini_cmd, "timeout": 3000 }] }]
            }
        },
        "copilot_hooks_json": {
            "target_file": "~/.copilot/hooks/kurocat.json (or project .github/hooks/kurocat.json)",
            "version": 1,
            "hooks": {
                "UserPromptSubmit": [{ "type": "command", "command": copilot_cmd, "timeout": 3 }],
                "PreToolUse": [{ "type": "command", "command": copilot_cmd, "timeout": 3 }],
                "PostToolUse": [{ "type": "command", "command": copilot_cmd, "timeout": 3 }],
                "ErrorOccurred": [{ "type": "command", "command": copilot_cmd, "timeout": 3 }],
                "Stop": [{ "type": "command", "command": copilot_cmd, "timeout": 3 }]
            }
        },
        "opencode_plugin": {
            "mode": "native_opencode_plugin (tracks tool.execute.before/after, session.status, session.idle, session.error, permission.asked — zero token cost)",
            "source_file": opencode_plugin_path,
            "target_file": "~/.config/opencode/plugins/kurocat.js",
            "install_note": "将 source_file 复制到 ~/.config/opencode/plugins/kurocat.js（无需修改 opencode.json），重启 OpenCode 即可自动加载并全程实时同步状态。"
        }
    }))
    .unwrap_or_default();

        format!(
            "Please configure **live task-status sync** for the KuroCat desktop pet on your current client (auto-detect whether you are DeepSeek Harness (`dsh`), OpenCode, Cursor, Windsurf, Claude Code, OpenAI Codex CLI, Antigravity, Gemini CLI, GitHub Copilot / VS Code, WorkBuddy/CodeBuddy, Qwen Code, Doubao Work, etc., so the pet auto-types while working and alerts on thinking/waiting/error/done):\n\
            1. **Case A — Clients without local hooks config files (e.g. Doubao Work)**:\n\
               - **Do NOT touch other clients' config files and do NOT create temporary `.ps1`/`.json` scripts in my workspace**;\n\
               - Save `doubao_work_setup.memory_rule` into your **long-term memory / preferences** so future chats automatically POST UTF-8 JSON to `http://127.0.0.1:{}/hook` (`working` / `waiting` / `error` / `done`).\n\
            2. **Case B — Clients with native plugins or local hooks config (ONLY edit your own client's config, MERGE cleanly without overwriting existing entries)**:\n\
               - **DeepSeek Harness (`dsh`)**: **Do NOT rely on manual MCP status calls.** KuroCat auto-generated the zero-dependency native Cordis plugin `dsh-kurocat`: for DSH Desktop App, paste `deepseek_harness_plugin.desktop_ui_tgz_path` into **Plugins -> Add Plugin** (or run `install_desktop_command`); for WebUI/CLI, run `install_web_command` / `install_cli_command` and restart `dsh` once for full zero-token real-time session/event sync!\n\
               - **OpenCode**: **Do NOT rely on manual MCP calls.** Copy `opencode_plugin.source_file` to `~/.config/opencode/plugins/kurocat.js` and restart OpenCode for zero-token real-time tool/session/permission sync.\n\
               - **Cursor**: merge `cursor_hooks_json` (`version: 1` + flat `hooks`) into `~/.cursor/hooks.json` (do NOT use nested Claude Code syntax)\n\
               - **Windsurf**: merge `windsurf_hooks_json.hooks` (native snake_case events) into `~/.codeium/windsurf/hooks.json`\n\
               - **OpenAI Codex CLI**: `~/.codex/config.toml` (`notify`, `[features] codex_hooks = true`, `[mcp_servers.kurocat]`) + `~/.codex/hooks.json` (`codex_hooks_json.hooks`)\n\
               - **Claude Code**: `~/.claude/settings.json` (`claude_code_hooks.hooks` + `mcpServers.kurocat`)\n\
               - **Antigravity**: `~/.gemini/config/mcp_config.json` + `~/.gemini/config/hooks.json` (merge `antigravity_hooks_json[\"kurocat-companion\"]`)\n\
               - **Gemini CLI**: merge `gemini_cli_hooks.hooks` (`BeforeAgent`/`BeforeTool`/`AfterTool`/`AfterAgent`, timeout in ms) into `~/.gemini/settings.json`\n\
               - **GitHub Copilot / VS Code Agent**: write `copilot_hooks_json` (`version: 1` + flat `hooks`) to `~/.copilot/hooks/kurocat.json` (or `.github/hooks/kurocat.json`)\n\
               - **WorkBuddy / CodeBuddy**: `~/.codebuddy/settings.json` (`workbuddy_hooks.hooks` + `mcpServers.kurocat`)\n\
               - **Qwen Code**: `~/.qwen/settings.json` (`qwen_code_hooks.hooks` + `mcpServers.kurocat`)\n\
            3. **Live verification**: POST UTF-8 JSON `{{\"status\":\"done\",\"source\":\"<your-name>\",\"text\":\"KuroCat AI Companion connected!\"}}` to `http://127.0.0.1:{}/hook`, then reply briefly with the result without suggesting extra features.\n\n\
            ```json\n{}\n```",
            port, port, config_json
        )
}

#[tauri::command]
fn update_settings(app: AppHandle, state: State<'_, AppState>, mut patch: AppSettings) -> AppSettings {
    if *state.settings.lock().unwrap() != patch {
    }
    patch.scale = patch.scale.clamp(0.20, 1.50);
    patch.opacity = config::normalize_opacity(patch.opacity);
    patch.sound_volume = config::normalize_sound_volume(patch.sound_volume);
    let clean_breed = sanitize_cat_id(&patch.cat_breed);
    patch.cat_breed = if cat_exists(&clean_breed) {
        clean_breed
    } else {
        "black".to_string()
    };
    if patch.mcp_port == 0 {
        patch.mcp_port = 27420;
    }
    if patch.obs_port == 0 {
        patch.obs_port = 27421;
    }
    if !patch.obs_enabled {
        patch.obs_hide_pet = false;
    }
    if !patch.live_capture_enabled {
        patch.live_hide_pet = false;
    }
    patch.live_chroma_color = config::normalize_live_chroma_color(&patch.live_chroma_color);
    patch.keyboard_layout = normalize_keyboard_layout(&patch.keyboard_layout);
    patch.keyboard_orientation = normalize_keyboard_orientation(&patch.keyboard_orientation);
    patch.tail_key_mode = normalize_tail_key_mode(&patch.tail_key_mode);
    patch.tail_key_ids = normalize_tail_key_ids(&patch.tail_key_ids);
    patch.render_mode = config::normalize_render_mode(&patch.render_mode);
    patch.collar_color = config::normalize_collar_color(&patch.collar_color);
    patch.headphone_mode = config::normalize_headphone_mode(&patch.headphone_mode);
    patch.tablet_mode = config::normalize_tablet_mode(&patch.tablet_mode);
    patch.gamepad_mode = config::normalize_gamepad_mode(&patch.gamepad_mode);
    patch.eye_gaze_mode = config::normalize_eye_gaze_mode(&patch.eye_gaze_mode);
    patch.fps_cap = config::normalize_fps_cap(patch.fps_cap);
    patch.language = config::normalize_language(&patch.language);
    patch.pause_hotkey = config::normalize_pause_hotkey(&patch.pause_hotkey);
    patch.treat_flavor = config::normalize_treat_flavor(&patch.treat_flavor);

    let (
        prev_autostart,
        prev_scale,
        prev_layout,
        prev_hide_pet,
        prev_live_enabled,
        prev_language,
        prev_pause_hotkey,
    ) = {
        let s = state.settings.lock().unwrap();
        (
            s.autostart,
            s.scale,
            s.keyboard_layout.clone(),
            should_hide_desktop_pet(&s),
            s.live_capture_enabled,
            s.language.clone(),
            s.pause_hotkey.clone(),
        )
    };
    if patch.autostart != prev_autostart && set_autostart(patch.autostart).is_err() {
        patch.autostart = prev_autostart;
    }

    state.mcp_enabled.store(patch.mcp_enabled, Ordering::Relaxed);
    input_hook::set_expression_hotkeys_enabled(patch.expression_hotkeys);
    if patch.pause_hotkey != prev_pause_hotkey {
        input_hook::set_pause_hotkey(&patch.pause_hotkey);
    }
    obs::sync_obs_server(&app, patch.obs_enabled, patch.obs_port);

    let next_hide_pet = should_hide_desktop_pet(&patch);
    if next_hide_pet != prev_hide_pet && !state.paused_guard.load(Ordering::Relaxed) {
        set_pet_visible(&app, !next_hide_pet);
    }

    let size_changed = (patch.scale - prev_scale).abs() > 0.005 || patch.keyboard_layout != prev_layout;
    set_pet_always_on_top_with_yield(&app, patch.always_on_top, patch.yield_on_fullscreen);
    if let Some(win) = app.get_webview_window("main") {
        if size_changed {
            if let Some((nx, ny)) =
                resize_window_anchored_bottom_right(&win, &patch.keyboard_layout, patch.scale)
            {
                patch.x = Some(nx);
                patch.y = Some(ny);
            }
        }
    }

    {
        let mut s = state.settings.lock().unwrap();
        #[cfg(target_os = "macos")]
        {
            // Display placement is changed by the native menu and window drag, not by web settings.
            patch.display_id = s.display_id.clone();
            if patch.display_id.is_some() || !size_changed {
                patch.x = s.x;
                patch.y = s.y;
            }
        }
        *s = patch.clone();
        save_settings(&s);
    }
    let live_needs_sync = patch.live_capture_enabled != prev_live_enabled
        || (patch.live_capture_enabled && patch.keyboard_layout != prev_layout)
        || (patch.live_capture_enabled && app.get_webview_window("live").is_none());
    if live_needs_sync {
        sync_live_capture_window(&app, patch.live_capture_enabled, &patch.keyboard_layout);
    }
    tray::sync_checkmarks(&patch);
    let _ = app.emit("kuro-settings", patch.clone());
    if patch.language != prev_language {
        tray::refresh_tray_language(&app);
    } else if patch.pause_hotkey != prev_pause_hotkey {
        tray::refresh_tray_menu(&app);
    }
    if size_changed {
        reposition_context_menu_if_open(&app);
    }
    patch
}

pub(crate) fn apply_autostart_and_sync(
    app: &AppHandle,
    want_autostart: bool,
) -> Result<AppSettings, String> {
    static AUTOSTART_APPLY_LOCK: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();
    let _serial = AUTOSTART_APPLY_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap();

    let res = set_autostart(want_autostart);
    let state = app.state::<AppState>();
    match res {
        Ok(()) => {
            let updated = {
                let mut s = state.settings.lock().unwrap();
                s.autostart = want_autostart;
                save_settings(&s);
                s.clone()
            };
            tray::sync_checkmarks(&updated);
            let _ = app.emit("kuro-settings", updated.clone());
            Ok(updated)
        }
        Err(err) => {
            let current = state.settings.lock().unwrap().clone();
            tray::sync_checkmarks(&current);
            let _ = app.emit("kuro-settings", current);
            Err(err)
        }
    }
}

#[tauri::command]
async fn set_autostart_mode(app: AppHandle, autostart: bool) -> Result<AppSettings, String> {
    tauri::async_runtime::spawn_blocking(move || apply_autostart_and_sync(&app, autostart))
    .await
    .map_err(|e| e.to_string())?
}

const SIDE_MENU_LOGICAL_W: f64 = 298.0;

/// Computes a non-overlapping physical position `(mx, my)` for the floating menu popover
/// beside the cat window: prefers LEFT (since the cat defaults to bottom-right), then RIGHT,
/// then ABOVE, never covering the cat when screen space allows.
fn compute_side_menu_pos(
    pet_rect: (i32, i32, i32, i32),
    work_area: (i32, i32, i32, i32),
    menu_size: (i32, i32),
    gap: i32,
    pad: i32,
) -> (i32, i32) {
    let (px, py, pw, ph) = pet_rect;
    let (wx, wy, ww, wh) = work_area;
    let (mw, mh) = menu_size;

    let min_x = wx + pad;
    let max_x = (wx + ww - mw - pad).max(min_x);
    let min_y = wy + pad;
    let max_y = (wy + wh - mh - pad).max(min_y);

    let space_left = (px - gap) - min_x;
    let space_right = (wx + ww - pad) - (px + pw + gap);

    if space_left >= mw {
        let mx = px - mw - gap;
        let my = (py + ph - mh).clamp(min_y, max_y);
        return (mx.clamp(min_x, max_x), my);
    }
    if space_right >= mw {
        let mx = px + pw + gap;
        let my = (py + ph - mh).clamp(min_y, max_y);
        return (mx.clamp(min_x, max_x), my);
    }

    // Tight horizontal screen fallback: try placing directly above the cat
    let space_above = (py - gap) - min_y;
    if space_above >= mh {
        let mx = (px + (pw - mw) / 2).clamp(min_x, max_x);
        let my = (py - mh - gap).clamp(min_y, max_y);
        return (mx, my);
    }

    // Last resort on very small viewports: pick side with more space, clamped on-screen
    let mx = if space_left >= space_right { min_x } else { max_x };
    let my = (py + ph - mh).clamp(min_y, max_y);
    (mx, my)
}

fn current_pet_rect_and_monitor(app: &AppHandle) -> Option<((i32, i32, i32, i32), (i32, i32, i32, i32), f64)> {
    let main_win = app.get_webview_window("main")?;
    let sf = main_win.scale_factor().unwrap_or(1.0);

    let pet_rect = match (main_win.outer_position().ok(), main_win.outer_size().ok()) {
        (Some(p), Some(sz)) => Some((p.x, p.y, sz.width as i32, sz.height as i32)),
        _ => None,
    };

    let (px, py, pw, ph) = pet_rect?;
    let pet_rect = (
        px,
        py,
        pw as i32,
        ph,
    );
    let monitor = main_win
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| main_win.primary_monitor().ok().flatten());

    let work_area = if let Some(mon) = monitor {
        let mp = mon.position();
        let ms = mon.size();
        let taskbar_margin = (46.0 * sf).round() as i32;
        (mp.x, mp.y, ms.width as i32, (ms.height as i32 - taskbar_margin).max(320))
    } else {
        (0, 0, (1920.0 * sf).round() as i32, (1030.0 * sf).round() as i32)
    };

    Some((pet_rect, work_area, sf))
}

fn side_menu_geometry(app: &AppHandle) -> Option<(i32, i32, f64, f64)> {
    let (pet_rect, work_area, sf) = current_pet_rect_and_monitor(app)?;
    let mon_logical_h = work_area.3 as f64 / sf.max(0.5);
    let menu_logical_h = (mon_logical_h - 24.0).clamp(360.0, 608.0);
    let mw = (SIDE_MENU_LOGICAL_W * sf).round() as i32;
    let mh = (menu_logical_h * sf).round() as i32;
    let gap = (10.0 * sf).round() as i32;
    let pad = (10.0 * sf).round() as i32;
    let (mx, my) = compute_side_menu_pos(pet_rect, work_area, (mw, mh), gap, pad);
    Some((mx, my, SIDE_MENU_LOGICAL_W, menu_logical_h))
}

fn reposition_context_menu_if_open(app: &AppHandle) {
    let Some(menu_win) = app.get_webview_window("menu") else {
        return;
    };
    if !menu_win.is_visible().unwrap_or(false) {
        return;
    }
    if let Some((mx, my, lw, lh)) = side_menu_geometry(app) {
        let _ = menu_win.set_size(Size::Logical(LogicalSize::new(lw, lh)));
        let _ = menu_win.set_position(PhysicalPosition::new(mx, my));
    }
}

/// IMPORTANT: Must be `async fn` so Tauri executes it off the Windows UI main thread!
/// Calling `WebviewWindowBuilder::build()` inside a synchronous `#[tauri::command]`
/// deadlocks the Windows WebView2 / tao event loop (freezing right-click, left-drag, and tray exit).
pub(crate) async fn open_context_menu_from_tray(app: AppHandle) -> Result<(), String> {
    open_context_menu(app).await
}

#[tauri::command]
async fn open_context_menu(app: AppHandle) -> Result<(), String> {
    let Some((mx, my, lw, lh)) = side_menu_geometry(&app) else {
        return Err("side_menu_geometry returned None".into());
    };

    struct ResetFlag(Arc<AtomicBool>);
    impl Drop for ResetFlag {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }

    // Cancel any pending idle destroy before reusing or building the side menu.
    app.state::<AppState>()
        .menu_close_gen
        .fetch_add(1, Ordering::AcqRel);

    let menu_win = if let Some(existing) = app.get_webview_window("menu") {
        existing
    } else {
        let creating_flag = app.state::<AppState>().menu_creating.clone();
        if creating_flag
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(());
        }
        let _reset_guard = ResetFlag(creating_flag);

        // Re-check after acquiring creation guard in case a concurrent call just finished.
        if let Some(existing) = app.get_webview_window("menu") {
            existing
        } else {
            let use_transparent = true;

            let created = match tauri::WebviewWindowBuilder::new(
                &app,
                "menu",
                tauri::WebviewUrl::App("menu.html".into()),
            )
            .title("KuroCat Menu")
            .inner_size(lw, lh)
            .decorations(false)
            .resizable(false)
            .transparent(use_transparent)
            .shadow(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .visible(false)
            .build()
            {
                Ok(w) => {
                    w
                }
                Err(err) => {
                    eprintln!("[kurocat] open_context_menu: failed to build menu window: {err}");
                    return Err(err.to_string());
                }
            };

            let app_ev = app.clone();
            created.on_window_event(move |event| match event {
                tauri::WindowEvent::Focused(false) => {
                    let state = app_ev.state::<AppState>();
                    let elapsed = state.menu_opened_at.lock().unwrap().elapsed();
                    if elapsed >= Duration::from_millis(360) {
                        if let Some(w) = app_ev.get_webview_window("menu") {
                            let _ = w.hide();
                        }
                        state.menu_open.store(false, Ordering::Relaxed);
                        schedule_side_menu_idle_destroy(app_ev.clone());
                    }
                }
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    api.prevent_close();
                    if let Some(w) = app_ev.get_webview_window("menu") {
                        let _ = w.hide();
                    }
                    app_ev
                        .state::<AppState>()
                        .menu_open
                        .store(false, Ordering::Relaxed);
                    schedule_side_menu_idle_destroy(app_ev.clone());
                }
                _ => {}
            });
            created
        }
    };

    let state = app.state::<AppState>();
    *state.menu_opened_at.lock().unwrap() = Instant::now();
    state.menu_open.store(true, Ordering::Relaxed);

    let _ = menu_win.set_size(Size::Logical(LogicalSize::new(lw, lh)));
    let _ = menu_win.set_position(PhysicalPosition::new(mx, my));
    let _ = menu_win.set_always_on_top(true);
    let _ = menu_win.show();
    let _ = menu_win.set_focus();
    let _ = app.emit("kuro-menu-opened", ());
    Ok(())
}

/// Opens (or focuses) the Cat Studio window. `cat_id` = cat to edit; `None` = create a new cat.
/// Async for the same reason as `open_context_menu`: building a window inside a sync command deadlocks.
#[tauri::command]
async fn open_cat_studio(app: AppHandle, cat_id: Option<String>) -> Result<(), String> {
    close_context_menu(app.clone());
    let cat_id = cat_id.map(|id| sanitize_cat_id(&id));
    if let Some(existing) = app.get_webview_window("studio") {
        let _ = app.emit_to("studio", "kuro-studio-load", cat_id);
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }
    let url = match &cat_id {
        Some(id) => format!("studio.html?cat={id}"),
        None => "studio.html".to_string(),
    };
    let win = tauri::WebviewWindowBuilder::new(&app, "studio", tauri::WebviewUrl::App(url.into()))
        .title("Cat Studio")
        .inner_size(720.0, 520.0)
        .resizable(false)
        .decorations(true)
        .transparent(false)
        .center()
        .build()
        .map_err(|e| e.to_string())?;
    let _ = win.set_focus();
    Ok(())
}

#[tauri::command]
fn close_context_menu(app: AppHandle) {
    if let Some(menu_win) = app.get_webview_window("menu") {
        let _ = menu_win.hide();
    }
    app.state::<AppState>()
        .menu_open
        .store(false, Ordering::Relaxed);
    schedule_side_menu_idle_destroy(app);
}

#[tauri::command]
fn open_tail_picker_from_menu(app: AppHandle) {
    close_context_menu(app.clone());
    set_pet_visible(&app, true);
    let _ = app.emit("kuro-open-tail-picker", ());
}

pub(crate) fn trigger_treat_feed_internal(app: &AppHandle, flavor: Option<String>) {
    close_context_menu(app.clone());
    let state = app.state::<AppState>();
    let resolved_flavor = {
        let mut s = state.settings.lock().unwrap();
        if s.cat_breed == "dafeiyu" {
            state.treat_active.store(false, Ordering::Relaxed);
            return;
        }
        if let Some(f) = flavor {
            s.treat_flavor = config::normalize_treat_flavor(&f);
            save_settings(&s);
            let _ = app.emit("kuro-settings", s.clone());
        }
        s.treat_flavor.clone()
    };
    if !state.paused_guard.load(Ordering::Relaxed) {
        set_pet_visible(app, true);
    }
    state.treat_active.store(true, Ordering::Relaxed);
    let _ = app.emit(
        "kuro-treat-feed",
        serde_json::json!({ "action": "start", "flavor": resolved_flavor }),
    );
}

#[tauri::command]
fn start_treat_feed_from_menu(app: AppHandle, flavor: Option<String>) {
    trigger_treat_feed_internal(&app, flavor);
}

#[tauri::command]
fn set_treat_active(state: State<'_, AppState>, active: bool) {
    state.treat_active.store(active, Ordering::Relaxed);
}

#[tauri::command]
fn record_treat_fed(
    app: AppHandle,
    state: State<'_, AppState>,
    flavor: Option<String>,
) -> AppSettings {
    let updated = {
        let mut s = state.settings.lock().unwrap();
        if let Some(f) = flavor {
            s.treat_flavor = config::normalize_treat_flavor(&f);
        }
        s.treat_fed_count = s.treat_fed_count.saturating_add(1);
        save_settings(&s);
        s.clone()
    };
    let _ = app.emit("kuro-settings", updated.clone());
    updated
}

#[tauri::command]
fn preview_scale(app: AppHandle, scale: f64) {
    let clamped = scale.clamp(0.20, 1.50);
    let _ = app.emit("kuro-scale-preview", clamped);
}

#[tauri::command]
fn preview_opacity(app: AppHandle, opacity: f64) {
    let clamped = config::normalize_opacity(opacity);
    let _ = app.emit("kuro-opacity-preview", clamped);
}

#[tauri::command]
fn preview_sound_volume(app: AppHandle, volume: f64, muted: bool) {
    let clamped = config::normalize_sound_volume(volume);
    let _ = app.emit(
        "kuro-volume-preview",
        serde_json::json!({ "volume": clamped, "muted": muted }),
    );
}

#[tauri::command]
fn get_obs_url(state: State<'_, AppState>) -> String {
    let port = state.settings.lock().unwrap().obs_port;
    obs::obs_url(port)
}

#[tauri::command]
fn broadcast_pet_interaction(
    app: AppHandle,
    payload: serde_json::Value,
    exclude_main: Option<bool>,
) {
    obs::broadcast_pet_interaction(&payload);
    if exclude_main.unwrap_or(false) {
        if let Some(live) = app.get_webview_window("live") {
            let _ = live.emit("kuro-pet-interaction", &payload);
        }
    } else {
        let _ = app.emit("kuro-pet-interaction", &payload);
    }
}

#[tauri::command]
fn trigger_pet_emotion(app: AppHandle, emotion: String) {
    let clean = match emotion.trim().to_ascii_lowercase().as_str() {
        "happy" | "pet" => "happy",
        "angry" | "cross" => "angry",
        "boop" | "sneeze" => "boop",
        "chin" | "heart" | "hearts" => "chin",
        "dizzy" => "dizzy",
        "sleep" | "nap" => "sleep",
        "curious" => "curious",
        "wake" | "reset" => "wake",
        _ => return,
    };
    let payload = serde_json::json!({
        "kind": "emotion",
        "emotion": clean,
        "source": "menu",
    });
    obs::broadcast_pet_interaction(&payload);
    let _ = app.emit("kuro-pet-interaction", payload);
}

#[tauri::command]
fn set_menu_open(state: State<'_, AppState>, open: bool) {
    state.menu_open.store(open, Ordering::Relaxed);
}

#[tauri::command]
fn set_tail_picker_bounds(state: State<'_, AppState>, bounds: Option<TailPickerBounds>) {
    *state.tail_picker_bounds.lock().unwrap() = bounds;
}

#[tauri::command]
fn save_tail_picker_selection(
    app: AppHandle,
    state: State<'_, AppState>,
    key_ids: Vec<String>,
) -> Result<AppSettings, String> {
    let updated = {
        let mut settings = state.settings.lock().unwrap();
        let mut updated = settings.clone();
        updated.tail_key_mode = "custom".to_string();
        updated.tail_key_ids = normalize_tail_key_ids(&key_ids);
        try_save_settings(&updated).map_err(|error| {
            crate::i18n::tf(&updated.language, "native.tail_save_failed", &[("err", error.to_string())])
        })?;
        *settings = updated.clone();
        updated
    };
    let _ = app.emit("kuro-settings", updated.clone());
    Ok(updated)
}

#[cfg(target_os = "macos")]
static MACOS_NATIVE_DRAG_ACTIVE: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "macos")]
static MACOS_FALLBACK_FINALIZED: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "macos")]
struct MacosDragGuard {
    dragging: Arc<AtomicBool>,
    app: Option<AppHandle>,
}

#[cfg(target_os = "macos")]
impl Drop for MacosDragGuard {
    fn drop(&mut self) {
        if let Some(app) = self.app.take() {
            let _ = app.emit("kuro-native-drag", false);
        }
        self.dragging.store(false, Ordering::Release);
        MACOS_NATIVE_DRAG_ACTIVE.store(false, Ordering::Release);
    }
}

/// Native 120Hz AppKit drag loop for macOS (#59):
/// Drives `NSWindow::setFrameOrigin:` directly from CoreGraphics cursor & left-button state
/// (`CGEventCreate`/`CGEventGetLocation` + `CGEventSourceButtonState`, requiring zero
/// Accessibility/Input Monitoring permissions). Bypasses `performWindowDragWithEvent:`, which
/// silently fails when WebKit delivers `mousedown` asynchronously or when an Accessory/unfocused
/// borderless window loses `[NSApp currentEvent]`.
#[cfg(target_os = "macos")]
fn run_macos_native_drag(app: AppHandle, initial_cursor_pts: Option<(f64, f64)>) -> bool {
    let from_fallback = initial_cursor_pts.is_some();
    if MACOS_NATIVE_DRAG_ACTIVE
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        // If JS `start_pet_drag` arrived right after the unfocused hit-test fallback already
        // claimed this drag, wait until the active drag finishes and return `true` so JS never
        // falls back to broken `getCurrentWindow().startDragging()`.
        if !from_fallback {
            while MACOS_NATIVE_DRAG_ACTIVE.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(8));
            }
            return true;
        }
        return false;
    }

    MACOS_FALLBACK_FINALIZED.store(false, Ordering::Release);
    let (dragging_flag, paused_guard, peek_edge_state, peek_preview_state) = {
        let state = app.state::<AppState>();
        (
            state.dragging.clone(),
            state.paused_guard.clone(),
            state.peek_edge.clone(),
            state.peek_preview_edge.clone(),
        )
    };
    dragging_flag.store(true, Ordering::Release);
    let mut guard = MacosDragGuard {
        dragging: dragging_flag,
        app: None,
    };

    let Some((start_cx, start_cy)) =
        initial_cursor_pts.or_else(input_hook::macos_hook::cursor_pos_points)
    else {
        return false;
    };
    let Some(snap) = macos_window::drag_snapshot(&app) else {
        return false;
    };
    if snap.width <= 0.0 || snap.height <= 0.0 {
        return false;
    }

    if from_fallback {
        guard.app = Some(app.clone());
        let _ = app.emit("kuro-native-drag", true);
    }

    // Record whether this drag is pulling the pet OUT of an existing left/right peek edge,
    // and immediately clear `peek_edge` so we never immediately re-snap back onto that same edge.
    let pulled_from_edge: &'static str = peek_edge_state
        .lock()
        .map(|mut g| {
            let prev = match g.as_str() {
                "left" => "left",
                "right" => "right",
                _ => "none",
            };
            *g = "none".to_string();
            prev
        })
        .unwrap_or("none");
    if pulled_from_edge != "none" {
        let _ = app.emit("kuro-peek-edge", "none");
    }
    if let Ok(mut g) = peek_preview_state.lock() {
        *g = "none".to_string();
    }

    let screen_pairs: Vec<((f64, f64, f64, f64), (f64, f64, f64, f64))> = snap
        .screens
        .iter()
        .map(|s| (s.frame, s.visible_frame))
        .collect();
    let fallback_vis = (
        snap.min_x,
        snap.min_y,
        (snap.max_x - snap.min_x + snap.width).max(320.0),
        (snap.max_y - snap.min_y + snap.height).max(240.0),
    );

    let bounds = (snap.min_x, snap.max_x, snap.min_y, snap.max_y);
    let mut last_x = snap.origin_x;
    let mut last_y = snap.origin_y;
    let mut none_streak: u8 = 0;
    let mut candidate_edge: &'static str = "none";
    let mut candidate_since = Instant::now();
    let mut emitted_preview: &'static str = "none";
    let mut suppress_edge: &'static str = pulled_from_edge;

    while input_hook::macos_hook::is_left_mouse_down() {
        if paused_guard.load(Ordering::Relaxed) {
            break;
        }
        if let Some((cur_x, cur_y)) = input_hook::macos_hook::cursor_pos_points() {
            none_streak = 0;
            let (nx, ny) = macos_drag_target_origin(
                (snap.origin_x, snap.origin_y),
                (start_cx, start_cy),
                (cur_x, cur_y),
                bounds,
            );
            if (nx - last_x).abs() >= 0.5 || (ny - last_y).abs() >= 0.5 {
                last_x = nx;
                last_y = ny;
                macos_window::set_window_origin(&app, nx, ny);
            }

            // Live corner-safe edge peek preview in AppKit logical points with 200ms dwell!
            let (ak_cx, ak_cy) = macos_quartz_to_appkit_point(cur_x, cur_y, snap.primary_height);
            let active_vis =
                macos_active_visible_frame(&screen_pairs, ak_cx, ak_cy).unwrap_or(fallback_vis);
            let detected_edge = detect_corner_safe_peek_edge(
                ak_cx.round() as i32,
                ak_cy.round() as i32,
                last_x.round() as i32,
                last_y.round() as i32,
                snap.width.round() as i32,
                snap.height.round() as i32,
                active_vis.0.round() as i32,
                active_vis.1.round() as i32,
                active_vis.2.round() as i32,
                active_vis.3.round() as i32,
            );
            if suppress_edge != "none" && detected_edge == "none" {
                suppress_edge = "none";
            }
            let raw_edge = if suppress_edge != "none" && detected_edge == suppress_edge {
                "none"
            } else {
                detected_edge
            };

            if raw_edge == "none" {
                candidate_edge = "none";
                if emitted_preview != "none" {
                    emitted_preview = "none";
                    if let Ok(mut g) = peek_preview_state.lock() {
                        *g = "none".to_string();
                    }
                    let _ = app.emit("kuro-peek-preview", "none");
                }
            } else {
                if raw_edge != candidate_edge {
                    candidate_edge = raw_edge;
                    candidate_since = Instant::now();
                }
                if emitted_preview != raw_edge
                    && candidate_since.elapsed() >= Duration::from_millis(200)
                {
                    emitted_preview = raw_edge;
                    if let Ok(mut g) = peek_preview_state.lock() {
                        *g = raw_edge.to_string();
                    }
                    let _ = app.emit("kuro-peek-preview", raw_edge);
                }
            }
        } else {
            none_streak = none_streak.saturating_add(1);
            if none_streak >= 10 {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(8));
    }

    if from_fallback {
        let _ = finalize_peek_edge_for_app(&app);
        MACOS_FALLBACK_FINALIZED.store(true, Ordering::Release);
    }
    drop(guard);
    save_window_pos(app);
    true
}

#[tauri::command]
fn set_dragging(state: State<'_, AppState>, dragging: bool) {
    #[cfg(target_os = "macos")]
    if !dragging && MACOS_NATIVE_DRAG_ACTIVE.load(Ordering::Acquire) {
        return;
    }
    state.dragging.store(dragging, Ordering::Release);
}

fn clear_peek_state(app: &AppHandle) {
    let state = app.state::<AppState>();
    if let Ok(mut guard) = state.peek_preview_edge.lock() {
        *guard = "none".to_string();
    }
    if let Ok(mut guard) = state.peek_edge.lock() {
        *guard = "none".to_string();
    }
    let _ = app.emit("kuro-peek-preview", "none");
    let _ = app.emit("kuro-peek-edge", "none");
}

#[tauri::command]
fn set_peek_edge(app: AppHandle, state: State<'_, AppState>, edge: String) {
    let clean = match edge.as_str() {
        "left" | "right" => edge,
        _ => "none".to_string(),
    };
    if let Ok(mut guard) = state.peek_preview_edge.lock() {
        *guard = "none".to_string();
    }
    if let Ok(mut guard) = state.peek_edge.lock() {
        *guard = clean.clone();
    }
    let _ = app.emit("kuro-peek-preview", "none");
    let _ = app.emit("kuro-peek-edge", clean);
}

/// Corner-safe screen-edge peek intent detector (left/right vertical edges only):
/// - Parking the cat neatly in any of the 4 monitor corners (120px/pt corner safe zone) or along
///   the top/bottom edges NEVER triggers peek.
/// - Entering peek along the middle vertical band requires deliberately pushing the cat deep past
///   the LEFT or RIGHT edge (>=24%) OR pinning the cursor itself flush against that outer side edge
///   (<=8px/pt) with a mild push (>=8%).
/// - Axis-symmetric in Y, so it works identically in Windows/Linux Y-down physical pixels and
///   macOS AppKit Y-up logical points when all arguments share the same coordinate space.
#[allow(clippy::too_many_arguments)]
fn detect_corner_safe_peek_edge(
    cursor_x: i32,
    cursor_y: i32,
    win_x: i32,
    _win_y: i32,
    win_w: i32,
    _win_h: i32,
    wx: i32,
    wy: i32,
    ww: i32,
    wh: i32,
) -> &'static str {
    let wr = wx + ww;
    let wb = wy + wh;

    let left_push = wx - win_x;
    let right_push = (win_x + win_w) - wr;

    let deep_side = ((win_w as f64) * 0.24).round() as i32;
    let mild_side = ((win_w as f64) * 0.08).round() as i32;

    let cursor_at_left = cursor_x <= wx + 8;
    let cursor_at_right = cursor_x >= wr - 8;

    // 120px/pt Corner Safe Zone: any of the four monitor corners is reserved for normal parking
    // and never triggers side-edge peek.
    let corner_guard = 120;
    let near_left = cursor_x - wx < corner_guard;
    let near_right = wr - cursor_x < corner_guard;
    let near_top = cursor_y - wy < corner_guard;
    let near_bottom = wb - cursor_y < corner_guard;
    let in_corner_zone = (near_left || near_right) && (near_top || near_bottom);

    if in_corner_zone {
        return "none";
    }

    if (cursor_at_left && left_push >= mild_side) || left_push >= deep_side {
        return "left";
    }
    if (cursor_at_right && right_push >= mild_side) || right_push >= deep_side {
        return "right";
    }
    "none"
}

/// Shared post-drag Edge-Peek finalizer:
/// - On Windows & macOS, honors the exact live WYSIWYG preview state shown right before mouse-up
///   and snaps flush to the active monitor's work-area edge (physical px on Windows; AppKit logical
///   points via `macos_window::set_window_origin` on macOS — zero Retina 2x mixup).
/// - On Linux, evaluates `detect_linux_edge_peek_after_drag` with live cursor coordinates to handle
///   both unclamped and clamping X11/Wayland WMs cleanly.
fn finalize_peek_edge_for_app(app: &AppHandle) -> String {
    let state = app.state::<AppState>();
    let previewed = state
        .peek_preview_edge
        .lock()
        .map(|mut g| {
            let v = g.clone();
            *g = "none".to_string();
            v
        })
        .unwrap_or_else(|_| "none".to_string());
    let _ = app.emit("kuro-peek-preview", "none");

    #[cfg(target_os = "macos")]
    let detected = {
        let detected = previewed;
        if detected == "left" || detected == "right" {
            if let Some(snap) = macos_window::drag_snapshot(app) {
                let screen_pairs: Vec<((f64, f64, f64, f64), (f64, f64, f64, f64))> = snap
                    .screens
                    .iter()
                    .map(|s| (s.frame, s.visible_frame))
                    .collect();
                let win_cx = snap.origin_x + snap.width * 0.5;
                let win_cy = snap.origin_y + snap.height * 0.5;
                if let Some(vis) = macos_active_visible_frame(&screen_pairs, win_cx, win_cy) {
                    if let Some((sx, sy)) = macos_peek_snap_origin(
                        &detected,
                        snap.origin_y,
                        snap.width,
                        snap.height,
                        vis,
                    ) {
                        macos_window::set_window_origin(app, sx, sy);
                    }
                }
            }
        }
        detected
    };

    if let Ok(mut guard) = state.peek_edge.lock() {
        *guard = detected.clone();
    }
    let _ = app.emit("kuro-peek-edge", detected.clone());
    detected
}

#[tauri::command]
fn sync_peek_edge_after_drag(app: AppHandle) -> String {
    #[cfg(target_os = "macos")]
    if MACOS_FALLBACK_FINALIZED.swap(false, Ordering::AcqRel) {
        return app
            .state::<AppState>()
            .peek_edge
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "none".to_string());
    }
    finalize_peek_edge_for_app(&app)
}

/// Native 120Hz unclamped pointer drag on Windows and macOS:
/// - Windows: bypasses `WM_NCLBUTTONDOWN(HTCAPTION)` so Aero Snap never fights the user and
///   transparent headspace above the cat's ears can slide cleanly above `y = 0`. Honors
///   `SM_SWAPBUTTON` + `WH_MOUSE_LL`, and returns `false` if native button polling cannot engage
///   so the frontend falls back to `startDragging()`.
/// - macOS: bypasses `performWindowDragWithEvent:` (broken under Accessory + unfocused borderless
///   windows / async WebKit IPC on modern macOS, #59) via CoreGraphics + `NSWindow::setFrameOrigin:`.
/// Returns `true` when handled natively; `false` on other platforms so the frontend falls back
/// to Tauri's `startDragging()`.
#[tauri::command]
async fn start_pet_drag(app: AppHandle) -> bool {
    #[cfg(target_os = "macos")]
    {
        tauri::async_runtime::spawn_blocking(move || run_macos_native_drag(app, None))
            .await
            .unwrap_or(false)
    }
}

/// On Linux, `gtk::Window::begin_move_drag` (`startDragging()`) returns immediately (~1ms)
/// before the user actually releases the mouse button. This command blocks until X11 `Button1Mask`
/// is released while running the same `pulled_from_edge` suppression + 200ms dwell live
/// `kuro-peek-preview` loop used on Windows and macOS. Returns `false` on pure Wayland without X11
/// so the frontend can fall back to awaiting `mouseUp`.
#[tauri::command]
fn set_update_banner_open(state: State<'_, AppState>, open: bool) {
    state.update_banner_open.store(open, Ordering::Relaxed);
}

#[tauri::command]
fn get_app_version() -> String {
    updater::CURRENT_VERSION.to_string()
}

#[tauri::command]
fn get_cached_update_info() -> Option<updater::UpdateInfo> {
    updater::get_cached_update_info()
}

#[tauri::command]
async fn check_for_update() -> Result<updater::UpdateInfo, String> {
    tauri::async_runtime::spawn_blocking(updater::check_latest_update)
        .await
        .map_err(|e| crate::i18n::uif("native.upd_task_check_failed", &[("err", e.to_string())]))?
}

#[tauri::command]
async fn install_update(app: AppHandle, info: updater::UpdateInfo) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || updater::perform_update_install(&app, info))
        .await
        .map_err(|e| crate::i18n::uif("native.upd_task_install_failed", &[("err", e.to_string())]))?
}

#[tauri::command]
fn open_release_page(url: String) {
    updater::open_url_in_browser(&url);
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct AdminStatus {
    mac_input_diag: bool,
}

#[tauri::command]
fn get_admin_status() -> AdminStatus {
    #[cfg(target_os = "macos")]
    {
        AdminStatus {
            mac_input_diag: true,
        }
    }
}

#[tauri::command]
fn diagnose_macos_input() {
    #[cfg(target_os = "macos")]
    {
        std::thread::spawn(|| {
            input_hook::macos_hook::show_macos_diagnostics_dialog();
        });
    }
}

#[tauri::command]
#[cfg(target_os = "macos")]
fn save_window_pos(app: AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(win) = handle.get_webview_window("main") else {
            return;
        };
        let Ok(position) = win.outer_position() else {
            return;
        };
        let state = handle.state::<AppState>();
        let unpinned = {
            let mut settings = state.settings.lock().unwrap();
            let unpinned = settings
                .display_id
                .as_deref()
                .is_some_and(|id| !macos_window::is_at_display_corner(&win, id));
            if unpinned {
                settings.display_id = None;
            }
            settings.x = Some(position.x);
            settings.y = Some(position.y);
            save_settings(&settings);
            unpinned.then(|| settings.clone())
        };
        if let Some(settings) = unpinned {
            let _ = macos_window::refresh_menu(&handle);
            let _ = handle.emit("kuro-settings", settings);
        }
    });
}

#[tauri::command]
fn reset_position(app: AppHandle) {
    reset_window_position(&app);
}

#[tauri::command]
fn get_pause_hotkey_status() -> String {
    input_hook::pause_hotkey_status().to_string()
}

#[tauri::command]
fn quit_app(app: AppHandle) {
    shutdown_pet_windows();
    if let Some(w) = app.get_webview_window("live") {
        let _ = w.destroy();
    }
    app.exit(0);
}

pub fn apply_breed_and_save(app: &AppHandle, breed: &str) {
    let clean = sanitize_cat_id(breed);
    let normalized = if cat_exists(&clean) {
        clean
    } else {
        "black".to_string()
    };
    let state = app.state::<AppState>();
    let updated = {
        let mut s = state.settings.lock().unwrap();
        s.cat_breed = normalized;
        save_settings(&s);
        s.clone()
    };
    let _ = app.emit("kuro-settings", updated);
}

pub fn reload_and_emit_all(app: &AppHandle) {
    let cats = all_cats();
    let state = app.state::<AppState>();

    let (
        disk_settings,
        size_changed,
        top_changed,
        display_changed,
        hide_pet_changed,
        live_needs_sync,
        lang_changed,
    ) = {
        let mut s = state.settings.lock().unwrap();
        let disk_settings = load_settings();
        let sc = (s.scale - disk_settings.scale).abs() > 0.01
            || s.keyboard_layout != disk_settings.keyboard_layout;
        let tc = s.always_on_top != disk_settings.always_on_top
            || s.yield_on_fullscreen != disk_settings.yield_on_fullscreen;
        let hpc = should_hide_desktop_pet(&s) != should_hide_desktop_pet(&disk_settings);
        let lns = s.live_capture_enabled != disk_settings.live_capture_enabled
            || (disk_settings.live_capture_enabled
                && s.keyboard_layout != disk_settings.keyboard_layout);
        let lc = s.language != disk_settings.language;
        #[cfg(target_os = "macos")]
        let display_changed = s.display_id != disk_settings.display_id;
        *s = disk_settings.clone();
        (disk_settings, sc, tc, display_changed, hpc, lns, lc)
    };
    state
        .mcp_enabled
        .store(disk_settings.mcp_enabled, Ordering::Relaxed);
    input_hook::set_expression_hotkeys_enabled(disk_settings.expression_hotkeys);
    input_hook::set_pause_hotkey(&disk_settings.pause_hotkey);
    obs::sync_obs_server(app, disk_settings.obs_enabled, disk_settings.obs_port);
    if live_needs_sync
        || (disk_settings.live_capture_enabled && app.get_webview_window("live").is_none())
    {
        sync_live_capture_window(
            app,
            disk_settings.live_capture_enabled,
            &disk_settings.keyboard_layout,
        );
    }
    if hide_pet_changed && !state.paused_guard.load(Ordering::Relaxed) {
        set_pet_visible(app, !should_hide_desktop_pet(&disk_settings));
    }
    tray::sync_checkmarks(&disk_settings);
    if lang_changed {
        tray::refresh_tray_language(app);
    } else {
        tray::refresh_tray_menu(app);
    }

    if top_changed {
        set_pet_always_on_top(app, disk_settings.always_on_top);
    }
    #[cfg(target_os = "macos")]
    if display_changed {
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            macos_window::restore_pinned_position(&handle);
            let _ = macos_window::refresh_menu(&handle);
        });
    }
    if let Some(win) = app.get_webview_window("main") {
        if size_changed {
            let _ = resize_window_anchored_bottom_right(
                &win,
                &disk_settings.keyboard_layout,
                disk_settings.scale,
            );
        }
    }

    let _ = app.emit("kuro-cats", cats);
    let _ = app.emit("kuro-settings", disk_settings);
}

fn file_mtime(path: &std::path::Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

fn start_storage_watcher(app: AppHandle) {
    std::thread::spawn(move || {
        let c_path = cats_path();
        let s_path = config_path();
        let mut last_cats_m = file_mtime(&c_path);
        let mut last_settings_m = file_mtime(&s_path);

        loop {
            std::thread::sleep(Duration::from_millis(400));
            let cur_c = file_mtime(&c_path);
            let cur_s = file_mtime(&s_path);
            if cur_c != last_cats_m || cur_s != last_settings_m {
                last_cats_m = cur_c;
                last_settings_m = cur_s;
                reload_and_emit_all(&app);
            }
        }
    });
}

pub fn apply_scale_and_save(app: &AppHandle, scale: f64) {
    let clamped = scale.clamp(0.20, 1.50);
    let state = app.state::<AppState>();
    let layout = { state.settings.lock().unwrap().keyboard_layout.clone() };
    let new_pos = app
        .get_webview_window("main")
        .and_then(|win| resize_window_anchored_bottom_right(&win, &layout, clamped));
    let updated = {
        let mut s = state.settings.lock().unwrap();
        s.scale = clamped;
        if let Some((nx, ny)) = new_pos {
            s.x = Some(nx);
            s.y = Some(ny);
        }
        save_settings(&s);
        s.clone()
    };
    let _ = app.emit("kuro-settings", updated);
}

pub fn apply_keyboard_layout_and_save(app: &AppHandle, layout: &str) {
    let normalized = normalize_keyboard_layout(layout);
    let state = app.state::<AppState>();
    let cur_scale = { state.settings.lock().unwrap().scale };
    let new_pos = app
        .get_webview_window("main")
        .and_then(|win| resize_window_anchored_bottom_right(&win, &normalized, cur_scale));
    let updated = {
        let mut s = state.settings.lock().unwrap();
        s.keyboard_layout = normalized;
        if let Some((nx, ny)) = new_pos {
            s.x = Some(nx);
            s.y = Some(ny);
        }
        save_settings(&s);
        s.clone()
    };
    if updated.live_capture_enabled {
        sync_live_capture_window(app, true, &updated.keyboard_layout);
    }
    let _ = app.emit("kuro-settings", updated);
}

pub fn apply_keyboard_orientation_and_save(app: &AppHandle, orientation: &str) {
    let normalized = normalize_keyboard_orientation(orientation);
    let state = app.state::<AppState>();
    let updated = {
        let mut s = state.settings.lock().unwrap();
        s.keyboard_orientation = normalized;
        save_settings(&s);
        s.clone()
    };
    let _ = app.emit("kuro-settings", updated);
}

pub fn apply_tail_key_mode_and_save(app: &AppHandle, mode: &str) {
    let normalized = normalize_tail_key_mode(mode);
    let state = app.state::<AppState>();
    let updated = {
        let mut s = state.settings.lock().unwrap();
        s.tail_key_mode = normalized;
        save_settings(&s);
        s.clone()
    };
    let _ = app.emit("kuro-settings", updated);
}

#[cfg(target_os = "macos")]
pub fn reset_window_position(app: &AppHandle) {
    clear_peek_state(app);
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(win) = handle.get_webview_window("main") else {
            return;
        };
        let state = handle.state::<AppState>();
        let mut settings = state.settings.lock().unwrap();
        if macos_window::place(&win, settings.display_id.as_deref()) {
            if let Ok(position) = win.outer_position() {
                settings.x = Some(position.x);
                settings.y = Some(position.y);
                save_settings(&settings);
            }
        }
    });
}

#[cfg(target_os = "macos")]
fn get_cursor_pos(scale_factor: f64) -> Option<(i32, i32)> {
    input_hook::macos_hook::cursor_pos_points().map(|(x, y)| {
        (
            (x * scale_factor).round() as i32,
            (y * scale_factor).round() as i32,
        )
    })
}

fn is_over_interactive_silhouette(rx: f64, ry: f64, layout: &str, peek_edge: &str) -> (bool, bool) {
    if peek_edge == "left" {
        let dx = (rx - 0.16) / 0.28;
        let dy = (ry - 0.50) / 0.34;
        let over_head = (dx * dx + dy * dy) <= 1.0;
        return (over_head, over_head);
    }
    if peek_edge == "right" {
        let dx = (rx - 0.84) / 0.28;
        let dy = (ry - 0.50) / 0.34;
        let over_head = (dx * dx + dy * dy) <= 1.0;
        return (over_head, over_head);
    }

    // Cat body/head oval centered around (0.48, 0.49) for 65%, (0.495, 0.49) for 98, or (0.51, 0.49) for 108
    let (cat_cx, cat_rx) = match layout {
        "108" => (0.51, 0.21),
        "98" => (0.495, 0.23),
        _ => (0.48, 0.25),
    };
    let dx_cat = (rx - cat_cx) / cat_rx;
    let dy_cat = (ry - 0.49) / 0.27;
    let over_cat = (dx_cat * dx_cat + dy_cat * dy_cat) <= 1.0;

    // Tail curve extending to the right of the cat's hip (covering full 2D & 3D resting/swaying tail tips!)
    let over_tail = match layout {
        "108" => rx >= 0.60 && rx <= 0.92 && ry >= 0.38 && ry <= 0.75,
        "98" => rx >= 0.60 && rx <= 0.94 && ry >= 0.38 && ry <= 0.75,
        _ => rx >= 0.60 && rx <= 0.96 && ry >= 0.38 && ry <= 0.75,
    };

    // Keyboard & mouse lower area
    let over_desk = match layout {
        "108" => rx >= 0.04 && rx <= 0.96 && ry >= 0.65 && ry <= 0.95,
        "98" => rx >= 0.05 && rx <= 0.96 && ry >= 0.65 && ry <= 0.94,
        _ => rx >= 0.06 && rx <= 0.95 && ry >= 0.65 && ry <= 0.94,
    };

    (over_cat || over_tail || over_desk, over_cat)
}

fn tail_picker_captures_cursor(
    bounds: Option<TailPickerBounds>,
    rx: f64,
    ry: f64,
    allow_keyboard: bool,
) -> bool {
    let Some(bounds) = bounds else {
        return false;
    };
    let contains = |[left, top, right, bottom]: [f64; 4]| {
        (left..=right).contains(&rx) && (top..=bottom).contains(&ry)
    };
    if contains(bounds.toolbar) || (allow_keyboard && contains(bounds.keyboard)) {
        return true;
    }

    let [left, top, right, bottom] = bounds.close_button;
    let radius_x = (right - left) * 0.5;
    let radius_y = (bottom - top) * 0.5;
    // The close button is circular in screen pixels, with separate radii in normalized space.
    radius_x > 0.0
        && radius_y > 0.0
        && ((rx - left - radius_x) / radius_x).powi(2)
            + ((ry - top - radius_y) / radius_y).powi(2)
            <= 1.0
}

#[cfg(test)]
mod tail_picker_hit_tests {
    use super::{tail_picker_captures_cursor, TailPickerBounds};

    #[test]
    fn captures_picker_controls_and_keyboard_only_while_open() {
        let bounds = Some(TailPickerBounds {
            toolbar: [0.05, 0.02, 0.95, 0.16],
            keyboard: [0.13, 0.65, 0.95, 0.91],
            close_button: [0.96, 0.08, 0.995, 0.16],
        });
        assert!(tail_picker_captures_cursor(bounds, 0.87, 0.05, false));
        assert!(tail_picker_captures_cursor(bounds, 0.5, 0.8, true));
        assert!(tail_picker_captures_cursor(bounds, 0.9775, 0.12, true));
        assert!(tail_picker_captures_cursor(bounds, 0.9775, 0.12, false));
        assert!(tail_picker_captures_cursor(bounds, 0.9775, 0.152, false));
        assert!(!tail_picker_captures_cursor(bounds, 0.961, 0.081, true));
        assert!(!tail_picker_captures_cursor(bounds, 0.955, 0.12, true));
        assert!(!tail_picker_captures_cursor(bounds, 0.5, 0.8, false));
        assert!(!tail_picker_captures_cursor(bounds, 0.99, 0.05, true));
        assert!(!tail_picker_captures_cursor(bounds, 0.10, 0.89, true));
        assert!(!tail_picker_captures_cursor(bounds, 0.5, 0.45, true));
        assert!(!tail_picker_captures_cursor(None, 0.87, 0.05, false));
        assert!(!tail_picker_captures_cursor(None, 0.5, 0.8, true));
        assert!(!tail_picker_captures_cursor(None, 0.9775, 0.12, false));
    }
}

/// Ensures the top update/unlock toast pill (up to ~54px tall including top margin)
/// remains clickable even when the pet window is scaled down to 20%-36%.
pub(crate) fn banner_hit_ry_limit(win_log_h: f64) -> f64 {
    (54.0 / win_log_h.max(1.0)).clamp(0.19, 0.55)
}

/// Shared Remote Desktop app detector for macOS (#40 parity with Windows RDP yield).
pub(crate) fn macos_is_remote_desktop_app(bundle_id: &str, localized_name: &str) -> bool {
    let bid = bundle_id.trim().to_ascii_lowercase();
    let name = localized_name.trim().to_ascii_lowercase();
    const RDP_BUNDLES: &[&str] = &[
        "com.microsoft.rdc.macos",
        "com.microsoft.rdc.osx",
        "com.microsoft.rdc.mac",
        "com.apple.screensharing",
        "com.carriez.rustdesk",
        "com.youqu.todesk.mac",
        "tv.parsec.www",
        "com.teamviewer.teamviewer",
        "com.philandro.anydesk",
        "com.realvnc.vncviewer",
        "com.moonlight-stream.moonlight",
        "com.sunlogin.client",
        "com.oray.sunlogin",
        "com.vmware.horizon",
        "com.citrix.receiver",
        "com.citrix.icaclient",
        "com.parallels.desktop.console",
    ];
    if RDP_BUNDLES.iter().any(|p| bid == *p || bid.starts_with(p)) {
        return true;
    }
    matches!(
        name.as_str(),
        "windows app"
            | "microsoft remote desktop"
            | "screen sharing"
            | "屏幕共享"
            | "rustdesk"
            | "todesk"
            | "parsec"
            | "anydesk"
            | "teamviewer"
            | "vnc viewer"
            | "moonlight"
    )
}

fn start_hit_test_loop(
    app: AppHandle,
    settings: Arc<Mutex<AppSettings>>,
    menu_open: Arc<AtomicBool>,
    dragging: Arc<AtomicBool>,
    update_banner_open: Arc<AtomicBool>,
    paused_guard: Arc<AtomicBool>,
) {
    let tail_picker_bounds = app.state::<AppState>().tail_picker_bounds.clone();
    let peek_edge_state = app.state::<AppState>().peek_edge.clone();
    let treat_active = app.state::<AppState>().treat_active.clone();
    std::thread::spawn(move || {
        let mut last_ignore: Option<bool> = None;
        let mut last_cursor: (i32, i32) = (i32::MIN, i32::MIN);
        let mut last_over_cat = false;
        let mut last_inside_pet = false;
        let mut last_alt_override = false;
        let mut last_effective_locked = false;
        let mut last_cursor_emit = Instant::now() - Duration::from_secs(1);
        let mut sleep_ms: u64 = 25;
        #[cfg(target_os = "macos")]
        let mut mac_lbtn_was_down = false;
        #[cfg(target_os = "macos")]
        let mut mac_press_start: Option<(f64, f64)> = None;
        let mut unix_last_rdp_check = Instant::now() - Duration::from_secs(5);
        let mut unix_yielded_rdp = false;

        loop {
            std::thread::sleep(Duration::from_millis(sleep_ms));

            if paused_guard.load(Ordering::Relaxed) {
                #[cfg(target_os = "macos")]
                {
                    mac_press_start = None;
                    mac_lbtn_was_down = true;
                }
                sleep_ms = 120;
                continue;
            }
            let Some(win) = app.get_webview_window("main") else {
                #[cfg(target_os = "macos")]
                {
                    mac_press_start = None;
                    mac_lbtn_was_down = true;
                }
                sleep_ms = 120;
                continue;
            };
            let is_win7_ulw = false;

            #[cfg(target_os = "macos")]
            let cached_mac_geom = if !dragging.load(Ordering::Acquire)
                && !MACOS_NATIVE_DRAG_ACTIVE.load(Ordering::Acquire)
            {
                macos_window_geom_cache()
                    .lock()
                    .ok()
                    .and_then(|g| g.get_fresh(Instant::now(), Duration::from_millis(400)))
            } else {
                None
            };

            let (sf, cached_mac_rect) = {
                #[cfg(target_os = "macos")]
                if let Some(snap) = cached_mac_geom {
                    if !snap.visible {
                        mac_press_start = None;
                        mac_lbtn_was_down = true;
                        sleep_ms = 120;
                        continue;
                    }
                    (
                        snap.scale_factor,
                        Some((snap.x, snap.y, snap.w.max(1) as f64, snap.h.max(1) as f64)),
                    )
                } else {
                    if !win.is_visible().unwrap_or(false) {
                        mac_press_start = None;
                        mac_lbtn_was_down = true;
                        if let Ok(mut g) = macos_window_geom_cache().lock() {
                            g.store_full(false, 1.0, 0, 0, 1, 1, Instant::now());
                        }
                        sleep_ms = 120;
                        continue;
                    }
                    let sf = win.scale_factor().unwrap_or(1.0);
                    let Ok(pos) = win.outer_position() else {
                        continue;
                    };
                    let Ok(size) = win.outer_size() else {
                        continue;
                    };
                    if let Ok(mut g) = macos_window_geom_cache().lock() {
                        g.store_full(
                            true,
                            sf,
                            pos.x,
                            pos.y,
                            size.width,
                            size.height,
                            Instant::now(),
                        );
                    }
                    (
                        sf,
                        Some((
                            pos.x,
                            pos.y,
                            size.width.max(1) as f64,
                            size.height.max(1) as f64,
                        )),
                    )
                }
            };

            let Some((cx, cy)) = get_cursor_pos(sf) else {
                continue;
            };

            let (win_x, win_y, w, h) = if let Some(rect) = cached_mac_rect {
                rect
            } else if is_win7_ulw {
                unreachable!()
            } else {
                {
                    let Ok(pos) = win.outer_position() else {
                        continue;
                    };
                    let Ok(size) = win.outer_size() else {
                        continue;
                    };
                    (pos.x, pos.y, size.width.max(1) as f64, size.height.max(1) as f64)
                }
            };
            let rx = (cx - win_x) as f64 / w;
            let ry = (cy - win_y) as f64 / h;
            let inside = rx >= 0.0 && rx <= 1.0 && ry >= 0.0 && ry <= 1.0;
            let (locked, always_on_top, yield_on_fullscreen, layout_str, cur_scale) = {
                let s = settings.lock().unwrap();
                let layout = match s.keyboard_layout.as_str() {
                    "108" => "108",
                    "98" => "98",
                    _ => "65",
                };
                (
                    s.click_through_locked,
                    s.always_on_top,
                    s.yield_on_fullscreen,
                    layout,
                    s.scale.clamp(0.20, 1.50),
                )
            };
            #[cfg(target_os = "macos")]
            let _ = yield_on_fullscreen;

            let is_menu = menu_open.load(Ordering::Relaxed);
            let picker_bounds = *tail_picker_bounds.lock().unwrap();
            #[cfg(target_os = "macos")]
            let is_drag =
                dragging.load(Ordering::Acquire) || MACOS_NATIVE_DRAG_ACTIVE.load(Ordering::Acquire);
            let is_banner = update_banner_open.load(Ordering::Relaxed);
            let is_treat = treat_active.load(Ordering::Relaxed);

            // Cross-platform #40 Remote Desktop yield for macOS: temporarily drop from
            // `NSStatusWindowLevel` to `NSNormalWindowLevel` while a Remote Desktop client is
            // frontmost so KuroCat never obscures the remote session, then restore promptly.
            #[cfg(target_os = "macos")]
            if always_on_top && !is_menu && picker_bounds.is_none() && !is_drag {
                if unix_last_rdp_check.elapsed() >= Duration::from_millis(450) {
                    unix_last_rdp_check = Instant::now();
                    let rdp_active = macos_window::frontmost_is_remote_desktop();
                    if rdp_active != unix_yielded_rdp {
                        unix_yielded_rdp = rdp_active;
                        macos_window::set_yielded_below_remote_desktop(&win, rdp_active);
                    }
                }
            } else if !always_on_top {
                unix_yielded_rdp = false;
            }
            let alt_override = input_hook::is_alt_pressed();
            let effective_locked = locked && !alt_override;

            // Map window-relative (rx, ry) into exact pet-local (pet_rx, pet_ry),
            // since at small scales (20%..90%) the pet is anchored bottom-right inside a min-safe menu window!
            let (bw, bh) = base_dimensions(layout_str);
            let win_log_w = (w / sf).max(1.0);
            let win_log_h = (h / sf).max(1.0);
            let pet_w_frac = ((bw * cur_scale) / win_log_w).clamp(0.05, 1.0);
            let pet_h_frac = ((bh * cur_scale) / win_log_h).clamp(0.05, 1.0);
            let pet_x0 = 1.0 - pet_w_frac;
            let pet_y0 = 1.0 - pet_h_frac;
            let pet_rx = (rx - pet_x0) / pet_w_frac;
            let pet_ry = (ry - pet_y0) / pet_h_frac;
            let inside_pet = pet_rx >= 0.0 && pet_rx <= 1.0 && pet_ry >= 0.0 && pet_ry <= 1.0;

            let cur_peek = peek_edge_state
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| "none".to_string());
            let (over_interactive, raw_over_cat) = if cur_peek == "left" || cur_peek == "right" {
                if inside {
                    is_over_interactive_silhouette(rx, ry, layout_str, &cur_peek)
                } else {
                    (false, false)
                }
            } else if inside_pet {
                is_over_interactive_silhouette(pet_rx, pet_ry, layout_str, &cur_peek)
            } else {
                (false, false)
            };
            // While click-through is locked (and Alt is not held), suppress petting hover so users
            // aren't misled by squinting eyes when the cat is intentionally click-through.
            let over_cat = if effective_locked { false } else { raw_over_cat };

            let over_banner = is_banner && inside && ry <= banner_hit_ry_limit(win_log_h);
            // The picker lives inside the pet window, unlike the separate side menu.
            let over_tail_picker =
                inside && tail_picker_captures_cursor(picker_bounds, rx, ry, !is_win7_ulw);

            let win_drag_armed = false;

            let should_ignore = if is_drag || win_drag_armed || over_banner || over_tail_picker || is_treat {
                false
            } else if effective_locked {
                true
            } else if is_win7_ulw {
                false
            } else {
                !over_interactive
            };

            if last_ignore != Some(should_ignore) {
                {
                    let _ = win.set_ignore_cursor_events(should_ignore);
                }
                last_ignore = Some(should_ignore);
            } else {
            }

            // macOS unfocused first-click drag fallback (#59):
            // Under ActivationPolicy::Accessory + focus:false, WKWebView may swallow or delay the
            // first left-mouse press when another app is active (`acceptsFirstMouse`). Detect a
            // left-button drag gesture >= 4pt over the interactive pet silhouette directly via
            // CoreGraphics and launch the native drag loop without waiting on WebKit.
            #[cfg(target_os = "macos")]
            {
                let lbtn = input_hook::macos_hook::is_left_mouse_down();
                if is_drag || effective_locked || is_menu || is_banner || is_treat || picker_bounds.is_some() {
                    mac_press_start = None;
                } else if !mac_lbtn_was_down && lbtn {
                    mac_press_start = if over_interactive {
                        input_hook::macos_hook::cursor_pos_points()
                    } else {
                        None
                    };
                } else if lbtn {
                    if let Some((px, py)) = mac_press_start {
                        if !dragging.load(Ordering::Acquire)
                            && !MACOS_NATIVE_DRAG_ACTIVE.load(Ordering::Acquire)
                        {
                            if let Some((cur_x, cur_y)) = input_hook::macos_hook::cursor_pos_points()
                            {
                                if (cur_x - px).hypot(cur_y - py) >= 4.0 {
                                    mac_press_start = None;
                                    let app_for_drag = app.clone();
                                    std::thread::spawn(move || {
                                        let _ = run_macos_native_drag(app_for_drag, Some((px, py)));
                                    });
                                }
                            }
                        } else {
                            mac_press_start = None;
                        }
                    }
                } else {
                    mac_press_start = None;
                }
                mac_lbtn_was_down = lbtn;
            }

            let state_changed = over_cat != last_over_cat
                || inside_pet != last_inside_pet
                || alt_override != last_alt_override
                || effective_locked != last_effective_locked;
            let cursor_moved = last_cursor.0 == i32::MIN
                || (cx - last_cursor.0).abs() > 1
                || (cy - last_cursor.1).abs() > 1;
            let game_now = game_detect::is_game_active();
            let min_emit_gap = if inside_pet {
                Duration::from_millis(30)
            } else if game_now {
                Duration::from_millis(65)
            } else {
                Duration::from_millis(45)
            };

            if state_changed || (cursor_moved && last_cursor_emit.elapsed() >= min_emit_gap) {
                last_cursor = (cx, cy);
                last_over_cat = over_cat;
                last_inside_pet = inside_pet;
                last_alt_override = alt_override;
                last_effective_locked = effective_locked;
                last_cursor_emit = Instant::now();
                let _ = app.emit(
                    "kuro-cursor",
                    WindowCursorInfo {
                        rel_x: pet_rx,
                        rel_y: pet_ry,
                        inside_window: inside_pet,
                        over_cat,
                        alt_override,
                    },
                );
            }

            // Adaptive polling interval: fast 25ms near/over pet window, low-overhead 50-65ms elsewhere!
            let near_window = rx >= -0.15 && rx <= 1.15 && ry >= -0.15 && ry <= 1.15;
            #[cfg(target_os = "macos")]
            let mac_drag_armed = mac_press_start.is_some();
            sleep_ms = if mac_drag_armed || win_drag_armed {
                12
            } else if near_window
                || is_drag
                || is_menu
                || picker_bounds.is_some()
                || alt_override
            {
                25
            } else if game_now {
                65
            } else {
                50
            };
        }
    });
}

fn unix_wait_for_previous_pid_if_requested() -> bool {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    const ESRCH: i32 = 3;

    let mut wait_pid: Option<u32> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--wait-pid" {
            if let Some(pid_str) = args.next() {
                wait_pid = pid_str.parse::<u32>().ok();
            }
        }
    }

    let waited = wait_pid.is_some();
    if let Some(pid) = wait_pid {
        if pid != 0 && pid != std::process::id() && pid <= i32::MAX as u32 {
            let started = Instant::now();
            while started.elapsed() < Duration::from_secs(15) {
                let rc = unsafe { kill(pid as i32, 0) };
                if rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(ESRCH) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    waited
}

fn unix_single_instance_slot() -> &'static Mutex<Option<std::fs::File>> {
    use std::sync::OnceLock;
    static SLOT: OnceLock<Mutex<Option<std::fs::File>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn acquire_single_instance_lock(wait_briefly: bool) -> bool {
    {
        use std::fs::OpenOptions;
        use std::os::unix::io::AsRawFd;

        extern "C" {
            fn flock(fd: i32, operation: i32) -> i32;
        }
        const LOCK_EX: i32 = 2;
        const LOCK_NB: i32 = 4;

        let dir = config::app_data_dir();
        let _ = std::fs::create_dir_all(&dir);
        let lock_path = dir.join("kurocat.lock");
        let (attempts, delay_ms) = if wait_briefly { (80, 100) } else { (6, 60) };
        for i in 0..attempts {
            let Ok(file) = OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .open(&lock_path)
            else {
                return true;
            };
            let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
            if rc == 0 {
                if let Ok(mut guard) = unix_single_instance_slot().lock() {
                    *guard = Some(file);
                }
                return true;
            }
            if i + 1 < attempts {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
        }
        false
    }
}

pub(crate) fn release_single_instance_lock() {
    {
        if let Ok(mut guard) = unix_single_instance_slot().lock() {
            *guard = None;
        }
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LinuxWebkitEnvPlan {
    force_shm: bool,
    disable_dmabuf: bool,
    disable_nv_explicit_sync: bool,
    prefer_x11: bool,
}

/// Decides Linux WebKitGTK & GDK environment defaults before GTK/WebKit initializes.
///
/// Historically setting `WEBKIT_DISABLE_DMABUF_RENDERER=1` unconditionally prevented crashes
/// on NVIDIA/VMs/KylinOS, but on WebKitGTK 2.44+ (including Ubuntu 22.04 LTS security updates
/// 2.46–2.54) it forces transparent overlay windows onto the legacy non-DMABUF backing store,
/// causing persistent animation ghosting/trails (Issue #56, tauri#14924) and blanking/crashes
/// on 2.54+. Instead:
/// - Explicit user/packager env overrides always win.
/// - Healthy Mesa hardware GPUs (Intel/AMD/etc.) keep native DMA-BUF compositing (clean RGBA swap).
/// - NVIDIA / VMs / KylinOS / software GL use `WEBKIT_DMABUF_RENDERER_FORCE_SHM=1` on WebKitGTK
///   >= 2.44 (preserving the modern full-frame swap chain while bypassing hardware DMA-BUF/GBM
///   imports), falling back to `WEBKIT_DISABLE_DMABUF_RENDERER=1` only on WebKitGTK < 2.44.
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
fn select_linux_webkit_env(
    webkit_ver: Option<(u32, u32, u32)>,
    has_explicit_webkit_override: bool,
    has_nv_explicit_sync_override: bool,
    nvidia_driver: bool,
    kylin_or_software_gl: bool,
    has_wayland_display: bool,
    has_x11_display: bool,
    has_gdk_backend_override: bool,
    has_kurocat_wayland_override: bool,
) -> LinuxWebkitEnvPlan {
    let needs_shm_fallback = nvidia_driver || kylin_or_software_gl;
    let supports_force_shm = webkit_ver.map_or(true, |(maj, min, _)| (maj, min) >= (2, 44));

    let (force_shm, disable_dmabuf) = if has_explicit_webkit_override || !needs_shm_fallback {
        (false, false)
    } else if supports_force_shm {
        (true, false)
    } else {
        (false, true)
    };

    let disable_nv_explicit_sync = nvidia_driver && !has_nv_explicit_sync_override;
    let prefer_x11 = has_wayland_display
        && has_x11_display
        && !has_gdk_backend_override
        && !has_kurocat_wayland_override;

    LinuxWebkitEnvPlan {
        force_shm,
        disable_dmabuf,
        disable_nv_explicit_sync,
        prefer_x11,
    }
}

pub fn run() {
    // Emergency CLI escape hatch: launching with `--unlock` clears click-through lock immediately,
    // even if an existing instance is already running (its storage watcher reloads within 400ms).
    let unlock_requested = std::env::args().any(|a| a == "--unlock");
    if unlock_requested {
        let mut s = load_settings();
        if s.click_through_locked {
            s.click_through_locked = false;
            save_settings(&s);
        }
    }

    let wait_briefly = unix_wait_for_previous_pid_if_requested();

    if !acquire_single_instance_lock(wait_briefly) {
        if wait_briefly {
            eprintln!("[kurocat] single-instance lock still occupied after --wait-pid handoff");
        }
        return;
    }

    let is_first_run = !config::config_path().exists();
    let mut initial_settings = load_settings();
    if is_first_run && initial_settings.autostart {
        // Fresh install: enable standard (non-admin, zero-UAC) OS autostart by default and
        // persist settings.json immediately so turning it off later is always remembered.
        if set_autostart(true).is_err() {
            initial_settings.autostart = false;
        }
        save_settings(&initial_settings);
    }
    let settings_arc = Arc::new(Mutex::new(initial_settings.clone()));
    let menu_open = Arc::new(AtomicBool::new(false));
    let menu_creating = Arc::new(AtomicBool::new(false));
    let menu_opened_at = Arc::new(Mutex::new(Instant::now() - Duration::from_secs(10)));
    let dragging = Arc::new(AtomicBool::new(false));
    let mcp_enabled = Arc::new(AtomicBool::new(initial_settings.mcp_enabled));
    let update_banner_open = Arc::new(AtomicBool::new(false));
    let paused_guard = Arc::new(AtomicBool::new(false));

    let settings_for_setup = settings_arc.clone();
    let menu_for_setup = menu_open.clone();
    let drag_for_setup = dragging.clone();
    let mcp_for_setup = mcp_enabled.clone();
    let banner_for_setup = update_banner_open.clone();
    let paused_for_setup = paused_guard.clone();

    let run_result = tauri::Builder::default()
        .manage(AppState {
            settings: settings_arc,
            menu_open,
            tail_picker_bounds: Arc::new(Mutex::new(None)),
            menu_creating,
            live_creating: Arc::new(AtomicBool::new(false)),
            menu_close_gen: Arc::new(AtomicU64::new(0)),
            menu_opened_at,
            dragging,
            mcp_enabled,
            update_banner_open,
            treat_active: Arc::new(AtomicBool::new(false)),
            paused_guard,
            peek_edge: Arc::new(Mutex::new("none".to_string())),
            peek_preview_edge: Arc::new(Mutex::new("none".to_string())),
        })
        .setup(move |app| {
            let handle = app.handle().clone();
            let _ = APP_HANDLE_FOR_SHUTDOWN.set(handle.clone());
            let s = settings_for_setup.lock().unwrap().clone();

            #[cfg(target_os = "macos")]
            {
                let _ = app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            }

            if let Some(win) = app.get_webview_window("main") {
                win.on_window_event(move |event| match event {
                    tauri::WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                        #[cfg(target_os = "macos")]
                        if let Ok(mut g) = macos_window_geom_cache().lock() {
                            g.update_scale_factor(*scale_factor);
                        }
                    }
                    #[cfg(target_os = "macos")]
                    tauri::WindowEvent::Moved(pos) => {
                        if let Ok(mut g) = macos_window_geom_cache().lock() {
                            g.update_moved(pos.x, pos.y);
                        }
                    }
                    #[cfg(target_os = "macos")]
                    tauri::WindowEvent::Resized(size) => {
                        if let Ok(mut g) = macos_window_geom_cache().lock() {
                            g.update_resized(size.width, size.height);
                        }
                    }
                    _ => {}
                });
                let (win_w, win_h) = window_dimensions(&s.keyboard_layout, s.scale);
                let _ = win.set_size(Size::Logical(LogicalSize::new(win_w, win_h)));

                #[cfg(target_os = "macos")]
                {
                    macos_window::configure_fullscreen(&win, s.always_on_top, s.yield_on_fullscreen);
                    match (s.display_id.as_deref(), s.x, s.y) {
                        (None, Some(x), Some(y)) => {
                            let _ = win.set_position(PhysicalPosition::new(x, y));
                        }
                        (preferred, _, _) => {
                            macos_window::place(&win, preferred);
                        }
                    }
                }
            }

            tray::setup_tray(&handle, &s)?;
            #[cfg(target_os = "macos")]
            trackpad::watch(handle.clone());
            input_hook::set_expression_hotkeys_enabled(s.expression_hotkeys);
            input_hook::set_pause_hotkey(&s.pause_hotkey);
            input_hook::start_global_hooks(handle.clone());
            privacy::start_password_privacy_watcher(
                handle.clone(),
                settings_for_setup.clone(),
                paused_for_setup.clone(),
            );
            game_detect::start_game_detection_watcher(
                handle.clone(),
                settings_for_setup.clone(),
                paused_for_setup.clone(),
            );
            gamepad::start_gamepad_watcher(handle.clone(), paused_for_setup.clone());
            start_hit_test_loop(
                handle.clone(),
                settings_for_setup,
                menu_for_setup,
                drag_for_setup,
                banner_for_setup,
                paused_for_setup,
            );
            start_storage_watcher(handle.clone());
            updater::start_background_update_checker(handle.clone());

            let http_handle = handle.clone();
            let agent_handle = handle.clone();
            let mcp_port = if s.mcp_port == 0 { 27420 } else { s.mcp_port };
            if s.mcp_enabled {
                let _ = mcp::ensure_dsh_bridge_plugin(mcp_port);
            }
            mcp::start_http_mcp_server(
                mcp_port,
                mcp_for_setup,
                move || {
                    reload_and_emit_all(&http_handle);
                },
                move |ev| {
                    let _ = agent_handle.emit("kuro-agent-event", &ev);
                    if let Ok(raw) = serde_json::to_string(&ev) {
                        obs::broadcast_raw("agentEvent", &raw);
                    }
                },
            );

            // Forward settings / cats / privacy broadcasts to OBS SSE clients (1ns no-op when OBS is off)
            handle.listen("kuro-settings", |ev| {
                obs::broadcast_raw("settings", ev.payload());
            });
            handle.listen("kuro-cats", |ev| {
                obs::broadcast_raw("cats", ev.payload());
            });
            handle.listen("kuro-privacy", |ev| {
                let active = ev.payload().trim() == "true";
                obs::set_privacy_active(active);
            });
            handle.listen("kuro-game-active", |ev| {
                let raw = ev.payload();
                let active = serde_json::from_str::<serde_json::Value>(raw)
                    .ok()
                    .and_then(|v| v.get("active").and_then(|a| a.as_bool()))
                    .unwrap_or(false);
                obs::set_game_active(active, raw);
            });
            handle.listen("kuro-tablet-active", |ev| {
                let raw = ev.payload();
                let active = serde_json::from_str::<serde_json::Value>(raw)
                    .ok()
                    .and_then(|v| v.get("active").and_then(|a| a.as_bool()))
                    .unwrap_or(false);
                obs::set_tablet_active(active, raw);
            });
            handle.listen("kuro-gamepad", |ev| {
                let raw = ev.payload();
                let active = serde_json::from_str::<serde_json::Value>(raw)
                    .ok()
                    .and_then(|v| v.get("active").and_then(|a| a.as_bool()))
                    .unwrap_or(false);
                obs::set_gamepad_state(active, raw);
            });
            obs::sync_obs_server(&handle, s.obs_enabled, s.obs_port);
            if s.live_capture_enabled {
                sync_live_capture_window(&handle, true, &s.keyboard_layout);
            }
            if should_hide_desktop_pet(&s) {
                set_pet_visible(&handle, false);
            }

            if std::env::args().any(|a| a == "--demo") {
                let demo_handle = handle.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(1200));
                    let keys: &[u32] = &[0x46, 0x53, 0x41, 0x45, 0x20, 0xA0, 0x4B];
                    for &vk in keys {
                        let _ = demo_handle.emit(
                            "kuro-input",
                            serde_json::json!({ "kind": "keyDown", "vk": vk, "scan": 0, "repeat": false }),
                        );
                        std::thread::sleep(Duration::from_millis(100));
                        let _ = demo_handle.emit(
                            "kuro-input",
                            serde_json::json!({ "kind": "keyUp", "vk": vk, "scan": 0 }),
                        );
                    }
                    let _ = demo_handle.emit(
                        "kuro-input",
                        serde_json::json!({ "kind": "mouseMove", "x": 400, "y": 400, "nx": 0.25, "ny": 0.4 }),
                    );
                    let _ = demo_handle.emit(
                        "kuro-input",
                        serde_json::json!({ "kind": "mouseDown", "button": "left" }),
                    );
                    let _ = demo_handle.emit(
                        "kuro-input",
                        serde_json::json!({ "kind": "keyDown", "vk": 0x4B, "scan": 0, "repeat": false }),
                    );
                });
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            obs::load_local_whale_avatar,
            get_settings,
            trackpad_unavailable,
            get_resolved_locale,
            trim_idle_memory,
            get_cats,
            save_studio_cat,
            delete_studio_cat,
            get_builtin_cat_ids,
            open_cat_studio,
            get_game_active,
            get_tablet_active,
            get_gamepad_active,
            get_admin_status,
            diagnose_macos_input,
            get_mcp_config,
            get_agent_hooks_config,
            agent_hooks_status,
            agent_hooks_connect,
            agent_hooks_disconnect,
            agent_hooks_test,
            get_obs_url,
            broadcast_pet_interaction,
            trigger_pet_emotion,
            get_app_version,
            update_settings,
            set_autostart_mode,
            open_context_menu,
            close_context_menu,
            close_live_capture_window,
            open_tail_picker_from_menu,
            start_treat_feed_from_menu,
            set_treat_active,
            record_treat_fed,
            preview_scale,
            preview_opacity,
            preview_sound_volume,
            set_menu_open,
            set_tail_picker_bounds,
            save_tail_picker_selection,
            set_dragging,
            set_peek_edge,
            sync_peek_edge_after_drag,
            start_pet_drag,
            set_update_banner_open,
            save_window_pos,
            reset_position,
            get_cached_update_info,
            check_for_update,
            install_update,
            open_release_page,
            get_pause_hotkey_status,
            quit_app,
        ])
        .run(tauri::generate_context!());

    if let Err(err) = run_result {
        panic!("error while running KuroCat: {}", err);
    }
}

#[cfg(test)]
mod side_menu_layout_tests {
    #[test]
    fn macos_remote_desktop_classifier_matches_rdp_without_false_positives() {
        assert!(super::macos_is_remote_desktop_app("com.microsoft.rdc.macos", "Windows App"));
        assert!(super::macos_is_remote_desktop_app("com.carriez.rustdesk", "RustDesk"));
        assert!(super::macos_is_remote_desktop_app("com.apple.ScreenSharing", "Screen Sharing"));
        assert!(!super::macos_is_remote_desktop_app("com.google.Chrome", "Google Chrome"));
        assert!(!super::macos_is_remote_desktop_app("com.microsoft.VSCode", "Code"));
    }

    #[test]
    fn anchored_resize_keeps_edge_peek_flush_and_bottom_right_anchor() {
        // Resizing while in LEFT Edge-Peek stays flush at x=0 instead of pulling inward!
        let left_resized = super::compute_anchored_resize_pos("left", 0, 280, 420, 440, 540, 456);
        assert_eq!(left_resized.0, 0);
        assert_eq!(left_resized.1, 272);

        // Resizing while in RIGHT Edge-Peek stays flush at x+w == 1920!
        let right_resized = super::compute_anchored_resize_pos("right", 1500, 280, 420, 440, 540, 456);
        assert_eq!(right_resized.0 + 540, 1920);
        assert_eq!(right_resized.1, 272);

        // Normal (non-peek) resize keeps bottom-right anchor
        let normal_resized = super::compute_anchored_resize_pos("none", 1472, 532, 420, 440, 540, 456);
        assert_eq!(normal_resized, (1352, 516));
    }

    use super::compute_side_menu_pos;

    #[test]
    fn places_menu_to_left_of_bottom_right_cat_with_zero_overlap() {
        // 1920x1040 monitor, cat at bottom-right (1580, 620, 315, 410)
        let pet = (1580, 620, 315, 410);
        let work = (0, 0, 1920, 1040);
        let menu = (266, 620);
        let (mx, my) = compute_side_menu_pos(pet, work, menu, 10, 10);
        assert_eq!(mx, 1580 - 266 - 10, "should open cleanly to the left of the cat");
        assert!(mx + menu.0 <= pet.0, "menu must NOT overlap the cat horizontally");
        assert_eq!(my, 620 + 410 - 620, "should align cleanly to cat bottom edge");
    }

    #[test]
    fn flips_menu_to_right_when_cat_sits_near_left_edge() {
        let pet = (16, 620, 315, 410);
        let work = (0, 0, 1920, 1040);
        let menu = (266, 620);
        let (mx, _my) = compute_side_menu_pos(pet, work, menu, 10, 10);
        assert_eq!(mx, 16 + 315 + 10, "should flip cleanly to the right of the cat");
        assert!(mx >= pet.0 + pet.2, "menu must NOT overlap the cat horizontally");
    }

    #[test]
    fn places_menu_above_cat_when_horizontal_space_is_tight() {
        let pet = (100, 560, 300, 300);
        let work = (0, 0, 520, 900);
        let menu = (266, 400);
        let (_mx, my) = compute_side_menu_pos(pet, work, menu, 10, 10);
        assert!(my + menu.1 <= pet.1, "should open cleanly above the cat");
    }

    #[test]
    fn places_scheme_a_298px_side_menu_with_zero_overlap() {
        assert!((super::SIDE_MENU_LOGICAL_W - 298.0).abs() < 1e-6);
        let pet = (1580, 620, 315, 410);
        let work = (0, 0, 1920, 1040);
        let menu = (298, 568);
        let (mx, my) = compute_side_menu_pos(pet, work, menu, 10, 10);
        assert_eq!(mx, 1580 - 298 - 10);
        assert!(mx + menu.0 <= pet.0);
        assert_eq!(my, 620 + 410 - 568);
    }

    #[test]
    fn peek_silhouette_hitbox_covers_head_and_gripping_hands_on_both_edges() {
        // Left peek: head & gripping hands near left edge are interactive; far right is click-through
        assert_eq!(super::is_over_interactive_silhouette(0.05, 0.50, "65", "left"), (true, true));
        assert_eq!(super::is_over_interactive_silhouette(0.35, 0.50, "65", "left"), (true, true));
        assert_eq!(super::is_over_interactive_silhouette(0.16, 0.25, "65", "left"), (true, true));
        assert_eq!(super::is_over_interactive_silhouette(0.80, 0.50, "65", "left"), (false, false));

        // Right peek: head & gripping hands near right edge are interactive; far left is click-through
        assert_eq!(super::is_over_interactive_silhouette(0.95, 0.50, "65", "right"), (true, true));
        assert_eq!(super::is_over_interactive_silhouette(0.65, 0.50, "65", "right"), (true, true));
        assert_eq!(super::is_over_interactive_silhouette(0.84, 0.75, "65", "right"), (true, true));
        assert_eq!(super::is_over_interactive_silhouette(0.20, 0.50, "65", "right"), (false, false));

        // Normal stance: tail hitbox (including upper/outer resting 3D & 2D tail tip) is interactive without click-through
        assert_eq!(super::is_over_interactive_silhouette(0.80, 0.58, "65", "none"), (true, false));
        assert_eq!(super::is_over_interactive_silhouette(0.92, 0.42, "65", "none"), (true, false));
        assert_eq!(super::is_over_interactive_silhouette(0.80, 0.58, "98", "none"), (true, false));
        assert_eq!(super::is_over_interactive_silhouette(0.90, 0.42, "98", "none"), (true, false));
        assert_eq!(super::is_over_interactive_silhouette(0.80, 0.58, "108", "none"), (true, false));
        assert_eq!(super::is_over_interactive_silhouette(0.88, 0.42, "108", "none"), (true, false));
    }

    #[test]
    fn corner_safe_peek_detection_guards_all_four_corners_and_triggers_on_mid_edge() {
        // 1920x1040 work area, 420x440 pet window (deep_side = 101px, mild_side = 34px)
        let (wx, wy, ww, wh) = (0, 0, 1920, 1040);
        let (win_w, win_h) = (420, 440);

        // All four 120px corner safe zones NEVER trigger — even with deep push OR cursor pinned in corner!
        assert_eq!(super::detect_corner_safe_peek_edge(1860, 980, 1618, 600, win_w, win_h, wx, wy, ww, wh), "none");
        assert_eq!(super::detect_corner_safe_peek_edge(1918, 1035, 1618, 600, win_w, win_h, wx, wy, ww, wh), "none");
        assert_eq!(super::detect_corner_safe_peek_edge(1860, 60, 1618, 0, win_w, win_h, wx, wy, ww, wh), "none");
        assert_eq!(super::detect_corner_safe_peek_edge(1918, 5, 1618, 0, win_w, win_h, wx, wy, ww, wh), "none");
        assert_eq!(super::detect_corner_safe_peek_edge(60, 980, -118, 600, win_w, win_h, wx, wy, ww, wh), "none");
        assert_eq!(super::detect_corner_safe_peek_edge(2, 1035, -118, 600, win_w, win_h, wx, wy, ww, wh), "none");
        assert_eq!(super::detect_corner_safe_peek_edge(60, 60, -118, 0, win_w, win_h, wx, wy, ww, wh), "none");
        assert_eq!(super::detect_corner_safe_peek_edge(2, 5, -118, 0, win_w, win_h, wx, wy, ww, wh), "none");

        // Mid-edge deep push (>= 24% = 101px) triggers left/right cleanly
        assert_eq!(super::detect_corner_safe_peek_edge(90, 500, -105, 300, win_w, win_h, wx, wy, ww, wh), "left");
        assert_eq!(super::detect_corner_safe_peek_edge(1820, 500, 1605, 300, win_w, win_h, wx, wy, ww, wh), "right");

        // Mid-edge cursor pinned (<= 8px) with mild push (>= 8% = 34px) triggers left/right cleanly
        assert_eq!(super::detect_corner_safe_peek_edge(6, 500, -40, 300, win_w, win_h, wx, wy, ww, wh), "left");
        assert_eq!(super::detect_corner_safe_peek_edge(1914, 500, 1540, 300, win_w, win_h, wx, wy, ww, wh), "right");

        // Mild push WITHOUT cursor pin does NOT trigger
        assert_eq!(super::detect_corner_safe_peek_edge(90, 500, -40, 300, win_w, win_h, wx, wy, ww, wh), "none");
        assert_eq!(super::detect_corner_safe_peek_edge(1820, 500, 1540, 300, win_w, win_h, wx, wy, ww, wh), "none");

        // Top / bottom mid-edges NEVER trigger (left/right vertical edges only)
        assert_eq!(super::detect_corner_safe_peek_edge(960, 2, 750, -75, win_w, win_h, wx, wy, ww, wh), "none");
        assert_eq!(super::detect_corner_safe_peek_edge(960, 1038, 750, 700, win_w, win_h, wx, wy, ww, wh), "none");
    }

    #[test]
    fn macos_drag_delta_converts_quartz_y_down_to_appkit_y_up_with_clamping() {
        // Single M3 MacBook Retina logical display: 1512x982 pts, AppKit origin (0, 0)
        let union = super::macos_screens_union(&[(0.0, 0.0, 1512.0, 982.0)]).unwrap();
        assert_eq!(union, (0.0, 0.0, 1512.0, 982.0));

        let bounds = super::macos_drag_bounds(420.0, 440.0, union.0, union.1, union.2, union.3);
        // side_margin = round(420 * 0.28) = 118, top_headroom = 75, min_visible_h = 299
        assert_eq!(bounds, (-118.0, 1210.0, -141.0, 617.0));

        // Dragging right +100pt and UP -120pt in Quartz Y-down must move AppKit origin (+100, +120)
        let (nx, ny) =
            super::macos_drag_target_origin((500.0, 200.0), (600.0, 500.0), (700.0, 380.0), bounds);
        assert_eq!((nx, ny), (600.0, 320.0));

        // Dragging far UP lets ~17% transparent headspace slide past top bezel (982 - 440 + 75 = 617)
        let (tx, ty) =
            super::macos_drag_target_origin((500.0, 200.0), (600.0, 500.0), (600.0, -400.0), bounds);
        assert_eq!((tx, ty), (500.0, 617.0));

        // Dragging far DOWN keeps >=68% visible above bottom edge (0 + 299 - 440 = -141)
        let (bx, by) =
            super::macos_drag_target_origin((500.0, 200.0), (600.0, 500.0), (600.0, 1800.0), bounds);
        assert_eq!((bx, by), (500.0, -141.0));

        // Dragging far LEFT / RIGHT clamps to 28% side margins (enough for >=24% Edge-Peek push!)
        let (lx, _) =
            super::macos_drag_target_origin((500.0, 200.0), (600.0, 500.0), (-900.0, 500.0), bounds);
        let (rx, _) =
            super::macos_drag_target_origin((500.0, 200.0), (600.0, 500.0), (2900.0, 500.0), bounds);
        assert_eq!(lx, -118.0);
        assert_eq!(rx, 1210.0);
    }

    #[test]
    fn macos_drag_spans_multi_monitor_union_across_negative_external_display() {
        // External monitor to the left at (-2304, 120, 2304x1296) + primary at (0, 0, 1512x982)
        let union = super::macos_screens_union(&[
            (0.0, 0.0, 1512.0, 982.0),
            (-2304.0, 120.0, 2304.0, 1296.0),
        ])
        .unwrap();
        assert_eq!(union, (-2304.0, 0.0, 1512.0, 1416.0));
        assert_eq!(super::macos_screens_union(&[]), None);

        let bounds = super::macos_drag_bounds(420.0, 440.0, union.0, union.1, union.2, union.3);
        assert_eq!(bounds, (-2422.0, 1210.0, -141.0, 1051.0));

        // Moving left by 800pt and up by 500pt crosses cleanly into the negative-X external display
        let (nx, ny) = super::macos_drag_target_origin(
            (100.0, 200.0),
            (300.0, 600.0),
            (-500.0, 100.0),
            bounds,
        );
        assert_eq!((nx, ny), (-700.0, 700.0));
    }

    #[test]
    fn macos_retina_logical_edge_peek_bounds_and_snap_origin() {
        // Retina 2x primary 1512x982 logical pts (visibleFrame excludes 70pt Dock + 37pt Menu Bar)
        // plus negative-X external display (-2304, 120, 2304x1296, visibleFrame height 1271).
        let primary_h = 982.0;
        let screens = [
            ((0.0, 0.0, 1512.0, 982.0), (0.0, 70.0, 1512.0, 875.0)),
            ((-2304.0, 120.0, 2304.0, 1296.0), (-2304.0, 120.0, 2304.0, 1271.0)),
        ];

        // Quartz cursor at mid-height on primary right edge: cg=(1506, 482) -> AppKit=(1506, 500)
        let (ak_x, ak_y) = super::macos_quartz_to_appkit_point(1506.0, 482.0, primary_h);
        assert_eq!((ak_x, ak_y), (1506.0, 500.0));
        let vis = super::macos_active_visible_frame(&screens, ak_x, ak_y).unwrap();
        assert_eq!(vis, (0.0, 70.0, 1512.0, 875.0));

        // Deep right push (110pt >= 24% of 420pt) at AppKit origin (1202, 280) triggers "right"
        let edge = super::detect_corner_safe_peek_edge(
            ak_x.round() as i32,
            ak_y.round() as i32,
            1202,
            280,
            420,
            440,
            vis.0 as i32,
            vis.1 as i32,
            vis.2 as i32,
            vis.3 as i32,
        );
        assert_eq!(edge, "right");

        // Flush logical-point snap aligns right edge cleanly to 1512 - 420 = 1092 (ZERO 2x scaling bug!)
        let snap = super::macos_peek_snap_origin("right", 280.0, 420.0, 440.0, vis).unwrap();
        assert_eq!(snap, (1092.0, 280.0));
        // Out-of-range Y clamps into [70, 70 + 875 - 440 = 505] (never under Dock or menu bar)
        assert_eq!(super::macos_peek_snap_origin("right", 10.0, 420.0, 440.0, vis), Some((1092.0, 70.0)));
        assert_eq!(super::macos_peek_snap_origin("right", 700.0, 420.0, 440.0, vis), Some((1092.0, 505.0)));

        // Bottom-right corner above Dock (Quartz y = 892 -> AppKit y = 90, only 20pt above Dock vy=70) NEVER triggers
        let (corner_x, corner_y) = super::macos_quartz_to_appkit_point(1480.0, 892.0, primary_h);
        assert_eq!((corner_x, corner_y), (1480.0, 90.0));
        assert_eq!(
            super::detect_corner_safe_peek_edge(
                corner_x as i32,
                corner_y as i32,
                1202,
                70,
                420,
                440,
                vis.0 as i32,
                vis.1 as i32,
                vis.2 as i32,
                vis.3 as i32,
            ),
            "none"
        );

        // External negative-X display left edge: Quartz (-2300, 232) -> AppKit (-2300, 750)
        let (ext_x, ext_y) = super::macos_quartz_to_appkit_point(-2300.0, 232.0, primary_h);
        assert_eq!((ext_x, ext_y), (-2300.0, 750.0));
        let ext_vis = super::macos_active_visible_frame(&screens, ext_x, ext_y).unwrap();
        assert_eq!(ext_vis, (-2304.0, 120.0, 2304.0, 1271.0));
        assert_eq!(
            super::detect_corner_safe_peek_edge(
                ext_x as i32,
                ext_y as i32,
                -2348,
                520,
                420,
                440,
                ext_vis.0 as i32,
                ext_vis.1 as i32,
                ext_vis.2 as i32,
                ext_vis.3 as i32,
            ),
            "left"
        );
        assert_eq!(
            super::macos_peek_snap_origin("left", 520.0, 420.0, 440.0, ext_vis),
            Some((-2304.0, 520.0))
        );
    }

    #[test]
    fn banner_hit_limit_covers_toast_at_mini_scales() {
        // 100% scale (~440px tall): preserves classic 19% top band (~83.6px)
        assert!((super::banner_hit_ry_limit(440.0) - 0.19).abs() < 1e-6);
        // 36% scale (~160px tall): 54/160 = 0.3375 so 54px toast stays 100% clickable
        let lim36 = super::banner_hit_ry_limit(160.0);
        assert!(lim36 * 160.0 >= 53.9 && lim36 <= 0.55);
        // 20% mini scale (~95px tall): clamped at 55% so toast never steals the whole cat
        let lim20 = super::banner_hit_ry_limit(95.0);
        assert!((lim20 - 0.55).abs() < 1e-6);
    }

    #[test]
    fn linux_webkit_env_avoids_stale_shm_ghosting_on_modern_webkit() {
        // Intel/AMD Mesa on Ubuntu 22.04/24.04 (WebKitGTK 2.50.4): native DMABUF stays enabled
        let mesa = super::select_linux_webkit_env(
            Some((2, 50, 4)),
            false,
            false,
            false,
            false,
            true,
            true,
            false,
            false,
        );
        assert!(!mesa.disable_dmabuf);
        assert!(!mesa.force_shm);
        assert!(!mesa.disable_nv_explicit_sync);
        assert!(mesa.prefer_x11);

        // NVIDIA on WebKitGTK 2.50.4: uses WEBKIT_DMABUF_RENDERER_FORCE_SHM=1 instead of DISABLE_DMABUF
        let nv_modern = super::select_linux_webkit_env(
            Some((2, 50, 4)),
            false,
            false,
            true,
            false,
            true,
            true,
            false,
            false,
        );
        assert!(nv_modern.force_shm);
        assert!(!nv_modern.disable_dmabuf);
        assert!(nv_modern.disable_nv_explicit_sync);

        // Legacy KylinOS WebKitGTK 2.38 (< 2.44): keeps WEBKIT_DISABLE_DMABUF_RENDERER=1
        let kylin_legacy = super::select_linux_webkit_env(
            Some((2, 38, 6)),
            false,
            false,
            false,
            true,
            false,
            true,
            false,
            false,
        );
        assert!(!kylin_legacy.force_shm);
        assert!(kylin_legacy.disable_dmabuf);
        assert!(!kylin_legacy.prefer_x11);

        // Explicit user override always wins
        let overridden = super::select_linux_webkit_env(
            Some((2, 54, 1)),
            true,
            true,
            true,
            true,
            true,
            true,
            false,
            true,
        );
        assert!(!overridden.force_shm);
        assert!(!overridden.disable_dmabuf);
        assert!(!overridden.disable_nv_explicit_sync);
        assert!(!overridden.prefer_x11);
    }

    #[test]
    fn click_through_lock_persists_in_settings_json() {
        let mut s = crate::config::AppSettings::default();
        s.click_through_locked = true;
        let json = serde_json::to_string(&s).expect("serialize settings");
        let parsed: crate::config::AppSettings = serde_json::from_str(&json).expect("deserialize settings");
        assert!(parsed.click_through_locked, "clickThroughLocked must round-trip as true");
    }

    #[test]
    fn should_hide_desktop_pet_respects_both_obs_and_live_capture_flags() {
        let mut s = crate::config::AppSettings::default();
        assert!(!super::should_hide_desktop_pet(&s));

        s.obs_hide_pet = true;
        assert!(!super::should_hide_desktop_pet(&s), "obs_hide_pet alone without obs_enabled must not hide");
        s.obs_enabled = true;
        assert!(super::should_hide_desktop_pet(&s));

        s.obs_enabled = false;
        s.obs_hide_pet = false;
        s.live_hide_pet = true;
        assert!(!super::should_hide_desktop_pet(&s), "live_hide_pet alone without live_capture_enabled must not hide");
        s.live_capture_enabled = true;
        assert!(super::should_hide_desktop_pet(&s));

        s.obs_enabled = true;
        s.obs_hide_pet = true;
        assert!(super::should_hide_desktop_pet(&s));

        s.live_capture_enabled = false;
        assert!(super::should_hide_desktop_pet(&s), "still hidden while OBS hide is active");
        s.obs_hide_pet = false;
        assert!(!super::should_hide_desktop_pet(&s));
    }

    #[test]
    fn macos_window_geom_cache_tracks_events_ttl_and_invalidation() {
        use std::time::{Duration, Instant};

        let mut cache = super::MacWindowGeomCache::default();
        let t0 = Instant::now();
        let ttl = Duration::from_millis(400);
        assert!(cache.get_fresh(t0, ttl).is_none());

        cache.store_full(true, 2.0, 100, 200, 840, 880, t0);
        let s1 = cache.get_fresh(t0 + Duration::from_millis(120), ttl).unwrap();
        assert!(s1.visible);
        assert_eq!((s1.x, s1.y, s1.w, s1.h), (100, 200, 840, 880));
        assert!((s1.scale_factor - 2.0).abs() < 1e-6);

        cache.update_moved(320, 440);
        cache.update_resized(630, 660);
        cache.update_scale_factor(1.5);
        cache.update_visible(false);
        let s2 = cache.get_fresh(t0 + Duration::from_millis(200), ttl).unwrap();
        assert!(!s2.visible);
        assert_eq!((s2.x, s2.y, s2.w, s2.h), (320, 440, 630, 660));
        assert!((s2.scale_factor - 1.5).abs() < 1e-6);

        // Expires cleanly after TTL
        assert!(cache.get_fresh(t0 + Duration::from_millis(450), ttl).is_none());

        // Invalidation clears cache immediately
        cache.store_full(true, 2.0, 10, 20, 400, 400, t0);
        cache.invalidate();
        assert!(cache.get_fresh(t0, ttl).is_none());
    }
}
