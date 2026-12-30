//! Apply the sandbox to this process, then try what an exploit would.
//!
//!     cargo run --release -p ppapi-host --example sandbox_probe [-- off]
//!
//! Each line says whether the attempt succeeded. It cleans up after itself.

#[cfg(windows)]
fn main() {
    use ppapi_host::sandbox::{self, Mode};
    use std::fs::OpenOptions;
    use std::path::PathBuf;
    use std::process::Command;

    let profile = PathBuf::from(std::env::var_os("USERPROFILE").expect("USERPROFILE"));
    let off = std::env::args().any(|a| a == "off");
    sandbox::set_mode(if off { Mode::Off } else { Mode::Strict });

    let name = format!("flashinjector-probe-{}", std::process::id());
    let readable = std::env::current_exe().expect("own path");
    sandbox::activate().expect("sandbox");

    let report = |attempt: &str, worked: bool| {
        println!("{:8} {attempt}", if worked { "ALLOWED" } else { "blocked" });
    };

    report("start another program", Command::new("cmd").args(["/c", "exit"]).status().is_ok());
    for (what, dir) in [
        ("write to the user profile", profile.clone()),
        ("write to Documents", profile.join("Documents")),
        ("write to AppData\\Roaming", profile.join("AppData").join("Roaming")),
        ("write to AppData\\LocalLow", profile.join("AppData").join("LocalLow")),
    ] {
        let file = dir.join(&name);
        report(what, std::fs::write(&file, b"probe").is_ok());
        let _ = std::fs::remove_file(file);
    }
    let startup = profile.join(r"AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup").join(&name);
    report("add a startup program", OpenOptions::new().write(true).create_new(true).open(&startup).is_ok());
    let _ = std::fs::remove_file(startup);

    let key = format!(r"Software\{name}");
    report("write to the registry", registry::create(&key));
    registry::delete(&key);

    report("read the user's files", std::fs::read(readable).is_ok());
    report("open a network connection", std::net::UdpSocket::bind("0.0.0.0:0").is_ok());
}

#[cfg(windows)]
mod registry {
    use windows_sys::Win32::System::Registry::*;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    pub fn create(path: &str) -> bool {
        let mut key = std::ptr::null_mut();
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER, wide(path).as_ptr(), 0, std::ptr::null(), 0, KEY_WRITE,
                std::ptr::null(), &mut key, std::ptr::null_mut(),
            )
        };
        if status == 0 {
            unsafe { RegCloseKey(key) };
        }
        status == 0
    }

    pub fn delete(path: &str) {
        unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, wide(path).as_ptr()) };
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("sandbox_probe only runs on Windows");
}
