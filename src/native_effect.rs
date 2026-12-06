//! Production adapters for desktop and filesystem effects.
//!
//! Keeping native calls here makes the app reducers deterministic and keeps
//! tests away from the user's clipboard, Trash, and launched applications.

use crate::ports::{
    ClipboardOutcome, ClipboardPort, FreeSpacePort, NativeFailure, NativeFailureKind, OpenOutcome,
    OpenRequest, OpenerPort, SpacePrecision, SpaceProbeOutcome, TrashItemOutcome, TrashPort,
    TrashTarget, VolumeRelation,
};
use std::path::Path;

#[cfg(target_os = "macos")]
mod appkit {
    use super::*;
    use objc::runtime::Object;
    use objc::{class, msg_send, sel, sel_impl};
    use std::ffi::CString;
    use std::marker::PhantomData;
    use std::rc::Rc;

    fn is_main_thread() -> bool {
        unsafe { msg_send![class!(NSThread), isMainThread] }
    }

    #[derive(Debug)]
    pub struct MacOsClipboard {
        _main_thread_only: PhantomData<Rc<()>>,
    }

    impl MacOsClipboard {
        pub fn new() -> Result<Self, NativeFailure> {
            if !is_main_thread() {
                return Err(NativeFailure {
                    kind: NativeFailureKind::Busy,
                    message: "clipboard adapter must be created on the main thread".to_string(),
                });
            }
            Ok(Self {
                _main_thread_only: PhantomData,
            })
        }
    }

    impl ClipboardPort for MacOsClipboard {
        fn write_text(&self, text: &str) -> ClipboardOutcome {
            if !is_main_thread() {
                return ClipboardOutcome::Failed(NativeFailure {
                    kind: NativeFailureKind::Busy,
                    message: "clipboard write must run on the main thread".to_string(),
                });
            }
            let Ok(c_text) = CString::new(text) else {
                return ClipboardOutcome::Failed(NativeFailure {
                    kind: NativeFailureKind::InvalidInput,
                    message: "clipboard text contains a NUL byte".to_string(),
                });
            };
            unsafe {
                let pool: *mut Object = msg_send![class!(NSAutoreleasePool), new];
                let pasteboard: *mut Object = msg_send![class!(NSPasteboard), generalPasteboard];
                if pasteboard.is_null() {
                    let _: () = msg_send![pool, drain];
                    return ClipboardOutcome::Unsupported(NativeFailure::unsupported(
                        "the system pasteboard is unavailable",
                    ));
                }
                let value: *mut Object =
                    msg_send![class!(NSString), stringWithUTF8String: c_text.as_ptr()];
                if value.is_null() {
                    let _: () = msg_send![pool, drain];
                    return ClipboardOutcome::Failed(NativeFailure {
                        kind: NativeFailureKind::InvalidInput,
                        message: "clipboard text could not be represented by NSString".to_string(),
                    });
                }
                let values: *mut Object = msg_send![class!(NSArray), arrayWithObject: value];
                let _: () = msg_send![pasteboard, clearContents];
                let committed: bool = msg_send![pasteboard, writeObjects: values];
                let _: () = msg_send![pool, drain];
                if committed {
                    ClipboardOutcome::Committed
                } else {
                    ClipboardOutcome::Failed(NativeFailure {
                        kind: NativeFailureKind::Unknown,
                        message: "the system pasteboard rejected the write".to_string(),
                    })
                }
            }
        }
    }

    #[derive(Debug)]
    pub struct MacOsOpener {
        _main_thread_only: PhantomData<Rc<()>>,
    }

    impl MacOsOpener {
        pub fn new() -> Result<Self, NativeFailure> {
            if !is_main_thread() {
                return Err(NativeFailure {
                    kind: NativeFailureKind::Busy,
                    message: "opener adapter must be created on the main thread".to_string(),
                });
            }
            Ok(Self {
                _main_thread_only: PhantomData,
            })
        }
    }

