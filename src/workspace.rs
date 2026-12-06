//! UI-agnostic application core: two panels, the active-panel marker,
//! pending operations and the running transfer. All file-manager behaviour
//! lives here so it can be driven and tested without a GUI. The UI layer
//! only renders this state and forwards [`Command`]s / notify callbacks.

use std::path::{Path, PathBuf};

mod commands;
mod delete;
mod fileops;
pub(crate) use fileops::LinkKind;
pub(crate) use fileops::{document_templates, document_templates_dir};
mod space_probe;
pub mod tabs;
mod transfer_queue;

pub use transfer_queue::QueueRow;

use crate::command::Command;
use crate::panel::{self, FileEntry, PanelState, PreviewContent};
use crate::scan::{self, FlatList};
#[cfg(test)]
use crate::transfer;
use crate::transfer::{
    CopyMethod, OverwritePolicy, PostTransferAction, TransferKind, TransferSpec, TransferState,
};
use crate::ui_request::{UiModal, UiRequest};

const UI_DEEP_OBSERVATION_ENTRY_BUDGET: usize = 100_000;

#[derive(Debug, PartialEq, Eq, Clone, Copy, Hash)]
pub enum ActivePanel {
    Left,
    Right,
}

impl ActivePanel {
    pub const fn other(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }

    /// `(this side's, the other side's)` value out of a `(left, right)` pair.
    pub const fn order<T>(self, left: T, right: T) -> (T, T) {
        match self {
            Self::Left => (left, right),
            Self::Right => (right, left),
        }
    }
}

/// Immutable target captured when the batch-rename sheet opens. Keeping the
/// panel side, directory, names, and collision set together prevents a later
/// click in the other panel from silently retargeting the operation.
#[derive(Clone)]
pub struct BatchRenameContext {
    pub(crate) opened_at: std::time::SystemTime,
    pub(crate) camera_models: std::collections::HashMap<String, String>,
    pub(crate) photo_dates: std::collections::HashMap<String, std::time::SystemTime>,
    pub(crate) photo_bindings: std::collections::HashMap<String, crate::image_metadata::Identity>,
    /// Modification dates from the opening listing, keyed by original name.
    pub modified: std::collections::HashMap<String, std::time::SystemTime>,
    /// Filesystem creation times from the opening listing, when available.
    pub created: std::collections::HashMap<String, std::time::SystemTime>,
    pub accessed: std::collections::HashMap<String, std::time::SystemTime>,
    /// Display sizes captured at opening, including already measured folders.
    pub sizes: std::collections::HashMap<String, u64>,
    pub panel: ActivePanel,
    pub dir: PathBuf,
    pub folding: crate::rename_order::NameFolding,
    pub targets: Vec<String>,
    /// The targets that are folders: their whole name is renamed as a stem.
    pub dirs: std::collections::HashSet<String>,
    pub existing: std::collections::HashSet<String>,
}

impl BatchRenameContext {
    pub(crate) fn plan(
        &self,
        existing: &std::collections::HashSet<String>,
        rule: &crate::rename::RenameRule,
    ) -> Vec<crate::rename::RenamePlan> {
        crate::rename::plan_batch_rename_in_folder(
            &self.targets,
            existing,
            rule,
            &self.dirs,
            self.folding,
            self.rename_timestamps(rule),
            crate::rename::RenameFolder {
                path: Some(&self.dir),
                camera_models: Some(&self.camera_models),
            },
        )
    }

    pub(crate) fn camera_counter_needs_metadata(&self, rule: &crate::rename::RenameRule) -> bool {
        rule.numbering.is_some() && rule.number_by_camera && self.camera_models.is_empty()
    }

    fn rename_timestamps(
        &self,
        rule: &crate::rename::RenameRule,
    ) -> crate::rename::RenameTimestamps<'_> {
        use crate::rename::{DateSource, RenameTimestamps};
        match rule.date_stamp.as_ref().map(|stamp| stamp.source) {
            Some(DateSource::BatchStart) => RenameTimestamps::Shared(self.opened_at),
            Some(DateSource::Photographed) => RenameTimestamps::PerName(&self.photo_dates),
            Some(DateSource::Created) => RenameTimestamps::PerName(&self.created),
            Some(DateSource::Accessed) => RenameTimestamps::PerName(&self.accessed),
            _ => RenameTimestamps::PerName(&self.modified),
        }
    }
}

/// Immutable disk-usage view captured when the treemap opens. The directory
/// and sized rows travel together so later panel navigation cannot relabel the
/// existing layout.
pub struct TreemapSnapshot {
    pub dir: PathBuf,
    pub items: Vec<(FileEntry, u64)>,
}

/// A copy/move awaiting user confirmation in the dialog.
pub struct PendingTransfer {
    pub kind: TransferKind,
    pub entries: Vec<FileEntry>,
    pub expectations: Vec<crate::transfer::TransferExpectation>,
    pub target: PathBuf,
    pub conflicts: Vec<String>,
    pub policy: OverwritePolicy,
    pub method: CopyMethod,
    pub durability: crate::operation::DurabilityProfile,
    pub version_retention: crate::operation::VersionRetentionPolicy,
    pub name_policy: crate::filesystem_policy::NamePolicy,
    pub symlink_policy: crate::filesystem_policy::SymlinkPolicy,
    pub filesystem: Box<crate::filesystem_policy::OperationPreflight>,
    pub flat: FlatList,
    /// One generation-bound snapshot produced off the UI thread. Size, free
    /// space, and volume relation are never mixed across different plans.
    pub space: TransferSpaceState,
    /// Conflict-free drag/drop preserves its immediate-run UX, but only after
    /// the background preflight has published a trustworthy size snapshot.
    pub start_when_ready: bool,
    pub choose_kind: bool,
    consumes_staged_move: bool,
    remember_symlink_policy: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferSpaceState {
    Pending {
        generation: u64,
    },
    Ready {
        generation: u64,
        need_bytes: u64,
        free: crate::ports::SpaceProbeOutcome,
        relation: crate::ports::VolumeRelation,
    },
    Failed {
        generation: u64,
        failure: crate::ports::NativeFailure,
        free: crate::ports::SpaceProbeOutcome,
        relation: crate::ports::VolumeRelation,
    },
}

impl PendingTransfer {
    /// A same-volume move is an instant rename. Every copy reserves its full
    /// logical size because a native clone attempt may fall back to byte copy.
    fn op_class(&self) -> crate::fs_util::OpClass {
        use crate::fs_util::OpClass;
        match self.kind {
            TransferKind::Move => OpClass::Move {
                same_volume: self.symlink_policy != crate::filesystem_policy::SymlinkPolicy::Follow
                    && matches!(
                        self.space,
                        TransferSpaceState::Ready {
                            relation: crate::ports::VolumeRelation::Same,
                            ..
                        }
                    ),
            },
            TransferKind::Copy => OpClass::Copy,
        }
    }

    pub fn space_verdict(&self) -> crate::fs_util::SpaceVerdict {
        let TransferSpaceState::Ready {
            need_bytes, free, ..
        } = &self.space
        else {
            return crate::fs_util::SpaceVerdict::Indeterminate;
        };
        let free = match free {
            crate::ports::SpaceProbeOutcome::Known { bytes, .. } => Some(*bytes),
            crate::ports::SpaceProbeOutcome::Unknown(_) => None,
        };
        crate::fs_util::space_verdict(*need_bytes, free, self.op_class(), 0, 0)
    }

    pub fn needs_no_space(&self) -> bool {
        matches!(
            self.op_class(),
            crate::fs_util::OpClass::Move { same_volume: true }
        )
    }

    pub const fn space_ready(&self) -> bool {
        matches!(self.space, TransferSpaceState::Ready { .. })
    }

    pub const fn need_bytes(&self) -> Option<u64> {
        match self.space {
            TransferSpaceState::Pending { .. } => None,
            TransferSpaceState::Ready { need_bytes, .. } => Some(need_bytes),
            TransferSpaceState::Failed { .. } => None,
        }
    }

    pub const fn free_space(&self) -> Option<&crate::ports::SpaceProbeOutcome> {
        match &self.space {
            TransferSpaceState::Pending { .. } => None,
            TransferSpaceState::Ready { free, .. } | TransferSpaceState::Failed { free, .. } => {
                Some(free)
            }
        }
    }

    pub const fn space_failure(&self) -> Option<&crate::ports::NativeFailure> {
        match &self.space {
            TransferSpaceState::Failed { failure, .. } => Some(failure),
            TransferSpaceState::Pending { .. } | TransferSpaceState::Ready { .. } => None,
        }
    }

