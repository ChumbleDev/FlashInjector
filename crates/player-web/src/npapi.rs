//! Runs an NPAPI plugin behind the same protocol as the PPAPI player.
//!
//! Experimental: it draws and takes mouse and keyboard input. Audio goes
//! straight to the system, and the plugin cannot load further files.

use std::path::Path;
use std::time::{Duration, Instant};

use npapi_host::{Cursor, Fetched, Instance, Plugin};
use serde_json::Value;

use crate::protocol::{self, HostMessage};
use crate::qoi_encode::qoi_encode_bgra;
use crate::script_bridge::WebScriptProvider;

const FLASH_MIME: &str = "application/x-shockwave-flash";

/// Play the file named by an "open" command until the extension closes.
pub fn run(plugin: &Path, open: &Value) -> Result<(), String> {
    if !player_core::plugins::is_loadable(plugin) {
        return Err(format!("The selected plugin cannot be loaded: {}", plugin.display()));
    }
    let url = open["url"].as_str().unwrap_or("");
    let mime = open["mime"].as_str().filter(|m| !m.is_empty()).unwrap_or(FLASH_MIME);
    // Silverlight asks for its own files. Flash, as in a browser, is handed
    // the file named by `src`.
    let silverlight = player_core::plugins::is_silverlight(mime);
    let data = if silverlight { None } else { Some(ppapi_host::interfaces::url_loader::fetch(url)?) };

    let size = |cmd: &Value, key: &str| cmd[key].as_i64().unwrap_or(0).clamp(0, 4096) as i32;
    let (mut width, mut height) = (size(open, "width"), size(open, "height"));
    if width == 0 || height == 0 {
        (width, height) = (640, 480);
    }

    // The page's embed attributes, except that the plugin must paint a
    // background: there is nothing behind it to show through. Silverlight
    // must also be told not to create a window.
    let mut params: Vec<(&str, &str)> = open["args"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| Some((a["name"].as_str()?, a["value"].as_str()?)))
        .filter(|(name, _)| {
            !name.eq_ignore_ascii_case("wmode") && !(silverlight && name.eq_ignore_ascii_case("windowless"))
        })
        .collect();
    if silverlight {
        params.push(("windowless", "true"));
        if !params.iter().any(|(name, _)| name.eq_ignore_ascii_case("background")) {
            params.push(("background", "white"));
        }
    } else {
        params.push(("wmode", "opaque"));
    }

    // Plugins script the page from their first call, and the answers arrive
    // through the reader thread.
    crate::start_reader();
    if let Some(bridge) = crate::SCRIPT_BRIDGE.get() {
        npapi_host::set_page(Box::new(WebScriptProvider::new(bridge.clone())));
    }

    // Before any of the plugin's code runs.
    ppapi_host::sandbox::activate().map_err(|e| format!("Could not start the sandbox: {e}"))?;

    if !silverlight {
        ppapi_host::sandbox::redirect_flash_profile()
            .map_err(|e| format!("Could not prepare Flash's data folder: {e}"))?;
    }

    #[cfg(windows)]
    if silverlight && crate::contain::contained() {
        crate::contain::use_private_registry()
            .and_then(|()| crate::contain::hide_developer_resources(plugin))
            .map_err(|e| format!("Could not prepare Silverlight for the container: {e}"))?;
    }

    #[cfg(windows)]
    if !silverlight && crate::contain::contained() {
        crate::contain::allow_saving(plugin)
            .map_err(|e| format!("Could not prepare Flash for the container: {e}"))?;
    }

    let plugin = Plugin::load(plugin)?;
    let mut instance = Instance::new(&plugin, mime, &params, width, height)?;
    let base = open["baseUrl"].as_str().filter(|b| !b.is_empty()).unwrap_or(url).to_string();
    let local = url.starts_with("file:");
    instance.set_fetcher(Box::new(move |address| fetch(&base, local, address)));
    if let Some(data) = &data {
        instance.send_stream(mime, url, data)?;
    }
    let _ = protocol::send_host_message(&HostMessage::State { code: 2, width: 0, height: 0 });

    let mut shown: Vec<u8> = Vec::new();
    let mut painted = Instant::now();
    let mut dirty = true;
    let mut cursor = Cursor::Arrow;
    // Wheel commands carry no position, so remember where the pointer was.
    let mut pointer = (0, 0);

    loop {
        instance.pump();

        while let Some(cmd) = crate::try_read_command() {
            let modifiers = cmd["modifiers"].as_u64().unwrap_or(0);
            instance.set_modifiers(modifiers & 1 != 0, modifiers & 2 != 0, modifiers & 4 != 0);
            let number = |key: &str| cmd[key].as_f64().unwrap_or(0.0) as i32;
            let (x, y) = (number("x"), number("y"));
            let key = cmd["keyCode"].as_u64().unwrap_or(0) as u32;
            let left = cmd["button"].as_i64() == Some(0);
            match cmd["type"].as_str().unwrap_or("") {
                "resize" => {
                    let (w, h) = (size(&cmd, "width"), size(&cmd, "height"));
                    if w > 0 && h > 0 && (w, h) != (width, height) {
                        (width, height) = (w, h);
                        instance.resize(w, h)?;
                        shown.clear();
                        dirty = true;
                    }
                }
                "mousemove" => {
                    pointer = (x, y);
                    instance.mouse_move(x, y, modifiers & 16 != 0);
                }
                "mousedown" if left => instance.mouse_button(x, y, true),
                "mouseup" if left => instance.mouse_button(x, y, false),
                "mouseleave" => instance.mouse_leave(),
                "wheel" => instance.wheel(pointer.0, pointer.1, number("deltaY")),
                "keydown" | "rawkeydown" => instance.key(key, true),
                "keyup" => instance.key(key, false),
                "char" => match cmd["text"].as_str() {
                    Some(text) if !text.is_empty() => instance.text(text),
                    _ => instance.text(&char::from_u32(key).map(String::from).unwrap_or_default()),
                },
                "focus" => instance.focus(cmd["hasFocus"].as_bool().unwrap_or(true)),
                "callFunction" => {
                    if !instance.call_function(cmd["xml"].as_str().unwrap_or("")) {
                        tracing::debug!("callFunction: the plugin did not take the call");
                    }
                }
                "close" | "eof" => return Ok(()),
                _ => {}
            }
        }

        let now = instance.cursor();
        if now != cursor {
            cursor = now;
            // The values of PP_CursorType_Dev the extension understands.
            let code = match now {
                Cursor::Arrow => 0,
                Cursor::Hand => 2,
                Cursor::Text => 3,
            };
            let _ = protocol::send_host_message(&HostMessage::Cursor(code));
        }

        // Paint when asked, at most about 30 times a second.
        dirty |= instance.take_invalidated();
        let since = painted.elapsed();
        if (dirty && since >= Duration::from_millis(33)) || since >= Duration::from_millis(500) {
            dirty = false;
            painted = Instant::now();
            send_changes(instance.paint()?, &mut shown, width as usize, height as usize);
        }

        std::thread::sleep(Duration::from_millis(4));
    }
}