    impl OpenerPort for MacOsOpener {
        fn open(&self, request: &OpenRequest) -> OpenOutcome {
            if !is_main_thread() {
                return OpenOutcome::Failed(NativeFailure {
                    kind: NativeFailureKind::Busy,
                    message: "opening an application must run on the main thread".to_string(),
                });
            }
            let result = match request {
                OpenRequest::OpenPath(path) => open::that(path),
                OpenRequest::Reveal(path) => spawn_reaped_logging_failure(
                    std::process::Command::new("open").arg("-R").arg(path),
                    format!("Reveal in Finder for {}", path.display()),
                ),
                OpenRequest::OpenWith { path, application } => spawn_reaped_logging_failure(
                    std::process::Command::new("open")
                        .arg("-a")
                        .arg(application)
                        .arg(path),
                    format!("Opening {} with {application:?}", path.display()),
                ),
                OpenRequest::QuickLook(path) => spawn_reaped_logging_failure(
                    std::process::Command::new("qlmanage")
                        .arg("-p")
                        .arg(path)
                        .stdout(std::process::Stdio::null()),
                    format!("Quick Look for {}", path.display()),
                ),
                OpenRequest::GetInfo(path) => spawn_reaped_logging_failure(
                    std::process::Command::new("osascript")
                        .arg("-e")
                        .arg("on run argv")
                        .arg("-e")
                        .arg(
                            "tell application \"Finder\" to open information window of \
                         (POSIX file (item 1 of argv) as alias)",
                        )
                        .arg("-e")
                        .arg("end run")
                        .arg("--")
                        .arg(path),
                    format!(
                        "Get Info for {} (if Finder automation was denied, allow it in System Settings > Privacy & Security > Automation)",
                        path.display()
                    ),
                ),
            };
            match result {
                Ok(()) => OpenOutcome::Accepted,
                Err(error) => OpenOutcome::Failed(NativeFailure::from_io(&error)),
            }
        }
    }
}
#[cfg(target_os = "macos")]
pub use appkit::{MacOsClipboard, MacOsOpener};

/// Launch a helper without leaving a zombie (dropping a `Child` does not
/// reap it, so a detached thread waits for it), and have that reaper log a
/// failed exit with the helper's stderr: the launch itself is reported as accepted,
/// so without this a helper that fails (Finder automation denied, disk full)
/// leaves no trace. `what` names the operation and its path.
pub fn spawn_reaped_logging_failure(
    command: &mut std::process::Command,
    what: String,
) -> std::io::Result<()> {
    spawn_reaped_reporting(command, what, |message| {
        log::warn!(target: "commander::native_effect", "{message}");
        record_helper_failure(message);
    })
    .map(drop)
}

/// Bumped each time a background helper (Compress, Reveal, Get Info, Open
/// With) fails after its launch was already reported as accepted; the app
/// polls it each frame and shows [`last_helper_failure`] as an error toast.
static HELPER_FAILURE_GENERATION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static LAST_HELPER_FAILURE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn record_helper_failure(message: String) {
    *crate::lock_util::recover(&LAST_HELPER_FAILURE) = Some(message);
    HELPER_FAILURE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

pub fn helper_failure_generation() -> u64 {
    HELPER_FAILURE_GENERATION.load(std::sync::atomic::Ordering::Acquire)
}

pub fn last_helper_failure() -> Option<String> {
    crate::lock_util::recover(&LAST_HELPER_FAILURE).clone()
}

fn spawn_reaped_reporting(
    command: &mut std::process::Command,
    what: String,
    on_failure: impl FnOnce(String) + Send + 'static,
) -> std::io::Result<Option<std::thread::JoinHandle<()>>> {
    let mut child = command.stderr(std::process::Stdio::piped()).spawn()?;
    Ok(std::thread::Builder::new()
        .name("child-reaper".to_string())
        .spawn(move || {
            let stderr = child
                .stderr
                .take()
                .map(read_bounded_stderr)
                .unwrap_or_default();
            let message = match child.wait() {
                Ok(status) => helper_failure_message(&what, status, &stderr),
                Err(error) => Some(format!(
                    "{what}: could not collect the exit status: {error}"
                )),
            };
            if let Some(message) = message {
                on_failure(message);
            }
        })
        .ok())
}

/// Keep the head of a helper's stderr but drain the rest, so a chatty helper
/// cannot block on a full pipe before it exits.
fn read_bounded_stderr(mut stderr: impl std::io::Read) -> Vec<u8> {
    const KEEP: usize = 4 * 1024;
    let mut kept = Vec::new();
    let mut buffer = [0_u8; 1024];
    loop {
        match stderr.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                let room = KEEP.saturating_sub(kept.len()).min(read);
                kept.extend_from_slice(&buffer[..room]);
            }
        }
    }
    kept
}