    /// True when the operation cannot fit on the target volume.
    pub fn overflows(&self) -> bool {
        matches!(
            self.space_verdict(),
            crate::fs_util::SpaceVerdict::WontFit { .. }
        )
    }
}

fn should_auto_start_after_preflight(transfer: &PendingTransfer) -> bool {
    transfer.start_when_ready
        && (transfer.needs_no_space()
            || matches!(
                transfer.space_verdict(),
                crate::fs_util::SpaceVerdict::Fits | crate::fs_util::SpaceVerdict::Tight
            ))
}

/// Pending file operation awaiting user confirmation.
pub enum PendingOp {
    Transfer(PendingTransfer),
    Delete {
        entries: Vec<FileEntry>,
        targets: Vec<crate::ports::TrashBatchItem>,
        flat: FlatList,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteOrigin {
    Confirmation,
    Duplicates,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeleteItemResult {
    pub path: PathBuf,
    pub outcome: crate::ports::TrashItemOutcome,
    /// Present when a Versioned delete preserved a restore copy before Trash.
    pub version: Option<crate::version_store::VersionRecord>,
}

/// Ordered, per-path result of one background delete batch.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DeleteOutcome {
    pub attempt_id: crate::operation::TransferAttemptId,
    pub operation_id: crate::operation::OperationId,
    pub submitted: crate::operation_view::SubmittedSummary,
    pub origin: DeleteOrigin,
    pub items: Vec<DeleteItemResult>,
    pub trashed: usize,
    pub failed: usize,
    pub failures: Vec<crate::operation::ClassifiedFailure>,
    /// The worker stopped without a terminal report, so some mutations may
    /// have committed even though no per-path success could be confirmed.
    pub indeterminate: bool,
    pub cancelled: bool,
}

impl DeleteOutcome {
    /// Whether the panels must re-list: something was trashed, or the worker
    /// died mid-item, so a trash may have committed without a report.
    pub fn refresh_required(&self) -> bool {
        self.trashed > 0
            || (self.indeterminate
                && self.items.iter().any(|item| {
                    matches!(
                        item.outcome,
                        crate::ports::TrashItemOutcome::Indeterminate(_)
                    )
                }))
    }
}

fn trash_undo_action(outcome: &DeleteOutcome) -> Option<crate::undo::Action> {
    if outcome.indeterminate || outcome.trashed == 0 {
        return None;
    }
    let items = outcome
        .items
        .iter()
        .filter(|item| item.outcome == crate::ports::TrashItemOutcome::Trashed)
        .filter_map(|item| {
            let version = item.version.clone()?;
            Some(crate::undo::TrashedItem {
                path: item.path.clone(),
                version,
            })
        })
        .collect::<Vec<_>>();
    if items.is_empty() || items.len() != outcome.trashed {
        // Missing version records means Fast/Verified/no-op store: not undoable.
        return None;
    }
    Some(crate::undo::Action::Trash { items })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeleteActivity {
    pub completed: usize,
    pub total: usize,
    pub cancel_requested: bool,
}

#[derive(Clone)]
pub struct ActiveTransferView {
    pub attempt_id: crate::operation::TransferAttemptId,
    pub operation_id: crate::operation::OperationId,
    pub submitted: crate::operation_view::SubmittedSummary,
    pub progress: TransferState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferTerminalState {
    Done,
    Failed,
    Cancelled,
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferTerminalReport {
    pub attempt_id: crate::operation::TransferAttemptId,
    pub operation_id: crate::operation::OperationId,
    pub submitted: crate::operation_view::SubmittedSummary,
    pub terminal: TransferTerminalState,
    pub errors: Vec<String>,
    pub failures: Vec<crate::operation::ClassifiedFailure>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TransferPollOutcome {
    pub undo_recorded: bool,
    pub terminal: Option<TransferTerminalReport>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ActionExecution {
    Completed,
    Started,
}

struct TransferPolicies {
    collision: OverwritePolicy,
    symlink_override: Option<crate::filesystem_policy::SymlinkPolicy>,
}

pub(crate) struct StagedFiles {
    kind: TransferKind,
    entries: Vec<FileEntry>,
    by_path: std::collections::HashMap<PathBuf, usize>,
}

impl StagedFiles {
    pub(crate) fn kind_for(&self, entry: &FileEntry) -> Option<TransferKind> {
        let captured = &self.entries[*self.by_path.get(&entry.path)?];
        match (&captured.identity, &entry.identity) {
            (
                crate::panel::ListingIdentity::Captured(expected),
                crate::panel::ListingIdentity::Captured(current),
            ) if expected.same_shallow_binding(current) => Some(self.kind),
            _ => None,
        }
    }
}

struct CommandCapabilityCache {
    left_path: PathBuf,
    right_path: PathBuf,
    left_read_only: bool,
    right_read_only: bool,
    expires_at: std::time::Instant,
}

pub struct Workspace {
    pub left: PanelState,
    pub right: PanelState,
    pub active: ActivePanel,
    tabs: [tabs::PaneTabs; 2],
    tab_revision: u64,
    pub(crate) listing_column_presets: [Option<crate::panel::ListingColumnPreset>; 3],
    pub pending_op: Option<PendingOp>,
    pub(crate) staged_files: Option<StagedFiles>,
    pub safe_state: Option<crate::operation::SafeState>,
    pub durability_profile: crate::operation::DurabilityProfile,
    pub version_retention: crate::operation::VersionRetentionPolicy,
    pub sync_guard_policy: crate::sync_guard::GuardPolicy,
    pub name_policy: crate::filesystem_policy::NamePolicy,
    pub symlink_policy: crate::filesystem_policy::SymlinkPolicy,
    /// Typed intents waiting for the app shell. This replaces the former
    /// collection of one-shot booleans and optional payload slots.
    ui_requests: crate::ui_request::UiRequestQueue,
    /// Persisted directory bookmarks (favorites + quick-jump slots 1..9).
    pub bookmarks: crate::bookmarks::Bookmarks,
    persistence: std::sync::Arc<dyn crate::persistence::Persist>,
    bookmark_gate: crate::persistence::StoreGate,
    /// Atomic owner of the transfer queue, active worker, and per-job history
    /// intent. Workspace applies only the controller's typed outcomes.
    transfers: transfer_queue::TransferQueueController,
    space_probes: space_probe::SpaceProbeController,
    free_space_port: std::sync::Arc<dyn crate::ports::FreeSpacePort>,
    deletes: delete::DeleteController,
    /// Sole owner of reversible-operation history and replay reservations.
    undo: crate::undo::UndoCenter,
    command_capabilities: std::cell::RefCell<Option<CommandCapabilityCache>>,
    pub nav_lock: bool,
    pub(crate) new_tabs_at_end: bool,
    last_command: Option<Command>,
    /// The cursor entry the preview pane last found nothing to show for (a
    /// folder, or an image the provider declines), so `sync_preview` does
    /// not retry `make_preview` on every frame while the cursor rests there.
    preview_declined: Option<panel::PreviewIdentity>,
    /// Operation whose recovery contract is being reconciled off the UI
    /// thread. Filesystem mutations stay blocked until that contract is
    /// either queued or rejected.
    recovery_preparing: Option<crate::operation::OperationId>,
}

/// `(from, to)` pairs for a Move: each entry goes from its current path to
/// `target/name`. Recorded as an [`undo::Action::Move`] so the move is
/// reversible. Pure/testable.
pub fn move_pairs(entries: &[FileEntry], target: &Path) -> Vec<(PathBuf, PathBuf)> {
    entries
        .iter()
        .map(|e| (e.path.clone(), target.join(&e.name)))
        .collect()
}

/// `(volume, file id)` of a listed file, when the listing captured both:
/// rows sharing it are hard links to one inode. Only unix listings capture
/// these today (`path_identity::native_identity` returns none elsewhere), so
/// hard-link dedup is unix-only until Windows file indexes are captured.
pub fn hard_link_key(entry: &FileEntry) -> Option<(u64, u64)> {
    match &entry.identity {
        crate::panel::ListingIdentity::Captured(identity) => {
            Some((identity.volume?, identity.file_id?))
        }
        _ => None,
    }
}

/// The panel's only selected file, when exactly one file (and no other
/// file) is selected among its visible rows.
fn single_selected_file(panel: &PanelState) -> Option<PathBuf> {
    let mut files = panel.selected_entries().into_iter().filter(|e| !e.is_dir);
    let only = files.next()?;
    files.next().is_none().then_some(only.path)
}

/// Prefer the same name across panes, then use the opposite cursor when
/// that pane has no explicit selection.
fn diff_counterpart<'a>(panel: &'a PanelState, entry: &FileEntry) -> Option<&'a FileEntry> {
    panel
        .entries()
        .iter()
        .find(|other| !other.is_dir && other.name_lower == entry.name_lower)
        .or_else(|| {
            panel
                .selection_is_empty()
                .then(|| panel.cursor_entry().filter(|other| !other.is_dir))
                .flatten()
        })
}

/// Whether a Move would put every entry back in the folder it is in.
fn moves_within_folder(entries: &[FileEntry], target: &Path) -> bool {
    entries
        .iter()
        .all(|entry| entry.path.parent() == Some(target))
}

/// A Get-Info card rebuilt once the folder size or item count it was
/// waiting for has been measured; `None` while nothing new is known.
fn refreshed_info(source: &PanelState, card: &panel::InfoCard) -> Option<panel::InfoCard> {
    let path = card.pending.as_ref()?;
    let sizes = source.size_snapshot();
    let (size, children) = (sizes.size_of(path), sizes.count_of(path));
    // Map lookups only: the listing is searched once something new landed.
    let size_landed = size.is_some() && card.size == panel::MEASURING;
    let children_landed = children.is_some() && card.children.is_none();
    if !size_landed && !children_landed {
        return None;
    }
    let entry = source.entries().iter().find(|entry| &entry.path == path)?;
    Some(panel::make_info(entry, size, children))
}

/// "1 symlink" / "3 symlinks": a count with its noun in the right number,
/// shared by the toasts here so none falls back to "symlink(s)".
fn count_noun(count: usize, singular: &str, plural: &str) -> String {
    format!("{count} {}", if count == 1 { singular } else { plural })
}

/// Toast for a link command: the count, plus the first failure's own text
/// (path and OS error) so the user can see why, not just how many failed.
fn validate_link_sources(
    entries: &[FileEntry],
    target: &Path,
    kind: LinkKind,
) -> Result<(), String> {
    let target_volume = (kind == LinkKind::Hard)
        .then(|| std::fs::metadata(target).ok())
        .flatten()
        .and_then(|metadata| {
            crate::path_identity::PathIdentity::from_metadata(target.to_path_buf(), &metadata)
                .volume
        });
    for entry in entries {
        let current = crate::path_identity::PathIdentity::observe(&entry.path).ok();
        if !matches!(
            (&entry.identity, current),
            (crate::panel::ListingIdentity::Captured(expected), Some(current))
                if current.exists && expected.same_shallow_binding(&current)
        ) {
            return Err(format!("The source item changed: {}", entry.path.display()));
        }
        if kind == LinkKind::Hard
            && let crate::panel::ListingIdentity::Captured(identity) = &entry.identity
        {
            if identity.kind != Some(crate::path_identity::PathKind::File) {
                return Err("Hard links require regular files".into());
            }
            if let (Some(source), Some(target)) = (identity.volume, target_volume)
                && source != target
            {
                return Err(
                    "Hard links require the source and destination to be on the same volume".into(),
                );
            }
        }
    }
    Ok(())
}

fn link_report_message(noun: (&str, &str), created: usize, errors: &[String]) -> String {
    let created = count_noun(created, noun.0, noun.1);
    match errors {
        [] => format!("Created {created}"),
        [only] => format!("Created {created}; {only}"),
        [first, rest @ ..] => format!("Created {created}; {first} (+{} more)", rest.len()),
    }
}

/// Toast for a smart-select command: how many rows it added, or `none`
/// when nothing changed, so a command that matched nothing is not silent.
fn smart_select_message(added: usize, noun: (&str, &str), none: &str) -> String {
    if added == 0 {
        none.to_string()
    } else {
        format!("Selected {}", count_noun(added, noun.0, noun.1))
    }
}

/// Toast for a sort with no header column (extension, kind): which column
/// and direction is now active, since nothing on screen shows it.
/// Navigation targets for a Favorites row; bookmark metadata is read-only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FavoriteTarget {
    CurrentPanel,
    OtherPanel,
    NewTab,
    BackgroundTab,
}

/// A change offered by the Favorites rail's context menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FavoriteEdit {
    Rename(String),
    AssignSlot(u8),
    Remove,
    ClearSlot,
    MoveUp,
    MoveDown,
}

fn sort_notice(column: &str, order: crate::panel::SortOrder) -> String {
    let direction = match order {
        crate::panel::SortOrder::Asc => "ascending",
        crate::panel::SortOrder::Desc => "descending",
    };
    format!("Sorted by {column}, {direction}")
}

/// Toast for a view toggle that changes no visible control.
fn toggle_notice(setting: &str, on: bool) -> String {
    format!("{setting}: {}", if on { "on" } else { "off" })
}

/// Toast for assigning a quick-jump slot, naming the folder that held the
/// slot before when it is taken over.
fn assign_slot_message(slot: u8, name: &str, previous: Option<&str>) -> String {
    match previous {
        Some(previous) => format!("Quick jump {slot} \u{2192} {name} (was {previous})"),
        None => format!("Quick jump {slot} \u{2192} {name}"),
    }
}

/// Toast for marking a folder with a trust label, saying what it changes.
fn trust_notice(root: &Path, label: crate::trust::TrustLabel) -> String {
    let mut blocked = Vec::new();
    if !label.allows_run_command() {
        blocked.push("Run command");
    }
    if !label.allows_external_providers() {
        blocked.push("external providers");
    }
    if !label.allows_auto_archive_inspect() {
        blocked.push("automatic archive inspection");
    }
    let effect = match blocked.as_slice() {
        [] => "everything is allowed".to_string(),
        [only] => format!("{only} is blocked"),
        [rest @ .., last] => format!("{} and {last} are blocked", rest.join(", ")),
    };
    format!("Marked {} as {}: {effect}", root.display(), label.label())
}

/// The toast after a trust change and whether it is an error: a label that
/// could not be saved still applies, but only until restart.
fn trust_change_notice(
    root: &Path,
    label: crate::trust::TrustLabel,
    saved: bool,
) -> (String, bool) {
    let notice = trust_notice(root, label);
    if saved {
        (notice, false)
    } else {
        (
            format!("{notice} (not saved; applies until restart, see persistence health)"),
            true,
        )
    }
}

/// Toast for applying a workspace profile, naming saved folders that no
/// longer exist (those sides were left where they were).
fn profile_applied_message(name: &str, missing: &[&PathBuf]) -> String {
    if missing.is_empty() {
        return format!("Applied workspace profile \"{name}\"");
    }
    let folders = missing
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "Applied workspace profile \"{name}\", but a saved folder is missing (that side was left as is): {folders}. Save the profile again to update it."
    )
}

/// Keep only the move placements that landed under their original name, so undo
/// reverses them faithfully. A `KeepBoth` conflict lands at "name copy.ext"; a
/// move there cannot be undone by relocating the file under the original name
/// (that would be a different operation), so it is dropped. Pure/testable.
fn faithfully_undoable(placements: Vec<(PathBuf, PathBuf)>) -> Vec<(PathBuf, PathBuf)> {
    placements
        .into_iter()
        .filter(|(src, dst)| src.file_name() == dst.file_name())
        .collect()
}

fn filesystem_preflight(
    entries: &[FileEntry],
    target: &Path,
    name_policy: crate::filesystem_policy::NamePolicy,
) -> Box<crate::filesystem_policy::OperationPreflight> {
    let profile = crate::volume_profile::profile(target);
    let names = entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect::<Vec<_>>();
    Box::new(crate::filesystem_policy::OperationPreflight {
        normalization: crate::filesystem_policy::preview_normalization(
            names.iter().copied(),
            name_policy.normalization,
            profile.case_sensitive.unwrap_or(false),
            crate::filesystem_policy::is_normalization_insensitive(&profile.filesystem),
        ),
        portability: crate::filesystem_policy::audit_names(names.iter().copied()),
        capabilities: crate::filesystem_policy::matrix_for_profile(
            &profile,
            std::fs::metadata(target).is_ok(),
        ),
    })
}

pub fn trash_batch_item_from_listing(
    path: PathBuf,
    identity: &crate::panel::ListingIdentity,
) -> crate::ports::TrashBatchItem {
    match identity {
        crate::panel::ListingIdentity::Captured(expected) => {
            crate::ports::TrashBatchItem::Ready(crate::ports::TrashTarget {
                path,
                expected: expected.clone(),
            })
        }
        crate::panel::ListingIdentity::CaptureFailed(failure) => {
            crate::ports::TrashBatchItem::CaptureFailed {
                path,
                failure: failure.clone(),
            }
        }
        crate::panel::ListingIdentity::Unavailable => crate::ports::TrashBatchItem::CaptureFailed {
            path,
            failure: crate::ports::NativeFailure {
                kind: crate::ports::NativeFailureKind::Unsupported,
                message: "the visible listing did not capture a lexical filesystem identity"
                    .to_string(),
            },
        },
    }
}

fn trash_batch_item(entry: &FileEntry) -> crate::ports::TrashBatchItem {
    trash_batch_item_from_listing(entry.path.clone(), &entry.identity)
}

impl Workspace {
    #[cfg(test)]
    pub fn new(left: PathBuf, right: PathBuf) -> Self {
        Self::with_ports(
            left,
            right,
            std::sync::Arc::new(TestTrashPort),
            std::sync::Arc::new(TestFreeSpacePort),
        )
    }

    #[cfg(test)]
    pub fn with_ports(
        left: PathBuf,
        right: PathBuf,
        trash: std::sync::Arc<dyn crate::ports::TrashPort>,
        free_space: std::sync::Arc<dyn crate::ports::FreeSpacePort>,
    ) -> Self {
        Self::with_ports_and_views(
            left,
            right,
            [crate::panel::ViewConfig::default(); 2],
            trash,
            free_space,
            crate::persistence::ephemeral_persist(),
        )
    }

    #[cfg(test)]
    pub fn with_versioned_delete_ports(
        left: PathBuf,
        right: PathBuf,
        trash: std::sync::Arc<dyn crate::ports::TrashPort>,
        free_space: std::sync::Arc<dyn crate::ports::FreeSpacePort>,
    ) -> Self {
        let mut workspace = Self::with_ports(left, right, trash.clone(), free_space);
        workspace.deletes = delete::DeleteController::with_native_versions(trash);
        workspace
    }

    pub(crate) fn with_ports_and_views(
        left: PathBuf,
        right: PathBuf,
        views: [crate::panel::ViewConfig; 2],
        trash: std::sync::Arc<dyn crate::ports::TrashPort>,
        free_space: std::sync::Arc<dyn crate::ports::FreeSpacePort>,
        persistence: std::sync::Arc<dyn crate::persistence::Persist>,
    ) -> Self {
        let loaded = crate::bookmarks::load_with(persistence.as_ref());
        Self::with_ports_bookmarks_and_views(
            left,
            right,
            views,
            trash,
            free_space,
            loaded,
            persistence,
        )
    }

    #[cfg(feature = "visual-qa")]
    pub(crate) fn with_ports_and_bookmarks(
        left: PathBuf,
        right: PathBuf,
        trash: std::sync::Arc<dyn crate::ports::TrashPort>,
        free_space: std::sync::Arc<dyn crate::ports::FreeSpacePort>,
        bookmarks: crate::bookmarks::Bookmarks,
        persistence: std::sync::Arc<dyn crate::persistence::Persist>,
    ) -> Self {
        Self::with_ports_bookmarks_and_views(
            left,
            right,
            [crate::panel::ViewConfig::default(); 2],
            trash,
            free_space,
            crate::bookmarks::LoadedBookmarks {
                store: bookmarks,
                gate: crate::persistence::StoreGate::missing(),
            },
            persistence,
        )
    }

    fn with_ports_bookmarks_and_views(
        left: PathBuf,
        right: PathBuf,
        views: [crate::panel::ViewConfig; 2],
        trash: std::sync::Arc<dyn crate::ports::TrashPort>,
        free_space: std::sync::Arc<dyn crate::ports::FreeSpacePort>,
        bookmarks: crate::bookmarks::LoadedBookmarks,
        persistence: std::sync::Arc<dyn crate::persistence::Persist>,
    ) -> Self {
        let [left_view, right_view] = views;
        Self {
            left: PanelState::new_with_view(left, left_view),
            right: PanelState::new_with_view(right, right_view),
            active: ActivePanel::Left,
            tabs: Default::default(),
            tab_revision: 0,
            listing_column_presets: [const { None }; 3],
            pending_op: None,
            staged_files: None,
            safe_state: None,
            durability_profile: crate::operation::DurabilityProfile::default(),
            version_retention: crate::operation::VersionRetentionPolicy::default(),
            sync_guard_policy: crate::sync_guard::GuardPolicy::default(),
            name_policy: crate::filesystem_policy::NamePolicy::default(),
            symlink_policy: crate::filesystem_policy::SymlinkPolicy::default(),
            ui_requests: crate::ui_request::UiRequestQueue::default(),
            bookmarks: bookmarks.store,
            persistence,
            bookmark_gate: bookmarks.gate,
            transfers: transfer_queue::TransferQueueController::default(),
            space_probes: space_probe::SpaceProbeController::default(),
            free_space_port: free_space,
            deletes: delete::DeleteController::new(trash),
            undo: crate::undo::UndoCenter::default(),
            command_capabilities: std::cell::RefCell::new(None),
            nav_lock: false,
            new_tabs_at_end: false,
            last_command: None,
            preview_declined: None,
            recovery_preparing: None,
        }
    }

    fn save_bookmarks(&mut self) {
        crate::persistence::report_save(
            "Bookmarks",
            crate::bookmarks::save_with(
                self.persistence.as_ref(),
                &self.bookmarks,
                &mut self.bookmark_gate,
            ),
        );
    }

    pub const fn active_panel(&mut self) -> &mut PanelState {
        match self.active {
            ActivePanel::Left => &mut self.left,
            ActivePanel::Right => &mut self.right,
        }
    }

    pub const fn active_panel_ref(&self) -> &PanelState {
        match self.active {
            ActivePanel::Left => &self.left,
            ActivePanel::Right => &self.right,
        }
    }

    pub const fn inactive_panel(&self) -> &PanelState {
        match self.active {
            ActivePanel::Left => &self.right,
            ActivePanel::Right => &self.left,
        }
    }

    pub const fn inactive_panel_mut(&mut self) -> &mut PanelState {
        match self.active {
            ActivePanel::Left => &mut self.right,
            ActivePanel::Right => &mut self.left,
        }
    }

    /// `(active, inactive)` panes, for code that reads both at once.
    const fn panes(&self) -> (&PanelState, &PanelState) {
        self.active.order(&self.left, &self.right)
    }

    pub(crate) fn emit_ui_request(&mut self, request: UiRequest) {
        self.ui_requests.emit(request);
    }

    pub(crate) fn drain_ui_requests(&mut self) -> Vec<UiRequest> {
        self.ui_requests.drain_snapshot()
    }

    pub(crate) fn defer_ui_requests(&mut self, requests: Vec<UiRequest>) {
        self.ui_requests.prepend_deferred(requests);
    }

    pub(crate) fn first_pending_ui_modal(&self) -> Option<UiModal> {
        self.ui_requests.first_pending_modal()
    }

    pub(crate) fn has_any_pending_ui_modal(&self) -> bool {
        self.ui_requests.has_any_modal()
    }

    #[cfg(test)]
    fn pending_ui_requests(&self) -> Vec<UiRequest> {
        self.ui_requests.snapshot()
    }

    /// Read the last known policy without filesystem probes during modal painting.
    pub(crate) fn known_active_volume_read_only(&self) -> bool {
        self.command_capabilities
            .borrow()
            .as_ref()
            .is_some_and(|cached| match self.active {
                ActivePanel::Left => {
                    cached.left_path == self.left.current_path && cached.left_read_only
                }
                ActivePanel::Right => {
                    cached.right_path == self.right.current_path && cached.right_read_only
                }
            })
    }

    fn pane_read_only(&self) -> (bool, bool) {
        const TTL: std::time::Duration = std::time::Duration::from_secs(5);
        let now = std::time::Instant::now();
        if let Some(cached) = self.command_capabilities.borrow().as_ref()
            && cached.left_path == self.left.current_path
            && cached.right_path == self.right.current_path
            && cached.expires_at > now
        {
            return (cached.left_read_only, cached.right_read_only);
        }

        let read_only = |path: &Path| {
            let profile = crate::volume_profile::profile(path);
            let matrix = crate::filesystem_policy::matrix_for_profile(&profile, true);
            matrix.state(crate::filesystem_policy::Capability::Write)
                == crate::filesystem_policy::CapabilityState::Unavailable
        };
        let left_read_only = read_only(&self.left.current_path);
        let right_read_only = read_only(&self.right.current_path);
        self.command_capabilities
            .replace(Some(CommandCapabilityCache {
                left_path: self.left.current_path.clone(),
                right_path: self.right.current_path.clone(),
                left_read_only,
                right_read_only,
                expires_at: now + TTL,
            }));
        (left_read_only, right_read_only)
    }

    /// Capture the complete command-relevant state for the palette and other
    /// broad command surfaces. The filtered view is visited once without a
    /// temporary allocation.
    pub fn command_context(&self) -> crate::command::CommandContext {
        let (active, inactive) = self.panes();
        let visible_entries = active.filtered_count();
        let cursor = active.cursor_entry();
        let mut visible_files = 0usize;
        let mut visible_allocated_files = 0usize;
        let cursor_file_id = cursor.and_then(crate::panel::FileEntry::regular_file_id);
        let mut cursor_has_visible_hardlink = false;
        let mut selected_entries = 0usize;
        let mut selected_file_count = 0usize;
        let mut first_selected_file_index = None;
        let mut visible_row = 0;
        let mut can_next_selected = false;
        let mut can_previous_selected = false;
        active.visit_filtered(|index, entry| {
            cursor_has_visible_hardlink |= cursor_file_id.is_some()
                && cursor.is_some_and(|row| row.path != entry.path)
                && entry.regular_file_id() == cursor_file_id;
            visible_row += 1;
            if entry.allocated_bytes().is_some() {
                visible_allocated_files = visible_allocated_files.saturating_add(1);
            }
            if !entry.is_dir {
                visible_files = visible_files.saturating_add(1);
            }
            if active.is_selected(&entry.path) {
                can_next_selected |= visible_row > active.cursor();
                can_previous_selected |= visible_row < active.cursor();
                selected_entries = selected_entries.saturating_add(1);
                if !entry.is_dir {
                    selected_file_count = selected_file_count.saturating_add(1);
                    first_selected_file_index.get_or_insert(index);
                }
            }
            true
        });
        let has_transfer_source = cursor.is_some_and(|target| {
            target.is_dir
                && active
                    .picked_entries_excluding(&target.path)
                    .is_ok_and(|entries| !entries.is_empty())
        });
        let listing_entries = if active.selection_is_empty() {
            visible_entries
        } else {
            selected_entries
        };

        let can_diff = if selected_file_count == 2 {
            true
        } else if selected_file_count > 2 {
            // Diff takes a pair; it must not quietly ignore the selection.
            false
        } else if selected_file_count == 1 && single_selected_file(inactive).is_some() {
            true
        } else {
            let candidate = if selected_file_count == 1 {
                first_selected_file_index.and_then(|index| active.entries().get(index))
            } else {
                cursor.filter(|entry| !entry.is_dir)
            };
            candidate.is_some_and(|entry| diff_counterpart(inactive, entry).is_some())
        };

        crate::command::CommandContext {
            visible_entries,
            visible_files,
            visible_allocated_files,
            cursor_has_visible_hardlink,
            cursor_has_regular_identity: cursor_file_id.is_some(),
            selected_visible_files: selected_file_count,
            can_next_selected,
            can_previous_selected,
            other_entries: inactive.entries().len(),
            listing_entries,
            can_diff,
            ..self.base_command_context(selected_entries, has_transfer_source)
        }
    }

    /// Minimal context for always-visible action surfaces. It reuses the
    /// shared availability policy but avoids an O(directory size) scan on
    /// ordinary frames with no selection.
    pub fn action_bar_command_context(&self) -> crate::command::CommandContext {
        let active = self.active_panel_ref();
        let cursor = active.cursor_entry();
        let mut has_selected = false;
        if !active.selection_is_empty() {
            active.visit_filtered(|_, entry| {
                if active.is_selected(&entry.path) {
                    has_selected = true;
                }
                !has_selected
            });
        }

        let has_transfer_source = cursor.is_some_and(|target| {
            target.is_dir
                && active
                    .picked_entries_excluding(&target.path)
                    .is_ok_and(|entries| !entries.is_empty())
        });

        self.base_command_context(usize::from(has_selected), has_transfer_source)
    }

    /// The fields both command contexts share: cursor shape, navigation,
    /// history, the transfer-into-folder gate, preview and blocking state.
    /// Directory-wide counts stay at their defaults.
    fn base_command_context(
        &self,
        selected_entries: usize,
        has_transfer_source: bool,
    ) -> crate::command::CommandContext {
        let (active, inactive) = self.panes();
        let cursor = active.cursor_entry();
        let (closable_tabs_left, closable_tabs_right) = self
            .tab_snapshot(self.active)
            .closable_sides(self.active_tab_index(self.active));
        let duplicate_tabs = self.duplicate_tab_count(self.active);
        let pending_operation = self.pending_op.is_some();
        let transfer_queue_busy = self.has_unfinished_transfer_work();
        let (left_read_only, right_read_only) = self.pane_read_only();
        let (active_read_only, inactive_read_only) =
            self.active.order(left_read_only, right_read_only);
        crate::command::CommandContext {
            picked_entries: match active.selected_elsewhere_count() {
                0 if active.selection_is_empty() => usize::from(cursor.is_some()),
                elsewhere => selected_entries.saturating_add(elsewhere),
            },
            selected_entries,
            has_staged_files: self.staged_files.is_some(),
            has_staged_copy: self
                .staged_files
                .as_ref()
                .is_some_and(|files| files.kind == TransferKind::Copy),
            local_selected_entries: active.selected_count(),
            can_save_selection: active.can_save_selection(),
            can_restore_selection: active.can_restore_selection(),
            can_restore_tab_selection: active.can_restore_tab_selection(),
            has_tab_selection: !active.tab_selection.is_none(),
            tab_count: self.tab_count(self.active),
            active_panel_left: self.active == ActivePanel::Left,
            pane_folders_differ: active.current_path != inactive.current_path,
            active_tab_protected: self.active_panel_ref().tab_close_protected,
            active_tab_pinned: self.active_panel_ref().tab_pinned_path.is_some(),
            other_tab_count: self.tab_count(self.active.other()),
            can_show_active_folder_in_other_pane: self
                .can_show_folder_tab_in_other_pane(self.active, &active.current_path),
            active_tab_index: self.active_tab_index(self.active),
            duplicate_tabs,
            duplicate_tabs_in_either_pane: duplicate_tabs > 0
                || self.duplicate_tab_count(self.active.other()) > 0,
            closed_tabs: self.closed_tab_count(self.active),
            other_closed_tabs: self.closed_tab_count(self.active.other()),
            closable_tabs_left,
            closable_tabs_right,
            cursor_entry: cursor.is_some(),
            cursor_selected: cursor.is_some_and(|entry| active.is_selected(&entry.path)),
            cursor_is_dir: cursor.is_some_and(|entry| entry.is_dir),
            cursor_is_file: cursor.is_some_and(|entry| !entry.is_dir),
            cursor_has_extension: cursor.is_some_and(|entry| {
                !entry.is_dir && crate::pathname::rename_suffix(&entry.path).is_some()
            }),
            cursor_is_symlink: cursor.is_some_and(|entry| entry.is_symlink()),
            can_go_up: active.current_path.parent().is_some(),
            can_go_back: active.can_go_back(),
            can_go_forward: active.can_go_forward(),
            can_transfer_into_cursor_folder: !self.mutations_blocked()
                && !pending_operation
                && !transfer_queue_busy
                && cursor.is_some_and(|target| target.is_dir)
                && has_transfer_source,
            can_undo: self.can_undo(),
            can_redo: self.can_redo(),
            preview_open: inactive.preview.is_some(),
            info_open: matches!(inactive.preview, Some(PreviewContent::Info(_))),
            safe_state: self.safe_state.is_some(),
            active_mutation: self.deletes.is_active(),
            pending_operation,
            active_transfer: self.active_transfer_view().is_some(),
            transfer_queue_busy,
            active_read_only,
            inactive_read_only,
            ..crate::command::CommandContext::default()
        }
    }

    /// Add to the active panel's selection every visible entry whose name also
    /// exists in the inactive panel (by lowercased name). Builds on top of any
    /// existing selection so it composes with mask/manual picks. Like the
    /// relation selectors, it compares against the other folder's full
    /// contents, not just the rows its filter shows.
    pub fn select_same_named(&mut self) {
        let names: std::collections::HashSet<String> = self
            .inactive_panel()
            .entries()
            .iter()
            .map(|e| e.name_lower.clone())
            .collect();
        let picks = {
            let active = self.active_panel_ref();
            crate::compare::matching_name_paths(active.filtered_entries().into_iter(), &names)
        };
        self.active_panel().extend_selection(picks);
    }

    /// Replace the active panel's selection with the entries a cross-pane
    /// relation (vs the inactive panel) picks: only-here, differing, or
    /// identical. Distinct from [`select_same_named`](Self::select_same_named),
    /// which adds all same-named entries regardless of content.
    fn select_by_relation(&mut self, pick: fn(&crate::sync::PaneRelation) -> &Vec<usize>) {
        // Operate over the active panel's VISIBLE (filtered) entries, like the
        // other selectors (select_all / invert / same-named), so the picks are
        // actionable and the on-screen count matches what an op will touch.
        // Compare against the other directory's full contents.
        let active: Vec<FileEntry> = self
            .active_panel_ref()
            .filtered_entries()
            .into_iter()
            .cloned()
            .collect();
        let rel = crate::sync::pane_relation(&active, self.inactive_panel().entries());
        let paths: Vec<PathBuf> = pick(&rel)
            .iter()
            .filter_map(|&i| active.get(i).map(|e| e.path.clone()))
            .collect();
        self.active_panel().replace_selection(paths);
    }

    /// Compare both visible selections against the opposite panel's loaded listing.
    fn select_newer_or_unique_both(&mut self, target: crate::panel::SelectionTarget) {
        use crate::compare::{CompareCriterion, build_compare_map, select_by_compare};
        use crate::panel::DirStatus;

        if [&self.left, &self.right].iter().any(|panel| {
            !matches!(
                panel.dir_status(),
                DirStatus::Listed | DirStatus::Empty | DirStatus::HiddenOnly(_)
            )
        }) {
            self.notice("Both folder listings must be available to compare directories".into());
            return;
        }

        let left = select_by_compare(
            self.left.filtered_entries().into_iter(),
            &build_compare_map(self.right.entries()),
            CompareCriterion::NewerOrUnique(target),
        );
        let right = select_by_compare(
            self.right.filtered_entries().into_iter(),
            &build_compare_map(self.left.entries()),
            CompareCriterion::NewerOrUnique(target),
        );
        self.left.replace_selection(left);
        self.right.replace_selection(right);
    }

    // ── Command dispatch ────────────────────────────────────────────────

    /// Shift+Home/End/PageUp/PageDown: select every entry between the
    /// cursor and `target`'s row (both included, never the ".." row), then
    /// move the cursor there.
    fn extend_select_to(&mut self, target: impl FnOnce(&PanelState) -> usize) {
        let panel = self.active_panel();
        let count = panel.filtered_count();
        if count == 0 {
            return;
        }
        let from = panel.cursor().clamp(1, count);
        let to = target(panel).clamp(1, count);
        let rows = from.min(to)..=from.max(to);
        let picks: Vec<PathBuf> = rows
            .filter_map(|row| panel.filtered_get(row - 1).map(|entry| entry.path.clone()))
            .collect();
        panel.extend_selection(picks);
        panel.set_cursor(to);
        panel.set_scroll_to_cursor(true);
    }

    pub fn execute(&mut self, cmd: Command) {
        if self.mutation_commits_blocked() && cmd.mutates_filesystem() {
            return;
        }
        let cmd = if matches!(cmd, Command::RepeatLast) {
            let Some(previous) = self.last_command else {
                return;
            };
            // Key paths gate the command they name, and `RepeatLast` itself
            // has no predicates: re-apply both gates to what it replays.
            if self.mutation_commits_blocked() && previous.mutates_filesystem() {
                return;
            }
            if crate::command::requires_context(previous)
                && !crate::command::availability(previous, &self.command_context()).enabled
            {
                return;
            }
            previous
        } else {
            if !matches!(
                cmd,
                Command::CursorUp
                    | Command::CursorDown
                    | Command::CursorHome
                    | Command::CursorEnd
                    | Command::CursorFirstFile
                    | Command::CursorLastFile
                    | Command::CursorNextSelected
                    | Command::CursorPreviousSelected
                    | Command::FirstTab
                    | Command::LastTab
                    | Command::GoToTab(_)
                    | Command::CursorPageUp
                    | Command::CursorPageDown
                    | Command::CursorHalfPageUp
                    | Command::CursorHalfPageDown
                    | Command::CursorMove(_)
                    | Command::ExtendSelectUp
                    | Command::ExtendSelectDown
                    | Command::ExtendSelectHome
                    | Command::ExtendSelectEnd
                    | Command::ExtendSelectPageUp
                    | Command::ExtendSelectPageDown
                    | Command::ToggleSelect
                    | Command::ToggleSelectHere
                    | Command::SwitchPanel
                    | Command::FocusLeftPanel
                    | Command::FocusRightPanel
            ) {
                self.last_command = Some(cmd);
            }
            cmd
        };
        match cmd {
            Command::PinTab | Command::UnpinTab => {
                let index = self.active_tab_index(self.active);
                self.set_tab_pinned(self.active, index, cmd == Command::PinTab);
            }
            Command::ProtectTab | Command::UnprotectTab => {
                let index = self.active_tab_index(self.active);
                self.set_tab_close_protection(self.active, index, cmd == Command::ProtectTab);
            }
            Command::MoveTabLeft | Command::MoveTabRight => self.move_active_tab(cmd),
            Command::CloseOtherTabs | Command::CloseTabsLeft | Command::CloseTabsRight => {
                self.close_tabs_around_active(cmd)
            }
            Command::SortTabsByTitle => {
                self.sort_tabs(self.active, tabs::TabSort::Title);
            }
            Command::GroupProtectedTabs => {
                self.sort_tabs(self.active, tabs::TabSort::ProtectedFirst);
            }
            Command::SortTabsByPath => {
                self.sort_tabs(self.active, tabs::TabSort::Path);
            }
            Command::CloseDuplicateTabsBothPanes => {
                self.close_duplicate_tabs(ActivePanel::Left);
                self.close_duplicate_tabs(ActivePanel::Right);
            }
            Command::CloseDuplicateTabs => {
                self.close_duplicate_tabs(self.active);
            }
            Command::NewTab => {
                self.new_tab(self.active, None);
            }
            Command::DuplicateActiveTab => {
                self.duplicate_tab_at(self.active, self.active_tab_index(self.active));
            }
            Command::MoveActiveTabToOther => {
                self.move_tab_to_other(self.active, self.active_tab_index(self.active));
            }
            Command::ShowActiveFolderInOtherPane => {
                self.show_folder_tab_in_other_pane(self.active, self.active_tab_index(self.active));
            }
            Command::CopyActiveTabToOther => {
                self.copy_active_tab_to_other();
            }
            Command::CopyOpenTabPaths => self.emit_ui_request(UiRequest::CopyText {
                text: self.open_tab_paths_for_copy(self.active),
                label: "folder tab paths".into(),
            }),
            Command::CopyTabsToOther => {
                self.copy_tabs_to_other(self.active);
            }
            Command::OpenSelectedFoldersBackgroundTabs => {
                self.open_selected_folders_background_with_notice()
            }
            Command::OpenFolderTab | Command::OpenFolderBackgroundTab => {
                self.open_cursor_folder_in_tab(cmd)
            }
            Command::EditPermissions | Command::EditTimestamps => self.request_metadata_editor(cmd),
            Command::ReopenOtherPaneClosedTab => {
                self.reopen_closed_tab(self.active.other());
            }
            Command::ReopenClosedTab => {
                self.reopen_closed_tab(self.active);
            }
            Command::CloseTab => {
                self.close_tab(self.active);
            }
            Command::GoToTab(index) => {
                self.select_tab(self.active, index);
            }
            Command::FirstTab | Command::LastTab => self.select_edge_tab(cmd),
            Command::NextTab => {
                self.step_tab(self.active, true);
            }
            Command::PreviousTab => {
                self.step_tab(self.active, false);
            }
            Command::FocusLeftPanel | Command::FocusRightPanel => self.focus_side(cmd),
            Command::SwitchPanel => {
                self.active = self.active.other();
            }
            Command::CursorUp => self.cursor_up(),
            Command::CursorDown => self.cursor_down(),
            Command::CursorNextSelected | Command::CursorPreviousSelected => {
                if self.pending_op.is_none() && !self.has_any_pending_ui_modal() {
                    self.active_panel()
                        .jump_to_selected(cmd == Command::CursorNextSelected);
                }
            }
            Command::CursorFirstFile | Command::CursorLastFile => {
                self.active_panel()
                    .jump_to_file_edge(matches!(cmd, Command::CursorLastFile));
            }
            Command::CursorHome => {
                let panel = self.active_panel();
                panel.set_cursor(0);
                panel.set_scroll_to_cursor(true);
            }
            Command::CursorEnd => {
                let panel = self.active_panel();
                panel.set_cursor(panel.filtered_count());
                panel.set_scroll_to_cursor(true);
            }
            Command::CursorPageUp => self.move_cursor_page(false, false),
            Command::CursorPageDown => self.move_cursor_page(true, false),
            Command::CursorHalfPageUp => self.move_cursor_page(false, true),
            Command::CursorHalfPageDown => self.move_cursor_page(true, true),
            Command::CursorMove(delta) => self.move_cursor_by(delta),
            Command::ExtendSelectDown => self.extend_select_down(),
            Command::ExtendSelectUp => self.extend_select_up(),
            Command::ExtendSelectHome => self.extend_select_to(|_| 1),
            Command::ExtendSelectEnd => self.extend_select_to(|panel| panel.filtered_count()),
            Command::ExtendSelectPageUp => self.extend_select_to(|panel| {
                panel
                    .cursor()
                    .saturating_sub(panel.page_rows().max(1))
                    .max(1)
            }),
            Command::ExtendSelectPageDown => self.extend_select_to(|panel| {
                (panel.cursor() + panel.page_rows().max(1)).min(panel.filtered_count())
            }),
            Command::Activate => self.activate_cursor(),
            Command::FollowSymlink => self.follow_symlink(),
            Command::CopySymlinkTarget => self.copy_symlink_target(false),
            Command::CopyResolvedSymlinkTarget => self.copy_symlink_target(true),
            Command::GoUp => {
                self.active_panel().go_up_preserving_miller();
                self.mirror_nav_locked_up();
            }
            Command::JumpBack => {
                self.active_panel().go_back();
            }
            Command::JumpForward => {
                self.active_panel().go_forward();
            }
            Command::JumpSlot(n) => self.jump_to_slot(n),
            Command::AssignSlot(n) => self.assign_slot(n),
            Command::BookmarkSelectedFolders => self.bookmark_selected_folders_with_notice(),
            Command::BookmarkCurrentDir => self.toggle_current_dir_bookmark(),
            Command::ToggleSelectHere => {
                let panel = self.active_panel();
                if let Some(path) = panel.cursor_entry().map(|entry| entry.path.clone()) {
                    panel.toggle_select(path);
                }
            }
            Command::ToggleSelect => self.toggle_select_and_advance(),
            Command::MoveIntoCursorFolder => {
                self.emit_ui_request(UiRequest::TransferIntoCursorFolder(TransferKind::Move))
            }
            Command::CopyIntoCursorFolder => {
                self.emit_ui_request(UiRequest::TransferIntoCursorFolder(TransferKind::Copy))
            }
            Command::TogglePreview => self.toggle_preview_pane(),
            Command::RequestCopy => self.request_copy(),
            Command::DuplicateSelection => self.request_duplicate_selection(),
            Command::RequestMove => self.request_move(),
            Command::StageFilesForCopy => self.stage_picked_files(TransferKind::Copy),
            Command::StageFilesForMove => self.stage_picked_files(TransferKind::Move),
            Command::PasteStagedFiles => self.paste_staged_files(TransferPolicies {
                collision: OverwritePolicy::from(self.name_policy.collision),
                symlink_override: None,
            }),
            Command::PasteStagedFilesOverwrite => self.paste_staged_files(TransferPolicies {
                collision: OverwritePolicy::OverwriteAll,
                symlink_override: None,
            }),
            Command::PasteStagedFilesFollowLinks => self.paste_staged_files(TransferPolicies {
                collision: OverwritePolicy::from(self.name_policy.collision),
                symlink_override: Some(crate::filesystem_policy::SymlinkPolicy::Follow),
            }),
            Command::LinkStagedFiles => self.link_staged_files(LinkKind::Symbolic),
            Command::RelativeLinkStagedFiles => self.link_staged_files(LinkKind::Relative),
            Command::HardLinkStagedFiles => self.link_staged_files(LinkKind::Hard),
            Command::ClearStagedFiles => {
                if self.pending_op.is_none() {
                    self.staged_files = None;
                }
            }
            Command::CreateDir => self.create_dir(),
            Command::CreateEmptyFile => self.create_empty_file(),
            Command::BatchCreate => self.emit_ui_request(UiRequest::BatchCreate),
            Command::CreateDirOther => self.create_dir_in_other(),
            Command::RequestDelete => self.request_delete(),
            Command::BeginRename | Command::BeginRenameKeepExtension => {
                if let Some(entry) = self.active_panel_ref().cursor_entry() {
                    let request = if cmd == Command::BeginRename {
                        UiRequest::Rename(entry.path.clone())
                    } else if !entry.is_dir && crate::pathname::rename_suffix(&entry.path).is_some()
                    {
                        UiRequest::RenameKeepExtension(entry.path.clone())
                    } else {
                        return;
                    };
                    self.emit_ui_request(request);
                }
            }
            Command::OpenFolderOtherPane => self.open_cursor_folder_in_pane(self.active.other()),
            Command::OpenFolderInPane(destination) => self.open_cursor_folder_in_pane(destination),
            Command::SetReturnPoint | Command::GoToReturnPoint => self.folder_return_point(cmd),
            Command::GoHome | Command::GoRoot => self.go_home_or_root(cmd),
            Command::EqualizePanels => self.align_panes(self.active.other()),
            Command::MatchOtherPane => self.align_panes(self.active),
            Command::MatchPaneToOpposite(destination) => self.align_panes(destination),
            Command::SwapVisibleTabs => self.swap_visible_tabs(),
            Command::SwapPanels => {
                std::mem::swap(&mut self.left, &mut self.right);
                self.tabs.swap(0, 1);
                self.tab_revision = self.tab_revision.wrapping_add(1);
                self.active = self.active.other();
            }
            Command::BeginBatchRename => self.emit_ui_request(UiRequest::BatchRename),
            Command::BeginSync => self.emit_ui_request(UiRequest::Sync),
            Command::FindDuplicates => self.emit_ui_request(UiRequest::FindDuplicates),
            Command::DiffFiles => self.emit_ui_request(UiRequest::DiffFiles),
            Command::DiskTreemap => self.emit_ui_request(UiRequest::DiskTreemap),
            Command::BeginFind => self.emit_ui_request(UiRequest::Find),
            Command::FindWithPaneFilter | Command::FindInFolderWithPaneFilter => {
                let panel = self.active_panel_ref();
                if crate::panel::filter_is_active(panel.search_query(), &panel.facets()) {
                    self.emit_ui_request(UiRequest::FindWithPaneFilter {
                        recursive: cmd == Command::FindWithPaneFilter,
                    });
                }
            }
            Command::FindCursorHardlinks => self.find_cursor_hardlinks(),
            Command::FocusFilter => self.emit_ui_request(UiRequest::FocusFilter),
            Command::OpenSavedSearch => self.emit_ui_request(UiRequest::SavedSearch),
            Command::OpenProjectCollections => self.emit_ui_request(UiRequest::ProjectCollections),
            Command::CopyPathForwardSlash => self.emit_ui_request(UiRequest::CopyPaths(
                crate::clipboard::PathStyle::FullPathForwardSlash,
            )),
            Command::CopyPathBackslash => self.emit_ui_request(UiRequest::CopyPaths(
                crate::clipboard::PathStyle::FullPathBackslash,
            )),
            Command::CopyPath => {
                self.emit_ui_request(UiRequest::CopyPaths(crate::clipboard::PathStyle::FullPath))
            }
            Command::CopyFileDetails => self.copy_file_details(),
            Command::CopyNameWithoutExtension => {
                self.emit_ui_request(UiRequest::CopyPaths(
                    crate::clipboard::PathStyle::NameWithoutExtension,
                ));
            }
            Command::CopyName => {
                self.emit_ui_request(UiRequest::CopyPaths(crate::clipboard::PathStyle::NameOnly))
            }
            Command::CopyFolderPath | Command::CopyFolderUrl => self.copy_current_folder(cmd),
            Command::CopyParentPathWithSeparator => self.emit_ui_request(UiRequest::CopyPaths(
                crate::clipboard::PathStyle::ParentPathWithSeparator,
            )),
            Command::CopyParentFileUrl => self.emit_ui_request(UiRequest::CopyPaths(
                crate::clipboard::PathStyle::ParentFileUrl,
            )),
            Command::CopyParentPath => self.emit_ui_request(UiRequest::CopyPaths(
                crate::clipboard::PathStyle::ParentPath,
            )),
            Command::CopyFileUrl => {
                self.emit_ui_request(UiRequest::CopyPaths(crate::clipboard::PathStyle::FileUrl))
            }
            Command::CopyShellPath => self.emit_ui_request(UiRequest::CopyPaths(
                crate::clipboard::PathStyle::ShellEscaped,
            )),
            Command::CopyRelativePath => self.emit_ui_request(UiRequest::CopyPaths(
                crate::clipboard::PathStyle::RelativeToOther,
            )),
            Command::CycleDensity => {
                let panel = self.active_panel();
                panel.set_density(crate::density::cycle(panel.density()));
            }
            Command::BeginSelectMask => self.emit_ui_request(UiRequest::SelectMask),
            Command::BeginRunBar => self.emit_ui_request(UiRequest::RunCommand),
            Command::GatherIntoFolder => self.emit_ui_request(UiRequest::GatherIntoFolder),
            Command::BeginGoToPath => self.emit_ui_request(UiRequest::GoToPath),
            Command::OpenTabs => self.emit_ui_request(UiRequest::OpenTabs),
            Command::OpenClosedTabs => self.emit_ui_request(UiRequest::OpenClosedTabs),
            Command::BeginRecent => self.emit_ui_request(UiRequest::Recent),
            Command::BeginPalette => self.emit_ui_request(UiRequest::Palette),
            Command::Undo => self.emit_ui_request(UiRequest::Undo),
            Command::Redo => self.emit_ui_request(UiRequest::Redo),
            Command::ToggleInfo => self.toggle_info(),
            Command::SelectAll => self.active_panel().select_all(),
            Command::InvertSelection => self.active_panel().invert_selection(),
            Command::SelectSameNamed => self.select_same_named(),
            Command::SelectNewerOrUniqueBoth(target) => self.select_newer_or_unique_both(target),
            Command::SelectOnlyHere => self.select_by_relation(|r| &r.only_here),
            Command::SelectDiffering => self.select_by_relation(|r| &r.differing),
            Command::SelectIdentical => self.select_by_relation(|r| &r.identical),
            Command::SaveTabSelection => match self.active_panel().save_tab_selection() {
                Ok(()) => self.notice(
                    "Selection snapshot saved with this tab; Restore tab selection reapplies it"
                        .into(),
                ),
                Err(message) => self.emit_ui_request(UiRequest::Notice {
                    message,
                    error: true,
                }),
            },
            Command::RestoreTabSelection => {
                self.active_panel().restore_tab_selection();
            }
            Command::ForgetTabSelection => {
                self.active_panel().tab_selection = Default::default();
                self.notice("Forgot this tab's persistent selection snapshot".into());
            }
            Command::SaveSelection => {
                if self.pending_op.is_none() && !self.has_any_pending_ui_modal() {
                    self.active_panel().save_selection();
                }
            }
            Command::RestoreSelection => {
                if self.pending_op.is_none() && !self.has_any_pending_ui_modal() {
                    self.active_panel().restore_saved_selection();
                }
            }
            Command::ClearVisibleSelection => {
                let removed = self.active_panel().clear_visible_selection();
                self.notice(format!("Removed {removed} visible item(s) from selection"));
            }
            Command::ClearFolderSelection => self.active_panel().clear_selection(),
            Command::ClearSelection => self.active_panel().clear_selection_everywhere(),
            Command::ToggleQueuePanel => self.emit_ui_request(UiRequest::ToggleQueuePanel),
            Command::ToggleCompare => self.emit_ui_request(UiRequest::ToggleCompare),
            Command::KeyboardHelp => self.emit_ui_request(UiRequest::KeyboardHelp),
            Command::ShowListView => self
                .active_panel()
                .set_browser_mode(crate::panel::BrowserMode::List),
            Command::ResetListingColumns => {
                self.active_panel().reset_listing_columns();
                self.notice("Restored default file list columns".into());
            }
            Command::SaveListingColumns(slot) => {
                let source = self.active_panel_ref().view_config();
                if let Some(preset) = self.listing_column_presets.get_mut(slot) {
                    crate::panel::ListingColumnPreset::save(preset, source);
                    self.notice(format!("Saved file list columns to preset {}", slot + 1));
                }
            }
            Command::ApplyListingColumnsToPaneTabs(slot) => {
                self.apply_listing_column_preset_to_tabs(self.active, slot);
            }
            Command::ApplyListingColumns(slot) | Command::ApplyListingColumnsToBoth(slot) => {
                if let Some(preset) = self.listing_column_presets.get(slot) {
                    if let Some(view) = preset.as_ref().map(|preset| preset.view) {
                        self.active_panel().copy_listing_columns_from(view);
                        let scope = if matches!(cmd, Command::ApplyListingColumnsToBoth(_)) {
                            self.inactive_panel_mut().copy_listing_columns_from(view);
                            " to both panes"
                        } else {
                            ""
                        };
                        self.notice(format!(
                            "Applied file list columns preset {}{scope}",
                            slot + 1
                        ));
                    } else {
                        self.notice(format!("File list columns preset {} is empty", slot + 1));
                    }
                }
            }
            Command::CopyListingColumnsToOtherPane => {
                let source = self.active_panel_ref().view_config();
                self.inactive_panel_mut().copy_listing_columns_from(source);
                self.notice("Copied file list columns to the other pane".into());
            }
            Command::ToggleExactSizes => {
                let panel = self.active_panel();
                panel.toggle_exact_sizes();
                let exact = panel.view_config().exact_sizes();
                self.notice(
                    if exact {
                        "File list sizes: exact bytes"
                    } else {
                        "File list sizes: automatic units"
                    }
                    .into(),
                );
            }
            Command::ToggleAbsoluteDates => {
                let panel = self.active_panel();
                panel.toggle_absolute_dates();
                let absolute = panel.view_config().absolute_dates();
                self.notice(
                    if absolute {
                        "File list dates: absolute"
                    } else {
                        "File list dates: relative"
                    }
                    .into(),
                );
            }
            Command::ShowIconsView => self
                .active_panel()
                .set_browser_mode(crate::panel::BrowserMode::Icons),
            Command::ToggleTheme => self.emit_ui_request(UiRequest::ToggleTheme),
            Command::ToggleSizeBars => self.emit_ui_request(UiRequest::ToggleSizeBars),
            Command::ToggleFolderSidebar => self.emit_ui_request(UiRequest::ToggleFolderSidebar),
            Command::OpenReceipts => self.emit_ui_request(UiRequest::OperationHistory),
            Command::OpenRecoveryCenter => self.emit_ui_request(UiRequest::OpenRecoveryCenter),
            Command::ExcludeCursorFolder
            | Command::ExcludeCursorFile
            | Command::ExcludeSelectedNames => {
                let panel = self.active_panel();
                let mut facets = panel.facets();
                let mut files = facets.excluded_names.to_vec();
                let mut folders = facets.excluded_directories.to_vec();
                let selected = cmd == Command::ExcludeSelectedNames;
                let entries = panel
                    .cursor_entry()
                    .into_iter()
                    .filter(|entry| {
                        !selected && entry.is_dir == (cmd == Command::ExcludeCursorFolder)
                    })
                    .chain(
                        panel
                            .visible_selected()
                            .take(if selected { usize::MAX } else { 0 }),
                    );
                let mut failure = None;
                for entry in entries {
                    let name = &entry.name;
                    if (entry.is_dir && entry.is_symlink())
                        || name.contains(['*', '?', '/', ','])
                        || name.trim() != name
                    {
                        failure = Some("A selected name cannot be used as a literal mask");
                        break;
                    }
                    let masks = if entry.is_dir {
                        &mut folders
                    } else {
                        &mut files
                    };
                    if !masks.contains(name) {
                        if masks.len() >= 32 {
                            failure = Some("Each name mask list can hold up to 32 entries");
                            break;
                        }
                        masks.push(name.clone());
                    }
                }
                if let Some(message) = failure {
                    self.notice(message.into());
                } else if files.as_slice() != facets.excluded_names.as_ref()
                    || folders.as_slice() != facets.excluded_directories.as_ref()
                {
                    facets.excluded_names = files.into();
                    facets.excluded_directories = folders.into();
                    panel.set_facets(facets);
                }
            }
            Command::FilterBySelectedExtensions | Command::ExcludeSelectedExtensions => {
                let panel = self.active_panel();
                let extensions: std::collections::BTreeSet<_> = panel
                    .visible_selected()
                    .filter(|entry| !entry.is_dir)
                    .filter_map(|entry| {
                        if crate::query::valid_panel_extension(&entry.extension) {
                            Some(entry.extension.clone())
                        } else if entry.extension.is_empty() {
                            Some(crate::query::NO_EXTENSION.to_string())
                        } else {
                            None
                        }
                    })
                    .collect();
                if extensions.len() > 32 {
                    self.notice("Select files with at most 32 different extensions".into());
                } else if !extensions.is_empty() {
                    let mut facets = panel.facets();
                    if cmd == Command::ExcludeSelectedExtensions {
                        facets.excluded_extensions = extensions.into_iter().collect();
                    } else {
                        facets.extensions = extensions.into_iter().collect();
                    }
                    panel.set_facets(facets);
                }
            }
            #[cfg(unix)]
            Command::FilterByCursorOwner | Command::FilterByCursorGroup => {
                let panel = self.active_panel();
                let owner = cmd == Command::FilterByCursorOwner;
                let id = panel.cursor_entry().and_then(|entry| {
                    if owner {
                        entry.owner_uid
                    } else {
                        entry.owner_gid
                    }
                });
                if let Some(id) = id {
                    let mut facets = panel.facets();
                    if owner {
                        facets.owner_uid = Some((id, false));
                    } else {
                        facets.group_gid = Some((id, false));
                    }
                    panel.set_facets(facets);
                } else {
                    self.notice("The selected entry has no recorded ownership ID".into());
                }
            }
            #[cfg(unix)]
            Command::FilterByCursorPermissions => {
                let panel = self.active_panel();
                if let Some(mode) = panel.cursor_entry().and_then(FileEntry::lexical_unix_mode) {
                    let expression = format!("{mode:04o}+{:04o}-", 0o7777 ^ mode);
                    if let Ok(permissions) = crate::panel::PermissionFacet::parse(&expression) {
                        let mut facets = panel.facets();
                        facets.permissions = Some(std::sync::Arc::new(permissions));
                        panel.set_facets(facets);
                    }
                } else {
                    self.notice("The highlighted entry has no recorded Unix mode".into());
                }
            }
            Command::FilterByCursorExtension
            | Command::AddCursorExtensionToFilter
            | Command::ExcludeCursorExtension
            | Command::AddCursorExtensionToExclusions => {
                let panel = self.active_panel();
                if let Some(entry) = panel.cursor_entry()
                    && !entry.is_dir
                    && (entry.extension.is_empty()
                        || crate::query::valid_panel_extension(&entry.extension))
                {
                    let mut facets = panel.facets();
                    let extension = if entry.extension.is_empty() {
                        crate::query::NO_EXTENSION.to_string()
                    } else {
                        entry.extension.clone()
                    };
                    let list = if matches!(
                        cmd,
                        Command::ExcludeCursorExtension | Command::AddCursorExtensionToExclusions
                    ) {
                        &mut facets.excluded_extensions
                    } else {
                        &mut facets.extensions
                    };
                    if matches!(
                        cmd,
                        Command::AddCursorExtensionToFilter
                            | Command::AddCursorExtensionToExclusions
                    ) {
                        if list.contains(&extension) {
                            return;
                        }
                        if list.len() >= 32 {
                            self.notice("The list already contains 32 extensions".into());
                            return;
                        }
                        let mut extensions = list.to_vec();
                        extensions.push(extension);
                        *list = extensions.into();
                    } else {
                        *list = vec![extension].into();
                    }
                    panel.set_facets(facets);
                }
            }
            Command::FilterByCursorStem => {
                let panel = self.active_panel();
                if let Some(entry) = panel.cursor_entry()
                    && !entry.is_dir
                    && let Some(stem) = std::path::Path::new(&entry.name)
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                {
                    panel.set_search_query(format!(
                        r"regex:\A{}(?:\.[^.]*)?\z",
                        regex::escape(stem),
                    ));
                }
            }
            Command::TogglePaneFilterPause => self.active_panel().toggle_filter_pause(),
            Command::ClearPaneFilters => self.active_panel().clear_filters(),
            Command::CopyFilterToOtherPane => {
                let source = self.active_panel_ref();
                let facets = source.facets();
                if crate::panel::filter_is_active(source.search_query(), &facets) {
                    let query = source.search_query().to_string();
                    self.inactive_panel_mut().set_filter(query, facets);
                }
            }
            Command::ResetFolderView => {
                let outcome = self.active_panel().reset_view_settings();
                self.emit_ui_request(UiRequest::FolderViewOutcome(outcome));
            }
            Command::ToggleHidden => {
                let outcome = self.active_panel().toggle_hidden();
                self.emit_ui_request(UiRequest::FolderViewOutcome(outcome));
            }
            Command::ToggleFoldersByName => {
                let panel = self.active_panel();
                panel.toggle_folders_by_name();
                let on = panel.view_config().folders_by_name();
                self.notice(toggle_notice("Folders by name first", on));
            }
            Command::ToggleFoldersFirst => {
                let panel = self.active_panel();
                panel.toggle_folders_first();
                let on = panel.view_config().folders_first();
                self.notice(toggle_notice("Folders first", on));
            }
            Command::ToggleCaseSensitiveSort => {
                let panel = self.active_panel();
                panel.toggle_case_sensitive_name_sort();
                let on = panel.view_config().case_sensitive_name_sort();
                self.notice(toggle_notice("Case-sensitive name sort", on));
            }
            Command::ToggleNaturalSort => {
                let panel = self.active_panel();
                panel.toggle_natural_sort();
                let on = panel.view_config().natural_name_sort();
                self.notice(toggle_notice("Natural name sort", on));
            }
            Command::ShuffleListing => {
                self.active_panel().shuffle_listing();
                self.notice("Shuffled file list".into());
            }
            Command::SortByName
            | Command::SortByStem
            | Command::SortByNameLength
            | Command::SortBySize
            | Command::SortByPermissions
            | Command::SortByOwner
            | Command::SortByGroup
            | Command::SortByInode
            | Command::SortByHardLinks
            | Command::SortByAllocated
            | Command::SortByAccessed
            | Command::SortByChanged
            | Command::SortByCreated
            | Command::SortByModified
            | Command::SortByExtension
            | Command::SortByKind => self.sort_active_panel(cmd),
            Command::SelectJunk => self.select_junk_with_notice(),
            Command::ReverseSort => self.active_panel().reverse_sort(),
            Command::SelectCursorHardlinks => self.select_cursor_hardlinks_with_notice(),
            Command::SelectLargestAllocated => self.select_largest_allocated_with_notice(),
            Command::SelectLargest => self.select_largest_with_notice(),
            Command::SelectLikeCursor => self.select_like_cursor(),
            Command::SelectLikeSelectedExtensions => {
                let added = self.active_panel().select_more_with_selected_extensions();
                self.notice(format!(
                    "Added {added} visible file(s) with matching extensions"
                ));
            }

            Command::SelectLikeSelectedStems => {
                let added = self.active_panel().select_more_with_selected_stems();
                self.notice(format!("Added {added} visible file(s) with matching names"));
            }
            Command::SelectSameStem | Command::DeselectSameStem => {
                self.change_same_stem_selection(cmd)
            }
            Command::DeselectLikeCursor => {
                let removed = self.active_panel().deselect_same_extension_as_cursor();
                self.notice(format!(
                    "Deselected {removed} visible file(s) with the cursor's extension"
                ));
            }
            Command::InvertVisibleFiles | Command::InvertVisibleFolders => {
                self.invert_visible_kind(cmd)
            }
            Command::DeselectVisibleFiles | Command::DeselectVisibleFolders => {
                self.deselect_visible_kind(cmd)
            }
            Command::SelectVisibleFiles | Command::SelectVisibleFolders => {
                self.select_visible_kind(cmd)
            }
            Command::SelectVisibleSymlinks => self.select_visible_symlinks_with_notice(),
            Command::DeselectVisibleSymlinks => self.deselect_visible_symlinks_with_notice(),
            Command::InvertVisibleSymlinks => self.invert_visible_symlinks_with_notice(),
            Command::SelectEmptyFiles => self.select_empty_files_with_notice(),
            Command::CopyListingText => {
                self.request_listing_copy(crate::listing_export::ListingFormat::Text)
            }
            Command::CopyListingCsv => {
                self.request_listing_copy(crate::listing_export::ListingFormat::Csv)
            }
            Command::CopyListingJson => self.copy_listing_json(),
            Command::CopyListingMarkdown => {
                self.request_listing_copy(crate::listing_export::ListingFormat::Markdown)
            }
            Command::VerifyChecksum => self.verify_checksum(),
            Command::SortFavorites(order) => {
                let _ = self.sort_favorites(order);
            }
            Command::OpenFavorites => self.emit_ui_request(UiRequest::OpenFavorites),
            Command::ImportFavoritesGtk => self.emit_ui_request(UiRequest::ImportFavoritesGtk),
            Command::ExportFavoritesGtk | Command::ExportFavoritesXbel => {
                self.export_favorites(cmd)
            }
            Command::VerifyChecksumList => self.verify_checksum_list_at_cursor(),
            Command::ViewHex => self.view_hex_at_cursor(),
            Command::CreateSymlink => self.create_symlinks(),
            Command::CreateRelativeSymlink => {
                let report = fileops::create_relative_symlinks(self);
                self.link_notice(("relative symlink", "relative symlinks"), &report);
            }
            Command::CreateHardlink => self.create_hardlinks(),
            Command::ToggleNavLock => self.toggle_nav_lock(),
            Command::RepeatLast => {}
            Command::BrowseArchive => self.browse_archive_at_cursor(),
            Command::SetTrustTrusted => self.set_active_trust(crate::trust::TrustLabel::Trusted),
            Command::SetTrustRestricted => {
                self.set_active_trust(crate::trust::TrustLabel::Restricted)
            }
            Command::SetTrustUntrusted => {
                self.set_active_trust(crate::trust::TrustLabel::Untrusted)
            }
            Command::WorkspaceProfiles => self.emit_ui_request(UiRequest::WorkspaceProfiles),
            Command::SaveWorkspaceProfile => self.save_workspace_profile(),
            Command::ApplyWorkspaceProfile => self.apply_workspace_profile(),
        }
    }

    fn set_active_trust(&mut self, label: crate::trust::TrustLabel) {
        let root = self.active_panel_ref().current_path.clone();
        let saved = crate::trust::set_label(&root, label);
        let (message, error) = trust_change_notice(&root, label, saved);
        self.emit_ui_request(UiRequest::Notice { message, error });
    }

    /// Emit a non-error toast.
    fn notice(&mut self, message: String) {
        self.emit_ui_request(UiRequest::Notice {
            message,
            error: false,
        });
    }

    pub fn capture_named_profile(
        &self,
        name: String,
    ) -> Result<crate::workspace_profile::WorkspaceProfile, String> {
        let side = |side| -> Result<serde_json::Value, String> {
            let mut tabs = self.tab_snapshot(side);
            tabs.closed.clear();
            for tab in &mut tabs.entries {
                tab.selection_snapshot = Default::default();
            }
            let mut value = serde_json::to_value(tabs).map_err(|e| e.to_string())?;
            value.as_object_mut().expect("tab object").remove("closed");
            Ok(value)
        };
        let layout = serde_json::json!({"version":1,"left":side(ActivePanel::Left)?,"right":side(ActivePanel::Right)?,"active":if self.active==ActivePanel::Left{0}else{1}});
        crate::workspace_profile::capture(crate::workspace_profile::CaptureParams {
            name,
            left_root: &self.left.current_path,
            right_root: &self.right.current_path,
            left_filter: self.left.search_query().into(),
            right_filter: self.right.search_query().into(),
            durability: self.durability_profile,
            name_policy: self.name_policy,
            symlink_policy: self.symlink_policy,
            trusted_command_templates: Vec::new(),
        })
        .with_layout(layout)
    }
    pub fn apply_named_profile(
        &mut self,
        profile: &crate::workspace_profile::WorkspaceProfile,
    ) -> bool {
        if self.pending_op.is_some() || self.deletes.is_active() || self.has_any_pending_ui_modal()
        {
            return false;
        }
        let result = profile.layout().and_then(|layout| {
            if let Some(layout) = layout {
                self.apply_profile_tab_layout(&layout)?;
                self.left.set_search_query(profile.left_filter.clone());
                self.right.set_search_query(profile.right_filter.clone());
                self.durability_profile = profile.durability;
                self.name_policy = profile.name_policy;
                self.symlink_policy = profile.symlink_policy;
                self.notice(format!("Applied workspace profile {}", profile.name));
            } else {
                self.apply_profile(profile);
            }
            Ok(())
        });
        if let Err(message) = result {
            self.emit_ui_request(UiRequest::Notice {
                message,
                error: true,
            });
            return false;
        }
        true
    }

    fn save_workspace_profile(&mut self) {
        let (message, error) = match self.capture_named_profile("default".into()) {
            Ok(profile) => crate::workspace_profile::save_profile(profile),
            Err(error) => (
                format!("Could not capture workspace profile: {error}"),
                true,
            ),
        };
        self.emit_ui_request(UiRequest::Notice { message, error });
    }

    fn apply_workspace_profile(&mut self) {
        let book = crate::workspace_profile::load();
        let Some(profile) = book.get("default").cloned() else {
            self.emit_ui_request(UiRequest::Notice {
                message: "No saved workspace profile named \"default\"".to_string(),
                error: true,
            });
            return;
        };
        self.apply_named_profile(&profile);
    }

    fn apply_profile(&mut self, profile: &crate::workspace_profile::WorkspaceProfile) {
        // A side whose saved folder is gone keeps its folder and filter: the
        // filter was written for that folder's contents.
        let mut missing = Vec::new();
        if profile.left_root.is_dir() {
            self.left.navigate_to(profile.left_root.clone());
            self.left.set_search_query(profile.left_filter.clone());
        } else {
            missing.push(&profile.left_root);
        }
        if profile.right_root.is_dir() {
            self.right.navigate_to(profile.right_root.clone());
            self.right.set_search_query(profile.right_filter.clone());
        } else {
            missing.push(&profile.right_root);
        }
        self.durability_profile = profile.durability;
        self.name_policy = profile.name_policy;
        self.symlink_policy = profile.symlink_policy;
        self.emit_ui_request(UiRequest::Notice {
            message: profile_applied_message(&profile.name, &missing),
            error: !missing.is_empty(),
        });
    }

    fn mirror_nav_locked_enter(&mut self, child_name: &str) {
        if !self.nav_lock {
            return;
        }
        let candidate = self.inactive_panel().current_path.join(child_name);
        if candidate.is_dir() {
            self.inactive_panel_mut().navigate_to(candidate);
        } else {
            // The panes now show different folders: say so rather than
            // silently letting the lock stop tracking.
            self.notice(format!(
                "Navigation lock: no folder \u{201c}{child_name}\u{201d} in the other pane"
            ));
        }
    }

    fn mirror_nav_locked_up(&mut self) {
        if !self.nav_lock {
            return;
        }
        self.inactive_panel_mut().go_up();
    }

    fn verify_checksum(&mut self) {
        let Ok(entries) = self.active_panel_ref().picked_entries() else {
            return;
        };
        let paths = entries
            .into_iter()
            .map(|entry| entry.path)
            .collect::<Vec<_>>();
        self.emit_ui_request(UiRequest::VerifyChecksum(paths));
    }

    fn create_symlinks(&mut self) {
        let report = fileops::create_symlinks(self);
        self.link_notice(("symlink", "symlinks"), &report);
    }

    fn create_hardlinks(&mut self) {
        let report = fileops::create_hardlinks(self);
        self.link_notice(("hard link", "hard links"), &report);
    }

    /// Toast a link command's report: an error only when nothing was made.
    fn link_notice(&mut self, noun: (&str, &str), report: &fileops::LinkReport) {
        let mut message = link_report_message(noun, report.created, &report.errors);
        if report.skipped > 0 {
            message.push_str(&format!(
                " · {} skipped (name already exists)",
                report.skipped
            ));
        }
        self.emit_ui_request(UiRequest::Notice {
            message,
            error: !report.errors.is_empty() && report.created == 0,
        });
    }

    /// Build the active panel's filtered listing in `fmt` and stage it for the
    /// UI to copy to the clipboard (with a row-count toast label).
    fn request_listing_copy(&mut self, fmt: crate::listing_export::ListingFormat) {
        let (text, count) = {
            let entries = self.active_panel_ref().listing_entries();
            (crate::listing_export::format(&entries, fmt), entries.len())
        };
        let label = format!(
            "listing ({} as {})",
            count_noun(count, "row", "rows"),
            fmt.label()
        );
        self.emit_ui_request(UiRequest::CopyText { text, label });
    }

    // ── File operations ─────────────────────────────────────────────────

    pub fn request_copy(&mut self) {
        self.request_transfer(TransferKind::Copy);
    }

    pub fn request_move(&mut self) {
        self.request_transfer(TransferKind::Move);
    }

    fn request_duplicate_selection(&mut self) {
        if self.has_any_pending_ui_modal()
            || !crate::command::availability(
                Command::DuplicateSelection,
                &self.action_bar_command_context(),
            )
            .enabled
        {
            return;
        }
        let pane = self.active_panel_ref();
        let Ok(entries) = pane.selected_or_cursor() else {
            return;
        };
        if !entries.is_empty() {
            self.stage_duplicate(entries, pane.current_path.clone());
        }
    }

    pub fn request_context_duplicate(
        &mut self,
        panel: ActivePanel,
        target: &crate::ports::ContextMenuTarget,
    ) {
        if !self.can_request_transfer() {
            self.notice(
                "Duplicate is unavailable while another operation needs attention".to_string(),
            );
            return;
        }
        self.active = panel;
        let Some(entry) = self
            .active_panel_ref()
            .entries()
            .iter()
            .find(|entry| entry.path == target.path)
            .cloned()
        else {
            self.notice("The item is no longer in this folder".to_string());
            return;
        };
        let matches_invocation = matches!(
            &entry.identity,
            crate::panel::ListingIdentity::Captured(identity)
                if identity.same_shallow_binding(&target.expected)
        );
        if !matches_invocation {
            self.notice(
                "The item changed after the context menu opened; refresh and try again".to_string(),
            );
            return;
        }
        let Some(parent) = entry.path.parent().map(Path::to_path_buf) else {
            self.notice("This item cannot be duplicated in place".to_string());
            return;
        };
        self.stage_duplicate(vec![entry], parent);
    }

    fn stage_duplicate(&mut self, entries: Vec<FileEntry>, destination: PathBuf) {
        let wake = self.active_panel_ref().notify_callback();
        self.stage_transfer_with_policy(
            TransferKind::Copy,
            entries,
            destination,
            TransferPolicies {
                collision: OverwritePolicy::KeepBoth,
                symlink_override: None,
            },
            true,
            move || {
                if let Some(wake) = &wake {
                    wake();
                }
            },
        );
    }

    /// Copy/Move may queue behind an active transfer, but must never replace an
    /// operation that is already waiting for confirmation.
    pub const fn can_request_transfer(&self) -> bool {
        self.pending_op.is_none() && !self.mutation_commits_blocked()
    }

    /// Delete is not queue-backed, so it is available only while no operation
    /// is pending and no queued, paused, or running transfer exists.
    pub fn can_request_delete(&self) -> bool {
        self.pending_op.is_none()
            && !self.has_unfinished_transfer_work()
            && !self.mutation_commits_blocked()
    }

    /// One fail-closed gate for every filesystem mutation entry point.
    /// Callers that present a reason should use [`Self::mutation_block_reason`]
    /// so recovery review and ordinary background activity remain distinct.
    pub const fn mutations_blocked(&self) -> bool {
        self.safe_state.is_some()
            || self.deletes.is_active()
            || self.undo.has_pending_replay()
            || self.recovery_preparing.is_some()
    }

    pub const fn delete_active(&self) -> bool {
        self.deletes.is_active()
    }

    pub fn delete_activity(&self) -> Option<DeleteActivity> {
        self.deletes
            .activity()
            .map(|(completed, total, cancel_requested)| DeleteActivity {
                completed,
                total,
                cancel_requested,
            })
    }

    pub fn cancel_delete(&self) -> bool {
        self.deletes.cancel()
    }

    const fn mutation_commits_blocked(&self) -> bool {
        self.mutations_blocked()
    }

    pub fn mutation_block_reason(&self, action: &str) -> Option<String> {
        if self.safe_state.is_some() {
            Some(format!("Finish the integrity review before {action}"))
        } else if self.deletes.is_active() {
            Some(format!(
                "Wait for the current Trash operation before {action}"
            ))
        } else if self.undo.has_pending_replay() {
            Some(format!(
                "Wait for the current history replay before {action}"
            ))
        } else if self.recovery_preparing.is_some() {
            Some(format!("Wait for recovery preparation before {action}"))
        } else {
            None
        }
    }

    fn ensure_matching_recovery_review(
        &self,
        operation_id: &crate::operation::OperationId,
    ) -> Result<(), String> {
        if let Some(state) = &self.safe_state
            && &state.operation_id != operation_id
        {
            // A stop latched outside any operation (a history invariant)
            // carries a fresh id no operation matches: name the stop itself,
            // not an operation number the user has never seen.
            return Err(format!(
                "Another operation is paused for integrity review ({}). Acknowledge it first, then retry.",
                state.reason
            ));
        }
        Ok(())
    }

    pub fn recovery_seed_roots(&self) -> Vec<PathBuf> {
        vec![
            self.left.current_path.clone(),
            self.right.current_path.clone(),
        ]
    }

    #[cfg(test)]
    pub fn resume_recovery(
        &mut self,
        operation_id: &crate::operation::OperationId,
        notify: impl Fn() + Send + 'static,
    ) -> Result<usize, String> {
        self.begin_resume_recovery(operation_id)?;
        let spec = crate::operation_journal::build_resume_spec(operation_id);
        self.finish_resume_recovery(operation_id, spec, notify)
    }

    pub fn begin_resume_recovery(
        &mut self,
        operation_id: &crate::operation::OperationId,
    ) -> Result<(), String> {
        self.begin_recovery_work(operation_id, "resuming recovery")
    }

    pub fn finish_resume_recovery(
        &mut self,
        operation_id: &crate::operation::OperationId,
        spec: Result<crate::transfer::TransferSpec, String>,
        notify: impl Fn() + Send + 'static,
    ) -> Result<usize, String> {
        if self.recovery_preparing.as_ref() != Some(operation_id) {
            return Err(
                "Recovery preparation result no longer matches the active operation".to_string(),
            );
        }
        self.recovery_preparing = None;
        let spec = spec?;
        self.ensure_matching_recovery_review(operation_id)?;
        let replay = self
            .undo
            .interrupted_reservation_for(operation_id)
            .map_err(|error| error.to_string())?;
        let count = spec.entries.len();
        self.acknowledge_safe_state();
        if let Some(reservation) = replay {
            self.enqueue_bound_replay(spec, transfer_queue::HistoryIntent::recovery(reservation))?;
        } else {
            self.enqueue_only(spec, None);
        }
        self.pump_queue(notify);
        Ok(count)
    }

    pub fn cancel_recovery_work(&mut self, operation_id: &crate::operation::OperationId) {
        if self.recovery_preparing.as_ref() == Some(operation_id) {
            self.recovery_preparing = None;
        }
    }

    #[cfg(test)]
    pub fn rollback_recovery(
        &mut self,
        operation_id: &crate::operation::OperationId,
    ) -> Result<crate::operation_journal::RepairPlan, String> {
        self.begin_rollback_recovery(operation_id)?;
        let plan = crate::operation_journal::rollback(operation_id);
        self.finish_rollback_recovery(operation_id, plan)
    }

    pub fn begin_rollback_recovery(
        &mut self,
        operation_id: &crate::operation::OperationId,
    ) -> Result<(), String> {
        self.begin_recovery_work(operation_id, "rolling back recovery")
    }

    fn begin_recovery_work(
        &mut self,
        operation_id: &crate::operation::OperationId,
        action: &str,
    ) -> Result<(), String> {
        self.ensure_matching_recovery_review(operation_id)?;
        if self.recovery_preparing.is_some() {
            return Err("Another recovery operation is already being prepared".to_string());
        }
        if self.deletes.is_active() {
            return Err(format!(
                "Wait for the current Trash operation before {action}"
            ));
        }
        if self.has_unfinished_transfer_work() {
            return Err(format!("Wait for the transfer queue before {action}"));
        }
        self.recovery_preparing = Some(operation_id.clone());
        Ok(())
    }

    pub fn finish_rollback_recovery(
        &mut self,
        operation_id: &crate::operation::OperationId,
        plan: Result<crate::operation_journal::RepairPlan, String>,
    ) -> Result<crate::operation_journal::RepairPlan, String> {
        if self.recovery_preparing.as_ref() != Some(operation_id) {
            return Err(
                "Recovery rollback result no longer matches the active operation".to_string(),
            );
        }
        self.recovery_preparing = None;
        let plan = plan?;
        self.ensure_matching_recovery_review(operation_id)?;
        let replay = self
            .undo
            .interrupted_reservation_for(operation_id)
            .map_err(|error| error.to_string())?;
        if plan.remaining.is_empty() {
            if let Some(reservation) = replay {
                self.undo
                    .abort_interrupted(reservation, operation_id)
                    .map_err(|error| self.history_invariant_error(error))?;
            }
            self.acknowledge_safe_state();
        } else if replay.is_some() {
            self.latch_interrupted_replay(operation_id.clone());
        }
        self.left.refresh();
        self.right.refresh();
        Ok(plan)
    }

    pub fn clean_recovery_orphan(
        &mut self,
        orphan: &crate::operation_journal::OrphanStaging,
    ) -> Result<(), String> {
        if let Some(reason) = self.mutation_block_reason("cleaning staging") {
            return Err(reason);
        }
        if self.has_unfinished_transfer_work() {
            return Err("Wait for the transfer queue before cleaning staging".to_string());
        }
        crate::operation_journal::clean_orphan(orphan)?;
        self.left.refresh();
        self.right.refresh();
        Ok(())
    }

    pub(crate) fn staged_file_entries(&self) -> Option<(TransferKind, &[FileEntry])> {
        self.staged_files
            .as_ref()
            .map(|staged| (staged.kind, staged.entries.as_slice()))
    }

    fn stage_picked_files(&mut self, kind: TransferKind) {
        if self.pending_op.is_some()
            || (kind == TransferKind::Move && self.known_active_volume_read_only())
        {
            return;
        }
        match self.active_panel_ref().picked_entries() {
            Ok(entries) if !entries.is_empty() => {
                let action = match kind {
                    TransferKind::Copy => "copy",
                    TransferKind::Move => "move",
                };
                self.notice(format!("Staged {} item(s) for {action}", entries.len()));
                let by_path = entries
                    .iter()
                    .enumerate()
                    .map(|(index, entry)| (entry.path.clone(), index))
                    .collect();
                self.staged_files = Some(StagedFiles {
                    kind,
                    entries,
                    by_path,
                });
            }
            Ok(_) => {}
            Err(_) => self.notice("The highlighted item is no longer available".to_string()),
        }
    }

    fn paste_staged_files(&mut self, policies: TransferPolicies) {
        if !self.can_request_transfer() || self.known_active_volume_read_only() {
            return;
        }
        let Some((kind, entries)) = self.staged_file_entries() else {
            return;
        };
        if policies.symlink_override.is_some() && kind != TransferKind::Copy {
            return;
        }
        let target = self.active_panel_ref().current_path.clone();
        self.request_transfer_entries(kind, entries.to_vec(), target, true, policies);
        if let Some(PendingOp::Transfer(transfer)) = &mut self.pending_op {
            transfer.consumes_staged_move = kind == TransferKind::Move;
        }
    }

    fn link_staged_files(&mut self, kind: LinkKind) {
        if !self.can_request_transfer()
            || self.has_unfinished_transfer_work()
            || self.known_active_volume_read_only()
            || (!cfg!(unix) && kind != LinkKind::Hard)
        {
            return;
        }
        let Some((_, entries)) = self.staged_file_entries() else {
            return;
        };
        let target = self.active_panel_ref().current_path.clone();
        if !target.is_dir() {
            self.notice("The destination folder is unavailable".into());
            return;
        }
        if let Err(reason) = validate_link_sources(entries, &target, kind) {
            self.notice(reason);
            return;
        }

        let report = fileops::create_links_at(self, entries.to_vec(), &target, kind, false);
        let noun = match kind {
            LinkKind::Symbolic => ("symlink", "symlinks"),
            LinkKind::Relative => ("relative symlink", "relative symlinks"),
            LinkKind::Hard => ("hard link", "hard links"),
        };
        self.link_notice(noun, &report);
    }

    fn request_transfer(&mut self, kind: TransferKind) {
        let target = self.inactive_panel().current_path.clone();
        self.request_transfer_to(kind, target, false);
    }

    pub(crate) fn request_transfer_to_folder(&mut self, kind: TransferKind, target: PathBuf) {
        self.request_transfer_to(kind, target, true);
    }

    fn request_transfer_to(
        &mut self,
        kind: TransferKind,
        target: PathBuf,
        explicit_destination: bool,
    ) {
        if !self.can_request_transfer() {
            return;
        }
        let Ok(entries) = self.active_panel_ref().picked_entries() else {
            return;
        };
        self.request_transfer_entries(
            kind,
            entries,
            target,
            explicit_destination,
            TransferPolicies {
                collision: OverwritePolicy::from(self.name_policy.collision),
                symlink_override: None,
            },
        );
    }

    fn request_transfer_entries(
        &mut self,
        kind: TransferKind,
        entries: Vec<FileEntry>,
        target: PathBuf,
        explicit_destination: bool,
        policies: TransferPolicies,
    ) {
        if explicit_destination && !target.is_dir() {
            self.notice("The destination folder is unavailable".to_string());
            return;
        }
        if entries.is_empty() {
            return;
        }
        if (kind == TransferKind::Move || policies.collision == OverwritePolicy::OverwriteAll)
            && moves_within_folder(&entries, &target)
        {
            // These operations would land on the source itself. An ordinary
            // copy can still create duplicates with Keep Both.
            self.notice(
                if explicit_destination {
                    "The picked items are already in this folder"
                } else {
                    "Both panes show this folder: open the destination in the other pane first"
                }
                .to_string(),
            );
            return;
        }
        let wake = self.active_panel_ref().notify_callback();
        self.stage_transfer_with_policy(kind, entries, target, policies, false, move || {
            if let Some(wake) = &wake {
                wake();
            }
        });
    }

    /// Stage a transfer for confirmation: find conflicts, start the space
    /// probe and run the filesystem preflight under the current policies.
    /// With `auto_start`, a transfer with no conflict to ask about starts as
    /// soon as its space probe settles.
    pub(crate) fn stage_transfer(
        &mut self,
        kind: TransferKind,
        entries: Vec<FileEntry>,
        target: PathBuf,
        auto_start: bool,
        notify: impl Fn() + Send + 'static,
    ) {
        self.stage_transfer_with_policy(
            kind,
            entries,
            target,
            TransferPolicies {
                collision: OverwritePolicy::from(self.name_policy.collision),
                symlink_override: None,
            },
            auto_start,
            notify,
        );
    }

    fn stage_transfer_with_policy(
        &mut self,
        kind: TransferKind,
        entries: Vec<FileEntry>,
        target: PathBuf,
        policies: TransferPolicies,
        auto_start: bool,
        notify: impl Fn() + Send + 'static,
    ) {
        let policy = policies.collision;
        let symlink_policy = policies.symlink_override.unwrap_or(self.symlink_policy);
        let conflicts = scan::find_conflicts(&entries, &target);
        let flat = scan::pending_flat_list();
        let asks = !conflicts.is_empty() && policy == OverwritePolicy::Ask;
        let generation = self.start_space_probe(
            entries.clone(),
            target.clone(),
            flat.clone(),
            symlink_policy,
            notify,
        );
        let filesystem = filesystem_preflight(&entries, &target, self.name_policy);
        self.pending_op = Some(PendingOp::Transfer(PendingTransfer {
            kind,
            entries,
            expectations: Vec::new(),
            target,
            conflicts,
            policy,
            method: CopyMethod::Native,
            durability: self.durability_profile,
            version_retention: self.version_retention,
            name_policy: self.name_policy,
            symlink_policy,
            filesystem,
            flat,
            space: TransferSpaceState::Pending { generation },
            start_when_ready: auto_start && !asks,
            choose_kind: false,
            consumes_staged_move: false,
            remember_symlink_policy: policies.symlink_override.is_none(),
        }));
    }

    /// A queued transfer under the workspace's current durability, retention,
    /// naming and symlink policies.
    fn queued_spec(
        &self,
        kind: TransferKind,
        entries: Vec<FileEntry>,
        target: PathBuf,
    ) -> TransferSpec {
        TransferSpec {
            durability: self.durability_profile,
            version_retention: self.version_retention,
            name_policy: self.name_policy,
            symlink_policy: self.symlink_policy,
            ..TransferSpec::new(kind, entries, target)
        }
    }

    pub(crate) fn free_space_port(&self) -> std::sync::Arc<dyn crate::ports::FreeSpacePort> {
        std::sync::Arc::clone(&self.free_space_port)
    }

    fn start_space_probe(
        &mut self,
        entries: Vec<FileEntry>,
        target: PathBuf,
        flat: FlatList,
        symlink_policy: crate::filesystem_policy::SymlinkPolicy,
        notify: impl Fn() + Send + 'static,
    ) -> u64 {
        let port = std::sync::Arc::clone(&self.free_space_port);
        self.space_probes
            .start(entries, target, flat, symlink_policy, port, notify)
    }

    #[cfg(test)]
    fn set_space_probe_before_scan(&mut self, hook: std::sync::Arc<dyn Fn() + Send + Sync>) {
        self.space_probes.set_before_scan(hook);
    }

    /// Publish one complete preflight snapshot. Reports only bind to the exact
    /// pending target and generation that launched them.
    pub fn poll_space_probe(&mut self, notify: impl Fn() + Send + 'static) {
        let Some(report) = self.space_probes.poll() else {
            return;
        };
        self.apply_space_probe(report, notify);
    }

    fn apply_space_probe(
        &mut self,
        report: space_probe::SpaceProbeReport,
        notify: impl Fn() + Send + 'static,
    ) {
        let mut start_when_ready = false;
        if let Some(PendingOp::Transfer(transfer)) = &mut self.pending_op {
            let matches_binding = matches!(
                transfer.space,
                TransferSpaceState::Pending { generation }
                    if generation == report.generation && transfer.target == report.target
            );
            if matches_binding {
                let (space, expectations) = match (report.need_bytes, report.expectations) {
                    (Ok(need_bytes), Ok(expectations)) => (
                        TransferSpaceState::Ready {
                            generation: report.generation,
                            need_bytes,
                            free: report.free,
                            relation: report.relation,
                        },
                        Some(expectations),
                    ),
                    (Err(failure), _) | (_, Err(failure)) => (
                        TransferSpaceState::Failed {
                            generation: report.generation,
                            failure,
                            free: report.free,
                            relation: report.relation,
                        },
                        None,
                    ),
                };
                transfer.expectations = expectations.unwrap_or_default();
                transfer.space = space;
                start_when_ready = should_auto_start_after_preflight(transfer);
            }
        }
        if start_when_ready {
            self.start_transfer(notify);
        }
    }

    #[cfg(test)]
    fn finish_space_probe(&mut self) {
        if let Some(report) = self.space_probes.finish() {
            self.apply_space_probe(report, || {});
        }
    }

    pub fn dismiss_pending_op(&mut self) {
        if matches!(self.pending_op, Some(PendingOp::Transfer(_))) {
            self.space_probes.cancel();
        }
        self.pending_op = None;
    }

    /// Rich conflict list for the pending Copy/Move: source entries whose name
    /// already exists in the destination folder, with both sides' size/mtime.
    /// Read fresh on every call; the confirm dialog caches the result and
    /// re-reads it on a short timer so destination changes still show.
    pub fn pending_conflicts(&self) -> Vec<crate::conflict::Conflict> {
        let Some(PendingOp::Transfer(tr)) = &self.pending_op else {
            return Vec::new();
        };
        Self::read_pending_conflicts(tr)
    }

    fn read_pending_conflicts(tr: &PendingTransfer) -> Vec<crate::conflict::Conflict> {
        // Read the known conflicting names from disk rather than a panel
        // listing: a destination panel hiding dotfiles would miss them, so a
        // relation policy (keep newer/larger) could not exclude them and the
        // copy would overwrite them unconditionally. It is also the only
        // source for a drop into a subfolder neither panel displays.
        let dest = tr
            .conflicts
            .iter()
            .filter_map(|name| {
                let path = tr.target.join(name);
                let meta = std::fs::symlink_metadata(&path).ok()?;
                FileEntry::from_meta(path, &meta)
            })
            .collect::<Vec<_>>();
        // `detect` folds case, but only names the on-disk check found taken
        // really clash: on a case-sensitive volume `a.txt` beside an
        // existing `A.txt` is a fresh name, and SkipAll must not drop it.
        let mut conflicts = crate::conflict::detect(&tr.entries, &dest);
        let taken: std::collections::HashSet<&str> =
            tr.conflicts.iter().map(String::as_str).collect();
        conflicts.retain(|conflict| taken.contains(conflict.name.as_str()));
        conflicts
    }

    /// Apply a relation policy to the pending Copy: filter its entries to the
    /// resolution's keep-set and set the matching overwrite policy. Returns
    /// `true` if anything remains to transfer.
    pub fn resolve_pending_conflicts(&mut self, policy: crate::conflict::RelationPolicy) -> bool {
        // Decide on the destination as it is now, not as first displayed.
        let conflicts = match &self.pending_op {
            Some(PendingOp::Transfer(tr)) => Self::read_pending_conflicts(tr),
            _ => Vec::new(),
        };
        let name_policy = self.name_policy;
        let resolved = {
            let Some(PendingOp::Transfer(tr)) = &mut self.pending_op else {
                return false;
            };
            let res = crate::conflict::resolve(&tr.entries, &conflicts, policy);
            let keep: std::collections::HashSet<PathBuf> = res.keep.into_iter().collect();
            tr.entries.retain(|entry| keep.contains(&entry.path));
            // The normalization/portability audit describes the entries that
            // will actually transfer.
            tr.filesystem = filesystem_preflight(&tr.entries, &tr.target, name_policy);
            tr.expectations.clear();
            tr.policy = match res.decision {
                crate::conflict::Decision::Overwrite => OverwritePolicy::OverwriteAll,
                crate::conflict::Decision::KeepBoth => OverwritePolicy::KeepBoth,
                crate::conflict::Decision::Skip => OverwritePolicy::SkipAll,
            };
            // Choosing a conflict policy is the user's confirmation. The
            // generation-bound preflight may finish later; it auto-starts only
            // for a proven space verdict.
            tr.start_when_ready = true;
            tr.conflicts = scan::find_conflicts(&tr.entries, &tr.target);
            tr.flat = scan::pending_flat_list();
            if tr.entries.is_empty() {
                None
            } else {
                Some((
                    tr.entries.clone(),
                    tr.target.clone(),
                    tr.flat.clone(),
                    tr.symlink_policy,
                ))
            }
        };
        let Some((entries, target, flat, symlink_policy)) = resolved else {
            self.space_probes.cancel();
            self.pending_op = None;
            return false;
        };
        let wake = self.active_panel_ref().notify_callback();
        let generation = self.start_space_probe(entries, target, flat, symlink_policy, move || {
            if let Some(wake) = &wake {
                wake();
            }
        });
        if let Some(PendingOp::Transfer(tr)) = &mut self.pending_op {
            tr.space = TransferSpaceState::Pending { generation };
        }
        true
    }

    pub(crate) fn create_reviewed_drop_links(
        &mut self,
        kind: LinkKind,
        skip_existing: bool,
    ) -> Result<(), String> {
        let Some(PendingOp::Transfer(transfer)) = &self.pending_op else {
            return Err("No dropped items are awaiting confirmation".into());
        };
        if (!cfg!(unix) && kind != LinkKind::Hard)
            || !transfer.choose_kind
            || transfer.start_when_ready
        {
            return Err("Links are unavailable for this drop".into());
        }
        if let Some(reason) = self.mutation_block_reason("creating links") {
            return Err(reason);
        }
        if self.has_unfinished_transfer_work() || !transfer.target.is_dir() {
            return Err("The destination is unavailable or another transfer is running".into());
        }
        validate_link_sources(&transfer.entries, &transfer.target, kind)?;
        let entries = transfer.entries.clone();
        let target = transfer.target.clone();
        self.dismiss_pending_op();
        let report = fileops::create_links_at(self, entries, &target, kind, skip_existing);
        let noun = if kind == LinkKind::Hard {
            ("hard link", "hard links")
        } else {
            ("symlink", "symlinks")
        };
        self.link_notice(noun, &report);
        Ok(())
    }

    pub(crate) fn set_reviewed_drop_kind(
        &mut self,
        kind: TransferKind,
    ) -> Result<bool, &'static str> {
        let Some(PendingOp::Transfer(transfer)) = &mut self.pending_op else {
            return Ok(false);
        };
        if !transfer.choose_kind || transfer.start_when_ready || transfer.kind == kind {
            return Ok(false);
        }
        if kind == TransferKind::Move && moves_within_folder(&transfer.entries, &transfer.target) {
            return Err("The dropped items are already in this folder");
        }
        transfer.kind = kind;
        transfer.method = CopyMethod::Native;
        Ok(true)
    }

    pub(crate) fn set_pending_transfer_destination(
        &mut self,
        target: PathBuf,
        notify: impl Fn() + Send + 'static,
    ) -> Result<bool, &'static str> {
        let Some(PendingOp::Transfer(transfer)) = &mut self.pending_op else {
            return Ok(false);
        };
        if transfer.start_when_ready || transfer.target == target {
            return Ok(false);
        }
        if !target.is_absolute() || !target.is_dir() {
            return Err("Choose an existing absolute folder");
        }
        if transfer.kind == TransferKind::Move && moves_within_folder(&transfer.entries, &target) {
            return Err("The picked items are already in this folder");
        }
        transfer.conflicts = scan::find_conflicts(&transfer.entries, &target);
        transfer.filesystem =
            filesystem_preflight(&transfer.entries, &target, transfer.name_policy);
        transfer.target = target.clone();
        transfer.policy = OverwritePolicy::Ask;
        transfer.expectations.clear();
        transfer.flat = scan::pending_flat_list();
        let entries = transfer.entries.clone();
        let flat = transfer.flat.clone();
        let symlink_policy = transfer.symlink_policy;
        let generation = self.start_space_probe(entries, target, flat, symlink_policy, notify);
        if let Some(PendingOp::Transfer(transfer)) = &mut self.pending_op {
            transfer.space = TransferSpaceState::Pending { generation };
        }
        Ok(true)
    }

