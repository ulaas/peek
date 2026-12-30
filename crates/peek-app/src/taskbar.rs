//! Windows: keeps the message of a taskbar that starts ("TaskbarCreated") from winit.
//!
//! winit 0.30 answers it while it holds the window's state, and waits for the taskbar meanwhile.
//! A message from another program that comes in during that wait, such as a window manager's that
//! moves the window, wants the same state, and the window waits for itself for good. Nothing is
//! lost without winit's answer: a taskbar finds the windows that are there by itself, and this
//! app hides none from it. winit's next version lets go of the state first; this module can go
//! then.
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

type Hwnd = *mut core::ffi::c_void;
type SubclassProc = unsafe extern "system" fn(Hwnd, u32, usize, isize, usize, usize) -> isize;

#[link(name = "comctl32")]
unsafe extern "system" {
    fn SetWindowSubclass(hwnd: Hwnd, proc: SubclassProc, id: usize, data: usize) -> i32;
    fn DefSubclassProc(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize;
}
#[link(name = "user32")]
unsafe extern "system" {
    fn DefWindowProcW(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn RegisterWindowMessageW(name: *const u16) -> u32;
}

/// Told apart from any other subclass by this and by the procedure.
const SUBCLASS_ID: usize = 0x5442;

/// The message a taskbar sends every window when it has started (0: Windows gave no number).
fn taskbar_created() -> u32 {
    static MESSAGE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MESSAGE.get_or_init(|| {
        let name: Vec<u16> = "TaskbarCreated\0".encode_utf16().collect();
        // SAFETY: the name is NUL-terminated and outlives the call.
        unsafe { RegisterWindowMessageW(name.as_ptr()) }
    })
}

unsafe extern "system" fn hook(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize, _: usize, _: usize) -> isize {
    if msg != 0 && msg == taskbar_created() {
        // SAFETY: the message as it came, to Windows' own procedure, past winit's.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: the message as it came, to the next procedure in the chain.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// Keeps the message from winit for `window`. Call on the thread that made it.
pub fn keep_from_winit(window: &impl HasWindowHandle) -> bool {
    let Ok(handle) = window.window_handle() else { return false };
    let RawWindowHandle::Win32(win) = handle.as_raw() else { return false };
    // SAFETY: a live window of this thread; `hook` is there for the whole process.
    unsafe { SetWindowSubclass(win.hwnd.get() as Hwnd, hook, SUBCLASS_ID, 0) != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn IsWindow(hwnd: Hwnd) -> i32;
        fn SendMessageW(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn SendMessageTimeoutW(
            hwnd: Hwnd,
            msg: u32,
            wparam: usize,
            lparam: isize,
            flags: u32,
            timeout: u32,
            result: *mut usize,
        ) -> isize;
    }

    /// A real window hears of a new taskbar while another thread sends it messages, as a window
    /// manager does that moves it. One that waits for itself never answers, so it has a thread
    /// of its own. (Without a taskbar there is nothing to wait for, and this says nothing.)
    #[test]
    fn a_taskbar_that_starts_does_not_stop_the_window() {
        use winit::platform::windows::{EventLoopBuilderExtWindows, WindowAttributesExtWindows};
        /// Any message winit looks at the window's state for.
        const WM_SETCURSOR: u32 = 0x0020;

        let (done, answered) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let event_loop = winit::event_loop::EventLoop::builder().with_any_thread(true).build().unwrap();
            let attributes = winit::window::Window::default_attributes().with_visible(false).with_skip_taskbar(true);
            #[allow(deprecated)] // the loop is never run here
            let window = event_loop.create_window(attributes).unwrap();
            assert!(keep_from_winit(&window));
            let RawWindowHandle::Win32(handle) = window.window_handle().unwrap().as_raw() else { unreachable!() };
            let hwnd = handle.hwnd.get();
            std::thread::spawn(move || {
                // SAFETY: plain messages to a window that is checked to be there.
                while unsafe { IsWindow(hwnd as Hwnd) } != 0 {
                    unsafe { SendMessageTimeoutW(hwnd as Hwnd, WM_SETCURSOR, 0, 0, 0, 100, std::ptr::null_mut()) };
                }
            });
            assert_ne!(taskbar_created(), 0);
            for _ in 0..500 {
                // SAFETY: a message without arguments to this thread's own window.
                unsafe { SendMessageW(hwnd as Hwnd, taskbar_created(), 0, 0) };
            }
            done.send(()).unwrap();
        });
        answered.recv_timeout(std::time::Duration::from_secs(10)).expect("the window answers");
    }
}