fn helper_failure_message(
    what: &str,
    status: std::process::ExitStatus,
    stderr: &[u8],
) -> Option<String> {
    if status.success() {
        return None;
    }
    let stderr = String::from_utf8_lossy(stderr);
    let stderr = stderr.trim();
    Some(if stderr.is_empty() {
        format!("{what} failed ({status})")
    } else {
        format!("{what} failed ({status}): {stderr}")
    })
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NativeTrash;

impl TrashPort for NativeTrash {
    fn move_to_trash(&self, target: &TrashTarget) -> TrashItemOutcome {
        let current = match crate::path_identity::PathIdentity::observe(&target.path) {
            Ok(identity) => identity,
            Err(error) => {
                return TrashItemOutcome::Failed(NativeFailure::from_io(&error));
            }
        };
        if !current.exists {
            return TrashItemOutcome::Missing;
        }
        if !target.expected.same_binding(&current) {
            return TrashItemOutcome::StaleBinding;
        }
        match trash_item(&target.path) {
            Ok(()) => TrashItemOutcome::Trashed,
            Err(error) => TrashItemOutcome::Failed(error),
        }
    }
}

/// Resolve only the parent. Recycling a symlink must move the link itself.
fn trash_item(path: &Path) -> Result<(), NativeFailure> {
    let name = path.file_name().ok_or_else(|| NativeFailure {
        kind: NativeFailureKind::InvalidInput,
        message: "filesystem roots and parent references cannot be moved to Trash".into(),
    })?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = parent.canonicalize().map_err(|err| {
        let mut failure = NativeFailure::from_io(&err);
        if failure.kind == NativeFailureKind::NotFound {
            failure.kind = NativeFailureKind::Stale;
        }
        failure.message = format!("cannot resolve {}: {err}", path.display());
        failure
    })?;
    recycle(&parent.join(name))
}

#[cfg(target_os = "macos")]
fn recycle(path: &Path) -> Result<(), NativeFailure> {
    use objc2_foundation::{NSFileManager, NSURL};
    let url = NSURL::from_file_path(path).ok_or_else(|| NativeFailure {
        kind: NativeFailureKind::InvalidInput,
        message: format!("invalid Trash path: {}", path.display()),
    })?;
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, None)
        .map_err(|error| {
            let kind = match (error.domain().to_string().as_str(), error.code()) {
                ("NSPOSIXErrorDomain", code) => {
                    NativeFailure::from_io(&std::io::Error::from_raw_os_error(code as i32)).kind
                }
                ("NSCocoaErrorDomain", 4 | 260) => NativeFailureKind::NotFound,
                ("NSCocoaErrorDomain", 257 | 513) => NativeFailureKind::Denied,
                ("NSCocoaErrorDomain", 642) => NativeFailureKind::ReadOnly,
                ("NSCocoaErrorDomain", 3072) => NativeFailureKind::Cancelled,
                _ => NativeFailureKind::Unknown,
            };
            NativeFailure {
                kind,
                message: error.localizedDescription().to_string(),
            }
        })
}

#[cfg(windows)]
fn recycle(path: &Path) -> Result<(), NativeFailure> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        Win32::{System::Com::*, UI::Shell::*},
        core::PCWSTR,
    };
    let name: Vec<u16> = dunce::simplified(path)
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    // Pair every successful COM initialization, including S_FALSE, with one release.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .map_err(shell_error)?;
        let result = (|| -> windows::core::Result<bool> {
            let operation: IFileOperation =
                CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
            operation.SetOperationFlags(FOFX_RECYCLEONDELETE | FOF_NO_UI | FOFX_EARLYFAILURE)?;
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None)?;
            operation.DeleteItem(&item, None)?;
            operation.PerformOperations()?;
            Ok(operation.GetAnyOperationsAborted()?.as_bool())
        })();
        CoUninitialize();
        if result.map_err(shell_error)? {
            return Err(NativeFailure {
                kind: NativeFailureKind::Cancelled,
                message: "Recycle Bin operation was aborted".into(),
            });
        }
    }
    Ok(())
}

