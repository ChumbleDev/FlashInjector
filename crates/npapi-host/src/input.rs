//! Turning browser input into the window messages a windowless plugin expects.

use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::Instance;

const WM_MOUSELEAVE: u32 = 0x02A3;
const MK_LEFT: usize = 0x0001;

/// The pointer shape the plugin chose.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cursor {
    Arrow,
    Hand,
    Text,
}

impl Instance<'_> {
    /// Tell the plugin which modifier keys are held; it asks Windows, not us.
    pub fn set_modifiers(&mut self, shift: bool, control: bool, alt: bool) {
        unsafe {
            let mut keys = [0u8; 256];
            if GetKeyboardState(keys.as_mut_ptr()) == 0 {
                return;
            }
            for (key, held) in [(VK_SHIFT, shift), (VK_CONTROL, control), (VK_MENU, alt)] {
                keys[key as usize] = if held { 0x80 } else { 0 };
            }
            SetKeyboardState(keys.as_ptr());
        }
    }

    pub fn focus(&mut self, focused: bool) {
        self.send_event(if focused { WM_SETFOCUS } else { WM_KILLFOCUS }, 0, 0);
    }

    pub fn mouse_move(&mut self, x: i32, y: i32, left_held: bool) {
        crate::pointer::moved(x, y);
        self.send_event(WM_MOUSEMOVE, if left_held { MK_LEFT } else { 0 }, point(x, y));
    }

    /// Left button only: a right click would open a native menu in this
    /// hidden process.
    pub fn mouse_button(&mut self, x: i32, y: i32, down: bool) {
        crate::pointer::moved(x, y);
        if down {
            self.focus(true);
            self.send_event(WM_LBUTTONDOWN, MK_LEFT, point(x, y));
        } else {
            self.send_event(WM_LBUTTONUP, 0, point(x, y));
        }
    }

    pub fn mouse_leave(&mut self) {
        crate::pointer::left();
        self.send_event(WM_MOUSELEAVE, 0, 0);
    }

    /// `delta` is positive when scrolling up, 120 per notch.
    pub fn wheel(&mut self, x: i32, y: i32, delta: i32) {
        let wparam = (delta.clamp(i16::MIN.into(), i16::MAX.into()) as u16 as usize) << 16;
        self.send_event(WM_MOUSEWHEEL, wparam, point(x, y));
    }

    pub fn key(&mut self, virtual_key: u32, down: bool) {
        let scan = unsafe { MapVirtualKeyW(virtual_key, MAPVK_VK_TO_VSC) } as usize;
        let lparam = 1 | (scan << 16);
        if down {
            self.send_event(WM_KEYDOWN, virtual_key as usize, lparam);
        } else {
            self.send_event(WM_KEYUP, virtual_key as usize, lparam | 0xC000_0000);
        }
    }

    /// Text typed, after the keyboard layout has been applied.
    pub fn text(&mut self, text: &str) {
        for unit in text.encode_utf16() {
            self.send_event(WM_CHAR, unit as usize, 1);
        }
    }

    /// The cursor last set on this thread.
    pub fn cursor(&self) -> Cursor {
        unsafe {
            let current = GetCursor();
            if current == LoadCursorW(std::ptr::null_mut(), IDC_HAND) {
                Cursor::Hand
            } else if current == LoadCursorW(std::ptr::null_mut(), IDC_IBEAM) {
                Cursor::Text
            } else {
                Cursor::Arrow
            }
        }
    }
}

/// `MAKELPARAM(x, y)`.
fn point(x: i32, y: i32) -> usize {
    (x as u16 as usize) | ((y as u16 as usize) << 16)
}
