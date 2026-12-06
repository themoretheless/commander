//! Persisted session: panel paths, layout and view toggles, so the app
//! reopens where it was left. UI-independent and serde-serialisable.

use crate::panel::{SortColumn, SortOrder};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long startup waits for the restored panel paths to answer `is_dir`.
/// A stale hard-mounted NFS/SMB share can block that stat indefinitely, and it
/// runs before the first frame, so the window would never appear.
const RESTORE_PROBE_TIMEOUT: Duration = Duration::from_secs(1);

const STORE: crate::persistence::StoreSpec =
    crate::persistence::StoreSpec::new("commander.session", 1, 8 * 1024 * 1024);

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub struct PersistedLeftView {
    #[serde(rename = "left_sort_col")]
    sort_column: SortColumn,
    #[serde(rename = "left_sort_order")]
    sort_order: SortOrder,
    #[serde(rename = "left_random_order_seed", default)]
    random_order_seed: u64,
    #[serde(rename = "left_hidden")]
    show_hidden: bool,
    #[serde(rename = "left_folders_first", default = "default_true")]
    folders_first: bool,
    #[serde(rename = "left_folders_by_name", default)]
    folders_by_name: bool,
    #[serde(rename = "left_natural_sort", default = "default_true")]
    natural_name_sort: bool,
    #[serde(rename = "left_case_sensitive_sort", default)]
    case_sensitive_name_sort: bool,
    #[serde(rename = "left_absolute_dates", default)]
    absolute_dates: bool,
    #[serde(rename = "left_exact_sizes", default)]
    exact_sizes: bool,
    #[serde(rename = "left_hide_name_extensions", default)]
    hide_name_extensions: bool,
    #[serde(rename = "left_names_only", default)]
    names_only: bool,
    #[serde(
        rename = "left_pinned_metadata",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pinned_metadata: Option<SortColumn>,
    #[serde(
        rename = "left_pinned_size",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pinned_size: Option<SortColumn>,
    #[serde(rename = "left_density", default)]
    density: crate::density::Density,
    #[serde(rename = "left_browser_mode", default)]
    mode: crate::panel::BrowserMode,
}

impl PersistedLeftView {
    fn view_config(self) -> crate::panel::ViewConfig {
        persisted_view_config(
            self.sort_column,
            self.sort_order,
            self.show_hidden,
            self.folders_first,
            self.natural_name_sort,
            self.density,
        )
        .with_mode(self.mode)
        .with_random_order_seed(self.random_order_seed)
        .with_absolute_dates(self.absolute_dates)
        .with_exact_sizes(self.exact_sizes)
        .with_hidden_name_extensions(self.hide_name_extensions)
        .with_names_only(self.names_only)
        .with_pinned_metadata(self.pinned_metadata)
        .with_pinned_size(self.pinned_size)
        .with_case_sensitive_name_sort(self.case_sensitive_name_sort)
        .with_folders_by_name(self.folders_by_name)
    }
}

