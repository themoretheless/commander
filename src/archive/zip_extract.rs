//! ZIP member extraction with cancellation, symlink containment and metadata restore.

use super::*;

/// Keep cancellation responsive during encrypted authentication tails too,
/// where a codec has already reached EOS and the outer copy loop cannot poll.
pub(super) struct ZipExtractionInput<'a, R> {
    pub(super) reader: R,
    pub(super) cancelled: &'a AtomicBool,
}
impl<R: Read> Read for ZipExtractionInput<'_, R> {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        if self.cancelled.load(Ordering::Acquire) {
            // Interrupted would be retried by read_exact; cancellation is terminal.
            return Err(std::io::Error::other("Extraction cancelled"));
        }
        let length = bytes.len().min(64 * 1024);
        self.reader.read(&mut bytes[..length])
    }
}
impl<R: std::io::Seek> std::io::Seek for ZipExtractionInput<'_, R> {
    fn seek(&mut self, position: std::io::SeekFrom) -> std::io::Result<u64> {
        self.reader.seek(position)
    }
}

pub(super) fn extract_zip_members(
    archive_path: &Path,
    dest_dir: &Path,
    member_indexes: &[usize],
    cancelled: &AtomicBool,
    password: Option<&[u8]>,
    options: ExtractOptions,
    progress: Option<&ExtractProgressState>,
) -> Result<ExtractReport, String> {
    let file = fs::File::open(archive_path)
        .map_err(|error| format!("Could not open archive {}: {error}", archive_path.display()))?;
    if cancelled.load(Ordering::Acquire) {
        return Ok(ExtractReport {
            errors: vec!["Extraction cancelled".into()],
            ..ExtractReport::default()
        });
    }
    let input = ZipExtractionInput {
        reader: file,
        cancelled,
    };
    let mut archive = zip::ZipArchive::new(input)
        .map_err(|error| format!("Could not read archive {}: {error}", archive_path.display()))?;
    let root = crate::fs_at::BoundDirectory::open(dest_dir)
        .map_err(|e| format!("Could not bind extraction folder: {e}"))?;
    let mut report = ExtractReport::default();
    // Per-parent next free rename-existing suffix, so a archive of many
    // same-named members does not re-probe every earlier number.
    let mut next_number: std::collections::HashMap<PathBuf, u32> = std::collections::HashMap::new();
    // Directory modes/times are applied after every entry exists: a read-only
    // directory would otherwise reject the children created after it.
    let mut directory_metadata: Vec<(PathBuf, Option<u32>, Option<std::time::SystemTime>)> =
        Vec::new();
    // Every created symlink is re-checked after the loop: its resolved target
    // may run through another link that this archive creates later, so a chain
    // can climb out of the destination even though each target passed the
    // lexical check.
    let mut created_links: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (processed, &index) in member_indexes.iter().enumerate() {
        if cancelled.load(Ordering::Acquire) {
            report.errors.push("Extraction cancelled".to_string());
            break;
        }
        // The browser lists members by name, never by index, so errors name
        // the member even when decoding cannot start (encrypted or an
        // unsupported method).
        let label = archive
            .name_for_index(index)
            .and_then(Result::ok)
            .map_or_else(|| format!("#{index}"), |name| name.into_owned());
        if let Some(progress) = progress {
            let mut snapshot = progress
                .zip
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            snapshot.processed = processed;
            snapshot.current = Some(label.clone());
        }
        let mut entry = match crate::zip_reader::open_with_password(&mut archive, index, password) {
            Ok(entry) => entry,
            Err(error) => {
                report
                    .errors
                    .push(format!("Could not open member {label}: {error}"));
                continue;
            }
        };
        let Some(enclosed) = entry.enclosed_name() else {
            report.errors.push(format!("Skipped unsafe member {label}"));
            continue;
        };
        if entry.is_dir() {
            // Even an empty encrypted directory has an authentication tag.
            // Verify it before creating the directory; the password verifier
            // alone is not proof that the password/data is correct.
            if entry.encrypted()
                && let Err(error) = std::io::copy(&mut entry, &mut std::io::sink())
            {
                report
                    .errors
                    .push(format!("Could not verify directory {label}: {error}"));
                continue;
            }
            if options.flatten {
                report.skipped_dirs += 1;
                continue;
            }
            match member_directory(&root, &enclosed) {
                Ok(_) => {
                    report.skipped_dirs += 1;
                    directory_metadata.push((
                        enclosed.clone(),
                        entry.unix_mode(),
                        zip_member_mtime(&entry),
                    ));
                }
                Err(error) => report.errors.push(format!("Skipped {label}: {error}")),
            }
            continue;
        }
        let is_symlink = entry
            .unix_mode()
            .is_some_and(|mode| mode & 0o170_000 == 0o120_000);
        let out_path = if options.flatten {
            if is_symlink {
                report.skipped_links += 1;
                continue;
            }
            let Some(name) = enclosed.file_name().filter(|name| {
                matches!(
                    Path::new(name).components().next(),
                    Some(std::path::Component::Normal(_))
                ) && (!cfg!(windows) || !name.as_encoded_bytes().contains(&b':'))
            }) else {
                report
                    .errors
                    .push(format!("Skipped unsafe filename for {label}"));
                continue;
            };
            dest_dir.join(name)
        } else {
            dest_dir.join(&enclosed)
        };
        let relative = out_path
            .strip_prefix(dest_dir)
            .expect("joined to extraction root");
        let Some(name) = relative.file_name() else {
            report.errors.push(format!("Skipped unsafe member {label}"));
            continue;
        };
        let parent = match member_directory(&root, relative.parent().unwrap_or(Path::new(""))) {
            Ok(parent) => parent,
            Err(error) => {
                report.errors.push(format!("Skipped {label}: {error}"));
                continue;
            }
        };
        if is_symlink {
            let target = match read_zip_symlink_target(&mut entry) {
                Ok(target) => target,
                Err(error) => {
                    report.errors.push(error);
                    continue;
                }
            };
            let target = Path::new(&target);
            if !symlink_target_stays_inside(&enclosed, target) {
                report.errors.push(format!(
                    "Skipped unsafe symlink {label} -> {}",
                    target.display()
                ));
                continue;
            }
            match parent.create_file_symlink(target, name) {
                Ok(()) => {
                    report.extracted += 1;
                    // Validate the composed chain once every member exists:
                    // a link may point at another link created later.
                    created_links.push((relative.to_path_buf(), enclosed));
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    report.skipped_existing += 1;
                }
                Err(error) => report.errors.push(format!(
                    "Could not create symlink {}: {error}",
                    enclosed.display()
                )),
            }
            continue;
        }
        let next = next_number.entry(relative.to_path_buf()).or_insert(0);
        match create_zip_output(
            &parent,
            Path::new(name),
            options.rename_existing,
            next,
            cancelled,
        ) {
            Ok(None) => report.skipped_existing += 1,
            Ok(Some((created_path, mut out))) => {
                match copy_until_cancelled(
                    &mut entry,
                    &mut out,
                    cancelled,
                    progress.map(|progress| &progress.zip_bytes_written),
                ) {
                    Ok(true) => {
                        apply_zip_metadata(&out, &entry);
                        report.extracted += 1;
                        report.renamed += usize::from(created_path != Path::new(name));
                    }
                    Ok(false) => {
                        // Cancelled mid-member: never leave a truncated file.
                        drop(out);
                        let _ = parent.remove_file(created_path.as_os_str());
                        report.errors.push("Extraction cancelled".to_string());
                        break;
                    }
                    Err(error) => {
                        drop(out);
                        let _ = parent.remove_file(created_path.as_os_str());
                        report.errors.push(format!(
                            "Could not write {}: {error}",
                            created_path.display()
                        ));
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                report.errors.push("Extraction cancelled".to_string());
                break;
            }
            Err(error) => report
                .errors
                .push(format!("Could not create {}: {error}", out_path.display())),
        }
    }
    apply_directory_metadata(dest_dir, directory_metadata);
    validate_created_links(dest_dir, created_links, &mut report);
    if !cancelled.load(Ordering::Acquire)
        && let Some(progress) = progress
    {
        let mut snapshot = progress
            .zip
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        snapshot.processed = member_indexes.len();
        snapshot.current = None;
    }
    Ok(report)
}

fn read_zip_symlink_target<R: Read>(
    entry: &mut crate::zip_reader::Member<'_, R>,
) -> Result<String, String> {
    let oversized = entry.size() > 4_096;
    let mut bytes = Vec::new();
    if let Err(error) = (&mut *entry).take(4_097).read_to_end(&mut bytes) {
        return Err(format!("Could not read symlink: {error}"));
    }
    let Ok(target) = String::from_utf8(bytes) else {
        return Err("Skipped symlink with a non-UTF-8 target".to_string());
    };
    if oversized {
        return Err(format!("Skipped oversized symlink target: {target}"));
    }
    Ok(target)
}

/// Remove created symlinks whose fully resolved target leaves the destination.
/// The check runs after extraction because a link may traverse another link
/// that appears later in the archive.
fn validate_created_links(
    dest_dir: &Path,
    created: Vec<(PathBuf, PathBuf)>,
    report: &mut ExtractReport,
) {
    if created.is_empty() {
        return;
    }
    let Ok(canonical_dest) = fs::canonicalize(dest_dir) else {
        for (relative, _) in &created {
            let _ = fs::remove_file(dest_dir.join(relative));
        }
        report.extracted = report.extracted.saturating_sub(created.len());
        report.errors.push(
            "Could not verify extracted symlinks; they were removed from the destination"
                .to_string(),
        );
        return;
    };
    for (relative, member) in created {
        let link_path = dest_dir.join(&relative);
        let parent = fs::canonicalize(link_path.parent().unwrap_or(dest_dir)).ok();
        let stays_inside = parent.is_some_and(|parent| {
            parent.starts_with(&canonical_dest)
                && fs::read_link(&link_path).ok().is_some_and(|target| {
                    resolve_symlink_target(parent, &target, &canonical_dest, 0).is_some()
                })
        });
        if stays_inside {
            continue;
        }
        // Only the link is removed; its target is untouched.
        let _ = fs::remove_file(&link_path);
        report.extracted = report.extracted.saturating_sub(1);
        report.errors.push(format!(
            "Skipped symlink {} whose resolved target leaves the destination",
            member.display()
        ));
    }
}

/// Resolve `target` from `start`, following symlinks (even dangling ones) and
/// returning the resolved path only when every step stays under `root`.
fn resolve_symlink_target(
    mut current: PathBuf,
    target: &Path,
    root: &Path,
    depth: u32,
) -> Option<PathBuf> {
    const MAX_DEPTH: u32 = 40;
    if depth > MAX_DEPTH {
        return None;
    }
    for component in target.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                current.pop();
            }
            std::path::Component::Normal(name) => {
                let candidate = current.join(name);
                if fs::symlink_metadata(&candidate).is_ok_and(|meta| meta.file_type().is_symlink())
                {
                    let link = fs::read_link(&candidate).ok()?;
                    let base = fs::canonicalize(candidate.parent()?).ok()?;
                    current = resolve_symlink_target(base, &link, root, depth + 1)?;
                } else {
                    current = candidate;
                }
            }
            std::path::Component::RootDir | std::path::Component::Prefix(_) => return None,
        }
        if !current.starts_with(root) {
            return None;
        }
    }
    Some(current)
}

