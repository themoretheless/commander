//! Shared filesystem helpers used across panels, transfers and menus.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Write a complete staged file beside its destination and publish it without replacing entries.
pub(crate) fn write_new_file(
    path: &Path,
    number_on_collision: bool,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> std::io::Result<PathBuf> {
    use std::fs;
    use std::io;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .filter(|_| path.is_absolute() && path.file_name().is_some())
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "choose an absolute file path")
        })?;

    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    let stage = loop {
        let id = NEXT_STAGE.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".commander-new-{}-{id}", std::process::id()));
        match builder.create(&candidate) {
            Ok(()) => break candidate,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let staged_file = stage.join("file");
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged_file)?;
        write(&mut file)?;
        file.sync_all()?;
        drop(file);
        let mut destination = path.to_path_buf();
        for index in 1..=1024 {
            match crate::fs_at::publish_new_file(&staged_file, &destination) {
                Ok(()) => return Ok(destination),
                Err(error)
                    if number_on_collision
                        && index < 1024
                        && error.kind() == io::ErrorKind::AlreadyExists =>
                {
                    let mut name = path.file_stem().unwrap_or_default().to_os_string();
                    name.push(format!(" {index}"));
                    if let Some(extension) = path.extension() {
                        name.push(".");
                        name.push(extension);
                    }
                    destination.set_file_name(name);
                }
                Err(error) => return Err(error),
            }
        }
        unreachable!("the last publish attempt returns")
    })();
    let _ = fs::remove_file(&staged_file);
    if let Err(error) = fs::remove_dir(&stage) {
        log::warn!("Could not remove file creation staging directory: {error}");
    }
    result
}

/// Observe lexical emptiness without opening file payloads or following links.
/// A directory must enumerate successfully; hidden entries still make it nonempty.
pub fn observed_empty(path: &Path, metadata: &std::fs::Metadata) -> Option<bool> {
    if metadata.is_file() {
        return Some(metadata.len() == 0);
    }
    if !metadata.is_dir() {
        return Some(false);
    }
    match std::fs::read_dir(path).ok()?.next() {
        None => Some(true),
        Some(Ok(_)) => Some(false),
        Some(Err(_)) => None,
    }
}

/// A missing component or a non-directory component proves no target exists.
pub fn missing_link_target_error(kind: std::io::ErrorKind) -> bool {
    matches!(
        kind,
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

/// Only a worker may probe the target. Permission, I/O and loop failures are
/// unknown, not evidence that a link can be discarded. Non-links need no probe.
pub fn observed_broken_symlink(path: &Path, lexical: &std::fs::Metadata) -> Option<bool> {
    if !lexical.file_type().is_symlink() {
        return Some(false);
    }
    broken_symlink_result(std::fs::metadata(path).map(|_| ()))
}
fn broken_symlink_result(result: std::io::Result<()>) -> Option<bool> {
    match result {
        Ok(()) => Some(false),
        Err(error) if missing_link_target_error(error.kind()) => Some(true),
        Err(_) => None,
    }
}

static STORAGE_ROOT_OVERRIDE: OnceLock<PathBuf> = OnceLock::new();

#[cfg(feature = "visual-qa")]
pub fn install_storage_root_override(path: PathBuf) -> Result<(), PathBuf> {
    STORAGE_ROOT_OVERRIDE.set(path)
}

pub fn storage_root_override() -> Option<&'static Path> {
    STORAGE_ROOT_OVERRIDE.get().map(PathBuf::as_path)
}

/// The app's config directory (created if missing), where persisted state
/// (session, smart folders) lives. Falls back to the cache dir, then `/tmp`.
pub fn config_dir() -> PathBuf {
    let preferred = storage_root_override().map_or_else(
        || {
            dirs::config_dir()
                .or_else(dirs::cache_dir)
                .unwrap_or_else(std::env::temp_dir)
                .join("commander")
        },
        |root| root.join("config"),
    );
    let preferred_error = match ensure_private_directory(&preferred) {
        Ok(()) => return preferred,
        Err(error) => error,
    };
    #[cfg(unix)]
    let fallback = std::env::temp_dir().join(format!(
        "commander-{}",
        // SAFETY: `geteuid` has no preconditions and does not retain pointers.
        unsafe { libc::geteuid() }
    ));
    #[cfg(not(unix))]
    let fallback = std::env::temp_dir().join(format!("commander-{}", std::process::id()));
    let fallback_result = ensure_private_directory(&fallback);
    warn_config_dir_fallback(&preferred, &preferred_error, &fallback, &fallback_result);
    if fallback_result.is_ok() {
        return fallback;
    }
    #[cfg(unix)]
    {
        PathBuf::from("/dev/null/commander")
    }
    #[cfg(not(unix))]
    {
        fallback
    }
}

/// The config-directory fallback warning, kept for the life of the process.
/// `config_dir` runs before the file logger exists (the logger opens its file
/// under that directory), so `logging::init` re-emits this once installed.
static CONFIG_DIR_WARNING: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// The config-directory fallback warning, if one was raised. `logging::init`
/// logs it after installing the logger so it reaches `commander.log`.
pub fn config_dir_warning() -> Option<&'static str> {
    CONFIG_DIR_WARNING.get().map(String::as_str)
}

/// Warn once per process that state is not going to the preferred config
/// directory: settings saved in the temp fallback look reset and vanish on
/// reboot. `config_dir` runs constantly, so only the first call warns. The
/// message is always stored for `logging::init`; it is logged here only when
/// a logger is already installed, so it is never spent on the no-op logger.
fn warn_config_dir_fallback(
    preferred: &Path,
    preferred_error: &std::io::Error,
    fallback: &Path,
    fallback_result: &std::io::Result<()>,
) {
    if CONFIG_DIR_WARNING.get().is_some() {
        return;
    }
    let message = config_fallback_message(preferred, preferred_error, fallback, fallback_result);
    if !record_warning_once(&CONFIG_DIR_WARNING, message) {
        return;
    }
    let message = CONFIG_DIR_WARNING.get().map_or("", String::as_str);
    eprintln!("commander: {message}");
    if log::max_level() != log::LevelFilter::Off {
        log::warn!(target: "commander::fs_util", "{message}");
    }
}

