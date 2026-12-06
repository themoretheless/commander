//! Streaming recursive search sheet. Query parsing and matching live in
//! `crate::query` and `crate::search`; this module owns only interaction state.

use super::archive_dialog::InitialArchiveView;
use super::*;
use crate::panel::format_size;
use std::time::SystemTime;

use super::report_export as export;
mod index_panel;
pub(super) mod name_import;
mod result_template;
mod results;
mod state;
pub use state::{RESULT_MASK_PRESET_LIMIT, RESULT_MASK_PRESET_NAME_LIMIT, ResultMaskPreset};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ContentBoundary {
    #[default]
    Word,
    Line,
    NonMatchingLine,
    AcrossLines,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum MatchingLineCount {
    #[default]
    Minimum,
    Maximum,
    Range,
}

#[derive(Default)]
pub(super) struct ContentConditionDraft {
    boundary: ContentBoundary,
    pattern: String,
    regex: bool,
    exclude: bool,
    min_lines: Option<usize>,
    max_lines: Option<usize>,
    line_count: MatchingLineCount,
    error: Option<String>,
}

impl ContentConditionDraft {
    fn predicate(&self) -> crate::query::Predicate {
        use crate::query::Predicate;
        let pattern = self.pattern.clone();
        match (self.boundary, self.regex, self.exclude) {
            (ContentBoundary::NonMatchingLine, regex, _) => Predicate::ContentLineMismatch {
                value: pattern,
                regex,
            },
            (ContentBoundary::AcrossLines, _, false) => Predicate::ContentRegex(pattern),
            (ContentBoundary::AcrossLines, _, true) => Predicate::ContentRegexExcludes(pattern),
            (ContentBoundary::Word, false, false) => Predicate::ContentWord(pattern),
            (ContentBoundary::Word, false, true) => Predicate::ContentWordExcludes(pattern),
            (ContentBoundary::Word, true, false) => Predicate::ContentWordRegex(pattern),
            (ContentBoundary::Word, true, true) => Predicate::ContentWordRegexExcludes(pattern),
            (ContentBoundary::Line, false, false) => Predicate::ContentLine(pattern),
            (ContentBoundary::Line, false, true) => Predicate::ContentLineExcludes(pattern),
            (ContentBoundary::Line, true, false) if self.line_count == MatchingLineCount::Range => {
                Predicate::MatchingLineRange {
                    minimum: self.min_lines.unwrap_or(1),
                    maximum: self.max_lines.unwrap_or(1),
                    pattern,
                }
            }
            (ContentBoundary::Line, true, false)
                if self.line_count == MatchingLineCount::Maximum =>
            {
                Predicate::MaxMatchingLines {
                    maximum: self.max_lines.unwrap_or(1),
                    pattern,
                }
            }
            (ContentBoundary::Line, true, false) => match self.min_lines {
                Some(minimum) if minimum > 1 => Predicate::MinMatchingLines { minimum, pattern },
                _ => Predicate::ContentLineRegex(pattern),
            },
            (ContentBoundary::Line, true, true) => Predicate::ContentLineRegexExcludes(pattern),
        }
    }

    fn controls(&mut self, ui: &mut egui::Ui) -> bool {
        let word = ui.selectable_value(&mut self.boundary, ContentBoundary::Word, "Whole word");
        let line = ui.selectable_value(&mut self.boundary, ContentBoundary::Line, "Whole line");
        let mismatch = ui.selectable_value(
            &mut self.boundary,
            ContentBoundary::NonMatchingLine,
            "Any nonmatching line",
        );
        let across = ui.selectable_value(
            &mut self.boundary,
            ContentBoundary::AcrossLines,
            "Across lines (regex)",
        );
        let regex_changed = self.boundary != ContentBoundary::AcrossLines
            && ui.checkbox(&mut self.regex, "Regular expression").changed();
        let exclude = ui.add_enabled(
            self.boundary != ContentBoundary::NonMatchingLine,
            egui::Checkbox::new(&mut self.exclude, "Exclude files with a match"),
        );
        let count_changed = if self.boundary == ContentBoundary::Line && self.regex && !self.exclude
        {
            let mut changed = false;
            for (label, mode) in [
                ("At least", MatchingLineCount::Minimum),
                ("At most", MatchingLineCount::Maximum),
                ("Between", MatchingLineCount::Range),
            ] {
                changed |= ui
                    .selectable_value(&mut self.line_count, mode, label)
                    .changed();
            }
            if self.line_count != MatchingLineCount::Maximum {
                let lower = usize::from(self.line_count == MatchingLineCount::Minimum);
                let label = ui.label("Minimum matching lines");
                changed |= ui
                    .add(
                        egui::DragValue::new(self.min_lines.get_or_insert(1))
                            .range(lower..=usize::MAX),
                    )
                    .labelled_by(label.id)
                    .changed();
            }
            if self.line_count != MatchingLineCount::Minimum {
                let label = ui.label("Maximum matching lines");
                changed |= ui
                    .add(
                        egui::DragValue::new(self.max_lines.get_or_insert(1)).range(0..=usize::MAX),
                    )
                    .labelled_by(label.id)
                    .changed();
            }
            changed
        } else {
            false
        };
        let label = ui.label(
            if self.regex || self.boundary == ContentBoundary::AcrossLines {
                "Pattern"
            } else {
                "Text"
            },
        );
        let input = ui
            .add(egui::TextEdit::singleline(&mut self.pattern).desired_width(220.0))
            .labelled_by(label.id);
        if count_changed
            || word.changed()
            || line.changed()
            || mismatch.changed()
            || across.changed()
            || regex_changed
            || exclude.changed()
            || input.changed()
        {
            self.error = None;
        }
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        let can_add = !self.pattern.is_empty()
            || (!self.regex
                && matches!(
                    self.boundary,
                    ContentBoundary::Line | ContentBoundary::NonMatchingLine
                ));
        ui.add_enabled(can_add, egui::Button::new("Add condition"))
            .clicked()
    }
}

const ENTRY_TYPE_CHOICES: &[(&str, crate::query::TypeCondition)] = {
    use crate::query::{SpecialFileType, TypeCondition};
    use crate::selection_summary::Kind;

    &[
        ("Files", TypeCondition::File),
        ("Regular files", TypeCondition::Regular),
        ("Folders", TypeCondition::Kind(Kind::Folder)),
        ("Symbolic links", TypeCondition::Symlink),
        ("Broken symbolic links", TypeCondition::BrokenSymlink),
        ("Empty files and folders", TypeCondition::Empty),
        ("Executable files", TypeCondition::Executable),
        (
            "Named pipes (FIFOs)",
            TypeCondition::Special(SpecialFileType::Fifo),
        ),
        ("Sockets", TypeCondition::Special(SpecialFileType::Socket)),
        (
            "Block devices",
            TypeCondition::Special(SpecialFileType::BlockDevice),
        ),
        (
            "Character devices",
            TypeCondition::Special(SpecialFileType::CharDevice),
        ),
    ]
};

impl FindCopyFormat {
    fn label(self) -> &'static str {
        match self {
            Self::Paths => "Full paths",
            Self::Names => "Names",
            Self::ExactNameList => "Exact name list",
            Self::ShellArguments => "Shell arguments",
            Self::DetailsCsv => "Details (CSV)",
            Self::DetailsTsv => "Details (TSV)",
            Self::DetailsMarkdown => "Details (Markdown)",
            Self::DetailsJson => "Report (JSON)",
            Self::DetailsJsonLines => "Report (JSON Lines)",
            Self::FileUrls => "File URLs",
            Self::MarkdownLinks => "Markdown links",
            Self::NamesWithoutExtension => "Names (no extension)",
            Self::ParentFolders => "Parent folders",
            Self::RelativePaths => "Relative paths",
            Self::MatchLocations => "Match locations",
            Self::MatchExcerpts => "Match excerpts",
            Self::MatchText => "Matched text",
            Self::UniqueMatchText => "Unique matched text",
            Self::MatchTextCounts => "Matched text counts (CSV)",
            Self::MatchDetailsCsv => "Match details (CSV)",
            Self::MatchOccurrencesCsv => "Match occurrences (CSV)",
            Self::VimQuickfix => "Vim quickfix (JSON)",
            Self::CustomTemplate => "Custom template",
        }
    }
    fn suggested_filename(self) -> &'static str {
        match self {
            Self::DetailsCsv => "search-results.csv",
            Self::DetailsTsv => "search-results.tsv",
            Self::DetailsMarkdown => "search-results.md",
            Self::MarkdownLinks => "search-links.md",
            Self::DetailsJson => "search-results.json",
            Self::DetailsJsonLines => "search-results.jsonl",
            Self::VimQuickfix => "search-quickfix.json",
            Self::MatchExcerpts => "search-excerpts.txt",
            Self::MatchText => "search-matches.txt",
            Self::UniqueMatchText => "unique-search-matches.txt",
            Self::MatchTextCounts => "search-match-counts.csv",
            Self::MatchDetailsCsv => "search-match-details.csv",
            Self::MatchOccurrencesCsv => "search-occurrences.csv",
            _ => "search-results.txt",
        }
    }

    fn noun(self) -> &'static str {
        match self {
            Self::Paths => "paths",
            Self::Names | Self::ExactNameList => "names",
            Self::ShellArguments => "shell arguments",
            Self::DetailsCsv => "CSV rows",
            Self::DetailsTsv => "TSV rows",
            Self::DetailsMarkdown => "Markdown table",
            Self::DetailsJson => "JSON report",
            Self::DetailsJsonLines => "JSON Lines report",
            Self::FileUrls => "file URLs",
            Self::MarkdownLinks => "Markdown links",
            Self::NamesWithoutExtension => "names",
            Self::ParentFolders => "folders",
            Self::RelativePaths => "relative paths",
            Self::MatchLocations => "match locations",
            Self::MatchExcerpts => "match excerpts",
            Self::MatchText => "matched text snippets",
            Self::UniqueMatchText => "unique matched text snippets",
            Self::MatchTextCounts => "matched text count rows",
            Self::MatchDetailsCsv => "match detail rows",
            Self::MatchOccurrencesCsv => "match occurrences",
            Self::VimQuickfix => "quickfix entries",
            Self::CustomTemplate => "formatted results",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchDate {
    Modified,
    Created,
    Accessed,
    Changed,
}

impl SearchDate {
    fn fields(self, query: &crate::query::Query) -> (String, String) {
        use crate::query::Predicate;

        let mut after = None;
        let mut before = None;
        for predicate in &query.predicates {
            let (is_after, value) = match (self, predicate) {
                (Self::Modified, Predicate::ModifiedAfter(value))
                | (Self::Created, Predicate::CreatedAfter(value))
                | (Self::Accessed, Predicate::AccessedAfter(value))
                | (Self::Changed, Predicate::ChangedAfter(value)) => (true, value),
                (Self::Modified, Predicate::ModifiedBefore(value))
                | (Self::Created, Predicate::CreatedBefore(value))
                | (Self::Accessed, Predicate::AccessedBefore(value))
                | (Self::Changed, Predicate::ChangedBefore(value)) => (false, value),
                _ => continue,
            };
            let Ok(time) = crate::query::parse_search_time(value) else {
                continue;
            };
            if is_after {
                if after.as_ref().is_none_or(|(previous, _)| time > *previous) {
                    after = Some((time, value.clone()));
                }
            } else if before.as_ref().is_none_or(|(previous, _)| time < *previous) {
                before = Some((time, value.clone()));
            }
        }
        (
            after.map_or_else(String::new, |(_, value)| value),
            before.map_or_else(String::new, |(_, value)| value),
        )
    }

    fn predicate(self, after: bool, value: String) -> crate::query::Predicate {
        use crate::query::Predicate;

        match (self, after) {
            (Self::Modified, true) => Predicate::ModifiedAfter(value),
            (Self::Modified, false) => Predicate::ModifiedBefore(value),
            (Self::Created, true) => Predicate::CreatedAfter(value),
            (Self::Created, false) => Predicate::CreatedBefore(value),
            (Self::Accessed, true) => Predicate::AccessedAfter(value),
            (Self::Accessed, false) => Predicate::AccessedBefore(value),
            (Self::Changed, true) => Predicate::ChangedAfter(value),
            (Self::Changed, false) => Predicate::ChangedBefore(value),
        }
    }
}

fn date_bounds(
    field: SearchDate,
    after: &str,
    before: &str,
) -> Result<Vec<crate::query::Predicate>, String> {
    use crate::query::parse_search_time;

    let after = after.trim();
    let before = before.trim();
    let mut bounds = Vec::new();
    let mut start = None;
    if !after.is_empty() {
        start = Some(parse_search_time(after).map_err(|error| error.to_string())?);
        bounds.push(field.predicate(true, after.to_owned()));
    }
    if !before.is_empty() {
        let end = parse_search_time(before).map_err(|error| error.to_string())?;
        if start.is_some_and(|start| start >= end) {
            return Err("The after date must be earlier than the before date".into());
        }
        bounds.push(field.predicate(false, before.to_owned()));
    }
    Ok(bounds)
}

fn name_masks(include: &str, exclude: &str) -> Result<Vec<crate::query::Predicate>, String> {
    use crate::query::{MatchMode, Predicate, Query};

    let mut predicates = Vec::new();
    predicates.extend(
        include
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| Predicate::NameGlob(line.to_owned())),
    );
    predicates.extend(
        exclude
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| Predicate::ExcludeFileGlob(line.to_owned())),
    );
    Query {
        predicates: predicates.clone(),
        mode: MatchMode::Exact,
    }
    .validate()
    .map_err(|error| error.to_string())?;
    Ok(predicates)
}

fn parse_exact_search_names(input: &str) -> Result<Vec<String>, String> {
    let names = crate::name_list::parse(input)?;
    if names.len() > crate::query::MAX_ALTERNATIVE_TERMS {
        return Err("Enter at most 64 distinct names".into());
    }
    let mut names: Vec<_> = names.into_iter().map(str::to_owned).collect();
    names.sort_unstable();
    Ok(names)
}

fn directory_masks(input: &str) -> Result<Vec<crate::query::Predicate>, String> {
    input
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            crate::query::compile_directory_mask(line, false).map_err(|error| error.to_string())?;
            Ok(crate::query::Predicate::ExcludeDirGlob(line.to_owned()))
        })
        .collect()
}

const AUTO_RUN_DELAY: f64 = 0.25;

/// Fixed height of one search result row. `show_rows` positions rows on this
/// stride, so every row is allocated exactly this tall: a time-bucket header
/// (or its gap) plus the 22px result line, or a 4px gap plus the line.
const fn result_row_height(pivot_active: bool) -> f32 {
    if pivot_active { 40.0 } else { 26.0 }
}

/// Display order of the results: grouped by time bucket under a pivot,
/// stable within a bucket. Each hit's bucket (a local-calendar conversion) is
/// computed once, not once per sort comparison.
/// Which hit's explanation is open: identity plus where the hit was found.
pub type ExplainKey = (crate::search::FileIdentity, crate::search::SearchLocation);

fn explain_key(hit: &crate::search::SearchHit) -> ExplainKey {
    (hit.identity.clone(), hit.location.clone())
}

/// The hit `key` names, telling apart hard links that share an identity.
fn explained_hit<'a>(
    results: &'a [crate::search::SearchHit],
    key: &ExplainKey,
) -> Option<&'a crate::search::SearchHit> {
    results
        .iter()
        .find(|hit| hit.identity == key.0 && hit.location == key.1)
}

#[cfg(test)]
fn pivot_order(
    results: &[crate::search::SearchHit],
    pivot: crate::search::TimePivot,
    clock: SystemTime,
) -> Vec<usize> {
    let mut indices: Vec<usize> = (0..results.len()).collect();
    if pivot != crate::search::TimePivot::None {
        indices.sort_by_cached_key(|&index| {
            (
                crate::search::time_bucket(&results[index], pivot, clock),
                index,
            )
        });
    }
    indices
}

fn move_result_highlight(current: Option<usize>, len: usize, down: bool) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(if down {
        current.map_or(0, |row| (row + 1).min(len - 1))
    } else {
        current.map_or(len - 1, |row| row.saturating_sub(1))
    })
}

const fn index_phase_label(phase: crate::content_index::IndexPhase) -> &'static str {
    match phase {
        crate::content_index::IndexPhase::Disabled => "Off",
        crate::content_index::IndexPhase::Missing => "Not built",
        crate::content_index::IndexPhase::WaitingForIdle => "Waiting for idle",
        crate::content_index::IndexPhase::Building => "Building",
        crate::content_index::IndexPhase::Ready => "Ready",
        crate::content_index::IndexPhase::Error => "Error",
    }
}

fn index_freshness(built_at_secs: Option<u64>) -> String {
    let Some(built_at_secs) = built_at_secs else {
        return "Never".to_string();
    };
    let now = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    let age = now.saturating_sub(built_at_secs);
    match age {
        0..=59 => "Just now".to_string(),
        60..=3_599 => format!("{}m ago", age / 60),
        3_600..=86_399 => format!("{}h ago", age / 3_600),
        _ => format!("{}d ago", age / 86_400),
    }
}

