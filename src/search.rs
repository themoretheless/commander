//! Streaming recursive search with cancellation, stable identities and match
//! explanations. The UI owns only a [`SearchRun`] receiver; disk walking and
//! bounded content reads stay off the frame thread.

use crate::panel::FileEntry;
use crate::ports::SearchProvider;
use crate::query::{MatchMode, Predicate, Query, QueryError};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant, SystemTime};

mod ignore_files;
mod providers;
use providers::*;
mod compiled_query;
#[cfg(test)]
pub use compiled_query::query_matches_metadata;
use compiled_query::*;
mod worker;
use worker::*;

const BATCH_SIZE: usize = 32;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);
const MAX_CONTENT_BYTES: u64 = 16 * 1024 * 1024;
pub const DEFAULT_RESULT_CAP: usize = 10_000;
pub const HISTORY_CAP: usize = 50;

pub type Notify = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FileIdentity {
    Native {
        volume: u64,
        file: u64,
    },
    Archive {
        archive: PathBuf,
        member: PathBuf,
        index: usize,
    },
    Path(PathBuf),
}

fn entry_identity_parts(metadata: &std::fs::Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((metadata.dev(), metadata.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

impl FileIdentity {
    fn from_metadata(path: &Path, metadata: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let volume = metadata.dev();
            let file = metadata.ino();
            if file != 0 {
                return Self::Native { volume, file };
            }
        }
        Self::Path(path.to_path_buf())
    }

    fn from_indexed(document: &crate::content_index::IndexedDocument) -> Self {
        match (document.volume, document.file_id) {
            (Some(volume), Some(file)) if file != 0 => Self::Native { volume, file },
            _ => Self::Path(document.path.clone()),
        }
    }
}

/// One-based position in decoded text, measured in Unicode scalar values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MatchPosition {
    pub line: usize,
    pub column: usize,
    /// One-based byte column in decoded UTF-8 text.
    pub byte_column: usize,
    /// Inclusive last line of the recorded match.
    pub end_line: usize,
    /// One-based exclusive UTF-8 byte column on the last matched line.
    pub end_byte_column: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchComponent {
    pub field: &'static str,
    pub detail: String,
    pub score: i32,
    pub matched_ranges: Vec<(usize, usize)>,
    pub position: Option<MatchPosition>,
    pub line_context: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct MatchOccurrence {
    /// Zero-based byte offsets into decoded UTF-8; the end is exclusive.
    pub(crate) start_byte_offset: usize,
    pub(crate) end_byte_offset: usize,
    pub(crate) line: usize,
    pub(crate) byte_column: usize,
    pub(crate) column: usize,
    /// Last line touched by the match.
    pub(crate) end_line: usize,
    /// Exclusive UTF-8 byte column on the last matched line.
    pub(crate) end_byte_column: usize,
    pub(crate) text: String,
    pub(crate) text_clipped: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct MatchOccurrences {
    pub(crate) rows: Vec<MatchOccurrence>,
    pub(crate) incomplete: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MatchExplanation {
    pub total_score: i32,
    pub first_match_text: Option<String>,
    pub components: Vec<MatchComponent>,
    pub(crate) occurrences: Option<Box<MatchOccurrences>>,
}

impl MatchExplanation {
    pub fn first_position(&self) -> Option<MatchPosition> {
        self.components
            .iter()
            .find_map(|component| component.position)
    }

    pub fn summary(&self) -> String {
        self.components
            .iter()
            .map(|component| {
                let detail = match component.position {
                    Some(position) if position.end_line > position.line => format!(
                        "Lines {}–{}, starting at column {} — {}",
                        position.line, position.end_line, position.column, component.detail,
                    ),
                    Some(position) => format!(
                        "Line {}, column {} — {}",
                        position.line, position.column, component.detail,
                    ),
                    None => component.detail.clone(),
                };
                if component.score == 0 {
                    detail
                } else {
                    format!("{detail} ({:+})", component.score)
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Clone, Debug)]
pub struct SearchHit {
    pub entry: FileEntry,
    pub identity: FileIdentity,
    pub accessed: Option<SystemTime>,
    pub explanation: MatchExplanation,
    pub location: SearchLocation,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SearchLocation {
    Native(PathBuf),
    ArchiveMember {
        archive: PathBuf,
        member: PathBuf,
        index: usize,
    },
}

impl SearchHit {
    pub fn relative_to<'a>(&'a self, root: &'a Path) -> &'a Path {
        self.entry
            .path
            .strip_prefix(root)
            .unwrap_or(&self.entry.path)
    }

    pub fn reveal_path(&self) -> &Path {
        match &self.location {
            SearchLocation::Native(path) => path,
            SearchLocation::ArchiveMember { archive, .. } => archive,
        }
    }
}

const FILESYSTEM_DIAGNOSTIC_LIMIT: usize = 8;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilesystemDiagnostics {
    pub count: usize,
    pub examples: Vec<String>,
}

impl FilesystemDiagnostics {
    pub(crate) fn report_text(&self) -> String {
        use std::fmt::Write as _;

        let mut report = format!("File system errors ({})\n", self.count);
        for example in &self.examples {
            report.push_str(example);
            report.push('\n');
        }
        let remaining = self.remaining();
        if remaining > 0 {
            writeln!(report, "{remaining} additional errors")
                .expect("writing to String cannot fail");
        }
        report
    }

    pub(crate) fn remaining(&self) -> usize {
        self.count.saturating_sub(self.examples.len())
    }

    fn record(&mut self, describe: impl FnOnce() -> String) {
        self.count = self.count.saturating_add(1);
        if self.examples.len() < FILESYSTEM_DIAGNOSTIC_LIMIT {
            self.examples.push(describe());
        }
    }

    fn merge(&mut self, other: &Self) {
        self.count = self.count.saturating_add(other.count);
        let remaining = FILESYSTEM_DIAGNOSTIC_LIMIT.saturating_sub(self.examples.len());
        self.examples
            .extend(other.examples.iter().take(remaining).cloned());
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IgnoredPathExample {
    pub path: PathBuf,
    pub rule_file: crate::panel::PreviewIdentity,
    pub pattern: String,
    pub rule_line: Option<usize>,
}

impl IgnoredPathExample {
    pub(crate) fn rule_location(&self) -> String {
        let path = self
            .rule_file
            .path
            .to_string_lossy()
            .escape_debug()
            .to_string();
        match self.rule_line {
            Some(line) => format!("{path}:{line}"),
            None => path,
        }
    }

    pub(crate) fn description(&self) -> String {
        format!(
            "{} — {} ({})",
            self.path.to_string_lossy().escape_debug(),
            self.rule_location(),
            self.pattern.escape_debug(),
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchSummary {
    pub scanned: usize,
    pub matched: usize,
    /// Entries that could not be searched: binary or unreadable files,
    /// folders the walk could not read, and archives that would not open.
    pub content_skipped: usize,
    /// Why the first archive that would not open was skipped (corrupt,
    /// encrypted, unreadable), so the count above has a reason to show.
    pub archive_error: Option<String>,
    pub ignore_error: Option<String>,
    pub ignored_path_examples: Vec<IgnoredPathExample>,
    pub filesystem_errors: FilesystemDiagnostics,
    pub elapsed: Duration,
    pub truncated: bool,
    pub stopped_early: bool,
    pub cancelled: bool,
}

#[derive(Clone, Debug)]
pub enum SearchEvent {
    Batch {
        generation: u64,
        hits: Vec<SearchHit>,
        scanned: usize,
    },
    Progress {
        generation: u64,
        scanned: usize,
        matched: usize,
    },
    Complete {
        generation: u64,
        summary: SearchSummary,
    },
}

pub struct SearchRun {
    pub provider: &'static str,
    pub snapshot: crate::workload::TaskSnapshot,
    receiver: Receiver<SearchEvent>,
    task: crate::workload::TaskHandle,
}

impl SearchRun {
    pub fn try_recv(&self) -> Result<SearchEvent, TryRecvError> {
        self.receiver.try_recv()
    }
}

impl Drop for SearchRun {
    fn drop(&mut self) {
        self.task.cancel();
    }
}

pub struct ProviderRequest {
    generation: u64,
    active: Arc<AtomicU64>,
    scheduler_cancel: crate::workload::CancellationToken,
    requires_content: bool,
    content_read: crate::search_text::ReadOptions,
    requires_empty: bool,
    requires_broken_symlink: bool,
    max_depth: Option<usize>,
    exclusions: Arc<Vec<regex::Regex>>,
    directory_exclusions: Arc<Vec<crate::query::SearchPathMask>>,
    directory_markers: Arc<Vec<String>>,
    one_file_system: bool,
    follow_symlinks: bool,
    prune_query: Option<(Arc<CompiledQuery>, SystemTime)>,
    search_archives: bool,
    git_ignore: bool,
    dot_ignore: bool,
    fd_ignore: bool,
    rg_ignore: bool,
    ignore_parents: bool,
    git_global_ignore: bool,
    git_repository_exclude: bool,
    require_git_for_ignore: bool,
    ignore_case: bool,
    custom_ignore_files: Arc<Vec<PathBuf>>,
    archive_password: Option<zeroize::Zeroizing<String>>,
    hidden_mode: crate::query::HiddenMode,
    /// Folders and archives a provider could not read; reported with
    /// `content_skipped` so a partial walk does not look complete.
    unsearched: Cell<usize>,
    /// The per-search archive budget stopped archive scanning early.
    archives_capped: Cell<bool>,
    /// The first archive open error of this search.
    archive_error: RefCell<Option<String>>,
    ignore_error: RefCell<Option<String>>,
    ignored_path_examples: RefCell<Vec<IgnoredPathExample>>,
    filesystem_errors: RefCell<FilesystemDiagnostics>,
}

impl ProviderRequest {
    fn uses_ignore_rules(&self) -> bool {
        self.git_ignore
            || self.dot_ignore
            || self.fd_ignore
            || self.rg_ignore
            || self.git_global_ignore
            || self.git_repository_exclude
            || !self.custom_ignore_files.is_empty()
    }

    fn cancelled(&self) -> bool {
        self.scheduler_cancel.is_cancelled()
            || self.active.load(Ordering::Acquire) != self.generation
    }

    fn ignore_rules(&self, root: &Path) -> ignore_files::Rules {
        let global = self
            .git_global_ignore
            .then(ignore::gitignore::gitconfig_excludes_path)
            .flatten();
        ignore_files::Rules::new(
            root,
            ignore_files::RuleSources {
                git: self.git_ignore,
                dot_ignore: self.dot_ignore,
                fd_ignore: self.fd_ignore,
                rg_ignore: self.rg_ignore,
                repository: self.git_repository_exclude,
                require_git: self.require_git_for_ignore,
            },
            self.ignore_parents,
            self.ignore_case,
            &self.custom_ignore_files,
            global.as_deref(),
        )
    }

    fn note_unsearched(&self) {
        self.unsearched.set(self.unsearched.get().saturating_add(1));
    }

    fn note_filesystem_error(&self, describe: impl FnOnce() -> String) {
        self.note_unsearched();
        self.filesystem_errors.borrow_mut().record(describe);
    }

    fn merge_filesystem_errors(&self, errors: &FilesystemDiagnostics) {
        self.unsearched
            .set(self.unsearched.get().saturating_add(errors.count));
        self.filesystem_errors.borrow_mut().merge(errors);
    }

    fn collect_ignore_diagnostics(&self, rules: &mut ignore_files::Rules) {
        let problems = &rules.problems;
        self.ignored_path_examples
            .replace(std::mem::take(&mut rules.examples));
        self.unsearched
            .set(self.unsearched.get().saturating_add(problems.count));
        if let Some(error) = &problems.first {
            self.ignore_error
                .borrow_mut()
                .get_or_insert_with(|| error.clone());
        }
    }

    fn note_archive_error(&self, error: &str) {
        self.archive_error
            .borrow_mut()
            .get_or_insert_with(|| error.to_string());
    }

    fn note_archive_budget(&self, budget: &crate::archive::SearchBudget) {
        if budget.truncated {
            self.archives_capped.set(true);
        }
    }
}

enum CandidateContent {
    OnDisk,
    Indexed {
        index: Arc<crate::content_index::RootIndex>,
        document: usize,
    },
    Inline(Option<Arc<str>>),
}

pub struct SearchCandidate {
    entry: FileEntry,
    is_symlink: Option<bool>,
    is_executable: Option<bool>,
    is_regular: Option<bool>,
    unix_mode: Option<u32>,
    owner_uid: Option<u64>,
    owner_gid: Option<u64>,
    device_id: Option<u64>,
    inode: Option<u64>,
    file_type_bits: Option<u32>,
    is_empty: Option<bool>,
    is_broken_symlink: Option<bool>,
    identity: FileIdentity,
    accessed: Option<SystemTime>,
    content: CandidateContent,
    location: SearchLocation,
}

pub type ProviderRecord = Option<SearchCandidate>;

/// Starts one active generation at a time. Starting a new run invalidates all
/// older workers; they observe the token during traversal and stop before
/// emitting more batches.
#[derive(Default)]
pub struct SearchEngine {
    next_generation: AtomicU64,
    active_generation: Arc<AtomicU64>,
}

impl SearchEngine {
    pub fn start(
        &self,
        root: PathBuf,
        query: Query,
        cap: usize,
        notify: Notify,
    ) -> Result<SearchRun, QueryError> {
        self.start_with_archive_password(root, query, cap, notify, None)
    }

    pub fn start_indexed(
        &self,
        index: Arc<crate::content_index::RootIndex>,
        query: Query,
        cap: usize,
        notify: Notify,
    ) -> Result<SearchRun, QueryError> {
        self.start_indexed_with_archive_password(index, query, cap, notify, None)
    }

    pub fn start_with_archive_password(
        &self,
        root: PathBuf,
        query: Query,
        cap: usize,
        notify: Notify,
        password: Option<zeroize::Zeroizing<String>>,
    ) -> Result<SearchRun, QueryError> {
        self.start_provider(
            query,
            cap,
            notify,
            Box::new(FilesystemProvider::new(root)),
            password,
        )
    }
    pub fn start_indexed_with_archive_password(
        &self,
        index: Arc<crate::content_index::RootIndex>,
        query: Query,
        cap: usize,
        notify: Notify,
        password: Option<zeroize::Zeroizing<String>>,
    ) -> Result<SearchRun, QueryError> {
        if query.requires_live_search() {
            return self.start_with_archive_password(
                index.root.clone(),
                query,
                cap,
                notify,
                password,
            );
        }
        self.start_provider(
            query,
            cap,
            notify,
            Box::new(IndexedProvider { index }),
            password,
        )
    }

    fn start_provider(
        &self,
        query: Query,
        cap: usize,
        notify: Notify,
        provider: Box<dyn SearchProvider>,
        archive_password: Option<zeroize::Zeroizing<String>>,
    ) -> Result<SearchRun, QueryError> {
        let compiled = CompiledQuery::new(query)?;
        let provider_id = provider.id();
        let provider_label = match (provider_id, compiled.search_archives) {
            ("live-search", false) => "Live (archives off)",
            ("indexed-search", false) => "Index (archives off)",
            _ => provider.label(),
        };
        let provider_root = provider.root().to_path_buf();
        let capability = if provider_id == "indexed-search" {
            crate::provider_runtime::ProviderCapability::SearchIndex
        } else {
            crate::provider_runtime::ProviderCapability::SearchLive
        };
        if let Err(reason) = crate::provider_runtime::activate_builtin_explained(
            provider_id,
            &crate::provider_runtime::ActivationRequest {
                capability,
                root: &provider_root,
                extension: None,
                bytes: None,
            },
        ) {
            return Err(QueryError {
                token: provider_id.to_string(),
                message: format!("{provider_label} search could not start: {reason}"),
            });
        }
        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.active_generation.store(generation, Ordering::Release);
        let active = Arc::clone(&self.active_generation);
        let (sender, receiver) = mpsc::channel();
        let sender = Arc::new(std::sync::Mutex::new(Some(sender)));
        let on_abandoned = abandonment_hook(Arc::clone(&sender), Arc::clone(&notify));
        let task = crate::workload::submit_with_abandonment(
            crate::workload::TaskSpec::new(
                crate::workload::TaskKind::Search,
                provider_root,
                generation,
            )
            .priority(crate::workload::Priority::Interactive)
            .estimated_bytes(MAX_CONTENT_BYTES)
            .replace_older_generation(),
            move |scheduler_cancel| {
                let Some(sender) = crate::lock_util::recover(&sender).take() else {
                    return;
                };
                run_worker(
                    ProviderRequest {
                        generation,
                        active,
                        scheduler_cancel,
                        requires_content: compiled.requires_content,
                        content_read: compiled.content_read,
                        requires_empty: compiled.requires_empty,
                        requires_broken_symlink: compiled.requires_broken_symlink,
                        max_depth: compiled.max_depth,
                        exclusions: Arc::clone(&compiled.exclusions),
                        directory_exclusions: Arc::clone(&compiled.directory_exclusions),
                        directory_markers: Arc::clone(&compiled.directory_markers),
                        one_file_system: compiled.one_file_system,
                        follow_symlinks: compiled.follow_symlinks,
                        prune_query: None,
                        search_archives: compiled.search_archives,
                        git_ignore: compiled.git_ignore,
                        dot_ignore: compiled.dot_ignore,
                        fd_ignore: compiled.fd_ignore,
                        rg_ignore: compiled.rg_ignore,
                        ignore_parents: compiled.ignore_parents,
                        git_global_ignore: compiled.git_global_ignore,
                        git_repository_exclude: compiled.git_repository_exclude,
                        require_git_for_ignore: compiled.require_git_for_ignore,
                        ignore_case: compiled.ignore_case,
                        custom_ignore_files: Arc::clone(&compiled.custom_ignore_files),
                        archive_password,
                        hidden_mode: compiled.hidden_mode,
                        unsearched: Cell::new(0),
                        archives_capped: Cell::new(false),
                        archive_error: RefCell::new(None),
                        ignore_error: RefCell::new(None),
                        ignored_path_examples: RefCell::default(),
                        filesystem_errors: RefCell::default(),
                    },
                    compiled,
                    cap.max(1),
                    sender,
                    notify,
                    provider,
                );
            },
            on_abandoned,
        )
        .map_err(|error| QueryError {
            token: provider_id.to_string(),
            message: error.to_string(),
        })?;
        Ok(SearchRun {
            provider: provider_label,
            snapshot: task.snapshot().clone(),
            receiver,
            task,
        })
    }

    pub fn cancel(&self) {
        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.active_generation.store(generation, Ordering::Release);
    }

    #[cfg(test)]
    fn active_generation(&self) -> u64 {
        self.active_generation.load(Ordering::Acquire)
    }
}

type SharedSender = Arc<std::sync::Mutex<Option<mpsc::Sender<SearchEvent>>>>;

/// Runs when the scheduler drops a queued search without starting it (root
/// disconnected, worker spawn failed). Closing the channel first and then
/// waking the UI lets Find see the run end and say so, instead of showing
/// "Searching" until some unrelated input repaints it.
fn abandonment_hook(
    sender: SharedSender,
    notify: Notify,
) -> impl FnOnce(crate::workload::AbandonReason) + Send + 'static {
    move |reason| {
        drop(crate::lock_util::recover(&sender).take());
        log::info!(target: "commander::search", "search abandoned before it started: {reason}");
        notify();
    }
}

/// Direct children are depth one; archive members add their virtual path components.
fn search_depth(path: &Path, root: &Path) -> Option<usize> {
    if let Ok(relative) = path.strip_prefix(root) {
        return Some(relative.components().count());
    }
    let mut marker = root.as_os_str().to_owned();
    marker.push("!");
    path.strip_prefix(PathBuf::from(marker))
        .ok()
        .map(|relative| relative.components().count())
}

fn dot_name(name: &std::ffi::OsStr) -> bool {
    name.as_encoded_bytes().first() == Some(&b'.')
}

/// Dot components below the explicitly chosen root, including virtual members.
fn dot_hidden_path(path: &Path, root: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|relative| {
        relative.components().any(
            |component| matches!(component, std::path::Component::Normal(name) if dot_name(name)),
        )
    })
}

/// Apply basename exclusions to the entry and every ancestor below the search root.
fn excluded_path(path: &Path, root: &Path, exclusions: &[regex::Regex]) -> bool {
    if exclusions.is_empty() {
        return false;
    }
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    relative.components().any(|component| {
        let name = component.as_os_str().to_string_lossy();
        exclusions.iter().any(|pattern| pattern.is_match(&name))
    })
}

/// Ancestors are directories in the provider's lexical scope; only a directory
/// leaf is excluded. Archive callers pass member paths, never virtual containers.
fn excluded_directory_path(
    path: &Path,
    root: &Path,
    is_dir: bool,
    patterns: &[crate::query::SearchPathMask],
) -> bool {
    if patterns.is_empty() {
        return false;
    }
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    let mut directory = relative.to_path_buf();
    if !is_dir {
        directory.pop();
    }
    while !directory.as_os_str().is_empty() {
        let full_path = root.join(&directory);
        if patterns
            .iter()
            .any(|pattern| pattern.matches_path(&full_path, root))
        {
            return true;
        }
        directory.pop();
    }
    false
}

fn byte_range_to_char_range(candidate: &str, start: usize, end: usize) -> (usize, usize) {
    let start_chars = candidate[..start].chars().count();
    let length_chars = candidate[start..end].chars().count();
    (start_chars, start_chars + length_chars)
}

fn sort_new_hits(hits: &mut [SearchHit]) {
    hits.sort_by(|a, b| {
        b.explanation
            .total_score
            .cmp(&a.explanation.total_score)
            .then_with(|| a.entry.path.cmp(&b.entry.path))
    });
}

/// Preserve identities already shown by the prior completed generation. New
/// identities follow in deterministic score/path order.
pub fn stabilize_hits(previous: &[FileIdentity], hits: &mut [SearchHit]) {
    let positions: HashMap<&FileIdentity, usize> = previous
        .iter()
        .enumerate()
        .map(|(index, identity)| (identity, index))
        .collect();
    hits.sort_by(|a, b| {
        let a_position = positions.get(&a.identity).copied();
        let b_position = positions.get(&b.identity).copied();
        match (a_position, b_position) {
            (Some(a_position), Some(b_position)) => a_position
                .cmp(&b_position)
                .then_with(|| a.entry.path.cmp(&b.entry.path)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => Reverse(a.explanation.total_score)
                .cmp(&Reverse(b.explanation.total_score))
                .then_with(|| a.entry.path.cmp(&b.entry.path)),
        }
    });
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimePivot {
    #[default]
    None,
    Modified,
    Accessed,
    Created,
    Changed,
}

impl TimePivot {
    pub const ALL: [Self; 5] = [
        Self::None,
        Self::Modified,
        Self::Accessed,
        Self::Created,
        Self::Changed,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "List",
            Self::Modified => "Modified",
            Self::Accessed => "Accessed",
            Self::Created => "Created",
            Self::Changed => "Metadata changed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TimeBucket {
    Today,
    Yesterday,
    ThisWeek,
    ThisMonth,
    ThisYear,
    Older,
    Unknown,
}

impl TimeBucket {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Today => "Today",
            Self::Yesterday => "Yesterday",
            Self::ThisWeek => "This week",
            Self::ThisMonth => "This month",
            Self::ThisYear => "This year",
            Self::Older => "Older",
            Self::Unknown => "Unknown",
        }
    }
}

pub fn time_bucket(hit: &SearchHit, pivot: TimePivot, now: SystemTime) -> TimeBucket {
    let value = match pivot {
        TimePivot::None | TimePivot::Modified => hit.entry.modified,
        TimePivot::Accessed => hit.accessed,
        TimePivot::Created if matches!(hit.location, SearchLocation::Native(_)) => {
            hit.entry.created
        }
        TimePivot::Changed if matches!(hit.location, SearchLocation::Native(_)) => {
            hit.entry.changed
        }
        TimePivot::Created | TimePivot::Changed => None,
    };
    let Some(value) = value else {
        return TimeBucket::Unknown;
    };
    if value > now {
        return TimeBucket::Today;
    }
    // Count local calendar days, not 24-hour windows, so a file changed at
    // 23:00 yesterday is "Yesterday" at 08:00 today.
    // chrono's `From<SystemTime>` panics outside its date range, so convert
    // through the checked constructor; out-of-range times are simply old.
    let (Some(now_date), Some(value_date)) = (local_date(now), local_date(value)) else {
        return TimeBucket::Older;
    };
    let days = now_date.signed_duration_since(value_date).num_days();
    match days {
        ..=0 => TimeBucket::Today,
        1 => TimeBucket::Yesterday,
        2..=6 => TimeBucket::ThisWeek,
        7..=30 => TimeBucket::ThisMonth,
        31..=365 => TimeBucket::ThisYear,
        _ => TimeBucket::Older,
    }
}

fn local_date(time: SystemTime) -> Option<chrono::NaiveDate> {
    local_datetime(time).map(|local| local.date_naive())
}

/// Placeholder for a date the listing cannot show, as in the live panel.
const UNKNOWN_MODIFIED: &str = "\u{2013}";

/// Listing-style "modified" text for `time`, or a dash when chrono cannot
/// represent it (an mtime past ~year 262k): `From<SystemTime>` panics there.
pub fn format_modified(time: SystemTime) -> String {
    local_datetime(time).map_or_else(
        || UNKNOWN_MODIFIED.to_string(),
        |local| local.format("%d %b %y  %H:%M").to_string(),
    )
}

/// `format_modified` for an optional time; a missing time shows the dash.
pub fn modified_label(time: Option<SystemTime>) -> String {
    time.map_or_else(|| UNKNOWN_MODIFIED.to_string(), format_modified)
}

/// A listing row for something that is not stat-ed on disk (an index
/// document or an archive member), with the live panel's placeholders.
/// `None` when `path` has no file name.
pub fn synthetic_entry(
    path: PathBuf,
    is_dir: bool,
    size: u64,
    modified: Option<SystemTime>,
    modified_str: String,
) -> Option<FileEntry> {
    let name = path.file_name()?.to_string_lossy().into_owned();
    let extension = path
        .extension()
        .map(|extension| extension.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    Some(FileEntry {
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
        name,
        path,
        identity: crate::panel::ListingIdentity::Unavailable,
        is_dir,
        size: if is_dir { 0 } else { size },
        extension,
        modified,
        modified_str,
        size_str: if is_dir {
            "\u{2026}".to_string()
        } else {
            crate::panel::format_size(size)
        },
    })
}

fn local_datetime(time: SystemTime) -> Option<chrono::DateTime<chrono::Local>> {
    utc_datetime(time).map(|utc| utc.with_timezone(&chrono::Local))
}

pub(crate) fn utc_datetime(time: SystemTime) -> Option<chrono::DateTime<chrono::Utc>> {
    let (secs, nanos) = match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => (i64::try_from(after.as_secs()).ok()?, after.subsec_nanos()),
        Err(error) => {
            let before = error.duration();
            let secs = i64::try_from(before.as_secs()).ok()?;
            if before.subsec_nanos() == 0 {
                (secs.checked_neg()?, 0)
            } else {
                (
                    secs.checked_neg()?.checked_sub(1)?,
                    1_000_000_000 - before.subsec_nanos(),
                )
            }
        }
    };
    chrono::DateTime::from_timestamp(secs, nanos)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryHistoryEntry {
    pub expression: String,
    pub mode: MatchMode,
    pub root: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_limit: Option<usize>,
    pub result_count: usize,
    pub scanned: usize,
    pub duration_ms: u64,
    pub last_run: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryHistory {
    pub entries: Vec<QueryHistoryEntry>,
    pub tick: u64,
}

impl QueryHistory {
    pub fn record(
        &mut self,
        expression: String,
        mode: MatchMode,
        root: PathBuf,
        result_limit: Option<usize>,
        summary: &SearchSummary,
    ) {
        self.tick = self.tick.saturating_add(1);
        self.entries.retain(|entry| {
            entry.expression != expression || entry.mode != mode || entry.root != root
        });
        self.entries.insert(
            0,
            QueryHistoryEntry {
                expression,
                mode,
                root,
                result_limit,
                result_count: summary.matched,
                scanned: summary.scanned,
                duration_ms: summary.elapsed.as_millis().min(u128::from(u64::MAX)) as u64,
                last_run: self.tick,
            },
        );
        self.entries.truncate(HISTORY_CAP);
    }
}

#[cfg(test)]
mod tests;