fn create_zip_output(
    parent: &crate::fs_at::BoundDirectory,
    path: &Path,
    rename_existing: bool,
    next_number: &mut u32,
    cancelled: &AtomicBool,
) -> std::io::Result<Option<(std::path::PathBuf, fs::File)>> {
    use std::io::{Error, ErrorKind};

    // Only the rename policy may resume numbering: without it the base name
    // decides between "create" and "skip", so every call starts there.
    let start = if rename_existing { *next_number } else { 0 };
    for number in start..=9_999 {
        if cancelled.load(Ordering::Acquire) {
            return Err(Error::new(ErrorKind::Interrupted, "Extraction cancelled"));
        }
        let candidate = if number == 0 {
            path.to_path_buf()
        } else {
            let mut name = path
                .file_stem()
                .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "Missing output filename"))?
                .to_os_string();
            name.push(format!(" ({number})"));
            if let Some(extension) = path.extension() {
                name.push(".");
                name.push(extension);
            }
            path.with_file_name(name)
        };
        match parent.create_new_file(candidate.as_os_str()) {
            Ok(file) => {
                *next_number = number.saturating_add(1);
                return Ok(Some((candidate, file)));
            }
            // Some platforms report an existing directory as access denied.
            Err(error)
                if error.kind() == ErrorKind::AlreadyExists
                    || (cfg!(windows)
                        && fs::symlink_metadata(parent.path().join(&candidate)).is_ok()) =>
            {
                if !rename_existing {
                    return Ok(None);
                }
            }
            Err(error) => return Err(error),
        }
    }
    Err(Error::new(
        ErrorKind::AlreadyExists,
        "No free numbered output filename",
    ))
}

