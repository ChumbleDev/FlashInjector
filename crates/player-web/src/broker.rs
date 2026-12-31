//! Lets a contained player read the movie it opened and the files next to it.
//!
//! The player asks by path over a pipe. The player outside the container opens
//! the file if it may be shared, and duplicates the read-only handle into it.

use std::fs::{self, File};
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// Names the contained player's ends of the two pipes.
pub const PIPES: &str = "FLASHINJECTOR_BROKER";
const LONGEST_PATH: u32 = 128 * 1024;

/// What a contained player may read from the user's disk.
pub struct Share {
    /// The movie and its folder, as named and as they really are.
    movie: [String; 2],
    folder: Option<[String; 2]>,
}

impl Share {
    /// Share `movie`, and everything in its folder and below. A folder that
    /// holds the user's things in general, such as Downloads, is not shared:
    /// only the movie is.
    pub fn new(movie: &Path) -> io::Result<Self> {
        let named = std::path::absolute(movie)?;
        let real = fs::canonicalize(&named)?;
        let profile = std::env::var_os("USERPROFILE").and_then(|p| fs::canonicalize(p).ok());
        let temp = fs::canonicalize(std::env::temp_dir()).ok();
        let folder = match (named.parent(), real.parent()) {
            (Some(named), Some(real)) if !is_personal(real, profile.as_deref(), temp.as_deref()) => {
                Some([plain(named), plain(real)])
            }
            _ => None,
        };
        Ok(Share { movie: [plain(&named), plain(&real)], folder })
    }

    fn covers(&self, path: &str, which: usize) -> bool {
        path == self.movie[which]
            || self.folder.as_ref().is_some_and(|folder| {
                path.strip_prefix(&folder[which]).is_some_and(|rest| rest.starts_with('\\'))
            })
    }

    fn open(&self, asked: &str) -> io::Result<File> {
        let refused = || io::Error::from(io::ErrorKind::PermissionDenied);
        // Judge the name before touching it: merely looking at a path on
        // another computer would send it the user's Windows credentials.
        let named = std::path::absolute(asked)?;
        if !self.covers(&plain(&named), 0) {
            return Err(refused());
        }
        // Then where it really leads, in case it is a link out of the folder.
        let real = fs::canonicalize(named)?;
        if !self.covers(&plain(&real), 1) {
            return Err(refused());
        }
        let file = File::open(real)?;
        if !file.metadata()?.is_file() {
            return Err(refused());
        }
        Ok(file)
    }

