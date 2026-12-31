//! "Block reading files": run the player inside a Windows AppContainer, which
//! can only open what it has been granted. It uses two folders:
//!
//! - `%LOCALAPPDATA%\FlashInjector\sandbox`, granted read-only: a copy of the
//!   player and any plugin kept in the user's profile.
//! - The container's own folder, which Windows makes writable for it: saved
//!   data and temporary files. Saves made here are separate from those of the
//!   ordinary sandbox. Do not grant the container access to that one instead:
//!   doing so stops its low-integrity processes reading their subfolders.
//!
//! A movie opened from disk, and the files next to it, are handed in one at a
//! time by the player outside; see [`crate::broker`].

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
    GetAppContainerFolderPath, GetAppContainerRegistryLocation,
};
use windows_sys::Win32::Security::{
    CreateWellKnownSid, FreeSid, WinCapabilityInternetClientSid,
    WinCapabilityPrivateNetworkClientServerSid, PSID, SECURITY_ATTRIBUTES, SECURITY_CAPABILITIES,
    SID_AND_ATTRIBUTES,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetFileAttributesW, GetVolumeInformationByHandleW, GetVolumeInformationW, FILE_ATTRIBUTE_DIRECTORY,
    FILE_FLAG_BACKUP_SEMANTICS, INVALID_FILE_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::LibraryLoader::*;
use windows_sys::Win32::System::Memory::{VirtualProtect, PAGE_READWRITE};
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Threading::*;

use crate::{broker, protocol};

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

/// Whether this process is the one inside the container.
pub fn contained() -> bool {
    std::env::var_os(MARKER).is_some()
}

/// Point `HKEY_CURRENT_USER` at the registry Windows keeps for the container.
/// Compiled Silverlight apps need to create their settings key, and are halted
/// when the user's own registry refuses.
pub fn use_private_registry() -> io::Result<()> {
    let check = |status: u32| match status {
        0 => Ok(()),
        error => Err(io::Error::from_raw_os_error(error as i32)),
    };
    unsafe {
        let mut own: HKEY = null_mut();
        let result = GetAppContainerRegistryLocation(KEY_ALL_ACCESS, &mut own);
        if result < 0 {
            return Err(io::Error::other(format!("the container has no registry ({result:#x})")));
        }
        let name = wide("FlashInjector".as_ref());
        let mut key: HKEY = null_mut();
        let created = RegCreateKeyExW(
            own,
            name.as_ptr(),
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_ALL_ACCESS,
            null(),
            &mut key,
            null_mut(),
        );
        RegCloseKey(own);
        check(created)?;
        check(RegOverridePredefKey(HKEY_CURRENT_USER, key))
    }
}

type OpenFile = unsafe extern "system" fn(
    *const u16,
    u32,
    u32,
    *const SECURITY_ATTRIBUTES,
    u32,
    u32,
    HANDLE,
) -> HANDLE;

/// `CreateFileW` as .NET sees it in a contained process: Silverlight's
/// developer resource files do not exist.
unsafe extern "system" fn open_without_developer_resources(
    name: *const u16,
    access: u32,
    share: u32,
    security: *const SECURITY_ATTRIBUTES,
    disposition: u32,
    flags: u32,
    template: HANDLE,
) -> HANDLE {
    unsafe {
        if !name.is_null() {
            let length = (0..).take_while(|&i| *name.add(i) != 0).count();
            let name = String::from_utf16_lossy(std::slice::from_raw_parts(name, length));
            if name.to_ascii_lowercase().ends_with(".debug.resources.dll") {
                SetLastError(ERROR_FILE_NOT_FOUND);
                return INVALID_HANDLE_VALUE;
            }
        }
        CreateFileW(name, access, share, security, disposition, flags, template)
    }
}

/// The Developer version of Silverlight reads the text of .NET's errors from
/// `*.debug.resources.dll`. Loading those is refused inside a container, which
/// halts any compiled app, so report them as missing: .NET then uses the text
/// built into it, as the ordinary version of Silverlight does.
pub fn hide_developer_resources(plugin: &Path) -> io::Result<()> {
    let runtime = plugin.with_file_name("coreclr.dll");
    if !runtime.with_file_name("mscorrc.debug.dll").exists() {
        return Ok(()); // the ordinary version
    }
    let runtime = wide(runtime.as_os_str());
    unsafe {
        // Loaded ahead of the plugin, which then finds it already patched.
        let module = LoadLibraryExW(runtime.as_ptr(), null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH);
        if module.is_null() {
            return Err(io::Error::last_os_error());
        }
        let targets = imports_of(c"CreateFileW");
        if replace_imports(module.cast(), &targets, open_without_developer_resources as OpenFile as usize)? == 0 {
            return Err(io::Error::other("Silverlight's runtime could not be adjusted"));
        }
    }
    Ok(())
}

/// `GetVolumeInformationW` as NPAPI Flash sees it in a container, which may
/// not open the root of the drive: ask through a folder of its own instead.
unsafe extern "system" fn volume_information(
    root: *const u16,
    name: *mut u16,
    name_length: u32,
    serial: *mut u32,
    component_length: *mut u32,
    flags: *mut u32,
    system: *mut u16,
    system_length: u32,
) -> i32 {
    unsafe {
        let answered = GetVolumeInformationW(
            root, name, name_length, serial, component_length, flags, system, system_length,
        );
        if answered != FALSE || GetLastError() != ERROR_ACCESS_DENIED || root.is_null() {
            return answered;
        }
        // Only for the drive that the folder is on.
        let folder = std::env::var_os("APPDATA").map(|f| wide(&f)).filter(|f| {
            (0..2).all(|i| f.len() > i && (*root.add(i) as u8).eq_ignore_ascii_case(&(f[i] as u8)))
        });
        let Some(folder) = folder else {
            SetLastError(ERROR_ACCESS_DENIED);
            return FALSE;
        };
        let handle = CreateFileW(
            folder.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return FALSE;
        }
        let answered = GetVolumeInformationByHandleW(
            handle, name, name_length, serial, component_length, flags, system, system_length,
        );
        CloseHandle(handle);
        answered
    }
}

/// Whether `folder` is one of those on the way down to the `APPDATA` folder.
fn leads_to_app_data(folder: &str) -> bool {
    let folder = format!("{}\\", folder.trim_end_matches('\\')).to_ascii_lowercase();
    std::env::var("APPDATA")
        .is_ok_and(|own| format!("{own}\\").to_ascii_lowercase().starts_with(&folder))
}

/// `GetFileAttributesW` as NPAPI Flash sees it in a container. Before saving it
/// checks each folder above its own, some of which are closed to a container.
/// They must exist, so say so.
unsafe extern "system" fn file_attributes(path: *const u16) -> u32 {
    unsafe {
        let answer = GetFileAttributesW(path);
        if answer != INVALID_FILE_ATTRIBUTES || GetLastError() != ERROR_ACCESS_DENIED || path.is_null() {
            return answer;
        }
        let length = (0..).take_while(|&i| *path.add(i) != 0).count();
        if leads_to_app_data(&String::from_utf16_lossy(std::slice::from_raw_parts(path, length))) {
            return FILE_ATTRIBUTE_DIRECTORY;
        }
        SetLastError(ERROR_ACCESS_DENIED);
        answer
    }
}

/// NPAPI Flash looks up the drive and the folders it saves in before saving
/// anything, and gives up when a container is refused. Call before the plugin
/// is loaded.
pub fn allow_saving(plugin: &Path) -> io::Result<()> {
    let plugin = wide(plugin.as_os_str());
    unsafe {
        // Loaded ahead of its use, which then finds it already patched.
        let module = LoadLibraryExW(plugin.as_ptr(), null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH);
        if module.is_null() {
            return Err(io::Error::last_os_error());
        }
        let targets = imports_of(c"GetVolumeInformationW");
        if replace_imports(module.cast(), &targets, volume_information as *const () as usize)? == 0 {
            return Err(io::Error::other("Flash could not be adjusted to save"));
        }
        let targets = imports_of(c"GetFileAttributesW");
        if replace_imports(module.cast(), &targets, file_attributes as *const () as usize)? == 0 {
            return Err(io::Error::other("Flash could not be adjusted to save"));
        }
    }
    Ok(())
}

/// The addresses an import of the system function `name` may lead to.
unsafe fn imports_of(name: &std::ffi::CStr) -> [usize; 2] {
    ["kernel32.dll", "kernelbase.dll"].map(|library| {
        let library = wide(library.as_ref());
        unsafe {
            GetProcAddress(GetModuleHandleW(library.as_ptr()), name.as_ptr().cast()).map_or(0, |f| f as usize)
        }
    })
}

/// Point every import of the loaded `module` that leads to one of `targets`
/// at `replacement`, and say how many there were.
unsafe fn replace_imports(module: *const u8, targets: &[usize], replacement: usize) -> io::Result<usize> {
    unsafe {
        let u32_at = |offset: usize| module.add(offset).cast::<u32>().read_unaligned() as usize;
        let optional = u32_at(0x3c) + 24;
        // The import table is the second data directory, after a header whose
        // length differs between 32 and 64 bits.
        let directories = if cfg!(target_pointer_width = "64") { 112 } else { 96 };
        let mut descriptor = u32_at(optional + directories + 8);
        let mut replaced = 0;
        while descriptor != 0 && u32_at(descriptor + 16) != 0 {
            let mut entry = module.add(u32_at(descriptor + 16)).cast::<usize>().cast_mut();
            while *entry != 0 {
                if targets.contains(&*entry) {
                    let size = mem::size_of::<usize>();
                    let mut old = 0;
                    if VirtualProtect(entry.cast(), size, PAGE_READWRITE, &mut old) == FALSE {
                        return Err(io::Error::last_os_error());
                    }
                    entry.write(replacement);
                    VirtualProtect(entry.cast(), size, old, &mut old);
                    replaced += 1;
                }
                entry = entry.add(1);
            }
            descriptor += 20;
        }
        Ok(replaced)
    }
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
    // A movie on disk stays where it is: it and the files next to it are
    // opened out here and handed in as it asks for them.
    let share = match first["url"].as_str().and_then(|u| url::Url::parse(u).ok()) {
        Some(url) if url.scheme() == "file" => {
            let path = url.to_file_path().map_err(|_| io::Error::other("bad file address"))?;
            Some(broker::Share::new(&path)?)
        }
        _ => None,
    };
    // Earlier versions left copies of opened movies here.
    let _ = fs::remove_dir_all(readable.join("files"));
    let host = stage(&host, &readable)?;

    std::env::set_var(MARKER, "1");
    std::env::set_var("FLASHINJECTOR_SANDBOX_HOME", &writable);
    ppapi_host::sandbox::copy_saves();

    let (their_input, mut to_child) = io::pipe()?;
    let (mut from_child, their_output) = io::pipe()?;
    let (their_input, their_output): (OwnedHandle, OwnedHandle) = (their_input.into(), their_output.into());
    let mut handles = vec![their_input, their_output];
    let mut asked = None;
    if share.is_some() {
        let (from_player, their_request) = io::pipe()?;
        let (their_answer, to_player) = io::pipe()?;
        let (request, answer): (OwnedHandle, OwnedHandle) = (their_request.into(), their_answer.into());
        std::env::set_var(
            broker::PIPES,
            format!("{}:{}", request.as_raw_handle() as usize, answer.as_raw_handle() as usize),
        );
        handles.extend([request, answer]);
        asked = Some((from_player, to_player));
    }
    let child = container.spawn(&host, &handles)?;
    // Keep none of the player's ends, so that its exit closes the pipes.
    drop(handles);
    if let (Some(share), Some((from_player, to_player))) = (share, asked) {
        let player = child.try_clone()?;
        std::thread::spawn(move || share.answer(from_player, to_player, &player));
    }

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

    /// Start `program` in the container, inheriting `inherited`: its standard
    /// input and output, then any others. It may use the network, though not
    /// reach this computer's own addresses.
    fn spawn(&self, program: &Path, inherited: &[OwnedHandle]) -> io::Result<OwnedHandle> {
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

            let handles: Vec<HANDLE> = inherited.iter().map(|h| h.as_raw_handle() as HANDLE).collect();
            for &handle in &handles {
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
                || !set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, handles.as_ptr().cast(), mem::size_of_val(handles.as_slice()))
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
        let handles = [their_input, their_output];
        let child = container.spawn(&probe, &handles);
        drop(handles);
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
