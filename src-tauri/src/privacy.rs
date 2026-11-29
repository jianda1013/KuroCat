use crate::config::AppSettings;
use crate::input_hook;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter};

/// Starts a lightweight background watcher that detects when the OS focus is inside a
/// password field (Windows UI Automation `IsPassword` + Win32 `ES_PASSWORD`; macOS native
/// `IsSecureEventInputEnabled` + `AXSecureTextField`; Linux passive AT-SPI2 D-Bus focus
/// events + native polkit/pinentry/gcr auth prompt detection), immediately suppressing
/// keystroke forwarding in `input_hook` and notifying the frontend to close/cover eyes.
pub fn start_password_privacy_watcher(
    app: AppHandle,
    settings: Arc<Mutex<AppSettings>>,
    paused_guard: Arc<AtomicBool>,
) {
    std::thread::spawn(move || {
        #[cfg(target_os = "macos")]
        let mut mac_ax = mac_impl::MacAxGuard::new();

        let mut active = false;
        let mut clear_streak: u8 = 0;

        loop {
            std::thread::sleep(Duration::from_millis(140));

            let guard_enabled = !paused_guard.load(Ordering::Relaxed)
                && settings
                    .lock()
                    .map(|s| s.privacy_password_guard)
                    .unwrap_or(true);

            if !guard_enabled {
                if active {
                    active = false;
                    clear_streak = 0;
                    input_hook::set_password_privacy_active(false);
                    let _ = app.emit("kuro-privacy", false);
                }
                continue;
            }

            #[cfg(target_os = "macos")]
            let is_pwd = mac_impl::is_focused_password_field(&mut mac_ax);

            if is_pwd {
                clear_streak = 0;
                if !active {
                    active = true;
                    input_hook::set_password_privacy_active(true);
                    let _ = app.emit("kuro-privacy", true);
                }
            } else if active {
                // Brief 2-tick (~280ms) debounce before exiting so focus flickers inside a login form don't flash open
                clear_streak = clear_streak.saturating_add(1);
                if clear_streak >= 2 {
                    active = false;
                    clear_streak = 0;
                    input_hook::set_password_privacy_active(false);
                    let _ = app.emit("kuro-privacy", false);
                }
            }
        }
    });
}

