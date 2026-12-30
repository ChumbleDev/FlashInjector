//! Process sandbox for restricting capabilities after the Flash plugin is loaded.
//!
//! ## Linux (seccomp-BPF)
//!
//! Once activated, this blocks:
//! - `execve` / `execveat` - prevents spawning child processes
//! - `mmap` with `PROT_EXEC` - prevents mapping new executable memory (blocks `dlopen`)
//! - `memfd_create` - prevents creating anonymous executable files
//!
//! Note: `mprotect` with `PROT_EXEC` is intentionally **allowed** so that Flash's
//! AVM2 JIT compiler can transition RW pages to RX (W^X pattern).
//!
//! ## Windows (Job Objects + mitigation policies)
//!
//! Once activated, this blocks:
//! - Child process creation via a Job Object with `ActiveProcessLimit = 1`
//! - Child process creation at kernel level via `ProcessChildProcessPolicy`
//!   (defense-in-depth, requires Windows 10 1709+)
//!
//! [`Policy`] can add, for processes that run untrusted content:
//! - Low integrity, so nothing owned by the user can be written and no normal
//!   process can be opened or sent input
//! - No DLLs from the network or from files a low-integrity process wrote
//! - No injected extension DLLs, and Job Object limits on the user interface
//!
//! It does **not** stop code from reading the user's files or using the
//! network. That needs an AppContainer.

use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(target_os = "linux")]
mod inner {
    use std::io;

    // -----------------------------------------------------------------------
    // Constants from <linux/seccomp.h>, <linux/filter.h>, <linux/bpf_common.h>,
    // <linux/audit.h>, and <asm/unistd_64.h>.
    // -----------------------------------------------------------------------

    const SECCOMP_SET_MODE_FILTER: libc::c_uint = 1;

    const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
    const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;

    // BPF instruction classes and modifiers
    const BPF_LD: u16 = 0x00;
    const BPF_JMP: u16 = 0x05;
    const BPF_RET: u16 = 0x06;
    const BPF_W: u16 = 0x00;
    const BPF_ABS: u16 = 0x20;
    const BPF_JEQ: u16 = 0x10;
    const BPF_K: u16 = 0x00;
    const BPF_AND: u16 = 0x50;
    const BPF_ALU: u16 = 0x04;

    // Offsets into seccomp_data  (see <linux/seccomp.h>)
    const SECCOMP_DATA_NR: u32 = 0; // offsetof(struct seccomp_data, nr)
    const SECCOMP_DATA_ARCH: u32 = 4; // offsetof(struct seccomp_data, arch)
    // args[N] starts at offset 16; each arg is u64 (8 bytes)
    const SECCOMP_DATA_ARG_OFFSET: u32 = 16;

    // Architecture audit value for x86-64
    const AUDIT_ARCH_X86_64: u32 = 0xC000_003E;

    // Syscall numbers (x86-64)
    const SYS_MMAP: u32 = 9;
    const SYS_EXECVE: u32 = 59;
    const SYS_EXECVEAT: u32 = 322;
    const SYS_MEMFD_CREATE: u32 = 319;

    // mmap prot arg is arg index 2; mprotect prot arg is arg index 2
    const PROT_EXEC: u32 = 0x4;

    /// A single BPF instruction (matches `struct sock_filter`).
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SockFilter {
        code: u16,
        jt: u8,
        jf: u8,
        k: u32,
    }

    impl SockFilter {
        const fn new(code: u16, jt: u8, jf: u8, k: u32) -> Self {
            Self { code, jt, jf, k }
        }
    }

    /// BPF program header (matches `struct sock_fprog`).
    #[repr(C)]
    struct SockFprog {
        len: libc::c_ushort,
        filter: *const SockFilter,
    }

    // Helper constructors for readability
    const fn bpf_stmt(code: u16, k: u32) -> SockFilter {
        SockFilter::new(code, 0, 0, k)
    }
    const fn bpf_jump(code: u16, k: u32, jt: u8, jf: u8) -> SockFilter {
        SockFilter::new(code, jt, jf, k)
    }

    /// Low 16 bits of the return value encode errno.
    const fn seccomp_ret_errno(errno: u32) -> u32 {
        SECCOMP_RET_ERRNO | (errno & 0xFFFF)
    }

