//! Minimal Win32 helpers for single-instance locking, window focusing,
//! error dialogs, and optional parent-console attachment.

use std::fs::{File, OpenOptions};
use std::path::Path;

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::fs::File;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;

    type HWND = *mut c_void;
    type HANDLE = *mut c_void;
    type BOOL = i32;

    const SW_RESTORE: i32 = 9;
    const MB_ICONERROR: u32 = 0x10;
    const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x02;
    const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x01;
    const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    const ATTACH_PARENT_PROCESS: u32 = (-1i32) as u32;
    const INVALID_HANDLE_VALUE: HANDLE = (-1isize) as HANDLE;

    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        h_event: HANDLE,
    }

    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(class_name: *const u16, window_name: *const u16) -> HWND;
        fn IsIconic(hwnd: HWND) -> BOOL;
        fn ShowWindow(hwnd: HWND, cmd_show: i32) -> BOOL;
        fn SetForegroundWindow(hwnd: HWND) -> BOOL;
        fn FlashWindow(hwnd: HWND, invert: BOOL) -> BOOL;
        fn MessageBoxW(hwnd: HWND, text: *const u16, caption: *const u16, kind: u32) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LockFileEx(
            file: HANDLE,
            flags: u32,
            reserved: u32,
            bytes_low: u32,
            bytes_high: u32,
            overlapped: *mut Overlapped,
        ) -> BOOL;
        fn UnlockFileEx(
            file: HANDLE,
            reserved: u32,
            bytes_low: u32,
            bytes_high: u32,
            overlapped: *mut Overlapped,
        ) -> BOOL;
        fn GetStdHandle(std_handle: u32) -> HANDLE;
        fn AttachConsole(process_id: u32) -> BOOL;
    }

    fn to_wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub fn try_lock_exclusive(file: &File) -> bool {
        let mut overlapped = Overlapped {
            internal: 0,
            internal_high: 0,
            offset: 0,
            offset_high: 0,
            h_event: std::ptr::null_mut(),
        };
        let ok = unsafe {
            LockFileEx(
                file.as_raw_handle(),
                LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                1,
                0,
                &mut overlapped,
            )
        };
        ok != 0
    }

    pub fn unlock(file: &File) {
        let mut overlapped = Overlapped {
            internal: 0,
            internal_high: 0,
            offset: 0,
            offset_high: 0,
            h_event: std::ptr::null_mut(),
        };
        unsafe {
            UnlockFileEx(file.as_raw_handle(), 0, 1, 0, &mut overlapped);
        }
    }

    pub fn focus_window(title: &str) -> bool {
        let wide = to_wide(title);
        unsafe {
            let hwnd = FindWindowW(std::ptr::null(), wide.as_ptr());
            if hwnd.is_null() {
                return false;
            }
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            if SetForegroundWindow(hwnd) == 0 {
                FlashWindow(hwnd, 1);
            }
            true
        }
    }

    pub fn show_error_dialog(title: &str, text: &str) {
        let wtitle = to_wide(title);
        let wtext = to_wide(text);
        unsafe {
            MessageBoxW(std::ptr::null_mut(), wtext.as_ptr(), wtitle.as_ptr(), MB_ICONERROR);
        }
    }

    pub fn attach_parent_console_if_needed() {
        unsafe {
            let handle = GetStdHandle(STD_OUTPUT_HANDLE);
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                let _ = AttachConsole(ATTACH_PARENT_PROCESS);
            }
        }
    }
}

pub struct InstanceGuard {
    file: File,
    locked: bool,
}

impl InstanceGuard {
    pub fn acquire(state_dir: &Path) -> std::io::Result<Option<Self>> {
        let lock_path = state_dir.join("window.lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_path)?;
        #[cfg(windows)]
        {
            if imp::try_lock_exclusive(&file) {
                Ok(Some(Self { file, locked: true }))
            } else {
                Ok(None)
            }
        }
        #[cfg(not(windows))]
        {
            Ok(Some(Self { file, locked: false }))
        }
    }
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.locked {
            imp::unlock(&self.file);
        }
        let _ = &self.file;
    }
}

pub fn focus_dashboard(title: &str) -> bool {
    #[cfg(windows)]
    {
        imp::focus_window(title)
    }
    #[cfg(not(windows))]
    {
        let _ = title;
        false
    }
}

pub fn error_message(title: &str, text: &str, gui_dialog: bool) {
    eprintln!("{text}");
    #[cfg(windows)]
    if gui_dialog {
        imp::show_error_dialog(title, text);
    }
    #[cfg(not(windows))]
    let _ = (title, gui_dialog);
}

pub fn attach_parent_console_if_needed() {
    #[cfg(windows)]
    imp::attach_parent_console_if_needed();
}
