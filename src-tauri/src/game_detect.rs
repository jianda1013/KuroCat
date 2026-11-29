//! Lightweight, anti-cheat-safe automatic game detector for KuroCat gaming headphones.
//!
//! - Read-only foreground window/executable metadata query ONLY (never injects DLLs, never opens
//!   game memory, uses `PROCESS_QUERY_LIMITED_INFORMATION` on Windows).
//! - Runs only when `headphone_mode == "auto"` and app is not paused (~1.8s poll interval, ~0% CPU).
//! - Includes an ~7s Alt-Tab grace period so briefly switching to WeChat/browser doesn't flicker
//!   the headphones off and back on.

use crate::config::AppSettings;
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter};

static GAME_ACTIVE: AtomicBool = AtomicBool::new(false);
static GPU_ECO_ACTIVE: AtomicBool = AtomicBool::new(false);
static TABLET_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn is_game_active() -> bool {
    GAME_ACTIVE.load(Ordering::Relaxed)
}

/// Returns `true` when either a PC game OR a heavy DirectX/OpenGL CAD/3D viewport app
/// (e.g. AutoCAD, Revit, SolidWorks, Blender) is active in the foreground so KuroCat
/// throttles mouse IPC to 20Hz and uses 30 FPS GPU/DWM-saving Eco Mode.
pub fn is_heavy_gpu_app_active() -> bool {
    GAME_ACTIVE.load(Ordering::Relaxed) || GPU_ECO_ACTIVE.load(Ordering::Relaxed)
}

