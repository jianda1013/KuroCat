use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum InputEvent {
    KeyDown {
        vk: u32,
        scan: u32,
        repeat: bool,
    },
    KeyUp {
        vk: u32,
        scan: u32,
    },
    #[cfg(target_os = "macos")]
    Trackpad {
        points: Vec<crate::trackpad::PadPoint>,
    },
    MouseDown {
        button: String,
        #[cfg(target_os = "macos")]
        #[serde(skip_serializing_if = "Option::is_none")]
        point: Option<crate::trackpad::PadPoint>,
    },
    MouseUp {
        button: String,
    },
    MouseWheel {
        delta: i16,
    },
    MouseMove {
        x: i32,
        y: i32,
        nx: f64,
        ny: f64,
    },
    PrivacyTyping,
}

#[allow(dead_code)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
enum KeySource {
    Primary = 0, // Windows WH_KEYBOARD_LL or macOS CGEventTap
    Hid = 1,     // macOS IOHIDManager (Karabiner VirtualHIDKeyboard / external BT keyboards)
    AppKit = 2,  // macOS NSEvent global monitor (Accessibility-backed passive fallback, #63)
}

enum RawHookMsg {
    KeyDown {
        vk: u32,
        scan: u32,
        source: KeySource,
    },
    KeyUp {
        vk: u32,
        scan: u32,
        source: KeySource,
    },
    MouseDown(&'static str),
    MouseUp(&'static str),
    MouseWheel(i16),
    MouseMove {
        x: i32,
        y: i32,
    },
}

static HOOK_TX: OnceLock<mpsc::Sender<RawHookMsg>> = OnceLock::new();
static KEY_EVENTS_RECEIVED: AtomicU64 = AtomicU64::new(0);
static ALT_HELD: AtomicBool = AtomicBool::new(false);
static HOOKS_PAUSED: AtomicBool = AtomicBool::new(false);
static PASSWORD_PRIVACY_ACTIVE: AtomicBool = AtomicBool::new(false);
static EXPRESSION_HOTKEYS_ENABLED: AtomicBool = AtomicBool::new(true);
static PAUSE_HOTKEY_SPEC: OnceLock<std::sync::Mutex<String>> = OnceLock::new();
/// 0 = disabled, 1 = active/registered, 2 = conflict/unavailable
static PAUSE_HOTKEY_STATE: AtomicU32 = AtomicU32::new(0);

#[cfg(target_os = "macos")]
pub fn trackpad_suspended() -> bool {
    HOOKS_PAUSED.load(Ordering::Relaxed) || PASSWORD_PRIVACY_ACTIVE.load(Ordering::Relaxed)
}

pub fn set_password_privacy_active(active: bool) {
    PASSWORD_PRIVACY_ACTIVE.store(active, Ordering::SeqCst);
}

pub fn set_expression_hotkeys_enabled(enabled: bool) {
    EXPRESSION_HOTKEYS_ENABLED.store(enabled, Ordering::Relaxed);
}

fn pause_hotkey_store() -> &'static std::sync::Mutex<String> {
    PAUSE_HOTKEY_SPEC.get_or_init(|| std::sync::Mutex::new(crate::config::default_pause_hotkey()))
}

pub fn pause_hotkey_status() -> &'static str {
    match PAUSE_HOTKEY_STATE.load(Ordering::SeqCst) {
        1 => "active",
        2 => "conflict",
        _ => "disabled",
    }
}

pub fn set_pause_hotkey(spec: &str) {
    let normalized = crate::config::normalize_pause_hotkey(spec);
    if let Ok(mut guard) = pause_hotkey_store().lock() {
        *guard = normalized.clone();
    }
    {
        let state = if crate::config::parse_pause_hotkey_vk(&normalized).is_some() {
            1
        } else {
            0
        };
        PAUSE_HOTKEY_STATE.store(state, Ordering::SeqCst);
    }
}
static PEN_EPOCH: OnceLock<Instant> = OnceLock::new();
static PEN_LAST_SEEN_MS: AtomicU64 = AtomicU64::new(0);
static MOUSE_LAST_SEEN_MS: AtomicU64 = AtomicU64::new(0);
static FOCUS_TRIGGER_INPUT_MS: AtomicU64 = AtomicU64::new(0);

#[inline]
fn monotonic_ms() -> u64 {
    let base = PEN_EPOCH.get_or_init(Instant::now);
    (base.elapsed().as_millis() as u64).saturating_add(1)
}

#[inline]
pub(crate) fn record_focus_trigger_input() {
    FOCUS_TRIGGER_INPUT_MS.store(monotonic_ms(), Ordering::Relaxed);
}

/// Returns `true` when any keyboard key press or mouse button click happened within `window_ms`.
/// Lets the background privacy watcher back off cross-process UIA queries while the user is only
/// moving the cursor/reading, yet react instantly the moment they click or press Tab/type.
pub fn has_recent_key_or_click(window_ms: u64) -> bool {
    let ts = FOCUS_TRIGGER_INPUT_MS.load(Ordering::Relaxed);
    if ts == 0 {
        return false;
    }
    monotonic_ms().saturating_sub(ts) <= window_ms
}

#[inline]
pub(crate) fn record_pen_input() {
    PEN_LAST_SEEN_MS.store(monotonic_ms(), Ordering::Relaxed);
}

#[inline]
pub(crate) fn record_regular_mouse_input() {
    MOUSE_LAST_SEEN_MS.store(monotonic_ms(), Ordering::Relaxed);
}

/// Returns `true` when live stylus/pen input was observed recently and the user has not
/// switched back to a regular mouse for >= 900 ms afterwards.
pub fn is_live_pen_active() -> bool {
    let pen = PEN_LAST_SEEN_MS.load(Ordering::Relaxed);
    if pen == 0 {
        return false;
    }
    let now = monotonic_ms();
    if now.saturating_sub(pen) > 6_000 {
        return false;
    }
    let mouse = MOUSE_LAST_SEEN_MS.load(Ordering::Relaxed);
    if mouse > pen.saturating_add(900) {
        return false;
    }
    true
}

fn is_alt_vk(vk: u32) -> bool {
    matches!(vk, 0x12 | 0xA4 | 0xA5)
}

fn resolve_expression_hotkey(vk: u32) -> Option<&'static str> {
    match vk {
        0x31 | 0x61 => Some("happy"), // 1 / Num1
        0x32 | 0x62 => Some("angry"), // 2 / Num2
        0x33 | 0x63 => Some("boop"),  // 3 / Num3
        0x34 | 0x64 => Some("chin"),  // 4 / Num4
        0x35 | 0x65 => Some("dizzy"), // 5 / Num5
        0x36 | 0x66 => Some("sleep"), // 6 / Num6
        0x30 | 0x60 => Some("wake"),  // 0 / Num0
        _ => None,
    }
}

fn modifiers_match_expression_hotkey(logical_pressed: &[bool; 512], alt_flag: bool) -> bool {
    let alt = alt_flag || logical_pressed[0x12] || logical_pressed[0xA4] || logical_pressed[0xA5];
    let shift = logical_pressed[0x10] || logical_pressed[0xA0] || logical_pressed[0xA1];
    let ctrl = logical_pressed[0x11] || logical_pressed[0xA2] || logical_pressed[0xA3];
    alt && shift && !ctrl
}

/// Cross-platform modifier & trigger tracker used on macOS and Linux so the user's custom
/// global Pause/Resume hotkey works both to pause AND to resume while `HOOKS_PAUSED` is active
/// (without forwarding any keystrokes while paused or during password privacy mode).
#[derive(Default)]
struct PauseHotkeyMatcher {
    ctrl_mask: u8,
    alt_mask: u8,
    shift_mask: u8,
    meta_mask: u8,
    active_trigger_vk: Option<u32>,
}

impl PauseHotkeyMatcher {
    fn new() -> Self {
        Self::default()
    }

    fn update_modifier(&mut self, vk: u32, down: bool) -> bool {
        let apply = |mask: &mut u8, bit: u8| {
            if down {
                *mask |= bit;
            } else {
                *mask &= !bit;
            }
        };
        match vk {
            0x11 => apply(&mut self.ctrl_mask, 1),
            0xA2 => apply(&mut self.ctrl_mask, 2),
            0xA3 => apply(&mut self.ctrl_mask, 4),
            0x12 => apply(&mut self.alt_mask, 1),
            0xA4 => apply(&mut self.alt_mask, 2),
            0xA5 => apply(&mut self.alt_mask, 4),
            0x10 => apply(&mut self.shift_mask, 1),
            0xA0 => apply(&mut self.shift_mask, 2),
            0xA1 => apply(&mut self.shift_mask, 4),
            0x5B => apply(&mut self.meta_mask, 1),
            0x5C => apply(&mut self.meta_mask, 2),
            _ => return false,
        }
        true
    }

    fn on_key_down(&mut self, vk: u32, spec: &str, treat_meta_as_ctrl: bool) -> bool {
        if self.update_modifier(vk, true) {
            return false;
        }
        let Some((req_ctrl, req_alt, req_shift, req_vk)) = crate::config::parse_pause_hotkey_vk(spec)
        else {
            return false;
        };
        if vk != req_vk {
            return false;
        }
        let ctrl = self.ctrl_mask != 0;
        let alt = self.alt_mask != 0;
        let shift = self.shift_mask != 0;
        let meta = self.meta_mask != 0;
        let effective_ctrl = ctrl || (treat_meta_as_ctrl && meta);
        let extra_meta = !treat_meta_as_ctrl && meta;
        if effective_ctrl == req_ctrl && alt == req_alt && shift == req_shift && !extra_meta {
            if self.active_trigger_vk == Some(vk) {
                return false;
            }
            self.active_trigger_vk = Some(vk);
            return true;
        }
        false
    }

    fn on_key_up(&mut self, vk: u32) {
        let _ = self.update_modifier(vk, false);
        if self.active_trigger_vk == Some(vk) {
            self.active_trigger_vk = None;
        }
    }
}

pub fn is_alt_pressed() -> bool {
    #[cfg(target_os = "macos")]
    {
        if macos_hook::is_alt_pressed() {
            return true;
        }
    }
    ALT_HELD.load(Ordering::Relaxed)
}

pub fn set_hooks_paused(paused: bool) {
    HOOKS_PAUSED.store(paused, Ordering::SeqCst);
    if paused {
        ALT_HELD.store(false, Ordering::Relaxed);
    }
}

/// Deduplicates held key repeats AND cross-source duplicates when macOS CGEventTap
/// and IOHIDManager both report the same physical or Karabiner-synthesized keystroke.
struct KeyDeduplicator {
    logical_pressed: [bool; 512],
    last_down: [Option<(Instant, KeySource)>; 512],
}

impl KeyDeduplicator {
    fn new() -> Self {
        Self {
            logical_pressed: [false; 512],
            last_down: [None; 512],
        }
    }

    /// Returns `Some(repeat)` if a `KeyDown` should be emitted, or `None` if suppressed
    /// as a cross-source duplicate.
    fn on_key_down(&mut self, vk: u32, source: KeySource, now: Instant) -> Option<bool> {
        let idx = vk as usize;
        if idx >= 512 {
            return Some(false);
        }
        if self.logical_pressed[idx] {
            if let Some((_, prev_src)) = self.last_down[idx] {
                if prev_src != source {
                    // Shadow event from the parallel capture channel while key is already held.
                    return None;
                }
            }
            return Some(true);
        }
        // Guard against micro-tap race: channel A delivered Down+Up, then channel B delivers
        // the same keystroke's Down a few ms later.
        if let Some((prev_at, prev_src)) = self.last_down[idx] {
            if prev_src != source && now.duration_since(prev_at) < Duration::from_millis(40) {
                return None;
            }
        }
        self.logical_pressed[idx] = true;
        self.last_down[idx] = Some((now, source));
        Some(false)
    }

    /// Returns `true` if a `KeyUp` should be emitted.
    fn on_key_up(&mut self, vk: u32, _source: KeySource) -> bool {
        let idx = vk as usize;
        if idx >= 512 {
            return true;
        }
        if !self.logical_pressed[idx] {
            return false;
        }
        self.logical_pressed[idx] = false;
        true
    }
}

