//! A minimal NPAPI host for windowless plugins (Windows).
//!
//! NPAPI is single-threaded: create and drive an [`Instance`] on one thread.
//! POST requests and audio control are not implemented yet.

#![cfg(windows)]

mod browser;
pub mod ffi;
mod input;
mod pointer;
mod script;

/// Print each step when `NPAPI_TRACE` is set: to the file it names, or to
/// stderr if it is just `1`.
macro_rules! trace {
    ($($arg:tt)*) => {
        if let Some(to) = std::env::var_os("NPAPI_TRACE") {
            crate::write_trace(&to, format_args!($($arg)*));
        }
    };
}
pub(crate) use trace;

fn write_trace(to: &std::ffi::OsStr, line: std::fmt::Arguments) {
    use std::io::Write;
    if to == "1" {
        eprintln!("{line}");
    } else if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(to) {
        let _ = writeln!(file, "{line}");
    }
}

/// A file the plugin asked for, as the embedding program fetched it.
pub struct Fetched {
    pub data: Vec<u8>,
    pub mime: String,
    /// The absolute address the data came from.
    pub url: String,
}

/// Resolves and fetches an address on the plugin's behalf.
pub type Fetcher = Box<dyn FnMut(&str) -> Result<Fetched, String>>;

const NPP_URL_NOTIFY: usize = 0;
const NP_ASFILE: u16 = 3;
const NP_ASFILEONLY: u16 = 4;
const NPRES_NETWORK_ERR: i16 = 1;

use std::ffi::{c_void, CString};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use ffi::*;
pub use input::Cursor;
pub use player_ui_traits::ScriptProvider;
pub use script::set_page;
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_WITH_ALTERED_SEARCH_PATH};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// A loaded and initialised NPAPI plugin DLL.
pub struct Plugin {
    funcs: Box<NPPluginFuncs>,
    /// The plugin keeps a pointer to this table.
    _browser: Box<NPNetscapeFuncs>,
    shutdown: Option<unsafe extern "system" fn() -> NPError>,
}

impl Plugin {
    /// Load a plugin. This runs the DLL's code with this process's rights.
    pub fn load(path: &Path) -> Result<Self, String> {
        let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain([0]).collect();
        unsafe {
            // Plugins such as Silverlight need DLLs from their own folder.
            let module = LoadLibraryExW(wide.as_ptr(), null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH);
            if module.is_null() {
                return Err(format!("cannot load {}: {}", path.display(), std::io::Error::last_os_error()));
            }
            let symbol = |name: &[u8]| {
                GetProcAddress(module, name.as_ptr()).ok_or_else(|| {
                    format!("not an NPAPI plugin: {} is missing", String::from_utf8_lossy(&name[..name.len() - 1]))
                })
            };
            type Entry<T> = unsafe extern "system" fn(*mut T) -> NPError;
            let get_entry_points: Entry<NPPluginFuncs> = std::mem::transmute(symbol(b"NP_GetEntryPoints\0")?);
            let initialize: Entry<NPNetscapeFuncs> = std::mem::transmute(symbol(b"NP_Initialize\0")?);
            let shutdown = symbol(b"NP_Shutdown\0").ok().map(|f| std::mem::transmute(f));

            pointer::redirect(module.cast());

            // Entry points first: Flash on Windows expects this order.
            let mut browser = Box::new(browser::functions());
            let mut funcs = Box::new(NPPluginFuncs::empty());
            trace!("NP_GetEntryPoints");
            check("NP_GetEntryPoints", get_entry_points(&mut *funcs))?;
            trace!("NP_Initialize");
            check("NP_Initialize", initialize(&mut *browser))?;
            Ok(Self { funcs, _browser: browser, shutdown })
        }
    }
}

impl Drop for Plugin {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown {
            unsafe { shutdown() };
        }
    }
}

