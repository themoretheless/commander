//! Responsive disk-usage map and cancellable compressed-tree overview.

use super::*;
use crate::selection_summary::{Kind, kind_of};
use crate::{disk_usage_metric::SizeUnits, panel::FileEntry};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

const ROW_HEIGHT: f32 = 28.0;

fn share_text(share: Option<u128>) -> String {
    share.map_or_else(
        || "—".into(),
        |value| format!("{}%", crate::tree_filter::format_share(value)),
    )
}
/// Height of one wrapped row of the kind legend under the map.
const LEGEND_ROW_HEIGHT: f32 = 20.0;
/// Legend swatch edge, and the gap after each swatch-and-label item.
const LEGEND_SWATCH: f32 = 10.0;
const LEGEND_ITEM_GAP: f32 = 6.0;
/// Below this the tiles are too small to read or click.
const MIN_MAP_SIZE: Vec2 = Vec2::new(120.0, 80.0);

/// The map's size in the space left by the pane, or `None` when the pane is
/// too small to draw a usable map (rather than overflowing it).
fn map_size(available: Vec2) -> Option<Vec2> {
    (available.x >= MIN_MAP_SIZE.x && available.y >= MIN_MAP_SIZE.y).then_some(available)
}

/// Placeholder when the map has nothing to draw. A finished scan has no more
/// items coming, so say why it is empty instead of "yet".
const fn map_empty_message(scan_finished: bool, any_items: bool) -> &'static str {
    match (scan_finished, any_items) {
        (false, _) => "No measured items yet",
        (true, false) => "Folder is empty",
        (true, true) => "Folder holds only empty items",
    }
}

/// Rows the wrapped legend needs for items of `widths` in a `available`-wide
/// pane. Items are packed whole, which never needs fewer rows than egui's
/// per-widget wrapping, so the reserved height is never too small.
fn legend_rows(widths: &[f32], available: f32) -> usize {
    let mut rows = 0;
    let mut used = 0.0;
    for &width in widths {
        if rows == 0 || (used > 0.0 && used + width > available) {
            rows += 1;
            used = 0.0;
        }
        used += width;
    }
    rows
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum MapColorMode {
    #[default]
    Type,
    Age,
    Cleanup,
    Change,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum MapColor {
    Type(Kind),
    Recent,
    LastMonth,
    Older,
    UnknownAge,
    CacheName,
    BuildName,
    ContainsCleanupCandidates,
    OtherContents,
    Increased,
    Decreased,
    Unchanged,
    Uncompared,
}

impl MapColor {
    fn age(time: Option<std::time::SystemTime>, now: std::time::SystemTime) -> Self {
        let Some(time) = time else {
            return Self::UnknownAge;
        };
        let days = now.duration_since(time).unwrap_or_default().as_secs() / 86_400;
        match days {
            0..=6 => Self::Recent,
            7..=29 => Self::LastMonth,
            _ => Self::Older,
        }
    }

    fn cleanup(
        root: &Path,
        entry: Option<&FileEntry>,
        candidates: Option<&BTreeSet<PathBuf>>,
        build_directories: Option<&BTreeSet<PathBuf>>,
    ) -> Self {
        let Some(entry) = entry.filter(|entry| entry.is_dir) else {
            return Self::OtherContents;
        };
        if let Some((_, category)) = cleanup_folder(root, &entry.path, build_directories) {
            return category;
        }
        if candidates
            .and_then(|paths| paths.range(entry.path.clone()..).next())
            .is_some_and(|path| path.starts_with(&entry.path))
        {
            return Self::ContainsCleanupCandidates;
        }
        Self::OtherContents
    }

    fn label(self) -> &'static str {
        match self {
            Self::Type(kind) => kind.label(),
            Self::Recent => "Under 7 days",
            Self::LastMonth => "7–29 days",
            Self::Older => "30+ days",
            Self::UnknownAge => "Unknown date",
            Self::CacheName => "Cache names",
            Self::BuildName => "Project build folders",
            Self::ContainsCleanupCandidates => "Contains candidates",
            Self::OtherContents => "Other contents",
            Self::Increased => "Grew",
            Self::Decreased => "Shrank",
            Self::Unchanged => "Unchanged",
            Self::Uncompared => "No comparison",
        }
    }

    fn rgb(self, dark: bool) -> (u8, u8, u8) {
        match self {
            Self::Type(kind) => crate::file_color::kind_color(kind, dark),
            Self::Recent => (66, 160, 125),
            Self::LastMonth => (77, 124, 174),
            Self::Older => (184, 125, 58),
            Self::UnknownAge => (118, 121, 130),
            Self::CacheName => (203, 112, 54),
            Self::BuildName => (175, 137, 61),
            Self::ContainsCleanupCandidates => (128, 110, 157),
            Self::OtherContents => (106, 111, 123),
            Self::Increased => (197, 105, 66),
            Self::Decreased => (60, 154, 126),
            Self::Unchanged => (96, 124, 157),
            Self::Uncompared => (106, 111, 123),
        }
    }
}

fn cleanup_folder<'a>(
    root: &Path,
    path: &'a Path,
    build_directories: Option<&BTreeSet<PathBuf>>,
) -> Option<(&'a Path, MapColor)> {
    path.ancestors()
        .take_while(|ancestor| *ancestor != root && ancestor.starts_with(root))
        .find_map(|ancestor| {
            let category = match ancestor.file_name()?.to_str()? {
                "node_modules" | "__pycache__" | ".pytest_cache" | ".mypy_cache"
                | ".ruff_cache" | ".cache" => MapColor::CacheName,
                _ if build_directories.is_some_and(|paths| paths.contains(ancestor)) => {
                    MapColor::BuildName
                }
                _ => return None,
            };
            Some((ancestor, category))
        })
}

fn map_legend(tiles: impl IntoIterator<Item = (MapColor, u64)>) -> BTreeMap<MapColor, u128> {
    let mut totals = BTreeMap::new();
    for (color, value) in tiles {
        *totals.entry(color).or_default() += u128::from(value);
    }
    totals
}

impl App {
    fn start_disk_usage_scan(&mut self, ctx: &egui::Context) {
        let Some(state) = self.ui.tools.treemap.as_mut() else {
            return;
        };
        let root = state.initial.dir.clone();
        let count_hard_link_aliases = state.count_hard_link_aliases
            && state.metric != crate::disk_usage_metric::Metric::FileCount;
        let repaint = ctx.clone();
        if state.overview.as_ref().is_some_and(|snapshot| {
            snapshot.metric != state.metric
                || snapshot.progress.skip_hidden_directories != state.skip_hidden_directories
                || snapshot.progress.skip_hidden_files != state.skip_hidden_files
                || snapshot.progress.count_hard_link_aliases != count_hard_link_aliases
                || snapshot.progress.cross_filesystems != state.cross_filesystems
                || snapshot.progress.excluded_directories != state.excluded_directories
                || snapshot.progress.excluded_files != state.excluded_files
                || snapshot.progress.exclusion_patterns != state.exclusion_patterns.lines
                || snapshot.progress.gitignore_patterns != state.exclusion_patterns.uses_gitignore()
                || snapshot.progress.file_types != state.file_types
                || snapshot.progress.modified != state.modified
                || snapshot.progress.file_age != state.file_age
        }) {
            state.overview = None;
            state.tree_filter.invalidate();
        }
        let notify: crate::tree_overview::Notify =
            std::sync::Arc::new(move || repaint.request_repaint());
        state.run = Some(crate::tree_overview::spawn_scoped(
            root.clone(),
            state.metric,
            crate::tree_overview::ScanScope {
                skip_hidden_directories: state.skip_hidden_directories,
                skip_hidden_files: state.skip_hidden_files,
                count_hard_link_aliases,
                cross_filesystems: state.cross_filesystems,
                excluded_directories: state.excluded_directories.clone(),
                excluded_files: state.excluded_files.clone(),
                patterns: state.exclusion_patterns.clone(),
                file_types: state.file_types.clone(),
                modified: state.modified,
                file_age: state.file_age,
            },
            notify,
        ));
        state.map_branches.clear();
        state.map_branch = None;
        state.map_highlight = None;
        state.map_cleanup_paths = None;
        state.live_largest_files = Default::default();
        state.live_smallest_files = Default::default();
        state.live_extensions = Default::default();
        state.progress = crate::tree_overview::ScanProgress {
            directories: 1,
            current: root,
            skip_hidden_directories: state.skip_hidden_directories,
            skip_hidden_files: state.skip_hidden_files,
            count_hard_link_aliases,
            cross_filesystems: state.cross_filesystems,
            excluded_directories: state.excluded_directories.clone(),
            excluded_files: state.excluded_files.clone(),
            exclusion_patterns: state.exclusion_patterns.lines.clone(),
            gitignore_patterns: state.exclusion_patterns.uses_gitignore(),
            file_types: state.file_types.clone(),
            modified: state.modified,
            file_age: state.file_age,
            ..Default::default()
        };
        state.stopping = false;
        state.error = None;
    }

    fn poll_disk_usage_scan(&mut self) {
        let (events, disconnected) = self
            .ui
            .tools
            .treemap
            .as_ref()
            .and_then(|state| state.run.as_ref())
            .map_or_else(Default::default, |run| {
                super::drain_events(|| run.try_recv())
            });
        if let Some(state) = self.ui.tools.treemap.as_mut() {
            for event in events {
                match event {
                    crate::tree_overview::OverviewEvent::Progress(update) => {
                        let crate::tree_overview::OverviewProgress {
                            progress,
                            largest,
                            smallest,
                            extensions,
                        } = *update;
                        state.progress = progress;
                        if let Some(ranking) = largest {
                            state.live_largest_files = ranking;
                        }
                        if let Some(ranking) = smallest {
                            state.live_smallest_files = ranking;
                        }
                        if let Some(extensions) = extensions {
                            state.live_extensions = extensions;
                        }
                    }
                    crate::tree_overview::OverviewEvent::Complete(snapshot) => {
                        if !snapshot.cancelled
                            && !snapshot.inaccessible_paths.contains(&snapshot.root)
                        {
                            crate::session::remember_recent_directory(
                                &mut self.recent_disk_usage_roots,
                                &snapshot.root,
                            );
                        }
                        if state
                            .tree_filter
                            .options
                            .branch
                            .as_ref()
                            .is_some_and(|path| {
                                !snapshot.nodes.iter().any(|node| &node.path == path)
                            })
                        {
                            state.tree_filter.options.branch = None;
                            if state.tree_share == DiskTreeShare::Branch {
                                state.tree_share = DiskTreeShare::Root;
                            }
                        }
                        state.progress = snapshot.progress.clone();
                        state.overview = Some(*snapshot);
                        state.map_cleanup_paths = None;
                        state.live_largest_files = Default::default();
                        state.live_smallest_files = Default::default();
                        state.live_extensions = Default::default();
                        state.tree_filter.invalidate();
                        state.run = None;
                        state.stopping = false;
                    }
                }
            }
            if disconnected && state.run.is_some() {
                state.run = None;
                state.live_largest_files = Default::default();
                state.live_smallest_files = Default::default();
                state.live_extensions = Default::default();
                state.stopping = false;
                state.error = Some("Disk scan stopped before producing a snapshot".to_string());
            }
        }
    }

    pub(crate) fn open_treemap(&mut self, ctx: &egui::Context) {
        let mut initial = self.ws.treemap_snapshot();
        initial.items.retain(|(_, bytes)| *bytes > 0);
        self.open_disk_usage(ctx, initial);
    }

    fn open_disk_usage(&mut self, ctx: &egui::Context, initial: crate::workspace::TreemapSnapshot) {
        self.ui.tools.replace_on(self.ws.active.other());
        self.ui.tools.treemap = Some(DiskUsageState {
            scan_history: ScanHistory::default(),
            scan_folder_input: String::new(),
            recent_disk_usage_query: String::new(),
            disk_usage_favorites_query: String::new(),
            scan_folder_probe: None,
            reuse_folder_scan_filters: false,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            mounted_roots: None,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            mounted_root_query: String::new(),
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            reuse_volume_scan_filters: false,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            mounted_volume_space: Default::default(),
            json_sections: Default::default(),
            json_destination: String::new(),
            saved_summary: None,
            saved_summary_import: Default::default(),
            saved_summary_error: None,
            size_units: SizeUnits::default(),
            map_branches: Vec::new(),
            map_branch: None,
            map_highlight: None,
            map_query: String::new(),
            map_color_mode: Default::default(),
            map_cleanup_paths: None,
            largest_files_limit: crate::tree_overview::LARGEST_FILE_CAP,
            ranked_files_query: String::new(),
            ranked_files_show_modified: false,
            live_largest_files: Default::default(),
            live_smallest_files: Default::default(),
            live_extensions: Default::default(),
            extension_sort: Default::default(),
            extension_query: String::new(),
            file_types: Default::default(),
            modified: Default::default(),
            modified_input: String::new(),
            file_age: Default::default(),
            minimum_age_input: String::new(),
            maximum_age_input: String::new(),
            modified_error: None,
            file_type_include: String::new(),
            file_type_exclude: String::new(),
            file_name_include_regex: String::new(),
            file_name_exclude_regex: String::new(),
            file_min_logical_size: String::new(),
            file_max_logical_size: String::new(),
            file_type_error: None,
            file_types_before_extension_action: None,
            skip_hidden_directories: false,
            skip_hidden_files: false,
            count_hard_link_aliases: false,
            cross_filesystems: false,
            excluded_directories: Default::default(),
            excluded_files: Default::default(),
            exclusion_patterns: Default::default(),
            exclusion_pattern_input: String::new(),
            exclusion_pattern_gitignore: false,
            exclusion_pattern_error: None,
            exclusion_pattern_import: Default::default(),
            metric: Default::default(),
            progress: crate::tree_overview::ScanProgress {
                directories: 1,
                current: initial.dir.clone(),
                ..Default::default()
            },
            initial,
            mode: DiskUsageMode::Map,
            run: None,
            overview: None,
            tree_filter: crate::tree_filter::View::default(),
            tree_minimum_input: String::new(),
            tree_collapse_name: String::new(),
            tree_share: DiskTreeShare::Root,
            tree_show_file_counts: true,
            tree_show_full_paths: false,
            tree_show_share_bars: true,
            tree_show_latest_modified: false,
            tree_show_baseline_change: false,
            tree_cursor: None,
            stopping: false,
            error: None,
        });
        self.start_disk_usage_scan(ctx);
    }