/// Maps USB HID Usage ID (Usage Page 0x07: Keyboard/Keypad) to Windows VK codes
/// used by the KuroCat frontend keyboard layout.
#[allow(dead_code)]
pub fn hid_usage_to_vk(usage: u32) -> Option<u32> {
    let vk = match usage {
        // Letters A..Z (0x04..=0x1D)
        0x04..=0x1D => 0x41 + (usage - 0x04),
        // Digits 1..9 (0x1E..=0x26), 0 (0x27)
        0x1E..=0x26 => 0x31 + (usage - 0x1E),
        0x27 => 0x30,
        // Control & editing
        0x28 => 0x0D, // Return / Enter
        0x29 => 0x1B, // Escape
        0x2A => 0x08, // Backspace (Delete)
        0x2B => 0x09, // Tab
        0x2C => 0x20, // Space
        // Punctuation
        0x2D => 0xBD, // -
        0x2E => 0xBB, // =
        0x2F => 0xDB, // [
        0x30 => 0xDD, // ]
        0x31 | 0x32 => 0xDC, // \ and Non-US #
        0x33 => 0xBA, // ;
        0x34 => 0xDE, // '
        0x35 => 0xC0, // `
        0x36 => 0xBC, // ,
        0x37 => 0xBE, // .
        0x38 => 0xBF, // /
        0x39 => 0x14, // CapsLock
        // Function keys F1..F12 (0x3A..=0x45)
        0x3A..=0x45 => 0x70 + (usage - 0x3A),
        // Navigation
        0x49 => 0x2D, // Insert
        0x4A => 0x24, // Home
        0x4B => 0x21, // PageUp
        0x4C => 0x2E, // Forward Delete
        0x4D => 0x23, // End
        0x4E => 0x22, // PageDown
        0x4F => 0x27, // Right
        0x50 => 0x25, // Left
        0x51 => 0x28, // Down
        0x52 => 0x26, // Up
        // Numpad
        0x53 => 0x90,  // NumLock / Clear
        0x54 => 0x6F,  // Numpad /
        0x55 => 0x6A,  // Numpad *
        0x56 => 0x6D,  // Numpad -
        0x57 => 0x6B,  // Numpad +
        0x58 => 0x10D, // Numpad Enter
        0x59..=0x61 => 0x61 + (usage - 0x59), // Numpad 1..9
        0x62 => 0x60,  // Numpad 0
        0x63 => 0x6E,  // Numpad .
        // Modifiers
        0xE0 => 0xA2, // Left Control
        0xE1 => 0xA0, // Left Shift
        0xE2 => 0xA4, // Left Option / Alt
        0xE3 => 0x5B, // Left Command / GUI
        0xE4 => 0xA3, // Right Control
        0xE5 => 0xA1, // Right Shift
        0xE6 => 0xA5, // Right Option / Alt
        0xE7 => 0x5C, // Right Command / GUI
        _ => return None,
    };
    Some(vk)
}

/// Maps Linux evdev keycodes (`<linux/input-event-codes.h>`, also X11 evdev keycode - 8)
/// to Windows VK codes used by the KuroCat frontend keyboard layout.
#[allow(dead_code)]
pub fn linux_evdev_to_vk(code: u16) -> Option<u32> {
    let vk = match code {
        1 => 0x1B,   // KEY_ESC
        2..=10 => 0x31 + (code as u32 - 2), // KEY_1..KEY_9
        11 => 0x30,  // KEY_0
        12 => 0xBD,  // KEY_MINUS
        13 => 0xBB,  // KEY_EQUAL
        14 => 0x08,  // KEY_BACKSPACE
        15 => 0x09,  // KEY_TAB
        16 => 0x51,  // Q
        17 => 0x57,  // W
        18 => 0x45,  // E
        19 => 0x52,  // R
        20 => 0x54,  // T
        21 => 0x59,  // Y
        22 => 0x55,  // U
        23 => 0x49,  // I
        24 => 0x4F,  // O
        25 => 0x50,  // P
        26 => 0xDB,  // KEY_LEFTBRACE [
        27 => 0xDD,  // KEY_RIGHTBRACE ]
        28 => 0x0D,  // KEY_ENTER
        29 => 0xA2,  // KEY_LEFTCTRL
        30 => 0x41,  // A
        31 => 0x53,  // S
        32 => 0x44,  // D
        33 => 0x46,  // F
        34 => 0x47,  // G
        35 => 0x48,  // H
        36 => 0x4A,  // J
        37 => 0x4B,  // K
        38 => 0x4C,  // L
        39 => 0xBA,  // KEY_SEMICOLON ;
        40 => 0xDE,  // KEY_APOSTROPHE '
        41 => 0xC0,  // KEY_GRAVE `
        42 => 0xA0,  // KEY_LEFTSHIFT
        43 => 0xDC,  // KEY_BACKSLASH \
        44 => 0x5A,  // Z
        45 => 0x58,  // X
        46 => 0x43,  // C
        47 => 0x56,  // V
        48 => 0x42,  // B
        49 => 0x4E,  // N
        50 => 0x4D,  // M
        51 => 0xBC,  // KEY_COMMA ,
        52 => 0xBE,  // KEY_DOT .
        53 => 0xBF,  // KEY_SLASH /
        54 => 0xA1,  // KEY_RIGHTSHIFT
        55 => 0x6A,  // KEY_KPASTERISK
        56 => 0xA4,  // KEY_LEFTALT
        57 => 0x20,  // KEY_SPACE
        58 => 0x14,  // KEY_CAPSLOCK
        59..=68 => 0x70 + (code as u32 - 59), // KEY_F1..KEY_F10
        69 => 0x90,  // KEY_NUMLOCK
        70 => 0x91,  // KEY_SCROLLLOCK
        71 => 0x67,  // KEY_KP7
        72 => 0x68,  // KEY_KP8
        73 => 0x69,  // KEY_KP9
        74 => 0x6D,  // KEY_KPMINUS
        75 => 0x64,  // KEY_KP4
        76 => 0x65,  // KEY_KP5
        77 => 0x66,  // KEY_KP6
        78 => 0x6B,  // KEY_KPPLUS
        79 => 0x61,  // KEY_KP1
        80 => 0x62,  // KEY_KP2
        81 => 0x63,  // KEY_KP3
        82 => 0x60,  // KEY_KP0
        83 => 0x6E,  // KEY_KPDOT
        87 => 0x7A,  // KEY_F11
        88 => 0x7B,  // KEY_F12
        96 => 0x10D, // KEY_KPENTER (distinguished Numpad Enter)
        97 => 0xA3,  // KEY_RIGHTCTRL
        98 => 0x6F,  // KEY_KPSLASH
        99 => 0x2C,  // KEY_SYSRQ (PrintScreen)
        100 => 0xA5, // KEY_RIGHTALT
        102 => 0x24, // KEY_HOME
        103 => 0x26, // KEY_UP
        104 => 0x21, // KEY_PAGEUP
        105 => 0x25, // KEY_LEFT
        106 => 0x27, // KEY_RIGHT
        107 => 0x23, // KEY_END
        108 => 0x28, // KEY_DOWN
        109 => 0x22, // KEY_PAGEDOWN
        110 => 0x2D, // KEY_INSERT
        111 => 0x2E, // KEY_DELETE
        119 => 0x13, // KEY_PAUSE
        125 => 0x5B, // KEY_LEFTMETA (Super/Win)
        126 => 0x5C, // KEY_RIGHTMETA
        127 => 0x5D, // KEY_COMPOSE (Menu)
        _ => return None,
    };
    Some(vk)
}

pub fn start_global_hooks(app: AppHandle) {
    let (tx, rx) = mpsc::channel::<RawHookMsg>();
    let _ = HOOK_TX.set(tx);
    #[cfg(target_os = "macos")]
    let app_for_mac = app.clone();

    // Dispatcher thread: deduplicates held key repeats & multi-channel macOS events,
    // throttles mouse moves to ~60Hz, and reconciles lost KeyUp/MouseUp events (Fixes #3 & #4).
    std::thread::spawn(move || {
        let mut dedup = KeyDeduplicator::new();
        let mut suppressed_hotkey_vks = [false; 256];
        let mut last_emotion_hotkey_at = Instant::now() - Duration::from_secs(1);
        let mut pause_matcher = PauseHotkeyMatcher::new();
        let mut last_pause_hotkey_at = Instant::now() - Duration::from_secs(1);
        let mut was_paused = false;
        let mut last_mouse_emit = Instant::now() - Duration::from_secs(1);
        let mut last_mouse_xy: Option<(i32, i32)> = None;
        let mut mouse_down = [false; 3]; // 0: left, 1: right, 2: middle
        let mut last_reconcile = Instant::now();

        let btn_index = |btn: &str| -> Option<usize> {
            match btn {
                "left" => Some(0),
                "right" => Some(1),
                "middle" => Some(2),
                _ => None,
            }
        };

        let emit_input = |app: &AppHandle, ev: InputEvent| {
            crate::obs::broadcast_input(&ev);
            let _ = app.emit("kuro-input", ev);
        };

        let release_all_held =
            |app: &AppHandle, dedup: &mut KeyDeduplicator, mouse_down: &mut [bool; 3]| {
                for (i, name) in [(0usize, "left"), (1, "right"), (2, "middle")] {
                    if mouse_down[i] {
                        mouse_down[i] = false;
                        emit_input(
                            app,
                            InputEvent::MouseUp {
                                button: name.to_string(),
                            },
                        );
                    }
                }
                for vk in 0..dedup.logical_pressed.len() {
                    if dedup.logical_pressed[vk] {
                        dedup.logical_pressed[vk] = false;
                        emit_input(
                            app,
                            InputEvent::KeyUp {
                                vk: vk as u32,
                                scan: 0,
                            },
                        );
                    }
                }
            };

        loop {
            let msg = match rx.recv_timeout(Duration::from_millis(450)) {
                Ok(m) => Some(m),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };

            if let Some(ref m) = msg {
                match *m {
                    RawHookMsg::KeyDown { vk, .. } => {
                        let spec = pause_hotkey_store()
                            .lock()
                            .map(|g| g.clone())
                            .unwrap_or_default();
                        if pause_matcher.on_key_down(vk, &spec, cfg!(target_os = "macos")) {
                            if (vk as usize) < suppressed_hotkey_vks.len() {
                                suppressed_hotkey_vks[vk as usize] = true;
                            }
                            let now = Instant::now();
                            if now.duration_since(last_pause_hotkey_at) >= Duration::from_millis(240)
                            {
                                last_pause_hotkey_at = now;
                                let app_toggle = app.clone();
                                std::thread::spawn(move || {
                                    let _ = crate::tray::toggle_pause_guard(&app_toggle);
                                });
                            }
                            continue;
                        }
                    }
                    RawHookMsg::KeyUp { vk, .. } => {
                        pause_matcher.on_key_up(vk);
                    }
                    _ => {}
                }
            }

            if HOOKS_PAUSED.load(Ordering::Relaxed) {
                if !was_paused {
                    suppressed_hotkey_vks.fill(false);
                    was_paused = true;
                }
                release_all_held(&app, &mut dedup, &mut mouse_down);
                continue;
            }
            was_paused = false;

            if let Some(msg) = msg {
                match msg {
                    RawHookMsg::KeyDown { vk, scan, source } => {
                        record_focus_trigger_input();
                        if is_alt_vk(vk) {
                            ALT_HELD.store(true, Ordering::Relaxed);
                        }
                        if PASSWORD_PRIVACY_ACTIVE.load(Ordering::Relaxed) {
                            // Zero password keystrokes leave Rust — only emit a content-less privacy pulse!
                            if let Some(repeat) = dedup.on_key_down(vk, source, Instant::now()) {
                                if !repeat {
                                    emit_input(&app, InputEvent::PrivacyTyping);
                                }
                            }
                            continue;
                        }
                        let now = Instant::now();
                        if let Some(repeat) = dedup.on_key_down(vk, source, now) {
                            if EXPRESSION_HOTKEYS_ENABLED.load(Ordering::Relaxed)
                                && modifiers_match_expression_hotkey(
                                    &dedup.logical_pressed,
                                    ALT_HELD.load(Ordering::Relaxed),
                                )
                            {
                                if let Some(emotion) = resolve_expression_hotkey(vk) {
                                    if (vk as usize) < suppressed_hotkey_vks.len() {
                                        suppressed_hotkey_vks[vk as usize] = true;
                                    }
                                    if !repeat
                                        && now.duration_since(last_emotion_hotkey_at)
                                            >= Duration::from_millis(160)
                                    {
                                        last_emotion_hotkey_at = now;
                                        let payload = serde_json::json!({
                                            "kind": "emotion",
                                            "emotion": emotion,
                                            "source": "hotkey",
                                        });
                                        crate::obs::broadcast_pet_interaction(&payload);
                                        let _ = app.emit("kuro-pet-interaction", payload);
                                    }
                                    continue;
                                }
                            }
                            if !repeat {
                                KEY_EVENTS_RECEIVED.fetch_add(1, Ordering::Relaxed);
                            }
                            emit_input(&app, InputEvent::KeyDown { vk, scan, repeat });
                        }
                    }
                    RawHookMsg::KeyUp { vk, scan, source } => {
                        let idx = vk as usize;
                        if PASSWORD_PRIVACY_ACTIVE.load(Ordering::Relaxed) {
                            if idx < suppressed_hotkey_vks.len() {
                                suppressed_hotkey_vks[idx] = false;
                            }
                            let _ = dedup.on_key_up(vk, source);
                            if is_alt_vk(vk)
                                && !(dedup.logical_pressed[0x12]
                                    || dedup.logical_pressed[0xA4]
                                    || dedup.logical_pressed[0xA5])
                            {
                                ALT_HELD.store(false, Ordering::Relaxed);
                            }
                            continue;
                        }
                        if idx < suppressed_hotkey_vks.len() && suppressed_hotkey_vks[idx] {
                            suppressed_hotkey_vks[idx] = false;
                            let _ = dedup.on_key_up(vk, source);
                            continue;
                        }
                        let emitted = dedup.on_key_up(vk, source);
                        if is_alt_vk(vk)
                            && !(dedup.logical_pressed[0x12]
                                || dedup.logical_pressed[0xA4]
                                || dedup.logical_pressed[0xA5])
                        {
                            ALT_HELD.store(false, Ordering::Relaxed);
                        }
                        if emitted {
                            emit_input(&app, InputEvent::KeyUp { vk, scan });
                        }
                    }
                    RawHookMsg::MouseDown(btn) => {
                        record_focus_trigger_input();
                        if let Some(i) = btn_index(btn) {
                            mouse_down[i] = true;
                        }
                        emit_input(
                            &app,
                            InputEvent::MouseDown {
                                #[cfg(target_os = "macos")]
                                point: crate::trackpad::click_point(),
                                button: btn.to_string(),
                            },
                        );
                    }
                    RawHookMsg::MouseUp(btn) => {
                        if let Some(i) = btn_index(btn) {
                            mouse_down[i] = false;
                        }
                        emit_input(
                            &app,
                            InputEvent::MouseUp {
                                button: btn.to_string(),
                            },
                        );
                    }
                    RawHookMsg::MouseWheel(delta) => {
                        emit_input(&app, InputEvent::MouseWheel { delta });
                    }
                    RawHookMsg::MouseMove { x, y } => {
                        // Drop synthetic 0px repeats and 1px optical sensor desk vibration so sleeping cats are never falsely woken!
                        if let Some((lx, ly)) = last_mouse_xy {
                            if (x - lx).abs() <= 1 && (y - ly).abs() <= 1 {
                                continue;
                            }
                        }
                        let now = Instant::now();
                        // Cat eye-tracking & mouse springs smoothly interpolate 30Hz (20Hz in PC games
                        // and heavy DirectX CAD/3D viewport apps), cutting 1000Hz-8000Hz IPC storms.
                        let min_gap = if crate::game_detect::is_heavy_gpu_app_active() {
                            Duration::from_millis(50)
                        } else {
                            Duration::from_millis(33)
                        };
                        if now.duration_since(last_mouse_emit) >= min_gap {
                            last_mouse_emit = now;
                            last_mouse_xy = Some((x, y));
                            let (nx, ny) = normalize_screen_point(x, y);
                            emit_input(&app, InputEvent::MouseMove { x, y, nx, ny });
                        }
                    }
                }
            }

            let _ = &mut last_reconcile;
        }
    });

    #[cfg(target_os = "macos")]
    macos_hook::start_input_listeners(app_for_mac);

}

