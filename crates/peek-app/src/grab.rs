//! Keyboard grab: while a session has focus, keys the OS would normally
//! handle itself (Windows key, Alt+Tab, Ctrl+Esc, Print Screen) go to the
//! remote computer instead.
//!
//! On Windows this is a low-level keyboard hook (`WH_KEYBOARD_LL`), installed
//! only while needed, on a thread of its own. In [`GrabMode::All`] every key is captured as a real
//! scancode, which gives RDP exact fidelity (left/right modifiers, Caps Lock,
//! Num Lock). In [`GrabMode::System`] only the system shortcuts and
//! chords with the Windows key are captured and ordinary typing keeps flowing through egui, which VNC needs for
//! layout-aware text.
//!
//! The session view also forwards whatever keys still reach egui, in every
//! mode: the hook skips injected input (remote-control tools, on-screen
//! keyboards) and Windows can drop a slow hook without notice, so egui is
//! the fallback that keeps typing working.

use peek_core::KeyCode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrabMode {
    Off,
    System,
    All,
}

/// A captured key: physical key and whether it went down.
pub type GrabbedKey = (KeyCode, bool);

/// Decides which keys the hook takes, by Windows virtual-key code.
#[cfg(any(windows, test))]
struct Filter {
    /// Windows keys held, left and right.
    win: [bool; 2],
    /// Keys whose press was taken: their release must be taken too.
    taken: [bool; 256],
}

#[cfg(any(windows, test))]
impl Filter {
    const VK_TAB: u32 = 0x09;
    const VK_ESCAPE: u32 = 0x1B;
    const VK_SNAPSHOT: u32 = 0x2C;
    const VK_LWIN: u32 = 0x5B;
    const VK_RWIN: u32 = 0x5C;
    const VK_APPS: u32 = 0x5D;
    const VK_F4: u32 = 0x73;

    const fn new() -> Self {
        Self { win: [false; 2], taken: [false; 256] }
    }

    fn take(&mut self, all: bool, vk: u32, down: bool, alt: bool, ctrl: bool) -> bool {
        let Some(taken) = self.taken.get_mut(vk as usize) else { return all };
        if !down {
            if let Self::VK_LWIN | Self::VK_RWIN = vk {
                self.win[(vk - Self::VK_LWIN) as usize] = false;
            }
            return std::mem::take(taken) || all;
        }
        let system = match vk {
            Self::VK_LWIN | Self::VK_RWIN => {
                self.win[(vk - Self::VK_LWIN) as usize] = true;
                true
            }
            Self::VK_APPS | Self::VK_SNAPSHOT => true,
            Self::VK_TAB | Self::VK_F4 => alt,
            Self::VK_ESCAPE => alt || ctrl,
            _ => false,
        };
        // The rest of a Windows-key chord comes along. Left to egui, which never saw the
        // Windows key, the C of Win+C would also be typed as text, and could arrive after
        // the Windows key was already released.
        *taken = all || system || self.win != [false; 2];
        *taken
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::thread::JoinHandle;
    use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Input::{RAWINPUTDEVICE, RIDEV_REMOVE, RegisterRawInputDevices};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetMessageW, KBDLLHOOKSTRUCT, LLKHF_ALTDOWN, LLKHF_EXTENDED, LLKHF_INJECTED, LLKHF_UP, MSG,
        PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_QUIT,
    };

    static MODE: AtomicU8 = AtomicU8::new(0);
    static FILTER: Mutex<Filter> = Mutex::new(Filter::new());
    static SINK: Mutex<Option<(Sender<GrabbedKey>, egui::Context)>> = Mutex::new(None);

    const VK_CONTROL_HELD: u32 = 0x11;

    fn ctrl_down() -> bool {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        // SAFETY: plain query of key state, no pointers involved.
        unsafe { GetAsyncKeyState(VK_CONTROL_HELD as i32) < 0 }
    }

    fn to_keycode(scan: u32, extended: bool) -> Option<KeyCode> {
        let scan = scan as u8;
        // Print Screen arrives as scan 0x37 extended, Right Shift as 0x36 not extended.
        KeyCode::ALL.iter().copied().find(|k| k.scancode() == (scan, extended))
    }

    unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code >= 0 {
            // SAFETY: for WH_KEYBOARD_LL with code >= 0, lparam points to a KBDLLHOOKSTRUCT.
            let k = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
            let mode = MODE.load(Ordering::Relaxed);
            if k.flags & LLKHF_INJECTED == 0
                && mode != 0
                && let Some(key) = to_keycode(k.scanCode, k.flags & LLKHF_EXTENDED != 0)
            {
                let down = k.flags & LLKHF_UP == 0;
                let alt = k.flags & LLKHF_ALTDOWN != 0;
                let take = FILTER.lock().is_ok_and(|mut f| f.take(mode == 2, k.vkCode, down, alt, ctrl_down()));
                if take {
                    if let Ok(g) = SINK.lock()
                        && let Some((tx, ctx)) = g.as_ref()
                    {
                        let _ = tx.send((key, down));
                        ctx.request_repaint();
                    }
                    return 1; // swallow: the local OS never sees it
                }
            }
        }
        // SAFETY: forwarding to the next hook with the arguments we received.
        unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
    }

    /// HID usage page and usage of keyboards.
    const RAW_KEYBOARD: (u16, u16) = (0x01, 0x06);

    /// Stop raw keyboard input to this process. winit asks for it at startup, and while it is
    /// on, Windows does not call the process's own keyboard hook when one of its windows has
    /// focus, which is exactly when the hook is needed. egui does not use it: its keys come
    /// from window messages. Raw mouse input is separate and stays.
    fn stop_raw_keyboard() {
        let device = RAWINPUTDEVICE {
            usUsagePage: RAW_KEYBOARD.0,
            usUsage: RAW_KEYBOARD.1,
            dwFlags: RIDEV_REMOVE,
            hwndTarget: std::ptr::null_mut(),
        };
        // SAFETY: one device, passed with its size; Windows does not keep the pointer.
        if unsafe { RegisterRawInputDevices(&device, 1, size_of::<RAWINPUTDEVICE>() as u32) } == 0 {
            tracing::warn!("raw keyboard input stays on: {}", std::io::Error::last_os_error());
        }
    }

    /// The hook on a thread of its own. Windows calls it through the message loop of the
    /// thread that installed it, and removes it without notice when answers are late: on
    /// the UI thread, a slow frame of a large remote screen was enough for that.
    struct HookThread {
        id: u32,
        thread: JoinHandle<()>,
    }

    impl HookThread {
        fn start() -> Option<Self> {
            stop_raw_keyboard();
            let (tx, rx) = channel();
            let run = move || {
                let mut msg = MSG::default();
                // SAFETY: PeekMessageW creates this thread's message queue, so WM_QUIT can be
                // posted to it from here on; msg outlives every call. The hook procedure is in
                // this module and is removed by the thread that installed it.
                unsafe {
                    PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
                    let hook =
                        SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), GetModuleHandleW(std::ptr::null()), 0);
                    let _ = tx.send((!hook.is_null()).then(|| GetCurrentThreadId()));
                    if hook.is_null() {
                        return;
                    }
                    while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {}
                    UnhookWindowsHookEx(hook);
                }
            };
            let thread = std::thread::Builder::new().name("keyboard-grab".into()).spawn(run).ok()?;
            let id = rx.recv().ok().flatten()?;
            Some(Self { id, thread })
        }

        fn stop(self) {
            // SAFETY: the thread runs until it gets this message, so the id is still its own.
            if unsafe { PostThreadMessageW(self.id, WM_QUIT, 0, 0) } != 0 {
                let _ = self.thread.join();
            }
        }
    }

    pub struct Grab {
        rx: Receiver<GrabbedKey>,
        mode: GrabMode,
        hook: Option<HookThread>,
    }

    impl Grab {
        pub fn new(ctx: &egui::Context) -> Self {
            let (tx, rx) = channel();
            if let Ok(mut g) = SINK.lock() {
                *g = Some((tx, ctx.clone()));
            }
            Self { rx, mode: GrabMode::Off, hook: None }
        }

        pub fn set_mode(&mut self, mode: GrabMode) {
            if mode == self.mode {
                return;
            }
            self.mode = mode;
            if let Ok(mut f) = FILTER.lock() {
                *f = Filter::new();
            }
            MODE.store(
                match mode {
                    GrabMode::Off => 0,
                    GrabMode::System => 1,
                    GrabMode::All => 2,
                },
                Ordering::Relaxed,
            );
            if mode == GrabMode::Off {
                if let Some(h) = self.hook.take() {
                    h.stop();
                }
            } else if self.hook.is_none() {
                self.hook = HookThread::start();
                if self.hook.is_none() {
                    tracing::warn!("keyboard grab unavailable");
                }
            }
        }

        pub fn drain(&self) -> Vec<GrabbedKey> {
            self.rx.try_iter().collect()
        }
    }

    impl Drop for Grab {
        fn drop(&mut self) {
            self.set_mode(GrabMode::Off);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Raw input is registered for the whole process, and starting the hook turns it off:
        /// the tests that touch it take turns.
        static RAW_INPUT: Mutex<()> = Mutex::new(());

        #[test]
        fn hook_thread_starts_and_stops() {
            let _turn = RAW_INPUT.lock().unwrap_or_else(|e| e.into_inner());
            // MODE stays 0, so the hook passes every key on.
            for _ in 0..3 {
                HookThread::start().expect("the hook installs").stop();
            }
        }

        #[test]
        fn raw_keyboard_input_is_turned_off() {
            let _turn = RAW_INPUT.lock().unwrap_or_else(|e| e.into_inner());
            use windows_sys::Win32::UI::Input::GetRegisteredRawInputDevices;
            let size = size_of::<RAWINPUTDEVICE>() as u32;
            let registered = || {
                let mut devices = [RAWINPUTDEVICE::default(); 8];
                let mut len = devices.len() as u32;
                // SAFETY: len is the capacity of the buffer.
                let n = unsafe { GetRegisteredRawInputDevices(devices.as_mut_ptr(), &mut len, size) };
                assert_ne!(n, u32::MAX);
                devices[..n as usize].iter().any(|d| (d.usUsagePage, d.usUsage) == RAW_KEYBOARD)
            };
            // As winit does at startup.
            let on = RAWINPUTDEVICE { usUsagePage: RAW_KEYBOARD.0, usUsage: RAW_KEYBOARD.1, ..Default::default() };
            // SAFETY: one device, passed with its size.
            assert_ne!(unsafe { RegisterRawInputDevices(&on, 1, size) }, 0);
            assert!(registered());
            stop_raw_keyboard();
            assert!(!registered());
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    /// Keyboard grab is Windows-only for now; elsewhere this is inert.
    pub struct Grab;

    impl Grab {
        pub fn new(_: &egui::Context) -> Self {
            Self
        }
        pub fn set_mode(&mut self, _: GrabMode) {}
        pub fn drain(&self) -> Vec<GrabbedKey> {
            Vec::new()
        }
    }
}

pub use imp::Grab;

#[cfg(test)]
mod tests {
    use super::*;

    const C: u32 = 0x43;
    const WIN: u32 = Filter::VK_LWIN;

    #[test]
    fn a_windows_key_chord_is_taken_whole() {
        let mut f = Filter::new();
        let mut key = |vk, down| f.take(false, vk, down, false, false);
        assert!(!key(C, true) && !key(C, false), "plain typing goes through egui");
        assert!(key(WIN, true) && key(C, true) && key(C, false) && key(WIN, false));
        assert!(key(WIN, true) && key(C, true) && key(WIN, false));
        assert!(key(C, false), "released after the Windows key: still ours");
        assert!(!key(C, true), "and typing is back to normal");
    }

    #[test]
    fn a_release_follows_its_press() {
        let mut f = Filter::new();
        assert!(!f.take(false, C, true, false, false));
        assert!(f.take(false, WIN, true, false, false));
        assert!(!f.take(false, C, false, false, false), "egui saw the press and needs the release");
        assert!(f.take(false, WIN, false, false, false));
        assert!(!f.take(false, Filter::VK_TAB, true, false, false));
        assert!(f.take(false, Filter::VK_TAB, true, true, false), "Alt+Tab");
        assert!(f.take(false, Filter::VK_TAB, false, false, false));
        assert!(f.take(true, C, true, false, false) && f.take(true, C, false, false, false), "RDP takes all");
    }
}
