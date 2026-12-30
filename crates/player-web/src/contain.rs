//! "Block reading files": run the player inside a Windows AppContainer, which
//! can only open what it has been granted. It uses two folders:
//!
//! - `%LOCALAPPDATA%\FlashInjector\sandbox`, granted read-only: a copy of the
//!   player, any plugin kept in the user's profile, and the local file being
//!   opened.
//! - The container's own folder, which Windows makes writable for it: saved
//!   data and temporary files. Saves made here are separate from those of the
//!   ordinary sandbox. Do not grant the container access to that one instead:
//!   doing so stops its low-integrity processes reading their subfolders.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::mem;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};

use serde_json::Value;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
    GetAppContainerFolderPath,
};
use windows_sys::Win32::Security::{
    CreateWellKnownSid, FreeSid, WinCapabilityInternetClientSid,
    WinCapabilityPrivateNetworkClientServerSid, PSID, SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Threading::*;

use crate::protocol;

const PROFILE: &str = "FlashInjector.Plugin";
/// Set for the contained player, so that it does not contain itself again.
const MARKER: &str = "FLASHINJECTOR_CONTAINED";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// If `first` opens a file and reading files is to be blocked, serve the whole
/// session from inside the container and return `Some` once it has ended.
pub fn run(first: &Value) -> Option<Result<(), String>> {
    let settings = &first["settings"];
    let wanted = first["type"] == "open"
        && settings["sandbox"].as_bool().unwrap_or(true)
        && settings["blockFileReading"].as_bool().unwrap_or(false);
    if !wanted || std::env::var_os(MARKER).is_some() {
        return None;
    }
    // Never fall back to running without the restriction.
    Some(serve(first).map_err(|e| format!("Could not block file reading: {e}")))
}

fn serve(first: &Value) -> io::Result<()> {
    let mut first = first.clone();
    // Changing files is always blocked in a container.
    first["settings"]["blockFileChanges"] = Value::Bool(true);

    let local = std::env::var_os("LOCALAPPDATA").ok_or_else(|| io::Error::other("no LOCALAPPDATA"))?;
    let readable = Path::new(&local).join("FlashInjector").join("sandbox");
    fs::create_dir_all(&readable)?;

    let container = Container::open()?;
    let writable = container.folder()?.join("FlashInjector");
    fs::create_dir_all(&writable)?;
    grant(&readable, &container.text, "(OI)(CI)RX")?;

    let mut host = std::env::current_exe()?;
    if let Some(plugin) = crate::plugin_named_by(&first) {
        if let Some(helper) = player_core::plugins::helper_for(&plugin) {
            host = helper;
        }
        // Windows and Program Files are readable from a container; the rest of
        // the disk is not.
        if !is_system(&plugin) {
            let copy = stage(&plugin, &readable.join("plugins"))?;
            first["settings"]["flashPluginPath"] = Value::String(copy.to_string_lossy().into_owned());
        }
    }
    if let Some(path) = first["url"].as_str().and_then(|u| url::Url::parse(u).ok()) {
        if path.scheme() == "file" {
            let path = path.to_file_path().map_err(|_| io::Error::other("bad file address"))?;
            let copy = stage(&path, &readable.join("files"))?;
            let url = url::Url::from_file_path(&copy).map_err(|_| io::Error::other("bad file path"))?;
            first["url"] = Value::String(url.into());
            first["baseUrl"] = first["url"].clone();
        }
    }
    let host = stage(&host, &readable)?;

    std::env::set_var(MARKER, "1");
    std::env::set_var("FLASHINJECTOR_SANDBOX_HOME", &writable);
    ppapi_host::sandbox::copy_saves();

    let (their_input, mut to_child) = io::pipe()?;
    let (mut from_child, their_output) = io::pipe()?;
    let child = container.spawn(&host, &their_input.into(), &their_output.into())?;

    let payload = first.to_string().into_bytes();
    to_child.write_all(&(payload.len() as u32).to_ne_bytes())?;
    to_child.write_all(&payload)?;
    to_child.flush()?;

    // A plugin that has hung in there never notices that the browser has
    // gone, so give it a moment and then stop it.
    let stopper = child.try_clone()?;
    std::thread::spawn(move || {
        let _ = protocol::copy_input_to(&mut to_child);
        drop(to_child);
        let process = stopper.as_raw_handle() as HANDLE;
        unsafe {
            if WaitForSingleObject(process, 3000) != WAIT_OBJECT_0 {
                TerminateProcess(process, 1);
            }
        }
    });
    protocol::copy_to_output(&mut from_child)?;
    unsafe { WaitForSingleObject(child.as_raw_handle() as HANDLE, INFINITE) };
    Ok(())
}

fn is_system(path: &Path) -> bool {
    let path = path.to_string_lossy().to_ascii_lowercase();
    ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"]
        .iter()
        .filter_map(std::env::var_os)
        .any(|root| path.starts_with(&format!("{}\\", root.to_string_lossy().to_ascii_lowercase())))
}

/// Copy a file the container has to read into its folder.
fn stage(file: &Path, folder: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(folder)?;
    let name = file.file_name().ok_or_else(|| io::Error::other("not a file"))?;
    let copy = folder.join(name);
    if let Err(error) = fs::copy(file, &copy) {
        // Another player may have the copy open. Use it if it is the same.
        if fs::read(file)? != fs::read(&copy).map_err(|_| error)? {
            return Err(io::Error::other(format!("{} is in use", copy.display())));
        }
    }
    Ok(copy)
}

fn grant(folder: &Path, sid: &str, rights: &str) -> io::Result<()> {
    let status = Command::new("icacls")
        .arg(folder)
        .args(["/grant", &format!("*{sid}:{rights}"), "/q"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("could not grant access to {}", folder.display())))
    }
}

fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

struct Container {
    sid: PSID,
    text: String,
}

impl Drop for Container {
    fn drop(&mut self) {
        unsafe { FreeSid(self.sid) };
    }
}

impl Container {
    fn open() -> io::Result<Self> {
        let name = wide(PROFILE.as_ref());
        let mut sid: PSID = null_mut();
        unsafe {
            // Fails harmlessly if the profile already exists.
            if CreateAppContainerProfile(name.as_ptr(), name.as_ptr(), name.as_ptr(), null(), 0, &mut sid) < 0
                && DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) < 0
            {
                return Err(io::Error::other("no AppContainer profile"));
            }
            let mut text = null_mut();
            if ConvertSidToStringSidW(sid, &mut text) == FALSE {
                return Err(io::Error::last_os_error());
            }
            let length = (0..).take_while(|&i| *text.add(i) != 0).count();
            let string = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
            LocalFree(text.cast());
            Ok(Container { sid, text: string })
        }
    }

    /// The folder Windows keeps for this container.
    fn folder(&self) -> io::Result<PathBuf> {
        let sid = wide(self.text.as_ref());
        let mut path = null_mut();
        unsafe {
            if GetAppContainerFolderPath(sid.as_ptr(), &mut path) < 0 {
                return Err(io::Error::other("the container has no folder"));
            }
            let length = (0..).take_while(|&i| *path.add(i) != 0).count();
            let folder = OsString::from_wide(std::slice::from_raw_parts(path, length));
            CoTaskMemFree(path.cast());
            Ok(folder.into())
        }
    }

    /// Start `program` in the container with the given standard handles. It may
    /// use the network, though not reach this computer's own addresses.
    fn spawn(&self, program: &Path, input: &OwnedHandle, output: &OwnedHandle) -> io::Result<OwnedHandle> {
        const SE_GROUP_ENABLED: u32 = 4;
        unsafe {
            let mut sids = [[0u64; 9]; 2];
            let mut capabilities = [WinCapabilityInternetClientSid, WinCapabilityPrivateNetworkClientServerSid]
                .into_iter()
                .zip(sids.iter_mut())
                .map(|(kind, buffer)| {
                    let mut size = mem::size_of_val(buffer) as u32;
                    let sid = buffer.as_mut_ptr().cast();
                    if CreateWellKnownSid(kind, null_mut(), sid, &mut size) == FALSE {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(SID_AND_ATTRIBUTES { Sid: sid, Attributes: SE_GROUP_ENABLED })
                })
                .collect::<io::Result<Vec<_>>>()?;
            let security = SECURITY_CAPABILITIES {
                AppContainerSid: self.sid,
                Capabilities: capabilities.as_mut_ptr(),
                CapabilityCount: capabilities.len() as u32,
                Reserved: 0,
            };

            let handles = [input.as_raw_handle() as HANDLE, output.as_raw_handle() as HANDLE];
            for handle in handles {
                if SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) == FALSE {
                    return Err(io::Error::last_os_error());
                }
            }

            let mut size = 0;
            InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut size);
            let mut buffer = vec![0u64; size.div_ceil(8)];
            let list = buffer.as_mut_ptr().cast();
            if InitializeProcThreadAttributeList(list, 2, 0, &mut size) == FALSE {
                return Err(io::Error::last_os_error());
            }
            let set = |attribute: u32, value: *const core::ffi::c_void, size: usize| {
                UpdateProcThreadAttribute(list, 0, attribute as usize, value, size, null_mut(), null()) != FALSE
            };
            if !set(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, (&raw const security).cast(), mem::size_of_val(&security))
                || !set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, handles.as_ptr().cast(), mem::size_of_val(&handles))
            {
                return Err(io::Error::last_os_error());
            }

            let mut startup: STARTUPINFOEXW = mem::zeroed();
            startup.StartupInfo.cb = mem::size_of::<STARTUPINFOEXW>() as u32;
            startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            startup.StartupInfo.hStdInput = handles[0];
            startup.StartupInfo.hStdOutput = handles[1];
            startup.lpAttributeList = list;

            let mut process: PROCESS_INFORMATION = mem::zeroed();
            let program_w = wide(program.as_os_str());
            let folder = wide(program.parent().unwrap_or(program).as_os_str());
            let created = CreateProcessW(
                program_w.as_ptr(),
                null_mut(),
                null(),
                null(),
                TRUE,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW,
                null(),
                folder.as_ptr(),
                &startup.StartupInfo,
                &mut process,
            );
            let error = io::Error::last_os_error();
            DeleteProcThreadAttributeList(list);
            if created == FALSE {
                return Err(error);
            }
            CloseHandle(process.hThread);
            Ok(OwnedHandle::from_raw_handle(process.hProcess as _))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    /// Runs the sandbox probe inside the container. Ignored by default because
    /// it creates the container and its folders on this computer:
    ///
    ///     cargo build --release -p ppapi-host --example sandbox_probe
    ///     cargo test --release -p player-web -- --ignored --nocapture
    #[test]
    #[ignore]
    fn contained_process_cannot_read_user_files() {
        let local = std::env::var_os("LOCALAPPDATA").unwrap();
        let readable = Path::new(&local).join("FlashInjector").join("sandbox");
        fs::create_dir_all(&readable).unwrap();
        let container = Container::open().unwrap();
        grant(&readable, &container.text, "(OI)(CI)RX").unwrap();

        let canary = Path::new(&std::env::var_os("USERPROFILE").unwrap()).join("flashinjector-canary.txt");
        fs::write(&canary, "secret").unwrap();
        std::env::set_var("FLASHINJECTOR_PROBE_CANARY", &canary);
        let writable = container.folder().unwrap().join("FlashInjector");
        fs::create_dir_all(&writable).unwrap();
        std::env::set_var("FLASHINJECTOR_SANDBOX_HOME", &writable);

        let probe = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/release/examples/sandbox_probe.exe");
        let probe = stage(&probe, &readable).unwrap();
        let (their_input, _to_child) = io::pipe().unwrap();
        let (mut from_child, their_output) = io::pipe().unwrap();
        let their_output: OwnedHandle = their_output.into();
        let their_input: OwnedHandle = their_input.into();
        let child = container.spawn(&probe, &their_input, &their_output);
        drop(their_output);
        let mut report = String::new();
        if let Ok(child) = &child {
            from_child.read_to_string(&mut report).unwrap();
            // Its image stays locked until it has exited.
            unsafe { WaitForSingleObject(child.as_raw_handle() as HANDLE, INFINITE) };
            let mut code = 0;
            unsafe { GetExitCodeProcess(child.as_raw_handle() as HANDLE, &mut code) };
            report.push_str(&format!("exit code {code:#x}"));
        }
        fs::remove_file(canary).unwrap();
        fs::remove_file(probe).unwrap();
        child.unwrap();

        println!("{report}");
        assert!(report.contains("blocked  read the user's files"));
    }
}