    /// Activate the seccomp-BPF sandbox.
    ///
    /// Returns `Ok(())` on success or an `io::Error` if seccomp installation fails.
    pub fn activate(_policy: super::Policy) -> io::Result<()> {
        // We must be on x86-64. Other arches would need different syscall numbers.
        #[cfg(not(target_arch = "x86_64"))]
        compile_error!("seccomp sandbox currently only supports x86-64");

        let eperm = seccomp_ret_errno(libc::EPERM as u32);

        // arg2 (prot) is at offset 16 + 2*8 = 32 in seccomp_data (low 32 bits)
        let arg2_lo_offset = SECCOMP_DATA_ARG_OFFSET + 2 * 8;

        // BPF filter program.
        //
        // The logic is:
        //   1. Verify architecture is x86-64 (kill otherwise)
        //   2. Load syscall number
        //   3. If execve or execveat or memfd_create → EPERM
        //   4. If mmap → check arg2 for PROT_EXEC → EPERM
        //   5. If mprotect → check arg2 for PROT_EXEC → EPERM
        //   6. Otherwise → ALLOW
        #[rustfmt::skip]
        let filter: &[SockFilter] = &[
            // [0] Load architecture
            bpf_stmt(BPF_LD | BPF_W | BPF_ABS, SECCOMP_DATA_ARCH),
            // [1] Check x86-64; if not, kill
            bpf_jump(BPF_JMP | BPF_JEQ | BPF_K, AUDIT_ARCH_X86_64, 1, 0),
            // [2] Wrong arch → EPERM (safe fallback)
            bpf_stmt(BPF_RET | BPF_K, eperm),

            // [3] Load syscall number
            bpf_stmt(BPF_LD | BPF_W | BPF_ABS, SECCOMP_DATA_NR),

            // [4] execve? → block
            bpf_jump(BPF_JMP | BPF_JEQ | BPF_K, SYS_EXECVE, 0, 1),
            // [5] → EPERM
            bpf_stmt(BPF_RET | BPF_K, eperm),

            // [6] execveat? → block
            bpf_jump(BPF_JMP | BPF_JEQ | BPF_K, SYS_EXECVEAT, 0, 1),
            // [7] → EPERM
            bpf_stmt(BPF_RET | BPF_K, eperm),

            // [8] memfd_create? → block
            bpf_jump(BPF_JMP | BPF_JEQ | BPF_K, SYS_MEMFD_CREATE, 0, 1),
            // [9] → EPERM
            bpf_stmt(BPF_RET | BPF_K, eperm),

            // [10] mmap? → check PROT_EXEC in arg2
            bpf_jump(BPF_JMP | BPF_JEQ | BPF_K, SYS_MMAP, 0, 4),
            // [11] Load prot argument (arg index 2, low 32 bits)
            bpf_stmt(BPF_LD | BPF_W | BPF_ABS, arg2_lo_offset),
            // [12] Mask with PROT_EXEC
            bpf_stmt(BPF_ALU | BPF_AND | BPF_K, PROT_EXEC),
            // [13] If result is non-zero (PROT_EXEC set) → block
            bpf_jump(BPF_JMP | BPF_JEQ | BPF_K, 0, 1, 0),
            // [14] → EPERM
            bpf_stmt(BPF_RET | BPF_K, eperm),

            // [15] Allow everything else
            bpf_stmt(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
        ];

        let prog = SockFprog {
            len: filter.len() as libc::c_ushort,
            filter: filter.as_ptr(),
        };

        // Allow ourselves to install a seccomp filter without being root.
        // PR_SET_NO_NEW_PRIVS is required before SECCOMP_SET_MODE_FILTER.
        let ret = unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
        if ret != 0 {
            return Err(io::Error::last_os_error());
        }

        let ret = unsafe {
            libc::syscall(
                libc::SYS_seccomp,
                SECCOMP_SET_MODE_FILTER,
                0u32,
                &prog as *const SockFprog,
            )
        };
        if ret != 0 {
            return Err(io::Error::last_os_error());
        }

        tracing::info!("seccomp sandbox activated - execve, mmap(PROT_EXEC), memfd_create blocked (mprotect PROT_EXEC allowed for JIT)");
        Ok(())
    }
}

#[cfg(target_os = "windows")]
mod inner {
    use super::Policy;
    use std::io;
    use std::mem;
    use std::ptr;

    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, LocalFree, FALSE, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;
    use windows_sys::Win32::Security::{
        GetLengthSid, SetTokenInformation, TokenIntegrityLevel, SECURITY_ATTRIBUTES,
        SID_AND_ATTRIBUTES, TOKEN_ADJUST_DEFAULT, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_BASIC_LIMIT_INFORMATION,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
        JobObjectBasicUIRestrictions, JOBOBJECT_BASIC_UI_RESTRICTIONS,
        JOB_OBJECT_UILIMIT_DESKTOP, JOB_OBJECT_UILIMIT_DISPLAYSETTINGS,
        JOB_OBJECT_UILIMIT_EXITWINDOWS, JOB_OBJECT_UILIMIT_HANDLES,
        JOB_OBJECT_UILIMIT_READCLIPBOARD, JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcessToken, ProcessExtensionPointDisablePolicy,
        ProcessImageLoadPolicy, SetProcessMitigationPolicy, PROCESS_MITIGATION_POLICY,
    };

