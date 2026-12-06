//! Cancellable disk-usage scan and compressed directory-tree model.

use crate::archive_filter::ModifiedFilter;
use crate::disk_usage_metric::{Measurement, Metric};
use crate::panel::FileEntry;
use std::cmp::{Ordering as CmpOrdering, Reverse};
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashSet};
use std::fs::{self, DirEntry};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant, SystemTime};

pub const NODE_CAP: usize = 50_000;
pub const TOP_LEVEL_CAP: usize = 512;
pub const LARGEST_FILE_CAP: usize = 100;
pub const EXCLUDED_DIRECTORY_CAP: usize = 128;
pub const EXCLUDED_FILE_CAP: usize = 128;
pub const EXCLUSION_PATTERN_BYTE_LIMIT: usize = 4096;
pub type ExcludedDirectories = Arc<BTreeSet<PathBuf>>;
pub type ExcludedFiles = Arc<BTreeSet<PathBuf>>;
const INACCESSIBLE_PATH_CAP: usize = 256;
const EXTENSION_CAP: usize = 512;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(80);
const EXTENSION_PREVIEW_INTERVAL: Duration = Duration::from_millis(320);

#[derive(Clone, Debug, Default)]
pub struct DirectoryPatterns {
    pub lines: Arc<[String]>,
    names: globset::GlobSet,
    paths: globset::GlobSet,
    gitignore: Option<ignore::gitignore::Gitignore>,
}

impl DirectoryPatterns {
    pub fn compile(input: &str) -> Result<Self, String> {
        if input.len() > EXCLUSION_PATTERN_BYTE_LIMIT {
            return Err("Use at most 4096 bytes of folder patterns".into());
        }
        let input = input.strip_prefix('\u{feff}').unwrap_or(input);
        let mut names = globset::GlobSetBuilder::new();
        let mut paths = globset::GlobSetBuilder::new();
        let mut lines = Vec::new();
        for pattern in input.lines().map(str::trim).filter(|line| !line.is_empty()) {
            if lines.len() == 64 {
                return Err("Use at most 64 folder patterns".into());
            }
            let glob = globset::GlobBuilder::new(pattern)
                .literal_separator(true)
                .backslash_escape(true)
                .build()
                .map_err(|error| format!("Invalid folder pattern {pattern:?}: {error}"))?;
            if pattern.contains('/') {
                paths.add(glob);
            } else {
                names.add(glob);
            }
            lines.push(pattern.to_owned());
        }
        Ok(Self {
            lines: lines.into(),
            names: names.build().map_err(|error| error.to_string())?,
            paths: paths.build().map_err(|error| error.to_string())?,
            gitignore: None,
        })
    }

    pub fn compile_gitignore(root: &Path, input: &str) -> Result<Self, String> {
        if input.len() > EXCLUSION_PATTERN_BYTE_LIMIT {
            return Err("Use at most 4096 bytes of folder patterns".into());
        }
        let mut builder = ignore::gitignore::GitignoreBuilder::new(root);
        let mut lines = Vec::new();
        for (index, line) in input
            .strip_prefix('\u{feff}')
            .unwrap_or(input)
            .lines()
            .enumerate()
        {
            if line.trim().is_empty() || line.starts_with('#') {
                continue;
            }
            if lines.len() == 64 {
                return Err("Use at most 64 folder patterns".into());
            }
            builder.add_line(None, line).map_err(|error| {
                format!("Invalid .gitignore rule on line {}: {error}", index + 1)
            })?;
            lines.push(line.to_owned());
        }
        Ok(Self {
            lines: lines.into(),
            gitignore: Some(builder.build().map_err(|error| error.to_string())?),
            ..Default::default()
        })
    }

    pub fn uses_gitignore(&self) -> bool {
        self.gitignore.is_some()
    }

    fn matches(&self, root: &Path, path: &Path, name: &std::ffi::OsStr) -> bool {
        if let Some(rules) = &self.gitignore {
            return rules.matched(path, true).is_ignore();
        }
        self.names.is_match(Path::new(name))
            || (!self.paths.is_empty()
                && path
                    .strip_prefix(root)
                    .is_ok_and(|relative| self.paths.is_match(relative)))
    }
}

#[derive(Clone, Debug, Default)]
pub struct FileTypes {
    pub include: Arc<[String]>,
    pub exclude: Arc<[String]>,
    include_name: Option<Arc<regex::bytes::Regex>>,
    exclude_name: Option<Arc<regex::bytes::Regex>>,
    pub min_logical_size: Option<u64>,
    pub max_logical_size: Option<u64>,
}

impl PartialEq for FileTypes {
    fn eq(&self, other: &Self) -> bool {
        self.include == other.include
            && self.exclude == other.exclude
            && self.name_patterns() == other.name_patterns()
            && self.min_logical_size == other.min_logical_size
            && self.max_logical_size == other.max_logical_size
    }
}

impl Eq for FileTypes {}

impl FileTypes {
    pub const EXTENSION_LIMIT: usize = 64;

    pub fn supports_extension(extension: &str) -> bool {
        !extension.is_empty()
            && extension.len() <= 32
            && extension
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'+'))
    }

    pub fn parse(include: &str, exclude: &str) -> Result<Self, &'static str> {
        fn parse_extensions(input: &str) -> Result<Arc<[String]>, &'static str> {
            let mut extensions = BTreeSet::new();
            for item in input
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
            {
                let extension = item.strip_prefix('.').unwrap_or(item);
                if !FileTypes::supports_extension(extension) {
                    return Err("Enter comma-separated extensions such as mp4, mkv, zip");
                }
                extensions.insert(extension.to_ascii_lowercase());
                if extensions.len() > FileTypes::EXTENSION_LIMIT {
                    return Err("Use at most 64 extensions per list");
                }
            }
            Ok(extensions.into_iter().collect::<Vec<_>>().into())
        }

        Ok(Self {
            include: parse_extensions(include)?,
            exclude: parse_extensions(exclude)?,
            ..Default::default()
        })
    }

    pub fn with_name_patterns(
        mut self,
        include: &str,
        exclude: &str,
    ) -> Result<Self, &'static str> {
        fn compile(pattern: &str) -> Result<Option<Arc<regex::bytes::Regex>>, &'static str> {
            if pattern.is_empty() {
                return Ok(None);
            }
            if pattern.len() > 4096 {
                return Err("Use at most 4096 bytes per filename regex");
            }
            regex::bytes::RegexBuilder::new(pattern)
                .size_limit(1 << 20)
                .build()
                .map(|regex| Some(Arc::new(regex)))
                .map_err(|_| "Invalid or too complex filename regex")
        }
        self.include_name = compile(include)?;
        self.exclude_name = compile(exclude)?;
        Ok(self)
    }

    pub fn name_patterns(&self) -> (Option<&str>, Option<&str>) {
        (
            self.include_name
                .as_deref()
                .map(regex::bytes::Regex::as_str),
            self.exclude_name
                .as_deref()
                .map(regex::bytes::Regex::as_str),
        )
    }

    pub fn only_extension(&self, extension: &str) -> Self {
        Self {
            include: Arc::from([extension.to_owned()]),
            exclude: Default::default(),
            ..self.clone()
        }
    }

    pub fn excluding_extension(&self, extension: &str) -> Option<Self> {
        if !Self::supports_extension(extension) || self.exclude.len() >= Self::EXTENSION_LIMIT {
            return None;
        }
        let extension = extension.to_ascii_lowercase();
        let index = self.exclude.binary_search(&extension).err()?;
        let mut exclude = self.exclude.to_vec();
        exclude.insert(index, extension);
        Some(Self {
            exclude: exclude.into(),
            ..self.clone()
        })
    }

    pub fn with_logical_size(mut self, minimum: &str, maximum: &str) -> Result<Self, &'static str> {
        fn bound(input: &str) -> Result<Option<u64>, &'static str> {
            let input = input.trim();
            (!input.is_empty())
                .then(|| crate::query::parse_bytes(input))
                .transpose()
        }
        self.min_logical_size = bound(minimum)?;
        self.max_logical_size = bound(maximum)?;
        if self
            .min_logical_size
            .zip(self.max_logical_size)
            .is_some_and(|(min, max)| min > max)
        {
            return Err("Minimum file size must not exceed maximum file size");
        }
        Ok(self)
    }

    fn admits_size(&self, size: u64) -> bool {
        self.min_logical_size.is_none_or(|min| size >= min)
            && self.max_logical_size.is_none_or(|max| size <= max)
    }

    pub fn is_empty(&self) -> bool {
        self.include.is_empty()
            && self.exclude.is_empty()
            && self.include_name.is_none()
            && self.exclude_name.is_none()
            && self.min_logical_size.is_none()
            && self.max_logical_size.is_none()
    }

    fn admits(&self, path: &Path) -> bool {
        if self.is_empty() {
            return true;
        }
        let extension = path.extension().map(std::ffi::OsStr::as_encoded_bytes);
        let matches = |list: &[String]| {
            extension.is_some_and(|extension| {
                list.iter()
                    .any(|item| extension.eq_ignore_ascii_case(item.as_bytes()))
            })
        };
        let name = path
            .file_name()
            .map(std::ffi::OsStr::as_encoded_bytes)
            .unwrap_or_default();
        (self.include.is_empty() || matches(&self.include))
            && !matches(&self.exclude)
            && self
                .include_name
                .as_ref()
                .is_none_or(|regex| regex.is_match(name))
            && !self
                .exclude_name
                .as_ref()
                .is_some_and(|regex| regex.is_match(name))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileAge {
    pub minimum_seconds: Option<u64>,
    pub maximum_seconds: Option<u64>,
}

impl FileAge {
    pub fn parse(minimum: &str, maximum: &str) -> Result<Self, &'static str> {
        let parse = |input: &str| {
            (!input.trim().is_empty())
                .then(|| crate::query::parse_age_seconds(input))
                .transpose()
        };
        let minimum_seconds = parse(minimum)?;
        let maximum_seconds = parse(maximum)?;
        if minimum_seconds
            .zip(maximum_seconds)
            .is_some_and(|(min, max)| min > max)
        {
            return Err("Minimum age cannot exceed maximum age");
        }
        Ok(Self {
            minimum_seconds,
            maximum_seconds,
        })
    }

    pub fn is_empty(self) -> bool {
        self.minimum_seconds.is_none() && self.maximum_seconds.is_none()
    }

    fn matches(self, reference: SystemTime, modified: SystemTime) -> bool {
        match reference.duration_since(modified) {
            Ok(age) => {
                self.minimum_seconds
                    .is_none_or(|min| age >= Duration::from_secs(min))
                    && self
                        .maximum_seconds
                        .is_none_or(|max| age <= Duration::from_secs(max))
            }
            Err(_) => self.minimum_seconds.is_none(),
        }
    }
}

#[derive(Default)]
pub struct ScanScope {
    pub skip_hidden_directories: bool,
    pub skip_hidden_files: bool,
    pub count_hard_link_aliases: bool,
    pub cross_filesystems: bool,
    pub excluded_directories: ExcludedDirectories,
    pub excluded_files: ExcludedFiles,
    pub patterns: DirectoryPatterns,
    pub file_types: FileTypes,
    pub modified: ModifiedFilter,
    pub file_age: FileAge,
}

