//! Field transitions the find dialog applies after its UI pass.

use super::*;

pub(super) enum ResultSelectionSetEdit {
    Replace,
    Add,
    Intersect,
    Subtract,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum ResultMaskField {
    #[default]
    Name,
    FullPath,
    RelativePath,
    MatchedText,
}

pub(super) const RESULT_MASK_TEXT_LIMIT: usize = 512;
pub(super) const RESULT_PATH_LIST_LIMIT: usize = 256 * 1024;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum ResultPathListMode {
    #[default]
    Full,
    Relative,
    Mixed,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ResultPathListPreview<'a> {
    pub(super) matches: Vec<crate::search::SearchLocation>,
    pub(super) missing_paths: Vec<&'a str>,
}

impl ResultPathListPreview<'_> {
    pub(super) fn can_apply(&self, require_all_paths: bool) -> bool {
        !self.matches.is_empty() && (!require_all_paths || self.missing_paths.is_empty())
    }

    pub(super) fn reveal_tab_count(&self) -> Option<usize> {
        crate::workspace::tabs::grouped_reveal_tab_count(self.matches.iter().map(|location| {
            match location {
                crate::search::SearchLocation::Native(path) => path.as_path(),
                crate::search::SearchLocation::ArchiveMember { archive, .. } => archive.as_path(),
            }
        }))
    }
}
pub const RESULT_MASK_PRESET_LIMIT: usize = 16;
pub const RESULT_MASK_PRESET_NAME_LIMIT: usize = 40;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum ResultMaskMode {
    #[default]
    Glob,
    Regex,
    Exact,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ResultMaskPreset {
    pub(super) included: String,
    pub(super) excluded: String,
    pub(super) case_sensitive: bool,
    pub(super) target: crate::panel::SelectionTarget,
    pub(super) field: ResultMaskField,
    pub(super) mode: ResultMaskMode,
}

impl ResultMaskPreset {
    pub(crate) fn fits_editor(&self) -> bool {
        [&self.included, &self.excluded].into_iter().all(|text| {
            text.chars().take(RESULT_MASK_TEXT_LIMIT + 1).count() <= RESULT_MASK_TEXT_LIMIT
        })
    }

    pub(super) fn compile_mask_lists(
        included: &str,
        excluded: &str,
        case_sensitive: bool,
        mode: ResultMaskMode,
    ) -> Result<(Vec<ResultMask>, Vec<ResultMask>), String> {
        let compile = |text: &str, label: &str| {
            text.lines()
                .enumerate()
                .filter(|(_, line)| !line.is_empty())
                .map(|(index, line)| {
                    ResultMask::compile(line, case_sensitive, mode)
                        .map_err(|error| format!("{label} mask, line {}: {error}", index + 1))
                })
                .collect::<Result<Vec<_>, _>>()
        };
        Ok((compile(included, "Include")?, compile(excluded, "Exclude")?))
    }
}

pub(super) enum ResultMask {
    Glob(crate::name_filter::ExtendedGlob),
    Regex(regex::Regex),
}

pub(super) enum ResultMaskPresetAction {
    EditSelection(super::results::GroupSelectionEdit),
    FilterResults { keep_matches: bool },
}

impl ResultMask {
    pub(super) fn compile(
        pattern: &str,
        case_sensitive: bool,
        mode: ResultMaskMode,
    ) -> Result<Self, String> {
        match mode {
            ResultMaskMode::Regex => crate::name_filter::compile_regex(pattern, case_sensitive)
                .map(Self::Regex)
                .map_err(|error| error.to_string()),
            ResultMaskMode::Glob => {
                crate::name_filter::compile_extended_glob(pattern, case_sensitive)
                    .map(Self::Glob)
                    .map_err(|error| error.to_string())
            }
            ResultMaskMode::Exact => {
                let literal = format!(r"\A{}\z", regex::escape(pattern));
                crate::name_filter::compile_regex(&literal, case_sensitive)
                    .map(Self::Regex)
                    .map_err(|error| error.to_string())
            }
        }
    }

    fn is_match(&self, text: &str) -> bool {
        match self {
            Self::Glob(glob) => glob.is_match(text),
            Self::Regex(regex) => regex.is_match(text),
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ResultGroupSummary {
    pub(super) files: usize,
    pub(super) folders: usize,
    pub(super) file_bytes: u128,
    pub(super) allocated_bytes: u128,
    pub(super) unknown_allocation: usize,
}

#[derive(Clone, Copy)]
pub(super) enum GroupSummaryFormat {
    Tsv,
    Json,
}

#[derive(serde::Serialize)]
struct JsonGroupSummary<'a> {
    group: &'a str,
    files: usize,
    folders: usize,
    file_bytes: String,
    known_allocated_bytes: Option<String>,
    files_with_unknown_allocation: usize,
}

impl ResultGroupSummary {
    fn add(&mut self, hit: &crate::search::SearchHit) {
        if hit.entry.is_dir {
            self.folders += 1;
        } else {
            self.files += 1;
            self.file_bytes += u128::from(hit.entry.size);
            if let Some(bytes) = crate::search_order::allocated_bytes(hit) {
                self.allocated_bytes += u128::from(bytes);
            } else {
                self.unknown_allocation += 1;
            }
        }
    }
}

fn native_match_position(
    hit: &crate::search::SearchHit,
) -> Option<(&std::path::Path, crate::search::MatchPosition)> {
    let crate::search::SearchLocation::Native(path) = &hit.location else {
        return None;
    };
    let position = hit
        .explanation
        .components
        .iter()
        .find_map(|component| component.position)?;
    Some((path, position))
}

fn match_column(
    position: crate::search::MatchPosition,
    coordinates: MatchLocationCoordinates,
) -> Option<usize> {
    match coordinates {
        MatchLocationCoordinates::LineOnly => None,
        MatchLocationCoordinates::CharacterColumn => Some(position.column),
        MatchLocationCoordinates::ByteColumn => Some(position.byte_column),
    }
}

fn match_location(
    hit: &crate::search::SearchHit,
    coordinates: MatchLocationCoordinates,
    root: Option<&std::path::Path>,
) -> Option<String> {
    let (path, position) = native_match_position(hit)?;
    let path = match root {
        Some(root) => relative_result_path(root, path).ok()?,
        None => path,
    };
    let path = path.to_str()?;
    if path.contains(['\r', '\n']) {
        return None;
    }
    let line = position.line;
    Some(match match_column(position, coordinates) {
        Some(column) => format!("{path}:{line}:{column}"),
        None => format!("{path}:{line}"),
    })
}

fn escaped_match_text(text: &str) -> String {
    regex::escape(text)
        .replace('\r', r"\r")
        .replace('\n', r"\n")
        .replace('\t', r"\t")
}

pub(super) fn matched_text_condition(text: &str, exclude: bool) -> crate::query::Predicate {
    use crate::query::Predicate;

    let pattern = format!("(?-i:{})", escaped_match_text(text));
    if exclude {
        Predicate::ContentRegexExcludes(pattern)
    } else {
        Predicate::ContentRegex(pattern)
    }
}

pub(super) fn occurrences_csv<'a>(
    hits: impl IntoIterator<Item = &'a crate::search::SearchHit>,
) -> Option<(String, usize)> {
    use crate::search::SearchLocation;
    let mut writer = csv::Writer::from_writer(Vec::new());
    writer
        .write_record([
            "path",
            "archive_member",
            "archive_index",
            "line",
            "character_column",
            "matched_text",
            "text_clipped",
            "list_incomplete",
            "byte_column",
            "end_line",
            "end_byte_column",
            "start_byte_offset",
            "end_byte_offset",
        ])
        .ok()?;
    let mut count = 0;
    for hit in hits {
        let Some(occurrences) = hit.explanation.occurrences.as_deref() else {
            continue;
        };
        let (path, member, index) = match &hit.location {
            SearchLocation::Native(path) => (path.to_str(), Some(""), None),
            SearchLocation::ArchiveMember {
                archive,
                member,
                index,
            } => (archive.to_str(), member.to_str(), Some(*index)),
        };
        let (Some(path), Some(member)) = (path, member) else {
            continue;
        };
        for row in &occurrences.rows {
            writer
                .serialize((
                    path,
                    member,
                    index,
                    row.line,
                    row.column,
                    &row.text,
                    row.text_clipped,
                    occurrences.incomplete,
                    row.byte_column,
                    row.end_line,
                    row.end_byte_column,
                    row.start_byte_offset,
                    row.end_byte_offset,
                ))
                .ok()?;
            count += 1;
        }
    }
    if count == 0 {
        return None;
    }
    Some((String::from_utf8(writer.into_inner().ok()?).ok()?, count))
}

pub(super) fn match_context(hit: &crate::search::SearchHit) -> Option<&str> {
    hit.explanation
        .components
        .iter()
        .find_map(|component| component.line_context.as_deref())
}

pub(super) fn match_excerpt(hit: &crate::search::SearchHit) -> Option<String> {
    use crate::display_name::visible_controls;
    use crate::search::SearchLocation;

    let context = match_context(hit)?;
    let heading = match &hit.location {
        SearchLocation::Native(path) => visible_controls(&path.to_string_lossy()).into_owned(),
        SearchLocation::ArchiveMember {
            archive, member, ..
        } => format!(
            "{}!/{}",
            visible_controls(&archive.to_string_lossy()),
            visible_controls(&member.to_string_lossy()),
        ),
    };
    Some(format!("{heading}\n{context}"))
}

#[derive(serde::Serialize)]
struct QuickfixEntry<'a> {
    filename: &'a str,
    lnum: usize,
    col: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    end_lnum: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    end_col: Option<usize>,
    text: std::borrow::Cow<'a, str>,
}

pub(super) fn result_file_url(path: &std::path::Path) -> Option<String> {
    let absolute;
    let path = if path.is_absolute() {
        path
    } else {
        absolute = std::path::absolute(path).ok()?;
        &absolute
    };
    Some(crate::clipboard::file_url(path))
}

pub(super) fn result_markdown_link(
    label: &std::path::Path,
    target: &std::path::Path,
) -> Option<String> {
    let label = label.to_string_lossy();
    let label = crate::listing_export::md_escape(&label);
    let url = result_file_url(target)?;
    Some(format!("[{label}](<{url}>)"))
}

fn format_result_path_rows(hits: &[&crate::search::SearchHit], urls: bool) -> Option<String> {
    if urls {
        return hits
            .iter()
            .map(|hit| result_file_url(hit.reveal_path()))
            .collect::<Option<Vec<_>>>()
            .map(|rows| rows.join("\n"));
    }
    let paths: Vec<_> = hits.iter().map(|hit| hit.entry.path.clone()).collect();
    Some(crate::clipboard::format(
        &paths,
        crate::clipboard::PathStyle::FullPath,
        None,
    ))
}

pub(super) fn relative_result_path<'a>(
    root: &std::path::Path,
    path: &'a std::path::Path,
) -> Result<&'a std::path::Path, String> {
    let part = path
        .strip_prefix(root)
        .map_err(|_| "A result is outside the applied search root".to_string())?;
    if !root.is_absolute()
        || part.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
    {
        return Err("Relative paths need an absolute root and contained lexical paths".into());
    }
    if part.as_os_str().is_empty() {
        return Ok(std::path::Path::new("."));
    }
    Ok(part)
}

/// Field transitions the find dialog applies after its UI pass. They are
/// plain state edits, kept out of the frame code so they can be tested.
impl FindState {
    pub(in crate::app) fn matching_archive_paths(&self, clock: SystemTime) -> Vec<PathBuf> {
        let mut seen = std::collections::HashSet::new();
        self.visible_result_order(clock)
            .into_iter()
            .filter_map(|index| match &self.results[index].location {
                crate::search::SearchLocation::ArchiveMember { archive, .. } => Some(archive),
                _ => None,
            })
            .filter(|path| seen.insert(*path))
            .cloned()
            .collect()
    }

    pub(in crate::app) fn matching_archive_members(
        &self,
        path: &std::path::Path,
    ) -> Vec<(usize, PathBuf)> {
        self.results
            .iter()
            .filter(|hit| !self.hidden_results.contains(&hit.location))
            .filter_map(|hit| match &hit.location {
                crate::search::SearchLocation::ArchiveMember {
                    archive,
                    member,
                    index,
                } if archive == path => Some((*index, member.clone())),
                _ => None,
            })
            .collect()
    }

    pub(super) fn suspend_for_archive(&mut self) {
        if self.run.take().is_some() {
            self.result_complete = false;
        }
        self.pending_rerun = false;
        self.index_rerun_after_build = false;
    }

    pub(super) fn visible_result_count(&self) -> usize {
        self.results
            .iter()
            .filter(|hit| !self.hidden_results.contains(&hit.location))
            .count()
    }

    pub(super) fn set_time_pivot(&mut self, pivot: crate::search::TimePivot, clock: SystemTime) {
        self.set_result_grouping(pivot, crate::search_order::Group::None, clock);
    }

    pub(super) fn set_result_grouping(
        &mut self,
        pivot: crate::search::TimePivot,
        group: crate::search_order::Group,
        clock: SystemTime,
    ) {
        if self.time_pivot == pivot && self.result_group == group {
            return;
        }
        let highlighted = self
            .highlighted_result
            .and_then(|row| self.visible_result_order(clock).get(row).copied())
            .map(|index| self.results[index].location.clone());
        self.time_pivot = pivot;
        self.result_group = group;
        self.highlighted_result = highlighted.and_then(|location| {
            self.visible_result_order(clock)
                .iter()
                .position(|&index| self.results[index].location == location)
        });
        self.highlight_scroll_pending = self.highlighted_result.is_some();
    }

    pub(super) fn result_group_starts(&self, clock: SystemTime) -> Vec<(usize, String)> {
        self.result_group_starts_in(&self.visible_result_order(clock), clock)
    }