/// Strict semantic password-field label matcher shared across Windows (UIA/MSAA) and macOS
/// (AXUIElement) for single-line editable inputs (e.g. financial CefSharp/Electron/web login
/// pages like 同花顺 that mask a custom text field without exposing `IsPassword` / `AXSecureTextField`).
pub(crate) fn looks_like_password_field_label(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 64 {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();

    // Explicit denylist prevents false positives on search bars, browser omniboxes, account/OTP
    // fields, or chat/editor inputs whose surrounding copy mentions passwords.
    const DENY_SUBSTRINGS: &[&str] = &[
        "搜索",
        "查找",
        "地址",
        "网址",
        "用户名",
        "账号",
        "帐号",
        "手机",
        "邮箱",
        "验证码",
        "动态码",
        "短信",
        "图形码",
        "备注",
        "标题",
        "正文",
        "评论",
        "聊天",
        "消息",
        "search",
        "find",
        "address",
        "url",
        "username",
        "user name",
        "account",
        "email",
        "phone",
        "captcha",
        "verify",
        "otp",
        "sms",
        "filter",
        "query",
        "chat",
        "message",
        "comment",
        "editor",
        "console",
        "terminal",
    ];
    if DENY_SUBSTRINGS.iter().any(|bad| lower.contains(bad)) {
        return false;
    }

    if trimmed.contains("密码") || trimmed.contains("口令") {
        return true;
    }

    // Split ASCII identifiers on non-alphanumeric boundaries AND camelCase transitions so
    // `loginPassword`, `trade_pwd`, `user-passcode` match while unrelated words do not.
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() {
            if ch.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            prev_lower = ch.is_ascii_lowercase();
            cur.push(ch.to_ascii_lowercase());
        } else {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }

    for tok in &tokens {
        if matches!(
            tok.as_str(),
            "password" | "passcode" | "passwd" | "passphrase" | "pwd" | "pin"
        ) {
            return true;
        }
    }
    false
}

const MAX_SLOW_BREAKER_PIDS: usize = 64;
const UIA_SLOW_STRIKE_MS: u64 = 22;
const UIA_HARD_STALL_MS: u64 = 55;
const UIA_BREAKER_FIRST_COOLDOWN: Duration = Duration::from_secs(300);
const UIA_BREAKER_REPEAT_COOLDOWN: Duration = Duration::from_secs(900);

#[derive(Clone, Copy)]
struct SlowPidEntry {
    pid: u32,
    strikes: u8,
    trips: u8,
    cooldown_until: Option<std::time::Instant>,
}

/// Universal adaptive latency circuit breaker shared by Windows UIA and macOS AXUIElement:
/// if cross-process accessibility polling against ANY slow/heavy app stalls (`>= 55ms` once or
/// `>= 22ms` twice in a row), trip AX/UIA off for that PID (5 min -> 15 min) while preserving
/// zero-cost OS checks (`ES_PASSWORD` on Windows, `IsSecureEventInputEnabled` on macOS).
pub(crate) struct SlowPidBreaker {
    entries: Vec<SlowPidEntry>,
}

impl SlowPidBreaker {
    pub(crate) fn new() -> Self {
        Self {
            entries: Vec::with_capacity(16),
        }
    }

    pub(crate) fn is_tripped(&self, pid: u32, now: std::time::Instant) -> bool {
        if pid == 0 {
            return false;
        }
        self.entries
            .iter()
            .find(|e| e.pid == pid)
            .and_then(|e| e.cooldown_until)
            .map(|until| now < until)
            .unwrap_or(false)
    }

    pub(crate) fn record_sample(
        &mut self,
        pid: u32,
        elapsed: Duration,
        now: std::time::Instant,
    ) -> bool {
        if pid == 0 {
            return false;
        }
        let ms = elapsed.as_millis() as u64;
        if ms < UIA_SLOW_STRIKE_MS {
            if let Some(entry) = self.entries.iter_mut().find(|e| e.pid == pid) {
                entry.strikes = 0;
            }
            return false;
        }

        if let Some(pos) = self.entries.iter().position(|e| e.pid == pid) {
            let entry = &mut self.entries[pos];
            entry.strikes = entry.strikes.saturating_add(1);
            if ms >= UIA_HARD_STALL_MS || entry.strikes >= 2 {
                entry.strikes = 0;
                entry.trips = entry.trips.saturating_add(1);
                let cd = if entry.trips >= 2 {
                    UIA_BREAKER_REPEAT_COOLDOWN
                } else {
                    UIA_BREAKER_FIRST_COOLDOWN
                };
                entry.cooldown_until = Some(now + cd);
                return true;
            }
            return false;
        }

        if self.entries.len() >= MAX_SLOW_BREAKER_PIDS {
            self.entries.remove(0);
        }
        let immediate_trip = ms >= UIA_HARD_STALL_MS;
        self.entries.push(SlowPidEntry {
            pid,
            strikes: if immediate_trip { 0 } else { 1 },
            trips: if immediate_trip { 1 } else { 0 },
            cooldown_until: if immediate_trip {
                Some(now + UIA_BREAKER_FIRST_COOLDOWN)
            } else {
                None
            },
        });
        immediate_trip
    }
}

#[cfg(target_os = "macos")]
mod mac_impl {
    use super::{looks_like_password_field_label, SlowPidBreaker};
    use objc2::msg_send;
    use objc2::rc::autoreleasepool;
    use objc2::runtime::{AnyClass, AnyObject};
    use std::ffi::c_void;
    use std::time::{Duration, Instant};

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const IDLE_AX_BACKOFF_TTL: Duration = Duration::from_millis(700);
    const AX_MESSAGING_TIMEOUT_SECS: f32 = 0.08;

    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        fn IsSecureEventInputEnabled() -> u8;
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXUIElementCreateSystemWide() -> *mut c_void;
        fn AXUIElementSetMessagingTimeout(element: *mut c_void, timeout_in_seconds: f32) -> i32;
        fn AXUIElementCopyAttributeValue(
            element: *mut c_void,
            attribute: *const c_void,
            value: *mut *mut c_void,
        ) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(cf: *const c_void);
        fn CFStringCreateWithBytes(
            alloc: *const c_void,
            bytes: *const u8,
            num_bytes: isize,
            encoding: u32,
            is_external_rep: u8,
        ) -> *mut c_void;
        fn CFStringGetCString(
            the_string: *const c_void,
            buffer: *mut u8,
            buffer_size: isize,
            encoding: u32,
        ) -> u8;
        fn CFGetTypeID(cf: *const c_void) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFEqual(cf1: *const c_void, cf2: *const c_void) -> u8;
    }

    pub struct MacAxGuard {
        breaker: SlowPidBreaker,
        last_ax: Option<(u32, Instant, bool)>,
    }

    impl MacAxGuard {
        pub fn new() -> Self {
            Self {
                breaker: SlowPidBreaker::new(),
                last_ax: None,
            }
        }
    }

    fn frontmost_pid() -> u32 {
        autoreleasepool(|_| unsafe {
            let Some(cls) = AnyClass::get(c"NSWorkspace") else {
                return 0;
            };
            let ws: *mut AnyObject = msg_send![cls, sharedWorkspace];
            if ws.is_null() {
                return 0;
            }
            let app: *mut AnyObject = msg_send![ws, frontmostApplication];
            if app.is_null() {
                return 0;
            }
            let pid: i32 = msg_send![app, processIdentifier];
            if pid > 0 {
                pid as u32
            } else {
                0
            }
        })
    }

    unsafe fn make_cf_string(s: &str) -> *mut c_void {
        CFStringCreateWithBytes(
            std::ptr::null(),
            s.as_ptr(),
            s.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
            0,
        )
    }

    unsafe fn ax_copy_string_attr(element: *mut c_void, attr_name: &str) -> Option<String> {
        let attr = make_cf_string(attr_name);
        if attr.is_null() {
            return None;
        }
        let mut val: *mut c_void = std::ptr::null_mut();
        let err = AXUIElementCopyAttributeValue(element, attr, &mut val);
        CFRelease(attr);
        if err != 0 || val.is_null() {
            return None;
        }
        let out = if CFGetTypeID(val) == CFStringGetTypeID() {
            let mut buf = [0u8; 512];
            if CFStringGetCString(val, buf.as_mut_ptr(), buf.len() as isize, K_CF_STRING_ENCODING_UTF8) != 0 {
                let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                std::str::from_utf8(&buf[..len]).ok().map(|s| s.to_string())
            } else {
                None
            }
        } else {
            None
        };
        CFRelease(val);
        out
    }

    unsafe fn ax_focused_is_secure_text_field() -> bool {
        if !AXIsProcessTrusted() {
            return false;
        }
        let sys_wide = AXUIElementCreateSystemWide();
        if sys_wide.is_null() {
            return false;
        }
        let _ = AXUIElementSetMessagingTimeout(sys_wide, AX_MESSAGING_TIMEOUT_SECS);
        let attr_focused = make_cf_string("AXFocusedUIElement");
        let attr_subrole = make_cf_string("AXSubrole");
        let secure_subrole = make_cf_string("AXSecureTextField");

        let mut is_secure = false;
        if !attr_focused.is_null() && !attr_subrole.is_null() && !secure_subrole.is_null() {
            let mut focused: *mut c_void = std::ptr::null_mut();
            let err1 = AXUIElementCopyAttributeValue(sys_wide, attr_focused, &mut focused);
            if err1 == 0 && !focused.is_null() {
                let _ = AXUIElementSetMessagingTimeout(focused, AX_MESSAGING_TIMEOUT_SECS);
                let mut subrole: *mut c_void = std::ptr::null_mut();
                let err2 = AXUIElementCopyAttributeValue(focused, attr_subrole, &mut subrole);
                if err2 == 0 && !subrole.is_null() {
                    if CFGetTypeID(subrole) == CFStringGetTypeID()
                        && CFEqual(subrole, secure_subrole) != 0
                    {
                        is_secure = true;
                    }
                    CFRelease(subrole);
                }

                // Fallback for Electron / Chromium / CEF / financial login forms on macOS (#80)
                // that expose an `AXTextField` without `AXSecureTextField` or SecureEventInput.
                if !is_secure {
                    if let Some(role) = ax_copy_string_attr(focused, "AXRole") {
                        if role == "AXTextField" || role == "AXComboBox" {
                            if let Some(role_desc) = ax_copy_string_attr(focused, "AXRoleDescription") {
                                let lower = role_desc.to_ascii_lowercase();
                                if lower.contains("secure")
                                    || role_desc.contains("安全")
                                    || role_desc.contains("密码")
                                    || role_desc.contains("密碼")
                                {
                                    is_secure = true;
                                }
                            }
                            if !is_secure && role == "AXTextField" {
                                for attr in ["AXDescription", "AXPlaceholderValue", "AXTitle"] {
                                    if let Some(label) = ax_copy_string_attr(focused, attr) {
                                        if looks_like_password_field_label(&label) {
                                            is_secure = true;
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                CFRelease(focused);
            }
        }

        if !secure_subrole.is_null() {
            CFRelease(secure_subrole);
        }
        if !attr_subrole.is_null() {
            CFRelease(attr_subrole);
        }
        if !attr_focused.is_null() {
            CFRelease(attr_focused);
        }
        CFRelease(sys_wide);
        is_secure
    }

    pub fn is_focused_password_field(guard: &mut MacAxGuard) -> bool {
        unsafe {
            // Fast, zero-IPC kernel flag always runs every tick (~140ms)
            if IsSecureEventInputEnabled() != 0 {
                return true;
            }
            if !AXIsProcessTrusted() {
                return false;
            }
            let fg_pid = frontmost_pid();
            // Never hammer KuroCat's own WKWebView/menu process with cross-process AX probes
            if fg_pid == std::process::id() {
                return false;
            }
            let now = Instant::now();
            if guard.breaker.is_tripped(fg_pid, now) {
                return false;
            }
            // Back off cross-process AX IPC while the user is only reading/watching video/moving mouse;
            // the moment any keystroke or mouse click occurs, resume immediate 140ms polling.
            if let Some((prev_pid, checked_at, prev_pwd)) = guard.last_ax {
                if !prev_pwd
                    && prev_pid == fg_pid
                    && now.duration_since(checked_at) < IDLE_AX_BACKOFF_TTL
                    && !crate::input_hook::has_recent_key_or_click(1200)
                {
                    return false;
                }
            }

            let probe_start = Instant::now();
            let is_pwd = ax_focused_is_secure_text_field();
            let elapsed = probe_start.elapsed();
            if fg_pid != 0 && !is_pwd {
                guard.breaker.record_sample(fg_pid, elapsed, Instant::now());
            }
            guard.last_ax = Some((fg_pid, Instant::now(), is_pwd));
            is_pwd
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn semantic_password_label_matches_financial_inputs_without_false_positives() {
        // Real password labels (including CefSharp / Electron / 同花顺 financial login screens)
        assert!(super::looks_like_password_field_label("密码"));
        assert!(super::looks_like_password_field_label("请输入登录密码"));
        assert!(super::looks_like_password_field_label("交易密码"));
        assert!(super::looks_like_password_field_label("资金密码"));
        assert!(super::looks_like_password_field_label("Password"));
        assert!(super::looks_like_password_field_label("loginPassword"));
        assert!(super::looks_like_password_field_label("trade_pwd"));
        assert!(super::looks_like_password_field_label("Enter passcode"));
        assert!(super::looks_like_password_field_label("PIN"));

        // Must NEVER false-positive on search bars, omniboxes, accounts, OTP, or normal prose
        assert!(!super::looks_like_password_field_label(""));
        assert!(!super::looks_like_password_field_label("地址和搜索栏"));
        assert!(!super::looks_like_password_field_label("Address and search bar"));
        assert!(!super::looks_like_password_field_label("搜索密码管理器"));
        assert!(!super::looks_like_password_field_label("请输入账号或手机号"));
        assert!(!super::looks_like_password_field_label("请输入验证码"));
        assert!(!super::looks_like_password_field_label("Username"));
        assert!(!super::looks_like_password_field_label("Shipping address"));
        assert!(!super::looks_like_password_field_label("spinner"));
        assert!(!super::looks_like_password_field_label("Search password"));
        assert!(!super::looks_like_password_field_label(
            "这是一段超过六十四个字符的非常长的普通文档内容，哪怕里面提到了密码两个字也绝对不能被误判为密码输入框以免正文编辑闭眼"
        ));
    }

}
