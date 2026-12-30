//! The parts of `npapi.h` and `npfunctions.h` this host uses.

#![allow(non_camel_case_types)]

use std::ffi::{c_char, c_void};

pub type NPError = i16;
pub const NPERR_NO_ERROR: NPError = 0;
pub const NPERR_GENERIC_ERROR: NPError = 1;
pub const NP_EMBED: u16 = 1;
pub const NP_NORMAL: u16 = 1;
pub const NPRES_DONE: i16 = 0;
pub const NP_WINDOW_DRAWABLE: i32 = 2;

#[repr(C)]
pub struct NPP_t {
    pub pdata: *mut c_void,
    pub ndata: *mut c_void,
}

#[repr(C)]
pub struct NPStream {
    pub pdata: *mut c_void,
    pub ndata: *mut c_void,
    pub url: *const c_char,
    pub end: u32,
    pub last_modified: u32,
    pub notify_data: *mut c_void,
    pub headers: *const c_char,
}

#[repr(C)]
pub struct NPRect {
    pub top: u16,
    pub left: u16,
    pub bottom: u16,
    pub right: u16,
}

#[repr(C)]
pub struct NPWindow {
    pub window: *mut c_void,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub clip: NPRect,
    pub kind: i32,
}

#[repr(C)]
pub struct NPEvent {
    pub event: u16,
    pub wparam: usize,
    pub lparam: usize,
}

/// Number of function pointers in `NPNetscapeFuncs`.
pub const BROWSER_FUNCTIONS: usize = 58;

/// The browser's function table, kept as raw pointers in header order.
#[repr(C)]
pub struct NPNetscapeFuncs {
    pub size: u16,
    pub version: u16,
    pub functions: [*const c_void; BROWSER_FUNCTIONS],
}

type F<T> = Option<T>;

#[repr(C)]
pub struct NPPluginFuncs {
    pub size: u16,
    pub version: u16,
    pub newp: F<unsafe extern "C" fn(*const c_char, *mut NPP_t, u16, i16, *const *const c_char, *const *const c_char, *mut c_void) -> NPError>,
    pub destroy: F<unsafe extern "C" fn(*mut NPP_t, *mut *mut c_void) -> NPError>,
    pub setwindow: F<unsafe extern "C" fn(*mut NPP_t, *mut NPWindow) -> NPError>,
    pub newstream: F<unsafe extern "C" fn(*mut NPP_t, *const c_char, *mut NPStream, u8, *mut u16) -> NPError>,
    pub destroystream: F<unsafe extern "C" fn(*mut NPP_t, *mut NPStream, i16) -> NPError>,
    pub asfile: *const c_void,
    pub writeready: F<unsafe extern "C" fn(*mut NPP_t, *mut NPStream) -> i32>,
    pub write: F<unsafe extern "C" fn(*mut NPP_t, *mut NPStream, i32, i32, *mut c_void) -> i32>,
    pub print: *const c_void,
    pub event: F<unsafe extern "C" fn(*mut NPP_t, *mut c_void) -> i16>,
    /// urlnotify, javaClass, getvalue, setvalue, focus, redirect and site data.
    pub rest: [*const c_void; 12],
}

impl NPPluginFuncs {
    pub fn empty() -> Self {
        // All fields are integers, raw pointers or `Option<fn>`: zero is valid.
        let mut funcs: Self = unsafe { std::mem::zeroed() };
        funcs.size = size_of::<Self>() as u16;
        funcs
    }
}