#[cfg(windows)]
fn shell_error(error: windows::core::Error) -> NativeFailure {
    let code = error.code().0 as u32;
    let kind = if code >> 16 == 0x8007 {
        NativeFailure::from_io(&std::io::Error::from_raw_os_error((code & 0xffff) as i32)).kind
    } else {
        NativeFailureKind::Unknown
    };
    NativeFailure {
        kind,
        message: error.to_string(),
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn recycle(path: &Path) -> Result<(), NativeFailure> {
    let result = std::process::Command::new("gio")
        .args(["trash", "--"])
        .arg(path)
        .output()
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                NativeFailure::unsupported("gio is required to move files to the desktop Trash")
            } else {
                NativeFailure::from_io(&err)
            }
        })?;
    match helper_failure_message("gio trash", result.status, &result.stderr) {
        Some(message) => Err(NativeFailure {
            kind: NativeFailureKind::Unknown,
            message,
        }),
        None => Ok(()),
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NativeFreeSpace;

impl FreeSpacePort for NativeFreeSpace {
    fn probe(&self, path: &Path) -> SpaceProbeOutcome {
        probe_free_space(path)
    }

    fn volume_relation(&self, source: &Path, target: &Path) -> VolumeRelation {
        volume_relation(source, target)
    }
}

#[cfg(unix)]
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// A filesystem probe that may block on a hung mount, keyed so a repeat of
/// one still stuck in the kernel does not start another thread.
#[cfg(any(unix, test))]
#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
enum ProbeKey {
    FreeSpace(std::path::PathBuf),
    VolumeSpace(std::path::PathBuf),
    Relation(std::path::PathBuf, std::path::PathBuf),
}

#[cfg(any(unix, test))]
#[cfg_attr(not(unix), allow(dead_code))]
fn in_flight_probes() -> &'static std::sync::Mutex<std::collections::HashSet<ProbeKey>> {
    static IN_FLIGHT: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<ProbeKey>>> =
        std::sync::OnceLock::new();
    IN_FLIGHT.get_or_init(Default::default)
}

/// Why [`run_bounded`] produced no result.
#[cfg(any(unix, test))]
#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Debug, PartialEq, Eq)]
enum BoundedFailure {
    /// The same probe is still blocked from an earlier call.
    StillBlocked,
    TimedOut,
    SpawnFailed(String),
    Disconnected,
}

/// Run `work` on a helper thread and wait at most `timeout`. A timed-out
/// thread is abandoned (a blocked `stat`/`statvfs` cannot be interrupted) but
/// stays registered under `key` until it returns, so repeated calls on a hung
/// mount fail fast instead of accumulating blocked threads.
#[cfg(any(unix, test))]
#[cfg_attr(not(unix), allow(dead_code))]
fn run_bounded<T: Send + 'static>(
    key: ProbeKey,
    timeout: std::time::Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, BoundedFailure> {
    if !crate::lock_util::recover(in_flight_probes()).insert(key.clone()) {
        return Err(BoundedFailure::StillBlocked);
    }
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    let worker_key = key.clone();
    let spawn = std::thread::Builder::new()
        .name("fs-probe".to_string())
        .spawn(move || {
            // Released on return and on unwind, so a panicking probe does not
            // leave its key marked busy for the rest of the process.
            struct Release(ProbeKey);
            impl Drop for Release {
                fn drop(&mut self) {
                    crate::lock_util::recover(in_flight_probes()).remove(&self.0);
                }
            }
            let release = Release(worker_key);
            let outcome = work();
            drop(release);
            let _ = sender.send(outcome);
        });
    if let Err(error) = spawn {
        crate::lock_util::recover(in_flight_probes()).remove(&key);
        return Err(BoundedFailure::SpawnFailed(error.to_string()));
    }
    match receiver.recv_timeout(timeout) {
        Ok(outcome) => Ok(outcome),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(BoundedFailure::TimedOut),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(BoundedFailure::Disconnected),
    }
}

#[cfg(unix)]
fn bounded_failure(what: &str, failure: BoundedFailure) -> NativeFailure {
    match failure {
        BoundedFailure::StillBlocked => NativeFailure {
            kind: NativeFailureKind::Busy,
            message: format!("{what} is still blocked from an earlier attempt"),
        },
        BoundedFailure::TimedOut => NativeFailure {
            kind: NativeFailureKind::Busy,
            message: format!("{what} timed out after {}s", PROBE_TIMEOUT.as_secs()),
        },
        BoundedFailure::SpawnFailed(error) => NativeFailure {
            kind: NativeFailureKind::Unknown,
            message: format!("Could not start {what}: {error}"),
        },
        BoundedFailure::Disconnected => NativeFailure {
            kind: NativeFailureKind::Unknown,
            message: format!("{what} stopped before publishing a result"),
        },
    }
}

