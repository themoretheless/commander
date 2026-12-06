//! Batch rename planning helpers and apply path.

use std::path::Path;

use super::super::{ActivePanel, BatchRenameContext, Workspace};
use super::rename::{RenameExecutionError, latch_rename_execution_error};

/// Every name currently in `dir` (best-effort), so a rename batch can be
/// ordered against the live directory at apply/replay time.
pub fn dir_names(dir: &Path) -> std::collections::HashSet<String> {
    dir_names_with_lossy(dir).0
}

/// [`dir_names`], plus the (lossy) names that are not valid UTF-8: the
/// String-based rename plan cannot address those on disk.
fn dir_names_with_lossy(
    dir: &Path,
) -> (
    std::collections::HashSet<String>,
    std::collections::HashSet<String>,
) {
    let mut names = std::collections::HashSet::new();
    let mut lossy = std::collections::HashSet::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let raw = entry.file_name();
        let name = raw.to_string_lossy().to_string();
        if raw.to_str().is_none() {
            lossy.insert(name.clone());
        }
        names.insert(name);
    }
    (names, lossy)
}

/// Apply a `(from, to)` rename map in `dir` by computing a mid-batch-safe
/// order (swaps, rotations and case-only renames are staged through a temp;
/// see [`crate::rename_order`]) and executing it, rolling back on an OS
/// failure. Returns how many entries were renamed, or a user-facing error
/// (an unresolvable conflict, or the first OS error).
#[cfg(test)]
pub fn apply_rename_order(
    dir: &Path,
    map: &[(String, String)],
    existing: &std::collections::HashSet<String>,
) -> Result<usize, RenameExecutionError> {
    apply_rename_order_with_folding(
        dir,
        map,
        existing,
        crate::rename_order::NameFolding::CaseFolded,
    )
}

pub fn apply_rename_order_with_folding(
    dir: &Path,
    map: &[(String, String)],
    existing: &std::collections::HashSet<String>,
    folding: crate::rename_order::NameFolding,
) -> Result<usize, RenameExecutionError> {
    apply_rename_order_using_folding(dir, map, existing, folding, |from, to| {
        crate::fs_at::rename_noreplace(&dir.join(from), &dir.join(to))
    })
}

#[cfg(test)]
pub fn apply_rename_order_using<E: std::fmt::Display>(
    dir: &Path,
    map: &[(String, String)],
    existing: &std::collections::HashSet<String>,
    rename: impl FnMut(&str, &str) -> Result<(), E>,
) -> Result<usize, RenameExecutionError> {
    apply_rename_order_using_folding(
        dir,
        map,
        existing,
        crate::rename_order::NameFolding::CaseFolded,
        rename,
    )
}

pub fn apply_rename_order_using_folding<E: std::fmt::Display>(
    dir: &Path,
    map: &[(String, String)],
    existing: &std::collections::HashSet<String>,
    folding: crate::rename_order::NameFolding,
    rename: impl FnMut(&str, &str) -> Result<(), E>,
) -> Result<usize, RenameExecutionError> {
    use crate::rename_order::{RenameOrder, apply_steps, safe_rename_order_with};
    match safe_rename_order_with(map, existing, folding) {
        RenameOrder::Conflict(why) => Err(RenameExecutionError::unchanged(why)),
        RenameOrder::Steps(steps) => apply_steps(&steps, rename).map_err(|error| {
            let message = error.to_string();
            if error.rollback_failures.is_empty() {
                RenameExecutionError::unchanged(message)
            } else {
                let mut paths = error
                    .rollback_failures
                    .iter()
                    .flat_map(|failure| [dir.join(&failure.from), dir.join(&failure.to)])
                    .collect::<Vec<_>>();
                paths.sort();
                paths.dedup();
                RenameExecutionError::uncertain(message, paths)
            }
        }),
    }
}

pub fn batch_rename_context(workspace: &Workspace) -> Option<BatchRenameContext> {
    let panel = workspace.active_panel_ref();
    let entries = panel.selected_or_cursor().ok()?;
    let dirs = entries
        .iter()
        .filter(|e| e.is_dir)
        .map(|e| e.name.clone())
        .collect();
    let modified = entries
        .iter()
        .filter_map(|entry| entry.modified.map(|time| (entry.name.clone(), time)))
        .collect();
    let created = entries
        .iter()
        .filter_map(|entry| entry.created.map(|time| (entry.name.clone(), time)))
        .collect();
    let accessed = entries
        .iter()
        .filter_map(|entry| entry.accessed.map(|time| (entry.name.clone(), time)))
        .collect();
    let snapshot = panel.size_snapshot();
    let sizes = entries
        .iter()
        .filter_map(|entry| {
            let bytes = if entry.is_dir {
                snapshot.size_of(&entry.path)?
            } else {
                entry.size
            };
            Some((entry.name.clone(), bytes))
        })
        .collect();
    let targets: Vec<String> = entries.into_iter().map(|e| e.name).collect();
    if targets.is_empty() {
        return None;
    }
    Some(BatchRenameContext {
        opened_at: std::time::SystemTime::now(),
        photo_dates: Default::default(),
        camera_models: Default::default(),
        photo_bindings: Default::default(),
        modified,
        created,
        accessed,
        sizes,
        panel: workspace.active,
        dir: panel.current_path.clone(),
        folding: crate::rename_order::NameFolding::from_case_sensitive(
            crate::volume_profile::profile(&panel.current_path).case_sensitive,
        ),
        targets,
        dirs,
        existing: panel.entries().iter().map(|e| e.name.clone()).collect(),
    })
}