    /// Create a Job Object that limits the current process to a single active
    /// process (itself), effectively preventing any child process creation.
    fn apply_job_object_sandbox() -> io::Result<()> {
        unsafe {
            // Create an anonymous Job Object.
            let job: HANDLE = CreateJobObjectW(ptr::null::<SECURITY_ATTRIBUTES>(), ptr::null());
            if job.is_null() || job == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }

            // Configure: limit active process count to 1 (only this process).
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = mem::zeroed();
            info.BasicLimitInformation = JOBOBJECT_BASIC_LIMIT_INFORMATION {
                LimitFlags: JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
                ActiveProcessLimit: 1,
                ..mem::zeroed()
            };

            let ret: i32 = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ret == FALSE {
                let err = io::Error::last_os_error();
                CloseHandle(job);
                return Err(err);
            }

            // Assign the current process to the job.  If the process is already
            // in a job that doesn't allow breakaway, this can fail on older
            // Windows (pre-8); Windows 8+ supports nested jobs.
            let ret: i32 = AssignProcessToJobObject(job, GetCurrentProcess());
            if ret == FALSE {
                let err = io::Error::last_os_error();
                CloseHandle(job);
                return Err(err);
            }

            // Intentionally leak `job` - the Job Object must remain alive for
            // the lifetime of the process to keep the restriction active.
            // Closing it would remove the limits.

            tracing::info!("Job Object sandbox active - child process creation blocked");
            Ok(())
        }
    }

    /// Apply process mitigation policies via `SetProcessMitigationPolicy`.
    ///
    /// - `ProcessChildProcessPolicy`: tells the kernel to block child process
    ///   creation at the process level (defense-in-depth alongside the Job Object).
    fn apply_mitigation_policies() -> io::Result<()> {
        use windows_sys::Win32::System::Threading::ProcessChildProcessPolicy;

        // --- Block child processes (defense-in-depth) ---
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct PROCESS_CHILD_PROCESS_POLICY {
            flags: u32,
        }

        const PROCESS_CHILD_PROCESS_POLICY_NO_CHILD: u32 = 0x1;

        let child_policy = PROCESS_CHILD_PROCESS_POLICY {
            flags: PROCESS_CHILD_PROCESS_POLICY_NO_CHILD,
        };

        let ret: i32 = unsafe {
            SetProcessMitigationPolicy(
                ProcessChildProcessPolicy,
                &child_policy as *const _ as *const _,
                mem::size_of::<PROCESS_CHILD_PROCESS_POLICY>(),
            )
        };

        if ret == FALSE {
            // This policy requires Windows 10 1709+.  Log but don't fail -
            // the Job Object already provides the primary restriction.
            let code = unsafe { GetLastError() };
            tracing::warn!(
                "SetProcessMitigationPolicy(ProcessChildProcessPolicy) failed \
                 (error {}); Job Object restriction still active",
                code,
            );
        } else {
            tracing::info!("ProcessChildProcessPolicy active - child process creation blocked at kernel level");
        }

        Ok(())
    }

    /// Where a low-integrity process may write: `LocalLow\FlashInjector`.
    pub fn low_dir() -> Option<std::path::PathBuf> {
        static DIR: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
        DIR.get_or_init(|| {
            // Set by the launcher of a contained player, whose own view of
            // the profile may differ.
            if let Some(dir) = std::env::var_os("FLASHINJECTOR_SANDBOX_HOME") {
                return Some(dir.into());
            }
            let profile = std::env::var_os("USERPROFILE")?;
            Some(std::path::Path::new(&profile).join("AppData").join("LocalLow").join("FlashInjector"))
        })
        .clone()
    }