#[cfg(unix)]
fn probe_free_space(path: &Path) -> SpaceProbeOutcome {
    let owned = path.to_path_buf();
    run_bounded(
        ProbeKey::FreeSpace(path.to_path_buf()),
        PROBE_TIMEOUT,
        move || probe_free_space_blocking(&owned),
    )
    .unwrap_or_else(|failure| {
        SpaceProbeOutcome::Unknown(bounded_failure("free-space probe", failure))
    })
}

#[cfg(unix)]
fn probe_free_space_blocking(path: &Path) -> SpaceProbeOutcome {
    match filesystem_stats(path) {
        Ok(stats) => classify_space_product(stats.f_bavail as u128, stats.f_frsize as u128),
        Err(error) => SpaceProbeOutcome::Unknown(error),
    }
}

#[cfg(unix)]
fn filesystem_stats(path: &Path) -> Result<libc::statvfs, NativeFailure> {
    use std::os::unix::ffi::OsStrExt;

    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| NativeFailure {
        kind: NativeFailureKind::InvalidInput,
        message: "path contains a NUL byte".to_string(),
    })?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the path is NUL-terminated and the output storage is writable.
    if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(NativeFailure::from_io(&std::io::Error::last_os_error()));
    }
    // SAFETY: statvfs initialized the output on success.
    Ok(unsafe { stats.assume_init() })
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct VolumeSpace {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub used_bytes: u64,
    pub reserved_free_bytes: u64,
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
#[derive(Default)]
pub struct MountedFilesystem {
    pub name: String,
    pub read_only: bool,
    pub source: String,
}

#[cfg(any(target_os = "macos", target_os = "linux", all(unix, test)))]
fn mount_source_label(source: &[u8]) -> String {
    let source = String::from_utf8_lossy(source);
    let authority_start = if source.starts_with("//") {
        Some(2)
    } else {
        source.find("://").map(|index| index + 3)
    };
    if let Some(start) = authority_start {
        let authority = source[start..].split('/').next().unwrap_or_default();
        if let Some(at) = authority.rfind('@') {
            return format!("{}{}", &source[..start], &source[start + at + 1..]);
        }
    }
    source.into_owned()
}

#[cfg(target_os = "macos")]
pub fn mounted_roots() -> std::collections::BTreeMap<std::path::PathBuf, MountedFilesystem> {
    use std::os::unix::ffi::OsStrExt;

    let mut entries = Vec::<std::mem::MaybeUninit<libc::statfs>>::with_capacity(512);
    // SAFETY: the vector has writable storage for the number of bytes passed.
    let count = unsafe {
        libc::getfsstat(
            entries.as_mut_ptr().cast(),
            (entries.capacity() * std::mem::size_of::<libc::statfs>()) as libc::c_int,
            libc::MNT_NOWAIT,
        )
    };
    let count = usize::try_from(count).unwrap_or(0).min(entries.capacity());
    // SAFETY: getfsstat initialized the returned entries that fit in the buffer.
    unsafe { entries.set_len(count) };
    entries
        .into_iter()
        .filter_map(|entry| {
            // SAFETY: each returned record was initialized by getfsstat.
            let entry = unsafe { entry.assume_init() };
            let bytes: Vec<u8> = entry
                .f_mntonname
                .iter()
                .take_while(|&&byte| byte != 0)
                .map(|&byte| byte as u8)
                .collect();
            let path = Path::new(std::ffi::OsStr::from_bytes(&bytes));
            let filesystem: Vec<u8> = entry
                .f_fstypename
                .iter()
                .take_while(|&&byte| byte != 0)
                .map(|&byte| byte as u8)
                .collect();
            let source: Vec<u8> = entry
                .f_mntfromname
                .iter()
                .take_while(|&&byte| byte != 0)
                .map(|&byte| byte as u8)
                .collect();
            path.is_absolute().then(|| {
                (
                    path.to_path_buf(),
                    MountedFilesystem {
                        name: String::from_utf8_lossy(&filesystem).into_owned(),
                        read_only: entry.f_flags & libc::MNT_RDONLY as u32 != 0,
                        source: mount_source_label(&source),
                    },
                )
            })
        })
        .collect()
}

#[cfg(target_os = "linux")]
pub(crate) fn mounted_roots() -> std::collections::BTreeMap<std::path::PathBuf, MountedFilesystem> {
    use std::io::Read;

    let mut contents = Vec::new();
    if std::fs::File::open("/proc/self/mountinfo")
        .and_then(|file| file.take(4 * 1024 * 1024).read_to_end(&mut contents))
        .is_err()
    {
        return Default::default();
    }
    mountinfo_roots(&contents)
}

#[cfg(any(target_os = "linux", all(unix, test)))]
fn mountinfo_roots(
    contents: &[u8],
) -> std::collections::BTreeMap<std::path::PathBuf, MountedFilesystem> {
    use std::os::unix::ffi::OsStrExt;

    contents
        .split_inclusive(|&byte| byte == b'\n')
        .filter_map(|line| {
            let line = line.strip_suffix(b"\n")?;
            let separator = line.windows(3).position(|bytes| bytes == b" - ")?;
            let mut tail = line[separator + 3..].split(|&byte| byte == b' ');
            let filesystem = tail.next()?;
            let source = tail.next()?;
            let source = decode_mountinfo_field(source).unwrap_or_else(|| source.to_vec());
            let super_options = tail.next()?;
            let mut fields = line[..separator].split(|&byte| byte == b' ');
            let decoded = decode_mountinfo_field(fields.nth(4)?)?;
            let options = fields.next()?;
            let read_only = [options, super_options].into_iter().any(|options| {
                options
                    .split(|&byte| byte == b',')
                    .any(|option| option == b"ro")
            });
            let path = Path::new(std::ffi::OsStr::from_bytes(&decoded));
            (path.is_absolute() && !decoded.contains(&0)).then(|| {
                (
                    path.to_path_buf(),
                    MountedFilesystem {
                        name: String::from_utf8_lossy(filesystem).into_owned(),
                        read_only,
                        source: mount_source_label(&source),
                    },
                )
            })
        })
        .take(512)
        .collect()
}

#[cfg(any(target_os = "linux", all(unix, test)))]
fn decode_mountinfo_field(mut field: &[u8]) -> Option<Vec<u8>> {
    let mut decoded = Vec::with_capacity(field.len());
    while let Some((&first, rest)) = field.split_first() {
        if first == b'\\' {
            let escaped = match rest.get(..3)? {
                b"040" => b' ',
                b"011" => b'\t',
                b"012" => b'\n',
                b"134" => b'\\',
                _ => return None,
            };
            decoded.push(escaped);
            field = &rest[3..];
        } else {
            decoded.push(first);
            field = rest;
        }
    }
    Some(decoded)
}

#[cfg(any(unix, test))]
fn volume_space_from_blocks(
    total: u128,
    free: u128,
    available: u128,
    unit: u128,
) -> Option<VolumeSpace> {
    if total == 0 || unit == 0 || available > free || free > total {
        return None;
    }
    let bytes = |blocks: u128| u64::try_from(blocks.checked_mul(unit)?).ok();
    Some(VolumeSpace {
        total_bytes: bytes(total)?,
        available_bytes: bytes(available)?,
        used_bytes: bytes(total - free)?,
        reserved_free_bytes: bytes(free - available)?,
    })
}

#[cfg(unix)]
pub fn probe_volume_space(path: &Path) -> Option<VolumeSpace> {
    let path = path.to_path_buf();
    run_bounded(
        ProbeKey::VolumeSpace(path.clone()),
        std::time::Duration::from_millis(200),
        move || {
            let stats = filesystem_stats(&path).ok()?;
            volume_space_from_blocks(
                stats.f_blocks as u128,
                stats.f_bfree as u128,
                stats.f_bavail as u128,
                u128::from(stats.f_frsize),
            )
        },
    )
    .ok()
    .flatten()
}

#[cfg(not(unix))]
pub fn probe_volume_space(_path: &Path) -> Option<VolumeSpace> {
    None
}

#[cfg(not(unix))]
fn probe_free_space(_path: &Path) -> SpaceProbeOutcome {
    SpaceProbeOutcome::Unknown(NativeFailure::unsupported(
        "free-space probing is not supported on this platform",
    ))
}

fn classify_space_product(blocks: u128, block_size: u128) -> SpaceProbeOutcome {
    let bytes = blocks.saturating_mul(block_size);
    if bytes > u128::from(u64::MAX) {
        SpaceProbeOutcome::Known {
            bytes: u64::MAX,
            precision: SpacePrecision::SaturatedLowerBound,
        }
    } else {
        SpaceProbeOutcome::Known {
            bytes: bytes as u64,
            precision: SpacePrecision::Exact,
        }
    }
}

/// Stats both paths under the same timeout as the free-space probe, so a hung
/// target mount cannot block the space-probe worker before `probe` runs.
#[cfg(unix)]
fn volume_relation(source: &Path, target: &Path) -> VolumeRelation {
    let (owned_source, owned_target) = (source.to_path_buf(), target.to_path_buf());
    run_bounded(
        ProbeKey::Relation(source.to_path_buf(), target.to_path_buf()),
        PROBE_TIMEOUT,
        move || volume_relation_blocking(&owned_source, &owned_target),
    )
    .unwrap_or_else(|failure| VolumeRelation::Unknown(bounded_failure("volume probe", failure)))
}

#[cfg(unix)]
fn volume_relation_blocking(source: &Path, target: &Path) -> VolumeRelation {
    use std::os::unix::fs::MetadataExt;

    match (std::fs::metadata(source), std::fs::metadata(target)) {
        (Ok(source), Ok(target)) if source.dev() == target.dev() => VolumeRelation::Same,
        (Ok(_), Ok(_)) => VolumeRelation::Different,
        (Err(error), _) | (_, Err(error)) => {
            VolumeRelation::Unknown(NativeFailure::from_io(&error))
        }
    }
}

#[cfg(not(unix))]
fn volume_relation(_source: &Path, _target: &Path) -> VolumeRelation {
    VolumeRelation::Unknown(NativeFailure::unsupported(
        "volume identity is not supported on this platform",
    ))
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn mountinfo_roots_decode_paths_and_deduplicate_mounts() {
        let roots = super::mountinfo_roots(
            b"24 1 8:1 / / rw - ext4 /dev/sda rw\n25 24 8:2 / /mnt/a\\040b rw - ext4 /dev/sdb rw\n26 24 8:2 / /mnt/a\\040b ro,nosuid - tmpfs tmpfs rw\n27 24 8:3 / /mnt/super rw - ext4 /dev/sdc ro\n28 24 8:3 / /mnt/incomplete",
        );
        assert_eq!(roots.len(), 3);
        assert_eq!(roots[Path::new("/")].name, "ext4");
        assert_eq!(roots[Path::new("/")].source, "/dev/sda");
        assert!(!roots[Path::new("/")].read_only);
        assert_eq!(roots[Path::new("/mnt/a b")].name, "tmpfs");
        assert!(roots[Path::new("/mnt/a b")].read_only);
        assert!(roots[Path::new("/mnt/super")].read_only);
    }

    #[cfg(unix)]
    #[test]
    fn mount_source_hides_url_userinfo_without_changing_device_paths() {
        assert_eq!(
            super::mount_source_label(b"//user:secret@host/share"),
            "//host/share"
        );
        assert_eq!(
            super::mount_source_label(b"smb://DOMAIN;user@host/share"),
            "smb://host/share"
        );
        assert_eq!(super::mount_source_label(b"/dev/disk1"), "/dev/disk1");
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn mounted_roots_lists_the_system_root() {
        assert!(
            super::mounted_roots()
                .get(std::path::Path::new("/"))
                .is_some_and(|fs| !fs.name.is_empty())
        );
    }
    #[test]
    fn volume_usage_excludes_reserved_free_blocks_from_used_space() {
        let space = super::volume_space_from_blocks(100, 40, 25, 512).unwrap();
        assert_eq!(space.total_bytes, 51_200);
        assert_eq!(space.used_bytes, 30_720);
        assert_eq!(space.available_bytes, 12_800);
        assert_eq!(space.reserved_free_bytes, 7_680);
        assert!(super::volume_space_from_blocks(100, 40, 41, 512).is_none());
        assert!(super::volume_space_from_blocks(u128::MAX, 0, 0, 512).is_none());
    }
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_still_blocked_probe_is_not_spawned_again() {
        let key = ProbeKey::FreeSpace("/test/hung-mount".into());
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let first = run_bounded(key.clone(), Duration::from_millis(20), move || {
            let _ = blocked.recv();
            1
        });
        assert_eq!(first, Err(BoundedFailure::TimedOut));
        let ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ran_in_worker = ran.clone();
        let second = run_bounded(key.clone(), Duration::from_secs(5), move || {
            ran_in_worker.store(true, std::sync::atomic::Ordering::SeqCst);
            2
        });
        assert_eq!(second, Err(BoundedFailure::StillBlocked));
        assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));

        // Once the stuck call returns, the key is free again.
        release.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            match run_bounded(key.clone(), Duration::from_secs(5), || 3) {
                Ok(value) => {
                    assert_eq!(value, 3);
                    break;
                }
                Err(BoundedFailure::StillBlocked) if std::time::Instant::now() < deadline => {
                    std::thread::yield_now();
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn a_panicking_probe_releases_its_key() {
        let key = ProbeKey::FreeSpace("/test/panicking-probe".into());
        let first: Result<u8, _> = run_bounded(key.clone(), Duration::from_secs(5), || {
            panic!("probe failed")
        });
        assert_eq!(first, Err(BoundedFailure::Disconnected));
        assert_eq!(run_bounded(key, Duration::from_secs(5), || 4), Ok(4));
    }

    #[cfg(unix)]
    #[test]
    fn volume_relation_still_classifies_same_volume() {
        let temp = crate::testutil::TempDir::new();
        let a = temp.file("a", "");
        let b = temp.file("b", "");
        assert_eq!(volume_relation(&a, &b), VolumeRelation::Same);
    }

    #[cfg(unix)]
    #[test]
    fn spawned_helpers_are_reaped() {
        let handle = spawn_reaped_reporting(
            &mut std::process::Command::new("true"),
            "true".to_string(),
            |message| panic!("a clean exit is not a failure: {message}"),
        )
        .unwrap()
        .expect("reaper thread starts");
        // The reaper finishes only after wait() has collected the child.
        handle.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_logged_helper_raises_the_app_notice() {
        let before = helper_failure_generation();
        spawn_reaped_logging_failure(
            std::process::Command::new("sh").args(["-c", "echo full >&2; exit 1"]),
            "Compressing /tmp/notice-test".to_string(),
        )
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while helper_failure_generation() == before {
            assert!(
                std::time::Instant::now() < deadline,
                "failure never reported"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let message = last_helper_failure().expect("message recorded");
        assert!(message.contains("failed"), "{message}");
    }

    #[cfg(unix)]
    #[test]
    fn failed_helpers_report_status_and_stderr() {
        let (sender, receiver) = std::sync::mpsc::channel();
        let handle = spawn_reaped_reporting(
            std::process::Command::new("sh").args(["-c", "echo denied >&2; exit 3"]),
            "Get Info for /tmp/x".to_string(),
            move |message| sender.send(message).unwrap(),
        )
        .unwrap()
        .expect("reaper thread starts");
        handle.join().unwrap();

        let message = receiver.try_recv().expect("a failed exit is reported");
        assert!(
            message.starts_with("Get Info for /tmp/x failed"),
            "{message}"
        );
        assert!(message.contains('3'), "{message}");
        assert!(message.ends_with(": denied"), "{message}");

        let (sender, receiver) = std::sync::mpsc::channel();
        spawn_reaped_reporting(
            &mut std::process::Command::new("true"),
            "ok".to_string(),
            move |message| sender.send(message).unwrap(),
        )
        .unwrap()
        .expect("reaper thread starts")
        .join()
        .unwrap();
        assert!(receiver.try_recv().is_err(), "success is not reported");
    }

    #[test]
    fn trash_rejects_roots_and_missing_parents_before_using_the_desktop() {
        let temp = crate::testutil::TempDir::new();
        let root = temp.path().ancestors().last().unwrap();
        assert_eq!(
            trash_item(root).unwrap_err().kind,
            NativeFailureKind::InvalidInput
        );
        let failure = trash_item(&temp.path().join("missing/item.txt")).unwrap_err();
        assert_eq!(failure.kind, NativeFailureKind::Stale);
        assert!(failure.message.contains("item.txt"));
    }

    #[test]
    fn free_space_product_distinguishes_exact_and_saturated_values() {
        assert_eq!(
            classify_space_product(4, 512),
            SpaceProbeOutcome::Known {
                bytes: 2048,
                precision: SpacePrecision::Exact,
            }
        );
        assert_eq!(
            classify_space_product(u128::from(u64::MAX), 2),
            SpaceProbeOutcome::Known {
                bytes: u64::MAX,
                precision: SpacePrecision::SaturatedLowerBound,
            }
        );
    }
}
