//! Lossless, bounded reports of the existing retained disk-usage snapshot.
use crate::disk_usage_metric::{Measurement, Metric};
use crate::{
    tree_filter::{Share, View, format_share},
    tree_overview::OverviewSnapshot,
};
use serde::Serialize;
use std::{
    io::{self, Write},
    path::{Component, Path},
};
pub const LIMIT: usize = 1024 * 1024;
#[derive(Default)]
struct Output {
    bytes: Vec<u8>,
}
impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > LIMIT.saturating_sub(self.bytes.len()) {
            return Err(io::Error::other("Disk-usage reports are limited to 1 MiB"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn text(path: &Path) -> Result<&str, String> {
    let text = path.to_str().ok_or("Report paths must be lossless UTF-8")?;
    if !path.is_absolute()
        || text.contains('\0')
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return Err("Report paths must be absolute and contain no NUL or parent traversal".into());
    }
    Ok(text)
}
fn relative<'a>(root: &Path, path: &'a Path) -> Result<&'a str, String> {
    text(path)?;
    let relative = path
        .strip_prefix(root)
        .map_err(|_| "Report row is outside the scan root")?;
    if relative.as_os_str().is_empty() {
        return Err("Report row has no relative path".into());
    }
    relative
        .to_str()
        .ok_or_else(|| "Report paths must be lossless UTF-8".into())
}

/// Apply the shared spreadsheet-injection policy to a CSV text cell.
fn csv_cell(value: &str) -> String {
    crate::listing_export::spreadsheet_cell(value).into_owned()
}
fn validate(snapshot: &OverviewSnapshot) -> Result<&str, String> {
    let root = text(&snapshot.root)?;
    if snapshot.nodes.len() > crate::tree_overview::NODE_CAP
        || snapshot.top_level.len() > crate::tree_overview::TOP_LEVEL_CAP
        || snapshot.largest_files.len() > crate::tree_overview::LARGEST_FILE_CAP
        || snapshot.smallest_files.files.len() > crate::tree_overview::LARGEST_FILE_CAP
        || snapshot.inaccessible_paths.len() > snapshot.inaccessible_count
        || snapshot.progress.excluded_directories.len()
            > crate::tree_overview::EXCLUDED_DIRECTORY_CAP
        || snapshot.progress.excluded_files.len() > crate::tree_overview::EXCLUDED_FILE_CAP
    {
        return Err("Scan snapshot exceeds its declared bounds".into());
    }
    Ok(root)
}
fn excluded_directories(snapshot: &OverviewSnapshot) -> Result<Vec<&str>, String> {
    snapshot
        .progress
        .excluded_directories
        .iter()
        .map(|path| relative(&snapshot.root, path))
        .collect()
}

fn excluded_files(snapshot: &OverviewSnapshot) -> Result<Vec<&str>, String> {
    snapshot
        .progress
        .excluded_files
        .iter()
        .map(|path| relative(&snapshot.root, path))
        .collect()
}

fn utc_timestamp(time: Option<std::time::SystemTime>) -> Option<String> {
    time.and_then(|time| jiff::Timestamp::try_from(time).ok())
        .map(crate::clock::precise_utc)
}

#[derive(Serialize)]
struct Directory<'a> {
    latest_observed_modified_utc: Option<String>,
    path: &'a str,
    relative_path: &'a str,
    label: &'a str,
    depth: usize,
    logical_bytes: Option<u64>,
    file_allocation_bytes: Option<u64>,
    known_bytes: Option<u64>,
    known_value: u64,
    file_count: Option<u64>,
    measurement: Measurement,
    measurement_complete: bool,
    files: usize,
    unreadable: bool,
}
#[derive(Serialize)]
struct MapItem<'a> {
    path: &'a str,
    relative_path: &'a str,
    is_directory: bool,
    is_symlink: bool,
    link_target: Option<&'a str>,
    logical_bytes: Option<u64>,
    file_allocation_bytes: Option<u64>,
    known_bytes: Option<u64>,
    known_value: u64,
    file_count: Option<u64>,
    measurement: Measurement,
    measurement_complete: bool,
}
#[derive(Serialize)]
struct RankedFile<'a> {
    path: &'a str,
    relative_path: &'a str,
    bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    modified_utc: Option<String>,
}

#[derive(Serialize)]
struct Summary {
    latest_observed_modified_utc: Option<String>,
    logical_bytes: Option<u64>,
    file_allocation_bytes: Option<u64>,
    known_bytes: Option<u64>,
    known_value: u64,
    file_count: Option<u64>,
    measurement: Measurement,
    measurement_complete: bool,
    entries: usize,
    files: usize,
    directories: usize,
}
#[derive(Serialize, serde::Deserialize, PartialEq, Eq)]
struct ScanFilters {
    skip_hidden_directories: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    skip_hidden_files: Option<bool>,
    cross_filesystems: bool,
    excluded_directories: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    excluded_files: Vec<String>,
    exclusion_patterns: Vec<String>,
    gitignore_patterns: bool,
    include_file_extensions: Vec<String>,
    exclude_file_extensions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    include_filename_regex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exclude_filename_regex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    minimum_file_logical_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    maximum_file_logical_bytes: Option<u64>,
    modified_since_utc: Option<String>,
    modified_before_utc: Option<String>,
    minimum_age_seconds: Option<u64>,
    maximum_age_seconds: Option<u64>,
    age_reference_utc: Option<String>,
}

impl ScanFilters {
    fn from_snapshot(snapshot: &OverviewSnapshot) -> Result<Self, String> {
        let progress = &snapshot.progress;
        let (modified_since_utc, modified_before_utc) = progress.modified.utc_bounds();
        let (include_name, exclude_name) = progress.file_types.name_patterns();
        Ok(Self {
            skip_hidden_directories: progress.skip_hidden_directories,
            skip_hidden_files: progress.skip_hidden_files.then_some(true),
            cross_filesystems: progress.cross_filesystems,
            excluded_directories: excluded_directories(snapshot)?
                .into_iter()
                .map(str::to_owned)
                .collect(),
            excluded_files: excluded_files(snapshot)?
                .into_iter()
                .map(str::to_owned)
                .collect(),
            exclusion_patterns: progress.exclusion_patterns.to_vec(),
            gitignore_patterns: progress.gitignore_patterns,
            include_file_extensions: progress.file_types.include.to_vec(),
            exclude_file_extensions: progress.file_types.exclude.to_vec(),
            include_filename_regex: include_name.map(str::to_owned),
            exclude_filename_regex: exclude_name.map(str::to_owned),
            minimum_file_logical_bytes: progress.file_types.min_logical_size,
            maximum_file_logical_bytes: progress.file_types.max_logical_size,
            modified_since_utc,
            modified_before_utc,
            minimum_age_seconds: progress.file_age.minimum_seconds,
            maximum_age_seconds: progress.file_age.maximum_seconds,
            age_reference_utc: utc_timestamp(progress.age_reference),
        })
    }
}

fn metric_scope(snapshot: &OverviewSnapshot) -> &'static str {
    match snapshot.metric {
        Metric::FileAllocation if snapshot.progress.count_hard_link_aliases => {
            "regular_file_data_blocks_per_path"
        }
        Metric::Logical if snapshot.progress.count_hard_link_aliases => {
            "non_directory_entry_lengths_per_path"
        }
        Metric::FileAllocation => "regular_file_data_blocks_once_per_identity",
        Metric::FileCount => "non_directory_entries_including_hard_link_aliases",
        Metric::Logical => "non_directory_entry_lengths_once_per_identity",
    }
}

#[derive(Serialize)]
struct ScanStatus<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    hard_link_aliases: Option<HardLinkAliases>,
    cancelled: bool,
    #[serde(flatten)]
    filters: ScanFilters,
    skipped_mounts: usize,
    skipped_hidden_directories: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    skipped_hidden_files: Option<usize>,
    skipped_excluded_directories: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    skipped_excluded_files: Option<usize>,
    skipped_pattern_directories: usize,
    skipped_file_types: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    skipped_file_size: Option<usize>,
    skipped_modified: usize,
    unknown_modified: usize,
    tree_truncated: bool,
    map_truncated: bool,
    largest_files_truncated: bool,
    inaccessible_count: usize,
    inaccessible_paths_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    inaccessible_paths: Option<Vec<&'a str>>,
}

#[derive(Serialize)]
struct HardLinkAliases {
    additional_paths: usize,
    known_bytes: u64,
    measurement: Measurement,
    included_in_total: bool,
}
#[derive(Serialize)]
struct ScanReport<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    root_volume_space: Option<crate::native_effect::VolumeSpace>,
    metric: Metric,
    measurement_unit: &'static str,
    measurement_scope: &'static str,
    schema: u8,
    scope: &'static str,
    root: &'a str,
    summary: Summary,
    status: ScanStatus<'a>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct JsonSections {
    pub directories: bool,
    pub map: bool,
    pub largest_files: bool,
    pub smallest_files: bool,
    pub extensions: bool,
    pub inaccessible_paths: bool,
}

impl Default for JsonSections {
    fn default() -> Self {
        Self {
            directories: true,
            map: true,
            largest_files: true,
            inaccessible_paths: true,
            smallest_files: false,
            extensions: false,
        }
    }
}

#[derive(Serialize)]
struct JsonReport<'a> {
    #[serde(flatten)]
    scan: ScanReport<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    directory_rows_are_nested_totals: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    map_items: Option<Vec<MapItem<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    largest_files: Option<Vec<RankedFile<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    smallest_files: Option<Vec<RankedFile<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    smallest_files_truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    extensions: Option<ExtensionReport<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    directories: Option<Vec<Directory<'a>>>,
}

#[derive(Serialize)]
struct ExtensionReport<'a> {
    known_total: Option<u64>,
    groups: Vec<ExtensionRow<'a>>,
}

#[derive(Serialize)]
struct ExtensionRow<'a> {
    group: &'static str,
    extension: Option<&'a str>,
    entries: usize,
    known_value: u64,
    measurement: Measurement,
    latest_observed_modified_utc: Option<String>,
    share_percent: Option<f64>,
}

pub fn snapshot_json(snapshot: &OverviewSnapshot) -> Result<String, String> {
    selected_json(snapshot, JsonSections::default())
}

