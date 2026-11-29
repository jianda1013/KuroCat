//! Lightweight, zero-dependency, anti-cheat-safe native gamepad watcher.
//!
//! - Windows: dual-engine passive reader combining:
//!   1. `xinput1_4.dll` / `xinput9_1_0.dll` / `xinput1_3.dll` (`XInputGetState`) for Xbox &
//!      XInput-mode controllers (and virtual Xbox controllers from Steam Input / DS4Windows).
//!   2. Win32 Raw Input (`RIDEV_INPUTSINK` on an invisible `HWND_MESSAGE` window) + `hid.dll`
//!      (`HidP_*`) for native USB & Bluetooth HID controllers: PlayStation 5 DualSense &
//!      DualSense Edge (USB `0x01`, BT Simple `0x01`, BT Enhanced `0x31`), PlayStation 4
//!      DualShock 4 (USB `0x01`, BT `0x11`), Nintendo Switch Pro (`0x30` / `0x3F`), and
//!      generic DirectInput/HID gamepads.
//!   Both engines are 100% read-only, work globally in the background even during fullscreen
//!   games, and sleep at ~0% CPU when idle.
//! - Linux: non-blocking read of `/dev/input/js0..js3` standard joystick events.
//! - macOS: passive non-exclusive `IOKit` (`IOHIDManager`) element watcher supporting Xbox
//!   Wireless/USB, PlayStation DualSense / DualShock 4, Nintendo Switch Pro, and generic HID
//!   controllers without extra dependencies or Input Monitoring permission.
//! - Automatically activates when any stick/trigger/button moves and yields back to keyboard &
//!   mouse after inactivity once keyboard/mouse input resumes.

use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::AppHandle;

static GAMEPAD_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn is_gamepad_active() -> bool {
    GAMEPAD_ACTIVE.load(Ordering::Relaxed)
}

/// Bit positions in `GamepadSnapshot::buttons`.
pub const BTN_A: u16 = 1 << 0;
pub const BTN_B: u16 = 1 << 1;
pub const BTN_X: u16 = 1 << 2;
pub const BTN_Y: u16 = 1 << 3;
pub const BTN_LB: u16 = 1 << 4;
pub const BTN_RB: u16 = 1 << 5;
pub const BTN_UP: u16 = 1 << 6;
pub const BTN_DOWN: u16 = 1 << 7;
pub const BTN_LEFT: u16 = 1 << 8;
pub const BTN_RIGHT: u16 = 1 << 9;
pub const BTN_START: u16 = 1 << 10;
pub const BTN_BACK: u16 = 1 << 11;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GamepadSnapshot {
    pub active: bool,
    pub lx: f32,
    pub ly: f32,
    pub rx: f32,
    pub ry: f32,
    pub lt: f32,
    pub rt: f32,
    pub buttons: u16,
}

impl Default for GamepadSnapshot {
    fn default() -> Self {
        Self {
            active: false,
            lx: 0.0,
            ly: 0.0,
            rx: 0.0,
            ry: 0.0,
            lt: 0.0,
            rt: 0.0,
            buttons: 0,
        }
    }
}

impl GamepadSnapshot {
    pub fn has_input(&self) -> bool {
        self.buttons != 0
            || self.lx.abs() >= 0.01
            || self.ly.abs() >= 0.01
            || self.rx.abs() >= 0.01
            || self.ry.abs() >= 0.01
            || self.lt >= 0.01
            || self.rt >= 0.01
    }

    fn differs_visibly(&self, other: &Self) -> bool {
        self.active != other.active
            || self.buttons != other.buttons
            || (self.lx - other.lx).abs() >= 0.025
            || (self.ly - other.ly).abs() >= 0.025
            || (self.rx - other.rx).abs() >= 0.025
            || (self.ry - other.ry).abs() >= 0.025
            || (self.lt - other.lt).abs() >= 0.04
            || (self.rt - other.rt).abs() >= 0.04
    }
}

/// Converts a standard 8-way HID hat switch value (`0..=7`: N, NE, E, SE, S, SW, W, NW)
/// into `BTN_UP | BTN_DOWN | BTN_LEFT | BTN_RIGHT` flags. Any other value returns `0`.
pub fn dpad_from_hat(hat: u8) -> u16 {
    match hat {
        0 => BTN_UP,
        1 => BTN_UP | BTN_RIGHT,
        2 => BTN_RIGHT,
        3 => BTN_DOWN | BTN_RIGHT,
        4 => BTN_DOWN,
        5 => BTN_DOWN | BTN_LEFT,
        6 => BTN_LEFT,
        7 => BTN_UP | BTN_LEFT,
        _ => 0,
    }
}