#[cfg(target_os = "macos")]
fn normalize_screen_point(x: i32, y: i32) -> (f64, f64) {
    let (w, h) = macos_hook::main_display_size();
    let nx = (x as f64 / w.max(1.0)).clamp(0.0, 1.0);
    let ny = (y as f64 / h.max(1.0)).clamp(0.0, 1.0);
    (nx, ny)
}

/// Parses `codesign -d -r- <app>` output into a canonical macOS TCC signing identity fingerprint:
/// - Ad-hoc builds: `cdhash:<sorted-hashes>` (changes on every build)
/// - Stable self-signed leaf certificate builds (`scripts/macos-codesign.sh`): `cert:<sha1>`
/// - Apple Developer ID / CA-signed builds: `dr:<normalized-designated-requirement>`
///
/// Tracking all three forms lets startup detect identity transitions (especially upgrading from
/// legacy ad-hoc builds <= v5.1.2 to the fixed certificate builds >= v5.1.3) and auto-purge
/// stale macOS TCC "ghost toggles" once without ever disturbing working or unchanged certs.
pub(crate) fn parse_macos_signing_identity(codesign_output: &str) -> Option<String> {
    let req_line = codesign_output
        .lines()
        .find_map(|line| {
            let trimmed = line.trim();
            trimmed
                .split_once("designated =>")
                .map(|(_, rhs)| rhs.trim())
        })
        .unwrap_or(codesign_output.trim());

    if req_line.is_empty() {
        return None;
    }

    let lower = req_line.to_ascii_lowercase();

    // 1. Fixed self-signed certificate leaf hash (e.g. `certificate leaf = H"fca9bb6e..."`)
    if let Some(leaf_idx) = lower.find("certificate leaf") {
        let after_leaf = lower[leaf_idx + "certificate leaf".len()..].trim_start();
        if let Some(after_eq) = after_leaf.strip_prefix('=') {
            let after_eq = after_eq.trim_start();
            if let Some(after_h) = after_eq.strip_prefix("h\"") {
                if let Some(end) = after_h.find('"') {
                    let hex = after_h[..end].trim();
                    if hex.len() >= 16 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
                        return Some(format!("cert:{}", hex));
                    }
                }
            }
        }
    }

    // 2. Apple Developer ID / CA-signed designated requirement
    if lower.contains("anchor apple") || lower.contains("certificate ") {
        let normalized = req_line
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if !normalized.is_empty() {
            return Some(format!("dr:{}", normalized));
        }
        return None;
    }

    // 3. Ad-hoc signature pinned to per-binary cdhash(es)
    let mut hashes: Vec<String> = Vec::new();
    let mut rest = req_line;
    while let Some(idx) = rest.find("cdhash H\"") {
        let after = &rest[idx + "cdhash H\"".len()..];
        let Some(end) = after.find('"') else {
            break;
        };
        let hex = after[..end].trim().to_ascii_lowercase();
        if hex.len() >= 16 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
            hashes.push(hex);
        }
        rest = &after[end + 1..];
    }

    if hashes.is_empty() {
        return None;
    }
    hashes.sort();
    hashes.dedup();
    Some(format!("cdhash:{}", hashes.join("|")))
}

/// Decides whether startup should run `tccutil reset` once to purge broken macOS "ghost toggles"
/// left behind after a code-signing identity change (ad-hoc rebuild OR ad-hoc -> certificate migration).
pub(crate) fn should_auto_reset_stale_macos_tcc(
    current_sig: Option<&str>,
    prev_recorded_sig: Option<&str>,
    has_existing_settings: bool,
    ax_trusted: bool,
    listen_trusted: bool,
) -> bool {
    let Some(curr) = current_sig.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    // Never disturb already-working permissions
    if ax_trusted && listen_trusted {
        return false;
    }
    match prev_recorded_sig.map(str::trim).filter(|s| !s.is_empty()) {
        // Already checked/reset once for this exact signing identity — never loop!
        Some(prev) if prev == curr => false,
        // Upgraded across different signing identities (e.g. ad-hoc -> fixed cert) -> stale ghost entry!
        Some(_) => true,
        // Upgraded from an older version (<= v5.1.0 / v5.1.3 cert without marker) that already saved settings.json
        None => has_existing_settings,
    }
}

/// Returns ONLY the macOS TCC services that are currently untrusted when an identity transition
/// requires purging stale ghost toggles, ensuring an already-working grant is never wiped.
pub(crate) fn stale_macos_tcc_services_to_reset(
    current_sig: Option<&str>,
    prev_recorded_sig: Option<&str>,
    has_existing_settings: bool,
    ax_trusted: bool,
    listen_trusted: bool,
) -> Vec<&'static str> {
    if !should_auto_reset_stale_macos_tcc(
        current_sig,
        prev_recorded_sig,
        has_existing_settings,
        ax_trusted,
        listen_trusted,
    ) {
        return Vec::new();
    }
    let mut services = Vec::with_capacity(2);
    if !ax_trusted {
        services.push("Accessibility");
    }
    if !listen_trusted {
        services.push("ListenEvent");
    }
    services
}

