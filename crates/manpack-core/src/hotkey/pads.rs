// SPDX-License-Identifier: MPL-2.0
//! Joysticks, throttles, pedals and gamepads. On Windows through Raw Input, the one interface that has no limit of 32
//! buttons and also reports them while another program has the focus. On Linux straight from the kernel, which lets
//! whoever sits at the PC read controllers, though not keyboards.

/// Hats come after the buttons: ten numbers for each, of which four are in use.
const HATS: u16 = 1000;

pub fn button_name(button: u16) -> String {
    let Some(hat) = button.checked_sub(HATS) else { return format!("button {button}") };
    let side = ["up", "right", "down", "left"].get(usize::from(hat % 10)).unwrap_or(&"?");
    match hat / 10 {
        0 => format!("hat {side}"),
        n => format!("hat {} {side}", n + 1),
    }
}

/// The directions of a hat in one position. Between two directions, both count.
#[cfg_attr(target_os = "macos", allow(dead_code, reason = "macOS has no controllers so far, only the tests use this"))]
fn hat_buttons(hat: u16, position: i64, lowest: i64, highest: i64) -> impl Iterator<Item = u16> {
    let steps = highest - lowest + 1;
    // Anything else means that nobody touches it
    let angle = (steps > 0 && (lowest..=highest).contains(&position)).then(|| (position - lowest) * 360 / steps);
    (0..4u16)
        .filter(move |side| {
            angle.is_some_and(|angle| {
                let distance = (angle - i64::from(*side) * 90).rem_euclid(360);
                distance.min(360 - distance) < 60
            })
        })
        .map(move |side| HATS + hat * 10 + side)
}

#[cfg(target_os = "linux")]
pub use linux::{Pads, device_name};
#[cfg(windows)]
pub use windows::{Pads, device_name};

#[cfg(windows)]
mod windows {
    use super::hat_buttons;
    use crate::shared::lock;
    use std::collections::{BTreeMap, HashMap};
    use std::ptr::{null, null_mut};
    use std::sync::Mutex;
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{
        HIDP_STATUS_SUCCESS, HIDP_VALUE_CAPS, HidD_GetProductString, HidP_GetUsageValue, HidP_GetUsages,
        HidP_GetValueCaps, HidP_Input, HidP_MaxUsageListLength, PHIDP_PREPARSED_DATA,
    };
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::UI::Input::{
        GetRawInputData, GetRawInputDeviceInfoW, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_DEVICE_INFO,
        RID_INPUT, RIDEV_INPUTSINK, RIDI_DEVICEINFO, RIDI_DEVICENAME, RIDI_PREPARSEDDATA, RIM_TYPEHID,
        RegisterRawInputDevices,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, HWND_MESSAGE, MSG, PM_REMOVE, PeekMessageW, WM_INPUT,
    };
    use windows_sys::w;

    /// From the HID usage tables: page and usages
    const GENERIC_DESKTOP: u16 = 1;
    const JOYSTICK: u16 = 4;
    const GAMEPAD: u16 = 5;
    const MULTI_AXIS: u16 = 8;
    const HAT_SWITCH: u16 = 0x39;
    const BUTTONS: u16 = 9;
    /// A device may claim any number
    const MAX_BUTTONS: u32 = 1024;
    const MAX_HATS: usize = 8;
    /// Reports handled in one go, so that a device gone mad cannot keep the thread from everything else
    const MAX_REPORTS: usize = 500;

    /// What the devices call themselves
    static NAMES: Mutex<BTreeMap<u32, String>> = Mutex::new(BTreeMap::new());

    pub fn device_name(device: u32) -> String {
        lock(&NAMES).get(&device).cloned().unwrap_or_else(|| "Controller".into())
    }

    struct Hat {
        collection: u16,
        lowest: i64,
        highest: i64,
    }

    struct Device {
        id: u32,
        /// How to read its reports, as Windows wants it. In 8-byte units, for the alignment.
        layout: Vec<u64>,
        max_buttons: u32,
        hats: Vec<Hat>,
        /// By report ID, since a device may spread its buttons over several kinds of report
        down: HashMap<u8, Vec<u16>>,
    }