pub type Notify = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Debug, Default)]
pub struct ScanProgress {
    pub root_volume_space: Option<crate::native_effect::VolumeSpace>,
    pub latest_modified: Option<SystemTime>,
    pub elapsed: Duration,
    pub entries: usize,
    pub files: usize,
    pub directories: usize,
    pub bytes: u64,
    pub measurement: Measurement,
    pub current: PathBuf,
    pub skip_hidden_directories: bool,
    pub skip_hidden_files: bool,
    pub count_hard_link_aliases: bool,
    pub hard_link_aliases: usize,
    pub hard_link_alias_bytes: u64,
    pub hard_link_alias_measurement: Measurement,
    pub cross_filesystems: bool,
    pub skipped_hidden_directories: usize,
    pub skipped_hidden_files: usize,
    pub skipped_mounts: usize,
    pub excluded_directories: ExcludedDirectories,
    pub skipped_excluded_directories: usize,
    pub excluded_files: ExcludedFiles,
    pub skipped_excluded_files: usize,
    pub exclusion_patterns: Arc<[String]>,
    pub gitignore_patterns: bool,
    pub skipped_pattern_directories: usize,
    pub file_types: FileTypes,
    pub modified: ModifiedFilter,
    pub file_age: FileAge,
    pub skipped_file_types: usize,
    pub skipped_file_size: usize,
    pub skipped_modified: usize,
    pub unknown_modified: usize,
    pub age_reference: Option<SystemTime>,
}

#[derive(Clone, Debug)]
pub struct OverviewNode {
    pub latest_modified: Option<SystemTime>,
    pub path: PathBuf,
    pub label: String,
    pub depth: usize,
    pub bytes: u64,
    pub measurement: Measurement,
    pub files: usize,
    pub unreadable: bool,
}

#[derive(Clone, Debug)]
pub struct OverviewSnapshot {
    pub root: PathBuf,
    pub metric: Metric,
    pub map_measurements: std::collections::HashMap<PathBuf, Measurement>,
    pub map_link_targets: std::collections::HashMap<PathBuf, Option<PathBuf>>,
    pub top_level: Vec<(FileEntry, u64)>,
    pub top_level_truncated: bool,
    pub largest_files: Vec<RankedFile>,
    pub largest_files_truncated: bool,
    pub smallest_files: RankedFilesPreview,
    pub extensions: ExtensionUsage,
    pub build_directories: BTreeSet<PathBuf>,
    pub nodes: Vec<OverviewNode>,
    pub progress: ScanProgress,
    pub inaccessible_paths: Vec<PathBuf>,
    pub inaccessible_directories: BTreeSet<PathBuf>,
    pub inaccessible_count: usize,
    pub truncated: bool,
    pub cancelled: bool,
    pub elapsed: Duration,
}

#[derive(Clone, Debug, Default)]
pub struct ExtensionTotal {
    pub latest_modified: Option<SystemTime>,
    pub files: usize,
    pub value: u64,
    pub measurement: Measurement,
}

impl ExtensionTotal {
    fn add(
        &mut self,
        files: usize,
        value: u64,
        measurement: Measurement,
        modified: Option<SystemTime>,
    ) {
        self.latest_modified = self.latest_modified.max(modified);
        self.files = self.files.saturating_add(files);
        self.measurement.add(&mut self.value, value, measurement);
    }
}

#[derive(Clone, Debug, Default)]
pub struct ExtensionUsage {
    pub groups: Vec<(String, ExtensionTotal)>,
    pub other: ExtensionTotal,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExtensionSort {
    #[default]
    Value,
    Entries,
    Name,
    Newest,
}

impl ExtensionUsage {
    pub fn known_total(&self) -> Option<u64> {
        self.groups
            .iter()
            .map(|(_, total)| total)
            .chain(std::iter::once(&self.other))
            .try_fold(0u64, |sum, total| {
                if total.measurement.overflowed {
                    None
                } else {
                    sum.checked_add(total.value)
                }
            })
    }

    pub fn rows(&self, sort: ExtensionSort, query: &str) -> Vec<(Option<&str>, &ExtensionTotal)> {
        let query = query.trim().to_ascii_lowercase();
        let mut groups: Vec<_> = self.groups.iter().collect();
        match sort {
            ExtensionSort::Value => {}
            ExtensionSort::Entries => groups.sort_unstable_by(|(a_key, a), (b_key, b)| {
                b.files.cmp(&a.files).then_with(|| a_key.cmp(b_key))
            }),
            ExtensionSort::Name => groups.sort_unstable_by(|(a, _), (b, _)| a.cmp(b)),
            ExtensionSort::Newest => groups.sort_unstable_by(|(a_key, a), (b_key, b)| {
                b.latest_modified
                    .cmp(&a.latest_modified)
                    .then_with(|| a_key.cmp(b_key))
            }),
        }
        groups
            .into_iter()
            .map(|(extension, total)| (Some(extension.as_str()), total))
            .chain((self.other.files > 0).then_some((None, &self.other)))
            .filter(|(extension, _)| {
                query.is_empty()
                    || match extension {
                        Some("") => "no extension".contains(&query),
                        Some(extension) => {
                            extension.contains(query.strip_prefix('.').unwrap_or(&query))
                        }
                        None => "other extensions".contains(&query),
                    }
            })
            .collect()
    }
}

#[derive(Default)]
struct ExtensionScan {
    groups: BTreeMap<String, ExtensionTotal>,
    other: ExtensionTotal,
    changed: bool,
    last_preview: Option<Instant>,
}

impl ExtensionScan {
    fn observe(
        &mut self,
        path: &Path,
        value: u64,
        measurement: Measurement,
        modified: Option<SystemTime>,
    ) {
        self.changed = true;
        let extension = match path.extension() {
            None => "",
            Some(extension) => match extension.to_str() {
                Some(extension) => extension,
                None => {
                    self.other.add(1, value, measurement, modified);
                    return;
                }
            },
        };
        let key = if extension.bytes().any(|byte| byte.is_ascii_uppercase()) {
            std::borrow::Cow::Owned(extension.to_ascii_lowercase())
        } else {
            std::borrow::Cow::Borrowed(extension)
        };
        if let Some(total) = self.groups.get_mut(key.as_ref()) {
            total.add(1, value, measurement, modified);
            return;
        }
        if self.groups.len() == EXTENSION_CAP {
            // Retain a stable set regardless of directory traversal order.
            if self
                .groups
                .last_key_value()
                .is_some_and(|(last, _)| last.as_str() <= key.as_ref())
            {
                self.other.add(1, value, measurement, modified);
                return;
            }
            if let Some((_, evicted)) = self.groups.pop_last() {
                self.other.add(
                    evicted.files,
                    evicted.value,
                    evicted.measurement,
                    evicted.latest_modified,
                );
            }
        }
        let mut total = ExtensionTotal::default();
        total.add(1, value, measurement, modified);
        self.groups.insert(key.into_owned(), total);
    }

    fn take_preview(&mut self, now: Instant) -> Option<ExtensionUsage> {
        if !self.changed
            || self
                .last_preview
                .is_some_and(|last| now.duration_since(last) < EXTENSION_PREVIEW_INTERVAL)
        {
            return None;
        }
        self.last_preview = Some(now);
        self.changed = false;
        Some(Self::sorted(
            self.groups
                .iter()
                .map(|(key, total)| (key.clone(), total.clone())),
            self.other.clone(),
        ))
    }

    fn finish(self) -> ExtensionUsage {
        Self::sorted(self.groups, self.other)
    }

    fn sorted(
        groups: impl IntoIterator<Item = (String, ExtensionTotal)>,
        other: ExtensionTotal,
    ) -> ExtensionUsage {
        let mut groups: Vec<_> = groups.into_iter().collect();
        groups
            .sort_by(|(a_key, a), (b_key, b)| b.value.cmp(&a.value).then_with(|| a_key.cmp(b_key)));
        ExtensionUsage { groups, other }
    }
}

impl OverviewSnapshot {
    pub fn measurement_for(&self, path: &Path) -> Measurement {
        self.map_measurements.get(path).copied().unwrap_or_else(|| {
            if self.metric == Metric::Logical {
                Measurement::default()
            } else {
                Measurement::unknown()
            }
        })
    }
    pub fn measurement_complete(&self) -> bool {
        self.progress.measurement.complete() && !self.cancelled && self.inaccessible_count == 0
    }
}
#[derive(Clone, Debug)]
pub struct OverviewProgress {
    pub progress: ScanProgress,
    pub largest: Option<RankedFilesPreview>,
    pub smallest: Option<RankedFilesPreview>,
    pub extensions: Option<ExtensionUsage>,
}

#[derive(Clone, Debug)]
pub enum OverviewEvent {
    Progress(Box<OverviewProgress>),
    Complete(Box<OverviewSnapshot>),
}

pub struct OverviewRun {
    receiver: Receiver<OverviewEvent>,
    cancelled: Arc<AtomicBool>,
}

impl OverviewRun {
    pub fn try_recv(&self) -> Result<OverviewEvent, TryRecvError> {
        self.receiver.try_recv()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

impl Drop for OverviewRun {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
fn spawn(root: PathBuf, notify: Notify) -> OverviewRun {
    spawn_metric(root, Metric::Logical, notify)
}

#[cfg(test)]
fn spawn_metric(root: PathBuf, metric: Metric, notify: Notify) -> OverviewRun {
    spawn_scoped(root, metric, ScanScope::default(), notify)
}

pub fn spawn_scoped(
    root: PathBuf,
    metric: Metric,
    scope: ScanScope,
    notify: Notify,
) -> OverviewRun {
    spawn_metric_with_cap(root, metric, scope, NODE_CAP, notify)
}
#[cfg(test)]
fn spawn_with_cap(root: PathBuf, node_cap: usize, notify: Notify) -> OverviewRun {
    spawn_metric_with_cap(
        root,
        Metric::Logical,
        ScanScope::default(),
        node_cap,
        notify,
    )
}
fn spawn_metric_with_cap(
    root: PathBuf,
    metric: Metric,
    scope: ScanScope,
    node_cap: usize,
    notify: Notify,
) -> OverviewRun {
    let cancelled = Arc::new(AtomicBool::new(false));
    let worker_cancelled = Arc::clone(&cancelled);
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        run_worker(
            root,
            metric,
            scope,
            node_cap.max(1),
            worker_cancelled,
            sender,
            notify,
        );
    });
    OverviewRun {
        receiver,
        cancelled,
    }
}

struct Frame {
    build_markers: BuildMarkers,
    latest_modified: Option<SystemTime>,
    node_index: Option<usize>,
    path: PathBuf,
    depth: usize,
    entries: std::vec::IntoIter<DirEntry>,
    top_entry: Option<FileEntry>,
    bytes: u64,
    measurement: Measurement,
    files: usize,
    direct_files: usize,
    child_nodes: Vec<usize>,
    children_truncated: bool,
}

#[derive(Default)]
struct BuildMarkers {
    cargo: bool,
    package: bool,
    cmake: bool,
}

impl BuildMarkers {
    fn observe(&mut self, entry: &DirEntry) {
        let name = entry.file_name();
        let marker = match name.to_str() {
            Some("Cargo.toml") => &mut self.cargo,
            Some("package.json") => &mut self.package,
            Some("CMakeLists.txt") => &mut self.cmake,
            _ => return,
        };
        *marker |= entry.file_type().is_ok_and(|kind| kind.is_file());
    }