    fn result_group_starts_in(&self, order: &[usize], clock: SystemTime) -> Vec<(usize, String)> {
        use crate::{
            search::{TimePivot, time_bucket},
            search_order::Group,
        };
        let (group, pivot) = self
            .result_group
            .resolve(self.time_pivot, self.result_sort.field);
        if group == Group::None && pivot == TimePivot::None {
            return Vec::new();
        }
        let mut starts = Vec::new();
        let mut previous = None;
        for (row, &index) in order.iter().enumerate() {
            let hit = &self.results[index];
            let label = if group != Group::None {
                let key = group.key(hit);
                if previous.is_some_and(|previous| group.key(previous) == key) {
                    None
                } else {
                    Some(key.label().into_owned())
                }
            } else {
                let bucket = time_bucket(hit, pivot, clock);
                if previous.is_some_and(|previous| time_bucket(previous, pivot, clock) == bucket) {
                    None
                } else {
                    Some(bucket.label().to_owned())
                }
            };
            if let Some(label) = label {
                starts.push((row, label));
            }
            previous = Some(hit);
        }
        starts
    }

    pub(super) fn result_group_summary(
        &self,
        clock: SystemTime,
        format: GroupSummaryFormat,
        selected_only: bool,
    ) -> Result<(String, usize), &'static str> {
        use crate::listing_export::{escape_controls, spreadsheet_cell};
        use std::fmt::Write;

