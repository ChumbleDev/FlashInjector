//! The `NPN_*` functions the plugin calls back into.

use std::cell::RefCell;
use std::ffi::{c_char, c_void, CStr, CString};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::System::Memory::{LocalAlloc, LMEM_ZEROINIT};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WS_POPUP};

use crate::ffi::*;
use crate::script;
use crate::trace;

const USER_AGENT: &CStr = c"Mozilla/5.0 (Windows NT 10.0; rv:52.0) Gecko/20100101 Firefox/52.0";

struct Timer {
    id: u32,
    npp: *mut NPP_t,
    interval: Duration,
    due: Instant,
    repeat: bool,
    function: unsafe extern "C" fn(*mut NPP_t, u32),
}

thread_local! {
    static TIMERS: RefCell<(u32, Vec<Timer>)> = const { RefCell::new((0, Vec::new())) };
    static HIDDEN_WINDOW: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A file or script the plugin asked for. It is served later, from `pump`, as
/// plugins do not expect the answer while they are still asking.
pub(crate) struct Request {
    pub url: String,
    pub target: Option<String>,
    /// Set for the `Notify` variants, which want `NPP_URLNotify` afterwards.
    pub notify: Option<*mut c_void>,
}

thread_local! {
    static REQUESTS: RefCell<Vec<Request>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn take_requests() -> Vec<Request> {
    REQUESTS.take()
}

unsafe fn queue(url: *const c_char, target: *const c_char, notify: Option<*mut c_void>) -> NPError {
    if url.is_null() {
        return NPERR_GENERIC_ERROR;
    }
    let text = |p: *const c_char| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
    let request = Request { url: text(url), target: (!target.is_null()).then(|| text(target)), notify };
    REQUESTS.with_borrow_mut(|all| all.push(request));
    NPERR_NO_ERROR
}

unsafe extern "C" fn get_url(_: *mut NPP_t, url: *const c_char, target: *const c_char) -> NPError {
    unsafe { queue(url, target, None) }
}

unsafe extern "C" fn get_url_notify(
    _: *mut NPP_t,
    url: *const c_char,
    target: *const c_char,
    notify: *mut c_void,
) -> NPError {
    unsafe { queue(url, target, Some(notify)) }
}

/// Calls queued by `NPN_PluginThreadAsyncCall`, which any thread may use.
static ASYNC_CALLS: Mutex<Vec<(unsafe extern "C" fn(*mut c_void), usize)>> = Mutex::new(Vec::new());

/// Set when the plugin asks to be repainted.
static INVALIDATED: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn invalidate(_: *mut NPP_t, _: *const c_void) {
    INVALIDATED.store(true, Ordering::Relaxed);
}

pub(crate) fn take_invalidated() -> bool {
    INVALIDATED.swap(false, Ordering::Relaxed)
}

/// Interned names behind `NPIdentifier` values.
static IDENTIFIERS: Mutex<Vec<&'static Identifier>> = Mutex::new(Vec::new());

#[derive(PartialEq)]
pub(crate) enum Identifier {
    Name(CString),
    Number(i32),
}

fn intern(identifier: Identifier) -> *const c_void {
    let mut all = IDENTIFIERS.lock().unwrap();
    let found = all.iter().copied().find(|known| **known == identifier);
    let value = found.unwrap_or_else(|| {
        let value: &'static Identifier = Box::leak(Box::new(identifier));
        all.push(value);
        value
    });
    (value as *const Identifier).cast()
}

/// Stands in for functions not implemented yet, `N` being the index in the
/// table. Returns false / null / no error. Safe for any signature because
/// the caller cleans up arguments.
unsafe extern "C" fn unimplemented_function<const N: usize>() -> usize {
    trace!("NPN function {N} is not implemented");
    0
}

/// For requests that must report failure so the plugin does not wait.
unsafe extern "C" fn unsupported_request<const N: usize>() -> NPError {
    trace!("NPN function {N} (request) is not supported");
    NPERR_GENERIC_ERROR
}

/// One stub per table slot, so a trace can name the slot.
macro_rules! stubs {
    ($($n:literal)*) => { [$(unimplemented_function::<$n> as *const c_void),*] };
}

unsafe extern "C" fn user_agent(_: *mut NPP_t) -> *const c_char {
    USER_AGENT.as_ptr()
}

pub(crate) unsafe extern "C" fn mem_alloc(size: u32) -> *mut c_void {
    unsafe { LocalAlloc(LMEM_ZEROINIT, size as usize).cast() }
}

pub(crate) unsafe extern "C" fn mem_free(memory: *mut c_void) {
    unsafe { LocalFree(memory.cast()) };
}

/// A window that is never shown, at the screen's origin.
pub(crate) fn hidden_window() -> usize {
    let mut window = HIDDEN_WINDOW.get();
    if window == 0 {
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        window = unsafe {
            CreateWindowExW(
                0, class.as_ptr(), std::ptr::null(), WS_POPUP, 0, 0, 1, 1,
                null_mut(), null_mut(), null_mut(), std::ptr::null(),
            )
        } as usize;
        HIDDEN_WINDOW.set(window);
    }
    window
}

unsafe extern "C" fn get_value(_: *mut NPP_t, variable: i32, out: *mut c_void) -> NPError {
    trace!("NPN_GetValue({variable})");
    if out.is_null() {
        return NPERR_GENERIC_ERROR;
    }
    match variable {
        // NPNVnetscapeWindow: a parent for dialogs.
        3 => unsafe { *out.cast::<usize>() = hidden_window() },
        // NPNVWindowNPObject and NPNVPluginElementNPObject, both retained.
        15 | 16 => {
            let object = if variable == 15 { script::window_object() } else { script::element_object() };
            if object.is_null() {
                return NPERR_GENERIC_ERROR;
            }
            unsafe { *out.cast() = object };
        }
        // NPNVSupportsWindowless
        17 => unsafe { *out.cast::<u8>() = 1 },
        // NPNVprivateModeBool
        18 => unsafe { *out.cast::<u8>() = 0 },
        _ => return NPERR_GENERIC_ERROR,
    }
    NPERR_NO_ERROR
}

pub(crate) fn name_identifier(name: &str) -> *const c_void {
    intern(Identifier::Name(CString::new(name.replace('\0', "")).unwrap_or_default()))
}

unsafe extern "C" fn string_identifier(name: *const c_char) -> *const c_void {
    intern(Identifier::Name(unsafe { CStr::from_ptr(name) }.to_owned()))
}

unsafe extern "C" fn string_identifiers(names: *const *const c_char, count: i32, out: *mut *const c_void) {
    for i in 0..count.max(0) as usize {
        unsafe { *out.add(i) = string_identifier(*names.add(i)) };
    }
}

unsafe extern "C" fn int_identifier(number: i32) -> *const c_void {
    intern(Identifier::Number(number))
}

unsafe extern "C" fn identifier_is_string(identifier: *const Identifier) -> u8 {
    matches!(unsafe { &*identifier }, Identifier::Name(_)) as u8
}

unsafe extern "C" fn utf8_from_identifier(identifier: *const Identifier) -> *mut c_char {
    let Identifier::Name(name) = (unsafe { &*identifier }) else {
        return null_mut();
    };
    let bytes = name.as_bytes_with_nul();
    unsafe {
        let copy = mem_alloc(bytes.len() as u32).cast::<u8>();
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), copy, bytes.len());
        copy.cast()
    }
}