    pub(super) fn poll_disk_usage_export(&mut self, ctx: &egui::Context) {
        use std::sync::mpsc::TryRecvError;
        let Some(receiver) = &self.disk_usage_export_receiver else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("Disk-usage report writer stopped".into()),
        };
        self.disk_usage_export_receiver = None;
        match result {
            Ok(path) => {
                self.toast(
                    ctx,
                    crate::toasts::ToastKind::Success,
                    format!("Saved {}", path.display()),
                    false,
                );
                self.last_disk_usage_export = Some(path);
            }
            Err(error) => self.toast(ctx, crate::toasts::ToastKind::Error, error, false),
        }
    }

    fn save_disk_usage_report(&mut self, ctx: &egui::Context, request: DiskUsageSave) {
        if let Some(error) = self.ws.mutation_block_reason("saving a disk-usage report") {
            self.toast(ctx, crate::toasts::ToastKind::Error, error, false);
            return;
        }
        let DiskUsageSave {
            path,
            numbered,
            report,
        } = request;
        let text = match report {
            Ok(text) => text,
            Err(error) => {
                self.toast(ctx, crate::toasts::ToastKind::Error, error, false);
                return;
            }
        };
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let wake = ctx.clone();
        match std::thread::Builder::new()
            .name("disk-usage-export".into())
            .spawn(move || {
                let result = super::report_export::save_new(&path, text.as_bytes(), numbered)
                    .map_err(|error| format!("Could not save {}: {error}", path.display()));
                let _ = sender.send(result);
                wake.request_repaint();
            }) {
            Ok(_) => self.disk_usage_export_receiver = Some(receiver),
            Err(error) => self.toast(
                ctx,
                crate::toasts::ToastKind::Error,
                error.to_string(),
                false,
            ),
        }
    }

    pub(super) fn handle_disk_scan_history_keys(&mut self, ctx: &egui::Context) -> bool {
        if self.ui.tools.treemap.is_none()
            || self.hex_viewer.is_some()
            || egui::Popup::is_any_open(ctx)
        {
            return false;
        }
        let direction = ctx.input_mut(|input| {
            let mut direction = None;
            input.events.retain(|event| {
                if let Some((pressed, repeat)) = scan_history_shortcut(event) {
                    if !repeat {
                        direction = Some(pressed);
                    }
                    false
                } else {
                    true
                }
            });
            direction
        });
        let Some(direction) = direction else {
            return false;
        };
        self.navigate_scan_history(ctx, direction, 1);
        true
    }

    fn navigate_scan_history(
        &mut self,
        ctx: &egui::Context,
        direction: ScanDirection,
        distance: usize,
    ) {
        let Some(state) = &mut self.ui.tools.treemap else {
            return;
        };
        if state.run.is_some() {
            return;
        }
        match step_scan_history(state, direction, distance) {
            Ok(true) => self.start_disk_usage_scan(ctx),
            Ok(false) => {}
            Err(error) => self.toast(ctx, crate::toasts::ToastKind::Error, error, false),
        }
    }

    pub(crate) fn show_treemap_tool(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let ctx = &ctx;
        let escape_requested =
            self.take_escape_request(crate::accessibility::EscapeRoute::PaneTool);
        if self.ui.tools.treemap.is_none() {
            return;
        }
        if super::ui_state::modal_close_requested(true, escape_requested) {
            self.ui.tools.treemap = None;
            return;
        }
        self.poll_disk_usage_scan();

        let t = self.colors;
        let window_open = true;
        let mut stop = false;
        let mut rescan = false;
        let mut open_path = None;
        let mut scan_target = None;
        let mut history_step = None;
        let mut bookmark_root = None;
        let mut preview_path = None;
        let mut background_folder = None;
        let mut result_action = None;
        let mut copy_report = None;
        let mut save_report = None;
        let saving = self.disk_usage_export_receiver.is_some();
        let mut copy_path = None;
        let workload = &self.workload;
        let last_saved = self.last_disk_usage_export.as_ref();

        {
            let state = self.ui.tools.treemap.as_mut().expect("checked above");
            ui.vertical(|ui| {
                show_disk_usage_header(ui, state, t, &mut stop, &mut rescan, &mut copy_report, (!saving).then_some(&mut save_report));
                ui.horizontal_wrapped(|ui| {
                    scan_target = choose_disk_usage_folder(
                        ui, state, &mut self.recent_disk_usage_roots, &self.ws.bookmarks.items,
                        workload, &self.directory_probe,
                    );
                    #[cfg(any(target_os = "macos", target_os = "linux"))]
                    if let Some(target) = choose_disk_usage_volume(
                        ui, state, &mut background_folder, &mut copy_report,
                        (!saving).then_some(&mut save_report),
                    ) {
                        scan_target = Some(target);
                    }
                    for (direction, label) in [
                        (ScanDirection::Back, "Back"),
                        (ScanDirection::Forward, "Forward"),
                    ] {
                        if let Some(distance) = scan_history_button(ui, state, direction, label) {
                            history_step = Some((direction, distance));
                        }
                    }
                    let parent = state.initial.dir.parent();
                    let scan_parent = ui.add_enabled(
                        parent.is_some() && state.run.is_none(),
                        egui::Button::new("Scan parent folder"),
                    );
                    if let Some(parent) = parent {
                        if scan_parent.clicked() {
                            scan_target = Some((parent.to_path_buf(), true));
                        }
                        scan_parent.on_hover_text(format!(
                            "Scan {} with the current metric and filters.", parent.display(),
                        ));
                    }
                    bookmark_root = bookmark_disk_usage_root(ui, state, &self.ws.bookmarks);
                });
                if state.run.is_none()
                    && let Some(snapshot) = &state.overview
                    && let Some(path) = show_unreadable_paths(ui, snapshot, t, &mut background_folder, &mut copy_path)
                {
                    rescan |= exclude_disk_usage_folder(state, path);
                }
                if let Some(path) = last_saved
                    && ui.button("Show saved report").on_hover_text(path.display().to_string()).clicked()
                {
                    open_path = Some((path.clone(), false));
                }
                if let Some((path, is_dir)) = show_saved_disk_usage_summary(
                    ui, state, workload, &mut copy_report, (!saving).then_some(&mut save_report),
                ) {
                    if is_dir {
                        focus_disk_usage_map(state, &path);
                    } else {
                        open_path = Some((path, false));
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    for metric in [crate::disk_usage_metric::Metric::Logical,crate::disk_usage_metric::Metric::FileAllocation,crate::disk_usage_metric::Metric::FileCount] {
                        let response=ui.add_enabled_ui(state.run.is_none(),|ui|ui.selectable_label(state.metric==metric,metric.label())).inner.on_hover_text("Switching re-scans this captured folder. File allocation sums observed regular-file data blocks, counts hard links once by default, excludes directory/link storage, and is not reclaimable space. File count counts every observed non-directory entry, including zero-length files, symbolic links and hard-link aliases.");
                        #[cfg(any(test,feature="visual-qa"))]
                        ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("disk-usage-metric",metric.key())),response.rect));
                        if response.clicked() && state.metric!=metric {
                            state.metric = metric;
                            state.tree_minimum_input.clear();
                            state.tree_filter.options.minimum = 0;
                            rescan = true;
                        }
                    }
                    if state.metric != crate::disk_usage_metric::Metric::FileCount {
                        egui::ComboBox::from_id_salt("disk-usage-size-units")
                            .selected_text(state.size_units.label())
                            .show_ui(ui, |ui| {
                                for units in SizeUnits::ALL {
                                    ui.selectable_value(&mut state.size_units, units, units.label());
                                }
                            });
                    }
                    rescan |= ui
                        .add_enabled(
                            state.run.is_none(),
                            egui::Checkbox::new(
                                &mut state.skip_hidden_directories,
                                "Skip hidden folders",
                            ),
                        )
                        .on_hover_text("Skip dot-prefixed subfolders and their contents. The scan root is included.")
                        .changed();
                    rescan |= ui.add_enabled(
                        state.run.is_none(),
                        egui::Checkbox::new(&mut state.skip_hidden_files, "Skip hidden files"),
                    ).on_hover_text("Skip non-directory entries whose names begin with a dot.").changed();
                    #[cfg(unix)]
                    {
                        rescan |= ui.add_enabled(
                            state.run.is_none() && state.metric != crate::disk_usage_metric::Metric::FileCount,
                            egui::Checkbox::new(&mut state.count_hard_link_aliases, "Count bytes per hard-link name"),
                        ).on_hover_text("Count the same file's bytes for each hard-link path in the scan.")
                            .on_disabled_hover_text("File count already includes each hard-link name.").changed();
                        rescan |= ui.add_enabled(
                            state.run.is_none(),
                            egui::Checkbox::new(&mut state.cross_filesystems, "Include mounted volumes"),
                        ).on_hover_text("Rescan and include folders on other filesystems.").changed();
                    }
                    rescan |= show_excluded_paths(ui, &state.initial.dir, state.run.is_some(), &mut state.excluded_directories, "folders");
                    rescan |= show_excluded_paths(ui, &state.initial.dir, state.run.is_some(), &mut state.excluded_files, "files");
                    rescan |= show_exclusion_patterns(ui, state, workload);
                    rescan |= show_file_type_filter(ui, state);
                    rescan |= show_modified_filter(ui, state);
                });
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(8.0);

                match state.mode {
                    DiskUsageMode::Map => {
                        if (state.metric != crate::disk_usage_metric::Metric::Logical || state.skip_hidden_directories || state.skip_hidden_files || state.count_hard_link_aliases || state.cross_filesystems || !state.excluded_directories.is_empty() || !state.excluded_files.is_empty() || !state.exclusion_patterns.lines.is_empty() || !state.file_types.is_empty() || !state.modified.is_empty() || !state.file_age.is_empty()) && state.overview.is_none() {ui.label("Waiting for selected measurements");return;}
                        match show_disk_usage_map(ui, state, t, &mut open_path, &mut copy_path) {
                            Some(MapNavigation::Explore(path)) => {
                                if let Some(snapshot) = &state.overview {
                                    state.map_branch = Some(MapBranch::from_snapshot(snapshot, &path));
                                    state.map_branches.push(path);
                                }
                            }
                            Some(MapNavigation::ShowTree(path)) => {
                                state.mode = DiskUsageMode::Tree;
                                state.tree_cursor = Some(path.clone());
                                state.tree_filter.options.branch = Some(path);
                            }
                            Some(MapNavigation::OpenBackground(path)) => background_folder = Some(path),
                            Some(MapNavigation::Action(action)) => result_action = Some(action),
                            Some(MapNavigation::Exclude(path)) => rescan |= exclude_disk_usage_folder(state, path),
                            Some(MapNavigation::ScanFolder(path)) => scan_target = Some((path, true)),
                            None => {}
                        }
                    }
                    DiskUsageMode::Tree => {
                        rescan |= show_tree(
                            ui, state, t, &mut open_path, &mut background_folder, &mut scan_target, &mut result_action,
                            &mut copy_report, &mut copy_path, (!saving).then_some(&mut save_report),
                        );
                    }
                    DiskUsageMode::LargestFiles | DiskUsageMode::SmallestFiles => {
                        show_largest_files(
                            ui,
                            state,
                            &mut open_path,
                            &mut result_action,
                            &mut copy_report,
                            &mut copy_path,
                            (!saving).then_some(&mut save_report),
                        );
                    }
                    DiskUsageMode::Extensions => rescan |= show_extension_usage(ui, state, &mut copy_report, (!saving).then_some(&mut save_report)),
                }
            });
        }

        if super::ui_state::modal_close_requested(window_open, false) {
            self.ui.tools.treemap = None;
            return;
        }
        if let Some((direction, distance)) = history_step {
            self.navigate_scan_history(ctx, direction, distance);
            return;
        }
        if let Some((dir, reuse_filters)) = scan_target {
            let state = self.ui.tools.treemap.as_mut().expect("scan tool is open");
            let previous = ScanLocation::capture(state);
            let changed_root = previous.dir != dir;
            if reuse_filters {
                match retarget_disk_usage_scan(state, dir) {
                    Ok(()) => {
                        if changed_root {
                            state.scan_history.visit(previous);
                        }
                        self.start_disk_usage_scan(ctx);
                    }
                    Err(error) => self.toast(ctx, crate::toasts::ToastKind::Error, error, false),
                }
            } else {
                let mut history = std::mem::take(&mut state.scan_history);
                if changed_root {
                    history.visit(previous);
                }
                self.open_disk_usage(
                    ctx,
                    crate::workspace::TreemapSnapshot {
                        dir,
                        items: Vec::new(),
                    },
                );
                if let Some(state) = &mut self.ui.tools.treemap {
                    state.scan_history = history;
                }
            }
            return;
        }
        if let Some(path) = bookmark_root {
            self.bookmark_folder_location(path, ctx);
        }
        if let Some(request) = save_report {
            self.save_disk_usage_report(ctx, request);
        }
        if let Some((text, label)) = copy_path {
            self.write_clipboard(&text, label, ctx);
        }
        if let Some(report) = copy_report {
            match report {
                Ok(text) => self.write_clipboard(&text, "disk-usage report", ctx),
                Err(error) => self.toast(ctx, crate::toasts::ToastKind::Error, error, false),
            }
        }
        if stop
            && let Some(state) = self.ui.tools.treemap.as_mut()
            && let Some(run) = state.run.as_ref()
        {
            run.cancel();
            state.stopping = true;
        }
        if let Some(path) = background_folder {
            if std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_dir())
                && self.ws.open_background_folders(self.ws.active, vec![path])
            {
                ctx.request_repaint();
            } else {
                self.toast(
                    ctx, crate::toasts::ToastKind::Error,
                    "Could not open a background tab: folder unavailable, tab limit or pending operation",
                    false,
                );
            }
        }
        match result_action {
            Some(DiskUsageAction::RevealInBackground(path)) => {
                if self
                    .ws
                    .reveal_typed_path_in_tab(self.ws.active, path, false)
                {
                    ctx.request_repaint();
                } else {
                    self.toast(
                        ctx, crate::toasts::ToastKind::Error,
                        "Could not open a background tab: file unavailable, tab limit or pending operation",
                        false,
                    );
                }
            }
            Some(DiskUsageAction::OpenInNewTab { path, is_dir }) => {
                let side = self.ws.active;
                let opened = std::fs::symlink_metadata(&path).is_ok_and(|metadata| {
                    if is_dir {
                        metadata.is_dir() && self.ws.new_tab(side, Some(path))
                    } else {
                        metadata.is_file() && self.ws.reveal_typed_path_in_tab(side, path, true)
                    }
                });
                if opened {
                    ctx.request_repaint();
                } else {
                    self.toast(
                        ctx, crate::toasts::ToastKind::Error,
                        "Could not open a new tab: item unavailable, tab limit or pending operation",
                        false,
                    );
                }
            }
            Some(DiskUsageAction::ShowInFilePane { path, is_dir }) => {
                let destination = self.ui.tools.side.map(ActivePanel::other);
                if destination
                    .is_some_and(|side| self.ws.show_disk_usage_result(side, &path, is_dir))
                {
                    ctx.request_repaint();
                } else {
                    self.toast(
                        ctx,
                        crate::toasts::ToastKind::Error,
                        format!("Could not show item in the file pane: {}", path.display()),
                        false,
                    );
                }
            }
            Some(DiskUsageAction::Preview(path)) => preview_path = Some(path),
            Some(DiskUsageAction::Exclude(path)) => {
                if let Some(state) = self.ui.tools.treemap.as_mut()
                    && state.run.is_none()
                    && path != state.initial.dir
                    && path.starts_with(&state.initial.dir)
                    && state.excluded_files.len() < crate::tree_overview::EXCLUDED_FILE_CAP
                {
                    rescan |= std::sync::Arc::make_mut(&mut state.excluded_files).insert(path);
                }
            }
            None => {}
        }
        if rescan {
            self.start_disk_usage_scan(ctx);
        }
        if let Some(path) = preview_path {
            match self.ws.preview_typed_file(self.ws.active, path) {
                Ok(()) => {
                    self.ui.tools.treemap = None;
                    ctx.request_repaint();
                }
                Err(error) => self.toast(ctx, crate::toasts::ToastKind::Error, error, false),
            }
        } else if let Some((path, is_dir)) = open_path {
            if is_dir {
                self.ws.active_panel().navigate_to(path);
            } else {
                self.ws.reveal(&path);
            }
            self.ui.tools.treemap = None;
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[derive(Default)]
pub(super) struct MountedVolumeSpace {
    results: BTreeMap<PathBuf, Option<crate::native_effect::VolumeSpace>>,
    receiver:
        Option<std::sync::mpsc::Receiver<(PathBuf, Option<crate::native_effect::VolumeSpace>)>>,
    sort: VolumeSort,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum VolumeSort {
    #[default]
    Path,
    Available,
    UsedPercent,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl MountedVolumeSpace {
    fn refresh(&mut self, roots: Vec<PathBuf>, ctx: &egui::Context) {
        self.results.clear();
        self.receiver = None;
        if roots.is_empty() {
            return;
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        if std::thread::Builder::new()
            .name("mounted-volume-space".into())
            .spawn(move || {
                for root in roots {
                    let space = crate::native_effect::probe_volume_space(&root);
                    if sender.send((root, space)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
                drop(sender);
                ctx.request_repaint();
            })
            .is_ok()
        {
            self.receiver = Some(receiver);
        }
    }

    fn poll(&mut self) {
        use std::sync::mpsc::TryRecvError;

        let Some(receiver) = &self.receiver else {
            return;
        };
        loop {
            match receiver.try_recv() {
                Ok((root, space)) => {
                    self.results.insert(root, space);
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.receiver = None;
                    return;
                }
            }
        }
    }

    fn sort_roots(&self, roots: &mut [&PathBuf]) {
        if self.sort == VolumeSort::Path || self.receiver.is_some() {
            return;
        }
        roots.sort_unstable_by(|a, b| {
            let space = |root: &PathBuf| self.results.get(root).copied().flatten();
            let order = match (space(a), space(b)) {
                (Some(a), Some(b)) if self.sort == VolumeSort::Available => {
                    b.available_bytes.cmp(&a.available_bytes)
                }
                (Some(a), Some(b)) => {
                    let lhs = u128::from(b.used_bytes) * u128::from(a.total_bytes);
                    let rhs = u128::from(a.used_bytes) * u128::from(b.total_bytes);
                    lhs.cmp(&rhs)
                }
                (a, b) => b.is_some().cmp(&a.is_some()),
            };
            order.then_with(|| a.cmp(b))
        });
    }
}

#[derive(Clone, PartialEq, Eq)]
struct ScanLocation {
    dir: PathBuf,
    excluded_directories: std::sync::Arc<BTreeSet<PathBuf>>,
    excluded_files: std::sync::Arc<BTreeSet<PathBuf>>,
}

impl ScanLocation {
    fn capture(state: &DiskUsageState) -> Self {
        Self {
            dir: state.initial.dir.clone(),
            excluded_directories: state.excluded_directories.clone(),
            excluded_files: state.excluded_files.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScanDirection {
    Back,
    Forward,
}

fn scan_history_shortcut(event: &egui::Event) -> Option<(ScanDirection, bool)> {
    let egui::Event::Key {
        key,
        physical_key,
        pressed: true,
        repeat,
        modifiers,
    } = event
    else {
        return None;
    };
    if *modifiers != egui::Modifiers::ALT {
        return None;
    }
    let direction = match key {
        egui::Key::OpenBracket => ScanDirection::Back,
        egui::Key::CloseBracket => ScanDirection::Forward,
        _ => match physical_key {
            Some(egui::Key::OpenBracket) => ScanDirection::Back,
            Some(egui::Key::CloseBracket) => ScanDirection::Forward,
            _ => return None,
        },
    };
    Some((direction, *repeat))
}

#[derive(Default)]
pub(super) struct ScanHistory {
    back: Vec<ScanLocation>,
    forward: Vec<ScanLocation>,
}

impl ScanHistory {
    fn entries(&self, direction: ScanDirection) -> &[ScanLocation] {
        match direction {
            ScanDirection::Back => &self.back,
            ScanDirection::Forward => &self.forward,
        }
    }

    fn entries_mut(&mut self, direction: ScanDirection) -> &mut Vec<ScanLocation> {
        match direction {
            ScanDirection::Back => &mut self.back,
            ScanDirection::Forward => &mut self.forward,
        }
    }

    fn visit(&mut self, previous: ScanLocation) {
        const HISTORY_LIMIT: usize = 12;
        if self.back.len() == HISTORY_LIMIT {
            self.back.remove(0);
        }
        self.back.push(previous);
        self.forward.clear();
    }
}

fn scan_history_button(
    ui: &mut egui::Ui,
    state: &DiskUsageState,
    direction: ScanDirection,
    label: &str,
) -> Option<usize> {
    let entries = state.scan_history.entries(direction);
    let enabled = !entries.is_empty() && state.run.is_none();
    let mut button = ui.add_enabled(enabled, egui::Button::new(label));
    if let Some(target) = entries.last() {
        let shortcut = match direction {
            ScanDirection::Back => "Alt+[",
            ScanDirection::Forward => "Alt+]",
        };
        button = button.on_hover_text(format!(
            "{} ({shortcut})\nRight-click for scan history",
            target.dir.display(),
        ));
    }
    let key = button.id.with("scan-history");
    type Binding = (PathBuf, Vec<ScanLocation>);
    if button.secondary_clicked() && enabled {
        let binding: Binding = (state.initial.dir.clone(), entries.to_vec());
        ui.ctx().data_mut(|data| data.insert_temp(key, binding));
    }
    let mut distance = button.clicked().then_some(1);
    let popup = egui::Popup::context_menu(&button).show(|ui| {
        let binding = ui.ctx().data(|data| data.get_temp::<Binding>(key));
        let Some((owner, captured)) = binding else {
            ui.close();
            return;
        };
        if !enabled || owner != state.initial.dir || captured != entries {
            ui.close();
            return;
        }
        egui::ScrollArea::vertical()
            .max_height(300.0)
            .show(ui, |ui| {
                for (offset, target) in captured.iter().rev().enumerate() {
                    let path = target.dir.to_string_lossy().escape_debug().to_string();
                    if ui.button(&path).on_hover_text(&path).clicked() {
                        distance = Some(offset + 1);
                        ui.close();
                    }
                }
            });
    });
    if popup.is_none() {
        ui.ctx().data_mut(|data| data.remove::<Binding>(key));
    }
    distance
}

fn step_scan_history(
    state: &mut DiskUsageState,
    direction: ScanDirection,
    distance: usize,
) -> Result<bool, String> {
    let entries = state.scan_history.entries(direction);
    let Some(index) = entries
        .len()
        .checked_sub(distance)
        .filter(|&index| index < entries.len())
    else {
        return Ok(false);
    };
    let target = entries[index].clone();
    let previous = ScanLocation::capture(state);
    retarget_disk_usage_scan(state, target.dir)?;
    state.excluded_directories = target.excluded_directories;
    state.excluded_files = target.excluded_files;
    let crossed = state
        .scan_history
        .entries_mut(direction)
        .split_off(index + 1);
    state.scan_history.entries_mut(direction).pop();
    let opposite = match direction {
        ScanDirection::Back => ScanDirection::Forward,
        ScanDirection::Forward => ScanDirection::Back,
    };
    let opposite_entries = state.scan_history.entries_mut(opposite);
    opposite_entries.push(previous);
    opposite_entries.extend(crossed.into_iter().rev());
    Ok(true)
}

fn retarget_disk_usage_scan(state: &mut DiskUsageState, dir: PathBuf) -> Result<(), String> {
    if dir == state.initial.dir {
        return Ok(());
    }
    let patterns = if state.exclusion_patterns.uses_gitignore() {
        Some(crate::tree_overview::DirectoryPatterns::compile_gitignore(
            &dir,
            &state.exclusion_patterns.lines.join("\n"),
        )?)
    } else {
        None
    };
    let rebase = |paths: &BTreeSet<PathBuf>| {
        paths
            .iter()
            .filter_map(|path| {
                let relative = path.strip_prefix(&state.initial.dir).ok()?;
                (!relative.as_os_str().is_empty()).then(|| dir.join(relative))
            })
            .collect::<BTreeSet<_>>()
    };
    // Overlapping roots keep exact exclusions at their original paths.
    if dir.starts_with(&state.initial.dir) {
        let within_new_root = |paths: &BTreeSet<PathBuf>| {
            paths
                .iter()
                .filter(|path| *path != &dir && path.starts_with(&dir))
                .cloned()
                .collect::<BTreeSet<_>>()
        };
        state.excluded_directories =
            std::sync::Arc::new(within_new_root(&state.excluded_directories));
        state.excluded_files = std::sync::Arc::new(within_new_root(&state.excluded_files));
    } else if !state.initial.dir.starts_with(&dir) {
        state.excluded_directories = std::sync::Arc::new(rebase(&state.excluded_directories));
        state.excluded_files = std::sync::Arc::new(rebase(&state.excluded_files));
    }
    if let Some(patterns) = patterns {
        state.exclusion_patterns = patterns;
    }
    state.exclusion_pattern_import = Default::default();
    state.initial = crate::workspace::TreemapSnapshot {
        dir,
        items: Vec::new(),
    };
    // The captured pre-action file types belong to the old root; restoring
    // them under a new root would swap unrelated filters.
    state.file_types_before_extension_action = None;
    state.scan_folder_input.clear();
    state.scan_folder_probe = None;
    state.overview = None;
    state.saved_summary = None;
    state.saved_summary_import = Default::default();
    state.saved_summary_error = None;
    state.json_destination.clear();
    state.tree_cursor = None;
    state.tree_filter.options.branch = None;
    state.tree_filter.options.collapsed.clear();
    state.tree_filter.invalidate();
    if state.tree_share == DiskTreeShare::Branch {
        state.tree_share = DiskTreeShare::Root;
    }
    Ok(())
}

fn bookmark_disk_usage_root(
    ui: &mut egui::Ui,
    state: &DiskUsageState,
    bookmarks: &crate::bookmarks::Bookmarks,
) -> Option<PathBuf> {
    let root = &state.initial.dir;
    let saved = bookmarks.contains(root);
    let available = state.run.is_none()
        && state.error.is_none()
        && state.overview.as_ref().is_some_and(|snapshot| {
            &snapshot.root == root
                && !snapshot.cancelled
                && !snapshot.inaccessible_paths.contains(root)
        });
    let response = ui
        .add_enabled(
            available && !saved,
            egui::Button::new(if saved {
                "In Favorites"
            } else {
                "Add scan folder to Favorites"
            }),
        )
        .on_hover_text(root.display().to_string());
    #[cfg(test)]
    ui.ctx().data_mut(|data| {
        data.insert_temp(
            egui::Id::new("disk-usage-bookmark-root"),
            (response.rect, response.enabled()),
        );
    });
    response.clicked().then(|| root.clone())
}

fn choose_disk_usage_folder(
    ui: &mut egui::Ui,
    state: &mut DiskUsageState,
    recent: &mut std::collections::VecDeque<PathBuf>,
    bookmarks: &[crate::bookmarks::Bookmark],
    workload: &crate::workload::WorkloadHandle,
    probe_port: &std::sync::Arc<dyn crate::pathname::DirectoryProbePort>,
) -> Option<(PathBuf, bool)> {
    let (_, menu) = egui::containers::menu::MenuButton::new("Scan folder…")
        .config(
            egui::containers::menu::MenuConfig::new()
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside),
        )
        .ui(ui, |ui| {
            let label = ui.label("Folder path");
            let edit = ui
                .add(
                    egui::TextEdit::singleline(&mut state.scan_folder_input)
                        .desired_width(280.0)
                        .char_limit(4096)
                        .hint_text("/path, ~/folder or ./subfolder"),
                )
                .labelled_by(label.id);
            ui.checkbox(
                &mut state.reuse_folder_scan_filters,
                "Reuse current scan filters",
            );
            if let Some(target) = show_bookmarked_scan_roots(
                ui,
                &state.initial.dir,
                bookmarks,
                &mut state.disk_usage_favorites_query,
            ) {
                ui.close();
                return Some((target, state.reuse_folder_scan_filters));
            }
            if let Some(target) = show_recent_disk_usage_roots(
                ui,
                &state.initial.dir,
                recent,
                &mut state.recent_disk_usage_query,
            ) {
                ui.close();
                return Some((target, state.reuse_folder_scan_filters));
            }
            let input = &state.scan_folder_input;
            if input.trim().is_empty() {
                state.scan_folder_probe = None;
                return None;
            }
            let now = ui.input(|input| input.time);
            let probe = state.scan_folder_probe.get_or_insert_with(|| {
                crate::path_probe::PathProbeController::new_at(
                    edit.id.value(),
                    input.clone(),
                    dirs::home_dir().unwrap_or_else(|| state.initial.dir.clone()),
                    state.initial.dir.clone(),
                    now,
                )
            });
            if probe.input() != input {
                probe.replace_input(input, now);
            }
            let ctx = ui.ctx().clone();
            probe.drive(
                now,
                workload,
                std::sync::Arc::clone(probe_port),
                std::sync::Arc::new(move || ctx.request_repaint()),
            );
            if let Some(delay) = probe.repaint_after(now) {
                ui.ctx().request_repaint_after(delay);
            }
            let path = probe.validated_path(input);
            if path.is_none() {
                let message =
                    if matches!(probe.status(), crate::path_probe::ProbeStatus::ValidEntry) {
                        "Choose a directory to scan.".into()
                    } else {
                        probe.status().message()
                    };
                ui.small(message);
            }
            let submit = edit.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if (ui
                .add_enabled(path.is_some(), egui::Button::new("Start scan"))
                .clicked()
                || submit)
                && let Some(path) = path
            {
                ui.close();
                return Some((path.to_path_buf(), state.reuse_folder_scan_filters));
            }
            None
        });
    menu.and_then(|response| response.inner)
}

fn show_bookmarked_scan_roots(
    ui: &mut egui::Ui,
    current: &Path,
    bookmarks: &[crate::bookmarks::Bookmark],
    query: &mut String,
) -> Option<PathBuf> {
    if bookmarks.is_empty() {
        return None;
    }
    ui.label("Favorites");
    let query_changed = disk_usage_path_filter(ui, "Filter favorites", "Name or path", query);
    let normalized = query.trim().to_lowercase();
    let mut matches = bookmarks
        .iter()
        .filter(|bookmark| {
            bookmark.path.is_absolute()
                && (normalized.is_empty()
                    || bookmark.name.to_lowercase().contains(&normalized)
                    || bookmark
                        .path
                        .to_string_lossy()
                        .to_lowercase()
                        .contains(&normalized))
        })
        .peekable();
    if matches.peek().is_none() {
        ui.label("No matching favorites.");
        return None;
    }
    let mut scroll = egui::ScrollArea::vertical()
        .id_salt("disk-usage-favorites")
        .max_height(120.0);
    if query_changed {
        scroll = scroll.vertical_scroll_offset(0.0);
    }
    scroll
        .show(ui, |ui| {
            let mut selected = None;
            for bookmark in matches {
                let response = ui
                    .push_id(&bookmark.path, |ui| {
                        ui.selectable_label(bookmark.path == current, &bookmark.name)
                            .on_hover_text(bookmark.path.display().to_string())
                    })
                    .inner;
                #[cfg(test)]
                ui.ctx().data_mut(|data| {
                    data.insert_temp(
                        egui::Id::new(("disk-usage-favorite", &bookmark.path)),
                        response.rect,
                    );
                });
                if response.clicked() {
                    selected = Some(bookmark.path.clone());
                }
            }
            selected
        })
        .inner
}

fn disk_usage_path_filter(ui: &mut egui::Ui, label: &str, hint: &str, query: &mut String) -> bool {
    ui.horizontal(|ui| {
        let label = ui.label(label);
        let edit = ui
            .add(
                egui::TextEdit::singleline(query)
                    .desired_width(150.0)
                    .char_limit(256)
                    .hint_text(hint),
            )
            .labelled_by(label.id);
        let clear = ui.add_enabled(!query.is_empty(), egui::Button::new("Clear"));
        if clear.clicked() {
            query.clear();
            edit.request_focus();
        }
        edit.changed() || clear.clicked()
    })
    .inner
}

fn show_recent_disk_usage_roots(
    ui: &mut egui::Ui,
    current: &Path,
    recent: &mut std::collections::VecDeque<PathBuf>,
    query: &mut String,
) -> Option<PathBuf> {
    if recent.is_empty() {
        return None;
    }
    ui.horizontal_wrapped(|ui| {
        ui.label("Recent scans");
        if ui
            .button("Clear history")
            .on_hover_text("Clear all recent scans.")
            .clicked()
        {
            recent.clear();
            query.clear();
        }
    });
    if recent.is_empty() {
        return None;
    }
    let query_changed = disk_usage_path_filter(ui, "Filter history", "Part of a path", query);
    let normalized = query.trim().to_lowercase();
    let matches: Vec<_> = recent
        .iter()
        .filter(|root| {
            normalized.is_empty() || root.to_string_lossy().to_lowercase().contains(&normalized)
        })
        .collect();
    if matches.is_empty() {
        ui.label("No matching recent scans.");
        return None;
    }
    let mut target = None;
    let mut forget = None;
    let mut scroll = egui::ScrollArea::vertical().max_height(150.0);
    if query_changed {
        scroll = scroll.vertical_scroll_offset(0.0);
    }
    scroll.show(ui, |ui| {
        for root in matches {
            ui.push_id(root, |ui| {
                ui.horizontal(|ui| {
                    let button = ui
                        .button("Forget")
                        .on_hover_text("Remove this folder from scan history.");
                    button.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::WidgetType::Button,
                            true,
                            format!("Forget {}", root.display()),
                        )
                    });
                    #[cfg(test)]
                    ui.ctx().data_mut(|data| {
                        data.insert_temp(
                            egui::Id::new(("disk-usage-forget-recent", root)),
                            button.rect,
                        );
                    });
                    if button.clicked() {
                        forget = Some(root.clone());
                    }
                    if ui
                        .selectable_label(root == current, root.to_string_lossy())
                        .clicked()
                    {
                        target = Some(root.clone());
                    }
                });
            });
        }
    });
    if let Some(path) = forget {
        recent.retain(|root| root != &path);
    }
    target
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn choose_disk_usage_volume(
    ui: &mut egui::Ui,
    state: &mut DiskUsageState,
    background_folder: &mut Option<PathBuf>,
    copy_report: &mut Option<Result<String, String>>,
    save_report: Option<&mut Option<DiskUsageSave>>,
) -> Option<(PathBuf, bool)> {
    let mut selected = None;
    let (menu, _) = egui::containers::menu::MenuButton::new("Scan mounted volume")
        .config(egui::containers::menu::MenuConfig::new()
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside))
        .ui(ui, |ui| {
        let refresh = ui.button("Refresh volumes").clicked();
        if state.mounted_roots.is_none() || refresh {
            let roots = crate::native_effect::mounted_roots();
            state.mounted_volume_space.refresh(roots.keys().cloned().collect(), ui.ctx());
            state.mounted_roots = Some(roots);
        }
        state.mounted_volume_space.poll();
        let Some(roots) = state.mounted_roots.as_ref() else { return };
        if roots.is_empty() {
            ui.label("No mounted volumes available.");
            return;
        }
        ui.checkbox(&mut state.reuse_volume_scan_filters, "Reuse current scan filters")
            .on_hover_text("Keep the metric and filters. Exact exclusions use the same relative paths on the new volume.");
        let (query_changed, submit) = ui.horizontal(|ui| {
            let label = ui.label("Filter volumes");
            let search = ui.add(
                egui::TextEdit::singleline(&mut state.mounted_root_query)
                    .desired_width(160.0)
                    .char_limit(256)
                    .hint_text("Path, source or filesystem"),
            ).labelled_by(label.id);
            let submit = search.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            let clear = ui.add_enabled(!state.mounted_root_query.is_empty(), egui::Button::new("Clear"));
            if clear.clicked() {
                state.mounted_root_query.clear();
                search.request_focus();
            }
            (search.changed() || clear.clicked(), submit)
        }).inner;
        let sort_changed = ui.horizontal_wrapped(|ui| {
            ui.label("Sort by");
            let previous = state.mounted_volume_space.sort;
            for (sort, label) in [
                (VolumeSort::Path, "Path"),
                (VolumeSort::Available, "Available"),
                (VolumeSort::UsedPercent, "Used %"),
            ] {
                ui.selectable_value(&mut state.mounted_volume_space.sort, sort, label);
            }
            previous != state.mounted_volume_space.sort
        }).inner;
        if state.mounted_volume_space.receiver.is_some() && state.mounted_volume_space.sort != VolumeSort::Path {
            ui.small("Sorting after capacity checks finish.");
        }
        let mut matches = matching_volume_roots(roots, &state.mounted_root_query);
        state.mounted_volume_space.sort_roots(&mut matches);
        if matches.is_empty() {
            ui.label("No matching mounted volumes.");
        }
        ui.horizontal_wrapped(|ui| {
            let report = || crate::disk_usage_export::mounted_volumes_csv(
                &matches, roots, &state.mounted_volume_space.results,
                state.mounted_volume_space.receiver.is_some(),
            );
            if ui.add_enabled(!matches.is_empty(), egui::Button::new("Copy volume CSV")).clicked() {
                *copy_report = Some(report());
            }
            if let Some(save_report) = save_report
                && ui.add_enabled(!matches.is_empty(), egui::Button::new("Save volume CSV"))
                    .on_hover_text("Save into the current scan folder.").clicked()
            {
                *save_report = Some(DiskUsageSave {
                    path: state.initial.dir.join("mounted-volumes.csv"),
                    numbered: true,
                    report: report(),
                });
            }
        });
        if submit && !state.mounted_root_query.trim().is_empty() && let [root] = matches.as_slice() {
            selected = Some((*root).clone());
            ui.close();
            return;
        }
        let mut scroll = egui::ScrollArea::vertical().max_height(260.0);
        if query_changed || sort_changed {
            scroll = scroll.vertical_scroll_offset(0.0);
        }
        scroll.show(ui, |ui| {
            for root in matches {
                let response = ui.push_id(root, |ui| {
                    let path = root.to_string_lossy();
                    let filesystem = &roots[root];
                    let mut label = path.into_owned();
                    if !filesystem.name.is_empty() {
                        label.push_str(" · ");
                        label.push_str(&filesystem.name);
                    }
                    if filesystem.read_only {
                        label.push_str(" · Read-only");
                    }
                    let response = ui.horizontal(|ui| {
                        let open = ui.button("Open tab").on_hover_text("Open this volume in a background tab.");
                        let response = ui.selectable_label(root == &state.initial.dir, label);
                        #[cfg(test)]
                        ui.ctx().data_mut(|data| {
                            data.insert_temp(egui::Id::new(("disk-volume-scan", root)), response.rect);
                            data.insert_temp(egui::Id::new(("disk-volume-open-tab", root)), open.rect);
                        });
                        if open.clicked() || response.middle_clicked() {
                            *background_folder = Some(root.clone());
                        }
                        response
                    }).inner;
                    if !filesystem.source.is_empty() {
                        ui.add(egui::Label::new(&filesystem.source).truncate())
                            .on_hover_text(&filesystem.source);
                    }
                    match state.mounted_volume_space.results.get(root) {
                        Some(Some(space)) => {
                            let bytes = |value| crate::disk_usage_metric::Metric::Logical
                                .text(value, Default::default(), state.size_units);
                            let used = crate::tree_filter::share_tenths(space.used_bytes, space.total_bytes);
                            ui.small(format!(
                                "{} available of {} · {} used",
                                bytes(space.available_bytes), bytes(space.total_bytes), share_text(used),
                            ));
                        }
                        None if state.mounted_volume_space.receiver.is_some() => {
                            ui.small("Reading capacity…");
                        }
                        _ => {
                            ui.small("Capacity unavailable");
                        }
                    }
                    response
                }).inner;
                if response.clicked() {
                    selected = Some(root.clone());
                    ui.close();
                }
            }
        });
    });
    #[cfg(test)]
    ui.ctx().data_mut(|data| {
        data.insert_temp(egui::Id::new("disk-volume-menu"), menu.rect);
    });
    #[cfg(not(test))]
    let _ = menu;
    selected.map(|dir| (dir, state.reuse_volume_scan_filters))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn matching_volume_roots<'a>(
    roots: &'a BTreeMap<PathBuf, crate::native_effect::MountedFilesystem>,
    query: &str,
) -> Vec<&'a PathBuf> {
    let query = query.trim().to_lowercase();
    roots
        .iter()
        .filter_map(|(root, filesystem)| {
            (query.is_empty()
                || root.to_string_lossy().to_lowercase().contains(&query)
                || filesystem.name.to_lowercase().contains(&query)
                || filesystem.source.to_lowercase().contains(&query)
                || (filesystem.read_only && "read-only".contains(&query)))
            .then_some(root)
        })
        .collect()
}

fn disk_usage_change_label(
    metric: crate::disk_usage_metric::Metric,
    units: SizeUnits,
    change: i128,
) -> String {
    let sign = if change > 0 {
        "+"
    } else if change < 0 {
        "−"
    } else {
        ""
    };
    let magnitude = metric.text(change.unsigned_abs() as u64, Default::default(), units);
    format!("{sign}{magnitude}")
}

fn show_saved_disk_usage_summary(
    ui: &mut egui::Ui,
    state: &mut DiskUsageState,
    workload: &crate::workload::WorkloadHandle,
    copy_report: &mut Option<Result<String, String>>,
    mut save_report: Option<&mut Option<DiskUsageSave>>,
) -> Option<(PathBuf, bool)> {
    let mut open = None;
    let summary = egui::CollapsingHeader::new("Saved scan summary")
        .id_salt("disk-usage-saved-summary")
        .show(ui, |ui| {
            if let Some(text) = state.saved_summary_import.disk_usage_report_controls(
                ui,
                workload,
                &state.initial.dir,
            ) {
                match crate::disk_usage_export::SavedSummary::parse(&text) {
                    Ok(summary) => {
                        state.saved_summary = Some(summary);
                        state.saved_summary_error = None;
                    }
                    Err(error) => state.saved_summary_error = Some(error),
                }
            }
            let current = state
                .overview
                .as_ref()
                .filter(|_| state.run.is_none() && state.error.is_none());
            if ui
                .add_enabled(
                    !state.saved_summary_import.is_loading()
                        && current.is_some_and(|snapshot| snapshot.measurement_complete()),
                    egui::Button::new("Use current scan as baseline"),
                )
                .on_hover_text(
                    "Keep the current totals and map items for comparison after a rescan.",
                )
                .on_disabled_hover_text("Available after scanning and report loading finish.")
                .clicked()
                && let Some(snapshot) = current
            {
                match crate::disk_usage_export::SavedSummary::capture(snapshot) {
                    Ok(baseline) => {
                        state.saved_summary = Some(baseline);
                        state.saved_summary_error = None;
                    }
                    Err(error) => state.saved_summary_error = Some(error),
                }
            }
            if let Some(error) = &state.saved_summary_error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            if let Some(report) = &state.saved_summary {
                ui.add(egui::Label::new(report.root.to_string_lossy()).truncate())
                    .on_hover_text(report.root.display().to_string());
                let measurement = crate::disk_usage_metric::Measurement {
                    unknown: usize::from(!report.summary.measurement_complete),
                    ..Default::default()
                };
                ui.label(format!(
                    "{} · {} · {} folders · {} files",
                    report.metric.label(),
                    report
                        .metric
                        .text(report.summary.known_value, measurement, state.size_units),
                    report.summary.directories,
                    report.summary.files,
                ));
                ui.small(format!(
                    "{} · {} unreadable paths",
                    if report.status.cancelled {
                        "Stopped"
                    } else {
                        "Finished"
                    },
                    report.status.inaccessible_count,
                ));
                if let Some(save_report) = save_report.as_deref_mut() {
                    ui.menu_button("Save baseline JSON", |ui| {
                        for (include_directories, label) in
                            [(true, "Include directory tree"), (false, "Totals and map")]
                        {
                            if ui.button(label).clicked() {
                                *save_report = Some(DiskUsageSave {
                                    path: state.initial.dir.join("disk-usage-baseline.json"),
                                    numbered: true,
                                    report: report.baseline_json(include_directories),
                                });
                                ui.close();
                            }
                        }
                    });
                }
                if let Some(current) = current {
                    match report.change_from(current) {
                        Ok(change) => {
                            let change =
                                disk_usage_change_label(report.metric, state.size_units, change);
                            ui.label(format!("Change since saved scan: {change}"));
                            ui.horizontal_wrapped(|ui| {
                                if ui.button("Copy comparison CSV").clicked() {
                                    *copy_report = Some(report.comparison_csv(current));
                                }
                                if let Some(save_report) = save_report
                                    && ui.button("Save comparison CSV").clicked()
                                {
                                    *save_report = Some(DiskUsageSave {
                                        path: current.root.join("disk-usage-comparison.csv"),
                                        numbered: true,
                                        report: report.comparison_csv(current),
                                    });
                                }
                            });
                            if let Some((changes, limited)) = report.top_level_changes(current)
                                && !changes.is_empty()
                            {
                                ui.collapsing("Largest top-level changes", |ui| {
                                    if limited {
                                        ui.small("Showing only paths retained in both maps.");
                                    }
                                    for change in changes.into_iter().take(10) {
                                        let path = change.path;
                                        let label = disk_usage_change_label(
                                            report.metric,
                                            state.size_units,
                                            change.difference(),
                                        );
                                        let name = path
                                            .file_name()
                                            .unwrap_or(path.as_os_str())
                                            .to_string_lossy();
                                        let caption = format!("{label} · {name}");
                                        if let Some((entry, _)) = current
                                            .top_level
                                            .iter()
                                            .find(|(entry, _)| entry.path == path)
                                        {
                                            let action = if entry.is_dir {
                                                "Explore on Map"
                                            } else {
                                                "Show in panel"
                                            };
                                            if ui
                                                .add(egui::Button::new(caption).truncate())
                                                .on_hover_text(format!(
                                                    "{action} · {}",
                                                    path.display()
                                                ))
                                                .clicked()
                                            {
                                                open = Some((entry.path.clone(), entry.is_dir));
                                            }
                                        } else {
                                            ui.add(egui::Label::new(caption).truncate())
                                                .on_hover_text(format!(
                                                    "Absent from the current scan · {}",
                                                    path.display()
                                                ));
                                        }
                                    }
                                });
                            }
                        }
                        Err(reason) => {
                            ui.small(reason);
                        }
                    }
                }
                if ui.button("Clear saved summary").clicked() {
                    state.saved_summary = None;
                }
            }
        });
    if open.as_ref().is_some_and(|(_, is_dir)| *is_dir) {
        let mut header = egui::collapsing_header::CollapsingState::load_with_default_open(
            ui.ctx(),
            summary.header_response.id,
            false,
        );
        header.set_open(false);
        header.store(ui.ctx());
        ui.ctx().request_repaint();
    }
    open
}

struct DiskUsageSave {
    path: PathBuf,
    numbered: bool,
    report: Result<String, String>,
}

fn show_disk_usage_header(
    ui: &mut egui::Ui,
    state: &mut DiskUsageState,
    t: crate::theme::ThemeColors,
    stop: &mut bool,
    rescan: &mut bool,
    copy_report: &mut Option<Result<String, String>>,
    save_report: Option<&mut Option<DiskUsageSave>>,
) {
    ui.horizontal(|ui| {
        let title_width = (ui.available_width() - 270.0).max(80.0);
        ui.vertical(|ui| {
            ui.set_width(title_width);
            ui.label(
                egui::RichText::new("Disk usage")
                    .size(13.0)
                    .strong()
                    .color(t.text_primary),
            );
            ui.add(
                egui::Label::new(
                    egui::RichText::new(state.initial.dir.display().to_string())
                        .size(10.0)
                        .color(t.text_muted),
                )
                .truncate(),
            )
            .on_hover_text(state.initial.dir.display().to_string());
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if state.run.is_some() {
                if ui
                    .add_enabled(!state.stopping, egui::Button::new("Stop"))
                    .clicked()
                {
                    *stop = true;
                }
            } else {
                let response = ui.button("Rescan");
                #[cfg(any(test, feature = "visual-qa"))]
                ui.ctx().data_mut(|data| {
                    data.insert_temp(egui::Id::new("disk-usage-rescan"), response.rect)
                });
                *rescan |= response.clicked();
            }
            for (mode, label) in [
                (DiskUsageMode::LargestFiles, "Largest files"),
                (DiskUsageMode::SmallestFiles, "Smallest files"),
                (DiskUsageMode::Extensions, "By extension"),
                (DiskUsageMode::Tree, "Tree"),
                (DiskUsageMode::Map, "Map"),
            ] {
                let response = ui.selectable_value(&mut state.mode, mode, label);
                #[cfg(any(test, feature = "visual-qa"))]
                ui.ctx().data_mut(|data| {
                    data.insert_temp(egui::Id::new(("disk-usage-mode", label)), response.rect)
                });
                #[cfg(not(any(test, feature = "visual-qa")))]
                let _ = response;
            }
        });
    });

    let status = if state.run.is_some() {
        let action = if state.stopping {
            "Stopping"
        } else {
            "Scanning"
        };
        let mut status = format!(
            "{action} {} entries | {} folders | {}",
            state.progress.entries,
            state.progress.directories,
            state.metric.text(
                state.progress.bytes,
                state.progress.measurement,
                state.size_units
            )
        );
        if !state.progress.elapsed.is_zero() {
            use std::fmt::Write as _;

            let seconds = state.progress.elapsed.as_secs_f64();
            let rate = state.progress.entries as f64 / seconds;
            let _ = write!(status, " | {seconds:.1}s | {rate:.0} entries/s avg");
        }
        status
    } else if let Some(snapshot) = &state.overview {
        let action = if snapshot.cancelled {
            "Stopped"
        } else {
            "Complete"
        };
        format!(
            "{action} | {} folders | {} files | {} | {:.1}s",
            snapshot.progress.directories,
            snapshot.progress.files,
            snapshot.metric.text(
                snapshot.progress.bytes,
                snapshot.progress.measurement,
                state.size_units
            ),
            snapshot.elapsed.as_secs_f32()
        )
    } else {
        "Waiting to scan".to_string()
    };
    let measurement = state
        .overview
        .as_ref()
        .filter(|_| state.run.is_none())
        .map_or(state.progress.measurement, |s| s.progress.measurement);
    let metric_label = if state.run.is_some() {
        state.metric.label()
    } else {
        state
            .overview
            .as_ref()
            .map_or(state.metric, |s| s.metric)
            .label()
    };
    let known = if state.run.is_some()
        || state
            .overview
            .as_ref()
            .is_some_and(|s| !s.measurement_complete())
    {
        "Known subtotal · "
    } else {
        ""
    };
    ui.small(format!(
        "{known}{metric_label} · {} unavailable measurements{}",
        measurement.unknown,
        if measurement.overflowed {
            " · measured total overflowed"
        } else {
            ""
        }
    ));
    if state.progress.skipped_mounts > 0 {
        ui.small(format!(
            "{} mount points skipped",
            state.progress.skipped_mounts
        ));
    }
    if state.progress.skip_hidden_directories {
        ui.small(format!(
            "{} hidden folders skipped",
            state.progress.skipped_hidden_directories,
        ));
    }
    if state.progress.skip_hidden_files {
        ui.small(format!(
            "{} hidden files skipped",
            state.progress.skipped_hidden_files
        ));
    }
    if let Some(space) = state.progress.root_volume_space {
        let bytes = |value| {
            crate::disk_usage_metric::Metric::Logical.text(
                value,
                Default::default(),
                state.size_units,
            )
        };
        ui.small(format!(
            "Root volume · {} available of {}",
            bytes(space.available_bytes),
            bytes(space.total_bytes),
        ))
        .on_hover_text(
            "Capacity of the filesystem containing the scan root at the start of the scan.",
        );
        let used = crate::tree_filter::share_tenths(space.used_bytes, space.total_bytes);
        ui.add(
            egui::ProgressBar::new(used.unwrap_or(0) as f32 / 1000.0)
                .desired_width(150.0)
                .text(format!("{} used", share_text(used))),
        )
        .on_hover_text(format!(
            "{} used · {} free but unavailable to this process",
            bytes(space.used_bytes),
            bytes(space.reserved_free_bytes),
        ));
    }
    if state.progress.count_hard_link_aliases {
        ui.small("Byte totals count each hard-link name.");
    }
    if state.progress.hard_link_aliases > 0 {
        let contribution = if state.progress.count_hard_link_aliases {
            "included"
        } else {
            "deduplicated"
        };
        ui.small(format!(
            "{} additional hard-link paths · {} {contribution}",
            state.progress.hard_link_aliases,
            state.metric.text(
                state.progress.hard_link_alias_bytes,
                state.progress.hard_link_alias_measurement,
                state.size_units,
            ),
        ))
        .on_hover_text("Additional names for the same file observed within this scan.");
    }
    if !state.progress.excluded_directories.is_empty() {
        ui.small(format!(
            "{} excluded folders skipped",
            state.progress.skipped_excluded_directories,
        ));
    }
    if !state.progress.excluded_files.is_empty() {
        ui.small(format!(
            "{} explicitly excluded files skipped",
            state.progress.skipped_excluded_files
        ));
    }
    if !state.progress.exclusion_patterns.is_empty() {
        ui.small(format!(
            "{} folders skipped by pattern",
            state.progress.skipped_pattern_directories
        ));
    }
    if state.progress.skipped_file_types > 0 {
        ui.small(format!(
            "{} entries skipped by file type",
            state.progress.skipped_file_types
        ));
    }
    if state.progress.skipped_file_size > 0 {
        ui.small(format!(
            "{} entries skipped by logical size",
            state.progress.skipped_file_size
        ));
    }
    if !state.progress.modified.is_empty() || !state.progress.file_age.is_empty() {
        ui.small(format!(
            "{} entries outside the modification-time filters · {} unavailable timestamps",
            state.progress.skipped_modified, state.progress.unknown_modified,
        ));
    }
    let status_label = ui.label(egui::RichText::new(status).size(10.0).color(t.text_muted));
    // Announce when the scan finishes or stops; while it runs the counts
    // change every frame, so the region stays quiet.
    let scanning = state.run.is_some();
    ui.ctx().accesskit_node_builder(status_label.id, |node| {
        node.set_role(egui::accesskit::Role::Status);
        node.set_live(if scanning {
            egui::accesskit::Live::Off
        } else {
            egui::accesskit::Live::Polite
        });
    });

    ui.horizontal_wrapped(|ui| {
        let copy = ui.add_enabled(state.run.is_none() && state.error.is_none() && state.overview.is_some(), egui::Button::new("Copy scan JSON"))
            .on_hover_text("Copy the retained full scan model: root totals, map items, compressed directories and partial-scan flags. Independent of the tree filter; not a raw file inventory. Up to 1 MiB, no extra reads.");
        #[cfg(any(test, feature = "visual-qa"))]
        ui.ctx()
            .data_mut(|data| data.insert_temp(egui::Id::new("disk-usage-copy-json"), copy.rect));
        if copy.clicked()
            && let Some(snapshot) = &state.overview
        {
            *copy_report = Some(crate::disk_usage_export::snapshot_json(snapshot));
        }
        let summary = ui.add_enabled(
            state.run.is_none() && state.error.is_none() && state.overview.is_some(),
            egui::Button::new("Copy summary JSON"),
        ).on_hover_text("Copy scan totals, filters and status as JSON.");
        if summary.clicked() && let Some(snapshot) = &state.overview {
            *copy_report = Some(crate::disk_usage_export::summary_json(snapshot));
        }
        ui.add_enabled_ui(state.run.is_none() && state.error.is_none() && state.overview.is_some(), |ui| {
            ui.menu_button("JSON sections", |ui| {
                let sections = &mut state.json_sections;
                ui.checkbox(&mut sections.directories, "Directory tree");
                ui.checkbox(&mut sections.map, "Map items");
                ui.checkbox(&mut sections.largest_files, "Largest files");
                ui.checkbox(&mut sections.smallest_files, "Smallest files");
                ui.checkbox(&mut sections.extensions, "Extension totals");
                ui.checkbox(&mut sections.inaccessible_paths, "Unreadable paths");
                if ui.button("Copy selected JSON").clicked()
                    && let Some(snapshot) = &state.overview
                {
                    *copy_report = Some(crate::disk_usage_export::selected_json(snapshot, *sections));
                    ui.close();
                }
                ui.separator();
                ui.add(egui::TextEdit::singleline(&mut state.json_destination)
                    .hint_text("disk-usage.json")
                    .char_limit(4096));
                let input = state.json_destination.as_str();
                let numbered = input.is_empty();
                let name = if numbered { "disk-usage.json" } else { input };
                let destination = super::report_export::destination(name, Some(&state.initial.dir));
                if ui.add_enabled(save_report.is_some() && destination.is_some(), egui::Button::new("Save selected JSON"))
                    .on_hover_text("Use a file name in the scanned folder or enter an absolute path.")
                    .clicked()
                    && let (Some(path), Some(snapshot), Some(save_report)) = (destination, &state.overview, save_report)
                {
                    *save_report = Some(DiskUsageSave {
                        path,
                        numbered,
                        report: crate::disk_usage_export::selected_json(snapshot, *sections),
                    });
                    ui.close();
                }
            });
        });
    });

    if state.run.is_some() && !state.progress.current.as_os_str().is_empty() {
        ui.add(
            egui::Label::new(
                egui::RichText::new(state.progress.current.display().to_string())
                    .size(10.0)
                    .color(t.text_muted),
            )
            .truncate(),
        )
        .on_hover_text(state.progress.current.display().to_string());
    }
    if let Some(snapshot) = &state.overview {
        if snapshot.truncated {
            ui.label(
                egui::RichText::new(format!(
                    "Tree view capped at {} directory nodes",
                    crate::tree_overview::NODE_CAP
                ))
                .size(10.0)
                .color(t.accent_warning),
            );
        }
        if snapshot.top_level_truncated {
            ui.label(
                egui::RichText::new(format!(
                    "Map limited to the {} largest items",
                    crate::tree_overview::TOP_LEVEL_CAP
                ))
                .size(10.0)
                .color(t.accent_warning),
            );
        }
    }
    if let Some(error) = &state.error {
        ui.label(egui::RichText::new(error).size(10.0).color(t.accent_red));
    }
}

fn show_unreadable_paths(
    ui: &mut egui::Ui,
    snapshot: &crate::tree_overview::OverviewSnapshot,
    t: crate::theme::ThemeColors,
    background_folder: &mut Option<PathBuf>,
    copy_path: &mut Option<(String, &'static str)>,
) -> Option<PathBuf> {
    if snapshot.inaccessible_count == 0 {
        return None;
    }
    let mut exclude = None;
    let retained = snapshot.inaccessible_paths.len();
    let header = if retained < snapshot.inaccessible_count {
        format!(
            "{} paths could not be read · {retained} retained",
            snapshot.inaccessible_count
        )
    } else {
        format!("{} paths could not be read", snapshot.inaccessible_count)
    };
    let response = egui::CollapsingHeader::new(
        egui::RichText::new(header)
            .size(10.0)
            .color(t.accent_warning),
    )
    .id_salt(("disk-usage-inaccessible", &snapshot.root))
    .show(ui, |ui| {
        egui::ScrollArea::vertical()
            .max_height(120.0)
            .show(ui, |ui| {
                for path in &snapshot.inaccessible_paths {
                    ui.horizontal(|ui| {
                        if let Some(parent) = path.parent() {
                            let open = ui
                                .button("Open parent tab")
                                .on_hover_text(parent.display().to_string());
                            #[cfg(test)]
                            ui.ctx().data_mut(|data| {
                                data.insert_temp(
                                    egui::Id::new(("disk-unreadable-parent", path)),
                                    open.rect,
                                );
                            });
                            if open.clicked() {
                                *background_folder = Some(parent.to_path_buf());
                            }
                        }
                        let label = path.display().to_string();
                        ui.add(egui::Label::new(&label).truncate().sense(Sense::click()))
                            .on_hover_text(label)
                            .context_menu(|ui| {
                                copy_disk_usage_path(ui, path, copy_path);
                                if path != &snapshot.root
                                    && snapshot.inaccessible_directories.contains(path)
                                    && ui
                                        .add_enabled(
                                            snapshot.progress.excluded_directories.len()
                                                < crate::tree_overview::EXCLUDED_DIRECTORY_CAP,
                                            egui::Button::new("Exclude folder and rescan"),
                                        )
                                        .clicked()
                                {
                                    exclude = Some(path.clone());
                                    ui.close();
                                }
                            });
                    });
                }
            });
    });
    #[cfg(test)]
    ui.ctx().data_mut(|data| {
        data.insert_temp(
            egui::Id::new("disk-unreadable-header"),
            response.header_response.rect,
        );
    });
    #[cfg(not(test))]
    let _ = response;
    exclude
}

fn map_remainder(total: u64, items: &[(FileEntry, u64)]) -> Option<u64> {
    let remainder = items
        .iter()
        .try_fold(total, |remaining, (_, value)| remaining.checked_sub(*value))?;
    (remainder > 0).then_some(remainder)
}

pub(super) struct MapBranch {
    items: Vec<(FileEntry, u64)>,
    measurements: std::collections::HashMap<PathBuf, crate::disk_usage_metric::Measurement>,
    truncated: bool,
    remainder: Option<u64>,
}

impl MapBranch {
    fn from_snapshot(
        snapshot: &crate::tree_overview::OverviewSnapshot,
        branch: &std::path::Path,
    ) -> Self {
        let mut result = Self {
            items: Vec::new(),
            measurements: Default::default(),
            truncated: false,
            remainder: None,
        };
        let mut last = None::<&std::path::Path>;
        for node in &snapshot.nodes {
            if node.path == branch
                || !node.path.starts_with(branch)
                || last.is_some_and(|parent| node.path.starts_with(parent))
            {
                continue;
            }
            last = Some(&node.path);
            if node.bytes == 0 {
                continue;
            }
            if result.items.len() == crate::tree_overview::TOP_LEVEL_CAP {
                result.truncated = true;
                break;
            }
            let Some(mut entry) = crate::search::synthetic_entry(
                node.path.clone(),
                true,
                0,
                node.latest_modified,
                String::new(),
            ) else {
                continue;
            };
            if let Ok(relative) = node.path.strip_prefix(branch) {
                entry.name = relative.display().to_string();
            }
            result
                .measurements
                .insert(node.path.clone(), node.measurement);
            result.items.push((entry, node.bytes));
        }
        if !snapshot.cancelled
            && !result
                .measurements
                .values()
                .any(|measurement| measurement.overflowed)
        {
            let total = snapshot
                .nodes
                .iter()
                .find(|node| node.path == branch)
                .map(|node| (node.bytes, node.measurement))
                .or_else(|| {
                    snapshot
                        .top_level
                        .iter()
                        .find(|(entry, _)| entry.path == branch)
                        .map(|(entry, value)| (*value, snapshot.measurement_for(&entry.path)))
                });
            result.remainder = total.and_then(|(value, measurement)| {
                (!measurement.overflowed)
                    .then(|| map_remainder(value, &result.items))
                    .flatten()
            });
        }
        result
    }
}

fn focus_disk_usage_map(state: &mut DiskUsageState, path: &Path) {
    let Some(snapshot) = &state.overview else {
        return;
    };
    let mut branches = Vec::new();
    if let Some((entry, _)) = snapshot
        .top_level
        .iter()
        .find(|(entry, _)| entry.is_dir && entry.path != path && path.starts_with(&entry.path))
    {
        branches.push(entry.path.clone());
    }
    for node in &snapshot.nodes {
        if path.starts_with(&node.path) && branches.last() != Some(&node.path) {
            branches.push(node.path.clone());
        }
    }
    if branches.last().is_none_or(|last| last != path) {
        branches.push(path.to_path_buf());
    }
    state.map_branch = Some(MapBranch::from_snapshot(snapshot, path));
    state.map_branches = branches;
    state.mode = DiskUsageMode::Map;
}

fn map_breadcrumb_destination(
    ui: &mut egui::Ui,
    root: &Path,
    branches: &[PathBuf],
) -> Option<usize> {
    let (current, ancestors) = branches.split_last()?;
    ui.horizontal_wrapped(|ui| {
        let mut destination = None;
        if ui.button("Parent map").clicked() {
            destination = Some(ancestors.len());
        }
        if ui
            .button("Root map")
            .on_hover_text(root.display().to_string())
            .clicked()
        {
            destination = Some(0);
        }
        let hidden = ancestors.len().saturating_sub(3);
        if hidden > 0 {
            ui.menu_button("Earlier folders", |ui| {
                egui::ScrollArea::vertical()
                    .max_height(240.0)
                    .show(ui, |ui| {
                        for (index, path) in ancestors[..hidden].iter().enumerate() {
                            let relative = path.strip_prefix(root).unwrap_or(path);
                            if ui.button(relative.to_string_lossy()).clicked() {
                                destination = Some(index + 1);
                                ui.close();
                            }
                        }
                    });
            });
        }
        for (index, path) in ancestors.iter().enumerate().skip(hidden) {
            let parent = index
                .checked_sub(1)
                .map_or(root, |index| ancestors[index].as_path());
            let label = path.strip_prefix(parent).unwrap_or(path);
            let button = ui
                .add(egui::Button::new(label.to_string_lossy()).truncate())
                .on_hover_text(path.display().to_string());
            #[cfg(test)]
            ui.ctx().data_mut(|data| {
                data.insert_temp(egui::Id::new(("disk-map-ancestor", path)), button.rect);
            });
            if button.clicked() {
                destination = Some(index + 1);
            }
        }
        let parent = ancestors.last().map_or(root, PathBuf::as_path);
        let label = current.strip_prefix(parent).unwrap_or(current);
        ui.add(egui::Label::new(label.to_string_lossy()).truncate())
            .on_hover_text(current.display().to_string());
        destination
    })
    .inner
}

enum MapNavigation {
    Explore(PathBuf),
    ShowTree(PathBuf),
    OpenBackground(PathBuf),
    Action(DiskUsageAction),
    Exclude(PathBuf),
    ScanFolder(PathBuf),
}

fn represented_map_branch<'a>(
    snapshot: &'a crate::tree_overview::OverviewSnapshot,
    path: &Path,
) -> Option<&'a Path> {
    // When the map tile starts a compressed chain, its first retained node
    // represents that chain and has the same subtree totals.
    snapshot
        .nodes
        .iter()
        .find(|node| node.path.starts_with(path))
        .map(|node| node.path.as_path())
}

fn show_disk_usage_map(
    ui: &mut egui::Ui,
    state: &mut DiskUsageState,
    t: crate::theme::ThemeColors,
    open_path: &mut Option<(PathBuf, bool)>,
    copy_path: &mut Option<(String, &'static str)>,
) -> Option<MapNavigation> {
    ui.horizontal_wrapped(|ui| {
        ui.label("Color by");
        let previous = state.map_color_mode;
        for (mode, label) in [
            (MapColorMode::Type, "Type"),
            (MapColorMode::Age, "Age"),
            (MapColorMode::Cleanup, "Cleanup candidates"),
            (MapColorMode::Change, "Change since baseline"),
        ] {
            ui.selectable_value(&mut state.map_color_mode, mode, label);
        }
        if previous != state.map_color_mode {
            state.map_highlight = None;
        }
    });
    ui.horizontal_wrapped(|ui| {
        let search = ui.add(
            egui::TextEdit::singleline(&mut state.map_query)
                .desired_width(180.0)
                .char_limit(256)
                .hint_text("Find tiles by name or path"),
        );
        search.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::TextEdit,
                search.enabled(),
                "Find map tiles",
            )
        });
        if ui
            .add_enabled(!state.map_query.is_empty(), egui::Button::new("Clear"))
            .clicked()
        {
            state.map_query.clear();
            search.request_focus();
        }
    });
    let snapshot = state.overview.as_ref();
    if state.map_color_mode == MapColorMode::Cleanup {
        ui.small("Cache names and build folders with project markers.");
        if let Some(snapshot) = snapshot {
            state.map_cleanup_paths.get_or_insert_with(|| {
                snapshot
                    .nodes
                    .iter()
                    .filter_map(|node| {
                        cleanup_folder(
                            &snapshot.root,
                            &node.path,
                            Some(&snapshot.build_directories),
                        )
                    })
                    .map(|(path, _)| path.to_path_buf())
                    .chain(snapshot.build_directories.iter().cloned())
                    .collect()
            });
        }
    }
    if let Some(destination) =
        map_breadcrumb_destination(ui, &state.initial.dir, &state.map_branches)
    {
        state.map_branches.truncate(destination);
        state.map_branch = snapshot
            .zip(state.map_branches.last())
            .map(|(snapshot, path)| MapBranch::from_snapshot(snapshot, path));
    }
    let mut navigation = None;
    if let Some((snapshot, branch)) = snapshot.zip(state.map_branches.last())
        && let Some(path) = represented_map_branch(snapshot, branch)
        && ui.button("Show branch in Tree").clicked()
    {
        navigation = Some(MapNavigation::ShowTree(path.to_path_buf()));
    }
    if let Some(branch) = &state.map_branch {
        ui.small(if branch.truncated {
            "Subfolder tile limit reached"
        } else if branch.remainder.is_some() {
            "Subfolders and other measured contents"
        } else {
            "Retained subfolders"
        });
    }
    let comparison = if state.map_color_mode == MapColorMode::Change
        && state.run.is_none()
        && state.error.is_none()
    {
        snapshot
            .zip(state.saved_summary.as_ref())
            .and_then(|(current, baseline)| {
                if let Some(branch) = &state.map_branch {
                    baseline.directory_comparison(
                        current,
                        branch.items.iter().filter_map(|(entry, value)| {
                            let measurement = branch.measurements.get(&entry.path)?;
                            Some((entry.path.as_path(), *value, *measurement))
                        }),
                    )
                } else {
                    baseline.map_comparison(current)
                }
            })
    } else {
        None
    };
    let mut mode = state.map_color_mode;
    if mode == MapColorMode::Change {
        if comparison.is_some() {
            ui.small(if state.map_branch.is_some() {
                "Colors compare matching folder paths. Tile area shows the current measurement."
            } else {
                "Colors show change. Tile area shows the current measurement."
            });
        } else {
            ui.small("Change colors require a comparable baseline with data for this map.");
            mode = MapColorMode::Type;
        }
    }
    let items = state.map_branch.as_ref().map_or_else(
        || {
            snapshot.map_or(state.initial.items.as_slice(), |snapshot| {
                snapshot.top_level.as_slice()
            })
        },
        |branch| branch.items.as_slice(),
    );
    let scan_finished = state.run.is_none() && snapshot.is_some_and(|snapshot| !snapshot.cancelled);
    let allow_result_actions = state.run.is_none() && state.error.is_none() && snapshot.is_some();
    show_map(
        ui,
        MapView {
            items,
            scan_finished,
            allow_result_actions,
            snapshot,
            branch: state.map_branch.as_ref(),
        },
        t,
        open_path,
        &mut navigation,
        MapAppearance {
            mode,
            comparison: comparison.as_ref(),
            units: state.size_units,
            root: &state.initial.dir,
            cleanup_paths: state.map_cleanup_paths.as_ref(),
            query: &state.map_query,
            highlight: &mut state.map_highlight,
        },
        copy_path,
    );
    navigation
}

struct MapAppearance<'a> {
    mode: MapColorMode,
    units: SizeUnits,
    root: &'a Path,
    cleanup_paths: Option<&'a BTreeSet<PathBuf>>,
    comparison: Option<&'a BTreeMap<&'a Path, i128>>,
    query: &'a str,
    highlight: &'a mut Option<MapColor>,
}

