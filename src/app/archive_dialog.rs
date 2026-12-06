//! Read-only, bounded ZIP/TAR browser. Archive parsing stays on a worker thread.

use super::*;
use crate::archive_order::{Field as ArchiveField, Order as ArchiveOrder};

mod check_result;
mod folder_sidebar;
mod members;

fn archive_sfv_directory<'a>(
    state: &'a ArchiveState,
    other_panel_path: &'a std::path::Path,
) -> Option<std::borrow::Cow<'a, std::path::Path>> {
    use std::borrow::Cow;

    if state.extract.is_some() {
        return None;
    }
    if let Some(path) = &state.extract_output {
        return Some(Cow::Borrowed(path));
    }
    state
        .extract_destination
        .resolve(&state.path, other_panel_path, &state.custom_extract_folder)
}

pub(super) struct SavedArchiveReport {
    archive: PathBuf,
    path: PathBuf,
}

mod content_groups;
pub use content_groups::*;
mod filter;
pub use filter::*;
mod history;
pub use history::*;

const CONTENT_GROUPS_PER_PAGE: usize = 100;

const CONTENT_MEMBERS_PER_PAGE: usize = 10;

#[derive(Default)]
pub(super) enum InitialArchiveView {
    #[default]
    All,
    Matches(Vec<(usize, PathBuf)>),
    FolderMatches(Vec<(usize, PathBuf)>),
}

fn matching_initial_archive_selection(
    members: &[crate::archive::ArchiveMember],
    requested: &[(usize, PathBuf)],
) -> std::collections::BTreeSet<usize> {
    let requested: std::collections::HashSet<_> = requested
        .iter()
        .map(|(index, path)| (*index, path.as_path()))
        .collect();
    members
        .iter()
        .enumerate()
        .filter(|(_, member)| requested.contains(&(member.index, member.path.as_path())))
        .map(|(row, _)| row)
        .collect()
}

/// Clamp stale pages before multiplying, including empty and extreme inputs.
fn bounded_page_range(count: usize, page: &mut usize, size: usize) -> std::ops::Range<usize> {
    *page = (*page).min(count.saturating_sub(1) / size);
    let start = *page * size;
    start..start.saturating_add(size).min(count)
}

#[cfg(test)]
fn content_group_page_range(count: usize, page: &mut usize) -> std::ops::Range<usize> {
    bounded_page_range(count, page, CONTENT_GROUPS_PER_PAGE)
}

fn content_pager(
    ui: &mut egui::Ui,
    count: usize,
    page: &mut usize,
    size: usize,
    labels: [&str; 3],
) -> std::ops::Range<usize> {
    let mut range = bounded_page_range(count, page, size);
    if count > size {
        ui.horizontal_wrapped(|ui| {
            for (forward, label, enabled) in [
                (false, labels[0], range.start > 0),
                (true, labels[1], range.end < count),
            ] {
                let button = ui.add_enabled(enabled, egui::Button::new(label));
                #[cfg(any(test, feature = "visual-qa"))]
                ui.ctx().data_mut(|d| {
                    d.insert_temp(egui::Id::new(label), button.rect);
                    d.insert_temp(ui.make_persistent_id(label), button.rect);
                });
                if button.clicked() {
                    if forward {
                        *page += 1;
                    } else {
                        *page -= 1;
                    }
                }
            }
            range = bounded_page_range(count, page, size);
            ui.label(format!(
                "{} {}–{} of {}",
                labels[2],
                range.start + 1,
                range.end,
                count
            ));
        });
    }
    range
}

fn change_folder_selection(
    listing: &crate::archive::ArchiveListing,
    folder: &std::path::Path,
    selected: &mut std::collections::BTreeSet<usize>,
    select: bool,
) {
    if select {
        selected.extend(
            listing
                .members
                .iter()
                .enumerate()
                .filter_map(|(index, member)| member.path.starts_with(folder).then_some(index)),
        );
    } else {
        selected.retain(|&index| {
            listing
                .members
                .get(index)
                .is_none_or(|member| !member.path.starts_with(folder))
        });
    }
}

/// Add a displayed range without admitting synthetic folders or hidden members.
fn select_member_range(
    visible: &[usize],
    anchor: Option<usize>,
    target: Option<usize>,
    real_count: usize,
    selected: &mut std::collections::BTreeSet<usize>,
) {
    let Some(end) = target.and_then(|id| visible.iter().position(|&row| row == id)) else {
        return;
    };
    let start = anchor
        .and_then(|id| visible.iter().position(|&row| row == id))
        .unwrap_or(end);
    selected.extend(
        visible[start.min(end)..=start.max(end)]
            .iter()
            .copied()
            .filter(|&id| id < real_count),
    );
}

/// Change only the real members admitted by the current folder and filter.
fn change_visible_selection(
    visible: &std::collections::HashSet<usize>,
    selected: &mut std::collections::BTreeSet<usize>,
    invert: bool,
) {
    for &id in visible {
        if !selected.remove(&id) && invert {
            selected.insert(id);
        }
    }
}

/// Visible regular-file candidates only; declared CRC/size is not byte equality.
fn repeated_crc_rows(listing: &crate::archive::ArchiveListing, visible: &[usize]) -> Vec<usize> {
    if listing.kind != crate::archive::ArchiveKind::Zip {
        return Vec::new();
    }
    let mut counts = std::collections::HashMap::new();
    let mut seen = std::collections::HashSet::new();
    let mut rows = Vec::new();
    for &id in visible {
        if !seen.insert(id) {
            continue;
        }
        let Some(member) = listing
            .members
            .get(id)
            .filter(|m| m.is_regular && !m.is_dir && !m.is_symlink)
        else {
            continue;
        };
        let Some(crc) = member.zip_info.as_ref().and_then(|info| info.crc32) else {
            continue;
        };
        let key = (member.size, crc);
        *counts.entry(key).or_insert(0usize) += 1;
        rows.push((id, key));
    }
    rows.into_iter()
        .filter_map(|(id, key)| (counts[&key] > 1).then_some(id))
        .collect()
}

fn same_extension_rows(
    listing: &crate::archive::ArchiveListing,
    lower_paths: &[String],
    visible: &[usize],
    focused: Option<usize>,
) -> Vec<usize> {
    let Some(id) = focused.filter(|id| visible.contains(id)) else {
        return Vec::new();
    };
    if !listing
        .members
        .get(id)
        .is_some_and(|member| member.is_regular && !member.is_dir)
    {
        return Vec::new();
    }
    if lower_paths.len() != listing.members.len() {
        return Vec::new();
    }
    let key = crate::archive_order::extension_key(&lower_paths[id], false);
    visible
        .iter()
        .copied()
        .filter(|&row| {
            listing
                .members
                .get(row)
                .is_some_and(|member| member.is_regular && !member.is_dir)
                && crate::archive_order::extension_key(&lower_paths[row], false) == key
        })
        .collect()
}

#[derive(Clone, Copy)]
enum SimilarMember {
    Name,
    Initial,
    Folder,
    Size,
    Crc32,
    ModifiedDay,
    Smaller,
    Larger,
    Older,
    Newer,
}

impl SimilarMember {
    fn accepts(self, member: &crate::archive::ArchiveMember) -> bool {
        if matches!(self, Self::Folder) {
            return true;
        }
        member.is_regular
            && !member.is_dir
            && !member.is_symlink
            && (!matches!(self, Self::Crc32)
                || member
                    .zip_info
                    .as_ref()
                    .is_some_and(|info| info.crc32.is_some()))
            && (!matches!(self, Self::ModifiedDay | Self::Older | Self::Newer)
                || member.modified.is_some())
    }
}

fn utc_day(time: std::time::SystemTime) -> i128 {
    let seconds = match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => i128::from(duration.as_secs()),
        Err(error) => {
            let duration = error.duration();
            -i128::from(duration.as_secs()) - i128::from(duration.subsec_nanos() != 0)
        }
    };
    seconds.div_euclid(86_400)
}

fn similar_selection_menu(
    ui: &mut egui::Ui,
    listing: &crate::archive::ArchiveListing,
    lower_paths: &[String],
    visible: &[usize],
    focused: Option<usize>,
    selected: &mut std::collections::BTreeSet<usize>,
    mode: SimilarMember,
) -> bool {
    let label = match mode {
        SimilarMember::Name => "Same name",
        SimilarMember::Initial => "Same initial",
        SimilarMember::Folder => "Same folder",
        SimilarMember::Size => "Same size",
        SimilarMember::Crc32 => "Same CRC-32 and size",
        SimilarMember::ModifiedDay => "Same modified day",
        SimilarMember::Smaller => "Smaller than focused",
        SimilarMember::Larger => "Larger than focused",
        SimilarMember::Older => "Older than focused",
        SimilarMember::Newer => "Newer than focused",
    };
    let enabled = focused.is_some_and(|id| {
        visible.contains(&id)
            && listing
                .members
                .get(id)
                .is_some_and(|member| mode.accepts(member))
    });
    let menu = ui.add_enabled(
        enabled,
        egui::Button::new(label).wrap_mode(egui::TextWrapMode::Extend),
    );
    let mut applied = false;
    egui::Popup::menu(&menu).show(|ui| {
        for (select, action) in [(true, "Select visible matches"), (false, "Deselect visible matches")] {
            let response = ui.add_enabled(enabled, egui::Button::new(action)).on_hover_text(match mode {
                SimilarMember::Name => "Match regular-file names without their final extension, ignoring case. Keep hidden selections; no subtree expansion.",
                SimilarMember::Initial => "Match the first character of the focused filename, ignoring case. Keep hidden selections.",
                SimilarMember::Folder => "Match the exact internal parent folder of the focused real member. Include visible real records only; keep hidden selections and do not expand directories.",
                SimilarMember::Size => "Match the focused file's declared unpacked size in bytes. Keep hidden selections.",
                SimilarMember::Crc32 => "Match declared CRC-32 and unpacked size. These fields identify candidates for verification.",
                SimilarMember::ModifiedDay => "Match the focused file's declared modification day in UTC. Skip files with unknown dates and keep hidden selections.",
                SimilarMember::Smaller | SimilarMember::Larger => "Compare declared unpacked sizes in bytes. Equal sizes and hidden entries are excluded.",
                SimilarMember::Older | SimilarMember::Newer => "Compare exact declared modification timestamps. Equal and unknown timestamps and hidden entries are excluded.",
            });
            #[cfg(any(test, feature = "visual-qa"))]
            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("archive-similar-action", label, select)), response.rect));
            if response.clicked() && enabled {
                for id in similar_member_rows(listing, lower_paths, visible, focused, mode) {
                    if select { selected.insert(id); } else { selected.remove(&id); }
                }
                applied = true;
                ui.close();
            }
        }
    });
    #[cfg(any(test, feature = "visual-qa"))]
    ui.ctx().data_mut(|data| {
        data.insert_temp(egui::Id::new(("archive-similar-menu", label)), menu.rect)
    });
    applied
}