pub(super) fn format_index_exclusions(root: &std::path::Path, exclusions: &[PathBuf]) -> String {
    exclusions
        .iter()
        .map(|path| {
            path.strip_prefix(root)
                .unwrap_or(path)
                .display()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Why a search cannot start in `root`: a saved search or history entry can
/// name a folder that was since moved or deleted, and walking it would just
/// report zero results.
///
/// This stats the root on the UI thread. It runs once per (debounced) search
/// start, and a single `metadata` call is accepted there even though a hung
/// network mount could stall it; the walk itself stays on the worker.
fn search_root_error(root: &std::path::Path) -> Option<String> {
    match std::fs::metadata(root) {
        Ok(metadata) if metadata.is_dir() => None,
        Ok(_) => Some(format!(
            "Search folder {} is not a folder. Pick another folder above.",
            root.display()
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(format!(
            "Search folder not found: {}. Pick another folder above.",
            root.display()
        )),
        Err(error) => Some(format!(
            "Could not open search folder {}: {error}",
            root.display()
        )),
    }
}

/// Message for an index build that did not start. The index keeps the real
/// reason (runtime control, battery/thermal pressure, a full queue).
fn index_build_refusal(enabled: bool, last_error: Option<String>) -> String {
    if enabled {
        last_error.unwrap_or_else(|| "Content index build did not start; try again later".into())
    } else {
        "Enable the content index before rebuilding".to_string()
    }
}

/// The nonzero skip counters of an index build, or `None` when nothing was
/// skipped.
fn index_skipped_summary(
    binary: usize,
    large: usize,
    unreadable: usize,
    quota: usize,
) -> Option<String> {
    let parts: Vec<String> = [
        (binary, "binary"),
        (large, "over the file size limit"),
        (unreadable, "unreadable"),
        (quota, "over the index size limit"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, label)| format!("{count} {label}"))
    .collect();
    (!parts.is_empty()).then(|| format!("Skipped: {}", parts.join(", ")))
}

fn fail_find_search_start(state: &mut FindState, error: String) {
    if state.run.is_some() {
        state.result_complete = false;
    }
    state.run = None;
    state.error = Some(error);
    state.pending_rerun = false;
}

/// One history row: what was searched, how, and where, so entries for
/// different folders are told apart.
fn history_row_label(entry: &crate::search::QueryHistoryEntry) -> String {
    let expression = if entry.expression.is_empty() {
        "All files"
    } else {
        &entry.expression
    };
    let folder = entry.root.file_name().map_or_else(
        || entry.root.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    format!(
        "{expression}  |  {}  |  in {folder}  |  {} results  |  {} ms",
        entry.mode.label(),
        entry.result_count,
        entry.duration_ms
    )
}

/// Add `definition` and persist the store; if saving fails the store is
/// rolled back so the UI never shows a search that is lost on restart.
fn add_smart_folder(
    store: &mut crate::smart_folder::SmartFolders,
    definition: crate::smart_folder::Definition,
    save: impl FnOnce(&crate::smart_folder::SmartFolders) -> bool,
) -> bool {
    let previous = store.clone();
    store.add(definition);
    let saved = save(store);
    if !saved {
        *store = previous;
    }
    saved
}

impl App {
    /// Start building the content index for `root`, repainting as it
    /// progresses; false when the index refused to start.
    fn start_index_build(&mut self, ctx: &egui::Context, root: PathBuf) -> bool {
        let repaint = ctx.clone();
        self.content_index
            .start_build(root, std::sync::Arc::new(move || repaint.request_repaint()))
    }

    fn poll_find_events(
        &mut self,
    ) -> Option<(
        String,
        crate::query::MatchMode,
        PathBuf,
        Option<usize>,
        crate::search::SearchSummary,
    )> {
        let (events, disconnected) = self
            .ui
            .modals
            .find
            .as_ref()
            .and_then(|state| state.run.as_ref())
            .map_or_else(Default::default, |run| {
                super::drain_events(|| run.try_recv())
            });

        let mut history_record = None;
        if let Some(state) = self.ui.modals.find.as_mut() {
            for event in events {
                match event {
                    crate::search::SearchEvent::Batch {
                        generation,
                        hits,
                        scanned,
                    } if generation == state.generation => {
                        state.scanned = scanned;
                        state.results.extend(hits);
                        state.matched = state.results.len();
                    }
                    crate::search::SearchEvent::Progress {
                        generation,
                        scanned,
                        matched,
                    } if generation == state.generation => {
                        state.scanned = scanned;
                        state.matched = matched;
                    }
                    crate::search::SearchEvent::Complete {
                        generation,
                        summary,
                    } if generation == state.generation => {
                        // Completion reorders the streamed rows; keep the
                        // highlighted file, not the row number, so Enter after
                        // completion still acts on what the user selected.
                        let clock = SystemTime::now();
                        let highlighted = state.capture_highlight(clock);
                        crate::search::stabilize_hits(&state.stable_order, &mut state.results);
                        state.stable_order = state
                            .results
                            .iter()
                            .map(|hit| hit.identity.clone())
                            .collect();
                        state.restore_highlight(highlighted, clock);
                        state.scanned = summary.scanned;
                        state.matched = summary.matched;
                        state.elapsed = summary.elapsed;
                        state.truncated = summary.truncated;
                        state.stopped_early = summary.stopped_early;
                        state.content_skipped = summary.content_skipped;
                        state.archive_error = summary.archive_error.clone();
                        state.ignore_error = summary.ignore_error.clone();
                        state.ignored_path_examples = summary.ignored_path_examples.clone();
                        state.filesystem_errors = summary.filesystem_errors.clone();
                        state.result_complete = !summary.cancelled;
                        state.run = None;
                        if !summary.cancelled {
                            let (expression, mode, root) = state.last_query.clone().unwrap_or((
                                state.expression.clone(),
                                state.mode,
                                state.root.clone(),
                            ));
                            history_record =
                                Some((expression, mode, root, state.applied_result_limit, summary));
                        }
                    }
                    _ => {}
                }
            }
            if disconnected && state.searching() {
                state.result_complete = false;
                state.run = None;
                state.error = Some("Search worker stopped before completion".to_string());
            }
        }
        history_record
    }

    pub(crate) fn begin_find_search(&mut self, ctx: &egui::Context) {
        let Some(state) = self.ui.modals.find.as_ref() else {
            return;
        };
        let limit = state
            .result_limit
            .clamp(1, crate::search::DEFAULT_RESULT_CAP);
        let query = match state.build_query() {
            Ok(query) => query,
            Err(error) => {
                if let Some(state) = self.ui.modals.find.as_mut() {
                    state.error = Some(error.to_string());
                    state.pending_rerun = false;
                }
                return;
            }
        };
        let root = state.root.clone();
        let with_archive_password = state.use_archive_password;
        if let Some(error) = search_root_error(&root) {
            if let Some(state) = self.ui.modals.find.as_mut() {
                // The old hits, counters and status belong to a different
                // root; showing them next to this error would contradict it.
                state.results.clear();
                state.restore_hidden_results();
                state.clear_result_selection();
                state.result_action_error = None;
                state.stable_order.clear();
                state.last_query = None;
                state.applied_result_limit = None;
                state.ran = false;
                state.result_complete = false;
                state.scanned = 0;
                state.matched = 0;
                state.elapsed = std::time::Duration::ZERO;
                state.truncated = false;
                state.stopped_early = false;
                state.content_skipped = 0;
                state.archive_error = None;
                state.ignore_error = None;
                state.ignored_path_examples.clear();
                state.filesystem_errors = Default::default();
                state.explanation_open = None;
                state.error = Some(error);
                state.pending_rerun = false;
            }
            return;
        }
        let query_key = (query.to_expression(), query.mode, root.clone());
        let previous = if state.last_query.as_ref() == Some(&query_key) {
            state
                .results
                .iter()
                .map(|hit| hit.identity.clone())
                .collect()
        } else {
            Vec::new()
        };
        let use_index = !query.requires_live_search();
        if !use_index && let Some(state) = self.ui.modals.find.as_mut() {
            state.index_rerun_after_build = false;
        }
        let index_status = self.content_index.status(&root);
        // A refused index build is reported even though the search still runs
        // (as a plain walk), so starting the search must not hide it.
        let mut index_refusal = None;
        if use_index
            && index_status.enabled
            && matches!(
                index_status.phase,
                crate::content_index::IndexPhase::Missing | crate::content_index::IndexPhase::Error
            )
        {
            if self.start_index_build(ctx, root.clone()) {
                if let Some(state) = self.ui.modals.find.as_mut() {
                    state.index_rerun_after_build = !with_archive_password;
                }
            } else {
                index_refusal = Some(index_build_refusal(
                    true,
                    self.content_index.status(&root).last_error,
                ));
            }
        }
        let index = (use_index && index_status.enabled)
            .then(|| self.content_index.snapshot(&root))
            .flatten();
        let repaint = ctx.clone();
        let notify = std::sync::Arc::new(move || repaint.request_repaint());
        let password = self.ui.modals.find.as_mut().and_then(|state| {
            if !with_archive_password {
                return None;
            }
            state.use_archive_password = false;
            state.index_rerun_after_build = false;
            Some(std::mem::take(&mut state.archive_password))
        });
        let run_result = match (index, password) {
            (Some(index), Some(password)) => self
                .search_engine
                .start_indexed_with_archive_password(index, query, limit, notify, Some(password)),
            (None, Some(password)) => self.search_engine.start_with_archive_password(
                root,
                query,
                limit,
                notify,
                Some(password),
            ),
            (Some(index), None) => self
                .search_engine
                .start_indexed(index, query, limit, notify),
            (None, None) => self.search_engine.start(root, query, limit, notify),
        };
        let run = match run_result {
            Ok(run) => run,
            Err(error) => {
                // Refusal happens before SearchEngine publishes a new active
                // generation, so explicitly invalidate the previous worker.
                self.search_engine.cancel();
                if let Some(state) = self.ui.modals.find.as_mut() {
                    fail_find_search_start(state, error.to_string());
                }
                return;
            }
        };
        let search_source = run.provider.to_string();
        if let Some(state) = self.ui.modals.find.as_mut() {
            state.generation = run.snapshot.generation;
            state.run = Some(run);
            state.search_source = search_source;
            state.results.clear();
            state.restore_hidden_results();
            state.clear_result_selection();
            state.result_action_error = None;
            state.stable_order = previous;
            state.last_query = Some(query_key);
            state.applied_result_limit = Some(limit);
            state.ran = true;
            state.result_complete = false;
            state.scanned = 0;
            state.matched = 0;
            state.elapsed = std::time::Duration::ZERO;
            state.truncated = false;
            state.stopped_early = false;
            state.content_skipped = 0;
            state.archive_error = None;
            state.ignore_error = None;
            state.ignored_path_examples.clear();
            state.filesystem_errors = Default::default();
            state.error = index_refusal;
            state.pending_rerun = false;
            state.explanation_open = None;
            state.highlighted_result = None;
            state.highlight_scroll_pending = false;
        }
    }

    fn mark_find_edited(&mut self, ctx: &egui::Context) {
        self.search_engine.cancel();
        if let Some(state) = self.ui.modals.find.as_mut() {
            if state.run.is_some() {
                state.result_complete = false;
            }
            state.run = None;
            state.pending_rerun = state.auto_search;
            state.last_edit_at = ctx.input(|input| input.time);
            state.error = None;
            state.highlighted_result = None;
            state.highlight_scroll_pending = false;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }

    pub(crate) fn open_find(&mut self, ctx: &egui::Context) {
        let root = self.ws.active_panel_ref().current_path.clone();
        self.open_find_at(ctx, root);
    }

    pub(super) fn open_find_at(&mut self, ctx: &egui::Context, root: PathBuf) {
        self.search_engine.cancel();
        let index_exclusions =
            format_index_exclusions(&root, &self.content_index.exclusions(&root));
        self.ui.modals.find = Some(FindState {
            root,
            index_exclusions,
            ..Default::default()
        });
        Self::mark_modal_opened(ctx, UiModal::Find);
    }

    pub(crate) fn find_with_active_filter(&mut self, ctx: &egui::Context, recursive: bool) {
        let panel = self.ws.active_panel_ref();
        let mut query = crate::query::from_panel_filter(panel.search_query(), &panel.facets());
        if query.predicates.is_empty() {
            return;
        }
        query
            .predicates
            .push(crate::query::Predicate::Hidden(if panel.show_hidden() {
                crate::query::HiddenMode::Include
            } else {
                crate::query::HiddenMode::Exclude
            }));
        if !recursive {
            query.predicates.push(crate::query::Predicate::MaxDepth(1));
            query
                .predicates
                .push(crate::query::Predicate::SearchArchives(false));
        }
        self.open_find(ctx);
        if let Some(state) = self.ui.modals.find.as_mut() {
            state.mode = query.mode;
            state.expression = query.to_expression();
        }
        self.begin_find_search(ctx);
    }

    pub(crate) fn open_identity_find(
        &mut self,
        ctx: &egui::Context,
        root: std::path::PathBuf,
        device: u64,
        inode: u64,
    ) {
        self.open_find(ctx);
        let exclusions = format_index_exclusions(&root, &self.content_index.exclusions(&root));
        if let Some(state) = self.ui.modals.find.as_mut() {
            state.root = root;
            state.index_exclusions = exclusions;
            state.expression = format!("device:{device} inode:{inode} type:regular archives:off");
        }
        self.begin_find_search(ctx);
    }

    fn poll_find_export(&mut self, ctx: &egui::Context) {
        use std::sync::mpsc::TryRecvError;
        let Some(receiver) = &self.find_export_receiver else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Disconnected) => Err("The report writer stopped unexpectedly".into()),
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                return;
            }
        };
        self.find_export_receiver = None;
        match result {
            Ok((path, count)) => {
                if self.ui.modals.find.is_none() {
                    self.toast(
                        ctx,
                        crate::toasts::ToastKind::Info,
                        format!("Saved {count} entries to {}", path.display()),
                        false,
                    );
                }
                self.last_find_export = Some((path, count));
            }
            Err(error) => {
                if let Some(state) = self.ui.modals.find.as_mut() {
                    state.result_action_error = Some(error);
                } else {
                    self.toast(ctx, crate::toasts::ToastKind::Error, error, false);
                }
            }
        }
    }

    pub(crate) fn show_find_dialog(&mut self, ctx: &egui::Context) {
        self.poll_find_export(ctx);
        let escape_requested = self.take_modal_escape(crate::accessibility::ModalSurface::Find);
        if self.ui.modals.find.is_none() {
            return;
        }
        if super::ui_state::modal_close_requested(true, escape_requested) {
            self.search_engine.cancel();
            self.ui.modals.find = None;
            return;
        }
        let history_record = self.poll_find_events();

        let now_seconds = ctx.input(|input| input.time);
        let auto_run = self.ui.modals.find.as_ref().is_some_and(|state| {
            state.pending_rerun
                && !state.use_archive_password
                && now_seconds - state.last_edit_at >= AUTO_RUN_DELAY
        });
        if auto_run {
            self.begin_find_search(ctx);
        } else if self
            .ui
            .modals
            .find
            .as_ref()
            .is_some_and(|state| state.pending_rerun)
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }

        let t = self.colors;
        let workload = &self.workload;
        let history = self.search_history.entries.clone();
        let index_root = self.ui.modals.find.as_ref().unwrap().root.clone();
        let index_status = self.content_index.status(&index_root);
        let rerun_on_fresh_index = self.ui.modals.find.as_ref().is_some_and(|state| {
            state.index_rerun_after_build
                && !state.use_archive_password
                && index_status.phase == crate::content_index::IndexPhase::Ready
        });
        let index_build_failed = self.ui.modals.find.as_ref().is_some_and(|state| {
            state.index_rerun_after_build
                && index_status.phase == crate::content_index::IndexPhase::Error
        });
        if rerun_on_fresh_index && let Some(state) = self.ui.modals.find.as_mut() {
            state.index_rerun_after_build = false;
        }
        if index_build_failed && let Some(state) = self.ui.modals.find.as_mut() {
            state.index_rerun_after_build = false;
            state.error = index_status
                .last_error
                .clone()
                .or_else(|| Some("Content index build failed".to_string()));
        }
        let mut window_open = true;
        let mut run_now = rerun_on_fresh_index;
        let mut edited = false;
        let mut save = false;
        let tab_side = self.ws.active;
        let mut result_actions = results::ResultActions::default();
        let mut result_mask_preset_changed = false;
        let mut save_results = None;
        let mut copy_report_path = None;
        let mut copy_applied_query = None;
        let mut copy_filesystem_errors = None;
        let mut reveal_ignore_file = None;
        let mut copy_ignore_location = None;
        let mut restore_applied_search = false;
        let mut replay = None;
        let mut edit_history_only = false;
        let mut remove_predicate = None;
        let mut root_change = None;
        let mut index_enabled_change = None;
        let mut index_rebuild = false;
        let mut index_apply_exclusions = false;

        {
            let state = self.ui.modals.find.as_mut().unwrap();
            let dialog_response = egui::Window::new("Search")
                .open(&mut window_open)
                .collapsible(false)
                .resizable(true)
                .default_pos(ctx.content_rect().min + egui::vec2((ctx.content_rect().width() - 720.0).max(0.0) * 0.5, (ctx.content_rect().height() - 620.0).max(0.0) * 0.5))
                .default_size([720.0, 620.0])
                .min_width(560.0)
                .min_height(420.0)
                .frame(super::dialog_frame(t, 14))
                .show(ctx, |ui| {
                    let crumbs = crate::crumbs::crumbs(&state.root);
                    let layout = crate::crumbs::elide_crumbs(&crumbs, 6);
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .selectable_label(
                                layout.head.full_path == state.root,
                                egui::RichText::new(&layout.head.label).size(11.0),
                            )
                            .on_hover_text(layout.head.full_path.display().to_string())
                            .clicked()
                        {
                            root_change = Some(layout.head.full_path.clone());
                        }
                        // Collapsed ancestors behind a "..." menu, as in the
                        // panel path bar.
                        if !layout.collapsed.is_empty() {
                            ui.label(egui::RichText::new("/").color(t.text_muted));
                            ui.menu_button("\u{2026}", |ui| {
                                for crumb in &layout.collapsed {
                                    if ui
                                        .button(&crumb.label)
                                        .on_hover_text(crumb.full_path.display().to_string())
                                        .clicked()
                                    {
                                        root_change = Some(crumb.full_path.clone());
                                        ui.close();
                                    }
                                }
                            })
                            .response
                            .on_hover_text("Choose a hidden parent folder");
                        }
                        for crumb in &layout.tail {
                            ui.label(egui::RichText::new("/").color(t.text_muted));
                            if ui
                                .selectable_label(
                                    crumb.full_path == state.root,
                                    egui::RichText::new(&crumb.label).size(11.0),
                                )
                                .on_hover_text(crumb.full_path.display().to_string())
                                .clicked()
                            {
                                root_change = Some(crumb.full_path.clone());
                            }
                        }
                    });
                    ui.add_space(6.0);

                    let response = ui.add(
                        egui::TextEdit::singleline(&mut state.expression)
                            .id(egui::Id::new("find-query-editor"))
                            .desired_width(f32::INFINITY)
                            .hint_text("Search files...")
                            .margin(egui::vec2(8.0, 7.0)),
                    ).on_hover_text("Use case:sensitive to distinguish letter case. Find empty files: type:file size:=0. Find links with missing targets: type:broken-link. Ownership: owner:alice:staff, owner::staff, uid:501 gid:!20. Filesystem identity: device:16777230 inode:12345. Immediate parent: parent:\"/absolute/folder\"\nMetadata/status change time (Unix ctime): changed-after:2026-01-01 changed-before:2026-02-01. Creation time: created-after:2026-01-01 created-before:2026-02-01. Access time: accessed-after:2026-01-01 accessed-before:2026-02-01 (strict boundaries; UTC dates or RFC 3339 with offset). Hard-link counts: links:>1 or links:2..4 (regular files only). Allocated disk space: allocated:>1MB. Combine conditions: glob:report-*.pdf ext:pdf archives:off exclude:*.bak depth:<=2 path:reports content:revenue notcontent:draft. Whole-line regex: contentlineregex:ERROR-[0-9]+. Across lines: contentregex:(?s)BEGIN.*END. Whole-word regex: contentwordregex:ERR[0-9]+ or notcontentwordregex:ERR[0-9]+. glob: matches the whole name using * and ?. Skip folders containing a marker with ignore-contain:.nosearch. Use pathglob:src/**/*.rs for paths relative to the search folder and notpathglob:**/test_*.rs to exclude paths. Use pathexact:\"src/main.rs\" for an exact path. Use fullpath: or notfullpath: to match the absolute path, including the search folder. Use fullpathglob:**/Projects/**/*.rs for an absolute-path mask. Quote values containing spaces.");
                    #[cfg(feature = "visual-qa")]
                    ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("find-query-input"), response.rect));
                    #[cfg(feature = "visual-qa")]
                    {
                        let query_focused = response.has_focus();
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("find-query-focused"), query_focused));
                    }
                    if Self::take_modal_opened(ui.ctx(), UiModal::Find) {
                        response.request_focus();
                    }
                    if response.changed() {
                        state.highlighted_result = None;
                        edited = true;
                    }
                    if response.has_focus()
                        && ui.input_mut(|input| {
                            input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)
                        })
                        && state.visible_result_count() > 0
                    {
                        state.highlighted_result = move_result_highlight(
                            state.highlighted_result,
                            state.visible_result_count(),
                            true,
                        );
                        state.highlight_scroll_pending = true;
                        // Key consumption alone leaves egui's queued arrow focus move intact.
                        response.request_focus();
                        ui.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
                    }
                    if response.has_focus()
                        && ui.input_mut(|input| {
                            input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp)
                        })
                        && state.visible_result_count() > 0
                    {
                        state.highlighted_result = move_result_highlight(
                            state.highlighted_result,
                            state.visible_result_count(),
                            false,
                        );
                        state.highlight_scroll_pending = true;
                        response.request_focus();
                        ui.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
                    }
                    let (group, pivot) = state.result_group.resolve(state.time_pivot, state.result_sort.field);
                    if response.has_focus()
                        && (group != crate::search_order::Group::None || pivot != crate::search::TimePivot::None)
                    {
                        for (key, forward) in [(egui::Key::PageUp, false), (egui::Key::PageDown, true)] {
                            if ui.input_mut(|input| input.consume_key(egui::Modifiers::ALT, key)) {
                                state.jump_to_adjacent_result_group(SystemTime::now(), forward);
                                response.request_focus();
                            }
                        }
                    }
                    let background_enter = response.has_focus()
                        && ui.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter));
                    if background_enter {
                        if let Some(path) = state.highlighted_result_target(SystemTime::now()) {
                            result_actions.open_tab = Some((tab_side, path));
                        }
                        response.request_focus();
                    } else if response.lost_focus()
                        && ui.input(|input| input.key_pressed(egui::Key::Enter))
                    {
                        if state.highlighted_result.is_some() {
                            result_actions.reveal = state.highlighted_result_target(SystemTime::now());
                        } else {
                            run_now = true;
                        }
                        // Keep the query available for refinement after Enter.
                        response.request_focus();
                    }

                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        for mode in crate::query::MatchMode::ALL {
                            edited |= ui
                                .selectable_value(&mut state.mode, mode, mode.label())
                                .changed();
                        }
                        ui.separator();
                        if ui.checkbox(&mut state.auto_search, "Auto search")
                            .on_hover_text("Search automatically after editing the query")
                            .changed()
                        {
                            if state.auto_search {
                                edited = true;
                            } else {
                                state.pending_rerun = false;
                            }
                        }
                        if ui.selectable_label(state.history_open, "History").clicked() {
                            state.history_open = !state.history_open;
                        }
                        ui.separator();
                        let mut index_enabled = index_status.enabled;
                        if ui
                            .checkbox(&mut index_enabled, "Index")
                            .on_hover_text("Use the root content index when it is ready")
                            .changed()
                        {
                            index_enabled_change = Some(index_enabled);
                        }
                        if ui
                            .selectable_label(
                                state.index_details_open,
                                index_phase_label(index_status.phase),
                            )
                            .on_hover_text("Content index status")
                            .clicked()
                        {
                            state.index_details_open = !state.index_details_open;
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let search_button = ui
                                .add(super::dialog_button(
                                    t,
                                    super::ButtonRole::Primary,
                                    egui::RichText::new(if state.searching() {
                                        "Restart"
                                    } else {
                                        "Search"
                                    }),
                                ))
;
                            #[cfg(feature = "visual-qa")]
                            ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("find-search-button"), search_button.rect));
                            if search_button.clicked() {
                                run_now = true;
                            }
                        });
                    });

                    ui.horizontal_wrapped(|ui| {
                        if ui.add_enabled(!state.expression.is_empty(), egui::Button::new("Clear query"))
                            .on_hover_text("Remove all query terms and filters")
                            .clicked()
                        {
                            state.expression.clear();
                            edited = true;
                            ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                        }
                        for (label, exclude) in [("Exact names", false), ("Exclude exact names", true)] {
                            ui.menu_button(label, |ui| {
                                let id = ui.id().with(("exact-search-names", exclude));
                                let mut input = match state.exact_search_names_text(exclude) {
                                    Ok(current) => ui.ctx().data(|data| data.get_temp::<String>(id)).unwrap_or(current),
                                    Err(error) => {
                                        ui.colored_label(t.accent_red, error);
                                        return;
                                    }
                                };
                                if let Some(loaded) = state.exact_name_imports[usize::from(exclude)]
                                    .controls(ui, workload, &state.root)
                                {
                                    input = loaded;
                                }
                                ui.label("Paste one filename per line");
                                ui.add(egui::TextEdit::multiline(&mut input).desired_rows(4));
                                let parsed = parse_exact_search_names(&input);
                                if let Err(error) = &parsed {
                                    ui.colored_label(t.accent_red, error);
                                }
                                let destination = state.exact_name_imports[usize::from(exclude)].save_destination(exclude);
                                if ui.add_enabled(
                                    parsed.as_ref().is_ok_and(|names| !names.is_empty())
                                        && destination.is_some()
                                        && self.find_export_receiver.is_none()
                                        && save_results.is_none(),
                                    egui::Button::new("Save name list"),
                                )
                                .on_hover_text("Save to the file path above. Leave it blank to create a new list in the search folder.")
                                .clicked()
                                    && let (Some((path, numbered)), Ok(names)) = (destination, &parsed)
                                {
                                    state.result_action_error = None;
                                    save_results = Some((path, names.join("\n").into_bytes(), names.len(), numbered));
                                }
                                if ui.add_enabled(parsed.is_ok(), egui::Button::new("Apply exact names")).clicked()
                                    && let Ok(names) = parsed
                                {
                                    match state.set_exact_search_names(names, exclude) {
                                        Ok(changed) => {
                                            edited |= changed;
                                            state.result_action_error = None;
                                            ui.ctx().data_mut(|data| data.remove::<String>(id));
                                            ui.close();
                                            return;
                                        }
                                        Err(error) => state.result_action_error = Some(error),
                                    }
                                }
                                ui.ctx().data_mut(|data| data.insert_temp(id, input));
                            });
                        }
                        for (label, exclude) in [("Exact paths", false), ("Exclude exact paths", true)] {
                            ui.menu_button(label, |ui| {
                                let id = ui.id().with(("exact-search-paths", exclude, &state.root, &state.expression));
                                let current = match state.exact_search_paths_text(exclude) {
                                    Ok(text) => text,
                                    Err(error) => {
                                        ui.colored_label(t.accent_red, error);
                                        return;
                                    }
                                };
                                type Draft = (String, Option<String>);
                                let mut draft = ui.ctx().data(|data| data.get_temp::<Draft>(id))
                                    .unwrap_or((current, None));
                                let label = ui.label("One exact path per line");
                                let input = ui.add(egui::TextEdit::multiline(&mut draft.0)
                                    .desired_rows(4).hint_text("Folder/report.txt")).labelled_by(label.id);
                                if input.changed() {
                                    draft.1 = None;
                                }
                                if ui.button("Apply exact paths")
                                    .on_hover_text("Use / between path components. Relative paths start at the search folder. Clear the field to remove this list.")
                                    .clicked()
                                {
                                    match state.set_exact_search_paths_text(&draft.0, exclude) {
                                        Ok(changed) => {
                                            edited |= changed;
                                            ui.ctx().data_mut(|data| data.remove::<Draft>(id));
                                            ui.close();
                                            return;
                                        }
                                        Err(error) => draft.1 = Some(error),
                                    }
                                }
                                if let Some(error) = &draft.1 {
                                    ui.colored_label(t.accent_red, error);
                                }
                                if input.changed() || draft.1.is_some() {
                                    ui.ctx().data_mut(|data| data.insert_temp(id, draft));
                                }
                            });
                        }
                        ui.menu_button("Match file contents", |ui| {
                            if state.content_condition.controls(ui) {
                                let condition = state.content_condition.predicate();
                                match state.add_content_condition(condition) {
                                    Ok(changed) => {
                                        edited |= changed;
                                        state.content_condition.pattern.clear();
                                        state.content_condition.error = None;
                                        ui.close();
                                    }
                                    Err(error) => state.content_condition.error = Some(error),
                                }
                            }
                        });
                        ui.menu_button("Name and folder masks", |ui| {
                            let id = ui.id().with("name-masks");
                            let Ok(current) = state.name_mask_fields() else {
                                ui.label("Edit masks containing line breaks in the query field");
                                return;
                            };
                            let mut masks = ui.ctx().data(|data| data.get_temp::<(String, String, String)>(id)).unwrap_or(current);
                            ui.label("Include names (match every line)");
                            ui.add(egui::TextEdit::multiline(&mut masks.0).desired_rows(2).hint_text("e.g. *.pdf"));
                            ui.label("Exclude file names (match any line)");
                            ui.add(egui::TextEdit::multiline(&mut masks.1).desired_rows(2).hint_text("e.g. draft-*"));
                            ui.label("Exclude folders (match any line)");
                            ui.add(egui::TextEdit::multiline(&mut masks.2).desired_rows(2).hint_text("e.g. node_modules"));
                            let parsed = name_masks(&masks.0, &masks.1).and_then(|mut predicates| {
                                predicates.extend(directory_masks(&masks.2)?);
                                Ok(predicates)
                            });
                            if let Err(error) = &parsed {
                                ui.colored_label(t.accent_red, error);
                            }
                            if ui.add_enabled(parsed.is_ok(), egui::Button::new("Apply masks")).clicked()
                                && let Ok(predicates) = parsed
                            {
                                edited |= state.set_search_name_masks(predicates);
                                ui.ctx().data_mut(|data| data.remove::<(String, String, String)>(id));
                                ui.close();
                            } else {
                                ui.ctx().data_mut(|data| data.insert_temp(id, masks));
                            }
                        });
                        ui.menu_button("Folder markers", |ui| {
                            let id = ui.id().with(("folder-markers", &state.root, &state.expression));
                            let current = match state.folder_marker_text() {
                                Ok(text) => text,
                                Err(error) => {
                                    ui.colored_label(t.accent_red, error);
                                    return;
                                }
                            };
                            type Draft = (String, Option<String>);
                            let mut draft = ui.ctx().data(|data| data.get_temp::<Draft>(id))
                                .unwrap_or((current, None));
                            let label = ui.label("Skip folders containing any of these names");
                            let input = ui.add(egui::TextEdit::multiline(&mut draft.0)
                                .desired_rows(3).hint_text(".nosearch")).labelled_by(label.id);
                            if input.changed() {
                                draft.1 = None;
                            }
                            if ui.button("Apply folder markers")
                                .on_hover_text("Enter one exact file or folder name per line. Clear the field to remove the markers.")
                                .clicked()
                            {
                                match state.set_folder_markers(&draft.0) {
                                    Ok(changed) => {
                                        edited |= changed;
                                        ui.ctx().data_mut(|data| data.remove::<Draft>(id));
                                        ui.close();
                                        return;
                                    }
                                    Err(error) => draft.1 = Some(error),
                                }
                            }
                            if let Some(error) = &draft.1 {
                                ui.colored_label(t.accent_red, error);
                            }
                            if input.changed() || draft.1.is_some() {
                                ui.ctx().data_mut(|data| data.insert_temp(id, draft));
                            }
                        });
                        ui.menu_button("Path masks", |ui| {
                            let scope_id = ui.id().with("path-mask-scope");
                            let mut full = ui.ctx().data(|data| data.get_temp::<bool>(scope_id)).unwrap_or_default();
                            ui.horizontal(|ui| {
                                ui.selectable_value(&mut full, false, "Relative path");
                                ui.selectable_value(&mut full, true, "Absolute path");
                            });
                            ui.ctx().data_mut(|data| data.insert_temp(scope_id, full));
                            let mode_id = ui.id().with("path-mask-case-mode");
                            let mut ignore_case = ui.ctx().data(|data| data.get_temp::<bool>(mode_id)).unwrap_or_default();
                            if ui.checkbox(&mut ignore_case, "Ignore case in these masks").changed() {
                                ui.ctx().data_mut(|data| data.insert_temp(mode_id, ignore_case));
                            }
                            let id = ui.id().with(("path-masks", &state.root, &state.expression, ignore_case, full));
                            let (include, exclude) = match state.path_mask_fields(ignore_case, full) {
                                Ok(fields) => fields,
                                Err(error) => {
                                    ui.colored_label(t.accent_red, error);
                                    return;
                                }
                            };
                            type Draft = (String, String, Option<String>);
                            let mut draft = ui.ctx().data(|data| data.get_temp::<Draft>(id))
                                .unwrap_or((include, exclude, None));
                            let label = ui.label("Include paths (match every line)");
                            let include = ui.add(egui::TextEdit::multiline(&mut draft.0)
                                .desired_rows(2).hint_text(if full { "**/Projects/**/*.rs" } else { "src/**/*.rs" })).labelled_by(label.id);
                            let label = ui.label("Exclude paths (match any line)");
                            let exclude = ui.add(egui::TextEdit::multiline(&mut draft.1)
                                .desired_rows(2).hint_text("**/test_*.rs")).labelled_by(label.id);
                            if include.changed() || exclude.changed() {
                                draft.2 = None;
                            }
                            if ui.button("Apply path masks")
                                .on_hover_text("Use ** for nested folders. Clear both fields to remove the masks for the selected path and case settings.")
                                .clicked()
                            {
                                match state.set_search_path_masks(&draft.0, &draft.1, ignore_case, full) {
                                    Ok(changed) => {
                                        edited |= changed;
                                        ui.ctx().data_mut(|data| data.remove::<Draft>(id));
                                        ui.close();
                                        return;
                                    }
                                    Err(error) => draft.2 = Some(error),
                                }
                            }
                            if let Some(error) = &draft.2 {
                                ui.colored_label(t.accent_red, error);
                            }
                            if include.changed() || exclude.changed() || draft.2.is_some() {
                                ui.ctx().data_mut(|data| data.insert_temp(id, draft));
                            }
                        });
                        #[cfg(unix)]
                        ui.menu_button("File systems", |ui| {
                            for (label, enabled) in [("Stay on this file system", true), ("Cross mount points", false)] {
                                if ui.button(label).clicked() {
                                    edited |= state.set_one_file_system(enabled);
                                    ui.close();
                                }
                            }
                        });
                        if let Ok(query) = state.build_query() {
                            let mut follow = query.predicates.contains(&crate::query::Predicate::FollowSymlinks);
                            if ui.checkbox(&mut follow, "Follow symbolic links")
                                .on_hover_text("Search linked folders using a live scan. Paths are shown through the link.")
                                .changed()
                            {
                                edited |= state.set_follow_symlinks(follow);
                            }
                        }
                        if let Ok(query) = state.build_query() {
                            let mut prune = query.predicates.contains(&crate::query::Predicate::PruneMatchingFolders);
                            if ui.checkbox(&mut prune, "Stop descending into matching folders")
                                .on_hover_text("Keep each matching folder in the results and skip its descendants during a live search.")
                                .changed()
                            {
                                edited |= state.set_prune_matching_folders(prune);
                            }
                        }
                        #[cfg(unix)]
                        ui.menu_button("Ownership", |ui| {
                            let id = ui.id().with("owner-filter");
                            let (mut value, mut error) = ui.ctx()
                                .data(|data| data.get_temp::<(String, Option<String>)>(id))
                                .unwrap_or_default();
                            let label = ui.label("User or group");
                            let input = ui.add(egui::TextEdit::singleline(&mut value)
                                .char_limit(256).hint_text("user:group, user, or :group"))
                                .labelled_by(label.id)
                                .on_hover_text("Use names or numeric IDs. Prefix a user or group with ! to exclude it.");
                            if input.changed() {
                                error = None;
                            }
                            let enter = input.lost_focus()
                                && ui.input(|input| input.key_pressed(egui::Key::Enter));
                            if (ui.add_enabled(!value.trim().is_empty(), egui::Button::new("Add ownership filter")).clicked() || enter)
                                && !value.trim().is_empty()
                            {
                                match state.add_owner_filter(value.trim()) {
                                    Ok(changed) => {
                                        edited |= changed;
                                        ui.ctx().data_mut(|data| data.remove::<(String, Option<String>)>(id));
                                        ui.close();
                                        return;
                                    }
                                    Err(message) => error = Some(message),
                                }
                            }
                            if let Some(error) = &error {
                                ui.colored_label(t.accent_red, error);
                            }
                            ui.ctx().data_mut(|data| data.insert_temp(id, (value, error)));
                        });
                        ui.menu_button("Search depth", |ui| {
                            for (label, depth) in [
                                ("This folder only", Some(1)),
                                ("Up to 2 levels", Some(2)),
                                ("Up to 3 levels", Some(3)),
                                ("Any depth", None),
                            ] {
                                if ui.button(label).clicked() {
                                    edited |= state.set_search_depth(depth.map(crate::query::Predicate::MaxDepth));
                                    ui.close();
                                }
                            }
                            ui.separator();
                            let id = ui.id().with("custom-depth");
                            let mut custom = ui.ctx().data(|data| data.get_temp::<String>(id)).unwrap_or_default();
                            ui.add(egui::TextEdit::singleline(&mut custom).hint_text("e.g. 2 or 2..5"));
                            let parsed = crate::query::parse_depth(custom.trim());
                            if let Err(error) = &parsed
                                && !custom.trim().is_empty()
                            {
                                ui.colored_label(t.accent_red, *error);
                            }
                            if ui.add_enabled(parsed.is_ok(), egui::Button::new("Apply custom depth")).clicked()
                                && let Ok(bounds) = parsed
                            {
                                edited |= state.set_search_depth(bounds);
                                ui.ctx().data_mut(|data| data.remove::<String>(id));
                                ui.close();
                            } else {
                                ui.ctx().data_mut(|data| data.insert_temp(id, custom));
                            }
                        });
                        ui.menu_button("Size", |ui| {
                            use crate::query::Predicate;

                            for (label, bound) in [
                                ("Any size", None),
                                ("Zero bytes", Some(Predicate::MaxSize(0))),
                                ("Up to 1 MiB", Some(Predicate::MaxSize(1 << 20))),
                                ("At least 100 MiB", Some(Predicate::MinSize(100 << 20))),
                                ("At least 1 GiB", Some(Predicate::MinSize(1 << 30))),
                            ] {
                                if ui.button(label).clicked() {
                                    edited |= state.set_search_size(bound);
                                    ui.close();
                                }
                            }
                            ui.separator();
                            let id = ui.id().with("custom-size");
                            let mut custom = ui.ctx().data(|data| data.get_temp::<String>(id)).unwrap_or_default();
                            ui.add(egui::TextEdit::singleline(&mut custom).hint_text("e.g. 10MiB..200MiB"));
                            let parsed = crate::query::parse_size(custom.trim());
                            if let Err(error) = &parsed
                                && !custom.trim().is_empty()
                            {
                                ui.colored_label(t.accent_red, *error);
                            }
                            if ui.add_enabled(parsed.is_ok(), egui::Button::new("Apply custom size")).clicked()
                                && let Ok(bounds) = parsed
                            {
                                edited |= state.set_search_size(bounds);
                                ui.ctx().data_mut(|data| data.remove::<String>(id));
                                ui.close();
                            } else {
                                ui.ctx().data_mut(|data| data.insert_temp(id, custom));
                            }
                        });
                        for (label, field) in [
                            ("Modified", SearchDate::Modified),
                            ("Created", SearchDate::Created),
                            ("Accessed", SearchDate::Accessed),
                            ("Metadata changed", SearchDate::Changed),
                        ] {
                        ui.menu_button(label, |ui| {
                            if field == SearchDate::Modified {
                            for (label, seconds) in [
                                ("Any modification date", None),
                                ("Last hour", Some(3_600)),
                                ("Last 24 hours", Some(86_400)),
                                ("Last 7 days", Some(7 * 86_400)),
                                ("Last 30 days", Some(30 * 86_400)),
                            ] {
                                if ui.button(label).clicked() {
                                    edited |= state.set_modified_within(seconds);
                                    ui.close();
                                }
                            }
                            let id = ui.id().with("modified-within");
                            let mut duration = ui.ctx().data(|data| data.get_temp::<String>(id))
                                .unwrap_or_default();
                            let label = ui.label("Modified within");
                            let input = ui.add(egui::TextEdit::singleline(&mut duration)
                                .hint_text("2h30m")).labelled_by(label.id);
                            let seconds = crate::query::parse_age_seconds(&duration);
                            if let Err(error) = seconds
                                && !duration.trim().is_empty()
                            {
                                ui.colored_label(t.accent_red, error);
                            }
                            if (ui.add_enabled(seconds.is_ok(), egui::Button::new("Apply duration")).clicked()
                                || (input.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter))))
                                && let Ok(seconds) = seconds
                            {
                                edited |= state.set_modified_within(Some(seconds));
                                ui.ctx().data_mut(|data| data.remove::<String>(id));
                                ui.close();
                                return;
                            }
                            if input.changed() {
                                ui.ctx().data_mut(|data| data.insert_temp(id, duration));
                            }
                            ui.separator();
                            } else if ui.button("Any date").clicked() {
                                edited |= state.set_date_bounds(field, None);
                                ui.close();
                            }
                            let id = ui.id().with("modification-range");
                            let mut dates = ui.ctx().data(|data| data.get_temp::<(String, String)>(id))
                                .unwrap_or_else(|| state.build_query().map_or_else(|_| Default::default(), |query| field.fields(&query)));
                            ui.label("After (exclusive)");
                            ui.add(egui::TextEdit::singleline(&mut dates.0).hint_text("YYYY-MM-DD or @Unix seconds"));
                            ui.label("Before (exclusive)");
                            ui.add(egui::TextEdit::singleline(&mut dates.1).hint_text("YYYY-MM-DD or @Unix seconds"));
                            let bounds = date_bounds(field, &dates.0, &dates.1);
                            if let Err(error) = &bounds {
                                ui.colored_label(t.accent_red, error);
                            }
                            if ui.add_enabled(bounds.as_ref().is_ok_and(|bounds| !bounds.is_empty()), egui::Button::new("Apply date range")).clicked()
                                && let Ok(bounds) = bounds
                            {
                                edited |= state.set_date_bounds(field, bounds);
                                ui.ctx().data_mut(|data| data.remove::<(String, String)>(id));
                                ui.close();
                            } else {
                                ui.ctx().data_mut(|data| data.insert_temp(id, dates));
                            }
                        });
                        }
                        ui.menu_button("Disk usage", |ui| {
                            if ui.button("Any disk usage").clicked() {
                                edited |= state.set_search_allocated(None);
                                ui.close();
                            }
                            let id = ui.id().with("allocated-size");
                            let mut custom = ui.ctx().data(|data| data.get_temp::<String>(id)).unwrap_or_default();
                            ui.add(egui::TextEdit::singleline(&mut custom).hint_text("e.g. >=100MiB"));
                            let parsed = crate::query::parse_allocated(custom.trim());
                            if let Err(error) = &parsed
                                && !custom.trim().is_empty()
                            {
                                ui.colored_label(t.accent_red, *error);
                            }
                            if ui.add_enabled(parsed.is_ok(), egui::Button::new("Apply disk usage")).clicked()
                                && let Ok(bounds) = parsed
                            {
                                edited |= state.set_search_allocated(bounds);
                                ui.ctx().data_mut(|data| data.remove::<String>(id));
                                ui.close();
                            } else {
                                ui.ctx().data_mut(|data| data.insert_temp(id, custom));
                            }
                        });
                        ui.menu_button("Entry type", |ui| {
                            use crate::query::Predicate;

                            let Ok(query) = state.build_query() else {
                                ui.label("Fix the query before changing entry types");
                                return;
                            };
                            let mut kinds = query.predicates.iter().find_map(|predicate| {
                                if let Predicate::TypesAny(kinds) = predicate {
                                    Some(kinds.clone())
                                } else {
                                    None
                                }
                            }).unwrap_or_default();
                            ui.label("Match any checked type");
                            let mut changed = false;
                            for &(label, kind) in ENTRY_TYPE_CHOICES {
                                let mut checked = kinds.contains(&kind) || query.predicates.contains(&kind.predicate());
                                if ui.checkbox(&mut checked, label).changed() {
                                    changed = true;
                                    if checked && !kinds.contains(&kind) {
                                        kinds.push(kind);
                                    } else if !checked {
                                        kinds.retain(|value| *value != kind);
                                    }
                                } else if checked && !kinds.contains(&kind) {
                                    kinds.push(kind);
                                }
                            }
                            if ui.button("Any type").clicked() {
                                kinds.clear();
                                changed = true;
                                ui.close();
                            }
                            if changed {
                                edited |= state.set_search_types(kinds);
                            }
                        });
                        ui.menu_button("Match case", |ui| {
                            for (label, sensitive) in [
                                ("Case insensitive", Some(false)),
                                ("Case sensitive", Some(true)),
                                ("Smart case", None),
                            ] {
                                if ui.button(label).clicked() {
                                    edited |= state.set_search_case(sensitive);
                                    ui.close();
                                }
                            }
                        });
                        ui.menu_button("Hidden files", |ui| {
                            use crate::query::HiddenMode;

                            for (label, mode) in [
                                ("Include hidden files", HiddenMode::Include),
                                ("Skip hidden files", HiddenMode::Exclude),
                                ("Only hidden files", HiddenMode::Only),
                            ] {
                                if ui.button(label).clicked() {
                                    edited |= state.set_search_hidden(mode);
                                    ui.close();
                                }
                            }
                        });
                        ui.menu_button("Ignore rules", |ui| {
                            use crate::query::Predicate;
                            for (label, condition) in [
                                ("Respect Git ignore rules", Some(Predicate::GitIgnore(true))),
                                ("Respect .gitignore, .ignore, .fdignore and .rgignore", Some(Predicate::IgnoreFiles(true))),
                                ("Disable default ignore sources", None),
                            ] {
                                if ui.button(label).clicked() {
                                    edited |= state.set_search_ignore(condition);
                                    ui.close();
                                }
                            }
                            ui.separator();
                            if let Ok(query) = state.build_query() {
                                let mut bypass = query.predicates.iter().rev().find_map(|predicate| match predicate {
                                    Predicate::BypassIgnoreFiles(enabled) => Some(*enabled),
                                    _ => None,
                                }).unwrap_or(false);
                                if ui.checkbox(&mut bypass, "Bypass all ignore files")
                                    .on_hover_text("Keep the configured rules for later. Explicit search masks still apply.")
                                    .changed()
                                {
                                    edited |= state.set_ignore_bypass(bypass);
                                }
                                for (scope, label) in [
                                    (crate::query::IgnoreFileScope::Automatic, "Use automatic ignore files"),
                                    (crate::query::IgnoreFileScope::Custom, "Use custom ignore files"),
                                ] {
                                    let mut enabled = query.predicates.iter().rev().find_map(|predicate| match predicate {
                                        Predicate::IgnoreFileScope(found, enabled) if *found == scope => Some(*enabled),
                                        _ => None,
                                    }).unwrap_or(true);
                                    if ui.add_enabled(!bypass, egui::Checkbox::new(&mut enabled, label)).changed() {
                                        edited |= state.set_ignore_file_scope(scope, enabled);
                                    }
                                }
                                for (source, filename) in [
                                    (crate::query::LocalIgnoreSource::Dot, ".ignore"),
                                    (crate::query::LocalIgnoreSource::Fd, ".fdignore"),
                                    (crate::query::LocalIgnoreSource::Rg, ".rgignore"),
                                ] {
                                    let current = query.predicates.iter().rev().find_map(|predicate| match predicate {
                                        Predicate::LocalIgnore(found, enabled) if *found == source => Some(*enabled),
                                        _ => None,
                                    });
                                    ui.menu_button(filename, |ui| {
                                        for (value, label) in [
                                            (None, "Follow default ignore setting"),
                                            (Some(true), "Use this rule file"),
                                            (Some(false), "Skip this rule file"),
                                        ] {
                                            if ui.selectable_label(current == value, label).clicked() {
                                                edited |= state.set_local_ignore_source(source, value);
                                                ui.close();
                                            }
                                        }
                                    });
                                }
                                let mut parent_rules = query.predicates.iter().rev().find_map(|predicate| {
                                    match predicate {
                                        Predicate::IgnoreParents(enabled) => Some(*enabled),
                                        _ => None,
                                    }
                                }).unwrap_or(false);
                                if ui.checkbox(&mut parent_rules, "Include ignore files in parent folders")
                                    .on_hover_text("Apply enabled ignore files above the search folder.")
                                    .changed()
                                {
                                    edited |= state.set_parent_ignore(parent_rules);
                                }
                                let mut require_git = query.predicates.iter().rev().find_map(|predicate| {
                                    match predicate {
                                        Predicate::GitRequiredForIgnore(enabled) => Some(*enabled),
                                        _ => None,
                                    }
                                }).unwrap_or(false);
                                if ui.checkbox(&mut require_git, "Use .gitignore only inside Git repositories").changed() {
                                    edited |= state.set_git_required_for_ignore(require_git);
                                }
                                let repository_exclude = query.predicates.iter().rev().find_map(|predicate| {
                                    match predicate {
                                        Predicate::GitRepositoryExclude(enabled) => Some(*enabled),
                                        _ => None,
                                    }
                                });
                                ui.menu_button("Repository exclude file", |ui| {
                                    for (setting, label) in [
                                        (None, "Follow Git ignore setting"),
                                        (Some(true), "Include .git/info/exclude"),
                                        (Some(false), "Skip .git/info/exclude"),
                                    ] {
                                        if ui.selectable_label(repository_exclude == setting, label).clicked() {
                                            edited |= state.set_git_repository_exclude(setting);
                                            ui.close();
                                        }
                                    }
                                });
                                let mut global_git = query.predicates.iter().rev().find_map(|predicate| {
                                    match predicate {
                                        Predicate::GitGlobalIgnore(enabled) => Some(*enabled),
                                        _ => None,
                                    }
                                }).unwrap_or(false);
                                if ui.checkbox(&mut global_git, "Include global Git ignore rules")
                                    .on_hover_text("Use Git's global excludes file. Local and custom rules take precedence.")
                                    .changed()
                                {
                                    edited |= state.set_global_git_ignore(global_git);
                                }
                                let mut ignore_case = query.predicates.iter().rev().find_map(|predicate| {
                                    match predicate {
                                        Predicate::IgnoreRulesCaseInsensitive(enabled) => Some(*enabled),
                                        _ => None,
                                    }
                                }).unwrap_or(false);
                                if ui.checkbox(&mut ignore_case, "Ignore case in ignore files")
                                    .on_hover_text("Applies to automatic and custom ignore rules, independently of search terms.")
                                    .changed()
                                {
                                    edited |= state.set_ignore_rules_case_insensitive(ignore_case);
                                }
                            }
                            ui.menu_button("Custom ignore files", |ui| {
                                let id = ui.id().with(("custom-ignore-files", &state.root, &state.expression));
                                let current = match state.custom_ignore_files_text() {
                                    Ok(text) => text,
                                    Err(error) => {
                                        ui.colored_label(t.accent_red, error);
                                        return;
                                    }
                                };
                                type Draft = (String, Option<String>);
                                let mut draft = ui.ctx().data(|data| data.get_temp::<Draft>(id))
                                    .unwrap_or((current, None));
                                let label = ui.label("One rule file path per line");
                                let input = ui.add(egui::TextEdit::multiline(&mut draft.0)
                                    .desired_rows(3).hint_text("config/search.ignore"))
                                    .labelled_by(label.id);
                                if input.changed() {
                                    draft.1 = None;
                                }
                                if ui.button("Apply ignore files")
                                    .on_hover_text("Rules use .gitignore syntax and are relative to the search folder. Clear the list to remove the custom files.")
                                    .clicked()
                                {
                                    match state.set_custom_ignore_files(&draft.0) {
                                        Ok(changed) => {
                                            edited |= changed;
                                            ui.ctx().data_mut(|data| data.remove::<Draft>(id));
                                            ui.close();
                                            return;
                                        }
                                        Err(error) => draft.1 = Some(error),
                                    }
                                }
                                if let Some(error) = &draft.1 {
                                    ui.colored_label(t.accent_red, error);
                                }
                                if input.changed() || draft.1.is_some() {
                                    ui.ctx().data_mut(|data| data.insert_temp(id, draft));
                                }
                            });
                        }).response.on_hover_text("Use local ignore files and Git repository excludes for live or indexed searches.");
                        ui.menu_button("Archives", |ui| {
                            for (label, enabled) in [
                                ("Search inside archives", true),
                                ("Skip archive contents", false),
                            ] {
                                if ui.button(label).clicked() {
                                    edited |= state.set_search_archives(enabled);
                                    ui.close();
                                }
                            }
                        });
                        if let Ok(query) = state.build_query() {
                            let mut include_binary = query.predicates.contains(&crate::query::Predicate::SearchBinaryAsText);
                            if ui.checkbox(&mut include_binary, "Search binary files as text")
                                .on_hover_text("Use a live scan, including archive members. Search size limits still apply.")
                                .changed()
                            {
                                edited |= state.set_search_binary_as_text(include_binary);
                            }
                        }
                        ui.menu_button("Content encoding", |ui| {
                            use crate::search_text::SearchEncoding;
                            let current = state.build_query().ok().map(|query| query.search_encoding());
                            for encoding in [SearchEncoding::Auto, SearchEncoding::Utf8KeepBom, SearchEncoding::Utf16Le,
                                SearchEncoding::Utf16Be, SearchEncoding::Windows1251, SearchEncoding::Windows1252]
                            {
                                let label = if encoding == SearchEncoding::Utf8KeepBom {
                                    "UTF-8 (keep BOM)"
                                } else {
                                    encoding.label()
                                };
                                if ui.selectable_label(current == Some(encoding), label).clicked() {
                                    edited |= state.set_search_encoding(encoding);
                                    ui.close();
                                }
                            }
                            let id = ui.id().with("custom-content-encoding");
                            let mut label = ui.ctx().data(|data| data.get_temp::<String>(id))
                                .or_else(|| current.and_then(|encoding| match encoding {
                                    SearchEncoding::Other(_) => Some(encoding.label().to_owned()),
                                    _ => None,
                                })).unwrap_or_default();
                            let field = ui.label("Other encoding");
                            let input = ui.add(egui::TextEdit::singleline(&mut label)
                                .char_limit(80).hint_text("Shift_JIS, KOI8-R, GB18030"))
                                .labelled_by(field.id);
                            let parsed = SearchEncoding::parse(&label);
                            if !label.trim().is_empty() && parsed.is_none() {
                                ui.colored_label(t.accent_red, "Unknown encoding");
                            }
                            let enter = input.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                            if (ui.add_enabled(parsed.is_some(), egui::Button::new("Apply encoding")).clicked() || enter)
                                && let Some(encoding) = parsed
                            {
                                edited |= state.set_search_encoding(encoding);
                                ui.close();
                            }
                            ui.ctx().data_mut(|data| data.insert_temp(id, label));
                        }).response.on_hover_text("A forced encoding uses a live scan of files and archive members.");
                        if let Ok(query) = state.build_query() {
                            let mut list = query.predicates.contains(&crate::query::Predicate::ListMatchOccurrences);
                            if ui.checkbox(&mut list, "List literal and regex matches")
                                .on_hover_text("Show matching text and its location in each result’s match details.")
                                .changed()
                            {
                                edited |= state.set_list_match_occurrences(list);
                            }
                        }
                        ui.menu_button("Match context", |ui| {
                            for (label, count) in [
                                ("Matching line only", 0),
                                ("1 line around the match", 1),
                                ("2 lines around the match", 2),
                                ("5 lines around the match", 5),
                            ] {
                                if ui.button(label).clicked() {
                                    edited |= state.set_match_context(count);
                                    ui.close();
                                }
                            }
                            ui.separator();
                            for (label, before) in [("Lines before", true), ("Lines after", false)] {
                                ui.menu_button(label, |ui| {
                                    if ui.button("Use shared setting").clicked() {
                                        edited |= state.set_match_context_side(before, None);
                                        ui.close();
                                    }
                                    for count in 0..=crate::query::MAX_MATCH_CONTEXT_LINES {
                                        if ui.button(count.to_string()).clicked() {
                                            edited |= state.set_match_context_side(before, Some(count));
                                            ui.close();
                                        }
                                    }
                                });
                            }
                        }).response.on_hover_text("Set context for both sides or use context-before:N and context-after:N for separate counts.");
                        ui.menu_button("Stop after", |ui| {
                            for (label, count) in [
                                ("First match", Some(1)),
                                ("First 10 matches", Some(10)),
                                ("First 100 matches", Some(100)),
                                ("No early stop", None),
                            ] {
                                if ui.button(label).clicked() {
                                    edited |= state.set_stop_after(count);
                                    ui.close();
                                }
                            }
                        }).response.on_hover_text("Stop the search as soon as it finds this many matches. Use stop-after:N for a custom count.");
                        ui.add(
                            egui::DragValue::new(&mut state.result_limit)
                                .range(1..=crate::search::DEFAULT_RESULT_CAP)
                                .prefix("Max results: "),
                        )
                        .on_hover_text("Maximum number of matches to retain on the next search. Results are sorted after collection.");
                    });

                    ui.horizontal_wrapped(|ui| {
                        let toggle = ui.checkbox(&mut state.use_archive_password, "ZIP password for next search");
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("find-password-toggle"), toggle.rect));
                        if toggle.changed() {
                            state.pending_rerun = false;
                            if !state.use_archive_password { state.archive_password = zeroize::Zeroizing::new(String::new()); }
                        }
                        if state.use_archive_password {
                            let mut output = egui::TextEdit::singleline(&mut *state.archive_password)
                                .id_salt("find-archive-password").password(true).desired_width(180.0)
                                .hint_text("For this search only").show(ui);
                            #[cfg(feature = "visual-qa")]
                            ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("find-password-input"), (output.response.rect, output.response.id)));
                            output.state.clear_undoer();
                            output.state.store(ui.ctx(), output.response.id);
                            ui.label("Press Search to use it");
                        }
                    }).response.on_hover_text("One password for encrypted ZIP/ZIPX content in this search. Empty passwords are allowed. Cleared on launch or close; never saved in history or the content index. Automatic search is paused while enabled.");

                    if let Ok(query) = state.build_query()
                        && !query.predicates.is_empty()
                    {
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            for (index, chip) in query.chips().iter().enumerate() {
                                let chip_response = ui
                                    .add(
                                        egui::Button::new(format!("{chip}  x"))
                                            .fill(t.bg_card)
                                            .corner_radius(CornerRadius::same(2)),
                                    )
                                    .on_hover_text("Remove filter");
                                chip_response.widget_info(|| {
                                    egui::WidgetInfo::labeled(
                                        egui::WidgetType::Button,
                                        true,
                                        format!("Remove filter {chip}"),
                                    )
                                });
                                if chip_response.clicked() {
                                    remove_predicate = Some(index);
                                }
                            }
                        });
                    }

                    if state.history_open {
                        ui.add_space(6.0);
                        ui.separator();
                        ui.add(egui::TextEdit::singleline(&mut state.history_filter)
                            .hint_text("Filter searches by query or folder"));
                        let matcher = crate::name_filter::NameMatcher::new(&state.history_filter, false);
                        let matching: Vec<_> = history.iter().filter(|entry| {
                            matcher.is_match(&entry.expression) || matcher.is_match(&entry.root.to_string_lossy())
                        }).collect();
                        egui::ScrollArea::vertical()
                            .id_salt("search-history")
                            .max_height(130.0)
                            .show(ui, |ui| {
                                if history.is_empty() {
                                    ui.label(
                                        egui::RichText::new("No completed searches")
                                            .size(11.0)
                                            .color(t.text_muted),
                                    );
                                }
                                if !history.is_empty() && matching.is_empty() {
                                    ui.label("No matching searches");
                                }
                                for entry in matching {
                                    let label = history_row_label(entry);
                                    let response =
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(&label)
                                                    .size(11.0)
                                                    .color(t.text_secondary),
                                            )
                                            .sense(Sense::click()),
                                        )
                                        .on_hover_text(
                                            format!("Replay in {}", entry.root.display()),
                                        );
                                    response.widget_info(|| {
                                        egui::WidgetInfo::labeled(
                                            egui::WidgetType::Button,
                                            true,
                                            format!("Replay search {label}"),
                                        )
                                    });
                                    if response.clicked() {
                                        replay = Some(entry.clone());
                                    }
                                    response.context_menu(|ui| {
                                        if entry.root != state.root
                                            && ui.button("Repeat in current search folder")
                                                .on_hover_text(state.root.display().to_string())
                                                .clicked()
                                        {
                                            let mut entry = entry.clone();
                                            entry.root = state.root.clone();
                                            replay = Some(entry);
                                            ui.close();
                                        }
                                        if ui.button("Edit query before searching").clicked() {
                                            replay = Some(entry.clone());
                                            edit_history_only = true;
                                            ui.close();
                                            ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                        }
                                    });
                                }
                            });
                        ui.separator();
                    }

                    if state.index_details_open {
                        let index_actions = index_panel::index_details_ui(ui, state, t, &index_status);
                        index_rebuild |= index_actions.rebuild;
                        index_apply_exclusions |= index_actions.apply_exclusions;
                    }

                    ui.add_space(6.0);
                    let clock = SystemTime::now();
                    ui.horizontal_wrapped(|ui| {
                        let status = if state.searching() {
                            format!(
                                "{}  |  Scanning {} items  |  {} matches",
                                state.search_source,
                                state.scanned,
                                state.results.len()
                            )
                        } else if state.ran {
                            format!(
                                "{}  |  {} results from {} items  |  {} ms{}",
                                state.search_source,
                                state.results.len(),
                                state.scanned,
                                state.elapsed.as_millis(),
                                if state.stopped_early { "  |  stopped at match limit" } else if state.truncated { "  |  capped" } else { "" }
                            )
                        } else {
                            "Ready".to_string()
                        };
                        let status =
                            ui.label(egui::RichText::new(status).size(11.0).color(t.text_muted));
                        // Announce progress and the finished count.
                        ui.ctx().accesskit_node_builder(status.id, |node| {
                            node.set_role(egui::accesskit::Role::Status);
                            node.set_live(egui::accesskit::Live::Polite);
                        });
                        if state.truncated
                            && !state.stopped_early
                            && !state.searching()
                            && state.results.len() < crate::search::DEFAULT_RESULT_CAP
                            && ui.button(format!("Search again with {} limit", crate::search::DEFAULT_RESULT_CAP))
                                .on_hover_text("Run the current search settings again with the maximum result limit")
                                .clicked()
                        {
                            state.result_limit = crate::search::DEFAULT_RESULT_CAP;
                            run_now = true;
                        }
                        if let Some((expression, _, _)) = &state.last_query
                            && !expression.is_empty()
                            && ui.button("Copy applied query")
                                .on_hover_text("Copy the query that produced these results")
                                .clicked()
                        {
                            copy_applied_query = Some(expression.clone());
                        }
                        if !state.auto_search && state.search_draft_differs() {
                            let result_root = state.result_root();
                            if result_root != state.root {
                                ui.label(format!("Results from {}", result_root.display()));
                            }
                            ui.label("Search settings changed");
                            restore_applied_search = ui.button("Restore applied search").clicked();
                        }
                        if state.content_skipped > 0 {
                            ui.label(
                                egui::RichText::new(format!(
                                    "{} skipped",
                                    state.content_skipped
                                ))
                                .size(11.0)
                                .color(t.accent_warning),
                            ).on_hover_text("Unreadable paths, unavailable or binary content, or unknown metadata. Cached observations may require an index rebuild; a link target access or loop error does not prove it is missing.");
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Group by");
                        for pivot in crate::search::TimePivot::ALL {
                            let response=ui.selectable_label(state.result_group == crate::search_order::Group::None && state.time_pivot==pivot,pivot.label());
                            #[cfg(feature="visual-qa")]
                            ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("find-time-pivot",pivot.label())),response.rect));
                            if response.clicked(){state.set_time_pivot(pivot,clock);}
                        }
                        let groups = [
                            (crate::search_order::Group::Folder, "Containing folder"),
                            (crate::search_order::Group::Extension, "Extension"),
                            (crate::search_order::Group::MatchedText, "Matched text"),
                            (crate::search_order::Group::MatchLine, "First match line"),
                            (crate::search_order::Group::OwnerId, "Owner ID (UID)"),
                            (crate::search_order::Group::UnixGid, "Group ID (GID)"),
                            (crate::search_order::Group::Kind, "File kind"),
                            (crate::search_order::Group::Archive, "Archive"),
                            (crate::search_order::Group::ArchiveFolder, "Folder inside archive"),
                            (crate::search_order::Group::Size, "Listed size"),
                            (crate::search_order::Group::Allocated, "Allocated size"),
                            (crate::search_order::Group::NameInitial, "Name initial"),
                            (crate::search_order::Group::SameAsSort, "Same as sort"),
                        ];
                        let selected = groups.iter()
                            .find(|(group, _)| *group == state.result_group)
                            .map_or("More grouping options", |(_, label)| *label);
                        egui::ComboBox::from_id_salt("find-result-extra-group")
                            .selected_text(selected)
                            .show_ui(ui, |ui| {
                                for (group, label) in groups {
                                    let choice = ui.selectable_label(state.result_group == group, label);
                                    let choice = if group == crate::search_order::Group::SameAsSort {
                                        choice.on_hover_text("Group automatically when sorting by name, containing folder, extension, file kind, size, allocation, match position, or a date. Other sort fields show an ungrouped list.")
                                    } else { choice };
                                    if choice.clicked() {
                                        state.set_result_grouping(crate::search::TimePivot::None, group, clock);
                                        ui.close();
                                        ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                    }
                                }
                            });
                    });
                    ui.horizontal_wrapped(|ui| {
                        let mut sort=state.result_sort;
                        ui.label("Sort by");
                        let picker=egui::ComboBox::from_id_salt("find-result-sort").width(180.0).height(320.0).selected_text(sort.field.label()).show_ui(ui,|ui| {
                            for field in crate::search_order::Field::ALL {
                                let choice=ui.selectable_value(&mut sort.field,field,field.label());
                                #[cfg(feature="visual-qa")]
                                ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("find-result-sort-choice",field.label())),choice.rect));
                                if choice.clicked() {
                                    ui.close();
                                    ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                }
                            }
                        });
                        #[cfg(feature="visual-qa")]
                        ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new("find-result-sort-picker"),picker.response.rect));
                        picker.response.on_hover_text("Sort retained rows within each group. Name uses natural folded ordering; paths and containing folders use native lexical order. For archive members, the containing folder is the archive’s location. Unknown observations remain last. No rescan or metadata reads.");
                        let _reverse=ui.checkbox(&mut sort.descending,"Descending");
                        #[cfg(feature="visual-qa")]
                        ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new("find-result-sort-descending"),_reverse.rect));
                        if sort!=state.result_sort {state.set_result_sort(sort,clock);}
                        let mut show_folders = state.result_folders_visible();
                        if ui.checkbox(&mut show_folders, "Show containing folders").changed() {
                            state.show_result_folders = Some(show_folders);
                        }
                        let (group, pivot) = state.result_group.resolve(state.time_pivot, state.result_sort.field);
                        if group != crate::search_order::Group::None || pivot != crate::search::TimePivot::None {
                            let mut group_sort = state.result_group_sort;
                            egui::ComboBox::from_id_salt("find-group-sort")
                                .selected_text(format!("Group order: {}", group_sort.label()))
                                .show_ui(ui, |ui| {
                                    for value in crate::search_order::GroupSort::ALL {
                                        ui.selectable_value(&mut group_sort, value, value.label());
                                    }
                                }).response.on_hover_text("Order visible groups by their totals. Groups without allocation data go last when sorting by allocated size.");
                            state.set_result_group_sort(group_sort, clock);
                            ui.add_enabled_ui(state.visible_result_count() > 0, |ui| {
                                ui.menu_button("Copy group summary", |ui| {
                                    for (label, format, selected_only) in [
                                        ("Visible (TSV)", state::GroupSummaryFormat::Tsv, false),
                                        ("Visible (JSON)", state::GroupSummaryFormat::Json, false),
                                        ("Selected (TSV)", state::GroupSummaryFormat::Tsv, true),
                                        ("Selected (JSON)", state::GroupSummaryFormat::Json, true),
                                    ] {
                                        if ui.add_enabled(!selected_only || state.visible_selected_result_count() > 0, egui::Button::new(label)).clicked() {
                                            result_actions.copy_group_summary = Some(state.result_group_summary(clock, format, selected_only));
                                            ui.close();
                                            ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                        }
                                    }
                                });
                            });
                            for (label, shortcut, forward) in [
                                ("Previous group", "Alt+Page Up", false),
                                ("Next group", "Alt+Page Down", true),
                            ] {
                                if ui.add_enabled(state.visible_result_count() > 0, egui::Button::new(label).small())
                                    .on_hover_text(shortcut).clicked()
                                {
                                    state.jump_to_adjacent_result_group(clock, forward);
                                    ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                }
                            }
                            let jump = ui.add_enabled(state.visible_result_count() > 0, egui::Button::new("Jump to group"));
                            let filter_id = jump.id.with("group-filter");
                            let selection_id = jump.id.with("group-selection");
                            if jump.clicked() {
                                ui.ctx().data_mut(|data| {
                                    data.remove::<String>(filter_id);
                                    data.remove::<usize>(selection_id);
                                });
                            }
                            egui::Popup::menu(&jump).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                                .show(|ui| {
                                    ui.set_width(290.0);
                                    let mut filter = ui.ctx().data(|data| data.get_temp::<String>(filter_id)).unwrap_or_default();
                                    let (movement, submit) = if ui.memory(|memory| memory.has_focus(filter_id)) {
                                        ui.input_mut(|input| {
                                            let down = input.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown);
                                            let up = input.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp);
                                            (down as isize - up as isize, input.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
                                        })
                                    } else {
                                        (0, false)
                                    };
                                    let search = ui.add(egui::TextEdit::singleline(&mut filter)
                                        .id(filter_id)
                                        .hint_text("Filter group names").char_limit(128));
                                    if jump.clicked() {
                                        search.request_focus();
                                    }
                                    if search.changed() {
                                        ui.ctx().data_mut(|data| data.insert_temp(filter_id, filter.clone()));
                                    }
                                    let filter = filter.trim().to_lowercase();
                                    let groups: Vec<_> = state.result_group_starts(clock).into_iter()
                                        .filter(|(_, label)| filter.is_empty() || label.to_lowercase().contains(&filter))
                                        .collect();
                                    if groups.is_empty() {
                                        ui.weak("No matching groups");
                                    }
                                    let selected = if search.changed() { 0 } else {
                                        ui.ctx().data(|data| data.get_temp::<usize>(selection_id)).unwrap_or_default()
                                    }.saturating_add_signed(movement).min(groups.len().saturating_sub(1));
                                    ui.ctx().data_mut(|data| data.insert_temp(selection_id, selected));
                                    if movement != 0 {
                                        search.request_focus();
                                        ui.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
                                    }
                                    let mut scroll = egui::ScrollArea::vertical().max_height(250.0);
                                    if movement != 0 || search.changed() {
                                        scroll = scroll.vertical_scroll_offset(selected as f32 * (21.0 + ui.spacing().item_spacing.y));
                                    }
                                    let mut chosen = submit.then(|| groups.get(selected).map(|(row, _)| *row)).flatten();
                                    scroll
                                        .show_rows(ui, 21.0, groups.len(), |ui, rows| {
                                            for index in rows {
                                                let (row, label) = &groups[index];
                                                let display = crate::display_name::visible_controls(label);
                                                if ui.add(egui::Button::new(display.as_ref()).selected(index == selected).truncate()).on_hover_text(display.as_ref()).clicked() {
                                                    chosen = Some(*row);
                                                }
                                            }
                                        });
                                    if let Some(row) = chosen {
                                        state.highlighted_result = Some(row);
                                        state.highlight_scroll_pending = true;
                                        ui.close();
                                        ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                    }
                                });
                        }
                    });
                    for error in [&state.archive_error, &state.ignore_error].into_iter().flatten() {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(error)
                                    .size(11.0)
                                    .color(t.accent_warning),
                            )
                            .truncate(),
                        )
                        .on_hover_text(error);
                    }
                    if !state.ignored_path_examples.is_empty() {
                        ui.collapsing("Examples of paths skipped by ignore rules", |ui| {
                            for example in &state.ignored_path_examples {
                                ui.horizontal(|ui| {
                                    if ui.small_button("Reveal rule file")
                                        .on_hover_text("Show the ignore file in a background tab.")
                                        .clicked()
                                    {
                                        reveal_ignore_file = Some(example.rule_file.path.clone());
                                    }
                                    if let Some(line) = example.rule_line
                                        && ui.small_button("Preview rule")
                                            .on_hover_text("Open the text preview at this rule and close Find.")
                                            .clicked()
                                    {
                                        result_actions.preview_match = Some((example.rule_file.clone(), line));
                                    }
                                    if ui.small_button("Copy rule location").clicked() {
                                        copy_ignore_location = Some(example.rule_location());
                                    }
                                    let description = example.description();
                                    ui.add(egui::Label::new(&description).truncate()).on_hover_text(description);
                                });
                            }
                        });
                    }
                    let errors = &state.filesystem_errors;
                    if errors.count > 0 {
                        ui.collapsing(format!("File system errors ({})", errors.count), |ui| {
                            ui.horizontal_wrapped(|ui| {
                                if ui.small_button("Copy error report").clicked() {
                                    copy_filesystem_errors = Some(errors.report_text());
                                }
                                ui.menu_button("Save error report…", |ui| {
                                    let root = state.last_query.as_ref().map(|(_, _, root)| root.as_path());
                                    let id = ui.id().with("error-report-path");
                                    let mut input = ui.ctx().data(|data| data.get_temp::<String>(id))
                                        .unwrap_or_default();
                                    ui.add(egui::TextEdit::singleline(&mut input)
                                        .hint_text("search-errors.txt"));
                                    ui.small("Use a filename in the searched folder or an absolute path.");
                                    let automatic = input.is_empty();
                                    let name = if automatic { "search-errors.txt" } else { &input };
                                    let path = export::destination(name, root);
                                    let can_save = path.is_some()
                                        && self.find_export_receiver.is_none()
                                        && save_results.is_none();
                                    if ui.add_enabled(can_save, egui::Button::new("Save")).clicked()
                                        && let Some(path) = path
                                    {
                                        save_results = Some((
                                            path,
                                            errors.report_text().into_bytes(),
                                            errors.examples.len(),
                                            automatic,
                                        ));
                                        ui.close();
                                    }
                                    ui.ctx().data_mut(|data| data.insert_temp(id, input));
                                });
                            });
                            for error in &errors.examples {
                                ui.add(egui::Label::new(
                                    egui::RichText::new(error).size(11.0).color(t.accent_warning),
                                ).truncate()).on_hover_text(error);
                            }
                            let remaining = errors.remaining();
                            if remaining > 0 {
                                ui.small(format!("{remaining} additional errors"));
                            }
                        });
                    }
                    if let Some(error) = &state.error {
                        ui.label(egui::RichText::new(error).size(11.0).color(t.accent_red));
                    }
                    if let Some(error) = &state.result_action_error {
                        ui.label(egui::RichText::new(error).size(11.0).color(t.accent_red));
                    }
                    ui.add_space(4.0);
                    ui.separator();

                    ui.horizontal_wrapped(|ui| {
                        let select_all = ui.add_enabled(state.visible_result_count() > 0,
                            egui::Button::new("Select all visible").small());
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("find-select-all-visible"), select_all.rect));
                        if select_all.clicked() {
                            state.select_all_visible_results();
                            ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                        }
                        let invert = ui.add_enabled(state.visible_result_count() > 0,
                            egui::Button::new("Invert selection").small());
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("find-invert-selection"), invert.rect));
                        if invert.clicked() {
                            state.invert_visible_result_selection_for(crate::panel::SelectionTarget::Both);
                            ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                        }
                        ui.add_enabled_ui(state.visible_result_count() > 0, |ui| {
                            ui.menu_button("Selection by type", |ui| {
                                use results::GroupSelectionEdit;
                                use crate::panel::SelectionTarget;
                                for target in [SelectionTarget::Files, SelectionTarget::Folders] {
                                    for (verb, edit) in [
                                        ("Select", GroupSelectionEdit::Add),
                                        ("Deselect", GroupSelectionEdit::Remove),
                                        ("Invert", GroupSelectionEdit::Invert),
                                    ] {
                                        if ui.button(format!("{verb} {}", target.label().to_ascii_lowercase())).clicked() {
                                            state.edit_visible_result_selection_for(target, edit);
                                            ui.close();
                                            ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                        }
                                    }
                                }
                            });
                        });
                        ui.add_enabled_ui(state.visible_result_count() > 0, |ui| {
                            let response = ui.button("Selection by mask");
                            egui::Popup::menu(&response)
                                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                                .show(|ui| {
                                use results::GroupSelectionEdit;
                                use crate::panel::SelectionTarget;
                                use state::{ResultMaskField, ResultMaskMode};
                                let id = ui.id().with("result-selection-mask");
                                let (mut pattern, mut excluded, mut case_sensitive, mut target, mut field, mut mask_mode) = ui.ctx()
                                    .data(|data| data.get_temp::<(String, String, bool, SelectionTarget, ResultMaskField, ResultMaskMode)>(id))
                                    .unwrap_or_default();
                                let error_id = id.with("seed-error");
                                let name_id = id.with("preset-name");
                                let name_edit_id = id.with("preset-name-edit");
                                let mut preset_name = ui.ctx().data(|data| data.get_temp::<String>(name_id)).unwrap_or_default();
                                if !self.saved_result_masks.is_empty() {
                                    ui.collapsing("Saved masks", |ui| {
                                        ui.horizontal_wrapped(|ui| {
                                            for name in self.saved_result_masks.keys() {
                                                ui.selectable_value(&mut preset_name, name.clone(), name);
                                            }
                                        });
                                    });
                                }
                                ui.horizontal_wrapped(|ui| {
                                    ui.add(egui::TextEdit::singleline(&mut preset_name)
                                        .hint_text("Preset name").char_limit(RESULT_MASK_PRESET_NAME_LIMIT));
                                    if let Some(saved) = self.saved_result_masks.get(preset_name.trim()) {
                                        if ui.button("Load").clicked() {
                                            pattern.clone_from(&saved.included);
                                            excluded.clone_from(&saved.excluded);
                                            case_sensitive = saved.case_sensitive;
                                            target = saved.target;
                                            field = saved.field;
                                            mask_mode = saved.mode;
                                            ui.ctx().data_mut(|data| data.remove::<String>(error_id));
                                        }
                                        use state::ResultMaskPresetAction::{EditSelection, FilterResults};
                                        for (label, action) in [
                                            ("Select with preset", EditSelection(GroupSelectionEdit::Add)),
                                            ("Deselect with preset", EditSelection(GroupSelectionEdit::Remove)),
                                            ("Invert with preset", EditSelection(GroupSelectionEdit::Invert)),
                                            ("Hide preset matches", FilterResults { keep_matches: false }),
                                            ("Show only preset matches", FilterResults { keep_matches: true }),
                                        ] {
                                            if !ui.button(label)
                                                .on_hover_text("Apply to visible matches without replacing the mask in the editor.")
                                                .clicked()
                                            {
                                                continue;
                                            }
                                            match state.apply_result_mask_preset(saved, action) {
                                                Ok(()) => {
                                                    ui.ctx().data_mut(|data| data.remove::<String>(error_id));
                                                    ui.close();
                                                    ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                                }
                                                Err(error) => {
                                                    ui.ctx().data_mut(|data| data.insert_temp(error_id, error));
                                                }
                                            }
                                        }
                                        if ui.button("Forget").clicked() {
                                            self.saved_result_masks.remove(preset_name.trim());
                                            result_mask_preset_changed = true;
                                        }
                                        for (label, duplicate) in [("Rename…", false), ("Duplicate…", true)] {
                                            if ui.add_enabled(
                                                !duplicate || self.saved_result_masks.len() < RESULT_MASK_PRESET_LIMIT,
                                                egui::Button::new(label),
                                            )
                                                .on_disabled_hover_text("The saved mask list is full.")
                                                .clicked()
                                            {
                                                let original = preset_name.trim().to_owned();
                                                let draft = if duplicate { String::new() } else { original.clone() };
                                                ui.ctx().data_mut(|data| {
                                                    data.insert_temp(name_edit_id, (original, draft, duplicate));
                                                });
                                            }
                                        }
                                    }
                                });
                                if let Some((original, mut draft, duplicate)) = ui.ctx()
                                    .data(|data| data.get_temp::<(String, String, bool)>(name_edit_id))
                                    && original == preset_name.trim()
                                    && self.saved_result_masks.contains_key(&original)
                                {
                                    let mut done = false;
                                    ui.horizontal_wrapped(|ui| {
                                        ui.add(egui::TextEdit::singleline(&mut draft)
                                            .hint_text("New preset name")
                                            .char_limit(RESULT_MASK_PRESET_NAME_LIMIT));
                                        let name = draft.trim();
                                        let available = !name.is_empty()
                                            && !self.saved_result_masks.contains_key(name)
                                            && (!duplicate || self.saved_result_masks.len() < RESULT_MASK_PRESET_LIMIT);
                                        let label = if duplicate { "Duplicate preset" } else { "Rename preset" };
                                        if ui.add_enabled(available, egui::Button::new(label))
                                            .clicked()
                                        {
                                            let preset = if duplicate {
                                                self.saved_result_masks.get(&original).cloned()
                                            } else {
                                                self.saved_result_masks.remove(&original)
                                            };
                                            if let Some(preset) = preset {
                                                self.saved_result_masks.insert(name.to_owned(), preset);
                                                preset_name = name.to_owned();
                                                result_mask_preset_changed = true;
                                                done = true;
                                            }
                                        }
                                        done |= ui.button("Cancel").clicked();
                                    });
                                    ui.ctx().data_mut(|data| {
                                        if done {
                                            data.remove::<(String, String, bool)>(name_edit_id);
                                        } else {
                                            data.insert_temp(name_edit_id, (original, draft, duplicate));
                                        }
                                    });
                                } else {
                                    ui.ctx().data_mut(|data| data.remove::<(String, String, bool)>(name_edit_id));
                                }
                                ui.ctx().data_mut(|data| data.insert_temp(name_id, preset_name.clone()));
                                ui.horizontal_wrapped(|ui| {
                                    let has_selection = state.visible_selected_result_count() > 0;
                                    for (label, source) in [
                                        ("Use selected names", ResultMaskField::Name),
                                        ("Use selected full paths", ResultMaskField::FullPath),
                                        ("Use selected relative paths", ResultMaskField::RelativePath),
                                        ("Use selected matched text", ResultMaskField::MatchedText),
                                    ] {
                                        let enabled = has_selection && (source != ResultMaskField::RelativePath || state.last_query.is_some());
                                        if ui.add_enabled(enabled, egui::Button::new(label))
                                            .on_hover_text("Replace the masks with exact values from visible selected results and clear exclusions.")
                                            .clicked()
                                        {
                                            match state.selected_result_mask_text(clock, source) {
                                                Ok(text) => {
                                                    pattern = text;
                                                    excluded.clear();
                                                    case_sensitive = true;
                                                    target = SelectionTarget::Both;
                                                    field = source;
                                                    mask_mode = if source == ResultMaskField::MatchedText {
                                                        ResultMaskMode::Regex
                                                    } else {
                                                        ResultMaskMode::Exact
                                                    };
                                                    ui.ctx().data_mut(|data| data.remove::<String>(error_id));
                                                }
                                                Err(error) => {
                                                    ui.ctx().data_mut(|data| data.insert_temp(error_id, error.to_string()));
                                                }
                                            }
                                        }
                                    }
                                });
                                if let Some(error) = ui.ctx().data(|data| data.get_temp::<String>(error_id)) {
                                    ui.colored_label(t.accent_red, error);
                                }
                                ui.add(egui::TextEdit::multiline(&mut pattern)
                                    .hint_text(match field {
                                        ResultMaskField::Name => "One name mask per line",
                                        ResultMaskField::MatchedText => "One text mask per line",
                                        _ => "One path mask per line",
                                    })
                                    .desired_rows(3).char_limit(state::RESULT_MASK_TEXT_LIMIT));
                                ui.add(egui::TextEdit::multiline(&mut excluded)
                                    .hint_text("Exclude masks, one per line").desired_rows(2).char_limit(state::RESULT_MASK_TEXT_LIMIT));
                                ui.checkbox(&mut case_sensitive, "Match case");
                                ui.horizontal_wrapped(|ui| {
                                    ui.selectable_value(&mut mask_mode, ResultMaskMode::Glob, "Glob");
                                    ui.selectable_value(&mut mask_mode, ResultMaskMode::Regex, "Regex")
                                        .on_hover_text("Use ^ and $ to require a match across the entire field.");
                                    ui.selectable_value(&mut mask_mode, ResultMaskMode::Exact, "Exact")
                                        .on_hover_text("Match the entire field. Treat pattern symbols as text.");
                                });

                                ui.horizontal_wrapped(|ui| {
                                    ui.selectable_value(&mut field, ResultMaskField::Name, "Name");
                                    ui.selectable_value(&mut field, ResultMaskField::MatchedText, "Matched text")
                                        .on_hover_text("Filter the first retained text match in each loaded result.");
                                    ui.selectable_value(&mut field, ResultMaskField::FullPath, "Full path")
                                        .on_hover_text("Use ** to cross folder separators. Non-UTF-8 paths are skipped.");
                                    ui.add_enabled_ui(state.last_query.is_some(), |ui| {
                                        ui.selectable_value(&mut field, ResultMaskField::RelativePath, "Relative path")
                                            .on_hover_text("Relative to the folder used for the displayed search.");
                                    });
                                });
                                ui.horizontal_wrapped(|ui| {
                                    for value in [SelectionTarget::Both, SelectionTarget::Files, SelectionTarget::Folders] {
                                        ui.selectable_value(&mut target, value, value.label());
                                    }
                                });
                                let masks = ResultMaskPreset::compile_mask_lists(
                                    &pattern, &excluded, case_sensitive, mask_mode,
                                );
                                if let Err(error) = &masks {
                                    ui.colored_label(t.accent_red, error);
                                }
                                let name = preset_name.trim();
                                let update_preset = self.saved_result_masks.contains_key(name);
                                if ui.add_enabled(
                                    !name.is_empty()
                                        && (update_preset || self.saved_result_masks.len() < RESULT_MASK_PRESET_LIMIT)
                                        && masks.as_ref().is_ok_and(|(included, excluded)| !included.is_empty() || !excluded.is_empty()),
                                    egui::Button::new(if update_preset { "Update preset" } else { "Save preset" }),
                                )
                                    .on_hover_text("Save these masks and settings under the chosen name.")
                                    .clicked()
                                {
                                    let preset = ResultMaskPreset {
                                        included: pattern.clone(),
                                        excluded: excluded.clone(),
                                        case_sensitive,
                                        target,
                                        field,
                                        mode: mask_mode,
                                    };
                                    if preset.fits_editor() {
                                        self.saved_result_masks.insert(name.into(), preset);
                                        result_mask_preset_changed = true;
                                    }
                                }
                                let (matching, selected) = if let Ok((included, excluded)) = &masks
                                    && (!included.is_empty() || !excluded.is_empty())
                                {
                                    let counts = state.visible_result_mask_matches(included, excluded, target, field)
                                        .fold((0, 0), |(total, selected), location| {
                                            (total + 1, selected + usize::from(state.selected_results.contains(location)))
                                        });
                                    ui.small(format!("{} visible matches · {} selected", counts.0, counts.1));
                                    counts
                                } else {
                                    (0, 0)
                                };
                                ui.horizontal(|ui| {
                                    for (label, edit, enabled) in [
                                        ("Select", GroupSelectionEdit::Add, matching > selected),
                                        ("Deselect", GroupSelectionEdit::Remove, selected > 0),
                                        ("Invert", GroupSelectionEdit::Invert, matching > 0),
                                    ] {
                                        if ui.add_enabled(enabled, egui::Button::new(label)).clicked()
                                            && let Ok((included, excluded)) = &masks
                                        {
                                            state.edit_result_selection_by_mask(included, excluded, target, field, edit);
                                            ui.close();
                                            ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                        }
                                    }
                                });
                                if ui.add_enabled(
                                    state.visible_selected_result_count() > selected
                                        && masks.as_ref().is_ok_and(|(included, excluded)| {
                                            !included.is_empty() || !excluded.is_empty()
                                        }),
                                    egui::Button::new("Keep only selected matches"),
                                )
                                    .on_hover_text("Deselect results outside this mask and type. No new results are selected.")
                                    .clicked()
                                    && let Ok((included, excluded)) = &masks
                                    && (!included.is_empty() || !excluded.is_empty())
                                {
                                    state.keep_selected_result_mask_matches(included, excluded, target, field);
                                    ui.close();
                                    ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                }
                                ui.horizontal_wrapped(|ui| {
                                    for (label, keep_matches, enabled) in [
                                        ("Hide matches", false, matching > 0),
                                        ("Show only matches", true, matching > 0 && matching < state.visible_result_count()),
                                    ] {
                                        if ui.add_enabled(enabled, egui::Button::new(label))
                                            .on_hover_text("Filter the displayed results. Undo last hide restores the rows.")
                                            .clicked()
                                            && let Ok((included, excluded)) = &masks
                                        {
                                            state.hide_results_by_mask(included, excluded, target, field, keep_matches);
                                            ui.close();
                                            ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                        }
                                    }
                                });
                                ui.horizontal_wrapped(|ui| {
                                    for (label, forward) in [("Previous match", false), ("Next match", true)] {
                                        if ui.add_enabled(matching > 0, egui::Button::new(label))
                                            .on_hover_text("Move the cursor to a matching result without changing selection.")
                                            .clicked()
                                            && let Ok((included, excluded)) = &masks
                                            && state.jump_to_result_mask_match(included, excluded, target, field, clock, forward)
                                        {
                                            ui.ctx().request_repaint();
                                        }
                                    }
                                });
                                ui.ctx().data_mut(|data| data.insert_temp(id, (pattern, excluded, case_sensitive, target, field, mask_mode)));
                            });
                        });
                        ui.label("Copy as");
                        let picker = egui::ComboBox::from_id_salt("find-copy-format")
                            .height(280.0)
                            .selected_text(state.result_copy_format.label())
                            .show_ui(ui, |ui| {
                                for format in [FindCopyFormat::Paths, FindCopyFormat::Names, FindCopyFormat::ExactNameList, FindCopyFormat::ShellArguments, FindCopyFormat::DetailsCsv, FindCopyFormat::DetailsTsv, FindCopyFormat::DetailsMarkdown, FindCopyFormat::DetailsJson, FindCopyFormat::DetailsJsonLines, FindCopyFormat::FileUrls, FindCopyFormat::MarkdownLinks, FindCopyFormat::NamesWithoutExtension, FindCopyFormat::ParentFolders, FindCopyFormat::RelativePaths, FindCopyFormat::MatchLocations, FindCopyFormat::MatchExcerpts, FindCopyFormat::MatchText, FindCopyFormat::UniqueMatchText, FindCopyFormat::MatchTextCounts, FindCopyFormat::MatchDetailsCsv, FindCopyFormat::MatchOccurrencesCsv, FindCopyFormat::VimQuickfix, FindCopyFormat::CustomTemplate] {
                                    let choice = ui.selectable_value(&mut state.result_copy_format, format, format.label());
                                    #[cfg(feature = "visual-qa")]
                                    ui.ctx().data_mut(|data| {
                                        data.insert_temp(egui::Id::new(("find-copy-format-choice", format.label())), choice.rect);
                                        data.insert_temp(egui::Id::new(("find-copy-format-choice-visible", format.label())),choice.rect.intersect(ui.clip_rect()));
                                    });
                                    if choice.clicked() {
                                        ui.close();
                                        ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                    }
                                }
                            });
                        if state.result_copy_format == FindCopyFormat::MatchOccurrencesCsv {
                            picker.response.clone().on_hover_text("One CSV row per listed occurrence, with character and decoded UTF-8 byte columns. Enable List literal and regex matches before running the search.");
                        }
                        if state.result_copy_format == FindCopyFormat::MatchDetailsCsv {
                            picker.response.clone().on_hover_text("Export file or archive-member paths, first match coordinates and retained text. Rows require match coordinates and UTF-8 paths.");
                        }
                        if state.result_copy_format == FindCopyFormat::MatchTextCounts {
                            picker.response.clone().on_hover_text("Count results with the same first retained match. Most frequent values come first; ties follow displayed order.");
                        }
                        if state.result_copy_format == FindCopyFormat::UniqueMatchText {
                            picker.response.clone().on_hover_text("Keep the first occurrence of each identical retained match in displayed order. Case and line endings are significant.");
                        }
                        if state.result_copy_format == FindCopyFormat::MatchText {
                            picker.response.clone().on_hover_text("Copy the first contiguous text match per result, up to 4 KiB each, preserving original line endings. Results without retained match text are skipped.");
                        }
                        if state.result_copy_format == FindCopyFormat::MatchExcerpts {
                            picker.response.clone().on_hover_text("Copy the numbered excerpt shown in Why matched, with its file or archive member heading.");
                        }
                        if state.result_copy_format == FindCopyFormat::VimQuickfix {
                            picker.response.clone().on_hover_text("Native text matches as JSON entries for Vim or Neovim setqflist(). Uses listed occurrences when available. Columns are UTF-8 byte positions.");
                        }
                        if state.result_copy_format == FindCopyFormat::MatchLocations {
                            picker.response.clone().on_hover_text("One location per native result with a recorded text match and a single-line UTF-8 path.");
                            ui.checkbox(&mut state.match_locations_relative_paths, "Relative match paths")
                                .on_hover_text("Use paths relative to the folder used for these results.");
                            ui.label("Match coordinates");
                            for (mode, label) in [
                                (MatchLocationCoordinates::LineOnly, "Line only"),
                                (MatchLocationCoordinates::CharacterColumn, "Character column"),
                                (MatchLocationCoordinates::ByteColumn, "UTF-8 byte column"),
                            ] {
                                ui.selectable_value(&mut state.match_location_coordinates, mode, label);
                            }
                        }
                        if state.result_copy_format == FindCopyFormat::RelativePaths {
                            picker.response.clone().on_hover_text("Paths relative to the applied search root, preserving archive !/member references. Draft root changes do not retarget existing results. Plain lines, not shell arguments.");
                        }
                        if state.result_copy_format == FindCopyFormat::MarkdownLinks {
                            picker.response.clone().on_hover_text("One link per result. Archive members link to their containing archive.");
                        }
                        if state.result_copy_format == FindCopyFormat::FileUrls {
                            picker.response.clone().on_hover_text("File URLs refer to native files. Archive members use the URL of their container.");
                        }
                        if state.result_copy_format == FindCopyFormat::ParentFolders {
                            picker.response.clone().on_hover_text("Copies distinct containing folders in displayed order. Archive members use the folder containing their archive; directories use their parent.");
                        }
                        if state.result_copy_format == FindCopyFormat::NamesWithoutExtension {
                            picker.response.clone().on_hover_text("Removes the last dot suffix lexically: archive.tar.gz becomes archive.tar; .env stays .env. Archive hits use member names.");
                        }
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("find-copy-format"), picker.response.rect));
                        picker.response.on_hover_text("Full paths retain archive members; names omit directories; shell arguments quote real file/archive-container paths and join with spaces");
                        if state.result_copy_format == FindCopyFormat::CustomTemplate {
                            let label = ui.label("Template");
                            if ui.add(egui::TextEdit::singleline(&mut state.result_template)
                                .desired_width(190.0).hint_text("{/} — {//}"))
                                .labelled_by(label.id)
                                .on_hover_text("{} full path · {relative} path from the applied search folder · {url} file URL · {markdown-link} Markdown link · {line} and {column} first content match · {byte-column} UTF-8 start column · {end-line} last line · {end-byte-column} exclusive UTF-8 end column · {match} retained matched text · {start-byte-offset} and {end-byte-offset} first listed occurrence in decoded UTF-8 (zero-based, exclusive end) · {uid} owner ID · {gid} group ID (blank if unknown) · {/} name · {//} parent · {.} path without extension · {/.} name without extension · {{ and }} for literal braces")
                                .changed()
                            {
                                state.result_action_error = None;
                            }
                            match state.result_template_example() {
                                Ok(Some(example)) => {
                                    let excerpt: String = example.chars().take(160).collect();
                                    let end = if excerpt.len() < example.len() { "…" } else { "" };
                                    ui.label(format!("Example: {}{end}", crate::listing_export::escape_controls(&excerpt)));
                                }
                                Ok(None) => {}
                                Err(error) => { ui.colored_label(t.accent_red, error); }
                            }
                        }
                        let copy = ui.add_enabled(state.visible_result_count() > 0 || (matches!(state.result_copy_format, FindCopyFormat::DetailsJson | FindCopyFormat::DetailsJsonLines) && state.last_query.is_some()),
                            egui::Button::new(format!("Copy {}", state.result_copy_format.noun())).small())
                            .on_hover_text("Copy all visible results in displayed order using the chosen format");
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("find-copy-result-paths"), copy.rect));
                        if copy.clicked() {
                            result_actions.copy_result_paths = state.prepare_result_copy(clock,false).map(|(text, count)| (text, count, state.result_copy_format));
                            ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                        }
                        ui.add_enabled_ui(state.visible_selected_result_count() > 0, |ui| {
                            ui.menu_button("Select more", |ui| {
                                for (label, action) in [
                                    ("By extension", FindState::add_results_with_selected_extensions as fn(&mut FindState)),
                                    ("By exact name", FindState::add_results_with_selected_names),
                                    ("By containing folder", FindState::add_results_from_selected_folders),
                                    ("By name without extension", FindState::add_results_with_selected_stems),
                                ] {
                                    if ui.button(label).clicked() {
                                        action(state);
                                        ui.close();
                                        ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                    }
                                }
                            });
                        });
                        let selected_count = state.visible_selected_result_count();
                        let copy_selected = ui.add_enabled(selected_count > 0,
                            egui::Button::new(format!("Copy selected ({selected_count})")).small());
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("find-copy-selected-paths"), copy_selected.rect));
                        if copy_selected.clicked() {
                            result_actions.copy_result_paths = state.prepare_result_copy(clock,true).map(|(text, count)| (text, count, state.result_copy_format));
                            ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                        }
                        let remember = ui.add_enabled(selected_count > 0 && state.results_match_current_root(),
                            egui::Button::new("Remember selection").small())
                            .on_hover_text("Remember the selected visible results for this search root until Search closes");
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("find-remember-selection"), remember.rect));
                        if remember.clicked() {
                            state.remember_result_selection();
                            ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                        }
                        let restorable = state.restorable_result_selection_count();
                        let restore_selection = ui.add_enabled(restorable > 0,
                            egui::Button::new(format!("Restore selection ({restorable})")).small())
                            .on_hover_text("Replace selection with remembered results currently visible under this same search root");
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("find-restore-selection"), restore_selection.rect));
                        if restore_selection.clicked() {
                            state.restore_result_selection();
                            ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                        }
                        ui.add_enabled_ui(restorable > 0, |ui| {
                            ui.menu_button("Combine selections", |ui| {
                                use state::ResultSelectionSetEdit;
                                for (label, edit, enabled) in [
                                    ("Add remembered selection", ResultSelectionSetEdit::Add, true),
                                    ("Keep common results", ResultSelectionSetEdit::Intersect, selected_count > 0),
                                    ("Remove remembered results", ResultSelectionSetEdit::Subtract, selected_count > 0),
                                ] {
                                    if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                                        state.apply_remembered_result_selection(edit);
                                        ui.close();
                                        ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                    }
                                }
                            });
                        });
                        let paste_paths = ui.add_enabled(
                            state.visible_result_count() > 0,
                            egui::Button::new("Select from path list").small(),
                        );
                        egui::Popup::menu(&paste_paths)
                            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                            .show(|ui| {
                                let id = ui.id().with("selection-path-list");
                                use state::ResultPathListMode;
                                let (mut text, mut mode, mut require_all_paths) = ui.ctx()
                                    .data(|data| data.get_temp::<(String, ResultPathListMode, bool)>(id))
                                    .unwrap_or_default();
                                let root = state.last_query.as_ref().map_or(&state.root, |(_, _, root)| root).clone();
                                let unmatched_destination = export::destination("unmatched-search-paths.txt", Some(&root));
                                if let Some(loaded) = state.result_path_import.path_controls(ui, workload, &root) {
                                    mode = name_import::result_path_list_mode(&loaded);
                                    text = loaded;
                                }
                                ui.add(egui::TextEdit::multiline(&mut text)
                                    .hint_text("Paste one path per line")
                                    .desired_rows(4)
                                    .char_limit(state::RESULT_PATH_LIST_LIMIT + 1));
                                ui.horizontal_wrapped(|ui| {
                                    ui.selectable_value(&mut mode, ResultPathListMode::Full, "Full paths");
                                    ui.selectable_value(&mut mode, ResultPathListMode::Relative, "Relative paths");
                                    ui.selectable_value(&mut mode, ResultPathListMode::Mixed, "Mixed paths")
                                        .on_hover_text("Resolve relative entries from the applied search folder and accept local file URLs.");
                                });
                                let relative = mode == ResultPathListMode::Relative;
                                ui.checkbox(&mut require_all_paths, "Require every listed path")
                                    .on_hover_text("Apply the list only when every path has a visible result.");
                                ui.horizontal_wrapped(|ui| {
                                    #[derive(Clone, Copy)]
                                    enum PathListFormat { Text, Url, Nul }
                                    for (label, format) in [
                                        ("Save selected paths to file", PathListFormat::Text),
                                        ("Save selected file URLs", PathListFormat::Url),
                                        ("Save selected NUL paths", PathListFormat::Nul),
                                    ] {
                                        let nul = matches!(format, PathListFormat::Nul);
                                        let destination = state.result_path_import.result_paths_destination(nul);
                                        if ui.add_enabled(
                                            selected_count > 0 && destination.is_some()
                                                && self.find_export_receiver.is_none() && save_results.is_none(),
                                            egui::Button::new(label),
                                        )
                                            .on_hover_text(if nul {
                                                "Use the path above or save to selected-search-paths.nul in the search folder."
                                            } else {
                                                "Use the path above or save to selected-search-paths.txt in the search folder."
                                            })
                                            .clicked()
                                            && let Some((path, numbered)) = destination
                                        {
                                            let payload = match format {
                                                PathListFormat::Text => state.selected_result_path_list(clock, relative)
                                                    .map(|(text, count)| (text.into_bytes(), count))
                                                    .map_err(str::to_owned),
                                                PathListFormat::Url => state.selected_result_url_list(clock)
                                                    .map(|(text, count)| (text.into_bytes(), count))
                                                    .map_err(str::to_owned),
                                                PathListFormat::Nul => state.result_nul_paths(clock, true, relative, false, false)
                                                    .and_then(|(bytes, count)| {
                                                        if count > 0 {
                                                            name_import::decode_result_nul_paths(&bytes, &root, &|| false)?;
                                                        }
                                                        Ok((bytes, count))
                                                    }),
                                            };
                                            match payload {
                                                Ok((bytes, count)) if count > 0 => {
                                                    state.result_action_error = None;
                                                    save_results = Some((path, bytes, count, numbered));
                                                    ui.close();
                                                }
                                                Ok(_) => {}
                                                Err(error) => state.result_action_error = Some(error),
                                            }
                                        }
                                    }
                                });
                                match state.preview_result_path_list(&text, mode) {
                                    Ok(preview) => {
                                        let can_apply = preview.can_apply(require_all_paths);
                                        let missing_count = preview.missing_paths.len();
                                        ui.small(format!("{} visible matches · {missing_count} paths without visible results", preview.matches.len()));
                                        ui.horizontal_wrapped(|ui| {
                                            for (label, forward) in [("Previous match", false), ("Next match", true)] {
                                                if ui.add_enabled(!preview.matches.is_empty(), egui::Button::new(label))
                                                    .on_hover_text("Move the cursor without changing selection.")
                                                    .clicked()
                                                    && state.jump_to_path_list_match(&preview, clock, forward)
                                                {
                                                    ui.ctx().request_repaint();
                                                }
                                            }
                                        });
                                        if missing_count > 0 {
                                            ui.collapsing("Paths without visible results", |ui| {
                                                for path in preview.missing_paths.iter().take(5) {
                                                    ui.add(egui::Label::new(path.escape_debug().to_string()).truncate());
                                                }
                                                let remaining = missing_count.saturating_sub(5);
                                                if remaining > 0 {
                                                    ui.small(format!("{remaining} more"));
                                                }
                                                if ui.button("Copy all unmatched paths").clicked() {
                                                    result_actions.copy_missing_result_paths = Some(preview.missing_paths.join("\n"));
                                                }
                                                if ui.add_enabled(
                                                    unmatched_destination.is_some() && self.find_export_receiver.is_none() && save_results.is_none(),
                                                    egui::Button::new("Save unmatched paths to file"),
                                                )
                                                    .on_hover_text("Save unmatched-search-paths.txt in the search folder, using a numbered name if needed.")
                                                    .clicked()
                                                    && let Some(path) = unmatched_destination
                                                {
                                                    state.result_action_error = None;
                                                    save_results = Some((
                                                        path,
                                                        preview.missing_paths.join("\n").into_bytes(),
                                                        missing_count,
                                                        true,
                                                    ));
                                                    ui.close();
                                                }
                                            });
                                        }
                                        let required_tabs = preview.reveal_tab_count();
                                        ui.horizontal_wrapped(|ui| {
                                            for (label, side) in [
                                                ("Reveal matches in tabs", tab_side),
                                                ("Reveal in other pane", tab_side.other()),
                                            ] {
                                                let free = crate::workspace::tabs::MAX_TABS.saturating_sub(self.ws.tab_count(side));
                                                let fits = required_tabs.is_some_and(|count| count > 0 && count <= free);
                                                let label = required_tabs.map_or_else(|| label.to_owned(), |count| format!("{label} ({count})"));
                                                if ui.add_enabled(can_apply && fits, egui::Button::new(label))
                                                    .on_hover_text("Open one background tab per containing folder and select matching items there.")
                                                    .on_disabled_hover_text(if !can_apply {
                                                        "The path list is empty or has unmatched paths in strict mode.".to_owned()
                                                    } else if let Some(count) = required_tabs {
                                                        format!("Needs {count} free tab slots. This pane has {free}.")
                                                    } else {
                                                        "A matching result has no containing folder.".to_owned()
                                                    })
                                                    .clicked()
                                                {
                                                    let targets = state.path_list_tab_targets(&preview, require_all_paths, clock);
                                                    if !targets.is_empty() {
                                                        result_actions.open_selected_tabs = Some((side, targets, results::ResultTabLayout::ByFolder));
                                                        ui.close();
                                                        ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                                    }
                                                }
                                            }
                                        });
                                        let folders = state.path_list_folder_targets(&preview, require_all_paths, clock);
                                        if !folders.is_empty() {
                                            ui.horizontal_wrapped(|ui| {
                                                for (label, side) in [
                                                    ("Open matching folders", tab_side),
                                                    ("Open folders in other pane", tab_side.other()),
                                                ] {
                                                    let free = crate::workspace::tabs::MAX_TABS.saturating_sub(self.ws.tab_count(side));
                                                    if ui.add_enabled(
                                                        folders.len() <= free,
                                                        egui::Button::new(format!("{label} ({})", folders.len())),
                                                    )
                                                        .on_hover_text("Open the matching folders themselves in background tabs.")
                                                        .on_disabled_hover_text(format!("Needs {} free tab slots. This pane has {free}.", folders.len()))
                                                        .clicked()
                                                    {
                                                        result_actions.open_selected_folders = Some((side, folders.clone()));
                                                        ui.close();
                                                        ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                                    }
                                                }
                                            });
                                        }
                                        use state::ResultSelectionSetEdit;
                                        let mut action = None;
                                        ui.horizontal_wrapped(|ui| {
                                            for (label, edit, enabled) in [
                                                ("Add to selection", ResultSelectionSetEdit::Add, true),
                                                ("Replace selection", ResultSelectionSetEdit::Replace, true),
                                                ("Keep selected matches", ResultSelectionSetEdit::Intersect, selected_count > 0),
                                                ("Deselect matches", ResultSelectionSetEdit::Subtract, selected_count > 0),
                                            ] {
                                                if ui.add_enabled(can_apply && enabled, egui::Button::new(label)).clicked() {
                                                    action = Some(edit);
                                                }
                                            }
                                        });
                                        let mut filter = None;
                                        ui.horizontal_wrapped(|ui| {
                                            for (label, keep_matches, enabled) in [
                                                ("Hide matches", false, true),
                                                ("Show only matches", true, preview.matches.len() < state.visible_result_count()),
                                            ] {
                                                if ui.add_enabled(can_apply && enabled, egui::Button::new(label))
                                                    .on_hover_text("Filter the displayed results. Undo last hide restores the rows.")
                                                    .clicked()
                                                {
                                                    filter = Some(keep_matches);
                                                }
                                            }
                                        });
                                        let applied = if let Some(edit) = action {
                                            state.apply_path_list_selection(preview, require_all_paths, edit)
                                        } else if let Some(keep_matches) = filter {
                                            state.filter_results_from_path_list(preview, require_all_paths, keep_matches) > 0
                                        } else {
                                            false
                                        };
                                        if applied {
                                            text.clear();
                                            ui.close();
                                            ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                        }
                                    }
                                    Err(error) => {
                                        ui.colored_label(t.accent_red, error);
                                    }
                                }
                                ui.ctx().data_mut(|data| data.insert_temp(id, (text, mode, require_all_paths)));
                            });
                        let open_selected = ui.add_enabled(selected_count > 0,
                            egui::Button::new("Open selected tabs").small())
                            .on_hover_text("Open every selected visible result in a background tab, in displayed order; the entire group must fit the tab limit");
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("find-open-selected-tabs"), open_selected.rect));
                        if open_selected.clicked() {
                            result_actions.open_selected_tabs = Some((tab_side, state.selected_result_tab_targets(clock), results::ResultTabLayout::PerResult));
                            ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                        }
                        ui.add_enabled_ui(selected_count > 0, |ui| {
                            ui.menu_button("Open selected folders", |ui| {
                                for (label, side) in [
                                    ("In current pane", tab_side),
                                    ("In opposite pane", tab_side.other()),
                                ] {
                                    if ui.button(label).clicked() {
                                        result_actions.open_selected_folders = Some((side, state.selected_result_folders(clock)));
                                        ui.close();
                                        ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                    }
                                }
                                ui.separator();
                                for (label, side) in [
                                    ("Reveal selected in current pane", tab_side),
                                    ("Reveal selected in opposite pane", tab_side.other()),
                                ] {
                                    if ui.button(label)
                                        .on_hover_text("Open one background tab per containing folder and select its matching items")
                                        .clicked()
                                    {
                                        result_actions.open_selected_tabs = Some((side, state.selected_result_tab_targets(clock), results::ResultTabLayout::ByFolder));
                                        ui.close();
                                        ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                    }
                                }
                            }).response.on_hover_text("Open one background tab per distinct containing folder, with optional item selection");
                        });
                        if ui.add_enabled(
                            selected_count > 0 && selected_count < state.visible_result_count(),
                            egui::Button::new("Keep only selected").small(),
                        )
                        .on_hover_text("Hide unselected results. Show all results restores the rows.")
                        .clicked()
                        {
                            state.keep_only_selected_results();
                            ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                        }
                        ui.add_enabled_ui(state.visible_result_count() > 0, |ui| {
                            ui.menu_button("Keep result source", |ui| {
                                for (label, archive_members) in [
                                    ("Filesystem results", false),
                                    ("Archive members", true),
                                ] {
                                    let available = state.results.iter().any(|hit| {
                                        !state.hidden_results.contains(&hit.location)
                                            && matches!(hit.location, crate::search::SearchLocation::ArchiveMember { .. }) == archive_members
                                    });
                                    if ui.add_enabled(available, egui::Button::new(label)).clicked() {
                                        state.keep_result_source(archive_members);
                                        ui.close();
                                        ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                    }
                                }
                            }).response.on_hover_text("Keep visible results from one source. Undo last hide restores the others.");
                        });
                        let hide_selected = ui.add_enabled(selected_count > 0,
                            egui::Button::new("Hide selected").small())
                            .on_hover_text("Hide selected visible results; files are not changed. Show all results restores the rows.");
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("find-hide-selected-results"), hide_selected.rect));
                        if hide_selected.clicked() {
                            result_actions.hide_selected_results = true;
                            ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                        }
                        if selected_count > 0 && ui.small_button("Clear selection").clicked() {
                            state.clear_result_selection();
                        }
                        if !state.hidden_results.is_empty() {
                            ui.label(format!("{} hidden results", state.results.len() - state.visible_result_count()));
                            if !state.hidden_result_history.is_empty()
                                && ui.small_button("Undo last hide").clicked()
                            {
                                state.restore_last_hidden_results();
                                ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                            }
                            let restore = ui.small_button("Show all results");
                            #[cfg(feature = "visual-qa")]
                            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("find-show-all-results"), restore.rect));
                            if restore.clicked() {
                                state.restore_hidden_results();
                                ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                            }
                        }
                    });
                    ui.collapsing("Save results to file", |ui| {
                        ui.label("Absolute path or file name in the applied search folder");
                        ui.checkbox(&mut state.result_export_nul_paths, "NUL-separated file paths")
                            .on_hover_text("Save native paths for command-line tools.");
                        if state.result_export_nul_paths {
                            ui.checkbox(&mut state.result_export_relative_nul_paths, "Relative to the applied search folder");
                            if state.result_export_relative_nul_paths {
                                let prefix = if cfg!(windows) { ".\\" } else { "./" };
                                ui.checkbox(
                                    &mut state.result_export_prefix_relative_paths,
                                    format!("Prefix relative paths with {prefix}"),
                                ).on_hover_text("Keep names beginning with a dash from looking like command-line options.");
                            }
                            ui.checkbox(&mut state.result_export_archive_paths, "Use archive container paths")
                                .on_hover_text("Write each archive path once, even when multiple matching members are selected.");
                        }
                        let match_locations = !state.result_export_nul_paths
                            && state.result_copy_format == FindCopyFormat::MatchLocations;
                        if match_locations {
                            ui.checkbox(&mut state.result_export_nul_match_locations, "Use NUL after each match path")
                                .on_hover_text("Each record is the native path, a NUL byte, then the chosen coordinates and a newline.");
                        }
                        let template = !state.result_export_nul_paths
                            && state.result_copy_format == FindCopyFormat::CustomTemplate;
                        if template {
                            ui.checkbox(&mut state.result_export_nul_template, "NUL-terminated template records")
                                .on_hover_text("Write a NUL byte after each formatted result, including the last one. Line breaks inside results are preserved.");
                        }
                        let nul_template = template && state.result_export_nul_template;
                        let nul_locations = match_locations && state.result_export_nul_match_locations;
                        let suggested = if nul_locations {
                            "search-match-locations.nul"
                        } else if nul_template {
                            "search-results.nul"
                        } else if state.result_export_nul_paths {
                            "search-results.paths0"
                        } else {
                            state.result_copy_format.suggested_filename()
                        };
                        ui.add(egui::TextEdit::singleline(&mut state.result_export_path).hint_text(suggested));
                        ui.horizontal(|ui| {
                            let input = if state.result_export_path.is_empty() {
                                suggested
                            } else {
                                &state.result_export_path
                            };
                            let destination = export::destination(
                                input,
                                state.last_query.as_ref().map(|(_, _, root)| root.as_path()),
                            );
                            for (label, selected_only, has_rows) in [
                                ("Save visible", false, state.visible_result_count() > 0
                                    || (!state.result_export_nul_paths && matches!(state.result_copy_format, FindCopyFormat::DetailsJson | FindCopyFormat::DetailsJsonLines) && state.last_query.is_some())),
                                ("Save selected", true, state.visible_selected_result_count() > 0),
                            ] {
                                if ui.add_enabled(destination.is_some() && has_rows && self.find_export_receiver.is_none(), egui::Button::new(label)).clicked()
                                    && let Some(path) = destination.as_ref()
                                {
                                    let payload = if state.result_export_nul_paths {
                                        state.result_action_error = None;
                                        match state.result_nul_paths(clock, selected_only, state.result_export_relative_nul_paths, state.result_export_archive_paths, state.result_export_prefix_relative_paths) {
                                            Ok(payload) => Some(payload),
                                            Err(error) => {
                                                state.result_action_error = Some(error);
                                                None
                                            }
                                        }
                                    } else if nul_locations {
                                        state.result_action_error = None;
                                        match state.nul_match_locations(clock, selected_only) {
                                            Ok(payload) => Some(payload),
                                            Err(error) => {
                                                state.result_action_error = Some(error);
                                                None
                                            }
                                        }
                                    } else if nul_template {
                                        state.result_action_error = None;
                                        match state.formatted_results(clock, selected_only, true) {
                                            Ok(payload) => payload.map(|(text, count)| (text.into_bytes(), count)),
                                            Err(error) => {
                                                state.result_action_error = Some(error);
                                                None
                                            }
                                        }
                                    } else {
                                        state.prepare_result_copy(clock, selected_only)
                                            .map(|(text, count)| (text.into_bytes(), count))
                                    };
                                    save_results = payload
                                        .map(|(bytes, count)| (path.clone(), bytes, count, state.result_export_path.is_empty()));
                                }
                            }
                            let (group, pivot) = state.result_group.resolve(state.time_pivot, state.result_sort.field);
                            if group != crate::search_order::Group::None || pivot != crate::search::TimePivot::None {
                                ui.add_enabled_ui(state.visible_result_count() > 0 && self.find_export_receiver.is_none(), |ui| {
                                    ui.menu_button("Save group summary", |ui| {
                                        let automatic = state.result_export_path.is_empty();
                                        for (label, filename, format, selected_only) in [
                                            ("Visible (TSV)", "search-groups.tsv", state::GroupSummaryFormat::Tsv, false),
                                            ("Visible (JSON)", "search-groups.json", state::GroupSummaryFormat::Json, false),
                                            ("Selected (TSV)", "selected-search-groups.tsv", state::GroupSummaryFormat::Tsv, true),
                                            ("Selected (JSON)", "selected-search-groups.json", state::GroupSummaryFormat::Json, true),
                                        ] {
                                            let path = if automatic {
                                                export::destination(filename, state.last_query.as_ref().map(|(_, _, root)| root.as_path()))
                                            } else {
                                                destination.clone()
                                            };
                                            if ui.add_enabled(
                                                path.is_some() && (!selected_only || state.visible_selected_result_count() > 0),
                                                egui::Button::new(label),
                                            ).on_hover_text(format!("An empty filename uses {filename}."))
                                                .clicked()
                                                && let Some(path) = path
                                            {
                                                state.result_action_error = None;
                                                match state.result_group_summary(clock, format, selected_only) {
                                                    Ok((text, count)) => save_results = Some((path, text.into_bytes(), count, automatic)),
                                                    Err(error) => state.result_action_error = Some(error.into()),
                                                }
                                                ui.close();
                                            }
                                        }
                                    });
                                });
                            }
                        });
                        if self.find_export_receiver.is_some() {
                            ui.label("Saving report…");
                        }
                        if let Some((path, count)) = &self.last_find_export {
                            ui.label(format!("Last report: {} ({count} entries)", path.display()));
                            ui.horizontal_wrapped(|ui| {
                                if matches!(path.extension().and_then(|ext| ext.to_str()), Some("txt" | "csv" | "tsv" | "json" | "md"))
                                    && ui.button("Open saved report").clicked()
                                {
                                    result_actions.open_path = Some(path.clone());
                                }
                                if ui.button("Copy saved report path").clicked() {
                                    copy_report_path = Some(path.clone());
                                }
                                if ui.button("Show saved report in background tab").clicked() {
                                    result_actions.open_tab = Some((tab_side, path.clone()));
                                }
                            });
                        }
                    });
                    results::results_ui(ui, state, t, clock, tab_side, &mut result_actions);

                    if state.ran
                        && !state.searching()
                        && state.results.is_empty()
                        && state.error.is_none()
                    {
                        ui.label(
                            egui::RichText::new(format!(
                                "No files match in {}. Try a broader query, another match \
                                 mode, or remove filters.",
                                state.root.display()
                            ))
                            .size(11.0)
                            .color(t.text_muted),
                        );
                    }
                    if let Some(key) = &state.explanation_open
                        && let Some(hit) = explained_hit(&state.results, key)
                    {
                        ui.separator();
                        ui.label(
                            egui::RichText::new(format!(
                                "{}: {}",
                                hit.relative_to(&state.root).display(),
                                hit.explanation.summary()
                            ))
                            .size(11.0)
                            .color(t.text_secondary),
                        );
                        ui.horizontal_wrapped(|ui| {
                            if let Some((mut identity, line)) = results::preview_match_controls(ui, hit) {
                                identity.search_read_options = state.applied_preview_read_options();
                                result_actions.preview_match = Some((identity, line));
                            }
                        });
                        if let Some(occurrences) = &hit.explanation.occurrences {
                            if !occurrences.rows.is_empty()
                                && ui.button("Copy occurrences as CSV").clicked()
                                && let Some((text, count)) = state::occurrences_csv([hit])
                            {
                                result_actions.copy_result_paths =
                                    Some((text, count, FindCopyFormat::MatchOccurrencesCsv));
                            }
                            if occurrences.incomplete {
                                ui.label("Showing up to 32 matches from the available text");
                            }
                            egui::ScrollArea::vertical()
                                .id_salt("content-occurrences")
                                .max_height(160.0)
                                .show(ui, |ui| {
                                    let can_preview = results::can_preview_match(hit);
                                    for occurrence in &occurrences.rows {
                                        let multiline = occurrence.end_line > occurrence.line;
                                        let position = if multiline {
                                            format!("{}:{}–{}", occurrence.line, occurrence.column, occurrence.end_line)
                                        } else {
                                            format!("{}:{}", occurrence.line, occurrence.column)
                                        };
                                        let suffix = if occurrence.text_clipped { "…" } else { "" };
                                        let label = egui::RichText::new(format!("{position}  {}{suffix}", occurrence.text)).monospace();
                                        if can_preview {
                                            let line = ui.horizontal(|ui| {
                                                let end = multiline
                                                    && ui.button("End").on_hover_text("Preview at the last matched line").clicked();
                                                let start = ui.button(label).on_hover_text("Preview at the first matched line").clicked();
                                                if end {
                                                    Some(occurrence.end_line)
                                                } else {
                                                    start.then_some(occurrence.line)
                                                }
                                            }).inner;
                                            if let Some(line) = line {
                                                let mut identity = crate::panel::PreviewIdentity::from_entry(&hit.entry);
                                                identity.search_read_options = state.applied_preview_read_options();
                                                result_actions.preview_match = Some((identity, line));
                                            }
                                        } else {
                                            ui.add(egui::Label::new(label).selectable(true));
                                        }
                                    }
                                });
                        }
                        if let Some(context) = state::match_context(hit) {
                            if ui.button("Copy match excerpt").clicked()
                                && let Some(excerpt) = state::match_excerpt(hit)
                            {
                                result_actions.copy_result_paths =
                                    Some((excerpt, 1, FindCopyFormat::MatchExcerpts));
                            }
                            ui.add(egui::Label::new(
                                egui::RichText::new(context).monospace().size(11.0).color(t.text_secondary)
                            ).selectable(true));
                        }
                    }

                    ui.separator();
                    ui.horizontal(|ui| {
                        let name = ui.add(
                            egui::TextEdit::singleline(&mut state.save_name)
                                .desired_width(180.0)
                                .hint_text("Saved search name")
                                .margin(egui::vec2(6.0, 4.0)),
                        );
                        // A saved search must be runnable: the same validation
                        // the search start uses runs here, so a bad pane-filter
                        // pattern cannot be persisted.
                        let save_query = state
                            .build_query()
                            .and_then(|query| query.validate().map(|()| query));
                        let can_save = !state.save_name.trim().is_empty() && save_query.is_ok();
                        let enter = name.lost_focus()
                            && ui.input(|input| input.key_pressed(egui::Key::Enter));
                        let save_button = ui.add_enabled(can_save, egui::Button::new("Save"));
                        let save_button = match &save_query {
                            Err(error) => save_button.on_disabled_hover_text(format!(
                                "{}: {}",
                                error.token, error.message
                            )),
                            Ok(_) => save_button,
                        };
                        if save_button.clicked() || (enter && can_save) {
                            save = true;
                        }
                    });
                });
            #[cfg(not(feature = "visual-qa"))]
            let _ = dialog_response;
            #[cfg(feature = "visual-qa")]
            if let Some(response) = dialog_response {
                crate::visual_qa::record_response(
                    ctx,
                    crate::visual_qa::ProbeId::Confirmation,
                    &response.response,
                );
            }
        }

        if result_mask_preset_changed {
            let session = self.to_session();
            let saved = crate::persistence::report_save(
                "Session",
                crate::session::save_with(
                    self.persistence.as_ref(),
                    &session,
                    &mut self.session_gate,
                ),
            )
            .is_some();
            self.toast(
                ctx,
                if saved {
                    crate::toasts::ToastKind::Info
                } else {
                    crate::toasts::ToastKind::Error
                },
                if saved {
                    "Saved mask updated"
                } else {
                    "Mask changed for this session; could not save settings"
                },
                false,
            );
        }

        if super::ui_state::modal_close_requested(window_open, false) {
            self.search_engine.cancel();
            self.ui.modals.find = None;
            return;
        }
        if let Some((path, bytes, count, number_on_collision)) = save_results
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            if let Some(error) = self.ws.mutation_block_reason("saving search results") {
                state.result_action_error = Some(error);
            } else {
                let (sender, receiver) = std::sync::mpsc::channel();
                let wake = ctx.clone();
                match std::thread::Builder::new()
                    .name("find-export".into())
                    .spawn(move || {
                        let result = export::save_new(&path, &bytes, number_on_collision)
                            .map(|saved| (saved, count))
                            .map_err(|error| format!("Could not save {}: {error}", path.display()));
                        let _ = sender.send(result);
                        wake.request_repaint();
                    }) {
                    Ok(_) => self.find_export_receiver = Some(receiver),
                    Err(error) => {
                        state.result_action_error =
                            Some(format!("Could not start report writer: {error}"))
                    }
                }
            }
        }
        if let Some(location) = copy_ignore_location {
            self.write_clipboard(&location, "ignore rule location", ctx);
        }
        if let Some(report) = copy_filesystem_errors {
            self.write_clipboard(&report, "file system error report", ctx);
        }
        if let Some(expression) = copy_applied_query {
            self.write_clipboard(&expression, "applied search query", ctx);
        }
        if let Some(path) = copy_report_path {
            let text =
                crate::clipboard::format(&[path], crate::clipboard::PathStyle::FullPath, None);
            self.write_clipboard(&text, "saved report path", ctx);
        }
        if let Some(summary) = result_actions.copy_group_summary {
            match summary {
                Ok((text, count)) => {
                    self.write_clipboard(&text, &format!("summary of {count} search groups"), ctx)
                }
                Err(error) => self.toast(ctx, crate::toasts::ToastKind::Error, error, false),
            }
        }
        if let Some((text, description)) = result_actions.copy_archive_path {
            self.write_clipboard(&text, description, ctx);
        }
        if let Some(text) = result_actions.copy_missing_result_paths {
            self.write_clipboard(&text, "paths without visible search results", ctx);
        }
        if let Some((text, count, format)) = result_actions.copy_result_paths {
            self.write_clipboard(
                &text,
                &if format == FindCopyFormat::DetailsJson {
                    format!("Search JSON report ({count} results)")
                } else {
                    format!("{count} search result {}", format.noun())
                },
                ctx,
            );
        }
        if let Some(location) = result_actions.context_select_only
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            state.select_only_result(location, SystemTime::now());
        }
        if let Some(folder) = result_actions.select_folder_results
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            state.select_folder_results(&folder, SystemTime::now());
            ctx.request_repaint();
        }
        if let Some(folder) = result_actions.add_folder_results
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            state.add_folder_results(&folder);
            ctx.request_repaint();
        }
        if let Some(extension) = result_actions.add_extension_results
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            state.add_extension_results(&extension);
            ctx.request_repaint();
        }
        if let Some(ownership) = result_actions.select_ownership_results
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            state.select_ownership_results(ownership, SystemTime::now());
            ctx.request_repaint();
        }
        if let Some(extension) = result_actions.select_extension_results
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            state.select_extension_results(&extension, SystemTime::now());
            ctx.request_repaint();
        }
        if let Some(stem) = result_actions.select_stem_results
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            state.select_stem_results(&stem, SystemTime::now());
            ctx.request_repaint();
        }
        if let Some(name) = result_actions.select_name_results
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            state.select_name_results(&name, SystemTime::now());
            ctx.request_repaint();
        }
        if let Some(group) = result_actions.deselect_results
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            state.deselect_matching_results(&group);
            ctx.request_repaint();
        }
        if let Some((locations, edit)) = result_actions.edit_group_selection
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            state.edit_result_group_selection(locations, edit);
            ctx.request_repaint();
        }
        if let Some((location, range)) = result_actions.select_result
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            state.select_result(location, range, SystemTime::now());
        }
        if result_actions.hide_selected_results
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            state.hide_selected_results();
            ctx.request_repaint();
        }
        if let Some(folder) = result_actions.hide_folder_results
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            state.hide_folder_results(&folder);
            ctx.request_repaint();
        }
        if let Some(locations) = result_actions.hide_group_results
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            state.hide_result_group(locations);
            ctx.request_repaint();
        }
        if let Some(location) = result_actions.hide_result
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            state.hide_result(location);
            ctx.request_repaint();
        }
        if let Some((expression, mode, root, limit, summary)) = history_record {
            self.search_history
                .record(expression, mode, root, limit, &summary);
        }
        let mut index_refusal = None;
        if let Some(enabled) = index_enabled_change {
            if self.content_index.set_enabled(index_root.clone(), enabled) {
                if enabled {
                    let started = self.start_index_build(ctx, index_root.clone());
                    let refusal = (!started).then(|| {
                        index_build_refusal(true, self.content_index.status(&index_root).last_error)
                    });
                    if let Some(state) = self.ui.modals.find.as_mut() {
                        state.index_rerun_after_build = started;
                    }
                    // Applied after mark_find_edited below, which clears the
                    // error for the edit this toggle also counts as.
                    index_refusal = refusal;
                } else if let Some(state) = self.ui.modals.find.as_mut() {
                    state.index_rerun_after_build = false;
                    state.error = None;
                }
                edited = true;
            } else if let Some(state) = self.ui.modals.find.as_mut() {
                state.error = Some("Could not save content index settings".to_string());
            }
        }
        if index_apply_exclusions {
            let values = self
                .ui
                .modals
                .find
                .as_ref()
                .map(FindState::exclusion_paths)
                .unwrap_or_default();
            match self.content_index.set_exclusions(&index_root, values) {
                Ok(()) => {
                    let formatted = format_index_exclusions(
                        &index_root,
                        &self.content_index.exclusions(&index_root),
                    );
                    let mut started = false;
                    let mut refusal = None;
                    if self.content_index.is_enabled(&index_root) {
                        started = self.start_index_build(ctx, index_root.clone());
                        if !started {
                            refusal = Some(index_build_refusal(
                                true,
                                self.content_index.status(&index_root).last_error,
                            ));
                        }
                    }
                    if let Some(state) = self.ui.modals.find.as_mut() {
                        state.index_exclusions = formatted;
                        state.index_rerun_after_build = started;
                        state.error = refusal;
                    }
                }
                Err(error) => {
                    if let Some(state) = self.ui.modals.find.as_mut() {
                        state.error = Some(error);
                    }
                }
            }
        }
        if index_rebuild {
            let started = self.start_index_build(ctx, index_root.clone());
            let refusal = (!started).then(|| {
                index_build_refusal(
                    self.content_index.is_enabled(&index_root),
                    self.content_index.status(&index_root).last_error,
                )
            });
            if let Some(state) = self.ui.modals.find.as_mut() {
                state.index_rerun_after_build = started;
                state.error = refusal;
            }
        }
        if let Some(entry) = replay {
            let exclusions =
                format_index_exclusions(&entry.root, &self.content_index.exclusions(&entry.root));
            if let Some(state) = self.ui.modals.find.as_mut() {
                state.replay(entry, exclusions);
                if edit_history_only {
                    state.auto_search = false;
                }
            }
            edited = true;
            run_now = !edit_history_only;
        }
        if let Some(folder) = result_actions.search_folder {
            root_change = Some(folder);
            run_now = true;
        }
        // Choosing the crumb that already is the root changes nothing, so it
        // must not cancel and restart a running search.
        if let Some(path) = root_change.filter(|path| *path != index_root) {
            let exclusions = format_index_exclusions(&path, &self.content_index.exclusions(&path));
            if let Some(state) = self.ui.modals.find.as_mut() {
                state.change_root(path, exclusions);
            }
            edited = true;
        }
        if let Some(folder) = result_actions.exclude_folder
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            edited |= state.exclude_result_folder(&folder);
        }
        if let Some(exclude) = result_actions.search_selected_names
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            match state.search_selected_names(exclude) {
                Ok(changed) => {
                    edited |= changed;
                    state.result_action_error = None;
                }
                Err(error) => state.result_action_error = Some(error),
            }
        }
        if let Some(exclude) = result_actions.search_selected_paths
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            match state.search_selected_paths(exclude) {
                Ok(changed) => {
                    edited |= changed;
                    state.result_action_error = None;
                }
                Err(error) => state.result_action_error = Some(error),
            }
        }
        if let Some(condition) = result_actions.add_condition
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            edited |= state.add_result_condition(condition);
        }
        if let Some(extension) = result_actions.keep_extension
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            edited |= state.keep_result_extension(extension);
        }
        if let Some(index) = remove_predicate
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            edited |= state.remove_predicate(index);
        }
        if let Some(value) = result_actions.explanation_change
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            state.explanation_open = value;
        }
        if restore_applied_search
            && let Some(state) = self.ui.modals.find.as_mut()
            && let Some((_, _, root)) = &state.last_query
        {
            let exclusions = format_index_exclusions(root, &self.content_index.exclusions(root));
            state.restore_applied_search(exclusions);
            edited = false;
            run_now = false;
        }
        if edited {
            self.mark_find_edited(ctx);
        }
        if let Some(refusal) = index_refusal
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            state.error = Some(refusal);
        }
        if run_now {
            self.begin_find_search(ctx);
        }
        if let Some((side, targets, layout)) = result_actions.open_selected_tabs {
            let opened = match layout {
                results::ResultTabLayout::PerResult => {
                    self.ws.reveal_in_background_tabs(side, targets)
                }
                results::ResultTabLayout::ByFolder => {
                    self.ws.reveal_grouped_in_background_tabs(side, targets)
                }
            };
            if let Some(state) = self.ui.modals.find.as_mut() {
                state.result_action_error = (!opened).then(|| "No tabs opened: the group exceeds available tab slots, a target is invalid, or an operation blocks tab changes".to_string());
            }
        }
        if let Some((side, folders)) = result_actions.open_selected_folders {
            let opened = self.ws.open_background_folders(side, folders);
            if let Some(state) = self.ui.modals.find.as_mut() {
                state.result_action_error = (!opened).then(|| "No folders opened: no valid folders, insufficient tab slots, or a pending operation".into());
            }
        }
        if let Some(path) = reveal_ignore_file {
            let opened = std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file())
                && self.ws.reveal_typed_path_in_tab(tab_side, path, false);
            if let Some(state) = self.ui.modals.find.as_mut() {
                state.result_action_error = (!opened).then(|| {
                    "Could not reveal the rule file: file unavailable, tab limit or pending operation".into()
                });
            }
            ctx.request_repaint();
        }
        let opened_tab = if let Some((side, folder)) = result_actions.open_folder_tab {
            Some(self.ws.new_background_tab(side, folder))
        } else {
            result_actions
                .open_tab
                .map(|(side, path)| self.ws.reveal_in_background_tab(side, path))
        };
        if let Some(opened) = opened_tab
            && let Some(state) = self.ui.modals.find.as_mut()
        {
            state.result_action_error = (!opened)
                .then(|| "Could not open a tab: tab limit or a pending operation".to_string());
        }
        if let Some((identity, line)) = result_actions.preview_match {
            let source = self.ws.active;
            let target = source.other();
            let path = identity.path.clone();
            match self.ws.preview_search_match(source, identity) {
                Ok(()) => {
                    self.search_engine.cancel();
                    self.ui.modals.find = None;
                    if super::update::pane_tool_covers(&self.ui.tools, target) {
                        self.ui.tools = super::ui_state::PaneTools::default();
                    }
                    super::render::queue_search_match_preview(ctx, target, path, line);
                    ctx.request_repaint();
                    return;
                }
                Err(error) => {
                    if let Some(state) = self.ui.modals.find.as_mut() {
                        state.result_action_error = Some(error);
                    }
                }
            }
        }
        if let Some(path) = result_actions.reveal {
            self.ws.reveal(&path);
        }
        if let Some((path, view)) = result_actions.browse_archive {
            self.search_engine.cancel();
            let find = self.ui.modals.find.take().map(|mut state| {
                state.suspend_for_archive();
                let mut archives = state.matching_archive_paths(SystemTime::now());
                let current = archives
                    .iter()
                    .position(|archive| archive == &path)
                    .unwrap_or_else(|| {
                        archives.push(path.clone());
                        archives.len() - 1
                    });
                FindArchiveReturn {
                    find: Box::new(state),
                    archives,
                    current,
                    opened: Default::default(),
                }
            });
            self.open_archive_with_view(path, view, ctx);
            if let Some(state) = self.ui.tools.archive.as_mut() {
                state.return_to_find = find;
            }
            ctx.request_repaint();
            return;
        }
        if let Some(path) = result_actions.open_path {
            self.open_external(crate::ports::OpenRequest::OpenPath(path), ctx);
        }
        if save {
            let definition = self.ui.modals.find.as_ref().and_then(|state| {
                let query = state.build_query().ok()?;
                query.validate().ok()?;
                Some(crate::smart_folder::Definition {
                    pinned: false,
                    result_limit: Some(state.result_limit),
                    name: state.save_name.trim().to_string(),
                    root: state.root.clone(),
                    query,
                })
            });
            if let Some(definition) = definition {
                let name = definition.name.clone();
                let saved = add_smart_folder(
                    self.smart_folders_mut(),
                    definition,
                    crate::smart_folder::save,
                );
                // A failed save gets no toast here: the persistence layer
                // records the failure with its cause and `begin_frame`
                // toasts that, so a second, vaguer error would repeat it.
                // `add_smart_folder` already dropped the unsaved entry.
                if saved {
                    if let Some(state) = self.ui.modals.find.as_mut() {
                        state.save_name.clear();
                    }
                    self.toast(
                        ctx,
                        crate::toasts::ToastKind::Success,
                        format!("Saved search \"{name}\""),
                        false,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