/// Apply a batch rename to the exact context captured when its dialog
/// opened. The live directory is re-read at commit time so newly-created
/// siblings still participate in collision checks.
pub fn apply_batch_rename_in(
    workspace: &mut Workspace,
    context: &BatchRenameContext,
    rule: &crate::rename::RenameRule,
) -> Result<usize, String> {
    if let Some(reason) = workspace.mutation_block_reason("batch rename") {
        return Err(reason);
    }
    if context.targets.is_empty() {
        return Err("Nothing selected to rename".into());
    }
    if let Some(error) = rule
        .batch_label
        .as_ref()
        .and_then(crate::rename::BatchLabel::error)
    {
        return Err(error.into());
    }
    if let Some(error) = crate::rename::name_list_error(rule, context.targets.len()) {
        return Err(error);
    }
    if let Some(error) = crate::rename::regex_error(rule) {
        return Err(format!(
            "Invalid {}: {error}",
            if rule.regex { "regex" } else { "find pattern" }
        ));
    }
    let (existing, lossy) = dir_names_with_lossy(&context.dir);
    // A non-UTF-8 name is only known here by its lossy U+FFFD form, which
    // names no file (or, worse, a different one): refuse instead of guessing.
    if let Some(name) = context.targets.iter().find(|name| lossy.contains(*name)) {
        return Err(format!(
            "\"{name}\" is not valid UTF-8 and cannot be batch renamed; rename it on its own first"
        ));
    }
    if rule
        .date_stamp
        .as_ref()
        .is_some_and(|stamp| stamp.source == crate::rename::DateSource::Photographed)
        && context.targets.iter().any(|name| {
            !context
                .photo_bindings
                .get(name)
                .is_some_and(crate::image_metadata::Identity::still_matches)
        })
    {
        return Err("Photo dates are missing or stale; read them again before renaming".into());
    }
    if context.camera_counter_needs_metadata(rule) {
        return Err("Read photo metadata to count by camera model".into());
    }
    if rule.numbering.is_some()
        && rule.number_by_camera
        && context.targets.iter().any(|name| {
            context.camera_models.contains_key(name)
                && !context
                    .photo_bindings
                    .get(name)
                    .is_some_and(crate::image_metadata::Identity::still_matches)
        })
    {
        return Err("Camera models are stale; read photo metadata again before renaming".into());
    }
    let plans = context.plan(&existing, rule);
    if plans
        .iter()
        .any(|plan| plan.status == crate::rename::PlanStatus::ExpansionLimit)
    {
        return Err("Replacement output exceeds 64 KiB; no names were changed".into());
    }
    if plans
        .iter()
        .any(|p| p.status == crate::rename::PlanStatus::FolderUnavailable)
    {
        return Err(
            "Folder level is unavailable or separator is invalid; no names were changed".into(),
        );
    }
    if plans
        .iter()
        .any(|p| p.status == crate::rename::PlanStatus::DateUnavailable)
    {
        return Err(
            "Date format or the chosen timestamps are unavailable; no names were changed".into(),
        );
    }
    if plans
        .iter()
        .any(|p| p.status == crate::rename::PlanStatus::Invalid)
    {
        return Err("Fix the invalid names first".into());
    }
    // Every row whose name actually changes (Ok or a resolvable collision).
    let changes: Vec<(String, String)> = plans
        .iter()
        .filter(|p| p.to != p.from)
        .map(|p| (p.from.clone(), p.to.clone()))
        .collect();
    if changes.is_empty() {
        return Ok(0);
    }
    let dir = context.dir.clone();

    let done = match apply_rename_order_with_folding(&dir, &changes, &existing, context.folding) {
        Ok(done) => done,
        Err(error) => {
            latch_rename_execution_error(workspace, &error);
            refresh_panels_showing(workspace, &context.dir);
            return Err(error.to_string());
        }
    };
    // Record the batch as one undoable unit (Cmd+Z reverts the whole run).
    if done > 0 {
        workspace
            .undo
            .record(crate::undo::Action::BatchRename {
                dir,
                pairs: changes,
                folding: context.folding,
            })
            .map_err(|error| workspace.history_invariant_error(error))?;
    }
    let panel = match context.panel {
        ActivePanel::Left => &mut workspace.left,
        ActivePanel::Right => &mut workspace.right,
    };
    if panel.current_path == context.dir {
        panel.clear_selection();
    }
    refresh_panels_showing(workspace, &context.dir);
    Ok(done)
}

/// Re-list every panel showing `dir`, not just the dialog's, so the other
/// side never keeps the old names when its watcher is unavailable.
fn refresh_panels_showing(workspace: &mut Workspace, dir: &Path) {
    for panel in [&mut workspace.left, &mut workspace.right] {
        if panel.current_path == dir {
            panel.refresh();
        }
    }
}