fn similar_member_rows(
    listing: &crate::archive::ArchiveListing,
    lower_paths: &[String],
    visible: &[usize],
    focused: Option<usize>,
    mode: SimilarMember,
) -> Vec<usize> {
    let Some(id) = focused.filter(|id| visible.contains(id)) else {
        return Vec::new();
    };
    let Some(reference) = listing.members.get(id) else {
        return Vec::new();
    };
    if !mode.accepts(reference)
        || (matches!(mode, SimilarMember::Name | SimilarMember::Initial)
            && lower_paths.len() != listing.members.len())
    {
        return Vec::new();
    }
    let stem = |index: usize| {
        std::path::Path::new(&lower_paths[index])
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&lower_paths[index])
    };
    let modified_day = reference.modified.map(utc_day);
    let initial = |index: usize| {
        std::path::Path::new(&lower_paths[index])
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.chars().next())
    };
    let reference_initial = match mode {
        SimilarMember::Initial => initial(id),
        _ => None,
    };
    visible
        .iter()
        .copied()
        .filter(|&index| {
            let Some(member) = listing.members.get(index) else {
                return false;
            };
            if !mode.accepts(member) {
                return false;
            }
            match mode {
                SimilarMember::Name => stem(index) == stem(id),
                SimilarMember::Initial => {
                    reference_initial.is_some() && initial(index) == reference_initial
                }
                SimilarMember::Size => member.size == reference.size,
                SimilarMember::Crc32 => {
                    member.size == reference.size
                        && member.zip_info.as_ref().and_then(|info| info.crc32)
                            == reference.zip_info.as_ref().and_then(|info| info.crc32)
                }
                SimilarMember::Smaller => member.size < reference.size,
                SimilarMember::Larger => member.size > reference.size,
                SimilarMember::Older => member.modified < reference.modified,
                SimilarMember::Newer => member.modified > reference.modified,
                SimilarMember::ModifiedDay => member.modified.map(utc_day) == modified_day,
                SimilarMember::Folder => {
                    reference.path.parent().is_some()
                        && member.path.parent() == reference.path.parent()
                }
            }
        })
        .collect()
}