/// Controller hardware classification by USB/Bluetooth VID/PID (macOS IOKit `IOHIDManager`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum HidControllerKind {
    SonyDualSense,
    SonyDualShock4,
    SonyOther,
    NintendoSwitchPro,
    XboxModernBt,
    Generic,
}

pub(crate) fn classify_hid_vid_pid(vid: u32, pid: u32) -> HidControllerKind {
    match (vid, pid) {
        (0x054C, 0x0CE6) | (0x054C, 0x0DF2) => HidControllerKind::SonyDualSense,
        (0x054C, 0x05C4) | (0x054C, 0x09CC) | (0x054C, 0x0BA0) => {
            HidControllerKind::SonyDualShock4
        }
        (0x054C, _) => HidControllerKind::SonyOther,
        (0x057E, 0x2009) => HidControllerKind::NintendoSwitchPro,
        // Modern Xbox Wireless/Bluetooth HID descriptors on macOS expose non-contiguous button
        // usages (1=A,2=B,4=X,5=Y,7=LB,8=RB,11=Back,12=Start), Consumer AC Back (0x224), and
        // Simulation Controls Brake/Accelerator triggers (0x02 / 0xC5 & 0xC4).
        (0x045E, 0x02FD | 0x02E0 | 0x0B05 | 0x0B0A | 0x0B13 | 0x0B20 | 0x0B22) => {
            HidControllerKind::XboxModernBt
        }
        _ => HidControllerKind::Generic,
    }
}

/// Pure, cross-platform HID element state aggregator used by macOS `IOHIDManager` (and unit-tested
/// on every OS). Tracks each element's normalized value across incremental element callbacks.
#[derive(Clone, Debug)]
pub(crate) struct HidElementDeviceState {
    pub kind: HidControllerKind,
    lx: f32,
    ly: f32,
    z: Option<f32>,
    rx_raw: Option<(f32, f32)>, // (stick_norm, trigger_norm)
    ry_raw: Option<(f32, f32)>, // (stick_norm, trigger_norm)
    rz: Option<f32>,
    sim_lt: Option<f32>,
    sim_rt: Option<f32>,
    hat_bits: u16,
    btn_bits: u16,
    l2_digital: bool,
    r2_digital: bool,
}

impl HidElementDeviceState {
    pub fn new(kind: HidControllerKind) -> Self {
        Self {
            kind,
            lx: 0.0,
            ly: 0.0,
            z: None,
            rx_raw: None,
            ry_raw: None,
            rz: None,
            sim_lt: None,
            sim_rt: None,
            hat_bits: 0,
            btn_bits: 0,
            l2_digital: false,
            r2_digital: false,
        }
    }

    fn norm_signed_axis(val: isize, lmin: isize, lmax: isize, invert: bool) -> f32 {
        let span = (lmax - lmin) as f32;
        if span <= 1.0 {
            return 0.0;
        }
        let norm = (((val - lmin) as f32) / span) * 2.0 - 1.0;
        let signed = if invert { -norm } else { norm };
        let mag = signed.abs();
        if mag <= 0.18 {
            return 0.0;
        }
        let scaled = ((mag - 0.18) / 0.82).clamp(0.0, 1.0);
        scaled.copysign(signed)
    }

    fn norm_trigger_axis(val: isize, lmin: isize, lmax: isize) -> f32 {
        let span = (lmax - lmin) as f32;
        if span <= 1.0 {
            return 0.0;
        }
        let norm = (((val - lmin) as f32) / span).clamp(0.0, 1.0);
        if norm <= 0.10 {
            0.0
        } else {
            ((norm - 0.10) / 0.90).clamp(0.0, 1.0)
        }
    }