    pub fn set_pending_symlink_policy(
        &mut self,
        policy: crate::filesystem_policy::SymlinkPolicy,
        notify: impl Fn() + Send + 'static,
    ) -> bool {
        let (entries, target, flat) = {
            let Some(PendingOp::Transfer(transfer)) = &mut self.pending_op else {
                return false;
            };
            if transfer.symlink_policy == policy {
                return false;
            }
            transfer.symlink_policy = policy;
            transfer.expectations.clear();
            transfer.flat = scan::pending_flat_list();
            (
                transfer.entries.clone(),
                transfer.target.clone(),
                transfer.flat.clone(),
            )
        };
        let generation = self.start_space_probe(entries, target, flat, policy, notify);
        if let Some(PendingOp::Transfer(transfer)) = &mut self.pending_op {
            transfer.space = TransferSpaceState::Pending { generation };
        }
        true
    }

    pub fn request_delete(&mut self) {
        if !self.can_request_delete() {
            return;
        }
        let Ok(entries) = self.active_panel_ref().picked_entries() else {
            return;
        };
        self.request_delete_entries(entries);
    }

    pub fn request_context_delete(&mut self, panel: ActivePanel, path: &Path) {
        if !self.can_request_delete() {
            return;
        }
        self.active = panel;
        let source = self.active_panel_ref();
        let entries = if source.is_selected(path) {
            // The same picks as the Delete key, including rows selected in
            // other folders. A selected row means the selection is non-empty,
            // so this never falls back to a (possibly stale) cursor.
            source.picked_entries().unwrap_or_default()
        } else {
            source
                .entries()
                .iter()
                .find(|entry| entry.path == path)
                .cloned()
                .into_iter()
                .collect()
        };
        self.request_delete_entries(entries);
    }