fn member_directory<'a>(
    root: &'a crate::fs_at::BoundDirectory,
    relative: &Path,
) -> std::io::Result<MemberDirectory<'a>> {
    let mut folder = MemberDirectory::Root(root);
    for component in relative.components() {
        if component == std::path::Component::CurDir {
            continue;
        }
        let std::path::Component::Normal(name) = component else {
            return Err(std::io::Error::other("invalid member path component"));
        };
        let child = match folder.open_child_directory(name) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match folder.create_directory(name) {
                    Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
                        return Err(error);
                    }
                    _ => folder.open_child_directory(name),
                }
            }
            result => result,
        };
        folder = MemberDirectory::Child(child.map_err(|error| {
            if fs::symlink_metadata(folder.path().join(name)).is_ok_and(|m| m.is_symlink()) {
                std::io::Error::other("a folder on its path is a symbolic link")
            } else {
                error
            }
        })?);
    }
    Ok(folder)
}

enum MemberDirectory<'a> {
    Root(&'a crate::fs_at::BoundDirectory),
    Child(crate::fs_at::BoundDirectory),
}
impl std::ops::Deref for MemberDirectory<'_> {
    type Target = crate::fs_at::BoundDirectory;
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Root(root) => root,
            Self::Child(child) => child,
        }
    }
}

