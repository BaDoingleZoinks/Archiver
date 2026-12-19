//! Cross-platform wrappers for Win32 sleep prevention, taskbar flashing, and opening files/URLs.

#[cfg(windows)]
pub struct SleepGuard {
    stop_tx: Option<std::sync::mpsc::Sender<()>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
impl SleepGuard {
    /// Runs `SetThreadExecutionState` on a dedicated OS thread so async task migration across
    /// Tokio worker threads can never leak `ES_SYSTEM_REQUIRED` onto the wrong thread.
    pub fn acquire(prevent_sleep: bool) -> Self {
        if !prevent_sleep {
            return Self {
                stop_tx: None,
                handle: None,
            };
        }
        let (stop_tx, stop_rx) = std::sync::mpsc::channel();
        let handle = std::thread::Builder::new()
            .name("archiver-sleep-guard".into())
            .spawn(move || {
                unsafe {
                    use windows_sys::Win32::System::Power::{
                        SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
                    };
                    SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
                    let _ = stop_rx.recv();
                    SetThreadExecutionState(ES_CONTINUOUS);
                }
            })
            .ok();
        Self {
            stop_tx: Some(stop_tx),
            handle,
        }
    }
}

#[cfg(windows)]
impl Drop for SleepGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(not(windows))]
pub struct SleepGuard;

#[cfg(not(windows))]
impl SleepGuard {
    pub fn acquire(_prevent_sleep: bool) -> Self {
        Self
    }
}

#[cfg(windows)]
pub fn flash_window_hwnd(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            FlashWindowEx, FLASHWINFO, FLASHW_TIMERNOFG, FLASHW_TRAY,
        };
        let info = FLASHWINFO {
            cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
            hwnd: hwnd as *mut core::ffi::c_void,
            dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
            uCount: 0,
            dwTimeout: 0,
        };
        FlashWindowEx(&info);
    }
}

#[cfg(not(windows))]
pub fn flash_window_hwnd(_hwnd: isize) {}

pub fn open_path_or_url(target: &str) -> std::io::Result<()> {
    open::that_detached(target)
}