/// Store `message` in `cell` unless a warning is already there; true when
/// this call stored it.
fn record_warning_once(cell: &std::sync::OnceLock<String>, message: String) -> bool {
    let mut stored = false;
    cell.get_or_init(|| {
        stored = true;
        message
    });
    stored
}

fn config_fallback_message(
    preferred: &Path,
    preferred_error: &std::io::Error,
    fallback: &Path,
    fallback_result: &std::io::Result<()>,
) -> String {
    let unusable = format!(
        "config directory {} is unusable ({preferred_error})",
        preferred.display()
    );
    match fallback_result {
        Ok(()) => format!(
            "{unusable}; settings are kept in {} for this session and may be lost on reboot. Fix the directory's owner and permissions to keep them.",
            fallback.display()
        ),
        Err(error) => format!(
            "{unusable} and the fallback {} is unusable too ({error}); settings will not be saved.",
            fallback.display()
        ),
    }
}

/// Create `path` if needed and make sure it is a real directory owned by
/// this user and private to it. The error says which check failed.
fn ensure_private_directory(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(std::io::Error::other("it is a symlink or not a directory"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        // SAFETY: `geteuid` has no preconditions and does not retain pointers.
        let uid = unsafe { libc::geteuid() };
        if metadata.uid() != uid {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("owned by uid {}, not the current uid {uid}", metadata.uid()),
            ));
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Atomically write `contents` to `path`: write a sibling temp file, then
/// rename it over the destination, so a crash or concurrent reader mid-write
/// never sees a truncated file. Best-effort; returns whether it succeeded,
/// and logs the reason when it did not.
pub fn write_atomic(path: &Path, contents: &str) -> bool {
    match try_write_atomic(path, contents) {
        Ok(()) => true,
        Err(error) => {
            log::warn!(target: "commander::fs_util", "{error}");
            false
        }
    }
}

/// [`write_atomic`] for callers that show the failure: the error names the
/// path, the step that failed and the OS error (e.g. disk full vs denied).
pub fn try_write_atomic(path: &Path, contents: &str) -> Result<(), String> {
    match crate::persistence::commit_bytes_atomic(path, contents.as_bytes()) {
        Ok(crate::persistence::AtomicWriteOutcome::Durable) => Ok(()),
        Ok(crate::persistence::AtomicWriteOutcome::CommittedButNotDurable(error)) => {
            crate::persistence::record_durability_warning("Legacy store", &error);
            Ok(())
        }
        Err(error) => Err(describe_write_failure(path, &error)),
    }
}

fn describe_write_failure(path: &Path, error: &crate::persistence::PreCommitError) -> String {
    use crate::persistence::PreCommitError;
    let reason = match error {
        PreCommitError::Serialize(source) => format!("could not serialize ({source})"),
        PreCommitError::Conflict => "another writer changed the file".to_string(),
        PreCommitError::Io { stage, source, .. } => format!("could not {stage} ({source})"),
    };
    format!("Could not write {}: {reason}", path.display())
}

/// Flush a pathname mutation in `path`'s parent directory before a durable
/// journal record is allowed to claim that the mutation survived a crash.
pub fn sync_parent_namespace(path: &Path) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    #[cfg(unix)]
    {
        std::fs::File::open(parent)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = parent;
        Ok(())
    }
}

/// The device a file lives on, for staying on one filesystem.
#[cfg(unix)]
pub fn device_of(metadata: &std::fs::Metadata) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(metadata.dev())
}

#[cfg(not(unix))]
pub const fn device_of(_metadata: &std::fs::Metadata) -> Option<u64> {
    None
}

/// Total size in bytes of all files under `path` (parallel walk).
#[cfg(test)]
pub fn dir_size_recursive(path: &Path) -> u64 {
    jwalk::WalkDir::new(path)
        .skip_hidden(false)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.metadata().ok())
        .filter(|m| !m.is_dir())
        .map(|m| m.len())
        .fold(0_u64, u64::saturating_add)
}

/// Recursively copy a directory tree into a new destination. Directory
/// symlinks are recreated rather than traversed, and a failed copy removes
/// only the destination root created by this call.
#[cfg(test)]
pub fn copy_dir_all(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir(dst)?;
    fill_new_dir(src, dst)
}

/// Copy `src`'s contents into the just-created, empty `dst`, removing `dst`
/// again if the copy fails part-way.
fn fill_new_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    let mut folders = Vec::new();
    if let Err(copy_error) = copy_dir_contents(src, dst, &mut folders) {
        return match std::fs::remove_dir_all(dst) {
            Ok(()) => Err(copy_error),
            Err(cleanup_error) => Err(std::io::Error::new(
                copy_error.kind(),
                format!(
                    "{copy_error}; partial copy preserved at {} because cleanup failed: {cleanup_error}",
                    dst.display()
                ),
            )),
        };
    }
    folders.push((src.to_path_buf(), dst.to_path_buf()));
    apply_dir_metadata(&folders);
    Ok(())
}

/// Give each copied folder the permissions and modification time of its
/// source, as `fs::copy` does for files: a private 0700 folder must not come
/// out 0755, and a duplicate keeps its date. `folders` is in post-order
/// (children before their parent), so a parent's restored time is not
/// bumped by later work inside it. This runs only once the whole tree has
/// copied: a read-only source folder applied early would make a failed
/// copy's cleanup unable to remove its children. Best effort, like the
/// file metadata.
fn apply_dir_metadata(folders: &[(PathBuf, PathBuf)]) {
    for (src, dst) in folders {
        let Ok(metadata) = std::fs::metadata(src) else {
            continue;
        };
        if let Err(error) = std::fs::set_permissions(dst, metadata.permissions()) {
            log::debug!(target: "commander::fs_util", "could not copy mode to {}: {error}", dst.display());
        }
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        if let Err(error) = open_dir_for_times(dst).and_then(|dir| dir.set_modified(modified)) {
            log::debug!(target: "commander::fs_util", "could not copy mtime to {}: {error}", dst.display());
        }
    }
}

#[cfg(not(windows))]
fn open_dir_for_times(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(path)
}