fn check(what: &str, error: NPError) -> Result<(), String> {
    if error == NPERR_NO_ERROR {
        Ok(())
    } else {
        Err(format!("{what} failed with NPError {error}"))
    }
}

/// The 32-bit top-down bitmap a windowless plugin draws into.
struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl Canvas {
    fn new(width: i32, height: i32) -> Result<Self, String> {
        unsafe {
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = width;
            info.bmiHeader.biHeight = -height;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB;
            let dc = CreateCompatibleDC(null_mut());
            let mut bits: *mut c_void = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() {
                return Err("cannot create bitmap".into());
            }
            SelectObject(dc, bitmap as _);
            Ok(Self { dc, bitmap, bits: bits.cast(), width, height })
        }
    }

    fn pixels(&self) -> &[u8] {
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts(self.bits, (self.width * self.height * 4) as usize)
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            DeleteDC(self.dc);
            DeleteObject(self.bitmap as _);
        }
    }
}

fn drawable(canvas: &Canvas) -> NPWindow {
    NPWindow {
        window: canvas.dc.cast(),
        x: 0,
        y: 0,
        width: canvas.width as u32,
        height: canvas.height as u32,
        clip: NPRect { top: 0, left: 0, bottom: canvas.height as u16, right: canvas.width as u16 },
        kind: NP_WINDOW_DRAWABLE,
    }
}

/// One running plugin instance with its offscreen drawing surface.
pub struct Instance<'a> {
    plugin: &'a Plugin,
    npp: Box<NPP_t>,
    window: Box<NPWindow>,
    canvas: Canvas,
    fetcher: Option<Fetcher>,
    /// Temporary copies handed to the plugin by file name.
    files: Vec<std::path::PathBuf>,
}

impl<'a> Instance<'a> {
    pub fn new(
        plugin: &'a Plugin,
        mime: &str,
        params: &[(&str, &str)],
        width: i32,
        height: i32,
    ) -> Result<Self, String> {
        let canvas = Canvas::new(width, height)?;
        let c = |s: &str| CString::new(s).map_err(|e| e.to_string());
        let mime = c(mime)?;
        let names: Vec<CString> = params.iter().map(|p| c(p.0)).collect::<Result<_, _>>()?;
        let values: Vec<CString> = params.iter().map(|p| c(p.1)).collect::<Result<_, _>>()?;
        let argn: Vec<*const i8> = names.iter().map(|s| s.as_ptr()).collect();
        let argv: Vec<*const i8> = values.iter().map(|s| s.as_ptr()).collect();

        let mut npp = Box::new(NPP_t { pdata: null_mut(), ndata: null_mut() });
        let newp = plugin.funcs.newp.ok_or("plugin has no NPP_New")?;
        trace!("NPP_New");
        check("NPP_New", unsafe {
            newp(mime.as_ptr(), &mut *npp, NP_EMBED, argn.len() as i16, argn.as_ptr(), argv.as_ptr(), null_mut())
        })?;

        let window = Box::new(drawable(&canvas));
        let mut instance = Self { plugin, npp, window, canvas, fetcher: None, files: Vec::new() };
        instance.set_window()?;
        Ok(instance)
    }

    fn set_window(&mut self) -> Result<(), String> {
        let set = self.plugin.funcs.setwindow.ok_or("plugin has no NPP_SetWindow")?;
        trace!("NPP_SetWindow");
        check("NPP_SetWindow", unsafe { set(&mut *self.npp, &mut *self.window) })
    }

    /// Feed the plugin its main file, as a browser would for `src`.
    pub fn send_stream(&mut self, mime: &str, url: &str, data: &[u8]) -> Result<(), String> {
        self.stream(mime, url, data, null_mut())
    }

    /// Serve the plugin's own requests, such as Silverlight's `source`.
    /// Without this they all fail.
    pub fn set_fetcher(&mut self, fetcher: Fetcher) {
        self.fetcher = Some(fetcher);
    }