    fn request_delete_entries(&mut self, entries: Vec<FileEntry>) {
        if entries.is_empty() {
            return;
        }
        let targets = entries.iter().map(trash_batch_item).collect();
        let flat = scan::spawn_scan(entries.clone());
        self.pending_op = Some(PendingOp::Delete {
            entries,
            targets,
            flat,
        });
    }

    /// Start background copy/move with progress tracking.
    /// `notify` is invoked when visible progress changes (UI passes a
    /// repaint request).
    pub fn start_transfer(&mut self, notify: impl Fn() + Send + 'static) {
        if self.mutation_commits_blocked() {
            return;
        }
        let ready = matches!(
            &self.pending_op,
            Some(PendingOp::Transfer(transfer))
                if transfer.space_ready()
                    && transfer.expectations.len() == transfer.entries.len()
                    && !transfer.overflows()
        );
        if !ready {
            return;
        }
        let Some(PendingOp::Transfer(t)) = self.pending_op.take() else {
            return;
        };
        self.durability_profile = t.durability;
        self.version_retention = t.version_retention;
        self.name_policy = t.name_policy;
        if t.remember_symlink_policy {
            self.symlink_policy = t.symlink_policy;
        }
        let preflight_bytes = t.need_bytes();
        // A Move is undoable, promoted onto the history stack when it finishes
        // cleanly (see `poll_transfer`); a Copy records no history.
        let undo = if t.kind == TransferKind::Move {
            Some(crate::undo::Action::Move {
                pairs: move_pairs(&t.entries, &t.target),
            })
        } else {
            None
        };
        let spec = TransferSpec {
            expectations: t.expectations,
            policy: t.policy,
            method: t.method,
            durability: t.durability,
            version_retention: t.version_retention,
            name_policy: t.name_policy,
            symlink_policy: t.symlink_policy,
            preflight_bytes,
            ..TransferSpec::new(t.kind, t.entries, t.target)
        };
        self.enqueue_only(spec, undo);
        if t.consumes_staged_move {
            self.staged_files = None;
        }
        self.pump_queue(notify);
    }