fn symlink_target_stays_inside(member: &Path, target: &Path) -> bool {
    if target.as_os_str().is_empty() || target.is_absolute() {
        return false;
    }
    let mut depth = member
        .parent()
        .map_or(0, |parent| parent.components().count());
    for component in target.components() {
        match component {
            std::path::Component::Normal(_) => depth += 1,
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir if depth > 0 => depth -= 1,
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => return false,
        }
    }
    true
}

/// Copy `reader` to `writer` in chunks, checking `cancelled` between them so
/// closing the dialog stops a large member promptly. `Ok(false)` = cancelled.
pub(super) fn copy_until_cancelled(
    reader: &mut impl Read,
    writer: &mut impl std::io::Write,
    cancelled: &AtomicBool,
    bytes_written: Option<&AtomicU64>,
) -> std::io::Result<bool> {
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        if cancelled.load(Ordering::Acquire) {
            return Ok(false);
        }
        let read = match reader.read(&mut buf) {
            Ok(0) => return Ok(true),
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        writer.write_all(&buf[..read])?;
        if let Some(bytes_written) = bytes_written {
            bytes_written.fetch_add(read as u64, Ordering::Relaxed);
        }
    }
}

/// Apply a directory member's mode and time once the whole tree exists.
/// Permissions are masked to rwx, matching file members: archive setuid and
/// sticky bits are not restored. Best effort, like file metadata.
fn apply_directory_metadata(
    dest_dir: &Path,
    entries: Vec<(PathBuf, Option<u32>, Option<std::time::SystemTime>)>,
) {
    // Deepest first; a child's chmod does not need a writable parent.
    let mut entries = entries;
    entries.sort_by_key(|(path, _, _)| std::cmp::Reverse(path.components().count()));
    for (relative, mode, modified) in entries {
        let Ok(directory) = fs::File::open(dest_dir.join(&relative)) else {
            continue;
        };
        #[cfg(unix)]
        if let Some(mode) = mode {
            use std::os::unix::fs::PermissionsExt;
            if let Err(error) = directory.set_permissions(fs::Permissions::from_mode(mode & 0o777))
            {
                log::debug!(
                    "zip extract: could not set mode of directory {}: {error}",
                    relative.display()
                );
            }
        }
        #[cfg(not(unix))]
        let _ = mode;
        if let Some(modified) = modified
            && let Err(error) = directory.set_modified(modified)
        {
            log::debug!(
                "zip extract: could not set mtime of directory {}: {error}",
                relative.display()
            );
        }
    }
}