fn member_details(
    kind: crate::archive::ArchiveKind,
    member: &crate::archive::ArchiveMember,
) -> [(&'static str, String); 9] {
    let member_kind = if member.is_symlink {
        "Symbolic link"
    } else if member.is_dir {
        "Directory"
    } else if member.is_regular {
        "Regular file"
    } else {
        "Other archive record"
    };
    [
        ("Kind", member_kind.to_owned()),
        (
            "Declared size",
            if member.is_dir {
                "Not applicable (directory)".into()
            } else {
                format!("{} bytes", member.size)
            },
        ),
        (
            "Packed size",
            if kind == crate::archive::ArchiveKind::Zip && !member.is_dir {
                format!("{} bytes", member.compressed_size)
            } else {
                "Unavailable".into()
            },
        ),
        (
            "Modified (UTC)",
            member
                .modified
                .map(crate::listing_export::iso_8601_utc)
                .unwrap_or_else(|| "Unavailable".into()),
        ),
        (
            "Unix permissions",
            member
                .unix_mode
                .map(|mode| format!("{:04o}", mode & 0o7777))
                .unwrap_or_else(|| "Unavailable".into()),
        ),
        (
            "Executable",
            match member.is_executable {
                Some(true) => "Yes",
                Some(false) => "No",
                None => "Unavailable",
            }
            .to_owned(),
        ),
        (
            "Compression method",
            member
                .zip_info
                .as_ref()
                .map(|info| info.compression.clone())
                .unwrap_or_else(|| "Unavailable (not recorded per member)".into()),
        ),
        (
            "Encrypted",
            member
                .zip_info
                .as_ref()
                .map(|info| {
                    if info.encrypted {
                        format!("Yes ({}, password required)", info.encryption)
                    } else {
                        "No".to_owned()
                    }
                })
                .unwrap_or_else(|| "Unavailable (not recorded per member)".into()),
        ),
        (
            "Declared CRC-32",
            member
                .zip_info
                .as_ref()
                .and_then(|info| info.crc32)
                .map(|crc| format!("{crc:08X}"))
                .unwrap_or_else(|| "Unavailable (not recorded per member)".into()),
        ),
    ]
}

/// Inline extract errors shown at most; the rest are summarized as a count.
const MAX_INLINE_ERRORS: usize = 5;

type ArchiveSpaceResult = (PathBuf, crate::ports::SpaceProbeOutcome);

pub(super) struct ArchiveSpaceCheck {
    path: PathBuf,
    result: Option<ArchiveSpaceResult>,
    receiver: Option<std::sync::mpsc::Receiver<ArchiveSpaceResult>>,
}

impl ArchiveSpaceCheck {
    fn poll(&mut self) {
        let Some(receiver) = &self.receiver else {
            return;
        };
        self.result = match receiver.try_recv() {
            Ok(result) => Some(result),
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => None,
        };
        self.receiver = None;
    }
}

fn probe_archive_output_space(
    target: &std::path::Path,
    probe: impl Fn(&std::path::Path) -> crate::ports::SpaceProbeOutcome,
) -> ArchiveSpaceResult {
    use crate::ports::{NativeFailureKind, SpaceProbeOutcome};

    let mut path = target;
    loop {
        let result = probe(path);
        if matches!(&result, SpaceProbeOutcome::Unknown(failure) if failure.kind == NativeFailureKind::NotFound)
            && let Some(parent) = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
        {
            path = parent;
        } else {
            return (path.to_owned(), result);
        }
    }
}

/// Toast and inline text for a partly failed extraction. A read-only
/// destination fails every member, so the toast names only the count and
/// the first error and the inline list stays capped.
fn extract_error_summary(errors: &[String]) -> (String, String) {
    let toast = match errors {
        [only] => only.clone(),
        [first, ..] => format!("{} members failed: {first}", errors.len()),
        [] => String::new(),
    };
    let mut inline = errors
        .iter()
        .take(MAX_INLINE_ERRORS)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    if errors.len() > MAX_INLINE_ERRORS {
        inline.push_str(&format!(
            "\n… and {} more",
            errors.len() - MAX_INLINE_ERRORS
        ));
    }
    (toast, inline)
}

fn extraction_report_text(
    archive: &std::path::Path,
    output: Option<&std::path::Path>,
    status: &str,
    errors: &[String],
) -> String {
    use std::fmt::Write;

    const MAX_ERROR_BYTES: usize = 64 * 1024;
    let mut text = format!(
        "Archive: {}\nOutput: {}\n{}\n",
        archive.to_string_lossy().escape_debug(),
        output.map_or_else(
            || "—".into(),
            |path| path.to_string_lossy().escape_debug().to_string()
        ),
        status,
    );
    if !errors.is_empty() {
        let _ = writeln!(text, "\nErrors ({})", errors.len());
        let error_start = text.len();
        for (index, error) in errors.iter().enumerate() {
            let line = crate::listing_export::escape_controls(error);
            if line.len() + 1 > MAX_ERROR_BYTES - (text.len() - error_start) {
                let _ = writeln!(text, "… {} more errors omitted", errors.len() - index);
                break;
            }
            let _ = writeln!(text, "{line}");
        }
    }
    text
}

/// Label of the extract-selection button. Selected members the filter hides
/// are still extracted, so their count is named.
fn extract_selected_label(
    selected: usize,
    hidden: usize,
    destination: &ExtractDestination,
) -> String {
    let suffix = match destination {
        ExtractDestination::OtherPanel => "to other panel",
        ExtractDestination::ArchiveFolder => "beside archive",
        ExtractDestination::NewFolder => "to new folder",
        ExtractDestination::Custom => "to chosen folder",
        ExtractDestination::SavedFolder(_) => "to saved folder",
    };
    match (selected, hidden) {
        (0, _) => format!("Extract selected {suffix}"),
        (n, 0) => format!("Extract {n} {suffix}"),
        (n, hidden) => format!("Extract {n} ({hidden} hidden) {suffix}"),
    }
}

/// Label of the extract-everything button: a capped listing only holds the
/// first members, and only those are extracted.
fn extract_all_label(listing: &crate::archive::ArchiveListing) -> String {
    if listing.truncated {
        format!("Extract {} listed", listing.members.len())
    } else {
        "Extract all".to_string()
    }
}

#[derive(Debug, PartialEq, Eq)]
struct MemberCursorMove {
    down: bool,
    rows: usize,
    extend: bool,
}

fn member_cursor_input(
    ctx: &egui::Context,
    filter_id: egui::Id,
    page_rows: usize,
) -> Option<MemberCursorMove> {
    if !ctx.memory(|memory| memory.has_focus(filter_id)) {
        return None;
    }
    ctx.input_mut(|input| {
        let modifiers = input.modifiers;
        if modifiers.alt || modifiers.ctrl || modifiers.command || modifiers.mac_cmd {
            return None;
        }
        for (key, down, rows) in [
            (egui::Key::PageUp, false, page_rows.max(1)),
            (egui::Key::PageDown, true, page_rows.max(1)),
            (egui::Key::ArrowUp, false, 1),
            (egui::Key::ArrowDown, true, 1),
        ] {
            if input.consume_key(modifiers, key) {
                return Some(MemberCursorMove {
                    down,
                    rows,
                    extend: modifiers.shift,
                });
            }
        }
        None
    })
}

/// Move the member cursor through `visible` (member indexes in list
/// order). A cursor the filter hides restarts at the first visible row.
fn step_member_cursor(
    visible: &[usize],
    focused: Option<usize>,
    up: bool,
    down: bool,
    rows: usize,
) -> Option<usize> {
    if !(up || down) || visible.is_empty() {
        return focused;
    }
    let Some(row) = focused.and_then(|index| visible.iter().position(|&v| v == index)) else {
        return visible.first().copied();
    };
    let row = if down {
        row.saturating_add(rows).min(visible.len() - 1)
    } else {
        row.saturating_sub(rows)
    };
    Some(visible[row])
}

impl App {
    pub(crate) fn archive_preferences(&self) -> &ContentKeep {
        self.ui
            .tools
            .archive
            .as_ref()
            .map(|s| &s.content_keep)
            .filter(|keep| keep.rememberable())
            .unwrap_or(&self.archive_keep_preferences)
    }
    pub(crate) fn restore_archive_preferences(&mut self, value: &serde_json::Value) {
        self.archive_keep_preferences = ContentKeep::from_saved(value);
    }
    fn remember_archive_preferences(&mut self) {
        if let Some(state) = &self.ui.tools.archive
            && state.content_keep != self.archive_keep_preferences
            && state.content_keep.rememberable()
        {
            self.archive_keep_preferences = state.content_keep.clone();
        }
    }
    #[cfg(feature = "visual-qa")]
    pub(crate) fn archive_reopen_preferences_for_qa(
        &mut self,
        ctx: &egui::Context,
    ) -> Result<serde_json::Value, String> {
        let state = self.ui.tools.archive.as_ref().ok_or("Missing archive")?;
        if state.check.is_some() || state.extract.is_some() || state.run.is_some() {
            return Err("Archive is busy".into());
        }
        let path = state.path.clone();
        let side = self.ui.tools.side.unwrap_or_else(|| self.ws.active.other());
        self.remember_archive_preferences();
        let session = self.to_session();
        let valid = self.ui.tools.archive.as_ref().unwrap().content_keep.clone();
        self.ui
            .tools
            .archive
            .as_mut()
            .unwrap()
            .content_keep
            .candidate_globs = "[".into();
        let invalid_pending_fallback = self.to_session().archive_copy_preferences;
        self.ui.tools.archive.as_mut().unwrap().content_keep = valid;
        if invalid_pending_fallback != session.archive_copy_preferences {
            return Err("Invalid pending policy replaced the last valid preferences".into());
        }
        crate::session::save_with(self.persistence.as_ref(), &session, &mut self.session_gate)
            .map_err(|e| format!("{e:?}"))?;
        let loaded = crate::session::load_with(self.persistence.as_ref())
            .value
            .ok_or("Missing saved session")?;
        self.ui.tools.archive = None;
        self.restore_archive_preferences(&serde_json::Value::Null);
        self.restore_archive_preferences(&loaded.archive_copy_preferences);
        let restored = self.archive_preferences().saved();
        if restored != session.archive_copy_preferences {
            return Err("Archive copy preferences changed on reopen".into());
        }
        self.open_archive_on(path, side, ctx);
        Ok(
            serde_json::json!({"saved":session.archive_copy_preferences,"restored":restored,"invalid_pending_fallback":invalid_pending_fallback}),
        )
    }
    pub(crate) fn open_archive(&mut self, path: PathBuf, ctx: &egui::Context) {
        self.open_archive_on(path, self.ws.active.other(), ctx);
    }

    pub(super) fn open_archive_with_view(
        &mut self,
        path: PathBuf,
        view: InitialArchiveView,
        ctx: &egui::Context,
    ) {
        self.open_archive(path, ctx);
        if let Some(state) = self.ui.tools.archive.as_mut() {
            state.initial_archive_view = view;
        }
    }

    /// Open the archive tool over pane `side`. Retry passes the tool's own
    /// side: clicking in the tool makes its pane active, so recomputing it
    /// from focus would flip the tool to the other pane.
    fn open_archive_on(&mut self, path: PathBuf, side: ActivePanel, ctx: &egui::Context) {
        self.remember_archive_preferences();
        let repaint = ctx.clone();
        let run = crate::archive::start_listing(
            path.clone(),
            std::sync::Arc::new(move || repaint.request_repaint()),
        );
        self.ui.tools.replace_on(side);
        self.ui.tools.archive = Some(ArchiveState {
            content_group_view: ContentGroupView::default(),
            selection_history: SelectionHistory::default(),
            content_group_page: 0,
            content_keep: self.archive_keep_preferences.clone(),
            content_member_pages: std::collections::BTreeMap::new(),
            strict_zip_headers: false,
            password: zeroize::Zeroizing::new(String::new()),
            check: None,
            check_result: None,
            check_strict_snapshot: None,
            check_recorded_at: None,
            copy_format: crate::archive_export::Format::default(),
            path,
            filter: String::new(),
            run: Some(run),
            extract: None,
            extract_output: None,
            extract_sfv_indexes: None,
            saved_archive_sfv: None,
            archive_space_check: None,
            extract_report_text: None,
            open_output_after_extract: false,
            zip_extract_options: crate::archive::ExtractOptions::default(),
            extract_destination: self.default_archive_output.clone().map_or(
                ExtractDestination::OtherPanel,
                ExtractDestination::SavedFolder,
            ),
            custom_extract_folder: String::new(),
            listing: None,
            member_filter: MemberFilter::default(),
            selected: std::collections::BTreeSet::new(),
            initial_archive_view: InitialArchiveView::All,
            search_match_rows: Vec::new(),
            search_match_cursor: None,
            return_to_find: None,
            status: None,
            error: None,
        });
        Self::mark_tool_opened(ctx, "archive");
    }

    /// The folder in the visible pane beside the tool.
    fn archive_other_panel_path(&self) -> PathBuf {
        let side = self.ui.tools.side.unwrap_or(self.ws.active).other();
        match side {
            ActivePanel::Left => self.ws.left.current_path.clone(),
            ActivePanel::Right => self.ws.right.current_path.clone(),
        }
    }

    fn poll_archive(&mut self, now: f64, ctx: &egui::Context) {
        let event = self.ui.tools.archive.as_ref().and_then(|state| {
            let run = state.run.as_ref()?;
            match run.try_recv() {
                Ok(result) => Some(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(Err("Archive worker stopped before completion".to_string()))
                }
            }
        });
        if let Some(result) = event
            && let Some(state) = self.ui.tools.archive.as_mut()
        {
            state.run = None;
            match result {
                Ok(listing) => {
                    if let Some(find) = &mut state.return_to_find {
                        find.opened.insert(find.current);
                    }
                    let view = std::mem::take(&mut state.initial_archive_view);
                    let (requested, reveal_folder) = match view {
                        InitialArchiveView::All => (Vec::new(), false),
                        InitialArchiveView::Matches(matches) => (matches, false),
                        InitialArchiveView::FolderMatches(matches) => (matches, true),
                    };
                    state.member_filter = MemberFilter::default();
                    state.search_match_rows.clear();
                    state.search_match_cursor = None;
                    if !requested.is_empty() {
                        state.selected =
                            matching_initial_archive_selection(&listing.members, &requested);
                        state
                            .search_match_rows
                            .extend(state.selected.iter().copied());
                        if reveal_folder
                            && listing.tree.is_ok()
                            && let Some(&row) = state.selected.first()
                        {
                            state.search_match_cursor = Some(0);
                            state
                                .member_filter
                                .reveal_member(&listing, &state.filter, row);
                        } else {
                            state
                                .member_filter
                                .narrow(&state.selected, listing.members.len());
                        }
                        state.status = Some(format!(
                            "Selected {} of {} search matches",
                            state.selected.len(),
                            requested.len()
                        ));
                    }
                    state
                        .selection_history
                        .reset(&state.selected, listing.members.len());
                    state.listing = Some(listing);
                    state.error = None;
                }
                Err(error) => state.error = Some(error),
            }
        }

        if let Some(state) = self.ui.tools.archive.as_mut() {
            let result = state.check.as_ref().and_then(|run| match run.try_recv() {
                Ok(result) => Some(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(
                    "Archive check worker stopped; no complete result.".into(),
                )),
            });
            if let Some(result) = result {
                state.check = None;
                state.check_result = Some(result);
                state.content_group_view.invalidate();
                state.content_group_page = 0;
                state.content_member_pages.clear();
                state.check_recorded_at = Some(jiff::Timestamp::now());
            }
        }

        let extract_event = self.ui.tools.archive.as_ref().and_then(|state| {
            let run = state.extract.as_ref()?;
            match run.try_recv() {
                Ok(result) => Some(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(Err("Extract worker stopped before completion".to_string()))
                }
            }
        });
        let mut open_output = None;
        if let Some(result) = extract_event
            && let Some(state) = self.ui.tools.archive.as_mut()
        {
            state.extract = None;
            match result {
                Ok(report) => {
                    if !report.errors.is_empty()
                        || report.skipped_existing > 0
                        || report.renamed > 0
                    {
                        state.extract_sfv_indexes = None;
                    }
                    let mut status = format!(
                        "Extracted {} · skipped existing {} · dirs {}",
                        report.extracted, report.skipped_existing, report.skipped_dirs
                    );
                    if report.renamed > 0 {
                        status.push_str(&format!(" · renamed {}", report.renamed));
                    }
                    if report.skipped_links > 0 {
                        status.push_str(&format!(" · skipped links {}", report.skipped_links));
                    }
                    state.status = Some(status.clone());
                    state.extract_report_text = Some(extraction_report_text(
                        &state.path,
                        state.extract_output.as_deref(),
                        &status,
                        &report.errors,
                    ));
                    if report.errors.is_empty() {
                        if let Some(path) = &state.extract_output {
                            remember_archive_output(&mut self.recent_archive_outputs, path);
                        }
                        if state.open_output_after_extract {
                            open_output = state.extract_output.clone();
                        }
                        state.error = None;
                        self.toast_at(now, crate::toasts::ToastKind::Info, status, false);
                    } else {
                        let (toast, inline) = extract_error_summary(&report.errors);
                        state.error = Some(inline);
                        self.toast_at(now, crate::toasts::ToastKind::Error, toast, false);
                    }
                    self.ws.left.refresh();
                    self.ws.right.refresh();
                }
                Err(error) => {
                    // Drop the "Extracting…" line so it is not left beside the error.
                    state.extract_report_text = Some(extraction_report_text(
                        &state.path,
                        state.extract_output.as_deref(),
                        "Extraction failed",
                        std::slice::from_ref(&error),
                    ));
                    state.extract_output = None;
                    state.extract_sfv_indexes = None;
                    state.status = None;
                    state.error = Some(error.clone());
                    self.toast_at(now, crate::toasts::ToastKind::Error, error, false);
                }
            }
        }
        if let Some(path) = open_output {
            self.open_archive_output(path, ctx);
        }
    }

    fn open_archive_output(&mut self, path: PathBuf, ctx: &egui::Context) {
        if path.is_dir() {
            self.open_external(crate::ports::OpenRequest::OpenPath(path), ctx);
        } else {
            self.toast(
                ctx,
                crate::toasts::ToastKind::Error,
                format!("Output folder is unavailable: {}", path.display()),
                false,
            );
        }
    }

    pub(super) fn poll_archive_export(&mut self, ctx: &egui::Context) {
        let Some(receiver) = &self.archive_export_receiver else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err("Archive report writer stopped before completion".into())
            }
        };
        self.archive_export_receiver = None;
        match result {
            Ok(SavedArchiveReport { archive, path }) => {
                if path.extension().is_some_and(|extension| extension == "sfv")
                    && let Some(state) = self
                        .ui
                        .tools
                        .archive
                        .as_mut()
                        .filter(|state| state.path == archive)
                {
                    state.saved_archive_sfv = Some(path.clone());
                }
                self.ws.left.refresh();
                self.ws.right.refresh();
                self.toast(
                    ctx,
                    crate::toasts::ToastKind::Info,
                    format!("Saved archive report to {}", path.display()),
                    false,
                );
            }
            Err(error) => self.toast(ctx, crate::toasts::ToastKind::Error, error, false),
        }
    }

    fn save_archive_extract_report(&mut self, ctx: &egui::Context) {
        let Some((output, report)) = self.ui.tools.archive.as_ref().and_then(|state| {
            Some((
                state.extract_output.clone()?,
                state.extract_report_text.clone()?,
            ))
        }) else {
            return;
        };
        self.start_archive_export(ctx, output.join("extraction-report.txt"), report);
    }

    fn save_archive_extract_sfv(&mut self, ctx: &egui::Context) {
        let Some(state) = self
            .ui
            .tools
            .archive
            .as_ref()
            .filter(|state| state.extract.is_none())
        else {
            return;
        };
        let (Some(listing), Some(indexes), Some(output)) = (
            &state.listing,
            &state.extract_sfv_indexes,
            &state.extract_output,
        ) else {
            return;
        };
        let indexes: std::collections::HashSet<_> = indexes.iter().copied().collect();
        let rows: Vec<_> = listing
            .members
            .iter()
            .enumerate()
            .filter_map(|(row, member)| indexes.contains(&member.index).then_some(row))
            .collect();
        let format = crate::archive_export::Format::Sfv;
        let path = output.join(format.listing_filename());
        match crate::archive_export::format(&state.path, listing, &rows, format) {
            Ok(text) => self.start_archive_export(ctx, path, text),
            Err(error) => self.toast(ctx, crate::toasts::ToastKind::Error, error, false),
        }
    }

    fn start_archive_export(&mut self, ctx: &egui::Context, path: PathBuf, report: String) {
        if self.archive_export_receiver.is_some() {
            return;
        }
        let Some(archive) = self
            .ui
            .tools
            .archive
            .as_ref()
            .map(|state| state.path.clone())
        else {
            return;
        };
        if let Some(error) = self.ws.mutation_block_reason("saving an archive report") {
            self.toast(ctx, crate::toasts::ToastKind::Error, error, false);
            return;
        }
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let wake = ctx.clone();
        match std::thread::Builder::new()
            .name("archive-report-export".into())
            .spawn(move || {
                let result = std::path::absolute(&path)
                    .and_then(|path| super::report_export::save_new(&path, report.as_bytes(), true))
                    .map(|path| SavedArchiveReport { archive, path })
                    .map_err(|error| format!("Could not save {}: {error}", path.display()));
                let _ = sender.send(result);
                wake.request_repaint();
            }) {
            Ok(_) => self.archive_export_receiver = Some(receiver),
            Err(error) => self.toast(
                ctx,
                crate::toasts::ToastKind::Error,
                format!("Could not start archive report writer: {error}"),
                false,
            ),
        }
    }

    pub(crate) fn show_archive_tool(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let ctx = &ctx;
        let escape_requested =
            self.take_escape_request(crate::accessibility::EscapeRoute::PaneTool);
        if self.ui.tools.archive.is_none() {
            return;
        }
        let now = ctx.input(|input| input.time);
        self.poll_archive(now, ctx);
        if let Some(state) = self.ui.tools.archive.as_mut()
            && let Some(check) = state.archive_space_check.as_mut()
        {
            check.poll();
        }
        if let Some(state) = self.ui.tools.archive.as_mut()
            && let Some(listing) = &state.listing
        {
            state
                .selection_history
                .observe(&state.selected, listing.members.len());
        }

        let sheet_height = ui.available_height().max(0.0);
        let rows_height = (sheet_height * 0.35).clamp(72.0, 280.0);
        let page_rows = (rows_height / (30.0 + ui.spacing().item_spacing.y))
            .floor()
            .max(1.0) as usize;
        let t = self.colors;
        let window_open = true;
        let mut reveal = false;
        let mut copy_archive_path = false;
        let mut copy_archive_comment = None;
        let mut verify_saved_sfv = None;
        let mut copy_internal_folder_path = None;
        let mut retry = false;
        let mut return_to_find = false;
        let mut next_find_archive = None;
        let mut next_search_match = None;
        let mut show_search_matches = false;
        let mut restore_search_selection = false;
        let mut stop_extract = false;
        let mut open_extract_output = None;
        let mut copy_extract_report = false;
        let mut save_extract_report = false;
        let mut save_extract_sfv = false;
        let mut start_check = false;
        let mut test_member_scope = None;
        let mut test_branch = None;
        let mut start_content_groups = false;
        let mut crc_candidate_rows = Vec::new();
        let mut stop_check = false;
        let mut check_actions = check_result::CheckResultActions::default();
        let mut listing_actions = members::ListingActions::default();
        let other_panel_path = self.archive_other_panel_path();
        {
            let state = self.ui.tools.archive.as_mut().unwrap();
            let title = state.path.file_name().map_or_else(
                || "Archive".to_string(),
                |name| name.to_string_lossy().into_owned(),
            );
            egui::ScrollArea::vertical()
                .id_salt("archive-sheet")
                .auto_shrink([false, false])
                .min_scrolled_height(0.0)
                .max_height(sheet_height)
                .show(ui, |ui| {
                #[cfg(feature = "visual-qa")]
                ui.ctx().data_mut(|d| { d.insert_temp(egui::Id::new("archive-sheet-clip"), ui.clip_rect()); d.remove::<(PathBuf, Vec<(String, String, bool)>)>(egui::Id::new("archive-rendered-details")); });
                if let Some(listing)=&state.listing {
                    if !listing.zip_comment.is_empty() {
                        ui.collapsing("Archive comment", |ui| {
                            let comment = String::from_utf8_lossy(&listing.zip_comment);
                            egui::ScrollArea::vertical().id_salt("zip-archive-comment")
                                .max_height(140.0).show(ui, |ui| {
                                    ui.add(egui::Label::new(comment.as_ref()).wrap().selectable(true));
                                });
                            let exact = std::str::from_utf8(&listing.zip_comment)
                                .ok().filter(|comment| !comment.contains('\0'));
                            if ui.add_enabled(exact.is_some(), egui::Button::new("Copy comment").small())
                                .on_disabled_hover_text("The comment contains non-UTF-8 bytes or NUL")
                                .clicked()
                            {
                                copy_archive_comment = exact.map(str::to_owned);
                            }
                            if matches!(comment, std::borrow::Cow::Owned(_)) {
                                ui.small("Non-UTF-8 bytes are shown as replacement characters.");
                            }
                        });
                    }
                    ui.horizontal_wrapped(|ui| {
                        for (redo,label,enabled) in [(false,"Undo selection",state.selection_history.can_undo()),(true,"Redo selection",state.selection_history.can_redo())] {
                            let button=ui.add_enabled(enabled,egui::Button::new(label))
                                .on_hover_text("Restore archive member selection in this listing only, including hidden members. Rules, filters, navigation and saved selection are unchanged. Up to 32 edits and 65,536 stored member IDs; reopening resets history. No filesystem undo.");
                            #[cfg(feature="visual-qa")]
                            ui.ctx().data_mut(|d|{d.insert_temp(egui::Id::new(label),button.rect);d.insert_temp(egui::Id::new((label,"enabled")),button.enabled());});
                            if button.clicked() {state.selection_history.restore(&mut state.selected,listing.members.len(),redo);}
                        }
                    });
                }
                ui.label(
                    egui::RichText::new(title)
                        .size(13.0)
                        .strong()
                        .color(t.text_primary),
                );
                if let Some(find) = &state.return_to_find {
                    ui.horizontal_wrapped(|ui| {
                        if ui.add_enabled(state.extract.is_none(), egui::Button::new("Back to search")).clicked() {
                            return_to_find = true;
                        }
                        let count = state.search_match_rows.len();
                        if count > 0
                            && ui.button("Show search matches")
                                .on_hover_text("Show the original matches in this archive. Keep current filters and selection.")
                                .clicked()
                        {
                            show_search_matches = true;
                        }
                        if count > 0 {
                            let already_selected = state.selected.len() == count
                                && state.selected.iter().copied().eq(state.search_match_rows.iter().copied());
                            if ui.add_enabled(!already_selected, egui::Button::new("Restore match selection"))
                                .on_hover_text("Replace the selection with the original search matches, including filtered entries. Undo selection restores the previous selection.")
                                .clicked()
                            {
                                restore_search_selection = true;
                            }
                        }
                        if count > 1
                            && let Some(listing) = &state.listing
                            && listing.tree.is_ok()
                        {
                            let current = state.member_filter.focused
                                .and_then(|row| state.search_match_rows.binary_search(&row).ok())
                                .or(state.search_match_cursor);
                            let previous = current.map_or(Some(count - 1), |index| index.checked_sub(1));
                            let next = current.map_or(0, |index| index + 1);
                            if ui.add_enabled(previous.is_some(), egui::Button::new("Previous match")).clicked() {
                                next_search_match = previous;
                            }
                            if ui.add_enabled(next < count, egui::Button::new("Next match")).clicked() {
                                next_search_match = Some(next);
                            }
                            let label = current.map_or_else(
                                || format!("Matches ({count})"),
                                |index| format!("Matches ({}/{count})", index + 1),
                            );
                            let picker = ui.button(label).on_hover_text("Jump to a search match in this archive.");
                            egui::Popup::menu(&picker).show(|ui| {
                                ui.set_width(340.0);
                                let row_height = ui.spacing().interact_size.y;
                                let mut scroll = egui::ScrollArea::vertical().max_height(240.0);
                                if picker.clicked() && let Some(index) = current {
                                    let stride = row_height + ui.spacing().item_spacing.y;
                                    scroll = scroll.vertical_scroll_offset((index as f32 * stride - 100.0).max(0.0));
                                }
                                scroll.show_rows(ui, row_height, count, |ui, range| {
                                    for index in range {
                                        let row = state.search_match_rows[index];
                                        let member = &listing.members[row];
                                        let path = member.path.to_string_lossy();
                                        let path = crate::display_name::visible_controls(&path);
                                        let label = format!("{}. {path}", index + 1);
                                        if ui.add(egui::Button::new(label).selected(current == Some(index)).truncate())
                                            .on_hover_text(format!("{path} · Archive entry {}", member.index))
                                            .clicked()
                                        {
                                            next_search_match = Some(index);
                                            ui.close();
                                        }
                                    }
                                });
                            });
                        }
                        if find.archives.len() > 1 {
                            let can_switch = state.extract.is_none() && state.check.is_none();
                            for (label, forward) in [("Previous matching archive", false), ("Next matching archive", true)] {
                                let adjacent = find.adjacent(forward);
                                if ui.add_enabled(adjacent.is_some() && can_switch, egui::Button::new(label)).clicked() {
                                    next_find_archive = adjacent;
                                }
                            }
                            let picker = ui.add_enabled(can_switch, egui::Button::new(format!("Matching archives ({}/{})", find.current + 1, find.archives.len())));
                            let search_id = picker.id.with("archive-filter");
                            let selected_id = picker.id.with("archive-picker-selection");
                            let unopened_id = picker.id.with("archive-unopened-only");
                            if picker.clicked() {
                                ui.ctx().data_mut(|data| {
                                    data.remove::<String>(search_id);
                                    data.insert_temp(selected_id, find.current);
                                });
                            }
                            egui::Popup::menu(&picker)
                                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                                .show(|ui| {
                                    ui.set_width(300.0);
                                    let mut query = ui.ctx().data(|data| data.get_temp::<String>(search_id)).unwrap_or_default();
                                    let (movement, enter) = if ui.memory(|memory| memory.has_focus(search_id)) {
                                        ui.input_mut(|input| {
                                            let down = input.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown);
                                            let up = input.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp);
                                            (down as isize - up as isize, input.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
                                        })
                                    } else {
                                        (0, false)
                                    };
                                    let search = ui.add(egui::TextEdit::singleline(&mut query)
                                        .id(search_id).hint_text("Filter archive paths").char_limit(128));
                                    if picker.clicked() {
                                        search.request_focus();
                                    }
                                    if search.changed() {
                                        ui.ctx().data_mut(|data| data.insert_temp(search_id, query.clone()));
                                    }
                                    let mut unopened_only = ui.ctx().data(|data| data.get_temp::<bool>(unopened_id)).unwrap_or_default();
                                    let filter_changed = ui.checkbox(&mut unopened_only, "Unopened only").changed();
                                    if filter_changed {
                                        ui.ctx().data_mut(|data| data.insert_temp(unopened_id, unopened_only));
                                        search.request_focus();
                                    }
                                    ui.small(format!("Opened {} of {}", find.opened.len(), find.archives.len()));
                                    let archives: Vec<_> = find.filtered_archives(&query, unopened_only).collect();
                                    if archives.is_empty() {
                                        ui.weak("No matching archives");
                                    }
                                    let stored = ui.ctx().data(|data| data.get_temp::<usize>(selected_id)).unwrap_or(find.current);
                                    let selected = if search.changed() || filter_changed { 0 } else {
                                        archives.iter().position(|&(index, _)| index == stored).unwrap_or(0)
                                    }.saturating_add_signed(movement).min(archives.len().saturating_sub(1));
                                    if let Some(&(index, _)) = archives.get(selected) {
                                        ui.ctx().data_mut(|data| data.insert_temp(selected_id, index));
                                        if enter && can_switch {
                                            if index != find.current {
                                                next_find_archive = Some(index);
                                            }
                                            ui.close();
                                        }
                                    }
                                    if movement != 0 {
                                        search.request_focus();
                                        ui.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
                                    }
                                    let mut scroll = egui::ScrollArea::vertical().max_height(250.0);
                                    if movement != 0 || search.changed() || filter_changed || picker.clicked() {
                                        scroll = scroll.vertical_scroll_offset(selected as f32 * (21.0 + ui.spacing().item_spacing.y));
                                    }
                                    scroll.show_rows(ui, 21.0, archives.len(), |ui, rows| {
                                        for row in rows {
                                            let (index, path) = archives[row];
                                            let label = path.to_string_lossy().escape_debug().to_string();
                                            let title = if find.opened.contains(&index) { format!("✓ {label}") } else { label.clone() };
                                            if ui.add_enabled(can_switch, egui::Button::new(title).selected(row == selected).truncate())
                                                .on_hover_text(&label).clicked()
                                            {
                                                if index != find.current {
                                                    next_find_archive = Some(index);
                                                }
                                                ui.close();
                                            }
                                        }
                                    });
                                });
                        }
                    });
                }
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), 22.0),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        if ui.button("Reveal").clicked() {
                            reveal = true;
                        }
                        let can_copy_path = state.path.to_str().is_some();
                        copy_archive_path = ui
                            .add_enabled(can_copy_path, egui::Button::new("Copy path"))
                            .on_disabled_hover_text("The archive path cannot be represented as UTF-8")
                            .clicked();
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            let path = state.path.display().to_string();
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&path).size(11.0).color(t.text_muted),
                                )
                                .truncate(),
                            )
                            .on_hover_text(path);
                        });
                    },
                );
                ui.add_space(6.0);
                // Up/Down in the filter move the member cursor and Enter
                // toggles its selection, so the list works without a mouse.
                let filter_id = egui::Id::new("archive-filter");
                let focus_search = state.listing.is_some() && ui.input_mut(|input| {
                    let mut pressed = false;
                    input.events.retain(|event| {
                        let search_key = matches!(event, egui::Event::Key {
                            key: egui::Key::F3, pressed: true, modifiers, ..
                        } if modifiers.is_none());
                        pressed |= search_key && matches!(event, egui::Event::Key { repeat: false, .. });
                        !search_key
                    });
                    pressed
                });
                let cursor_move = member_cursor_input(ctx, filter_id, page_rows);
                let filter = ui.add(
                    egui::TextEdit::singleline(&mut state.filter)
                        .char_limit(256)
                        .id(filter_id)
                        .desired_width(f32::INFINITY)
                        .hint_text("Filter archive members (arrows move, Shift extends, Enter opens/selects)")
                        .margin(egui::vec2(8.0, 6.0)),
                ).on_hover_text("F3 focuses this filter. Up/Down move one member; PageUp/PageDown move one list viewport. Hold Shift to add a range to the selection.");
                let toggle_cursor =
                    filter.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                if Self::take_tool_opened(ui.ctx(), "archive") || toggle_cursor || focus_search {
                    filter.request_focus();
                }
                if focus_search {
                    filter.scroll_to_me(Some(egui::Align::Center));
                    if let Some(mut text_state) = egui::TextEdit::load_state(ui.ctx(), filter_id) {
                        text_state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                            egui::text::CCursor::new(0),
                            egui::text::CCursor::new(state.filter.chars().count()),
                        )));
                        text_state.store(ui.ctx(), filter_id);
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    ui.label("File size");
                    let response = ui.add_enabled(state.listing.is_some() && state.run.is_none(),
                        egui::TextEdit::singleline(&mut state.member_filter.size_input)
                            .id(egui::Id::new("archive-size-filter"))
                            .char_limit(64).desired_width(180.0).hint_text("+1mi -10mi"))
                        .on_hover_text("Declared unpacked regular-file size: + minimum, - maximum, no sign exact. Two constraints form a range. b, k/m/g/t are decimal; ki/mi/gi/ti are binary. Blank disables this filter; navigation folders remain available.");
                    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, response.enabled(), "Archive regular-file size constraints"));
                    #[cfg(any(test, feature = "visual-qa"))]
                    ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("archive-filter-input", "Archive regular-file size constraints")), response.rect));
                    ui.label("Depth");
                    let depth = ui.add_enabled(state.listing.is_some() && state.run.is_none(),
                        egui::TextEdit::singleline(&mut state.member_filter.depth_input)
                            .id(egui::Id::new("archive-depth-filter")).char_limit(24).desired_width(110.0).hint_text("2 or 1..3"))
                        .on_hover_text("Depth from archive root: root members are 1, src/file is 2. Exact 2, minimum 2.., maximum ..3, inclusive 2..4. Applies to real member paths; navigation folders stay available. Blank disables it.");
                    depth.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, depth.enabled(), "Archive member depth constraints"));
                    #[cfg(any(test, feature = "visual-qa"))]
                    ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("archive-filter-input", "Archive member depth constraints")), depth.rect));
                });

                ui.horizontal_wrapped(|ui| {
                    let enabled = state.listing.is_some() && state.run.is_none();
                    ui.label("Modified (UTC)");
                    let dates = ui.add_enabled(enabled, egui::TextEdit::singleline(&mut state.member_filter.modified_input)
                        .id(egui::Id::new("archive-modified-filter")).char_limit(24).desired_width(240.0).hint_text("2026-01-01..2026-02-01"))
                        .on_hover_text("UTC dates only. A single date matches that day; start.. includes the start, ..end excludes the end. Unknown modification times do not match an active range. Navigation folders remain available.");
                    dates.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, dates.enabled(), "Archive modification dates in UTC"));
                    #[cfg(any(test, feature = "visual-qa"))]
                    ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("archive-filter-input", "Archive modification dates in UTC")), dates.rect));
                    ui.label("Extensions");
                    let extensions = ui.add_enabled(enabled, egui::TextEdit::singleline(&mut state.member_filter.extensions_input)
                        .id(egui::Id::new("archive-extensions-filter")).char_limit(256).desired_width(160.0).hint_text("pdf jpg tar.gz"))
                        .on_hover_text("Any listed literal extension, separated by spaces; optional leading dots. Case-insensitive, final filename only, including multi-part suffixes. Applies to all real member types; navigation folders remain available. Blank disables it. No wildcards.");
                    extensions.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, extensions.enabled(), "Archive member extensions"));
                    #[cfg(any(test, feature = "visual-qa"))]
                    ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("archive-filter-input", "Archive member extensions")), extensions.rect));
                });
                state.member_filter.exclusion.ui(ui, state.listing.is_some() && state.run.is_none());
                if state.listing.as_ref().is_some_and(|listing| listing.kind == crate::archive::ArchiveKind::Zip) {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("File comment");
                        ui.add(egui::TextEdit::singleline(&mut state.member_filter.comment_query)
                            .char_limit(256).desired_width(210.0).hint_text("Search comments"))
                            .on_hover_text("Match text in loaded ZIP file comments, ignoring case. Long comments may be shortened.");
                        ui.label("Encryption");
                        for (encrypted, label) in [(None, "Any"), (Some(true), "Encrypted"), (Some(false), "Unencrypted")] {
                            ui.selectable_value(&mut state.member_filter.encrypted, encrypted, label)
                                .on_hover_text("Filter by the encryption flag recorded in ZIP metadata.");
                        }
                        if let Some(listing) = &state.listing {
                            let filter = &mut state.member_filter;
                            let methods = filter.compression_methods.get_or_insert_with(|| compression_totals(listing));
                            egui::ComboBox::from_id_salt("archive-compression-filter")
                                .selected_text(filter.compression_method.as_deref().unwrap_or("Any compression"))
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut filter.compression_method, None, "Any compression");
                                    for (method, totals) in methods.iter() {
                                        if ui.selectable_label(filter.compression_method.as_ref() == Some(method), format!("{method} ({})", totals.entries)).clicked() {
                                            filter.compression_method = Some(method.clone());
                                        }
                                    }
                                });
                        }
                    });
                    if let Some(methods) = &state.member_filter.compression_methods
                        && !methods.is_empty()
                    {
                        ui.collapsing("Compression summary", |ui| {
                            egui::Grid::new("archive-compression-summary").striped(true).show(ui, |ui| {
                                for label in ["Method", "Files", "Packed bytes", "Unpacked bytes"] {
                                    ui.strong(label);
                                }
                                ui.end_row();
                                for (method, totals) in methods {
                                    let active = state.member_filter.compression_method.as_ref() == Some(method);
                                    if ui.selectable_label(active, method)
                                        .on_hover_text("Toggle the filter for this method").clicked()
                                    {
                                        state.member_filter.compression_method = (!active).then(|| method.clone());
                                        ui.ctx().request_repaint();
                                    }
                                    ui.label(totals.files.to_string());
                                    ui.label(totals.packed.to_string());
                                    ui.label(totals.unpacked.to_string());
                                    ui.end_row();
                                }
                            });
                            ui.small("Declared sizes for regular files across the loaded archive.");
                            if state.listing.as_ref().is_some_and(|listing| listing.truncated) {
                                ui.small("Partial listing");
                            }
                        });
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    let enabled = state.listing.is_some() && state.run.is_none();
                    matching_modes_ui(ui, &mut state.member_filter.options, enabled);
                    ui.add_enabled(enabled, egui::Checkbox::new(&mut state.member_filter.options.case_sensitive, "Match case"));
                    ui.add_enabled(enabled, egui::Checkbox::new(&mut state.member_filter.exclude_matches, "Exclude matches"))
                        .on_hover_text("Hide paths matched by the current path/name filter. An empty pattern matches everything, so exclusion hides all rows. Invalid patterns still show an error and no rows.");
                    ui.add_enabled(enabled, egui::Checkbox::new(&mut state.member_filter.options.smart_case, "Smart case"))
                        .on_hover_text("Match case when the query contains Unicode uppercase characters, including regex syntax. Match case overrides this; inline regex flags still apply.");
                    ui.add_enabled(enabled, egui::Checkbox::new(&mut state.member_filter.options.basename_only, "Filename only"))
                        .on_hover_text("Match the final filename or navigation-folder name instead of the full internal path. Applies to all matching modes, including exclusion.");
                    hidden_entries_ui(ui, &mut state.member_filter.kinds, enabled);
                    let reset = ui.add_enabled(enabled && state.member_filter.has_filters(&state.filter), egui::Button::new("Reset filters"))
                        .on_hover_text("Clear the path, size, depth and date queries, Regex/case/exclusion options, type filters and narrowing. Keep folder, sorting, selection, saved selection and history.");
                    #[cfg(any(test, feature = "visual-qa"))]
                    ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("archive-reset-filters"), reset.rect));
                    if reset.clicked() {
                        state.member_filter.reset_filters(&mut state.filter);
                        filter.request_focus();
                    }
                    if state.member_filter.saved_filters_ui(ui, &mut state.filter, enabled) {
                        filter.request_focus();
                    }
                });
                ui.add_space(6.0);
                if state.run.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            egui::RichText::new("Reading archive contents…")
                                .size(11.0)
                                .color(t.text_muted),
                        );
                    });
                }
                ui.horizontal_wrapped(|ui| {
                    let test = ui.add_enabled(state.listing.is_some() && state.run.is_none() && state.extract.is_none() && state.check.is_none(), egui::Button::new("Test archive"))
                        .on_hover_text("Read every member without extraction, using the ZIP password below when needed. Limited to 128 MiB decoded data.");
                    #[cfg(feature = "visual-qa")]
                    ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("archive-test"), test.rect));
                    start_check = test.clicked();
                    if let Some(listing) = &state.listing
                        && listing.kind == crate::archive::ArchiveKind::Zip
                    {
                        use crate::archive_check::MemberCheckScope;
                        let idle = state.run.is_none() && state.extract.is_none() && state.check.is_none();
                        for (scope, label, enabled, description) in [
                            (MemberCheckScope::Selected, "Test selected", state.selected.iter().any(|&row| row < listing.members.len()), "Check selected ZIP entries, including hidden selections."),
                            (MemberCheckScope::Visible, "Test visible", !state.member_filter.visible_set.is_empty(), "Check all shown ZIP entries, including rows below the viewport."),
                            (MemberCheckScope::SearchMatches, "Test search matches", !state.search_match_rows.is_empty(), "Check original ZIP search matches, including entries hidden by the current filters."),
                        ] {
                            if scope == MemberCheckScope::SearchMatches && !enabled {
                                continue;
                            }
                            if ui.add_enabled(idle && enabled, egui::Button::new(label))
                                .on_hover_text(format!("{description} No extraction. Strict mode checks the full header table."))
                                .clicked()
                            {
                                test_member_scope = Some(scope);
                                start_check = true;
                            }
                        }
                        ui.add_enabled_ui(idle, |ui| {
                            ui.menu_button("Verify CRC candidates…", |ui| {
                                let rows = repeated_crc_rows(
                                    listing,
                                    state.member_filter.visible(listing, &state.filter),
                                );
                                let label = format!("Compare {} visible candidates", rows.len());
                                if ui
                                    .add_enabled(!rows.is_empty(), egui::Button::new(label))
                                    .on_hover_text("Read the candidates and group by actual size and SHA-256. Validate all ZIP headers.")
                                    .clicked()
                                {
                                    crc_candidate_rows = rows;
                                    test_member_scope = Some(MemberCheckScope::CrcCandidates);
                                    start_check = true;
                                    ui.close();
                                }
                            });
                        });
                    }
                    if state.listing.is_some() {
                        let groups=ui.add_enabled(state.run.is_none() && state.extract.is_none() && state.check.is_none(),egui::Button::new("Find matching contents"))
                            .on_hover_text("Read every member, then group safe regular files by actual size and SHA-256. ZIP requires consistent headers and unique names, with CRC/AES verification and one-use password. TAR validates headers and compressed streams but has no payload checksum; 128 MiB decoded and 8 MiB identity metadata limits. No extraction or deletion.");
                        #[cfg(feature="visual-qa")]
                        ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new("archive-content-groups"),groups.rect));
                        if groups.clicked() {state.strict_zip_headers=state.listing.as_ref().is_some_and(|listing|listing.kind==crate::archive::ArchiveKind::Zip);start_check=true;start_content_groups=true;}
                    }

                    if state.listing.as_ref().is_some_and(|listing| listing.kind == crate::archive::ArchiveKind::Zip) {
                        let strict = ui.add_enabled(state.check.is_none() && state.extract.is_none(), egui::Checkbox::new(&mut state.strict_zip_headers, "Strict ZIP headers"))
                            .on_hover_text("Also compare local and central headers and reject duplicate names. Some permissive ZIP archives fail this stricter check.");
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("archive-strict-headers"), strict.rect));
                        let _ = strict;
                    }
                    if let Some(run) = &state.check {
                        ui.spinner();
                        ui.label(format!("Checking… {} decoded bytes", run.progress.load(std::sync::atomic::Ordering::Relaxed)));
                        stop_check = ui.small_button("Stop check").clicked();
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(80));
                    }
                });
                check_actions = check_result::check_result_ui(ui, state);
                if let Some(path) = &state.saved_archive_sfv
                    && ui.small_button("Verify saved SFV")
                        .on_hover_text(format!(
                            "Open {} for verification. Relative paths are resolved from the manifest folder.",
                            path.display(),
                        )).clicked()
                {
                    verify_saved_sfv = Some(path.clone());
                }
                let status = if let Some(run) = &state.extract {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        use crate::archive::{ExtractProgress, TarExtractStage};
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
                        let (progress, current) = match run.progress() {
                            ExtractProgress::Zip { processed, total, current, bytes_written } => (
                                format!("Extracting… {processed}/{total} processed · {} written", format_size(bytes_written)), current,
                            ),
                            ExtractProgress::Tar(stage) => (match stage {
                                TarExtractStage::Reading => "Reading TAR contents…",
                                TarExtractStage::Decoding => "Decoding TAR stream…",
                                TarExtractStage::Extracting => "Extracting TAR members…",
                            }.to_owned(), None),
                        };
                        let status = ui.label(
                            egui::RichText::new(progress)
                                .size(11.0)
                                .color(t.text_muted),
                        );
                        if ui
                            .small_button("Stop")
                            .on_hover_text("Stop extracting; members already written stay")
                            .clicked()
                        {
                            stop_extract = true;
                        }
                        if let Some(name) = current {
                            let mut chars = name.escape_debug();
                            let mut label: String = chars.by_ref().take(512).collect();
                            if chars.next().is_some() {
                                label.push('…');
                            }
                            ui.add(egui::Label::new(&label).truncate())
                                .on_hover_text(label);
                        }
                        Some(status)
                    })
                    .inner
                } else {
                    ui.horizontal_wrapped(|ui| {
                        let status = state.status.as_ref().map(|status| {
                            ui.label(
                                egui::RichText::new(status)
                                    .size(11.0)
                                    .color(t.text_secondary),
                            )
                        });
                        if let Some(path) = &state.extract_output
                            && ui.small_button("Open output folder")
                                .on_hover_text(path.display().to_string())
                                .clicked()
                        {
                            open_extract_output = Some(path.clone());
                        }
                        if state.extract_report_text.is_some() {
                            copy_extract_report = ui.small_button("Copy extraction report").clicked();
                            if state.extract_output.is_some() {
                                save_extract_report = ui.add_enabled(
                                    self.archive_export_receiver.is_none(),
                                    egui::Button::new("Save extraction report").small(),
                                )
                                .on_hover_text("Save a text file in the extraction output folder")
                                .clicked();
                            }
                        }
                        if state.extract_sfv_indexes.is_some() {
                            save_extract_sfv = ui.add_enabled(
                                self.archive_export_receiver.is_none(),
                                egui::Button::new("Save SFV for this extraction").small(),
                            )
                            .on_hover_text("Save declared ZIP checksums for the files from this extraction in its output folder")
                            .clicked();
                        }
                        status
                    }).inner
                };
                // Announce progress and the result to assistive technology.
                if let Some(status) = status {
                    ui.ctx().accesskit_node_builder(status.id, |node| {
                        node.set_role(egui::accesskit::Role::Status);
                        node.set_live(egui::accesskit::Live::Polite);
                    });
                }
                if let Some(error) = &state.error {
                    ui.add(
                        egui::Label::new(egui::RichText::new(error).size(11.0).color(t.accent_red))
                            .wrap(),
                    );
                    // Once listed, errors come from extraction: re-listing
                    // would drop the selection, and Extract retries it.
                    if state.listing.is_none() && ui.button("Retry").clicked() {
                        retry = true;
                    }
                }

                let tree = state.listing.as_ref().and_then(|listing| listing.tree.as_ref().ok()).cloned();
                if tree.is_some() {
                    ui.checkbox(&mut state.member_filter.folder_sidebar.open, "Folder tree");
                }
                let render_listing = |ui: &mut egui::Ui, state: &mut ArchiveState| {
                    members::listing_ui(ui, state, t, cursor_move, toggle_cursor, rows_height, &other_panel_path, &self.ws.bookmarks.items, &self.recent_archive_outputs, &mut self.default_archive_output, self.archive_export_receiver.is_none())
                };
                listing_actions = if let Some(tree) = tree.filter(|_| state.member_filter.folder_sidebar.open) {
                    ui.horizontal_top(|ui| {
                        let width = (ui.available_width() * 0.27).min(220.0);
                        let destination = if state.extract.is_none() && state.check.is_none() {
                            state.extract_destination.resolve(&state.path, &other_panel_path, &state.custom_extract_folder)
                        } else {
                            None
                        };
                        let save_directory = self.archive_export_receiver.is_none()
                            .then(|| {
                                if state.copy_format == crate::archive_export::Format::Sfv {
                                    archive_sfv_directory(state, &other_panel_path).map(std::borrow::Cow::into_owned)
                                } else {
                                    Some(other_panel_path.clone())
                                }
                            }).flatten();
                        let can_test_branch = state.run.is_none() && state.check.is_none() && state.extract.is_none()
                            && state.listing.as_ref().is_some_and(|listing| listing.kind == crate::archive::ArchiveKind::Zip && !listing.members.is_empty());
                        let tree_action = ui.allocate_ui_with_layout(
                            egui::vec2(width, 0.0), Layout::top_down(Align::Min),
                            |ui| state.member_filter.folder_sidebar.show(ui, &tree, state.member_filter.folder.as_deref(), width, rows_height, destination.as_deref(), save_directory.as_deref(), can_test_branch),
                        ).inner;
                        if let Some(folder_sidebar::Action::Select { folder, select }) = &tree_action
                            && let Some(listing) = &state.listing
                        {
                            change_folder_selection(listing, folder, &mut state.selected, *select);
                            state.member_filter.range_anchor = None;
                        }
                        if let Some(folder_sidebar::Action::SelectRows(rows)) = &tree_action
                            && let Some(listing) = &state.listing
                        {
                            state.selected.extend(rows.iter().copied().filter(|&row| row < listing.members.len()));
                            state.member_filter.range_anchor = None;
                        }
                        ui.separator();
                        let mut actions = ui.vertical(|ui| render_listing(ui, state)).inner;
                        match tree_action {
                            Some(folder_sidebar::Action::Navigate(folder)) => actions.navigate = Some(Some(folder)),
                            Some(folder_sidebar::Action::BrowseBranch(folder)) => actions.browse_branch = Some(folder),
                            Some(folder_sidebar::Action::Extract(folder)) => actions.extract = Some(ExtractScope::Branch(folder)),
                            Some(folder_sidebar::Action::TestBranch(folder)) => {
                                start_check = true;
                                test_member_scope = Some(crate::archive_check::MemberCheckScope::Branch);
                                test_branch = Some(folder);
                            }
                            Some(folder_sidebar::Action::CopyPath(path)) => copy_internal_folder_path = Some(path),
                            Some(folder_sidebar::Action::RevealMember(row)) => actions.reveal_member = Some(row),
                            Some(folder_sidebar::Action::ExtractRows(rows)) => actions.extract = Some(ExtractScope::Rows(rows)),
                            Some(folder_sidebar::Action::Inspect(folder)) => {
                                if let Some(listing) = &state.listing {
                                    state.member_filter.folder_sidebar.inspect_branch(listing, folder);
                                    ui.ctx().request_repaint();
                                }
                            }
                            Some(folder_sidebar::Action::ExportListing { folder, save }) => {
                                if let Some(listing) = &state.listing {
                                    let rows = state.member_filter.branch_export_rows(listing, &folder);
                                    let text = crate::archive_export::format(&state.path, listing, &rows, state.copy_format);
                                    if save {
                                        if let Some(directory) = save_directory {
                                            actions.save_members = Some(text.map(|text| (
                                                directory.join(state.copy_format.listing_filename()), text,
                                            )));
                                        }
                                    } else {
                                        actions.copy_members = Some(text.map(|text| (text, rows.len())));
                                    }
                                }
                            }
                            _ => {}
                        }
                        actions
                    }).inner
                } else {
                    render_listing(ui, state)
                };
            });
        }

        if restore_search_selection && let Some(state) = self.ui.tools.archive.as_mut() {
            state.selected = state.search_match_rows.iter().copied().collect();
            state.member_filter.range_anchor = None;
            ctx.request_repaint();
        }

        if let Some(index) = next_search_match
            && let Some(state) = self.ui.tools.archive.as_mut()
            && let Some(&row) = state.search_match_rows.get(index)
        {
            state.search_match_cursor = Some(index);
            listing_actions.reveal_member = Some(row);
        }

        if show_search_matches
            && let Some(state) = self.ui.tools.archive.as_mut()
            && let Some(listing) = &state.listing
        {
            let focused = state.member_filter.focused.or_else(|| {
                state
                    .search_match_cursor
                    .and_then(|index| state.search_match_rows.get(index).copied())
            });
            state.member_filter.narrow_to_rows(
                state.search_match_rows.iter().copied(),
                listing.members.len(),
            );
            if let Some(row) = focused
                && state
                    .member_filter
                    .visible(listing, &state.filter)
                    .contains(&row)
            {
                state.member_filter.focused = Some(row);
                state.member_filter.scroll_to_focused = true;
            }
            ctx.request_repaint();
        } else if let Some(row) = listing_actions.reveal_member
            && let Some(state) = self.ui.tools.archive.as_mut()
            && let Some(listing) = &state.listing
        {
            if !state
                .member_filter
                .reveal_member(listing, &state.filter, row)
            {
                self.toast(
                    ctx,
                    crate::toasts::ToastKind::Info,
                    "The current archive filters hide this file",
                    false,
                );
            }
            ctx.request_repaint();
        } else if let Some((back, steps)) = listing_actions.history_requested
            && let Some(state) = self.ui.tools.archive.as_mut()
        {
            state.member_filter.history_jump(back, steps);
            ctx.request_repaint();
        } else if let Some(flat) = listing_actions.flat_view
            && let Some(state) = self.ui.tools.archive.as_mut()
        {
            state.member_filter.set_flat_view(flat);
            ctx.request_repaint();
        } else if let Some(folder) = listing_actions.browse_branch
            && let Some(state) = self.ui.tools.archive.as_mut()
        {
            state.member_filter.navigate_scope(Some(folder), true);
            ctx.request_repaint();
        } else if let Some(folder) = listing_actions.navigate
            && let Some(state) = self.ui.tools.archive.as_mut()
        {
            state.member_filter.navigate(folder);
            ctx.request_repaint();
        }

        if let Some(field) = listing_actions.sort_requested
            && let Some(state) = self.ui.tools.archive.as_mut()
        {
            state.member_filter.order.choose(field);
            ctx.request_repaint();
        }

        self.remember_archive_preferences();
        if return_to_find
            && let Some(find) = self
                .ui
                .tools
                .archive
                .as_mut()
                .and_then(|state| state.return_to_find.take())
        {
            self.ui.tools.archive = None;
            self.ui.modals.find = Some(*find.find);
            Self::mark_modal_opened(ctx, UiModal::Find);
            ctx.request_repaint();
            return;
        }
        if let Some(index) = next_find_archive
            && let Some(mut find) = self
                .ui
                .tools
                .archive
                .as_mut()
                .filter(|state| state.extract.is_none() && state.check.is_none())
                .and_then(|state| state.return_to_find.take())
        {
            let path = find.archives[index].clone();
            let selection = find.find.matching_archive_members(&path);
            find.current = index;
            let side = self.ui.tools.side.unwrap_or_else(|| self.ws.active.other());
            self.open_archive_on(path, side, ctx);
            if let Some(state) = self.ui.tools.archive.as_mut() {
                state.return_to_find = Some(find);
                state.initial_archive_view = InitialArchiveView::Matches(selection);
            }
            return;
        }
        if !window_open || escape_requested {
            // Dropping the run cancels it after the member in progress.
            if self
                .ui
                .tools
                .archive
                .as_ref()
                .is_some_and(|state| state.extract.is_some())
            {
                self.toast_at(
                    now,
                    crate::toasts::ToastKind::Info,
                    "Extraction cancelled; some members may already be extracted".to_string(),
                    false,
                );
            }
            self.ui.tools.archive = None;
            return;
        }
        if listing_actions.test_member.is_some() {
            start_check = true;
            test_member_scope = Some(crate::archive_check::MemberCheckScope::Entry);
        }
        if stop_check && let Some(state) = self.ui.tools.archive.as_mut() {
            state.check = None;
            state.check_result = Some(Err("Stopped; no complete result.".into()));
            state.check_recorded_at = Some(jiff::Timestamp::now());
        } else if start_check && let Some(state) = self.ui.tools.archive.as_mut() {
            let repaint = ctx.clone();
            state.check_result = None;
            state.content_group_view.invalidate();
            state.content_group_page = 0;
            state.content_member_pages.clear();
            state.check_recorded_at = None;
            state.check_strict_snapshot = Some(
                state.strict_zip_headers
                    || test_member_scope
                        == Some(crate::archive_check::MemberCheckScope::CrcCandidates),
            );
            let start = if start_content_groups {
                crate::archive_check::start_content_groups
            } else {
                crate::archive_check::start
            };
            let password = Some(std::mem::take(&mut state.password));
            let notify: crate::archive::Notify =
                std::sync::Arc::new(move || repaint.request_repaint());
            state.check = Some(if let Some(scope) = test_member_scope {
                let selection = state
                    .listing
                    .as_ref()
                    .into_iter()
                    .flat_map(|listing| {
                        let selected_only =
                            scope == crate::archive_check::MemberCheckScope::Selected;
                        let rows = if let Some(row) = listing_actions.test_member {
                            vec![row]
                        } else if scope == crate::archive_check::MemberCheckScope::CrcCandidates {
                            std::mem::take(&mut crc_candidate_rows)
                        } else if let Some(folder) = &test_branch {
                            state.member_filter.branch_export_rows(listing, folder)
                        } else if scope == crate::archive_check::MemberCheckScope::SearchMatches {
                            state.search_match_rows.clone()
                        } else {
                            state
                                .member_filter
                                .copy_rows(listing, &state.selected, selected_only)
                        };
                        rows.into_iter().filter_map(|row| listing.members.get(row))
                    })
                    .map(|member| crate::archive_check::ContentMember {
                        index: member.index,
                        path: member.path.clone(),
                        size: member.size,
                    })
                    .collect();
                crate::archive_check::start_member_check(
                    state.path.clone(),
                    password,
                    state.strict_zip_headers,
                    scope,
                    selection,
                    notify,
                )
            } else {
                start(
                    state.path.clone(),
                    password,
                    state.strict_zip_headers,
                    notify,
                )
            });
        }
        if check_actions.select_content_groups
            && let Some(state) = self.ui.tools.archive.as_mut()
            && let (Some(Ok(report)), Some(listing)) = (&state.check_result, &state.listing)
            && let Err(error) =
                change_content_group_selection(report, listing, None, true, &mut state.selected)
        {
            state.error = Some(error);
        }
        if let Some((group, select)) = check_actions.select_content_group
            && let Some(state) = self.ui.tools.archive.as_mut()
            && let (Some(Ok(report)), Some(listing)) = (&state.check_result, &state.listing)
            && let Err(error) = change_content_group_selection(
                report,
                listing,
                Some(group),
                select,
                &mut state.selected,
            )
        {
            state.error = Some(error);
        }
        if let Some((ranks, select)) = check_actions.select_shown_groups
            && let Some(state) = self.ui.tools.archive.as_mut()
            && let (Some(Ok(report)), Some(listing)) = (&state.check_result, &state.listing)
            && let Err(error) = change_shown_content_groups_selection(
                report,
                listing,
                &ranks,
                select,
                &mut state.selected,
            )
        {
            state.error = Some(error);
        }
        if let Some(ranks) = check_actions.select_redundant_groups
            && let Some(state) = self.ui.tools.archive.as_mut()
            && let (Some(Ok(report)), Some(listing)) = (&state.check_result, &state.listing)
            && let Err(error) = select_redundant_content_groups(
                report,
                listing,
                ranks.as_deref(),
                &state.content_keep,
                &mut state.selected,
            )
        {
            state.error = Some(error);
        }
        if let Some(state) = self.ui.tools.archive.as_mut()
            && let Some(listing) = &state.listing
        {
            state
                .selection_history
                .observe(&state.selected, listing.members.len());
        }
        if let Some(result) = check_actions.copy_check_report {
            match result {
                Ok(text) => self.write_clipboard(&text, "archive check report", ctx),
                Err(error) => self.toast(ctx, crate::toasts::ToastKind::Error, error, false),
            }
        }
        if let Some(path) = listing_actions.copy_member_path {
            self.write_clipboard(&path, "archive entry path", ctx);
        }
        if let Some(result) = listing_actions.copy_members {
            match result {
                Ok((text, count)) => self.write_clipboard(
                    &text,
                    &format!("listing for {count} archive members"),
                    ctx,
                ),
                Err(error) => self.toast(ctx, crate::toasts::ToastKind::Error, error, false),
            }
        }
        if let Some(result) = listing_actions.save_members {
            match result {
                Ok((path, text)) => self.start_archive_export(ctx, path, text),
                Err(error) => self.toast(ctx, crate::toasts::ToastKind::Error, error, false),
            }
        }
        if let Some(path) = verify_saved_sfv {
            self.open_checksum_list(path, ctx);
            ctx.request_repaint();
        }
        if stop_extract && let Some(state) = self.ui.tools.archive.as_mut() {
            // Dropping the run cancels it after the member in progress.
            state.extract = None;
            state.extract_output = None;
            state.extract_sfv_indexes = None;
            state.status =
                Some("Extraction stopped; members already written stay in place".to_string());
            self.ws.left.refresh();
            self.ws.right.refresh();
        }
        if reveal && let Some(state) = &self.ui.tools.archive {
            self.ws.reveal(&state.path);
        }
        if let Some(path) = open_extract_output {
            self.open_archive_output(path, ctx);
        }
        if copy_extract_report
            && let Some(report) = self
                .ui
                .tools
                .archive
                .as_ref()
                .and_then(|state| state.extract_report_text.clone())
        {
            self.write_clipboard(&report, "Archive extraction report", ctx);
        }
        if save_extract_report {
            self.save_archive_extract_report(ctx);
        }
        if save_extract_sfv {
            self.save_archive_extract_sfv(ctx);
        }
        if let Some(path) = listing_actions.check_output_space {
            let port = self.ws.free_space_port();
            let wake = ctx.clone();
            let (sender, receiver) = std::sync::mpsc::channel();
            let target = path.clone();
            match std::thread::Builder::new()
                .name("archive-space-check".into())
                .spawn(move || {
                    let _ =
                        sender.send(probe_archive_output_space(&target, |path| port.probe(path)));
                    wake.request_repaint();
                }) {
                Ok(_) => {
                    if let Some(state) = self.ui.tools.archive.as_mut() {
                        state.archive_space_check = Some(ArchiveSpaceCheck {
                            path,
                            result: None,
                            receiver: Some(receiver),
                        });
                    }
                }
                Err(error) => self.toast(
                    ctx,
                    crate::toasts::ToastKind::Error,
                    format!("Could not start free-space check: {error}"),
                    false,
                ),
            }
        }
        if let Some(path) = copy_internal_folder_path {
            self.write_clipboard(&path, "Internal archive folder path", ctx);
        }
        if let Some(comment) = copy_archive_comment {
            self.write_clipboard(&comment, "Archive comment", ctx);
        }
        if copy_archive_path
            && let Some(path) = self
                .ui
                .tools
                .archive
                .as_ref()
                .and_then(|state| state.path.to_str())
        {
            let path = path.to_owned();
            self.write_clipboard(&path, "Archive path", ctx);
        }
        if retry
            && let Some((path, find, view, destination, custom_folder)) =
                self.ui.tools.archive.as_mut().map(|state| {
                    (
                        state.path.clone(),
                        state.return_to_find.take(),
                        std::mem::take(&mut state.initial_archive_view),
                        std::mem::take(&mut state.extract_destination),
                        std::mem::take(&mut state.custom_extract_folder),
                    )
                })
        {
            let side = self.ui.tools.side.unwrap_or_else(|| self.ws.active.other());
            self.open_archive_on(path, side, ctx);
            if let Some(state) = self.ui.tools.archive.as_mut() {
                state.return_to_find = find;
                state.initial_archive_view = view;
                state.extract_destination = destination;
                state.custom_extract_folder = custom_folder;
            }
            return;
        }
        if let Some(scope) = listing_actions.extract {
            self.start_archive_extract(ctx, scope, &other_panel_path);
        }
    }

    fn start_archive_extract(
        &mut self,
        ctx: &egui::Context,
        scope: ExtractScope,
        other_panel_path: &std::path::Path,
    ) {
        let Some(state) = self.ui.tools.archive.as_mut() else {
            return;
        };
        if state.check.is_some() || state.extract.is_some() {
            return;
        }
        let Some(dest) = state.extract_destination.resolve(
            &state.path,
            other_panel_path,
            &state.custom_extract_folder,
        ) else {
            return;
        };
        let Some(listing) = state.listing.as_ref() else {
            return;
        };
        let indexes = scope.indexes(listing, &state.selected, &state.member_filter.visible);
        if indexes.is_empty() {
            return;
        }
        let sfv_indexes = (listing.kind == crate::archive::ArchiveKind::Zip
            && !state.zip_extract_options.flatten)
            .then(|| indexes.clone());
        let archive = state.path.clone();
        // Empty is a valid ZIP password too; preserve it as Some rather than
        // treating an empty field as an absent password.
        let password = Some(std::mem::take(&mut state.password));
        let output = dest.into_owned();
        let target = if state.extract_destination == ExtractDestination::NewFolder {
            crate::archive::ExtractTarget::NewFolder(output.clone())
        } else {
            crate::archive::ExtractTarget::Folder(output.clone())
        };
        let repaint = ctx.clone();
        let run = crate::archive::start_extract(
            archive,
            target,
            indexes,
            password,
            state.zip_extract_options,
            std::sync::Arc::new(move || repaint.request_repaint()),
        );
        if let Some(state) = self.ui.tools.archive.as_mut() {
            state.extract = Some(run);
            state.archive_space_check = None;
            state.extract_output = Some(output);
            state.extract_sfv_indexes = sfv_indexes;
            state.extract_report_text = None;
            state.error = None;
            state.status = None;
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) enum ExtractDestination {
    #[default]
    OtherPanel,
    ArchiveFolder,
    NewFolder,
    Custom,
    SavedFolder(PathBuf),
}

impl ExtractDestination {
    fn resolve<'a>(
        &'a self,
        archive: &'a std::path::Path,
        other_panel_path: &'a std::path::Path,
        custom_folder: &'a str,
    ) -> Option<std::borrow::Cow<'a, std::path::Path>> {
        use std::borrow::Cow;
        use std::path::{Component, Path};

        let archive_folder = || {
            archive
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
        };
        Some(match self {
            Self::OtherPanel => Cow::Borrowed(other_panel_path),
            Self::ArchiveFolder => Cow::Borrowed(archive_folder()),
            Self::NewFolder => {
                let stem = archive.file_stem()?;
                let compound = archive.extension().is_some_and(|extension| {
                    ["gz", "bz2", "xz", "zst", "zstd"]
                        .iter()
                        .any(|suffix| extension.eq_ignore_ascii_case(suffix))
                });
                let stem_path = Path::new(stem);
                let folder_name = if compound
                    && stem_path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("tar"))
                {
                    Path::new(stem_path.file_stem()?)
                } else {
                    stem_path
                };
                let folder_name = match folder_name.components().next() {
                    Some(Component::Normal(name)) => name,
                    _ => std::ffi::OsStr::new("Archive contents"),
                };
                Cow::Owned(archive_folder().join(folder_name))
            }
            Self::Custom => {
                let path = std::path::Path::new(custom_folder);
                if !path.is_absolute() || custom_folder.contains('\0') {
                    return None;
                }
                Cow::Borrowed(path)
            }
            Self::SavedFolder(path) => {
                if !path.is_absolute() {
                    return None;
                }
                Cow::Borrowed(path)
            }
        })
    }
}