pub fn selected_json(
    snapshot: &OverviewSnapshot,
    sections: JsonSections,
) -> Result<String, String> {
    let root = validate(snapshot)?;
    let directories = sections
        .directories
        .then(|| {
            snapshot
                .nodes
                .iter()
                .map(|node| {
                    Ok(Directory {
                        latest_observed_modified_utc: utc_timestamp(node.latest_modified),
                        path: text(&node.path)?,
                        relative_path: relative(&snapshot.root, &node.path)?,
                        label: &node.label,
                        depth: node.depth,
                        logical_bytes: (snapshot.metric == Metric::Logical).then_some(node.bytes),
                        file_allocation_bytes: (snapshot.metric == Metric::FileAllocation
                            && !snapshot.cancelled
                            && !node.unreadable)
                            .then(|| node.measurement.value(node.bytes))
                            .flatten(),
                        known_bytes: (snapshot.metric != Metric::FileCount).then_some(node.bytes),
                        known_value: node.bytes,
                        file_count: (snapshot.metric == Metric::FileCount
                            && node.measurement.complete()
                            && !snapshot.cancelled
                            && !node.unreadable)
                            .then(|| node.measurement.value(node.bytes))
                            .flatten(),
                        measurement: node.measurement,
                        measurement_complete: node.measurement.complete()
                            && !snapshot.cancelled
                            && !node.unreadable,
                        files: node.files,
                        unreadable: node.unreadable,
                    })
                })
                .collect::<Result<Vec<_>, String>>()
        })
        .transpose()?;
    let map_items = sections
        .map
        .then(|| {
            snapshot
                .top_level
                .iter()
                .map(|(entry, bytes)| {
                    let link = snapshot.map_link_targets.get(&entry.path);
                    Ok(MapItem {
                        path: text(&entry.path)?,
                        relative_path: relative(&snapshot.root, &entry.path)?,
                        is_directory: entry.is_dir,
                        is_symlink: link.is_some(),
                        link_target: link.and_then(Option::as_deref).and_then(Path::to_str),
                        logical_bytes: (snapshot.metric == Metric::Logical).then_some(*bytes),
                        file_allocation_bytes: (snapshot.metric == Metric::FileAllocation
                            && !snapshot.cancelled)
                            .then(|| snapshot.measurement_for(&entry.path).value(*bytes))
                            .flatten(),
                        known_bytes: (snapshot.metric != Metric::FileCount).then_some(*bytes),
                        known_value: *bytes,
                        file_count: (snapshot.metric == Metric::FileCount
                            && snapshot.measurement_for(&entry.path).complete()
                            && !snapshot.cancelled)
                            .then(|| snapshot.measurement_for(&entry.path).value(*bytes))
                            .flatten(),
                        measurement: snapshot.measurement_for(&entry.path),
                        measurement_complete: snapshot.measurement_for(&entry.path).complete()
                            && !snapshot.cancelled,
                    })
                })
                .collect::<Result<Vec<_>, String>>()
        })
        .transpose()?;
    let ranked = |file| ranked_json_row(&snapshot.root, file);
    serialize_json(&JsonReport {
        scan: scan_report(
            snapshot,
            root,
            if sections == JsonSections::default() {
                "bounded_disk_usage_snapshot"
            } else {
                "selected_disk_usage_sections"
            },
            sections.inaccessible_paths,
        )?,
        directory_rows_are_nested_totals: sections.directories.then_some(true),
        map_items,
        largest_files: sections
            .largest_files
            .then(|| {
                snapshot
                    .largest_files
                    .iter()
                    .map(ranked)
                    .collect::<Result<_, _>>()
            })
            .transpose()?,
        smallest_files: sections
            .smallest_files
            .then(|| {
                snapshot
                    .smallest_files
                    .files
                    .iter()
                    .map(ranked)
                    .collect::<Result<_, _>>()
            })
            .transpose()?,
        smallest_files_truncated: sections
            .smallest_files
            .then_some(snapshot.smallest_files.truncated),
        extensions: sections
            .extensions
            .then(|| extension_report(&snapshot.extensions)),
        directories,
    })
}

fn ranked_json_row<'a>(
    root: &Path,
    file: &'a crate::tree_overview::RankedFile,
) -> Result<RankedFile<'a>, String> {
    Ok(RankedFile {
        path: text(&file.path)?,
        relative_path: relative(root, &file.path)?,
        bytes: file.bytes(),
        modified_utc: utc_timestamp(file.modified),
    })
}

fn extension_report(usage: &crate::tree_overview::ExtensionUsage) -> ExtensionReport<'_> {
    let known_total = usage.known_total();
    let groups = usage
        .rows(crate::tree_overview::ExtensionSort::Value, "")
        .into_iter()
        .map(|(extension, total)| ExtensionRow {
            group: extension_group(extension),
            extension: extension.filter(|value| !value.is_empty()),
            entries: total.files,
            known_value: total.value,
            measurement: total.measurement,
            latest_observed_modified_utc: utc_timestamp(total.latest_modified),
            share_percent: known_total
                .and_then(|sum| crate::tree_filter::share_tenths(total.value, sum))
                .map(|tenths| tenths as f64 / 10.0),
        })
        .collect();
    ExtensionReport {
        known_total,
        groups,
    }
}

fn extension_group(extension: Option<&str>) -> &'static str {
    match extension {
        Some("") => "no_extension",
        Some(_) => "extension",
        None => "other_extensions",
    }
}
#[derive(serde::Deserialize)]
pub struct SavedSummary {
    schema: u8,
    scope: String,
    pub root: std::path::PathBuf,
    pub metric: Metric,
    measurement_scope: Option<String>,
    pub summary: SavedTotals,
    pub status: SavedStatus,
    map_items: Option<Vec<SavedMapItem>>,
    directories: Option<Vec<SavedMapItem>>,
}

#[derive(Serialize, serde::Deserialize)]
struct SavedMapItem {
    path: std::path::PathBuf,
    known_value: u64,
    measurement_complete: bool,
}

#[derive(Serialize, serde::Deserialize)]
pub struct SavedTotals {
    pub known_value: u64,
    pub measurement_complete: bool,
    pub files: usize,
    pub directories: usize,
}

#[derive(Serialize, serde::Deserialize)]
pub struct SavedStatus {
    pub cancelled: bool,
    pub inaccessible_count: usize,
    #[serde(default = "default_truncated")]
    map_truncated: bool,
    #[serde(flatten)]
    filters: Option<ScanFilters>,
}

fn default_truncated() -> bool {
    true
}

pub struct ScanChange<'a> {
    pub path: &'a Path,
    before: Option<u64>,
    after: Option<u64>,
}

impl ScanChange<'_> {
    pub fn difference(&self) -> i128 {
        i128::from(self.after.unwrap_or(0)) - i128::from(self.before.unwrap_or(0))
    }
}

pub struct SavedDirectoryComparison<'a>(&'a [SavedMapItem]);

impl SavedDirectoryComparison<'_> {
    fn previous_value(&self, path: &Path, measurement: Measurement) -> Option<u64> {
        if !measurement.complete() {
            return None;
        }
        let index = self
            .0
            .binary_search_by(|item| item.path.as_path().cmp(path))
            .ok()?;
        let previous = &self.0[index];
        previous
            .measurement_complete
            .then_some(previous.known_value)
    }

    pub fn difference(&self, path: &Path, value: u64, measurement: Measurement) -> Option<i128> {
        self.previous_value(path, measurement)
            .map(|previous| i128::from(value) - i128::from(previous))
    }
}

#[derive(Serialize)]
struct BaselineReport<'a> {
    schema: u8,
    scope: &'static str,
    root: &'a str,
    metric: Metric,
    measurement_scope: Option<&'a str>,
    summary: &'a SavedTotals,
    status: &'a SavedStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    map_items: Option<&'a [SavedMapItem]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    directories: Option<&'a [SavedMapItem]>,
}

impl SavedSummary {
    pub fn capture(snapshot: &OverviewSnapshot) -> Result<Self, String> {
        validate(snapshot)?;
        if !snapshot.measurement_complete() {
            return Err("A baseline requires a complete measurement.".into());
        }
        let map_items = snapshot
            .top_level
            .iter()
            .map(|(entry, value)| SavedMapItem {
                path: entry.path.clone(),
                known_value: *value,
                measurement_complete: snapshot.measurement_for(&entry.path).complete(),
            })
            .collect();
        let mut directories: Vec<_> = snapshot
            .nodes
            .iter()
            .map(|node| SavedMapItem {
                path: node.path.clone(),
                known_value: node.bytes,
                measurement_complete: node.measurement.complete() && !node.unreadable,
            })
            .collect();
        directories.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        Ok(Self {
            schema: 1,
            scope: "selected_disk_usage_sections".into(),
            root: snapshot.root.clone(),
            metric: snapshot.metric,
            measurement_scope: Some(metric_scope(snapshot).into()),
            summary: SavedTotals {
                known_value: snapshot.progress.bytes,
                measurement_complete: true,
                files: snapshot.progress.files,
                directories: snapshot.progress.directories,
            },
            status: SavedStatus {
                cancelled: false,
                inaccessible_count: snapshot.inaccessible_count,
                map_truncated: snapshot.top_level_truncated,
                filters: Some(ScanFilters::from_snapshot(snapshot)?),
            },
            map_items: Some(map_items),
            directories: Some(directories),
        })
    }

    pub fn baseline_json(&self, include_directories: bool) -> Result<String, String> {
        serialize_json(&BaselineReport {
            schema: self.schema,
            scope: "disk_usage_baseline",
            root: text(&self.root)?,
            metric: self.metric,
            measurement_scope: self.measurement_scope.as_deref(),
            summary: &self.summary,
            status: &self.status,
            map_items: self.map_items.as_deref(),
            directories: self.directories.as_deref().filter(|_| include_directories),
        })
    }

    pub fn change_from(&self, current: &OverviewSnapshot) -> Result<i128, &'static str> {
        if self.root != current.root || self.metric != current.metric {
            return Err("Difference requires the same root and metric.");
        }
        if !self.summary.measurement_complete || !current.measurement_complete() {
            return Err("Difference requires two complete measurements.");
        }
        let filters = ScanFilters::from_snapshot(current)
            .map_err(|_| "Current scan filters cannot be compared.")?;
        if self.measurement_scope.as_deref() != Some(metric_scope(current))
            || self.status.filters.as_ref() != Some(&filters)
        {
            return Err("Difference requires matching scan filters and time bounds.");
        }
        Ok(i128::from(current.progress.bytes) - i128::from(self.summary.known_value))
    }

    pub fn map_comparison<'a>(
        &self,
        current: &'a OverviewSnapshot,
    ) -> Option<std::collections::BTreeMap<&'a Path, i128>> {
        self.change_from(current).ok()?;
        let saved = self.map_items.as_ref()?;
        let limited = self.status.map_truncated || current.top_level_truncated;
        let before: std::collections::BTreeMap<_, _> = saved
            .iter()
            .map(|item| (item.path.as_path(), item))
            .collect();
        Some(
            current
                .top_level
                .iter()
                .filter_map(|(entry, value)| {
                    if !current.measurement_for(&entry.path).complete() {
                        return None;
                    }
                    let path = entry.path.as_path();
                    let saved = match before.get(path) {
                        Some(item) if item.measurement_complete => item.known_value,
                        None if !limited => 0,
                        _ => return None,
                    };
                    Some((path, i128::from(*value) - i128::from(saved)))
                })
                .collect(),
        )
    }

    pub fn comparable_directories(
        &self,
        current: &OverviewSnapshot,
    ) -> Option<SavedDirectoryComparison<'_>> {
        self.change_from(current).ok()?;
        self.directories.as_deref().map(SavedDirectoryComparison)
    }

    pub fn directory_comparison<'a>(
        &self,
        current: &OverviewSnapshot,
        tiles: impl IntoIterator<Item = (&'a Path, u64, Measurement)>,
    ) -> Option<std::collections::BTreeMap<&'a Path, i128>> {
        let comparison = self.comparable_directories(current)?;
        Some(
            tiles
                .into_iter()
                .filter_map(|(path, value, measurement)| {
                    comparison
                        .difference(path, value, measurement)
                        .map(|change| (path, change))
                })
                .collect(),
        )
    }

    pub fn top_level_changes<'a>(
        &'a self,
        current: &'a OverviewSnapshot,
    ) -> Option<(Vec<ScanChange<'a>>, bool)> {
        let saved = self.map_items.as_ref()?;
        let limited = self.status.map_truncated || current.top_level_truncated;
        let mut before: std::collections::BTreeMap<_, _> = saved
            .iter()
            .map(|item| (item.path.as_path(), item))
            .collect();
        let mut changes = Vec::new();
        for (entry, value) in &current.top_level {
            let previous = before.remove(entry.path.as_path());
            if !current.measurement_for(&entry.path).complete() {
                continue;
            }
            let before = match previous {
                Some(item) if item.measurement_complete => Some(item.known_value),
                None if !limited => None,
                _ => continue,
            };
            let change = ScanChange {
                path: &entry.path,
                before,
                after: Some(*value),
            };
            if change.difference() != 0 {
                changes.push(change);
            }
        }
        if !limited {
            changes.extend(before.into_iter().filter_map(|(path, item)| {
                (item.measurement_complete && item.known_value != 0).then_some(ScanChange {
                    path,
                    before: Some(item.known_value),
                    after: None,
                })
            }));
        }
        changes.sort_by(|a, b| {
            b.difference()
                .unsigned_abs()
                .cmp(&a.difference().unsigned_abs())
                .then_with(|| a.path.cmp(b.path))
        });
        Some((changes, limited))
    }

    pub fn comparison_csv(&self, current: &OverviewSnapshot) -> Result<String, String> {
        self.change_from(current)?;
        let root = validate(current)?;
        let top_level = self.top_level_changes(current);
        let map_scope = match &top_level {
            None => "unavailable",
            Some((_, true)) => "common_paths",
            Some((_, false)) => "all_top_level_paths",
        };
        let total = ScanChange {
            path: &current.root,
            before: Some(self.summary.known_value),
            after: Some(current.progress.bytes),
        };
        let mut writer = csv::WriterBuilder::new()
            .terminator(csv::Terminator::Any(b'\n'))
            .from_writer(Output::default());
        writer
            .write_record([
                "root",
                "row_type",
                "path",
                "metric",
                "unit",
                "saved_value",
                "current_value",
                "change",
                "map_scope",
            ])
            .map_err(|error| error.to_string())?;
        let items = top_level
            .into_iter()
            .flat_map(|(items, _)| items)
            .map(|item| ("top_level", item));
        for (row_type, change) in std::iter::once(("total", total)).chain(items) {
            writer
                .write_record([
                    csv_cell(root),
                    row_type.to_owned(),
                    csv_cell(text(change.path)?),
                    self.metric.key().to_owned(),
                    self.metric.unit().to_owned(),
                    change
                        .before
                        .map_or_else(String::new, |value| value.to_string()),
                    change
                        .after
                        .map_or_else(String::new, |value| value.to_string()),
                    change.difference().to_string(),
                    map_scope.to_owned(),
                ])
                .map_err(|error| error.to_string())?;
        }
        let output = writer.into_inner().map_err(|error| error.to_string())?;
        String::from_utf8(output.bytes).map_err(|error| error.to_string())
    }

    pub fn parse(input: &str) -> Result<Self, String> {
        if input.len() > LIMIT {
            return Err("Disk-usage reports are limited to 1 MiB".into());
        }
        let mut report: Self =
            serde_json::from_str(input.strip_prefix('\u{feff}').unwrap_or(input))
                .map_err(|error| format!("Invalid disk-usage report: {error}"))?;
        if report.schema != 1
            || !matches!(
                report.scope.as_str(),
                "bounded_disk_usage_snapshot"
                    | "selected_disk_usage_sections"
                    | "disk_usage_summary"
                    | "disk_usage_baseline"
            )
        {
            return Err("Unsupported disk-usage report format".into());
        }
        text(&report.root)?;
        if let Some(items) = &report.map_items {
            if items.len() > crate::tree_overview::TOP_LEVEL_CAP {
                return Err("Disk-usage report has too many map items".into());
            }
            let mut paths = std::collections::BTreeSet::new();
            for item in items {
                text(&item.path)?;
                if item.path.parent() != Some(report.root.as_path()) || !paths.insert(&item.path) {
                    return Err("Disk-usage report has an invalid or repeated map item path".into());
                }
            }
        }
        if let Some(directories) = &mut report.directories {
            if directories.len() > crate::tree_overview::NODE_CAP {
                return Err("Disk-usage report has too many directory rows".into());
            }
            for row in directories.iter() {
                relative(&report.root, &row.path)?;
            }
            directories.sort_unstable_by(|a, b| a.path.cmp(&b.path));
            if directories
                .windows(2)
                .any(|pair| pair[0].path == pair[1].path)
            {
                return Err("Disk-usage report has a repeated directory path".into());
            }
        }
        if report.summary.measurement_complete
            && (report.status.cancelled || report.status.inaccessible_count > 0)
        {
            return Err("Disk-usage report has inconsistent scan status".into());
        }
        Ok(report)
    }
}

