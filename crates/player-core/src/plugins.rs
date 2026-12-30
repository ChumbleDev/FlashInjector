//! Finding installed Flash plugins and reading their version and architecture.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// A Flash plugin DLL found on this machine.
#[derive(Debug, Clone)]
pub struct PluginInfo {
    pub path: PathBuf,
    /// `"ppapi"` or `"npapi"`.
    pub api: &'static str,
    /// Dotted file version, or empty if the DLL carries none.
    pub version: String,
    /// `"x64"`, `"x86"`, `"arm64"` or `"unknown"`.
    pub arch: &'static str,
    /// Whether it can be loaded, here or by the 32-bit host.
    pub usable: bool,
}

const HOST_ARCH: &str = if cfg!(target_arch = "x86_64") {
    "x64"
} else if cfg!(target_arch = "aarch64") {
    "arm64"
} else {
    "x86"
};

/// The CPU architecture a Windows DLL or EXE was built for.
pub fn pe_arch(path: &Path) -> Option<&'static str> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut offset = [0u8; 4];
    file.seek(SeekFrom::Start(0x3c)).ok()?;
    file.read_exact(&mut offset).ok()?;
    // "PE\0\0" signature, then the machine field.
    let mut header = [0u8; 6];
    file.seek(SeekFrom::Start(u32::from_le_bytes(offset).into())).ok()?;
    file.read_exact(&mut header).ok()?;
    if &header[..4] != b"PE\0\0" {
        return None;
    }
    Some(match u16::from_le_bytes([header[4], header[5]]) {
        0x8664 => "x64",
        0x014c => "x86",
        0xaa64 => "arm64",
        _ => "unknown",
    })
}

/// Reads the version from the DLL's `VS_FIXEDFILEINFO` resource.
fn file_version(path: &Path) -> Option<String> {
    let data = std::fs::read(path).ok()?;
    // Signature 0xFEEF04BD followed by the structure version 1.0.
    let marker = [0xbd, 0x04, 0xef, 0xfe, 0x00, 0x00, 0x01, 0x00];
    let at = data.windows(marker.len()).position(|w| w == marker)?;
    let word = |o: usize| -> Option<u16> {
        Some(u16::from_le_bytes(data.get(at + o..at + o + 2)?.try_into().ok()?))
    };
    Some(format!("{}.{}.{}.{}", word(10)?, word(8)?, word(14)?, word(12)?))
}

/// True if `path` is a local DLL built for the architecture of this process.
/// Network paths are refused: loading a DLL runs its code.
pub fn is_loadable(path: &Path) -> bool {
    if cfg!(not(windows)) {
        return path.exists();
    }
    !is_network(path) && pe_arch(path) == Some(HOST_ARCH)
}

fn is_network(path: &Path) -> bool {
    let text = path.to_string_lossy();
    text.starts_with(r"\\") && !text.starts_with(r"\\?\") || text.starts_with("//")
}

/// The 32-bit host next to this program, if this is the 64-bit one and `path`
/// is a local 32-bit DLL.
pub fn helper_for(path: &Path) -> Option<PathBuf> {
    if !cfg!(all(windows, target_arch = "x86_64")) || is_network(path) || pe_arch(path) != Some("x86") {
        return None;
    }
    let helper = std::env::current_exe().ok()?.with_file_name("flash-player-host32.exe");
    helper.is_file().then_some(helper)
}

fn search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(windir) = std::env::var_os("WINDIR") {
        for system in ["System32", "SysWOW64"] {
            dirs.push(Path::new(&windir).join(system).join("Macromed").join("Flash"));
        }
    }
    // Users drop extra versions here.
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        dirs.push(Path::new(&local).join("FlashInjector").join("plugins"));
    }
    dirs
}

/// Every Flash plugin DLL found, newest first.
pub fn list_installed() -> Vec<PluginInfo> {
    let mut found = Vec::new();
    for dir in search_dirs() {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for path in entries.flatten().map(|e| e.path()) {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let api = if !name.ends_with(".dll") {
                continue;
            } else if name.starts_with("pepflashplayer") {
                "ppapi"
            } else if name.starts_with("npswf") {
                "npapi"
            } else {
                continue;
            };
            let arch = pe_arch(&path).unwrap_or("unknown");
            found.push(PluginInfo {
                usable: (api == "ppapi" || cfg!(windows))
                    && (is_loadable(&path) || helper_for(&path).is_some()),
                version: file_version(&path).unwrap_or_default(),
                api,
                arch,
                path,
            });
        }
    }
    found.sort_by_key(|p| std::cmp::Reverse(version_key(&p.version)));
    found
}

/// The newest installed Silverlight plugin this program can run, with its
/// version and architecture. The 64-bit build is preferred.
pub fn silverlight() -> Option<PluginInfo> {
    let mut found = Vec::new();
    for root in ["ProgramW6432", "ProgramFiles(x86)", "ProgramFiles"] {
        let Some(root) = std::env::var_os(root) else { continue };
        let Ok(entries) = std::fs::read_dir(Path::new(&root).join("Microsoft Silverlight")) else {
            continue;
        };
        for path in entries.flatten().map(|e| e.path().join("npctrl.dll")) {
            if path.is_file() && (is_loadable(&path) || helper_for(&path).is_some()) {
                found.push(PluginInfo {
                    version: file_version(&path).unwrap_or_default(),
                    api: "npapi",
                    arch: pe_arch(&path).unwrap_or("unknown"),
                    usable: true,
                    path,
                });
            }
        }
    }
    found.into_iter().max_by_key(|p| (p.arch == "x64", version_key(&p.version)))
}

/// Whether a MIME type names Silverlight content.
pub fn is_silverlight(mime: &str) -> bool {
    mime.to_ascii_lowercase().starts_with("application/x-silverlight")
}

fn version_key(version: &str) -> Vec<u32> {
    version.split('.').map(|part| part.parse().unwrap_or(0)).collect()
}

/// Whether the file name marks an NPAPI plugin, such as `NPSWF64.dll`.
pub fn is_npapi(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().starts_with("np"))
}

/// The newest installed PPAPI plugin this process can load. NPAPI support is
/// experimental, so it is only used when chosen.
pub fn newest_usable() -> Option<PathBuf> {
    list_installed().into_iter().find(|p| p.usable && p.api == "ppapi" && p.arch == HOST_ARCH).map(|p| p.path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loadable_means_matching_architecture() {
        assert!(!is_loadable(Path::new("Cargo.toml")));
        assert!(!is_loadable(Path::new(r"\\server\share\pepflashplayer.dll")));
        if cfg!(windows) {
            assert!(is_loadable(&std::env::current_exe().unwrap()));
        }
    }

    #[test]
    fn versions_sort_numerically() {
        assert!(version_key("34.0.0.330") > version_key("34.0.0.92"));
    }
}