    fn matches(&self, path: &Path) -> bool {
        match path.file_name().and_then(std::ffi::OsStr::to_str) {
            Some("target") => self.cargo,
            Some("build") => self.package || self.cmake,
            Some("dist") => self.package,
            _ => false,
        }
    }
}

/// Materialize a directory before descending so the traversal stack does not
/// retain one open directory descriptor per level.
fn drain_directory(
    path: &Path,
    cancelled: &AtomicBool,
) -> io::Result<(Vec<DirEntry>, bool, BuildMarkers)> {
    let mut entries = Vec::new();
    let mut had_read_error = false;
    let mut build_markers = BuildMarkers::default();
    for entry in fs::read_dir(path)? {
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        match entry {
            Ok(entry) => {
                build_markers.observe(&entry);
                entries.push(entry);
            }
            Err(_) => had_read_error = true,
        }
    }
    Ok((entries, had_read_error, build_markers))
}

#[derive(Clone, Debug)]
struct RawNode {
    latest_modified: Option<SystemTime>,
    path: PathBuf,
    bytes: u64,
    measurement: Measurement,
    files: usize,
    direct_files: usize,
    children: Vec<usize>,
    children_truncated: bool,
    unreadable: bool,
}

fn pending_raw_node(path: PathBuf) -> RawNode {
    RawNode {
        latest_modified: None,
        path,
        bytes: 0,
        measurement: Measurement::default(),
        files: 0,
        direct_files: 0,
        children: Vec::new(),
        children_truncated: false,
        unreadable: false,
    }
}

struct TopLevelItem {
    symlink: bool,
    entry: FileEntry,
    bytes: u64,
    measurement: Measurement,
}

impl PartialEq for TopLevelItem {
    fn eq(&self, other: &Self) -> bool {
        self.bytes == other.bytes && self.entry.path == other.entry.path
    }
}

impl Eq for TopLevelItem {}

impl Ord for TopLevelItem {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        self.bytes
            .cmp(&other.bytes)
            .then_with(|| self.entry.path.cmp(&other.entry.path))
    }
}

impl PartialOrd for TopLevelItem {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

#[derive(Default)]
struct TopLevelSet {
    items: BinaryHeap<Reverse<TopLevelItem>>,
    truncated: bool,
}

type RankedItems = (
    Vec<(FileEntry, u64)>,
    bool,
    std::collections::HashMap<PathBuf, Measurement>,
    std::collections::HashMap<PathBuf, Option<PathBuf>>,
);
impl TopLevelSet {
    fn push_measured(&mut self, entry: FileEntry, bytes: u64, measurement: Measurement) {
        self.push_entry(entry, bytes, measurement, false);
    }

    fn push_entry(
        &mut self,
        entry: FileEntry,
        bytes: u64,
        measurement: Measurement,
        symlink: bool,
    ) {
        let candidate = Reverse(TopLevelItem {
            symlink,
            entry,
            bytes,
            measurement,
        });
        if self.items.len() < TOP_LEVEL_CAP {
            self.items.push(candidate);
            return;
        }
        self.truncated = true;
        if self
            .items
            .peek()
            .is_some_and(|smallest| candidate.0 > smallest.0)
        {
            self.items.pop();
            self.items.push(candidate);
        }
    }

    fn into_sorted(self) -> RankedItems {
        let measurements = self
            .items
            .iter()
            .map(|item| (item.0.entry.path.clone(), item.0.measurement))
            .collect();
        let link_targets = self
            .items
            .iter()
            .filter(|item| item.0.symlink)
            .map(|item| {
                let entry = &item.0.entry;
                let target = fs::read_link(&entry.path).ok().filter(|_| {
                    let crate::panel::ListingIdentity::Captured(expected) = &entry.identity else {
                        return false;
                    };
                    crate::path_identity::PathIdentity::observe(&entry.path)
                        .is_ok_and(|current| expected.same_shallow_binding(&current))
                });
                (entry.path.clone(), target)
            })
            .collect();
        let mut items: Vec<_> = self
            .items
            .into_iter()
            .map(|item| (item.0.entry, item.0.bytes))
            .collect();
        items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.name.cmp(&b.0.name)));
        (items, self.truncated, measurements, link_targets)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RankedFile {
    bytes: u64,
    pub path: PathBuf,
    pub modified: Option<SystemTime>,
}

impl RankedFile {
    pub(crate) fn new(path: PathBuf, bytes: u64, modified: Option<SystemTime>) -> Self {
        Self {
            path,
            bytes,
            modified,
        }
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

pub fn matching_ranked_files<'a>(
    root: &Path,
    files: &'a [RankedFile],
    query: &str,
) -> Vec<(usize, &'a RankedFile)> {
    let query = query.trim().to_lowercase();
    files
        .iter()
        .enumerate()
        .filter(|(_, file)| {
            query.is_empty()
                || file
                    .path
                    .strip_prefix(root)
                    .unwrap_or(&file.path)
                    .to_string_lossy()
                    .to_lowercase()
                    .contains(&query)
        })
        .collect()
}

#[derive(Clone, Debug, Default)]
pub struct RankedFilesPreview {
    pub files: Vec<RankedFile>,
    pub truncated: bool,
}

#[derive(Default)]
struct FileRanking<const SMALLEST: bool> {
    items: BinaryHeap<(u64, PathBuf, Option<SystemTime>)>,
    truncated: bool,
    changed: bool,
}

impl<const SMALLEST: bool> FileRanking<SMALLEST> {
    fn rank(value: u64) -> u64 {
        // Both heaps keep the least desirable retained row at the top.
        if SMALLEST { value } else { !value }
    }

    fn observe(&mut self, path: &Path, bytes: u64, modified: Option<SystemTime>) {
        let rank = Self::rank(bytes);
        if self.items.len() == LARGEST_FILE_CAP {
            self.changed |= !self.truncated;
            self.truncated = true;
            let worst = self.items.peek().expect("full heap");
            if (rank, path) >= (worst.0, worst.1.as_path()) {
                return;
            }
            self.items.pop();
        }
        self.items.push((rank, path.to_path_buf(), modified));
        self.changed = true;
    }

    fn take_preview(&mut self) -> Option<RankedFilesPreview> {
        std::mem::take(&mut self.changed).then(|| Self::preview(self.items.clone(), self.truncated))
    }

    fn finish(self) -> RankedFilesPreview {
        Self::preview(self.items, self.truncated)
    }

    fn preview(
        items: BinaryHeap<(u64, PathBuf, Option<SystemTime>)>,
        truncated: bool,
    ) -> RankedFilesPreview {
        let files = items
            .into_sorted_vec()
            .into_iter()
            .map(|(rank, path, modified)| RankedFile::new(path, Self::rank(rank), modified))
            .collect();
        RankedFilesPreview { files, truncated }
    }
}

struct ScanState {
    metric: Metric,
    progress: ScanProgress,
    largest_files: FileRanking<false>,
    smallest_files: FileRanking<true>,
    extensions: ExtensionScan,
    build_directories: BTreeSet<PathBuf>,
    inaccessible_paths: Vec<PathBuf>,
    inaccessible_directories: BTreeSet<PathBuf>,
    inaccessible_count: usize,
    truncated: bool,
    started: Instant,
    last_progress: Instant,
}

impl ScanState {
    fn new(root: &Path, metric: Metric, skip_hidden_directories: bool) -> Self {
        let started = Instant::now();
        Self {
            metric,
            progress: ScanProgress {
                directories: 1,
                current: root.to_path_buf(),
                skip_hidden_directories,
                ..Default::default()
            },
            largest_files: FileRanking::default(),
            smallest_files: FileRanking::default(),
            extensions: ExtensionScan::default(),
            build_directories: BTreeSet::new(),
            inaccessible_paths: Vec::new(),
            inaccessible_directories: BTreeSet::new(),
            inaccessible_count: 0,
            truncated: false,
            started,
            last_progress: started,
        }
    }

    fn inaccessible(&mut self, path: PathBuf, directory: bool) {
        self.progress.measurement.unknown = self.progress.measurement.unknown.saturating_add(1);
        self.inaccessible_count = self.inaccessible_count.saturating_add(1);
        if self.inaccessible_paths.len() < INACCESSIBLE_PATH_CAP {
            if directory {
                self.inaccessible_directories.insert(path.clone());
            }
            self.inaccessible_paths.push(path);
        }
    }