pub fn is_tablet_active() -> bool {
    TABLET_ACTIVE.load(Ordering::Relaxed)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TabletActivePayload {
    pub active: bool,
    pub source: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameActivePayload {
    pub active: bool,
    pub game_name: Option<String>,
    pub needs_admin: bool,
    pub gpu_eco: bool,
}

pub fn classify_macos_foreground(bundle_id: &str, app_name: &str) -> Option<String> {
    let bid = bundle_id.trim().to_ascii_lowercase();
    let name = app_name.trim();
    let name_lower = name.to_ascii_lowercase();
    if bid.is_empty() && name_lower.is_empty() {
        return None;
    }

    // Exclude system/browsers/media/productivity
    if bid.starts_with("com.apple.")
        || bid.contains("google.chrome")
        || bid.contains("microsoft.edgemac")
        || bid.contains("mozilla.firefox")
        || bid.contains("brave")
        || bid.contains("vscode")
        || bid.contains("wechat")
        || bid.contains("tencent.qq")
        || bid.contains("obsproject")
        || bid.contains("videolan.vlc")
        || bid.contains("iina")
        || bid.contains("kurocat")
    {
        return None;
    }

    const MAC_GAME_KEYWORDS: &[&str] = &[
        "riotgames",
        "leagueoflegends",
        "blizzard",
        "hearthstone",
        "worldofwarcraft",
        "mihoyo",
        "hoyoverse",
        "genshin",
        "starrail",
        "minecraft",
        "roblox",
        "dota2",
        "csgo",
        "baldursgate3",
        "larian",
        "stardewvalley",
        "hollowknight",
        "hades",
        "balatro",
        "factorio",
        "rimworld",
        "civilization",
        "osu!",
        "unity.player",
        "unrealengine",
        "valvesoftware.source",
    ];
    if MAC_GAME_KEYWORDS
        .iter()
        .any(|k| bid.contains(k) || name_lower.contains(k))
    {
        return Some(if name.is_empty() { bid } else { name.to_string() });
    }
    None
}

pub fn classify_macos_drawing_app(bundle_id: &str, app_name: &str) -> Option<&'static str> {
    let bid = bundle_id.trim().to_ascii_lowercase();
    let name = app_name.trim().to_ascii_lowercase();
    const MAC_DRAWING_MARKERS: &[(&str, &str)] = &[
        ("com.adobe.photoshop", "Photoshop"),
        ("jp.co.celsys.clipstudiopaint", "Clip Studio Paint"),
        ("clip studio paint", "Clip Studio Paint"),
        ("org.krita", "Krita"),
        ("com.medibang", "MediBang Paint"),
        ("com.firealpaca", "FireAlpaca"),
        ("com.seriflabs.affinityphoto", "Affinity Photo"),
        ("com.seriflabs.affinitydesigner", "Affinity Designer"),
        ("com.adobe.illustrator", "Illustrator"),
        ("com.pixologic.zbrush", "ZBrush"),
        ("org.blenderfoundation.blender", "Blender"),
        ("live2d", "Live2D Cubism"),
        ("aseprite", "Aseprite"),
        ("sketchbook", "SketchBook"),
    ];
    for &(marker, display) in MAC_DRAWING_MARKERS {
        if bid.contains(marker) || name.contains(marker) {
            return Some(display);
        }
    }
    None
}

pub fn classify_macos_heavy_gpu_app(bundle_id: &str, app_name: &str) -> bool {
    let bid = bundle_id.trim().to_ascii_lowercase();
    let name = app_name.trim().to_ascii_lowercase();
    const MAC_HEAVY_GPU_MARKERS: &[&str] = &[
        "org.blenderfoundation.blender",
        "com.autodesk.maya",
        "com.autodesk.autocad",
        "com.maxon.cinema4d",
        "com.sidefx.houdini",
        "com.pixologic.zbrush",
        "com.epicgames.unrealeditor",
        "com.unity3d.unityeditor",
        "com.blackmagic-design.davinciresolve",
        "org.godotengine.godot",
        "blender",
        "cinema 4d",
        "davinci resolve",
    ];
    MAC_HEAVY_GPU_MARKERS
        .iter()
        .any(|m| bid.contains(m) || name.contains(m))
}

/// Pure policy combining live stylus signals (Windows Ink / macOS TabletSubtype / Linux evdev)
/// with plugged-in HID drawing tablet + active drawing app (catches Wintab / non-Windows-Ink SAI & PS).
pub fn decide_auto_tablet_active(
    live_pen: bool,
    hid_tablet_present: bool,
    drawing_app: Option<&str>,
) -> Option<String> {
    if live_pen {
        return Some("pen".to_string());
    }
    if hid_tablet_present {
        if let Some(app_name) = drawing_app {
            return Some(app_name.to_string());
        }
    }
    None
}

/// Starts a super-lightweight background watcher that detects active PC games for BOTH
/// automatic Game Eco Mode (30 FPS GPU-saving pacing) and optional auto gaming headphones,
/// emitting `kuro-game-active` to the frontend and OBS.
pub fn start_game_detection_watcher(
    app: AppHandle,
    _settings: Arc<Mutex<AppSettings>>,
    paused_guard: Arc<AtomicBool>,
) {
    std::thread::spawn(move || {
        let mut active = false;
        let mut active_name: Option<String> = None;
        let mut active_needs_admin = false;
        let mut clear_streak: u8 = 0;
        let mut gpu_eco = false;
        let mut gpu_eco_clear_streak: u8 = 0;
        // ~8s Alt-Tab grace window (4 ticks * 2000ms) so quick Alt-Tabs don't flicker Eco Mode / headphones
        const CLEAR_GRACE_TICKS: u8 = 4;

        let mut tablet_active = false;
        let mut tablet_source: Option<String> = None;
        let mut tablet_clear_streak: u8 = 0;
        // ~2s grace window (5 ticks * 400ms) when switching out of drawing apps / lifting pen
        const TABLET_CLEAR_GRACE_TICKS: u8 = 5;
        let mut cached_drawing_app: Option<&'static str> = None;
        let mut cached_hid_tablet = false;
        let mut tick: u32 = 0;

        loop {
            std::thread::sleep(Duration::from_millis(400));
            tick = tick.wrapping_add(1);

            let watcher_enabled = !paused_guard.load(Ordering::Relaxed);

            if !watcher_enabled {
                if active || gpu_eco {
                    active = false;
                    active_name = None;
                    active_needs_admin = false;
                    clear_streak = 0;
                    gpu_eco = false;
                    gpu_eco_clear_streak = 0;
                    GAME_ACTIVE.store(false, Ordering::Relaxed);
                    GPU_ECO_ACTIVE.store(false, Ordering::Relaxed);
                    let _ = app.emit(
                        "kuro-game-active",
                        GameActivePayload {
                            active: false,
                            game_name: None,
                            needs_admin: false,
                            gpu_eco: false,
                        },
                    );
                }
                if tablet_active {
                    tablet_active = false;
                    tablet_source = None;
                    tablet_clear_streak = 0;
                    TABLET_ACTIVE.store(false, Ordering::Relaxed);
                    let _ = app.emit(
                        "kuro-tablet-active",
                        TabletActivePayload {
                            active: false,
                            source: None,
                        },
                    );
                }
                continue;
            }

            // Every 5 ticks (~2000ms): refresh foreground game + drawing app + heavy CAD/3D GPU classification;
            // every 15 ticks (~6000ms): refresh plugged-in HID drawing tablet hardware probe.
            let run_fg_scan = tick == 1 || tick % 5 == 0;
            let run_hid_scan = tick == 1 || tick % 15 == 0;

            if run_hid_scan {
                {
                    cached_hid_tablet = false;
                }
            }

            if run_fg_scan {
                #[cfg(target_os = "macos")]
                let (detected, needs_admin, drawing_app, heavy_gpu) = {
                    let (g, d, h) = mac_impl::detect_foreground();
                    (g, false, d, h)
                };

                cached_drawing_app = drawing_app;

                let mut emit_game_update = false;
                if let Some(game_name) = detected {
                    clear_streak = 0;
                    if !active
                        || active_name.as_deref() != Some(game_name.as_str())
                        || active_needs_admin != needs_admin
                    {
                        active = true;
                        active_name = Some(game_name);
                        active_needs_admin = needs_admin;
                        GAME_ACTIVE.store(true, Ordering::Relaxed);
                        emit_game_update = true;
                    }
                } else if active {
                    clear_streak = clear_streak.saturating_add(1);
                    if clear_streak >= CLEAR_GRACE_TICKS {
                        active = false;
                        active_name = None;
                        active_needs_admin = false;
                        clear_streak = 0;
                        GAME_ACTIVE.store(false, Ordering::Relaxed);
                        emit_game_update = true;
                    }
                }

                if heavy_gpu {
                    gpu_eco_clear_streak = 0;
                    if !gpu_eco {
                        gpu_eco = true;
                        GPU_ECO_ACTIVE.store(true, Ordering::Relaxed);
                        emit_game_update = true;
                    }
                } else if gpu_eco {
                    gpu_eco_clear_streak = gpu_eco_clear_streak.saturating_add(1);
                    if gpu_eco_clear_streak >= 2 {
                        gpu_eco = false;
                        gpu_eco_clear_streak = 0;
                        GPU_ECO_ACTIVE.store(false, Ordering::Relaxed);
                        emit_game_update = true;
                    }
                }

                if emit_game_update {
                    let _ = app.emit(
                        "kuro-game-active",
                        GameActivePayload {
                            active,
                            game_name: active_name.clone(),
                            needs_admin: active_needs_admin,
                            gpu_eco: active || gpu_eco,
                        },
                    );
                }
            }

            // Every tick (~400ms): responsive live stylus/pen check + HID tablet + drawing app policy.
            let live_pen = crate::input_hook::is_live_pen_active();
            let detected_tablet =
                decide_auto_tablet_active(live_pen, cached_hid_tablet, cached_drawing_app);
            if let Some(src) = detected_tablet {
                tablet_clear_streak = 0;
                if !tablet_active || tablet_source.as_deref() != Some(src.as_str()) {
                    tablet_active = true;
                    tablet_source = Some(src.clone());
                    TABLET_ACTIVE.store(true, Ordering::Relaxed);
                    let _ = app.emit(
                        "kuro-tablet-active",
                        TabletActivePayload {
                            active: true,
                            source: Some(src),
                        },
                    );
                }
            } else if tablet_active {
                tablet_clear_streak = tablet_clear_streak.saturating_add(1);
                if tablet_clear_streak >= TABLET_CLEAR_GRACE_TICKS {
                    tablet_active = false;
                    tablet_source = None;
                    tablet_clear_streak = 0;
                    TABLET_ACTIVE.store(false, Ordering::Relaxed);
                    let _ = app.emit(
                        "kuro-tablet-active",
                        TabletActivePayload {
                            active: false,
                            source: None,
                        },
                    );
                }
            }
        }
    });
}

#[cfg(target_os = "macos")]
mod mac_impl {
    use super::{
        classify_macos_drawing_app, classify_macos_foreground, classify_macos_heavy_gpu_app,
    };
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::NSString;

    pub fn detect_foreground() -> (Option<String>, Option<&'static str>, bool) {
        objc2::rc::autoreleasepool(|_| unsafe {
            let Some(cls) = AnyClass::get(c"NSWorkspace") else {
                return (None, None, false);
            };
            let ws: *mut AnyObject = msg_send![cls, sharedWorkspace];
            if ws.is_null() {
                return (None, None, false);
            }
            let app: *mut AnyObject = msg_send![ws, frontmostApplication];
            if app.is_null() {
                return (None, None, false);
            }
            let bid_obj: *const NSString = msg_send![app, bundleIdentifier];
            let name_obj: *const NSString = msg_send![app, localizedName];
            let bid = if !bid_obj.is_null() {
                (*bid_obj).to_string()
            } else {
                String::new()
            };
            let name = if !name_obj.is_null() {
                (*name_obj).to_string()
            } else {
                String::new()
            };
            (
                classify_macos_foreground(&bid, &name),
                classify_macos_drawing_app(&bid, &name),
                classify_macos_heavy_gpu_app(&bid, &name),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{classify_macos_drawing_app, classify_macos_foreground, decide_auto_tablet_active};

    #[test]
    fn detects_macos_drawing_apps_and_pen_tablet_policy() {
        assert_eq!(
            classify_macos_drawing_app("com.adobe.Photoshop", "Adobe Photoshop"),
            Some("Photoshop")
        );
        assert_eq!(
            decide_auto_tablet_active(true, false, None).as_deref(),
            Some("pen")
        );
        assert_eq!(
            decide_auto_tablet_active(false, true, Some("PaintTool SAI 2")).as_deref(),
            Some("PaintTool SAI 2")
        );
        assert!(decide_auto_tablet_active(false, false, Some("Photoshop")).is_none());
        assert!(decide_auto_tablet_active(false, true, None).is_none());
    }

    #[test]
    fn macos_classifier_rejects_browsers_and_flags_heavy_gpu_apps() {
        assert!(classify_macos_foreground("com.google.Chrome", "Google Chrome").is_none());
        assert!(classify_macos_foreground("com.riotgames.LeagueOfLegends", "League of Legends").is_some());
        assert!(super::classify_macos_heavy_gpu_app("org.blenderfoundation.blender", "Blender"));
        assert!(!super::classify_macos_heavy_gpu_app("com.google.Chrome", "Google Chrome"));
    }
}
