//! A windowless plugin asks Windows where the pointer is, and undoes hover
//! effects when it is not over the plugin. Our plugin draws offscreen, so
//! answer those questions with the browser's pointer instead, by rewriting
//! the plugin's import table in memory. The DLL file is not changed.

use std::ffi::{c_void, CStr};
use std::sync::atomic::{AtomicI32, Ordering};

use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::System::Memory::{VirtualProtect, PAGE_READWRITE};

/// Offscreen, meaning the pointer is not over the plugin.
const AWAY: i32 = -32000;
static X: AtomicI32 = AtomicI32::new(AWAY);
static Y: AtomicI32 = AtomicI32::new(AWAY);

pub(crate) fn moved(x: i32, y: i32) {
    X.store(x, Ordering::Relaxed);
    Y.store(y, Ordering::Relaxed);
}

pub(crate) fn left() {
    moved(AWAY, AWAY);
}

/// The hidden window sits at the screen's origin, so screen and plugin
/// coordinates are the same.
unsafe extern "system" fn get_cursor_pos(point: *mut POINT) -> i32 {
    if point.is_null() {
        return 0;
    }
    unsafe { *point = POINT { x: X.load(Ordering::Relaxed), y: Y.load(Ordering::Relaxed) } };
    1
}

unsafe extern "system" fn window_from_point(point: POINT) -> HWND {
    if point.x == AWAY {
        std::ptr::null_mut()
    } else {
        crate::browser::hidden_window() as HWND
    }
}

/// Redirect the loaded module's imports of the two functions above.
///
/// # Safety
/// `module` must be the base address of a loaded PE image.
pub(crate) unsafe fn redirect(module: *mut u8) {
    unsafe {
        let read32 = |offset: usize| module.add(offset).cast::<u32>().read_unaligned() as usize;
        let optional = read32(0x3c) + 24;
        // The import directory is the second data directory.
        let directories = optional + if cfg!(target_pointer_width = "64") { 112 } else { 96 };
        let mut descriptor = read32(directories + 8);
        if descriptor == 0 {
            return;
        }
        loop {
            let (names, name, slots) = (read32(descriptor), read32(descriptor + 12), read32(descriptor + 16));
            if name == 0 {
                break;
            }
            descriptor += 20;
            let library = CStr::from_ptr(module.add(name).cast());
            if !library.to_bytes().eq_ignore_ascii_case(b"user32.dll") || names == 0 {
                continue;
            }
            for i in 0.. {
                let entry = module.add(names).cast::<usize>().add(i).read_unaligned();
                if entry == 0 {
                    break;
                }
                // The top bit marks an import by number, which has no name.
                if entry >> (usize::BITS - 1) != 0 {
                    continue;
                }
                // Skip the two-byte hint before the name.
                let function = CStr::from_ptr(module.add(entry + 2).cast()).to_bytes();
                let replacement = match function {
                    b"GetCursorPos" => get_cursor_pos as *const c_void,
                    b"WindowFromPoint" => window_from_point as *const c_void,
                    _ => continue,
                };
                let slot = module.add(slots).cast::<*const c_void>().add(i);
                let mut old = 0;
                if VirtualProtect(slot.cast(), size_of::<usize>(), PAGE_READWRITE, &mut old) != 0 {
                    slot.write(replacement);
                    VirtualProtect(slot.cast(), size_of::<usize>(), old, &mut old);
                }
            }
        }
    }
}
