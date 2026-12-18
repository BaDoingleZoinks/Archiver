//! Cross-platform wrappers for Win32 sleep prevention, taskbar flashing, and opening files/URLs.

#[cfg(windows)]
pub struct SleepGuard {
    active: bool,
}

#[cfg(windows)]
impl SleepGuard {
    pub fn acquire(prevent_sleep: bool) -> Self {
        if prevent_sleep {
            unsafe {
                use windows_sys::Win32::System::Power::{
                    SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
                };
                SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
            }
            Self { active: true }
        } else {
            Self { active: false }
        }
    }
}

#[cfg(windows)]
impl Drop for SleepGuard {
    fn drop(&mut self) {
        if self.active {
            unsafe {
                use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS};
                SetThreadExecutionState(ES_CONTINUOUS);
            }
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
