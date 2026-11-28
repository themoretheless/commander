//! Bounded read-only reports of a retained sync plan. Reports are not replay plans.
use crate::{
    app::SyncState,
    sync::{CopyTotals, SyncAction, SyncDirection, SyncPolicy, SyncStatus},
};
use serde::{
    Serialize,
    ser::{SerializeSeq, Serializer},
};
use std::{
    io::{self, Write},
    path::Path,
};
const LIMIT: usize = 1024 * 1024;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    #[default]
    Full,
    Shown,
}
impl Scope {
    pub const ALL: [Self; 2] = [Self::Full, Self::Shown];
    pub const fn key(self) -> &'static str {
        match self {
            Self::Full => "full_plan",
            Self::Shown => "shown_rows",
        }
    }
    pub const fn label(self) -> &'static str {
        match self {
            Self::Full => "Full plan",
            Self::Shown => "Shown rows",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Csv,
    Json,
    SourceArguments,
    FilesFromLeft,
    FilesFromRight,
}
impl Format {
    pub const ALL: [Self; 5] = [
        Self::Csv,
        Self::Json,
        Self::SourceArguments,
        Self::FilesFromLeft,
        Self::FilesFromRight,
    ];
    #[cfg(any(test, feature = "visual-qa"))]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
            Self::SourceArguments => "source_arguments",
            Self::FilesFromLeft => "files_from_left",
            Self::FilesFromRight => "files_from_right",
        }
    }
    pub const fn label(self) -> &'static str {
        match self {
            Self::Csv => "Copy plan CSV",
            Self::Json => "Copy plan JSON",
            Self::SourceArguments => "Copy source arguments",
            Self::FilesFromLeft => "Copy rsync list L → R",
            Self::FilesFromRight => "Copy rsync list R → L",
        }
    }
    pub const fn is_rsync_list(self) -> bool {
        matches!(self, Self::FilesFromLeft | Self::FilesFromRight)
    }

    pub const fn save_label(self) -> &'static str {
        match self {
            Self::Csv => "Save CSV",
            Self::Json => "Save JSON",
            Self::SourceArguments => "Save source arguments",
            Self::FilesFromLeft => "Save rsync list L → R",
            Self::FilesFromRight => "Save rsync list R → L",
        }
    }
}
struct Bounded(Vec<u8>);
impl Write for Bounded {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > LIMIT.saturating_sub(self.0.len()) {
            return Err(io::Error::other("Sync plan reports are limited to 1 MiB"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
pub fn ready(state: &SyncState) -> bool {
    state.scan.is_none()
        && state.error.is_none()
        && state
            .stamp
            .as_ref()
            .is_some_and(|s| s.compare_contents == state.compare_contents)
}
fn path(path: &Path) -> Result<&str, String> {
    path.to_str()
        .ok_or_else(|| "Report paths must be lossless UTF-8".into())
}
fn direction(value: SyncDirection) -> &'static str {
    match value {
        SyncDirection::ToLeft => "to_left",
        SyncDirection::ToRight => "to_right",
        SyncDirection::Skip => "skip",
    }
}
fn status(value: SyncStatus) -> &'static str {
    match value {
        SyncStatus::LeftOnly => "left_only",
        SyncStatus::RightOnly => "right_only",
        SyncStatus::LeftNewer => "left_newer",
        SyncStatus::RightNewer => "right_newer",
        SyncStatus::Differing => "differing",
        SyncStatus::Identical => "matching_metadata",
        SyncStatus::DirectoryPair => "uncompared_folder_pair",
        SyncStatus::TypeConflict => "type_conflict",
        SyncStatus::CaseConflict => "case_conflict",
    }
}
fn policy(value: SyncPolicy) -> &'static str {
    match value {
        SyncPolicy::TwoWay => "two_way",
        SyncPolicy::MirrorLeftToRight => "copy_left_to_right",
        SyncPolicy::MirrorRightToLeft => "copy_right_to_left",
        SyncPolicy::ExistingLeftToRight => "update_existing_left_to_right",
        SyncPolicy::ExistingRightToLeft => "update_existing_right_to_left",
        SyncPolicy::MissingLeftToRight => "copy_missing_left_to_right",
        SyncPolicy::MissingRightToLeft => "copy_missing_right_to_left",
        SyncPolicy::NewerLeftToRight => "copy_newer_or_missing_left_to_right",
        SyncPolicy::NewerRightToLeft => "copy_newer_or_missing_right_to_left",
    }
}
fn indices(state: &SyncState, scope: Scope) -> impl Iterator<Item = usize> + '_ {
    (0..if scope == Scope::Full {
        state.actions.len()
    } else {
        state.review.indices.len()
    })
        .map(move |i| {
            if scope == Scope::Full {
                i
            } else {
                state.review.indices[i]
            }
        })
}
#[derive(Serialize)]
struct Row<'a> {
    original_row: usize,
    name: &'a str,
    status: &'static str,
    direction: &'static str,
    left_path: Option<&'a str>,
    right_path: Option<&'a str>,
    source_path: Option<&'a str>,
    target_folder: Option<&'a str>,
    comparison_display: Option<String>,
    content_comparison: &'static str,
    content_error: Option<&'a str>,
    source_file_bytes: Option<u64>,
    size_changed: Option<bool>,
    modified_time_changed: Option<bool>,
}
fn row(state: &SyncState, index: usize) -> Result<Row<'_>, String> {
    let action: &SyncAction = &state.actions[index];
    let [left, right] = action.side_paths();
    let (size_changed, modified_time_changed) = action.metadata_changes();
    Ok(Row {
        original_row: index + 1,
        name: &action.name,
        status: status(action.status),
        direction: direction(action.direction),
        left_path: left.map(path).transpose()?,
        right_path: right.map(path).transpose()?,
        source_path: action.source_path().map(path).transpose()?,
        target_folder: match action.direction {
            SyncDirection::ToLeft => Some(path(&state.left_dir)?),
            SyncDirection::ToRight => Some(path(&state.right_dir)?),
            SyncDirection::Skip => None,
        },
        comparison_display: action.comparison_text(),
        content_comparison: action.content.key(),
        content_error: action.content.error(),
        source_file_bytes: action.planned_file_bytes(),
        size_changed,
        modified_time_changed,
    })
}
struct Rows<'a> {
    state: &'a SyncState,
    scope: Scope,
}
impl Serialize for Rows<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(None)?;
        for index in indices(self.state, self.scope) {
            seq.serialize_element(&row(self.state, index).map_err(serde::ser::Error::custom)?)?;
        }
        seq.end()
    }
}
#[derive(Serialize)]
struct Report<'a> {
    format: &'static str,
    version: u8,
    comparison: &'static str,
    scope: &'static str,
    left_folder: &'a str,
    right_folder: &'a str,
    policy: &'static str,
    view_query: &'a str,
    view_match_mode: &'static str,
    view_category: &'static str,
    view_sort: &'static str,
    view_descending: bool,
    full_rows: usize,
    exported_rows: usize,
    full_planned: usize,
    exported_planned: usize,
    full_copy_totals: CopyTotals,
    exported_copy_totals: CopyTotals,
    rows: Rows<'a>,
}
fn validate_export(state: &SyncState, scope: Scope) -> Result<(), String> {
    if !ready(state) {
        return Err("Wait for a completed sync plan before exporting".into());
    }
    let stamp = state.stamp.as_ref().expect("ready checked");
    if stamp.left_root != state.left_dir || stamp.right_root != state.right_dir {
        return Err("Refresh the synchronization plan before exporting".into());
    }
    if scope == Scope::Shown {
        let mut seen = std::collections::HashSet::new();
        if state
            .review
            .indices
            .iter()
            .any(|&index| index >= state.actions.len() || !seen.insert(index))
        {
            return Err("Refresh the plan view before exporting".into());
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileListEdit {
    #[default]
    KeepListed,
    SkipListed,
    SkipMasks,
    KeepMasks,
    OrderedRules,
}

pub enum FileListInput {
    File(std::path::PathBuf, bool),
    Text(String),
}

/// Filter one direction of the retained plan by source names or masks.
pub fn import_files_from(
    state: &mut SyncState,
    input: &FileListInput,
    direction: SyncDirection,
    edit: FileListEdit,
) -> Result<usize, String> {
    let skip = read_file_list_indices(state, input, direction, edit)?;
    Ok(state.review.skip_filtered_copies(&mut state.actions, &skip))
}

pub fn preview_files_from(
    state: &SyncState,
    input: &FileListInput,
    direction: SyncDirection,
    edit: FileListEdit,
) -> Result<(usize, Vec<String>), String> {
    let skip = read_file_list_indices(state, input, direction, edit)?;
    let names = skip
        .iter()
        .take(5)
        .map(|&index| state.actions[index].name.clone())
        .collect();
    Ok((skip.len(), names))
}

fn read_file_list_indices(
    state: &SyncState,
    input: &FileListInput,
    direction: SyncDirection,
    edit: FileListEdit,
) -> Result<Vec<usize>, String> {
    validate_export(state, Scope::Full)?;
    match input {
        FileListInput::File(path, nul) => {
            let bytes = crate::name_list_file::read_bytes(path, LIMIT, &|| false)?;
            file_list_skip_indices(state, &bytes, direction, *nul, edit)
        }
        FileListInput::Text(text) => {
            if text.len() > LIMIT {
                return Err("Pasted lists are limited to 1 MiB".into());
            }
            file_list_skip_indices(state, text.as_bytes(), direction, false, edit)
        }
    }
}

fn native_name_bytes(name: &std::ffi::OsStr) -> Result<&[u8], String> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(name.as_bytes())
    }
    #[cfg(not(unix))]
    {
        Ok(path(Path::new(name))?.as_bytes())
    }
}

fn file_list_skip_indices(
    state: &SyncState,
    bytes: &[u8],
    direction: SyncDirection,
    nul: bool,
    edit: FileListEdit,
) -> Result<Vec<usize>, String> {
    let root = match direction {
        SyncDirection::ToRight => &state.left_dir,
        SyncDirection::ToLeft => &state.right_dir,
        SyncDirection::Skip => return Err("Choose a synchronization direction".into()),
    };
    if !nul && bytes.contains(&0) {
        return Err("Select NUL-separated for this list".into());
    }
    let mut requested = std::collections::HashSet::new();
    let mut masks = globset::GlobSetBuilder::new();
    let mut mask_directories = Vec::new();
    let use_masks = matches!(
        edit,
        FileListEdit::SkipMasks | FileListEdit::KeepMasks | FileListEdit::OrderedRules
    );
    let mut ordered_exclusions = Vec::new();
    let mut mask_count = 0;
    let mut cleared_rules = false;
    for record in bytes.split(|&byte| byte == if nul { 0 } else { b'\n' }) {
        let record = if nul {
            record
        } else {
            record.strip_suffix(b"\r").unwrap_or(record)
        };
        if record.is_empty() || (!nul && matches!(record.first(), Some(b'#' | b';'))) {
            continue;
        }
        if edit == FileListEdit::OrderedRules && record == b"!" {
            masks = globset::GlobSetBuilder::new();
            mask_directories.clear();
            ordered_exclusions.clear();
            cleared_rules = true;
            continue;
        }
        let record = if edit == FileListEdit::OrderedRules {
            if let Some(mask) = record
                .strip_prefix(b"+ ")
                .or_else(|| record.strip_prefix(b"include "))
            {
                ordered_exclusions.push(false);
                mask
            } else if let Some(mask) = record
                .strip_prefix(b"- ")
                .or_else(|| record.strip_prefix(b"exclude "))
            {
                ordered_exclusions.push(true);
                mask
            } else {
                return Err(format!(
                    "Rule {} must be an include, exclude, or ! rule",
                    mask_count + 1
                ));
            }
        } else {
            record
        };
        let name = record.strip_prefix(b"./").unwrap_or(record);
        let name = if use_masks {
            name.strip_prefix(b"/").unwrap_or(name)
        } else {
            name
        };
        let directory_mask = use_masks && name.ends_with(b"/");
        let name = if directory_mask {
            &name[..name.len() - 1]
        } else {
            name
        };
        if name.is_empty() || name == b"." || name == b".." || name.contains(&b'/') {
            return Err("List entries must be direct names below the source folder".into());
        }
        if use_masks {
            mask_count += 1;
            mask_directories.push(directory_mask);
            if mask_count > 256 || name.len() > 1024 {
                return Err("Use at most 256 masks, each up to 1024 bytes".into());
            }
            let mask = std::str::from_utf8(name).map_err(|_| "Masks must be UTF-8")?;
            let glob = globset::GlobBuilder::new(mask)
                .literal_separator(true)
                .backslash_escape(true)
                .build()
                .map_err(|error| format!("Invalid mask {mask_count}: {error}"))?;
            masks.add(glob);
        } else {
            requested.insert(name);
        }
    }
    if requested.is_empty() && mask_directories.is_empty() {
        return if cleared_rules {
            Ok(Vec::new())
        } else {
            Err("The rsync list contains no names or masks".into())
        };
    }
    let masks = (!mask_directories.is_empty())
        .then(|| masks.build())
        .transpose()
        .map_err(|error| format!("Could not compile masks: {error}"))?;
    let mut skip = Vec::new();
    let mut matching_rules = Vec::new();
    for (index, row) in state.actions.iter().enumerate() {
        if row.direction != direction {
            continue;
        }
        let source = row.source_path().ok_or("Planned copy has no source path")?;
        if source.parent() != Some(root.as_path()) {
            return Err("Planned source is outside the synchronization folder".into());
        }
        let name = source
            .file_name()
            .ok_or("Planned source has no file name")?;
        let should_skip = if let Some(masks) = &masks {
            masks.matches_into(Path::new(name), &mut matching_rules);
            let first = matching_rules
                .iter()
                .copied()
                .find(|&rule| !mask_directories[rule] || row.source_is_directory());
            match edit {
                FileListEdit::OrderedRules => first.is_some_and(|rule| ordered_exclusions[rule]),
                FileListEdit::SkipMasks => first.is_some(),
                FileListEdit::KeepMasks => first.is_none(),
                _ => unreachable!("masks are used only by mask filters"),
            }
        } else {
            let listed = requested.remove(native_name_bytes(name)?);
            listed == (edit == FileListEdit::SkipListed)
        };
        if should_skip {
            skip.push(index);
        }
    }
    if !requested.is_empty() {
        return Err(format!(
            "{} list entries are not planned for this direction",
            requested.len()
        ));
    }
    Ok(skip)
}

pub fn export_nul_list(state: &SyncState, scope: Scope, format: Format) -> Result<Vec<u8>, String> {
    validate_export(state, scope)?;
    files_from(state, scope, format, true)
}

fn files_from(
    state: &SyncState,
    scope: Scope,
    format: Format,
    nul: bool,
) -> Result<Vec<u8>, String> {
    let (root, direction) = match format {
        Format::FilesFromLeft => (&state.left_dir, SyncDirection::ToRight),
        Format::FilesFromRight => (&state.right_dir, SyncDirection::ToLeft),
        _ => return Err("Choose a direction for the rsync list".into()),
    };
    let mut writer = Bounded(Vec::new());
    for row in indices(state, scope).map(|index| &state.actions[index]) {
        if row.direction != direction {
            continue;
        }
        let source = row.source_path().ok_or("Planned copy has no source path")?;
        if source.parent() != Some(root.as_path()) {
            return Err("Planned source is outside the synchronization folder".into());
        }
        let name = source
            .file_name()
            .ok_or("Planned source has no file name")?;
        let bytes = if nul {
            native_name_bytes(name)?
        } else {
            path(Path::new(name))?.as_bytes()
        };
        if bytes.contains(&0) || (!nul && bytes.iter().any(|byte| matches!(byte, b'\n' | b'\r'))) {
            return Err(
                "A file name cannot be represented with the chosen rsync list separator".into(),
            );
        }
        // A relative prefix keeps leading # and ; from being interpreted as comments.
        writer
            .write_all(b"./")
            .and_then(|()| writer.write_all(bytes))
            .and_then(|()| writer.write_all(if nul { b"\0" } else { b"\n" }))
            .map_err(|error| error.to_string())?;
    }
    if writer.0.is_empty() {
        return Err("No planned source paths in the chosen direction and scope".into());
    }
    Ok(writer.0)
}

pub fn export(state: &SyncState, scope: Scope, format: Format) -> Result<String, String> {
    validate_export(state, scope)?;
    let left = path(&state.left_dir)?;
    let right = path(&state.right_dir)?;
    let full_planned = state
        .actions
        .iter()
        .filter(|row| row.direction != SyncDirection::Skip)
        .count();
    let exported_planned = indices(state, scope)
        .filter(|&i| state.actions[i].direction != SyncDirection::Skip)
        .count();
    let exported_rows = indices(state, scope).count();
    let report = Report {
        format: "commander.sync-plan-report",
        version: 1,
        comparison: if state.compare_contents {
            "shallow_name_size_mtime_and_bytes"
        } else {
            "shallow_name_size_mtime"
        },
        scope: scope.key(),
        left_folder: left,
        right_folder: right,
        policy: policy(state.policy),
        view_query: &state.review.query,
        view_match_mode: if state.review.masks {
            "whole_name_masks"
        } else {
            "contains_all_words"
        },
        view_category: state.review.scope.label(),
        view_sort: state.review.sort.key(),
        view_descending: state.review.descending,
        full_rows: state.actions.len(),
        exported_rows,
        full_planned,
        exported_planned,
        full_copy_totals: CopyTotals::from_rows(&state.actions),
        exported_copy_totals: CopyTotals::from_rows(
            indices(state, scope).map(|index| &state.actions[index]),
        ),
        rows: Rows { state, scope },
    };
    let writer = Bounded(Vec::new());
    let bytes = match format {
        Format::SourceArguments => {
            let mut writer = writer;
            for index in indices(state, scope) {
                let row = &state.actions[index];
                if row.direction == SyncDirection::Skip {
                    continue;
                }
                let source = row.source_path().ok_or("Planned copy has no source path")?;
                let quoted = crate::clipboard::shell_quote(path(source)?);
                if !writer.0.is_empty() {
                    writer.write_all(b" ").map_err(|error| error.to_string())?;
                }
                writer
                    .write_all(quoted.as_bytes())
                    .map_err(|error| error.to_string())?;
            }
            if writer.0.is_empty() {
                return Err("No planned source paths in the chosen scope".into());
            }
            writer.0
        }
        Format::FilesFromLeft | Format::FilesFromRight => files_from(state, scope, format, false)?,
        Format::Json => {
            let mut writer = writer;
            serde_json::to_writer_pretty(&mut writer, &report).map_err(|e| e.to_string())?;
            writer.0
        }
        Format::Csv => {
            let mut csv = csv::Writer::from_writer(writer);
            csv.write_record([
                "Scope",
                "Full rows",
                "Exported rows",
                "Full planned",
                "Exported planned",
                "Left folder",
                "Right folder",
                "Policy",
                "View query",
                "View category",
                "Original row",
                "Name",
                "Status",
                "Direction",
                "Left path",
                "Right path",
                "Source path",
                "Target folder",
                "Comparison (display)",
                "View sort",
                "View descending",
                "Content comparison",
                "Content error",
                "Comparison method",
                "View match mode",
                "Source file bytes",
                "Size changed",
                "Modified time changed",
            ])
            .map_err(|e| e.to_string())?;
            for index in indices(state, scope) {
                let row = row(state, index)?;
                csv.write_record([
                    scope.key().to_string(),
                    state.actions.len().to_string(),
                    exported_rows.to_string(),
                    full_planned.to_string(),
                    exported_planned.to_string(),
                    left.into(),
                    right.into(),
                    report.policy.into(),
                    state.review.query.clone(),
                    report.view_category.into(),
                    row.original_row.to_string(),
                    row.name.into(),
                    row.status.into(),
                    row.direction.into(),
                    row.left_path.unwrap_or("").into(),
                    row.right_path.unwrap_or("").into(),
                    row.source_path.unwrap_or("").into(),
                    row.target_folder.unwrap_or("").into(),
                    row.comparison_display.unwrap_or_default(),
                    report.view_sort.into(),
                    report.view_descending.to_string(),
                    row.content_comparison.into(),
                    row.content_error.unwrap_or("").into(),
                    report.comparison.into(),
                    report.view_match_mode.into(),
                    row.source_file_bytes
                        .map(|bytes| bytes.to_string())
                        .unwrap_or_default(),
                    row.size_changed
                        .map(|value| value.to_string())
                        .unwrap_or_default(),
                    row.modified_time_changed
                        .map(|value| value.to_string())
                        .unwrap_or_default(),
                ])
                .map_err(|e| e.to_string())?;
            }
            csv.flush().map_err(|e| e.to_string())?;
            csv.into_inner().map_err(|e| e.to_string())?.0
        }
    };
    String::from_utf8(bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn state() -> SyncState {
        SyncState {
            compare_contents: false,
            export_scope: Scope::Full,
            review: Default::default(),
            policy: SyncPolicy::TwoWay,
            durability: crate::operation::DurabilityProfile::Fast,
            version_retention: crate::operation::VersionRetentionPolicy::ALL[0],
            actions: vec![],
            left_dir: "/left".into(),
            right_dir: "/right".into(),
            left_show_hidden: false,
            right_show_hidden: false,
            guard: Default::default(),
            stamp: Some(crate::sync_guard::PlanStamp {
                compare_contents: false,
                left_root: "/left".into(),
                right_root: "/right".into(),
                left_show_hidden: false,
                right_show_hidden: false,
                source_fingerprint: 0,
                left_volume: None,
                right_volume: None,
            }),
            settings_fingerprint: 0,
            allow_large_plan: false,
            marker_enabled: false,
            marker_input: String::new(),
            max_planned_bytes_input: String::new(),
            budget_patterns_input: String::new(),
            error: None,
            dry_run: false,
            scan: None,
            kept_edits: 0,
        }
    }
    #[test]
    fn directory_masks_only_match_folders_and_preserve_rule_order() {
        let left = crate::testutil::TempDir::new();
        let right = crate::testutil::TempDir::new();
        left.file("build.cache", "file");
        left.dir("build.debug");
        #[cfg(unix)]
        std::os::unix::fs::symlink("build.debug", left.path().join("build.link")).unwrap();
        let mut state = state();
        state.left_dir = left.path().into();
        state.right_dir = right.path().into();
        let (actions, stamp) =
            crate::sync_guard::build_plan(left.path(), right.path(), false, false, state.policy)
                .unwrap();
        state.actions = actions;
        state.stamp = Some(stamp);
        let input = FileListInput::Text("- build*/".into());
        assert_eq!(
            preview_files_from(
                &state,
                &input,
                SyncDirection::ToRight,
                FileListEdit::OrderedRules
            ),
            Ok((1, vec!["build.debug".into()]))
        );
        let ordered = FileListInput::Text("+ build*/\n- build*".into());
        let (_, names) = preview_files_from(
            &state,
            &ordered,
            SyncDirection::ToRight,
            FileListEdit::OrderedRules,
        )
        .unwrap();
        assert!(names.contains(&"build.cache".to_owned()));
        assert!(!names.contains(&"build.debug".to_owned()));
    }

    #[test]
    fn ordered_rules_take_the_first_match_and_keep_unmatched_rows() {
        let mut state = state();
        state.actions = vec![
            crate::sync::test_action("keep.tmp", SyncStatus::LeftOnly, SyncDirection::ToRight),
            crate::sync::test_action("drop.tmp", SyncStatus::LeftOnly, SyncDirection::ToRight),
            crate::sync::test_action("keep.txt", SyncStatus::LeftOnly, SyncDirection::ToRight),
            crate::sync::test_action("reverse.tmp", SyncStatus::RightOnly, SyncDirection::ToLeft),
        ];
        let before = state.actions.clone();
        for (rules, expected) in [
            ("+ keep.tmp\n- *.tmp", vec![1]),
            ("- *.tmp\n+ keep.tmp", vec![0, 1]),
            ("exclude *.tmp\n!\nexclude /keep.txt", vec![2]),
            ("- *\n!\ninclude /keep.txt", vec![]),
            ("- *\n!", vec![]),
        ] {
            assert_eq!(
                file_list_skip_indices(
                    &state,
                    rules.as_bytes(),
                    SyncDirection::ToRight,
                    false,
                    FileListEdit::OrderedRules
                ),
                Ok(expected)
            );
        }
        assert!(
            file_list_skip_indices(
                &state,
                b"- *.tmp\nhide keep.tmp",
                SyncDirection::ToRight,
                false,
                FileListEdit::OrderedRules
            )
            .is_err()
        );
        assert_eq!(state.actions, before);
    }

    #[test]
    fn rsync_exclusion_masks_are_case_sensitive_and_directional() {
        let mut state = state();
        state.actions = vec![
            crate::sync::test_action("a.tmp", SyncStatus::LeftOnly, SyncDirection::ToRight),
            crate::sync::test_action("b.TMP", SyncStatus::LeftOnly, SyncDirection::ToRight),
            crate::sync::test_action("reverse.tmp", SyncStatus::RightOnly, SyncDirection::ToLeft),
            crate::sync::test_action("part1.bak", SyncStatus::LeftOnly, SyncDirection::ToRight),
        ];
        let before = state.actions.clone();
        let masks = b"# comment\r\n*.tmp\r\npart?.bak\r\nunused*\r\n";
        assert_eq!(
            file_list_skip_indices(
                &state,
                masks,
                SyncDirection::ToRight,
                false,
                FileListEdit::SkipMasks
            )
            .unwrap(),
            [0, 3]
        );
        assert!(
            file_list_skip_indices(
                &state,
                b"*.tmp\n[bad",
                SyncDirection::ToRight,
                false,
                FileListEdit::SkipMasks
            )
            .is_err()
        );
        assert_eq!(state.actions, before);
        let pasted = FileListInput::Text("*.tmp\npart?.bak".into());
        assert_eq!(
            preview_files_from(
                &state,
                &pasted,
                SyncDirection::ToRight,
                FileListEdit::KeepMasks
            ),
            Ok((1, vec!["b.TMP".into()])),
        );
        assert_eq!(state.actions, before);
        assert_eq!(
            import_files_from(
                &mut state,
                &pasted,
                SyncDirection::ToRight,
                FileListEdit::KeepMasks
            ),
            Ok(1)
        );
        assert_eq!(state.actions[0].direction, SyncDirection::ToRight);
        assert_eq!(state.actions[1].direction, SyncDirection::Skip);
        assert_eq!(state.actions[2].direction, SyncDirection::ToLeft);
        assert_eq!(state.actions[3].direction, SyncDirection::ToRight);
    }

    #[test]
    fn import_files_from_limits_only_the_selected_direction_atomically() {
        let mut state = state();
        state.actions = vec![
            crate::sync::test_action("#keep", SyncStatus::LeftOnly, SyncDirection::ToRight),
            crate::sync::test_action("drop", SyncStatus::LeftOnly, SyncDirection::ToRight),
            crate::sync::test_action("reverse", SyncStatus::RightOnly, SyncDirection::ToLeft),
        ];
        let original = state.actions.clone();
        for bad in [b"./missing\n".as_slice(), b"../drop\n", b"./#keep\0"] {
            assert!(
                file_list_skip_indices(
                    &state,
                    bad,
                    SyncDirection::ToRight,
                    false,
                    FileListEdit::KeepListed
                )
                .is_err()
            );
            assert_eq!(state.actions, original);
        }
        let dir = crate::testutil::TempDir::new();
        let list = FileListInput::File(dir.file("list.txt", "# comment\r\n./#keep\r\n"), false);
        assert_eq!(
            preview_files_from(
                &state,
                &list,
                SyncDirection::ToRight,
                FileListEdit::KeepListed
            ),
            Ok((1, vec!["drop".into()])),
        );
        assert_eq!(state.actions, original);
        assert_eq!(
            import_files_from(
                &mut state,
                &list,
                SyncDirection::ToRight,
                FileListEdit::KeepListed
            ),
            Ok(1)
        );
        assert_eq!(state.actions[0].direction, SyncDirection::ToRight);
        assert_eq!(state.actions[1].direction, SyncDirection::Skip);
        assert_eq!(state.actions[2].direction, SyncDirection::ToLeft);
        state.actions = original.clone();
        assert!(
            file_list_skip_indices(
                &state,
                b"./#keep\0./missing\0",
                SyncDirection::ToRight,
                true,
                FileListEdit::SkipListed
            )
            .is_err()
        );
        assert_eq!(state.actions, original);
        let skip = file_list_skip_indices(
            &state,
            b"./#keep\0",
            SyncDirection::ToRight,
            true,
            FileListEdit::SkipListed,
        )
        .unwrap();
        assert_eq!(
            state.review.skip_filtered_copies(&mut state.actions, &skip),
            1
        );
        assert_eq!(state.actions[0].direction, SyncDirection::Skip);
        assert_eq!(state.actions[1].direction, SyncDirection::ToRight);
        assert_eq!(state.actions[2].direction, SyncDirection::ToLeft);
    }

    #[test]
    fn nul_rsync_list_preserves_newlines() {
        let left = crate::testutil::TempDir::new();
        let right = crate::testutil::TempDir::new();
        left.file("#line\nbreak", "bytes");
        let mut state = state();
        state.left_dir = left.path().into();
        state.right_dir = right.path().into();
        let (actions, stamp) =
            crate::sync_guard::build_plan(left.path(), right.path(), false, false, state.policy)
                .unwrap();
        state.actions = actions;
        state.stamp = Some(stamp);
        assert_eq!(
            export_nul_list(&state, Scope::Full, Format::FilesFromLeft).unwrap(),
            b"./#line\nbreak\0"
        );
        assert!(export(&state, Scope::Full, Format::FilesFromLeft).is_err());
        assert!(export_nul_list(&state, Scope::Full, Format::FilesFromRight).is_err());
    }

    #[test]
    fn rsync_lists_separate_roots_and_reject_line_breaks() {
        let mut state = state();
        state.actions = vec![
            crate::sync::test_action("#left file", SyncStatus::LeftOnly, SyncDirection::ToRight),
            crate::sync::test_action("right file ", SyncStatus::RightOnly, SyncDirection::ToLeft),
            crate::sync::test_action("skip", SyncStatus::Identical, SyncDirection::Skip),
        ];
        assert_eq!(
            export(&state, Scope::Full, Format::FilesFromLeft).unwrap(),
            "./#left file\n"
        );
        assert_eq!(
            export(&state, Scope::Full, Format::FilesFromRight).unwrap(),
            "./right file \n"
        );
        state.review.indices = vec![0, 2];
        assert!(export(&state, Scope::Shown, Format::FilesFromRight).is_err());
        state.actions.push(crate::sync::test_action(
            "new\nline",
            SyncStatus::LeftOnly,
            SyncDirection::ToRight,
        ));
        assert!(export(&state, Scope::Full, Format::FilesFromLeft).is_err());
        assert_eq!(
            export(&state, Scope::Shown, Format::FilesFromLeft).unwrap(),
            "./#left file\n"
        );
    }

    #[test]
    fn source_arguments_follow_direction_and_shown_order_and_exclude_skips() {
        let mut state = state();
        state.actions = vec![
            crate::sync::test_action("with space", SyncStatus::LeftOnly, SyncDirection::ToRight),
            crate::sync::test_action("skip", SyncStatus::Identical, SyncDirection::Skip),
            crate::sync::test_action("quote's", SyncStatus::RightOnly, SyncDirection::ToLeft),
        ];
        let left = crate::clipboard::shell_quote("/left/with space");
        let right = crate::clipboard::shell_quote("/right/quote's");
        assert_eq!(
            export(&state, Scope::Full, Format::SourceArguments).unwrap(),
            format!("{left} {right}"),
        );
        state.review.indices = vec![2, 0];
        assert_eq!(
            export(&state, Scope::Shown, Format::SourceArguments).unwrap(),
            format!("{right} {left}"),
        );
        state.review.indices = vec![1];
        assert!(export(&state, Scope::Shown, Format::SourceArguments).is_err());
    }

    #[test]
    fn reports_export_exact_source_bytes_and_distinguish_zero_from_skip() {
        let left = crate::testutil::TempDir::new();
        let right = crate::testutil::TempDir::new();
        left.file("pair.txt", "abc");
        right.file("pair.txt", "abcdef");
        left.file("empty.txt", "");
        left.file("skip.txt", "skip");
        let mut state = state();
        state.left_dir = left.path().into();
        state.right_dir = right.path().into();
        let (actions, stamp) =
            crate::sync_guard::build_plan(left.path(), right.path(), false, false, state.policy)
                .unwrap();
        state.actions = actions;
        state.stamp = Some(stamp);
        state
            .actions
            .iter_mut()
            .find(|row| row.name == "skip.txt")
            .unwrap()
            .direction = SyncDirection::Skip;

        for (direction, expected) in [(SyncDirection::ToLeft, 6), (SyncDirection::ToRight, 3)] {
            state
                .actions
                .iter_mut()
                .find(|row| row.name == "pair.txt")
                .unwrap()
                .direction = direction;
            let json = export(&state, Scope::Full, Format::Json).unwrap();
            let value: serde_json::Value = serde_json::from_str(&json).unwrap();
            let rows = value["rows"].as_array().unwrap();
            let find = |name| rows.iter().find(|row| row["name"] == name).unwrap();
            assert_eq!(find("pair.txt")["source_file_bytes"], expected);
            assert_eq!(find("pair.txt")["size_changed"], true);
            assert!(find("empty.txt")["size_changed"].is_null());
            assert_eq!(find("empty.txt")["source_file_bytes"], 0);
            assert!(find("skip.txt")["source_file_bytes"].is_null());

            let csv = export(&state, Scope::Full, Format::Csv).unwrap();
            let mut reader = csv::Reader::from_reader(csv.as_bytes());
            assert_eq!(&reader.headers().unwrap()[25], "Source file bytes");
            assert_eq!(&reader.headers().unwrap()[26], "Size changed");
            for row in reader.records().map(Result::unwrap) {
                match &row[11] {
                    "pair.txt" => assert_eq!(row[25].parse::<u64>().unwrap(), expected),
                    "empty.txt" => assert_eq!(&row[25], "0"),
                    "skip.txt" => assert_eq!(&row[25], ""),
                    _ => panic!("unexpected row"),
                }
            }
        }
    }

    #[test]
    fn reports_distinguish_words_from_masks_without_changing_plan_or_csv_positions() {
        let mut state = state();
        state.actions = vec![
            crate::sync::test_action("notes.md", SyncStatus::LeftOnly, SyncDirection::ToRight),
            crate::sync::test_action("readme.md", SyncStatus::RightOnly, SyncDirection::ToLeft),
        ];
        state.review.query = "*.md;!read*".into();
        let original = state.actions.clone();
        for (masks, mode, count) in [
            (false, "contains_all_words", 0),
            (true, "whole_name_masks", 1),
        ] {
            state.review.masks = masks;
            state.review.refresh(&state.actions);
            for scope in [Scope::Full, Scope::Shown] {
                let report: serde_json::Value =
                    serde_json::from_str(&export(&state, scope, Format::Json).unwrap()).unwrap();
                assert_eq!(report["view_match_mode"], mode);
                assert_eq!(report["view_query"], "*.md;!read*");
                assert_eq!(
                    report["exported_rows"],
                    if scope == Scope::Full { 2 } else { count }
                );
                let csv = export(&state, scope, Format::Csv).unwrap();
                let mut reader = csv::Reader::from_reader(csv.as_bytes());
                let headers = reader.headers().unwrap().clone();
                assert_eq!(&headers[8], "View query");
                assert_eq!(&headers[24], "View match mode");
                for record in reader.records() {
                    let record = record.unwrap();
                    assert_eq!(&record[8], "*.md;!read*");
                    assert_eq!(&record[24], mode);
                }
            }
        }
        assert_eq!(state.actions, original);
    }
    #[test]
    fn content_reports_expose_applied_mode_results_errors_and_fail_closed_during_mode_changes() {
        let mut state = state();
        state.actions = vec![
            crate::sync::test_action("equal", SyncStatus::LeftNewer, SyncDirection::ToRight),
            crate::sync::test_action("unreadable", SyncStatus::Identical, SyncDirection::Skip),
        ];
        state.compare_contents = true;
        assert!(!ready(&state));
        state.stamp.as_mut().unwrap().compare_contents = true;
        state.actions[0].set_content(crate::sync_content::Comparison::Equal, state.policy);
        state.actions[1].set_content(
            crate::sync_content::Comparison::Unavailable("denied, \"target\"".into()),
            state.policy,
        );
        let value: serde_json::Value =
            serde_json::from_str(&export(&state, Scope::Full, Format::Json).unwrap()).unwrap();
        assert_eq!(value["comparison"], "shallow_name_size_mtime_and_bytes");
        assert_eq!(value["rows"][0]["content_comparison"], "equal");
        assert_eq!(value["rows"][0]["direction"], "skip");
        assert_eq!(value["rows"][1]["content_error"], "denied, \"target\"");
        let csv = export(&state, Scope::Full, Format::Csv).unwrap();
        let mut reader = csv::Reader::from_reader(csv.as_bytes());
        assert_eq!(&reader.headers().unwrap()[21], "Content comparison");
        let rows = reader.records().map(Result::unwrap).collect::<Vec<_>>();
        assert_eq!(&rows[0][21], "equal");
        assert_eq!(&rows[1][22], "denied, \"target\"");
    }

    #[test]
    fn shown_reports_follow_sorted_projection_and_full_reports_keep_original_order() {
        let mut state = state();
        state.actions = vec![
            crate::sync::test_action("b2", SyncStatus::LeftOnly, SyncDirection::ToRight),
            crate::sync::test_action("a10", SyncStatus::LeftOnly, SyncDirection::ToRight),
            crate::sync::test_action("a2", SyncStatus::LeftOnly, SyncDirection::ToRight),
            crate::sync::test_action("A2", SyncStatus::LeftOnly, SyncDirection::ToRight),
        ];
        state.review.sort = crate::sync_review::Sort::Name;
        state.review.descending = true;
        state.review.refresh(&state.actions);
        let shown: serde_json::Value =
            serde_json::from_str(&export(&state, Scope::Shown, Format::Json).unwrap()).unwrap();
        let full: serde_json::Value =
            serde_json::from_str(&export(&state, Scope::Full, Format::Json).unwrap()).unwrap();
        assert_eq!(shown["view_sort"], "name");
        assert_eq!(shown["view_descending"], true);
        assert_eq!(
            shown["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["original_row"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            [1, 2, 4, 3]
        );
        assert_eq!(
            full["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["original_row"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        let csv = export(&state, Scope::Shown, Format::Csv).unwrap();
        let mut reader = csv::Reader::from_reader(csv.as_bytes());
        assert_eq!(&reader.headers().unwrap()[19], "View sort");
        let rows = reader.records().collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(&rows[2][10], "4");
        assert_eq!(&rows[2][19], "name");
        assert_eq!(&rows[2][20], "true");
    }

    #[test]
    fn reports_preserve_full_and_shown_scope_original_rows_directions_paths_and_csv_controls() {
        let mut state = state();
        let name = "=notes,\"café\"\r\n.txt";
        state.actions = vec![
            crate::sync::test_action(name, SyncStatus::Differing, SyncDirection::ToLeft),
            crate::sync::test_action("notes skipped", SyncStatus::LeftOnly, SyncDirection::Skip),
            crate::sync::test_action("hidden", SyncStatus::RightOnly, SyncDirection::ToLeft),
            crate::sync::test_action("folder", SyncStatus::DirectoryPair, SyncDirection::Skip),
        ];
        state.review.query = "NOTES".into();
        state.review.refresh(&state.actions);
        let original = state.actions.clone();
        let full: serde_json::Value =
            serde_json::from_str(&export(&state, Scope::Full, Format::Json).unwrap()).unwrap();
        let shown: serde_json::Value =
            serde_json::from_str(&export(&state, Scope::Shown, Format::Json).unwrap()).unwrap();
        assert_eq!(full["exported_rows"], 4);
        assert_eq!(full["full_planned"], 2);
        assert_eq!(shown["exported_rows"], 2);
        assert_eq!(shown["exported_planned"], 1);
        assert_eq!(shown["scope"], "shown_rows");
        assert_eq!(shown["rows"][0]["name"], name);
        assert_eq!(shown["rows"][0]["source_path"], format!("/right/{name}"));
        assert_eq!(shown["rows"][0]["target_folder"], "/left");
        assert_eq!(shown["rows"][1]["source_path"], serde_json::Value::Null);
        assert_eq!(full["rows"][3]["status"], "uncompared_folder_pair");
        let csv = export(&state, Scope::Full, Format::Csv).unwrap();
        let mut reader = csv::Reader::from_reader(csv.as_bytes());
        let records = reader.records().collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(records.len(), 4);
        assert_eq!(&records[0][11], name);
        assert_eq!(&records[0][10], "1");
        assert_eq!(&records[0][13], "to_left");
        assert_eq!(state.actions, original);
        state.review.query = "absent".into();
        state.review.refresh(&state.actions);
        let empty: serde_json::Value =
            serde_json::from_str(&export(&state, Scope::Shown, Format::Json).unwrap()).unwrap();
        assert_eq!(empty["exported_rows"], 0);
        assert_eq!(empty["full_rows"], 4);
        assert_eq!(
            csv::Reader::from_reader(
                export(&state, Scope::Shown, Format::Csv)
                    .unwrap()
                    .as_bytes()
            )
            .records()
            .count(),
            0
        );
    }
    #[test]
    fn unavailable_mismatched_invalid_projection_and_oversized_reports_fail_without_a_prefix() {
        let mut state = state();
        state.actions = vec![crate::sync::test_action(
            "name",
            SyncStatus::LeftOnly,
            SyncDirection::ToRight,
        )];
        state.review.refresh(&state.actions);
        state.error = Some("scan failed".into());
        assert!(export(&state, Scope::Full, Format::Json).is_err());
        state.error = None;
        let stamp = state.stamp.take();
        assert!(export(&state, Scope::Full, Format::Csv).is_err());
        state.stamp = stamp;
        state.left_dir = "/changed".into();
        assert!(export(&state, Scope::Full, Format::Json).is_err());
        state.left_dir = "/left".into();
        state.review.indices = vec![0, 0];
        assert!(export(&state, Scope::Shown, Format::Json).is_err());
        state.review.indices = vec![1];
        assert!(export(&state, Scope::Shown, Format::Csv).is_err());
        state.actions[0] = crate::sync::test_action(
            &"x".repeat(LIMIT + 1),
            SyncStatus::LeftOnly,
            SyncDirection::ToRight,
        );
        for format in Format::ALL {
            assert!(export(&state, Scope::Full, format).is_err());
        }
        state.actions[0].name = "\0".repeat(LIMIT / 5);
        assert!(export(&state, Scope::Full, Format::Json).is_err());
    }
    #[cfg(unix)]
    #[test]
    fn non_utf8_retained_source_paths_are_refused_instead_of_exporting_lossy_identities() {
        use std::os::unix::ffi::OsStringExt;
        let temp = crate::testutil::TempDir::new();
        let valid = temp.file("valid", "data");
        let mut entry =
            crate::panel::FileEntry::from_meta(valid.clone(), &std::fs::metadata(valid).unwrap())
                .unwrap();
        // APFS refuses these names at creation; model the native PathBuf retained
        // by a provider without requiring the host filesystem to support it.
        entry.path = temp
            .path()
            .join(std::ffi::OsString::from_vec(vec![b'n', 0xff]));
        let mut state = state();
        state.actions = crate::sync::sync_diff(&[entry], &[], state.policy);
        state.left_dir = temp.path().into();
        state.stamp.as_mut().unwrap().left_root = state.left_dir.clone();
        assert_eq!(
            export_nul_list(&state, Scope::Full, Format::FilesFromLeft).unwrap(),
            b"./n\xff\0"
        );
        for format in Format::ALL {
            assert!(export(&state, Scope::Full, format).is_err());
        }
    }
}