    fn send_progress(&mut self, sender: &mpsc::Sender<OverviewEvent>, notify: &Notify) -> bool {
        let now = Instant::now();
        if now.duration_since(self.last_progress) < PROGRESS_INTERVAL {
            return true;
        }
        self.progress.elapsed = now.duration_since(self.started);
        if sender
            .send(OverviewEvent::Progress(Box::new(OverviewProgress {
                progress: self.progress.clone(),
                largest: self.largest_files.take_preview(),
                smallest: self.smallest_files.take_preview(),
                extensions: self.extensions.take_preview(now),
            })))
            .is_err()
        {
            return false;
        }
        self.last_progress = now;
        notify();
        true
    }
}

fn run_worker(
    root: PathBuf,
    metric: Metric,
    scope: ScanScope,
    node_cap: usize,
    cancelled: Arc<AtomicBool>,
    sender: mpsc::Sender<OverviewEvent>,
    notify: Notify,
) {
    let ScanScope {
        skip_hidden_directories,
        skip_hidden_files,
        count_hard_link_aliases,
        cross_filesystems,
        excluded_directories,
        excluded_files,
        patterns,
        file_types,
        modified,
        file_age,
    } = scope;
    let age_reference = SystemTime::now();
    let mut state = ScanState::new(&root, metric, skip_hidden_directories);
    state.progress.excluded_directories = excluded_directories;
    state.progress.skip_hidden_files = skip_hidden_files;
    state.progress.count_hard_link_aliases = count_hard_link_aliases && metric != Metric::FileCount;
    state.progress.excluded_files = excluded_files;
    state.progress.cross_filesystems = cross_filesystems;
    state.progress.file_types = file_types;
    state.progress.modified = modified;
    state.progress.file_age = file_age;
    state.progress.age_reference = (!file_age.is_empty()).then_some(age_reference);
    state.progress.exclusion_patterns = patterns.lines.clone();
    state.progress.gitignore_patterns = patterns.uses_gitignore();
    let Ok((root_entries, root_read_error, root_markers)) = drain_directory(&root, &cancelled)
    else {
        state.inaccessible(root.clone(), true);
        finish(
            root,
            Vec::new(),
            None,
            TopLevelSet::default(),
            state,
            false,
            &sender,
            &notify,
        );
        return;
    };
    if root_read_error {
        state.inaccessible(root.clone(), true);
    }
    if !cancelled.load(Ordering::Relaxed) {
        state.progress.root_volume_space = crate::native_effect::probe_volume_space(&root);
    }

    let root_device = device_of(&root);
    let mut seen_links = HashSet::new();
    let mut raw_nodes = Vec::new();
    let mut truncated = false;
    let root_node = push_raw_node(
        &mut raw_nodes,
        pending_raw_node(root.clone()),
        node_cap,
        &mut truncated,
    );
    state.truncated |= truncated;
    let mut stack = vec![Frame {
        build_markers: root_markers,
        latest_modified: None,
        node_index: root_node,
        path: root.clone(),
        depth: 0,
        entries: root_entries.into_iter(),
        top_entry: None,
        bytes: 0,
        measurement: if root_read_error {
            Measurement::unknown()
        } else {
            Measurement::default()
        },
        files: 0,
        direct_files: 0,
        child_nodes: Vec::new(),
        children_truncated: root_read_error,
    }];
    let mut top_level = TopLevelSet::default();
    let mut was_cancelled = false;

    while !stack.is_empty() {
        if cancelled.load(Ordering::Acquire) {
            was_cancelled = true;
            break;
        }

        let next = stack.last_mut().and_then(|frame| frame.entries.next());
        match next {
            Some(dir_entry) => {
                let path = dir_entry.path();
                state.progress.current = path.clone();
                let Ok(file_type) = dir_entry.file_type() else {
                    state.progress.entries = state.progress.entries.saturating_add(1);
                    state.inaccessible(path, false);
                    if let Some(parent) = stack.last_mut() {
                        parent.measurement.unknown = parent.measurement.unknown.saturating_add(1);
                    }
                    continue;
                };
                if file_type.is_dir() {
                    let name = dir_entry.file_name();
                    let skipped = if state.progress.excluded_directories.contains(&path) {
                        Some(&mut state.progress.skipped_excluded_directories)
                    } else if skip_hidden_directories
                        && name.as_encoded_bytes().first() == Some(&b'.')
                    {
                        Some(&mut state.progress.skipped_hidden_directories)
                    } else if patterns.matches(&root, &path, &name) {
                        Some(&mut state.progress.skipped_pattern_directories)
                    } else {
                        None
                    };
                    if let Some(skipped) = skipped {
                        *skipped = skipped.saturating_add(1);
                        if !state.send_progress(&sender, &notify) {
                            return;
                        }
                        continue;
                    }
                }
                if !file_type.is_dir() && state.progress.excluded_files.contains(&path) {
                    state.progress.skipped_excluded_files =
                        state.progress.skipped_excluded_files.saturating_add(1);
                    if !state.send_progress(&sender, &notify) {
                        return;
                    }
                    continue;
                }
                if !file_type.is_dir()
                    && skip_hidden_files
                    && dir_entry.file_name().as_encoded_bytes().first() == Some(&b'.')
                {
                    state.progress.skipped_hidden_files =
                        state.progress.skipped_hidden_files.saturating_add(1);
                    if !state.send_progress(&sender, &notify) {
                        return;
                    }
                    continue;
                }
                if !file_type.is_dir() && !state.progress.file_types.admits(&path) {
                    state.progress.skipped_file_types =
                        state.progress.skipped_file_types.saturating_add(1);
                    if !state.send_progress(&sender, &notify) {
                        return;
                    }
                    continue;
                }
                if file_type.is_dir() {
                    state.progress.entries = state.progress.entries.saturating_add(1);
                    state.progress.directories = state.progress.directories.saturating_add(1);
                    let metadata = dir_entry.metadata().ok();
                    let mut top_entry = (stack.len() == 1)
                        .then(|| {
                            metadata
                                .as_ref()
                                .and_then(|meta| FileEntry::from_meta(path.clone(), meta))
                        })
                        .flatten();
                    if let Some(entry) = &mut top_entry {
                        entry.modified = None;
                    }
                    if skip_mount(cross_filesystems, root_device, metadata.as_ref()) {
                        state.progress.skipped_mounts =
                            state.progress.skipped_mounts.saturating_add(1);
                        // Another mount (e.g. /proc or a network share under
                        // the scanned root): list it, but do not walk into it.
                        let node = RawNode {
                            latest_modified: None,
                            path,
                            bytes: 0,
                            measurement: Measurement::default(),
                            files: 0,
                            direct_files: 0,
                            children: Vec::new(),
                            children_truncated: true,
                            unreadable: false,
                        };
                        let child_index =
                            push_raw_node(&mut raw_nodes, node, node_cap, &mut state.truncated);
                        if let Some(parent) = stack.last_mut() {
                            if let Some(index) = child_index {
                                parent.child_nodes.push(index);
                            } else {
                                parent.children_truncated = true;
                            }
                        }
                        if let Some(entry) = top_entry {
                            top_level.push_measured(entry, 0, Measurement::default());
                        }
                        if !state.send_progress(&sender, &notify) {
                            return;
                        }
                        continue;
                    }
                    match drain_directory(&path, &cancelled) {
                        Ok((entries, had_read_error, build_markers)) => {
                            if state.build_directories.len() < node_cap
                                && stack
                                    .last()
                                    .is_some_and(|parent| parent.build_markers.matches(&path))
                            {
                                state.build_directories.insert(path.clone());
                            }
                            if had_read_error {
                                state.inaccessible(path.clone(), true);
                            }
                            let node_index = push_raw_node(
                                &mut raw_nodes,
                                pending_raw_node(path.clone()),
                                node_cap,
                                &mut state.truncated,
                            );
                            if let Some(parent) = stack.last_mut() {
                                if let Some(index) = node_index {
                                    parent.child_nodes.push(index);
                                } else {
                                    parent.children_truncated = true;
                                }
                            }
                            stack.push(Frame {
                                build_markers,
                                latest_modified: None,
                                node_index,
                                path,
                                depth: stack.len(),
                                entries: entries.into_iter(),
                                top_entry,
                                bytes: 0,
                                measurement: if had_read_error {
                                    Measurement::unknown()
                                } else {
                                    Measurement::default()
                                },
                                files: 0,
                                direct_files: 0,
                                child_nodes: Vec::new(),
                                children_truncated: had_read_error,
                            });
                        }
                        Err(_) => {
                            state.inaccessible(path.clone(), true);
                            if let Some(parent) = stack.last_mut() {
                                parent.measurement.unknown =
                                    parent.measurement.unknown.saturating_add(1);
                            }
                            let node = RawNode {
                                latest_modified: None,
                                path,
                                bytes: 0,
                                measurement: Measurement::unknown(),
                                files: 0,
                                direct_files: 0,
                                children: Vec::new(),
                                children_truncated: false,
                                unreadable: true,
                            };
                            let child_index =
                                push_raw_node(&mut raw_nodes, node, node_cap, &mut state.truncated);
                            if let Some(parent) = stack.last_mut() {
                                if let Some(index) = child_index {
                                    parent.child_nodes.push(index);
                                } else {
                                    parent.children_truncated = true;
                                }
                            }
                            if let Some(entry) = top_entry {
                                top_level.push_measured(entry, 0, Measurement::unknown());
                            }
                        }
                    }
                } else {
                    // Stat relative to the open directory (`fstatat`, no
                    // follow) rather than re-resolving the full path; like
                    // `symlink_metadata`, a link reports itself.
                    let Ok(metadata) = dir_entry.metadata() else {
                        state.progress.entries = state.progress.entries.saturating_add(1);
                        state.inaccessible(path, false);
                        if let Some(parent) = stack.last_mut() {
                            parent.measurement.unknown =
                                parent.measurement.unknown.saturating_add(1);
                        }
                        continue;
                    };
                    if !state.progress.file_types.admits_size(metadata.len()) {
                        state.progress.skipped_file_size =
                            state.progress.skipped_file_size.saturating_add(1);
                        if !state.send_progress(&sender, &notify) {
                            return;
                        }
                        continue;
                    }
                    let timestamp = metadata.modified().ok();
                    if !modified.is_empty() || !file_age.is_empty() {
                        let in_range = timestamp.is_some_and(|time| {
                            modified.matches(Some(time)) && file_age.matches(age_reference, time)
                        });
                        if !in_range {
                            if timestamp.is_some() {
                                state.progress.skipped_modified =
                                    state.progress.skipped_modified.saturating_add(1);
                            } else {
                                state.progress.unknown_modified =
                                    state.progress.unknown_modified.saturating_add(1);
                                state.progress.measurement.unknown =
                                    state.progress.measurement.unknown.saturating_add(1);
                                if let Some(parent) = stack.last_mut() {
                                    parent.measurement.unknown =
                                        parent.measurement.unknown.saturating_add(1);
                                }
                            }
                            if !state.send_progress(&sender, &notify) {
                                return;
                            }
                            continue;
                        }
                    }
                    state.progress.entries = state.progress.entries.saturating_add(1);
                    // Count byte measurements once per identity unless aliases are requested.
                    let additional_link =
                        metric != Metric::FileCount && !first_link(&mut seen_links, &metadata);
                    let include_measurement =
                        !additional_link || state.progress.count_hard_link_aliases;
                    let measured = metric.observe(&metadata);
                    if additional_link {
                        state.progress.hard_link_aliases =
                            state.progress.hard_link_aliases.saturating_add(1);
                        let (bytes, measurement) = measured
                            .map_or((0, Measurement::unknown()), |bytes| {
                                (bytes, Measurement::default())
                            });
                        state.progress.hard_link_alias_measurement.add(
                            &mut state.progress.hard_link_alias_bytes,
                            bytes,
                            measurement,
                        );
                    }
                    let observation = if include_measurement {
                        measured
                    } else {
                        Some(0)
                    };
                    if metric != Metric::FileCount
                        && include_measurement
                        && metadata.is_file()
                        && let Some(bytes) = observation
                    {
                        state.largest_files.observe(&path, bytes, timestamp);
                        state.smallest_files.observe(&path, bytes, timestamp);
                    }
                    let (bytes, measurement) = observation
                        .map_or((0, Measurement::unknown()), |bytes| {
                            (bytes, Measurement::default())
                        });
                    state.progress.files = state.progress.files.saturating_add(1);
                    state
                        .extensions
                        .observe(&path, bytes, measurement, timestamp);
                    state.progress.latest_modified = state.progress.latest_modified.max(timestamp);
                    state
                        .progress
                        .measurement
                        .add(&mut state.progress.bytes, bytes, measurement);
                    if let Some(parent) = stack.last_mut() {
                        parent
                            .measurement
                            .add(&mut parent.bytes, bytes, measurement);
                        parent.files = parent.files.saturating_add(1);
                        parent.direct_files = parent.direct_files.saturating_add(1);
                        parent.latest_modified = parent.latest_modified.max(timestamp);
                        if parent.depth == 0
                            && let Some(entry) = FileEntry::from_meta(path, &metadata)
                        {
                            top_level.push_entry(entry, bytes, measurement, file_type.is_symlink());
                        }
                    }
                }
                if !state.send_progress(&sender, &notify) {
                    return;
                }
            }
            None => {
                let frame = stack.pop().expect("non-empty scan stack");
                let is_root = frame.depth == 0;
                let node = RawNode {
                    latest_modified: frame.latest_modified,
                    path: frame.path,
                    bytes: frame.bytes,
                    measurement: frame.measurement,
                    files: frame.files,
                    direct_files: frame.direct_files,
                    children: frame.child_nodes,
                    children_truncated: frame.children_truncated,
                    unreadable: false,
                };
                let bytes = node.bytes;
                let measurement = node.measurement;
                let files = node.files;
                if let Some(index) = frame.node_index {
                    raw_nodes[index] = node;
                }
                if !is_root {
                    if let Some(mut entry) = frame.top_entry {
                        entry.modified = frame.latest_modified;
                        top_level.push_measured(entry, bytes, measurement);
                    }
                    if let Some(parent) = stack.last_mut() {
                        parent
                            .measurement
                            .add(&mut parent.bytes, bytes, measurement);
                        parent.files = parent.files.saturating_add(files);
                        parent.latest_modified = parent.latest_modified.max(frame.latest_modified);
                    }
                }
            }
        }
    }

    if was_cancelled {
        publish_open_frames(&stack, &mut raw_nodes);
        fold_open_frames(&mut stack, &mut top_level);
    }
    if was_cancelled && let Some(root_frame) = stack.first() {
        let partial_root = RawNode {
            latest_modified: root_frame.latest_modified,
            path: root.clone(),
            bytes: root_frame.bytes,
            measurement: root_frame.measurement,
            files: root_frame.files,
            direct_files: root_frame.direct_files,
            children: root_frame.child_nodes.clone(),
            children_truncated: true,
            unreadable: false,
        };
        if let Some(index) = root_frame.node_index {
            raw_nodes[index] = partial_root;
        }
    }

    finish(
        root,
        raw_nodes,
        root_node,
        top_level,
        state,
        was_cancelled,
        &sender,
        &notify,
    );
}

/// Rolls the totals of directories still being walked at cancellation into
/// their parents (deepest first) so the partial root reflects everything
/// counted so far. Their subtrees are incomplete, so no nodes are emitted.
fn fold_open_frames(stack: &mut Vec<Frame>, top_level: &mut TopLevelSet) {
    while stack.len() > 1 {
        let frame = stack.pop().expect("stack has a non-root frame");
        if let Some(mut entry) = frame.top_entry {
            entry.modified = frame.latest_modified;
            top_level.push_measured(entry, frame.bytes, frame.measurement);
        }
        let parent = stack.last_mut().expect("root frame remains");
        parent
            .measurement
            .add(&mut parent.bytes, frame.bytes, frame.measurement);
        parent.files = parent.files.saturating_add(frame.files);
        parent.latest_modified = parent.latest_modified.max(frame.latest_modified);
        parent.children_truncated = true;
    }
}

fn publish_open_frames(stack: &[Frame], nodes: &mut [RawNode]) {
    let mut latest_modified = None;
    for frame in stack.iter().rev() {
        latest_modified = frame.latest_modified.max(latest_modified);
        if let Some(index) = frame.node_index {
            nodes[index] = RawNode {
                latest_modified,
                path: frame.path.clone(),
                bytes: frame.bytes,
                measurement: frame.measurement,
                files: frame.files,
                direct_files: frame.direct_files,
                children: frame.child_nodes.clone(),
                children_truncated: true,
                unreadable: false,
            };
        }
    }
}

fn device_of(path: &Path) -> Option<u64> {
    fs::metadata(path)
        .ok()
        .and_then(|metadata| crate::fs_util::device_of(&metadata))
}

fn skip_mount(
    cross_filesystems: bool,
    root_device: Option<u64>,
    metadata: Option<&fs::Metadata>,
) -> bool {
    !cross_filesystems && crosses_device(root_device, metadata)
}

/// Whether a directory lives on a different device than the scanned root.
#[cfg(unix)]
fn crosses_device(root_device: Option<u64>, metadata: Option<&fs::Metadata>) -> bool {
    use std::os::unix::fs::MetadataExt;
    root_device.is_some_and(|root| metadata.is_some_and(|metadata| metadata.dev() != root))
}

#[cfg(not(unix))]
fn crosses_device(_root_device: Option<u64>, _metadata: Option<&fs::Metadata>) -> bool {
    false
}

/// False for a second or later path to an already counted hard-linked file.
#[cfg(unix)]
fn first_link(seen: &mut HashSet<(u64, u64)>, metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    metadata.nlink() <= 1 || seen.insert((metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn first_link(_seen: &mut HashSet<(u64, u64)>, _metadata: &fs::Metadata) -> bool {
    true
}

fn push_raw_node(
    nodes: &mut Vec<RawNode>,
    node: RawNode,
    cap: usize,
    truncated: &mut bool,
) -> Option<usize> {
    if nodes.len() >= cap {
        *truncated = true;
        return None;
    }
    let index = nodes.len();
    nodes.push(node);
    Some(index)
}

#[allow(clippy::too_many_arguments)]
fn finish(
    root: PathBuf,
    raw_nodes: Vec<RawNode>,
    root_node: Option<usize>,
    top_level: TopLevelSet,
    mut state: ScanState,
    cancelled: bool,
    sender: &mpsc::Sender<OverviewEvent>,
    notify: &Notify,
) {
    let elapsed = state.started.elapsed();
    state.progress.elapsed = elapsed;
    let nodes = root_node.map_or_else(Vec::new, |root| compress_tree(&raw_nodes, root));
    let (top_level, top_level_truncated, map_measurements, map_link_targets) =
        top_level.into_sorted();
    let largest_files = state.largest_files.finish();
    let snapshot = OverviewSnapshot {
        metric: state.metric,
        map_measurements,
        map_link_targets,
        root,
        top_level,
        top_level_truncated,
        largest_files: largest_files.files,
        largest_files_truncated: largest_files.truncated,
        smallest_files: state.smallest_files.finish(),
        extensions: state.extensions.finish(),
        build_directories: state.build_directories,
        nodes,
        progress: state.progress,
        inaccessible_paths: state.inaccessible_paths,
        inaccessible_directories: state.inaccessible_directories,
        inaccessible_count: state.inaccessible_count,
        truncated: state.truncated,
        cancelled,
        elapsed,
    };
    let _ = sender.send(OverviewEvent::Complete(Box::new(snapshot)));
    notify();
}

fn compress_tree(nodes: &[RawNode], root: usize) -> Vec<OverviewNode> {
    let mut output = Vec::new();
    let mut pending = sorted_children(nodes, root)
        .into_iter()
        .rev()
        .map(|index| (index, 0usize))
        .collect::<Vec<_>>();

    while let Some((start, depth)) = pending.pop() {
        let mut index = start;
        let mut labels = vec![path_label(&nodes[index].path)];
        while !nodes[index].unreadable
            && nodes[index].direct_files == 0
            && nodes[index].children.len() == 1
            && nodes[index].measurement == nodes[nodes[index].children[0]].measurement
            && !nodes[index].children_truncated
        {
            index = nodes[index].children[0];
            labels.push(path_label(&nodes[index].path));
        }

        let node = &nodes[index];
        output.push(OverviewNode {
            latest_modified: node.latest_modified,
            path: node.path.clone(),
            label: labels.join("/"),
            depth,
            bytes: node.bytes,
            measurement: node.measurement,
            files: node.files,
            unreadable: node.unreadable,
        });
        for child in sorted_children(nodes, index).into_iter().rev() {
            pending.push((child, depth.saturating_add(1)));
        }
    }
    output
}

fn sorted_children(nodes: &[RawNode], index: usize) -> Vec<usize> {
    let mut children = nodes[index].children.clone();
    children.sort_by(|a, b| {
        nodes[*b]
            .bytes
            .cmp(&nodes[*a].bytes)
            .then_with(|| nodes[*a].path.cmp(&nodes[*b].path))
    });
    children
}

fn path_label(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use std::time::Duration;

    fn completed(run: &OverviewRun) -> OverviewSnapshot {
        loop {
            match run.receiver.recv_timeout(Duration::from_secs(5)) {
                Ok(OverviewEvent::Progress(_)) => {}
                Ok(OverviewEvent::Complete(snapshot)) => return *snapshot,
                Err(error) => panic!("overview scan did not complete: {error}"),
            }
        }
    }

    #[test]
    fn scan_associates_build_directories_with_sibling_project_markers() {
        let temp = TempDir::new();
        for file in [
            "rust/Cargo.toml",
            "rust/target/debug/program",
            "plain/target/data",
            "web/package.json",
            "web/dist/bundle.js",
            "web/target/data",
            "cpp/CMakeLists.txt",
            "cpp/build/program",
        ] {
            temp.file(file, "x");
        }
        let snapshot = completed(&spawn_scoped(
            temp.path().to_path_buf(),
            Metric::Logical,
            ScanScope {
                file_types: FileTypes::parse("", "toml,json,txt").unwrap(),
                ..Default::default()
            },
            Arc::new(|| {}),
        ));
        assert_eq!(
            snapshot.build_directories,
            BTreeSet::from([
                temp.path().join("rust/target"),
                temp.path().join("web/dist"),
                temp.path().join("cpp/build"),
            ])
        );
    }

    #[test]
    fn scan_progress_publishes_a_ranked_preview_only_when_it_changes() {
        let root = Path::new("/fixture");
        let mut state = ScanState::new(root, Metric::Logical, false);
        let (sender, receiver) = mpsc::channel();
        let notify: Notify = Arc::new(|| {});
        let next = |state: &mut ScanState| {
            state.last_progress = Instant::now() - PROGRESS_INTERVAL;
            assert!(state.send_progress(&sender, &notify));
            let OverviewEvent::Progress(update) = receiver.try_recv().unwrap() else {
                panic!("expected progress");
            };
            let OverviewProgress {
                progress,
                largest,
                smallest,
                ..
            } = *update;
            assert!(progress.elapsed >= PROGRESS_INTERVAL);
            (largest, smallest)
        };
        state.started = Instant::now() - PROGRESS_INTERVAL;
        for index in 0..LARGEST_FILE_CAP {
            state
                .largest_files
                .observe(&root.join(index.to_string()), index as u64 + 1, None);
        }
        let (largest, smallest) = next(&mut state);
        assert!(smallest.is_none());
        let preview = largest.unwrap();
        assert_eq!(preview.files.len(), LARGEST_FILE_CAP);
        assert_eq!(preview.files[0].bytes(), LARGEST_FILE_CAP as u64);
        assert!(!preview.truncated);
        let (largest, smallest) = next(&mut state);
        assert!(largest.is_none() && smallest.is_none());

        state
            .largest_files
            .observe(&root.join("too-small"), 0, None);
        state
            .smallest_files
            .observe(&root.join("empty"), 0, Some(SystemTime::UNIX_EPOCH));
        let (largest, smallest) = next(&mut state);
        assert!(largest.unwrap().truncated);
        let smallest = smallest.unwrap();
        assert_eq!(smallest.files[0].bytes(), 0);
        assert_eq!(smallest.files[0].modified, Some(SystemTime::UNIX_EPOCH));

        state
            .smallest_files
            .observe(&root.join("one-byte"), 1, None);
        let (largest, smallest) = next(&mut state);
        assert!(largest.is_none());
        assert_eq!(smallest.unwrap().files.len(), 2);
        let (largest, smallest) = next(&mut state);
        assert!(largest.is_none() && smallest.is_none());
    }

    #[test]
    fn largest_files_span_nested_folders_and_keep_stable_ties_at_the_limit() {
        let temp = TempDir::new();
        let root = temp.path();
        let nested = root.join("nested");
        fs::create_dir(&nested).unwrap();
        for index in (0..LARGEST_FILE_CAP + 2).rev() {
            fs::write(nested.join(format!("file-{index:03}.bin")), "x").unwrap();
        }
        let largest = temp.file("largest.bin", "largest");
        let empty = temp.file("empty.bin", "");
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1234);
        fs::File::options()
            .write(true)
            .open(&empty)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        temp.file("excluded.txt", "not in the scan");
        let snapshot = completed(&spawn_scoped(
            root.to_path_buf(),
            Metric::Logical,
            ScanScope {
                file_types: FileTypes::parse("bin", "").unwrap(),
                ..Default::default()
            },
            Arc::new(|| {}),
        ));
        assert!(snapshot.largest_files_truncated);
        assert_eq!(snapshot.largest_files.len(), LARGEST_FILE_CAP);
        assert_eq!(snapshot.largest_files[0].path, largest);
        assert_eq!(snapshot.largest_files[0].bytes(), 7);
        assert_eq!(snapshot.largest_files[1].path, nested.join("file-000.bin"));
        assert_eq!(
            snapshot.largest_files.last().unwrap().path,
            nested.join("file-098.bin")
        );
        assert_eq!(snapshot.progress.files, LARGEST_FILE_CAP + 4);
        assert!(snapshot.smallest_files.truncated);
        assert_eq!(snapshot.smallest_files.files.len(), LARGEST_FILE_CAP);
        assert_eq!(snapshot.smallest_files.files[0].path, empty);
        assert_eq!(snapshot.smallest_files.files[0].bytes(), 0);
        assert_eq!(snapshot.smallest_files.files[0].modified, Some(modified));
        assert_eq!(
            snapshot.smallest_files.files[1].path,
            nested.join("file-000.bin")
        );
        assert_eq!(
            snapshot.smallest_files.files.last().unwrap().path,
            nested.join("file-098.bin")
        );
    }

    #[test]
    fn relative_age_keeps_inclusive_bounds_and_uses_one_reference_per_scan() {
        let age = FileAge::parse("1h", "1d").unwrap();
        let reference = SystemTime::UNIX_EPOCH + Duration::from_secs(172_800);
        assert!(age.matches(reference, reference - Duration::from_secs(3600)));
        assert!(age.matches(reference, reference - Duration::from_secs(86_400)));
        assert!(!age.matches(reference, reference - Duration::from_secs(3599)));
        assert!(!age.matches(reference, reference - Duration::from_secs(86_401)));
        assert!(FileAge::parse("2d", "1d").is_err());

        let temp = TempDir::new();
        let recent = temp.file("recent", "skip");
        let old = temp.file("old", "keep");
        let now = SystemTime::now();
        for (path, time) in [(recent, now), (old, now - Duration::from_secs(7200))] {
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(time))
                .unwrap();
        }
        let snapshot = completed(&spawn_scoped(
            temp.path().to_path_buf(),
            Metric::Logical,
            ScanScope {
                file_age: age,
                ..Default::default()
            },
            Arc::new(|| {}),
        ));
        assert_eq!(snapshot.progress.bytes, 4);
        assert_eq!(snapshot.progress.files, 1);
        assert_eq!(snapshot.progress.skipped_modified, 1);
        assert_eq!(snapshot.progress.file_age, age);
        assert!(snapshot.progress.age_reference.unwrap() >= now);
    }

    #[test]
    fn modified_scope_uses_utc_bounds_and_combines_with_extension_filters() {
        let temp = TempDir::new();
        let root = temp.path();
        fs::create_dir(root.join("folder")).unwrap();
        let start = std::time::UNIX_EPOCH + Duration::from_secs(86_400);
        let end = start + Duration::from_secs(86_400);
        for (path, time, contents) in [
            ("old.mp4", start - Duration::from_secs(1), "old"),
            ("folder/start.MP4", start, "abc"),
            ("last.mp4", end - Duration::from_secs(1), "de"),
            ("end.mp4", end, "end"),
            ("inside.zip", start, "skip"),
        ] {
            let path = root.join(path);
            fs::write(&path, contents).unwrap();
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(time))
                .unwrap();
        }
        let snapshot = completed(&spawn_scoped(
            root.to_path_buf(),
            Metric::Logical,
            ScanScope {
                modified: ModifiedFilter::compile("1970-01-02").unwrap(),
                file_types: FileTypes::parse("mp4", "").unwrap(),
                ..Default::default()
            },
            Arc::new(|| {}),
        ));
        assert_eq!(snapshot.progress.bytes, 5);
        assert_eq!(snapshot.progress.files, 2);
        assert_eq!(snapshot.progress.skipped_modified, 2);
        assert_eq!(
            snapshot.progress.latest_modified,
            Some(end - Duration::from_secs(1))
        );
        assert_eq!(snapshot.nodes[0].latest_modified, Some(start));
        let (folder, _) = snapshot
            .top_level
            .iter()
            .find(|(entry, _)| entry.is_dir)
            .unwrap();
        assert_eq!(folder.modified, Some(start));
        assert_eq!(snapshot.progress.skipped_file_types, 1);
        assert_eq!(snapshot.progress.unknown_modified, 0);
        assert!(snapshot.measurement_complete());
        assert_eq!(snapshot.nodes[0].path, root.join("folder"));
    }

    #[test]
    fn extension_totals_share_scan_filters_and_measurement_policy() {
        let temp = TempDir::new();
        fs::write(temp.path().join("one.TXT"), b"123").unwrap();
        fs::write(temp.path().join("two.txt"), b"12345").unwrap();
        fs::write(temp.path().join("archive.tar.gz"), b"12").unwrap();
        fs::write(temp.path().join("README"), b"1234").unwrap();
        let run = |metric, scope| {
            completed(&spawn_scoped(
                temp.path().to_path_buf(),
                metric,
                scope,
                Arc::new(|| {}),
            ))
        };
        let snapshot = run(Metric::Logical, ScanScope::default());
        let groups = snapshot
            .extensions
            .groups
            .iter()
            .map(|(key, total)| (key.as_str(), total.files, total.value))
            .collect::<Vec<_>>();
        assert_eq!(groups, [("txt", 2, 8), ("", 1, 4), ("gz", 1, 2)]);
        assert_eq!(
            groups.iter().map(|(_, _, value)| value).sum::<u64>(),
            snapshot.progress.bytes
        );

        let snapshot = run(
            Metric::FileCount,
            ScanScope {
                file_types: FileTypes::parse("txt", "").unwrap(),
                ..Default::default()
            },
        );
        assert_eq!(snapshot.extensions.groups.len(), 1);
        let (key, total) = &snapshot.extensions.groups[0];
        assert_eq!((key.as_str(), total.files, total.value), ("txt", 2, 2));
    }

    #[test]
    fn extension_previews_throttle_changes_and_finish_with_the_latest_totals() {
        let mut scan = ExtensionScan::default();
        let now = Instant::now();
        assert!(scan.take_preview(now).is_none());
        scan.observe(
            Path::new("first.txt"),
            4,
            Measurement::default(),
            Some(SystemTime::UNIX_EPOCH),
        );
        let first = scan.take_preview(now).unwrap();
        assert_eq!(first.groups[0].1.value, 4);

        scan.observe(Path::new("second.TXT"), 7, Measurement::default(), None);
        assert!(scan.take_preview(now + PROGRESS_INTERVAL).is_none());
        let second = scan.take_preview(now + EXTENSION_PREVIEW_INTERVAL).unwrap();
        assert_eq!(second.groups[0].1.value, 11);
        assert_eq!(second.groups[0].1.files, 2);
        assert_eq!(
            second.groups[0].1.latest_modified,
            Some(SystemTime::UNIX_EPOCH)
        );
        assert!(
            scan.take_preview(now + 2 * EXTENSION_PREVIEW_INTERVAL)
                .is_none()
        );

        scan.observe(Path::new("third.txt"), 2, Measurement::default(), None);
        assert_eq!(scan.finish().groups[0].1.value, 13);
    }

    #[test]
    fn extension_limit_retains_totals_of_evicted_and_unlisted_groups() {
        let mut scan = ExtensionScan::default();
        for index in (0..=EXTENSION_CAP).rev() {
            scan.observe(
                &PathBuf::from(format!("file.{index:04}")),
                2,
                Measurement::default(),
                (index == EXTENSION_CAP).then_some(SystemTime::UNIX_EPOCH),
            );
        }
        scan.observe(
            &PathBuf::from(format!("another.{EXTENSION_CAP:04}")),
            0,
            Measurement::unknown(),
            None,
        );
        let usage = scan.finish();
        assert_eq!(usage.groups.len(), EXTENSION_CAP);
        assert_eq!(usage.groups[0].0, "0000");
        assert_eq!(usage.other.files, 2);
        assert_eq!(usage.other.latest_modified, Some(SystemTime::UNIX_EPOCH));
        assert_eq!(usage.other.value, 2);
        assert_eq!(usage.other.measurement.unknown, 1);
    }

    #[test]
    fn logical_file_size_bounds_apply_before_counting_and_preserve_boundaries() {
        let temp = TempDir::new();
        for (name, bytes) in [
            ("empty.txt", 0),
            ("lower.txt", 2),
            ("upper.txt", 4),
            ("large.txt", 5),
            ("other.zip", 3),
        ] {
            fs::write(temp.path().join(name), vec![0; bytes]).unwrap();
        }
        let types = FileTypes::parse("txt", "")
            .unwrap()
            .with_logical_size("2 B", "4 B")
            .unwrap();
        assert!(types.clone().with_logical_size("4 B", "2 B").is_err());
        for (metric, total) in [(Metric::Logical, 6), (Metric::FileCount, 2)] {
            let snapshot = completed(&spawn_scoped(
                temp.path().to_path_buf(),
                metric,
                ScanScope {
                    file_types: types.clone(),
                    ..Default::default()
                },
                Arc::new(|| {}),
            ));
            assert_eq!(snapshot.progress.files, 2);
            assert_eq!(snapshot.progress.bytes, total);
            assert_eq!(snapshot.progress.skipped_file_size, 2);
            assert_eq!(snapshot.progress.skipped_file_types, 1);
            assert_eq!(snapshot.extensions.groups[0].1.value, total);
        }
    }

    #[test]
    fn explicit_file_exclusion_keeps_same_names_in_other_folders() {
        let temp = TempDir::new();
        let excluded = temp.file("a/large.bin", "123456");
        let retained = temp.file("b/large.bin", "12");
        let snapshot = completed(&spawn_scoped(
            temp.path().to_path_buf(),
            Metric::Logical,
            ScanScope {
                excluded_files: Arc::new(BTreeSet::from([excluded])),
                ..Default::default()
            },
            Arc::new(|| {}),
        ));
        assert_eq!(snapshot.progress.skipped_excluded_files, 1);
        assert_eq!(snapshot.progress.files, 1);
        assert_eq!(snapshot.progress.bytes, 2);
        assert_eq!(snapshot.largest_files[0].path, retained);
        assert_eq!(snapshot.extensions.groups[0].1.value, 2);
    }

    #[test]
    fn filename_regex_filters_files_without_pruning_directories() {
        let temp = TempDir::new();
        fs::create_dir(temp.path().join("sub")).unwrap();
        for name in [
            "sub/Keep.TXT",
            "sub/Keep-draft.txt",
            "sub/omit.txt",
            "sub/Keep.zip",
        ] {
            fs::write(temp.path().join(name), b"x").unwrap();
        }
        let types = FileTypes::parse("txt", "")
            .unwrap()
            .with_name_patterns("(?i)^keep", "-draft")
            .unwrap();
        assert!(types.clone().with_name_patterns("(", "").is_err());
        assert_eq!(
            types.only_extension("txt").name_patterns(),
            types.name_patterns()
        );
        let scan = completed(&spawn_scoped(
            temp.path().to_path_buf(),
            Metric::FileCount,
            ScanScope {
                file_types: types.clone(),
                ..Default::default()
            },
            Arc::new(|| {}),
        ));
        assert_eq!(scan.progress.files, 1);
        assert_eq!(scan.progress.skipped_file_types, 3);
        assert_eq!(scan.nodes[0].files, 1);
        assert_eq!(scan.progress.file_types, types);
    }

    #[test]
    fn file_type_scope_filters_totals_and_does_not_prune_directories() {
        let temp = TempDir::new();
        let root = temp.path();
        fs::create_dir(root.join("library.zip")).unwrap();
        for (path, data) in [
            ("clip.MP4", "abc"),
            ("library.zip/movie.mp4", "de"),
            ("archive.ZIP", "skip"),
            ("README", "skip"),
        ] {
            fs::write(root.join(path), data).unwrap();
        }
        assert!(FileTypes::parse("movie.mp4", "").is_err());
        let file_types = FileTypes::parse(".MP4, zip, mp4", "ZIP").unwrap();
        for (metric, expected) in [(Metric::Logical, 5), (Metric::FileCount, 2)] {
            let snapshot = completed(&spawn_scoped(
                root.to_path_buf(),
                metric,
                ScanScope {
                    file_types: file_types.clone(),
                    ..Default::default()
                },
                Arc::new(|| {}),
            ));
            assert_eq!(snapshot.progress.bytes, expected);
            assert_eq!(snapshot.progress.files, 2);
            assert_eq!(snapshot.progress.skipped_file_types, 2);
            assert_eq!(snapshot.progress.file_types, file_types);
            assert_eq!(snapshot.nodes[0].path, root.join("library.zip"));
            assert!(
                snapshot
                    .top_level
                    .iter()
                    .all(|(entry, _)| entry.path != root.join("archive.ZIP"))
            );
            assert!(snapshot.measurement_complete());
        }
    }

    #[test]
    fn gitignore_folder_patterns_respect_root_anchors_negation_and_pruning() {
        let temp = TempDir::new();
        let root = temp.path();
        for folder in [
            "build",
            "nested/build",
            "cache/drop",
            "cache/keep",
            "blocked/keep",
        ] {
            fs::create_dir_all(root.join(folder)).unwrap();
            fs::write(root.join(folder).join("payload"), "x").unwrap();
        }
        fs::write(root.join("cache-file"), "x").unwrap();
        let rules = DirectoryPatterns::compile_gitignore(
            root,
            "# comment\n/build/\ncache/*\n!cache/keep/\nblocked/\n!blocked/keep/\ncache-file",
        )
        .unwrap();
        let snapshot = completed(&spawn_scoped(
            root.to_path_buf(),
            Metric::Logical,
            ScanScope {
                patterns: rules,
                ..Default::default()
            },
            Arc::new(|| {}),
        ));
        assert!(snapshot.progress.gitignore_patterns);
        assert_eq!(snapshot.progress.skipped_pattern_directories, 3);
        assert_eq!(snapshot.progress.bytes, 3);
        assert_eq!(snapshot.progress.files, 3);
    }

    #[test]
    fn folder_patterns_match_names_and_root_relative_paths_without_excluding_files() {
        let temp = TempDir::new();
        let root = temp.path();
        for folder in [
            "a/node_modules/pkg",
            "b/node_modules",
            "a/build",
            "b/build",
            "a/nested/build",
        ] {
            fs::create_dir_all(root.join(folder)).unwrap();
            fs::write(root.join(folder).join("payload"), "x").unwrap();
        }
        fs::write(root.join("node_modules"), "xx").unwrap();
        assert!(DirectoryPatterns::compile("a/[broken").is_err());
        let patterns = DirectoryPatterns::compile("node_modules\na/*build").unwrap();
        let snapshot = completed(&spawn_scoped(
            root.to_path_buf(),
            Metric::Logical,
            ScanScope {
                patterns,
                ..Default::default()
            },
            Arc::new(|| {}),
        ));
        assert_eq!(snapshot.progress.skipped_pattern_directories, 3);
        assert_eq!(snapshot.progress.bytes, 4);
        assert_eq!(snapshot.progress.files, 3);
        assert!(snapshot.measurement_complete());
        assert_eq!(
            &*snapshot.progress.exclusion_patterns,
            ["node_modules", "a/*build"]
        );
    }

    #[test]
    fn explicit_exclusions_prune_only_the_selected_paths() {
        let temp = TempDir::new();
        let root = temp.path();
        for (folder, data) in [
            ("build/cache", "skip"),
            ("other/build", "keep"),
            ("builder", "ok"),
        ] {
            fs::create_dir_all(root.join(folder)).unwrap();
            fs::write(root.join(folder).join("file"), data).unwrap();
        }
        let excluded = Arc::new([root.join("build"), root.join("build/cache")].into());
        let snapshot = completed(&spawn_scoped(
            root.to_path_buf(),
            Metric::Logical,
            ScanScope {
                excluded_directories: Arc::clone(&excluded),
                ..Default::default()
            },
            Arc::new(|| {}),
        ));
        assert_eq!(snapshot.progress.excluded_directories, excluded);
        assert_eq!(snapshot.progress.skipped_excluded_directories, 1);
        assert_eq!(snapshot.progress.bytes, 6);
        assert_eq!(snapshot.progress.files, 2);
        assert!(snapshot.measurement_complete());
        assert!(
            snapshot
                .nodes
                .iter()
                .all(|node| !node.path.starts_with(root.join("build")))
        );
        assert!(
            snapshot
                .top_level
                .iter()
                .all(|(entry, _)| entry.path != root.join("build"))
        );
    }

    #[test]
    fn hidden_directory_scope_prunes_subtrees_and_keeps_hidden_files_and_the_root() {
        let temp = TempDir::new();
        let root = temp.path().join(".root");
        for folder in [".cache/deep", "visible/.nested", "visible/child"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        for (path, data) in [
            (".cache/deep/file", "excluded"),
            ("visible/.nested/file", "excluded too"),
            (".file", "abc"),
            ("visible/child/file", "de"),
        ] {
            fs::write(root.join(path), data).unwrap();
        }

        for (metric, expected) in [(Metric::Logical, 5), (Metric::FileCount, 2)] {
            let snapshot = completed(&spawn_scoped(
                root.clone(),
                metric,
                ScanScope {
                    skip_hidden_directories: true,
                    ..Default::default()
                },
                Arc::new(|| {}),
            ));
            assert_eq!(snapshot.root, root);
            assert!(snapshot.progress.skip_hidden_directories);
            assert_eq!(snapshot.progress.skipped_hidden_directories, 2);
            assert_eq!(snapshot.progress.bytes, expected);
            assert_eq!(snapshot.progress.entries, 4);
            assert_eq!(snapshot.progress.directories, 3);
            assert_eq!(snapshot.progress.files, 2);
            assert!(snapshot.measurement_complete());
            assert!(
                snapshot
                    .nodes
                    .iter()
                    .all(|node| !node.path.starts_with(root.join(".cache")))
            );
            assert!(
                snapshot
                    .top_level
                    .iter()
                    .any(|(entry, _)| entry.path == root.join(".file"))
            );
            assert!(
                !snapshot
                    .top_level
                    .iter()
                    .any(|(entry, _)| entry.path == root.join(".cache"))
            );
        }
        let full = completed(&spawn(root, Arc::new(|| {})));
        assert_eq!(full.progress.bytes, 25);
        assert_eq!(full.progress.skipped_hidden_directories, 0);
    }

    #[test]
    fn hidden_file_scope_can_keep_or_skip_hidden_folders_independently() {
        let temp = TempDir::new();
        temp.file(".hidden/visible.txt", "123");
        temp.file(".hidden/.hidden.txt", "1234");
        temp.file(".root.txt", "12345");
        temp.file("visible.txt", "12");
        for (skip_hidden_directories, bytes, skipped_files) in [(false, 5, 2), (true, 2, 1)] {
            let snapshot = completed(&spawn_scoped(
                temp.path().to_path_buf(),
                Metric::Logical,
                ScanScope {
                    skip_hidden_directories,
                    skip_hidden_files: true,
                    ..Default::default()
                },
                Arc::new(|| {}),
            ));
            assert_eq!(snapshot.progress.bytes, bytes);
            assert_eq!(snapshot.progress.skipped_hidden_files, skipped_files);
            assert_eq!(
                snapshot.progress.skipped_hidden_directories,
                usize::from(skip_hidden_directories)
            );
            assert!(snapshot.progress.skip_hidden_files);
        }
    }

    #[test]
    #[cfg(unix)]
    fn scan_reports_root_filesystem_capacity_separately_from_folder_size() {
        let temp = TempDir::new();
        temp.file("tiny.txt", "abc");
        let snapshot = completed(&spawn(temp.path().to_path_buf(), Arc::new(|| {})));
        let volume = snapshot.progress.root_volume_space.unwrap();
        assert_eq!(snapshot.progress.bytes, 3);
        assert!(volume.total_bytes > 3);
        assert!(volume.available_bytes <= volume.total_bytes);
    }

    #[test]
    fn unreadable_root_finishes_with_it_listed_as_inaccessible() {
        let temp = TempDir::new();
        let missing = temp.path().join("gone");

        let run = spawn(missing.clone(), Arc::new(|| {}));
        let snapshot = completed(&run);

        assert_eq!(snapshot.inaccessible_count, 1);
        assert_eq!(snapshot.inaccessible_paths, [missing]);
        assert!(snapshot.nodes.is_empty());
        assert!(!snapshot.cancelled);
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_subfolder_is_counted_and_ends_its_compressed_chain() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: `geteuid` has no preconditions and does not retain pointers.
        if unsafe { libc::geteuid() } == 0 {
            // Root reads the folder despite its mode.
            return;
        }
        let temp = TempDir::new();
        temp.file("a/locked/hidden.bin", "secret");
        temp.file("b/seen.bin", "12");
        let locked = temp.path().join("a/locked");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();

        let run = spawn(temp.path().to_path_buf(), Arc::new(|| {}));
        let snapshot = completed(&run);
        let excluded = completed(&spawn_scoped(
            temp.path().to_path_buf(),
            Metric::Logical,
            ScanScope {
                excluded_directories: Arc::new(BTreeSet::from([locked.clone()])),
                ..Default::default()
            },
            Arc::new(|| {}),
        ));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(snapshot.inaccessible_count, 1);
        assert!(snapshot.inaccessible_directories.contains(&locked));
        assert_eq!(snapshot.inaccessible_paths, [locked]);
        assert_eq!(excluded.inaccessible_count, 0);
        assert_eq!(excluded.progress.skipped_excluded_directories, 1);
        assert_eq!(excluded.progress.bytes, snapshot.progress.bytes);
        assert_eq!(snapshot.progress.bytes, 2);
        // `a` compresses into its only child, and the chain stops at the
        // unreadable folder, which is flagged with no bytes counted.
        let unreadable: Vec<_> = snapshot
            .nodes
            .iter()
            .filter(|node| node.unreadable)
            .map(|node| (node.label.as_str(), node.bytes, node.files))
            .collect();
        assert_eq!(unreadable, [("a/locked", 0, 0)]);
        assert!(
            snapshot
                .nodes
                .iter()
                .any(|node| node.label == "b" && !node.unreadable)
        );
    }

    #[test]
    fn single_child_directories_are_compressed_without_losing_totals() {
        let temp = TempDir::new();
        temp.file("a/b/c/data.bin", "12345");

        let run = spawn(temp.path().to_path_buf(), Arc::new(|| {}));
        let snapshot = completed(&run);

        assert_eq!(snapshot.progress.bytes, 5);
        assert_eq!(snapshot.top_level[0].0.name, "a");
        assert_eq!(snapshot.top_level[0].1, 5);
        assert_eq!(snapshot.nodes.len(), 1);
        assert_eq!(snapshot.nodes[0].label, "a/b/c");
        assert_eq!(snapshot.nodes[0].files, 1);
        assert_eq!(snapshot.nodes[0].bytes, 5);
    }

    #[test]
    fn deep_tree_does_not_retain_one_directory_handle_per_level() {
        let temp = TempDir::new();
        let mut deepest = temp.path().to_path_buf();
        for _ in 0..300 {
            deepest.push("d");
            std::fs::create_dir(&deepest).unwrap();
        }
        std::fs::write(deepest.join("data.bin"), b"12345").unwrap();

        let run = spawn(temp.path().to_path_buf(), Arc::new(|| {}));
        let snapshot = completed(&run);

        assert_eq!(snapshot.inaccessible_count, 0);
        assert_eq!(snapshot.progress.files, 1);
        assert_eq!(snapshot.progress.bytes, 5);
    }

    #[test]
    fn branch_points_remain_visible_and_largest_children_sort_first() {
        let temp = TempDir::new();
        temp.file("project/small/a.txt", "a");
        temp.file("project/large/b.txt", "123456");

        let run = spawn(temp.path().to_path_buf(), Arc::new(|| {}));
        let snapshot = completed(&run);
        let labels: Vec<_> = snapshot
            .nodes
            .iter()
            .map(|node| (node.label.as_str(), node.depth))
            .collect();

        assert_eq!(labels[0], ("project", 0));
        assert_eq!(labels[1], ("large", 1));
        assert_eq!(labels[2], ("small", 1));
    }

    #[test]
    fn node_cap_reports_truncation_but_keeps_a_root_summary() {
        let temp = TempDir::new();
        for index in 0..12 {
            temp.file(&format!("d{index}/file.txt"), "x");
        }

        let run = spawn_with_cap(temp.path().to_path_buf(), 4, Arc::new(|| {}));
        let snapshot = completed(&run);

        assert!(snapshot.truncated);
        assert_eq!(snapshot.progress.files, 12);
        assert_eq!(snapshot.progress.bytes, 12);
        assert!(snapshot.nodes.len() <= 3);
    }

    #[test]
    fn node_cap_keeps_ancestors_reachable_instead_of_orphaning_leaves() {
        let temp = TempDir::new();
        temp.file("wide/a/file.txt", "a");
        temp.file("wide/b/file.txt", "b");
        temp.file("wide/c/file.txt", "c");

        let run = spawn_with_cap(temp.path().to_path_buf(), 3, Arc::new(|| {}));
        let snapshot = completed(&run);

        assert!(snapshot.truncated);
        assert!(snapshot.nodes.iter().any(|node| node.label == "wide"));
        assert!(snapshot.nodes.len() <= 2, "root occupies the third slot");
    }

    #[test]
    fn top_level_map_keeps_only_the_largest_bounded_set() {
        let temp = TempDir::new();
        for index in 0..(TOP_LEVEL_CAP + 8) {
            temp.file(&format!("{index:04}.txt"), &"x".repeat(index + 1));
        }

        let run = spawn(temp.path().to_path_buf(), Arc::new(|| {}));
        let snapshot = completed(&run);

        assert!(snapshot.top_level_truncated);
        assert_eq!(snapshot.top_level.len(), TOP_LEVEL_CAP);
        assert_eq!(snapshot.top_level[0].1, (TOP_LEVEL_CAP + 8) as u64);
        assert_eq!(snapshot.top_level.last().unwrap().1, 9);
    }

    #[test]
    fn cancellation_finishes_with_an_explicit_partial_snapshot() {
        let temp = TempDir::new();
        for index in 0..2_000 {
            temp.file(&format!("files/{index}.txt"), "x");
        }

        let run = spawn(temp.path().to_path_buf(), Arc::new(|| {}));
        run.cancel();
        let snapshot = completed(&run);

        assert!(snapshot.cancelled);
        assert!(snapshot.progress.entries < 2_001);
    }

    #[cfg(unix)]
    #[test]
    fn hard_links_count_their_bytes_once() {
        let temp = TempDir::new();
        temp.file("a/data.bin", "12345");
        std::fs::create_dir(temp.path().join("b")).unwrap();
        std::fs::hard_link(
            temp.path().join("a/data.bin"),
            temp.path().join("b/data.bin"),
        )
        .unwrap();

        let run = spawn(temp.path().to_path_buf(), Arc::new(|| {}));
        let snapshot = completed(&run);

        assert_eq!(snapshot.progress.files, 2);
        assert_eq!(snapshot.progress.bytes, 5);
        assert_eq!(snapshot.progress.hard_link_aliases, 1);
        assert_eq!(snapshot.progress.hard_link_alias_bytes, 5);
        let aliases = completed(&spawn_scoped(
            temp.path().to_path_buf(),
            Metric::Logical,
            ScanScope {
                count_hard_link_aliases: true,
                ..Default::default()
            },
            Arc::new(|| {}),
        ));
        assert!(aliases.progress.count_hard_link_aliases);
        assert_eq!(aliases.progress.files, 2);
        assert_eq!(aliases.progress.bytes, 10);
        assert_eq!(aliases.progress.hard_link_aliases, 1);
        assert_eq!(aliases.progress.hard_link_alias_bytes, 5);
        assert_eq!(aliases.largest_files.len(), 2);
        assert_eq!(aliases.extensions.groups[0].1.value, 10);
        let metadata = fs::metadata(temp.path().join("a/data.bin")).unwrap();
        let allocation = Metric::FileAllocation.observe(&metadata).unwrap();
        let aliases = completed(&spawn_scoped(
            temp.path().to_path_buf(),
            Metric::FileAllocation,
            ScanScope {
                count_hard_link_aliases: true,
                ..Default::default()
            },
            Arc::new(|| {}),
        ));
        assert_eq!(aliases.progress.bytes, 2 * allocation);
        assert_eq!(aliases.progress.hard_link_alias_bytes, allocation);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_files_count_the_link_not_its_target() {
        let temp = TempDir::new();
        let target = temp.file("outside/big.bin", &"x".repeat(4_096));
        std::fs::create_dir(temp.path().join("scan")).unwrap();
        temp.file("scan/small.txt", "abc");
        std::os::unix::fs::symlink(&target, temp.path().join("scan/link")).unwrap();
        let link_len = std::fs::symlink_metadata(temp.path().join("scan/link"))
            .unwrap()
            .len();

        let run = spawn(temp.path().join("scan"), Arc::new(|| {}));
        let snapshot = completed(&run);

        assert_eq!(snapshot.progress.files, 2);
        assert_eq!(snapshot.progress.bytes, 3 + link_len);
        let path = temp.path().join("scan/link");
        assert_eq!(snapshot.map_link_targets.get(&path), Some(&Some(target)));
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink("missing", &path).unwrap();
        assert!(
            snapshot.map_link_targets[&path]
                .as_ref()
                .unwrap()
                .is_absolute()
        );
        let fresh = completed(&spawn(temp.path().join("scan"), Arc::new(|| {})));
        assert_eq!(
            fresh.map_link_targets[&path],
            Some(PathBuf::from("missing"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn directories_on_other_devices_are_not_descended() {
        let temp = TempDir::new();
        let metadata = std::fs::metadata(temp.path()).unwrap();
        assert!(!crosses_device(device_of(temp.path()), Some(&metadata)));
        let different_device = device_of(temp.path()).map(|device| device.wrapping_add(1));
        assert!(skip_mount(
            ScanScope::default().cross_filesystems,
            different_device,
            Some(&metadata)
        ));
        assert!(!skip_mount(true, different_device, Some(&metadata)));
        assert!(!crosses_device(None, Some(&metadata)));
    }

    #[cfg(unix)]
    #[test]
    fn file_count_ranks_empty_entries_and_counts_each_hard_link_and_symlink() {
        let temp = TempDir::new();
        temp.dir("many");
        temp.file("large.bin", &"x".repeat(16384));
        for i in 0..5 {
            temp.file(&format!("many/empty-{i}"), "");
        }
        std::fs::hard_link(
            temp.path().join("many/empty-0"),
            temp.path().join("many/alias"),
        )
        .unwrap();
        std::os::unix::fs::symlink("../large.bin", temp.path().join("many/link")).unwrap();
        let count = completed(&spawn_metric(
            temp.path().to_owned(),
            Metric::FileCount,
            Arc::new(|| {}),
        ));
        let logical = completed(&spawn_metric(
            temp.path().to_owned(),
            Metric::Logical,
            Arc::new(|| {}),
        ));
        assert_eq!(count.progress.bytes, 8);
        assert_eq!(count.progress.files, 8);
        assert!(count.measurement_complete());
        assert_eq!(count.top_level[0].0.name, "many");
        assert_eq!(count.top_level[0].1, 7);
        assert_eq!(logical.top_level[0].0.name, "large.bin");
        assert_eq!(
            count
                .nodes
                .iter()
                .find(|n| n.path == temp.path().join("many"))
                .unwrap()
                .bytes,
            7
        );
        let json: serde_json::Value =
            serde_json::from_str(&crate::disk_usage_export::snapshot_json(&count).unwrap())
                .unwrap();
        assert_eq!(json["summary"]["file_count"], 8);
        assert!(json["summary"]["known_bytes"].is_null());
    }

    #[cfg(unix)]
    #[test]
    fn file_allocation_counts_sparse_blocks_once_and_excludes_link_storage() {
        use std::os::unix::fs::MetadataExt;
        let temp = TempDir::new();
        temp.dir("sparse/inner");
        temp.dir("dense");
        let sparse = temp.path().join("sparse/inner/large.bin");
        std::fs::File::create(&sparse)
            .unwrap()
            .set_len(8 * 1024 * 1024)
            .unwrap();
        let dense = temp.path().join("dense/original.bin");
        std::fs::write(&dense, vec![7u8; 8192]).unwrap();
        std::fs::hard_link(&dense, temp.path().join("dense/alias.bin")).unwrap();
        let link = temp.path().join("target-link");
        std::os::unix::fs::symlink("dense/original.bin", &link).unwrap();
        temp.file("empty", "");
        let dense_meta = std::fs::symlink_metadata(&dense).unwrap();
        let sparse_meta = std::fs::symlink_metadata(&sparse).unwrap();
        assert_eq!(sparse_meta.blocks(), 0);
        let logical = completed(&spawn_metric(
            temp.path().to_owned(),
            Metric::Logical,
            Arc::new(|| {}),
        ));
        let physical = completed(&spawn_metric(
            temp.path().to_owned(),
            Metric::FileAllocation,
            Arc::new(|| {}),
        ));
        assert_eq!(
            logical.progress.bytes,
            8 * 1024 * 1024 + 8192 + std::fs::symlink_metadata(&link).unwrap().len()
        );
        assert_eq!(
            physical.progress.bytes,
            (dense_meta.blocks() + sparse_meta.blocks()) * 512
        );
        assert_eq!(physical.metric, Metric::FileAllocation);
        assert!(physical.measurement_complete());
        assert!(physical.nodes.iter().all(|n| n.measurement.complete()));
        assert_eq!(
            physical
                .nodes
                .iter()
                .find(|n| n.path == temp.path().join("dense"))
                .unwrap()
                .bytes,
            dense_meta.blocks() * 512
        );
        assert!(
            physical
                .top_level
                .iter()
                .find(|(e, _)| e.name == "target-link")
                .is_some_and(|(_, n)| *n == 0)
        );
        let encoded = crate::disk_usage_export::snapshot_json(&physical).unwrap();
        let report: serde_json::Value = serde_json::from_str(&encoded).unwrap();
        assert!(report["summary"]["logical_bytes"].is_null());
        assert_eq!(
            report["summary"]["file_allocation_bytes"],
            physical.progress.bytes
        );
        assert_eq!(report["metric"], "file_allocation");
    }
    #[cfg(unix)]
    #[test]
    fn selected_metric_drives_the_bounded_map_heap_without_losing_root_totals() {
        use std::os::unix::fs::MetadataExt;
        let temp = TempDir::new();
        for i in 0..TOP_LEVEL_CAP + 1 {
            std::fs::File::create(temp.path().join(format!("sparse-{i:04}")))
                .unwrap()
                .set_len(1024 * 1024)
                .unwrap();
        }
        let dense = temp.path().join("dense-small");
        std::fs::write(&dense, vec![9u8; 8192]).unwrap();
        let blocks = std::fs::symlink_metadata(&dense).unwrap().blocks() * 512;
        assert!(blocks > 0);
        let logical = completed(&spawn_metric(
            temp.path().to_owned(),
            Metric::Logical,
            Arc::new(|| {}),
        ));
        let allocated = completed(&spawn_metric(
            temp.path().to_owned(),
            Metric::FileAllocation,
            Arc::new(|| {}),
        ));
        assert!(logical.top_level_truncated && allocated.top_level_truncated);
        assert_eq!(logical.top_level.len(), TOP_LEVEL_CAP);
        assert_eq!(allocated.top_level.len(), TOP_LEVEL_CAP);
        assert!(!logical.top_level.iter().any(|(e, _)| e.path == dense));
        assert!(
            allocated
                .top_level
                .iter()
                .any(|(e, n)| e.path == dense && *n == blocks)
        );
        assert_eq!(allocated.progress.bytes, blocks);
        assert!(allocated.measurement_complete());
        assert_eq!(allocated.map_measurements.len(), TOP_LEVEL_CAP);
        assert!(
            allocated
                .top_level
                .iter()
                .all(|(e, _)| allocated.measurement_for(&e.path).complete())
        );
    }

    #[test]
    fn cancelled_snapshot_rolls_open_directories_into_the_root() {
        let temp = TempDir::new();
        temp.file("deep/inner/x.bin", "123");
        let frame = |path: PathBuf, depth: usize, bytes: u64, files: usize| Frame {
            build_markers: Default::default(),
            latest_modified: None,
            measurement: Default::default(),
            node_index: None,
            entries: drain_directory(temp.path(), &AtomicBool::new(false))
                .unwrap()
                .0
                .into_iter(),
            path,
            depth,
            top_entry: None,
            bytes,
            files,
            direct_files: 0,
            child_nodes: Vec::new(),
            children_truncated: false,
        };
        let mut stack = vec![
            frame(temp.path().to_path_buf(), 0, 1, 1),
            frame(temp.path().join("deep"), 1, 10, 2),
            frame(temp.path().join("deep/inner"), 2, 100, 3),
        ];
        stack[2].measurement = Measurement::unknown();
        stack[2].latest_modified = Some(SystemTime::UNIX_EPOCH);
        let mut top_level = TopLevelSet::default();

        fold_open_frames(&mut stack, &mut top_level);

        assert_eq!(stack.len(), 1);
        assert_eq!(stack[0].measurement.unknown, 1);
        assert_eq!(stack[0].bytes, 111);
        assert_eq!(stack[0].latest_modified, Some(SystemTime::UNIX_EPOCH));
        assert_eq!(stack[0].files, 6);
        assert!(stack[0].children_truncated);
    }
}