fn tile_matches(entry: Option<&FileEntry>, root: &Path, query: &str) -> bool {
    query.is_empty()
        || entry.is_some_and(|entry| {
            let relative = entry.path.strip_prefix(root).unwrap_or(&entry.path);
            relative.to_string_lossy().to_lowercase().contains(query)
        })
}

fn copy_disk_usage_path(
    ui: &mut egui::Ui,
    path: &Path,
    output: &mut Option<(String, &'static str)>,
) {
    let text = path.to_str().filter(|_| path.is_absolute());
    let copy = ui
        .add_enabled(text.is_some(), egui::Button::new("Copy full path"))
        .on_disabled_hover_text("This path cannot be copied as absolute UTF-8 text.");
    #[cfg(test)]
    ui.ctx().data_mut(|data| {
        data.insert_temp(egui::Id::new(("disk-usage-copy-path", path)), copy.rect);
    });
    if copy.clicked()
        && let Some(text) = text
    {
        *output = Some((text.to_owned(), "path"));
        ui.close();
    }

    let url = super::tabs::format_folder_tab_urls(&[path.to_path_buf()])
        .ok()
        .filter(|url| {
            crate::pathname::parse_local_file_url(url)
                .is_ok_and(|decoded| decoded.as_os_str() == path.as_os_str())
        });
    let copy = ui
        .add_enabled(url.is_some(), egui::Button::new("Copy file URL"))
        .on_disabled_hover_text("This path cannot be represented as a local file URL.");
    #[cfg(test)]
    ui.ctx().data_mut(|data| {
        data.insert_temp(egui::Id::new(("disk-usage-copy-url", path)), copy.rect);
    });
    if copy.clicked()
        && let Some(url) = url
    {
        *output = Some((url, "file URL"));
        ui.close();
    }
}

struct MapView<'a> {
    items: &'a [(FileEntry, u64)],
    scan_finished: bool,
    allow_result_actions: bool,
    snapshot: Option<&'a crate::tree_overview::OverviewSnapshot>,
    branch: Option<&'a MapBranch>,
}