    /// Answer the contained `player` until it exits.
    pub fn answer(self, mut from: PipeReader, mut to: PipeWriter, player: &OwnedHandle) {
        let mut ask = || -> io::Result<()> {
            let mut length = [0; 4];
            from.read_exact(&mut length)?;
            let length = u32::from_le_bytes(length);
            if length > LONGEST_PATH {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut path = vec![0; length as usize];
            from.read_exact(&mut path)?;
            let mut theirs: HANDLE = std::ptr::null_mut();
            if let Ok(file) = self.open(&String::from_utf8_lossy(&path)) {
                unsafe {
                    DuplicateHandle(
                        GetCurrentProcess(),
                        file.as_raw_handle() as HANDLE,
                        player.as_raw_handle() as HANDLE,
                        &mut theirs,
                        0,
                        0,
                        DUPLICATE_SAME_ACCESS,
                    );
                }
            }
            // Zero means no.
            to.write_all(&(theirs as u64).to_le_bytes())
        };
        while ask().is_ok() {}
    }
}

/// Whether `folder` holds far more than one movie's files.
fn is_personal(folder: &Path, profile: Option<&Path>, temp: Option<&Path>) -> bool {
    // A whole drive or network share.
    if folder.parent().is_none() {
        return true;
    }
    let folder = PathBuf::from(plain(folder));
    if temp.is_some_and(|temp| folder == Path::new(&plain(temp))) {
        return true;
    }
    let Some(profile) = profile.map(|p| PathBuf::from(plain(p))) else {
        return false;
    };
    // The profile itself, or anything that contains it.
    if profile.starts_with(&folder) {
        return true;
    }
    let Ok(inside) = folder.strip_prefix(&profile) else {
        return false;
    };
    let inside: Vec<_> = inside.components().filter_map(|c| match c {
        Component::Normal(name) => name.to_str(),
        _ => None,
    }).collect();
    let usual = |name: &str| ["desktop", "documents", "downloads", "pictures", "videos", "music"].contains(&name);
    match inside[..] {
        [name] => usual(name) || name == "appdata" || name.starts_with("onedrive"),
        [parent, name] => parent == "appdata" || parent.starts_with("onedrive") && usual(name),
        _ => false,
    }
}

/// A path in one form for comparing: lower case, without the `\\?\` prefix.
fn plain(path: &Path) -> String {
    let path = path.to_string_lossy().to_lowercase();
    let path = match path.strip_prefix(r"\\?\unc\") {
        Some(rest) => format!(r"\\{rest}"),
        None => path.strip_prefix(r"\\?\").unwrap_or(&path).to_string(),
    };
    path.trim_end_matches('\\').to_string()
}

static ASKING: OnceLock<Mutex<(File, File)>> = OnceLock::new();

/// In the contained player: ask outside for local files it cannot open.
pub fn connect() {
    let Ok(pipes) = std::env::var(PIPES) else { return };
    let Some((request, answer)) = pipes.split_once(':') else { return };
    let (Ok(request), Ok(answer)) = (request.parse::<usize>(), answer.parse::<usize>()) else { return };
    // Inherited for this and nothing else.
    let pipes = unsafe { (File::from_raw_handle(request as _), File::from_raw_handle(answer as _)) };
    if ASKING.set(Mutex::new(pipes)).is_ok() {
        let _ = ppapi_host::interfaces::url_loader::LOCAL_OPENER.set(open);
    }
}

fn open(path: &str) -> io::Result<File> {
    let pipes = ASKING.get().ok_or(io::ErrorKind::NotConnected)?;
    let mut pipes = pipes.lock().map_err(|_| io::ErrorKind::BrokenPipe)?;
    let (request, answer) = &mut *pipes;
    request.write_all(&(path.len() as u32).to_le_bytes())?;
    request.write_all(path.as_bytes())?;
    let mut handle = [0; 8];
    answer.read_exact(&mut handle)?;
    match u64::from_le_bytes(handle) {
        0 => Err(io::ErrorKind::PermissionDenied.into()),
        handle => Ok(unsafe { File::from_raw_handle(handle as usize as _) }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_movies_folder_is_shared() {
        let root = std::env::temp_dir().join(format!("flashinjector-share-{}", std::process::id()));
        let game = root.join("game");
        fs::create_dir_all(game.join("levels")).unwrap();
        fs::create_dir_all(root.join("game2")).unwrap();
        for file in ["game/main.swf", "game/levels/one.swf", "game2/other.swf", "secret.txt"] {
            fs::write(root.join(file), file).unwrap();
        }
        let share = Share::new(&game.join("main.swf")).unwrap();
        let may = |path: PathBuf| share.open(path.to_str().unwrap()).is_ok();

        assert!(may(game.join("main.swf")));
        assert!(may(game.join("levels/one.swf")));
        assert!(may(PathBuf::from(game.join("LEVELS/One.swf").to_string_lossy().replace('\\', "/"))));
        assert!(!may(root.join("secret.txt")));
        assert!(!may(game.join(r"..\secret.txt")));
        assert!(!may(root.join("game2/other.swf")), "a folder that only starts the same");
        assert!(!may(game.join("levels")), "a folder is not a file");
        assert!(!may(PathBuf::from(r"\\localhost\c$\Windows\win.ini")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn general_folders_are_not_shared() {
        let profile = Path::new(r"C:\Users\someone");
        let temp = Path::new(r"C:\Users\someone\AppData\Local\Temp");
        let personal = |folder: &str| is_personal(Path::new(folder), Some(profile), Some(temp));
        for folder in [
            r"C:\",
            r"D:\",
            r"C:\Users",
            r"C:\Users\someone",
            r"C:\Users\Someone\Downloads",
            r"C:\Users\someone\OneDrive\Documents",
            r"C:\Users\someone\AppData\Roaming",
            r"C:\Users\someone\AppData\Local\Temp",
        ] {
            assert!(personal(folder), "{folder}");
        }
        for folder in [
            r"D:\Games",
            r"C:\Users\someone\Downloads\game",
            r"C:\Users\someone\Games",
            r"C:\Users\someone\AppData\Local\Temp\FlashInjector",
        ] {
            assert!(!personal(folder), "{folder}");
        }
    }
}