/// Windows opens a directory handle only with backup semantics, and setting
/// times needs `FILE_WRITE_ATTRIBUTES`.
#[cfg(windows)]
fn open_dir_for_times(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    std::fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

/// Copy `src`'s contents into the existing `dst`, recording every nested
/// folder (post-order) in `folders` for [`apply_dir_metadata`]. The caller
/// cleans up on error.
fn copy_dir_contents(
    src: &Path,
    dst: &Path,
    folders: &mut Vec<(PathBuf, PathBuf)>,
) -> std::io::Result<()> {
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let source = entry.path();
        let destination = dst.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            copy_symlink(&source, &destination)?;
        } else if file_type.is_dir() {
            std::fs::create_dir(&destination)?;
            copy_dir_contents(&source, &destination, folders)?;
            folders.push((source, destination));
        } else if file_type.is_file() {
            std::fs::copy(source, destination)?;
        }
        // FIFOs, sockets and devices are skipped: opening a FIFO blocks
        // until a writer appears, and the others cannot be byte-copied.
    }
    Ok(())
}

/// Recreate the symlink `src` at `dst` without following it.
pub fn copy_symlink(src: &Path, dst: &Path) -> std::io::Result<()> {
    let target = std::fs::read_link(src)?;
    // Windows needs to know whether the link points at a directory. Elsewhere
    // the answer is unused, so skip the following stat, which can block on a
    // dead network mount behind the link.
    #[cfg(windows)]
    let directory = std::fs::metadata(src).is_ok_and(|metadata| metadata.is_dir());
    #[cfg(not(windows))]
    let directory = false;
    create_symlink(&target, dst, directory)
}

/// Create a symlink at `destination` pointing to `target`.
#[cfg(unix)]
pub fn create_symlink(target: &Path, destination: &Path, _directory: bool) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, destination)
}

#[cfg(windows)]
pub fn create_symlink(target: &Path, destination: &Path, directory: bool) -> std::io::Result<()> {
    if directory {
        std::os::windows::fs::symlink_dir(target, destination)
    } else {
        std::os::windows::fs::symlink_file(target, destination)
    }
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn create_symlink(
    _target: &Path,
    _destination: &Path,
    _directory: bool,
) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "symlinks are unsupported on this platform",
    ))
}

/// True when `dest` is the same path as `src` or lives inside `src`'s subtree.
///
/// Used to reject destructive transfers: copying or moving a directory into
/// itself or its own subtree, or a file onto itself. Resolves symlinks and
/// `.`/`..` via `canonicalize`, canonicalizing `dest`'s existing parent since
/// `dest` itself may not exist yet.
///
/// Errs on the side of refusal: a lexical prefix check can be defeated by a
/// symlink (a `dest` outside `src` lexically but inside it once resolved), so
/// when the source cannot be resolved to a real path we refuse rather than
/// risk a destructive self-copy the check would miss. The source is always an
/// entry that was just scanned, so a canonicalize failure here means it raced
/// away and skipping it is correct anyway.
pub fn is_within_or_equal(dest: &Path, src: &Path) -> bool {
    let Ok(src_c) = src.canonicalize() else {
        return true;
    };
    // Prefer canonicalizing the full destination (resolves a symlink in its
    // final component and any `.`/`..`); if it doesn't exist yet, canonicalize
    // its parent and re-attach the file name.
    let dest_c = dest.canonicalize().or_else(|_| match dest.parent() {
        Some(parent) => parent.canonicalize().map(|p| match dest.file_name() {
            Some(name) => p.join(name),
            None => p,
        }),
        None => Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
    });
    match dest_c {
        Ok(d) => d.starts_with(&src_c),
        // Destination doesn't resolve (its parent is missing, so the copy would
        // fail regardless): compare the resolved source against the lexical
        // destination as a last resort instead of allowing it unchecked.
        Err(_) => dest.starts_with(&src_c) || dest.starts_with(src),
    }
}

/// True when `path` is occupied by anything: a file, a directory, or a symlink
/// (even a broken one). Unlike [`Path::exists`], this does not follow the final
/// symlink, so a name pointing at a missing target still counts as taken. Used
/// for conflict detection, where the question is "is this name free to write?"
/// not "does the target resolve?".
pub fn path_is_taken(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// First path produced by `candidate` that doesn't exist yet.
/// `candidate(0)` is the preferred name, `candidate(n)` the n-th fallback.
pub fn first_available(mut candidate: impl FnMut(usize) -> PathBuf) -> PathBuf {
    let mut i = 0;
    loop {
        let p = candidate(i);
        // `path_is_taken` (no-follow), not `exists`: a name held by a broken
        // symlink is still taken, and the EXCL write/rename that follows would
        // fail on it, so skip to the next candidate rather than return it.
        if !path_is_taken(&p) {
            return p;
        }
        i += 1;
    }
}

/// The first free Finder-style "copy" name next to `path`:
/// "name copy.ext", then "name copy 2.ext", ...
/// A directory keeps its whole name as the stem ("v1.2 copy", not
/// "v1 copy.2"), and names are built as `OsString` so non-UTF-8 bytes survive.
pub fn available_copy_name(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or(Path::new("/"));
    let is_dir = std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir());
    let (stem, ext) = if is_dir {
        (path.file_name().unwrap_or_default(), None)
    } else {
        (path.file_stem().unwrap_or_default(), path.extension())
    };
    let stem = strip_copy_suffix(stem);
    first_available(|i| parent.join(copy_leaf_name(stem, ext, i)))
}

const MAX_COPY_LEAF_UNITS: usize = 255;

fn copy_leaf_name(stem: &OsStr, ext: Option<&OsStr>, index: usize) -> OsString {
    let suffix = if index == 0 {
        " copy".to_string()
    } else {
        format!(" copy {}", index + 1)
    };
    suffixed_leaf_name(stem, ext, &suffix)
}

pub(crate) fn suffixed_leaf_name(stem: &OsStr, ext: Option<&OsStr>, suffix: &str) -> OsString {
    let extension_budget =
        MAX_COPY_LEAF_UNITS.saturating_sub(component_units(OsStr::new(suffix)) + 1);
    let extension = ext.map(|ext| truncate_component(ext, extension_budget));
    let extension_units = extension
        .as_deref()
        .map_or(0, |ext| 1 + component_units(ext));
    let stem_budget =
        MAX_COPY_LEAF_UNITS.saturating_sub(component_units(OsStr::new(suffix)) + extension_units);

    let mut name = truncate_component(stem, stem_budget);
    name.push(suffix);
    if let Some(extension) = extension {
        name.push(".");
        name.push(extension);
    }
    name
}

#[cfg(unix)]
fn component_units(value: &OsStr) -> usize {
    use std::os::unix::ffi::OsStrExt;
    value.as_bytes().len()
}