fn show_map(
    ui: &mut egui::Ui,
    view: MapView<'_>,
    t: crate::theme::ThemeColors,
    open_path: &mut Option<(PathBuf, bool)>,
    navigation: &mut Option<MapNavigation>,
    appearance: MapAppearance<'_>,
    copy_path: &mut Option<(String, &'static str)>,
) {
    let MapView {
        items,
        scan_finished,
        allow_result_actions,
        snapshot,
        branch,
    } = view;
    let dark = t.is_dark();
    let MapAppearance {
        mode: color_mode,
        units,
        root,
        cleanup_paths,
        comparison,
        query,
        highlight,
    } = appearance;
    let metric = snapshot.map_or(crate::disk_usage_metric::Metric::Logical, |s| s.metric);
    let remainder = if let Some(branch) = branch {
        branch.remainder
    } else {
        snapshot
            .filter(|s| scan_finished && !s.progress.measurement.overflowed)
            .and_then(|s| map_remainder(s.progress.bytes, items))
    };
    let mut visible: Vec<_> = items
        .iter()
        .filter(|(_, bytes)| *bytes > 0)
        .map(|(entry, bytes)| (Some(entry), *bytes))
        .collect();
    if let Some(value) = remainder {
        visible.push((None, value));
        visible.sort_by_key(|(_, bytes)| std::cmp::Reverse(*bytes));
    }
    if visible.is_empty() {
        *highlight = None;
        ui.label(
            egui::RichText::new(if branch.is_some() {
                "No measured subfolders in this branch"
            } else if metric == crate::disk_usage_metric::Metric::FileAllocation {
                if snapshot.is_some_and(|s| !s.measurement_complete()) {
                    "No known allocated file blocks; measurements are incomplete"
                } else {
                    "No allocated regular-file data blocks observed"
                }
            } else if metric == crate::disk_usage_metric::Metric::FileCount {
                if snapshot.is_some_and(|s| !s.measurement_complete()) {
                    "No known entries; measurements are incomplete"
                } else {
                    "No non-directory entries observed"
                }
            } else {
                map_empty_message(scan_finished, !items.is_empty())
            })
            .size(12.0)
            .color(t.text_muted),
        );
        return;
    }

    // Reserve every row the wrapped legend will take, so a narrow pane with
    // many kinds does not push the legend past the bottom edge.
    let now = std::time::SystemTime::now();
    let tile_colors: Vec<_> = visible
        .iter()
        .map(|(entry, _)| match color_mode {
            MapColorMode::Type => MapColor::Type(entry.map_or(Kind::Other, kind_of)),
            MapColorMode::Age => {
                let time = entry
                    .filter(|entry| !entry.is_dir || snapshot.is_some())
                    .and_then(|entry| entry.modified);
                MapColor::age(time, now)
            }
            MapColorMode::Cleanup => MapColor::cleanup(
                root,
                *entry,
                cleanup_paths,
                snapshot.map(|snapshot| &snapshot.build_directories),
            ),
            MapColorMode::Change => match entry.and_then(|entry| {
                comparison.and_then(|values| values.get(entry.path.as_path()).copied())
            }) {
                Some(change) if change > 0 => MapColor::Increased,
                Some(change) if change < 0 => MapColor::Decreased,
                Some(_) => MapColor::Unchanged,
                None => MapColor::Uncompared,
            },
        })
        .collect();
    let legend = map_legend(
        tile_colors
            .iter()
            .copied()
            .zip(visible.iter().map(|(_, value)| *value)),
    );
    if highlight.is_some_and(|kind| !legend.contains_key(&kind)) {
        *highlight = None;
    }
    let query = query.trim().to_lowercase();
    let matches: Vec<_> = visible
        .iter()
        .zip(&tile_colors)
        .map(|((entry, _), color)| {
            highlight.is_none_or(|selected| selected == *color)
                && tile_matches(*entry, root, &query)
        })
        .collect();
    if !query.is_empty() {
        let count = matches.iter().filter(|&&matched| matched).count();
        ui.small(format!("{count} matching tiles"));
    }
    let spacing = ui.spacing().item_spacing.x;
    let total: u128 = legend.values().sum();
    let legend: Vec<_> = legend
        .into_iter()
        .map(|(kind, value)| {
            let measurement = crate::disk_usage_metric::Measurement {
                overflowed: value > u128::from(u64::MAX),
                ..Default::default()
            };
            let value_text =
                metric.text(u64::try_from(value).unwrap_or(u64::MAX), measurement, units);
            let label = format!("{} · {value_text}", kind.label());
            let share = share_text(Some(value * 1000 / total));
            (kind, label, share)
        })
        .collect();
    let widths: Vec<f32> = legend
        .iter()
        .map(|(_, label, _)| {
            let width = ui
                .painter()
                .layout_no_wrap(
                    label.clone(),
                    egui::FontId::proportional(10.0),
                    t.text_muted,
                )
                .size()
                .x;
            LEGEND_SWATCH
                + width
                + LEGEND_ITEM_GAP
                + 3.0 * spacing
                + 2.0 * ui.spacing().button_padding.x
        })
        .collect();
    // A wrapped row is at least the interact height plus the row gap, and
    // egui inserts one more item gap between the map and the legend.
    let spacing = ui.spacing();
    let row_height = LEGEND_ROW_HEIGHT.max(spacing.interact_size.y) + spacing.item_spacing.y;
    let legend_height =
        legend_rows(&widths, ui.available_width()) as f32 * row_height + spacing.item_spacing.y;
    let Some(size) = map_size(ui.available_size() - Vec2::new(0.0, legend_height)) else {
        ui.label(
            egui::RichText::new("Pane too small for the map; widen it or use Tree")
                .size(12.0)
                .color(t.text_muted),
        );
        return;
    };
    let (width, height) = (size.x, size.y);
    let weights: Vec<f64> = visible.iter().map(|(_, bytes)| *bytes as f64).collect();
    let tiles = crate::treemap::squarify(
        &weights,
        crate::treemap::Rect {
            x: 0.0,
            y: 0.0,
            w: width as f64,
            h: height as f64,
        },
    );
    let (response, painter) = ui.allocate_painter(Vec2::new(width, height), Sense::hover());
    let origin = response.rect.min;

    for (index, ((entry, bytes), tile)) in visible.iter().zip(&tiles).enumerate() {
        if tile.w <= 0.0 || tile.h <= 0.0 {
            continue;
        }
        let rect = egui::Rect::from_min_size(
            origin + Vec2::new(tile.x as f32, tile.y as f32),
            Vec2::new(tile.w as f32, tile.h as f32),
        );
        let link = entry.and_then(|entry| {
            snapshot
                .and_then(|snapshot| snapshot.map_link_targets.get(&entry.path))
                .map(Option::as_deref)
                .or_else(|| {
                    entry
                        .symlink
                        .as_ref()
                        .map(|link| link.target.as_deref().ok())
                })
        });
        let kind = tile_colors[index];
        let (red, green, blue) = kind.rgb(dark);
        let muted = !matches[index];
        let mut fill = Color32::from_rgb(red, green, blue);
        if muted {
            fill = fill.gamma_multiply(0.25);
        }
        painter.rect_filled(rect, CornerRadius::same(1), fill);
        painter.rect_stroke(
            rect,
            CornerRadius::same(1),
            if !query.is_empty() && !muted {
                Stroke::new(2.0, t.accent)
            } else {
                Stroke::new(1.0, t.bg_panel)
            },
            egui::StrokeKind::Inside,
        );
        if rect.width() > 54.0 && rect.height() > 22.0 {
            let luminance = 0.299 * red as f32 + 0.587 * green as f32 + 0.114 * blue as f32;
            let foreground = if luminance > 140.0 {
                Color32::from_rgb(20, 20, 24)
            } else {
                Color32::from_rgb(244, 244, 248)
            };
            let foreground = if muted { t.text_muted } else { foreground };
            let name = entry.map_or("Other measured contents", |entry| entry.name.as_str());
            let caption = if link.is_some() {
                std::borrow::Cow::Owned(format!("↗ {name}"))
            } else {
                std::borrow::Cow::Borrowed(name)
            };
            // Clip to the tile so long names never spill into neighbours.
            painter.with_clip_rect(rect.shrink(2.0)).text(
                rect.min + Vec2::new(5.0, 3.0),
                egui::Align2::LEFT_TOP,
                caption,
                egui::FontId::proportional(11.0),
                foreground,
            );
        }
        let Some(entry) = entry else {
            ui.interact(rect, ui.id().with("disk-map-remainder"), Sense::hover())
                .on_hover_text(format!(
                    "Other measured contents · {}: {}",
                    metric.label(),
                    metric.text(*bytes, Default::default(), units),
                ));
            continue;
        };
        let interaction = ui
            .interact(
                rect,
                ui.id().with(("disk-map", index, &entry.path)),
                Sense::click(),
            )
            .on_hover_text(format!(
                "{} | {} | {}: {}{}{}",
                entry.path.display(),
                kind_of(entry).label(),
                metric.label(),
                metric.text(
                    *bytes,
                    branch
                        .and_then(|branch| branch.measurements.get(&entry.path).copied())
                        .unwrap_or_else(|| snapshot
                            .map_or(Default::default(), |s| s.measurement_for(&entry.path))),
                    units
                ),
                if let Some(change) = comparison.and_then(|values| values.get(entry.path.as_path()))
                {
                    format!(" · {}", disk_usage_change_label(metric, units, *change))
                } else if color_mode != MapColorMode::Type {
                    format!(" · {}", kind.label())
                } else {
                    String::new()
                },
                match link {
                    Some(Some(target)) => format!("\nLink target: {}", target.display()),
                    Some(None) => "\nLink target unavailable".to_owned(),
                    None => String::new(),
                }
            ));
        #[cfg(test)]
        ui.ctx().data_mut(|data| {
            data.insert_temp(
                egui::Id::new(("disk-map-tile", &entry.path)),
                interaction.rect,
            );
        });
        let is_link = link.is_some() || entry.symlink.is_some();
        let can_open_background = allow_result_actions && entry.is_dir && !is_link;
        let can_reveal_background = allow_result_actions && !entry.is_dir && !is_link;
        interaction.context_menu(|ui| {
            copy_disk_usage_path(ui, &entry.path, copy_path);
            if !is_link
                && let Some(action) =
                    scan_result_location_menu(ui, &entry.path, entry.is_dir, allow_result_actions)
            {
                *navigation = Some(MapNavigation::Action(action));
            }
            if !entry.is_dir && !is_link {
                let preview =
                    ui.add_enabled(allow_result_actions, egui::Button::new("Preview file"));
                #[cfg(test)]
                ui.ctx().data_mut(|data| {
                    data.insert_temp(
                        egui::Id::new(("disk-map-preview", &entry.path)),
                        preview.rect,
                    );
                });
                if preview.clicked() {
                    *navigation = Some(MapNavigation::Action(DiskUsageAction::Preview(
                        entry.path.clone(),
                    )));
                    ui.close();
                }
                if ui
                    .add_enabled(
                        can_reveal_background,
                        egui::Button::new("Reveal in background tab"),
                    )
                    .clicked()
                {
                    *navigation = Some(MapNavigation::Action(DiskUsageAction::RevealInBackground(
                        entry.path.clone(),
                    )));
                    ui.close();
                }
                if ui
                    .add_enabled(
                        allow_result_actions
                            && snapshot.is_some_and(|snapshot| {
                                snapshot.progress.excluded_files.len()
                                    < crate::tree_overview::EXCLUDED_FILE_CAP
                            }),
                        egui::Button::new("Exclude file and rescan"),
                    )
                    .clicked()
                {
                    *navigation = Some(MapNavigation::Action(DiskUsageAction::Exclude(
                        entry.path.clone(),
                    )));
                    ui.close();
                }
            }
            if entry.is_dir
                && ui
                    .add_enabled(
                        can_open_background,
                        egui::Button::new("Open in background tab"),
                    )
                    .clicked()
            {
                *navigation = Some(MapNavigation::OpenBackground(entry.path.clone()));
                ui.close();
            }
            if entry.is_dir && !is_link {
                let scan = ui
                    .add_enabled(can_open_background, egui::Button::new("Scan this folder"))
                    .on_hover_text("Start a new scan with this folder as its root.");
                #[cfg(test)]
                ui.ctx().data_mut(|data| {
                    data.insert_temp(
                        egui::Id::new(("disk-map-scan-folder", &entry.path)),
                        scan.rect,
                    );
                });
                if scan.clicked() {
                    *navigation = Some(MapNavigation::ScanFolder(entry.path.clone()));
                    ui.close();
                }
                let exclude = ui.add_enabled(
                    allow_result_actions
                        && snapshot.is_some_and(|snapshot| {
                            let excluded = &snapshot.progress.excluded_directories;
                            entry.path != snapshot.root
                                && entry.path.starts_with(&snapshot.root)
                                && !excluded.contains(&entry.path)
                                && excluded.len() < crate::tree_overview::EXCLUDED_DIRECTORY_CAP
                        }),
                    egui::Button::new("Exclude folder and rescan"),
                );
                #[cfg(test)]
                ui.ctx().data_mut(|data| {
                    data.insert_temp(
                        egui::Id::new(("disk-map-exclude", &entry.path)),
                        exclude.rect,
                    );
                });
                if exclude.clicked() {
                    *navigation = Some(MapNavigation::Exclude(entry.path.clone()));
                    ui.close();
                }
            }
            if let Some(target) = link {
                let text = target.and_then(Path::to_str);
                let copy = ui
                    .add_enabled(text.is_some(), egui::Button::new("Copy link target"))
                    .on_disabled_hover_text("The link target is unavailable as UTF-8 text.");
                #[cfg(test)]
                ui.ctx().data_mut(|data| {
                    data.insert_temp(
                        egui::Id::new(("disk-usage-copy-target", &entry.path)),
                        copy.rect,
                    );
                });
                if copy.clicked()
                    && let Some(text) = text
                {
                    *copy_path = Some((text.to_owned(), "link target"));
                    ui.close();
                }
            }
            if entry.is_dir
                && let Some(snapshot) = snapshot
            {
                if let Some(path) = represented_map_branch(snapshot, &entry.path)
                    && ui.button("Show branch in Tree").clicked()
                {
                    *navigation = Some(MapNavigation::ShowTree(path.to_path_buf()));
                    ui.close();
                }
                let available = snapshot.nodes.iter().any(|node| {
                    node.path != entry.path && node.path.starts_with(&entry.path) && node.bytes > 0
                });
                if ui
                    .add_enabled(available, egui::Button::new("Explore subfolders on map"))
                    .clicked()
                {
                    *navigation = Some(MapNavigation::Explore(entry.path.clone()));
                    ui.close();
                }
            }
        });
        if can_open_background && interaction.middle_clicked() {
            *navigation = Some(MapNavigation::OpenBackground(entry.path.clone()));
        } else if can_reveal_background && interaction.middle_clicked() {
            *navigation = Some(MapNavigation::Action(DiskUsageAction::RevealInBackground(
                entry.path.clone(),
            )));
        } else if interaction.clicked() {
            *open_path = Some((entry.path.clone(), entry.is_dir));
        }
    }

    // Colour legend, so kinds are not told apart by fill alone.
    ui.horizontal_wrapped(|ui| {
        for (kind, label, share) in legend {
            let (red, green, blue) = kind.rgb(dark);
            let (swatch, _) = ui.allocate_exact_size(Vec2::splat(LEGEND_SWATCH), Sense::hover());
            ui.painter().rect_filled(
                swatch,
                CornerRadius::same(2),
                Color32::from_rgb(red, green, blue),
            );
            let response = ui
                .selectable_label(
                    *highlight == Some(kind),
                    egui::RichText::new(label).size(10.0),
                )
                .on_hover_text(format!(
                    "{share} of measured tile values on this map. Click to toggle highlighting."
                ));
            #[cfg(test)]
            ui.ctx().data_mut(|data| {
                data.insert_temp(
                    egui::Id::new(("disk-map-legend", kind.label())),
                    response.rect,
                );
            });
            if response.clicked() {
                *highlight = (*highlight != Some(kind)).then_some(kind);
                ui.ctx().request_repaint();
            }
            ui.add_space(LEGEND_ITEM_GAP);
        }
    });
}

fn show_extension_usage(
    ui: &mut egui::Ui,
    state: &mut DiskUsageState,
    copy_report: &mut Option<Result<String, String>>,
    save_report: Option<&mut Option<DiskUsageSave>>,
) -> bool {
    let scanning = state.run.is_some();
    let snapshot = state.overview.as_ref().filter(|_| !scanning);
    let (extensions, metric) = if scanning {
        (&state.live_extensions, state.metric)
    } else if let Some(snapshot) = snapshot {
        (&snapshot.extensions, snapshot.metric)
    } else {
        ui.label("Waiting for scan results.");
        return false;
    };
    if extensions.groups.is_empty() && extensions.other.files == 0 {
        ui.label(if scanning {
            "Looking for file entries…"
        } else {
            "No file entries to group."
        });
        return false;
    }
    ui.small("Grouped by the last filename suffix, ignoring ASCII case.");
    if scanning {
        ui.small("Scan in progress · extension totals so far.");
    } else if snapshot.is_some_and(|snapshot| !snapshot.measurement_complete()) {
        ui.small("Totals cover observed entries only.");
    }
    let query_changed = ui
        .horizontal_wrapped(|ui| {
            let label = ui.label("Filter extensions");
            let edit = ui
                .add(
                    egui::TextEdit::singleline(&mut state.extension_query)
                        .char_limit(256)
                        .hint_text("e.g. .zip"),
                )
                .labelled_by(label.id);
            let clear = ui.add_enabled(
                !state.extension_query.is_empty(),
                egui::Button::new("Clear"),
            );
            if clear.clicked() {
                state.extension_query.clear();
                edit.request_focus();
            }
            edit.changed() || clear.clicked()
        })
        .inner;
    let rows = ui
        .horizontal_wrapped(|ui| {
            use crate::tree_overview::ExtensionSort;

            ui.label("Sort by");
            for (sort, label) in [
                (ExtensionSort::Value, metric.label()),
                (ExtensionSort::Entries, "Entries"),
                (ExtensionSort::Name, "Extension"),
                (ExtensionSort::Newest, "Newest"),
            ] {
                if sort != ExtensionSort::Entries
                    || metric != crate::disk_usage_metric::Metric::FileCount
                {
                    ui.selectable_value(&mut state.extension_sort, sort, label);
                }
            }
            if metric == crate::disk_usage_metric::Metric::FileCount
                && state.extension_sort == ExtensionSort::Entries
            {
                state.extension_sort = ExtensionSort::Value;
            }
            let rows = extensions.rows(state.extension_sort, &state.extension_query);
            let ready = snapshot.filter(|_| state.error.is_none() && !rows.is_empty());
            if ui
                .add_enabled(ready.is_some(), egui::Button::new("Copy extension CSV"))
                .clicked()
                && let Some(snapshot) = ready
            {
                *copy_report = Some(crate::disk_usage_export::extensions_csv(
                    snapshot,
                    state.extension_sort,
                    &state.extension_query,
                ));
            }
            if let Some(save_report) = save_report
                && ui
                    .add_enabled(ready.is_some(), egui::Button::new("Save extension CSV"))
                    .clicked()
                && let Some(snapshot) = ready
            {
                *save_report = Some(DiskUsageSave {
                    path: snapshot.root.join("disk-usage-extensions.csv"),
                    numbered: true,
                    report: crate::disk_usage_export::extensions_csv(
                        snapshot,
                        state.extension_sort,
                        &state.extension_query,
                    ),
                });
            }
            rows
        })
        .inner;
    let mut focus = None;
    let mut exclude = None;
    let ready = !scanning && state.error.is_none();
    let has_temporary_filter = state.file_types_before_extension_action.is_some();
    let known_total = extensions.known_total();
    if rows.is_empty() {
        ui.label("No matching extension groups.");
        return false;
    }
    let mut scroll = egui::ScrollArea::vertical().id_salt("disk-usage-extensions");
    if query_changed {
        scroll = scroll.vertical_scroll_offset(0.0);
    }
    scroll.show(ui, |ui| {
        egui::Grid::new("disk-usage-extension-totals").striped(true).show(ui, |ui| {
            ui.strong("Extension");
            ui.strong("Entries");
            ui.strong(metric.label());
            ui.strong("Share").on_hover_text("Share of the known total across all extension groups.");
            ui.strong("Latest modification");
            ui.end_row();
            for (extension, total) in rows {
                let label = match extension {
                    Some("") => "No extension".to_owned(),
                    Some(extension) => format!(".{}", extension.escape_debug()),
                    None => "Other extensions".to_owned(),
                };
                ui.add_sized(
                    [150.0, 18.0],
                    egui::Label::new(&label).truncate(),
                ).on_hover_text(label);
                ui.label(total.files.to_string());
                ui.label(metric.text(total.value, total.measurement, state.size_units));
                let share = known_total.and_then(|sum| crate::tree_filter::share_tenths(total.value, sum));
                ui.label(share_text(share));
                ui.label(crate::search::modified_label(total.latest_modified));
                if let Some(extension) = extension.filter(|extension| {
                    crate::tree_overview::FileTypes::supports_extension(extension)
                }) {
                    let button = ui.add_enabled(
                        ready && (!has_temporary_filter || state.tree_filter.options.require_entries),
                        egui::Button::new("Show folders"),
                    )
                        .on_hover_text("Rescan with only this extension and open Tree.");
                    #[cfg(test)]
                    ui.ctx().data_mut(|data| {
                        data.insert_temp(egui::Id::new(("disk-extension-focus", extension)), button.rect);
                    });
                    if button.clicked() {
                        focus = Some(extension);
                    }
                    let button = ui.add_enabled(
                        ready && !has_temporary_filter
                            && state.file_types.exclude.len() < crate::tree_overview::FileTypes::EXTENSION_LIMIT,
                        egui::Button::new("Exclude and rescan"),
                    ).on_hover_text("Temporarily exclude this extension while keeping the other scan filters.");
                    #[cfg(test)]
                    ui.ctx().data_mut(|data| {
                        data.insert_temp(egui::Id::new(("disk-extension-exclude", extension)), button.rect);
                    });
                    if button.clicked() {
                        exclude = Some(extension);
                    }
                }
                ui.end_row();
            }
        });
    });
    if let Some(types) =
        exclude.and_then(|extension| state.file_types.excluding_extension(extension))
    {
        state.file_types_before_extension_action =
            Some(std::mem::replace(&mut state.file_types, types));
        return true;
    }
    let Some(extension) = focus else {
        return false;
    };
    let types = state.file_types.only_extension(extension);
    let changed = state.file_types != types;
    let previous = std::mem::replace(&mut state.file_types, types);
    state
        .file_types_before_extension_action
        .get_or_insert(previous);
    state.tree_filter.options.require_entries = true;
    state.mode = DiskUsageMode::Tree;
    changed
}

enum DiskUsageAction {
    OpenInNewTab { path: PathBuf, is_dir: bool },
    ShowInFilePane { path: PathBuf, is_dir: bool },
    Preview(PathBuf),
    RevealInBackground(PathBuf),
    Exclude(PathBuf),
}

fn scan_result_location_menu(
    ui: &mut egui::Ui,
    path: &Path,
    is_dir: bool,
    enabled: bool,
) -> Option<DiskUsageAction> {
    let labels = if is_dir {
        ["Open in file pane", "Open in new tab"]
    } else {
        ["Reveal in file pane", "Reveal in new tab"]
    };
    for (label, new_tab) in labels.into_iter().zip([false, true]) {
        let button = ui.add_enabled(enabled, egui::Button::new(label));
        #[cfg(test)]
        ui.ctx().data_mut(|data| {
            let id = if new_tab {
                "disk-result-new-tab"
            } else {
                "disk-result-file-pane"
            };
            data.insert_temp(egui::Id::new((id, path)), button.rect);
        });
        if button.clicked() {
            ui.close();
            let path = path.to_path_buf();
            return Some(if new_tab {
                DiskUsageAction::OpenInNewTab { path, is_dir }
            } else {
                DiskUsageAction::ShowInFilePane { path, is_dir }
            });
        }
    }
    None
}

fn show_largest_files(
    ui: &mut egui::Ui,
    state: &mut DiskUsageState,
    open_path: &mut Option<(PathBuf, bool)>,
    action: &mut Option<DiskUsageAction>,
    copy_report: &mut Option<Result<String, String>>,
    copy_path: &mut Option<(String, &'static str)>,
    save_report: Option<&mut Option<DiskUsageSave>>,
) {
    if state.metric == crate::disk_usage_metric::Metric::FileCount {
        ui.label("Choose a byte metric to rank files by size.");
        return;
    }
    let scanning = state.run.is_some();
    let smallest = state.mode == DiskUsageMode::SmallestFiles;
    let (files, truncated, snapshot) = if scanning {
        let preview = if smallest {
            &state.live_smallest_files
        } else {
            &state.live_largest_files
        };
        (&preview.files, preview.truncated, None)
    } else if let Some(snapshot) = &state.overview {
        if smallest {
            (
                &snapshot.smallest_files.files,
                snapshot.smallest_files.truncated,
                Some(snapshot),
            )
        } else {
            (
                &snapshot.largest_files,
                snapshot.largest_files_truncated,
                Some(snapshot),
            )
        }
    } else {
        ui.label("Waiting for scan results");
        return;
    };
    if files.is_empty() {
        ui.label(if scanning {
            "Looking for measured files…"
        } else {
            "No measured regular files"
        });
        return;
    }
    let query_changed = ui
        .horizontal_wrapped(|ui| {
            let label = ui.label("Filter ranked files");
            let search = ui
                .add(
                    egui::TextEdit::singleline(&mut state.ranked_files_query)
                        .char_limit(256)
                        .hint_text("Relative path"),
                )
                .labelled_by(label.id);
            let clear = ui.add_enabled(
                !state.ranked_files_query.is_empty(),
                egui::Button::new("Clear"),
            );
            if clear.clicked() {
                state.ranked_files_query.clear();
                search.request_focus();
            }
            search.changed() || clear.clicked()
        })
        .inner;
    let matches = crate::tree_overview::matching_ranked_files(
        &state.initial.dir,
        files,
        &state.ranked_files_query,
    );
    ui.horizontal_wrapped(|ui| {
        ui.label("Show");
        for limit in [10, 25, 50, crate::tree_overview::LARGEST_FILE_CAP] {
            ui.selectable_value(&mut state.largest_files_limit, limit, limit.to_string());
        }
        ui.checkbox(&mut state.ranked_files_show_modified, "Show modified time")
            .on_hover_text("Show modification times observed during the scan.");
        let ready = snapshot.filter(|_| state.error.is_none() && !matches.is_empty());
        let copy = ui.add_enabled(ready.is_some(), egui::Button::new("Copy ranked CSV"));
        if copy.clicked()
            && let Some(snapshot) = snapshot
        {
            *copy_report = Some(crate::disk_usage_export::ranked_files_csv(
                snapshot,
                state.largest_files_limit,
                smallest,
                &state.ranked_files_query,
            ));
        }
        if let Some(save_report) = save_report
            && let Some(snapshot) = ready
            && ui.button("Save ranked CSV").clicked()
        {
            *save_report = Some(DiskUsageSave {
                path: snapshot.root.join(if smallest {
                    "disk-usage-smallest-files.csv"
                } else {
                    "disk-usage-largest-files.csv"
                }),
                numbered: true,
                report: crate::disk_usage_export::ranked_files_csv(
                    snapshot,
                    state.largest_files_limit,
                    smallest,
                    &state.ranked_files_query,
                ),
            });
        }
    });
    let count = matches.len().min(state.largest_files_limit);
    let limited = count < files.len() || truncated;
    ui.small(if !state.ranked_files_query.trim().is_empty() {
        let status = if scanning { " · scan in progress" } else { "" };
        format!(
            "Showing {count} of {} matches in {} ranked files{status}",
            matches.len(),
            files.len()
        )
    } else if scanning {
        format!("Scan in progress · {count} ranked so far")
    } else if limited {
        format!(
            "{count} {} observed files",
            if smallest { "smallest" } else { "largest" }
        )
    } else {
        format!("{count} observed files")
    });
    let mut scroll = egui::ScrollArea::vertical()
        .id_salt((
            "disk-usage-ranked-files",
            smallest,
            state.largest_files_limit,
        ))
        .auto_shrink([false, false]);
    if query_changed {
        scroll = scroll.vertical_scroll_offset(0.0);
    }
    scroll.show_rows(ui, ROW_HEIGHT, count, |ui, rows| {
        for index in rows {
            let (_, file) = matches[index];
            let relative = file
                .path
                .strip_prefix(&state.initial.dir)
                .unwrap_or(&file.path);
            ui.horizontal(|ui| {
                ui.set_min_height(ROW_HEIGHT);
                ui.label(
                    state
                        .metric
                        .text(file.bytes(), Default::default(), state.size_units),
                );
                if state.ranked_files_show_modified {
                    ui.add_sized(
                        [115.0, ROW_HEIGHT],
                        egui::Label::new(crate::search::modified_label(file.modified)).truncate(),
                    );
                }
                let response = ui
                    .add(
                        egui::Label::new(relative.to_string_lossy())
                            .truncate()
                            .sense(if scanning {
                                Sense::hover()
                            } else {
                                Sense::click()
                            }),
                    )
                    .on_hover_text(file.path.display().to_string());
                #[cfg(test)]
                ui.ctx().data_mut(|data| {
                    data.insert_temp(
                        egui::Id::new(("disk-ranked-file", &file.path)),
                        response.rect,
                    );
                });
                let can_reveal_background = !scanning && state.error.is_none();
                if !scanning {
                    response.context_menu(|ui| {
                        if let Some(reveal) =
                            scan_result_location_menu(ui, &file.path, false, can_reveal_background)
                        {
                            *action = Some(reveal);
                        }
                        if ui.button("Preview file").clicked() {
                            *action = Some(DiskUsageAction::Preview(file.path.clone()));
                            ui.close();
                        }
                        if ui
                            .add_enabled(
                                can_reveal_background,
                                egui::Button::new("Reveal in background tab"),
                            )
                            .clicked()
                        {
                            *action = Some(DiskUsageAction::RevealInBackground(file.path.clone()));
                            ui.close();
                        }
                        if ui
                            .add_enabled(
                                can_reveal_background
                                    && state.excluded_files.len()
                                        < crate::tree_overview::EXCLUDED_FILE_CAP,
                                egui::Button::new("Exclude file and rescan"),
                            )
                            .clicked()
                        {
                            *action = Some(DiskUsageAction::Exclude(file.path.clone()));
                            ui.close();
                        }
                        copy_disk_usage_path(ui, &file.path, copy_path);
                    });
                }
                if can_reveal_background && response.middle_clicked() {
                    *action = Some(DiskUsageAction::RevealInBackground(file.path.clone()));
                } else if response.clicked() {
                    *open_path = Some((file.path.clone(), false));
                }
            });
        }
    });
}

fn show_modified_filter(ui: &mut egui::Ui, state: &mut DiskUsageState) -> bool {
    let mut rescan = false;
    ui.add_enabled_ui(state.run.is_none(), |ui| {
        let label = if state.modified.is_empty() && state.file_age.is_empty() {
            "Modified date"
        } else {
            "Modified date (filtered)"
        };
        ui.menu_button(label, |ui| {
            let label = ui.label("Modified date in UTC. The ending date is excluded.");
            let edit = ui
                .add(
                    egui::TextEdit::singleline(&mut state.modified_input)
                        .char_limit(24)
                        .hint_text("2026-01-01..2026-02-01"),
                )
                .labelled_by(label.id);
            if edit.changed() {
                state.modified_error = None;
            }
            for (label, input, hint) in [
                ("Minimum age", &mut state.minimum_age_input, "30d"),
                ("Maximum age", &mut state.maximum_age_input, "2w"),
            ] {
                let label = ui.label(label);
                let edit = ui
                    .add(
                        egui::TextEdit::singleline(input)
                            .char_limit(24)
                            .hint_text(hint),
                    )
                    .labelled_by(label.id);
                if edit.changed() {
                    state.modified_error = None;
                }
            }
            if let Some(error) = &state.modified_error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            if ui.button("Apply and rescan").clicked() {
                let filters = crate::archive_filter::ModifiedFilter::compile(&state.modified_input)
                    .and_then(|date| {
                        crate::tree_overview::FileAge::parse(
                            &state.minimum_age_input,
                            &state.maximum_age_input,
                        )
                        .map(|age| (date, age))
                        .map_err(str::to_owned)
                    });
                match filters {
                    Ok((date, age)) => {
                        rescan = state.modified != date || state.file_age != age;
                        state.modified = date;
                        state.file_age = age;
                        state.modified_error = None;
                        ui.close();
                    }
                    Err(error) => state.modified_error = Some(error),
                }
            }
        });
    });
    rescan
}

fn show_file_type_filter(ui: &mut egui::Ui, state: &mut DiskUsageState) -> bool {
    if state.file_types_before_extension_action.is_some() {
        let extension = state.file_types.include.first().map_or("", String::as_str);
        let label = if state.tree_filter.options.require_entries {
            format!("Back to extension summary (.{extension})")
        } else {
            "Restore extension filters".to_owned()
        };
        let back = ui.add_enabled(state.run.is_none(), egui::Button::new(label));
        #[cfg(test)]
        ui.ctx().data_mut(|data| {
            data.insert_temp(egui::Id::new("disk-extension-back"), back.rect);
        });
        if back.clicked()
            && let Some(previous) = state.file_types_before_extension_action.take()
        {
            state.tree_filter.options.require_entries = false;
            state.mode = DiskUsageMode::Extensions;
            return std::mem::replace(&mut state.file_types, previous) != state.file_types;
        }
        return false;
    }
    let mut rescan = false;
    ui.add_enabled_ui(state.run.is_none(), |ui| {
        let (include_name, exclude_name) = state.file_types.name_patterns();
        let count = state.file_types.include.len()
            + state.file_types.exclude.len()
            + usize::from(include_name.is_some())
            + usize::from(exclude_name.is_some())
            + usize::from(state.file_types.min_logical_size.is_some())
            + usize::from(state.file_types.max_logical_size.is_some());
        ui.menu_button(format!("File types ({count})"), |ui| {
            ui.label("Comma-separated extensions. Exclusions take precedence.");
            ui.small("Regex matches the filename. Use (?i) to ignore case.");
            ui.small("Size bounds are inclusive and use logical file size in every metric.");
            for (label, input) in [
                ("Include extensions", &mut state.file_type_include),
                ("Exclude extensions", &mut state.file_type_exclude),
                ("Include filename regex", &mut state.file_name_include_regex),
                ("Exclude filename regex", &mut state.file_name_exclude_regex),
                ("Minimum logical size", &mut state.file_min_logical_size),
                ("Maximum logical size", &mut state.file_max_logical_size),
            ] {
                let label = ui.label(label);
                let edit = ui
                    .add(egui::TextEdit::singleline(input).char_limit(4096))
                    .labelled_by(label.id);
                if edit.changed() {
                    state.file_type_error = None;
                }
            }
            if let Some(error) = state.file_type_error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            if ui.button("Apply and rescan").clicked() {
                match crate::tree_overview::FileTypes::parse(
                    &state.file_type_include,
                    &state.file_type_exclude,
                )
                .and_then(|types| {
                    types.with_name_patterns(
                        &state.file_name_include_regex,
                        &state.file_name_exclude_regex,
                    )
                })
                .and_then(|types| {
                    types.with_logical_size(
                        &state.file_min_logical_size,
                        &state.file_max_logical_size,
                    )
                }) {
                    Ok(types) => {
                        rescan = state.file_types != types;
                        state.file_types = types;
                        state.file_type_error = None;
                        ui.close();
                    }
                    Err(error) => state.file_type_error = Some(error),
                }
            }
        });
    });
    rescan
}

fn show_exclusion_patterns(
    ui: &mut egui::Ui,
    state: &mut DiskUsageState,
    workload: &crate::workload::WorkloadHandle,
) -> bool {
    let mut rescan = false;
    ui.add_enabled_ui(state.run.is_none(), |ui| {
        ui.menu_button(
            format!(
                "Exclude patterns ({})",
                state.exclusion_patterns.lines.len()
            ),
            |ui| {
                if ui
                    .checkbox(
                        &mut state.exclusion_pattern_gitignore,
                        "Use .gitignore syntax",
                    )
                    .changed()
                {
                    state.exclusion_pattern_import = Default::default();
                    state.exclusion_pattern_error = None;
                }
                let gitignore = state.exclusion_pattern_gitignore;
                ui.label(if gitignore {
                    "Rules apply to folders relative to the scan root."
                } else {
                    "One glob per line. Use / for paths relative to the scan root."
                });
                if let Some(text) = state.exclusion_pattern_import.folder_pattern_controls(
                    ui,
                    workload,
                    &state.initial.dir,
                    gitignore,
                ) {
                    state.exclusion_pattern_input = text;
                    state.exclusion_pattern_error = None;
                }
                let loading = state.exclusion_pattern_import.is_loading();
                let edit = ui.add_enabled(
                    !loading,
                    egui::TextEdit::multiline(&mut state.exclusion_pattern_input)
                        .desired_width(260.0)
                        .desired_rows(5)
                        .char_limit(4096)
                        .hint_text("node_modules\nbuild/**/cache"),
                );
                if edit.changed() {
                    state.exclusion_pattern_error = None;
                }
                if let Some(error) = &state.exclusion_pattern_error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                if ui
                    .add_enabled(!loading, egui::Button::new("Apply and rescan"))
                    .clicked()
                {
                    use crate::tree_overview::DirectoryPatterns;
                    let input = &state.exclusion_pattern_input;
                    let compiled = if gitignore {
                        DirectoryPatterns::compile_gitignore(&state.initial.dir, input)
                    } else {
                        DirectoryPatterns::compile(input)
                    };
                    match compiled {
                        Ok(patterns) => {
                            rescan = patterns.lines != state.exclusion_patterns.lines
                                || patterns.uses_gitignore()
                                    != state.exclusion_patterns.uses_gitignore();
                            state.exclusion_patterns = patterns;
                            state.exclusion_pattern_error = None;
                            ui.close();
                        }
                        Err(error) => state.exclusion_pattern_error = Some(error),
                    }
                }
            },
        );
    });
    rescan
}

fn show_excluded_paths(
    ui: &mut egui::Ui,
    root: &Path,
    scanning: bool,
    paths: &mut std::sync::Arc<BTreeSet<PathBuf>>,
    noun: &str,
) -> bool {
    if paths.is_empty() {
        return false;
    }
    let mut restore = None;
    let mut restore_all = false;
    ui.add_enabled_ui(!scanning, |ui| {
        ui.menu_button(format!("Excluded {noun} ({})", paths.len()), |ui| {
            if ui.button(format!("Restore all {noun}")).clicked() {
                restore_all = true;
                ui.close();
            }
            egui::ScrollArea::vertical()
                .max_height(240.0)
                .show(ui, |ui| {
                    for path in paths.iter() {
                        let relative = path.strip_prefix(root).unwrap_or(path);
                        if ui
                            .button(format!("Restore {}", relative.display()))
                            .clicked()
                        {
                            restore = Some(path.clone());
                            ui.close();
                        }
                    }
                });
        });
    });
    if restore_all {
        *paths = Default::default();
        return true;
    }
    restore.is_some_and(|path| std::sync::Arc::make_mut(paths).remove(&path))
}

pub(super) fn tree_owns_navigation(ctx: &egui::Context, state: &DiskUsageState) -> bool {
    state.mode == DiskUsageMode::Tree
        && ctx
            .data(|data| data.get_temp::<egui::Id>(egui::Id::new("disk-tree-keyboard-focus")))
            .is_some_and(|id| ctx.memory(|memory| memory.has_focus(id)))
}

#[allow(clippy::too_many_arguments)]
fn show_tree(
    ui: &mut egui::Ui,
    state: &mut DiskUsageState,
    t: crate::theme::ThemeColors,
    open_path: &mut Option<(PathBuf, bool)>,
    background_folder: &mut Option<PathBuf>,
    scan_target: &mut Option<(PathBuf, bool)>,
    result_action: &mut Option<DiskUsageAction>,
    copy_report: &mut Option<Result<String, String>>,
    copy_path: &mut Option<(String, &'static str)>,
    save_report: Option<&mut Option<DiskUsageSave>>,
) -> bool {
    let Some(snapshot) = &state.overview else {
        ui.label(
            egui::RichText::new("Scanning directory tree")
                .size(12.0)
                .color(t.text_muted),
        );
        return false;
    };
    ui.horizontal_wrapped(|ui| {
        ui.label("Filter directories");
        let query = ui.add(
            egui::TextEdit::singleline(&mut state.tree_filter.options.query)
                .id(egui::Id::new("disk-tree-filter-input"))
                .char_limit(256)
                .desired_width(180.0)
                .hint_text("Relative path"),
        );
        query.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::TextEdit,
                query.enabled(),
                "Filter disk-usage directories by relative path",
            )
        });
        #[cfg(any(test, feature = "visual-qa"))]
        ui.ctx().data_mut(|data| {
            data.insert_temp(egui::Id::new(("disk-tree-filter", "query")), query.rect)
        });
        for (label, value) in [
            ("Fuzzy", &mut state.tree_filter.options.fuzzy),
            ("Match case", &mut state.tree_filter.options.match_case),
        ] {
            let response = ui.checkbox(value, label);
            #[cfg(any(test, feature = "visual-qa"))]
            ui.ctx().data_mut(|data| {
                data.insert_temp(egui::Id::new(("disk-tree-filter", label)), response.rect)
            });
            #[cfg(not(any(test, feature = "visual-qa")))]
            let _ = response;
        }
        let clear = ui.add_enabled(
            !state.tree_filter.options.query.is_empty(),
            egui::Button::new("Clear"),
        );
        #[cfg(any(test, feature = "visual-qa"))]
        ui.ctx().data_mut(|data| {
            data.insert_temp(egui::Id::new(("disk-tree-filter", "Clear")), clear.rect)
        });
        if clear.clicked() {
            state.tree_filter.options.query.clear();
            query.request_focus();
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.label("Share of");
        for (share, label) in [
            (DiskTreeShare::Root, "Root"),
            (DiskTreeShare::Parent, "Parent"),
            (DiskTreeShare::Branch, "Focused branch"),
            (DiskTreeShare::LargestSibling, "Largest sibling"),
        ] {
            if share == DiskTreeShare::Branch && state.tree_filter.options.branch.is_none() {
                continue;
            }
            let response = ui.selectable_value(&mut state.tree_share, share, label)
                .on_hover_text(match share {
                    DiskTreeShare::LargestSibling => "Compare to the largest observed folder with the same represented parent, including hidden rows.",
                    _ => "Uses full snapshot totals. Parent is the nearest represented ancestor; a top-level row uses the scan root.",
                });
            #[cfg(any(test, feature = "visual-qa"))]
            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("disk-tree-share", label)), response.rect));
            #[cfg(not(any(test, feature = "visual-qa")))]
            let _ = response;
        }
    });
    let comparison = state
        .saved_summary
        .as_ref()
        .filter(|_| state.run.is_none() && state.error.is_none())
        .and_then(|baseline| baseline.comparable_directories(snapshot));
    let count = snapshot.metric == crate::disk_usage_metric::Metric::FileCount;
    ui.horizontal_wrapped(|ui| {
        for (value, label, hint) in [
            (&mut state.tree_show_full_paths, "Full paths", "Show absolute folder paths in the tree."),
            (&mut state.tree_show_share_bars, "Share bars", "Turn off the bars to show percentages as text."),
        ] {
            let response = ui.checkbox(value, label).on_hover_text(hint);
            #[cfg(test)]
            ui.ctx().data_mut(|data| {
                data.insert_temp(egui::Id::new(("disk-tree-display", label)), response.rect);
            });
            #[cfg(not(test))]
            let _ = response;
        }
        let counts = ui.checkbox(&mut state.tree_show_file_counts, "Show file counts")
            .on_hover_text("Show the number of files observed in each directory subtree.");
        #[cfg(test)]
        ui.ctx().data_mut(|data| {
            data.insert_temp(egui::Id::new("disk-tree-show-file-counts"), counts.rect);
        });
        #[cfg(not(test))]
        let _ = counts;
        ui.checkbox(&mut state.tree_show_latest_modified, "Show latest modification")
            .on_hover_text("Latest observed modification among included entries in each subtree.");
        if state.saved_summary.is_some() {
            ui.add_enabled(
                comparison.is_some(),
                egui::Checkbox::new(&mut state.tree_show_baseline_change, "Show change from baseline"),
            ).on_hover_text("Compare folders with the same path in both scans.")
                .on_disabled_hover_text("Requires comparable scans and saved directory rows.");
        }
        let label = ui.label(if count { "Minimum entries" } else { "Minimum size" });
        ui.add(
            egui::TextEdit::singleline(&mut state.tree_minimum_input)
                .desired_width(92.0)
                .char_limit(32)
                .hint_text(if count { "e.g. 100" } else { "e.g. 10 MiB" }),
        ).labelled_by(label.id)
            .on_hover_text("Filter by observed subtree totals in this scan.");
        ui.label("Levels");
        let levels = &mut state.tree_filter.options.max_levels;
        egui::ComboBox::from_id_salt("disk-tree-levels")
            .selected_text(levels.map_or_else(|| "All".into(), |level| level.to_string()))
            .show_ui(ui, |ui| {
                ui.selectable_value(levels, None, "All");
                for level in 1..=12 {
                    ui.selectable_value(levels, Some(level), level.to_string());
                }
            })
            .response
            .on_hover_text("Limit displayed levels of the compressed tree. Subtree totals stay the same.");
        let top = &mut state.tree_filter.options.top_folders;
        egui::ComboBox::from_id_salt("disk-tree-top-folders")
            .selected_text(top.map_or_else(|| "All folders".into(), |limit| format!("Top {limit} folders")))
            .show_ui(ui, |ui| {
                ui.selectable_value(top, None, "All folders");
                for limit in [10, 25, 50, 100, 250] {
                    ui.selectable_value(top, Some(limit), format!("Top {limit} folders"));
                }
            })
            .response
            .on_hover_text("Rank eligible folders by the current scan metric. Keep ancestor rows for context and use Order to arrange the results.");
        ui.label("Order");
        let sort = &mut state.tree_filter.options.sort;
        egui::ComboBox::from_id_salt("disk-tree-order")
            .selected_text(sort.label())
            .show_ui(ui, |ui| {
                for option in crate::tree_filter::Sort::ALL {
                    ui.selectable_value(sort, option, option.label());
                }
            })
            .response
            .on_hover_text("Sort sibling folders by size, name, latest observed modification, or observed file count. Each subtree stays together.");
    });
    let comparison = comparison.filter(|_| state.tree_show_baseline_change);
    let minimum = state.tree_minimum_input.trim();
    let threshold = if minimum.is_empty() {
        Ok(0)
    } else if count {
        minimum
            .parse()
            .map_err(|_| "Enter a whole number of entries")
    } else {
        crate::query::parse_bytes(minimum)
    };
    let threshold_valid = threshold.is_ok();
    match threshold {
        Ok(value) => state.tree_filter.options.minimum = value,
        Err(error) => {
            ui.colored_label(t.accent_red, error);
        }
    }

    let mut reset_scroll = state.tree_filter.search_changed();
    state.tree_filter.refresh(&snapshot.root, &snapshot.nodes);
    if let Some(branch) = &state.tree_filter.options.branch {
        let parent = state
            .tree_filter
            .branch_index
            .and_then(|index| state.tree_filter.parents[index])
            .map(|index| &snapshot.nodes[index].path);
        let (destination, map) = ui
            .horizontal_wrapped(|ui| {
                let clear = ui.button("Show whole tree").clicked();
                let up = ui.add_enabled(parent.is_some(), egui::Button::new("Parent branch"));
                if let Some(parent) = parent {
                    up.clone().on_hover_text(parent.display().to_string());
                }
                #[cfg(test)]
                ui.ctx().data_mut(|data| {
                    data.insert_temp(egui::Id::new("disk-tree-parent-branch"), up.rect);
                });
                let map = ui.add_enabled(
                    state.tree_filter.branch_index.is_some(),
                    egui::Button::new("Show branch on Map"),
                );
                #[cfg(test)]
                ui.ctx().data_mut(|data| {
                    data.insert_temp(egui::Id::new("disk-tree-show-branch-map"), map.rect);
                });
                ui.add(egui::Label::new(branch.to_string_lossy()).truncate())
                    .on_hover_text(branch.display().to_string());
                let destination = if clear {
                    Some(None)
                } else if up.clicked() {
                    parent.cloned().map(Some)
                } else {
                    None
                };
                (destination, map.clicked())
            })
            .inner;
        if map {
            let path = branch.clone();
            focus_disk_usage_map(state, &path);
            return false;
        }
        if let Some(destination) = destination {
            state.tree_filter.options.branch = destination;
            if state.tree_filter.options.branch.is_none()
                && state.tree_share == DiskTreeShare::Branch
            {
                state.tree_share = DiskTreeShare::Root;
            }
            reset_scroll = true;
            state.tree_filter.refresh(&snapshot.root, &snapshot.nodes);
        }
    }

    ui.horizontal_wrapped(|ui| {
        let searching = state.tree_filter.options.filtering();
        let collapse = ui.add_enabled(
            !searching && state.tree_filter.has_children.iter().any(|&value| value),
            egui::Button::new("Collapse all"),
        );
        let expand = ui.add_enabled(
            !state.tree_filter.options.collapsed.is_empty(),
            egui::Button::new("Expand all"),
        );
        #[cfg(any(test, feature = "visual-qa"))]
        ui.ctx().data_mut(|data| {
            data.insert_temp(egui::Id::new(("disk-tree-collapse", "all")), collapse.rect);
            data.insert_temp(egui::Id::new(("disk-tree-expand", "all")), expand.rect);
        });
        if collapse.clicked() {
            state.tree_filter.options.collapsed = snapshot
                .nodes
                .iter()
                .enumerate()
                .filter(|(index, _)| state.tree_filter.has_children[*index])
                .map(|(_, node)| node.path.clone())
                .collect();
        }
        if expand.clicked() {
            state.tree_filter.options.collapsed.clear();
        }
        let name = ui
            .add(
                egui::TextEdit::singleline(&mut state.tree_collapse_name)
                    .desired_width(110.0)
                    .char_limit(255)
                    .hint_text("Folder name"),
            )
            .on_hover_text(
                "Exact, case-sensitive folder name within the focused branch or whole tree.",
            );
        let named = ui.add_enabled(
            !searching && !state.tree_collapse_name.is_empty(),
            egui::Button::new("Collapse by name"),
        );
        #[cfg(test)]
        ui.ctx().data_mut(|data| {
            data.insert_temp(egui::Id::new("disk-tree-collapse-named"), named.rect);
        });
        if named.clicked()
            || (named.enabled()
                && name.lost_focus()
                && ui.input(|i| i.key_pressed(egui::Key::Enter)))
        {
            state.tree_filter.collapse_named(
                &snapshot.root,
                &snapshot.nodes,
                &state.tree_collapse_name,
            );
        }
        if searching && !state.tree_filter.options.collapsed.is_empty() {
            ui.small("Search reveals collapsed branches");
        }
    });
    state.tree_filter.refresh(&snapshot.root, &snapshot.nodes);
    if state.tree_filter.hidden_by_collapse > 0 {
        ui.small(format!(
            "{} rows hidden in collapsed branches",
            state.tree_filter.hidden_by_collapse
        ));
    }
    ui.small(format!("{} matching directories · {} shown with ancestor context · {} loaded. Values remain full subtree totals.", state.tree_filter.matches, state.tree_filter.indices.len(), snapshot.nodes.len()));
    let (copy, keyboard) = ui.horizontal_wrapped(|ui| {
        let copy = ui.add_enabled(threshold_valid && state.run.is_none() && state.error.is_none() && !state.tree_filter.indices.is_empty(), egui::Button::new(format!("Copy visible CSV ({})", state.tree_filter.indices.len())))
            .on_hover_text("Copy shown compressed directory rows in view order, with full subtree totals, ancestor-context markers, active filter, displayed shares and partial-scan flags. Nested totals must not be summed. Up to 1 MiB; no extra reads.");
        #[cfg(any(test, feature = "visual-qa"))]
        ui.ctx()
            .data_mut(|data| data.insert_temp(egui::Id::new("disk-usage-copy-csv"), copy.rect));
        let keyboard_id = egui::Id::new(("disk-tree-navigation", &snapshot.root));
        let keyboard = ui.scope_builder(egui::UiBuilder::new().id(keyboard_id), |ui| {
            ui.add_enabled(
                !state.tree_filter.indices.is_empty(),
                egui::Button::new("Keyboard navigation"),
            )
            .on_hover_text("↑/↓ select a folder · ← parent branch · → focus branch · Enter open in pane")
        }).inner;
        ui.ctx().data_mut(|data| {
            data.insert_temp(egui::Id::new("disk-tree-keyboard-focus"), keyboard.id);
        });
        if let Some(save_report) = save_report
            && ui.add_enabled(copy.enabled(), egui::Button::new("Save visible CSV")).clicked()
        {
            *save_report = Some(DiskUsageSave {
                path: snapshot.root.join("disk-usage-tree.csv"),
                numbered: true,
                report: crate::disk_usage_export::visible_csv(snapshot, &state.tree_filter, state.tree_share, comparison.as_ref()),
            });
        }
        (copy, keyboard)
    }).inner;
    if copy.clicked() {
        *copy_report = Some(crate::disk_usage_export::visible_csv(
            snapshot,
            &state.tree_filter,
            state.tree_share,
            comparison.as_ref(),
        ));
    }
    if state.tree_filter.indices.is_empty() && !snapshot.nodes.is_empty() {
        ui.label("No matching directories.");
        return false;
    }
    if snapshot.nodes.is_empty() {
        ui.label(
            egui::RichText::new("No directories found")
                .size(12.0)
                .color(t.text_muted),
        );
        return false;
    }

    if keyboard.clicked() {
        keyboard.request_focus();
    }
    let keyboard_active = keyboard.has_focus() && !egui::Popup::is_any_open(ui.ctx());
    ui.memory_mut(|memory| {
        memory.set_focus_lock_filter(
            keyboard.id,
            egui::EventFilter {
                horizontal_arrows: true,
                vertical_arrows: true,
                ..Default::default()
            },
        );
    });

    let filter = &mut state.tree_filter;
    let scroll_salt = ("compressed-tree", &snapshot.root);
    let mut scroll = egui::ScrollArea::vertical().id_salt(scroll_salt);
    if reset_scroll {
        scroll = scroll.vertical_scroll_offset(0.0);
    }
    let mut selected = None;
    let mut branch_destination = None;
    if keyboard_active {
        let previous = state.tree_cursor.as_ref().and_then(|path| {
            filter
                .indices
                .iter()
                .position(|&index| snapshot.nodes[index].path == *path)
        });
        let (up, down, home, end, left, right, enter) = ui.input_mut(|input| {
            let mut key = |key| input.consume_key(egui::Modifiers::NONE, key);
            (
                key(egui::Key::ArrowUp),
                key(egui::Key::ArrowDown),
                key(egui::Key::Home),
                key(egui::Key::End),
                key(egui::Key::ArrowLeft),
                key(egui::Key::ArrowRight),
                key(egui::Key::Enter),
            )
        });
        let row = previous.unwrap_or_default();
        let last = filter.indices.len() - 1;
        let row = if home {
            0
        } else if end {
            last
        } else if up {
            row.saturating_sub(1)
        } else if down {
            (row + 1).min(last)
        } else {
            row
        };
        let index = filter.indices[row];
        let node = &snapshot.nodes[index];
        selected = Some(index);
        if previous != Some(row) || reset_scroll {
            state.tree_cursor = Some(node.path.clone());
            let stride = ROW_HEIGHT + ui.spacing().item_spacing.y;
            let top = stride * row as f32;
            let offset = if reset_scroll {
                0.0
            } else {
                egui::scroll_area::State::load(
                    ui.ctx(),
                    ui.make_persistent_id(egui::IdSalt::new(scroll_salt)),
                )
                .map_or(0.0, |state| state.offset.y)
            };
            let bottom = (top + ROW_HEIGHT - ui.available_height()).max(0.0);
            scroll = scroll.vertical_scroll_offset(offset.clamp(bottom.min(top), top));
        }
        if left {
            let parent = filter.parents[filter.branch_index.unwrap_or(index)];
            if previous.is_some() && (filter.branch_index.is_some() || parent.is_some()) {
                branch_destination = Some(parent.map(|parent| snapshot.nodes[parent].path.clone()));
            }
        } else if right && previous.is_some() && filter.branch_index != Some(index) {
            branch_destination = Some(Some(node.path.clone()));
        } else if enter && previous.is_some() && !node.unreadable {
            *open_path = Some((node.path.clone(), true));
        }
    }

    let mut toggle_branch = None;
    let mut focus_branch = None;
    let mut map_branch = None;
    let mut exclude = None;
    scroll.auto_shrink([false, false]).show_rows(
        ui,
        ROW_HEIGHT,
        state.tree_filter.indices.len(),
        |ui, range| {
            for row in range {
                let index = state.tree_filter.indices[row];
                let node = &snapshot.nodes[index];
                let measurement = state
                    .tree_share
                    .measure(&state.tree_filter, snapshot, index);
                let denominator = measurement.value;
                let share = measurement.tenths;
                #[cfg(any(test, feature = "visual-qa"))]
                ui.ctx().data_mut(|data| {
                    data.insert_temp(
                        egui::Id::new(("disk-tree-share-value", &node.path)),
                        (denominator, share),
                    )
                });
                let indentation = node
                    .depth
                    .saturating_sub(state.tree_filter.base_depth)
                    .min(12) as f32
                    * 14.0;
                let text_color = if node.unreadable {
                    t.accent_warning
                } else {
                    t.text_secondary
                };
                ui.horizontal(|ui| {
                    ui.add_space(indentation);
                    let closed = state.tree_filter.options.collapsed.contains(&node.path);
                    ui.allocate_ui_with_layout(
                        egui::vec2(32.0, ROW_HEIGHT - 2.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.set_min_size(egui::vec2(32.0, ROW_HEIGHT - 2.0));
                            if state.tree_filter.has_children[index] {
                                let action = if closed { "Expand" } else { "Collapse" };
                                let response = ui
                                    .add_enabled(
                                        !state.tree_filter.options.filtering(),
                                        egui::Button::new(if closed { "+" } else { "−" })
                                            .min_size(egui::vec2(18.0, 18.0)),
                                    )
                                    .on_hover_text(format!(
                                        "{action} {} (search temporarily reveals branches)",
                                        node.path.display()
                                    ));
                                response.widget_info(|| {
                                    egui::WidgetInfo::labeled(
                                        egui::WidgetType::Button,
                                        response.enabled(),
                                        format!("{action} {}", node.path.display()),
                                    )
                                });
                                #[cfg(any(test, feature = "visual-qa"))]
                                ui.ctx().data_mut(|data| {
                                    data.insert_temp(
                                        egui::Id::new(("disk-tree-collapse", &node.path)),
                                        response.rect,
                                    )
                                });
                                if response.clicked() {
                                    toggle_branch = Some(node.path.clone());
                                }
                            }
                        },
                    );
                    let suffix = if node.unreadable {
                        " (unreadable)"
                    } else if !state.tree_filter.direct[index] {
                        " (context)"
                    } else {
                        ""
                    };
                    let share_width = if state.tree_show_share_bars {
                        74.0
                    } else {
                        48.0
                    };
                    let metrics_width = share_width
                        + if state.tree_show_file_counts {
                            171.0
                        } else {
                            96.0
                        };
                    let raw_width = if !count
                        && matches!(
                            state.size_units,
                            SizeUnits::Bytes | SizeUnits::Kibibytes | SizeUnits::Kilobytes
                        ) {
                        54.0
                    } else {
                        0.0
                    };
                    let date_width = if state.tree_show_latest_modified {
                        104.0
                    } else {
                        0.0
                    };
                    let change_width = if comparison.is_some() {
                        110.0 + raw_width
                    } else {
                        0.0
                    };
                    let label_width = (ui.available_width()
                        - metrics_width
                        - raw_width
                        - date_width
                        - change_width)
                        .max(80.0);
                    let label = if state.tree_show_full_paths {
                        node.path.to_string_lossy()
                    } else {
                        std::borrow::Cow::Borrowed(node.label.as_str())
                    };
                    let mut name = egui::RichText::new(format!("{label}{suffix}"))
                        .size(12.0)
                        .color(text_color);
                    if selected == Some(index) {
                        name = name.background_color(ui.visuals().selection.bg_fill);
                    }
                    let response = ui
                        .allocate_ui_with_layout(
                            egui::vec2(label_width, ROW_HEIGHT - 2.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.set_min_size(egui::vec2(label_width, ROW_HEIGHT - 2.0));
                                ui.add(
                                    egui::Label::new(name)
                                        .halign(egui::Align::Min)
                                        .truncate()
                                        .sense(Sense::click()),
                                )
                            },
                        )
                        .inner
                        .on_hover_text(format!(
                            "{}\n{} files | {}: {} | {} unavailable measurements{}",
                            node.path.display(),
                            node.files,
                            snapshot.metric.label(),
                            snapshot
                                .metric
                                .text(node.bytes, node.measurement, state.size_units),
                            node.measurement.unknown,
                            if node.measurement.overflowed {
                                " · overflowed"
                            } else {
                                ""
                            }
                        ));
                    #[cfg(any(test, feature = "visual-qa"))]
                    ui.ctx().data_mut(|data| {
                        data.insert_temp(
                            egui::Id::new(("disk-tree-node", &node.path)),
                            response.rect,
                        )
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new(snapshot.metric.text(
                                node.bytes,
                                node.measurement,
                                state.size_units,
                            ))
                            .size(11.0)
                            .color(t.text_muted),
                        );
                        let share_label = share_text(share);
                        let share_response = if state.tree_show_share_bars {
                            ui.add(
                                egui::ProgressBar::new(
                                    share.unwrap_or(0).min(1000) as f32 / 1000.0,
                                )
                                .desired_width(share_width)
                                .text(share_label),
                            )
                        } else {
                            ui.add_sized(
                                [share_width, 0.0],
                                egui::Label::new(
                                    egui::RichText::new(share_label)
                                        .size(11.0)
                                        .color(t.text_muted),
                                ),
                            )
                        };
                        share_response.on_hover_text(format!(
                            "{} / {} {} {} · {}{}",
                            node.bytes,
                            denominator,
                            snapshot.metric.key(),
                            snapshot.metric.unit(),
                            measurement.path.display(),
                            if snapshot.cancelled
                                || snapshot.truncated
                                || snapshot.inaccessible_count > 0
                            {
                                " · partial scan"
                            } else {
                                ""
                            }
                        ));
                        if let Some(comparison) = &comparison {
                            let difference =
                                comparison.difference(&node.path, node.bytes, node.measurement);
                            let text = difference.map_or_else(
                                || "—".to_owned(),
                                |change| {
                                    disk_usage_change_label(
                                        snapshot.metric,
                                        state.size_units,
                                        change,
                                    )
                                },
                            );
                            ui.label(egui::RichText::new(text).size(10.0).color(t.text_muted))
                                .on_hover_text("Change from the saved baseline");
                        }
                        if state.tree_show_latest_modified {
                            ui.label(
                                egui::RichText::new(crate::search::modified_label(
                                    node.latest_modified,
                                ))
                                .size(10.0)
                                .color(t.text_muted),
                            )
                            .on_hover_text("Latest observed modification among included entries");
                        }
                        let count = state.tree_show_file_counts.then(|| {
                            ui.label(
                                egui::RichText::new(format!("{} files", node.files))
                                    .size(10.0)
                                    .color(t.text_muted),
                            )
                        });
                        #[cfg(test)]
                        ui.ctx().data_mut(|data| {
                            data.insert_temp(
                                egui::Id::new(("disk-tree-file-count", &node.path)),
                                count.is_some(),
                            );
                        });
                        #[cfg(not(test))]
                        let _ = count;
                    });
                    let can_open_background =
                        state.run.is_none() && state.error.is_none() && !node.unreadable;
                    response.context_menu(|ui| {
                        copy_disk_usage_path(ui, &node.path, copy_path);
                        if let Some(open) =
                            scan_result_location_menu(ui, &node.path, true, can_open_background)
                        {
                            *result_action = Some(open);
                        }
                        if ui
                            .add_enabled(
                                can_open_background,
                                egui::Button::new("Open in background tab"),
                            )
                            .clicked()
                        {
                            *background_folder = Some(node.path.clone());
                            ui.close();
                        }
                        if ui.button("Show branch on Map").clicked() {
                            map_branch = Some(node.path.clone());
                            ui.close();
                        }
                        if ui.button("Focus this branch").clicked() {
                            focus_branch = Some(node.path.clone());
                            ui.close();
                        }
                        if ui
                            .add_enabled(can_open_background, egui::Button::new("Scan this folder"))
                            .clicked()
                        {
                            *scan_target = Some((node.path.clone(), true));
                            ui.close();
                        }
                        if ui
                            .add_enabled(
                                state.run.is_none()
                                    && state.excluded_directories.len()
                                        < crate::tree_overview::EXCLUDED_DIRECTORY_CAP,
                                egui::Button::new("Exclude folder from scan"),
                            )
                            .clicked()
                        {
                            exclude = Some(node.path.clone());
                            ui.close();
                        }
                    });
                    // A snapshot from the previous root may be on screen while
                    // a rescan runs; acting on it would navigate by stale data
                    // and silently cancel the new scan.
                    if state.run.is_none() && can_open_background && response.middle_clicked() {
                        *background_folder = Some(node.path.clone());
                    } else if state.run.is_none() && response.clicked() && !node.unreadable {
                        *open_path = Some((node.path.clone(), true));
                    }
                });
            }
        },
    );
    if let Some(path) = map_branch {
        focus_disk_usage_map(state, &path);
        return false;
    }
    if let Some(destination) = branch_destination.or_else(|| focus_branch.map(Some)) {
        state.tree_filter.options.branch = destination;
        if state.tree_filter.options.branch.is_none() && state.tree_share == DiskTreeShare::Branch {
            state.tree_share = DiskTreeShare::Root;
        }
        ui.ctx().request_repaint();
    }
    if let Some(path) = toggle_branch
        && !state.tree_filter.options.collapsed.remove(&path)
    {
        state.tree_filter.options.collapsed.insert(path);
    }
    let Some(path) = exclude else {
        return false;
    };
    exclude_disk_usage_folder(state, path)
}