    /// Applies one HID element update and returns `true` if the element was recognized.
    pub fn apply_element(
        &mut self,
        page: u32,
        usage: u32,
        value: isize,
        logical_min: isize,
        logical_max: isize,
    ) -> bool {
        match page {
            0x01 => match usage {
                0x30 => {
                    self.lx = Self::norm_signed_axis(value, logical_min, logical_max, false);
                    true
                }
                0x31 => {
                    self.ly = Self::norm_signed_axis(value, logical_min, logical_max, true);
                    true
                }
                0x32 => {
                    self.z = Some(Self::norm_signed_axis(value, logical_min, logical_max, false));
                    true
                }
                0x33 => {
                    self.rx_raw = Some((
                        Self::norm_signed_axis(value, logical_min, logical_max, false),
                        Self::norm_trigger_axis(value, logical_min, logical_max),
                    ));
                    true
                }
                0x34 => {
                    self.ry_raw = Some((
                        Self::norm_signed_axis(value, logical_min, logical_max, true),
                        Self::norm_trigger_axis(value, logical_min, logical_max),
                    ));
                    true
                }
                0x35 => {
                    self.rz = Some(Self::norm_signed_axis(value, logical_min, logical_max, true));
                    true
                }
                0x39 => {
                    // Hat switch: supports both 0..=7 and 1..=8 logical ranges
                    if value >= logical_min && value <= logical_max {
                        self.hat_bits = dpad_from_hat((value - logical_min) as u8);
                    } else {
                        self.hat_bits = 0;
                    }
                    true
                }
                _ => false,
            },
            // Simulation Controls page: Brake (0xC5 -> LT) & Accelerator (0xC4 -> RT)
            0x02 => match usage {
                0xC5 => {
                    self.sim_lt = Some(Self::norm_trigger_axis(value, logical_min, logical_max));
                    true
                }
                0xC4 => {
                    self.sim_rt = Some(Self::norm_trigger_axis(value, logical_min, logical_max));
                    true
                }
                _ => false,
            },
            // Button page (1-based HID button usages)
            0x09 => {
                let pressed = value != 0;
                let set_bit = |bits: &mut u16, mask: u16| {
                    if pressed {
                        *bits |= mask;
                    } else {
                        *bits &= !mask;
                    }
                };
                match self.kind {
                    HidControllerKind::SonyDualSense
                    | HidControllerKind::SonyDualShock4
                    | HidControllerKind::SonyOther => match usage {
                        1 => set_bit(&mut self.btn_bits, BTN_X),     // Square
                        2 => set_bit(&mut self.btn_bits, BTN_A),     // Cross
                        3 => set_bit(&mut self.btn_bits, BTN_B),     // Circle
                        4 => set_bit(&mut self.btn_bits, BTN_Y),     // Triangle
                        5 => set_bit(&mut self.btn_bits, BTN_LB),    // L1
                        6 => set_bit(&mut self.btn_bits, BTN_RB),    // R1
                        7 => self.l2_digital = pressed,
                        8 => self.r2_digital = pressed,
                        9 => set_bit(&mut self.btn_bits, BTN_BACK),  // Share / Create
                        10 => set_bit(&mut self.btn_bits, BTN_START), // Options
                        _ => return false,
                    },
                    HidControllerKind::NintendoSwitchPro => match usage {
                        1 => set_bit(&mut self.btn_bits, BTN_A),     // B (bottom)
                        2 => set_bit(&mut self.btn_bits, BTN_B),     // A (right)
                        3 => set_bit(&mut self.btn_bits, BTN_X),     // Y (left)
                        4 => set_bit(&mut self.btn_bits, BTN_Y),     // X (top)
                        5 => set_bit(&mut self.btn_bits, BTN_LB),    // L
                        6 => set_bit(&mut self.btn_bits, BTN_RB),    // R
                        7 => self.l2_digital = pressed,              // ZL
                        8 => self.r2_digital = pressed,              // ZR
                        9 => set_bit(&mut self.btn_bits, BTN_BACK),  // Minus
                        10 => set_bit(&mut self.btn_bits, BTN_START), // Plus
                        _ => return false,
                    },
                    HidControllerKind::XboxModernBt => match usage {
                        1 => set_bit(&mut self.btn_bits, BTN_A),
                        2 => set_bit(&mut self.btn_bits, BTN_B),
                        4 => set_bit(&mut self.btn_bits, BTN_X),
                        5 => set_bit(&mut self.btn_bits, BTN_Y),
                        7 => set_bit(&mut self.btn_bits, BTN_LB),
                        8 => set_bit(&mut self.btn_bits, BTN_RB),
                        11 => set_bit(&mut self.btn_bits, BTN_BACK),
                        12 => set_bit(&mut self.btn_bits, BTN_START),
                        _ => return false,
                    },
                    _ => match usage {
                        1 => set_bit(&mut self.btn_bits, BTN_A),
                        2 => set_bit(&mut self.btn_bits, BTN_B),
                        3 => set_bit(&mut self.btn_bits, BTN_X),
                        4 => set_bit(&mut self.btn_bits, BTN_Y),
                        5 => set_bit(&mut self.btn_bits, BTN_LB),
                        6 => set_bit(&mut self.btn_bits, BTN_RB),
                        7 => self.l2_digital = pressed,
                        8 => self.r2_digital = pressed,
                        9 => set_bit(&mut self.btn_bits, BTN_BACK),
                        10 => set_bit(&mut self.btn_bits, BTN_START),
                        _ => return false,
                    },
                }
                true
            }
            // Consumer page: Xbox Wireless BT View/Back (AC Back = 0x224) & Menu (0x40)
            0x0C => {
                let pressed = value != 0;
                match usage {
                    0x224 => {
                        if pressed {
                            self.btn_bits |= BTN_BACK;
                        } else {
                            self.btn_bits &= !BTN_BACK;
                        }
                        true
                    }
                    0x40 => {
                        if pressed {
                            self.btn_bits |= BTN_START;
                        } else {
                            self.btn_bits &= !BTN_START;
                        }
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    pub fn snapshot(&self) -> GamepadSnapshot {
        let is_sony = matches!(
            self.kind,
            HidControllerKind::SonyDualSense
                | HidControllerKind::SonyDualShock4
                | HidControllerKind::SonyOther
        );
        let (rx, ry, mut lt, mut rt) = if self.sim_lt.is_some() || self.sim_rt.is_some() {
            // Xbox BT / HID controllers with dedicated Simulation Brake/Accelerator triggers:
            // right stick lives on Z/Rz (preferred) or Rx/Ry depending on controller firmware.
            let (rs_x, rs_y) = if self.z.is_some() || self.rz.is_some() {
                (self.z.unwrap_or(0.0), self.rz.unwrap_or(0.0))
            } else {
                (
                    self.rx_raw.map(|v| v.0).unwrap_or(0.0),
                    self.ry_raw.map(|v| v.0).unwrap_or(0.0),
                )
            };
            (rs_x, rs_y, self.sim_lt.unwrap_or(0.0), self.sim_rt.unwrap_or(0.0))
        } else if is_sony || (self.z.is_some() && self.rz.is_some()) {
            // Sony & standard HID gamepads: Z = RS X, Rz = RS Y, Rx = L2, Ry = R2
            (
                self.z.unwrap_or(0.0),
                self.rz.unwrap_or(0.0),
                self.rx_raw.map(|v| v.1).unwrap_or(0.0),
                self.ry_raw.map(|v| v.1).unwrap_or(0.0),
            )
        } else {
            (
                self.rx_raw.map(|v| v.0).unwrap_or(0.0),
                self.ry_raw.map(|v| v.0).unwrap_or(0.0),
                0.0,
                0.0,
            )
        };

        if lt < 0.01 && self.l2_digital {
            lt = 1.0;
        }
        if rt < 0.01 && self.r2_digital {
            rt = 1.0;
        }

        GamepadSnapshot {
            active: false,
            lx: self.lx,
            ly: self.ly,
            rx,
            ry,
            lt,
            rt,
            buttons: self.btn_bits | self.hat_bits,
        }
    }
}

pub fn start_gamepad_watcher(app: AppHandle, paused_guard: Arc<AtomicBool>) {
    #[cfg(target_os = "macos")]
    {
        std::thread::spawn(move || {
            mac_impl::run_loop(app, paused_guard);
        });
    }
}

#[cfg(target_os = "macos")]
mod mac_impl {
    use super::{
        classify_hid_vid_pid, GamepadSnapshot, HidElementDeviceState, GAMEPAD_ACTIVE,
    };
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};
    use tauri::{AppHandle, Emitter};

    type CFAllocatorRef = *const c_void;
    type CFArrayRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFNumberRef = *const c_void;
    type CFRunLoopRef = *mut c_void;
    type CFStringRef = *const c_void;
    type CFTypeRef = *const c_void;
    type IOHIDManagerRef = *mut c_void;
    type IOHIDDeviceRef = *mut c_void;
    type IOHIDValueRef = *mut c_void;
    type IOHIDElementRef = *mut c_void;
    type IOOptionBits = u32;
    type IOReturn = i32;

    type IOHIDValueCallback =
        extern "C" fn(*mut c_void, IOReturn, *mut c_void, IOHIDValueRef);
    type IOHIDDeviceCallback =
        extern "C" fn(*mut c_void, IOReturn, *mut c_void, IOHIDDeviceRef);

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_CF_NUMBER_SINT32_TYPE: isize = 3;
    const K_IO_HID_OPTIONS_TYPE_NONE: IOOptionBits = 0;
    const K_IO_RETURN_SUCCESS: IOReturn = 0;
    const K_HID_PAGE_GENERIC_DESKTOP: i32 = 0x01;
    const K_HID_USAGE_GD_JOYSTICK: i32 = 0x04;
    const K_HID_USAGE_GD_GAMEPAD: i32 = 0x05;
    const K_HID_USAGE_GD_MULTI_AXIS: i32 = 0x08;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFRunLoopCommonModes: CFStringRef;
        static kCFTypeDictionaryKeyCallBacks: u8;
        static kCFTypeDictionaryValueCallBacks: u8;
        static kCFTypeArrayCallBacks: u8;

        fn CFRunLoopGetCurrent() -> CFRunLoopRef;
        fn CFRunLoopRun();
        fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: isize,
            encoding: u32,
            is_external_rep: u8,
        ) -> CFStringRef;
        fn CFNumberCreate(
            allocator: CFAllocatorRef,
            the_type: isize,
            value_ptr: *const c_void,
        ) -> CFNumberRef;
        fn CFNumberGetValue(
            number: CFNumberRef,
            the_type: isize,
            value_ptr: *mut c_void,
        ) -> u8;
        fn CFGetTypeID(cf: CFTypeRef) -> usize;
        fn CFNumberGetTypeID() -> usize;
        fn CFDictionaryCreate(
            allocator: CFAllocatorRef,
            keys: *const *const c_void,
            values: *const *const c_void,
            num_values: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> CFDictionaryRef;
        fn CFArrayCreate(
            allocator: CFAllocatorRef,
            values: *const *const c_void,
            num_values: isize,
            callbacks: *const c_void,
        ) -> CFArrayRef;
        fn CFRelease(cf: CFTypeRef);
    }

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOHIDManagerCreate(allocator: CFAllocatorRef, options: IOOptionBits) -> IOHIDManagerRef;
        fn IOHIDManagerSetDeviceMatchingMultiple(manager: IOHIDManagerRef, multiple: CFArrayRef);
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
        fn IOHIDManagerRegisterInputValueCallback(
            manager: IOHIDManagerRef,
            callback: Option<IOHIDValueCallback>,
            context: *mut c_void,
        );
        fn IOHIDManagerScheduleWithRunLoop(
            manager: IOHIDManagerRef,
            run_loop: CFRunLoopRef,
            run_loop_mode: CFStringRef,
        );
        fn IOHIDManagerOpen(manager: IOHIDManagerRef, options: IOOptionBits) -> IOReturn;
        fn IOHIDDeviceGetProperty(device: IOHIDDeviceRef, key: CFStringRef) -> CFTypeRef;
        fn IOHIDValueGetElement(value: IOHIDValueRef) -> IOHIDElementRef;
        fn IOHIDValueGetLength(value: IOHIDValueRef) -> isize;
        fn IOHIDValueGetIntegerValue(value: IOHIDValueRef) -> isize;
        fn IOHIDElementGetDevice(element: IOHIDElementRef) -> IOHIDDeviceRef;
        fn IOHIDElementGetUsagePage(element: IOHIDElementRef) -> u32;
        fn IOHIDElementGetUsage(element: IOHIDElementRef) -> u32;
        fn IOHIDElementGetLogicalMin(element: IOHIDElementRef) -> isize;
        fn IOHIDElementGetLogicalMax(element: IOHIDElementRef) -> isize;
    }

    #[derive(Default)]
    struct MacHidShared {
        devices: HashMap<usize, HidElementDeviceState>,
        active_device: usize,
        snap: GamepadSnapshot,
        last_input_at: Option<Instant>,
        connected_count: usize,
    }

    struct HidCallbackContext {
        shared: Arc<(Mutex<MacHidShared>, Condvar)>,
        paused: Arc<AtomicBool>,
    }

    unsafe fn cf_string(s: &str) -> CFStringRef {
        CFStringCreateWithBytes(
            std::ptr::null(),
            s.as_ptr(),
            s.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
            0,
        )
    }

    unsafe fn device_u32_prop(device: IOHIDDeviceRef, key_name: &str) -> u32 {
        let key = cf_string(key_name);
        if key.is_null() {
            return 0;
        }
        let val = IOHIDDeviceGetProperty(device, key);
        CFRelease(key);
        if val.is_null() || CFGetTypeID(val) != CFNumberGetTypeID() {
            return 0;
        }
        let mut out: i32 = 0;
        if CFNumberGetValue(
            val,
            K_CF_NUMBER_SINT32_TYPE,
            (&mut out as *mut i32).cast::<c_void>(),
        ) != 0
        {
            out as u32
        } else {
            0
        }
    }

    unsafe fn make_matching_dict(
        page_key: &str,
        usage_key: &str,
        page: i32,
        usage: i32,
    ) -> CFDictionaryRef {
        let k_page = cf_string(page_key);
        let k_usage = cf_string(usage_key);
        let v_page = CFNumberCreate(
            std::ptr::null(),
            K_CF_NUMBER_SINT32_TYPE,
            (&page as *const i32).cast::<c_void>(),
        );
        let v_usage = CFNumberCreate(
            std::ptr::null(),
            K_CF_NUMBER_SINT32_TYPE,
            (&usage as *const i32).cast::<c_void>(),
        );
        let keys = [k_page, k_usage];
        let vals = [v_page, v_usage];
        let dict = CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            vals.as_ptr(),
            2,
            &kCFTypeDictionaryKeyCallBacks as *const u8 as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const u8 as *const c_void,
        );
        for obj in [k_page, k_usage, v_page, v_usage] {
            if !obj.is_null() {
                CFRelease(obj);
            }
        }
        dict
    }

    extern "C" fn on_device_matched(
        context: *mut c_void,
        _result: IOReturn,
        _sender: *mut c_void,
        device: IOHIDDeviceRef,
    ) {
        if context.is_null() || device.is_null() {
            return;
        }
        unsafe {
            let ctx = &*(context as *const HidCallbackContext);
            let vid = device_u32_prop(device, "VendorID");
            let pid = device_u32_prop(device, "ProductID");
            let kind = classify_hid_vid_pid(vid, pid);
            let (lock, cvar) = &*ctx.shared;
            if let Ok(mut guard) = lock.lock() {
                guard
                    .devices
                    .insert(device as usize, HidElementDeviceState::new(kind));
                guard.connected_count = guard.devices.len();
                cvar.notify_one();
            }
        }
    }

    extern "C" fn on_device_removed(
        context: *mut c_void,
        _result: IOReturn,
        _sender: *mut c_void,
        device: IOHIDDeviceRef,
    ) {
        if context.is_null() || device.is_null() {
            return;
        }
        unsafe {
            let ctx = &*(context as *const HidCallbackContext);
            let key = device as usize;
            let (lock, cvar) = &*ctx.shared;
            if let Ok(mut guard) = lock.lock() {
                guard.devices.remove(&key);
                guard.connected_count = guard.devices.len();
                if guard.active_device == key {
                    guard.active_device = 0;
                    guard.snap = GamepadSnapshot::default();
                }
                cvar.notify_one();
            }
        }
    }

    extern "C" fn on_input_value(
        context: *mut c_void,
        _result: IOReturn,
        _sender: *mut c_void,
        value: IOHIDValueRef,
    ) {
        if context.is_null() || value.is_null() {
            return;
        }
        unsafe {
            let ctx = &*(context as *const HidCallbackContext);
            if ctx.paused.load(Ordering::Relaxed) {
                return;
            }
            // Guard against multi-byte vendor/touchpad HID reports (> sizeof(CFIndex))
            let len = IOHIDValueGetLength(value);
            if len <= 0 || len > 8 {
                return;
            }
            let elem = IOHIDValueGetElement(value);
            if elem.is_null() {
                return;
            }
            let device = IOHIDElementGetDevice(elem);
            if device.is_null() {
                return;
            }
            let page = IOHIDElementGetUsagePage(elem);
            let usage = IOHIDElementGetUsage(elem);
            if !matches!(page, 0x01 | 0x02 | 0x09 | 0x0C) {
                return;
            }
            let raw_val = IOHIDValueGetIntegerValue(value);
            let lmin = IOHIDElementGetLogicalMin(elem);
            let lmax = IOHIDElementGetLogicalMax(elem);

            let key = device as usize;
            let (lock, cvar) = &*ctx.shared;
            if let Ok(mut guard) = lock.lock() {
                let state = guard.devices.entry(key).or_insert_with(|| {
                    let vid = device_u32_prop(device, "VendorID");
                    let pid = device_u32_prop(device, "ProductID");
                    HidElementDeviceState::new(classify_hid_vid_pid(vid, pid))
                });
                if !state.apply_element(page, usage, raw_val, lmin, lmax) {
                    return;
                }
                let snap = state.snapshot();
                let had_input = snap.has_input();
                if had_input || guard.active_device == 0 || guard.active_device == key {
                    let changed = snap.differs_visibly(&guard.snap) || guard.active_device != key;
                    guard.active_device = key;
                    guard.snap = snap;
                    if had_input {
                        guard.last_input_at = Some(Instant::now());
                    }
                    if changed {
                        cvar.notify_one();
                    }
                }
            }
        }
    }

    fn spawn_hid_runloop_thread(
        shared: Arc<(Mutex<MacHidShared>, Condvar)>,
        paused: Arc<AtomicBool>,
    ) {
        std::thread::spawn(move || unsafe {
            let mgr = IOHIDManagerCreate(std::ptr::null(), K_IO_HID_OPTIONS_TYPE_NONE);
            if mgr.is_null() {
                return;
            }
            let dicts = [
                make_matching_dict(
                    "DeviceUsagePage",
                    "DeviceUsage",
                    K_HID_PAGE_GENERIC_DESKTOP,
                    K_HID_USAGE_GD_GAMEPAD,
                ),
                make_matching_dict(
                    "DeviceUsagePage",
                    "DeviceUsage",
                    K_HID_PAGE_GENERIC_DESKTOP,
                    K_HID_USAGE_GD_JOYSTICK,
                ),
                make_matching_dict(
                    "DeviceUsagePage",
                    "DeviceUsage",
                    K_HID_PAGE_GENERIC_DESKTOP,
                    K_HID_USAGE_GD_MULTI_AXIS,
                ),
                make_matching_dict(
                    "PrimaryUsagePage",
                    "PrimaryUsage",
                    K_HID_PAGE_GENERIC_DESKTOP,
                    K_HID_USAGE_GD_GAMEPAD,
                ),
                make_matching_dict(
                    "PrimaryUsagePage",
                    "PrimaryUsage",
                    K_HID_PAGE_GENERIC_DESKTOP,
                    K_HID_USAGE_GD_JOYSTICK,
                ),
            ];
            let valid: Vec<*const c_void> = dicts.iter().copied().filter(|d| !d.is_null()).collect();
            if !valid.is_empty() {
                let arr = CFArrayCreate(
                    std::ptr::null(),
                    valid.as_ptr(),
                    valid.len() as isize,
                    &kCFTypeArrayCallBacks as *const u8 as *const c_void,
                );
                if !arr.is_null() {
                    IOHIDManagerSetDeviceMatchingMultiple(mgr, arr);
                    CFRelease(arr);
                }
            }
            for d in dicts {
                if !d.is_null() {
                    CFRelease(d);
                }
            }

            let ctx = Box::into_raw(Box::new(HidCallbackContext { shared, paused })) as *mut c_void;
            IOHIDManagerRegisterDeviceMatchingCallback(mgr, Some(on_device_matched), ctx);
            IOHIDManagerRegisterDeviceRemovalCallback(mgr, Some(on_device_removed), ctx);
            IOHIDManagerRegisterInputValueCallback(mgr, Some(on_input_value), ctx);
            let rl = CFRunLoopGetCurrent();
            IOHIDManagerScheduleWithRunLoop(mgr, rl, kCFRunLoopCommonModes);
            if IOHIDManagerOpen(mgr, K_IO_HID_OPTIONS_TYPE_NONE) != K_IO_RETURN_SUCCESS {
                CFRelease(mgr as CFTypeRef);
                let _ = Box::from_raw(ctx as *mut HidCallbackContext);
                return;
            }
            CFRunLoopRun();
        });
    }

    pub fn run_loop(app: AppHandle, paused_guard: Arc<AtomicBool>) {
        let shared = Arc::new((Mutex::new(MacHidShared::default()), Condvar::new()));
        spawn_hid_runloop_thread(Arc::clone(&shared), Arc::clone(&paused_guard));

        let mut last_emitted = GamepadSnapshot::default();
        loop {
            if paused_guard.load(Ordering::Relaxed) {
                if last_emitted.active {
                    last_emitted = GamepadSnapshot::default();
                    GAMEPAD_ACTIVE.store(false, Ordering::Relaxed);
                    let _ = app.emit("kuro-gamepad", last_emitted);
                }
                std::thread::sleep(Duration::from_millis(600));
                continue;
            }

            let (mut snap, last_input_at, connected) = {
                let (lock, _) = &*shared;
                if let Ok(guard) = lock.lock() {
                    (guard.snap, guard.last_input_at, guard.connected_count > 0)
                } else {
                    (GamepadSnapshot::default(), None, false)
                }
            };

            if !connected {
                if last_emitted.active {
                    last_emitted = GamepadSnapshot::default();
                    GAMEPAD_ACTIVE.store(false, Ordering::Relaxed);
                    let _ = app.emit("kuro-gamepad", last_emitted);
                }
                let (lock, cvar) = &*shared;
                if let Ok(guard) = lock.lock() {
                    let _ = cvar.wait_timeout(guard, Duration::from_millis(1500));
                }
                continue;
            }

            let now = Instant::now();
            let kb_mouse_recent = crate::input_hook::has_recent_key_or_click(2200);
            let is_active = if let Some(last) = last_input_at {
                let idle_ms = now.saturating_duration_since(last).as_millis() as u64;
                if snap.has_input() {
                    true
                } else if kb_mouse_recent && idle_ms >= 2200 {
                    false
                } else {
                    idle_ms < 14_000
                }
            } else {
                false
            };

            snap.active = is_active;
            if snap.differs_visibly(&last_emitted) {
                last_emitted = snap;
                GAMEPAD_ACTIVE.store(is_active, Ordering::Relaxed);
                let _ = app.emit("kuro-gamepad", snap);
            }

            let wait_ms = if is_active { 16 } else { 200 };
            let (lock, cvar) = &*shared;
            if let Ok(guard) = lock.lock() {
                let _ = cvar.wait_timeout(guard, Duration::from_millis(wait_ms));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        dpad_from_hat, GamepadSnapshot, BTN_A, BTN_BACK, BTN_DOWN, BTN_LB, BTN_RB, BTN_RIGHT,
        BTN_START, BTN_UP, BTN_X,
    };

    #[test]
    fn decodes_hat_switch_and_reports_input_presence() {
        assert_eq!(dpad_from_hat(0), BTN_UP);
        assert_eq!(dpad_from_hat(3), BTN_DOWN | BTN_RIGHT);
        assert_eq!(dpad_from_hat(8), 0);
        let idle = GamepadSnapshot::default();
        assert!(!idle.has_input());
        let pressed = GamepadSnapshot { buttons: BTN_A, ..GamepadSnapshot::default() };
        assert!(pressed.has_input());
    }

    #[test]
    fn decodes_macos_iokit_hid_elements_for_xbox_sony_switch_and_generic() {
        use super::{classify_hid_vid_pid, HidControllerKind, HidElementDeviceState};

        // Xbox Series X|S Bluetooth (0x045E / 0x0B13): non-contiguous buttons + Sim triggers + Consumer AC Back
        assert_eq!(
            classify_hid_vid_pid(0x045E, 0x0B13),
            HidControllerKind::XboxModernBt
        );
        let mut xbox = HidElementDeviceState::new(HidControllerKind::XboxModernBt);
        assert!(xbox.apply_element(0x01, 0x30, 65535, 0, 65535)); // LX right
        assert!(xbox.apply_element(0x01, 0x31, 0, 0, 65535)); // LY up -> +1
        assert!(xbox.apply_element(0x01, 0x32, 32768, 0, 65535)); // RX center
        assert!(xbox.apply_element(0x01, 0x35, 65535, 0, 65535)); // RY down -> -1
        assert!(xbox.apply_element(0x02, 0xC5, 900, 0, 1023)); // Brake -> LT
        assert!(xbox.apply_element(0x02, 0xC4, 0, 0, 1023)); // Accelerator -> RT
        assert!(xbox.apply_element(0x01, 0x39, 1, 1, 8)); // 1-based hat Up
        assert!(xbox.apply_element(0x09, 1, 1, 0, 1)); // A
        assert!(xbox.apply_element(0x09, 4, 1, 0, 1)); // X
        assert!(xbox.apply_element(0x09, 7, 1, 0, 1)); // LB
        assert!(xbox.apply_element(0x09, 12, 1, 0, 1)); // Start/Menu
        assert!(xbox.apply_element(0x0C, 0x224, 1, 0, 1)); // Consumer AC Back -> Back
        let sx = xbox.snapshot();
        assert!(sx.lx > 0.99);
        assert!(sx.ly > 0.99);
        assert_eq!(sx.rx, 0.0);
        assert!(sx.ry < -0.99);
        assert!(sx.lt > 0.85);
        assert_eq!(sx.rt, 0.0);
        assert_eq!(
            sx.buttons,
            BTN_A | BTN_X | BTN_LB | BTN_START | BTN_BACK | BTN_UP
        );

        // Sony DualSense (0x054C / 0x0CE6): Z/Rz right stick, Rx/Ry analog triggers, Square/Cross buttons
        assert_eq!(
            classify_hid_vid_pid(0x054C, 0x0CE6),
            HidControllerKind::SonyDualSense
        );
        let mut ps5 = HidElementDeviceState::new(HidControllerKind::SonyDualSense);
        assert!(ps5.apply_element(0x01, 0x32, 0, 0, 255)); // RX left -> -1
        assert!(ps5.apply_element(0x01, 0x35, 128, 0, 255)); // RY center
        assert!(ps5.apply_element(0x01, 0x33, 200, 0, 255)); // L2 analog
        assert!(ps5.apply_element(0x01, 0x34, 255, 0, 255)); // R2 analog
        assert!(ps5.apply_element(0x09, 2, 1, 0, 1)); // Cross -> A
        assert!(ps5.apply_element(0x09, 6, 1, 0, 1)); // R1 -> RB
        let sp = ps5.snapshot();
        assert!(sp.rx < -0.98);
        assert_eq!(sp.ry, 0.0);
        assert!(sp.lt > 0.70);
        assert!(sp.rt > 0.99);
        assert_eq!(sp.buttons, BTN_A | BTN_RB);

        // Switch Pro (0x057E / 0x2009): digital ZL/ZR + diamond mapping
        let mut pro = HidElementDeviceState::new(classify_hid_vid_pid(0x057E, 0x2009));
        assert!(pro.apply_element(0x09, 3, 1, 0, 1)); // Y (left) -> X
        assert!(pro.apply_element(0x09, 8, 1, 0, 1)); // ZR -> RT
        let sn = pro.snapshot();
        assert_eq!(sn.buttons, BTN_X);
        assert_eq!(sn.rt, 1.0);
    }
}