#[cfg(unix)]
fn truncate_component(value: &OsStr, max_units: usize) -> OsString {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let bytes = value.as_bytes();
    let mut end = bytes.len().min(max_units);
    if let Some(text) = value.to_str() {
        while !text.is_char_boundary(end) {
            end -= 1;
        }
    }
    OsString::from_vec(bytes[..end].to_vec())
}

#[cfg(windows)]
fn component_units(value: &OsStr) -> usize {
    use std::os::windows::ffi::OsStrExt;
    value.encode_wide().count()
}

#[cfg(windows)]
fn truncate_component(value: &OsStr, max_units: usize) -> OsString {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let mut units: Vec<_> = value.encode_wide().take(max_units).collect();
    if units
        .last()
        .is_some_and(|unit| (0xD800..=0xDBFF).contains(unit))
    {
        units.pop();
    }
    OsString::from_wide(&units)
}

#[cfg(not(any(unix, windows)))]
fn component_units(value: &OsStr) -> usize {
    value.to_string_lossy().len()
}

#[cfg(not(any(unix, windows)))]
fn truncate_component(value: &OsStr, max_units: usize) -> OsString {
    let text = value.to_string_lossy();
    let mut end = text.len().min(max_units);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    OsString::from(&text[..end])
}

/// `stem` without a trailing " copy" or " copy N" left by an earlier
/// duplicate, so duplicating "doc copy" yields "doc copy 2" (as Finder does)
/// rather than "doc copy copy". A stem that is only the suffix is kept.
fn strip_copy_suffix(stem: &OsStr) -> &OsStr {
    let Some(text) = stem.to_str() else {
        return stem;
    };
    let without_number = match text.rsplit_once(' ') {
        Some((head, number))
            if !number.is_empty()
                && number.bytes().all(|byte| byte.is_ascii_digit())
                && !number.starts_with('0') =>
        {
            head
        }
        _ => text,
    };
    match without_number.strip_suffix(" copy") {
        Some(base) if !base.is_empty() => OsStr::new(base),
        _ => stem,
    }
}

/// Duplicate a file or directory next to itself, Finder-style. Returns the
/// new path.
pub fn duplicate(path: &Path) -> std::io::Result<PathBuf> {
    duplicate_to_first_free(path, || available_copy_name(path))
}

/// Attempts at claiming a copy name before giving up; each lost race to a
/// concurrent creator moves on to the next free name.
const DUPLICATE_NAME_ATTEMPTS: usize = 16;

/// Claim the name exclusively (`create_new` file, `create_dir`, symlink) before
/// writing, so an entry created between the name probe and the copy is never
/// overwritten: losing that race retries with the next free name.
fn duplicate_to_first_free(
    path: &Path,
    mut next_name: impl FnMut() -> PathBuf,
) -> std::io::Result<PathBuf> {
    let file_type = std::fs::symlink_metadata(path)?.file_type();
    if !(file_type.is_symlink() || file_type.is_dir() || file_type.is_file()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "only files, folders and links can be duplicated",
        ));
    }
    let mut last_error = None;
    for _ in 0..DUPLICATE_NAME_ATTEMPTS {
        let dest = next_name();
        // On APFS, clonefile both claims the name atomically (EEXIST means
        // another creator won it) and makes an instant copy-on-write clone.
        // A placeholder followed by fs::copy would defeat the clone, because
        // std's fclonefileat refuses an existing destination and falls back to
        // a full byte copy.
        #[cfg(target_vendor = "apple")]
        if file_type.is_file() {
            match clone_to_new(path, &dest) {
                Ok(true) => return Ok(dest),
                Ok(false) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    last_error = Some(error);
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
        let claimed = if file_type.is_symlink() {
            copy_symlink(path, &dest)
        } else if file_type.is_dir() {
            std::fs::create_dir(&dest)
        } else {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&dest)
                .map(drop)
        };
        match claimed {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                last_error = Some(error);
                continue;
            }
            Err(error) => return Err(error),
        }
        if file_type.is_dir() {
            fill_new_dir(path, &dest)?;
        } else if file_type.is_file() {
            // The placeholder is ours; fs::copy truncates it and keeps
            // permissions/metadata as before.
            if let Err(error) = std::fs::copy(path, &dest) {
                let _ = std::fs::remove_file(&dest);
                return Err(error);
            }
        }
        return Ok(dest);
    }
    Err(last_error.unwrap_or_else(|| std::io::Error::from(std::io::ErrorKind::AlreadyExists)))
}

/// Clone `src` to the new name `dest` with `clonefile`, which fails with
/// EEXIST instead of replacing an existing entry. `Ok(false)` means the volume
/// cannot clone (ENOTSUP/EXDEV) and the caller should byte-copy instead.
#[cfg(target_vendor = "apple")]
fn clone_to_new(src: &Path, dest: &Path) -> std::io::Result<bool> {
    use std::os::unix::ffi::OsStrExt;
    let to_c = |p: &Path| {
        std::ffi::CString::new(p.as_os_str().as_bytes())
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))
    };
    let (src_c, dest_c) = (to_c(src)?, to_c(dest)?);
    // SAFETY: both pointers are valid NUL-terminated paths for the call.
    if unsafe { libc::clonefile(src_c.as_ptr(), dest_c.as_ptr(), 0) } == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(code) if code == libc::ENOTSUP || code == libc::EOPNOTSUPP || code == libc::EXDEV => {
            Ok(false)
        }
        _ => Err(error),
    }
}

/// How a planned transfer consumes space on the target volume, which decides
/// how much of `need` it actually writes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OpClass {
    /// A move. A same-volume move is an instant rename needing no extra space;
    /// a cross-volume move copies to the target first, so it needs the full
    /// size there until the source is removed.
    Move { same_volume: bool },
    /// A byte copy (cross-volume, or a same-volume copy without clone support):
    /// needs the full size on the target.
    Copy,
}

/// Whether a planned transfer fits on the target volume.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpaceVerdict {
    /// The probe has not completed or the platform could not establish free
    /// space. Callers may continue under policy, but must not label this Fits.
    Indeterminate,
    /// Comfortably fits.
    Fits,
    /// Fits, but only by dipping into the safety reserve.
    Tight,
    /// Does not fit; short by this many bytes.
    WontFit { short_by: u64 },
}