    /// Keep the plugin's temporary files where it can still write them.
    fn move_temp() -> io::Result<()> {
        let temp = low_dir()
            .ok_or_else(|| io::Error::other("USERPROFILE is not set"))?
            .join("Temp");
        std::fs::create_dir_all(&temp)?;
        std::env::set_var("TEMP", &temp);
        std::env::set_var("TMP", &temp);
        Ok(())
    }

    /// Limits that are worth having but that Windows refuses in some nested
    /// jobs, so failing to set them is not fatal.
    fn limit_user_interface(policy: Policy) {
        unsafe {
            let job: HANDLE = CreateJobObjectW(ptr::null::<SECURITY_ATTRIBUTES>(), ptr::null());
            if job.is_null() {
                return;
            }
            let mut limits = JOBOBJECT_BASIC_UI_RESTRICTIONS {
                UIRestrictionsClass: JOB_OBJECT_UILIMIT_DESKTOP
                    | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
                    | JOB_OBJECT_UILIMIT_EXITWINDOWS
                    | JOB_OBJECT_UILIMIT_HANDLES
                    | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS,
            };
            if !policy.changes {
                limits.UIRestrictionsClass = 0;
            }
            if policy.clipboard {
                limits.UIRestrictionsClass |= JOB_OBJECT_UILIMIT_READCLIPBOARD;
            }
            let set = SetInformationJobObject(
                job,
                JobObjectBasicUIRestrictions,
                &limits as *const _ as *const _,
                mem::size_of_val(&limits) as u32,
            ) != FALSE
                && AssignProcessToJobObject(job, GetCurrentProcess()) != FALSE;
            if !set {
                tracing::warn!("UI limits not applied: {}", io::Error::last_os_error());
                CloseHandle(job);
            }
            // Otherwise the job must stay open for as long as the process.
        }
    }