    /// Undo the most recent reversible action (Cmd+Z): execute its inverse and
    /// move it onto the redo stack only after the filesystem commit succeeds.
    pub fn preview_undo(&self) -> Option<crate::undo::ReplayPreview> {
        self.undo
            .preview_undo_action()
            .map(|action| crate::undo::preview(&action))
    }

    pub fn preview_redo(&self) -> Option<crate::undo::ReplayPreview> {
        self.undo
            .preview_redo_action()
            .map(|action| crate::undo::preview(&action))
    }

    pub const fn can_undo(&self) -> bool {
        self.undo.can_undo()
    }

    pub const fn can_redo(&self) -> bool {
        self.undo.can_redo()
    }

    pub fn top_undo_action(&self) -> Option<&crate::undo::Action> {
        self.undo.top_undo()
    }

    /// The history entry on top of the undo stack, for binding a receipt's
    /// Undo button to that exact entry.
    pub fn top_undo_entry(&self) -> Option<crate::undo::HistoryEntryId> {
        self.undo.top_undo_entry()
    }

    #[cfg(test)]
    pub(crate) fn record_history_for_test(&mut self, action: crate::undo::Action) {
        self.undo.record(action).expect("test history record");
    }

    #[cfg(test)]
    pub(crate) fn begin_history_replay_for_test(
        &mut self,
        direction: crate::undo::ReplayDirection,
    ) -> crate::undo::ReplayPlan {
        self.undo
            .begin(direction)
            .expect("test history replay begin")
            .expect("test history replay plan")
    }