pub fn summary_json(snapshot: &OverviewSnapshot) -> Result<String, String> {
    let root = validate(snapshot)?;
    serialize_json(&scan_report(snapshot, root, "disk_usage_summary", false)?)
}

fn scan_report<'a>(
    snapshot: &'a OverviewSnapshot,
    root: &'a str,
    scope: &'static str,
    include_inaccessible_paths: bool,
) -> Result<ScanReport<'a>, String> {
    let inaccessible_paths = if include_inaccessible_paths {
        Some(
            snapshot
                .inaccessible_paths
                .iter()
                .map(|path| {
                    let text = text(path)?;
                    if !path.starts_with(&snapshot.root) {
                        return Err("Unreadable path is outside the scan root".into());
                    }
                    Ok(text)
                })
                .collect::<Result<Vec<_>, String>>()?,
        )
    } else {
        None
    };
    Ok(ScanReport {
        root_volume_space: snapshot.progress.root_volume_space,
        metric: snapshot.metric,
        measurement_unit: snapshot.metric.unit(),
        measurement_scope: metric_scope(snapshot),
        schema: 1,
        scope,
        root,
        summary: Summary {
            latest_observed_modified_utc: utc_timestamp(snapshot.progress.latest_modified),
            logical_bytes: (snapshot.metric == Metric::Logical).then_some(snapshot.progress.bytes),
            file_allocation_bytes: (snapshot.metric == Metric::FileAllocation
                && snapshot.measurement_complete())
            .then(|| snapshot.progress.measurement.value(snapshot.progress.bytes))
            .flatten(),
            known_bytes: (snapshot.metric != Metric::FileCount).then_some(snapshot.progress.bytes),
            known_value: snapshot.progress.bytes,
            file_count: (snapshot.metric == Metric::FileCount && snapshot.measurement_complete())
                .then(|| snapshot.progress.measurement.value(snapshot.progress.bytes))
                .flatten(),
            measurement: snapshot.progress.measurement,
            measurement_complete: snapshot.measurement_complete(),
            entries: snapshot.progress.entries,
            files: snapshot.progress.files,
            directories: snapshot.progress.directories,
        },
        status: ScanStatus {
            hard_link_aliases: (snapshot.progress.hard_link_aliases > 0).then_some(
                HardLinkAliases {
                    additional_paths: snapshot.progress.hard_link_aliases,
                    known_bytes: snapshot.progress.hard_link_alias_bytes,
                    measurement: snapshot.progress.hard_link_alias_measurement,
                    included_in_total: snapshot.progress.count_hard_link_aliases,
                },
            ),
            cancelled: snapshot.cancelled,
            filters: ScanFilters::from_snapshot(snapshot)?,
            skipped_mounts: snapshot.progress.skipped_mounts,
            skipped_hidden_directories: snapshot.progress.skipped_hidden_directories,
            skipped_hidden_files: snapshot
                .progress
                .skip_hidden_files
                .then_some(snapshot.progress.skipped_hidden_files),
            skipped_excluded_directories: snapshot.progress.skipped_excluded_directories,
            skipped_excluded_files: (!snapshot.progress.excluded_files.is_empty())
                .then_some(snapshot.progress.skipped_excluded_files),
            skipped_pattern_directories: snapshot.progress.skipped_pattern_directories,
            skipped_file_types: snapshot.progress.skipped_file_types,
            skipped_file_size: (snapshot.progress.file_types.min_logical_size.is_some()
                || snapshot.progress.file_types.max_logical_size.is_some())
            .then_some(snapshot.progress.skipped_file_size),
            skipped_modified: snapshot.progress.skipped_modified,
            unknown_modified: snapshot.progress.unknown_modified,
            tree_truncated: snapshot.truncated,
            map_truncated: snapshot.top_level_truncated,
            largest_files_truncated: snapshot.largest_files_truncated,
            inaccessible_count: snapshot.inaccessible_count,
            inaccessible_paths_truncated: snapshot.inaccessible_count
                > inaccessible_paths.as_ref().map_or(0, Vec::len),
            inaccessible_paths,
        },
    })
}