    fn mitigate(policy: PROCESS_MITIGATION_POLICY, flags: u32) -> io::Result<()> {
        let ok = unsafe {
            SetProcessMitigationPolicy(policy, &flags as *const u32 as *const _, mem::size_of::<u32>())
        };
        if ok == FALSE {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// Drop this process to low integrity. There is no way back.
    fn lower_integrity() -> io::Result<()> {
        const SE_GROUP_INTEGRITY: u32 = 0x20;
        let low: Vec<u16> = "S-1-16-4096\0".encode_utf16().collect();
        unsafe {
            let mut token: HANDLE = ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_DEFAULT | TOKEN_QUERY, &mut token) == FALSE {
                return Err(io::Error::last_os_error());
            }
            let mut sid = ptr::null_mut();
            let mut result = Ok(());
            if ConvertStringSidToSidW(low.as_ptr(), &mut sid) == FALSE {
                result = Err(io::Error::last_os_error());
            } else {
                let label = TOKEN_MANDATORY_LABEL {
                    Label: SID_AND_ATTRIBUTES { Sid: sid, Attributes: SE_GROUP_INTEGRITY },
                };
                let size = mem::size_of::<TOKEN_MANDATORY_LABEL>() as u32 + GetLengthSid(sid);
                if SetTokenInformation(token, TokenIntegrityLevel, &label as *const _ as *const _, size) == FALSE {
                    result = Err(io::Error::last_os_error());
                }
                LocalFree(sid);
            }
            CloseHandle(token);
            result
        }
    }

    /// Activate the Windows sandbox.
    ///
    /// 1. Creates a Job Object limiting active processes to 1 - blocks
    ///    `CreateProcess` and similar.
    /// 2. Sets `ProcessChildProcessPolicy` as defense-in-depth.
    /// 3. If asked, adds the restrictions listed at the top of this file.
    pub fn activate(policy: Policy) -> io::Result<()> {
        if policy.changes {
            move_temp()?;
        }
        if policy.programs {
            apply_job_object_sandbox()?;
            apply_mitigation_policies()?;
        }
        if policy.changes || policy.clipboard {
            limit_user_interface(policy);
        }
        if policy.changes {
            // Flags: no remote images, no low-integrity images.
            mitigate(ProcessImageLoadPolicy, 0x1 | 0x2)?;
            mitigate(ProcessExtensionPointDisablePolicy, 0x1)?;
            lower_integrity()?;
        }

        tracing::info!("Windows sandbox activated ({policy:?})");
        Ok(())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
mod inner {
    use std::io;

    /// No-op on unsupported platforms.
    pub fn activate(_policy: super::Policy) -> io::Result<()> {
        tracing::warn!("sandbox is not supported on this platform; skipping");
        Ok(())
    }
}

/// What [`activate`] takes away from the process.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Policy {
    /// Starting other programs (and on Linux, the seccomp filter).
    pub programs: bool,
    /// Changing the user's files and registry, and controlling other
    /// programs. Windows only.
    pub changes: bool,
    /// Reading the clipboard. Windows only.
    pub clipboard: bool,
}

impl Policy {
    /// No restrictions, like the original plugins.
    pub const OFF: Self = Self { programs: false, changes: false, clipboard: false };
}

static PROGRAMS: AtomicBool = AtomicBool::new(true);
static CHANGES: AtomicBool = AtomicBool::new(false);
static CLIPBOARD: AtomicBool = AtomicBool::new(false);

/// Choose what [`activate`] does. Call before loading a plugin.
pub fn set_policy(policy: Policy) {
    PROGRAMS.store(policy.programs, Ordering::SeqCst);
    CHANGES.store(policy.changes, Ordering::SeqCst);
    CLIPBOARD.store(policy.clipboard, Ordering::SeqCst);
}

fn policy() -> Policy {
    Policy {
        programs: PROGRAMS.load(Ordering::SeqCst),
        changes: CHANGES.load(Ordering::SeqCst),
        clipboard: CLIPBOARD.load(Ordering::SeqCst),
    }
}

/// The directory to keep plugin data in while strictly sandboxed, or `None`
/// if the usual one will do.
pub fn data_home() -> Option<std::path::PathBuf> {
    #[cfg(target_os = "windows")]
    if policy().changes {
        return inner::low_dir();
    }
    None
}

/// NPAPI Flash keeps saved data under the user's profile, which a strictly
/// sandboxed process cannot write. Point the profile at a folder it can,
/// copying existing saves across once. Call after [`activate`] and before
/// loading the plugin.
pub fn redirect_flash_profile() -> std::io::Result<()> {
    let Some(low) = data_home() else {
        return Ok(());
    };
    let profile = low.join("Profile");
    let roaming = profile.join("AppData").join("Roaming");
    std::fs::create_dir_all(&roaming)?;
    if let Some(usual) = std::env::var_os("APPDATA").map(std::path::PathBuf::from) {
        let saves = std::path::Path::new("Macromedia").join("Flash Player");
        let (from, to) = (usual.join(&saves), roaming.join(&saves));
        if from.is_dir() && !to.exists() {
            if let Err(e) = copy_tree(&from, &to) {
                tracing::warn!("could not copy saved Flash data: {e}");
            }
        }
    }
    std::env::set_var("USERPROFILE", &profile);
    std::env::set_var("APPDATA", &roaming);
    Ok(())
}

pub(crate) fn copy_tree(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Copy existing Flash saves to where a sandboxed player keeps them. Only
/// needed when the player itself will not be able to read the originals.
#[cfg(target_os = "windows")]
pub fn copy_saves() {
    let Some(low) = inner::low_dir() else { return };
    let Some(usual) = std::env::var_os("APPDATA").map(std::path::PathBuf::from) else { return };
    let npapi = std::path::Path::new("Macromedia").join("Flash Player");
    let pepper = std::path::Path::new("flash-player").join("PepperFlash");
    for (from, to) in [
        (usual.join(&pepper), low.join("PepperFlash")),
        (usual.join(&npapi), low.join("Profile").join("AppData").join("Roaming").join(&npapi)),
    ] {
        if from.is_dir() && !to.exists() {
            if let Err(e) = copy_tree(&from, &to) {
                tracing::warn!("could not copy saved Flash data: {e}");
            }
        }
    }
}

/// Activate the process sandbox, as chosen with [`set_policy`]. It cannot be
/// undone, and the caller should not run content if it fails.
pub fn activate() -> std::io::Result<()> {
    let policy = policy();
    if policy == Policy::OFF {
        return Ok(());
    }
    inner::activate(policy)
}
