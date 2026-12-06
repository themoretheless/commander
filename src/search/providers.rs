//! Search providers: filesystem walk, archive members and the content index.

use super::*;

#[cfg(unix)]
fn filesystem_device(path: &Path, follow: bool) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    let metadata = if follow {
        std::fs::metadata(path)
    } else {
        std::fs::symlink_metadata(path)
    };
    metadata.ok().map(|metadata| metadata.dev())
}

#[cfg(not(unix))]
fn filesystem_device(_: &Path, _: bool) -> Option<u64> {
    None
}

/// Compare resolved paths because a link can point to an ancestor through a
/// relative path or through another link.
fn links_to_walk_ancestor(path: &Path, root: &Path) -> std::io::Result<bool> {
    let target = path.canonicalize()?;
    for ancestor in path
        .ancestors()
        .skip(1)
        .take_while(|path| path.starts_with(root))
    {
        if ancestor.canonicalize()? == target {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A marker is a lexical child, independent of hidden filters and link targets.
fn directory_has_marker(path: &Path, markers: &[String]) -> std::io::Result<bool> {
    for marker in markers {
        match std::fs::symlink_metadata(path.join(marker)) {
            Ok(_) => return Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

fn directory_is_marked(path: &Path, request: &ProviderRequest) -> bool {
    directory_has_marker(path, &request.directory_markers).unwrap_or_else(|error| {
        request.note_filesystem_error(|| {
            format!(
                "Could not check folder markers in {}: {error}",
                path.display()
            )
        });
        true
    })
}

fn native_candidate(
    entry: FileEntry,
    metadata: &std::fs::Metadata,
    requires_empty: bool,
    requires_broken_symlink: bool,
) -> SearchCandidate {
    let filesystem = entry_identity_parts(metadata);
    let is_empty = requires_empty
        .then(|| crate::fs_util::observed_empty(&entry.path, metadata))
        .flatten();
    let is_broken_symlink = requires_broken_symlink
        .then(|| crate::fs_util::observed_broken_symlink(&entry.path, metadata))
        .flatten();
    SearchCandidate {
        location: SearchLocation::Native(entry.path.clone()),
        identity: FileIdentity::from_metadata(&entry.path, metadata),
        entry,
        is_symlink: Some(metadata.file_type().is_symlink()),
        is_executable: crate::query::executable_file(metadata),
        is_regular: Some(metadata.is_file()),
        unix_mode: crate::query::unix_mode(&metadata.permissions()),
        owner_uid: crate::query::native_uid(metadata),
        owner_gid: crate::query::native_gid(metadata),
        device_id: filesystem.map(|parts| parts.0),
        inode: filesystem.map(|parts| parts.1),
        file_type_bits: crate::query::native_file_type_bits(metadata),
        is_empty,
        is_broken_symlink,
        accessed: metadata.accessed().ok(),
        content: CandidateContent::OnDisk,
    }
}

pub(super) struct FilesystemProvider {
    root: PathBuf,
}

impl FilesystemProvider {
    pub(super) const fn new(root: PathBuf) -> Self {
        Self { root }
    }
}

impl SearchProvider for FilesystemProvider {
    fn id(&self) -> &'static str {
        "live-search"
    }

    fn label(&self) -> &'static str {
        "Live + archives"
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn visit(&mut self, request: &ProviderRequest, emit: &mut dyn FnMut(ProviderRecord) -> bool) {
        if directory_is_marked(&self.root, request) {
            return;
        }
        let mut archive_budget = crate::archive::SearchBudget::default();
        let follow_symlinks = request.follow_symlinks;
        let mut walk = jwalk::WalkDir::new(&self.root)
            .skip_hidden(false)
            .follow_links(follow_symlinks);
        if let Some(depth) = request.max_depth {
            walk = walk.max_depth(depth);
        }
        let root_device = if request.one_file_system {
            let Some(device) = filesystem_device(&self.root, true) else {
                request.note_filesystem_error(|| {
                    format!(
                        "Could not identify the file system for {}",
                        self.root.display()
                    )
                });
                return;
            };
            Some(device)
        } else {
            None
        };
        let ignore_rules = request
            .uses_ignore_rules()
            .then(|| Arc::new(std::sync::Mutex::new(request.ignore_rules(&self.root))));
        let unverified_directories =
            Arc::new(std::sync::Mutex::new(FilesystemDiagnostics::default()));
        let prune_query = request.prune_query.clone();
        if follow_symlinks
            || prune_query.is_some()
            || ignore_rules.is_some()
            || root_device.is_some()
            || !request.exclusions.is_empty()
            || !request.directory_exclusions.is_empty()
            || !request.directory_markers.is_empty()
            || request.hidden_mode == crate::query::HiddenMode::Exclude
        {
            let ignore_rules = ignore_rules.clone();
            let exclusions = Arc::clone(&request.exclusions);
            let directory_exclusions = Arc::clone(&request.directory_exclusions);
            let directory_markers = Arc::clone(&request.directory_markers);
            let root = self.root.clone();
            let exclude_hidden = request.hidden_mode == crate::query::HiddenMode::Exclude;
            let unverified_directories = Arc::clone(&unverified_directories);
            walk = walk.process_read_dir(move |_, _, _, children| {
                children.retain_mut(|result| {
                    let Ok(entry) = result else {
                        return true;
                    };
                    if entry.depth == 0 {
                        return true;
                    }
                    let name = entry.file_name.to_string_lossy();
                    if (exclude_hidden && dot_name(&entry.file_name))
                        || exclusions.iter().any(|pattern| pattern.is_match(&name))
                    {
                        return false;
                    }
                    if let Some(rules) = &ignore_rules
                        && crate::lock_util::recover(rules).is_ignored(
                            &root,
                            &entry.path(),
                            entry.file_type.is_dir(),
                        )
                    {
                        return false;
                    }
                    if !entry.file_type.is_dir() {
                        return true;
                    }
                    let path = entry.path();
                    if directory_exclusions
                        .iter()
                        .any(|pattern| pattern.matches_path(&path, &root))
                    {
                        return false;
                    }
                    let followed_link = follow_symlinks && entry.path_is_symlink();
                    if followed_link {
                        let problem = match links_to_walk_ancestor(&path, &root) {
                            Ok(false) => None,
                            Ok(true) => Some(format!("Symbolic link loop at {}", path.display())),
                            Err(error) => Some(format!(
                                "Could not verify symbolic link target for {}: {error}",
                                path.display()
                            )),
                        };
                        if let Some(problem) = problem {
                            crate::lock_util::recover(&unverified_directories).record(|| problem);
                            return false;
                        }
                    }
                    match directory_has_marker(&path, &directory_markers) {
                        Ok(true) => return false,
                        Ok(false) => {}
                        Err(error) => {
                            crate::lock_util::recover(&unverified_directories).record(|| {
                                format!(
                                    "Could not check folder markers in {}: {error}",
                                    path.display()
                                )
                            });
                            return false;
                        }
                    }
                    if let Some(device) = root_device {
                        match filesystem_device(&path, followed_link) {
                            Some(observed) if observed == device => {}
                            Some(_) => return false,
                            None => {
                                crate::lock_util::recover(&unverified_directories).record(|| {
                                    format!(
                                        "Could not identify the file system for {}",
                                        path.display()
                                    )
                                });
                                return false;
                            }
                        }
                    }
                    if let Some((query, now)) = &prune_query
                        && entry.read_children.is_some()
                        && let Ok(metadata) = std::fs::symlink_metadata(&path)
                        && let Some(folder) = FileEntry::from_meta(path, &metadata)
                    {
                        let candidate = native_candidate(
                            folder,
                            &metadata,
                            query.requires_empty,
                            query.requires_broken_symlink,
                        );
                        if super::worker::evaluate_candidate(query, candidate, &root, *now, &mut 0)
                            .is_some()
                        {
                            entry.read_children = None;
                        }
                    }
                    true
                });
            });
        }
        for item in walk {
            if request.cancelled() {
                break;
            }
            let item = match item {
                Ok(item) => item,
                // A folder the walk could not read: its children are missing
                // from the results, so count it instead of dropping it.
                Err(error) => {
                    request.note_filesystem_error(|| match error.path() {
                        Some(_) => format!("Search could not read an entry: {error}"),
                        None => format!(
                            "Search could not read an entry under {}: {error}",
                            self.root.display()
                        ),
                    });
                    if !emit(None) {
                        break;
                    }
                    continue;
                }
            };
            let path = item.path();
            if path == self.root {
                continue;
            }
            let followed_link = follow_symlinks && item.path_is_symlink();
            // Check the target device, but keep the link's own identity in
            // result rows so actions on the link still address the link.
            if followed_link
                && root_device.is_some_and(|device| filesystem_device(&path, true) != Some(device))
            {
                continue;
            }
            let metadata = match if followed_link {
                std::fs::symlink_metadata(&path).map_err(|error| error.to_string())
            } else {
                item.metadata().map_err(|error| error.to_string())
            } {
                Ok(metadata) => metadata,
                Err(error) => {
                    request.note_filesystem_error(|| {
                        format!("Could not read metadata for {}: {error}", path.display())
                    });
                    if !emit(None) {
                        break;
                    }
                    continue;
                }
            };
            let filesystem = entry_identity_parts(&metadata);
            if root_device.is_some_and(|device| filesystem.map(|parts| parts.0) != Some(device)) {
                continue;
            }
            let Some(entry) = FileEntry::from_meta(path, &metadata) else {
                if !emit(None) {
                    break;
                }
                continue;
            };
            let archive_path = (request.search_archives
                && !entry.is_dir
                && request.max_depth.is_none_or(|max| {
                    search_depth(&entry.path, self.root()).is_some_and(|depth| depth < max)
                })
                && crate::archive::is_supported(&entry.path)
                && crate::trust::allows_auto_archive_inspect(&entry.path))
            .then(|| entry.path.clone());
            if !emit(Some(native_candidate(
                entry,
                &metadata,
                request.requires_empty,
                request.requires_broken_symlink,
            ))) {
                break;
            }
            if let Some(archive_path) = archive_path
                && !ArchiveProvider::visit_path(&archive_path, request, emit, &mut archive_budget)
            {
                break;
            }
        }
        request.merge_filesystem_errors(&crate::lock_util::recover(&unverified_directories));
        if let Some(rules) = ignore_rules {
            request.collect_ignore_diagnostics(&mut crate::lock_util::recover(&rules));
        }
        request.note_archive_budget(&archive_budget);
    }
}

/// Bounded archive topology proof for empty-directory queries. Known children
/// prove nonemptiness even if another part of the inspection is incomplete.
pub(super) struct EmptyDirectoryTracker {
    occupied: std::collections::HashSet<PathBuf>,
    pub(super) bytes: usize,
    pub(super) limit: usize,
    pub(super) complete: bool,
}

impl EmptyDirectoryTracker {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            occupied: Default::default(),
            bytes: 0,
            limit,
            complete: true,
        }
    }
    fn reserve(&mut self, bytes: usize) -> bool {
        if bytes > self.limit.saturating_sub(self.bytes) {
            self.complete = false;
            return false;
        }
        self.bytes += bytes;
        true
    }
    fn key(path: &Path) -> PathBuf {
        // The archive visitor already rejects escaping paths. Ignore a leading
        // ./ as well as redundant separators when comparing enclosed names.
        path.components()
            .filter_map(|component| match component {
                std::path::Component::Normal(name) => Some(name),
                _ => None,
            })
            .collect()
    }
    pub(super) fn observe(&mut self, path: &Path) {
        let path = Self::key(path);
        for ancestor in path
            .ancestors()
            .skip(1)
            .take_while(|path| !path.as_os_str().is_empty())
        {
            if self.occupied.contains(ancestor) {
                continue;
            }
            if !self.reserve(
                ancestor
                    .as_os_str()
                    .as_encoded_bytes()
                    .len()
                    .saturating_add(128),
            ) {
                break;
            }
            self.occupied.insert(ancestor.to_path_buf());
        }
    }
    pub(super) fn reserve_directory(&mut self, path: &Path) -> bool {
        self.reserve(
            path.as_os_str()
                .as_encoded_bytes()
                .len()
                .saturating_mul(2)
                .saturating_add(512),
        )
    }
    pub(super) fn empty(&self, path: &Path, inspection_complete: bool) -> Option<bool> {
        if self.occupied.contains(&Self::key(path)) {
            Some(false)
        } else if self.complete && inspection_complete {
            Some(true)
        } else {
            None
        }
    }
}

pub(super) struct ArchiveProvider {
    archive: PathBuf,
}

impl ArchiveProvider {
    pub(super) fn visit_path(
        archive_path: &Path,
        request: &ProviderRequest,
        emit: &mut dyn FnMut(ProviderRecord) -> bool,
        budget: &mut crate::archive::SearchBudget,
    ) -> bool {
        if !request.search_archives || !crate::trust::allows_auto_archive_inspect(archive_path) {
            return true;
        }
        let metadata = match std::fs::metadata(archive_path) {
            Ok(metadata) => metadata,
            Err(_) => return emit(None),
        };
        let archive_modified = metadata.modified().ok();
        let accessed = metadata.accessed().ok();
        // A member without its own time shows the archive's; format it once.
        let archive_modified_str = modified_label(archive_modified);
        let mut keep_going = true;
        let result = {
            let mut emit_member = |member: crate::archive::SearchMember, is_empty: Option<bool>| {
                if (request.hidden_mode == crate::query::HiddenMode::Exclude
                    && dot_hidden_path(&member.member.path, Path::new("")))
                    || excluded_path(&member.member.path, Path::new(""), &request.exclusions)
                    || excluded_directory_path(
                        &member.member.path,
                        Path::new(""),
                        member.member.is_dir,
                        &request.directory_exclusions,
                    )
                {
                    return true;
                }
                // The virtual path ends in the member's own name.
                if member.member.path.file_name().is_none() {
                    keep_going = emit(None);
                    return keep_going;
                }
                let virtual_path =
                    crate::archive::virtual_member_path(archive_path, &member.member.path);
                let (modified, modified_str) = match member.member.modified {
                    Some(own) => (Some(own), modified_label(Some(own))),
                    None => (archive_modified, archive_modified_str.clone()),
                };
                let Some(entry) = synthetic_entry(
                    virtual_path,
                    member.member.is_dir,
                    member.member.size,
                    modified,
                    modified_str,
                ) else {
                    keep_going = emit(None);
                    return keep_going;
                };
                keep_going = emit(Some(SearchCandidate {
                    is_symlink: Some(member.member.is_symlink),
                    is_executable: member.member.is_executable,
                    is_regular: Some(member.member.is_regular),
                    unix_mode: member.member.unix_mode,
                    owner_uid: member.member.owner_uid,
                    owner_gid: member.member.owner_gid,
                    device_id: None,
                    inode: None,
                    file_type_bits: Some(member.member.file_type_bits),
                    is_empty,
                    is_broken_symlink: (!member.member.is_symlink).then_some(false),
                    entry,
                    identity: FileIdentity::Archive {
                        archive: archive_path.to_path_buf(),
                        member: member.member.path.clone(),
                        index: member.member.index,
                    },
                    accessed,
                    content: CandidateContent::Inline(member.content),
                    location: SearchLocation::ArchiveMember {
                        archive: archive_path.to_path_buf(),
                        member: member.member.path,
                        index: member.member.index,
                    },
                }));
                keep_going
            };
            let mut directories = Vec::new();
            let mut topology = EmptyDirectoryTracker::new(8 * 1024 * 1024);
            let mut stopped = false;
            let content = if request.requires_content {
                crate::archive::SearchContent::Text(request.content_read)
            } else {
                crate::archive::SearchContent::None
            };
            let result = crate::archive::visit_members_with_content(
                archive_path,
                content,
                budget,
                request.archive_password.as_ref().map(|p| p.as_bytes()),
                || request.cancelled(),
                |member| {
                    if request.requires_empty {
                        // Count children before presentation/traversal filters: a hidden
                        // or excluded child still makes its real archive folder nonempty.
                        topology.observe(&member.member.path);
                        if member.member.is_dir {
                            if topology.reserve_directory(&member.member.path) {
                                directories.push(member);
                            } else {
                                // Other known OR branches may still prove this row.
                                let proceed = emit_member(member, None);
                                stopped |= !proceed;
                                return proceed;
                            }
                            return !request.cancelled();
                        }
                    }
                    let is_empty = Some(member.member.is_regular && member.member.size == 0);
                    let proceed = emit_member(member, is_empty);
                    stopped |= !proceed;
                    proceed
                },
            );
            let complete = result.as_ref().is_ok_and(|summary| {
                !summary.cancelled
                    && !summary.members_not_searched
                    && summary.unsafe_members == 0
                    && summary.unreadable_members == 0
            }) && !budget.truncated
                && !request.cancelled();
            if !topology.complete {
                request.archives_capped.set(true);
            }
            if !stopped {
                for member in directories {
                    if request.cancelled() {
                        break;
                    }
                    let is_empty = topology.empty(&member.member.path, complete);
                    if !emit_member(member, is_empty) {
                        break;
                    }
                }
            }
            result
        };
        match result {
            // Content search does not open this format: its members were
            // skipped, so count it rather than drop them silently.
            Ok(summary) if summary.members_not_searched => request.note_unsearched(),
            Ok(_) => {}
            Err(error) => {
                // A corrupt or encrypted archive: its members are not searched.
                request.note_unsearched();
                request.note_archive_error(&error);
                log::info!(target: "commander::search", "archive not searched: {error}");
                if keep_going {
                    keep_going = emit(None);
                }
            }
        }
        keep_going && !request.cancelled()
    }
}

impl SearchProvider for ArchiveProvider {
    fn id(&self) -> &'static str {
        "archive-search"
    }

    fn label(&self) -> &'static str {
        "Archives"
    }

    fn root(&self) -> &Path {
        &self.archive
    }

    fn visit(&mut self, request: &ProviderRequest, emit: &mut dyn FnMut(ProviderRecord) -> bool) {
        let mut budget = crate::archive::SearchBudget::default();
        Self::visit_path(&self.archive, request, emit, &mut budget);
        request.note_archive_budget(&budget);
    }
}

pub(super) struct IndexedProvider {
    pub(super) index: Arc<crate::content_index::RootIndex>,
}

impl SearchProvider for IndexedProvider {
    fn id(&self) -> &'static str {
        "indexed-search"
    }

    fn label(&self) -> &'static str {
        "Index + archives"
    }

    fn root(&self) -> &Path {
        &self.index.root
    }

    fn visit(&mut self, request: &ProviderRequest, emit: &mut dyn FnMut(ProviderRecord) -> bool) {
        let root = self.root();
        if directory_is_marked(root, request) {
            return;
        }
        let mut ignore_rules = request.ignore_rules(root);
        let mut marked = std::collections::HashMap::<PathBuf, bool>::new();
        let mut archive_budget = crate::archive::SearchBudget::default();
        for (document, indexed) in self.index.documents.iter().enumerate() {
            if request.cancelled() {
                break;
            }
            let Some(entry) = indexed.entry() else {
                if !emit(None) {
                    break;
                }
                continue;
            };
            if request.max_depth.is_some_and(|max| {
                search_depth(&entry.path, self.root()).is_none_or(|depth| depth > max)
            }) {
                continue;
            }
            if (request.hidden_mode == crate::query::HiddenMode::Exclude
                && dot_hidden_path(&entry.path, self.root()))
                || excluded_path(&entry.path, self.root(), &request.exclusions)
                || excluded_directory_path(
                    &entry.path,
                    self.root(),
                    entry.is_dir,
                    &request.directory_exclusions,
                )
            {
                continue;
            }
            if request.uses_ignore_rules()
                && ignore_rules.is_ignored(root, &entry.path, entry.is_dir)
            {
                continue;
            }
            if !request.directory_markers.is_empty() {
                let directory = if entry.is_dir {
                    entry.path.as_path()
                } else {
                    entry.path.parent().unwrap_or(root)
                };
                if directory
                    .ancestors()
                    .take_while(|path| *path != root && path.starts_with(root))
                    .any(|path| {
                        *marked
                            .entry(path.to_path_buf())
                            .or_insert_with(|| directory_is_marked(path, request))
                    })
                {
                    continue;
                }
            }
            let archive_path = (request.search_archives
                && !entry.is_dir
                && request.max_depth.is_none_or(|max| {
                    search_depth(&entry.path, self.root()).is_some_and(|depth| depth < max)
                })
                && crate::archive::is_supported(&entry.path)
                && crate::trust::allows_auto_archive_inspect(&entry.path))
            .then(|| entry.path.clone());
            if !emit(Some(SearchCandidate {
                location: SearchLocation::Native(entry.path.clone()),
                entry,
                is_symlink: indexed.is_symlink,
                is_executable: indexed.is_executable,
                is_regular: indexed.is_regular,
                unix_mode: indexed.unix_mode,
                owner_uid: indexed.owner_uid,
                owner_gid: indexed.owner_gid,
                device_id: indexed.volume,
                inode: indexed.file_id,
                file_type_bits: indexed.file_type_bits(),
                is_empty: indexed.is_empty,
                is_broken_symlink: indexed.broken_symlink(),
                identity: FileIdentity::from_indexed(indexed),
                accessed: indexed.accessed(),
                content: CandidateContent::Indexed {
                    index: Arc::clone(&self.index),
                    document,
                },
            })) {
                break;
            }
            if let Some(archive_path) = archive_path
                && !ArchiveProvider::visit_path(&archive_path, request, emit, &mut archive_budget)
            {
                break;
            }
        }
        request.collect_ignore_diagnostics(&mut ignore_rules);
        request.note_archive_budget(&archive_budget);
    }
}