unsafe extern "C" fn int_from_identifier(identifier: *const Identifier) -> i32 {
    match unsafe { &*identifier } {
        Identifier::Number(number) => *number,
        Identifier::Name(_) => 0,
    }
}

unsafe extern "C" fn schedule_timer(
    npp: *mut NPP_t,
    interval: u32,
    repeat: u8,
    function: unsafe extern "C" fn(*mut NPP_t, u32),
) -> u32 {
    TIMERS.with_borrow_mut(|(last_id, timers)| {
        *last_id += 1;
        let interval = Duration::from_millis(interval.max(1).into());
        let due = Instant::now() + interval;
        timers.push(Timer { id: *last_id, npp, interval, due, repeat: repeat != 0, function });
        *last_id
    })
}

unsafe extern "C" fn unschedule_timer(_: *mut NPP_t, id: u32) {
    TIMERS.with_borrow_mut(|(_, timers)| timers.retain(|t| t.id != id));
}

unsafe extern "C" fn async_call(_: *mut NPP_t, function: unsafe extern "C" fn(*mut c_void), data: *mut c_void) {
    ASYNC_CALLS.lock().unwrap().push((function, data as usize));
}

/// Run queued async calls and any timers that are due.
pub(crate) fn run_pending() {
    let calls = std::mem::take(&mut *ASYNC_CALLS.lock().unwrap());
    for (function, data) in calls {
        unsafe { function(data as *mut c_void) };
    }
    // Collect first: a timer callback may schedule or cancel timers.
    let due = TIMERS.with_borrow_mut(|(_, timers)| {
        let now = Instant::now();
        let mut due = Vec::new();
        timers.retain_mut(|t| {
            if t.due > now {
                return true;
            }
            due.push((t.function, t.npp, t.id));
            t.due = now + t.interval;
            t.repeat
        });
        due
    });
    for (function, npp, id) in due {
        unsafe { function(npp, id) };
    }
}

pub(crate) fn clear_timers() {
    TIMERS.with_borrow_mut(|(_, timers)| timers.clear());
    ASYNC_CALLS.lock().unwrap().clear();
    REQUESTS.take();
}

pub(crate) fn functions() -> NPNetscapeFuncs {
    let mut table: [*const c_void; BROWSER_FUNCTIONS] = stubs!(
        0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28
        29 30 31 32 33 34 35 36 37 38 39 40 41 42 43 44 45 46 47 48 49 50 51 52 53 54
        55 56 57
    );
    // Indices follow the order of NPNetscapeFuncs in npfunctions.h.
    table[0] = get_url as *const c_void;
    table[1] = unsupported_request::<1> as *const c_void; // PostURL
    table[3] = unsupported_request::<3> as *const c_void; // NewStream
    table[14] = get_url_notify as *const c_void;
    table[15] = unsupported_request::<15> as *const c_void; // PostURLNotify
    table[7] = user_agent as *const c_void;
    table[8] = mem_alloc as *const c_void;
    table[9] = mem_free as *const c_void;
    table[16] = get_value as *const c_void;
    table[18] = invalidate as *const c_void; // InvalidateRect
    table[19] = invalidate as *const c_void; // InvalidateRegion
    table[21] = string_identifier as *const c_void;
    table[22] = string_identifiers as *const c_void;
    table[23] = int_identifier as *const c_void;
    table[24] = identifier_is_string as *const c_void;
    table[25] = utf8_from_identifier as *const c_void;
    table[26] = int_from_identifier as *const c_void;
    table[43] = async_call as *const c_void;
    table[48] = schedule_timer as *const c_void;
    table[49] = unschedule_timer as *const c_void;
    let mut funcs = NPNetscapeFuncs {
        size: size_of::<NPNetscapeFuncs>() as u16,
        version: 27,
        functions: table,
    };
    script::install(&mut funcs);
    funcs
}