    pub struct Pads {
        window: HWND,
        /// None for those we cannot read
        devices: HashMap<usize, Option<Device>>,
        buffer: Vec<u64>,
        /// Somebody pressed something or let it go
        touched: bool,
    }

    impl Drop for Pads {
        fn drop(&mut self) {
            // SAFETY: made by this thread, which also drops it
            unsafe { DestroyWindow(self.window) };
        }
    }

    impl Pads {
        /// Must stay on the thread that calls this.
        pub fn open() -> Option<Self> {
            // Raw Input needs a window to send to. This one can never be seen.
            // SAFETY: a system class, no parameters
            let window = unsafe {
                CreateWindowExW(0, w!("STATIC"), w!(""), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), null_mut(), null())
            };
            if window.is_null() {
                return None;
            }
            let pads = Self { window, devices: HashMap::new(), buffer: Vec::new(), touched: false };
            let wanted = [JOYSTICK, GAMEPAD, MULTI_AXIS].map(|usage| RAWINPUTDEVICE {
                usUsagePage: GENERIC_DESKTOP,
                usUsage: usage,
                dwFlags: RIDEV_INPUTSINK,
                hwndTarget: window,
            });
            // SAFETY: the array's true length and the size of its elements
            let registered = unsafe {
                RegisterRawInputDevices(wanted.as_ptr(), wanted.len() as u32, size_of::<RAWINPUTDEVICE>() as u32)
            };
            (registered != 0).then_some(pads)
        }

        /// Takes in what happened, and tells whether any button changed. `check` also forgets devices that were unplugged,
        /// whose buttons would else stay down.
        pub fn read(&mut self, check: bool) -> bool {
            for _ in 0..MAX_REPORTS {
                // SAFETY: an all-zero MSG is valid; the window belongs to this thread
                let message = unsafe {
                    let mut message: MSG = std::mem::zeroed();
                    if PeekMessageW(&raw mut message, self.window, 0, 0, PM_REMOVE) == 0 {
                        break;
                    }
                    message
                };
                if message.message == WM_INPUT {
                    self.report(message.lParam as HRAWINPUT);
                }
                // SAFETY: also lets Windows free the report
                unsafe { DispatchMessageW(&raw const message) };
            }
            if check {
                self.devices.retain(|handle, _| info(*handle as HANDLE, RIDI_PREPARSEDDATA).is_some());
            }
            std::mem::take(&mut self.touched)
        }

        fn report(&mut self, input: HRAWINPUT) {
            let header = size_of::<RAWINPUTHEADER>() as u32;
            let mut size = 0;
            // SAFETY: with a null buffer it only tells the size
            unsafe { GetRawInputData(input, RID_INPUT, null_mut(), &raw mut size, header) };
            self.buffer.clear();
            self.buffer.resize((size as usize).div_ceil(8), 0);
            // SAFETY: the buffer has at least that size
            let got =
                unsafe { GetRawInputData(input, RID_INPUT, self.buffer.as_mut_ptr().cast(), &raw mut size, header) };
            if got == u32::MAX || (got as usize) < std::mem::offset_of!(RAWINPUT, data) + 8 {
                return;
            }
            let raw = self.buffer.as_mut_ptr().cast::<RAWINPUT>();
            // SAFETY: the buffer is aligned and holds the header and, for this type, sizes and reports. The slice stays
            // inside what was written.
            let (device, length, reports) = unsafe {
                if (*raw).header.dwType != RIM_TYPEHID {
                    return;
                }
                let hid = &raw mut (*raw).data.hid;
                let (length, count) = ((*hid).dwSizeHid as usize, (*hid).dwCount as usize);
                let start = (&raw mut (*hid).bRawData).cast::<u8>();
                let room = got as usize - (start as usize - raw as usize);
                let Some(total) = length.checked_mul(count).filter(|total| length > 0 && *total <= room) else {
                    return;
                };
                ((*raw).header.hDevice, length, std::slice::from_raw_parts_mut(start, total))
            };
            let known = self.devices.entry(device as usize).or_insert_with(|| Device::open(device));
            if let Some(device) = known {
                for report in reports.chunks_exact_mut(length) {
                    self.touched |= device.take(report);
                }
            }
        }