    #[cfg(test)]
    pub(crate) fn commit_history_replay_for_test(
        &mut self,
        reservation: crate::undo::ReplayReservation,
    ) {
        self.undo
            .commit_immediate(reservation)
            .expect("test history replay commit");
    }

    pub fn redo_unavailable_reason(&self) -> Option<String> {
        self.undo.redo_invalidation().map(|invalidation| {
            format!(
                "Nothing to redo: the newer action \u{201c}{}\u{201d} replaced {}",
                invalidation.caused_by,
                count_noun(
                    invalidation.abandoned_actions,
                    "undone action",
                    "undone actions"
                )
            )
        })
    }

    pub(crate) fn history_replay_blocker(&self) -> Option<String> {
        if let Some(reason) = self.mutation_block_reason("history replay") {
            return Some(reason);
        }
        if self.has_unfinished_transfer_work() {
            return Some("Wait for the transfer queue before replaying history".to_string());
        }
        None
    }

    fn ensure_history_replay_ready(&self) -> Result<(), String> {
        self.history_replay_blocker().map_or(Ok(()), Err)
    }

    fn replay_preflight(preview: &crate::undo::ReplayPreview) -> Result<(), String> {
        if preview.can_execute() {
            return Ok(());
        }
        let detail = preview
            .paths
            .iter()
            .find_map(|path| match &path.eligibility {
                crate::undo::ReplayEligibility::Ready => None,
                crate::undo::ReplayEligibility::Blocked(reason) => Some(format!(
                    "{} -> {}: {reason}",
                    path.from.display(),
                    path.to.display()
                )),
            })
            .unwrap_or_else(|| "No replayable paths remain".to_string());
        Err(format!(
            "History replay is blocked for {} path{}; {detail}",
            preview.blocked_count(),
            if preview.blocked_count() == 1 {
                ""
            } else {
                "s"
            }
        ))
    }

    pub fn perform_undo(&mut self, notify: impl Fn() + Send + 'static) -> Result<(), String> {
        self.ensure_history_replay_ready()?;
        let Some(preview) = self.preview_undo() else {
            return Ok(());
        };
        Self::replay_preflight(&preview)?;
        self.perform_history_replay(crate::undo::ReplayDirection::Undo, notify)
    }

    /// Redo the most recently undone action (Cmd+Shift+Z): re-apply it and move
    /// it back onto the undo stack. Returns the same error surface as
    /// [`perform_undo`].
    pub fn perform_redo(&mut self, notify: impl Fn() + Send + 'static) -> Result<(), String> {
        self.ensure_history_replay_ready()?;
        let Some(preview) = self.preview_redo() else {
            return self.redo_unavailable_reason().map_or(Ok(()), Err);
        };
        Self::replay_preflight(&preview)?;
        self.perform_history_replay(crate::undo::ReplayDirection::Redo, notify)
    }

    fn perform_history_replay(
        &mut self,
        direction: crate::undo::ReplayDirection,
        notify: impl Fn() + Send + 'static,
    ) -> Result<(), String> {
        let Some(plan) = self
            .undo
            .begin(direction)
            .map_err(|error| error.to_string())?
        else {
            return Ok(());
        };
        let crate::undo::ReplayPlan {
            action,
            reservation,
        } = plan;
        match self.execute_action(action, reservation, notify) {
            Ok(ActionExecution::Completed) => self
                .undo
                .commit_immediate(reservation)
                .map_err(|error| self.history_invariant_error(error)),
            Ok(ActionExecution::Started) => Ok(()),
            Err(execution_error) => match self.undo.abort_immediate(reservation) {
                Ok(()) => Err(execution_error),
                Err(history_error) => Err(format!(
                    "{execution_error}; {}",
                    self.history_invariant_error(history_error)
                )),
            },
        }
    }

    /// Latch an integrity stop; the first stop wins and later ones are
    /// dropped. `make` runs only when the latch fires.
    pub(crate) fn latch_safe_state(&mut self, make: impl FnOnce() -> crate::operation::SafeState) {
        if self.safe_state.is_none() {
            self.safe_state = Some(make());
        }
    }

    /// Latch a history-settlement failure and return its reason.
    pub(crate) fn latch_history_failure(
        &mut self,
        operation_id: Option<crate::operation::OperationId>,
        error: crate::undo::HistoryError,
    ) -> String {
        let reason = format!("History settlement failed: {error}");
        self.latch_safe_state(|| {
            crate::operation::SafeState::integrity(
                operation_id.unwrap_or_default(),
                reason.clone(),
                Vec::new(),
            )
        });
        reason
    }

    fn history_invariant_error(&mut self, error: crate::undo::HistoryError) -> String {
        self.latch_history_failure(None, error)
    }

    /// Execute `action` forward against the filesystem. Used by undo (with an
    /// inverted action) and redo (with the original). It records no new history
    /// of its own; the matching reservation settles only after execution.
    fn execute_action(
        &mut self,
        action: crate::undo::Action,
        reservation: crate::undo::ReplayReservation,
        notify: impl Fn() + Send + 'static,
    ) -> Result<ActionExecution, String> {
        Self::replay_preflight(&crate::undo::preview(&action))?;
        match action {
            crate::undo::Action::Move { pairs } => {
                // Each pair is (from, to): move the file at `from` into dir(to).
                // Move errors surface through the transfer engine's error list,
                // not here, so a started move is reported as Ok.
                let Some(dest_dir) = pairs
                    .first()
                    .and_then(|(_, to)| to.parent())
                    .map(Path::to_path_buf)
                else {
                    return Ok(ActionExecution::Completed);
                };
                let sources: Vec<PathBuf> = pairs.into_iter().map(|(from, _)| from).collect();
                self.start_move_silent(
                    sources,
                    dest_dir,
                    None,
                    transfer_queue::HistoryIntent::replay(reservation),
                    notify,
                )
                .map(|started| {
                    if started {
                        ActionExecution::Started
                    } else {
                        ActionExecution::Completed
                    }
                })
            }
            crate::undo::Action::BatchRename {
                dir,
                pairs,
                folding,
            } => {
                // Undo/redo replays recorded pairs without re-planning, so order
                // them against the live directory (the inverse of a swap or a
                // case-only rename is itself a swap/case-only and needs staging).
                let existing = fileops::dir_names(&dir);
                let result =
                    fileops::apply_rename_order_with_folding(&dir, &pairs, &existing, folding);
                self.settle_rename_replay(result)
            }
            crate::undo::Action::Rename { from, to } => {
                let result = fileops::rename_path_no_clobber(&from, &to);
                self.settle_rename_replay(result)
            }
            crate::undo::Action::Gather { folder, pairs } => {
                let sources: Vec<PathBuf> = pairs.into_iter().map(|(from, _)| from).collect();
                let entries = Self::entries_for_paths(&sources)?;
                if entries.is_empty() {
                    return Ok(ActionExecution::Completed);
                }
                let created_for_replay = match std::fs::create_dir(&folder) {
                    Ok(()) => true,
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        let metadata = std::fs::symlink_metadata(&folder).map_err(|inspect| {
                            format!("Could not inspect {}: {inspect}", folder.display())
                        })?;
                        if !metadata.file_type().is_dir() {
                            return Err(format!(
                                "Could not gather into {}: destination is not a directory",
                                folder.display()
                            ));
                        }
                        false
                    }
                    Err(error) => {
                        return Err(format!("Could not recreate {}: {error}", folder.display()));
                    }
                };
                let rollback_cleanup = created_for_replay.then(|| folder.clone());
                if let Err(error) = self.enqueue_silent_move(
                    entries,
                    folder.clone(),
                    None,
                    rollback_cleanup,
                    transfer_queue::HistoryIntent::replay(reservation),
                    notify,
                ) {
                    // Nothing was queued: remove only the folder this replay
                    // created. A pre-existing directory is never owned by the
                    // journal and must survive both failure and rollback.
                    if created_for_replay {
                        let _ = std::fs::remove_dir(&folder);
                    }
                    return Err(error);
                }
                Ok(ActionExecution::Started)
            }
            crate::undo::Action::Ungather { folder, pairs } => {
                let Some(dest_dir) = pairs
                    .first()
                    .and_then(|(_, to)| to.parent())
                    .map(Path::to_path_buf)
                else {
                    return Ok(ActionExecution::Completed);
                };
                let sources = pairs.into_iter().map(|(from, _)| from).collect();
                self.start_move_silent(
                    sources,
                    dest_dir,
                    Some(PostTransferAction::RemoveEmptyDir(folder)),
                    transfer_queue::HistoryIntent::replay(reservation),
                    notify,
                )
                .map(|started| {
                    if started {
                        ActionExecution::Started
                    } else {
                        ActionExecution::Completed
                    }
                })
            }
            crate::undo::Action::RestoreTrash { items } => self
                .deletes
                .start_replay(
                    crate::undo::Action::RestoreTrash { items },
                    reservation,
                    notify,
                )
                .then_some(ActionExecution::Started)
                .ok_or_else(|| "Could not start Trash undo worker".to_string()),
            crate::undo::Action::Trash { items } => self
                .deletes
                .start_replay(crate::undo::Action::Trash { items }, reservation, notify)
                .then_some(ActionExecution::Started)
                .ok_or_else(|| "Could not start Trash redo worker".to_string()),
        }
    }