/// Decide whether writing `need` bytes for a transfer of class `class` fits in
/// `free` bytes on the target, after subtracting `reclaim` (bytes freed by
/// overwriting existing destinations) and keeping a `reserve` safety margin.
///
/// A same-volume move needs ~0. Copies, including clone attempts, reserve the
/// full logical size because the native clone may fall back to a byte copy.
/// `free == None` is explicitly indeterminate rather than falsely labeled Fits.
pub fn space_verdict(
    need: u64,
    free: Option<u64>,
    class: OpClass,
    reclaim: u64,
    reserve: u64,
) -> SpaceVerdict {
    let need_eff = match class {
        OpClass::Move { same_volume: true } => 0,
        OpClass::Move { same_volume: false } | OpClass::Copy => need,
    };
    let need_eff = need_eff.saturating_sub(reclaim);
    let Some(free) = free else {
        return SpaceVerdict::Indeterminate;
    };
    if need_eff == 0 {
        return SpaceVerdict::Fits;
    }
    if need_eff > free {
        SpaceVerdict::WontFit {
            short_by: need_eff - free,
        }
    } else if need_eff
        .checked_add(reserve)
        .is_none_or(|with_reserve| with_reserve > free)
    {
        SpaceVerdict::Tight
    } else {
        SpaceVerdict::Fits
    }
}

/// Compress a file or directory into "<name>.zip" next to it.
/// Runs `ditto` in the background; returns once the process is spawned, and
/// a reaper thread collects it and reports a failed exit (disk full,
/// permission denied) with `ditto`'s stderr in the log and as an error toast.
/// An existing archive is never replaced: like Finder, the name counts up
/// ("name 2.zip", "name 3.zip", ...) because `ditto` would overwrite it.
pub fn compress_to_zip(path: &Path) -> std::io::Result<()> {
    let archive = zip_archive_path(path)?;
    crate::native_effect::spawn_reaped_logging_failure(
        std::process::Command::new("ditto")
            .arg("-c")
            .arg("-k")
            .arg("--sequesterRsrc")
            .arg(path)
            .arg(&archive),
        format!("Compressing {} to {}", path.display(), archive.display()),
    )
}

fn zip_archive_path(path: &Path) -> std::io::Result<PathBuf> {
    let Some(name) = path.file_name() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path has no file name",
        ));
    };
    let parent = path.parent().unwrap_or(Path::new("/"));
    Ok(first_available(|i| {
        let mut archive = name.to_os_string();
        if i > 0 {
            archive.push(format!(" {}", i + 1));
        }
        archive.push(".zip");
        parent.join(archive)
    }))
}

/// Whether two regular files have the same verified BLAKE3 content hash.
/// Hashes are cached only after identity and filesystem-generation revalidation;
/// any read or validation error fails closed.
pub fn files_equal(a: &Path, b: &Path) -> bool {
    crate::verified_hash::files_equal(a, b)
}