/// Fetch a file the plugin asked for. Content from the web may only reach
/// the web: local files are open to local content alone.
fn fetch(base: &str, local: bool, address: &str) -> Result<Fetched, String> {
    let url = url::Url::parse(base)
        .and_then(|base| base.join(address))
        .map_err(|e| format!("bad address {address}: {e}"))?;
    if !(matches!(url.scheme(), "http" | "https") || local && url.scheme() == "file") {
        return Err(format!("not allowed from this page: {url}"));
    }
    let data = ppapi_host::interfaces::url_loader::fetch(url.as_str())?;
    let path = url.path().to_ascii_lowercase();
    let mime = match path.rsplit('.').next() {
        Some("xaml") => "text/xaml",
        Some("xap") => "application/x-silverlight-app",
        Some("swf") => FLASH_MIME,
        Some("xml") => "text/xml",
        _ => "application/octet-stream",
    };
    Ok(Fetched { data, mime: mime.into(), url: url.into() })
}

/// Send the rectangle that differs from what the extension already has.
fn send_changes(pixels: &[u8], shown: &mut Vec<u8>, width: usize, height: usize) {
    // GDI leaves the alpha byte empty.
    let mut frame = pixels.to_vec();
    frame.iter_mut().skip(3).step_by(4).for_each(|alpha| *alpha = 255);

    let stride = width * 4;
    let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
    if shown.len() != frame.len() {
        (left, top, right, bottom) = (0, 0, width, height);
    } else {
        for (y, (new, old)) in frame.chunks(stride).zip(shown.chunks(stride)).enumerate() {
            if new == old {
                continue;
            }
            let differs = |x: &usize| new[x * 4..x * 4 + 4] != old[x * 4..x * 4 + 4];
            left = left.min((0..width).find(differs).unwrap_or(left));
            right = right.max((0..width).rfind(differs).map_or(right, |x| x + 1));
            top = top.min(y);
            bottom = y + 1;
        }
    }
    if right <= left || bottom <= top {
        return;
    }

    let region: Vec<u8> = (top..bottom)
        .flat_map(|y| &frame[y * stride + left * 4..y * stride + right * 4])
        .copied()
        .collect();
    let (w, h) = ((right - left) as u32, (bottom - top) as u32);
    let _ = protocol::send_host_message(&HostMessage::Frame {
        x: left as u32,
        y: top as u32,
        width: w,
        height: h,
        frame_width: width as u32,
        frame_height: height as u32,
        stride: stride as u32,
        pixels: &qoi_encode_bgra(&region, w, h),
    });
    *shown = frame;
}