fn exclude_disk_usage_folder(state: &mut DiskUsageState, path: PathBuf) -> bool {
    if path == state.initial.dir
        || !path.starts_with(&state.initial.dir)
        || state.excluded_directories.len() >= crate::tree_overview::EXCLUDED_DIRECTORY_CAP
        || state.excluded_directories.contains(&path)
    {
        return false;
    }
    if state
        .tree_filter
        .options
        .branch
        .as_ref()
        .is_some_and(|branch| branch.starts_with(&path))
    {
        state.tree_filter.options.branch = None;
        if state.tree_share == DiskTreeShare::Branch {
            state.tree_share = DiskTreeShare::Root;
        }
    }
    std::sync::Arc::make_mut(&mut state.excluded_directories).insert(path)
}

#[cfg(test)]
mod tests {
    #[test]
    fn disk_usage_favorite_selects_path_even_when_labels_match() {
        let mut bookmarks = crate::bookmarks::Bookmarks::default();
        bookmarks.add("Archive", "/first");
        bookmarks.add("Archive", "/second");
        let path = PathBuf::from("/second");
        let ctx = egui::Context::default();
        let mut query = " SECOND ".to_owned();
        let mut frame = |events| {
            let mut selected = None;
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    selected = show_bookmarked_scan_roots(
                        ui,
                        Path::new("/first"),
                        &bookmarks.items,
                        &mut query,
                    )
                },
            ));
            selected
        };
        frame(Vec::new());
        assert!(
            ctx.data(|data| data.get_temp::<egui::Rect>(egui::Id::new((
                "disk-usage-favorite",
                Path::new("/first")
            )),))
                .is_none()
        );
        let pos = ctx
            .data(|data| data.get_temp::<egui::Rect>(egui::Id::new(("disk-usage-favorite", &path))))
            .unwrap()
            .center();
        frame(vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            let selected = frame(vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }]);
            assert_eq!(selected.as_ref(), (!pressed).then_some(&path));
        }
    }
    #[test]
    fn forgetting_a_recent_scan_keeps_other_paths_in_order() {
        let paths = [
            PathBuf::from("/first"),
            PathBuf::from("/first/archive"),
            PathBuf::from("/last"),
        ];
        let mut recent = std::collections::VecDeque::from(paths.clone());
        let mut query = " ARCHIVE ".to_owned();
        let ctx = egui::Context::default();
        let mut frame = |events| {
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    assert!(
                        show_recent_disk_usage_roots(ui, &paths[0], &mut recent, &mut query)
                            .is_none()
                    )
                },
            ));
        };
        frame(Vec::new());
        assert!(
            ctx.data(|data| data
                .get_temp::<egui::Rect>(egui::Id::new(("disk-usage-forget-recent", &paths[0])),))
                .is_none()
        );
        let pos = ctx
            .data(|data| {
                data.get_temp::<egui::Rect>(egui::Id::new(("disk-usage-forget-recent", &paths[1])))
            })
            .unwrap()
            .center();
        frame(vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            frame(vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
        assert_eq!(recent, [paths[0].clone(), paths[2].clone()]);
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn volume_sort_compares_capacity_and_used_ratios_with_unknowns_last() {
        let roots = [
            PathBuf::from("/a"),
            PathBuf::from("/b"),
            PathBuf::from("/c"),
        ];
        let mut state = MountedVolumeSpace::default();
        state.results.insert(
            roots[1].clone(),
            Some(crate::native_effect::VolumeSpace {
                total_bytes: 100,
                available_bytes: 80,
                used_bytes: 20,
                reserved_free_bytes: 0,
            }),
        );
        state.results.insert(
            roots[2].clone(),
            Some(crate::native_effect::VolumeSpace {
                total_bytes: 50,
                available_bytes: 35,
                used_bytes: 15,
                reserved_free_bytes: 0,
            }),
        );
        let mut order: Vec<_> = roots.iter().collect();
        state.sort = VolumeSort::Available;
        state.sort_roots(&mut order);
        assert_eq!(order, [&roots[1], &roots[2], &roots[0]]);
        state.sort = VolumeSort::UsedPercent;
        state.sort_roots(&mut order);
        assert_eq!(order, [&roots[2], &roots[1], &roots[0]]);
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn mounted_volume_space_retains_partial_results_after_worker_finishes() {
        let (sender, receiver) = std::sync::mpsc::channel();
        let mut state = MountedVolumeSpace {
            receiver: Some(receiver),
            ..Default::default()
        };
        let root = PathBuf::from("/");
        let missing = PathBuf::from("/unavailable");
        sender
            .send((
                root.clone(),
                Some(crate::native_effect::VolumeSpace {
                    total_bytes: 100,
                    available_bytes: 20,
                    used_bytes: 70,
                    reserved_free_bytes: 10,
                }),
            ))
            .unwrap();
        state.poll();
        assert_eq!(state.results[&root].unwrap().available_bytes, 20);
        assert!(state.receiver.is_some());
        sender.send((missing.clone(), None)).unwrap();
        drop(sender);
        state.poll();
        assert!(state.results[&missing].is_none());
        assert!(state.receiver.is_none());
        assert_eq!(state.results[&root].unwrap().total_bytes, 100);
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn volume_filter_preserves_native_paths_and_list_order() {
        let a = PathBuf::from("/Volumes/Archive A");
        let b = PathBuf::from("/mnt/ARCHIVE B");
        let filesystem = |name: &str, read_only| crate::native_effect::MountedFilesystem {
            name: name.into(),
            read_only,
            source: format!("test-{name}"),
        };
        let roots = BTreeMap::from([
            (PathBuf::from("/"), filesystem("apfs", false)),
            (a.clone(), filesystem("apfs", false)),
            (b.clone(), filesystem("nfs", true)),
        ]);
        assert_eq!(matching_volume_roots(&roots, " archive "), [&a, &b]);
        assert_eq!(matching_volume_roots(&roots, "/MNT/"), [&b]);
        assert_eq!(matching_volume_roots(&roots, "NFS"), [&b]);
        assert_eq!(matching_volume_roots(&roots, "Read-only"), [&b]);
        assert_eq!(matching_volume_roots(&roots, "TEST-NFS"), [&b]);
        assert!(matching_volume_roots(&roots, "missing").is_empty());
    }
    use super::*;

    fn entry(name: &str, is_dir: bool) -> FileEntry {
        let path = PathBuf::from("/fixture").join(name);
        let extension = path
            .extension()
            .map(|ext| ext.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        FileEntry {
            symlink: None,
            permissions: None,
            allocated_size: None,
            hard_links: None,
            owner_uid: None,
            owner_gid: None,
            accessed: None,
            created: None,
            accessed_str: "Unavailable".into(),
            created_str: "Unavailable".into(),
            changed: None,
            changed_str: "Unavailable".into(),
            name_lower: name.to_lowercase(),
            sort_key: crate::panel::diacritic_sort_key(&name.to_lowercase()),
            name: name.to_string(),
            path,
            identity: crate::panel::ListingIdentity::Unavailable,
            is_dir,
            size: 1,
            extension,
            modified: None,
            modified_str: String::new(),
            size_str: "1 B".to_string(),
        }
    }

    #[test]
    fn cleanup_colors_distinguish_folder_names_from_containing_tiles() {
        let root = Path::new("/fixture");
        let candidates = BTreeSet::from([root.join("project/node_modules")]);
        let build_directories = BTreeSet::from([root.join("project/target")]);
        for (name, is_dir, expected) in [
            ("project", true, MapColor::ContainsCleanupCandidates),
            ("project/node_modules", true, MapColor::CacheName),
            ("project/target/release", true, MapColor::BuildName),
            ("project-other", true, MapColor::OtherContents),
            ("plain/target", true, MapColor::OtherContents),
            ("target", false, MapColor::OtherContents),
        ] {
            let mut item = entry(name, is_dir);
            item.path = root.join(name);
            assert_eq!(
                MapColor::cleanup(
                    root,
                    Some(&item),
                    Some(&candidates),
                    Some(&build_directories)
                ),
                expected
            );
        }
        assert!(
            cleanup_folder(
                Path::new("/fixture/target"),
                Path::new("/fixture/target/src"),
                None
            )
            .is_none()
        );
    }

    #[test]
    fn map_age_colors_distinguish_boundaries_and_missing_times() {
        use std::time::{Duration, UNIX_EPOCH};
        let now = UNIX_EPOCH + Duration::from_secs(90 * 86_400);
        let age = |days: u64| MapColor::age(Some(now - Duration::from_secs(days * 86_400)), now);
        assert_eq!(age(6), MapColor::Recent);
        assert_eq!(age(7), MapColor::LastMonth);
        assert_eq!(age(29), MapColor::LastMonth);
        assert_eq!(age(30), MapColor::Older);
        assert_eq!(MapColor::age(None, now), MapColor::UnknownAge);
    }

    #[test]
    fn tile_search_matches_relative_paths_and_excludes_aggregate_tiles() {
        let root = Path::new("/fixture");
        let mut item = entry("Résumé.ZIP", false);
        item.path = root.join("Exports/Résumé.ZIP");
        assert!(tile_matches(Some(&item), root, "résumé.zip"));
        assert!(tile_matches(Some(&item), root, "exports/rés"));
        assert!(!tile_matches(Some(&item), root, "fixture"));
        assert!(!tile_matches(None, root, "other"));
        assert!(tile_matches(None, root, ""));
    }

    #[test]
    fn map_breadcrumb_click_jumps_to_the_selected_ancestor() {
        let ctx = egui::Context::default();
        let root = Path::new("/fixture");
        let branches = [
            "first",
            "first/compressed/second",
            "first/compressed/second/current",
        ]
        .map(|path| root.join(path));
        let frame = |events| {
            let mut destination = None;
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| destination = map_breadcrumb_destination(ui, root, &branches),
            ));
            destination
        };
        assert_eq!(frame(Vec::new()), None);
        let pos = ctx
            .data(|data| {
                data.get_temp::<egui::Rect>(egui::Id::new(("disk-map-ancestor", &branches[0])))
            })
            .unwrap()
            .center();
        assert_eq!(frame(vec![egui::Event::PointerMoved(pos)]), None);
        assert_eq!(
            frame(vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }]),
            None
        );
        assert_eq!(
            frame(vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }]),
            Some(1)
        );
    }

    #[test]
    fn map_legend_and_path_copy_keep_the_current_view_open() {
        let ctx = egui::Context::default();
        let archive = entry("a b#.zip", false);
        #[cfg(unix)]
        let archive = {
            let mut archive = archive;
            let temp = crate::testutil::TempDir::new();
            let link = temp.path().join("link");
            std::os::unix::fs::symlink("../archive target.zip", &link).unwrap();
            archive.symlink = FileEntry::observe_lexical(link).unwrap().symlink;
            archive
        };
        let items = [
            (archive, 10),
            (entry("photos", true), 20),
            (entry("notes.txt", false), 15),
        ];
        let mut highlight = None;
        let mut opened = None;
        let mut copied = None;
        let mut frame = |events,
                         highlight: &mut Option<MapColor>,
                         copied: &mut Option<(String, &'static str)>| {
            let mut explore = None;
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 500.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    show_map(
                        ui,
                        MapView {
                            items: &items,
                            scan_finished: true,
                            allow_result_actions: true,
                            snapshot: None,
                            branch: None,
                        },
                        crate::theme::ThemeColors::dark(),
                        &mut opened,
                        &mut explore,
                        MapAppearance {
                            mode: MapColorMode::Type,
                            comparison: None,
                            units: SizeUnits::default(),
                            root: Path::new("/fixture"),
                            cleanup_paths: None,
                            query: "",
                            highlight,
                        },
                        copied,
                    )
                },
            ));
            explore
        };
        frame(Vec::new(), &mut highlight, &mut copied);
        let pos = ctx
            .data(|data| {
                data.get_temp::<egui::Rect>(egui::Id::new((
                    "disk-map-legend",
                    Kind::Archive.label(),
                )))
            })
            .unwrap()
            .center();
        for expected in [Some(MapColor::Type(Kind::Archive)), None] {
            frame(
                vec![egui::Event::PointerMoved(pos)],
                &mut highlight,
                &mut copied,
            );
            for pressed in [true, false] {
                frame(
                    vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    }],
                    &mut highlight,
                    &mut copied,
                );
            }
            assert_eq!(highlight, expected);
        }
        let path = &items[0].0.path;
        for (menu_id, expected, label) in [
            ("disk-usage-copy-path", "/fixture/a b#.zip", "path"),
            (
                "disk-usage-copy-url",
                "file:///fixture/a%20b%23.zip",
                "file URL",
            ),
            #[cfg(unix)]
            (
                "disk-usage-copy-target",
                "../archive target.zip",
                "link target",
            ),
        ] {
            let pos = ctx
                .data(|data| data.get_temp::<egui::Rect>(egui::Id::new(("disk-map-tile", path))))
                .unwrap()
                .center();
            frame(
                vec![egui::Event::PointerMoved(pos)],
                &mut highlight,
                &mut copied,
            );
            for pressed in [true, false] {
                frame(
                    vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Secondary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    }],
                    &mut highlight,
                    &mut copied,
                );
            }
            frame(Vec::new(), &mut highlight, &mut copied);
            let pos = ctx
                .data(|data| data.get_temp::<egui::Rect>(egui::Id::new((menu_id, path.as_path()))))
                .unwrap()
                .center();
            frame(
                vec![egui::Event::PointerMoved(pos)],
                &mut highlight,
                &mut copied,
            );
            for pressed in [true, false] {
                frame(
                    vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    }],
                    &mut highlight,
                    &mut copied,
                );
            }
            assert_eq!(copied.take(), Some((expected.to_owned(), label)));
        }
        for (entry, _) in &items {
            let pos = ctx
                .data(|data| {
                    data.get_temp::<egui::Rect>(egui::Id::new(("disk-map-tile", &entry.path)))
                })
                .unwrap()
                .center();
            frame(
                vec![egui::Event::PointerMoved(pos)],
                &mut highlight,
                &mut copied,
            );
            for pressed in [true, false] {
                let action = frame(
                    vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Middle,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    }],
                    &mut highlight,
                    &mut copied,
                );
                match action {
                    Some(MapNavigation::OpenBackground(path)) if entry.is_dir && !pressed => {
                        assert_eq!(path, entry.path)
                    }
                    Some(MapNavigation::Action(DiskUsageAction::RevealInBackground(path)))
                        if !entry.is_dir && entry.symlink.is_none() && !pressed =>
                    {
                        assert_eq!(path, entry.path)
                    }
                    None if pressed || entry.symlink.is_some() => {}
                    _ => panic!("unexpected map navigation"),
                }
            }
        }
        for (entry, menu_id) in [
            (&items[2].0, "disk-map-preview"),
            (&items[1].0, "disk-result-new-tab"),
            (&items[2].0, "disk-result-new-tab"),
            (&items[1].0, "disk-result-file-pane"),
            (&items[2].0, "disk-result-file-pane"),
        ] {
            let path = &entry.path;
            let pos = ctx
                .data(|data| data.get_temp::<egui::Rect>(egui::Id::new(("disk-map-tile", path))))
                .unwrap()
                .center();
            frame(
                vec![egui::Event::PointerMoved(pos)],
                &mut highlight,
                &mut copied,
            );
            for pressed in [true, false] {
                frame(
                    vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Secondary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    }],
                    &mut highlight,
                    &mut copied,
                );
            }
            frame(Vec::new(), &mut highlight, &mut copied);
            let pos = ctx
                .data(|data| data.get_temp::<egui::Rect>(egui::Id::new((menu_id, path.as_path()))))
                .unwrap()
                .center();
            frame(
                vec![egui::Event::PointerMoved(pos)],
                &mut highlight,
                &mut copied,
            );
            for pressed in [true, false] {
                let action = frame(
                    vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    }],
                    &mut highlight,
                    &mut copied,
                );
                match action {
                    Some(MapNavigation::Action(DiskUsageAction::Preview(selected)))
                        if !pressed && menu_id == "disk-map-preview" =>
                    {
                        assert_eq!(&selected, path)
                    }
                    Some(MapNavigation::Action(DiskUsageAction::OpenInNewTab {
                        path: selected,
                        is_dir,
                    })) if !pressed && menu_id == "disk-result-new-tab" => {
                        assert_eq!(&selected, path);
                        assert_eq!(is_dir, entry.is_dir);
                    }
                    Some(MapNavigation::Action(DiskUsageAction::ShowInFilePane {
                        path: selected,
                        is_dir,
                    })) if !pressed && menu_id == "disk-result-file-pane" => {
                        assert_eq!(&selected, path);
                        assert_eq!(is_dir, entry.is_dir);
                    }
                    None if pressed => {}
                    _ => panic!("unexpected map result action"),
                }
            }
        }
        assert!(opened.is_none());
    }

    #[test]
    fn filtered_tree_click_uses_original_node_identity_after_hidden_rows() {
        let root = PathBuf::from("/fixture");
        let nodes = [
            ("branch", 0, 132),
            ("branch/other", 1, 99),
            ("branch/compressed/target", 1, 33),
        ]
        .into_iter()
        .map(|(name, depth, bytes)| crate::tree_overview::OverviewNode {
            latest_modified: None,
            measurement: Default::default(),
            path: root.join(name),
            label: name.into(),
            depth,
            bytes,
            files: 1,
            unreadable: false,
        })
        .collect();
        let progress = crate::tree_overview::ScanProgress {
            bytes: 200,
            ..Default::default()
        };
        let snapshot = crate::tree_overview::OverviewSnapshot {
            metric: Default::default(),
            map_measurements: Default::default(),
            map_link_targets: Default::default(),
            root: root.clone(),
            nodes,
            progress: progress.clone(),
            top_level: Vec::new(),
            top_level_truncated: false,
            largest_files: Vec::new(),
            largest_files_truncated: false,
            smallest_files: Default::default(),
            extensions: Default::default(),
            build_directories: Default::default(),
            inaccessible_paths: Vec::new(),
            inaccessible_directories: Default::default(),
            inaccessible_count: 0,
            truncated: false,
            cancelled: false,
            elapsed: Default::default(),
        };
        assert_eq!(
            represented_map_branch(&snapshot, &root.join("branch/compressed")),
            Some(root.join("branch/compressed/target").as_path()),
        );
        assert_eq!(
            represented_map_branch(&snapshot, &root.join("missing")),
            None
        );
        let branch = MapBranch::from_snapshot(&snapshot, &root.join("branch"));
        assert_eq!(
            branch
                .items
                .iter()
                .map(|(entry, bytes)| (entry.name.as_str(), *bytes))
                .collect::<Vec<_>>(),
            [("other", 99), ("compressed/target", 33)]
        );
        assert!(!branch.truncated);
        assert_eq!(branch.remainder, None);
        let mut with_direct_files = snapshot.clone();
        with_direct_files.nodes[0].bytes += 8;
        let branch_with_remainder =
            MapBranch::from_snapshot(&with_direct_files, &root.join("branch"));
        assert_eq!(branch_with_remainder.remainder, Some(8));
        assert_eq!(map_remainder(30, &branch_with_remainder.items), None);
        with_direct_files.cancelled = true;
        assert_eq!(
            MapBranch::from_snapshot(&with_direct_files, &root.join("branch")).remainder,
            None
        );
        let mut state = DiskUsageState {
            scan_history: ScanHistory::default(),
            scan_folder_input: String::new(),
            recent_disk_usage_query: String::new(),
            disk_usage_favorites_query: String::new(),
            scan_folder_probe: None,
            reuse_folder_scan_filters: false,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            mounted_roots: None,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            mounted_root_query: String::new(),
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            reuse_volume_scan_filters: false,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            mounted_volume_space: Default::default(),
            json_sections: Default::default(),
            json_destination: String::new(),
            saved_summary: None,
            saved_summary_import: Default::default(),
            saved_summary_error: None,
            size_units: SizeUnits::default(),
            map_branches: Vec::new(),
            map_branch: None,
            map_highlight: None,
            map_query: String::new(),
            map_color_mode: Default::default(),
            map_cleanup_paths: None,
            largest_files_limit: crate::tree_overview::LARGEST_FILE_CAP,
            ranked_files_query: String::new(),
            ranked_files_show_modified: false,
            live_largest_files: Default::default(),
            live_smallest_files: Default::default(),
            live_extensions: Default::default(),
            extension_sort: Default::default(),
            extension_query: String::new(),
            file_types: Default::default(),
            modified: Default::default(),
            modified_input: String::new(),
            file_age: Default::default(),
            minimum_age_input: String::new(),
            maximum_age_input: String::new(),
            modified_error: None,
            file_type_include: String::new(),
            file_type_exclude: String::new(),
            file_name_include_regex: String::new(),
            file_name_exclude_regex: String::new(),
            file_min_logical_size: String::new(),
            file_max_logical_size: String::new(),
            file_type_error: None,
            file_types_before_extension_action: None,
            skip_hidden_directories: false,
            skip_hidden_files: false,
            count_hard_link_aliases: false,
            cross_filesystems: false,
            excluded_directories: Default::default(),
            excluded_files: Default::default(),
            exclusion_patterns: Default::default(),
            exclusion_pattern_input: String::new(),
            exclusion_pattern_gitignore: false,
            exclusion_pattern_error: None,
            exclusion_pattern_import: Default::default(),
            metric: Default::default(),
            initial: crate::workspace::TreemapSnapshot {
                dir: root.clone(),
                items: Vec::new(),
            },
            mode: DiskUsageMode::Tree,
            run: None,
            progress,
            overview: Some(snapshot),
            tree_filter: Default::default(),
            tree_minimum_input: String::new(),
            tree_collapse_name: String::new(),
            tree_share: DiskTreeShare::Root,
            tree_show_file_counts: true,
            tree_show_full_paths: false,
            tree_show_share_bars: true,
            tree_show_latest_modified: false,
            tree_show_baseline_change: false,
            tree_cursor: None,
            stopping: false,
            error: None,
        };
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let mounted = PathBuf::from("/mnt/test-volume");
            state.mounted_roots = Some(BTreeMap::from([(
                mounted.clone(),
                crate::native_effect::MountedFilesystem {
                    name: "testfs".into(),
                    read_only: false,
                    source: String::new(),
                },
            )]));
            let volume_ctx = egui::Context::default();
            let mut volume_frame = |events| {
                let mut scan = None;
                let mut background = None;
                crate::testutil::discard_egui_output(volume_ctx.run_ui(
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        scan = choose_disk_usage_volume(
                            ui,
                            &mut state,
                            &mut background,
                            &mut None,
                            None,
                        );
                    },
                ));
                assert!(scan.is_none());
                background
            };
            volume_frame(Vec::new());
            for (id, button, opens_tab) in [
                (
                    egui::Id::new("disk-volume-menu"),
                    egui::PointerButton::Primary,
                    false,
                ),
                (
                    egui::Id::new(("disk-volume-scan", &mounted)),
                    egui::PointerButton::Middle,
                    true,
                ),
                (
                    egui::Id::new(("disk-volume-open-tab", &mounted)),
                    egui::PointerButton::Primary,
                    true,
                ),
            ] {
                volume_frame(Vec::new());
                let pos = volume_ctx
                    .data(|data| data.get_temp::<egui::Rect>(id))
                    .unwrap()
                    .center();
                volume_frame(vec![egui::Event::PointerMoved(pos)]);
                for pressed in [true, false] {
                    let background = volume_frame(vec![egui::Event::PointerButton {
                        pos,
                        button,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    }]);
                    assert_eq!(
                        background.as_ref(),
                        (opens_tab && !pressed).then_some(&mounted),
                        "{button:?} pressed={pressed}"
                    );
                }
            }
        }
        let bookmark_ctx = egui::Context::default();
        let mut favorites = crate::bookmarks::Bookmarks::default();
        let bookmark_frame = |events, favorites: &crate::bookmarks::Bookmarks| {
            let mut selected = None;
            crate::testutil::discard_egui_output(bookmark_ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| selected = bookmark_disk_usage_root(ui, &state, favorites),
            ));
            selected
        };
        bookmark_frame(Vec::new(), &favorites);
        let bookmark_rect = || {
            bookmark_ctx.data(|data| {
                data.get_temp::<(egui::Rect, bool)>(egui::Id::new("disk-usage-bookmark-root"))
                    .unwrap()
            })
        };
        let (rect, enabled) = bookmark_rect();
        assert!(enabled);
        let pos = rect.center();
        bookmark_frame(vec![egui::Event::PointerMoved(pos)], &favorites);
        for pressed in [true, false] {
            let selected = bookmark_frame(
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }],
                &favorites,
            );
            assert_eq!(selected.as_ref(), (!pressed).then_some(&root));
        }
        favorites.add("Scanned folder", root.clone());
        bookmark_frame(Vec::new(), &favorites);
        assert!(!bookmark_rect().1);
        state.tree_filter.options.query = "target".into();
        let ctx = egui::Context::default();
        let opened = std::cell::RefCell::new(None);
        let background = std::cell::RefCell::new(None);
        let copied = std::cell::RefCell::new(None);
        let frame = |state: &mut DiskUsageState, events| {
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 500.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    show_tree(
                        ui,
                        state,
                        crate::theme::ThemeColors::dark(),
                        &mut opened.borrow_mut(),
                        &mut background.borrow_mut(),
                        &mut None,
                        &mut None,
                        &mut copied.borrow_mut(),
                        &mut None,
                        None,
                    );
                },
            ));
        };
        frame(&mut state, Vec::new());
        assert_eq!(state.tree_filter.indices, [0, 2]);
        let target = root.join("branch/compressed/target");
        let probe = egui::Id::new(("disk-tree-share-value", &target));
        for (full_paths, share_bars) in [(true, false), (false, true)] {
            for label in ["Full paths", "Share bars"] {
                let pos = ctx
                    .data(|data| {
                        data.get_temp::<egui::Rect>(egui::Id::new(("disk-tree-display", label)))
                    })
                    .unwrap()
                    .center();
                frame(&mut state, vec![egui::Event::PointerMoved(pos)]);
                for pressed in [true, false] {
                    frame(
                        &mut state,
                        vec![egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        }],
                    );
                }
            }
            assert_eq!(state.tree_show_full_paths, full_paths);
            assert_eq!(state.tree_show_share_bars, share_bars);
            assert_eq!(state.tree_filter.indices, [0, 2]);
            assert_eq!(
                ctx.data(|data| data.get_temp::<(u64, Option<u128>)>(probe)),
                Some((200, Some(165))),
            );
        }
        assert_eq!(
            ctx.data(|data| data.get_temp::<(u64, Option<u128>)>(probe)),
            Some((200, Some(165)))
        );
        state.tree_share = DiskTreeShare::LargestSibling;
        frame(&mut state, Vec::new());
        assert_eq!(
            ctx.data(|data| data.get_temp::<(u64, Option<u128>)>(probe)),
            Some((99, Some(333)))
        );
        state.tree_share = DiskTreeShare::Parent;
        frame(&mut state, Vec::new());
        assert_eq!(
            ctx.data(|data| data.get_temp::<(u64, Option<u128>)>(probe)),
            Some((132, Some(250)))
        );
        state.tree_filter.options.branch = Some(target.clone());
        state.tree_share = DiskTreeShare::Branch;
        frame(&mut state, Vec::new());
        assert_eq!(
            ctx.data(|data| data.get_temp::<(u64, Option<u128>)>(probe)),
            Some((33, Some(1000)))
        );
        let copy = ctx
            .data(|data| data.get_temp::<egui::Rect>(egui::Id::new("disk-usage-copy-csv")))
            .unwrap()
            .center();
        frame(&mut state, vec![egui::Event::PointerMoved(copy)]);
        for pressed in [true, false] {
            frame(
                &mut state,
                vec![egui::Event::PointerButton {
                    pos: copy,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
        let csv = copied.borrow_mut().take().unwrap().unwrap();
        let mut reader = csv::Reader::from_reader(csv.as_bytes());
        let headers = reader.headers().unwrap().clone();
        let row = reader.records().next().unwrap().unwrap();
        for (name, expected) in [
            ("share_basis", "focused_branch"),
            ("share_base_path", target.to_str().unwrap()),
            ("share_base_value", "33"),
            ("share_percent", "100.0"),
        ] {
            assert_eq!(
                &row[headers.iter().position(|header| header == name).unwrap()],
                expected
            );
        }
        let count_probe = egui::Id::new(("disk-tree-file-count", &target));
        let counts = ctx
            .data(|data| data.get_temp::<egui::Rect>(egui::Id::new("disk-tree-show-file-counts")))
            .unwrap()
            .center();
        assert_eq!(
            ctx.data(|data| data.get_temp::<bool>(count_probe)),
            Some(true)
        );
        frame(&mut state, vec![egui::Event::PointerMoved(counts)]);
        for pressed in [true, false] {
            frame(
                &mut state,
                vec![egui::Event::PointerButton {
                    pos: counts,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
        assert_eq!(
            ctx.data(|data| data.get_temp::<bool>(count_probe)),
            Some(false)
        );
        assert_eq!(state.tree_filter.indices, [2]);
        assert_eq!(
            ctx.data(|data| data.get_temp::<(u64, Option<u128>)>(probe)),
            Some((33, Some(1000)))
        );
        let up = ctx
            .data(|data| data.get_temp::<egui::Rect>(egui::Id::new("disk-tree-parent-branch")))
            .unwrap()
            .center();
        frame(&mut state, vec![egui::Event::PointerMoved(up)]);
        for pressed in [true, false] {
            frame(
                &mut state,
                vec![egui::Event::PointerButton {
                    pos: up,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
        assert_eq!(state.tree_filter.options.branch, Some(root.join("branch")));
        assert_eq!(
            ctx.data(|data| data.get_temp::<(u64, Option<u128>)>(probe)),
            Some((132, Some(250)))
        );
        state.tree_filter.options.branch = None;
        state.tree_share = DiskTreeShare::Parent;
        frame(&mut state, Vec::new());
        let pos = ctx
            .data(|data| data.get_temp::<egui::Rect>(egui::Id::new(("disk-tree-node", &target))))
            .unwrap()
            .center();
        let target_rect = ctx
            .data(|data| data.get_temp::<egui::Rect>(egui::Id::new(("disk-tree-node", &target))))
            .unwrap();
        let parent_rect = ctx
            .data(|data| {
                data.get_temp::<egui::Rect>(egui::Id::new(("disk-tree-node", root.join("branch"))))
            })
            .unwrap();
        let indent = target_rect.left() - parent_rect.left();
        assert!(
            (13.5..=14.5).contains(&indent),
            "left-aligned hierarchy must retain indentation: {indent}"
        );
        frame(&mut state, vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            frame(
                &mut state,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Middle,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
        assert_eq!(background.borrow_mut().take(), Some(target.clone()));
        assert!(opened.borrow().is_none());
        assert_eq!(state.mode, DiskUsageMode::Tree);
        for phase in 0..3 {
            let mut events = vec![egui::Event::PointerMoved(pos)];
            if phase > 0 {
                events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: phase == 1,
                    modifiers: Default::default(),
                });
            }
            frame(&mut state, events);
        }
        assert_eq!(*opened.borrow(), Some((target, true)));
        let snapshot = state.overview.as_ref().unwrap();
        assert_eq!(snapshot.nodes[1].path, root.join("branch/other"));
        assert_eq!(snapshot.nodes[2].bytes, 33);
        assert_eq!(snapshot.progress.bytes, 200);
        *opened.borrow_mut() = None;
        state.tree_filter.options.query.clear();
        state.tree_collapse_name = "branch".into();
        frame(&mut state, Vec::new());
        for (button_id, expected) in [
            (egui::Id::new("disk-tree-collapse-named"), vec![0]),
            (
                egui::Id::new(("disk-tree-collapse", root.join("branch"))),
                vec![0, 1, 2],
            ),
        ] {
            let button = ctx
                .data(|data| data.get_temp::<egui::Rect>(button_id))
                .unwrap();
            for phase in 0..3 {
                let mut events = vec![egui::Event::PointerMoved(button.center())];
                if phase > 0 {
                    events.push(egui::Event::PointerButton {
                        pos: button.center(),
                        button: egui::PointerButton::Primary,
                        pressed: phase == 1,
                        modifiers: Default::default(),
                    });
                }
                frame(&mut state, events);
            }
            frame(&mut state, Vec::new());
            assert_eq!(state.tree_filter.indices, expected);
            assert!(opened.borrow().is_none(), "disclosure must not navigate");
            assert_eq!(state.overview.as_ref().unwrap().progress.bytes, 200);
        }
        let snapshot = state.overview.as_mut().unwrap();
        for index in 0..80 {
            let label = format!("folder-{index:02}");
            snapshot.nodes.push(crate::tree_overview::OverviewNode {
                latest_modified: None,
                path: root.join(&label),
                label,
                depth: 0,
                bytes: 1,
                files: 1,
                unreadable: index == 79,
                measurement: Default::default(),
            });
        }
        state.tree_filter.invalidate();
        frame(&mut state, Vec::new());
        let keyboard_id = ctx
            .data(|data| data.get_temp::<egui::Id>(egui::Id::new("disk-tree-keyboard-focus")))
            .unwrap();
        ctx.memory_mut(|memory| memory.request_focus(keyboard_id));
        assert!(tree_owns_navigation(&ctx, &state));
        frame(&mut state, Vec::new());
        let key = |state: &mut DiskUsageState, key| {
            frame(
                state,
                vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
            frame(state, Vec::new());
        };
        key(&mut state, egui::Key::End);
        let last = root.join("folder-79");
        assert_eq!(state.tree_cursor.as_ref(), Some(&last));
        assert!(
            ctx.data(|data| data.get_temp::<egui::Rect>(egui::Id::new(("disk-tree-node", &last))))
                .is_some()
        );
        key(&mut state, egui::Key::Enter);
        assert!(opened.borrow().is_none());
        key(&mut state, egui::Key::Home);
        key(&mut state, egui::Key::ArrowDown);
        let child = root.join("branch/other");
        assert_eq!(state.tree_cursor.as_ref(), Some(&child));
        key(&mut state, egui::Key::ArrowRight);
        assert_eq!(state.tree_filter.options.branch.as_ref(), Some(&child));
        key(&mut state, egui::Key::ArrowLeft);
        assert_eq!(state.tree_filter.options.branch, Some(root.join("branch")));
        key(&mut state, egui::Key::Enter);
        assert_eq!(*opened.borrow(), Some((child, true)));
        *opened.borrow_mut() = None;
        let pos = ctx
            .data(|data| data.get_temp::<egui::Rect>(egui::Id::new("disk-tree-show-branch-map")))
            .unwrap()
            .center();
        frame(&mut state, vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            frame(
                &mut state,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
        assert_eq!(state.mode, DiskUsageMode::Map);
        assert_eq!(state.map_branches, [root.join("branch")]);
        assert_eq!(state.map_branch.as_ref().unwrap().items.len(), 2);
        assert!(opened.borrow().is_none());

        let folder = state.map_branch.as_ref().unwrap().items[0].0.path.clone();
        let mut map_frame = |events| {
            let mut action = None;
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    action = show_disk_usage_map(
                        ui,
                        &mut state,
                        crate::theme::ThemeColors::dark(),
                        &mut None,
                        &mut None,
                    );
                },
            ));
            action
        };
        map_frame(Vec::new());
        for (id, button) in [
            (
                egui::Id::new(("disk-map-tile", &folder)),
                egui::PointerButton::Secondary,
            ),
            (
                egui::Id::new(("disk-map-scan-folder", &folder)),
                egui::PointerButton::Primary,
            ),
            (
                egui::Id::new(("disk-map-tile", &folder)),
                egui::PointerButton::Secondary,
            ),
            (
                egui::Id::new(("disk-map-exclude", &folder)),
                egui::PointerButton::Primary,
            ),
        ] {
            let pos = ctx
                .data(|data| data.get_temp::<egui::Rect>(id))
                .unwrap()
                .center();
            map_frame(vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                let action = map_frame(vec![egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }]);
                match action {
                    Some(MapNavigation::ScanFolder(path))
                        if id == egui::Id::new(("disk-map-scan-folder", &folder)) && !pressed =>
                    {
                        assert_eq!(path, folder);
                    }
                    Some(MapNavigation::Exclude(path))
                        if id == egui::Id::new(("disk-map-exclude", &folder)) && !pressed =>
                    {
                        assert_eq!(path, folder);
                    }
                    None if button == egui::PointerButton::Secondary || pressed => {}
                    _ => panic!("unexpected map exclusion action"),
                }
            }
            map_frame(Vec::new());
        }
        assert!(exclude_disk_usage_folder(&mut state, folder.clone()));
        assert!(state.excluded_directories.contains(&folder));
        assert!(!exclude_disk_usage_folder(&mut state, root.clone()));

        let original_types = crate::tree_overview::FileTypes::parse("zip,txt", "log").unwrap();
        state.file_types = original_types.clone();
        state.file_type_include = "unfinished draft".into();
        state.overview.as_mut().unwrap().extensions.groups.push((
            "zip".into(),
            crate::tree_overview::ExtensionTotal {
                files: 2,
                value: 33,
                ..Default::default()
            },
        ));
        state.mode = DiskUsageMode::Extensions;
        let extension_frame = |state: &mut DiskUsageState, events| {
            let mut rescan = false;
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    rescan |= show_file_type_filter(ui, state);
                    if state.mode == DiskUsageMode::Extensions {
                        rescan |= show_extension_usage(ui, state, &mut None, None);
                    }
                },
            ));
            rescan
        };
        extension_frame(&mut state, Vec::new());
        for (id, mode, excluded) in [
            (
                egui::Id::new(("disk-extension-focus", "zip")),
                DiskUsageMode::Tree,
                false,
            ),
            (
                egui::Id::new("disk-extension-back"),
                DiskUsageMode::Extensions,
                false,
            ),
            (
                egui::Id::new(("disk-extension-exclude", "zip")),
                DiskUsageMode::Extensions,
                true,
            ),
            (
                egui::Id::new("disk-extension-back"),
                DiskUsageMode::Extensions,
                false,
            ),
        ] {
            extension_frame(&mut state, Vec::new());
            let pos = ctx
                .data(|data| data.get_temp::<egui::Rect>(id))
                .unwrap()
                .center();
            extension_frame(&mut state, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                let rescan = extension_frame(
                    &mut state,
                    vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    }],
                );
                assert_eq!(rescan, !pressed);
            }
            assert_eq!(state.mode, mode);
            assert_eq!(
                state.tree_filter.options.require_entries,
                mode == DiskUsageMode::Tree
            );
            assert_eq!(
                state.file_types.exclude.iter().any(|ext| ext == "zip"),
                excluded
            );
            if excluded {
                assert_eq!(state.file_types.include, original_types.include);
                assert_eq!(&*state.file_types.exclude, ["log", "zip"]);
            }
        }
        assert_eq!(state.file_types, original_types);
        assert_eq!(state.file_type_include, "unfinished draft");

        let unreadable = root.join("branch/unreadable");
        let snapshot = state.overview.as_mut().unwrap();
        snapshot.inaccessible_paths.push(unreadable.clone());
        snapshot.inaccessible_count = 2;
        let unreadable_frame = |events| {
            let mut folder = None;
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    show_unreadable_paths(
                        ui,
                        snapshot,
                        crate::theme::ThemeColors::dark(),
                        &mut folder,
                        &mut None,
                    );
                },
            ));
            folder
        };
        unreadable_frame(Vec::new());
        for (id, expected) in [
            (egui::Id::new("disk-unreadable-header"), None),
            (
                egui::Id::new(("disk-unreadable-parent", &unreadable)),
                Some(root.join("branch")),
            ),
        ] {
            let pos = ctx
                .data(|data| data.get_temp::<egui::Rect>(id))
                .unwrap()
                .center();
            unreadable_frame(vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                let folder = unreadable_frame(vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }]);
                assert_eq!(
                    folder.as_ref(),
                    if pressed { None } else { expected.as_ref() }
                );
            }
            unreadable_frame(Vec::new());
        }

        let file = root.join("branch/notes.txt");
        let snapshot = state.overview.as_mut().unwrap();
        let ranked = crate::tree_overview::RankedFile::new(file.clone(), 10, None);
        snapshot.largest_files.push(ranked.clone());
        snapshot.smallest_files.files.push(ranked);
        for mode in [DiskUsageMode::LargestFiles, DiskUsageMode::SmallestFiles] {
            state.mode = mode;
            let mut frame = |events| {
                let mut action = None;
                crate::testutil::discard_egui_output(ctx.run_ui(
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        show_largest_files(
                            ui,
                            &mut state,
                            &mut None,
                            &mut action,
                            &mut None,
                            &mut None,
                            None,
                        )
                    },
                ));
                action
            };
            frame(Vec::new());
            let pos = ctx
                .data(|data| {
                    data.get_temp::<egui::Rect>(egui::Id::new(("disk-ranked-file", &file)))
                })
                .unwrap()
                .center();
            frame(vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                let action = frame(vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Middle,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }]);
                match action {
                    Some(DiskUsageAction::RevealInBackground(path)) if !pressed => {
                        assert_eq!(path, file)
                    }
                    None if pressed => {}
                    _ => panic!("unexpected ranked file action"),
                }
            }
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            state.metric = crate::disk_usage_metric::Metric::FileAllocation;
            state.skip_hidden_files = true;
            state.excluded_directories = std::sync::Arc::new(BTreeSet::from([root.join("cache")]));
            state.excluded_files =
                std::sync::Arc::new(BTreeSet::from([root.join("logs/large.log")]));
            state.exclusion_patterns =
                crate::tree_overview::DirectoryPatterns::compile_gitignore(&root, "/build\n")
                    .unwrap();
            state.tree_filter.options.branch = Some(root.join("branch"));
            state.tree_share = DiskTreeShare::Branch;
            state.file_types_before_extension_action = Some(Default::default());
            let new_root = PathBuf::from("/mnt/new");
            retarget_disk_usage_scan(&mut state, new_root.clone()).unwrap();
            assert_eq!(state.initial.dir, new_root);
            assert!(
                state.file_types_before_extension_action.is_none(),
                "a temporary extension-filter restore must not survive a new root"
            );
            assert!(state.overview.is_none());
            assert_eq!(
                state.metric,
                crate::disk_usage_metric::Metric::FileAllocation
            );
            assert!(state.skip_hidden_files);
            assert!(state.excluded_directories.contains(&new_root.join("cache")));
            assert!(
                state
                    .excluded_files
                    .contains(&new_root.join("logs/large.log"))
            );
            assert_eq!(&*state.exclusion_patterns.lines, ["/build"]);
            assert!(state.exclusion_patterns.uses_gitignore());
            assert!(state.tree_filter.options.branch.is_none());
            assert_eq!(state.tree_share, DiskTreeShare::Root);
            let parent = new_root.parent().unwrap().to_path_buf();
            retarget_disk_usage_scan(&mut state, parent.clone()).unwrap();
            assert_eq!(state.initial.dir, parent);
            assert!(state.excluded_directories.contains(&new_root.join("cache")));
            assert!(
                state
                    .excluded_files
                    .contains(&new_root.join("logs/large.log"))
            );
            assert!(!state.excluded_directories.contains(&parent.join("cache")));
            assert!(state.skip_hidden_files);
            let outside = parent.join("outside");
            std::sync::Arc::make_mut(&mut state.excluded_directories).insert(outside.clone());
            let previous = ScanLocation::capture(&state);
            retarget_disk_usage_scan(&mut state, new_root.clone()).unwrap();
            state.scan_history.visit(previous);
            assert_eq!(
                &*state.excluded_directories,
                &BTreeSet::from([new_root.join("cache")])
            );
            assert_eq!(
                &*state.excluded_files,
                &BTreeSet::from([new_root.join("logs/large.log")])
            );

            assert!(step_scan_history(&mut state, ScanDirection::Back, 1).unwrap());
            assert_eq!(state.initial.dir, parent);
            assert!(state.excluded_directories.contains(&outside));
            assert!(!step_scan_history(&mut state, ScanDirection::Back, 1).unwrap());

            assert!(step_scan_history(&mut state, ScanDirection::Forward, 1).unwrap());
            assert_eq!(state.initial.dir, new_root);
            assert!(!state.excluded_directories.contains(&outside));
            assert!(state.skip_hidden_files);

            assert!(step_scan_history(&mut state, ScanDirection::Back, 1).unwrap());
            let previous = ScanLocation::capture(&state);
            retarget_disk_usage_scan(&mut state, parent.join("another")).unwrap();
            state.scan_history.visit(previous);
            assert!(!step_scan_history(&mut state, ScanDirection::Forward, 1).unwrap());
            let another = state.initial.dir.clone();
            let previous = ScanLocation::capture(&state);
            retarget_disk_usage_scan(&mut state, new_root.clone()).unwrap();
            state.scan_history.visit(previous);
            assert!(!step_scan_history(&mut state, ScanDirection::Back, 3).unwrap());
            assert_eq!(state.initial.dir, new_root);
            assert!(step_scan_history(&mut state, ScanDirection::Back, 2).unwrap());
            assert_eq!(state.initial.dir, parent);
            assert!(state.excluded_directories.contains(&outside));
            assert!(step_scan_history(&mut state, ScanDirection::Forward, 1).unwrap());
            assert_eq!(state.initial.dir, another);
            assert!(step_scan_history(&mut state, ScanDirection::Forward, 1).unwrap());
            assert_eq!(state.initial.dir, new_root);
        }
    }

    #[test]
    fn scan_history_shortcuts_accept_only_alt_bracket_presses() {
        let key = |key, physical_key, modifiers, pressed, repeat| egui::Event::Key {
            key,
            physical_key,
            modifiers,
            pressed,
            repeat,
        };
        let alt = egui::Modifiers::ALT;
        let open = egui::Key::OpenBracket;
        let close = egui::Key::CloseBracket;
        assert_eq!(
            scan_history_shortcut(&key(open, None, alt, true, false)),
            Some((ScanDirection::Back, false)),
        );
        assert_eq!(
            scan_history_shortcut(&key(close, None, alt, true, false)),
            Some((ScanDirection::Forward, false)),
        );
        assert_eq!(
            scan_history_shortcut(&key(egui::Key::A, Some(open), alt, true, true)),
            Some((ScanDirection::Back, true)),
        );
        for modifiers in [
            egui::Modifiers::NONE,
            alt | egui::Modifiers::SHIFT,
            egui::Modifiers::COMMAND,
        ] {
            assert_eq!(
                scan_history_shortcut(&key(open, None, modifiers, true, false)),
                None
            );
        }
        assert_eq!(
            scan_history_shortcut(&key(open, None, alt, false, false)),
            None
        );
    }

    #[test]
    fn percentages_are_exact_bounded_for_painting_and_undefined_for_empty_totals() {
        use crate::tree_filter::share_tenths;

        assert_eq!(share_tenths(10, 246), Some(40));
        assert_eq!(share_tenths(10, 30), Some(333));
        assert_eq!(share_tenths(u64::MAX, u64::MAX), Some(1000));
        assert_eq!(share_tenths(u64::MAX, 1), Some(u128::from(u64::MAX) * 1000));
        assert_eq!(share_text(share_tenths(0, 0)), "—");
        assert_eq!(share_text(share_tenths(0, 1)), "0.0%");
        assert_eq!(share_text(share_tenths(1, 3)), "33.3%");
    }

    #[test]
    fn map_fits_the_pane_and_refuses_a_tiny_one() {
        assert_eq!(
            map_size(Vec2::new(200.0, 100.0)),
            Some(Vec2::new(200.0, 100.0))
        );
        assert_eq!(map_size(Vec2::new(100.0, 300.0)), None);
        assert_eq!(map_size(Vec2::new(300.0, 60.0)), None);
    }

    #[test]
    fn legend_reserves_a_row_per_wrap() {
        assert_eq!(legend_rows(&[], 300.0), 0);
        assert_eq!(legend_rows(&[80.0, 80.0, 80.0], 300.0), 1);
        assert_eq!(legend_rows(&[80.0, 80.0, 80.0, 80.0], 300.0), 2);
        assert_eq!(legend_rows(&[80.0, 80.0, 80.0], 100.0), 3);
        // An item wider than the pane still takes just its own row.
        assert_eq!(legend_rows(&[500.0], 100.0), 1);
    }

    #[test]
    fn finished_empty_scan_does_not_promise_more_items() {
        assert_eq!(map_empty_message(false, false), "No measured items yet");
        assert_eq!(map_empty_message(true, false), "Folder is empty");
        assert_eq!(
            map_empty_message(true, true),
            "Folder holds only empty items"
        );
    }

    #[test]
    fn legend_lists_each_kind_once_in_kind_order() {
        let entries = [
            entry("b.rs", false),
            entry("sub", true),
            entry("a.rs", false),
        ];
        assert_eq!(
            map_legend(
                entries
                    .iter()
                    .map(|entry| (MapColor::Type(kind_of(entry)), u64::MAX))
            ),
            BTreeMap::from([
                (MapColor::Type(Kind::Folder), u128::from(u64::MAX)),
                (MapColor::Type(Kind::Code), 2 * u128::from(u64::MAX)),
            ])
        );
    }
}