impl From<crate::panel::ViewConfig> for PersistedLeftView {
    fn from(config: crate::panel::ViewConfig) -> Self {
        Self {
            sort_column: config.sort_column(),
            sort_order: config.sort_order(),
            random_order_seed: config.random_order_seed(),
            show_hidden: config.show_hidden(),
            folders_first: config.folders_first(),
            folders_by_name: config.folders_by_name(),
            natural_name_sort: config.natural_name_sort(),
            case_sensitive_name_sort: config.case_sensitive_name_sort(),
            density: config.density(),
            absolute_dates: config.absolute_dates(),
            exact_sizes: config.exact_sizes(),
            hide_name_extensions: config.hide_name_extensions(),
            names_only: config.names_only(),
            pinned_metadata: config.pinned_metadata(),
            pinned_size: config.pinned_size(),
            mode: config.mode(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub struct PersistedRightView {
    #[serde(rename = "right_sort_col")]
    sort_column: SortColumn,
    #[serde(rename = "right_sort_order")]
    sort_order: SortOrder,
    #[serde(rename = "right_random_order_seed", default)]
    random_order_seed: u64,
    #[serde(rename = "right_hidden")]
    show_hidden: bool,
    #[serde(rename = "right_folders_first", default = "default_true")]
    folders_first: bool,
    #[serde(rename = "right_folders_by_name", default)]
    folders_by_name: bool,
    #[serde(rename = "right_natural_sort", default = "default_true")]
    natural_name_sort: bool,
    #[serde(rename = "right_case_sensitive_sort", default)]
    case_sensitive_name_sort: bool,
    #[serde(rename = "right_absolute_dates", default)]
    absolute_dates: bool,
    #[serde(rename = "right_exact_sizes", default)]
    exact_sizes: bool,
    #[serde(rename = "right_hide_name_extensions", default)]
    hide_name_extensions: bool,
    #[serde(rename = "right_names_only", default)]
    names_only: bool,
    #[serde(
        rename = "right_pinned_metadata",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pinned_metadata: Option<SortColumn>,
    #[serde(
        rename = "right_pinned_size",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pinned_size: Option<SortColumn>,
    #[serde(rename = "right_density", default)]
    density: crate::density::Density,
    #[serde(rename = "right_browser_mode", default)]
    mode: crate::panel::BrowserMode,
}

impl PersistedRightView {
    fn view_config(self) -> crate::panel::ViewConfig {
        persisted_view_config(
            self.sort_column,
            self.sort_order,
            self.show_hidden,
            self.folders_first,
            self.natural_name_sort,
            self.density,
        )
        .with_mode(self.mode)
        .with_random_order_seed(self.random_order_seed)
        .with_absolute_dates(self.absolute_dates)
        .with_exact_sizes(self.exact_sizes)
        .with_hidden_name_extensions(self.hide_name_extensions)
        .with_names_only(self.names_only)
        .with_pinned_metadata(self.pinned_metadata)
        .with_pinned_size(self.pinned_size)
        .with_case_sensitive_name_sort(self.case_sensitive_name_sort)
        .with_folders_by_name(self.folders_by_name)
    }
}

impl From<crate::panel::ViewConfig> for PersistedRightView {
    fn from(config: crate::panel::ViewConfig) -> Self {
        Self {
            sort_column: config.sort_column(),
            sort_order: config.sort_order(),
            random_order_seed: config.random_order_seed(),
            show_hidden: config.show_hidden(),
            folders_first: config.folders_first(),
            folders_by_name: config.folders_by_name(),
            natural_name_sort: config.natural_name_sort(),
            case_sensitive_name_sort: config.case_sensitive_name_sort(),
            density: config.density(),
            absolute_dates: config.absolute_dates(),
            exact_sizes: config.exact_sizes(),
            hide_name_extensions: config.hide_name_extensions(),
            names_only: config.names_only(),
            pinned_metadata: config.pinned_metadata(),
            pinned_size: config.pinned_size(),
            mode: config.mode(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Session {
    #[serde(default)]
    pub listing_column_presets: [Option<crate::panel::ListingColumnPreset>; 3],
    pub left_path: PathBuf,
    pub right_path: PathBuf,
    pub active_left: bool,
    #[serde(default)]
    pub left_tabs: crate::workspace::tabs::SavedTabs,
    #[serde(default)]
    pub right_tabs: crate::workspace::tabs::SavedTabs,
    pub theme_dark: bool,
    /// Follow the OS light/dark appearance instead of `theme_dark`.
    #[serde(default)]
    pub theme_follow_system: bool,
    #[serde(default)]
    pub theme_palette: Option<String>,
    #[serde(default)]
    pub custom_theme: serde_json::Value,
    #[serde(default)]
    pub sync_profiles: serde_json::Value,
    /// Versioned checksum choices only; file paths and results are transient.
    #[serde(default)]
    pub checksum_preferences: serde_json::Value,
    /// Valid archive copy rules only; no archive path, password, selection or history.
    #[serde(default)]
    pub archive_copy_preferences: serde_json::Value,
    pub ui_scale: f32,
    pub show_tree: bool,
    pub tree_width: f32,
    pub show_size_bars: bool,
    pub show_compare: bool,
    /// Keep the F-key bar visible instead of revealing it on modifier hold.
    #[serde(default)]
    pub show_key_bar: bool,
    #[serde(default)]
    pub double_click_closes_tab: bool,
    /// Activate the new tab opened by the highlighted-folder shortcut.
    #[serde(default)]
    pub open_folder_shortcut_in_foreground: bool,
    /// Save vertical space in panes with only one folder tab.
    #[serde(default)]
    pub hide_single_folder_tab_bar: bool,
    /// Place folder tabs below the file list in each pane.
    #[serde(default)]
    pub folder_tabs_at_bottom: bool,
    /// Wrap folder tabs onto additional rows when they do not fit.
    #[serde(default)]
    pub wrap_folder_tabs: bool,
    /// Show an individual close button on each closable folder tab.
    #[serde(default)]
    pub show_tab_close_buttons: bool,
    /// Keep keyboard commands in the current pane when clicking a tab in the other pane.
    #[serde(default)]
    pub keep_pane_focus_on_tab_click: bool,
    #[serde(default)]
    pub new_tabs_at_end: bool,
    #[serde(default)]
    pub show_transfer_destination_tabs: bool,
    #[serde(default)]
    pub select_full_name_on_rename: bool,
    /// Flattened to the legacy `left_*`/`right_*` JSON keys so old sessions
    /// remain readable while Rust code handles each panel view as one value.
    #[serde(flatten)]
    pub(crate) left_view: PersistedLeftView,
    #[serde(flatten)]
    pub(crate) right_view: PersistedRightView,
    /// Command-palette usage history, for recency/frequency ranking.
    #[serde(default)]
    pub palette_usage: crate::command::UsageStats,
    /// Monotonic counter stamped onto each palette command run.
    #[serde(default)]
    pub palette_tick: u64,
    #[serde(default)]
    pub custom_shortcuts: serde_json::Value,
    /// Persisted `Cmd+P` destinations and their frecency metadata.
    #[serde(default)]
    pub recent_paths: Vec<PathBuf>,
    #[serde(default)]
    pub recent_stats: crate::panel::VisitStats,
    #[serde(default)]
    pub recent_order: crate::panel::RecentOrder,
    #[serde(default)]
    pub recent_match_mode: crate::panel::RecentMatchMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) saved_result_mask: Option<crate::app::ResultMaskPreset>,
    #[serde(default)]
    pub(crate) saved_result_masks: std::collections::BTreeMap<String, crate::app::ResultMaskPreset>,
    /// Most recent successful archive extraction destinations, first.
    #[serde(default)]
    pub recent_archive_outputs: std::collections::VecDeque<PathBuf>,
    #[serde(default)]
    pub recent_transfer_destinations: std::collections::VecDeque<PathBuf>,
    #[serde(default, skip_serializing_if = "std::collections::VecDeque::is_empty")]
    pub recent_disk_usage_roots: std::collections::VecDeque<PathBuf>,
    #[serde(default)]
    pub recent_folder_names: Vec<String>,
    #[serde(default)]
    pub default_archive_output: Option<PathBuf>,
    #[serde(default)]
    pub search_history: crate::search::QueryHistory,
    #[serde(default)]
    pub rename_presets: crate::rename_presets::Presets,
    #[serde(default)]
    pub durability_profile: crate::operation::DurabilityProfile,
    #[serde(default)]
    pub version_retention: crate::operation::VersionRetentionPolicy,
    #[serde(default)]
    pub sync_guard_policy: crate::sync_guard::GuardPolicy,
    #[serde(default)]
    pub name_policy: crate::filesystem_policy::NamePolicy,
    #[serde(default)]
    pub symlink_policy: crate::filesystem_policy::SymlinkPolicy,
    /// Folders expanded in the folder tree, at most [`TREE_EXPANDED_CAP`].
    /// Missing folders are harmless: the tree only walks folders it lists.
    #[serde(default)]
    pub tree_expanded: Vec<PathBuf>,
    /// Window inner size in points, restored at launch; absent in sessions
    /// written before it was remembered.
    #[serde(default)]
    pub window_size: Option<[f32; 2]>,
}

/// Smallest window the app allows (matches the viewport's minimum size).
pub const MIN_WINDOW_SIZE: [f32; 2] = [900.0, 500.0];

/// Largest remembered window size accepted; anything bigger is a corrupt
/// value, not a real display.
const MAX_WINDOW_SIDE: f32 = 16_384.0;

/// A remembered window size worth restoring: finite and clamped to the
/// window's minimum and a sane maximum.
pub fn restorable_window_size(size: Option<[f32; 2]>) -> Option<[f32; 2]> {
    let [width, height] = size?;
    (width.is_finite() && height.is_finite()).then(|| {
        [
            width.clamp(MIN_WINDOW_SIZE[0], MAX_WINDOW_SIDE),
            height.clamp(MIN_WINDOW_SIZE[1], MAX_WINDOW_SIDE),
        ]
    })
}

/// Most expanded tree folders a session keeps.
pub const TREE_EXPANDED_CAP: usize = 256;

/// The expanded-folder set as persisted: shallowest folders first (they
/// matter most for restoring the visible tree), then by path, capped at
/// [`TREE_EXPANDED_CAP`]. The order is deterministic so an unchanged tree
/// writes an unchanged session.
pub fn persisted_tree_expanded<'a>(
    expanded: impl IntoIterator<Item = &'a PathBuf>,
) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = expanded.into_iter().cloned().collect();
    paths.sort_by(|a, b| {
        a.components()
            .count()
            .cmp(&b.components().count())
            .then_with(|| a.cmp(b))
    });
    paths.truncate(TREE_EXPANDED_CAP);
    paths
}

/// Serde default for booleans that should restore as `true` (the live
/// default) when a key is absent from an older session file.
const fn default_true() -> bool {
    true
}

impl Session {
    pub(crate) fn result_mask_presets(
        &self,
    ) -> std::collections::BTreeMap<String, crate::app::ResultMaskPreset> {
        let mut presets: std::collections::BTreeMap<_, _> = self
            .saved_result_masks
            .iter()
            .filter(|(name, preset)| {
                !name.trim().is_empty()
                    && name
                        .chars()
                        .take(crate::app::RESULT_MASK_PRESET_NAME_LIMIT + 1)
                        .count()
                        <= crate::app::RESULT_MASK_PRESET_NAME_LIMIT
                    && preset.fits_editor()
            })
            .take(crate::app::RESULT_MASK_PRESET_LIMIT)
            .map(|(name, preset)| (name.clone(), preset.clone()))
            .collect();
        if presets.len() < crate::app::RESULT_MASK_PRESET_LIMIT
            && let Some(preset) = self
                .saved_result_mask
                .as_ref()
                .filter(|preset| preset.fits_editor())
        {
            presets
                .entry("Saved mask".into())
                .or_insert_with(|| preset.clone());
        }
        presets
    }

    /// Panel paths that still exist as directories. A deleted folder restores
    /// to its nearest surviving ancestor below the filesystem root, else to
    /// `home`. A path that does not answer within [`RESTORE_PROBE_TIMEOUT`] (a
    /// hung mount) also falls back to `home`, so startup never blocks on it.
    pub fn sanitized_paths(&self, home: &Path) -> (PathBuf, PathBuf) {
        self.sanitized_paths_with(home, RESTORE_PROBE_TIMEOUT, |p| p.is_dir())
    }

    /// [`Self::sanitized_paths`] with an injected probe and time budget. Both
    /// probes run concurrently on helper threads against one shared deadline.
    /// A probe still running at the deadline counts as "not a directory"; its
    /// thread is detached, since a stat stuck in the kernel cannot be
    /// cancelled, and it exits on its own if the mount ever answers.
    fn sanitized_paths_with(
        &self,
        home: &Path,
        timeout: Duration,
        probe: impl Fn(&Path) -> bool + Send + Clone + 'static,
    ) -> (PathBuf, PathBuf) {
        let spawn = |path: &Path| {
            let (sender, receiver) = std::sync::mpsc::channel();
            let path = path.to_path_buf();
            let probe = probe.clone();
            std::thread::spawn(move || {
                let _ = sender.send(nearest_surviving_dir(&path, probe));
            });
            receiver
        };
        let left = spawn(&self.left_path);
        let right = spawn(&self.right_path);
        let deadline = Instant::now() + timeout;
        let pick = |receiver: std::sync::mpsc::Receiver<Option<PathBuf>>| {
            let budget = deadline.saturating_duration_since(Instant::now());
            receiver
                .recv_timeout(budget)
                .ok()
                .flatten()
                .unwrap_or_else(|| home.to_path_buf())
        };
        (pick(left), pick(right))
    }

    pub(crate) fn view_configs(&self) -> [crate::panel::ViewConfig; 2] {
        [self.left_view.view_config(), self.right_view.view_config()]
    }
}

/// `path` itself or its nearest ancestor that `is_dir` accepts. A saved path
/// that still exists is always kept, even a drive or filesystem root. Only as
/// an *ancestor* does the bare root not count: a deleted folder restored to
/// `/` or `C:\` is rarely what the user wants, so the caller falls back to
/// home instead.
fn nearest_surviving_dir(path: &Path, is_dir: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    if is_dir(path) {
        return Some(path.to_path_buf());
    }
    path.ancestors()
        .skip(1)
        .filter(|ancestor| ancestor.parent().is_some())
        .find(|ancestor| is_dir(ancestor))
        .map(Path::to_path_buf)
}

fn persisted_view_config(
    sort_column: SortColumn,
    sort_order: SortOrder,
    show_hidden: bool,
    folders_first: bool,
    natural_name_sort: bool,
    density: crate::density::Density,
) -> crate::panel::ViewConfig {
    crate::panel::ViewConfig::default()
        .with_sort(sort_column, sort_order)
        .with_show_hidden(show_hidden)
        .with_folders_first(folders_first)
        .with_natural_name_sort(natural_name_sort)
        .with_density(density)
}

fn session_path() -> PathBuf {
    crate::fs_util::config_dir().join("session.json")
}

pub struct LoadedSession {
    pub value: Option<Session>,
    pub gate: crate::persistence::StoreGate,
}

pub fn load_with(persist: &dyn crate::persistence::Persist) -> LoadedSession {
    load_at(persist, &session_path())
}

fn load_at(persist: &dyn crate::persistence::Persist, path: &Path) -> LoadedSession {
    let mut loaded = crate::persistence::load_enveloped::<Session>(persist, path, STORE);
    if let Some(session) = loaded.value.as_mut() {
        sanitize_recent_destinations(&mut session.recent_archive_outputs);
        sanitize_recent_destinations(&mut session.recent_transfer_destinations);
        sanitize_recent_destinations(&mut session.recent_disk_usage_roots);
        sanitize_recent_folder_names(&mut session.recent_folder_names);
        session
            .default_archive_output
            .take_if(|path| !valid_default_archive_output(path));
    }
    if loaded.value.is_none() && loaded.gate.status().fails_closed() {
        crate::persistence::record_unreadable("Session");
    }
    LoadedSession {
        value: loaded.value,
        gate: loaded.gate,
    }
}

pub fn save_with(
    persist: &dyn crate::persistence::Persist,
    session: &Session,
    gate: &mut crate::persistence::StoreGate,
) -> Result<crate::persistence::AtomicWriteOutcome, crate::persistence::JsonSaveError> {
    save_at(persist, &session_path(), session, gate)
}

fn save_at(
    persist: &dyn crate::persistence::Persist,
    path: &Path,
    session: &Session,
    gate: &mut crate::persistence::StoreGate,
) -> Result<crate::persistence::AtomicWriteOutcome, crate::persistence::JsonSaveError> {
    let session = session_for_persistence(session);
    crate::persistence::save_enveloped(
        persist,
        path,
        STORE,
        &session,
        gate,
        crate::persistence::SaveIntent::Automatic,
    )
}

/// JSON cannot represent non-UTF-8 paths. Preserve the rest of the session:
/// mandatory panel locations fall back to their nearest serializable ancestor,
/// while optional history/tree rows are omitted together with their stats.
fn session_for_persistence(session: &Session) -> Session {
    let mut persisted = session.clone();
    let serializable_ancestor = |path: &Path| {
        path.ancestors()
            .find(|ancestor| !ancestor.as_os_str().is_empty() && ancestor.to_str().is_some())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
    };
    persisted.left_path = serializable_ancestor(&persisted.left_path);
    persisted.right_path = serializable_ancestor(&persisted.right_path);
    for tabs in [&mut persisted.left_tabs, &mut persisted.right_tabs] {
        let mut active = 0;
        let mut entries = Vec::new();
        for (index, tab) in tabs.entries.iter().enumerate() {
            if entries.len() == crate::workspace::tabs::MAX_TABS {
                break;
            }
            if tab.path.is_absolute() && tab.path.to_str().is_some() {
                if index == tabs.active {
                    active = entries.len();
                }
                entries.push(tab.clone());
            }
        }
        tabs.closed
            .retain(|closed| closed.tab.path.is_absolute() && closed.tab.path.to_str().is_some());
        if tabs.closed.len() > crate::workspace::tabs::MAX_CLOSED_TABS {
            tabs.closed
                .drain(..tabs.closed.len() - crate::workspace::tabs::MAX_CLOSED_TABS);
        }
        tabs.entries = entries;
        tabs.active = active;
    }
    persisted
        .recent_paths
        .retain(|path| path.to_str().is_some());
    sanitize_recent_destinations(&mut persisted.recent_archive_outputs);
    sanitize_recent_destinations(&mut persisted.recent_transfer_destinations);
    sanitize_recent_destinations(&mut persisted.recent_disk_usage_roots);
    sanitize_recent_folder_names(&mut persisted.recent_folder_names);
    persisted
        .default_archive_output
        .take_if(|path| !valid_default_archive_output(path));
    persisted
        .recent_stats
        .uses
        .retain(|path, _| path.to_str().is_some());
    persisted
        .search_history
        .entries
        .retain(|entry| entry.root.to_str().is_some());
    persisted
        .tree_expanded
        .retain(|path| path.to_str().is_some());
    persisted
}

pub const RECENT_ARCHIVE_OUTPUT_LIMIT: usize = 12;

pub fn remember_recent_directory(recent: &mut std::collections::VecDeque<PathBuf>, path: &Path) {
    if valid_default_archive_output(path) {
        recent.retain(|previous| previous != path);
        recent.push_front(path.to_path_buf());
        recent.truncate(RECENT_ARCHIVE_OUTPUT_LIMIT);
    }
}

pub fn valid_default_archive_output(path: &Path) -> bool {
    path.is_absolute() && path.to_str().is_some_and(|value| !value.contains('\0'))
}

pub const RECENT_FOLDER_NAME_LIMIT: usize = 12;

fn sanitize_recent_folder_names(names: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    names.retain(|name| {
        name == name.trim()
            && name.len() <= 1024
            && crate::pathname::validate_new_name(name, &[]).is_ok()
            && seen.insert(name.clone())
    });
    names.truncate(RECENT_FOLDER_NAME_LIMIT);
}

fn sanitize_recent_destinations(paths: &mut std::collections::VecDeque<PathBuf>) {
    let mut seen = std::collections::HashSet::new();
    paths.retain(|path| {
        seen.len() < RECENT_ARCHIVE_OUTPUT_LIMIT
            && path.is_absolute()
            && path.to_str().is_some()
            && seen.insert(path.clone())
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn sample(left: PathBuf, right: PathBuf) -> Session {
        Session {
            listing_column_presets: [const { None }; 3],
            left_path: left,
            right_path: right,
            active_left: true,
            left_tabs: Default::default(),
            right_tabs: Default::default(),
            theme_dark: true,
            theme_follow_system: true,
            theme_palette: None,
            custom_theme: serde_json::Value::Null,
            sync_profiles: serde_json::Value::Null,
            checksum_preferences: serde_json::Value::Null,
            archive_copy_preferences: serde_json::Value::Null,
            ui_scale: 1.1,
            show_tree: true,
            tree_width: 220.0,
            show_size_bars: false,
            show_compare: true,
            show_key_bar: false,
            double_click_closes_tab: false,
            open_folder_shortcut_in_foreground: false,
            hide_single_folder_tab_bar: false,
            folder_tabs_at_bottom: false,
            wrap_folder_tabs: false,
            show_tab_close_buttons: false,
            keep_pane_focus_on_tab_click: false,
            new_tabs_at_end: false,
            show_transfer_destination_tabs: false,
            select_full_name_on_rename: false,
            left_view: PersistedLeftView::from(
                crate::panel::ViewConfig::default()
                    .with_sort(SortColumn::Size, SortOrder::Desc)
                    .with_show_hidden(true)
                    .with_natural_name_sort(false)
                    .with_density(crate::density::Density::Compact),
            ),
            right_view: PersistedRightView::from(
                crate::panel::ViewConfig::default()
                    .with_folders_first(false)
                    .with_density(crate::density::Density::Spacious),
            ),
            palette_usage: crate::command::UsageStats::default(),
            palette_tick: 7,
            custom_shortcuts: serde_json::Value::Null,
            recent_paths: Vec::new(),
            recent_stats: crate::panel::VisitStats::default(),
            recent_order: crate::panel::RecentOrder::Frecency,
            recent_match_mode: crate::panel::RecentMatchMode::Fuzzy,
            saved_result_mask: None,
            saved_result_masks: Default::default(),
            recent_archive_outputs: Default::default(),
            recent_transfer_destinations: Default::default(),
            recent_disk_usage_roots: Default::default(),
            recent_folder_names: Vec::new(),
            default_archive_output: None,
            search_history: crate::search::QueryHistory::default(),
            rename_presets: crate::rename_presets::Presets::default(),
            durability_profile: crate::operation::DurabilityProfile::default(),
            version_retention: crate::operation::VersionRetentionPolicy::default(),
            sync_guard_policy: crate::sync_guard::GuardPolicy::default(),
            name_policy: crate::filesystem_policy::NamePolicy::default(),
            symlink_policy: crate::filesystem_policy::SymlinkPolicy::default(),
            tree_expanded: vec![PathBuf::from("/a"), PathBuf::from("/a/b")],
            window_size: Some([1400.0, 900.0]),
        }
    }

    #[test]
    fn listing_column_presets_round_trip_and_default_to_empty() {
        let mut session = sample(PathBuf::from("/left"), PathBuf::from("/right"));
        let preset = crate::panel::ViewConfig::default()
            .with_pinned_metadata(Some(SortColumn::Owner))
            .with_exact_sizes(true);
        let preset = crate::panel::ListingColumnPreset {
            name: "Review".into(),
            view: preset,
        };
        session.listing_column_presets[1] = Some(preset.clone());
        let mut document = serde_json::to_value(&session).unwrap();
        let restored: Session = serde_json::from_value(document.clone()).unwrap();
        assert_eq!(restored.listing_column_presets, [None, Some(preset), None]);

        document["listing_column_presets"][1]
            .as_object_mut()
            .unwrap()
            .remove("name");
        let unnamed: Session = serde_json::from_value(document.clone()).unwrap();
        assert_eq!(unnamed.listing_column_presets[1].as_ref().unwrap().name, "");

        document
            .as_object_mut()
            .unwrap()
            .remove("listing_column_presets");
        let legacy: Session = serde_json::from_value(document).unwrap();
        assert_eq!(legacy.listing_column_presets, [const { None }; 3]);
    }

    #[test]
    fn list_display_formats_round_trip_in_both_persisted_panes() {
        let config = crate::panel::ViewConfig::default()
            .with_absolute_dates(true)
            .with_exact_sizes(true)
            .with_pinned_metadata(Some(SortColumn::Permissions))
            .with_pinned_size(Some(SortColumn::Allocated))
            .with_hidden_name_extensions(true)
            .with_names_only(true);
        let left = serde_json::to_string(&PersistedLeftView::from(config)).unwrap();
        let right = serde_json::to_string(&PersistedRightView::from(config)).unwrap();
        assert!(
            serde_json::from_str::<PersistedLeftView>(&left)
                .unwrap()
                .view_config()
                .absolute_dates()
        );
        assert!(
            serde_json::from_str::<PersistedRightView>(&right)
                .unwrap()
                .view_config()
                .absolute_dates()
        );

        assert!(
            serde_json::from_str::<PersistedLeftView>(&left)
                .unwrap()
                .view_config()
                .exact_sizes()
        );
        assert!(
            serde_json::from_str::<PersistedRightView>(&right)
                .unwrap()
                .view_config()
                .exact_sizes()
        );
        assert_eq!(
            serde_json::from_str::<PersistedLeftView>(&left)
                .unwrap()
                .view_config()
                .metadata_column(),
            SortColumn::Permissions,
        );
        assert_eq!(
            serde_json::from_str::<PersistedRightView>(&right)
                .unwrap()
                .view_config()
                .metadata_column(),
            SortColumn::Permissions,
        );
        assert_eq!(
            serde_json::from_str::<PersistedLeftView>(&left)
                .unwrap()
                .view_config()
                .size_column(),
            SortColumn::Allocated,
        );
        assert_eq!(
            serde_json::from_str::<PersistedRightView>(&right)
                .unwrap()
                .view_config()
                .size_column(),
            SortColumn::Allocated,
        );
        assert!(
            serde_json::from_str::<PersistedLeftView>(&left)
                .unwrap()
                .view_config()
                .hide_name_extensions()
        );
        assert!(
            serde_json::from_str::<PersistedRightView>(&right)
                .unwrap()
                .view_config()
                .hide_name_extensions()
        );
        assert!(
            serde_json::from_str::<PersistedLeftView>(&left)
                .unwrap()
                .view_config()
                .names_only()
        );
        assert!(
            serde_json::from_str::<PersistedRightView>(&right)
                .unwrap()
                .view_config()
                .names_only()
        );
        let mut old: serde_json::Value = serde_json::from_str(&left).unwrap();
        old.as_object_mut().unwrap().remove("left_absolute_dates");
        old.as_object_mut().unwrap().remove("left_exact_sizes");
        old.as_object_mut()
            .unwrap()
            .remove("left_hide_name_extensions");
        old.as_object_mut().unwrap().remove("left_names_only");
        old.as_object_mut().unwrap().remove("left_pinned_metadata");
        old.as_object_mut().unwrap().remove("left_pinned_size");
        let restored = serde_json::from_value::<PersistedLeftView>(old)
            .unwrap()
            .view_config();
        assert!(!restored.absolute_dates());
        assert!(!restored.exact_sizes());
        assert!(!restored.hide_name_extensions());
        assert!(!restored.names_only());
        assert_eq!(restored.metadata_column(), SortColumn::Modified);
        assert_eq!(restored.size_column(), SortColumn::Size);
    }

    #[test]
    fn folder_name_policy_roundtrips_and_legacy_defaults_to_existing_sort() {
        let config = crate::panel::ViewConfig::default()
            .with_folders_first(false)
            .with_folders_by_name(true);
        assert!(config.folders_first());
        let mut left = serde_json::to_value(PersistedLeftView::from(config)).unwrap();
        let mut right = serde_json::to_value(PersistedRightView::from(config)).unwrap();
        assert!(
            serde_json::from_value::<PersistedLeftView>(left.clone())
                .unwrap()
                .view_config()
                .folders_by_name()
        );
        assert!(
            serde_json::from_value::<PersistedRightView>(right.clone())
                .unwrap()
                .view_config()
                .folders_by_name()
        );
        left.as_object_mut().unwrap().remove("left_folders_by_name");
        right
            .as_object_mut()
            .unwrap()
            .remove("right_folders_by_name");
        assert!(
            !serde_json::from_value::<PersistedLeftView>(left)
                .unwrap()
                .view_config()
                .folders_by_name()
        );
        assert!(
            !serde_json::from_value::<PersistedRightView>(right)
                .unwrap()
                .view_config()
                .folders_by_name()
        );
        assert!(!config.with_folders_first(false).folders_by_name());
        assert!(
            !serde_json::from_str::<crate::panel::ViewConfig>("{}")
                .unwrap()
                .folders_by_name()
        );
    }

    #[test]
    fn case_sensitive_sort_persists_for_both_panes_and_legacy_defaults_off() {
        let config = crate::panel::ViewConfig::default().with_case_sensitive_name_sort(true);
        let left = PersistedLeftView::from(config);
        let right = PersistedRightView::from(config);
        let mut left_json = serde_json::to_value(left).unwrap();
        let mut right_json = serde_json::to_value(right).unwrap();
        assert!(
            serde_json::from_value::<PersistedLeftView>(left_json.clone())
                .unwrap()
                .view_config()
                .case_sensitive_name_sort()
        );
        assert!(
            serde_json::from_value::<PersistedRightView>(right_json.clone())
                .unwrap()
                .view_config()
                .case_sensitive_name_sort()
        );
        left_json
            .as_object_mut()
            .unwrap()
            .remove("left_case_sensitive_sort");
        right_json
            .as_object_mut()
            .unwrap()
            .remove("right_case_sensitive_sort");
        assert!(
            !serde_json::from_value::<PersistedLeftView>(left_json)
                .unwrap()
                .view_config()
                .case_sensitive_name_sort()
        );
        assert!(
            !serde_json::from_value::<PersistedRightView>(right_json)
                .unwrap()
                .view_config()
                .case_sensitive_name_sort()
        );
        assert!(
            !serde_json::from_str::<crate::panel::ViewConfig>("{}")
                .unwrap()
                .case_sensitive_name_sort()
        );
    }

    #[test]
    fn tab_session_recovers_records_and_keeps_legacy_active_folders() {
        let session = sample(PathBuf::from("/left"), PathBuf::from("/right"));
        let mut value = serde_json::to_value(session).unwrap();
        value["left_tabs"] = serde_json::json!({"entries":[{"path":"/left"},{"path":false},{"path":"/other"}],"active":2});
        let restored: Session = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(restored.left_tabs.entries.len(), 2);
        assert_eq!(restored.left_tabs.active, 1);
        assert_eq!(restored.left_path, PathBuf::from("/left"));
        value.as_object_mut().unwrap().remove("left_tabs");
        value.as_object_mut().unwrap().remove("right_tabs");
        let legacy: Session = serde_json::from_value(value).unwrap();
        assert!(legacy.left_tabs.entries.is_empty());
        assert!(legacy.right_tabs.entries.is_empty());
    }
    #[test]
    fn window_size_round_trips_and_defaults_when_absent() {
        let s = sample(PathBuf::from("/a"), PathBuf::from("/b"));
        let mut val = serde_json::to_value(&s).unwrap();
        let back: Session = serde_json::from_value(val.clone()).unwrap();
        assert_eq!(back.window_size, Some([1400.0, 900.0]));
        val.as_object_mut().unwrap().remove("window_size");
        let older: Session = serde_json::from_value(val).unwrap();
        assert_eq!(older.window_size, None);
    }

    #[test]
    fn restorable_window_size_clamps_and_rejects_garbage() {
        assert_eq!(restorable_window_size(None), None);
        assert_eq!(
            restorable_window_size(Some([1400.0, 900.0])),
            Some([1400.0, 900.0])
        );
        assert_eq!(
            restorable_window_size(Some([10.0, 1e9])),
            Some([MIN_WINDOW_SIZE[0], MAX_WINDOW_SIDE])
        );
        assert_eq!(restorable_window_size(Some([f32::NAN, 900.0])), None);
        assert_eq!(restorable_window_size(Some([1400.0, f32::INFINITY])), None);
    }

    #[test]
    fn density_defaults_when_absent_from_json() {
        // A session written before per-panel density existed has neither key.
        let s = sample(PathBuf::from("/a"), PathBuf::from("/b"));
        let mut val = serde_json::to_value(&s).unwrap();
        let obj = val.as_object_mut().unwrap();
        obj.remove("left_density");
        obj.remove("right_density");
        let back: Session = serde_json::from_value(val).unwrap();
        let [left, right] = back.view_configs();
        assert_eq!(left.density(), crate::density::Density::Comfortable);
        assert_eq!(right.density(), crate::density::Density::Comfortable);
    }

    #[test]
    fn sort_toggles_default_true_when_absent() {
        // A session written before the sort toggles existed has none of the keys.
        let s = sample(PathBuf::from("/a"), PathBuf::from("/b"));
        let mut val = serde_json::to_value(&s).unwrap();
        let obj = val.as_object_mut().unwrap();
        obj.remove("left_folders_first");
        obj.remove("left_natural_sort");
        obj.remove("right_folders_first");
        obj.remove("right_natural_sort");
        let back: Session = serde_json::from_value(val).unwrap();
        let [left, right] = back.view_configs();
        assert!(left.folders_first());
        assert!(left.natural_name_sort());
        assert!(right.folders_first());
        assert!(right.natural_name_sort());
    }

    #[test]
    fn tree_expansion_persists_shallow_folders_first_and_capped() {
        let mut expanded: std::collections::HashSet<PathBuf> = (0..TREE_EXPANDED_CAP + 10)
            .map(|index| PathBuf::from(format!("/deep/a/f{index}")))
            .collect();
        expanded.insert(PathBuf::from("/deep"));
        expanded.insert(PathBuf::from("/deep/a"));
        let persisted = persisted_tree_expanded(&expanded);
        assert_eq!(persisted.len(), TREE_EXPANDED_CAP);
        assert_eq!(persisted[0], PathBuf::from("/deep"));
        assert_eq!(persisted[1], PathBuf::from("/deep/a"));
        assert_eq!(persisted, persisted_tree_expanded(&expanded));
    }

    #[test]
    fn default_archive_output_round_trips_and_can_be_cleared() {
        let temp = TempDir::new();
        let path = temp.path().join("session.json");
        let persist = crate::persistence::FsPersist::default();
        let mut gate = crate::persistence::StoreGate::missing();
        let mut session = sample(temp.path().into(), temp.path().into());
        let output = temp.path().join("archive output");
        for (chosen, expected) in [
            (Some(output.clone()), Some(output.clone())),
            (None, None),
            (Some(PathBuf::from("relative")), None),
        ] {
            session.default_archive_output = chosen;
            save_at(&persist, &path, &session, &mut gate).unwrap();
            let loaded = load_at(&persist, &path).value.unwrap();
            assert_eq!(loaded.default_archive_output, expected);
        }
    }

    #[test]
    fn recent_archive_outputs_survive_session_reopen_in_recency_order() {
        let temp = TempDir::new();
        let path = temp.path().join("session.json");
        let persist = crate::persistence::FsPersist::default();
        let mut gate = crate::persistence::StoreGate::missing();
        let mut session = sample(temp.path().into(), temp.path().into());
        let expected: std::collections::VecDeque<_> = (0..RECENT_ARCHIVE_OUTPUT_LIMIT)
            .map(|index| temp.path().join(format!("output {index}")))
            .collect();
        session
            .recent_archive_outputs
            .extend([PathBuf::from("relative"), expected[0].clone()]);
        session
            .recent_archive_outputs
            .extend(expected.iter().cloned());
        session
            .recent_archive_outputs
            .push_back(temp.path().join("too old"));

        for folder in expected.iter().rev().chain([&expected[0]]) {
            remember_recent_directory(&mut session.recent_transfer_destinations, folder);
        }
        remember_recent_directory(
            &mut session.recent_transfer_destinations,
            Path::new("relative"),
        );
        session.recent_disk_usage_roots.extend(
            [PathBuf::from("relative"), expected[0].clone()]
                .into_iter()
                .chain(expected.iter().cloned()),
        );

        session.recent_folder_names = ["Проект", "Проект", "../invalid", "Drafts"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        save_at(&persist, &path, &session, &mut gate).unwrap();
        let loaded = load_at(&persist, &path).value.unwrap();
        assert_eq!(loaded.recent_archive_outputs, expected);
        assert_eq!(loaded.recent_transfer_destinations, expected);
        assert_eq!(loaded.recent_disk_usage_roots, expected);
        assert_eq!(loaded.recent_folder_names, ["Проект", "Drafts"]);
    }

    #[test]
    fn archive_copy_preferences_survive_atomic_session_reopen_without_saving_archive_state() {
        use crate::app::archive_dialog::{ContentKeep, ContentKeepOrder};
        let temp = TempDir::new();
        let path = temp.path().join("session.json");
        let persist = crate::persistence::FsPersist::default();
        let mut gate = crate::persistence::StoreGate::missing();
        let mut session = sample(temp.path().into(), temp.path().into());
        let keep = ContentKeep {
            count: 2,
            order: ContentKeepOrder::Newest,
            tie_breakers: vec![ContentKeepOrder::Shallowest],
            protected_glob: "originals/**\n*.bak".into(),
            candidate_globs: "backups/**".into(),
            preferred_globs: "originals/**\nmaster.*".into(),
            modified_before: "2026-01-01".into(),
            protect_basename: true,
            protect_case_sensitive: false,
        };
        session.archive_copy_preferences = keep.saved();
        save_at(&persist, &path, &session, &mut gate).unwrap();
        let loaded = load_at(&persist, &path).value.unwrap();
        assert_eq!(
            ContentKeep::from_saved(&loaded.archive_copy_preferences),
            keep
        );
        assert_eq!(loaded.left_path, session.left_path);
        let mut legacy = serde_json::to_value(&session).unwrap();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("archive_copy_preferences");
        let loaded: Session = serde_json::from_value(legacy).unwrap();
        assert_eq!(
            ContentKeep::from_saved(&loaded.archive_copy_preferences),
            ContentKeep::default()
        );
        for invalid in [
            serde_json::json!({"version":99}),
            serde_json::json!(["invalid"]),
        ] {
            session.archive_copy_preferences = invalid;
            save_at(&persist, &path, &session, &mut gate).unwrap();
            let loaded = load_at(&persist, &path).value.unwrap();
            assert_eq!(
                ContentKeep::from_saved(&loaded.archive_copy_preferences),
                ContentKeep::default()
            );
            assert_eq!(loaded.left_path, session.left_path);
        }
    }

    #[test]
    fn checksum_choices_survive_atomic_reopen_and_old_or_invalid_choices_keep_session() {
        use crate::checksum::{Algorithm, AlgorithmSet, Calculation, Preferences};
        let temp = TempDir::new();
        let path = temp.path().join("session.json");
        let persist = crate::persistence::FsPersist::default();
        let mut gate = crate::persistence::StoreGate::missing();
        let mut session = sample(temp.path().into(), temp.path().into());
        for calculation in [
            Calculation::All,
            Calculation::Selected,
            Calculation::Checked,
        ] {
            for checked in [
                AlgorithmSet::default(),
                AlgorithmSet::from_algorithms([Algorithm::Sha256, Algorithm::Xxh3_64]),
            ] {
                let choices = Preferences {
                    calculation,
                    checked,
                    selected: Algorithm::Xxh3_64,
                };
                session.checksum_preferences = choices.saved();
                save_at(&persist, &path, &session, &mut gate).unwrap();
                let loaded = load_at(&persist, &path).value.unwrap();
                assert_eq!(loaded.left_path, session.left_path);
                assert_eq!(
                    Preferences::from_saved(&loaded.checksum_preferences),
                    choices
                );
                let keys = loaded.checksum_preferences.as_object().unwrap();
                assert_eq!(keys.len(), 4); // no input paths, expected digests or results
            }
        }
        let mut legacy = serde_json::to_value(&session).unwrap();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("checksum_preferences");
        let loaded: Session = serde_json::from_value(legacy).unwrap();
        assert_eq!(
            Preferences::from_saved(&loaded.checksum_preferences),
            Preferences::default()
        );
        for malformed in [
            serde_json::json!({"version":99}),
            serde_json::json!(["unknown"]),
        ] {
            session.checksum_preferences = malformed;
            save_at(&persist, &path, &session, &mut gate).unwrap();
            let loaded = load_at(&persist, &path).value.unwrap();
            assert_eq!(loaded.palette_tick, session.palette_tick);
            assert_eq!(loaded.left_path, session.left_path);
            assert_eq!(
                Preferences::from_saved(&loaded.checksum_preferences),
                Preferences::default()
            );
        }
    }

    #[test]
    fn sync_comparison_profiles_survive_atomic_session_reopen() {
        let temp = TempDir::new();
        let mut profiles = crate::sync_profiles::State::from_saved(serde_json::Value::Null);
        profiles
            .save(
                crate::sync_profiles::Preset {
                    name: "Work".into(),
                    left: temp.path().into(),
                    right: temp.path().into(),
                    policy: crate::sync::SyncPolicy::TwoWay,
                    left_hidden: true,
                    right_hidden: false,
                    compare_contents: true,
                    dry_run: true,
                },
                false,
            )
            .unwrap();
        let mut session = sample(temp.path().into(), temp.path().into());
        session.sync_profiles = profiles.saved();
        let path = temp.path().join("session.json");
        let persist = crate::persistence::FsPersist::default();
        let mut gate = crate::persistence::StoreGate::missing();
        save_at(&persist, &path, &session, &mut gate).unwrap();
        let loaded = load_at(&persist, &path).value.unwrap();
        assert_eq!(
            crate::sync_profiles::State::from_saved(loaded.sync_profiles).entries,
            profiles.entries
        );
    }

    #[test]
    fn custom_theme_survives_atomic_session_reopen() {
        let temp = TempDir::new();
        let mut state = crate::custom_theme::State::default();
        state.seed(crate::theme::ThemeColors::dark());
        state.apply().unwrap();
        let mut session = sample(temp.path().into(), temp.path().into());
        session.custom_theme = state.saved();
        let path = temp.path().join("session.json");
        let persist = crate::persistence::FsPersist::default();
        let mut gate = crate::persistence::StoreGate::missing();
        save_at(&persist, &path, &session, &mut gate).unwrap();
        let loaded = load_at(&persist, &path).value.unwrap();
        assert_eq!(loaded.custom_theme, session.custom_theme);
        let restored = crate::custom_theme::State::from_saved(loaded.custom_theme);
        assert_eq!(
            restored.colors().unwrap().bg_panel,
            crate::theme::ThemeColors::dark().bg_panel
        );
    }

    #[test]
    fn tab_selection_survives_atomic_session_reopen_without_automatic_selection() {
        use crate::command::Command;
        use crate::workspace::{ActivePanel, Workspace};
        let temp = TempDir::new();
        let left = temp.dir("left");
        let right = temp.dir("right");
        let a = left.join("a.txt");
        let b = left.join("b.txt");
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&b, "b").unwrap();
        let mut ws = Workspace::new(left.clone(), right.clone());
        ws.left.refresh();
        ws.left.select_path(a.clone());
        ws.left.select_path(b.clone());
        ws.execute(Command::SaveTabSelection);
        assert!(ws.left.can_restore_tab_selection());
        let mut session = sample(left.clone(), right.clone());
        session.left_tabs = ws.tab_snapshot(ActivePanel::Left);
        session.right_tabs = ws.tab_snapshot(ActivePanel::Right);
        let path = temp.path().join("session.json");
        let persist = crate::persistence::FsPersist::default();
        let mut gate = crate::persistence::StoreGate::missing();
        save_at(&persist, &path, &session, &mut gate).unwrap();
        std::fs::remove_file(&b).unwrap();
        let restored = load_at(&persist, &path).value.unwrap();
        let mut fresh = Workspace::new(left, right);
        fresh.restore_tabs(&restored.left_tabs, &restored.right_tabs);
        assert_eq!(fresh.left.selected_count(), 0);
        fresh.left.refresh();
        assert_eq!(fresh.left.selected_count(), 0);
        fresh.left.set_search_query("no-match");
        fresh.execute(Command::RestoreTabSelection);
        assert!(fresh.left.is_selected(&a));
        assert!(!fresh.left.is_selected(&b));
        assert_eq!(fresh.left.selected_count(), 1);
        fresh.execute(Command::ForgetTabSelection);
        assert!(!fresh.left.can_restore_tab_selection());
        assert_eq!(fresh.left.selected_count(), 1);
    }
    #[test]
    fn custom_shortcuts_round_trip_and_invalid_preferences_preserve_the_session() {
        let temp = TempDir::new();
        let path = temp.path().join("session.json");
        let persist = crate::persistence::FsPersist::default();
        let mut session = sample(temp.path().into(), temp.path().into());
        let raw = serde_json::json!([{"keys":"Alt+G H","command":"Reverse sort order"}]);
        let mut state = crate::keybindings::State::from_saved(raw.clone());
        assert!(state.error.is_none());
        state.apply().unwrap();
        session.custom_shortcuts = state.saved();
        let mut gate = crate::persistence::StoreGate::missing();
        save_at(&persist, &path, &session, &mut gate).unwrap();
        let restored = load_at(&persist, &path).value.unwrap();
        assert_eq!(restored.custom_shortcuts, raw);
        assert!(
            crate::keybindings::State::from_saved(restored.custom_shortcuts)
                .error
                .is_none()
        );
        session.custom_shortcuts = serde_json::json!({"unknown":"future-format"});
        save_at(&persist, &path, &session, &mut gate).unwrap();
        let restored = load_at(&persist, &path).value.unwrap();
        assert_eq!(restored.left_path, temp.path());
        let invalid = crate::keybindings::State::from_saved(restored.custom_shortcuts.clone());
        assert!(invalid.error.is_some());
        assert_eq!(invalid.saved(), restored.custom_shortcuts);
        let mut legacy = serde_json::to_value(&session).unwrap();
        legacy.as_object_mut().unwrap().remove("custom_shortcuts");
        assert!(
            serde_json::from_value::<Session>(legacy)
                .unwrap()
                .custom_shortcuts
                .is_null()
        );
    }
    #[test]
    fn pinned_tabs_survive_atomic_session_reopen_and_respect_launch_override() {
        use crate::workspace::{ActivePanel, Workspace};
        let tmp = crate::testutil::TempDir::new();
        let home = tmp.dir("home");
        let away = tmp.dir("away");
        let mut ws = Workspace::new(home.clone(), home.clone());
        assert!(ws.set_tab_pinned(ActivePanel::Left, 0, true));
        assert!(ws.set_tab_pinned(ActivePanel::Right, 0, true));
        ws.left.navigate_to(away.clone());
        ws.right.navigate_to(away.clone());
        let mut session = sample(away.clone(), away.clone());
        session.left_tabs = ws.tab_snapshot(ActivePanel::Left);
        session.right_tabs = ws.tab_snapshot(ActivePanel::Right);
        let persist = crate::persistence::FsPersist::default();
        let path = tmp.path().join("session.json");
        let mut gate = crate::persistence::StoreGate::missing();
        save_at(&persist, &path, &session, &mut gate).unwrap();
        let restored = load_at(&persist, &path).value.unwrap();
        let mut fresh = Workspace::new(away.clone(), tmp.path().into());
        fresh.restore_tabs(&restored.left_tabs, &restored.right_tabs);
        assert_eq!(fresh.left.current_path, home);
        assert_eq!(fresh.left.tab_pinned_path, Some(home));
        assert!(fresh.left.entries().is_empty());
        assert_eq!(fresh.right.current_path, tmp.path());
        assert!(fresh.right.tab_pinned_path.is_none());
        let mut explicit = Workspace::new(away.clone(), away.clone());
        explicit.restore_tabs_with_launch_overrides(
            &restored.left_tabs,
            &restored.right_tabs,
            [true; 2],
        );
        assert_eq!(explicit.left.current_path, away);
        assert_eq!(explicit.right.current_path, away);
        assert_eq!(explicit.left.tab_pinned_path, fresh.left.tab_pinned_path);
        // Startup may already have sanitized a deleted temporary location.
        // With no explicit launch override, the pinned home still wins.
        std::fs::remove_dir(&away).unwrap();
        let sanitized = restored.sanitized_paths(tmp.path());
        let mut recovered = Workspace::new(sanitized.0, sanitized.1);
        recovered.restore_tabs_with_launch_overrides(
            &restored.left_tabs,
            &restored.right_tabs,
            [false; 2],
        );
        assert_eq!(recovered.left.current_path, fresh.left.current_path);
        assert_eq!(recovered.right.current_path, fresh.left.current_path);
        let mut legacy = serde_json::to_value(&session).unwrap();
        legacy["left_tabs"]["entries"][0]
            .as_object_mut()
            .unwrap()
            .remove("pinned_path");
        legacy["right_tabs"]["entries"][0]["pinned_path"] =
            serde_json::json!({"platform":"alien","path":[47,97]});
        let parsed: Session = serde_json::from_value(legacy).unwrap();
        assert!(parsed.left_tabs.entries[0].pinned_path.is_none());
        assert!(parsed.right_tabs.entries[0].pinned_path.is_none());
    }

    #[test]
    fn closed_tab_histories_survive_atomic_session_save_and_reopen_independently() {
        use crate::panel::BrowserMode;
        use crate::workspace::{ActivePanel, Workspace};
        let temp = crate::testutil::TempDir::new();
        let a = temp.dir("A");
        let b = temp.dir("B");
        let c = temp.dir("C");
        let path = temp.path().join("session.json");
        let persist = crate::persistence::FsPersist::default();
        let mut ws = Workspace::new(temp.path().into(), temp.path().into());
        for (side, folder, title, mode, width) in [
            (ActivePanel::Left, &a, "Alpha", BrowserMode::Miller, 333.0),
            (ActivePanel::Right, &b, "Beta", BrowserMode::Icons, 280.0),
            (ActivePanel::Left, &c, "Gamma", BrowserMode::List, 310.0),
        ] {
            assert!(ws.new_tab(side, Some(folder.clone())));
            let index = ws.active_tab_index(side);
            assert!(ws.set_tab_title(side, index, title));
            assert!(ws.set_tab_full_path_label(side, index, true));
            let panel = if side == ActivePanel::Left {
                &mut ws.left
            } else {
                &mut ws.right
            };
            panel.set_browser_mode(mode);
            panel.resize_miller_column(folder.clone(), width);
            assert!(ws.close_tab(side));
        }
        let mut session = sample(temp.path().into(), temp.path().into());
        session.left_tabs = ws.tab_snapshot(ActivePanel::Left);
        session.right_tabs = ws.tab_snapshot(ActivePanel::Right);
        let mut gate = crate::persistence::StoreGate::missing();
        save_at(&persist, &path, &session, &mut gate).unwrap();
        let restored = load_at(&persist, &path).value.unwrap();
        let mut fresh = Workspace::new(temp.path().into(), temp.path().into());
        fresh.restore_tabs(&restored.left_tabs, &restored.right_tabs);
        assert_eq!(
            fresh.closed_tab_paths(ActivePanel::Left),
            vec![a.clone(), c.clone()]
        );
        assert_eq!(fresh.closed_tab_paths(ActivePanel::Right), vec![b.clone()]);
        assert!(fresh.reopen_closed_tab_at(ActivePanel::Left, 0));
        assert_eq!(fresh.active_tab_index(ActivePanel::Left), 1);
        assert_eq!(fresh.left.current_path, a);
        assert_eq!(fresh.left.tab_title.as_deref(), Some("Alpha"));
        assert!(fresh.left.tab_full_path_label);
        assert_eq!(fresh.left.browser_mode(), BrowserMode::Miller);
        assert_eq!(fresh.left.miller_column_width(&a, 220.0), 333.0);
        assert_eq!(fresh.closed_tab_paths(ActivePanel::Left), vec![c]);
        assert!(fresh.reopen_closed_tab(ActivePanel::Right));
        assert_eq!(fresh.right.current_path, b);
        assert_eq!(fresh.right.browser_mode(), BrowserMode::Icons);
        assert_eq!(fresh.right.tab_title.as_deref(), Some("Beta"));
        assert_eq!(fresh.right.miller_column_width(&b, 220.0), 280.0);
        assert_eq!(fresh.closed_tab_count(ActivePanel::Right), 0);
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_closed_root_is_omitted_without_poisoning_the_session() {
        use crate::workspace::{ActivePanel, Workspace};
        use std::os::unix::ffi::OsStringExt;
        let temp = crate::testutil::TempDir::new();
        let mut ws = Workspace::new(temp.path().into(), temp.path().into());
        assert!(ws.new_tab(ActivePanel::Left, None));
        assert!(ws.close_tab(ActivePanel::Left));
        let mut session = sample(temp.path().into(), temp.path().into());
        session.left_tabs = ws.tab_snapshot(ActivePanel::Left);
        session.left_tabs.closed[0].tab.path =
            PathBuf::from(std::ffi::OsString::from_vec(b"/closed-\xff".to_vec()));
        let filtered = session_for_persistence(&session);
        assert!(filtered.left_tabs.closed.is_empty());
        assert_eq!(filtered.left_tabs.entries, session.left_tabs.entries);
        assert!(serde_json::to_vec(&filtered).is_ok());
        assert_eq!(session.left_tabs.closed.len(), 1);
    }

    #[test]
    fn miller_geometry_survives_atomic_session_file_for_active_and_background_tabs() {
        use crate::workspace::{ActivePanel, Workspace};
        let temp = crate::testutil::TempDir::new();
        let path = temp.path().join("session.json");
        let persist = crate::persistence::FsPersist::default();
        let mut ws = Workspace::new(temp.path().into(), temp.path().into());
        ws.left.resize_miller_column(temp.path().into(), 281.0);
        assert!(ws.new_tab(ActivePanel::Left, None));
        ws.left.resize_miller_column(temp.path().into(), 333.0);
        let mut session = sample(temp.path().into(), temp.path().into());
        session.left_tabs = ws.tab_snapshot(ActivePanel::Left);
        let mut gate = crate::persistence::StoreGate::missing();
        save_at(&persist, &path, &session, &mut gate).unwrap();
        let restored = load_at(&persist, &path).value.unwrap();
        let mut fresh = Workspace::new(temp.path().into(), temp.path().into());
        fresh.restore_tabs(&restored.left_tabs, &restored.right_tabs);
        assert_eq!(fresh.left.miller_column_width(temp.path(), 220.0), 333.0);
        assert!(fresh.select_tab(ActivePanel::Left, 0));
        assert_eq!(fresh.left.miller_column_width(temp.path(), 220.0), 281.0);
    }

    #[test]
    fn rename_presets_survive_atomic_session_save_and_legacy_sessions_default_empty() {
        let temp = crate::testutil::TempDir::new();
        let path = temp.path().join("session.json");
        let persist = crate::persistence::FsPersist::default();
        let mut session = sample(temp.path().into(), temp.path().into());
        let rule = crate::rename::RenameRule {
            prefix: "Фото_".into(),
            name_list: Some("one.jpg\ntwo.jpg".into()),
            numbering: Some(crate::rename::Numbering {
                start: 3,
                step: 2,
                pad: 4,
            }),
            ..Default::default()
        };
        session.rename_presets.add("Photos", rule.clone()).unwrap();
        session.rename_presets.rename("Photos", "Pictures").unwrap();
        session
            .rename_presets
            .duplicate("Pictures", "Backup")
            .unwrap();
        session.rename_presets.set_launch(Some("Pictures")).unwrap();
        assert!(session.rename_presets.sort_names(false));
        let mut gate = crate::persistence::StoreGate::missing();
        save_at(&persist, &path, &session, &mut gate).unwrap();
        let restored = load_at(&persist, &path).value.unwrap();
        assert!(restored.rename_presets.get("Photos").is_none());
        assert_eq!(
            restored
                .rename_presets
                .items()
                .iter()
                .map(|preset| preset.name.as_str())
                .collect::<Vec<_>>(),
            ["Backup", "Pictures"]
        );
        assert_eq!(restored.rename_presets.get("Pictures").unwrap().rule, rule);
        assert_eq!(restored.rename_presets.get("Backup").unwrap().rule, rule);
        assert_eq!(
            restored.rename_presets.launch_preset().unwrap().name,
            "Pictures"
        );
        let mut legacy = serde_json::to_value(&session).unwrap();
        legacy.as_object_mut().unwrap().remove("rename_presets");
        let restored: Session = serde_json::from_value(legacy).unwrap();
        assert!(restored.rename_presets.items().is_empty());
    }

    #[test]
    fn invalid_preset_blocks_session_rewrite_and_preserves_original_bytes() {
        let temp = crate::testutil::TempDir::new();
        let path = temp.path().join("session.json");
        let persist = crate::persistence::FsPersist::default();
        let session = sample(temp.path().into(), temp.path().into());
        let mut value = serde_json::to_value(&session).unwrap();
        value["rename_presets"] = serde_json::json!([{"name":"invalid", "rule":{"numbering":{"start":1,"step":1,"pad":999999999}}}]);
        let bytes = serde_json::to_vec(&value).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let mut loaded = load_at(&persist, &path);
        assert!(loaded.value.is_none());
        assert!(save_at(&persist, &path, &session, &mut loaded.gate).is_err());
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }

    #[test]
    fn recent_order_roundtrips_all_modes_with_paths_and_ranks() {
        let mut session = sample(PathBuf::from("/a"), PathBuf::from("/b"));
        session.recent_paths = vec![PathBuf::from("/project")];
        session.recent_stats.record(&session.recent_paths[0]);
        for order in [
            crate::panel::RecentOrder::Frecency,
            crate::panel::RecentOrder::Chronological,
            crate::panel::RecentOrder::Frequency,
        ] {
            session.recent_order = order;
            let restored: Session =
                serde_json::from_str(&serde_json::to_string(&session).unwrap()).unwrap();
            assert_eq!(restored.recent_order, order);
            assert_eq!(restored.recent_paths, session.recent_paths);
            assert_eq!(restored.recent_stats, session.recent_stats);
        }
    }

    #[test]
    fn saved_result_mask_round_trips_and_defaults_for_older_sessions() {
        let session = sample("/left".into(), "/right".into());
        let mut value = serde_json::to_value(session).unwrap();
        value.as_object_mut().unwrap().remove("saved_result_mask");
        assert!(
            serde_json::from_value::<Session>(value.clone())
                .unwrap()
                .saved_result_mask
                .is_none()
        );
        let preset = serde_json::json!({
            "included": "*.pdf",
            "excluded": "draft-*",
            "case_sensitive": true,
            "target": "Files",
            "field": "RelativePath",
            "mode": "Glob"
        });
        value["saved_result_mask"] = preset.clone();
        let restored: Session = serde_json::from_value(value).unwrap();
        assert!(restored.saved_result_mask.as_ref().unwrap().fits_editor());
        assert_eq!(
            restored.result_mask_presets().get("Saved mask"),
            restored.saved_result_mask.as_ref()
        );
        assert_eq!(
            serde_json::to_value(restored).unwrap()["saved_result_mask"],
            preset
        );

        let mut named = serde_json::to_value(sample("/left".into(), "/right".into())).unwrap();
        named["saved_result_masks"] = serde_json::json!({"Reports": preset, "Invoices": preset});
        let restored: Session = serde_json::from_value(named).unwrap();
        let names: Vec<_> = restored.result_mask_presets().into_keys().collect();
        assert_eq!(names, ["Invoices", "Reports"]);
    }

    #[test]
    fn recent_match_modes_roundtrip_without_losing_order_paths_or_ranks() {
        let mut session = sample(PathBuf::from("/a"), PathBuf::from("/b"));
        session.recent_paths = vec![PathBuf::from("/foo/bar")];
        session.recent_stats.record(&session.recent_paths[0]);
        session.recent_order = crate::panel::RecentOrder::Chronological;
        for mode in [
            crate::panel::RecentMatchMode::Fuzzy,
            crate::panel::RecentMatchMode::OrderedTerms,
        ] {
            session.recent_match_mode = mode;
            let restored: Session =
                serde_json::from_str(&serde_json::to_string(&session).unwrap()).unwrap();
            assert_eq!(restored.recent_match_mode, mode);
            assert_eq!(restored.recent_order, session.recent_order);
            assert_eq!(restored.recent_paths, session.recent_paths);
            assert_eq!(restored.recent_stats, session.recent_stats);
        }
    }

    #[test]
    fn recent_history_defaults_when_absent() {
        let s = sample(PathBuf::from("/a"), PathBuf::from("/b"));
        let mut val = serde_json::to_value(&s).unwrap();
        let obj = val.as_object_mut().unwrap();
        obj.remove("recent_paths");
        obj.remove("recent_stats");
        obj.remove("recent_order");
        obj.remove("recent_match_mode");
        obj.remove("recent_archive_outputs");
        obj.remove("recent_folder_names");
        obj.remove("default_archive_output");
        obj.remove("search_history");
        obj.remove("version_retention");
        obj.remove("name_policy");
        obj.remove("symlink_policy");
        obj.remove("tree_expanded");
        let back: Session = serde_json::from_value(val).unwrap();
        assert!(back.tree_expanded.is_empty());
        assert!(back.recent_paths.is_empty());
        assert!(back.recent_archive_outputs.is_empty());
        assert!(back.recent_folder_names.is_empty());
        assert!(back.default_archive_output.is_none());
        assert_eq!(back.recent_stats, crate::panel::VisitStats::default());
        assert_eq!(back.recent_order, crate::panel::RecentOrder::Frecency);
        assert_eq!(back.recent_match_mode, crate::panel::RecentMatchMode::Fuzzy);
        assert_eq!(back.search_history, crate::search::QueryHistory::default());
        assert_eq!(
            back.version_retention,
            crate::operation::VersionRetentionPolicy::Recent
        );
        assert_eq!(
            back.name_policy,
            crate::filesystem_policy::NamePolicy::default()
        );
        assert_eq!(
            back.symlink_policy,
            crate::filesystem_policy::SymlinkPolicy::Preserve
        );
    }

    #[test]
    fn round_trips_through_json() {
        let mut s = sample(PathBuf::from("/a"), PathBuf::from("/b"));
        s.hide_single_folder_tab_bar = true;
        s.folder_tabs_at_bottom = true;
        s.wrap_folder_tabs = true;
        s.show_tab_close_buttons = true;
        s.keep_pane_focus_on_tab_click = true;
        s.new_tabs_at_end = true;
        s.show_transfer_destination_tabs = true;
        s.select_full_name_on_rename = true;
        let json = serde_json::to_string(&s).unwrap();
        let back: Session = serde_json::from_str(&json).unwrap();
        assert_eq!(s, back);
    }

    #[test]
    fn folder_tab_shortcut_preference_round_trips_and_defaults_to_background() {
        let mut session = sample(PathBuf::from("/a"), PathBuf::from("/b"));
        session.open_folder_shortcut_in_foreground = true;
        let mut encoded = serde_json::to_value(session).unwrap();
        let restored: Session = serde_json::from_value(encoded.clone()).unwrap();
        assert!(restored.open_folder_shortcut_in_foreground);

        encoded
            .as_object_mut()
            .unwrap()
            .remove("open_folder_shortcut_in_foreground");
        let restored: Session = serde_json::from_value(encoded).unwrap();
        assert!(!restored.open_folder_shortcut_in_foreground);
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_paths_do_not_block_the_rest_of_the_session_save() {
        use std::os::unix::ffi::OsStringExt;

        let raw = PathBuf::from(std::ffi::OsString::from_vec(
            b"/serializable-parent/raw\xff".to_vec(),
        ));
        let kept = PathBuf::from("/kept");
        let mut session = sample(raw.clone(), kept.clone());
        session.recent_paths = vec![raw.clone(), kept.clone()];
        session.recent_archive_outputs = [raw.clone(), kept.clone()].into();
        session.recent_stats.record(&raw);
        session.recent_stats.record(&kept);
        session
            .search_history
            .entries
            .push(crate::search::QueryHistoryEntry {
                expression: "name".to_string(),
                mode: crate::query::MatchMode::Exact,
                root: raw.clone(),
                result_limit: None,
                result_count: 0,
                scanned: 0,
                duration_ms: 0,
                last_run: 1,
            });
        session.tree_expanded = vec![raw, kept.clone()];
        assert!(serde_json::to_vec(&session).is_err());

        let persisted = session_for_persistence(&session);

        assert_eq!(persisted.left_path, PathBuf::from("/serializable-parent"));
        assert_eq!(persisted.right_path, kept);
        assert_eq!(persisted.recent_paths, vec![PathBuf::from("/kept")]);
        assert_eq!(
            persisted.recent_archive_outputs,
            std::slice::from_ref(&kept)
        );
        assert_eq!(persisted.recent_stats.uses.len(), 1);
        assert!(persisted.search_history.entries.is_empty());
        assert_eq!(persisted.tree_expanded, vec![PathBuf::from("/kept")]);
        assert!(serde_json::to_vec(&persisted).is_ok());
    }

    #[test]
    fn persisted_panel_views_restore_as_complete_configs() {
        let session = sample(PathBuf::from("/a"), PathBuf::from("/b"));

        let [left, right] = session.view_configs();
        assert_eq!(left.sort_column(), SortColumn::Size);
        assert_eq!(left.sort_order(), SortOrder::Desc);
        assert!(left.show_hidden());
        assert!(left.folders_first());
        assert!(!left.natural_name_sort());
        assert_eq!(left.density(), crate::density::Density::Compact);

        assert_eq!(right.sort_column(), SortColumn::Name);
        assert_eq!(right.sort_order(), SortOrder::Asc);
        assert!(!right.show_hidden());
        assert!(!right.folders_first());
        assert!(right.natural_name_sort());
        assert_eq!(right.density(), crate::density::Density::Spacious);
    }

    #[test]
    fn panel_views_keep_the_legacy_flat_json_schema() {
        let session = sample(PathBuf::from("/a"), PathBuf::from("/b"));
        let value = serde_json::to_value(session).unwrap();
        let object = value.as_object().unwrap();

        for key in [
            "left_sort_col",
            "left_sort_order",
            "left_hidden",
            "left_folders_first",
            "left_natural_sort",
            "left_density",
            "right_sort_col",
            "right_sort_order",
            "right_hidden",
            "right_folders_first",
            "right_natural_sort",
            "right_density",
        ] {
            assert!(object.contains_key(key), "missing legacy key {key}");
        }
        assert!(!object.contains_key("left_view"));
        assert!(!object.contains_key("right_view"));
    }

    #[test]
    fn browser_modes_restore_and_legacy_sessions_default_to_list() {
        let mut session = sample(PathBuf::from("/a"), PathBuf::from("/b"));
        session.left_view = crate::panel::ViewConfig::default()
            .with_mode(crate::panel::BrowserMode::Icons)
            .into();
        let mut value = serde_json::to_value(&session).unwrap();
        let restored: Session = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(
            restored.view_configs()[0].mode(),
            crate::panel::BrowserMode::Icons
        );
        value.as_object_mut().unwrap().remove("left_browser_mode");
        value.as_object_mut().unwrap().remove("right_browser_mode");
        let legacy: Session = serde_json::from_value(value).unwrap();
        assert_eq!(
            legacy.view_configs()[0].mode(),
            crate::panel::BrowserMode::List
        );
        assert_eq!(
            legacy.view_configs()[1].mode(),
            crate::panel::BrowserMode::List
        );
    }

    #[test]
    fn a_session_saved_before_system_theme_keeps_its_fixed_theme() {
        let session = sample(PathBuf::from("/a"), PathBuf::from("/b"));
        let mut value = serde_json::to_value(session).unwrap();
        assert_eq!(value["theme_follow_system"], true);
        value.as_object_mut().unwrap().remove("theme_follow_system");
        let old: Session = serde_json::from_value(value).unwrap();
        assert!(!old.theme_follow_system);
        assert!(old.theme_dark);
    }

    #[test]
    fn sanitized_paths_fall_back_to_home_when_missing() {
        let home = TempDir::new();
        let real = home.dir("Documents");
        let s = sample(real.clone(), PathBuf::from("/no/such/dir/xyz"));
        let (l, r) = s.sanitized_paths(home.path());
        assert_eq!(l, real); // exists -> kept
        assert_eq!(r, home.path()); // missing -> home
    }

    #[test]
    fn sanitized_paths_restore_the_nearest_surviving_ancestor() {
        let home = TempDir::new();
        let projects = home.dir("Projects");
        let s = sample(projects.join("deleted/deeper"), projects.clone());
        let (l, r) = s.sanitized_paths(home.path());
        assert_eq!(l, projects);
        assert_eq!(r, projects);
    }

    #[test]
    fn nearest_surviving_dir_keeps_a_saved_root_but_skips_root_ancestors() {
        let root = std::env::current_dir()
            .unwrap()
            .ancestors()
            .last()
            .unwrap()
            .to_path_buf();
        assert_eq!(nearest_surviving_dir(&root, |_| true), Some(root.clone()));
        let gone = root.join("no-such-dir-xyz");
        let only_root = {
            let root = root.clone();
            move |p: &Path| p == root
        };
        assert_eq!(nearest_surviving_dir(&gone, only_root), None);
    }

    #[test]
    fn sanitized_paths_fall_back_to_home_when_a_probe_hangs() {
        use std::sync::{Arc, Mutex};
        let home = TempDir::new();
        let real = home.dir("Documents");
        let hung = PathBuf::from("/mnt/stale-share");
        let s = sample(hung.clone(), real.clone());
        // The probe for `hung` blocks until the test releases it, like a stat
        // on a dead hard mount.
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let gate = Arc::new(Mutex::new(gate));
        let probe = {
            let hung = hung.clone();
            move |p: &Path| {
                if p == hung {
                    let _ = gate.lock().map(|g| g.recv());
                    return true;
                }
                p.is_dir()
            }
        };
        let started = Instant::now();
        let (l, r) = s.sanitized_paths_with(home.path(), Duration::from_millis(100), probe);
        assert!(started.elapsed() < Duration::from_secs(5), "did not block");
        assert_eq!(l, home.path()); // unanswered -> home
        assert_eq!(r, real); // answered in time -> kept
        drop(release);
    }

    #[test]
    fn strict_session_rejects_partial_payload_and_blocks_automatic_save() {
        let temp = TempDir::new();
        let path = temp.path().join("session.json");
        let session = sample(PathBuf::from("/a"), PathBuf::from("/b"));
        let mut value = serde_json::to_value(&session).unwrap();
        value["ui_scale"] = serde_json::Value::String("large".to_string());
        let original = serde_json::to_vec_pretty(&value).unwrap();
        std::fs::write(&path, &original).unwrap();
        let persist = crate::persistence::FsPersist::default();

        let mut loaded = load_at(&persist, &path);

        assert!(loaded.value.is_none());
        assert_eq!(
            loaded.gate.status(),
            crate::persistence::LoadStatus::Corrupt
        );
        let result = save_at(&persist, &path, &session, &mut loaded.gate);
        assert!(matches!(
            result,
            Err(crate::persistence::JsonSaveError::Blocked(
                crate::persistence::LoadStatus::Corrupt
            ))
        ));
        assert_eq!(std::fs::read(path).unwrap(), original);
    }
}