/// Restore the member's permission bits and modification time, as the tar
/// path does, so extracted scripts stay executable and files keep their
/// dates. Best effort: a failure leaves the defaults and is only logged.
fn apply_zip_metadata<R: Read>(out: &fs::File, entry: &zip::read::ZipFile<'_, R>) {
    let name = entry
        .name()
        .map_or_else(|_| "<invalid member name>".into(), |name| name.into_owned());
    #[cfg(unix)]
    if let Some(mode) = entry.unix_mode() {
        use std::os::unix::fs::PermissionsExt;
        // Only rwx bits: setuid/setgid/sticky from an archive are not kept.
        if let Err(error) = out.set_permissions(fs::Permissions::from_mode(mode & 0o777)) {
            log::debug!("zip extract: could not set mode of {}: {error}", name);
        }
    }
    if let Some(modified) = zip_member_mtime(entry)
        && let Err(error) = out.set_modified(modified)
    {
        log::debug!("zip extract: could not set mtime of {}: {error}", name);
    }
}

/// A member's modification time: the UTC extended-timestamp field when the
/// archiver wrote one, else the MS-DOS field, which is local time.
fn zip_member_mtime<R: Read>(entry: &zip::read::ZipFile<'_, R>) -> Option<std::time::SystemTime> {
    let extended = entry.extra_data_fields().find_map(|field| match field {
        zip::extra_fields::ExtraField::ExtendedTimestamp(ts) => ts.mod_time(),
        _ => None,
    });
    if let Some(secs) = extended {
        return Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(u64::from(secs)));
    }
    dos_time_to_system(entry.last_modified()?)
}

pub(super) fn dos_time_to_system(time: zip::DateTime) -> Option<std::time::SystemTime> {
    let local = jiff::civil::DateTime::new(
        time.year().try_into().ok()?,
        time.month().try_into().ok()?,
        time.day().try_into().ok()?,
        time.hour().try_into().ok()?,
        time.minute().try_into().ok()?,
        time.second().try_into().ok()?,
        0,
    )
    .ok()?;
    let candidate = jiff::tz::TimeZone::system().to_ambiguous_timestamp(local);
    if matches!(candidate.offset(), jiff::tz::AmbiguousOffset::Gap { .. }) {
        return None;
    }
    candidate.earlier().ok()?.try_into().ok()
}
