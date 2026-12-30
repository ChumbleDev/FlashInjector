//! A 64-bit process cannot load a 32-bit DLL, so when the chosen plugin is
//! 32-bit, run the 32-bit host and pass messages between it and the browser.

use std::io::Write;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::protocol;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// If `first` opens a file with a 32-bit plugin, serve the whole session
/// through the other host and return `Some` once it has ended.
pub fn run(first: &Value) -> Option<Result<(), String>> {
    if first["type"] != "open" {
        return None;
    }
    let plugin = first["settings"]["flashPluginPath"].as_str()?;
    let helper = player_core::plugins::helper_for(std::path::Path::new(plugin))?;
    Some(forward(&helper, first).map_err(|e| format!("32-bit host failed: {e}")))
}

fn forward(helper: &std::path::Path, first: &Value) -> std::io::Result<()> {
    let mut child = Command::new(helper)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    let mut to_child = child.stdin.take().expect("stdin is piped");
    let mut from_child = child.stdout.take().expect("stdout is piped");

    // The message already taken from the browser, framed as it arrived.
    let payload = first.to_string().into_bytes();
    to_child.write_all(&(payload.len() as u32).to_ne_bytes())?;
    to_child.write_all(&payload)?;
    to_child.flush()?;

    // Ends when the browser closes its side; dropping `to_child` then tells
    // the other host to stop.
    std::thread::spawn(move || protocol::copy_input_to(&mut to_child));
    protocol::copy_to_output(&mut from_child)?;
    child.wait()?;
    Ok(())
}