/// Extracts `kCGSSessionSecureInputPID = <pid>` from `ioreg -l -w 0` output when another macOS
/// app has enabled Secure Keyboard Input (which silently blocks global keyboard capture).
pub(crate) fn parse_macos_secure_input_pid(ioreg_output: &str) -> Option<u32> {
    for line in ioreg_output.lines() {
        let Some((_, rhs)) = line.split_once("kCGSSessionSecureInputPID") else {
            continue;
        };
        let digits: String = rhs
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if let Ok(pid) = digits.parse::<u32>() {
            if pid > 0 {
                return Some(pid);
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
pub mod macos_hook {
    use super::{
        hid_usage_to_vk, parse_macos_secure_input_pid, parse_macos_signing_identity,
        stale_macos_tcc_services_to_reset, KeySource, RawHookMsg, HOOK_TX, KEY_EVENTS_RECEIVED,
    };
    use crate::mac_keycodes::{keyboard_action_vk, macos_keycode_to_vk, modifier_down};
    use block2::{Block, RcBlock};
    use objc2_app_kit::{
        NSEvent, NSEventMask, NSEventType, NSWorkspace, NSWorkspaceDidWakeNotification,
        NSWorkspaceScreensDidWakeNotification, NSWorkspaceSessionDidBecomeActiveNotification,
    };
    use objc2_foundation::NSNotification;
    use std::ffi::c_void;
    use std::ptr::NonNull;
    use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
    use std::sync::{Once, OnceLock};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use tauri::AppHandle;

    type CGEventTapProxy = *mut c_void;
    type CGEventRef = *mut c_void;
    type CFMachPortRef = *mut c_void;
    type CFRunLoopSourceRef = *mut c_void;
    type CFRunLoopTimerRef = *mut c_void;
    type CFRunLoopRef = *mut c_void;
    type CFStringRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFArrayRef = *const c_void;
    type CFAllocatorRef = *const c_void;
    type CFBooleanRef = *const c_void;
    type CGEventType = u32;
    type CGEventMask = u64;
    type CGDirectDisplayID = u32;

    type IOHIDManagerRef = *mut c_void;
    type IOHIDDeviceRef = *mut c_void;
    type IOHIDValueRef = *mut c_void;
    type IOHIDElementRef = *mut c_void;
    type IOReturn = i32;
    type IOOptionBits = u32;

    #[repr(C)]
    #[derive(Copy, Clone, Debug)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Copy, Clone, Debug)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Copy, Clone, Debug)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
    const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
    const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
    const K_CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
    const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
    const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
    const K_CG_EVENT_RIGHT_MOUSE_DRAGGED: u32 = 7;
    const K_CG_EVENT_KEY_DOWN: u32 = 10;
    const K_CG_EVENT_KEY_UP: u32 = 11;
    const K_CG_EVENT_FLAGS_CHANGED: u32 = 12;
    const K_CG_EVENT_SCROLL_WHEEL: u32 = 22;
    const K_CG_EVENT_OTHER_MOUSE_DOWN: u32 = 25;
    const K_CG_EVENT_OTHER_MOUSE_UP: u32 = 26;
    const K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFFFFFE;
    const K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFFFFFF;
    const K_CF_RUN_LOOP_RUN_FINISHED: i32 = 1;

    const K_CG_KEYBOARD_EVENT_KEYCODE: u32 = 9;
    const K_CG_SCROLL_WHEEL_EVENT_DELTA_AXIS_1: u32 = 11;

    const K_CG_HID_EVENT_TAP: u32 = 0;
    const K_CG_SESSION_EVENT_TAP: u32 = 1;
    const K_CG_HEAD_INSERT_EVENT_TAP: u32 = 0;
    const K_CG_EVENT_TAP_OPTION_DEFAULT: u32 = 0;
    const K_CG_EVENT_TAP_OPTION_LISTEN_ONLY: u32 = 1;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x08000100;
    const K_CF_NUMBER_SINT32_TYPE: isize = 3;

    const K_IO_HID_OPTIONS_TYPE_NONE: IOOptionBits = 0;
    const K_IO_RETURN_SUCCESS: IOReturn = 0;
    const K_HID_PAGE_GENERIC_DESKTOP: i32 = 0x01;
    const K_HID_USAGE_GD_KEYBOARD: i32 = 0x06;
    const K_HID_USAGE_GD_KEYPAD: i32 = 0x07;
    const K_HID_PAGE_KEYBOARD_OR_KEYPAD: u32 = 0x07;

    // CGEventFlags modifier masks
    const FLAG_OPTION: u64 = 0x00080000;

    type CGEventTapCallBack = extern "C" fn(
        proxy: CGEventTapProxy,
        event_type: CGEventType,
        event: CGEventRef,
        user_info: *mut c_void,
    ) -> CGEventRef;

    type CFRunLoopTimerCallBack = extern "C" fn(timer: CFRunLoopTimerRef, info: *mut c_void);

    type IOHIDValueCallback = extern "C" fn(
        context: *mut c_void,
        result: IOReturn,
        sender: *mut c_void,
        value: IOHIDValueRef,
    );

    type IOHIDDeviceCallback = extern "C" fn(
        context: *mut c_void,
        result: IOReturn,
        sender: *mut c_void,
        device: IOHIDDeviceRef,
    );

    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        fn IsSecureEventInputEnabled() -> u8;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGPreflightListenEventAccess() -> bool;
        fn CGRequestListenEventAccess() -> bool;
        fn CGEventSourceFlagsState(state_id: i32) -> u64;
        fn CGEventSourceButtonState(state_id: i32, button: u32) -> bool;
        fn CGEventTapCreate(
            tap: u32,
            place: u32,
            options: u32,
            events_of_interest: CGEventMask,
            callback: CGEventTapCallBack,
            user_info: *mut c_void,
        ) -> CFMachPortRef;
        fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
        fn CGEventTapIsEnabled(tap: CFMachPortRef) -> bool;
        fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
        fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
        fn CGEventGetFlags(event: CGEventRef) -> u64;
        fn CGMainDisplayID() -> CGDirectDisplayID;
        fn CGDisplayBounds(display: CGDirectDisplayID) -> CGRect;
        fn CGEventCreate(source: *const c_void) -> CGEventRef;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFRunLoopCommonModes: CFStringRef;
        static kCFRunLoopDefaultMode: CFStringRef;
        static kCFBooleanTrue: CFBooleanRef;
        static kCFTypeDictionaryKeyCallBacks: u8;
        static kCFTypeDictionaryValueCallBacks: u8;
        static kCFTypeArrayCallBacks: u8;

        fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: isize,
            encoding: u32,
            is_external_representation: u8,
        ) -> CFStringRef;
        fn CFNumberCreate(
            allocator: CFAllocatorRef,
            the_type: isize,
            value_ptr: *const c_void,
        ) -> *const c_void;
        fn CFArrayCreate(
            allocator: CFAllocatorRef,
            values: *const *const c_void,
            num_values: isize,
            call_backs: *const c_void,
        ) -> CFArrayRef;
        fn CFDictionaryCreate(
            allocator: CFAllocatorRef,
            keys: *const *const c_void,
            values: *const *const c_void,
            num_values: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> CFDictionaryRef;
        fn CFMachPortCreateRunLoopSource(
            allocator: CFAllocatorRef,
            port: CFMachPortRef,
            order: isize,
        ) -> CFRunLoopSourceRef;
        fn CFMachPortInvalidate(port: CFMachPortRef);
        fn CFRunLoopGetCurrent() -> CFRunLoopRef;
        fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
        fn CFRunLoopRemoveSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
        fn CFRunLoopRun();
        fn CFRunLoopRunInMode(mode: CFStringRef, seconds: f64, return_after_source: u8) -> i32;
        fn CFRunLoopStop(rl: CFRunLoopRef);
        fn CFRunLoopPerformBlock(rl: CFRunLoopRef, mode: CFStringRef, block: &Block<dyn Fn()>);
        fn CFRunLoopWakeUp(rl: CFRunLoopRef);
        fn CFAbsoluteTimeGetCurrent() -> f64;
        fn CFRunLoopTimerCreate(
            allocator: CFAllocatorRef,
            fire_date: f64,
            interval: f64,
            flags: usize,
            order: isize,
            callout: CFRunLoopTimerCallBack,
            context: *mut c_void,
        ) -> CFRunLoopTimerRef;
        fn CFRunLoopAddTimer(rl: CFRunLoopRef, timer: CFRunLoopTimerRef, mode: CFStringRef);
        fn CFRunLoopTimerInvalidate(timer: CFRunLoopTimerRef);
        fn CFRelease(cf: *const c_void);
    }

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOHIDManagerCreate(allocator: CFAllocatorRef, options: IOOptionBits) -> IOHIDManagerRef;
        fn IOHIDManagerSetDeviceMatchingMultiple(manager: IOHIDManagerRef, multiple: CFArrayRef);
        fn IOHIDManagerRegisterInputValueCallback(
            manager: IOHIDManagerRef,
            callback: Option<IOHIDValueCallback>,
            context: *mut c_void,
        );
        fn IOHIDManagerRegisterDeviceMatchingCallback(
            manager: IOHIDManagerRef,
            callback: Option<IOHIDDeviceCallback>,
            context: *mut c_void,
        );
        fn IOHIDManagerRegisterDeviceRemovalCallback(
            manager: IOHIDManagerRef,
            callback: Option<IOHIDDeviceCallback>,
            context: *mut c_void,
        );
        fn IOHIDManagerScheduleWithRunLoop(
            manager: IOHIDManagerRef,
            run_loop: CFRunLoopRef,
            run_loop_mode: CFStringRef,
        );
        fn IOHIDManagerUnscheduleFromRunLoop(
            manager: IOHIDManagerRef,
            run_loop: CFRunLoopRef,
            run_loop_mode: CFStringRef,
        );
        fn IOHIDManagerOpen(manager: IOHIDManagerRef, options: IOOptionBits) -> IOReturn;
        fn IOHIDManagerClose(manager: IOHIDManagerRef, options: IOOptionBits) -> IOReturn;
        fn IOHIDValueGetElement(value: IOHIDValueRef) -> IOHIDElementRef;
        fn IOHIDValueGetLength(value: IOHIDValueRef) -> isize;
        fn IOHIDValueGetIntegerValue(value: IOHIDValueRef) -> isize;
        fn IOHIDElementGetUsagePage(element: IOHIDElementRef) -> u32;
        fn IOHIDElementGetUsage(element: IOHIDElementRef) -> u32;
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        static kAXTrustedCheckOptionPrompt: CFStringRef;
        fn AXIsProcessTrusted() -> bool;
        fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    }

    static MAC_APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();
    static HOOK_RUN_LOOP: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
    static TAP_PORT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
    static TAP_ACTIVE: AtomicBool = AtomicBool::new(false);
    static TAP_HAS_KEYBOARD: AtomicBool = AtomicBool::new(false);
    static HID_ACTIVE: AtomicBool = AtomicBool::new(false);
    static APPKIT_MONITOR_ACTIVE: AtomicBool = AtomicBool::new(false);
    static TAP_KEY_EVENTS: AtomicU64 = AtomicU64::new(0);
    static HID_KEY_EVENTS: AtomicU64 = AtomicU64::new(0);
    static APPKIT_KEY_EVENTS: AtomicU64 = AtomicU64::new(0);
    static HID_DEVICE_COUNT: AtomicU64 = AtomicU64::new(0);
    static SNAPSHOT_AX: AtomicBool = AtomicBool::new(false);
    static SNAPSHOT_LISTEN: AtomicBool = AtomicBool::new(false);
    static RECONNECT_REQUESTED: AtomicBool = AtomicBool::new(false);
    static HID_RECONNECT_REQUESTED: AtomicBool = AtomicBool::new(false);
    static LAST_TICK_WALL_MS: AtomicU64 = AtomicU64::new(0);

    /// Channel 3 (#63): Passive AppKit `NSEvent` global keyboard monitor backed purely by
    /// Accessibility (`AXIsProcessTrusted`), rescuing keyboard capture on macOS 15/26 when
    /// `ListenEvent` TCC lags behind or external Bluetooth keyboards bypass `IOHIDManager`.
    fn ensure_appkit_keyboard_monitor() {
        if !unsafe { AXIsProcessTrusted() } {
            return;
        }
        if APPKIT_MONITOR_ACTIVE.swap(true, Ordering::AcqRel) {
            return;
        }
        let Some(app) = MAC_APP_HANDLE.get() else {
            APPKIT_MONITOR_ACTIVE.store(false, Ordering::Release);
            return;
        };
        let queued = app.run_on_main_thread(|| {
            let mask = NSEventMask::KeyDown | NSEventMask::KeyUp | NSEventMask::FlagsChanged;
            let handler = RcBlock::new(|ev: NonNull<NSEvent>| {
                let ev_ref = unsafe { ev.as_ref() };
                let kc = ev_ref.keyCode();
                let Some(vk) = macos_keycode_to_vk(kc) else {
                    return;
                };
                let Some(tx) = HOOK_TX.get() else {
                    return;
                };
                match ev_ref.r#type() {
                    NSEventType::KeyDown => {
                        APPKIT_KEY_EVENTS.fetch_add(1, Ordering::Relaxed);
                        let _ = tx.send(RawHookMsg::KeyDown {
                            vk,
                            scan: kc as u32,
                            source: KeySource::AppKit,
                        });
                    }
                    NSEventType::KeyUp => {
                        let _ = tx.send(RawHookMsg::KeyUp {
                            vk,
                            scan: kc as u32,
                            source: KeySource::AppKit,
                        });
                    }
                    NSEventType::FlagsChanged => {
                        let flags = ev_ref.modifierFlags().0 as u64;
                        let Some(is_down) = modifier_down(kc, flags) else {
                            return;
                        };
                        if is_down {
                            APPKIT_KEY_EVENTS.fetch_add(1, Ordering::Relaxed);
                            let _ = tx.send(RawHookMsg::KeyDown {
                                vk,
                                scan: kc as u32,
                                source: KeySource::AppKit,
                            });
                        } else {
                            let _ = tx.send(RawHookMsg::KeyUp {
                                vk,
                                scan: kc as u32,
                                source: KeySource::AppKit,
                            });
                        }
                    }
                    _ => {}
                }
            });
            if let Some(monitor) =
                NSEvent::addGlobalMonitorForEventsMatchingMask_handler(mask, &handler)
            {
                std::mem::forget(monitor);
            } else {
                APPKIT_MONITOR_ACTIVE.store(false, Ordering::Release);
            }
        });
        if queued.is_err() {
            APPKIT_MONITOR_ACTIVE.store(false, Ordering::Release);
        }
    }

    pub(super) fn start_input_listeners(app: AppHandle) {
        let _ = MAC_APP_HANDLE.set(app);
        install_wake_observers();
        ensure_appkit_keyboard_monitor();
        spawn_input_workers(run_event_tap_loop, run_hid_loop);
    }

    fn spawn_input_workers(
        event_tap: impl FnOnce() + Send + 'static,
        hid: impl FnOnce() + Send + 'static,
    ) -> (JoinHandle<()>, JoinHandle<()>) {
        // IOHIDManagerOpen/Close can block in a device driver. Keep that work off
        // the run loop that delivers CGEventTap keyboard and mouse events.
        (thread::spawn(event_tap), thread::spawn(hid))
    }

    fn install_wake_observers() {
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        let observer = RcBlock::new(|_: NonNull<NSNotification>| request_reconnect());
        // NSWorkspace retains these capture-free callbacks for the lifetime of the app.
        unsafe {
            for name in [
                NSWorkspaceDidWakeNotification,
                NSWorkspaceScreensDidWakeNotification,
                NSWorkspaceSessionDidBecomeActiveNotification,
            ] {
                center.addObserverForName_object_queue_usingBlock(
                    Some(name),
                    None,
                    None,
                    &observer,
                );
            }
        }
    }

    fn request_reconnect() {
        HID_RECONNECT_REQUESTED.store(true, Ordering::Release);
        if RECONNECT_REQUESTED.swap(true, Ordering::AcqRel) {
            return;
        }
        let rl = HOOK_RUN_LOOP.load(Ordering::Acquire);
        if !rl.is_null() {
            let stop = RcBlock::new(|| unsafe {
                if RECONNECT_REQUESTED.swap(false, Ordering::AcqRel) {
                    CFRunLoopStop(CFRunLoopGetCurrent());
                }
            });
            // The worker owns this run loop for the lifetime of the app. Schedule cleanup
            // on that same thread and wake it even when the watchdog has not fired.
            unsafe {
                CFRunLoopPerformBlock(rl, kCFRunLoopDefaultMode, &stop);
                CFRunLoopWakeUp(rl);
            }
        }
    }

    #[derive(Debug, Clone)]
    pub struct MacInputStatus {
        pub accessibility: bool,
        pub input_monitoring: bool,
        pub tap_active: bool,
        pub tap_has_keyboard: bool,
        pub hid_active: bool,
        pub hid_device_count: u64,
        pub appkit_active: bool,
        pub secure_input_enabled: bool,
        pub tap_key_events: u64,
        pub hid_key_events: u64,
        pub appkit_key_events: u64,
        pub key_events_received: u64,
    }

    fn wall_clock_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    fn detect_secure_input_owner() -> Option<String> {
        let out = std::process::Command::new("/usr/sbin/ioreg")
            .args(["-l", "-w", "0"])
            .output()
            .ok()?;
        let pid = parse_macos_secure_input_pid(&String::from_utf8_lossy(&out.stdout))?;
        let proc_name = std::process::Command::new("/bin/ps")
            .args(["-p", &pid.to_string(), "-o", "comm="])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty());
        Some(match proc_name {
            Some(name) => format!("{} (PID {})", name, pid),
            None => format!("PID {}", pid),
        })
    }

    pub fn get_macos_input_status() -> MacInputStatus {
        MacInputStatus {
            accessibility: unsafe { AXIsProcessTrusted() },
            input_monitoring: unsafe { CGPreflightListenEventAccess() },
            tap_active: TAP_ACTIVE.load(Ordering::Acquire),
            tap_has_keyboard: TAP_HAS_KEYBOARD.load(Ordering::Acquire),
            hid_active: HID_ACTIVE.load(Ordering::Acquire),
            hid_device_count: HID_DEVICE_COUNT.load(Ordering::Acquire),
            appkit_active: APPKIT_MONITOR_ACTIVE.load(Ordering::Acquire),
            secure_input_enabled: unsafe { IsSecureEventInputEnabled() != 0 },
            tap_key_events: TAP_KEY_EVENTS.load(Ordering::Relaxed),
            hid_key_events: HID_KEY_EVENTS.load(Ordering::Relaxed),
            appkit_key_events: APPKIT_KEY_EVENTS.load(Ordering::Relaxed),
            key_events_received: KEY_EVENTS_RECEIVED.load(Ordering::Relaxed),
        }
    }

    pub fn trigger_macos_reconnect() {
        unsafe {
            if !CGPreflightListenEventAccess() {
                let _ = CGRequestListenEventAccess();
            }
        }
        ensure_appkit_keyboard_monitor();
        request_reconnect();
    }

    pub fn open_macos_privacy_pane(pane: &str) {
        let url = match pane {
            "input_monitoring" => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent"
            }
            _ => "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
        };
        let _ = std::process::Command::new("open").arg(url).spawn();
    }

    pub fn show_macos_diagnostics_dialog() {
        std::thread::spawn(|| {
            use crate::i18n::{t, tf};
            let lang = crate::i18n::DEFAULT_LOCALE;
            let st = get_macos_input_status();
            let granted = |ok: bool| {
                t(lang, if ok { "native.diag_granted" } else { "native.diag_not_effective" })
            };
            let ax_txt = granted(st.accessibility);
            let listen_txt = granted(st.input_monitoring);
            let running_keys =
                |count: u64| tf(lang, "native.diag_running_keys", &[("count", count.to_string())]);
            let tap_txt = if st.tap_active && st.tap_has_keyboard {
                running_keys(st.tap_key_events as u64)
            } else if st.tap_active {
                t(lang, "native.diag_mouse_only")
            } else {
                t(lang, "native.diag_not_running")
            };
            let hid_txt = if st.hid_active {
                tf(
                    lang,
                    "native.diag_hid_running",
                    &[
                        ("devices", st.hid_device_count.to_string()),
                        ("count", st.hid_key_events.to_string()),
                    ],
                )
            } else {
                t(lang, "native.diag_hid_need")
            };
            let appkit_txt = if st.appkit_active {
                running_keys(st.appkit_key_events as u64)
            } else {
                t(lang, "native.diag_appkit_need")
            };
            let secure_txt = if st.secure_input_enabled {
                match detect_secure_input_owner() {
                    Some(owner) => tf(lang, "native.diag_secure_by", &[("owner", owner.to_string())]),
                    None => t(lang, "native.diag_secure_locked"),
                }
            } else {
                t(lang, "native.diag_secure_unlocked")
            };
            let tip = if !st.accessibility || !st.input_monitoring {
                tf(lang, "native.diag_tip_stale", &[("reset", t(lang, "tray.mac_reset_perms"))])
            } else if st.secure_input_enabled {
                t(lang, "native.diag_tip_secure")
            } else if st.key_events_received == 0 {
                tf(lang, "native.diag_tip_no_keys", &[("quit", t(lang, "tray.quit"))])
            } else {
                t(lang, "native.diag_tip_ok")
            };

            let msg = tf(
                lang,
                "native.diag_body",
                &[
                    ("ax", ax_txt),
                    ("listen", listen_txt),
                    ("tap", tap_txt),
                    ("hid", hid_txt),
                    ("appkit", appkit_txt),
                    ("secure", secure_txt),
                    ("count", st.key_events_received.to_string()),
                    ("tip", tip),
                ],
            );
            let escape = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
            let title = escape(&t(lang, "native.diag_title"));
            let ok = escape(&t(lang, "native.diag_ok"));
            let escaped = msg
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\n");
            let script = format!(
                "display dialog \"{escaped}\" with title \"{title}\" buttons {{\"{ok}\"}} default button \"{ok}\""
            );
            let _ = std::process::Command::new("osascript")
                .args(["-e", &script])
                .spawn();
        });
    }

    pub fn main_display_size() -> (f64, f64) {
        unsafe {
            let bounds = CGDisplayBounds(CGMainDisplayID());
            (bounds.size.width.max(1.0), bounds.size.height.max(1.0))
        }
    }

    pub fn cursor_pos_points() -> Option<(f64, f64)> {
        unsafe {
            let ev = CGEventCreate(std::ptr::null());
            if ev.is_null() {
                return None;
            }
            let pt = CGEventGetLocation(ev);
            CFRelease(ev as *const c_void);
            Some((pt.x, pt.y))
        }
    }

    const MACOS_BUNDLE_ID: &str = crate::config::APP_BUNDLE_ID;

    fn current_macos_app_bundle() -> Option<std::path::PathBuf> {
        let exe = std::env::current_exe().ok()?;
        let mut cur = exe.as_path();
        while let Some(parent) = cur.parent() {
            if parent.extension().and_then(|s| s.to_str()) == Some("app") {
                return Some(parent.to_path_buf());
            }
            cur = parent;
        }
        None
    }

    fn read_current_signing_identity() -> Option<String> {
        let bundle = current_macos_app_bundle()?;
        let out = std::process::Command::new("/usr/bin/codesign")
            .args(["-d", "-r-", bundle.to_str()?])
            .output()
            .ok()?;
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        parse_macos_signing_identity(&combined)
    }

    fn run_tccutil_reset_services(services: &[&str]) {
        if services.is_empty() {
            return;
        }
        for service in services {
            let _ = std::process::Command::new("/usr/bin/tccutil")
                .args(["reset", service, MACOS_BUNDLE_ID])
                .status();
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    fn run_tccutil_reset_all() {
        run_tccutil_reset_services(&["Accessibility", "ListenEvent"]);
    }

    /// Automatically purges stale broken TCC "ghost toggles" once after a signing identity change
    /// (covers ad-hoc rebuilds AND migrating from legacy ad-hoc <= v5.1.2 to fixed certificate >= v5.1.3).
    /// Only resets the specific service(s) that are currently untrusted so working grants are never wiped.
    fn cleanup_stale_tcc_on_signature_change() {
        let curr_sig = read_current_signing_identity();
        let Some(ref sig_str) = curr_sig else {
            return;
        };

        // Keep legacy filename `macos-adhoc-sig.txt` for seamless upgrade detection from <= v5.1.2
        let marker_path = crate::config::app_data_dir().join("macos-adhoc-sig.txt");
        let prev_sig = std::fs::read_to_string(&marker_path).ok();
        let has_existing_settings = crate::config::config_path().is_file();
        let (ax_trusted, listen_trusted) =
            unsafe { (AXIsProcessTrusted(), CGPreflightListenEventAccess()) };

        let to_reset = stale_macos_tcc_services_to_reset(
            Some(sig_str.as_str()),
            prev_sig.as_deref(),
            has_existing_settings,
            ax_trusted,
            listen_trusted,
        );
        if !to_reset.is_empty() {
            run_tccutil_reset_services(&to_reset);
        }

        if prev_sig.as_deref().map(str::trim) != Some(sig_str.as_str()) {
            if let Some(parent) = marker_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(&marker_path, sig_str);
        }
    }

    /// Manual 1-click tray escape hatch: purges stale TCC entries and triggers fresh OS prompts.
    pub fn reset_and_request_macos_permissions() {
        std::thread::spawn(|| {
            run_tccutil_reset_all();
            request_permissions_once();
            open_macos_privacy_pane("accessibility");
            request_reconnect();
        });
    }

    fn initialize_input_permissions() {
        static INITIALIZED: Once = Once::new();
        INITIALIZED.call_once(|| {
            cleanup_stale_tcc_on_signature_change();
            request_permissions_once();
        });
    }

    fn request_permissions_once() {
        unsafe {
            if !AXIsProcessTrusted() {
                let keys = [kAXTrustedCheckOptionPrompt as *const c_void];
                let vals = [kCFBooleanTrue as *const c_void];
                let opts = CFDictionaryCreate(
                    std::ptr::null(),
                    keys.as_ptr(),
                    vals.as_ptr(),
                    1,
                    std::ptr::null(),
                    std::ptr::null(),
                );
                let _ = AXIsProcessTrustedWithOptions(opts);
                if !opts.is_null() {
                    CFRelease(opts as *const c_void);
                }
            }
            if !CGPreflightListenEventAccess() {
                let _ = CGRequestListenEventAccess();
            }
        }
    }

    extern "C" fn tap_callback(
        _proxy: CGEventTapProxy,
        event_type: CGEventType,
        event: CGEventRef,
        _user_info: *mut c_void,
    ) -> CGEventRef {
        if event_type == K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT
            || event_type == K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT
        {
            let tap = TAP_PORT.load(Ordering::Acquire);
            if !tap.is_null() {
                unsafe { CGEventTapEnable(tap, true) };
            }
            return event;
        }

        if let Some(tx) = HOOK_TX.get() {
            unsafe {
                match event_type {
                    K_CG_EVENT_KEY_DOWN => {
                        let kc =
                            CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE) as u16;
                        if let Some(vk) = macos_keycode_to_vk(kc) {
                            TAP_KEY_EVENTS.fetch_add(1, Ordering::Relaxed);
                            let _ = tx.send(RawHookMsg::KeyDown {
                                vk,
                                scan: kc as u32,
                                source: KeySource::Primary,
                            });
                        }
                    }
                    K_CG_EVENT_KEY_UP => {
                        let kc =
                            CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE) as u16;
                        if let Some(vk) = macos_keycode_to_vk(kc) {
                            let _ = tx.send(RawHookMsg::KeyUp {
                                vk,
                                scan: kc as u32,
                                source: KeySource::Primary,
                            });
                        }
                    }
                    K_CG_EVENT_FLAGS_CHANGED => {
                        let kc =
                            CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE) as u16;
                        let flags = CGEventGetFlags(event);
                        let Some(is_down) = modifier_down(kc, flags) else {
                            return event;
                        };
                        if let Some(vk) = macos_keycode_to_vk(kc) {
                            if is_down {
                                TAP_KEY_EVENTS.fetch_add(1, Ordering::Relaxed);
                                let _ = tx.send(RawHookMsg::KeyDown {
                                    vk,
                                    scan: kc as u32,
                                    source: KeySource::Primary,
                                });
                            } else {
                                let _ = tx.send(RawHookMsg::KeyUp {
                                    vk,
                                    scan: kc as u32,
                                    source: KeySource::Primary,
                                });
                            }
                        }
                    }
                    K_CG_EVENT_MOUSE_MOVED
                    | K_CG_EVENT_LEFT_MOUSE_DRAGGED
                    | K_CG_EVENT_RIGHT_MOUSE_DRAGGED => {
                        // kCGMouseEventSubtype (3): 1 = TabletPoint, 2 = TabletProximity
                        let subtype = CGEventGetIntegerValueField(event, 3);
                        if subtype == 1 || subtype == 2 {
                            crate::input_hook::record_pen_input();
                        } else {
                            crate::input_hook::record_regular_mouse_input();
                        }
                        let pt = CGEventGetLocation(event);
                        let _ = tx.send(RawHookMsg::MouseMove {
                            x: pt.x.round() as i32,
                            y: pt.y.round() as i32,
                        });
                    }
                    K_CG_EVENT_LEFT_MOUSE_DOWN => {
                        let subtype = CGEventGetIntegerValueField(event, 3);
                        if subtype == 1 || subtype == 2 {
                            crate::input_hook::record_pen_input();
                        } else {
                            crate::input_hook::record_regular_mouse_input();
                        }
                        let _ = tx.send(RawHookMsg::MouseDown("left"));
                    }
                    K_CG_EVENT_LEFT_MOUSE_UP => {
                        let _ = tx.send(RawHookMsg::MouseUp("left"));
                    }
                    K_CG_EVENT_RIGHT_MOUSE_DOWN => {
                        let _ = tx.send(RawHookMsg::MouseDown("right"));
                    }
                    K_CG_EVENT_RIGHT_MOUSE_UP => {
                        let _ = tx.send(RawHookMsg::MouseUp("right"));
                    }
                    K_CG_EVENT_OTHER_MOUSE_DOWN => {
                        let _ = tx.send(RawHookMsg::MouseDown("middle"));
                    }
                    K_CG_EVENT_OTHER_MOUSE_UP => {
                        let _ = tx.send(RawHookMsg::MouseUp("middle"));
                    }
                    K_CG_EVENT_SCROLL_WHEEL => {
                        let delta = CGEventGetIntegerValueField(
                            event,
                            K_CG_SCROLL_WHEEL_EVENT_DELTA_AXIS_1,
                        ) as i16;
                        let _ = tx.send(RawHookMsg::MouseWheel(delta));
                    }
                    _ => {}
                }
            }
        }
        event
    }

    extern "C" fn hid_device_matched_callback(
        _context: *mut c_void,
        _result: IOReturn,
        _sender: *mut c_void,
        _device: IOHIDDeviceRef,
    ) {
        HID_DEVICE_COUNT.fetch_add(1, Ordering::AcqRel);
    }

    extern "C" fn hid_device_removed_callback(
        _context: *mut c_void,
        _result: IOReturn,
        _sender: *mut c_void,
        _device: IOHIDDeviceRef,
    ) {
        let _ = HID_DEVICE_COUNT.fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
            Some(cur.saturating_sub(1))
        });
    }

    extern "C" fn hid_input_callback(
        _context: *mut c_void,
        _result: IOReturn,
        _sender: *mut c_void,
        value: IOHIDValueRef,
    ) {
        if value.is_null() {
            return;
        }
        unsafe {
            // Apple IOKit requirement: never call IOHIDValueGetIntegerValue on multi-byte NKRO /
            // vendor HID reports (> sizeof(CFIndex)), which external Bluetooth MK keyboards emit!
            let len = IOHIDValueGetLength(value);
            if len <= 0 || len > 8 {
                return;
            }
            let elem = IOHIDValueGetElement(value);
            if elem.is_null() {
                return;
            }
            let page = IOHIDElementGetUsagePage(elem);
            let usage = IOHIDElementGetUsage(elem);
            let mapped = if page == K_HID_PAGE_KEYBOARD_OR_KEYPAD {
                hid_usage_to_vk(usage)
            } else {
                keyboard_action_vk(page, usage)
            };
            let Some(vk) = mapped else {
                return;
            };
            let pressed = IOHIDValueGetIntegerValue(value) != 0;
            if let Some(tx) = HOOK_TX.get() {
                if pressed {
                    HID_KEY_EVENTS.fetch_add(1, Ordering::Relaxed);
                    let _ = tx.send(RawHookMsg::KeyDown {
                        vk,
                        scan: usage,
                        source: KeySource::Hid,
                    });
                } else {
                    let _ = tx.send(RawHookMsg::KeyUp {
                        vk,
                        scan: usage,
                        source: KeySource::Hid,
                    });
                }
            }
        }
    }

    unsafe fn cf_string_from_str(s: &str) -> CFStringRef {
        CFStringCreateWithBytes(
            std::ptr::null(),
            s.as_ptr(),
            s.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
            0,
        )
    }

    unsafe fn make_hid_matching_dict(
        page_key: &str,
        usage_key: &str,
        usage_page: i32,
        usage: i32,
    ) -> CFDictionaryRef {
        let k_page = cf_string_from_str(page_key);
        let k_usage = cf_string_from_str(usage_key);
        let v_page = CFNumberCreate(
            std::ptr::null(),
            K_CF_NUMBER_SINT32_TYPE,
            &usage_page as *const i32 as *const c_void,
        );
        let v_usage = CFNumberCreate(
            std::ptr::null(),
            K_CF_NUMBER_SINT32_TYPE,
            &usage as *const i32 as *const c_void,
        );
        let keys = [k_page as *const c_void, k_usage as *const c_void];
        let vals = [v_page, v_usage];
        let dict = CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            vals.as_ptr(),
            2,
            &kCFTypeDictionaryKeyCallBacks as *const u8 as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const u8 as *const c_void,
        );
        if !k_page.is_null() {
            CFRelease(k_page);
        }
        if !k_usage.is_null() {
            CFRelease(k_usage);
        }
        if !v_page.is_null() {
            CFRelease(v_page);
        }
        if !v_usage.is_null() {
            CFRelease(v_usage);
        }
        dict
    }

    /// Creates a non-exclusive read-only IOHIDManager subscribed to all Keyboard & Keypad
    /// devices — matching BOTH DeviceUsage* and PrimaryUsage* so composite USB/Bluetooth
    /// mechanical keyboards (#63) and Karabiner VirtualHIDKeyboard all attach cleanly.
    unsafe fn start_hid_keyboard_listener(rl: CFRunLoopRef) -> IOHIDManagerRef {
        let mgr = IOHIDManagerCreate(std::ptr::null(), K_IO_HID_OPTIONS_TYPE_NONE);
        if mgr.is_null() {
            return std::ptr::null_mut();
        }
        let d_kb = make_hid_matching_dict(
            "DeviceUsagePage",
            "DeviceUsage",
            K_HID_PAGE_GENERIC_DESKTOP,
            K_HID_USAGE_GD_KEYBOARD,
        );
        let d_kp = make_hid_matching_dict(
            "DeviceUsagePage",
            "DeviceUsage",
            K_HID_PAGE_GENERIC_DESKTOP,
            K_HID_USAGE_GD_KEYPAD,
        );
        let p_kb = make_hid_matching_dict(
            "PrimaryUsagePage",
            "PrimaryUsage",
            K_HID_PAGE_GENERIC_DESKTOP,
            K_HID_USAGE_GD_KEYBOARD,
        );
        let p_kp = make_hid_matching_dict(
            "PrimaryUsagePage",
            "PrimaryUsage",
            K_HID_PAGE_GENERIC_DESKTOP,
            K_HID_USAGE_GD_KEYPAD,
        );
        if !d_kb.is_null() && !d_kp.is_null() && !p_kb.is_null() && !p_kp.is_null() {
            let dicts = [
                d_kb as *const c_void,
                d_kp as *const c_void,
                p_kb as *const c_void,
                p_kp as *const c_void,
            ];
            let arr = CFArrayCreate(
                std::ptr::null(),
                dicts.as_ptr(),
                dicts.len() as isize,
                &kCFTypeArrayCallBacks as *const u8 as *const c_void,
            );
            if !arr.is_null() {
                IOHIDManagerSetDeviceMatchingMultiple(mgr, arr);
                CFRelease(arr);
            }
        }
        for d in [d_kb, d_kp, p_kb, p_kp] {
            if !d.is_null() {
                CFRelease(d);
            }
        }

        HID_DEVICE_COUNT.store(0, Ordering::Release);
        IOHIDManagerRegisterDeviceMatchingCallback(
            mgr,
            Some(hid_device_matched_callback),
            std::ptr::null_mut(),
        );
        IOHIDManagerRegisterDeviceRemovalCallback(
            mgr,
            Some(hid_device_removed_callback),
            std::ptr::null_mut(),
        );
        IOHIDManagerRegisterInputValueCallback(mgr, Some(hid_input_callback), std::ptr::null_mut());
        IOHIDManagerScheduleWithRunLoop(mgr, rl, kCFRunLoopCommonModes);

        let ret = IOHIDManagerOpen(mgr, K_IO_HID_OPTIONS_TYPE_NONE);
        if ret != K_IO_RETURN_SUCCESS {
            IOHIDManagerRegisterDeviceMatchingCallback(mgr, None, std::ptr::null_mut());
            IOHIDManagerRegisterDeviceRemovalCallback(mgr, None, std::ptr::null_mut());
            IOHIDManagerRegisterInputValueCallback(mgr, None, std::ptr::null_mut());
            IOHIDManagerUnscheduleFromRunLoop(mgr, rl, kCFRunLoopCommonModes);
            CFRelease(mgr as *const c_void);
            return std::ptr::null_mut();
        }
        mgr
    }

    fn run_hid_loop() {
        initialize_input_permissions();
        // A single worker owns the HID manager, even if opening a device is slow.
        // Other notifications can request a reconnect without spawning more workers.
        unsafe {
            let rl = CFRunLoopGetCurrent();
            loop {
                HID_RECONNECT_REQUESTED.store(false, Ordering::Release);
                if !CGPreflightListenEventAccess() {
                    thread::sleep(Duration::from_secs(2));
                    continue;
                }

                let mgr = start_hid_keyboard_listener(rl);
                if mgr.is_null() {
                    thread::sleep(Duration::from_secs(2));
                    continue;
                }
                HID_ACTIVE.store(true, Ordering::Release);
                while !HID_RECONNECT_REQUESTED.swap(false, Ordering::AcqRel)
                    && CGPreflightListenEventAccess()
                {
                    if CFRunLoopRunInMode(kCFRunLoopDefaultMode, 2.0, 0)
                        == K_CF_RUN_LOOP_RUN_FINISHED
                    {
                        break;
                    }
                }
                HID_ACTIVE.store(false, Ordering::Release);
                HID_DEVICE_COUNT.store(0, Ordering::Release);
                IOHIDManagerRegisterDeviceMatchingCallback(mgr, None, std::ptr::null_mut());
                IOHIDManagerRegisterDeviceRemovalCallback(mgr, None, std::ptr::null_mut());
                IOHIDManagerRegisterInputValueCallback(mgr, None, std::ptr::null_mut());
                IOHIDManagerUnscheduleFromRunLoop(mgr, rl, kCFRunLoopCommonModes);
                IOHIDManagerClose(mgr, K_IO_HID_OPTIONS_TYPE_NONE);
                CFRelease(mgr);
                thread::sleep(Duration::from_millis(500));
            }
        }
    }

    /// Periodic self-healing watchdog running on the exact same CFRunLoop thread.
    /// Automatically tears down & rebuilds listeners when:
    /// 1. The user grants Input Monitoring or Accessibility after launch (no restart needed!)
    /// 2. A long gap suggests sleep, as a fallback for missed workspace notifications
    /// 3. The CGEventTap gets disabled and cannot be re-enabled in place
    /// 4. The user clicks "重新连接键盘监听" in the menu bar
    extern "C" fn health_timer_callback(_timer: CFRunLoopTimerRef, _info: *mut c_void) {
        unsafe {
            let now_ms = wall_clock_ms();
            let prev_ms = LAST_TICK_WALL_MS.swap(now_ms, Ordering::AcqRel);
            let woke_from_sleep = prev_ms > 0 && now_ms.saturating_sub(prev_ms) > 12_000;
            if woke_from_sleep {
                HID_RECONNECT_REQUESTED.store(true, Ordering::Release);
            }

            let ax_now = AXIsProcessTrusted();
            let listen_now = CGPreflightListenEventAccess();
            let ax_upgraded = !SNAPSHOT_AX.load(Ordering::Acquire) && ax_now;
            let listen_upgraded = !SNAPSHOT_LISTEN.load(Ordering::Acquire) && listen_now;
            let reconnect_requested = RECONNECT_REQUESTED.swap(false, Ordering::AcqRel);

            let tap = TAP_PORT.load(Ordering::Acquire);
            let mut tap_dead = false;
            if !tap.is_null() {
                if !CGEventTapIsEnabled(tap) {
                    CGEventTapEnable(tap, true);
                    if !CGEventTapIsEnabled(tap) {
                        tap_dead = true;
                    }
                }
            } else if ax_now || listen_now {
                tap_dead = true;
            }
            TAP_ACTIVE.store(!tap.is_null() && !tap_dead, Ordering::Release);

            if ax_now && !APPKIT_MONITOR_ACTIVE.load(Ordering::Acquire) {
                ensure_appkit_keyboard_monitor();
            }
            if ax_upgraded || listen_upgraded {
                HID_RECONNECT_REQUESTED.store(true, Ordering::Release);
            }
            if reconnect_requested || ax_upgraded || listen_upgraded || woke_from_sleep || tap_dead {
                CFRunLoopStop(CFRunLoopGetCurrent());
            }
        }
    }

    // kCGEventSourceStateCombinedSessionState = 0; works without Accessibility / Input Monitoring
    // permissions so macOS users can always hold Option or drag the pet reliably.
    const K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE: i32 = 0;
    const K_CG_MOUSE_BUTTON_LEFT: u32 = 0;

    pub fn is_alt_pressed() -> bool {
        let flags = unsafe { CGEventSourceFlagsState(K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE) };
        (flags & FLAG_OPTION) != 0
    }

    pub fn is_left_mouse_down() -> bool {
        unsafe {
            CGEventSourceButtonState(
                K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE,
                K_CG_MOUSE_BUTTON_LEFT,
            )
        }
    }

    fn run_event_tap_loop() {
        let rl = unsafe { CFRunLoopGetCurrent() };
        HOOK_RUN_LOOP.store(rl, Ordering::Release);
        initialize_input_permissions();

        let mouse_mask: CGEventMask = (1u64 << K_CG_EVENT_LEFT_MOUSE_DOWN)
            | (1u64 << K_CG_EVENT_LEFT_MOUSE_UP)
            | (1u64 << K_CG_EVENT_RIGHT_MOUSE_DOWN)
            | (1u64 << K_CG_EVENT_RIGHT_MOUSE_UP)
            | (1u64 << K_CG_EVENT_MOUSE_MOVED)
            | (1u64 << K_CG_EVENT_LEFT_MOUSE_DRAGGED)
            | (1u64 << K_CG_EVENT_RIGHT_MOUSE_DRAGGED)
            | (1u64 << K_CG_EVENT_SCROLL_WHEEL)
            | (1u64 << K_CG_EVENT_OTHER_MOUSE_DOWN)
            | (1u64 << K_CG_EVENT_OTHER_MOUSE_UP);

        let full_mask: CGEventMask = mouse_mask
            | (1u64 << K_CG_EVENT_KEY_DOWN)
            | (1u64 << K_CG_EVENT_KEY_UP)
            | (1u64 << K_CG_EVENT_FLAGS_CHANGED);

        loop {
            unsafe {
                let ax_ok = AXIsProcessTrusted();
                let listen_ok = CGPreflightListenEventAccess();
                if !ax_ok && !listen_ok {
                    TAP_PORT.store(std::ptr::null_mut(), Ordering::Release);
                    TAP_HAS_KEYBOARD.store(false, Ordering::Release);
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }

                SNAPSHOT_AX.store(ax_ok, Ordering::Release);
                SNAPSHOT_LISTEN.store(listen_ok, Ordering::Release);
                LAST_TICK_WALL_MS.store(wall_clock_ms(), Ordering::Release);
                if ax_ok {
                    ensure_appkit_keyboard_monitor();
                }

                // Channel 1 (#63): CGEventTap (mouse + keyboard).
                // On macOS 15/26, a LISTEN_ONLY tap can succeed for mouse events while silently
                // dropping keyboard events when ListenEvent TCC lags behind Accessibility or on
                // external Bluetooth keyboards. When Accessibility is granted, prefer an
                // Accessibility-backed HID-level pass-through tap (our callback only does an O(1)
                // non-blocking channel send), then fall back to Session / ListenOnly / mouse-only.
                let mut tap_has_kb = true;
                let mut tap: CFMachPortRef = std::ptr::null_mut();
                let attempts: &[(u32, u32)] = if ax_ok {
                    &[
                        (K_CG_HID_EVENT_TAP, K_CG_EVENT_TAP_OPTION_DEFAULT),
                        (K_CG_SESSION_EVENT_TAP, K_CG_EVENT_TAP_OPTION_DEFAULT),
                        (K_CG_HID_EVENT_TAP, K_CG_EVENT_TAP_OPTION_LISTEN_ONLY),
                        (K_CG_SESSION_EVENT_TAP, K_CG_EVENT_TAP_OPTION_LISTEN_ONLY),
                    ]
                } else {
                    &[
                        (K_CG_HID_EVENT_TAP, K_CG_EVENT_TAP_OPTION_LISTEN_ONLY),
                        (K_CG_SESSION_EVENT_TAP, K_CG_EVENT_TAP_OPTION_LISTEN_ONLY),
                        (K_CG_SESSION_EVENT_TAP, K_CG_EVENT_TAP_OPTION_DEFAULT),
                    ]
                };
                for &(loc, opt) in attempts {
                    tap = CGEventTapCreate(
                        loc,
                        K_CG_HEAD_INSERT_EVENT_TAP,
                        opt,
                        full_mask,
                        tap_callback,
                        std::ptr::null_mut(),
                    );
                    if !tap.is_null() {
                        break;
                    }
                }
                if tap.is_null() {
                    tap_has_kb = false;
                    tap = CGEventTapCreate(
                        K_CG_SESSION_EVENT_TAP,
                        K_CG_HEAD_INSERT_EVENT_TAP,
                        K_CG_EVENT_TAP_OPTION_LISTEN_ONLY,
                        mouse_mask,
                        tap_callback,
                        std::ptr::null_mut(),
                    );
                }

                let mut tap_src: CFRunLoopSourceRef = std::ptr::null_mut();
                if !tap.is_null() {
                    tap_src = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
                    if !tap_src.is_null() {
                        TAP_PORT.store(tap, Ordering::Release);
                        TAP_HAS_KEYBOARD.store(tap_has_kb, Ordering::Release);
                        CFRunLoopAddSource(rl, tap_src, kCFRunLoopCommonModes);
                        CGEventTapEnable(tap, true);
                        TAP_ACTIVE.store(CGEventTapIsEnabled(tap), Ordering::Release);
                    } else {
                        CFMachPortInvalidate(tap);
                        CFRelease(tap as *const c_void);
                        tap = std::ptr::null_mut();
                        TAP_PORT.store(std::ptr::null_mut(), Ordering::Release);
                        TAP_HAS_KEYBOARD.store(false, Ordering::Release);
                    }
                } else {
                    TAP_PORT.store(std::ptr::null_mut(), Ordering::Release);
                    TAP_HAS_KEYBOARD.store(false, Ordering::Release);
                }

                if tap.is_null() {
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }

                // 2-second watchdog timer on the same RunLoop for zero-restart permission upgrades & sleep recovery
                let timer = CFRunLoopTimerCreate(
                    std::ptr::null(),
                    CFAbsoluteTimeGetCurrent() + 2.0,
                    2.0,
                    0,
                    0,
                    health_timer_callback,
                    std::ptr::null_mut(),
                );
                if !timer.is_null() {
                    CFRunLoopAddTimer(rl, timer, kCFRunLoopCommonModes);
                }

                CFRunLoopRun();

                // Clean teardown before re-initializing
                if !timer.is_null() {
                    CFRunLoopTimerInvalidate(timer);
                    CFRelease(timer as *const c_void);
                }
                if !tap.is_null() {
                    TAP_ACTIVE.store(false, Ordering::Release);
                    TAP_PORT.store(std::ptr::null_mut(), Ordering::Release);
                    TAP_HAS_KEYBOARD.store(false, Ordering::Release);
                    if !tap_src.is_null() {
                        CFRunLoopRemoveSource(rl, tap_src, kCFRunLoopCommonModes);
                        CFRelease(tap_src as *const c_void);
                    }
                    CFMachPortInvalidate(tap);
                    CFRelease(tap as *const c_void);
                }
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    #[cfg(test)]
    mod wake_tests {
        use super::*;
        use std::sync::mpsc;

        extern "C" fn keep_run_loop_open(_: CFRunLoopTimerRef, _: *mut c_void) {}

        #[test]
        fn workspace_resume_reconnects_event_tap_while_hid_open_is_blocked() {
            install_wake_observers();
            let center = NSWorkspace::sharedWorkspace().notificationCenter();
            for name in unsafe {
                [
                    NSWorkspaceDidWakeNotification,
                    NSWorkspaceScreensDidWakeNotification,
                    NSWorkspaceSessionDidBecomeActiveNotification,
                ]
            } {
                unsafe { center.postNotificationName_object(name, None) };
                assert!(RECONNECT_REQUESTED.swap(false, Ordering::AcqRel), "{name}");
                assert!(HID_RECONNECT_REQUESTED.swap(false, Ordering::AcqRel), "{name}");
            }

            let (tap_ready, wait_for_tap) = mpsc::channel();
            let (tap_result, wait_for_result) = mpsc::channel();
            let (hid_opening, wait_for_hid) = mpsc::channel();
            let (unblock_hid, wait_to_unblock) = mpsc::channel();
            let (tap, hid) = spawn_input_workers(
                move || unsafe {
                    let rl = CFRunLoopGetCurrent();
                    let timer = CFRunLoopTimerCreate(
                        std::ptr::null(),
                        CFAbsoluteTimeGetCurrent() + 10.0,
                        0.0,
                        0,
                        0,
                        keep_run_loop_open,
                        std::ptr::null_mut(),
                    );
                    assert!(!timer.is_null());
                    CFRunLoopAddTimer(rl, timer, kCFRunLoopDefaultMode);
                    HOOK_RUN_LOOP.store(rl, Ordering::Release);
                    tap_ready.send(()).unwrap();
                    let result = CFRunLoopRunInMode(kCFRunLoopDefaultMode, 3.0, 0);
                    HOOK_RUN_LOOP.store(std::ptr::null_mut(), Ordering::Release);
                    CFRunLoopTimerInvalidate(timer);
                    CFRelease(timer);
                    tap_result.send(result).unwrap();
                },
                move || {
                    hid_opening.send(()).unwrap();
                    let _ = wait_to_unblock.recv();
                },
            );
            wait_for_hid.recv_timeout(Duration::from_secs(3)).unwrap();
            wait_for_tap.recv_timeout(Duration::from_secs(3)).unwrap();
            unsafe { center.postNotificationName_object(NSWorkspaceDidWakeNotification, None) };
            let result = wait_for_result.recv_timeout(Duration::from_secs(2));
            unblock_hid.send(()).unwrap();
            tap.join().unwrap();
            hid.join().unwrap();
            const K_CF_RUN_LOOP_RUN_STOPPED: i32 = 2;
            assert_eq!(result.unwrap(), K_CF_RUN_LOOP_RUN_STOPPED);
            assert!(HID_RECONNECT_REQUESTED.swap(false, Ordering::AcqRel));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_evdev_maps_letters_digits_modifiers_and_numpad() {
        assert_eq!(linux_evdev_to_vk(1), Some(0x1B)); // Esc
        assert_eq!(linux_evdev_to_vk(2), Some(0x31)); // 1
        assert_eq!(linux_evdev_to_vk(11), Some(0x30)); // 0
        assert_eq!(linux_evdev_to_vk(16), Some(0x51)); // Q
        assert_eq!(linux_evdev_to_vk(30), Some(0x41)); // A
        assert_eq!(linux_evdev_to_vk(44), Some(0x5A)); // Z
        assert_eq!(linux_evdev_to_vk(28), Some(0x0D)); // Enter
        assert_eq!(linux_evdev_to_vk(57), Some(0x20)); // Space
        assert_eq!(linux_evdev_to_vk(96), Some(0x10D)); // Numpad Enter
        assert_eq!(linux_evdev_to_vk(29), Some(0xA2)); // LCtrl
        assert_eq!(linux_evdev_to_vk(56), Some(0xA4)); // LAlt
        assert_eq!(linux_evdev_to_vk(100), Some(0xA5)); // RAlt
        assert_eq!(linux_evdev_to_vk(125), Some(0x5B)); // Super/Meta
        assert_eq!(linux_evdev_to_vk(87), Some(0x7A)); // F11
        assert_eq!(linux_evdev_to_vk(88), Some(0x7B)); // F12
        assert_eq!(linux_evdev_to_vk(0), None);
    }

    #[test]
    fn hid_usage_maps_letters_digits_modifiers_and_numpad() {
        assert_eq!(hid_usage_to_vk(0x04), Some(0x41)); // A
        assert_eq!(hid_usage_to_vk(0x1D), Some(0x5A)); // Z
        assert_eq!(hid_usage_to_vk(0x1E), Some(0x31)); // 1
        assert_eq!(hid_usage_to_vk(0x27), Some(0x30)); // 0
        assert_eq!(hid_usage_to_vk(0x28), Some(0x0D)); // Enter
        assert_eq!(hid_usage_to_vk(0x29), Some(0x1B)); // Esc
        assert_eq!(hid_usage_to_vk(0x2C), Some(0x20)); // Space
        assert_eq!(hid_usage_to_vk(0x58), Some(0x10D)); // Numpad Enter
        assert_eq!(hid_usage_to_vk(0xE0), Some(0xA2)); // LCtrl
        assert_eq!(hid_usage_to_vk(0xE3), Some(0x5B)); // LCommand
        assert_eq!(hid_usage_to_vk(0xE7), Some(0x5C)); // RCommand
        assert_eq!(hid_usage_to_vk(0x00), None);
        assert_eq!(hid_usage_to_vk(0x01), None);
    }

    #[test]
    fn dedup_suppresses_parallel_hid_and_cgtap_events_without_blocking_fast_repress() {
        let mut dedup = KeyDeduplicator::new();
        let t0 = Instant::now();

        // Key pressed: HID arrives first, CGEventTap arrives 2ms later -> only 1 non-repeat KeyDown
        assert_eq!(dedup.on_key_down(0x41, KeySource::Hid, t0), Some(false));
        assert_eq!(
            dedup.on_key_down(0x41, KeySource::Primary, t0 + Duration::from_millis(2)),
            None
        );

        // Held key repeat from the active source still reports repeat=true
        assert_eq!(
            dedup.on_key_down(0x41, KeySource::Hid, t0 + Duration::from_millis(350)),
            Some(true)
        );

        // Key released: HID Up emits once, trailing CGEventTap Up is suppressed
        assert!(dedup.on_key_up(0x41, KeySource::Hid));
        assert!(!dedup.on_key_up(0x41, KeySource::Primary));

        // Micro-tap race: HID Down+Up in 5ms, delayed CGEventTap Down arrives at +10ms -> suppressed
        let t1 = t0 + Duration::from_millis(500);
        assert_eq!(dedup.on_key_down(0x42, KeySource::Hid, t1), Some(false));
        assert!(dedup.on_key_up(0x42, KeySource::Hid));
        assert_eq!(
            dedup.on_key_down(0x42, KeySource::Primary, t1 + Duration::from_millis(10)),
            None
        );

        // Same-source rapid double-tap (even 20ms apart) is NEVER blocked
        let t2 = t1 + Duration::from_millis(200);
        assert_eq!(dedup.on_key_down(0x43, KeySource::Hid, t2), Some(false));
        assert!(dedup.on_key_up(0x43, KeySource::Hid));
        assert_eq!(
            dedup.on_key_down(0x43, KeySource::Hid, t2 + Duration::from_millis(20)),
            Some(false)
        );

        // 3-channel deduplication (#63): Primary + Hid + AppKit all fire for one physical keypress
        let t3 = t2 + Duration::from_millis(200);
        assert_eq!(dedup.on_key_down(0x44, KeySource::AppKit, t3), Some(false));
        assert_eq!(
            dedup.on_key_down(0x44, KeySource::Primary, t3 + Duration::from_millis(2)),
            None
        );
        assert_eq!(
            dedup.on_key_down(0x44, KeySource::Hid, t3 + Duration::from_millis(4)),
            None
        );
        assert!(dedup.on_key_up(0x44, KeySource::AppKit));
        assert!(!dedup.on_key_up(0x44, KeySource::Primary));
        assert!(!dedup.on_key_up(0x44, KeySource::Hid));
    }

    #[test]
    fn parses_macos_secure_input_pid_from_ioreg_output() {
        let sample = r#"
          | "IOConsoleUsers" = ({"kCGSSessionUserNameKey"="alice","kCGSSessionSecureInputPID"=4821,"kCGSSessionOnConsoleKey"=Yes})
        "#;
        assert_eq!(parse_macos_secure_input_pid(sample), Some(4821));
        assert_eq!(parse_macos_secure_input_pid("no secure input here"), None);
        assert_eq!(parse_macos_secure_input_pid("kCGSSessionSecureInputPID = 0"), None);
    }

    #[test]
    fn parses_macos_signing_identities_across_adhoc_self_signed_and_dev_id() {
        let universal_adhoc = "Executable=/Applications/KuroCat.app/Contents/MacOS/KuroCat\n\
            designated => cdhash H\"c5869ec4f5a71deee3cb204dc12605e18d490ce6\" or cdhash H\"263fe7dab4d157a259f8eded6c69135e7c1658ac\"";
        assert_eq!(
            parse_macos_signing_identity(universal_adhoc).as_deref(),
            Some("cdhash:263fe7dab4d157a259f8eded6c69135e7c1658ac|c5869ec4f5a71deee3cb204dc12605e18d490ce6")
        );

        let self_signed = "Executable=/Applications/KuroCat.app/Contents/MacOS/KuroCat\n\
            designated => identifier \"com.kurocat.pet\" and certificate leaf = H\"fca9bb6eaaea21c57d42d91e14540d7f576682a3\"";
        assert_eq!(
            parse_macos_signing_identity(self_signed).as_deref(),
            Some("cert:fca9bb6eaaea21c57d42d91e14540d7f576682a3")
        );

        let dev_id = "Executable=/Applications/KuroCat.app/Contents/MacOS/KuroCat\n\
            designated => identifier \"com.kurocat.pet\" and anchor apple generic and certificate leaf[subject.OU] = \"ABCDE12345\"";
        assert_eq!(
            parse_macos_signing_identity(dev_id).as_deref(),
            Some("dr:identifier \"com.kurocat.pet\" and anchor apple generic and certificate leaf[subject.OU] = \"ABCDE12345\"")
        );

        assert_eq!(parse_macos_signing_identity("code object is not signed at all"), None);
    }

    #[test]
    fn stale_macos_tcc_auto_reset_handles_adhoc_to_cert_and_preserves_working_grants() {
        let adhoc_old = "cdhash:1111111111111111";
        let adhoc_new = "cdhash:2222222222222222";
        let fixed_cert = "cert:fca9bb6eaaea21c57d42d91e14540d7f576682a3";

        // Unknown / unsigned -> NEVER reset
        assert!(stale_macos_tcc_services_to_reset(None, Some(adhoc_old), true, false, false).is_empty());
        // Both permissions already working -> NEVER reset
        assert!(stale_macos_tcc_services_to_reset(Some(fixed_cert), Some(adhoc_old), true, true, true).is_empty());
        // Same cert upgrade (e.g. v5.1.4 -> v5.2.0) -> NEVER reset even if user declined
        assert!(stale_macos_tcc_services_to_reset(Some(fixed_cert), Some(fixed_cert), true, false, false).is_empty());
        // Ad-hoc -> fixed cert migration with both ghost-toggled -> resets BOTH once
        assert_eq!(
            stale_macos_tcc_services_to_reset(Some(fixed_cert), Some(adhoc_old), true, false, false),
            vec!["Accessibility", "ListenEvent"]
        );
        // Partial working grant (e.g. v5.1.3 user already re-granted Accessibility, not ListenEvent)
        // -> resets ONLY ListenEvent and NEVER wipes working Accessibility!
        assert_eq!(
            stale_macos_tcc_services_to_reset(Some(fixed_cert), None, true, true, false),
            vec!["ListenEvent"]
        );
        // Ad-hoc rebuild with only ListenEvent working -> resets ONLY Accessibility
        assert_eq!(
            stale_macos_tcc_services_to_reset(Some(adhoc_new), Some(adhoc_old), true, false, true),
            vec!["Accessibility"]
        );
        // Brand-new fresh install (no settings.json, no marker) -> no stale entries to reset
        assert!(stale_macos_tcc_services_to_reset(Some(fixed_cert), None, false, false, false).is_empty());
    }

    #[test]
    fn resolves_expression_hotkeys_and_guards_modifier_combinations() {
        assert_eq!(resolve_expression_hotkey(0x31), Some("happy"));
        assert_eq!(resolve_expression_hotkey(0x61), Some("happy"));
        assert_eq!(resolve_expression_hotkey(0x32), Some("angry"));
        assert_eq!(resolve_expression_hotkey(0x33), Some("boop"));
        assert_eq!(resolve_expression_hotkey(0x34), Some("chin"));
        assert_eq!(resolve_expression_hotkey(0x35), Some("dizzy"));
        assert_eq!(resolve_expression_hotkey(0x36), Some("sleep"));
        assert_eq!(resolve_expression_hotkey(0x30), Some("wake"));
        assert_eq!(resolve_expression_hotkey(0x41), None);

        let mut pressed = [false; 512];
        assert!(!modifiers_match_expression_hotkey(&pressed, false));
        pressed[0xA4] = true; // Left Alt only
        assert!(!modifiers_match_expression_hotkey(&pressed, true));
        pressed[0xA0] = true; // Left Alt + Left Shift
        assert!(modifiers_match_expression_hotkey(&pressed, true));
        pressed[0xA2] = true; // Ctrl+Alt+Shift should NOT hijack unrelated shortcuts
        assert!(!modifiers_match_expression_hotkey(&pressed, true));
    }

    #[test]
    fn pause_hotkey_matcher_handles_macos_linux_combos_repeats_and_isolation() {
        let mut m = PauseHotkeyMatcher::new();
        // macOS default Alt+Shift+P: Option + Shift + P triggers once until released
        assert!(!m.on_key_down(0xA4, "Alt+Shift+P", true));
        assert!(!m.on_key_down(0xA0, "Alt+Shift+P", true));
        assert!(m.on_key_down(0x50, "Alt+Shift+P", true));
        assert!(!m.on_key_down(0x50, "Alt+Shift+P", true)); // held repeat suppressed
        m.on_key_up(0x50);
        // Cmd+Option+Shift+P must NOT hijack Option+Shift+P
        assert!(!m.on_key_down(0x5B, "Alt+Shift+P", true));
        assert!(!m.on_key_down(0x50, "Alt+Shift+P", true));
        m.on_key_up(0x50);
        m.on_key_up(0x5B);
        m.on_key_up(0xA0);
        m.on_key_up(0xA4);

        // macOS Cmd+Shift+K matches normalized Ctrl+Shift+K
        assert!(!m.on_key_down(0x5B, "Ctrl+Shift+K", true));
        assert!(!m.on_key_down(0xA0, "Ctrl+Shift+K", true));
        assert!(m.on_key_down(0x4B, "Ctrl+Shift+K", true));
        m.on_key_up(0x4B);
        m.on_key_up(0xA0);
        m.on_key_up(0x5B);

        // Linux standalone F9 works bare, rejected when Super is held
        assert!(m.on_key_down(0x78, "F9", false));
        m.on_key_up(0x78);
        assert!(!m.on_key_down(0x5B, "F9", false));
        assert!(!m.on_key_down(0x78, "F9", false));
        m.on_key_up(0x78);
        m.on_key_up(0x5B);

        // Disabled hotkey never triggers
        assert!(!m.on_key_down(0x78, "", false));
    }
}