    fn stream(&mut self, mime: &str, url: &str, data: &[u8], notify: *mut c_void) -> Result<(), String> {
        let funcs = &self.plugin.funcs;
        let (Some(open), Some(ready), Some(write), Some(close)) =
            (funcs.newstream, funcs.writeready, funcs.write, funcs.destroystream)
        else {
            return Err("plugin does not accept streams".into());
        };
        let as_file = funcs.asfile;
        let mime = CString::new(mime).map_err(|e| e.to_string())?;
        let url = CString::new(url).map_err(|e| e.to_string())?;
        let mut stream = NPStream {
            pdata: null_mut(),
            ndata: null_mut(),
            url: url.as_ptr(),
            end: data.len() as u32,
            last_modified: 0,
            notify_data: notify,
            headers: null(),
        };
        let mut kind: u16 = NP_NORMAL;
        let npp: *mut NPP_t = &mut *self.npp;
        trace!("NPP_NewStream {}", url.to_string_lossy());
        check("NPP_NewStream", unsafe { open(npp, mime.as_ptr(), &mut stream, 0, &mut kind) })?;

        if kind != NP_ASFILEONLY {
            trace!("NPP_Write");
            let mut offset = 0;
            let started = Instant::now();
            while offset < data.len() {
                let room = unsafe { ready(npp, &mut stream) };
                if room <= 0 {
                    if started.elapsed() > Duration::from_secs(10) {
                        return Err("plugin stopped accepting data".into());
                    }
                    self.pump_messages();
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                let length = (room as usize).min(data.len() - offset);
                let written = unsafe {
                    write(npp, &mut stream, offset as i32, length as i32, data[offset..].as_ptr() as *mut c_void)
                };
                if written < 0 {
                    return Err("plugin rejected the stream".into());
                }
                offset += (written as usize).min(length);
            }
        }
        if (kind == NP_ASFILE || kind == NP_ASFILEONLY) && !as_file.is_null() {
            type AsFile = unsafe extern "C" fn(*mut NPP_t, *mut NPStream, *const i8);
            let as_file: AsFile = unsafe { std::mem::transmute(as_file) };
            let path = std::env::temp_dir().join(format!("npapi-{}-{}.tmp", std::process::id(), self.files.len()));
            std::fs::write(&path, data).map_err(|e| e.to_string())?;
            let name = CString::new(path.to_string_lossy().into_owned()).map_err(|e| e.to_string())?;
            self.files.push(path);
            trace!("NPP_StreamAsFile");
            unsafe { as_file(npp, &mut stream, name.as_ptr()) };
        }
        trace!("NPP_DestroyStream");
        check("NPP_DestroyStream", unsafe { close(npp, &mut stream, NPRES_DONE) })
    }

    /// Answer what the plugin has asked for with `NPN_GetURL`.
    fn serve_requests(&mut self) {
        for request in browser::take_requests() {
            trace!("request: {:.200}", request.url);
            let result = if let Some(script) = request.url.strip_prefix("javascript:") {
                // Only an untargeted script sends its value back.
                match script::run_script(script) {
                    Some(value) if request.target.is_none() => {
                        self.stream("text/plain", &request.url, value.as_bytes(), request.notify.unwrap_or(null_mut()))
                    }
                    Some(_) => Ok(()),
                    None => Err("the script failed".into()),
                }
            } else if request.target.is_some() {
                Err("opening pages is not supported".into())
            } else {
                match self.fetcher.as_mut().map(|fetch| fetch(&request.url)) {
                    Some(Ok(file)) => {
                        self.stream(&file.mime, &file.url, &file.data, request.notify.unwrap_or(null_mut()))
                    }
                    Some(Err(error)) => Err(error),
                    None => Err("this program does not fetch files".into()),
                }
            };
            if let Err(error) = &result {
                trace!("request failed: {error}");
            }
            let notifier = self.plugin.funcs.rest[NPP_URL_NOTIFY];
            if let (Some(data), false) = (request.notify, notifier.is_null()) {
                type Notify = unsafe extern "C" fn(*mut NPP_t, *const i8, i16, *mut c_void);
                let notifier: Notify = unsafe { std::mem::transmute(notifier) };
                let url = CString::new(request.url).unwrap_or_default();
                let reason = if result.is_ok() { NPRES_DONE } else { NPRES_NETWORK_ERR };
                unsafe { notifier(&mut *self.npp, url.as_ptr(), reason, data) };
            }
        }
    }

    /// Run window messages, plugin timers and requests for `duration`.
    pub fn run(&mut self, duration: Duration) {
        let end = Instant::now() + duration;
        while Instant::now() < end {
            self.pump();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Handle whatever is waiting. Fetching a requested file blocks.
    pub fn pump(&mut self) {
        self.pump_messages();
        self.serve_requests();
    }

    fn pump_messages(&mut self) {
        unsafe {
            let mut message: MSG = std::mem::zeroed();
            while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        browser::run_pending();
    }

    /// Whether the plugin has asked to be repainted since the last call.
    pub fn take_invalidated(&mut self) -> bool {
        browser::take_invalidated()
    }

    pub fn resize(&mut self, width: i32, height: i32) -> Result<(), String> {
        self.canvas = Canvas::new(width, height)?;
        *self.window = drawable(&self.canvas);
        self.set_window()
    }

    /// Deliver a window message, as a browser does for windowless plugins.
    pub fn send_event(&mut self, message: u32, wparam: usize, lparam: usize) {
        if let Some(handle) = self.plugin.funcs.event {
            let mut event = NPEvent { event: message as u16, wparam, lparam };
            unsafe { handle(&mut *self.npp, (&mut event as *mut NPEvent).cast()) };
        }
    }

    /// Run an ExternalInterface call from the page, as Flash's `CallFunction`
    /// method takes it. False if the plugin offers no such method.
    pub fn call_function(&mut self, xml: &str) -> bool {
        // NPPVpluginScriptableNPObject, through NPP_GetValue.
        const SCRIPTABLE: i32 = 15;
        let get_value = self.plugin.funcs.rest[2];
        if get_value.is_null() {
            return false;
        }
        type GetValue = unsafe extern "C" fn(*mut NPP_t, i32, *mut c_void) -> NPError;
        let get_value: GetValue = unsafe { std::mem::transmute(get_value) };
        let mut object: *mut script::NPObject = null_mut();
        let error = unsafe { get_value(&mut *self.npp, SCRIPTABLE, (&mut object as *mut *mut script::NPObject).cast()) };
        if error != NPERR_NO_ERROR || object.is_null() {
            return false;
        }
        unsafe {
            let ok = script::call_with_string(object, "CallFunction", xml);
            script::release_object(object);
            ok
        }
    }

    /// Ask the plugin to paint, and return the pixels as top-down BGRA.
    pub fn paint(&mut self) -> Result<&[u8], String> {
        let handle = self.plugin.funcs.event.ok_or("plugin has no NPP_HandleEvent")?;
        let mut rect = RECT { left: 0, top: 0, right: self.canvas.width, bottom: self.canvas.height };
        let mut event = NPEvent {
            event: WM_PAINT as u16,
            wparam: self.canvas.dc as usize,
            lparam: &mut rect as *mut RECT as usize,
        };
        trace!("NPP_HandleEvent");
        unsafe { handle(&mut *self.npp, (&mut event as *mut NPEvent).cast()) };
        Ok(self.canvas.pixels())
    }
}

impl Drop for Instance<'_> {
    fn drop(&mut self) {
        browser::clear_timers();
        if let Some(destroy) = self.plugin.funcs.destroy {
            let mut saved: *mut c_void = null_mut();
            unsafe { destroy(&mut *self.npp, &mut saved) };
        }
        for file in &self.files {
            let _ = std::fs::remove_file(file);
        }
    }
}