/// Content hash of a file, streamed in chunks so large files are not loaded
/// whole. Returns `None` if the file cannot be read. Non-cryptographic (good
/// enough to confirm byte-identity for duplicate detection after a size match).
/// The first 8 bytes of BLAKE3, so the value printed in checksum reports is
/// stable across Rust releases (`DefaultHasher` is not); `io::copy` retries
/// reads interrupted by a signal instead of dropping the file.
#[cfg(test)]
pub fn content_hash(path: &Path) -> Option<u64> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = blake3::Hasher::new();
    std::io::copy(&mut file, &mut hasher).ok()?;
    let digest = hasher.finalize();
    let prefix: [u8; 8] = digest.as_bytes()[..8].try_into().ok()?;
    Some(u64::from_be_bytes(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    #[test]
    fn broken_symlink_errors_distinguish_missing_from_unavailable_targets() {
        use std::io::ErrorKind as K;
        assert_eq!(broken_symlink_result(Ok(())), Some(false));
        for kind in [K::NotFound, K::NotADirectory] {
            assert_eq!(
                broken_symlink_result(Err(std::io::Error::from(kind))),
                Some(true)
            );
        }
        for kind in [K::PermissionDenied, K::Other, K::TimedOut] {
            assert_eq!(broken_symlink_result(Err(std::io::Error::from(kind))), None);
        }
    }

    #[test]
    fn dir_size_sums_nested_files() {
        let tmp = TempDir::new();
        tmp.file("a.bin", "12345");
        tmp.file("sub/b.bin", "123");
        assert_eq!(dir_size_recursive(tmp.path()), 8);
    }

    #[test]
    fn files_equal_compares_bytes_not_just_size() {
        let tmp = TempDir::new();
        let a = tmp.file("a.bin", "hello world");
        let b = tmp.file("b.bin", "hello world");
        let c = tmp.file("c.bin", "hello WORLD"); // same length, different bytes
        let d = tmp.file("d.bin", "hello"); // shorter
        assert!(files_equal(&a, &b), "identical bytes");
        assert!(!files_equal(&a, &c), "same length, different content");
        assert!(!files_equal(&a, &d), "different length");
        assert!(
            !files_equal(&a, Path::new("/no/such/file")),
            "missing -> false"
        );
    }

    #[test]
    fn content_hash_matches_for_identical_bytes() {
        let tmp = TempDir::new();
        let a = tmp.file("a.bin", "hello world");
        let b = tmp.file("b.bin", "hello world");
        let c = tmp.file("c.bin", "hello WORLD");
        assert_eq!(content_hash(&a), content_hash(&b), "identical -> same hash");
        assert_ne!(content_hash(&a), content_hash(&c), "different -> differ");
        assert!(content_hash(Path::new("/no/such/file")).is_none());
    }

    #[test]
    fn copy_dir_all_replicates_tree() {
        let (src, dst) = (TempDir::new(), TempDir::new());
        src.file("a.txt", "1");
        src.file("sub/b.txt", "22");

        copy_dir_all(src.path(), &dst.path().join("copy")).unwrap();

        assert_eq!(
            std::fs::read_to_string(dst.path().join("copy/a.txt")).unwrap(),
            "1"
        );
        assert_eq!(
            std::fs::read_to_string(dst.path().join("copy/sub/b.txt")).unwrap(),
            "22"
        );
    }

    #[cfg(unix)]
    #[test]
    fn copy_dir_all_preserves_directory_symlinks_without_traversing_them() {
        let (src, dst) = (TempDir::new(), TempDir::new());
        src.file("real/inside.txt", "inside");
        std::os::unix::fs::symlink("real", src.path().join("linked")).unwrap();

        let copy = dst.path().join("copy");
        copy_dir_all(src.path(), &copy).unwrap();

        let copied_link = copy.join("linked");
        assert!(
            std::fs::symlink_metadata(&copied_link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read_link(copied_link).unwrap(), Path::new("real"));
    }

    #[test]
    fn first_available_skips_taken_names() {
        let tmp = TempDir::new();
        tmp.dir("New Folder");
        tmp.dir("New Folder 1");

        let picked = first_available(|i| {
            if i == 0 {
                tmp.path().join("New Folder")
            } else {
                tmp.path().join(format!("New Folder {}", i))
            }
        });
        assert_eq!(picked, tmp.path().join("New Folder 2"));
    }

    #[test]
    fn duplicate_appends_copy_suffix_and_counts_up() {
        let tmp = TempDir::new();
        let f = tmp.file("doc.txt", "data");

        let first = duplicate(&f).unwrap();
        assert_eq!(first, tmp.path().join("doc copy.txt"));
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "data");

        let second = duplicate(&f).unwrap();
        assert_eq!(second, tmp.path().join("doc copy 2.txt"));
    }

    #[test]
    fn copy_names_reserve_room_for_suffix_and_extension() {
        let stem = "a".repeat(251);
        let first = copy_leaf_name(OsStr::new(&stem), Some(OsStr::new("txt")), 0);
        let numbered = copy_leaf_name(OsStr::new(&stem), Some(OsStr::new("txt")), 999_998);

        assert!(component_units(&first) <= MAX_COPY_LEAF_UNITS);
        assert!(component_units(&numbered) <= MAX_COPY_LEAF_UNITS);
        assert!(first.to_string_lossy().ends_with(" copy.txt"));
        assert!(numbered.to_string_lossy().ends_with(" copy 999999.txt"));
    }

    #[test]
    fn copy_name_truncation_keeps_unicode_character_boundaries() {
        let stem = "🙂".repeat(63);
        let name = copy_leaf_name(OsStr::new(&stem), Some(OsStr::new("txt")), 0);
        let text = name.to_str().expect("a valid UTF-8 stem must stay valid");

        assert!(component_units(&name) <= MAX_COPY_LEAF_UNITS);
        assert!(text.ends_with(" copy.txt"));
        assert!(!text.contains('\u{fffd}'));
    }

    #[test]
    fn duplicating_a_copy_counts_up_instead_of_stacking_suffixes() {
        let tmp = TempDir::new();
        let copy = tmp.file("doc copy.txt", "data");

        let next = duplicate(&copy).unwrap();

        assert_eq!(next, tmp.path().join("doc copy 2.txt"));
        let numbered = duplicate(&next).unwrap();
        assert_eq!(numbered, tmp.path().join("doc copy 3.txt"));
    }

    #[test]
    fn copy_suffix_strip_keeps_names_that_are_not_copies() {
        let strip = |name: &str| strip_copy_suffix(OsStr::new(name)).to_owned();
        assert_eq!(strip("doc copy"), "doc");
        assert_eq!(strip("doc copy 12"), "doc");
        assert_eq!(strip("doc"), "doc");
        assert_eq!(strip("doc 2"), "doc 2");
        assert_eq!(strip("photocopy"), "photocopy");
        assert_eq!(strip(" copy"), " copy");
        assert_eq!(strip("doc copy 0"), "doc copy 0");
    }

    #[cfg(unix)]
    #[test]
    fn copy_dir_all_keeps_folder_mode_and_mtime() {
        use std::os::unix::fs::PermissionsExt;
        let (src, dst) = (TempDir::new(), TempDir::new());
        src.file("private/a.txt", "1");
        let private = src.path().join("private");
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
        let stamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
        std::fs::File::open(&private)
            .unwrap()
            .set_modified(stamp)
            .unwrap();

        let copy = dst.path().join("copy");
        copy_dir_all(src.path(), &copy).unwrap();

        let metadata = std::fs::metadata(copy.join("private")).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
        assert_eq!(metadata.modified().unwrap(), stamp);
    }

    #[cfg(unix)]
    #[test]
    fn folder_modes_wait_until_the_whole_tree_has_copied() {
        use std::os::unix::fs::PermissionsExt;
        let (src, dst) = (TempDir::new(), TempDir::new());
        src.file("locked/a.txt", "1");
        let locked = src.path().join("locked");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();

        let copy = dst.path().join("copy");
        std::fs::create_dir(&copy).unwrap();
        let mut folders = Vec::new();
        copy_dir_contents(src.path(), &copy, &mut folders).unwrap();
        // Still writable here, so a failure in a later sibling could clean up.
        let mode = std::fs::metadata(copy.join("locked"))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o200, 0);
        assert_eq!(folders, vec![(locked.clone(), copy.join("locked"))]);

        apply_dir_metadata(&folders);
        let mode = std::fs::metadata(copy.join("locked"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o555);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(copy.join("locked"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn failed_copy_cleans_up_after_a_read_only_subfolder() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: `geteuid` has no preconditions and does not retain pointers.
        if unsafe { libc::geteuid() } == 0 {
            // Root ignores both the unreadable file and the read-only folder.
            return;
        }
        let (src, dst) = (TempDir::new(), TempDir::new());
        // Several read-only folders make it likely that at least one is
        // copied before the unreadable file fails, whatever the dir order.
        for index in 0..8 {
            src.file(&format!("locked{index}/a.txt"), "1");
            let locked = src.path().join(format!("locked{index}"));
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        }
        let unreadable = src.file("secret.txt", "x");
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();

        let copy = dst.path().join("copy");
        let result = copy_dir_all(src.path(), &copy);

        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o644)).unwrap();
        for index in 0..8 {
            let locked = src.path().join(format!("locked{index}"));
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let error = result.unwrap_err();
        assert!(!error.to_string().contains("cleanup failed"), "{error}");
        assert!(!copy.exists());
    }

    #[test]
    fn copy_dir_all_failure_removes_the_destination_it_created() {
        // Copying a file as if it were a folder fails after the destination
        // root was created; the error must not leave that root behind.
        let (src, dst) = (TempDir::new(), TempDir::new());
        let file = src.file("plain.txt", "x");
        let copy = dst.path().join("copy");

        let error = copy_dir_all(&file, &copy).unwrap_err();

        assert!(!error.to_string().contains("cleanup failed"), "{error}");
        assert!(!copy.exists());
        // An existing destination is refused before anything is touched.
        let taken = dst.dir("taken");
        dst.file("taken/keep.txt", "keep");
        let error = copy_dir_all(src.path(), &taken).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(
            std::fs::read_to_string(taken.join("keep.txt")).unwrap(),
            "keep"
        );
    }

    #[test]
    fn copy_names_split_dotfiles_bare_and_multi_dot_names() {
        let tmp = TempDir::new();
        for (name, copy) in [
            (".env", ".env copy"),
            ("Makefile", "Makefile copy"),
            ("a.tar.gz", "a.tar copy.gz"),
            (".config.toml", ".config copy.toml"),
        ] {
            let file = tmp.file(name, "x");
            assert_eq!(available_copy_name(&file), tmp.path().join(copy), "{name}");
        }
        // A folder keeps its whole dotted name as the stem.
        let dir = tmp.dir(".git");
        assert_eq!(available_copy_name(&dir), tmp.path().join(".git copy"));
        // A taken copy name moves on to the numbered form.
        tmp.file("Makefile copy", "taken");
        assert_eq!(
            available_copy_name(&tmp.path().join("Makefile")),
            tmp.path().join("Makefile copy 2")
        );
    }

    #[test]
    fn duplicate_never_overwrites_a_name_taken_after_the_probe() {
        let tmp = TempDir::new();
        let f = tmp.file("doc.txt", "data");
        // A concurrent creator took "doc copy.txt" after the name was probed.
        let raced = tmp.file("doc copy.txt", "someone else's");
        let fallback = tmp.path().join("doc copy 2.txt");
        let mut names = vec![fallback.clone(), raced.clone()];
        let dest = duplicate_to_first_free(&f, || names.pop().unwrap()).unwrap();
        assert_eq!(dest, fallback);
        assert_eq!(std::fs::read_to_string(&raced).unwrap(), "someone else's");
        assert_eq!(std::fs::read_to_string(&fallback).unwrap(), "data");
    }

    #[test]
    fn duplicate_of_a_folder_retries_a_raced_name() {
        let tmp = TempDir::new();
        let dir = tmp.dir("src");
        tmp.file("src/a.txt", "a");
        let raced = tmp.dir("src copy");
        tmp.file("src copy/keep.txt", "keep");
        let fallback = tmp.path().join("src copy 2");
        let mut names = vec![fallback.clone(), raced.clone()];
        let dest = duplicate_to_first_free(&dir, || names.pop().unwrap()).unwrap();
        assert_eq!(dest, fallback);
        assert!(!raced.join("a.txt").exists());
        assert_eq!(
            std::fs::read_to_string(fallback.join("a.txt")).unwrap(),
            "a"
        );
    }

    #[test]
    fn content_hash_is_a_stable_blake3_prefix() {
        let tmp = TempDir::new();
        let a = tmp.file("a.bin", "hello world");
        let expected = &blake3::hash(b"hello world").to_hex()[..16];
        assert_eq!(format!("{:016x}", content_hash(&a).unwrap()), expected);
    }

    #[test]
    fn duplicate_keeps_dotted_folder_names_whole() {
        let tmp = TempDir::new();
        let dir = tmp.dir("v1.2");

        assert_eq!(duplicate(&dir).unwrap(), tmp.path().join("v1.2 copy"));
        assert_eq!(duplicate(&dir).unwrap(), tmp.path().join("v1.2 copy 2"));
    }

    // APFS and HFS+ refuse names that are not valid UTF-8 (EILSEQ), so the
    // case cannot arise on macOS.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn duplicate_keeps_non_utf8_name_bytes() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let tmp = TempDir::new();
        let file = tmp.path().join(std::ffi::OsStr::from_bytes(b"caf\xe9.txt"));
        std::fs::write(&file, "x").unwrap();

        let copy = duplicate(&file).unwrap();

        assert_eq!(
            copy.file_name().unwrap().to_os_string().into_vec(),
            b"caf\xe9 copy.txt".to_vec()
        );
    }

    #[cfg(unix)]
    #[test]
    fn duplicate_skips_fifos_inside_folders() {
        let tmp = TempDir::new();
        let dir = tmp.dir("pipes");
        tmp.file("pipes/data.txt", "x");
        let fifo = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(
            dir.join("queue").as_os_str(),
        ))
        .unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(duplicate(&dir).map_err(|error| error.to_string()));
        });

        let copy = receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("duplicate blocked on a FIFO")
            .unwrap();

        assert_eq!(std::fs::read_to_string(copy.join("data.txt")).unwrap(), "x");
        assert!(!path_is_taken(&copy.join("queue")));
    }

    #[test]
    fn zip_archive_name_counts_up_instead_of_replacing() {
        let tmp = TempDir::new();
        let dir = tmp.dir("photos");
        assert_eq!(
            zip_archive_path(&dir).unwrap(),
            tmp.path().join("photos.zip")
        );
        tmp.file("photos.zip", "old");
        assert_eq!(
            zip_archive_path(&dir).unwrap(),
            tmp.path().join("photos 2.zip")
        );
    }

    #[test]
    fn duplicate_copies_directories_recursively() {
        let tmp = TempDir::new();
        let dir = tmp.dir("sub");
        tmp.file("sub/inner.txt", "x");

        let copy = duplicate(&dir).unwrap();
        assert_eq!(copy, tmp.path().join("sub copy"));
        assert_eq!(
            std::fs::read_to_string(copy.join("inner.txt")).unwrap(),
            "x"
        );
    }

    #[test]
    fn write_atomic_replaces_contents_and_leaves_no_temp() {
        let tmp = TempDir::new();
        let path = tmp.path().join("data.json");
        assert!(write_atomic(&path, "first"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first");
        // A second write replaces, not appends.
        assert!(write_atomic(&path, "second"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "second");
        // No stray temp sibling is left behind.
        let mut temp = path.as_os_str().to_owned();
        temp.push(".tmp");
        assert!(!Path::new(&temp).exists());
    }

    #[cfg(unix)]
    #[test]
    fn private_directory_rejects_symlinks_and_uses_owner_only_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let tmp = TempDir::new();
        let directory = tmp.path().join("private");
        assert!(ensure_private_directory(&directory).is_ok());
        assert_eq!(
            std::fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );

        let target = tmp.dir("target");
        let link = tmp.path().join("link");
        symlink(target, &link).unwrap();
        assert!(ensure_private_directory(&link).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn private_directory_owned_by_another_user_names_the_owner() {
        let tmp = TempDir::new();
        let directory = tmp.dir("foreign");
        // Only root can give a directory away; elsewhere there is nothing to test.
        if std::os::unix::fs::chown(&directory, Some(4242), None).is_err() {
            return;
        }
        let error = ensure_private_directory(&directory).unwrap_err();
        assert!(error.to_string().contains("owned by uid 4242"), "{error}");

        let message =
            config_fallback_message(&directory, &error, Path::new("/tmp/commander-0"), &Ok(()));
        assert!(
            message.contains(&directory.display().to_string()),
            "{message}"
        );
        assert!(message.contains("owned by uid 4242"), "{message}");
        assert!(message.contains("/tmp/commander-0"), "{message}");
    }

    #[test]
    fn config_dir_warning_is_kept_for_the_logger() {
        let cell = std::sync::OnceLock::new();
        assert!(record_warning_once(&cell, "first".to_owned()));
        assert!(!record_warning_once(&cell, "second".to_owned()));
        // The first warning stays retrievable for `logging::init` to log.
        assert_eq!(cell.get().map(String::as_str), Some("first"));
    }

    #[test]
    fn failed_atomic_write_names_the_path_and_os_error() {
        let tmp = TempDir::new();
        let blocker = tmp.file("blocker", "a file, not a directory");
        let path = blocker.join("store.json");

        let error = try_write_atomic(&path, "{}").unwrap_err();

        assert!(error.contains(&path.display().to_string()), "{error}");
        assert!(error.contains("could not "), "{error}");
        assert!(!write_atomic(&path, "{}"));
    }

    #[test]
    fn space_verdict_classes_and_boundaries() {
        use OpClass::*;
        use SpaceVerdict::*;

        // A same-volume move needs ~0, so it fits even when size dwarfs free.
        assert_eq!(
            space_verdict(1_000, Some(10), Move { same_volume: true }, 0, 0),
            Fits
        );

        // Cross-volume move and plain copy need the full size.
        assert_eq!(
            space_verdict(1_000, Some(10), Move { same_volume: false }, 0, 0),
            WontFit { short_by: 990 }
        );
        assert_eq!(
            space_verdict(100, Some(40), Copy, 0, 0),
            WontFit { short_by: 60 }
        );
        assert_eq!(space_verdict(40, Some(100), Copy, 0, 0), Fits);

        // Overwrites reclaim space, lowering the effective need.
        assert_eq!(space_verdict(100, Some(40), Copy, 70, 0), Fits);
        assert_eq!(
            space_verdict(100, Some(40), Copy, 30, 0),
            WontFit { short_by: 30 }
        );

        // A reserve pushes a just-fits copy into Tight, then WontFit.
        assert_eq!(space_verdict(100, Some(100), Copy, 0, 0), Fits);
        assert_eq!(space_verdict(100, Some(100), Copy, 0, 10), Tight);
        assert_eq!(
            space_verdict(100, Some(100), Copy, 0, 0),
            Fits,
            "exact fit with no reserve is Fits, not WontFit"
        );
        assert_eq!(
            space_verdict(u64::MAX, Some(u64::MAX), Copy, 0, 1),
            Tight,
            "reserve overflow cannot be mislabeled Fits"
        );

        // Unknown free space is non-blocking policy, but never mislabeled Fits.
        assert_eq!(space_verdict(u64::MAX, None, Copy, 0, 0), Indeterminate);
        assert_eq!(
            space_verdict(u64::MAX, None, Move { same_volume: true }, 0, 0),
            Indeterminate
        );
    }

    #[test]
    fn is_within_or_equal_detects_self_and_subtree() {
        let tmp = TempDir::new();
        let a = tmp.dir("a");
        tmp.dir("a/sub");
        let b = tmp.dir("b");

        // Same path, and a path inside the subtree.
        assert!(is_within_or_equal(&a, &a));
        assert!(is_within_or_equal(&a.join("sub").join("a"), &a));
        // A sibling is not inside.
        assert!(!is_within_or_equal(&b, &a));
        // A name that is a string prefix but not a path prefix.
        assert!(!is_within_or_equal(&tmp.path().join("ab"), &a));
    }

    #[test]
    fn is_within_or_equal_handles_nonexistent_dest() {
        let tmp = TempDir::new();
        let a = tmp.dir("a");
        // dest does not exist yet but its parent (a/sub) does.
        tmp.dir("a/sub");
        assert!(is_within_or_equal(&a.join("sub").join("new"), &a));
    }

    #[test]
    fn is_within_or_equal_falls_back_to_a_lexical_check_without_a_parent() {
        let tmp = TempDir::new();
        let a = tmp.dir("a");
        // Neither `missing` nor its parent exists, so nothing canonicalizes.
        assert!(is_within_or_equal(&a.join("missing").join("new"), &a));
        assert!(!is_within_or_equal(
            &tmp.path().join("other").join("missing").join("new"),
            &a
        ));
        // Still a path-component check, not a string prefix.
        assert!(!is_within_or_equal(
            &tmp.path().join("ab").join("missing").join("new"),
            &a
        ));
    }

    #[test]
    #[cfg(unix)]
    fn is_within_or_equal_sees_through_a_symlinked_destination() {
        // `link` points back into `a`, so `link/new` is really `a/new` even
        // though it is not a lexical prefix of `a`. Canonicalization must catch
        // it; a naive string check would not.
        let tmp = TempDir::new();
        let a = tmp.dir("a");
        std::os::unix::fs::symlink(&a, tmp.path().join("link")).unwrap();
        assert!(is_within_or_equal(&tmp.path().join("link").join("new"), &a));
    }

    #[test]
    fn is_within_or_equal_refuses_when_source_cannot_be_resolved() {
        // A source that does not exist cannot be reasoned about; refuse rather
        // than fall back to an unverifiable lexical comparison.
        let tmp = TempDir::new();
        let missing = tmp.path().join("gone");
        assert!(is_within_or_equal(&tmp.path().join("dest"), &missing));
    }
}