        pub fn is_down(&self, device: u32, button: u16) -> bool {
            let same = self.devices.values().flatten().filter(|d| d.id == device);
            same.flat_map(|d| d.down.values()).any(|down| down.contains(&button))
        }

        pub fn pressed(&self) -> impl Iterator<Item = crate::hotkey::Input> {
            self.devices.values().flatten().flat_map(|d| {
                d.down.values().flatten().map(|button| crate::hotkey::Input::Pad { device: d.id, button: *button })
            })
        }
    }

    /// None if the device is gone.
    fn info(device: HANDLE, what: u32) -> Option<Vec<u64>> {
        let mut size = 0;
        // SAFETY: with a null buffer it only tells the size, in characters for the name and in bytes else
        if unsafe { GetRawInputDeviceInfoW(device, what, null_mut(), &raw mut size) } != 0 || size == 0 {
            return None;
        }
        let bytes = if what == RIDI_DEVICENAME { size as usize * 2 } else { size as usize };
        let mut buffer = vec![0u64; bytes.div_ceil(8)];
        // SAFETY: the buffer has at least that size
        let got = unsafe { GetRawInputDeviceInfoW(device, what, buffer.as_mut_ptr().cast(), &raw mut size) };
        (got != u32::MAX && got > 0).then_some(buffer)
    }

    impl Device {
        fn open(device: HANDLE) -> Option<Self> {
            let mut about = RID_DEVICE_INFO { cbSize: size_of::<RID_DEVICE_INFO>() as u32, ..Default::default() };
            let mut size = about.cbSize;
            // SAFETY: a struct of the size it says
            let got =
                unsafe { GetRawInputDeviceInfoW(device, RIDI_DEVICEINFO, (&raw mut about).cast(), &raw mut size) };
            if got == u32::MAX || about.dwType != RIM_TYPEHID {
                return None;
            }
            // SAFETY: the type says that this is the member in use
            let hid = unsafe { about.Anonymous.hid };
            let id = (hid.dwVendorId & 0xFFFF) << 16 | (hid.dwProductId & 0xFFFF);
            let layout = info(device, RIDI_PREPARSEDDATA)?;
            let data = layout.as_ptr() as PHIDP_PREPARSED_DATA;
            // SAFETY: Windows wrote the layout, and it lives long enough
            let max_buttons = unsafe { HidP_MaxUsageListLength(HidP_Input, BUTTONS, data) }.min(MAX_BUTTONS);
            if let Some(name) = product_name(device) {
                lock(&NAMES).insert(id, name);
            }
            Some(Self { id, max_buttons, hats: hats(data), layout, down: HashMap::new() })
        }

        fn take(&mut self, report: &mut [u8]) -> bool {
            let data = self.layout.as_ptr() as PHIDP_PREPARSED_DATA;
            let (bytes, length) = (report.as_mut_ptr(), report.len() as u32);
            let mut count = self.max_buttons;
            let mut down = vec![0u16; count as usize];
            // SAFETY: the list has room for `count` buttons, the report its true length, and the layout is this device's
            let status = unsafe {
                HidP_GetUsages(HidP_Input, BUTTONS, 0, down.as_mut_ptr(), &raw mut count, data, bytes, length)
            };
            down.truncate(if status == HIDP_STATUS_SUCCESS { count as usize } else { 0 });
            for (n, hat) in self.hats.iter().enumerate() {
                let mut value = 0;
                // SAFETY: as above
                let status = unsafe {
                    let (page, usage) = (GENERIC_DESKTOP, HAT_SWITCH);
                    HidP_GetUsageValue(HidP_Input, page, hat.collection, usage, &raw mut value, data, bytes, length)
                };
                if status == HIDP_STATUS_SUCCESS {
                    down.extend(hat_buttons(n as u16, value.into(), hat.lowest, hat.highest));
                }
            }
            // The first byte is the report ID, or 0 if there is only one kind
            self.down.insert(report[0], down.clone()).is_some_and(|before| before != down)
        }
    }

    fn hats(data: PHIDP_PREPARSED_DATA) -> Vec<Hat> {
        let mut count = 256;
        let mut caps = vec![HIDP_VALUE_CAPS::default(); usize::from(count)];
        // SAFETY: the list has room for `count` entries, and Windows wrote the layout
        if unsafe { HidP_GetValueCaps(HidP_Input, caps.as_mut_ptr(), &raw mut count, data) } != HIDP_STATUS_SUCCESS {
            return Vec::new();
        }
        caps.truncate(count.into());
        let is_hat = |c: &&HIDP_VALUE_CAPS| {
            // SAFETY: in both members of the union, the (first) usage is at the same place
            let usage = unsafe { c.Anonymous.NotRange.Usage };
            c.UsagePage == GENERIC_DESKTOP && usage == HAT_SWITCH
        };
        let hat = |c: &HIDP_VALUE_CAPS| Hat {
            collection: c.LinkCollection,
            lowest: c.LogicalMin.into(),
            highest: c.LogicalMax.into(),
        };
        caps.iter().filter(is_hat).map(hat).take(MAX_HATS).collect()
    }

    fn product_name(device: HANDLE) -> Option<String> {
        let path = info(device, RIDI_DEVICENAME)?;
        let mut name = [0u16; 128];
        // SAFETY: Windows ended the path with a zero. No access is asked for, only the right to ask questions. The size
        // is in bytes, and the last character stays zero.
        let known = unsafe {
            let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
            let file = CreateFileW(path.as_ptr().cast(), 0, share, null(), OPEN_EXISTING, 0, null_mut());
            if file == INVALID_HANDLE_VALUE {
                return None;
            }
            let known = HidD_GetProductString(file, name.as_mut_ptr().cast(), size_of_val(&name) as u32 - 2);
            CloseHandle(file);
            known
        };
        let length = name.iter().position(|c| *c == 0).unwrap_or(0);
        // The device chose this text
        let mut text = String::from_utf16_lossy(&name[..length]);
        manpack_proto::tidy(&mut text, 40);
        let text = text.trim().to_owned();
        (known != 0 && !text.is_empty()).then_some(text)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::hat_buttons;
    use evdev::{AbsoluteAxisCode, Device, KeyCode};
    use std::collections::{BTreeSet, HashMap};
    use std::path::PathBuf;
    use std::sync::{LazyLock, Mutex};

    /// Everything below is on keyboards, everything between the two on mice.
    const FIRST_BUTTON: u16 = 0x120;
    /// The buttons of drawing tablets and the like
    const NO_BUTTON: std::ops::Range<u16> = 0x140..0x2C0;
    const HATS: [(AbsoluteAxisCode, AbsoluteAxisCode); 4] = [
        (AbsoluteAxisCode::ABS_HAT0X, AbsoluteAxisCode::ABS_HAT0Y),
        (AbsoluteAxisCode::ABS_HAT1X, AbsoluteAxisCode::ABS_HAT1Y),
        (AbsoluteAxisCode::ABS_HAT2X, AbsoluteAxisCode::ABS_HAT2Y),
        (AbsoluteAxisCode::ABS_HAT3X, AbsoluteAxisCode::ABS_HAT3Y),
    ];

    /// Of all that were ever connected, so that a key can still be shown after unplugging
    static NAMES: LazyLock<Mutex<HashMap<u32, String>>> = LazyLock::new(Mutex::default);

    pub fn device_name(id: u32) -> String {
        crate::shared::lock(&NAMES).get(&id).cloned().unwrap_or_else(|| "Controller".into())
    }

    struct Pad {
        file: Device,
        id: u32,
        /// In the kernel's order. The first is button 1.
        buttons: Vec<KeyCode>,
        hats: Vec<usize>,
        down: BTreeSet<u16>,
    }

    impl Pad {
        fn new(file: Device) -> Option<Self> {
            let is_button = |k: &KeyCode| k.code() >= FIRST_BUTTON && !NO_BUTTON.contains(&k.code());
            let buttons: Vec<_> = file.supported_keys()?.iter().filter(is_button).collect();
            if buttons.is_empty() {
                return None;
            }
            let axes = file.supported_absolute_axes();
            let hats = (0..HATS.len()).filter(|n| axes.is_some_and(|a| a.contains(HATS[*n].0))).collect();
            let id = u32::from(file.input_id().vendor()) << 16 | u32::from(file.input_id().product());
            let mut name = file.name().unwrap_or_default().to_owned();
            manpack_proto::tidy(&mut name, 40);
            if !name.trim().is_empty() {
                crate::shared::lock(&NAMES).insert(id, name.trim().to_owned());
            }
            Some(Self { file, id, buttons, hats, down: BTreeSet::new() })
        }

        /// What is held now. An error if the device is gone.
        fn look(&self) -> std::io::Result<BTreeSet<u16>> {
            let keys = self.file.get_key_state()?;
            let mut down: BTreeSet<u16> =
                self.buttons.iter().zip(1..).filter(|(k, _)| keys.contains(**k)).map(|(_, n)| n).collect();
            if !self.hats.is_empty() {
                let axes = self.file.get_abs_state()?;
                for hat in &self.hats {
                    let at = |axis: AbsoluteAxisCode| axes.get(usize::from(axis.0)).map_or(0, |a| a.value.signum());
                    // As a position on the clock, like Windows counts it
                    let position = match (at(HATS[*hat].0), at(HATS[*hat].1)) {
                        (0, -1) => 0,
                        (1, -1) => 1,
                        (1, 0) => 2,
                        (1, 1) => 3,
                        (0, 1) => 4,
                        (-1, 1) => 5,
                        (-1, 0) => 6,
                        (-1, -1) => 7,
                        _ => continue,
                    };
                    down.extend(hat_buttons(*hat as u16, position, 0, 7));
                }
            }
            Ok(down)
        }
    }

    /// Every device that could be opened; None if it is no controller
    pub struct Pads(HashMap<PathBuf, Option<Pad>>);

    impl Pads {
        #[expect(clippy::unnecessary_wraps, reason = "it may fail on Windows")]
        pub fn open() -> Option<Self> {
            Some(Self(HashMap::new()))
        }

        /// Takes in what is held, and tells whether any button changed. `check` also looks for new devices.
        pub fn read(&mut self, check: bool) -> bool {
            if check {
                self.find_new();
            }
            let mut touched = false;
            self.0.retain(|_, pad| {
                let Some(pad) = pad else { return true };
                let Ok(down) = pad.look() else { return false };
                touched |= down != pad.down;
                pad.down = down;
                true
            });
            touched
        }

        fn find_new(&mut self) {
            let files = std::fs::read_dir("/dev/input").into_iter().flatten().filter_map(|f| Some(f.ok()?.path()));
            let files: Vec<_> =
                files.filter(|f| f.file_name().is_some_and(|n| n.as_encoded_bytes().starts_with(b"event"))).collect();
            // The next device may get the same number
            self.0.retain(|file, _| files.contains(file));
            for file in files {
                // Those that we may not read, or not yet, are tried again
                if !self.0.contains_key(&file)
                    && let Ok(device) = Device::open(&file)
                {
                    self.0.insert(file, Pad::new(device));
                }
            }
        }

        pub fn is_down(&self, device: u32, button: u16) -> bool {
            self.0.values().flatten().any(|pad| pad.id == device && pad.down.contains(&button))
        }

        pub fn pressed(&self) -> impl Iterator<Item = crate::hotkey::Input> {
            let pads = self.0.values().flatten();
            pads.flat_map(|p| p.down.iter().map(|b| crate::hotkey::Input::Pad { device: p.id, button: *b }))
        }
    }
}