    /// Finish a rename undo/redo: re-list both panes and latch any failure.
    /// A failed rename replay leaves the filesystem out of step with the
    /// stack: surface it rather than swallowing the error.
    fn settle_rename_replay<T>(
        &mut self,
        result: Result<T, fileops::RenameExecutionError>,
    ) -> Result<ActionExecution, String> {
        self.left.refresh();
        self.right.refresh();
        if let Err(error) = &result {
            fileops::latch_rename_execution_error(self, error);
        }
        result
            .map(|_| ActionExecution::Completed)
            .map_err(|error| error.to_string())
    }

    /// A Trash undo/redo failed on one item. When earlier items already
    /// changed, the history entry no longer describes the filesystem: show
    /// the change and stop further mutations until it is reviewed, rather
    /// than reporting a plain abort over stale listings. Returns `error`.
    fn stop_partial_trash_replay(
        &mut self,
        replay: &str,
        changed: &[PathBuf],
        error: String,
    ) -> String {
        if changed.is_empty() {
            return error;
        }
        self.left.refresh();
        self.right.refresh();
        self.latch_safe_state(|| {
            crate::operation::SafeState::integrity(
                crate::operation::OperationId::new(),
                format!(
                    "{replay} stopped after {} of its items: {error}",
                    changed.len()
                ),
                changed.to_vec(),
            )
        });
        error
    }

    fn entries_for_paths(sources: &[PathBuf]) -> Result<Vec<FileEntry>, String> {
        sources
            .iter()
            .map(|path| {
                let meta = std::fs::symlink_metadata(path)
                    .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
                FileEntry::from_meta(path.clone(), &meta)
                    .ok_or_else(|| format!("Invalid source path: {}", path.display()))
            })
            .collect()
    }

    fn enqueue_silent_move(
        &mut self,
        entries: Vec<FileEntry>,
        dest_dir: PathBuf,
        post_success: Option<PostTransferAction>,
        rollback_cleanup: Option<PathBuf>,
        history: transfer_queue::HistoryIntent,
        notify: impl Fn() + Send + 'static,
    ) -> Result<(), String> {
        let rollback_cleanup_identity = rollback_cleanup
            .as_ref()
            .map(|path| {
                crate::path_identity::PathIdentity::observe_deep_bounded(
                    path,
                    UI_DEEP_OBSERVATION_ENTRY_BUDGET,
                    &|| false,
                )
                .map_err(|error| {
                    format!(
                        "Could not prove replay-owned folder {}: {error}",
                        path.display()
                    )
                })
            })
            .transpose()?;
        let spec = TransferSpec {
            post_success,
            rollback_cleanup,
            rollback_cleanup_identity,
            ..self.queued_spec(TransferKind::Move, entries, dest_dir)
        };
        self.enqueue_bound_replay(spec, history)?;
        self.pump_queue(notify);
        Ok(())
    }

    /// Move the files at `sources` into `dest_dir` without recording a new undo
    /// entry. One source dir, one destination dir, matching how user moves are
    /// shaped.
    fn start_move_silent(
        &mut self,
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
        post_success: Option<PostTransferAction>,
        history: transfer_queue::HistoryIntent,
        notify: impl Fn() + Send + 'static,
    ) -> Result<bool, String> {
        let entries = Self::entries_for_paths(&sources)?;
        if entries.is_empty() {
            return Ok(false);
        }
        self.enqueue_silent_move(entries, dest_dir, post_success, None, history, notify)?;
        Ok(true)
    }

    /// Commit a reviewed append-only import before installing its in-memory model.
    pub fn import_favorites(
        &mut self,
        source: &str,
        preview: &crate::bookmark_exchange::Preview,
    ) -> Result<usize, String> {
        let (next, added) = crate::bookmark_exchange::merge(source, preview, &self.bookmarks)?;
        if added == 0 {
            return Ok(0);
        }
        let result =
            crate::bookmarks::save_with(self.persistence.as_ref(), &next, &mut self.bookmark_gate);
        match result {
            Ok(outcome) => {
                crate::persistence::report_save("Bookmarks", Ok(outcome));
                self.bookmarks = next;
                Ok(added)
            }
            Err(error) => {
                let message = format!("Could not save imported favorites: {error:?}");
                crate::persistence::report_save("Bookmarks", Err(error));
                Err(message)
            }
        }
    }

    /// Append selected visible directories from this pane in display order.
    /// Never observes hidden/foreign selections or follows links on the UI thread.
    pub fn bookmark_selected_folders(&mut self) -> Result<usize, String> {
        let entries = self.active_panel_ref().selected_entries();
        let mut next = self.bookmarks.clone();
        let mut added = 0;
        for entry in entries.into_iter().filter(|entry| entry.is_dir) {
            if next.contains(&entry.path) {
                continue;
            }
            if !entry.path.is_absolute()
                || entry.path.to_str().is_none()
                || !crate::bookmarks::valid_name(&entry.name)
            {
                return Err(
                    "A selected folder has a name or path that cannot be saved in Favorites".into(),
                );
            }
            if next.add(entry.name, entry.path) {
                added += 1;
            }
        }
        self.save_added_favorites(next, added)
    }

    pub(crate) fn bookmark_folder(&mut self, path: PathBuf) -> Result<usize, String> {
        self.bookmark_folders([path])
    }

    pub(crate) fn bookmark_folders(
        &mut self,
        paths: impl IntoIterator<Item = PathBuf>,
    ) -> Result<usize, String> {
        let mut next = self.bookmarks.clone();
        let mut added = 0;
        for path in paths {
            if next.contains(&path) {
                continue;
            }
            let name = path.file_name().unwrap_or(path.as_os_str()).to_str();
            let Some(name) = name.filter(|name| {
                path.is_absolute() && path.to_str().is_some() && crate::bookmarks::valid_name(name)
            }) else {
                return Err("This folder name or path cannot be saved in Favorites".into());
            };
            added += usize::from(next.add(name.to_owned(), path));
        }
        self.save_added_favorites(next, added)
    }

    fn save_added_favorites(
        &mut self,
        next: crate::bookmarks::Bookmarks,
        added: usize,
    ) -> Result<usize, String> {
        if added == 0 {
            return Ok(0);
        }
        match crate::bookmarks::save_with(self.persistence.as_ref(), &next, &mut self.bookmark_gate)
        {
            Ok(outcome) => {
                crate::persistence::report_save("Bookmarks", Ok(outcome));
                self.bookmarks = next;
                Ok(added)
            }
            Err(error) => {
                let message = format!("Could not save favorites: {error:?}");
                crate::persistence::report_save("Bookmarks", Err(error));
                Err(message)
            }
        }
    }

    /// Persist a reordered candidate before replacing the live Favorites model.
    pub fn sort_favorites(
        &mut self,
        order: crate::bookmarks::FavoriteOrder,
    ) -> Result<bool, String> {
        let mut next = self.bookmarks.clone();
        if !next.sort(order) {
            return Ok(false);
        }
        match crate::bookmarks::save_with(self.persistence.as_ref(), &next, &mut self.bookmark_gate)
        {
            Ok(outcome) => {
                crate::persistence::report_save("Bookmarks", Ok(outcome));
                self.bookmarks = next;
                Ok(true)
            }
            Err(error) => {
                let message = format!("Could not save sorted favorites: {error:?}");
                crate::persistence::report_save("Bookmarks", Err(error));
                Err(message)
            }
        }
    }

    pub(crate) fn reorder_favorite(
        &mut self,
        source: &Path,
        target: &Path,
        after: bool,
    ) -> Result<bool, String> {
        let Some(from) = self
            .bookmarks
            .items
            .iter()
            .position(|item| item.path == source)
        else {
            return Ok(false);
        };
        let Some(target) = self
            .bookmarks
            .items
            .iter()
            .position(|item| item.path == target)
        else {
            return Ok(false);
        };
        if from == target {
            return Ok(false);
        }
        let insertion = target + usize::from(after);
        let to = insertion - usize::from(from < insertion);
        if from == to {
            return Ok(false);
        }
        let mut next = self.bookmarks.clone();
        next.reorder(from, to);
        match crate::bookmarks::save_with(self.persistence.as_ref(), &next, &mut self.bookmark_gate)
        {
            Ok(outcome) => {
                crate::persistence::report_save("Bookmarks", Ok(outcome));
                self.bookmarks = next;
                Ok(true)
            }
            Err(error) => {
                let message = format!("Could not save reordered favorites: {error:?}");
                crate::persistence::report_save("Bookmarks", Err(error));
                Err(message)
            }
        }
    }

    /// Apply a Favorites rail context-menu `edit` to the favorite at `path`
    /// and persist it. Unknown paths and no-op moves change and save nothing.
    pub fn edit_favorite(&mut self, path: &Path, edit: FavoriteEdit) {
        let index = self.bookmarks.items.iter().position(|b| b.path == path);
        let Some(index) = index else {
            return;
        };
        let changed = match edit {
            FavoriteEdit::Rename(name) => self.bookmarks.rename(path, name),
            FavoriteEdit::AssignSlot(slot) => {
                self.bookmarks.items[index].slot != Some(slot)
                    && self.bookmarks.assign_slot(path, slot)
            }
            FavoriteEdit::Remove => self.bookmarks.remove(path),
            FavoriteEdit::ClearSlot => {
                self.bookmarks.items[index].slot.is_some() && self.bookmarks.clear_slot(path)
            }
            FavoriteEdit::MoveUp => index > 0 && self.bookmarks.reorder(index, index - 1),
            FavoriteEdit::MoveDown => {
                index + 1 < self.bookmarks.items.len() && self.bookmarks.reorder(index, index + 1)
            }
        };
        if changed {
            self.save_bookmarks();
        }
    }