        let mut order = self.visible_result_order(clock);
        let visible_rows = order.len();
        if selected_only {
            order.retain(|&index| {
                self.selected_results
                    .contains(&self.results[index].location)
            });
            if order.is_empty() {
                return Err("Select at least one visible result");
            }
        }
        let groups = self.result_group_starts_in(&order, clock);
        const LIMIT: usize = 1024 * 1024;
        let mut output = match format {
            GroupSummaryFormat::Tsv => {
                "Group\tFiles\tFolders\tFile bytes\tKnown allocated bytes\tFiles with unknown allocation\n".to_owned()
            }
            GroupSummaryFormat::Json => {
                let applied_query = if let Some((expression, mode, root)) = &self.last_query {
                    let root = crate::search_report::path(root, true)
                        .map_err(|_| "The applied search folder cannot be encoded")?;
                    Some(serde_json::json!({"expression": expression, "mode": mode, "root": root}))
                } else {
                    None
                };
                let (group, pivot) = self.result_group.resolve(self.time_pivot, self.result_sort.field);
                let context = serde_json::json!({
                    "applied_query": applied_query,
                    "source": self.search_source,
                    "completed": self.result_complete,
                    "running": self.searching(),
                    "truncated": self.truncated,
                    "draft_differs": self.search_draft_differs(),
                    "received_rows": self.results.len(),
                    "visible_rows": visible_rows,
                    "included_rows": order.len(),
                    "selected_only": selected_only,
                    "group": group,
                    "largest_groups_first": self.result_group_sort == crate::search_order::GroupSort::FileBytes,
                    "group_sort": self.result_group_sort,
                    "pivot": pivot,
                    "ordered_at_utc": crate::listing_export::iso_8601_utc_precise(clock),
                });
                format!("{{\"version\":1,\"context\":{context},\"groups\":[")
            }
        };
        if output.len() > LIMIT - 3 {
            return Err("Group summary exceeds 1 MiB");
        }
        for (index, (start, label)) in groups.iter().enumerate() {
            let end = groups.get(index + 1).map_or(order.len(), |(row, _)| *row);
            let mut summary = ResultGroupSummary::default();
            for &hit in &order[*start..end] {
                summary.add(&self.results[hit]);
            }
            let allocated = (summary.unknown_allocation < summary.files)
                .then(|| summary.allocated_bytes.to_string());
            match format {
                GroupSummaryFormat::Tsv => {
                    let label = escape_controls(label);
                    writeln!(
                        output,
                        "{}\t{}\t{}\t{}\t{}\t{}",
                        spreadsheet_cell(&label),
                        summary.files,
                        summary.folders,
                        summary.file_bytes,
                        allocated.as_deref().unwrap_or_default(),
                        summary.unknown_allocation
                    )
                    .expect("writing to String cannot fail");
                }
                GroupSummaryFormat::Json => {
                    if index != 0 {
                        output.push(',');
                    }
                    let row = JsonGroupSummary {
                        group: label,
                        files: summary.files,
                        folders: summary.folders,
                        file_bytes: summary.file_bytes.to_string(),
                        known_allocated_bytes: allocated,
                        files_with_unknown_allocation: summary.unknown_allocation,
                    };
                    output.push_str(
                        &serde_json::to_string(&row)
                            .map_err(|_| "Could not encode group summary")?,
                    );
                }
            }
            if output.len() > LIMIT - 3 {
                return Err("Group summary exceeds 1 MiB");
            }
        }
        if matches!(format, GroupSummaryFormat::Json) {
            output.push_str("]}\n");
        }
        Ok((output, groups.len()))
    }

    pub(super) fn jump_to_adjacent_result_group(
        &mut self,
        clock: SystemTime,
        forward: bool,
    ) -> bool {
        let groups = self.result_group_starts(clock);
        let target = if let Some(row) = self.highlighted_result {
            let current = groups.partition_point(|(start, _)| *start <= row);
            if forward {
                groups.get(current)
            } else {
                current.checked_sub(2).and_then(|index| groups.get(index))
            }
        } else if forward {
            groups.first()
        } else {
            groups.last()
        };
        let Some((row, _)) = target else {
            return false;
        };
        self.highlighted_result = Some(*row);
        self.highlight_scroll_pending = true;
        true
    }

    pub(super) fn result_folders_visible(&self) -> bool {
        self.show_result_folders
            .unwrap_or(self.result_sort.field == crate::search_order::Field::ParentFolder)
    }

    pub(super) fn set_result_group_sort(
        &mut self,
        sort: crate::search_order::GroupSort,
        clock: SystemTime,
    ) {
        if sort == self.result_group_sort {
            return;
        }
        let highlighted = self
            .highlighted_result
            .and_then(|row| self.visible_result_order(clock).get(row).copied());
        self.result_group_sort = sort;
        self.highlighted_result = highlighted.and_then(|index| {
            self.visible_result_order(clock)
                .iter()
                .position(|&candidate| candidate == index)
        });
        self.highlight_scroll_pending = self.highlighted_result.is_some();
    }

    /// The location of the highlighted result, so a reorder of `results` can
    /// keep the same file highlighted instead of the same row number.
    pub(super) fn capture_highlight(
        &self,
        clock: SystemTime,
    ) -> Option<crate::search::SearchLocation> {
        let index = *self
            .visible_result_order(clock)
            .get(self.highlighted_result?)?;
        self.results.get(index).map(|hit| hit.location.clone())
    }

    pub(super) fn restore_highlight(
        &mut self,
        location: Option<crate::search::SearchLocation>,
        clock: SystemTime,
    ) {
        self.highlighted_result = location.and_then(|location| {
            self.visible_result_order(clock)
                .iter()
                .position(|&index| self.results[index].location == location)
        });
        self.highlight_scroll_pending = self.highlighted_result.is_some();
    }

    pub(super) fn set_result_sort(&mut self, sort: crate::search_order::Sort, clock: SystemTime) {
        if self.result_sort == sort {
            return;
        }
        let highlighted = self
            .highlighted_result
            .and_then(|row| self.visible_result_order(clock).get(row).copied())
            .map(|index| self.results[index].location.clone());
        self.result_sort = sort;
        self.highlighted_result = highlighted.and_then(|location| {
            self.visible_result_order(clock)
                .iter()
                .position(|&index| self.results[index].location == location)
        });
        self.highlight_scroll_pending = self.highlighted_result.is_some();
    }
    pub(super) fn visible_result_order(&self, clock: SystemTime) -> Vec<usize> {
        let (group, pivot) = self
            .result_group
            .resolve(self.time_pivot, self.result_sort.field);
        let mut order = crate::search_order::order(&self.results, pivot, self.result_sort, clock);
        order.retain(|&index| !self.hidden_results.contains(&self.results[index].location));
        if group != crate::search_order::Group::None {
            let descending = self.result_group == crate::search_order::Group::SameAsSort
                && self.result_sort.descending;
            order.sort_by(|&a, &b| {
                group
                    .key(&self.results[a])
                    .compare(&group.key(&self.results[b]), descending)
            });
        }
        use crate::search_order::GroupSort;
        if self.result_group_sort != GroupSort::Default
            && (group != crate::search_order::Group::None
                || pivot != crate::search::TimePivot::None)
        {
            let mut groups: Vec<_> = order
                .chunk_by(|&a, &b| {
                    if group != crate::search_order::Group::None {
                        group.key(&self.results[a]) == group.key(&self.results[b])
                    } else {
                        crate::search::time_bucket(&self.results[a], pivot, clock)
                            == crate::search::time_bucket(&self.results[b], pivot, clock)
                    }
                })
                .collect();
            groups.sort_by_cached_key(|indices| {
                let (unknown, metric) = match self.result_group_sort {
                    GroupSort::Default => (false, 0),
                    GroupSort::ResultCount | GroupSort::ResultCountAscending => {
                        (false, indices.len() as u128)
                    }
                    GroupSort::FileBytes
                    | GroupSort::FileBytesAscending
                    | GroupSort::AllocatedBytes
                    | GroupSort::AllocatedBytesAscending => {
                        let mut summary = ResultGroupSummary::default();
                        for &index in *indices {
                            summary.add(&self.results[index]);
                        }
                        if matches!(
                            self.result_group_sort,
                            GroupSort::AllocatedBytes | GroupSort::AllocatedBytesAscending
                        ) {
                            (
                                summary.unknown_allocation == summary.files,
                                summary.allocated_bytes,
                            )
                        } else {
                            (false, summary.file_bytes)
                        }
                    }
                };
                let sort_key = if self.result_group_sort.ascending() {
                    metric
                } else {
                    u128::MAX - metric
                };
                (unknown, sort_key)
            });
            return groups.into_iter().flatten().copied().collect();
        }
        order
    }

    pub(super) fn visible_selected_result_count(&self) -> usize {
        self.results
            .iter()
            .filter(|hit| {
                !self.hidden_results.contains(&hit.location)
                    && self.selected_results.contains(&hit.location)
            })
            .count()
    }

    pub(super) fn selected_result_tab_targets(&self, clock: SystemTime) -> Vec<PathBuf> {
        self.result_tab_targets_where(clock, |location| self.selected_results.contains(location))
    }

    pub(super) fn path_list_tab_targets(
        &self,
        preview: &ResultPathListPreview<'_>,
        require_all_paths: bool,
        clock: SystemTime,
    ) -> Vec<PathBuf> {
        if !preview.can_apply(require_all_paths) {
            return Vec::new();
        }
        let locations: std::collections::HashSet<_> = preview.matches.iter().collect();
        self.result_tab_targets_where(clock, |location| locations.contains(location))
    }

    pub(super) fn path_list_folder_targets(
        &self,
        preview: &ResultPathListPreview<'_>,
        require_all_paths: bool,
        clock: SystemTime,
    ) -> Vec<PathBuf> {
        if !preview.can_apply(require_all_paths) {
            return Vec::new();
        }
        let locations: std::collections::HashSet<_> = preview.matches.iter().collect();
        let mut seen = std::collections::HashSet::new();
        self.visible_result_order(clock)
            .into_iter()
            .map(|index| &self.results[index])
            .filter_map(|hit| {
                let crate::search::SearchLocation::Native(path) = &hit.location else {
                    return None;
                };
                (hit.entry.is_dir && locations.contains(&hit.location) && seen.insert(path))
                    .then(|| path.clone())
            })
            .collect()
    }

    fn result_tab_targets_where(
        &self,
        clock: SystemTime,
        includes: impl Fn(&crate::search::SearchLocation) -> bool,
    ) -> Vec<PathBuf> {
        self.visible_result_order(clock)
            .into_iter()
            .filter(|&index| includes(&self.results[index].location))
            .map(|index| self.results[index].reveal_path().to_path_buf())
            .collect()
    }

    pub(super) fn selected_result_folders(&self, clock: SystemTime) -> Vec<PathBuf> {
        let mut seen = std::collections::HashSet::new();
        self.visible_result_order(clock)
            .iter()
            .map(|&index| &self.results[index])
            .filter(|hit| self.selected_results.contains(&hit.location))
            .filter_map(|hit| hit.reveal_path().parent())
            .filter(|folder| seen.insert(*folder))
            .map(std::path::Path::to_path_buf)
            .collect()
    }

    pub(super) fn visible_result_group_targets(
        &self,
        group: crate::search_order::Group,
        key: &crate::search_order::GroupKey<'_>,
        clock: SystemTime,
    ) -> Vec<PathBuf> {
        self.visible_result_targets_where(clock, |hit| &group.key(hit) == key)
    }

    pub(super) fn visible_result_targets_where(
        &self,
        clock: SystemTime,
        mut matches: impl FnMut(&crate::search::SearchHit) -> bool,
    ) -> Vec<PathBuf> {
        self.visible_result_order(clock)
            .into_iter()
            .map(|index| &self.results[index])
            .filter(|hit| matches(hit))
            .map(|hit| hit.reveal_path().to_path_buf())
            .collect()
    }

    pub(super) fn visible_result_locations_where(
        &self,
        matches: impl Fn(&crate::search::SearchHit) -> bool,
    ) -> Vec<crate::search::SearchLocation> {
        self.results
            .iter()
            .filter(|hit| !self.hidden_results.contains(&hit.location) && matches(hit))
            .map(|hit| hit.location.clone())
            .collect()
    }

    pub(super) fn visible_result_group_summary(
        &self,
        matches: impl Fn(&crate::search::SearchHit) -> bool,
    ) -> ResultGroupSummary {
        let mut summary = ResultGroupSummary::default();
        for hit in self
            .results
            .iter()
            .filter(|hit| !self.hidden_results.contains(&hit.location) && matches(hit))
        {
            summary.add(hit);
        }
        summary
    }

    pub(super) fn group_paths_clipboard(
        &self,
        clock: SystemTime,
        urls: bool,
        matches: impl Fn(&crate::search::SearchHit) -> bool,
    ) -> Option<(String, usize)> {
        let hits: Vec<_> = self
            .visible_result_order(clock)
            .into_iter()
            .map(|index| &self.results[index])
            .filter(|hit| matches(hit))
            .collect();
        if hits.is_empty() {
            return None;
        }
        Some((format_result_path_rows(&hits, urls)?, hits.len()))
    }

    fn match_location_root(&self) -> Result<Option<&std::path::Path>, &'static str> {
        if !self.match_locations_relative_paths {
            return Ok(None);
        }
        self.last_query
            .as_ref()
            .map(|(_, _, root)| Some(root.as_path()))
            .ok_or("Relative match paths need an applied search folder")
    }

    pub(super) fn copyable_match_location(&self, hit: &crate::search::SearchHit) -> Option<String> {
        match_location(
            hit,
            self.match_location_coordinates,
            self.match_location_root().ok()?,
        )
    }

    pub(super) fn nul_match_locations(
        &self,
        clock: SystemTime,
        selected_only: bool,
    ) -> Result<(Vec<u8>, usize), String> {
        use std::io::Write as _;

        let root = self.match_location_root()?;
        let mut bytes = Vec::new();
        let mut count = 0;
        for index in self.visible_result_order(clock) {
            let hit = &self.results[index];
            if selected_only && !self.selected_results.contains(&hit.location) {
                continue;
            }
            let Some((path, position)) = native_match_position(hit) else {
                continue;
            };
            let path = match root {
                Some(root) => relative_result_path(root, path)?,
                None => path,
            };
            #[cfg(unix)]
            let path = path.as_os_str().as_encoded_bytes();
            #[cfg(not(unix))]
            let path = path
                .to_str()
                .ok_or("A match path cannot be represented as UTF-8")?
                .as_bytes();
            if path.contains(&0) {
                return Err("A match path contains a NUL byte".into());
            }
            bytes.extend_from_slice(path);
            bytes.push(0);
            let line = position.line;
            match match_column(position, self.match_location_coordinates) {
                Some(column) => writeln!(bytes, "{line}:{column}"),
                None => writeln!(bytes, "{line}"),
            }
            .expect("writing to Vec cannot fail");
            count += 1;
        }
        if count == 0 {
            return Err("No native results have match locations".into());
        }
        Ok((bytes, count))
    }

    pub(super) fn result_nul_paths(
        &self,
        clock: SystemTime,
        selected_only: bool,
        relative: bool,
        include_archive_paths: bool,
        prefix_relative: bool,
    ) -> Result<(Vec<u8>, usize), String> {
        let root = if relative {
            Some(
                &self
                    .last_query
                    .as_ref()
                    .ok_or("Relative paths need results bound to an applied search root")?
                    .2,
            )
        } else {
            None
        };
        let mut bytes = Vec::new();
        let mut count = 0;
        let mut seen = std::collections::HashSet::new();
        for index in self.visible_result_order(clock) {
            let location = &self.results[index].location;
            if selected_only && !self.selected_results.contains(location) {
                continue;
            }
            let path = match location {
                crate::search::SearchLocation::Native(path) => path,
                crate::search::SearchLocation::ArchiveMember { archive, .. }
                    if include_archive_paths =>
                {
                    archive
                }
                crate::search::SearchLocation::ArchiveMember { .. } => {
                    return Err("Enable archive container paths or use a report format for archive members.".into());
                }
            };
            if include_archive_paths && !seen.insert(path) {
                continue;
            }
            if !path.is_absolute() {
                return Err("A result does not have a valid absolute file path".into());
            }
            let path = match root {
                Some(root) => relative_result_path(root, path)?,
                None => path,
            };
            #[cfg(unix)]
            let raw = path.as_os_str().as_encoded_bytes();
            #[cfg(not(unix))]
            let raw = path
                .to_str()
                .ok_or("A result path cannot be represented as UTF-8")?
                .as_bytes();
            if raw.contains(&0) {
                return Err("A result does not have a valid file path".into());
            }
            if relative && prefix_relative {
                bytes.extend_from_slice(if cfg!(windows) { b".\\" } else { b"./" });
            }
            bytes.extend_from_slice(raw);
            bytes.push(0);
            count += 1;
        }
        Ok((bytes, count))
    }

    pub(super) fn prepare_result_copy(
        &mut self,
        clock: SystemTime,
        selected_only: bool,
    ) -> Option<(String, usize)> {
        self.result_action_error = None;
        if matches!(
            self.result_copy_format,
            FindCopyFormat::DetailsJson
                | FindCopyFormat::DetailsJsonLines
                | FindCopyFormat::RelativePaths
                | FindCopyFormat::ExactNameList
                | FindCopyFormat::CustomTemplate
        ) {
            let result = match self.result_copy_format {
                FindCopyFormat::RelativePaths => {
                    self.result_relative_paths_clipboard(clock, selected_only)
                }
                FindCopyFormat::ExactNameList => self.result_exact_name_list(clock, selected_only),
                FindCopyFormat::CustomTemplate => {
                    self.formatted_results(clock, selected_only, false)
                }
                _ => self.result_json(clock, selected_only),
            };
            match result {
                Ok(value) => value,
                Err(error) => {
                    self.result_action_error = Some(error);
                    None
                }
            }
        } else {
            let result = if selected_only {
                self.selected_result_paths_clipboard(clock)
            } else {
                self.visible_result_paths_clipboard(clock)
            };
            if result.is_none()
                && matches!(
                    self.result_copy_format,
                    FindCopyFormat::MatchLocations
                        | FindCopyFormat::VimQuickfix
                        | FindCopyFormat::MatchDetailsCsv
                )
            {
                self.result_action_error =
                    Some("No exportable match locations in these results".into());
            }
            if result.is_none() && self.result_copy_format == FindCopyFormat::MatchOccurrencesCsv {
                self.result_action_error = Some("No exportable occurrences. Enable List literal and regex matches and run the search.".into());
            }
            if result.is_none() && self.result_copy_format == FindCopyFormat::MatchExcerpts {
                self.result_action_error = Some("No match excerpts in these results".into());
            }
            if result.is_none()
                && matches!(
                    self.result_copy_format,
                    FindCopyFormat::MatchText
                        | FindCopyFormat::UniqueMatchText
                        | FindCopyFormat::MatchTextCounts
                )
            {
                self.result_action_error = Some("No retained matched text in these results".into());
            }
            result
        }
    }
    pub(super) fn formatted_results(
        &self,
        clock: SystemTime,
        selected_only: bool,
        nul_terminated: bool,
    ) -> Result<Option<(String, usize)>, String> {
        let rows = self
            .visible_result_order(clock)
            .into_iter()
            .map(|index| &self.results[index])
            .filter(|hit| !selected_only || self.selected_results.contains(&hit.location))
            .map(super::result_template::Row::from);
        let root = self.last_query.as_ref().map(|(_, _, root)| root.as_path());
        super::result_template::format(&self.result_template, rows, root, nul_terminated)
    }

    pub(super) fn result_template_example(&self) -> Result<Option<String>, String> {
        let row = self
            .results
            .iter()
            .find(|hit| !self.hidden_results.contains(&hit.location))
            .map(super::result_template::Row::from);
        let root = self.last_query.as_ref().map(|(_, _, root)| root.as_path());
        super::result_template::format(&self.result_template, row.into_iter(), root, false)
            .map(|example| example.map(|(text, _)| text))
    }

    fn result_exact_name_list(
        &self,
        clock: SystemTime,
        selected_only: bool,
    ) -> Result<Option<(String, usize)>, String> {
        let mut seen = std::collections::HashSet::new();
        let mut names = Vec::new();
        let mut bytes = 0;
        for index in self.visible_result_order(clock) {
            let hit = &self.results[index];
            if selected_only && !self.selected_results.contains(&hit.location) {
                continue;
            }
            let name = hit
                .entry
                .path
                .file_name()
                .and_then(std::ffi::OsStr::to_str)
                .ok_or("A result has no UTF-8 name")?;
            if name.contains(['\r', '\n']) {
                return Err(
                    "An exact name list cannot represent a name containing a line break".into(),
                );
            }
            if seen.insert(name) {
                bytes += name.len() + usize::from(!names.is_empty());
                if bytes > crate::name_list::MAX_BYTES
                    || names.len() == crate::query::MAX_ALTERNATIVE_TERMS
                {
                    return Err("Exact name lists allow up to 64 distinct names and 64 KiB".into());
                }
                names.push(name);
            }
        }
        if names.is_empty() {
            return Ok(None);
        }
        let text = names.join("\n");
        super::parse_exact_search_names(&text)?;
        Ok(Some((text, names.len())))
    }

    fn result_relative_paths_clipboard(
        &self,
        clock: SystemTime,
        selected_only: bool,
    ) -> Result<Option<(String, usize)>, String> {
        let hits: Vec<_> = self
            .visible_result_order(clock)
            .into_iter()
            .filter(|&i| {
                !selected_only || self.selected_results.contains(&self.results[i].location)
            })
            .map(|i| &self.results[i])
            .collect();
        if hits.is_empty() {
            return Ok(None);
        }
        let paths = hits
            .iter()
            .map(|hit| self.result_relative_path(&hit.location).map(PathBuf::from))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Some((
            crate::clipboard::format(&paths, crate::clipboard::PathStyle::FullPath, None),
            hits.len(),
        )))
    }

    pub(super) fn result_relative_path(
        &self,
        location: &crate::search::SearchLocation,
    ) -> Result<String, String> {
        let Some((_, _, root)) = &self.last_query else {
            return Err("Relative paths need results bound to an applied search root".into());
        };
        let relative = |path: &std::path::Path| -> Result<String, String> {
            let part = relative_result_path(root, path)?;
            part.to_str()
                .map(str::to_owned)
                .ok_or_else(|| "A relative path cannot be represented as UTF-8 text".into())
        };
        match location {
            crate::search::SearchLocation::Native(path) => relative(path),
            crate::search::SearchLocation::ArchiveMember {
                archive, member, ..
            } => {
                if member.is_absolute()
                    || member.components().any(|c| {
                        matches!(
                            c,
                            std::path::Component::ParentDir
                                | std::path::Component::RootDir
                                | std::path::Component::Prefix(_)
                        )
                    })
                {
                    return Err("An archive member has no contained relative path".into());
                }
                let archive = relative(archive)?;
                let member = member.to_str().ok_or_else(|| {
                    "An archive member cannot be represented as UTF-8 text".to_string()
                })?;
                Ok(format!("{archive}!/{member}"))
            }
        }
    }

    pub(super) fn result_json(
        &self,
        clock: SystemTime,
        selected_only: bool,
    ) -> Result<Option<(String, usize)>, String> {
        let Some((expression, mode, root)) = &self.last_query else {
            return Err("Search JSON needs results bound to an applied query".into());
        };
        let hits: Vec<_> = self
            .visible_result_order(clock)
            .into_iter()
            .filter(|&i| {
                !selected_only || self.selected_results.contains(&self.results[i].location)
            })
            .map(|i| &self.results[i])
            .collect();
        if selected_only && hits.is_empty() {
            return Ok(None);
        }
        let context = crate::search_report::Context {
            expression,
            mode: *mode,
            root,
            generation: self.generation,
            source: &self.search_source,
            completed: self.result_complete,
            running: self.searching(),
            pending_rerun: self.pending_rerun,
            draft_differs: self.search_draft_differs(),
            scanned: self.scanned,
            matched: self.matched,
            skipped: self.content_skipped,
            truncated: self.truncated,
            result_limit: self.applied_result_limit,
            archive_error: self.archive_error.as_deref(),
            received_rows: self.results.len(),
            visible_rows: self.visible_result_count(),
            visible_selected_rows: self.visible_selected_result_count(),
            pivot: self
                .result_group
                .resolve(self.time_pivot, self.result_sort.field)
                .1,
            group_same_as_sort: self.result_group == crate::search_order::Group::SameAsSort,
            group_results_by_folder: self
                .result_group
                .resolve(self.time_pivot, self.result_sort.field)
                .0
                == crate::search_order::Group::Folder,
            group_results_by_extension: self
                .result_group
                .resolve(self.time_pivot, self.result_sort.field)
                .0
                == crate::search_order::Group::Extension,
            result_sort: self.result_sort,
            group_results_by_size: self
                .result_group
                .resolve(self.time_pivot, self.result_sort.field)
                .0
                == crate::search_order::Group::Size,
            group_results_by_allocated_size: self
                .result_group
                .resolve(self.time_pivot, self.result_sort.field)
                .0
                == crate::search_order::Group::Allocated,
            group_results_by_name_initial: self
                .result_group
                .resolve(self.time_pivot, self.result_sort.field)
                .0
                == crate::search_order::Group::NameInitial,
            group_results_by_kind: self
                .result_group
                .resolve(self.time_pivot, self.result_sort.field)
                .0
                == crate::search_order::Group::Kind,
            group_results_by_archive: self.result_group == crate::search_order::Group::Archive,
            group_results_by_archive_folder: self.result_group
                == crate::search_order::Group::ArchiveFolder,
            selected_only,
            ordered_at_utc: crate::listing_export::iso_8601_utc_precise(clock),
        };
        let count = hits.len();
        let report = if self.result_copy_format == FindCopyFormat::DetailsJsonLines {
            crate::search_report::json_lines(&context, &hits)
        } else {
            crate::search_report::json(&context, &hits)
        };
        report.map(|text| Some((text, count)))
    }

    pub(super) fn visible_result_paths_clipboard(
        &self,
        clock: SystemTime,
    ) -> Option<(String, usize)> {
        self.result_paths_clipboard(clock, false)
    }

    pub(super) fn selected_result_paths_clipboard(
        &self,
        clock: SystemTime,
    ) -> Option<(String, usize)> {
        self.result_paths_clipboard(clock, true)
    }

    fn result_paths_clipboard(
        &self,
        clock: SystemTime,
        selected_only: bool,
    ) -> Option<(String, usize)> {
        let hits: Vec<_> = self
            .visible_result_order(clock)
            .into_iter()
            .filter(|&index| {
                !selected_only
                    || self
                        .selected_results
                        .contains(&self.results[index].location)
            })
            .map(|index| &self.results[index])
            .collect();
        if hits.is_empty() {
            return None;
        }
        let text = match self.result_copy_format {
            FindCopyFormat::CustomTemplate => {
                return self
                    .formatted_results(clock, selected_only, false)
                    .ok()
                    .flatten();
            }
            FindCopyFormat::ExactNameList => {
                return self
                    .result_exact_name_list(clock, selected_only)
                    .ok()
                    .flatten();
            }
            FindCopyFormat::RelativePaths => {
                return self
                    .result_relative_paths_clipboard(clock, selected_only)
                    .ok()
                    .flatten();
            }
            FindCopyFormat::DetailsJson | FindCopyFormat::DetailsJsonLines => {
                return self.result_json(clock, selected_only).ok().flatten();
            }
            FindCopyFormat::ParentFolders => {
                let paths = hits
                    .iter()
                    .map(|hit| std::path::absolute(hit.reveal_path()).ok())
                    .collect::<Option<Vec<_>>>()?;
                let paths: Vec<_> = paths
                    .into_iter()
                    .filter(|path| path.parent().is_some())
                    .collect();
                if paths.is_empty() {
                    return None;
                }
                let text =
                    crate::clipboard::format(&paths, crate::clipboard::PathStyle::ParentPath, None);
                let count = text.lines().count();
                return Some((text, count));
            }
            FindCopyFormat::VimQuickfix => {
                let mut entries = Vec::new();
                for hit in hits {
                    if let crate::search::SearchLocation::Native(path) = &hit.location
                        && let Some(filename) = path.to_str()
                        && let Some(occurrences) = &hit.explanation.occurrences
                        && !occurrences.rows.is_empty()
                    {
                        entries.extend(occurrences.rows.iter().map(|row| {
                            QuickfixEntry {
                                filename,
                                lnum: row.line,
                                col: row.byte_column,
                                end_lnum: (row.end_line > row.line).then_some(row.end_line),
                                end_col: (row.end_line > row.line
                                    || row.end_byte_column > row.byte_column)
                                    .then_some(row.end_byte_column),
                                text: crate::display_name::truncate_path(&row.text, 160),
                            }
                        }));
                        continue;
                    }
                    let Some((path, position)) = native_match_position(hit) else {
                        continue;
                    };
                    let Some(filename) = path.to_str() else {
                        continue;
                    };
                    let text = hit
                        .explanation
                        .first_match_text
                        .as_deref()
                        .map_or(std::borrow::Cow::Borrowed("Search match"), |text| {
                            crate::display_name::truncate_path(text, 160)
                        });
                    entries.push(QuickfixEntry {
                        filename,
                        lnum: position.line,
                        col: position.byte_column,
                        end_lnum: (position.end_line > position.line).then_some(position.end_line),
                        end_col: (position.end_line > position.line
                            || position.end_byte_column > position.byte_column)
                            .then_some(position.end_byte_column),
                        text,
                    });
                }
                if entries.is_empty() {
                    return None;
                }
                return Some((serde_json::to_string(&entries).ok()?, entries.len()));
            }
            FindCopyFormat::MatchOccurrencesCsv => return occurrences_csv(hits),
            FindCopyFormat::MatchDetailsCsv => {
                use crate::search::SearchLocation;
                let mut writer = csv::Writer::from_writer(Vec::new());
                writer
                    .write_record([
                        "path",
                        "archive_member",
                        "line",
                        "byte_column",
                        "end_line",
                        "end_byte_column",
                        "matched_text",
                    ])
                    .ok()?;
                let mut count = 0;
                for hit in hits {
                    let Some(position) = hit
                        .explanation
                        .components
                        .iter()
                        .find_map(|component| component.position)
                    else {
                        continue;
                    };
                    let (path, member) = match &hit.location {
                        SearchLocation::Native(path) => (path.to_str(), Some("")),
                        SearchLocation::ArchiveMember {
                            archive, member, ..
                        } => (archive.to_str(), member.to_str()),
                    };
                    let (Some(path), Some(member)) = (path, member) else {
                        continue;
                    };
                    writer
                        .serialize((
                            path,
                            member,
                            position.line,
                            position.byte_column,
                            position.end_line,
                            position.end_byte_column,
                            hit.explanation
                                .first_match_text
                                .as_deref()
                                .unwrap_or_default(),
                        ))
                        .ok()?;
                    count += 1;
                }
                if count == 0 {
                    return None;
                }
                return Some((String::from_utf8(writer.into_inner().ok()?).ok()?, count));
            }
            FindCopyFormat::MatchTextCounts => {
                let mut indices = std::collections::HashMap::new();
                let mut counts: Vec<(&str, usize)> = Vec::new();
                for text in hits
                    .iter()
                    .filter_map(|hit| hit.explanation.first_match_text.as_deref())
                {
                    let index = *indices.entry(text).or_insert_with(|| {
                        counts.push((text, 0));
                        counts.len() - 1
                    });
                    counts[index].1 += 1;
                }
                if counts.is_empty() {
                    return None;
                }
                counts.sort_by_key(|&(_, count)| std::cmp::Reverse(count));
                let mut writer = csv::Writer::from_writer(Vec::new());
                writer.write_record(["matched_text", "result_count"]).ok()?;
                for (text, count) in &counts {
                    writer.write_record([*text, &count.to_string()]).ok()?;
                }
                let text = String::from_utf8(writer.into_inner().ok()?).ok()?;
                return Some((text, counts.len()));
            }
            FindCopyFormat::MatchText | FindCopyFormat::UniqueMatchText => {
                let unique = self.result_copy_format == FindCopyFormat::UniqueMatchText;
                let mut seen = std::collections::HashSet::new();
                let rows: Vec<_> = hits
                    .into_iter()
                    .filter_map(|hit| hit.explanation.first_match_text.as_deref())
                    .filter(|text| !unique || seen.insert(*text))
                    .collect();
                return (!rows.is_empty()).then(|| (rows.join("\n"), rows.len()));
            }
            FindCopyFormat::MatchExcerpts => {
                let rows: Vec<_> = hits.into_iter().filter_map(match_excerpt).collect();
                return (!rows.is_empty()).then(|| (rows.join("\n\n"), rows.len()));
            }
            FindCopyFormat::MatchLocations => {
                let root = self.match_location_root().ok()?;
                let rows: Vec<_> = hits
                    .into_iter()
                    .filter_map(|hit| match_location(hit, self.match_location_coordinates, root))
                    .collect();
                return (!rows.is_empty()).then(|| (rows.join("\n"), rows.len()));
            }
            FindCopyFormat::FileUrls => format_result_path_rows(&hits, true)?,
            FindCopyFormat::MarkdownLinks => {
                let mut links = String::new();
                for (index, hit) in hits.iter().enumerate() {
                    let link = result_markdown_link(&hit.entry.path, hit.reveal_path())?;
                    if index > 0 {
                        links.push('\n');
                    }
                    links.push_str("- ");
                    links.push_str(&link);
                }
                links
            }
            FindCopyFormat::DetailsCsv => crate::listing_export::search_csv(
                &hits.iter().map(|hit| &hit.entry).collect::<Vec<_>>(),
            ),
            FindCopyFormat::DetailsTsv => crate::listing_export::search_tsv(
                &hits.iter().map(|hit| &hit.entry).collect::<Vec<_>>(),
            ),
            FindCopyFormat::DetailsMarkdown => crate::listing_export::search_markdown(
                &hits.iter().map(|hit| &hit.entry).collect::<Vec<_>>(),
            ),
            FindCopyFormat::ShellArguments => hits
                .iter()
                .map(|hit| crate::clipboard::shell_quote(&hit.reveal_path().to_string_lossy()))
                .collect::<Vec<_>>()
                .join(" "),
            FindCopyFormat::Paths => format_result_path_rows(&hits, false)?,
            FindCopyFormat::Names | FindCopyFormat::NamesWithoutExtension => {
                let paths: Vec<_> = hits.iter().map(|hit| hit.entry.path.clone()).collect();
                let style = if self.result_copy_format == FindCopyFormat::Names {
                    crate::clipboard::PathStyle::NameOnly
                } else {
                    crate::clipboard::PathStyle::NameWithoutExtension
                };
                crate::clipboard::format(&paths, style, None)
            }
        };
        Some((text, hits.len()))
    }

    pub(super) fn select_all_visible_results(&mut self) {
        self.selected_results = self
            .results
            .iter()
            .filter(|hit| !self.hidden_results.contains(&hit.location))
            .map(|hit| hit.location.clone())
            .collect();
        self.result_selection_anchor = None;
    }

    pub(super) fn invert_visible_result_selection_for(
        &mut self,
        target: crate::panel::SelectionTarget,
    ) {
        self.edit_visible_result_selection_for(target, super::results::GroupSelectionEdit::Invert);
    }

    pub(super) fn edit_visible_result_selection_for(
        &mut self,
        target: crate::panel::SelectionTarget,
        edit: super::results::GroupSelectionEdit,
    ) {
        use super::results::GroupSelectionEdit;
        self.selected_results = self
            .results
            .iter()
            .filter(|hit| {
                !self.hidden_results.contains(&hit.location) && {
                    let selected = self.selected_results.contains(&hit.location);
                    if target.accepts(hit.entry.is_dir) {
                        match edit {
                            GroupSelectionEdit::Add => true,
                            GroupSelectionEdit::Remove => false,
                            GroupSelectionEdit::Invert => !selected,
                        }
                    } else {
                        selected
                    }
                }
            })
            .map(|hit| hit.location.clone())
            .collect();
        self.result_selection_anchor = None;
    }

    pub(super) fn results_match_current_root(&self) -> bool {
        self.last_query
            .as_ref()
            .is_none_or(|(_, _, root)| root == &self.root)
    }

    pub(super) fn remember_result_selection(&mut self) -> bool {
        if !self.results_match_current_root() {
            return false;
        }
        let locations: std::collections::HashSet<_> = self
            .results
            .iter()
            .filter(|hit| {
                !self.hidden_results.contains(&hit.location)
                    && self.selected_results.contains(&hit.location)
            })
            .map(|hit| hit.location.clone())
            .collect();
        if locations.is_empty() {
            return false;
        }
        self.remembered_result_selection = Some(FindResultSelection {
            root: self.root.clone(),
            locations,
        });
        true
    }

    pub(super) fn restorable_result_selection_count(&self) -> usize {
        if !self.results_match_current_root() {
            return 0;
        }
        let Some(remembered) = self
            .remembered_result_selection
            .as_ref()
            .filter(|saved| saved.root == self.root)
        else {
            return 0;
        };
        self.results
            .iter()
            .filter(|hit| {
                !self.hidden_results.contains(&hit.location)
                    && remembered.locations.contains(&hit.location)
            })
            .count()
    }

    pub(super) fn restore_result_selection(&mut self) -> bool {
        self.apply_remembered_result_selection(ResultSelectionSetEdit::Replace)
    }

    pub(super) fn apply_remembered_result_selection(
        &mut self,
        edit: ResultSelectionSetEdit,
    ) -> bool {
        if !self.results_match_current_root() {
            return false;
        }
        let Some(remembered) = self
            .remembered_result_selection
            .as_ref()
            .filter(|saved| saved.root == self.root)
        else {
            return false;
        };
        let locations: std::collections::HashSet<_> = self
            .results
            .iter()
            .filter(|hit| {
                !self.hidden_results.contains(&hit.location)
                    && remembered.locations.contains(&hit.location)
            })
            .map(|hit| hit.location.clone())
            .collect();
        self.apply_result_selection_set(locations, edit)
    }

    fn apply_result_selection_set(
        &mut self,
        locations: std::collections::HashSet<crate::search::SearchLocation>,
        edit: ResultSelectionSetEdit,
    ) -> bool {
        if locations.is_empty() {
            return false;
        }
        match edit {
            ResultSelectionSetEdit::Replace => self.selected_results = locations,
            ResultSelectionSetEdit::Add => self.selected_results.extend(locations),
            ResultSelectionSetEdit::Intersect => self
                .selected_results
                .retain(|location| locations.contains(location)),
            ResultSelectionSetEdit::Subtract => self
                .selected_results
                .retain(|location| !locations.contains(location)),
        }
        self.result_selection_anchor = None;
        true
    }

    pub(super) fn clear_result_selection(&mut self) {
        self.selected_results.clear();
        self.result_selection_anchor = None;
    }

    pub(super) fn select_only_result(
        &mut self,
        location: crate::search::SearchLocation,
        clock: SystemTime,
    ) -> bool {
        let order = self.visible_result_order(clock);
        let Some(row) = order
            .iter()
            .position(|&index| self.results[index].location == location)
        else {
            return false;
        };
        self.selected_results.clear();
        self.selected_results.insert(location.clone());
        self.result_selection_anchor = Some(location);
        self.highlighted_result = Some(row);
        self.highlight_scroll_pending = false;
        true
    }

    pub(super) fn select_folder_results(&mut self, folder: &std::path::Path, clock: SystemTime) {
        self.select_matching_results(clock, |hit| hit.reveal_path().parent() == Some(folder));
    }

    pub(super) fn add_folder_results(&mut self, folder: &std::path::Path) {
        self.add_matching_results(|hit| hit.reveal_path().parent() == Some(folder));
    }

    pub(super) fn add_extension_results(&mut self, extension: &str) {
        self.add_matching_results(|hit| !hit.entry.is_dir && hit.entry.extension == extension);
    }

    pub(super) fn add_results_with_selected_extensions(&mut self) {
        let extensions: std::collections::HashSet<_> = self
            .visible_selected_files()
            .map(|hit| hit.entry.extension.clone())
            .collect();
        if !extensions.is_empty() {
            self.add_matching_results(|hit| {
                !hit.entry.is_dir && extensions.contains(&hit.entry.extension)
            });
        }
    }

    pub(super) fn add_results_with_selected_stems(&mut self) {
        let stems: std::collections::HashSet<_> = self
            .visible_selected_files()
            .filter_map(|hit| hit.entry.path.file_stem().map(std::ffi::OsStr::to_owned))
            .collect();
        if !stems.is_empty() {
            self.add_matching_results(|hit| {
                !hit.entry.is_dir
                    && hit
                        .entry
                        .path
                        .file_stem()
                        .is_some_and(|stem| stems.contains(stem))
            });
        }
    }

    pub(super) fn add_results_with_selected_names(&mut self) {
        let names: std::collections::HashSet<_> = self
            .visible_selected_files()
            .filter_map(|hit| hit.entry.path.file_name().map(std::ffi::OsStr::to_owned))
            .collect();
        if !names.is_empty() {
            self.add_matching_results(|hit| {
                !hit.entry.is_dir
                    && hit
                        .entry
                        .path
                        .file_name()
                        .is_some_and(|name| names.contains(name))
            });
        }
    }

    pub(super) fn add_results_from_selected_folders(&mut self) {
        let folders: std::collections::HashSet<_> = self
            .results
            .iter()
            .filter(|hit| {
                self.selected_results.contains(&hit.location)
                    && !self.hidden_results.contains(&hit.location)
            })
            .filter_map(|hit| hit.reveal_path().parent().map(std::path::Path::to_path_buf))
            .collect();
        if !folders.is_empty() {
            self.add_matching_results(|hit| {
                hit.reveal_path()
                    .parent()
                    .is_some_and(|folder| folders.contains(folder))
            });
        }
    }

    fn visible_selected_files(&self) -> impl Iterator<Item = &crate::search::SearchHit> {
        self.results.iter().filter(|hit| {
            !hit.entry.is_dir
                && self.selected_results.contains(&hit.location)
                && !self.hidden_results.contains(&hit.location)
        })
    }

    fn add_matching_results(&mut self, matches: impl Fn(&crate::search::SearchHit) -> bool) {
        self.selected_results.extend(
            self.results
                .iter()
                .filter(|hit| !self.hidden_results.contains(&hit.location) && matches(hit))
                .map(|hit| hit.location.clone()),
        );
    }

    pub(super) fn select_ownership_results(
        &mut self,
        ownership: super::results::ResultOwnership,
        clock: SystemTime,
    ) {
        use super::results::ResultOwnership;
        self.select_matching_results(clock, |hit| match ownership {
            ResultOwnership::Owner(id) => hit.entry.owner_uid == Some(id),
            ResultOwnership::Group(id) => hit.entry.owner_gid == Some(id),
        });
    }

    pub(super) fn select_extension_results(&mut self, extension: &str, clock: SystemTime) {
        self.select_matching_results(clock, |hit| {
            !hit.entry.is_dir && hit.entry.extension == extension
        });
    }

    pub(super) fn select_stem_results(&mut self, stem: &std::ffi::OsStr, clock: SystemTime) {
        self.select_matching_results(clock, |hit| {
            !hit.entry.is_dir && hit.entry.path.file_stem() == Some(stem)
        });
    }

    pub(super) fn select_name_results(&mut self, name: &std::ffi::OsStr, clock: SystemTime) {
        self.select_matching_results(clock, |hit| {
            !hit.entry.is_dir && hit.entry.path.file_name() == Some(name)
        });
    }

    pub(super) fn deselect_matching_results(&mut self, group: &super::results::DeselectResults) {
        use super::results::DeselectResults;
        for hit in &self.results {
            let matches = match group {
                DeselectResults::Folder(folder) => {
                    hit.reveal_path().parent() == Some(folder.as_path())
                }
                DeselectResults::Name(name) => {
                    !hit.entry.is_dir && hit.entry.path.file_name() == Some(name.as_os_str())
                }
                DeselectResults::Stem(stem) => {
                    !hit.entry.is_dir && hit.entry.path.file_stem() == Some(stem.as_os_str())
                }
                DeselectResults::Extension(extension) => {
                    !hit.entry.is_dir && hit.entry.extension == *extension
                }
            };
            if matches
                && !self.hidden_results.contains(&hit.location)
                && self.selected_results.remove(&hit.location)
                && self.result_selection_anchor.as_ref() == Some(&hit.location)
            {
                self.result_selection_anchor = None;
            }
        }
    }

    fn result_mask_text<'a>(
        &self,
        hit: &'a crate::search::SearchHit,
        field: ResultMaskField,
    ) -> Option<&'a str> {
        match field {
            ResultMaskField::Name => Some(hit.entry.name.as_str()),
            ResultMaskField::MatchedText => hit.explanation.first_match_text.as_deref(),
            ResultMaskField::FullPath => hit.entry.path.to_str(),
            ResultMaskField::RelativePath => self.last_query.as_ref().and_then(|(_, _, root)| {
                relative_result_path(root, &hit.entry.path).ok()?.to_str()
            }),
        }
    }

    pub(super) fn preview_result_path_list<'a>(
        &self,
        text: &'a str,
        mode: ResultPathListMode,
    ) -> Result<ResultPathListPreview<'a>, &'static str> {
        if text.len() > RESULT_PATH_LIST_LIMIT {
            return Err("The path list exceeds 256 KiB");
        }
        let relative = mode == ResultPathListMode::Relative;
        if relative && self.last_query.is_none() {
            return Err("Relative paths need results bound to a search folder");
        }
        let mut paths = std::collections::BTreeMap::new();
        for line in text.lines().filter(|line| !line.is_empty()) {
            let path = if crate::pathname::is_file_url(line) {
                if relative {
                    return Err("File URLs require full-path mode");
                }
                crate::pathname::parse_local_file_url(line)
                    .map(PathBuf::into_os_string)
                    .map_err(|_| "Enter a valid local file URL")?
            } else if mode == ResultPathListMode::Mixed
                && super::name_import::is_relative_list_path(line)
            {
                let (_, _, root) = self
                    .last_query
                    .as_ref()
                    .ok_or("Relative paths need results bound to a search folder")?;
                root.join(line)
                    .components()
                    .collect::<PathBuf>()
                    .into_os_string()
            } else if relative {
                let path: PathBuf = std::path::Path::new(line)
                    .components()
                    .filter(|part| *part != std::path::Component::CurDir)
                    .collect();
                if path.as_os_str().is_empty() {
                    ".".into()
                } else {
                    path.into_os_string()
                }
            } else {
                std::ffi::OsString::from(line)
            };
            paths.entry(path).or_insert(line);
        }
        let mut found = std::collections::HashSet::new();
        let mut matches = Vec::new();
        if !paths.is_empty() {
            for hit in self
                .results
                .iter()
                .filter(|hit| !self.hidden_results.contains(&hit.location))
            {
                let path = if relative {
                    self.result_mask_text(hit, ResultMaskField::RelativePath)
                        .map(std::ffi::OsStr::new)
                } else {
                    Some(hit.entry.path.as_os_str())
                };
                if let Some(path) = path
                    && paths.contains_key(path)
                {
                    found.insert(path);
                    matches.push(hit.location.clone());
                }
            }
        }
        Ok(ResultPathListPreview {
            matches,
            missing_paths: paths
                .into_iter()
                .filter_map(|(path, line)| (!found.contains(path.as_os_str())).then_some(line))
                .collect(),
        })
    }

    pub(super) fn apply_path_list_selection(
        &mut self,
        preview: ResultPathListPreview<'_>,
        require_all_paths: bool,
        edit: ResultSelectionSetEdit,
    ) -> bool {
        preview.can_apply(require_all_paths)
            && self.apply_result_selection_set(preview.matches.into_iter().collect(), edit)
    }

    pub(super) fn filter_results_from_path_list(
        &mut self,
        preview: ResultPathListPreview<'_>,
        require_all_paths: bool,
        keep_matches: bool,
    ) -> usize {
        if !preview.can_apply(require_all_paths) {
            return 0;
        }
        self.filter_visible_result_locations(preview.matches.into_iter().collect(), keep_matches)
    }

    pub(super) fn selected_result_mask_text(
        &self,
        clock: SystemTime,
        field: ResultMaskField,
    ) -> Result<String, &'static str> {
        self.selected_result_lines(clock, field, false)
            .map(|(text, _)| text)
    }

    pub(super) fn selected_result_path_list(
        &self,
        clock: SystemTime,
        relative: bool,
    ) -> Result<(String, usize), &'static str> {
        let field = if relative {
            ResultMaskField::RelativePath
        } else {
            ResultMaskField::FullPath
        };
        self.selected_result_lines(clock, field, true)
    }

    pub(super) fn selected_result_url_list(
        &self,
        clock: SystemTime,
    ) -> Result<(String, usize), &'static str> {
        let mut output = String::new();
        let mut seen = std::collections::HashSet::new();
        for index in self.visible_result_order(clock) {
            let hit = &self.results[index];
            if !self.selected_results.contains(&hit.location) {
                continue;
            }
            let crate::search::SearchLocation::Native(path) = &hit.location else {
                return Err("Archive members need a path list instead of a file URL list");
            };
            if !seen.insert(path.as_os_str()) {
                continue;
            }
            let url = super::super::tabs::format_folder_tab_urls(std::slice::from_ref(path))
                .map_err(|_| "A selected path cannot be exported as a local file URL")?;
            if !crate::pathname::parse_local_file_url(&url)
                .is_ok_and(|decoded| decoded.as_os_str() == hit.entry.path.as_os_str())
            {
                return Err("A selected path cannot be restored from its file URL");
            }
            let separator = usize::from(!output.is_empty());
            if output.len() + separator + url.len() > RESULT_PATH_LIST_LIMIT {
                return Err("The selection exceeds the path list's 256 KiB limit");
            }
            if separator != 0 {
                output.push('\n');
            }
            output.push_str(&url);
        }
        Ok((output, seen.len()))
    }

    fn selected_result_lines(
        &self,
        clock: SystemTime,
        field: ResultMaskField,
        for_file: bool,
    ) -> Result<(String, usize), &'static str> {
        let mut seen = std::collections::HashSet::new();
        let mut pattern = String::new();
        let mut length = 0;
        let limit = if for_file {
            RESULT_PATH_LIST_LIMIT
        } else {
            RESULT_MASK_TEXT_LIMIT
        };
        for index in self.visible_result_order(clock) {
            let hit = &self.results[index];
            if !self.selected_results.contains(&hit.location) {
                continue;
            }
            let name = self.result_mask_text(hit, field).ok_or(
                if field == ResultMaskField::MatchedText {
                    "A selected result has no retained matched text"
                } else {
                    "A selected path cannot be represented in this mode"
                },
            )?;
            if !seen.insert(name) {
                continue;
            }
            let escaped;
            let name = if field == ResultMaskField::MatchedText {
                escaped = format!(r"\A{}\z", escaped_match_text(name));
                escaped.as_str()
            } else {
                if name.is_empty()
                    || name.contains(['\n', '\r'])
                    || (for_file && pattern.is_empty() && name.starts_with('\u{feff}'))
                {
                    return Err("A selected name or path cannot be represented as one list line");
                }
                name
            };
            length += if for_file {
                name.len()
            } else {
                name.chars().count()
            };
            length += usize::from(!pattern.is_empty());
            if length > limit {
                return Err(if for_file {
                    "The selection exceeds the path list's 256 KiB limit"
                } else {
                    "The selection exceeds the mask editor's 512-character limit"
                });
            }
            if !pattern.is_empty() {
                pattern.push('\n');
            }
            pattern.push_str(name);
        }
        Ok((pattern, seen.len()))
    }

    pub(super) fn visible_result_mask_matches<'a>(
        &'a self,
        masks: &'a [ResultMask],
        exclusions: &'a [ResultMask],
        target: crate::panel::SelectionTarget,
        field: ResultMaskField,
    ) -> impl Iterator<Item = &'a crate::search::SearchLocation> {
        self.results
            .iter()
            .filter(move |hit| {
                target.accepts(hit.entry.is_dir)
                    && !self.hidden_results.contains(&hit.location)
                    && self.result_mask_text(hit, field).is_some_and(|text| {
                        (masks.is_empty() || masks.iter().any(|mask| mask.is_match(text)))
                            && !exclusions.iter().any(|mask| mask.is_match(text))
                            && !(masks.is_empty() && exclusions.is_empty())
                    })
            })
            .map(|hit| &hit.location)
    }

    pub(super) fn apply_result_mask_preset(
        &mut self,
        preset: &ResultMaskPreset,
        action: ResultMaskPresetAction,
    ) -> Result<(), String> {
        if preset.field == ResultMaskField::RelativePath && self.last_query.is_none() {
            return Err("Relative masks need results bound to a search folder".into());
        }
        let (included, excluded) = ResultMaskPreset::compile_mask_lists(
            &preset.included,
            &preset.excluded,
            preset.case_sensitive,
            preset.mode,
        )?;
        if included.is_empty() && excluded.is_empty() {
            return Err("The preset contains no masks".into());
        }
        match action {
            ResultMaskPresetAction::EditSelection(edit) => {
                self.edit_result_selection_by_mask(
                    &included,
                    &excluded,
                    preset.target,
                    preset.field,
                    edit,
                );
            }
            ResultMaskPresetAction::FilterResults { keep_matches } => {
                if self.hide_results_by_mask(
                    &included,
                    &excluded,
                    preset.target,
                    preset.field,
                    keep_matches,
                ) == 0
                {
                    return Err("No visible results would be hidden by this preset".into());
                }
            }
        }
        Ok(())
    }

    pub(super) fn keep_selected_result_mask_matches(
        &mut self,
        masks: &[ResultMask],
        exclusions: &[ResultMask],
        target: crate::panel::SelectionTarget,
        field: ResultMaskField,
    ) {
        self.selected_results = self
            .visible_result_mask_matches(masks, exclusions, target, field)
            .filter(|location| self.selected_results.contains(*location))
            .cloned()
            .collect();
        self.result_selection_anchor = None;
    }

    pub(super) fn hide_results_by_mask(
        &mut self,
        masks: &[ResultMask],
        exclusions: &[ResultMask],
        target: crate::panel::SelectionTarget,
        field: ResultMaskField,
        keep_matches: bool,
    ) -> usize {
        let matches: std::collections::HashSet<_> = self
            .visible_result_mask_matches(masks, exclusions, target, field)
            .cloned()
            .collect();
        self.filter_visible_result_locations(matches, keep_matches)
    }

    fn filter_visible_result_locations(
        &mut self,
        matches: std::collections::HashSet<crate::search::SearchLocation>,
        keep_matches: bool,
    ) -> usize {
        if matches.is_empty() {
            return 0;
        }
        self.hide_matching_results(|_, hit| matches.contains(&hit.location) != keep_matches)
    }

    pub(super) fn jump_to_result_mask_match(
        &mut self,
        masks: &[ResultMask],
        exclusions: &[ResultMask],
        target: crate::panel::SelectionTarget,
        field: ResultMaskField,
        clock: SystemTime,
        forward: bool,
    ) -> bool {
        let locations: std::collections::HashSet<_> = self
            .visible_result_mask_matches(masks, exclusions, target, field)
            .collect();
        let rows = self.visible_result_match_rows(&locations, clock);
        self.jump_to_result_match_row(&rows, forward)
    }

    pub(super) fn jump_to_path_list_match(
        &mut self,
        preview: &ResultPathListPreview<'_>,
        clock: SystemTime,
        forward: bool,
    ) -> bool {
        let locations = preview.matches.iter().collect();
        let rows = self.visible_result_match_rows(&locations, clock);
        self.jump_to_result_match_row(&rows, forward)
    }

    fn visible_result_match_rows(
        &self,
        locations: &std::collections::HashSet<&crate::search::SearchLocation>,
        clock: SystemTime,
    ) -> Vec<usize> {
        self.visible_result_order(clock)
            .into_iter()
            .enumerate()
            .filter_map(|(row, index)| {
                locations
                    .contains(&self.results[index].location)
                    .then_some(row)
            })
            .collect()
    }

    fn jump_to_result_match_row(&mut self, rows: &[usize], forward: bool) -> bool {
        let target = if forward {
            let index = self
                .highlighted_result
                .map_or(0, |current| rows.partition_point(|&row| row <= current));
            rows.get(index).or_else(|| rows.first())
        } else {
            self.highlighted_result
                .and_then(|current| rows.partition_point(|&row| row < current).checked_sub(1))
                .and_then(|index| rows.get(index))
                .or_else(|| rows.last())
        };
        let Some(&row) = target else {
            return false;
        };
        self.highlighted_result = Some(row);
        self.highlight_scroll_pending = true;
        true
    }

    pub(super) fn edit_result_selection_by_mask(
        &mut self,
        masks: &[ResultMask],
        exclusions: &[ResultMask],
        target: crate::panel::SelectionTarget,
        field: ResultMaskField,
        edit: super::results::GroupSelectionEdit,
    ) {
        let matches = self
            .visible_result_mask_matches(masks, exclusions, target, field)
            .cloned()
            .collect();
        self.edit_result_group_selection(matches, edit);
    }

    pub(super) fn edit_result_group_selection(
        &mut self,
        locations: Vec<crate::search::SearchLocation>,
        edit: super::results::GroupSelectionEdit,
    ) {
        use super::results::GroupSelectionEdit;
        let locations: std::collections::HashSet<_> = locations.into_iter().collect();
        for location in locations {
            if self.hidden_results.contains(&location) {
                continue;
            }
            let select = match edit {
                GroupSelectionEdit::Add => true,
                GroupSelectionEdit::Remove => false,
                GroupSelectionEdit::Invert => !self.selected_results.contains(&location),
            };
            if select {
                self.selected_results.insert(location);
            } else if self.selected_results.remove(&location)
                && self.result_selection_anchor.as_ref() == Some(&location)
            {
                self.result_selection_anchor = None;
            }
        }
    }

    fn select_matching_results(
        &mut self,
        clock: SystemTime,
        matches: impl Fn(&crate::search::SearchHit) -> bool,
    ) {
        let order = self.visible_result_order(clock);
        let locations: Vec<_> = order
            .iter()
            .map(|&index| &self.results[index])
            .filter(|hit| matches(hit))
            .map(|hit| hit.location.clone())
            .collect();
        if let Some(first) = locations.first() {
            self.result_selection_anchor = Some(first.clone());
            self.selected_results = locations.into_iter().collect();
        }
    }

    pub(super) fn select_result(
        &mut self,
        location: crate::search::SearchLocation,
        range: bool,
        clock: SystemTime,
    ) {
        let order = self.visible_result_order(clock);
        let Some(target) = order
            .iter()
            .position(|&index| self.results[index].location == location)
        else {
            return;
        };
        if range
            && let Some(anchor) = self.result_selection_anchor.as_ref().and_then(|anchor| {
                order
                    .iter()
                    .position(|&index| &self.results[index].location == anchor)
            })
        {
            for &index in &order[anchor.min(target)..=anchor.max(target)] {
                self.selected_results
                    .insert(self.results[index].location.clone());
            }
        } else {
            if !self.selected_results.remove(&location) {
                self.selected_results.insert(location.clone());
            }
            self.result_selection_anchor = Some(location);
        }
    }

    pub(super) fn highlighted_result_target(&self, clock: SystemTime) -> Option<PathBuf> {
        let index = *self
            .visible_result_order(clock)
            .get(self.highlighted_result?)?;
        self.results
            .get(index)
            .map(|hit| hit.reveal_path().to_path_buf())
    }

    pub(super) fn hide_selected_results(&mut self) -> usize {
        self.hide_matching_results(|state, hit| state.selected_results.contains(&hit.location))
    }

    pub(super) fn keep_result_source(&mut self, archive_members: bool) -> usize {
        let is_archive_member = |hit: &crate::search::SearchHit| {
            matches!(
                hit.location,
                crate::search::SearchLocation::ArchiveMember { .. }
            )
        };
        if !self.results.iter().any(|hit| {
            !self.hidden_results.contains(&hit.location)
                && is_archive_member(hit) == archive_members
        }) {
            return 0;
        }
        self.hide_matching_results(|_, hit| is_archive_member(hit) != archive_members)
    }

    pub(super) fn keep_only_selected_results(&mut self) -> usize {
        if self.visible_selected_result_count() == 0 {
            return 0;
        }
        self.hide_matching_results(|state, hit| !state.selected_results.contains(&hit.location))
    }

    pub(super) fn hide_folder_results(&mut self, folder: &std::path::Path) -> usize {
        self.hide_matching_results(|_, hit| hit.reveal_path().parent() == Some(folder))
    }

    pub(super) fn hide_result_group(
        &mut self,
        locations: Vec<crate::search::SearchLocation>,
    ) -> usize {
        let locations: std::collections::HashSet<_> = locations.into_iter().collect();
        self.hide_matching_results(|_, hit| locations.contains(&hit.location))
    }

    fn hide_matching_results(
        &mut self,
        matches: impl Fn(&Self, &crate::search::SearchHit) -> bool,
    ) -> usize {
        let targets: std::collections::HashSet<_> = self
            .results
            .iter()
            .filter(|hit| matches(self, hit) && !self.hidden_results.contains(&hit.location))
            .map(|hit| hit.location.clone())
            .collect();
        let count = targets.len();
        if count == 0 {
            return 0;
        }
        self.hidden_result_history.push(
            targets
                .iter()
                .map(|location| super::super::HiddenFindResult {
                    was_selected: self.selected_results.remove(location),
                    location: location.clone(),
                })
                .collect(),
        );
        if self
            .result_selection_anchor
            .as_ref()
            .is_some_and(|anchor| targets.contains(anchor))
        {
            self.result_selection_anchor = None;
        }
        if self
            .explanation_open
            .as_ref()
            .is_some_and(|key| targets.contains(&key.1))
        {
            self.explanation_open = None;
        }
        self.hidden_results.extend(targets);
        self.highlighted_result = None;
        self.highlight_scroll_pending = false;
        count
    }

    pub(super) fn hide_result(&mut self, location: crate::search::SearchLocation) {
        if !self.results.iter().any(|hit| hit.location == location) {
            return;
        }
        if self
            .explanation_open
            .as_ref()
            .is_some_and(|key| key.1 == location)
        {
            self.explanation_open = None;
        }
        let was_selected = self.selected_results.remove(&location);
        if self.result_selection_anchor.as_ref() == Some(&location) {
            self.result_selection_anchor = None;
        }
        if self.hidden_results.insert(location.clone()) {
            self.hidden_result_history
                .push(vec![super::super::HiddenFindResult {
                    location,
                    was_selected,
                }]);
        }
        self.highlighted_result = None;
        self.highlight_scroll_pending = false;
    }

    pub(super) fn restore_last_hidden_results(&mut self) {
        let Some(batch) = self.hidden_result_history.pop() else {
            return;
        };
        for hidden in batch {
            if self.hidden_results.remove(&hidden.location) && hidden.was_selected {
                self.selected_results.insert(hidden.location);
            }
        }
        self.highlighted_result = None;
        self.highlight_scroll_pending = false;
    }

    pub(super) fn restore_hidden_results(&mut self) {
        self.hidden_results.clear();
        self.hidden_result_history.clear();
        self.highlighted_result = None;
        self.highlight_scroll_pending = false;
    }

    /// The exclusion editor's lines as paths, blank lines dropped.
    pub(super) fn exclusion_paths(&self) -> Vec<PathBuf> {
        self.index_exclusions
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(PathBuf::from)
            .collect()
    }

    /// Load a history entry's query and root, with `exclusions` formatted
    /// for that root, and close the history list.
    pub(super) fn result_root(&self) -> &std::path::Path {
        self.last_query
            .as_ref()
            .map_or(&self.root, |(_, _, root)| root)
    }

    pub(super) fn search_draft_differs(&self) -> bool {
        self.last_query
            .as_ref()
            .is_some_and(|(expression, mode, root)| {
                self.applied_result_limit
                    .is_some_and(|limit| limit != self.result_limit)
                    || self.root != *root
                    || self.mode != *mode
                    || (self.expression != *expression
                        && self
                            .build_query()
                            .map_or(true, |query| query.to_expression() != *expression))
            })
    }

    pub(super) fn restore_applied_search(&mut self, exclusions: String) {
        if let Some((expression, mode, root)) = self.last_query.clone() {
            self.expression = expression;
            self.mode = mode;
            if let Some(limit) = self.applied_result_limit {
                self.result_limit = limit;
            }
            self.change_root(root, exclusions);
            self.pending_rerun = false;
        }
    }

    pub(super) fn replay(&mut self, entry: crate::search::QueryHistoryEntry, exclusions: String) {
        self.expression = entry.expression;
        self.mode = entry.mode;
        self.root = entry.root;
        self.result_limit = entry
            .result_limit
            .unwrap_or(crate::search::DEFAULT_RESULT_CAP)
            .clamp(1, crate::search::DEFAULT_RESULT_CAP);
        self.index_exclusions = exclusions;
        self.index_rerun_after_build = false;
        self.history_open = false;
    }

    /// Search under `root` instead, with `exclusions` formatted for it.
    pub(super) fn change_root(&mut self, root: PathBuf, exclusions: String) {
        self.root = root;
        self.index_exclusions = exclusions;
        self.index_rerun_after_build = false;
    }

    /// Drop the query's `index`th predicate chip; false when the query does
    /// not parse or has no such predicate.
    pub(super) fn set_stop_after(&mut self, count: Option<usize>) -> bool {
        use crate::query::Predicate;
        self.replace_search_condition(
            |predicate| matches!(predicate, Predicate::StopAfter(_)),
            count.map(Predicate::StopAfter),
        )
    }

    pub(super) fn applied_preview_read_options(&self) -> Option<crate::search_text::ReadOptions> {
        let (expression, mode, _) = self.last_query.as_ref()?;
        let options = crate::query::Query::parse(expression, *mode)
            .ok()?
            .content_read_options();
        (options != crate::search_text::ReadOptions::default()).then_some(options)
    }

    pub(super) fn set_search_encoding(
        &mut self,
        encoding: crate::search_text::SearchEncoding,
    ) -> bool {
        use crate::query::Predicate;
        self.replace_search_condition(
            |predicate| matches!(predicate, Predicate::SearchEncoding(_)),
            (encoding != crate::search_text::SearchEncoding::Auto)
                .then_some(Predicate::SearchEncoding(encoding)),
        )
    }

    pub(super) fn set_search_binary_as_text(&mut self, enabled: bool) -> bool {
        use crate::query::Predicate;
        self.replace_search_condition(
            |predicate| matches!(predicate, Predicate::SearchBinaryAsText),
            enabled.then_some(Predicate::SearchBinaryAsText),
        )
    }

    pub(super) fn set_list_match_occurrences(&mut self, enabled: bool) -> bool {
        use crate::query::Predicate;
        self.replace_search_condition(
            |predicate| matches!(predicate, Predicate::ListMatchOccurrences),
            enabled.then_some(Predicate::ListMatchOccurrences),
        )
    }

    pub(super) fn set_match_context(&mut self, count: usize) -> bool {
        use crate::query::Predicate;
        self.replace_search_condition(
            |predicate| {
                matches!(
                    predicate,
                    Predicate::MatchContext(_)
                        | Predicate::MatchContextBefore(_)
                        | Predicate::MatchContextAfter(_)
                )
            },
            Some(Predicate::MatchContext(count)),
        )
    }

    pub(super) fn set_match_context_side(&mut self, before: bool, count: Option<usize>) -> bool {
        use crate::query::Predicate;
        if before {
            self.replace_search_condition(
                |predicate| matches!(predicate, Predicate::MatchContextBefore(_)),
                count.map(Predicate::MatchContextBefore),
            )
        } else {
            self.replace_search_condition(
                |predicate| matches!(predicate, Predicate::MatchContextAfter(_)),
                count.map(Predicate::MatchContextAfter),
            )
        }
    }

    pub(super) fn set_search_depth(
        &mut self,
        bounds: impl IntoIterator<Item = crate::query::Predicate>,
    ) -> bool {
        use crate::query::Predicate;

        self.replace_search_condition(
            |predicate| matches!(predicate, Predicate::MinDepth(_) | Predicate::MaxDepth(_)),
            bounds,
        )
    }

    pub(super) fn set_search_ignore(&mut self, condition: Option<crate::query::Predicate>) -> bool {
        use crate::query::Predicate;
        self.replace_search_condition(
            |predicate| {
                matches!(
                    predicate,
                    Predicate::GitIgnore(_) | Predicate::IgnoreFiles(_)
                )
            },
            condition,
        )
    }

    pub(super) fn set_ignore_bypass(&mut self, enabled: bool) -> bool {
        use crate::query::Predicate;
        self.replace_search_condition(
            |predicate| matches!(predicate, Predicate::BypassIgnoreFiles(_)),
            enabled.then_some(Predicate::BypassIgnoreFiles(true)),
        )
    }

    pub(super) fn set_ignore_file_scope(
        &mut self,
        scope: crate::query::IgnoreFileScope,
        enabled: bool,
    ) -> bool {
        use crate::query::Predicate;
        self.replace_search_condition(
            |predicate| matches!(predicate, Predicate::IgnoreFileScope(current, _) if *current == scope),
            (!enabled).then_some(Predicate::IgnoreFileScope(scope, false)),
        )
    }

    pub(super) fn set_local_ignore_source(
        &mut self,
        source: crate::query::LocalIgnoreSource,
        enabled: Option<bool>,
    ) -> bool {
        use crate::query::Predicate;
        self.replace_search_condition(
            |predicate| matches!(predicate, Predicate::LocalIgnore(current, _) if *current == source),
            enabled.map(|enabled| Predicate::LocalIgnore(source, enabled)),
        )
    }

    pub(super) fn set_parent_ignore(&mut self, enabled: bool) -> bool {
        use crate::query::Predicate;
        self.replace_search_condition(
            |predicate| matches!(predicate, Predicate::IgnoreParents(_)),
            enabled.then_some(Predicate::IgnoreParents(true)),
        )
    }

    pub(super) fn set_git_required_for_ignore(&mut self, enabled: bool) -> bool {
        use crate::query::Predicate;
        self.replace_search_condition(
            |predicate| matches!(predicate, Predicate::GitRequiredForIgnore(_)),
            enabled.then_some(Predicate::GitRequiredForIgnore(true)),
        )
    }

    pub(super) fn set_git_repository_exclude(&mut self, enabled: Option<bool>) -> bool {
        use crate::query::Predicate;
        self.replace_search_condition(
            |predicate| matches!(predicate, Predicate::GitRepositoryExclude(_)),
            enabled.map(Predicate::GitRepositoryExclude),
        )
    }

    pub(super) fn set_global_git_ignore(&mut self, enabled: bool) -> bool {
        use crate::query::Predicate;
        self.replace_search_condition(
            |predicate| matches!(predicate, Predicate::GitGlobalIgnore(_)),
            enabled.then_some(Predicate::GitGlobalIgnore(true)),
        )
    }

    pub(super) fn set_ignore_rules_case_insensitive(&mut self, enabled: bool) -> bool {
        use crate::query::Predicate;
        self.replace_search_condition(
            |predicate| matches!(predicate, Predicate::IgnoreRulesCaseInsensitive(_)),
            enabled.then_some(Predicate::IgnoreRulesCaseInsensitive(true)),
        )
    }

    pub(super) fn custom_ignore_files_text(&self) -> Result<String, String> {
        let query = self.build_query().map_err(|error| error.to_string())?;
        Ok(query
            .predicates
            .iter()
            .filter_map(|predicate| match predicate {
                crate::query::Predicate::IgnoreFile(path) => Some(path.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }

    pub(super) fn set_custom_ignore_files(&mut self, text: &str) -> Result<bool, String> {
        use crate::query::Predicate;

        let mut query = self.build_query().map_err(|error| error.to_string())?;
        let paths: Vec<_> = text
            .lines()
            .filter(|path| !path.is_empty())
            .map(|path| Predicate::IgnoreFile(path.to_owned()))
            .collect();
        if query
            .predicates
            .iter()
            .filter(|p| matches!(p, Predicate::IgnoreFile(_)))
            .eq(&paths)
        {
            return Ok(false);
        }
        query
            .predicates
            .retain(|predicate| !matches!(predicate, Predicate::IgnoreFile(_)));
        query.predicates.extend(paths);
        query.validate().map_err(|error| error.to_string())?;
        self.expression = query.to_expression();
        self.highlighted_result = None;
        Ok(true)
    }

    pub(super) fn set_search_archives(&mut self, enabled: bool) -> bool {
        use crate::query::Predicate;

        self.replace_search_condition(
            |predicate| matches!(predicate, Predicate::SearchArchives(_)),
            Some(Predicate::SearchArchives(enabled)),
        )
    }

    pub(super) fn set_search_hidden(&mut self, mode: crate::query::HiddenMode) -> bool {
        use crate::query::Predicate;

        self.replace_search_condition(
            |predicate| matches!(predicate, Predicate::Hidden(_)),
            Some(Predicate::Hidden(mode)),
        )
    }

    /// An unspecified sensitivity chooses smart case.
    pub(super) fn set_search_case(&mut self, sensitive: Option<bool>) -> bool {
        use crate::query::Predicate;

        self.replace_search_condition(
            |predicate| {
                matches!(
                    predicate,
                    Predicate::CaseSensitive(_) | Predicate::SmartCase
                )
            },
            Some(sensitive.map_or(Predicate::SmartCase, Predicate::CaseSensitive)),
        )
    }

    pub(super) fn set_search_types(&mut self, kinds: Vec<crate::query::TypeCondition>) -> bool {
        use crate::query::{Predicate, TypeCondition};

        self.replace_search_condition(
            |predicate| {
                matches!(
                    predicate,
                    Predicate::TypesAny(_)
                        | Predicate::Kind(_)
                        | Predicate::Empty
                        | Predicate::FilesOnly
                        | Predicate::RegularFiles
                        | Predicate::SpecialFileType(_)
                        | Predicate::SymlinksOnly
                        | Predicate::BrokenSymlinks
                        | Predicate::ExecutableFiles
                )
            },
            match kinds.as_slice() {
                [] => None,
                [kind] => Some(TypeCondition::predicate(*kind)),
                _ => Some(Predicate::TypesAny(kinds)),
            },
        )
    }

    pub(super) fn set_search_size(
        &mut self,
        bounds: impl IntoIterator<Item = crate::query::Predicate>,
    ) -> bool {
        use crate::query::Predicate;

        self.replace_search_condition(
            |predicate| matches!(predicate, Predicate::MinSize(_) | Predicate::MaxSize(_)),
            bounds,
        )
    }

    pub(super) fn set_search_allocated(
        &mut self,
        bounds: impl IntoIterator<Item = crate::query::Predicate>,
    ) -> bool {
        use crate::query::Predicate;
        self.replace_search_condition(
            |predicate| {
                matches!(
                    predicate,
                    Predicate::MinAllocated(_) | Predicate::MaxAllocated(_)
                )
            },
            bounds,
        )
    }

    pub(super) fn set_modified_within(&mut self, seconds: Option<u64>) -> bool {
        use crate::query::{AgeComparison, Predicate};

        self.set_date_bounds(
            SearchDate::Modified,
            seconds.map(|seconds| Predicate::AgeSeconds {
                comparison: AgeComparison::AtMost,
                seconds,
            }),
        )
    }

    pub(super) fn set_date_bounds(
        &mut self,
        field: SearchDate,
        bounds: impl IntoIterator<Item = crate::query::Predicate>,
    ) -> bool {
        use crate::query::Predicate;

        self.replace_search_condition(
            |predicate| match field {
                SearchDate::Modified => matches!(
                    predicate,
                    Predicate::AgeSeconds { .. }
                        | Predicate::MinAgeDays(_)
                        | Predicate::MaxAgeDays(_)
                        | Predicate::ModifiedAfter(_)
                        | Predicate::ModifiedBefore(_)
                ),
                SearchDate::Created => matches!(
                    predicate,
                    Predicate::CreatedAfter(_) | Predicate::CreatedBefore(_)
                ),
                SearchDate::Accessed => matches!(
                    predicate,
                    Predicate::AccessedAfter(_) | Predicate::AccessedBefore(_)
                ),
                SearchDate::Changed => matches!(
                    predicate,
                    Predicate::ChangedAfter(_) | Predicate::ChangedBefore(_)
                ),
            },
            bounds,
        )
    }

    pub(super) fn name_mask_fields(&self) -> Result<(String, String, String), ()> {
        use crate::query::Predicate;

        let query = self.build_query().map_err(|_| ())?;
        let mut include = Vec::new();
        let mut exclude = Vec::new();
        let mut directories = Vec::new();
        for predicate in &query.predicates {
            let (value, target) = match predicate {
                Predicate::NameGlob(value) => (value, &mut include),
                Predicate::ExcludeFileGlob(value) => (value, &mut exclude),
                Predicate::ExcludeDirGlob(value) => (value, &mut directories),
                _ => continue,
            };
            if value.contains(['\n', '\r']) {
                return Err(());
            }
            target.push(value.as_str());
        }
        Ok((
            include.join("\n"),
            exclude.join("\n"),
            directories.join("\n"),
        ))
    }

    pub(super) fn folder_marker_text(&self) -> Result<String, String> {
        use crate::query::Predicate;

        let query = self.build_query().map_err(|error| error.to_string())?;
        Ok(query
            .predicates
            .iter()
            .filter_map(|predicate| match predicate {
                Predicate::ExcludeMarkedDir(name) => Some(name.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }

    pub(super) fn set_folder_markers(&mut self, text: &str) -> Result<bool, String> {
        use crate::query::Predicate;

        let mut query = self.build_query().map_err(|error| error.to_string())?;
        let mut seen = std::collections::HashSet::new();
        let markers: Vec<_> = text
            .lines()
            .filter(|name| !name.is_empty() && seen.insert(*name))
            .map(|name| Predicate::ExcludeMarkedDir(name.to_owned()))
            .collect();
        if query
            .predicates
            .iter()
            .filter(|predicate| matches!(predicate, Predicate::ExcludeMarkedDir(_)))
            .eq(markers.iter())
        {
            return Ok(false);
        }
        query
            .predicates
            .retain(|predicate| !matches!(predicate, Predicate::ExcludeMarkedDir(_)));
        query.predicates.extend(markers);
        query.validate().map_err(|error| error.to_string())?;
        self.expression = query.to_expression();
        self.highlighted_result = None;
        Ok(true)
    }

    pub(super) fn path_mask_fields(
        &self,
        ignore_case: bool,
        full: bool,
    ) -> Result<(String, String), String> {
        use crate::query::Predicate;

        let query = self.build_query().map_err(|error| error.to_string())?;
        let mut include = Vec::new();
        let mut exclude = Vec::new();
        for predicate in &query.predicates {
            let Predicate::PathGlob {
                pattern,
                exclude: negative,
                ignore_case: folded,
                full: absolute,
            } = predicate
            else {
                continue;
            };
            if *folded != ignore_case || *absolute != full {
                continue;
            }
            if pattern.contains(['\n', '\r']) {
                return Err("Edit path masks containing line breaks in the query field".into());
            }
            if *negative {
                exclude.push(pattern.as_str());
            } else {
                include.push(pattern.as_str());
            }
        }
        Ok((include.join("\n"), exclude.join("\n")))
    }

    pub(super) fn set_search_path_masks(
        &mut self,
        include: &str,
        exclude: &str,
        ignore_case: bool,
        full: bool,
    ) -> Result<bool, String> {
        use crate::query::Predicate;

        if self.path_mask_fields(ignore_case, full)? == (include.to_owned(), exclude.to_owned()) {
            return Ok(false);
        }
        let mut query = self.build_query().map_err(|error| error.to_string())?;
        query.predicates.retain(|predicate| !matches!(predicate, Predicate::PathGlob { ignore_case: folded, full: absolute, .. } if *folded == ignore_case && *absolute == full));
        for (text, exclude) in [(include, false), (exclude, true)] {
            query
                .predicates
                .extend(text.lines().filter(|line| !line.is_empty()).map(|line| {
                    Predicate::PathGlob {
                        pattern: line.to_owned(),
                        exclude,
                        ignore_case,
                        full,
                    }
                }));
        }
        query.validate().map_err(|error| error.to_string())?;
        let expression = query.to_expression();
        if expression == self.expression {
            return Ok(false);
        }
        self.expression = expression;
        self.highlighted_result = None;
        Ok(true)
    }

    pub(super) fn result_exact_path(
        &self,
        location: &crate::search::SearchLocation,
    ) -> Option<String> {
        if self.root != self.result_root() {
            return None;
        }
        let path = self.result_relative_path(location).ok()?;
        // Path predicates use slash-separated components on every platform.
        let path = if std::path::MAIN_SEPARATOR == '/' {
            path
        } else {
            path.replace(std::path::MAIN_SEPARATOR, "/")
        };
        (path != ".").then_some(path)
    }

    pub(super) fn result_folder_exclusion(&self, folder: &std::path::Path) -> Option<String> {
        if self.root != self.result_root() {
            return None;
        }
        let relative = relative_result_path(&self.root, folder).ok()?;
        let mut mask = String::from(".");
        for component in relative.components() {
            let std::path::Component::Normal(name) = component else {
                return None;
            };
            let name = name.to_str()?;
            if name.contains(['*', '?', '\r', '\n']) {
                return None;
            }
            mask.push('/');
            mask.push_str(name);
        }
        (mask.len() > 1).then_some(mask)
    }

    pub(super) fn result_file_name_exclusion(
        entry: &crate::panel::FileEntry,
    ) -> Option<crate::query::Predicate> {
        if entry.is_dir {
            return None;
        }
        let name = entry.path.file_name()?.to_str()?;
        if name.contains(['*', '?', '\r', '\n']) {
            return None;
        }
        Some(crate::query::Predicate::ExcludeFileGlob(name.into()))
    }

    pub(super) fn result_extension_exclusion(
        entry: &crate::panel::FileEntry,
    ) -> Option<crate::query::Predicate> {
        use crate::query::Predicate;
        if entry.is_dir || entry.extension.contains(['\r', '\n']) {
            return None;
        }
        Some(if entry.extension.is_empty() {
            Predicate::ExcludeNoExtension
        } else {
            Predicate::ExcludeExtension(entry.extension.clone())
        })
    }

    pub(super) fn keep_result_extension(&mut self, extension: String) -> bool {
        use crate::query::Predicate;
        let include = if extension.is_empty() {
            Predicate::ExtensionsAny(vec![crate::query::NO_EXTENSION.into()])
        } else {
            Predicate::OnlyExtension(extension)
        };
        self.replace_search_condition(
            |predicate| {
                matches!(
                    predicate,
                    Predicate::Extension(_)
                        | Predicate::ExtensionsAny(_)
                        | Predicate::OnlyExtension(_)
                )
            },
            [include],
        )
    }

    pub(super) fn exclude_result_folder(&mut self, folder: &std::path::Path) -> bool {
        let Some(mask) = self.result_folder_exclusion(folder) else {
            return false;
        };
        self.add_result_condition(crate::query::Predicate::ExcludeDirGlob(mask))
    }

    pub(super) fn exact_search_paths_text(&self, exclude: bool) -> Result<String, String> {
        let query = self.build_query().map_err(|error| error.to_string())?;
        let paths = Self::exact_search_path_values(&query, exclude);
        if paths.iter().any(|path| path.contains(['\r', '\n'])) {
            return Err("Edit exact paths containing line breaks in the query field".into());
        }
        Ok(paths.join("\n"))
    }

    fn exact_search_path_values(query: &crate::query::Query, exclude: bool) -> Vec<&str> {
        use crate::query::Predicate;

        query
            .predicates
            .iter()
            .flat_map(|predicate| match predicate {
                Predicate::PathExactAny(paths) if !exclude => paths.as_slice(),
                Predicate::PathExact {
                    path,
                    exclude: negative,
                } if *negative == exclude => std::slice::from_ref(path),
                _ => &[],
            })
            .map(String::as_str)
            .collect()
    }

    pub(super) fn set_exact_search_paths_text(
        &mut self,
        input: &str,
        exclude: bool,
    ) -> Result<bool, String> {
        if input.len() > crate::query::MAX_ALTERNATIVE_BYTES {
            return Err("Exact path lists are limited to 64 KiB".into());
        }
        let paths: std::collections::BTreeSet<String> = input
            .lines()
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect();
        let query = self.build_query().map_err(|error| error.to_string())?;
        let current = Self::exact_search_path_values(&query, exclude);
        if current
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .eq(paths.iter().map(String::as_str))
        {
            return Ok(false);
        }
        self.replace_exact_search_paths(query, paths, exclude)
    }

    pub(super) fn search_selected_paths(&mut self, exclude: bool) -> Result<bool, String> {
        let mut paths = std::collections::BTreeSet::new();
        for hit in self.results.iter().filter(|hit| {
            self.selected_results.contains(&hit.location)
                && !self.hidden_results.contains(&hit.location)
        }) {
            paths.insert(
                self.result_exact_path(&hit.location)
                    .ok_or("A selected result has no exact path in the current search folder")?,
            );
            if paths.len() > crate::query::MAX_ALTERNATIVE_TERMS {
                return Err("Select results with at most 64 distinct paths".into());
            }
        }
        if paths.is_empty() {
            return Err("No visible results are selected".into());
        }
        let query = self.build_query().map_err(|error| error.to_string())?;
        if exclude {
            paths.extend(
                Self::exact_search_path_values(&query, true)
                    .into_iter()
                    .map(str::to_owned),
            );
        }
        self.replace_exact_search_paths(query, paths, exclude)
    }

    fn replace_exact_search_paths(
        &mut self,
        mut query: crate::query::Query,
        paths: std::collections::BTreeSet<String>,
        exclude: bool,
    ) -> Result<bool, String> {
        use crate::query::{MAX_ALTERNATIVE_BYTES, MAX_ALTERNATIVE_TERMS, Predicate};

        if paths.len() > MAX_ALTERNATIVE_TERMS
            || paths.iter().map(String::len).sum::<usize>() > MAX_ALTERNATIVE_BYTES
        {
            return Err("Exact path lists allow up to 64 distinct paths and 64 KiB".into());
        }
        query.predicates.retain(|predicate| match predicate {
            Predicate::PathExactAny(_) => exclude,
            Predicate::PathExact {
                exclude: negative, ..
            } => *negative != exclude,
            _ => true,
        });
        if exclude {
            query
                .predicates
                .extend(paths.into_iter().map(|path| Predicate::PathExact {
                    path,
                    exclude: true,
                }));
        } else if !paths.is_empty() {
            query
                .predicates
                .push(Predicate::PathExactAny(paths.into_iter().collect()));
        }
        query.validate().map_err(|error| error.to_string())?;
        let expression = query.to_expression();
        if self.expression == expression {
            return Ok(false);
        }
        self.expression = expression;
        self.highlighted_result = None;
        Ok(true)
    }

    pub(super) fn search_selected_names(&mut self, exclude: bool) -> Result<bool, String> {
        use crate::query::MAX_ALTERNATIVE_TERMS;

        let mut names = std::collections::BTreeSet::new();
        for hit in self.results.iter().filter(|hit| {
            self.selected_results.contains(&hit.location)
                && !self.hidden_results.contains(&hit.location)
        }) {
            let name = hit
                .entry
                .path
                .file_name()
                .and_then(std::ffi::OsStr::to_str)
                .ok_or("A selected result has no UTF-8 name")?;
            names.insert(name.to_owned());
            if names.len() > MAX_ALTERNATIVE_TERMS {
                return Err("Select results with at most 64 distinct names".into());
            }
        }
        if names.is_empty() {
            return Err("No visible results are selected".into());
        }
        if exclude {
            use crate::query::Predicate;

            let query = self.build_query().map_err(|error| error.to_string())?;
            names.extend(
                query
                    .predicates
                    .into_iter()
                    .filter_map(|predicate| match predicate {
                        Predicate::NameNotExact(name) => Some(name),
                        _ => None,
                    }),
            );
            if names.len() > MAX_ALTERNATIVE_TERMS
                || names.iter().map(String::len).sum::<usize>()
                    > crate::query::MAX_ALTERNATIVE_BYTES
            {
                return Err(
                    "Exact-name exclusions allow up to 64 distinct names and 64 KiB".into(),
                );
            }
        }
        self.set_exact_search_names(names.into_iter().collect(), exclude)
    }

    pub(super) fn exact_search_names_text(&self, exclude: bool) -> Result<String, String> {
        use crate::query::Predicate;

        let query = self.build_query().map_err(|error| error.to_string())?;
        let mut names = Vec::new();
        for predicate in &query.predicates {
            let values = match predicate {
                Predicate::NameExact(value) if !exclude => std::slice::from_ref(value),
                Predicate::NameExactAny(values) if !exclude => values,
                Predicate::NameNotExact(value) if exclude => std::slice::from_ref(value),
                _ => continue,
            };
            if !exclude && !names.is_empty() {
                return Err("Edit combined exact-name conditions in the query field".into());
            }
            for value in values {
                if value.contains(['\r', '\n']) {
                    return Err("Edit exact names containing line breaks in the query field".into());
                }
                names.push(value.as_str());
            }
        }
        Ok(names.join("\n"))
    }

    pub(super) fn set_exact_search_names(
        &mut self,
        names: Vec<String>,
        exclude: bool,
    ) -> Result<bool, String> {
        use crate::query::Predicate;

        let mut query = self.build_query().map_err(|error| error.to_string())?;
        if exclude {
            query
                .predicates
                .retain(|predicate| !matches!(predicate, Predicate::NameNotExact(_)));
            query
                .predicates
                .extend(names.into_iter().map(Predicate::NameNotExact));
        } else {
            query.predicates.retain(|predicate| {
                !matches!(
                    predicate,
                    Predicate::NameExact(_) | Predicate::NameExactAny(_)
                )
            });
            if !names.is_empty() {
                query.predicates.push(Predicate::NameExactAny(names));
            }
        }
        query.validate().map_err(|error| error.to_string())?;
        let expression = query.to_expression();
        if self.expression == expression {
            return Ok(false);
        }
        self.expression = expression;
        Ok(true)
    }

    pub(super) fn add_content_condition(
        &mut self,
        condition: crate::query::Predicate,
    ) -> Result<bool, String> {
        let mut query = self.build_query().map_err(|error| error.to_string())?;
        if query.predicates.contains(&condition) {
            return Ok(false);
        }
        query.predicates.push(condition);
        query.validate().map_err(|error| error.to_string())?;
        self.expression = query.to_expression();
        self.highlighted_result = None;
        Ok(true)
    }

    pub(super) fn add_result_condition(&mut self, condition: crate::query::Predicate) -> bool {
        let Ok(mut query) = self.build_query() else {
            return false;
        };
        if query.predicates.contains(&condition) {
            return false;
        }
        query.predicates.push(condition);
        self.expression = query.to_expression();
        true
    }

    pub(super) fn set_search_name_masks(&mut self, masks: Vec<crate::query::Predicate>) -> bool {
        use crate::query::Predicate;
        self.replace_search_condition(
            |predicate| {
                matches!(
                    predicate,
                    Predicate::NameGlob(_)
                        | Predicate::ExcludeFileGlob(_)
                        | Predicate::ExcludeDirGlob(_)
                )
            },
            masks,
        )
    }

    #[cfg(any(unix, test))]
    pub(super) fn add_owner_filter(&mut self, value: &str) -> Result<bool, String> {
        let mut query = self.build_query().map_err(|error| error.to_string())?;
        let ownership = crate::query::parse_owner(value).map_err(|error| error.to_string())?;
        let original_len = query.predicates.len();
        for predicate in ownership {
            if !query.predicates.contains(&predicate) {
                query.predicates.push(predicate);
            }
        }
        if query.predicates.len() == original_len {
            return Ok(false);
        }
        self.expression = query.to_expression();
        self.highlighted_result = None;
        Ok(true)
    }

    pub(super) fn set_prune_matching_folders(&mut self, enabled: bool) -> bool {
        use crate::query::Predicate;
        self.replace_search_condition(
            |predicate| matches!(predicate, Predicate::PruneMatchingFolders),
            enabled.then_some(Predicate::PruneMatchingFolders),
        )
    }

    pub(super) fn set_follow_symlinks(&mut self, enabled: bool) -> bool {
        use crate::query::Predicate;
        self.replace_search_condition(
            |predicate| matches!(predicate, Predicate::FollowSymlinks),
            enabled.then_some(Predicate::FollowSymlinks),
        )
    }

    #[cfg(unix)]
    pub(super) fn set_one_file_system(&mut self, enabled: bool) -> bool {
        use crate::query::Predicate;
        self.replace_search_condition(
            |predicate| matches!(predicate, Predicate::OneFileSystem),
            enabled.then_some(Predicate::OneFileSystem),
        )
    }

    fn replace_search_condition(
        &mut self,
        matches: impl Fn(&crate::query::Predicate) -> bool,
        replacement: impl IntoIterator<Item = crate::query::Predicate>,
    ) -> bool {
        let Ok(mut query) = self.build_query() else {
            return false;
        };
        query.predicates.retain(|predicate| !matches(predicate));
        query.predicates.extend(replacement);
        let expression = query.to_expression();
        if self.expression == expression {
            return false;
        }
        self.expression = expression;
        true
    }

    pub(super) fn remove_predicate(&mut self, index: usize) -> bool {
        let Ok(mut query) = self.build_query() else {
            return false;
        };
        if index >= query.predicates.len() {
            return false;
        }
        query.predicates.remove(index);
        self.expression = query.to_expression();
        true
    }
}