#[cfg(target_os = "macos")]
pub struct Pads;

#[cfg(target_os = "macos")]
#[expect(clippy::unused_self, reason = "elsewhere there are controllers to ask")]
impl Pads {
    pub fn open() -> Option<Self> {
        None
    }

    pub fn read(&mut self, _: bool) -> bool {
        false
    }

    pub fn is_down(&self, _: u32, _: u16) -> bool {
        false
    }

    pub fn pressed(&self) -> impl Iterator<Item = crate::hotkey::Input> {
        std::iter::empty()
    }
}

#[cfg(target_os = "macos")]
pub fn device_name(_: u32) -> String {
    "Controller".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hats_have_eight_directions_and_a_middle() {
        let sides = |position| hat_buttons(0, position, 0, 7).map(|b| b - HATS).collect::<Vec<_>>();
        assert_eq!([0, 2, 4, 6].map(sides), [vec![0], vec![1], vec![2], vec![3]]);
        assert_eq!([1, 3, 5, 7].map(sides), [vec![0, 1], vec![1, 2], vec![2, 3], vec![0, 3]]);
        assert!([8, 15, -1].map(sides).iter().all(Vec::is_empty));
        // Those that count from 1, those with four directions, and nonsense
        assert_eq!(hat_buttons(1, 1, 1, 8).collect::<Vec<_>>(), [HATS + 10]);
        assert_eq!(hat_buttons(0, 3, 0, 3).collect::<Vec<_>>(), [HATS + 3]);
        assert_eq!(hat_buttons(0, 0, 0, -1).count(), 0);
        assert_eq!((button_name(12), button_name(HATS + 13)), ("button 12".into(), "hat 2 left".into()));
    }

    /// By hand, as root: `cargo test -p manpack-core a_joystick -- --ignored`
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs /dev/uinput"]
    fn a_joystick_that_is_plugged_in_used_and_pulled_out() {
        use evdev::uinput::VirtualDevice;
        use evdev::{AbsInfo, AbsoluteAxisCode as Axis, AbsoluteAxisEvent, AttributeSet, BusType, InputId};
        use evdev::{KeyCode, KeyEvent, UinputAbsSetup};
        let wait = || std::thread::sleep(std::time::Duration::from_millis(300));
        let id = 0x044F_B10A;
        let mut pads = Pads::open().unwrap();
        pads.read(true);
        let buttons: AttributeSet<_> =
            [KeyCode::BTN_TRIGGER, KeyCode::BTN_THUMB, KeyCode::BTN_TRIGGER_HAPPY1].into_iter().collect();
        let hat = |axis| UinputAbsSetup::new(axis, AbsInfo::new(0, -1, 1, 0, 0, 0));
        let mut stick = VirtualDevice::builder()
            .unwrap()
            .name("Test Stick")
            .input_id(InputId::new(BusType::BUS_USB, 0x044F, 0xB10A, 1))
            .with_keys(&buttons)
            .unwrap()
            .with_absolute_axis(&hat(Axis::ABS_HAT0X))
            .unwrap()
            .with_absolute_axis(&hat(Axis::ABS_HAT0Y))
            .unwrap()
            .build()
            .unwrap();
        wait();
        assert!(!pads.read(true));
        assert_eq!(device_name(id), "Test Stick");
        stick
            .emit(&[
                *KeyEvent::new(KeyCode::BTN_TRIGGER_HAPPY1, 1),
                *AbsoluteAxisEvent::new(Axis::ABS_HAT0X, 1),
                *AbsoluteAxisEvent::new(Axis::ABS_HAT0Y, -1),
            ])
            .unwrap();
        wait();
        assert!(pads.read(false));
        assert!(!pads.read(false), "nothing new");
        let down: Vec<_> = (0..2000).filter(|b| pads.is_down(id, *b)).collect();
        assert_eq!(down, [3, HATS, HATS + 1], "the third button, and the hat up and right");
        assert_eq!(pads.pressed().count(), 3);
        drop(stick);
        wait();
        pads.read(true);
        assert_eq!(pads.pressed().count(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn controllers_can_be_read_without_a_window_of_our_own() {
        let mut pads = Pads::open().unwrap();
        pads.read(true);
        assert!(!pads.is_down(0, 1));
    }
}