fn remember_archive_output(
    recent: &mut std::collections::VecDeque<PathBuf>,
    path: &std::path::Path,
) {
    if let Ok(path) = std::path::absolute(path) {
        recent.retain(|previous| previous != &path);
        recent.push_front(path);
        recent.truncate(crate::session::RECENT_ARCHIVE_OUTPUT_LIMIT);
    }
}

enum ExtractScope {
    Rows(Vec<usize>),
    Selected,
    Visible,
    All,
    Branch(PathBuf),
}

impl ExtractScope {
    fn estimated_bytes(
        &self,
        listing: &crate::archive::ArchiveListing,
        selected: &std::collections::BTreeSet<usize>,
        visible: &[usize],
    ) -> u128 {
        fn sum<'a>(members: impl Iterator<Item = &'a crate::archive::ArchiveMember>) -> u128 {
            members
                .filter(|member| member.is_regular && !member.is_dir && !member.is_symlink)
                .map(|member| u128::from(member.size))
                .sum()
        }

        let member = |row: &usize| listing.members.get(*row);
        match self {
            Self::Rows(rows) => sum(rows.iter().filter_map(member)),
            Self::Selected => sum(selected.iter().filter_map(member)),
            Self::Visible => sum(visible.iter().filter_map(member)),
            Self::All => sum(listing.members.iter()),
            Self::Branch(folder) => sum(listing
                .members
                .iter()
                .filter(|member| member.path.starts_with(folder))),
        }
    }

    fn indexes(
        &self,
        listing: &crate::archive::ArchiveListing,
        selected: &std::collections::BTreeSet<usize>,
        visible: &[usize],
    ) -> Vec<usize> {
        let member_index = |row: &usize| listing.members.get(*row).map(|member| member.index);
        match self {
            Self::Rows(rows) => rows.iter().filter_map(member_index).collect(),
            Self::Selected => selected.iter().filter_map(member_index).collect(),
            Self::Visible => visible.iter().filter_map(member_index).collect(),
            Self::All => listing.members.iter().map(|member| member.index).collect(),
            Self::Branch(folder) => listing
                .members
                .iter()
                .filter(|member| member.path.starts_with(folder))
                .map(|member| member.index)
                .collect(),
        }
    }
}