fn serialize_json(report: &impl Serialize) -> Result<String, String> {
    let mut output = Output::default();
    serde_json::to_writer_pretty(&mut output, report).map_err(|error| error.to_string())?;
    String::from_utf8(output.bytes).map_err(|error| error.to_string())
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
pub fn mounted_volumes_csv(
    roots: &[&std::path::PathBuf],
    filesystems: &std::collections::BTreeMap<
        std::path::PathBuf,
        crate::native_effect::MountedFilesystem,
    >,
    spaces: &std::collections::BTreeMap<
        std::path::PathBuf,
        Option<crate::native_effect::VolumeSpace>,
    >,
    checking: bool,
) -> Result<String, String> {
    if roots.is_empty() {
        return Err("No mounted volumes to export".into());
    }
    let mut writer = csv::WriterBuilder::new()
        .terminator(csv::Terminator::Any(b'\n'))
        .from_writer(Output::default());
    writer
        .write_record([
            "mount_path",
            "capacity_status",
            "total_bytes",
            "available_bytes",
            "used_bytes",
            "reserved_free_bytes",
            "used_percent",
            "filesystem",
            "read_only",
            "source",
        ])
        .map_err(|error| error.to_string())?;
    for &root in roots {
        let (status, values) = match spaces.get(root) {
            Some(Some(space)) => (
                "measured",
                [
                    space.total_bytes.to_string(),
                    space.available_bytes.to_string(),
                    space.used_bytes.to_string(),
                    space.reserved_free_bytes.to_string(),
                    crate::tree_filter::share_tenths(space.used_bytes, space.total_bytes)
                        .map_or_else(String::new, format_share),
                ],
            ),
            None if checking => ("pending", Default::default()),
            _ => ("unavailable", Default::default()),
        };
        let filesystem = filesystems.get(root);
        let read_only = filesystem.map_or("", |fs| if fs.read_only { "true" } else { "false" });
        let mut cells = vec![csv_cell(text(root)?), status.to_string()];
        cells.extend(values.iter().cloned());
        cells.push(csv_cell(filesystem.map_or("", |fs| fs.name.as_str())));
        cells.push(read_only.to_string());
        cells.push(csv_cell(filesystem.map_or("", |fs| fs.source.as_str())));
        writer
            .write_record(&cells)
            .map_err(|error| error.to_string())?;
    }
    let output = writer.into_inner().map_err(|error| error.to_string())?;
    String::from_utf8(output.bytes).map_err(|error| error.to_string())
}

pub fn extensions_csv(
    snapshot: &OverviewSnapshot,
    sort: crate::tree_overview::ExtensionSort,
    query: &str,
) -> Result<String, String> {
    let root = text(&snapshot.root)?;
    let known_total = snapshot.extensions.known_total();
    let rows = snapshot.extensions.rows(sort, query);
    if rows.is_empty() {
        return Err("No extension totals to export".into());
    }
    let mut writer = csv::WriterBuilder::new()
        .terminator(csv::Terminator::Any(b'\n'))
        .from_writer(Output::default());
    writer
        .write_record(
            [
                "root",
                "group",
                "extension",
                "entries",
                "metric",
                "unit",
                "known_value",
                "unknown_measurements",
                "measurement_overflowed",
                "scan_cancelled",
                "scan_inaccessible_count",
                "scan_unknown_measurements",
                "scan_measurement_overflowed",
                "grouped_known_total",
                "share_of_grouped_known_total_percent",
                "latest_observed_modified_utc",
            ]
            .into_iter()
            .chain(
                snapshot
                    .progress
                    .count_hard_link_aliases
                    .then_some("measurement_scope"),
            ),
        )
        .map_err(|error| error.to_string())?;
    for (extension, total) in rows {
        let group = extension_group(extension);
        let extension = extension
            .filter(|value| !value.is_empty())
            .map_or_else(String::new, |value| format!(".{value}"));
        writer
            .write_record(
                [
                    csv_cell(root),
                    group.into(),
                    extension,
                    total.files.to_string(),
                    snapshot.metric.key().into(),
                    snapshot.metric.unit().into(),
                    total.value.to_string(),
                    total.measurement.unknown.to_string(),
                    total.measurement.overflowed.to_string(),
                    snapshot.cancelled.to_string(),
                    snapshot.inaccessible_count.to_string(),
                    snapshot.progress.measurement.unknown.to_string(),
                    snapshot.progress.measurement.overflowed.to_string(),
                    known_total.map_or_else(String::new, |sum| sum.to_string()),
                    known_total
                        .and_then(|sum| crate::tree_filter::share_tenths(total.value, sum))
                        .map_or_else(String::new, format_share),
                    utc_timestamp(total.latest_modified).unwrap_or_default(),
                ]
                .into_iter()
                .chain(
                    snapshot
                        .progress
                        .count_hard_link_aliases
                        .then(|| metric_scope(snapshot).to_owned()),
                ),
            )
            .map_err(|error| error.to_string())?;
    }
    let output = writer.into_inner().map_err(|error| error.to_string())?;
    String::from_utf8(output.bytes).map_err(|error| error.to_string())
}

pub fn ranked_files_csv(
    snapshot: &OverviewSnapshot,
    limit: usize,
    smallest: bool,
    query: &str,
) -> Result<String, String> {
    let root = validate(snapshot)?;
    let (files, truncated) = if smallest {
        (
            &snapshot.smallest_files.files,
            snapshot.smallest_files.truncated,
        )
    } else {
        (&snapshot.largest_files, snapshot.largest_files_truncated)
    };
    let matches = crate::tree_overview::matching_ranked_files(&snapshot.root, files, query);
    if limit == 0 || matches.is_empty() {
        return Err("No ranked files to copy".into());
    }
    let limited = matches.len() > limit || truncated;
    let show_modified = files.iter().any(|file| file.modified.is_some());
    let mut writer = csv::WriterBuilder::new()
        .terminator(csv::Terminator::Any(b'\n'))
        .from_writer(Output::default());
    writer
        .write_record(
            [
                "root",
                "rank",
                "path",
                "relative_path",
                "metric",
                "bytes",
                "scan_cancelled",
                "scan_measurement_complete",
                "ranking_limited",
            ]
            .into_iter()
            .chain(smallest.then_some("ranking_order"))
            .chain(show_modified.then_some("modified_utc"))
            .chain(
                snapshot
                    .progress
                    .count_hard_link_aliases
                    .then_some("measurement_scope"),
            ),
        )
        .map_err(|error| error.to_string())?;
    for (index, file) in matches.into_iter().take(limit) {
        writer
            .write_record(
                [
                    csv_cell(root),
                    (index + 1).to_string(),
                    csv_cell(text(&file.path)?),
                    csv_cell(relative(&snapshot.root, &file.path)?),
                    snapshot.metric.key().into(),
                    file.bytes().to_string(),
                    snapshot.cancelled.to_string(),
                    snapshot.measurement_complete().to_string(),
                    limited.to_string(),
                ]
                .into_iter()
                .chain(smallest.then(|| "smallest_first".to_owned()))
                .chain(show_modified.then(|| utc_timestamp(file.modified).unwrap_or_default()))
                .chain(
                    snapshot
                        .progress
                        .count_hard_link_aliases
                        .then(|| metric_scope(snapshot).to_owned()),
                ),
            )
            .map_err(|error| error.to_string())?;
    }
    let output = writer.into_inner().map_err(|error| error.to_string())?;
    String::from_utf8(output.bytes).map_err(|error| error.to_string())
}

pub fn visible_csv(
    snapshot: &OverviewSnapshot,
    view: &View,
    share: Share,
    comparison: Option<&SavedDirectoryComparison<'_>>,
) -> Result<String, String> {
    let root = validate(snapshot)?;
    if !view.is_current() {
        return Err("Wait for the displayed tree filter to update".into());
    }
    // Refuse stale/corrupt projection indices rather than exporting different rows.
    let mut projected = View::new(view.options.clone());
    projected.refresh(&snapshot.root, &snapshot.nodes);
    if projected.indices != view.indices
        || projected.direct != view.direct
        || projected.matches != view.matches
        || projected.has_children != view.has_children
        || projected.parents != view.parents
        || projected.largest_by_parent != view.largest_by_parent
        || projected.branch_index != view.branch_index
    {
        return Err("Displayed tree projection is stale; update the view before copying".into());
    }
    if view.indices.is_empty() {
        return Err("No visible directories to copy".into());
    }
    let exclusions = serde_json::to_string(&excluded_directories(snapshot)?)
        .map_err(|error| error.to_string())?;
    let excluded_files = excluded_files(snapshot)?;
    let excluded_files_json = (!excluded_files.is_empty())
        .then(|| serde_json::to_string(&excluded_files))
        .transpose()
        .map_err(|error| error.to_string())?;
    let patterns = serde_json::to_string(&*snapshot.progress.exclusion_patterns)
        .map_err(|error| error.to_string())?;
    let include_extensions = serde_json::to_string(&*snapshot.progress.file_types.include)
        .map_err(|error| error.to_string())?;
    let exclude_extensions = serde_json::to_string(&*snapshot.progress.file_types.exclude)
        .map_err(|error| error.to_string())?;
    let (include_name, exclude_name) = snapshot.progress.file_types.name_patterns();
    let name_patterns = (include_name.is_some() || exclude_name.is_some())
        .then(|| serde_json::to_string(&[include_name, exclude_name]))
        .transpose()
        .map_err(|error| error.to_string())?;
    let min_file_size = snapshot.progress.file_types.min_logical_size;
    let max_file_size = snapshot.progress.file_types.max_logical_size;
    let size_filter = min_file_size.is_some() || max_file_size.is_some();
    let (modified_since, modified_before) = snapshot.progress.modified.utc_bounds();
    let modified_since = modified_since.unwrap_or_default();
    let modified_before = modified_before.unwrap_or_default();
    let age_reference = utc_timestamp(snapshot.progress.age_reference).unwrap_or_default();
    let mut writer = csv::WriterBuilder::new()
        .terminator(csv::Terminator::Any(b'\n'))
        .from_writer(Output::default());
    writer
        .write_record(
            [
                "root",
                "path",
                "relative_path",
                "depth",
                "logical_bytes",
                "files",
                "unreadable",
                "context",
                "query",
                "fuzzy",
                "match_case",
                "scan_cancelled",
                "tree_truncated",
                "inaccessible_count",
                "collapsed",
                "metric",
                "known_bytes",
                "unknown_measurements",
                "measurement_overflowed",
                "measurement_complete",
                "file_allocation_bytes",
                "measurement_unit",
                "known_value",
                "file_count",
                "minimum_observed_value",
                "maximum_displayed_levels",
                "sibling_order",
                "focused_branch",
                "share_basis",
                "share_base_path",
                "share_base_value",
                "share_percent",
                "skip_hidden_directories",
                "skipped_hidden_directories",
                "excluded_directories",
                "skipped_excluded_directories",
                "exclusion_patterns",
                "skipped_pattern_directories",
                "gitignore_patterns",
                "include_file_extensions",
                "exclude_file_extensions",
                "skipped_file_types",
                "modified_since_utc",
                "modified_before_utc",
                "skipped_modified",
                "unknown_modified",
                "minimum_age_seconds",
                "maximum_age_seconds",
                "age_reference_utc",
                "latest_observed_modified_utc",
                "cross_filesystems",
                "skipped_mounts",
            ]
            .into_iter()
            .chain(
                comparison
                    .into_iter()
                    .flat_map(|_| ["baseline_value", "change_from_baseline"]),
            )
            .chain(view.options.top_folders.map(|_| "top_folders"))
            .chain(
                name_patterns
                    .as_ref()
                    .map(|_| "include_exclude_filename_regex_json"),
            )
            .chain(
                size_filter
                    .then_some([
                        "minimum_file_logical_bytes",
                        "maximum_file_logical_bytes",
                        "skipped_file_size",
                    ])
                    .into_iter()
                    .flatten(),
            )
            .chain(
                excluded_files_json
                    .as_ref()
                    .map(|_| ["excluded_files", "skipped_excluded_files"])
                    .into_iter()
                    .flatten(),
            )
            .chain(
                snapshot
                    .progress
                    .skip_hidden_files
                    .then_some(["skip_hidden_files", "skipped_hidden_files"])
                    .into_iter()
                    .flatten(),
            )
            .chain(
                snapshot
                    .progress
                    .count_hard_link_aliases
                    .then_some("measurement_scope"),
            ),
        )
        .map_err(|error| error.to_string())?;
    for &index in &view.indices {
        let node = &snapshot.nodes[index];
        let measurement = share.measure(view, snapshot, index);
        writer
            .write_record(
                [
                    csv_cell(root),
                    csv_cell(text(&node.path)?),
                    csv_cell(relative(&snapshot.root, &node.path)?),
                    node.depth.to_string(),
                    if snapshot.metric == Metric::Logical {
                        node.bytes.to_string()
                    } else {
                        String::new()
                    },
                    node.files.to_string(),
                    node.unreadable.to_string(),
                    (!view.direct[index]).to_string(),
                    csv_cell(&view.options.query),
                    view.options.fuzzy.to_string(),
                    view.options.match_case.to_string(),
                    snapshot.cancelled.to_string(),
                    snapshot.truncated.to_string(),
                    snapshot.inaccessible_count.to_string(),
                    (!view.options.filtering()
                        && view.options.collapsed.contains(&node.path)
                        && view.has_children[index])
                        .to_string(),
                    snapshot.metric.key().to_string(),
                    if snapshot.metric == Metric::FileCount {
                        String::new()
                    } else {
                        node.bytes.to_string()
                    },
                    node.measurement.unknown.to_string(),
                    node.measurement.overflowed.to_string(),
                    (node.measurement.complete() && !snapshot.cancelled && !node.unreadable)
                        .to_string(),
                    if snapshot.metric == Metric::FileAllocation
                        && !snapshot.cancelled
                        && !node.unreadable
                    {
                        node.measurement
                            .value(node.bytes)
                            .map_or_else(String::new, |n| n.to_string())
                    } else {
                        String::new()
                    },
                    snapshot.metric.unit().to_string(),
                    node.bytes.to_string(),
                    if snapshot.metric == Metric::FileCount
                        && node.measurement.complete()
                        && !snapshot.cancelled
                        && !node.unreadable
                    {
                        node.bytes.to_string()
                    } else {
                        String::new()
                    },
                    view.options.minimum.to_string(),
                    view.options
                        .max_levels
                        .map_or_else(String::new, |levels| levels.to_string()),
                    view.options.sort.key().into(),
                    csv_cell(
                        view.options
                            .branch
                            .as_deref()
                            .map(text)
                            .transpose()?
                            .unwrap_or_default(),
                    ),
                    share.key().into(),
                    csv_cell(text(measurement.path)?),
                    measurement.value.to_string(),
                    measurement.tenths.map_or_else(String::new, format_share),
                    snapshot.progress.skip_hidden_directories.to_string(),
                    snapshot.progress.skipped_hidden_directories.to_string(),
                    exclusions.clone(),
                    snapshot.progress.skipped_excluded_directories.to_string(),
                    patterns.clone(),
                    snapshot.progress.skipped_pattern_directories.to_string(),
                    snapshot.progress.gitignore_patterns.to_string(),
                    include_extensions.clone(),
                    exclude_extensions.clone(),
                    snapshot.progress.skipped_file_types.to_string(),
                    modified_since.clone(),
                    modified_before.clone(),
                    snapshot.progress.skipped_modified.to_string(),
                    snapshot.progress.unknown_modified.to_string(),
                    snapshot
                        .progress
                        .file_age
                        .minimum_seconds
                        .map_or_else(String::new, |n| n.to_string()),
                    snapshot
                        .progress
                        .file_age
                        .maximum_seconds
                        .map_or_else(String::new, |n| n.to_string()),
                    age_reference.clone(),
                    utc_timestamp(node.latest_modified).unwrap_or_default(),
                    snapshot.progress.cross_filesystems.to_string(),
                    snapshot.progress.skipped_mounts.to_string(),
                ]
                .into_iter()
                .chain(comparison.into_iter().flat_map(|baseline| {
                    let previous = baseline.previous_value(&node.path, node.measurement);
                    [
                        previous.map_or_else(String::new, |value| value.to_string()),
                        previous.map_or_else(String::new, |value| {
                            (i128::from(node.bytes) - i128::from(value)).to_string()
                        }),
                    ]
                }))
                .chain(view.options.top_folders.map(|limit| limit.to_string()))
                .chain(name_patterns.iter().cloned())
                .chain(
                    size_filter
                        .then(|| {
                            [
                                min_file_size.map_or_else(String::new, |n| n.to_string()),
                                max_file_size.map_or_else(String::new, |n| n.to_string()),
                                snapshot.progress.skipped_file_size.to_string(),
                            ]
                        })
                        .into_iter()
                        .flatten(),
                )
                .chain(
                    excluded_files_json
                        .as_ref()
                        .map(|json| {
                            [
                                json.clone(),
                                snapshot.progress.skipped_excluded_files.to_string(),
                            ]
                        })
                        .into_iter()
                        .flatten(),
                )
                .chain(
                    snapshot
                        .progress
                        .skip_hidden_files
                        .then(|| {
                            [
                                true.to_string(),
                                snapshot.progress.skipped_hidden_files.to_string(),
                            ]
                        })
                        .into_iter()
                        .flatten(),
                )
                .chain(
                    snapshot
                        .progress
                        .count_hard_link_aliases
                        .then(|| metric_scope(snapshot).to_owned()),
                ),
            )
            .map_err(|error| error.to_string())?;
    }
    let output = writer.into_inner().map_err(|error| error.to_string())?;
    String::from_utf8(output.bytes).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree_overview::{OverviewNode, ScanProgress};
    fn snapshot() -> OverviewSnapshot {
        OverviewSnapshot {
            metric: Default::default(),
            map_measurements: Default::default(),
            map_link_targets: Default::default(),
            root: "/fixture".into(),
            top_level: Vec::new(),
            top_level_truncated: false,
            largest_files: Vec::new(),
            largest_files_truncated: false,
            smallest_files: Default::default(),
            extensions: Default::default(),
            build_directories: Default::default(),
            nodes: vec![
                OverviewNode {
                    latest_modified: None,
                    measurement: Default::default(),
                    path: "/fixture/branch".into(),
                    label: "branch".into(),
                    depth: 0,
                    bytes: 30,
                    files: 2,
                    unreadable: false,
                },
                OverviewNode {
                    latest_modified: None,
                    measurement: Default::default(),
                    path: "/fixture/branch/target,\"line\nname".into(),
                    label: "target,\"line\nname".into(),
                    depth: 1,
                    bytes: 10,
                    files: 1,
                    unreadable: false,
                },
                OverviewNode {
                    latest_modified: None,
                    measurement: Default::default(),
                    path: "/fixture/elsewhere".into(),
                    label: "elsewhere".into(),
                    depth: 0,
                    bytes: 50,
                    files: 1,
                    unreadable: false,
                },
            ],
            progress: ScanProgress {
                measurement: Default::default(),
                entries: 10,
                files: 4,
                directories: 3,
                bytes: 80,
                current: "/fixture".into(),
                ..Default::default()
            },
            inaccessible_paths: Vec::new(),
            inaccessible_directories: Default::default(),
            inaccessible_count: 0,
            truncated: false,
            cancelled: false,
            elapsed: Default::default(),
        }
    }
    #[test]
    fn file_counts_never_serialize_or_format_as_bytes() {
        let mut snapshot = snapshot();
        snapshot.metric = Metric::FileCount;
        snapshot.progress.bytes = snapshot.progress.files as u64;
        for node in &mut snapshot.nodes {
            node.bytes = node.files as u64;
        }
        let mut view = View::default();
        view.refresh(&snapshot.root, &snapshot.nodes);
        for unknown in [false, true] {
            snapshot.progress.measurement = if unknown {
                Measurement::unknown()
            } else {
                Measurement::default()
            };
            let report: serde_json::Value =
                serde_json::from_str(&snapshot_json(&snapshot).unwrap()).unwrap();
            assert_eq!(report["measurement_unit"], "entries");
            assert_eq!(
                report["measurement_scope"],
                "non_directory_entries_including_hard_link_aliases"
            );
            let summary = &report["summary"];
            assert!(
                summary["logical_bytes"].is_null()
                    && summary["file_allocation_bytes"].is_null()
                    && summary["known_bytes"].is_null()
            );
            assert_eq!(summary["known_value"], snapshot.progress.bytes);
            assert_eq!(
                summary["file_count"].as_u64(),
                (!unknown).then_some(snapshot.progress.bytes)
            );
        }
        let csv = visible_csv(&snapshot, &view, Share::Root, None).unwrap();
        let mut reader = csv::Reader::from_reader(csv.as_bytes());
        let header = reader.headers().unwrap().clone();
        for row in reader.records() {
            let row = row.unwrap();
            let get = |key: &str| {
                row.get(header.iter().position(|h| h == key).unwrap())
                    .unwrap()
            };
            assert_eq!(get("measurement_unit"), "entries");
            assert!(
                get("logical_bytes").is_empty()
                    && get("known_bytes").is_empty()
                    && get("file_allocation_bytes").is_empty()
            );
            assert_eq!(get("known_value"), get("file_count"));
        }
        assert_eq!(
            Metric::FileCount.text(u64::MAX, Measurement::default(), Default::default()),
            format!("{} entries", u64::MAX)
        );
        assert_eq!(
            Metric::FileCount.text(0, Measurement::unknown(), Default::default()),
            "≥0 entries"
        );
    }

    #[test]
    fn allocation_reports_name_the_metric_and_preserve_unknown_zero_and_overflow() {
        let mut snapshot = snapshot();
        snapshot.metric = Metric::FileAllocation;
        for (measurement, value) in [
            (Measurement::default(), Some(80)),
            (Measurement::unknown(), None),
            (
                Measurement {
                    unknown: 0,
                    overflowed: true,
                },
                None,
            ),
        ] {
            snapshot.progress.measurement = measurement;
            snapshot.nodes[0].measurement = measurement;
            let report: serde_json::Value =
                serde_json::from_str(&snapshot_json(&snapshot).unwrap()).unwrap();
            assert_eq!(report["metric"], "file_allocation");
            assert!(report["summary"]["logical_bytes"].is_null());
            assert_eq!(report["summary"]["known_bytes"], 80);
            assert_eq!(report["summary"]["file_allocation_bytes"].as_u64(), value);
            assert_eq!(
                report["summary"]["measurement_complete"],
                measurement.complete()
            );
            let mut view = View::default();
            view.refresh(&snapshot.root, &snapshot.nodes);
            let text = visible_csv(&snapshot, &view, Share::Root, None).unwrap();
            let mut reader = csv::Reader::from_reader(text.as_bytes());
            let headers = reader.headers().unwrap().clone();
            let row = reader.records().next().unwrap().unwrap();
            let get = |name: &str| &row[headers.iter().position(|h| h == name).unwrap()];
            assert_eq!(get("metric"), "file_allocation");
            assert_eq!(get("logical_bytes"), "");
            assert_eq!(get("known_bytes"), "30");
            assert_eq!(get("unknown_measurements"), measurement.unknown.to_string());
            assert_eq!(
                get("measurement_overflowed"),
                measurement.overflowed.to_string()
            );
            assert_eq!(
                get("file_allocation_bytes"),
                if measurement.complete() { "30" } else { "" }
            );
        }
        snapshot.progress.bytes = 0;
        snapshot.progress.measurement = Measurement::default();
        let r: serde_json::Value =
            serde_json::from_str(&snapshot_json(&snapshot).unwrap()).unwrap();
        assert_eq!(r["summary"]["file_allocation_bytes"], 0);
        snapshot.cancelled = true;
        let r: serde_json::Value =
            serde_json::from_str(&snapshot_json(&snapshot).unwrap()).unwrap();
        assert!(r["summary"]["file_allocation_bytes"].is_null());
        assert_eq!(r["summary"]["measurement_complete"], false);
    }

    #[test]
    fn json_preserves_exact_bytes_full_model_and_partial_scan_flags() {
        let mut snapshot = snapshot();
        snapshot.progress.bytes = u64::MAX;
        snapshot.nodes[0].bytes = u64::MAX;
        snapshot.cancelled = true;
        snapshot.truncated = true;
        snapshot.top_level_truncated = true;
        snapshot.inaccessible_count = 3;
        snapshot.inaccessible_paths.push("/fixture/denied".into());
        snapshot.nodes[1].unreadable = true;
        let text = snapshot_json(&snapshot).unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(json["schema"], 1);
        assert_eq!(json["root"], "/fixture");
        assert_eq!(json["summary"]["logical_bytes"].as_u64(), Some(u64::MAX));
        assert_eq!(
            json["directories"][0]["logical_bytes"].as_u64(),
            Some(u64::MAX)
        );
        assert_eq!(
            json["directories"][1]["path"],
            "/fixture/branch/target,\"line\nname"
        );
        assert_eq!(json["directories"][1]["unreadable"], true);
        assert_eq!(json["directories"].as_array().unwrap().len(), 3);
        for key in [
            "cancelled",
            "tree_truncated",
            "map_truncated",
            "inaccessible_paths_truncated",
        ] {
            assert_eq!(json["status"][key], true);
        }
        assert_eq!(json["status"]["inaccessible_count"], 3);
        assert_eq!(json["status"]["inaccessible_paths"][0], "/fixture/denied");
        assert_eq!(json["directory_rows_are_nested_totals"], true);
    }
    #[test]
    fn volume_csv_preserves_display_order_and_marks_unmeasured_rows() {
        let measured = std::path::PathBuf::from("/mnt/large, disk");
        let missing = std::path::PathBuf::from("/mnt/missing");
        let pending = std::path::PathBuf::from("/mnt/pending");
        let spaces = std::collections::BTreeMap::from([
            (
                measured.clone(),
                Some(crate::native_effect::VolumeSpace {
                    total_bytes: 100,
                    available_bytes: 20,
                    used_bytes: 70,
                    reserved_free_bytes: 10,
                }),
            ),
            (missing.clone(), None),
        ]);
        let filesystems = std::collections::BTreeMap::from([(
            measured.clone(),
            crate::native_effect::MountedFilesystem {
                name: "apfs".into(),
                read_only: true,
                source: "/dev/disk1".into(),
            },
        )]);
        let text = mounted_volumes_csv(
            &[&measured, &pending, &missing],
            &filesystems,
            &spaces,
            true,
        )
        .unwrap();
        let rows: Vec<_> = csv::Reader::from_reader(text.as_bytes())
            .records()
            .map(Result::unwrap)
            .collect();
        assert_eq!(&rows[0][0], "/mnt/large, disk");
        assert_eq!(&rows[0][1], "measured");
        assert_eq!(&rows[0][6], "70.0");
        assert_eq!(&rows[0][7], "apfs");
        assert_eq!(&rows[0][8], "true");
        assert_eq!(&rows[0][9], "/dev/disk1");
        assert_eq!(&rows[1][1], "pending");
        assert_eq!(&rows[2][1], "unavailable");
        assert!(rows[1].iter().skip(2).all(str::is_empty));
        assert!(rows[2].iter().skip(2).all(str::is_empty));
    }

    #[test]
    fn extension_csv_round_trips_distinct_groups_and_partial_measurements() {
        use crate::tree_overview::{ExtensionSort, ExtensionTotal};

        let mut snapshot = snapshot();
        assert!(extensions_csv(&snapshot, ExtensionSort::Value, "").is_err());
        snapshot.metric = Metric::FileAllocation;
        snapshot.cancelled = true;
        snapshot.progress.measurement.unknown = 3;
        snapshot.extensions.groups = vec![
            (
                "=a,\n\"b".into(),
                ExtensionTotal {
                    files: 2,
                    value: 4096,
                    measurement: Measurement::unknown(),
                    latest_modified: Some(std::time::UNIX_EPOCH),
                },
            ),
            (
                String::new(),
                ExtensionTotal {
                    files: 3,
                    ..Default::default()
                },
            ),
        ];
        snapshot.extensions.other.files = 1;
        snapshot.extensions.other.value = 4096;
        let output = extensions_csv(&snapshot, ExtensionSort::Value, "").unwrap();
        let mut reader = csv::Reader::from_reader(output.as_bytes());
        let headers = reader.headers().unwrap().clone();
        let rows: Vec<_> = reader.records().map(Result::unwrap).collect();
        assert_eq!(rows.len(), 3);
        let field = |row: usize, name| {
            &rows[row][headers.iter().position(|header| header == name).unwrap()]
        };
        assert_eq!(field(0, "extension"), ".=a,\n\"b");
        assert_eq!(field(0, "known_value"), "4096");
        assert_eq!(field(0, "unknown_measurements"), "1");
        assert_eq!(field(0, "scan_unknown_measurements"), "3");
        assert_eq!(field(0, "scan_cancelled"), "true");
        assert_eq!(field(1, "group"), "no_extension");
        assert_eq!(field(2, "group"), "other_extensions");
        assert_eq!(field(2, "metric"), "file_allocation");
        assert_eq!(field(0, "grouped_known_total"), "8192");
        assert_eq!(field(0, "share_of_grouped_known_total_percent"), "50.0");
        assert_eq!(field(1, "share_of_grouped_known_total_percent"), "0.0");
        assert_eq!(field(2, "share_of_grouped_known_total_percent"), "50.0");
        assert_eq!(
            field(0, "latest_observed_modified_utc"),
            "1970-01-01T00:00:00Z"
        );
        assert_eq!(field(1, "latest_observed_modified_utc"), "");
        let output = extensions_csv(&snapshot, ExtensionSort::Value, " .=A ").unwrap();
        let mut reader = csv::Reader::from_reader(output.as_bytes());
        let filtered: Vec<_> = reader.records().map(Result::unwrap).collect();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0], rows[0]);
        assert!(extensions_csv(&snapshot, ExtensionSort::Value, ".zip").is_err());
        for sort in [ExtensionSort::Entries, ExtensionSort::Name] {
            let output = extensions_csv(&snapshot, sort, "").unwrap();
            let mut reader = csv::Reader::from_reader(output.as_bytes());
            let groups: Vec<_> = reader
                .records()
                .map(|row| row.unwrap().get(1).unwrap().to_owned())
                .collect();
            assert_eq!(groups, ["no_extension", "extension", "other_extensions"]);
        }
    }

    #[test]
    fn csv_cells_neutralize_spreadsheet_formulas_in_file_names() {
        let mut snapshot = snapshot();
        snapshot.nodes.push(OverviewNode {
            latest_modified: None,
            measurement: Default::default(),
            path: "/fixture/=1+1.txt".into(),
            label: "=1+1.txt".into(),
            depth: 0,
            bytes: 1,
            files: 1,
            unreadable: false,
        });
        let mut view = View::default();
        view.refresh(&snapshot.root, &snapshot.nodes);
        let text = visible_csv(&snapshot, &view, Share::Root, None).unwrap();
        let mut reader = csv::Reader::from_reader(text.as_bytes());
        let headers = reader.headers().unwrap().clone();
        let column = headers
            .iter()
            .position(|key| key == "relative_path")
            .unwrap();
        let rows: Vec<_> = reader.records().map(Result::unwrap).collect();
        assert!(rows.iter().any(|row| &row[column] == "'=1+1.txt"), "{text}");
    }

    #[test]
    fn csv_exports_the_rank_limit_and_only_the_shown_folders() {
        let snapshot = snapshot();
        let mut view = View::default();
        view.options.top_folders = Some(1);
        view.refresh(&snapshot.root, &snapshot.nodes);
        let text = visible_csv(&snapshot, &view, Share::Root, None).unwrap();
        let mut reader = csv::Reader::from_reader(text.as_bytes());
        let column = reader
            .headers()
            .unwrap()
            .iter()
            .position(|key| key == "top_folders")
            .unwrap();
        let rows: Vec<_> = reader.records().map(Result::unwrap).collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(&rows[0][2], "elsewhere");
        assert_eq!(&rows[0][column], "1");
    }

    #[test]
    fn csv_exports_collapsed_projection_and_search_reveal_without_touching_json() {
        let snapshot = snapshot();
        let mut view = View::default();
        view.options.collapsed.insert(snapshot.root.join("branch"));
        view.refresh(&snapshot.root, &snapshot.nodes);
        let text = visible_csv(&snapshot, &view, Share::Root, None).unwrap();
        let rows: Vec<_> = csv::Reader::from_reader(text.as_bytes())
            .records()
            .map(Result::unwrap)
            .collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(&rows[0][2], "branch");
        assert_eq!(&rows[0][14], "true");
        assert_eq!(&rows[0][4], "30");
        view.options.query = "target".into();
        view.refresh(&snapshot.root, &snapshot.nodes);
        let text = visible_csv(&snapshot, &view, Share::Root, None).unwrap();
        let rows: Vec<_> = csv::Reader::from_reader(text.as_bytes())
            .records()
            .map(Result::unwrap)
            .collect();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| &row[14] == "false"));
        let json: serde_json::Value =
            serde_json::from_str(&snapshot_json(&snapshot).unwrap()).unwrap();
        assert_eq!(json["directories"].as_array().unwrap().len(), 3);
        view.has_children.clear();
        assert!(visible_csv(&snapshot, &view, Share::Root, None).is_err());
        view.invalidate();
        view.refresh(&snapshot.root, &snapshot.nodes);
        view.options.query.clear();
        assert!(visible_csv(&snapshot, &view, Share::Root, None).is_err());
    }
    #[test]
    fn csv_follows_visible_order_context_and_lossless_cell_quoting_without_changing_totals() {
        let snapshot = snapshot();
        let mut view = View::default();
        view.options.query = "target".into();
        view.refresh(&snapshot.root, &snapshot.nodes);
        let text = visible_csv(&snapshot, &view, Share::Root, None).unwrap();
        let mut reader = csv::Reader::from_reader(text.as_bytes());
        assert_eq!(reader.headers().unwrap().len(), 52);
        let rows: Vec<_> = reader.records().map(Result::unwrap).collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(&rows[0][2], "branch");
        assert_eq!(&rows[0][4], "30");
        assert_eq!(&rows[0][7], "true");
        assert_eq!(&rows[1][1], "/fixture/branch/target,\"line\nname");
        assert_eq!(&rows[1][4], "10");
        assert_eq!(&rows[1][7], "false");
        assert_eq!(&rows[1][8], "target");
        assert_eq!(&rows[0][11], "false");
        assert_eq!(&rows[0][12], "false");
        assert_eq!(&rows[0][13], "0");
        assert!(!text.contains("elsewhere"));
        assert_eq!(snapshot.progress.bytes, 80);
        assert_eq!(snapshot.nodes[0].bytes, 30);
        let mut partial = snapshot.clone();
        partial.cancelled = true;
        partial.truncated = true;
        partial.inaccessible_count = 2;
        let partial_text = visible_csv(&partial, &view, Share::Root, None).unwrap();
        let partial_row = csv::Reader::from_reader(partial_text.as_bytes())
            .records()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(&partial_row[11], "true");
        assert_eq!(&partial_row[12], "true");
        assert_eq!(&partial_row[13], "2");
        let json: serde_json::Value =
            serde_json::from_str(&snapshot_json(&snapshot).unwrap()).unwrap();
        assert_eq!(json["directories"].as_array().unwrap().len(), 3);
    }
    #[test]
    fn reports_preserve_filesystem_scope() {
        let mut snapshot = snapshot();
        snapshot.progress.skipped_mounts = 2;
        let report: serde_json::Value =
            serde_json::from_str(&snapshot_json(&snapshot).unwrap()).unwrap();
        assert_eq!(report["status"]["cross_filesystems"], false);
        assert_eq!(report["status"]["skipped_mounts"], 2);

        snapshot.progress.cross_filesystems = true;
        snapshot.progress.skipped_mounts = 0;
        let mut view = View::default();
        view.refresh(&snapshot.root, &snapshot.nodes);
        let csv = visible_csv(&snapshot, &view, Share::Root, None).unwrap();
        let row = csv::Reader::from_reader(csv.as_bytes())
            .records()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(&row[50], "true");
        assert_eq!(&row[51], "0");
    }

    #[test]
    fn reports_describe_the_hidden_directory_scan_scope() {
        let mut snapshot = snapshot();
        snapshot.progress.skip_hidden_directories = true;
        snapshot.progress.skipped_hidden_directories = 7;
        snapshot.progress.skip_hidden_files = true;
        snapshot.progress.skipped_hidden_files = 3;
        let mut view = View::default();
        view.refresh(&snapshot.root, &snapshot.nodes);
        let csv = visible_csv(&snapshot, &view, Share::Root, None).unwrap();
        let mut reader = csv::Reader::from_reader(csv.as_bytes());
        let header = reader.headers().unwrap().clone();
        for (name, expected) in [
            ("skip_hidden_directories", "true"),
            ("skipped_hidden_directories", "7"),
            ("skip_hidden_files", "true"),
            ("skipped_hidden_files", "3"),
        ] {
            let column = header.iter().position(|field| field == name).unwrap();
            assert!(
                reader
                    .records()
                    .all(|row| &row.unwrap()[column] == expected)
            );
            reader = csv::Reader::from_reader(csv.as_bytes());
        }
        let report: serde_json::Value =
            serde_json::from_str(&snapshot_json(&snapshot).unwrap()).unwrap();
        assert_eq!(report["status"]["skip_hidden_directories"], true);
        assert_eq!(report["status"]["skipped_hidden_directories"], 7);
        assert_eq!(report["status"]["skip_hidden_files"], true);
        assert_eq!(report["status"]["skipped_hidden_files"], 3);
    }

    #[test]
    fn ranked_csv_preserves_selected_prefix_order_and_partial_scan_status() {
        let mut snapshot = snapshot();
        snapshot.cancelled = true;
        snapshot.largest_files = vec![
            crate::tree_overview::RankedFile::new(snapshot.root.join("branch/big,file"), 42, None),
            crate::tree_overview::RankedFile::new(
                snapshot.root.join("small"),
                7,
                Some(std::time::UNIX_EPOCH),
            ),
        ];
        let text = ranked_files_csv(&snapshot, 1, false, "").unwrap();
        let mut reader = csv::Reader::from_reader(text.as_bytes());
        let rows: Vec<_> = reader.records().map(Result::unwrap).collect();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(&row[1], "1");
        assert_eq!(&row[3], "branch/big,file");
        assert_eq!(&row[5], "42");
        assert_eq!(&row[6], "true");
        assert_eq!(&row[7], "false");
        assert_eq!(&row[8], "true");
        assert_eq!(
            ranked_files_csv(&snapshot, 100, false, "")
                .unwrap()
                .lines()
                .count(),
            3
        );
        let filtered = ranked_files_csv(&snapshot, 1, false, " SMALL ").unwrap();
        let mut reader = csv::Reader::from_reader(filtered.as_bytes());
        let rows: Vec<_> = reader.records().map(Result::unwrap).collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(&rows[0][1], "2");
        assert_eq!(&rows[0][3], "small");
        assert_eq!(&rows[0][9], "1970-01-01T00:00:00Z");
        assert!(ranked_files_csv(&snapshot, 1, false, "missing").is_err());
        snapshot.smallest_files.files = snapshot.largest_files.iter().rev().cloned().collect();
        let text = ranked_files_csv(&snapshot, 1, true, "").unwrap();
        let mut reader = csv::Reader::from_reader(text.as_bytes());
        assert_eq!(
            reader.headers().unwrap().iter().next_back(),
            Some("modified_utc")
        );
        let row = reader.records().next().unwrap().unwrap();
        assert_eq!(&row[3], "small");
        assert_eq!(&row[5], "7");
        assert_eq!(&row[9], "smallest_first");
        assert_eq!(&row[10], "1970-01-01T00:00:00Z");
    }

    #[test]
    fn json_preserves_ranked_files_and_their_full_paths() {
        let mut snapshot = snapshot();
        let file = crate::tree_overview::RankedFile::new(
            snapshot.root.join("branch/file"),
            42,
            Some(std::time::UNIX_EPOCH),
        );
        snapshot.largest_files = vec![file];
        let report: serde_json::Value =
            serde_json::from_str(&snapshot_json(&snapshot).unwrap()).unwrap();
        assert_eq!(report["largest_files"][0]["path"], "/fixture/branch/file");
        assert_eq!(report["largest_files"][0]["relative_path"], "branch/file");
        assert_eq!(report["largest_files"][0]["bytes"], 42);
        assert_eq!(
            report["largest_files"][0]["modified_utc"],
            "1970-01-01T00:00:00Z"
        );
        assert_eq!(report["status"]["largest_files_truncated"], false);
    }

    #[test]
    fn reports_distinguish_observed_timestamps_from_missing_timestamps() {
        let mut snapshot = snapshot();
        let latest = std::time::UNIX_EPOCH - std::time::Duration::from_millis(125);
        snapshot.nodes[0].latest_modified = Some(latest);
        snapshot.progress.latest_modified = Some(latest);
        let report: serde_json::Value =
            serde_json::from_str(&snapshot_json(&snapshot).unwrap()).unwrap();
        let column = "latest_observed_modified_utc";
        let expected = "1969-12-31T23:59:59.875Z";
        assert_eq!(report["summary"][column], expected);
        assert_eq!(report["directories"][0][column], expected);
        assert!(report["directories"][1][column].is_null());

        let mut view = View::default();
        view.refresh(&snapshot.root, &snapshot.nodes);
        let csv = visible_csv(&snapshot, &view, Share::Root, None).unwrap();
        let mut reader = csv::Reader::from_reader(csv.as_bytes());
        let index = reader
            .headers()
            .unwrap()
            .iter()
            .position(|name| name == column)
            .unwrap();
        let mut timestamps = reader.records().map(|row| row.unwrap()[index].to_owned());
        assert!(timestamps.any(|time| time == expected));
    }

    #[test]
    fn reports_preserve_explicit_exclusion_paths_as_structured_data() {
        let mut snapshot = snapshot();
        let folder = "old, \"cache\"";
        snapshot.progress.excluded_directories =
            std::sync::Arc::new([snapshot.root.join(folder)].into());
        snapshot.progress.skipped_excluded_directories = 1;
        snapshot.progress.excluded_files =
            std::sync::Arc::new([snapshot.root.join("large.bin")].into());
        snapshot.progress.skipped_excluded_files = 1;
        snapshot.progress.exclusion_patterns = vec![String::from("node_modules")].into();
        snapshot.progress.skipped_pattern_directories = 2;
        snapshot.progress.gitignore_patterns = true;
        snapshot.progress.file_types = crate::tree_overview::FileTypes::parse("mp4, zip", "zip")
            .unwrap()
            .with_name_patterns("^clip", "-draft")
            .unwrap()
            .with_logical_size("1 KiB", "")
            .unwrap();
        snapshot.progress.skipped_file_types = 3;
        snapshot.progress.skipped_file_size = 2;
        snapshot.progress.modified =
            crate::archive_filter::ModifiedFilter::compile("2026-01-01").unwrap();
        snapshot.progress.skipped_modified = 4;
        snapshot.progress.unknown_modified = 1;
        snapshot.progress.file_age = crate::tree_overview::FileAge::parse("30d", "").unwrap();
        snapshot.progress.age_reference = Some(std::time::UNIX_EPOCH);
        let mut view = View::default();
        view.refresh(&snapshot.root, &snapshot.nodes);

        let report: serde_json::Value =
            serde_json::from_str(&snapshot_json(&snapshot).unwrap()).unwrap();
        assert_eq!(
            report["status"]["excluded_directories"],
            serde_json::json!([folder])
        );
        assert_eq!(report["status"]["skipped_excluded_directories"], 1);
        assert_eq!(
            report["status"]["excluded_files"],
            serde_json::json!(["large.bin"])
        );
        assert_eq!(report["status"]["skipped_excluded_files"], 1);
        assert_eq!(
            report["status"]["exclusion_patterns"],
            serde_json::json!(["node_modules"])
        );
        assert_eq!(report["status"]["skipped_pattern_directories"], 2);
        assert_eq!(report["status"]["gitignore_patterns"], true);
        assert_eq!(
            report["status"]["include_file_extensions"],
            serde_json::json!(["mp4", "zip"])
        );
        assert_eq!(
            report["status"]["exclude_file_extensions"],
            serde_json::json!(["zip"])
        );
        assert_eq!(report["status"]["include_filename_regex"], "^clip");
        assert_eq!(report["status"]["exclude_filename_regex"], "-draft");
        assert_eq!(report["status"]["minimum_file_logical_bytes"], 1024);
        assert_eq!(report["status"]["skipped_file_size"], 2);
        assert_eq!(report["status"]["skipped_file_types"], 3);
        assert_eq!(report["status"]["modified_since_utc"], "2026-01-01");
        assert_eq!(report["status"]["modified_before_utc"], "2026-01-02");
        assert_eq!(report["status"]["skipped_modified"], 4);
        assert_eq!(report["status"]["unknown_modified"], 1);
        assert_eq!(report["status"]["minimum_age_seconds"], 2_592_000);
        assert!(report["status"]["maximum_age_seconds"].is_null());
        assert_eq!(
            report["status"]["age_reference_utc"],
            "1970-01-01T00:00:00Z"
        );
        let csv = visible_csv(&snapshot, &view, Share::Root, None).unwrap();
        for row in csv::Reader::from_reader(csv.as_bytes()).records() {
            let row = row.unwrap();
            assert_eq!(
                row.iter().skip(row.len() - 6).collect::<Vec<_>>(),
                [
                    r#"["^clip","-draft"]"#,
                    "1024",
                    "",
                    "2",
                    r#"["large.bin"]"#,
                    "1"
                ]
            );
            assert_eq!(
                serde_json::from_str::<Vec<String>>(&row[34]).unwrap(),
                [folder]
            );
            assert_eq!(&row[35], "1");
            assert_eq!(&row[36], r#"["node_modules"]"#);
            assert_eq!(&row[37], "2");
            assert_eq!(&row[38], "true");
            assert_eq!(&row[39], r#"["mp4","zip"]"#);
            assert_eq!(&row[40], r#"["zip"]"#);
            assert_eq!(&row[41], "3");
            assert_eq!(&row[42], "2026-01-01");
            assert_eq!(&row[43], "2026-01-02");
            assert_eq!(&row[44], "4");
            assert_eq!(&row[45], "1");
            assert_eq!(&row[46], "2592000");
            assert_eq!(&row[47], "");
            assert_eq!(&row[48], "1970-01-01T00:00:00Z");
        }
    }

    #[test]
    fn csv_compares_filtered_rows_against_the_largest_observed_sibling() {
        let mut snapshot = snapshot();
        let mut sibling = snapshot.nodes[1].clone();
        sibling.path = snapshot.root.join("branch/larger");
        sibling.bytes = 20;
        snapshot.nodes.insert(2, sibling);
        let mut view = View::default();
        view.options.query = "target".into();
        view.refresh(&snapshot.root, &snapshot.nodes);
        let csv = visible_csv(&snapshot, &view, Share::LargestSibling, None).unwrap();
        let row = csv::Reader::from_reader(csv.as_bytes())
            .records()
            .last()
            .unwrap()
            .unwrap();
        assert_eq!(&row[28], "largest_sibling");
        assert_eq!(&row[29], "/fixture/branch/larger");
        assert_eq!(&row[30], "20");
        assert_eq!(&row[31], "50.0");
    }

    #[test]
    fn csv_exports_the_selected_share_and_its_actual_denominator() {
        let mut snapshot = snapshot();
        let mut view = View::default();
        view.options.query = "target".into();
        view.options.branch = Some(snapshot.nodes[0].path.clone());
        view.refresh(&snapshot.root, &snapshot.nodes);

        for (basis, base_path, base_value, percent) in [
            (Share::Root, "/fixture", "80", "12.5"),
            (Share::Parent, "/fixture/branch", "30", "33.3"),
            (Share::Branch, "/fixture/branch", "30", "33.3"),
        ] {
            let csv = visible_csv(&snapshot, &view, basis, None).unwrap();
            let row = csv::Reader::from_reader(csv.as_bytes())
                .records()
                .last()
                .unwrap()
                .unwrap();
            assert_eq!(&row[28], basis.key());
            assert_eq!(&row[29], base_path);
            assert_eq!(&row[30], base_value);
            assert_eq!(&row[31], percent);
        }

        snapshot.nodes[0].measurement = Measurement::unknown();
        let csv = visible_csv(&snapshot, &view, Share::Branch, None).unwrap();
        let row = csv::Reader::from_reader(csv.as_bytes())
            .records()
            .last()
            .unwrap()
            .unwrap();
        assert_eq!(&row[30], "30");
        assert_eq!(&row[31], "");
    }

    #[test]
    fn csv_refuses_dirty_stale_and_corrupt_projection_and_invalid_paths() {
        let mut snapshot = snapshot();
        let mut view = View::default();
        view.options.query = "target".into();
        view.refresh(&snapshot.root, &snapshot.nodes);
        view.options.query = "other".into();
        assert!(visible_csv(&snapshot, &view, Share::Root, None).is_err());
        view.options.query = "target".into();
        view.indices.push(1);
        assert!(visible_csv(&snapshot, &view, Share::Root, None).is_err());
        view.invalidate();
        view.refresh(&snapshot.root, &snapshot.nodes);
        snapshot.nodes[1].path = "/fixture/branch/renamed".into();
        assert!(visible_csv(&snapshot, &view, Share::Root, None).is_err());
        for path in [
            "/outside/node",
            "/fixture/../outside",
            "/fixture/invalid\0name",
        ] {
            snapshot.nodes[0].path = path.into();
            assert!(snapshot_json(&snapshot).is_err());
        }
        snapshot.root = "relative".into();
        assert!(snapshot_json(&snapshot).is_err());
    }
    #[cfg(unix)]
    #[test]
    fn reports_refuse_non_utf8_paths_instead_of_lossy_names() {
        use std::os::unix::ffi::OsStringExt;
        let mut snapshot = snapshot();
        snapshot.nodes[0].path = snapshot.root.join(std::ffi::OsString::from_vec(vec![0xff]));
        assert!(snapshot_json(&snapshot).is_err());
        let mut view = View::default();
        view.refresh(&snapshot.root, &snapshot.nodes);
        assert!(visible_csv(&snapshot, &view, Share::Root, None).is_err());
    }
    #[test]
    fn per_path_hard_link_totals_cannot_compare_with_deduplicated_baseline() {
        let mut snapshot = snapshot();
        let baseline = SavedSummary::capture(&snapshot).unwrap();
        snapshot.progress.hard_link_aliases = 1;
        snapshot.progress.hard_link_alias_bytes = 20;
        let report: serde_json::Value =
            serde_json::from_str(&snapshot_json(&snapshot).unwrap()).unwrap();
        assert_eq!(
            report["status"]["hard_link_aliases"]["included_in_total"],
            false
        );
        snapshot.progress.count_hard_link_aliases = true;
        assert!(baseline.change_from(&snapshot).is_err());
        let report: serde_json::Value =
            serde_json::from_str(&snapshot_json(&snapshot).unwrap()).unwrap();
        assert_eq!(
            report["measurement_scope"],
            "non_directory_entry_lengths_per_path"
        );
        assert_eq!(report["status"]["hard_link_aliases"]["additional_paths"], 1);
        assert_eq!(report["status"]["hard_link_aliases"]["known_bytes"], 20);
        assert_eq!(
            report["status"]["hard_link_aliases"]["included_in_total"],
            true
        );
        let mut view = View::default();
        view.refresh(&snapshot.root, &snapshot.nodes);
        let csv = visible_csv(&snapshot, &view, Share::Root, None).unwrap();
        let mut reader = csv::Reader::from_reader(csv.as_bytes());
        assert_eq!(
            reader.headers().unwrap().iter().next_back(),
            Some("measurement_scope")
        );
        assert!(
            reader.records().all(|row| row.unwrap().iter().next_back()
                == Some("non_directory_entry_lengths_per_path"))
        );
    }

    #[test]
    fn visible_csv_includes_comparison_columns_for_matching_folders_only() {
        let mut snapshot = snapshot();
        let baseline = SavedSummary::capture(&snapshot).unwrap();
        snapshot.nodes[0].bytes = 34;
        snapshot.nodes[2].path = snapshot.root.join("new");
        let comparison = baseline.comparable_directories(&snapshot).unwrap();
        let mut view = View::default();
        view.refresh(&snapshot.root, &snapshot.nodes);
        let csv = visible_csv(&snapshot, &view, Share::Root, Some(&comparison)).unwrap();
        let mut reader = csv::Reader::from_reader(csv.as_bytes());
        let headers = reader.headers().unwrap().clone();
        assert_eq!(&headers[52], "baseline_value");
        assert_eq!(&headers[53], "change_from_baseline");
        let rows: Vec<_> = reader.records().map(Result::unwrap).collect();
        assert_eq!((&rows[0][52], &rows[0][53]), ("30", "4"));
        assert_eq!((&rows[1][52], &rows[1][53]), ("10", "0"));
        assert_eq!((&rows[2][52], &rows[2][53]), ("", ""));
    }

    #[test]
    fn directory_comparison_requires_matching_retained_paths_and_known_values() {
        let snapshot = snapshot();
        let report = SavedSummary::parse(&snapshot_json(&snapshot).unwrap()).unwrap();
        let baseline = SavedSummary::capture(&snapshot).unwrap();
        let known = Measurement::default();
        let path = snapshot.nodes[1].path.as_path();
        let unknown_path = snapshot.root.join("branch/unretained");
        let tiles = [
            (path, 17, known),
            (unknown_path.as_path(), 12, known),
            (snapshot.nodes[2].path.as_path(), 60, Measurement::unknown()),
        ];
        for saved in [&report, &baseline] {
            let comparison = saved.comparable_directories(&snapshot).unwrap();
            assert_eq!(comparison.difference(path, 17, known), Some(7));
            assert_eq!(
                comparison.difference(path, 17, Measurement::unknown()),
                None
            );
            let result = saved.directory_comparison(&snapshot, tiles).unwrap();
            assert_eq!(result, std::collections::BTreeMap::from([(path, 7)]));
        }
        let summary = SavedSummary::parse(&summary_json(&snapshot).unwrap()).unwrap();
        assert!(summary.directory_comparison(&snapshot, tiles).is_none());
    }

    #[test]
    fn saved_baseline_round_trips_original_values_with_optional_directory_rows() {
        let mut snapshot = snapshot();
        let baseline = SavedSummary::capture(&snapshot).unwrap();
        snapshot.progress.bytes = 100;
        for include_directories in [false, true] {
            let text = baseline.baseline_json(include_directories).unwrap();
            let saved = SavedSummary::parse(&text).unwrap();
            assert_eq!(saved.change_from(&snapshot), Ok(20));
            assert_eq!(saved.summary.known_value, 80);
            assert_eq!(
                saved.comparable_directories(&snapshot).is_some(),
                include_directories
            );
            assert!(saved.map_comparison(&snapshot).is_some());
        }
    }

    #[test]
    fn captured_baseline_keeps_the_original_measurements_after_rescan() {
        let mut snapshot = snapshot();
        let entry = crate::search::synthetic_entry(
            snapshot.root.join("folder"),
            true,
            0,
            None,
            String::new(),
        )
        .unwrap();
        snapshot.top_level.push((entry, 25));
        let baseline = SavedSummary::capture(&snapshot).unwrap();

        snapshot.progress.bytes = 100;
        snapshot.top_level[0].1 = 45;
        assert_eq!(baseline.change_from(&snapshot), Ok(20));
        let (changes, limited) = baseline.top_level_changes(&snapshot).unwrap();
        assert!(!limited);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].difference(), 20);

        snapshot.cancelled = true;
        assert!(SavedSummary::capture(&snapshot).is_err());
        assert!(baseline.change_from(&snapshot).is_err());
    }

    #[test]
    fn saved_map_changes_distinguish_added_removed_and_unretained_items() {
        let mut snapshot = snapshot();
        let entry = |name: &str| {
            crate::search::synthetic_entry(
                std::path::PathBuf::from("/fixture").join(name),
                true,
                0,
                None,
                String::new(),
            )
            .unwrap()
        };
        snapshot.top_level = vec![(entry("same"), 25), (entry("removed"), 20)];
        let saved = SavedSummary::parse(&snapshot_json(&snapshot).unwrap()).unwrap();
        snapshot.top_level = vec![(entry("same"), 50), (entry("new"), 10)];
        let (changes, limited) = saved.top_level_changes(&snapshot).unwrap();
        assert!(!limited);
        let deltas = |changes: Vec<ScanChange<'_>>| {
            changes
                .into_iter()
                .map(|row| (row.path.to_path_buf(), row.difference()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            deltas(changes),
            [
                (std::path::PathBuf::from("/fixture/same"), 25),
                (std::path::PathBuf::from("/fixture/removed"), -20),
                (std::path::PathBuf::from("/fixture/new"), 10),
            ]
        );

        let csv = saved.comparison_csv(&snapshot).unwrap();
        let rows = csv::Reader::from_reader(csv.as_bytes())
            .records()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(&rows[0][1], "total");
        assert_eq!(&rows[2][5], "20");
        assert_eq!(&rows[2][6], "");
        assert_eq!(&rows[2][7], "-20");
        assert_eq!(&rows[3][5], "");
        assert_eq!(&rows[3][6], "10");
        assert_eq!(&rows[3][8], "all_top_level_paths");

        let comparison = saved.map_comparison(&snapshot).unwrap();
        assert_eq!(comparison[Path::new("/fixture/same")], 25);
        assert_eq!(comparison[Path::new("/fixture/new")], 10);
        assert!(!comparison.contains_key(Path::new("/fixture/removed")));

        snapshot.top_level_truncated = true;
        let (changes, limited) = saved.top_level_changes(&snapshot).unwrap();
        assert!(limited);
        assert_eq!(
            deltas(changes),
            [(std::path::PathBuf::from("/fixture/same"), 25)]
        );
        let comparison = saved.map_comparison(&snapshot).unwrap();
        assert_eq!(comparison.len(), 1);
        assert_eq!(comparison[Path::new("/fixture/same")], 25);
        let summary = SavedSummary::parse(&summary_json(&snapshot).unwrap()).unwrap();
        assert!(summary.top_level_changes(&snapshot).is_none());
    }

    #[test]
    fn saved_summary_reports_signed_change_only_for_matching_complete_scans() {
        let mut snapshot = snapshot();
        let saved = SavedSummary::parse(&summary_json(&snapshot).unwrap()).unwrap();
        snapshot.progress.bytes = 120;
        assert_eq!(saved.change_from(&snapshot), Ok(40));
        snapshot.progress.bytes = 70;
        assert_eq!(saved.change_from(&snapshot), Ok(-10));
        snapshot.progress.cross_filesystems = true;
        assert!(saved.change_from(&snapshot).is_err());
        snapshot.progress.cross_filesystems = false;
        snapshot.cancelled = true;
        assert!(saved.change_from(&snapshot).is_err());

        let mut old: serde_json::Value =
            serde_json::from_str(&summary_json(&snapshot).unwrap()).unwrap();
        old["status"]
            .as_object_mut()
            .unwrap()
            .remove("cross_filesystems");
        assert!(SavedSummary::parse(&old.to_string()).is_ok());
    }

    #[test]
    fn saved_summary_loads_all_export_modes_and_rejects_invalid_schema() {
        let snapshot = snapshot();
        for exported in [
            snapshot_json(&snapshot).unwrap(),
            summary_json(&snapshot).unwrap(),
            selected_json(
                &snapshot,
                JsonSections {
                    map: false,
                    ..Default::default()
                },
            )
            .unwrap(),
        ] {
            let loaded = SavedSummary::parse(&exported).unwrap();
            assert_eq!(loaded.root, snapshot.root);
            assert_eq!(loaded.metric, snapshot.metric);
            assert_eq!(loaded.summary.known_value, 80);
            assert!(loaded.summary.measurement_complete);
            assert!(!loaded.status.cancelled);
            let mut malformed: serde_json::Value = serde_json::from_str(&exported).unwrap();
            malformed["schema"] = 2.into();
            assert!(SavedSummary::parse(&malformed.to_string()).is_err());
        }
    }

    #[test]
    fn selected_json_omits_unrequested_sections_and_keeps_requested_rows() {
        let mut snapshot = snapshot();
        snapshot.nodes[0].path = "/outside".into();
        snapshot.largest_files = vec![crate::tree_overview::RankedFile::new(
            snapshot.root.join("retained"),
            42,
            None,
        )];
        snapshot.smallest_files.files = vec![crate::tree_overview::RankedFile::new(
            snapshot.root.join("empty.txt"),
            0,
            Some(std::time::UNIX_EPOCH),
        )];
        snapshot.smallest_files.truncated = true;
        snapshot.extensions.groups.push((
            "txt".into(),
            crate::tree_overview::ExtensionTotal {
                files: 2,
                value: 42,
                ..Default::default()
            },
        ));
        assert!(snapshot_json(&snapshot).is_err());
        let report: serde_json::Value = serde_json::from_str(
            &selected_json(
                &snapshot,
                JsonSections {
                    directories: false,
                    map: false,
                    largest_files: true,
                    inaccessible_paths: false,
                    smallest_files: true,
                    extensions: true,
                },
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(report["scope"], "selected_disk_usage_sections");
        assert_eq!(report["largest_files"][0]["bytes"], 42);
        assert_eq!(report["smallest_files"][0]["relative_path"], "empty.txt");
        assert_eq!(
            report["smallest_files"][0]["modified_utc"],
            "1970-01-01T00:00:00Z"
        );
        assert_eq!(report["smallest_files_truncated"], true);
        assert_eq!(report["extensions"]["known_total"], 42);
        assert_eq!(report["extensions"]["groups"][0]["extension"], "txt");
        assert_eq!(report["extensions"]["groups"][0]["share_percent"], 100.0);
        assert_eq!(report["summary"]["known_value"], 80);
        assert!(report.get("directories").is_none());
        assert!(report.get("map_items").is_none());
    }

    #[test]
    fn summary_json_preserves_totals_and_scope_without_enumerating_rows() {
        let mut snapshot = snapshot();
        snapshot.progress.root_volume_space = Some(crate::native_effect::VolumeSpace {
            total_bytes: 1000,
            available_bytes: 250,
            used_bytes: 600,
            reserved_free_bytes: 150,
        });
        snapshot.cancelled = true;
        snapshot.progress.skipped_mounts = 2;
        snapshot.inaccessible_count = 1;
        snapshot.inaccessible_paths = vec![snapshot.root.join("unreadable")];
        let full: serde_json::Value =
            serde_json::from_str(&snapshot_json(&snapshot).unwrap()).unwrap();
        let summary: serde_json::Value =
            serde_json::from_str(&summary_json(&snapshot).unwrap()).unwrap();
        assert_eq!(summary["root_volume_space"]["total_bytes"], 1000);
        assert_eq!(summary["root_volume_space"]["available_bytes"], 250);
        assert_eq!(summary["root_volume_space"]["used_bytes"], 600);
        assert_eq!(summary["root_volume_space"]["reserved_free_bytes"], 150);
        assert_eq!(summary["scope"], "disk_usage_summary");
        assert_eq!(summary["summary"], full["summary"]);
        assert_eq!(summary["status"]["cancelled"], true);
        assert_eq!(summary["status"]["skipped_mounts"], 2);
        assert_eq!(summary["status"]["inaccessible_count"], 1);
        assert!(summary["status"].get("inaccessible_paths").is_none());
        assert!(summary.get("directories").is_none());
        assert!(summary.get("map_items").is_none());
        assert!(summary.get("largest_files").is_none());
    }

    #[test]
    fn both_serializers_refuse_oversized_reports_instead_of_partial_output() {
        let mut snapshot = snapshot();
        let template = snapshot.nodes[0].clone();
        snapshot.nodes = (0..6000)
            .map(|index| {
                let mut node = template.clone();
                node.path = snapshot.root.join(format!("{index}-{}", "x".repeat(200)));
                node.label = "x".repeat(200);
                node
            })
            .collect();
        let mut view = View::default();
        view.refresh(&snapshot.root, &snapshot.nodes);
        assert!(snapshot_json(&snapshot).is_err());
        assert!(visible_csv(&snapshot, &view, Share::Root, None).is_err());
        assert!(summary_json(&snapshot).unwrap().len() < 4096);
    }
}