    /// Add `dir` to the bookmarks if it is not already present, naming it after
    /// its final path component (the volume root falls back to its display
    /// path). A no-op when already bookmarked, so a slot assign keeps the name.
    fn bookmark_dir(&mut self, dir: PathBuf) -> Result<(), &'static str> {
        if self.bookmarks.contains(&dir) {
            return Ok(());
        }
        if dir.to_str().is_none() {
            return Err("This folder name cannot be saved in Favorites because it is not UTF-8");
        }
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| dir.display().to_string());
        self.bookmarks.add(name, dir);
        Ok(())
    }

    /// Confirm the pending op. Both transfers and deletes report completion
    /// asynchronously through their controller poll methods.
    pub fn confirm_pending_op(&mut self, notify: impl Fn() + Send + 'static) -> bool {
        fileops::confirm_pending_op(self, notify)
    }

    pub(crate) fn create_file_from_template(&mut self, template: &std::path::Path) {
        fileops::create_file_from_template(self, template)
    }

    pub fn create_empty_file(&mut self) {
        fileops::create_empty_file(self)
    }

    pub fn create_dir(&mut self) {
        fileops::create_dir(self)
    }

    pub fn create_dir_in_other(&mut self) {
        fileops::create_dir_in_other(self)
    }

    /// Gather the active panel's selection into a fresh subfolder (Finder's
    /// "New Folder with Selection"): create a uniquely-named folder under the
    /// active directory and move the selection into it as one undoable Move
    /// (queued through the transfer pipeline, so it takes the same-volume rename
    /// fast path). A no-op on an empty selection or if the folder can't be made.
    pub fn gather_into_folder(&mut self, notify: impl Fn() + Send + 'static) {
        if self.mutation_commits_blocked() {
            return;
        }
        let Ok(entries) = self.active_panel_ref().picked_entries() else {
            return;
        };
        if entries.is_empty() {
            return;
        }
        let base = self.active_panel_ref().current_path.clone();
        let name = crate::selection_summary::suggest_folder_name(&entries);
        // A collision-free folder name (never clobbers an existing sibling,
        // including one of the entries being gathered).
        let folder = crate::fs_util::first_available(|i| {
            if i == 0 {
                base.join(&name)
            } else {
                base.join(format!("{name} {}", i + 1))
            }
        });
        if let Err(error) = std::fs::create_dir(&folder) {
            self.emit_ui_request(UiRequest::Notice {
                message: format!(
                    "Could not create folder {}: {error}. Check that this folder is writable.",
                    folder.display()
                ),
                error: true,
            });
            return;
        }
        // Without the new folder's identity a failed move could not prove
        // the folder is ours to clean up: back out now, like a replay does.
        let rollback_cleanup_identity =
            match crate::path_identity::PathIdentity::observe_deep(&folder) {
                Ok(identity) => identity,
                Err(error) => {
                    let _ = std::fs::remove_dir(&folder);
                    self.emit_ui_request(UiRequest::Notice {
                    message: format!(
                        "Could not gather into {}: the new folder could not be verified ({error})",
                        folder.display()
                    ),
                    error: true,
                });
                    return;
                }
            };
        // Record the folder lifecycle separately from an ordinary Move so undo
        // can remove it and redo can recreate it.
        let undo = crate::undo::Action::Gather {
            folder: folder.clone(),
            pairs: move_pairs(&entries, &folder),
        };
        let spec = TransferSpec {
            rollback_cleanup: Some(folder.clone()),
            rollback_cleanup_identity: Some(rollback_cleanup_identity),
            ..self.queued_spec(TransferKind::Move, entries, folder)
        };
        self.enqueue_only(spec, Some(undo));
        self.pump_queue(notify);
    }

    /// Names beside `old`, excluding `old` itself. Captured by the rename UI at
    /// open time; commit performs the same check again against the live disk.
    pub fn rename_siblings(old: &Path) -> Vec<String> {
        fileops::rename_siblings(old)
    }

    /// Rename `old` to `new_name` in the same directory. A no-op (unchanged
    /// name) succeeds silently. Successful changes are recorded for undo/redo.
    pub fn commit_rename(&mut self, old: &Path, new_name: &str) -> Result<(), String> {
        fileops::commit_rename(self, old, new_name)
    }

    // ── Batch rename ────────────────────────────────────────────────────

    pub fn batch_rename_context(&self) -> Option<BatchRenameContext> {
        fileops::batch_rename_context(self)
    }

    /// Apply a batch rename to the active panel. Genuine swaps, rotations and
    /// case-only renames are now allowed: they are ordered safely (staging
    /// through a temp where needed) by [`fileops::apply_rename_order`]. Only
    /// invalid target names and unresolvable conflicts (a target landing on an
    /// untouched sibling, or two rows clashing) are refused. Returns the number
    /// of entries renamed, or a user-facing error.
    /// Apply a batch rename to the exact context captured when its dialog
    /// opened. The live directory is re-read at commit time so newly-created
    /// siblings still participate in collision checks.
    pub fn apply_batch_rename_in(
        &mut self,
        context: &BatchRenameContext,
        rule: &crate::rename::RenameRule,
    ) -> Result<usize, String> {
        fileops::apply_batch_rename_in(self, context, rule)
    }

    // ── Duplicates ──────────────────────────────────────────────────────

    /// Files of the active panel's directory (non-recursive) that can have a
    /// duplicate worth trashing. Empty files all "match" (a folder of
    /// `__init__.py`/`.gitkeep` markers is not clutter), and a hard link
    /// shares its twin's bytes: trashing either frees nothing, so each inode
    /// is offered once. No IO: hashing happens in [`crate::dedup_scan`].
    #[cfg(test)]
    pub fn duplicate_candidates(&self) -> Vec<FileEntry> {
        let mut inodes = std::collections::HashSet::new();
        self.active_panel_ref()
            .entries()
            .iter()
            .filter(|e| !e.is_dir && e.size > 0)
            .filter(|e| hard_link_key(e).is_none_or(|key| inodes.insert(key)))
            .cloned()
            .collect()
    }

    /// Synchronous duplicate scan of the active folder, for tests.
    #[cfg(test)]
    pub fn find_duplicates(&self) -> Vec<crate::dedup::DupGroup> {
        crate::dedup_scan::hash_duplicates(
            &self.duplicate_candidates(),
            &std::sync::atomic::AtomicBool::new(false),
            &std::sync::atomic::AtomicUsize::new(0),
        )
    }

    pub fn trash_entries(
        &mut self,
        items: Vec<crate::ports::TrashBatchItem>,
        notify: impl Fn() + Send + 'static,
    ) -> bool {
        if items.is_empty()
            || self.mutation_commits_blocked()
            || self.has_unfinished_transfer_work()
            || self.deletes.is_active()
            || self.pending_op.is_some()
        {
            return false;
        }
        self.deletes.start(
            items,
            DeleteOrigin::Duplicates,
            crate::operation::DurabilityProfile::Versioned,
            self.version_retention,
            notify,
        )
    }

    pub fn poll_delete(&mut self) -> Option<DeleteOutcome> {
        if let Some(outcome) = self.deletes.poll_replay() {
            self.settle_trash_replay(outcome);
            return None;
        }
        let outcome = self.deletes.poll()?;
        self.settle_delete_outcome(outcome)
    }

    #[cfg(test)]
    fn finish_delete(&mut self) -> Option<DeleteOutcome> {
        let outcome = self.deletes.finish()?;
        self.settle_delete_outcome(outcome)
    }

    #[cfg(test)]
    fn finish_trash_replay(&mut self) {
        if let Some(outcome) = self.deletes.finish_replay() {
            self.settle_trash_replay(outcome);
        }
    }

    fn settle_trash_replay(&mut self, outcome: delete::TrashReplayOutcome) {
        if !outcome.changed.is_empty() {
            self.left.refresh();
            self.right.refresh();
        }
        if let Some(error) = outcome.error {
            let error = self.stop_partial_trash_replay(outcome.label, &outcome.changed, error);
            let message = match self.undo.abort_immediate(outcome.reservation) {
                Ok(()) => error,
                Err(history_error) => {
                    format!("{error}; {}", self.history_invariant_error(history_error))
                }
            };
            self.emit_ui_request(UiRequest::Notice {
                message,
                error: true,
            });
        } else if let Err(error) = self.undo.commit_immediate(outcome.reservation) {
            let message = self.history_invariant_error(error);
            self.emit_ui_request(UiRequest::Notice {
                message,
                error: true,
            });
        }
    }

    fn settle_delete_outcome(&mut self, outcome: DeleteOutcome) -> Option<DeleteOutcome> {
        if outcome.refresh_required() {
            self.left.refresh();
            self.right.refresh();
        }
        if let Some(action) = trash_undo_action(&outcome)
            && let Err(error) = self.undo.record(action)
        {
            // History refusal must not hide a completed Trash mutation, nor
            // latch a safe state: the items are in the Trash, only Cmd+Z
            // cannot bring them back.
            self.emit_ui_request(UiRequest::Notice {
                message: format!(
                    "Moved to Trash, but undo history could not record it ({error}). Restore the items from the Trash if needed."
                ),
                error: true,
            });
        }
        Some(outcome)
    }

    // ── Disk usage treemap ──────────────────────────────────────────────

    /// Capture the active folder and its direct children as (entry, bytes),
    /// sized by file length or cached recursive directory size (0 if not ready),
    /// sorted largest first. Reads the existing cache; never walks.
    pub fn treemap_snapshot(&self) -> TreemapSnapshot {
        let active = self.active_panel_ref();
        let sizes = active.size_snapshot();
        let mut items: Vec<(FileEntry, u64)> = active
            .entries()
            .iter()
            .map(|e| {
                let bytes = if e.is_dir {
                    sizes.size_of(&e.path).unwrap_or(0)
                } else {
                    e.size
                };
                (e.clone(), bytes)
            })
            .collect();
        items.sort_by_key(|i| std::cmp::Reverse(i.1));
        TreemapSnapshot {
            dir: active.current_path.clone(),
            items,
        }
    }

    fn copy_symlink_target(&mut self, resolved: bool) {
        let Some(source) = self
            .active_panel_ref()
            .cursor_entry()
            .map(|entry| entry.path.clone())
        else {
            return;
        };
        let read = || -> std::io::Result<String> {
            if !std::fs::symlink_metadata(&source)?.file_type().is_symlink() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "highlighted item is no longer a symbolic link",
                ));
            }
            let target = if resolved {
                std::fs::canonicalize(&source)?
            } else {
                std::fs::read_link(&source)?
            };
            if target.to_str().is_none() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "link target is not UTF-8 text; refusing a lossy clipboard path",
                ));
            }
            Ok(crate::clipboard::format(
                &[target],
                crate::clipboard::PathStyle::FullPath,
                None,
            ))
        };
        match read() {
            Ok(text) => self.emit_ui_request(UiRequest::CopyText {
                text,
                label: if resolved {
                    "resolved symbolic-link target"
                } else {
                    "symbolic-link target"
                }
                .into(),
            }),
            Err(error) => self.emit_ui_request(UiRequest::Notice {
                message: format!(
                    "Could not copy symbolic-link target {}: {error}",
                    source.display()
                ),
                error: true,
            }),
        }
    }

    fn follow_symlink(&mut self) {
        let Some(source) = self
            .active_panel_ref()
            .cursor_entry()
            .map(|entry| entry.path.clone())
        else {
            return;
        };
        let resolve = || -> std::io::Result<PathBuf> {
            if !std::fs::symlink_metadata(&source)?.file_type().is_symlink() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "highlighted item is no longer a symbolic link",
                ));
            }
            std::fs::canonicalize(&source)
        };
        match resolve() {
            Err(error) => self.emit_ui_request(UiRequest::Notice {
                message: format!(
                    "Could not follow symbolic link {}: {error}",
                    source.display()
                ),
                error: true,
            }),
            Ok(target) => {
                let parent = target
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| target.clone());
                let name = target
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned());
                let panel = self.active_panel();
                panel.navigate_to(parent);
                panel.clear_filters();
                if let Some(name) = name {
                    if name.starts_with('.') && !panel.show_hidden() {
                        let _ = panel.toggle_hidden();
                    }
                    panel.focus_child(name);
                }
            }
        }
    }

    pub(crate) fn show_disk_usage_result(
        &mut self,
        side: ActivePanel,
        path: &Path,
        is_dir: bool,
    ) -> bool {
        let Ok(metadata) = std::fs::symlink_metadata(path) else {
            return false;
        };
        if is_dir {
            return metadata.is_dir()
                && self.open_folder_at(side, path, FavoriteTarget::CurrentPanel);
        }
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return false;
        };
        if !metadata.is_file() || !self.open_folder_at(side, parent, FavoriteTarget::CurrentPanel) {
            return false;
        }
        let panel = match side {
            ActivePanel::Left => &mut self.left,
            ActivePanel::Right => &mut self.right,
        };
        panel.clear_filters();
        if name.as_encoded_bytes().starts_with(b".") && !panel.show_hidden() {
            let _ = panel.toggle_hidden();
        }
        panel.focus_child_path(path.to_path_buf());
        true
    }

    pub(crate) fn reveal_typed_path(&mut self, side: ActivePanel, path: &Path) -> bool {
        let Some(parent) = path.parent() else {
            return false;
        };
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            return false;
        };
        if !parent.is_dir()
            || std::fs::symlink_metadata(path).is_err()
            || !self.open_folder_at(side, parent, FavoriteTarget::CurrentPanel)
        {
            return false;
        }
        let panel = match side {
            ActivePanel::Left => &mut self.left,
            ActivePanel::Right => &mut self.right,
        };
        panel.clear_filters();
        if name.starts_with('.') && !panel.show_hidden() {
            let _ = panel.toggle_hidden();
        }
        panel.focus_child(name.to_owned());
        true
    }

    /// Reveal `path` in the active panel: navigate to its parent folder and put
    /// the cursor on it (used by find results).
    pub fn reveal(&mut self, path: &Path) {
        let Some(parent) = path.parent().map(Path::to_path_buf) else {
            return;
        };
        let name = path.file_name().map(|n| n.to_string_lossy().to_string());
        let panel = self.active_panel();
        panel.navigate_to(parent);
        if let Some(name) = name {
            // Lands once a background listing publishes, like Go Up.
            panel.focus_child(name);
        }
    }

    // ── Diff ────────────────────────────────────────────────────────────

    /// Pick two selected active files, one selected file per pane, or a file
    /// paired with the same name or cursor file in the opposite pane.
    pub fn diff_targets(&self) -> Option<(PathBuf, PathBuf)> {
        let active = self.active_panel_ref();
        let inactive = self.inactive_panel();
        let files: Vec<_> = active
            .selected_entries()
            .into_iter()
            .filter(|entry| !entry.is_dir)
            .collect();
        match files.as_slice() {
            [first, second] => Some((first.path.clone(), second.path.clone())),
            [only] => {
                let other = single_selected_file(inactive)
                    .or_else(|| diff_counterpart(inactive, only).map(|entry| entry.path.clone()))?;
                Some((other, only.path.clone()))
            }
            [] => {
                let entry = active.cursor_entry().filter(|entry| !entry.is_dir)?;
                let other = diff_counterpart(inactive, entry)?;
                Some((other.path.clone(), entry.path.clone()))
            }
            _ => None,
        }
    }

    // ── Directory sync ──────────────────────────────────────────────────

    /// Compute the synchronisation plan between the two panels for `policy`.
    #[cfg(test)]
    pub fn build_sync_actions(
        &self,
        policy: crate::sync::SyncPolicy,
    ) -> Vec<crate::sync::SyncAction> {
        crate::sync::sync_diff(self.left.entries(), self.right.entries(), policy)
    }

    /// Build a sync plan and baseline from the same fresh directory reads.
    #[cfg(test)]
    pub fn build_guarded_sync_plan(
        &self,
        policy: crate::sync::SyncPolicy,
    ) -> Result<(Vec<crate::sync::SyncAction>, crate::sync_guard::PlanStamp), String> {
        crate::sync_guard::build_plan(
            &self.left.current_path,
            &self.right.current_path,
            self.left.show_hidden(),
            self.right.show_hidden(),
            policy,
        )
    }

    /// Resolve and start a synchronisation plan: copy each `ToRight` row's left
    /// file into the right directory and each `ToLeft` row's right file into the
    /// left directory. Both passes are enqueued on the transfer queue and run in
    /// order (the left-bound pass starts when the right-bound one finishes), so
    /// the engine stays single-transfer with no special follow-up handling.
    /// Apply a synchronization snapshot to the directories it was opened for.
    /// Sources are resolved by their captured paths, never by a lowercased
    /// display name or by whichever panels happen to be active now.
    #[cfg(test)]
    pub fn apply_sync_between(
        &mut self,
        actions: &[crate::sync::SyncAction],
        left_dir: &Path,
        right_dir: &Path,
        notify: impl Fn() + Send + 'static,
    ) {
        if self.mutation_commits_blocked() {
            return;
        }
        self.enqueue_sync_between(
            actions,
            left_dir,
            right_dir,
            OverwritePolicy::OverwriteAll,
            notify,
        );
    }

    /// Revalidate every fail-closed sync guard before the first transfer is
    /// queued. A rejected plan cannot leave a partially enqueued operation.
    pub fn apply_sync_guarded(
        &mut self,
        plan: crate::sync_guard::GuardedPlan<'_>,
        notify: impl Fn() + Send + 'static,
    ) -> Result<crate::sync_guard::Assessment, String> {
        if let Some(reason) = self.mutation_block_reason("synchronization") {
            return Err(reason);
        }
        let assessment = crate::sync_guard::validate(&plan)?;
        self.sync_guard_policy = plan.guard.clone();
        let overwrite = match plan.policy {
            crate::sync::SyncPolicy::ExistingLeftToRight
            | crate::sync::SyncPolicy::ExistingRightToLeft => OverwritePolicy::OverwriteExisting,
            crate::sync::SyncPolicy::MissingLeftToRight
            | crate::sync::SyncPolicy::MissingRightToLeft => OverwritePolicy::SkipAll,
            crate::sync::SyncPolicy::NewerLeftToRight
            | crate::sync::SyncPolicy::NewerRightToLeft => OverwritePolicy::OverwriteOlder,
            _ => OverwritePolicy::OverwriteAll,
        };
        self.enqueue_sync_between(
            plan.actions,
            &plan.stamp.left_root,
            &plan.stamp.right_root,
            overwrite,
            notify,
        );
        Ok(assessment)
    }

    /// A sync source as the copy engine must see it: the lexical entry, so
    /// a symlink (even to a folder) is the link itself and the symlink
    /// policy applies to it, as for every other transfer source.
    fn sync_source_entry(path: &Path) -> std::io::Result<FileEntry> {
        let meta = std::fs::symlink_metadata(path)?;
        FileEntry::from_meta(path.to_path_buf(), &meta)
            .ok_or_else(|| std::io::Error::other("unsupported entry"))
    }

    fn enqueue_sync_between(
        &mut self,
        actions: &[crate::sync::SyncAction],
        left_dir: &Path,
        right_dir: &Path,
        overwrite: OverwritePolicy,
        notify: impl Fn() + Send + 'static,
    ) {
        use crate::sync::SyncDirection;
        let mut to_right = Vec::new();
        let mut to_left = Vec::new();
        // Sources that vanished between plan and commit.
        let mut missing: Vec<(&Path, std::io::Error)> = Vec::new();
        for a in actions {
            let side = match a.direction {
                SyncDirection::ToRight => &mut to_right,
                SyncDirection::ToLeft => &mut to_left,
                SyncDirection::Skip => continue,
            };
            let Some(source) = a.source_path() else {
                continue;
            };
            match Self::sync_source_entry(source) {
                Ok(entry) => side.push(entry),
                Err(error) => missing.push((source, error)),
            }
        }
        if let Some((first, error)) = missing.first() {
            let more = match missing.len() {
                1 => String::new(),
                count => format!(" and {} more", count - 1),
            };
            let reason = if error.kind() == std::io::ErrorKind::NotFound {
                "it no longer exists".to_string()
            } else {
                format!("it cannot be read ({error})")
            };
            self.emit_ui_request(UiRequest::Notice {
                message: format!(
                    "Sync skipped {}{more}: {reason}. Compare again to refresh the plan.",
                    first.display()
                ),
                error: true,
            });
        }
        // Enqueue both passes; the queue runs them in order (the second starts
        // when the first finishes), so a two-way sync needs no special casing.
        let group_id = crate::operation::OperationGroupId::new();
        if !to_right.is_empty() {
            self.enqueue_copy_grouped(
                to_right,
                right_dir.to_path_buf(),
                overwrite,
                Some(group_id.clone()),
            );
        }
        if !to_left.is_empty() {
            self.enqueue_copy_grouped(to_left, left_dir.to_path_buf(), overwrite, Some(group_id));
        }
        self.pump_queue(notify);
    }

    /// Queue a copy without starting it.
    #[cfg(test)]
    fn enqueue_copy(&mut self, entries: Vec<FileEntry>, target: PathBuf, policy: OverwritePolicy) {
        self.enqueue_copy_grouped(entries, target, policy, None);
    }

    /// Queue a copy and start it if idle.
    #[cfg(test)]
    fn start_copy(
        &mut self,
        entries: Vec<FileEntry>,
        target: PathBuf,
        policy: OverwritePolicy,
        notify: impl Fn() + Send + 'static,
    ) {
        self.enqueue_copy_grouped(entries, target, policy, None);
        self.pump_queue(notify);
    }

    fn enqueue_copy_grouped(
        &mut self,
        entries: Vec<FileEntry>,
        target: PathBuf,
        policy: OverwritePolicy,
        group_id: Option<crate::operation::OperationGroupId>,
    ) {
        if entries.is_empty() {
            return;
        }
        let spec = TransferSpec {
            group_id,
            policy,
            ..self.queued_spec(TransferKind::Copy, entries, target)
        };
        self.enqueue_only(spec, None);
    }

    // ── Preview ─────────────────────────────────────────────────────────

    pub(crate) fn preview_typed_file(
        &mut self,
        source: ActivePanel,
        path: PathBuf,
    ) -> Result<(), String> {
        let metadata = std::fs::metadata(&path)
            .ok()
            .filter(|metadata| path.is_absolute() && metadata.is_file())
            .ok_or("The file is no longer available")?;
        let entry =
            FileEntry::from_meta(path, &metadata).ok_or("The file has no previewable name")?;
        let preview = panel::make_preview(&entry)
            .ok_or_else(|| panel::image_preview_unavailable_message(&entry))?;
        self.pin_typed_preview(source, preview);
        Ok(())
    }

    pub(crate) fn preview_search_match(
        &mut self,
        source: ActivePanel,
        expected: crate::panel::PreviewIdentity,
    ) -> Result<(), String> {
        let metadata = std::fs::symlink_metadata(&expected.path)
            .ok()
            .filter(|metadata| expected.path.is_absolute() && metadata.is_file())
            .ok_or("The search result is no longer available")?;
        if metadata.len() != expected.size || metadata.modified().ok() != expected.modified {
            return Err("The file changed after the search. Run the search again.".into());
        }
        self.pin_typed_preview(source, PreviewContent::Pending(expected));
        Ok(())
    }

    fn pin_typed_preview(&mut self, source: ActivePanel, preview: PreviewContent) {
        let (source, target) = match source {
            ActivePanel::Left => (&mut self.left, &mut self.right),
            ActivePanel::Right => (&mut self.right, &mut self.left),
        };
        source.preview = None;
        source.preview_pinned = false;
        target.preview = Some(preview);
        target.preview_pinned = true;
        self.preview_declined = None;
    }

    /// Keep the preview (shown in the opposite panel) in sync with the
    /// cursor. The preview is cached by path: while the cursor stays on
    /// the same file nothing touches the filesystem.
    pub fn sync_preview(&mut self) {
        let (source, target) = if self.right.preview.is_some() {
            (&self.left, &mut self.right)
        } else if self.left.preview.is_some() {
            (&self.right, &mut self.left)
        } else {
            return;
        };

        if let Some(PreviewContent::Info(card)) = &mut target.preview {
            // The Get-Info card is a deliberate snapshot; don't auto-follow
            // it, but fill in a folder size that was still being measured.
            if let Some(updated) = refreshed_info(source, card) {
                **card = updated;
            }
            return;
        }
        if target.preview_pinned {
            return;
        }
        let Some(entry) = source.cursor_entry() else {
            return;
        };

        let shown_matches = match &target.preview {
            Some(PreviewContent::Image(path)) => {
                entry.is_image() && path.as_path() == entry.path.as_path()
            }
            Some(PreviewContent::Pdf(identity))
            | Some(PreviewContent::Pending(identity))
            | Some(PreviewContent::Books { identity, .. })
            | Some(PreviewContent::Text { identity, .. }) => {
                !entry.is_image() && identity.matches_entry(entry)
            }
            Some(PreviewContent::Info(_)) => return,
            None => false,
        };
        if shown_matches
            || self
                .preview_declined
                .as_ref()
                .is_some_and(|declined| declined.matches_entry(entry))
        {
            return;
        }
        // A folder (or an image the preview provider declines) has nothing to
        // show: keep the pane open on the last preview rather than assigning
        // `None`, which would end preview mode as soon as the cursor passed
        // over a folder.
        if let Some(preview) = panel::make_preview(entry) {
            target.preview = Some(preview);
            self.preview_declined = None;
        } else {
            self.preview_declined = Some(panel::PreviewIdentity::from_entry(entry));
        }
    }

    /// Toggle the Get-Info inspector for the cursor entry, shown in the
    /// opposite panel (like preview).
    pub fn toggle_info(&mut self) {
        if matches!(self.inactive_panel().preview, Some(PreviewContent::Info(_))) {
            self.inactive_panel_mut().preview = None;
            return;
        }
        let panel = self.active_panel_ref();
        let Some(entry) = panel.cursor_entry().cloned() else {
            return;
        };
        let sizes = panel.size_snapshot();
        let dir_size = if entry.is_dir {
            sizes.size_of(&entry.path)
        } else {
            Some(entry.size)
        };
        let children = if entry.is_dir {
            sizes.count_of(&entry.path)
        } else {
            None
        };
        let card = panel::make_info(&entry, dir_size, children);
        // Only one side shows a preview/info pane at a time.
        self.active_panel().preview = None;
        let target = self.inactive_panel_mut();
        target.preview_pinned = false;
        target.preview = Some(PreviewContent::Info(Box::new(card)));
    }

    // ── Drag and drop ───────────────────────────────────────────────────

    /// Handle a completed drag (mouse released). The dragged entries are
    /// routed through the same Move engine as F6 instead of a raw rename, so
    /// conflicts are confirmed, cross-volume moves work, self/descendant drops
    /// are rejected and errors surface. A clean, conflict-free drop runs
    /// immediately; a conflicting one opens the confirmation dialog.
    #[cfg(test)]
    pub fn drop_dragged(&mut self, notify: impl Fn() + Send + 'static) {
        fileops::drop_dragged(self, notify)
    }

    /// Complete a drag using its announced effect. Option-drag copies; the
    /// default and keyboard equivalent move. Both share identical preflight.
    pub(crate) fn review_dragged_transfer(&mut self, notify: impl Fn() + Send + 'static) {
        fileops::stage_dropped_transfer(self, TransferKind::Copy, true, notify);
    }

    pub fn drop_dragged_as(&mut self, kind: TransferKind, notify: impl Fn() + Send + 'static) {
        fileops::drop_dragged_as(self, kind, notify)
    }

    /// Keyboard equivalent of dropping the active selection onto the folder
    /// under the cursor. The synthesized drag plan deliberately enters the
    /// normal drop pipeline, preserving every safety check and confirmation.
    pub fn transfer_selection_into_cursor_folder(
        &mut self,
        kind: TransferKind,
        notify: impl Fn() + Send + 'static,
    ) {
        fileops::transfer_selection_into_cursor_folder(self, kind, notify)
    }

    pub(crate) fn cancel_drag(&mut self) {
        fileops::cancel_drag(self)
    }

    /// The drag in flight, if any: source side, entries and resolved target.
    pub(crate) fn drag_session(&self) -> Option<fileops::DragSession<'_>> {
        fileops::drag_session(self)
    }
}

#[cfg(test)]
struct TestTrashPort;

#[cfg(test)]
impl crate::ports::TrashPort for TestTrashPort {
    fn move_to_trash(&self, _target: &crate::ports::TrashTarget) -> crate::ports::TrashItemOutcome {
        crate::ports::TrashItemOutcome::Trashed
    }
}

#[cfg(test)]
struct TestFreeSpacePort;

#[cfg(test)]
impl crate::ports::FreeSpacePort for TestFreeSpacePort {
    fn probe(&self, _path: &Path) -> crate::ports::SpaceProbeOutcome {
        crate::ports::SpaceProbeOutcome::Known {
            bytes: u64::MAX,
            precision: crate::ports::SpacePrecision::Exact,
        }
    }

    fn volume_relation(&self, _source: &Path, _target: &Path) -> crate::ports::VolumeRelation {
        crate::ports::VolumeRelation::Same
    }
}

#[cfg(test)]
mod tests;