/// Passwords never enter persisted app/session state. Clear egui's undo history
/// each frame as `TextEdit` otherwise keeps plaintext snapshots across frames.
fn archive_password_input(
    ui: &mut egui::Ui,
    password: &mut zeroize::Zeroizing<String>,
) -> egui::Response {
    ui.horizontal_wrapped(|ui| {
        ui.label("ZIP password");
        let mut output = egui::TextEdit::singleline(&mut **password)
            .id_salt("archive-extraction-password")
            .password(true)
            .desired_width(180.0)
            .hint_text("For this operation")
            .show(ui);
        #[cfg(feature = "visual-qa")]
        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("archive-password-input"), (output.response.rect, output.response.id)));
        output.state.clear_undoer();
        output.state.store(ui.ctx(), output.response.id);
        output.response.response.on_hover_text("ZIP password (ZipCrypto or AES), used only for extraction, integrity checking or content-group scans. Cleared when either operation starts or the archive pane closes.")
    }).inner
}

/// A fixed-width table cell whose label starts at the left edge
/// (`add_sized` would center it).
fn left_cell(ui: &mut egui::Ui, width: f32, height: f32, label: egui::Label) -> egui::Response {
    ui.allocate_ui_with_layout(
        egui::vec2(width, height),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(width);
            ui.add(label)
        },
    )
    .inner
}

#[cfg(test)]
mod tests;
