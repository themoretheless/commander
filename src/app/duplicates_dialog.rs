//! Duplicate-finder sheet: groups byte-identical files in the active folder,
//! lets the user pick which copy to keep per group, and trashes the rest.
//! Grouping and keep-policy live in `crate::dedup`.

use super::*;
use crate::dedup::{KeepPolicy, bytes_reclaimed, delete_count, keep_plan, trashed_members};
use crate::panel::format_size;

/// Toast for a Trash request the workspace refused: the block reason when
/// there is one, else a neutral message with the next step (the request can
/// also fail because the Trash worker could not start, not only when busy).
fn trash_refused_message(reason: Option<String>) -> String {
    reason.unwrap_or_else(|| {
        "Could not start moving duplicates to Trash. \
         Wait for any running operation to finish, then try again."
            .to_string()
    })
}

/// Radio label for one copy: its name and, when known, how long ago it was
/// modified, so the user can judge which copy to keep.
fn copy_label(
    file: &crate::dedup::FileKey,
    now: std::time::SystemTime,
    root: Option<&std::path::Path>,
) -> String {
    let name = file
        .path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let name = root
        .and_then(|root| file.path.strip_prefix(root).ok())
        .map_or(name, |relative| relative.display().to_string());
    match file.modified {
        Some(modified) => format!(
            "{name}  \u{00b7}  {}",
            crate::reldate::relative_date(modified, now)
        ),
        None => name,
    }
}

fn scoped_copy_label(
    file: &crate::dedup::FileKey,
    now: std::time::SystemTime,
    root: &std::path::Path,
    other: Option<&std::path::Path>,
    recursive: bool,
) -> String {
    if let Some(other) = other {
        let roots = [root, other];
        let owner = crate::dedup_scan::root_owner(&file.path, roots);
        return owner.map_or_else(
            || file.path.display().to_string(),
            |i| {
                format!(
                    "Folder {} / {}",
                    i + 1,
                    copy_label(file, now, Some(roots[i]))
                )
            },
        );
    }
    copy_label(file, now, recursive.then_some(root))
}

/// Accessible name for a keep radio: the copy plus its group, since the
/// radios of every group are siblings and the group header is a separate
/// label.
fn keep_radio_name(label: &str, group: usize, groups: usize, copies: usize) -> String {
    format!(
        "Keep {label} (group {} of {groups}, {copies} copies)",
        group + 1
    )
}

/// Progress line shown while the duplicate scan hashes files.
fn scan_progress_text(hashed: usize, to_hash: usize) -> String {
    format!(
        "Comparing file contents\u{2026} {} of {to_hash} files",
        hashed.min(to_hash)
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeepAction {
    Apply(KeepPolicy),
    ApplyShown,
    KeepAll,
    KeepShown,
    Undo,
    Redo,
    PreferRoot(usize),
    CopyCsv,
    CopyShownCsv,
    CopyShownJson,
    CopyJson,
    CopyPaths(crate::dedup::PathList),
    CopyShownPaths(crate::dedup::PathList),
    Sort(crate::dedup::GroupSort),
}

/// Pick one existing member from the preferred captured owner, retaining
/// unmatched groups and original member indices (independent of view sorting).
fn prefer_root_keepers(
    groups: &[crate::dedup::DupGroup],
    keep: &mut [Option<usize>],
    roots: &[std::path::PathBuf],
    preferred: usize,
) -> usize {
    if preferred >= roots.len() {
        return 0;
    }
    let mut changed = 0;
    for (group, choice) in groups.iter().zip(keep) {
        if let Some(index) = group.files.iter().position(|file| {
            crate::dedup_scan::root_owner(&file.path, roots.iter().map(std::path::PathBuf::as_path))
                == Some(preferred)
        }) && *choice != Some(index)
        {
            *choice = Some(index);
            changed += 1;
        }
    }
    changed
}

#[derive(Clone, Copy)]
enum FolderPlanAction {
    KeepGroups,
    PreferCopy,
}

fn apply_folder_plan(
    groups: &[crate::dedup::DupGroup],
    keep: &mut [Option<usize>],
    folder: &std::path::Path,
    recursive: bool,
    action: FolderPlanAction,
) {
    let matches = |file: &crate::dedup::FileKey| file_in_folder(file, folder, recursive);
    for (group, choice) in groups.iter().zip(keep) {
        if let Some(first) = group.files.iter().position(matches) {
            match action {
                FolderPlanAction::KeepGroups => *choice = None,
                FolderPlanAction::PreferCopy => {
                    if !choice
                        .and_then(|index| group.files.get(index))
                        .is_some_and(matches)
                    {
                        *choice = Some(first);
                    }
                }
            }
        }
    }
}

fn file_in_folder(file: &crate::dedup::FileKey, folder: &std::path::Path, recursive: bool) -> bool {
    file.path
        .parent()
        .is_some_and(|parent| parent == folder || (recursive && parent.starts_with(folder)))
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum ResultPlanFilter {
    #[default]
    Any,
    ProposedTrash,
    KeepAll,
}

impl ResultPlanFilter {
    pub(crate) fn report_key(self) -> Option<&'static str> {
        match self {
            Self::Any => None,
            Self::ProposedTrash => Some("proposed_trash"),
            Self::KeepAll => Some("keep_all"),
        }
    }

    fn matches(self, group: &crate::dedup::DupGroup, keeper: Option<usize>) -> bool {
        if self == Self::Any {
            return true;
        }
        let planned = trashed_members(std::slice::from_ref(group), &[keeper])
            .next()
            .is_some();
        planned == (self == Self::ProposedTrash)
    }
}

#[derive(Clone, Default)]
pub struct ResultLimits {
    pub min_size: String,
    pub max_size: String,
    pub min_copies: String,
    pub max_copies: String,
    pub modified_since: String,
    pub modified_before: String,
    pub folder: Option<(std::path::PathBuf, bool)>,
    pub plan: ResultPlanFilter,
}

impl ResultLimits {
    fn active(&self) -> bool {
        self.plan != ResultPlanFilter::Any
            || self.folder.is_some()
            || [
                &self.min_size,
                &self.max_size,
                &self.min_copies,
                &self.max_copies,
                &self.modified_since,
                &self.modified_before,
            ]
            .into_iter()
            .any(|value| !value.trim().is_empty())
    }

    fn parse(&self) -> Result<ParsedResultLimits<'_>, &'static str> {
        let size = crate::dedup_scan::SizeRange::parse(&self.min_size, &self.max_size)?;
        let min_copies = crate::dedup_scan::MinCopies::parse(&self.min_copies)?.get();
        let max_copies = if self.max_copies.trim().is_empty() {
            None
        } else {
            Some(
                crate::dedup_scan::MinCopies::parse(&self.max_copies)
                    .map_err(|_| "Maximum copies must be a whole number from 2 to 4294967295")?
                    .get(),
            )
        };
        if max_copies.is_some_and(|max| min_copies > max) {
            return Err("Minimum copies must not exceed maximum copies");
        }
        let parse_date = |text: &str, error| {
            let text = text.trim();
            if text.is_empty() {
                Ok(None)
            } else {
                crate::query::parse_absolute_time(text)
                    .map(Some)
                    .map_err(|_| error)
            }
        };
        let modified_since = parse_date(
            &self.modified_since,
            "Modified since needs a UTC date or an RFC 3339 timestamp",
        )?;
        let modified_before = parse_date(
            &self.modified_before,
            "Modified before needs a UTC date or an RFC 3339 timestamp",
        )?;
        if modified_since
            .zip(modified_before)
            .is_some_and(|(since, before)| since >= before)
        {
            return Err("Modified since must precede modified before");
        }
        Ok(ParsedResultLimits {
            size,
            min_copies,
            max_copies,
            modified_since,
            modified_before,
            plan: self.plan,
            folder: self
                .folder
                .as_ref()
                .map(|(path, recursive)| (path.as_path(), *recursive)),
        })
    }
}

struct ParsedResultLimits<'a> {
    size: crate::dedup_scan::SizeRange,
    min_copies: usize,
    max_copies: Option<usize>,
    modified_since: Option<std::time::SystemTime>,
    modified_before: Option<std::time::SystemTime>,
    folder: Option<(&'a std::path::Path, bool)>,
    plan: ResultPlanFilter,
}

#[cfg(test)]
#[test]
fn result_filter_matches_any_path_and_preserves_scan_group_ids() {
    let group = |size, files: &[(&str, Option<&str>)]| crate::dedup::DupGroup {
        size,
        files: files
            .iter()
            .map(|(path, modified)| crate::dedup::FileKey {
                path: path.into(),
                identity: crate::panel::ListingIdentity::Unavailable,
                size,
                hash: size,
                modified: modified.map(|time| crate::query::parse_absolute_time(time).unwrap()),
            })
            .collect(),
    };
    let view = vec![
        group(
            1,
            &[("/Source/first", Some("2026-01-01")), ("/Other/copy", None)],
        ),
        group(2, &[("/Backup/second", None), ("/Other/copy", None)]),
        group(
            3,
            &[
                ("/Other/third", Some("2026-01-01")),
                ("/Source/copy", Some("2026-02-01")),
                ("/Source/unknown", None),
            ],
        ),
    ];
    let defaults = ResultLimits::default();
    let limits = defaults.parse().unwrap();
    assert_eq!(
        filter_group_order(&[2, 1, 0], &view, &[], "/source/", &limits),
        [2, 0]
    );
    assert_eq!(
        filter_group_order(&[2, 1, 0], &view, &[], "", &limits),
        [2, 1, 0]
    );
    assert!(filter_group_order(&[2, 1, 0], &view, &[], "/missing/", &limits).is_empty());
    let bounds = ResultLimits {
        min_size: "2".into(),
        max_size: "3".into(),
        min_copies: "3".into(),
        max_copies: "3".into(),
        ..Default::default()
    };
    assert_eq!(
        filter_group_order(&[2, 1, 0], &view, &[], "/source/", &bounds.parse().unwrap()),
        [2]
    );
    assert!(
        ResultLimits {
            max_copies: "1".into(),
            ..bounds
        }
        .parse()
        .is_err()
    );
    let dates = ResultLimits {
        modified_since: "2025-12-31T19:00:00-05:00".into(),
        modified_before: "2026-02-01".into(),
        ..Default::default()
    };
    assert_eq!(
        filter_group_order(&[2, 1, 0], &view, &[], "/source/", &dates.parse().unwrap()),
        [0]
    );
    assert!(
        ResultLimits {
            modified_since: "2026-02-01".into(),
            ..dates
        }
        .parse()
        .is_err()
    );
    for recursive in [false, true] {
        let folder = ResultLimits {
            folder: Some(("/Other".into(), recursive)),
            ..Default::default()
        };
        assert!(
            filter_group_order(&[2, 1, 0], &view, &[], "/source/", &folder.parse().unwrap())
                .is_empty()
        );
    }
    let mut root = ResultLimits {
        folder: Some(("/".into(), false)),
        ..Default::default()
    };
    assert!(filter_group_order(&[2, 1, 0], &view, &[], "", &root.parse().unwrap()).is_empty());
    root.folder.as_mut().unwrap().1 = true;
    assert_eq!(
        filter_group_order(&[2, 1, 0], &view, &[], "", &root.parse().unwrap()),
        [2, 1, 0]
    );
    let keep = [Some(0), Some(99), None];
    let mut plan = ResultLimits {
        plan: ResultPlanFilter::ProposedTrash,
        ..Default::default()
    };
    assert_eq!(
        filter_group_order(&[2, 1, 0], &view, &keep, "/source/", &plan.parse().unwrap()),
        [0]
    );
    plan.plan = ResultPlanFilter::KeepAll;
    assert_eq!(
        filter_group_order(&[2, 1, 0], &view, &keep, "", &plan.parse().unwrap()),
        [2, 1]
    );
}

fn filter_group_order(
    order: &[usize],
    groups: &[crate::dedup::DupGroup],
    keep: &[Option<usize>],
    query: &str,
    limits: &ParsedResultLimits<'_>,
) -> Vec<usize> {
    let query = query.to_lowercase();
    order
        .iter()
        .copied()
        .filter(|&index| {
            let group = &groups[index];
            limits
                .plan
                .matches(group, keep.get(index).copied().flatten())
                && group.size >= limits.size.min
                && limits.size.max.is_none_or(|max| group.size <= max)
                && group.files.len() >= limits.min_copies
                && limits.max_copies.is_none_or(|max| group.files.len() <= max)
                && ((query.is_empty()
                    && limits.modified_since.is_none()
                    && limits.modified_before.is_none()
                    && limits.folder.is_none())
                    || group.files.iter().any(|file| {
                        limits
                            .folder
                            .is_none_or(|(path, recursive)| file_in_folder(file, path, recursive))
                            && limits
                                .modified_since
                                .is_none_or(|since| file.modified.is_some_and(|time| time >= since))
                            && limits.modified_before.is_none_or(|before| {
                                file.modified.is_some_and(|time| time < before)
                            })
                            && (query.is_empty()
                                || file.path.to_string_lossy().to_lowercase().contains(&query))
                    }))
        })
        .collect()
}

#[derive(Clone, Copy)]
enum TrashScope {
    All,
    Shown,
}

impl TrashScope {
    fn items(self, state: &DupState, shown: &[usize]) -> Vec<crate::ports::TrashBatchItem> {
        match self {
            Self::All => duplicate_trash_items(&state.groups, &state.keep, 0..state.groups.len()),
            Self::Shown => duplicate_trash_items(&state.groups, &state.keep, shown.iter().copied()),
        }
    }
}

fn duplicate_trash_items(
    groups: &[crate::dedup::DupGroup],
    keep: &[Option<usize>],
    indices: impl IntoIterator<Item = usize>,
) -> Vec<crate::ports::TrashBatchItem> {
    indices
        .into_iter()
        .flat_map(|index| trashed_members(&groups[index..=index], &keep[index..=index]))
        .map(|(_, file)| {
            crate::workspace::trash_batch_item_from_listing(file.path.clone(), &file.identity)
        })
        .collect()
}

fn filtered_trash_totals(
    groups: &[crate::dedup::DupGroup],
    keep: &[Option<usize>],
    shown: &[usize],
) -> [(usize, u64); 2] {
    let mut is_shown = vec![false; groups.len()];
    for &group in shown {
        is_shown[group] = true;
    }
    let mut totals = [(0usize, 0u64); 2];
    for ((group, choice), visible) in groups.iter().zip(keep).zip(is_shown) {
        let count = delete_count(std::slice::from_ref(group), std::slice::from_ref(choice));
        let (files, bytes) = &mut totals[usize::from(!visible)];
        *files += count;
        *bytes = bytes.saturating_add(group.size.saturating_mul(count as u64));
    }
    totals
}

fn keep_policy_controls(
    ui: &mut egui::Ui,
    policy: KeepPolicy,
    sort: crate::dedup::GroupSort,
    muted: egui::Color32,
) -> Option<KeepAction> {
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.label(egui::RichText::new("Keep").size(11.0).color(muted));
        for value in KeepPolicy::ALL {
            let label=value.label();
            let response = ui.selectable_label(policy == value, egui::RichText::new(label).size(12.0))
                .on_hover_text("Apply to every group, replacing manual choices. Names use literal native ordering and encoded byte length; path depth counts named parent components in the full path. Unknown values sort last; ties keep the first listed copy.");
            #[cfg(any(test, feature = "visual-qa"))]
            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("duplicate-policy", label)), response.rect));
            if response.clicked() && policy != value { action = Some(KeepAction::Apply(value)); }
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        for (label, value, help) in [
            ("Apply policy", KeepAction::Apply(policy), "Apply the selected rule again to all groups, replacing manual choices."),
            ("Keep all groups", KeepAction::KeepAll, "Skip every group; clear the proposed Trash list while retaining the chosen policy."),
            ("Copy CSV plan", KeepAction::CopyCsv, "Copy every result with its proposed keep/trash/skip action, full path and size. Does not change the plan or files."),
            ("Copy JSON report", KeepAction::CopyJson, "Copy current results and actions with applied scan settings and partial-scan status; no new file reads or removal."),
            ("Copy keeper paths", KeepAction::CopyPaths(crate::dedup::PathList::Keepers), "Copy chosen keeper paths, one absolute UTF-8 path per line. Skipped groups are omitted. Plain text, not shell commands; rejects line breaks and output above 1 MiB."),
            ("Copy proposed Trash paths", KeepAction::CopyPaths(crate::dedup::PathList::ProposedTrash), "Copy current proposed Trash candidates, one absolute UTF-8 path per line. Does not delete or reread files; skipped groups are omitted. Plain text, not shell commands."),
        ] {
            let response = ui.small_button(label).on_hover_text(help);
            #[cfg(any(test, feature = "visual-qa"))]
            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("duplicate-policy", label)), response.rect));
            if response.clicked() { action = Some(value); }
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.small("Sort groups");
        for value in crate::dedup::GroupSort::ALL {
            let response = ui.selectable_label(sort == value, value.label())
                .on_hover_text(if value == crate::dedup::GroupSort::Scan { "Original scan order; keeper choices stay unchanged." } else { "Largest first; ties use scan order. Potential savings assumes one retained copy in every group, including skipped groups. Keeper choices stay unchanged." });
            #[cfg(any(test, feature = "visual-qa"))]
            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("duplicate-sort", value.label())), response.rect));
            if response.clicked() && sort != value { action = Some(KeepAction::Sort(value)); }
        }
    });
    action
}

/// Capture depth only on Apply; toggling the scope retains its bounded policy.
fn scope_controls(ui: &mut egui::Ui, state: &mut DupState) -> bool {
    let mut rescan = false;
    ui.horizontal_wrapped(|ui| {
        let scope=ui.checkbox(&mut state.recursive,"Include subfolders")
            .on_hover_text("Restart with fresh enumeration. Hidden folders are included; symlinks and repeated hard links are excluded. Manual choices are rebuilt.");
        #[cfg(any(test,feature="visual-qa"))]
        ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new("duplicate-recursive"),scope.rect));
        rescan|=scope.changed();
        ui.label("Subfolder levels");
        let response=ui.add_enabled(state.recursive,egui::TextEdit::singleline(&mut state.depth_draft).id(egui::Id::new("duplicate-depth-input")).desired_width(65.0).char_limit(32).hint_text("Unlimited"))
            .on_hover_text("0 = root files only; 1 = root plus immediate subfolders; empty = unlimited");
        response.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::TextEdit,response.enabled(),"Subfolder levels"));
        #[cfg(any(test,feature="visual-qa"))]
        ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("duplicate-depth","input")),response.rect));
        let parsed=crate::dedup_scan::parse_depth(&state.depth_draft);
        let apply=ui.add_enabled(state.recursive && parsed.as_ref().is_ok_and(|depth|*depth!=state.max_depth),egui::Button::new("Apply depth"));
        #[cfg(any(test,feature="visual-qa"))]
        ui.ctx().data_mut(|d|{d.insert_temp(egui::Id::new(("duplicate-depth","apply")),apply.rect);d.insert_temp(egui::Id::new("duplicate-depth-apply-enabled"),apply.enabled());});
        if apply.clicked() && let Ok(depth)=parsed {state.max_depth=depth;rescan=true;}
        let reset=ui.add_enabled(state.max_depth.is_some() || !state.depth_draft.is_empty(),egui::Button::new("Reset depth"));
        #[cfg(any(test,feature="visual-qa"))]
        ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("duplicate-depth","reset")),reset.rect));
        if reset.clicked() {rescan|=state.recursive && state.max_depth.is_some();state.max_depth=None;state.depth_draft.clear();}
    });
    if state.recursive {
        ui.small(state.max_depth.map_or_else(
            || "Applied subfolder levels: unlimited".to_string(),
            |depth| format!("Applied subfolder levels: {depth} (0 = root only)"),
        ));
        if let Err(error) = crate::dedup_scan::parse_depth(&state.depth_draft) {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    }
    rescan
}

/// Draft edits do not change the proposal until an explicit Apply or Reset.
fn size_controls(ui: &mut egui::Ui, state: &mut DupState) -> bool {
    let mut rescan = false;
    ui.horizontal_wrapped(|ui| {
        for (label, key, value) in [("Min bytes", "min", &mut state.min_size), ("Max bytes", "max", &mut state.max_size)] {
            ui.label(label);
            let response = ui.add(egui::TextEdit::singleline(value).id(egui::Id::new(("duplicate-size-input", key))).char_limit(64).desired_width(120.0).hint_text("No limit"));
            response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, response.enabled(), label));
            #[cfg(any(test, feature = "visual-qa"))]
            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("duplicate-size", key)), response.rect));
            #[cfg(not(any(test, feature = "visual-qa")))]
            let _ = response;
        }
        let parsed = crate::dedup_scan::SizeRange::parse(&state.min_size, &state.max_size);
        let changed = parsed.as_ref().is_ok_and(|sizes| *sizes != state.sizes);
        let apply = ui.add_enabled(changed, egui::Button::new("Apply size limits"))
            .on_hover_text("Restart this scope with inclusive byte limits, retaining the rule and sorting and rebuilding manual choices. Draft edits alone do not change current results.");
        #[cfg(any(test, feature = "visual-qa"))]
        ui.ctx().data_mut(|data| { data.insert_temp(egui::Id::new(("duplicate-size", "apply")), apply.rect); data.insert_temp(egui::Id::new("duplicate-size-apply-enabled"), apply.enabled()); });
        if apply.clicked() && let Ok(sizes) = parsed { state.sizes = sizes; rescan = true; }
        let reset = ui.add_enabled(state.sizes != crate::dedup_scan::SizeRange::default() || !state.min_size.is_empty() || !state.max_size.is_empty(), egui::Button::new("Reset size limits"));
        #[cfg(any(test, feature = "visual-qa"))]
        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("duplicate-size", "reset")), reset.rect));
        if reset.clicked() {
            rescan |= state.sizes != crate::dedup_scan::SizeRange::default();
            state.sizes = crate::dedup_scan::SizeRange::default();
            state.min_size.clear(); state.max_size.clear();
        }
    });
    ui.small(state.sizes.label());
    if let Err(error) = crate::dedup_scan::SizeRange::parse(&state.min_size, &state.max_size) {
        ui.colored_label(ui.visuals().error_fg_color, error);
    }
    rescan
}

/// Drafts never retarget existing results or removal choices until Apply.
fn name_controls(ui: &mut egui::Ui, state: &mut DupState) -> bool {
    let mut rescan = false;
    let header=ui.collapsing("Name filters",|ui| {
        ui.small("One basename glob per line · includes are ORed · exclusions win");
        ui.horizontal_wrapped(|ui| {
            for (label,key,value) in [("Include names","include",&mut state.name_draft.include),("Exclude names","exclude",&mut state.name_draft.exclude)] {
                ui.label(label);
                let response=ui.add(egui::TextEdit::multiline(value).id(egui::Id::new(("duplicate-name-input",key))).char_limit(4096).desired_rows(2).desired_width(160.0).hint_text("One glob per line"));
                response.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::TextEdit,response.enabled(),label));
                #[cfg(any(test,feature="visual-qa"))]
                ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("duplicate-name",key)),response.rect));
            }
            let response=ui.checkbox(&mut state.name_draft.case,"Match name case");
            #[cfg(any(test,feature="visual-qa"))]
            ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("duplicate-name","case")),response.rect));
            #[cfg(not(any(test,feature="visual-qa")))]
            let _=response;
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Group by");
            for component in crate::duplicate_name_group::Component::ALL {
                let response=ui.selectable_value(&mut state.name_draft.grouping,component,component.label());
                #[cfg(any(test,feature="visual-qa"))]
                ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("duplicate-grouping",component as u8)),response.rect));
                #[cfg(not(any(test,feature="visual-qa")))]
                let _=response;
            }
            let response=ui.add_enabled(state.name_draft.grouping!=crate::duplicate_name_group::Component::Any,egui::Checkbox::new(&mut state.name_draft.grouping_ignore_ascii_case,"Ignore ASCII grouping case")).on_hover_text("Compare the selected name component using ASCII case folding only. Apply name filters restarts this scope; content verification is still required. Parent means the immediate folder name. Relative path includes every component below the most specific captured root; root matching remains literal.");
            #[cfg(any(test,feature="visual-qa"))]
            ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new("duplicate-grouping-case"),response.rect));
            #[cfg(not(any(test,feature="visual-qa")))]
            let _=response;
        });
        ui.horizontal_wrapped(|ui| {
            let mut enabled=state.name_draft.extension!=crate::duplicate_extension::Mode::Any;
            let response=ui.checkbox(&mut enabled,"Match extensions").on_hover_text("Partition content-verified groups by final extension. Enabling starts with case-sensitive matching. Apply name filters restarts the scan and rebuilds manual choices.");
            if response.changed(){state.name_draft.extension=if enabled{crate::duplicate_extension::Mode::CaseSensitive}else{crate::duplicate_extension::Mode::Any};}
            #[cfg(any(test,feature="visual-qa"))]
            ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("duplicate-name","extension")),response.rect));
            let mut ignore=state.name_draft.extension==crate::duplicate_extension::Mode::IgnoreAsciiCase;
            let response=ui.add_enabled(enabled,egui::Checkbox::new(&mut ignore,"Ignore ASCII extension case")).on_hover_text("For extensions only: .PNG and .png can match. Other Unicode characters and native bytes remain distinct.");
            if response.changed(){state.name_draft.extension=if ignore{crate::duplicate_extension::Mode::IgnoreAsciiCase}else{crate::duplicate_extension::Mode::CaseSensitive};}
            #[cfg(any(test,feature="visual-qa"))]
            ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("duplicate-name","extension-case")),response.rect));
        });
        let parsed=state.name_validation.get(&state.name_draft);
        ui.horizontal_wrapped(|ui| {
            let apply=ui.add_enabled(parsed.is_ok() && state.name_draft!=state.names.rules,egui::Button::new("Apply name filters"))
                .on_hover_text("Restart this scope. Name includes are ORed; exclusions win. Name-component and extension grouping follow content verification. Manual choices are rebuilt.");
            #[cfg(any(test,feature="visual-qa"))]
            ui.ctx().data_mut(|d| {d.insert_temp(egui::Id::new(("duplicate-name","apply")),apply.rect);d.insert_temp(egui::Id::new("duplicate-name-apply-enabled"),apply.enabled());});
            if apply.clicked() && let Ok(names)=&parsed {state.names=names.clone();rescan=true;}
            let reset=ui.add_enabled(state.name_draft!=Default::default() || state.names.rules!=Default::default(),egui::Button::new("Reset name filters"));
            #[cfg(any(test,feature="visual-qa"))]
            ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("duplicate-name","reset")),reset.rect));
            if reset.clicked() {rescan|=state.names.rules!=Default::default();state.name_draft=Default::default();state.names=Default::default();}
        });
        if let Err(error)=parsed {ui.colored_label(ui.visuals().error_fg_color,error);}
    });
    #[cfg(any(test, feature = "visual-qa"))]
    ui.ctx().data_mut(|d| {
        d.insert_temp(
            egui::Id::new("duplicate-name-toggle"),
            header.header_response.rect,
        )
    });
    #[cfg(not(any(test, feature = "visual-qa")))]
    let _ = header;
    let names_label = if state.names.rules == Default::default() {
        "Applied names: all basenames".to_string()
    } else {
        format!(
            "Applied names: include {} · exclude {} · case {}",
            if state.names.rules.include.trim().is_empty() {
                "all"
            } else {
                state.names.rules.include.trim()
            },
            if state.names.rules.exclude.trim().is_empty() {
                "none"
            } else {
                state.names.rules.exclude.trim()
            },
            if state.names.rules.case {
                "sensitive"
            } else {
                "insensitive"
            }
        )
    };
    let extension_label = match state.names.rules.extension {
        crate::duplicate_extension::Mode::Any => "any",
        crate::duplicate_extension::Mode::CaseSensitive => "exact",
        crate::duplicate_extension::Mode::IgnoreAsciiCase => "ASCII-insensitive",
    };
    ui.small(format!(
        "{names_label} · extension grouping: {extension_label} · {} ({})",
        state.names.rules.grouping.label(),
        if state.names.rules.grouping_ignore_ascii_case {
            "ASCII-insensitive"
        } else {
            "exact"
        }
    ));
    rescan
}

fn copies_controls(ui: &mut egui::Ui, state: &mut DupState) -> bool {
    let mut rescan = false;
    let header=egui::CollapsingHeader::new(format!("Groups with at least {} copies",state.min_copies.get())).id_salt("duplicate-copy-threshold").show(ui,|ui| {
        ui.small("Only show groups with this many distinct identical files; the keeper rule stays the same");
        ui.horizontal_wrapped(|ui| {
            ui.label("Minimum copies");
            let response=ui.add(egui::TextEdit::singleline(&mut state.copies_draft).id(egui::Id::new("duplicate-copies-input")).char_limit(32).desired_width(80.0).hint_text("2"));
            response.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::TextEdit,response.enabled(),"Minimum copies"));
            #[cfg(any(test,feature="visual-qa"))]
            ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("duplicate-copies","input")),response.rect));
            let parsed=crate::dedup_scan::MinCopies::parse(&state.copies_draft);
            let apply=ui.add_enabled(parsed.as_ref().is_ok_and(|n|*n!=state.min_copies),egui::Button::new("Apply minimum"));
            #[cfg(any(test,feature="visual-qa"))]
            ui.ctx().data_mut(|d| {d.insert_temp(egui::Id::new(("duplicate-copies","apply")),apply.rect);d.insert_temp(egui::Id::new("duplicate-copies-apply-enabled"),apply.enabled());});
            if apply.clicked() && let Ok(n)=parsed {state.min_copies=n;rescan=true;}
            let reset=ui.add_enabled(state.min_copies!=Default::default() || !state.copies_draft.is_empty(),egui::Button::new("Reset minimum"));
            #[cfg(any(test,feature="visual-qa"))]
            ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("duplicate-copies","reset")),reset.rect));
            if reset.clicked() {rescan|=state.min_copies!=Default::default();state.min_copies=Default::default();state.copies_draft.clear();}
        });
        if let Err(error)=crate::dedup_scan::MinCopies::parse(&state.copies_draft) {ui.colored_label(ui.visuals().error_fg_color,error);}
    });
    #[cfg(any(test, feature = "visual-qa"))]
    ui.ctx().data_mut(|d| {
        d.insert_temp(
            egui::Id::new("duplicate-copies-toggle"),
            header.header_response.rect,
        )
    });
    #[cfg(not(any(test, feature = "visual-qa")))]
    let _ = header;
    rescan
}

/// A new scan keeps preferences, but never reuses group-indexed manual choices.
fn duplicate_scan_state(
    scan: crate::dedup_scan::DupScan,
    previous: Option<&DupState>,
    root: PathBuf,
    other_root: PathBuf,
    fresh_enumeration: bool,
) -> DupState {
    DupState {
        other_root: previous.map_or(other_root, |s| s.other_root.clone()),
        include_other: previous.is_some_and(|s| s.include_other),
        cross_only: previous.is_some_and(|s| s.cross_only),
        fresh_enumeration,
        min_copies: previous.map_or_else(Default::default, |s| s.min_copies),
        copies_draft: previous.map_or_else(String::new, |s| s.copies_draft.clone()),
        name_validation: Default::default(),
        name_draft: previous.map_or_else(Default::default, |s| s.name_draft.clone()),
        names: previous.map_or_else(Default::default, |s| s.names.clone()),
        groups: Vec::new(),
        keep: Vec::new(),
        history: Default::default(),
        policy: previous.map_or(KeepPolicy::ShortestPath, |state| state.policy),
        sort: previous.map_or(crate::dedup::GroupSort::default(), |state| state.sort),
        group_order: Vec::new(),
        result_filter: previous.map_or_else(String::new, |s| s.result_filter.clone()),
        result_limits: previous.map_or_else(ResultLimits::default, |s| s.result_limits.clone()),
        excluded_folders: previous.map_or_else(Vec::new, |s| s.excluded_folders.clone()),
        root,
        recursive: previous.is_some_and(|state| state.recursive),
        max_depth: previous.and_then(|s| s.max_depth),
        depth_draft: previous.map_or_else(String::new, |s| s.depth_draft.clone()),
        sizes: previous.map_or(crate::dedup_scan::SizeRange::default(), |state| state.sizes),
        min_size: previous.map_or_else(String::new, |state| state.min_size.clone()),
        max_size: previous.map_or_else(String::new, |state| state.max_size.clone()),
        scan_issues: 0,
        scan: Some(scan),
    }
}

fn publish_duplicate_scan(state: &mut DupState, groups: Vec<crate::dedup::DupGroup>) {
    state.history.clear();
    state.keep = keep_plan(&groups, state.policy);
    state.group_order = crate::dedup::group_order(&groups, state.sort);
    state.groups = groups;
    state.scan_issues = state.scan.as_ref().map_or(0, |scan| scan.issues());
    state.scan = None;
}

#[derive(Clone, Copy)]
enum DuplicateReportFormat {
    Csv,
    Json,
}

impl DuplicateReportFormat {
    fn name(self, shown: bool) -> &'static str {
        match (self, shown) {
            (Self::Csv, false) => "duplicates.csv",
            (Self::Csv, true) => "duplicates-shown.csv",
            (Self::Json, false) => "duplicates.json",
            (Self::Json, true) => "duplicates-shown.json",
        }
    }

    fn render(self, state: &DupState, shown: Option<&[usize]>) -> Result<String, String> {
        match (self, shown) {
            (Self::Csv, Some(order)) => {
                crate::dedup::plan_csv_for_groups(&state.groups, &state.keep, order)
            }
            (Self::Csv, None) if state.sort == crate::dedup::GroupSort::Scan => {
                crate::dedup::plan_csv(&state.groups, &state.keep)
            }
            (Self::Csv, None) => {
                crate::dedup::plan_csv_in_order(&state.groups, &state.keep, &state.group_order)
            }
            (Self::Json, Some(order)) => {
                crate::duplicate_report::json_for_shown_groups(state, order)
            }
            (Self::Json, None) => crate::duplicate_report::json(state),
        }
    }
}

impl App {
    pub(super) fn poll_duplicate_export(&mut self, ctx: &egui::Context) {
        let Some(receiver) = &self.duplicate_export_receiver else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err("Duplicate report writer stopped before completion".into())
            }
        };
        self.duplicate_export_receiver = None;
        match result {
            Ok(path) => {
                self.last_duplicate_export = Some(path.clone());
                self.ws.left.refresh();
                self.ws.right.refresh();
                self.toast(
                    ctx,
                    crate::toasts::ToastKind::Info,
                    format!("Saved duplicate report to {}", path.display()),
                    false,
                );
            }
            Err(error) => self.toast(ctx, crate::toasts::ToastKind::Error, error, false),
        }
    }

    fn save_duplicate_export(
        &mut self,
        ctx: &egui::Context,
        path: std::path::PathBuf,
        report: Result<String, String>,
    ) {
        if let Some(error) = self.ws.mutation_block_reason("saving a duplicate report") {
            self.toast(ctx, crate::toasts::ToastKind::Error, error, false);
            return;
        }
        let report = match report {
            Ok(report) => report,
            Err(error) => {
                self.toast(ctx, crate::toasts::ToastKind::Error, error, false);
                return;
            }
        };
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let wake = ctx.clone();
        match std::thread::Builder::new()
            .name("duplicate-report-export".into())
            .spawn(move || {
                let result = super::report_export::save_new(&path, report.as_bytes(), true)
                    .map_err(|error| format!("Could not save {}: {error}", path.display()));
                let _ = sender.send(result);
                wake.request_repaint();
            }) {
            Ok(_) => self.duplicate_export_receiver = Some(receiver),
            Err(error) => self.toast(
                ctx,
                crate::toasts::ToastKind::Error,
                error.to_string(),
                false,
            ),
        }
    }

    /// Opens the tool and starts hashing the active folder's candidates in
    /// the background; the groups appear when the scan finishes.
    pub(crate) fn open_duplicates(&mut self, ctx: &egui::Context) {
        self.start_duplicate_scan(ctx, false);
    }

    fn start_duplicate_scan(&mut self, ctx: &egui::Context, retain_preferences: bool) {
        let previous = retain_preferences
            .then_some(self.ui.tools.duplicates.as_ref())
            .flatten();
        let root = previous.map_or_else(
            || self.ws.active_panel_ref().current_path.clone(),
            |state| state.root.clone(),
        );
        let other_root = previous.map_or_else(
            || self.ws.inactive_panel().current_path.clone(),
            |s| s.other_root.clone(),
        );
        let include_other = previous.is_some_and(|s| s.include_other);
        let recursive = previous.is_some_and(|s| s.recursive);
        let excluded = previous.map_or_else(Vec::new, |s| s.excluded_folders.clone());
        let fresh_enumeration = include_other
            || recursive
            || !excluded.is_empty()
            || self.ws.active_panel_ref().current_path != root;
        let sizes = previous.map_or(crate::dedup_scan::SizeRange::default(), |state| state.sizes);
        let names = previous.map_or_else(Default::default, |s| s.names.clone());
        let min_copies = previous.map_or_else(Default::default, |s| s.min_copies);
        let repaint = ctx.clone();
        let scan = if fresh_enumeration {
            let mut roots = vec![root.clone()];
            if include_other {
                roots.push(other_root.clone());
            }
            crate::dedup_scan::spawn_roots_with_exclusions(
                crate::dedup_scan::RootScan::fresh(
                    roots,
                    excluded,
                    include_other && previous.is_some_and(|s| s.cross_only),
                ),
                sizes,
                names,
                if recursive {
                    previous.and_then(|s| s.max_depth)
                } else {
                    Some(0)
                },
                min_copies,
                move || repaint.request_repaint(),
            )
        } else {
            crate::dedup_scan::spawn_filtered_at(
                root.clone(),
                self.ws.active_panel_ref().entries().to_vec(),
                sizes,
                names,
                min_copies,
                move || repaint.request_repaint(),
            )
        };
        let state = duplicate_scan_state(scan, previous, root, other_root, fresh_enumeration);
        self.ui.tools.replace_on(self.ws.active.other());
        self.ui.tools.duplicates = Some(state);
    }

    /// Takes the finished scan's groups into the tool. Returns the progress
    /// line while the scan still runs.
    fn poll_duplicate_scan(&mut self, ctx: &egui::Context) -> Option<String> {
        let state = self.ui.tools.duplicates.as_mut()?;
        let scan = state.scan.as_ref()?;
        let Some(groups) = scan.poll() else {
            let progress = if scan.enumerating() {
                if state.include_other {
                    "Finding files in both captured folders…".to_owned()
                } else if state.recursive {
                    "Finding files in subfolders…".to_owned()
                } else {
                    "Finding files in the captured folder…".to_owned()
                }
            } else {
                scan_progress_text(scan.hashed(), scan.total())
            };
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
            return Some(progress);
        };
        publish_duplicate_scan(state, groups);
        None
    }

    pub(crate) fn show_duplicates_tool(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let ctx = &ctx;
        let escape_requested =
            self.take_escape_request(crate::accessibility::EscapeRoute::PaneTool);
        if self.ui.tools.duplicates.is_none() {
            return;
        }
        let t = self.colors;
        if let Some(progress) = self.poll_duplicate_scan(ctx) {
            let mut cancel = escape_requested;
            ui.vertical(|ui| {
                ui.label(
                    egui::RichText::new("Duplicate files")
                        .size(13.0)
                        .strong()
                        .color(t.text_primary),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(egui::RichText::new(progress).size(12.0).color(t.text_muted));
                });
                ui.add_space(12.0);
                if ui
                    .add(super::dialog_button(
                        t,
                        super::ButtonRole::Secondary,
                        egui::RichText::new("Cancel").size(13.0),
                    ))
                    .clicked()
                {
                    cancel = true;
                }
            });
            if cancel {
                // Dropping the scan stops its worker.
                self.ui.tools.duplicates = None;
            }
            return;
        }

        let previous = self
            .ui
            .tools
            .duplicates
            .as_ref()
            .filter(|s| s.keep.len() <= crate::duplicate_history::MAX_CHOICES)
            .map(|s| crate::duplicate_history::Snapshot {
                keep: s.keep.clone(),
                policy: s.policy,
            });
        // Snapshot display data so the window body only mutates `keep`.
        let now = std::time::SystemTime::now();
        let (view, delete_total, reclaimed, folder) = {
            let Some(s) = self.ui.tools.duplicates.as_ref() else {
                return;
            };
            let view: Vec<(u64, Vec<(String, String)>)> = s
                .groups
                .iter()
                .map(|g| {
                    let labels = g
                        .files
                        .iter()
                        .map(|f| {
                            (
                                scoped_copy_label(
                                    f,
                                    now,
                                    &s.root,
                                    s.include_other.then_some(s.other_root.as_path()),
                                    s.recursive,
                                ),
                                f.path.display().to_string(),
                            )
                        })
                        .collect();
                    (g.size, labels)
                })
                .collect();
            (
                view,
                delete_count(&s.groups, &s.keep),
                bytes_reclaimed(&s.groups, &s.keep),
                Some(s.root.display().to_string()),
            )
        };

        let mut keep_action = None;
        let mut reveal_paths = None;
        let mut open_copy = None;
        let mut folder_plan = None;
        let mut copy_plan = None;
        let mut save_report = None;
        let mut shown_groups = Vec::new();
        let mut rescan = false;
        let mut commit = None;
        let mut cancel = false;

        {
            let Some(s) = self.ui.tools.duplicates.as_mut() else {
                return;
            };
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Duplicate files")
                            .size(13.0)
                            .strong()
                            .color(t.text_primary),
                    );
                    if let Some(folder) = &folder {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(format!("in {folder}"))
                                    .size(11.0)
                                    .color(t.text_muted),
                            )
                            .truncate(),
                        )
                        .on_hover_text(folder);
                    }
                });
                ui.add_space(8.0);

                ui.horizontal_wrapped(|ui| {
                    let other=ui.add_enabled(s.root!=s.other_root,egui::Checkbox::new(&mut s.include_other,"Include other panel folder"))
                        .on_hover_text(format!("Folder 1: {}\nFolder 2 (captured on open): {}\nRestart using these captured folders; overlapping paths and hard links count once.",s.root.display(),s.other_root.display()));
                    #[cfg(any(test,feature="visual-qa"))]
                    ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new("duplicate-other-root"),other.rect));
                    rescan|=other.changed();
                    if s.include_other {
                        let cross=ui.checkbox(&mut s.cross_only,"Only groups spanning folders")
                            .on_hover_text("Require retained distinct file copies in different captured folders. Overlapping paths belong to the most specific root; hard-link aliases remain counted once.");
                        #[cfg(any(test,feature="visual-qa"))]
                        ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new("duplicate-cross-only"),cross.rect));
                        rescan|=cross.changed();
                    }
                });
                if s.include_other {ui.add(egui::Label::new(format!("Folder 2: {}",s.other_root.display())).truncate()).on_hover_text(s.other_root.display().to_string());}
                rescan |= scope_controls(ui,s);
                rescan |= size_controls(ui, s);
                rescan |= name_controls(ui, s);
                rescan |= copies_controls(ui,s);
                if !s.excluded_folders.is_empty() {
                    ui.collapsing(format!("Excluded folders ({})", s.excluded_folders.len()), |ui| {
                        let mut restore = None;
                        for (index, folder) in s.excluded_folders.iter().enumerate() {
                            ui.push_id(index, |ui| {
                                ui.horizontal(|ui| {
                                    if ui.small_button("Include again").clicked() {
                                        restore = Some(index);
                                    }
                                    let path = folder.display().to_string();
                                    ui.add(egui::Label::new(&path).truncate()).on_hover_text(&path);
                                });
                            });
                        }
                        if let Some(index) = restore {
                            s.excluded_folders.remove(index);
                            rescan = true;
                        }
                    });
                }
                if s.scan_issues > 0 {
                    ui.colored_label(ui.visuals().warn_fg_color, format!("Partial scan: {} paths could not be read or changed while scanning.", s.scan_issues));
                }

                if self.duplicate_export_receiver.is_some() {
                    ui.small("Saving duplicate report…");
                }
                if let Some(path) = self.last_duplicate_export.as_ref()
                    .filter(|path| path.parent() == Some(s.root.as_path()))
                {
                    ui.menu_button("Last saved report…", |ui| {
                        ui.label(path.display().to_string());
                        if ui.button("Open saved report").clicked() {
                            open_copy = Some(crate::ports::OpenRequest::OpenPath(path.clone()));
                            ui.close();
                        }
                        let text = path.to_str();
                        if ui
                            .add_enabled(text.is_some(), egui::Button::new("Copy saved report path"))
                            .on_disabled_hover_text("No lossless UTF-8 text is available.")
                            .clicked()
                            && let Some(text) = text
                        {
                            copy_plan = Some(("saved duplicate report path", Ok(text.to_owned())));
                            ui.close();
                        }
                        if ui.button("Reveal saved report in background tab").clicked() {
                            reveal_paths = Some(vec![path.clone()]);
                            ui.close();
                        }
                    });
                }

                if view.is_empty() {
                    ui.label(
                        egui::RichText::new(if s.include_other && s.cross_only {format!("No groups with at least {} copies span both captured folders.",s.min_copies.get())}else if s.min_copies.get()>2 {format!("No groups with at least {} identical copies in this scan.",s.min_copies.get())}else if s.include_other {"No duplicate files in these folders.".to_string()}else{"No duplicate files in this folder.".to_string()})
                            .size(12.0)
                            .color(t.text_muted),
                    );
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add(super::dialog_button(
                                t,
                                super::ButtonRole::Secondary,
                                egui::RichText::new("Close").size(13.0),
                            ))
                            .clicked()
                            || escape_requested
                        {
                            cancel = true;
                        }
                        ui.add_space(8.0);
                        if ui
                            .add(super::dialog_button(
                                t,
                                super::ButtonRole::Secondary,
                                egui::RichText::new("Rescan").size(13.0),
                            ))
                            .on_hover_text("Repeat this scope; keep the rule and sorting, reset manual choices")
                            .clicked()
                        {
                            rescan = true;
                        }
                    });
                    return;
                }

                keep_action = keep_policy_controls(ui, s.policy, s.sort, t.text_muted);
                ui.horizontal_wrapped(|ui| {
                    for (label,enabled,action) in [("Undo plan edit",s.history.can_undo(),KeepAction::Undo),("Redo plan edit",s.history.can_redo(),KeepAction::Redo)] {
                        let response=ui.add_enabled(enabled,egui::Button::new(label)).on_hover_text("Restore keeper choices and selected rule in this scan only. No filesystem undo. Up to 32 edits and 65,536 stored choices; a rescan clears history.");
                        #[cfg(any(test,feature="visual-qa"))]
                        ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new(("duplicate-history",label)),response.rect));
                        if response.clicked(){keep_action=Some(action);}
                    }
                });

                if s.include_other {
                    ui.horizontal_wrapped(|ui| {
                        for (label,root) in [("Prefer primary folder",0),("Prefer other folder",1)] {
                            let response=ui.small_button(label).on_hover_text("Choose the first scanned copy owned by this captured folder as the one keeper. Other copies, including additional copies in that folder, enter the proposed Trash plan. Groups with no matching copy keep their current choice. Overlapping folders use the most specific owner. Does not move or delete files.");
                            #[cfg(any(test,feature="visual-qa"))]
                            ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new(("duplicate-prefer-root",root)),response.rect));
                            if response.clicked(){keep_action=Some(KeepAction::PreferRoot(root));}
                        }
                    });
                    ui.small("Folder preference picks one keeper per matching group; review all other proposed Trash copies.");
                }


                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);

                ui.collapsing("Result filters", |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Trash plan");
                        for (label, mode) in [
                            ("Any status", ResultPlanFilter::Any),
                            ("Proposed Trash", ResultPlanFilter::ProposedTrash),
                            ("Keep all copies", ResultPlanFilter::KeepAll),
                        ] {
                            ui.selectable_value(&mut s.result_limits.plan, mode, label);
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        for (label, value) in [
                            ("Min bytes per copy", &mut s.result_limits.min_size),
                            ("Max bytes per copy", &mut s.result_limits.max_size),
                            ("Min group copies", &mut s.result_limits.min_copies),
                            ("Max group copies", &mut s.result_limits.max_copies),
                        ] {
                            ui.label(label);
                            let input = ui.add(egui::TextEdit::singleline(value)
                                .hint_text("Any")
                                .desired_width(72.0)
                                .char_limit(32));
                            input.widget_info(|| egui::WidgetInfo::labeled(
                                egui::WidgetType::TextEdit, true, label,
                            ));
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        for (label, value) in [
                            ("Modified since", &mut s.result_limits.modified_since),
                            ("Modified before", &mut s.result_limits.modified_before),
                        ] {
                            ui.label(label);
                            let input = ui.add(egui::TextEdit::singleline(value)
                                .hint_text("YYYY-MM-DD")
                                .desired_width(110.0)
                                .char_limit(64))
                                .on_hover_text("UTC dates or RFC 3339 timestamps. Since includes the boundary; before excludes it. A copy must match both the path and date filters.");
                            input.widget_info(|| egui::WidgetInfo::labeled(
                                egui::WidgetType::TextEdit, true, label,
                            ));
                        }
                    });
                });
                if let Some((folder, recursive)) = &s.result_limits.folder {
                    let clear = ui.horizontal(|ui| {
                        let path = folder.display().to_string();
                        let scope = if *recursive { "Folder and subfolders" } else { "Folder only" };
                        let clear = ui.small_button("Clear folder").clicked();
                        ui.label(scope);
                        ui.add(egui::Label::new(&path).truncate()).on_hover_text(&path);
                        clear
                    }).inner;
                    if clear {
                        s.result_limits.folder = None;
                    }
                }
                let mut filtering = false;
                let mut filter_error = None;
                ui.horizontal_wrapped(|ui| {
                    let filter = ui.add(
                        egui::TextEdit::singleline(&mut s.result_filter)
                            .id(egui::Id::new("duplicate-result-filter"))
                            .hint_text("Filter groups by path")
                            .desired_width(160.0)
                            .char_limit(4096),
                    );
                    filter.widget_info(|| egui::WidgetInfo::labeled(
                        egui::WidgetType::TextEdit, true, "Filter groups by path",
                    ));
                    filtering = !s.result_filter.is_empty() || s.result_limits.active();
                    if filtering && ui.small_button("Clear filter").clicked() {
                        s.result_filter.clear();
                        s.result_limits = ResultLimits::default();
                        filtering = false;
                    }
                    match s.result_limits.parse() {
                        Ok(limits) => {
                            shown_groups = filter_group_order(&s.group_order, &s.groups, &s.keep, &s.result_filter, &limits);
                        }
                        Err(error) => filter_error = Some(error),
                    }
                    if filtering {
                        ui.small(format!("{} of {} groups", shown_groups.len(), view.len()));
                        let [(shown_files, shown_bytes), (hidden_files, hidden_bytes)] =
                            filtered_trash_totals(&s.groups, &s.keep, &shown_groups);
                        ui.small(format!(
                            "Planned Trash · shown: {shown_files} ({}) · outside filter: {hidden_files} ({})",
                            format_size(shown_bytes),
                            format_size(hidden_bytes),
                        ));
                        if ui
                            .add_enabled(
                                shown_files > 0,
                                super::dialog_button(
                                    t,
                                    super::ButtonRole::Danger,
                                    egui::RichText::new(format!("Trash {shown_files} from shown groups")).size(13.0),
                                ),
                            )
                            .on_hover_text("Move only the proposed copies in the shown groups to the Trash.")
                            .clicked()
                        {
                            commit = Some(TrashScope::Shown);
                        }
                        for (label, action, help) in [
                            ("Apply policy to shown groups", KeepAction::ApplyShown, "Apply the current keep policy to every matching group."),
                            ("Keep all copies in shown groups", KeepAction::KeepShown, "Remove every matching group from the proposed Trash plan."),
                            ("Copy shown CSV plan", KeepAction::CopyShownCsv, "Copy paths and proposed actions for all copies in the matching groups."),
                            ("Copy shown JSON report", KeepAction::CopyShownJson, "Copy paths and proposed actions for all copies in the matching groups."),
                            ("Copy shown keeper paths", KeepAction::CopyShownPaths(crate::dedup::PathList::Keepers), "Copy the chosen keeper in each matching group, one absolute path per line."),
                            ("Copy shown Trash paths", KeepAction::CopyShownPaths(crate::dedup::PathList::ProposedTrash), "Copy the proposed Trash paths in matching groups, one absolute path per line."),
                        ] {
                            let enabled = !shown_groups.is_empty()
                                && (action != KeepAction::KeepShown
                                    || shown_groups.iter().any(|&group| s.keep[group].is_some()));
                            if ui
                                .add_enabled(enabled, egui::Button::new(label))
                                .on_hover_text(help)
                                .clicked()
                            {
                                keep_action = Some(action);
                            }
                        }
                    }
                });
                if let Some(error) = filter_error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                } else if shown_groups.is_empty() {
                    ui.small("No groups match the filters.");
                }

                ui.add_enabled_ui(self.duplicate_export_receiver.is_none(), |ui| {
                    ui.menu_button("Save report…", |ui| {
                        ui.label("Save in the primary scanned folder");
                        for (label, format, shown) in [
                            ("All groups as CSV", DuplicateReportFormat::Csv, false),
                            ("All groups as JSON", DuplicateReportFormat::Json, false),
                            ("Shown groups as CSV", DuplicateReportFormat::Csv, true),
                            ("Shown groups as JSON", DuplicateReportFormat::Json, true),
                        ] {
                            if ui
                                .add_enabled(!shown || (filtering && !shown_groups.is_empty()), egui::Button::new(label))
                                .clicked()
                            {
                                save_report = Some((format, shown));
                                ui.close();
                            }
                        }
                    });
                });

                ui.menu_button("Review Trash plan…", |ui| {
                    for (label, scope) in [
                        ("All groups", TrashScope::All),
                        ("Shown groups", TrashScope::Shown),
                    ] {
                        if !filtering && matches!(scope, TrashScope::Shown) {
                            continue;
                        }
                        ui.collapsing(label, |ui| {
                            let items = scope.items(s, &shown_groups);
                            if items.is_empty() {
                                ui.small("No files in this plan.");
                                return;
                            }
                            ui.small(format!("{} proposed files", items.len()));
                            let row_height = ui.text_style_height(&egui::TextStyle::Body);
                            egui::ScrollArea::vertical()
                                .id_salt(label)
                                .max_height(200.0)
                                .show_rows(ui, row_height, items.len(), |ui, rows| {
                                    for item in &items[rows] {
                                        let path = item.path().display().to_string();
                                        let row = ui.add(egui::Label::new(&path).truncate());
                                        match item {
                                            crate::ports::TrashBatchItem::Ready(_) => {
                                                row.on_hover_text(path);
                                            }
                                            crate::ports::TrashBatchItem::CaptureFailed { failure, .. } => {
                                                row.on_hover_text(format!("{path}\n{}", failure.message));
                                            }
                                        }
                                    }
                                });
                        });
                    }
                });

                // Expanded filters must not force the result area beyond the remaining footer budget.
                let footer_height = ui.spacing().interact_size.y.max(ui.text_style_height(&egui::TextStyle::Body) + 2.0 * ui.spacing().button_padding.y);
                let footer_budget = footer_height + 10.0 + ui.spacing().item_spacing.y;
                let group_height=(ui.available_height()-footer_budget).clamp(0.0,320.0);
                let results_scroll=egui::ScrollArea::vertical()
                    .max_height(group_height)
                    .min_scrolled_height(0.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        let groups = shown_groups.len();
                        for (group, &source_group) in shown_groups.iter().enumerate() {
                            let Some(((size, labels), keep)) =
                                view.get(source_group).zip(s.keep.get_mut(source_group))
                            else {
                                continue;
                            };
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(format!(
                                        "{} copies · {} each",
                                        labels.len(),
                                        format_size(*size),
                                    ))
                                    .size(11.0)
                                    .color(t.accent),
                                )
                                .sense(egui::Sense::click()),
                            )
                            .on_hover_text("Right-click to reveal the group in tabs.")
                            .context_menu(|ui| {
                                if ui.button("Reveal all copies in background tabs").clicked() {
                                    reveal_paths = Some(s.groups[source_group].files.iter()
                                        .map(|file| file.path.clone())
                                        .collect());
                                    ui.close();
                                }
                            });
                            for (fi, (label, path)) in labels.iter().enumerate() {
                                let radio =
                                    ui.radio_value(keep, Some(fi), label).on_hover_text(path);
                                #[cfg(any(test, feature = "visual-qa"))]
                                ui.ctx().data_mut(|data| {
                                    data.insert_temp(
                                        egui::Id::new(("duplicate-keep", path.as_str())),
                                        radio.rect,
                                    )
                                });
                                radio.context_menu(|ui| {
                                    let native_path = &s.groups[source_group].files[fi].path;
                                    if ui.button("Open copy").clicked() {
                                        open_copy = Some(crate::ports::OpenRequest::OpenPath(native_path.clone()));
                                        ui.close();
                                    }
                                    #[cfg(target_os = "macos")]
                                    if ui.button("Quick Look").clicked() {
                                        open_copy = Some(crate::ports::OpenRequest::QuickLook(native_path.clone()));
                                        ui.close();
                                    }
                                    if ui.button("Reveal copy in background tab").clicked() {
                                        reveal_paths = Some(vec![native_path.clone()]);
                                        ui.close();
                                    }
                                    if let Some(folder) = native_path.parent()
                                        && ui.button("Exclude this folder and rescan")
                                            .on_hover_text("Skip this folder and all descendants. Rescanning resets manual keeper choices.")
                                            .clicked()
                                    {
                                        s.excluded_folders.push(folder.to_path_buf());
                                        rescan = true;
                                        ui.close();
                                    }
                                    if let Some(folder) = native_path.parent() {
                                        for (label, recursive) in [
                                            ("Filter groups to this folder", false),
                                            ("Filter groups to this folder and subfolders", true),
                                        ] {
                                            if ui.button(label).clicked() {
                                                s.result_limits.folder = Some((folder.to_path_buf(), recursive));
                                                ui.close();
                                            }
                                        }
                                        let keep_help = "Keep every copy in each matching group, including groups hidden by the result filter.";
                                        let prefer_help = "Keep one matching copy per group, including hidden groups. Keep the existing choice if it matches; otherwise choose the first matching copy. All other copies enter the Trash plan.";
                                        for (label, recursive, action, help) in [
                                            ("Keep groups with copies in this folder", false, FolderPlanAction::KeepGroups, keep_help),
                                            ("Keep groups with copies in this folder or subfolders", true, FolderPlanAction::KeepGroups, keep_help),
                                            ("Prefer a copy from this folder", false, FolderPlanAction::PreferCopy, prefer_help),
                                            ("Prefer a copy from this folder or subfolders", true, FolderPlanAction::PreferCopy, prefer_help),
                                        ] {
                                            if ui
                                                .button(label)
                                                .on_hover_text(help)
                                                .clicked()
                                            {
                                                folder_plan = Some((folder.to_path_buf(), recursive, action));
                                                ui.close();
                                            }
                                        }
                                    }
                                    for (label, description, value) in [
                                        ("Copy file path", "file path", native_path.to_str()),
                                        (
                                            "Copy folder path",
                                            "folder path",
                                            native_path.parent().and_then(std::path::Path::to_str),
                                        ),
                                        (
                                            "Copy filename",
                                            "filename",
                                            native_path.file_name().and_then(std::ffi::OsStr::to_str),
                                        ),
                                    ] {
                                        if ui
                                            .add_enabled(value.is_some(), egui::Button::new(label))
                                            .on_disabled_hover_text("No lossless UTF-8 text is available.")
                                            .clicked()
                                            && let Some(value) = value
                                        {
                                            copy_plan = Some((description, Ok(value.to_owned())));
                                            ui.close();
                                        }
                                    }
                                });
                                let checked = *keep == Some(fi);
                                radio.widget_info(|| {
                                    egui::WidgetInfo::selected(
                                        egui::WidgetType::RadioButton,
                                        true,
                                        checked,
                                        keep_radio_name(label, group, groups, labels.len()),
                                    )
                                });
                            }
                            let label = "Keep all (skip this group)";
                            let radio = ui
                                .radio_value(keep, None, label)
                                .on_hover_text("Move none of these copies to the Trash");
                            #[cfg(any(test, feature = "visual-qa"))]
                            if let Some((_, path)) = labels.first() {
                                ui.ctx().data_mut(|data| {
                                    data.insert_temp(
                                        egui::Id::new(("duplicate-skip", path.as_str())),
                                        radio.rect,
                                    )
                                });
                            }
                            let checked = keep.is_none();
                            radio.widget_info(|| {
                                egui::WidgetInfo::selected(
                                    egui::WidgetType::RadioButton,
                                    true,
                                    checked,
                                    format!("Keep all copies (group {} of {groups})", group + 1),
                                )
                            });
                            ui.add_space(6.0);
                        }
                    });
                #[cfg(any(test, feature="visual-qa"))]
                ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new("duplicate-results-viewport"),results_scroll.inner_rect));
                #[cfg(not(any(test, feature="visual-qa")))]
                let _=results_scroll;

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!(
                            "{delete_total} file(s) ({}) will move to Trash{}",
                            format_size(reclaimed),
                            if filtering { " across all groups" } else { "" }
                        ))
                        .size(11.0)
                        .color(t.text_muted),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(super::dialog_button(
                                t,
                                super::ButtonRole::Secondary,
                                egui::RichText::new("Cancel").size(13.0),
                            ))
                            .clicked()
                        {
                            cancel = true;
                        }
                        ui.add_space(8.0);
                        if ui
                            .add(super::dialog_button(
                                t,
                                super::ButtonRole::Secondary,
                                egui::RichText::new("Rescan").size(13.0),
                            ))
                            .on_hover_text("Repeat this scope; keep the rule and sorting, reset manual choices")
                            .clicked()
                        {
                            rescan = true;
                        }
                        ui.add_space(8.0);
                        if ui
                            .add_enabled(
                                delete_total > 0,
                                super::dialog_button(
                                    t,
                                    super::ButtonRole::Danger,
                                    egui::RichText::new(if filtering {
                                        "Trash plan for all groups"
                                    } else {
                                        "Move others to Trash"
                                    }).size(13.0),
                                ),
                            )
                            .clicked()
                        {
                            commit = Some(TrashScope::All);
                        }
                    });
                });

                if escape_requested {
                    cancel = true;
                }
            });
        }

        if cancel {
            self.ui.tools.duplicates = None;
            return;
        }
        if rescan {
            // The active pane is the scanned one (the tool covers the other).
            self.start_duplicate_scan(ctx, true);
            return;
        }
        if let Some(request) = open_copy {
            self.open_external(request, ctx);
        }
        if let Some(paths) = reveal_paths
            && !self
                .ws
                .reveal_grouped_in_background_tabs(self.ws.active, paths)
        {
            self.toast(
                ctx,
                crate::toasts::ToastKind::Error,
                "Could not open background tabs: invalid path, tab limit or pending operation",
                false,
            );
        }
        if let Some(action) = keep_action
            && let Some(s) = self.ui.tools.duplicates.as_mut()
        {
            match action {
                KeepAction::Apply(policy) => {
                    s.policy = policy;
                    s.keep = keep_plan(&s.groups, policy);
                }
                KeepAction::ApplyShown | KeepAction::KeepShown => {
                    for &group in &shown_groups {
                        s.keep[group] = (action == KeepAction::ApplyShown)
                            .then(|| crate::dedup::default_keep(&s.groups[group], s.policy));
                    }
                }
                KeepAction::KeepAll => s.keep.fill(None),
                KeepAction::Undo | KeepAction::Redo => {
                    let current = crate::duplicate_history::Snapshot {
                        keep: s.keep.clone(),
                        policy: s.policy,
                    };
                    let restored = if action == KeepAction::Undo {
                        s.history.undo(current)
                    } else {
                        s.history.redo(current)
                    };
                    if let Some(restored) = restored {
                        s.keep = restored.keep;
                        s.policy = restored.policy;
                    }
                }
                KeepAction::PreferRoot(preferred) => {
                    if s.include_other {
                        prefer_root_keepers(
                            &s.groups,
                            &mut s.keep,
                            &[s.root.clone(), s.other_root.clone()],
                            preferred,
                        );
                    }
                }
                KeepAction::CopyCsv => {
                    copy_plan = Some((
                        "duplicate CSV plan",
                        DuplicateReportFormat::Csv.render(s, None),
                    ));
                }
                KeepAction::CopyShownCsv => {
                    copy_plan = Some((
                        "filtered duplicate CSV plan",
                        DuplicateReportFormat::Csv.render(s, Some(&shown_groups)),
                    ));
                }
                KeepAction::CopyShownJson => {
                    copy_plan = Some((
                        "filtered duplicate JSON report",
                        DuplicateReportFormat::Json.render(s, Some(&shown_groups)),
                    ));
                }
                KeepAction::CopyJson => {
                    copy_plan = Some((
                        "duplicate JSON report",
                        DuplicateReportFormat::Json.render(s, None),
                    ));
                }
                KeepAction::CopyShownPaths(list) => {
                    copy_plan = Some((
                        "filtered duplicate path list",
                        crate::dedup::plan_paths_for_groups(
                            &s.groups,
                            &s.keep,
                            &shown_groups,
                            list,
                        ),
                    ));
                }
                KeepAction::CopyPaths(list) => {
                    let order = if s.sort == crate::dedup::GroupSort::Scan {
                        (0..s.groups.len()).collect()
                    } else {
                        s.group_order.clone()
                    };
                    copy_plan = Some((
                        "duplicate path list",
                        crate::dedup::plan_paths(&s.groups, &s.keep, &order, list),
                    ));
                }
                KeepAction::Sort(sort) => {
                    s.sort = sort;
                    s.group_order = crate::dedup::group_order(&s.groups, sort);
                }
            }
        }
        if let Some((folder, recursive, action)) = folder_plan
            && let Some(state) = self.ui.tools.duplicates.as_mut()
        {
            apply_folder_plan(&state.groups, &mut state.keep, &folder, recursive, action);
        }
        if !matches!(keep_action, Some(KeepAction::Undo | KeepAction::Redo))
            && let Some(state) = self.ui.tools.duplicates.as_mut()
        {
            if let Some(previous) = previous {
                state.history.record(previous, &state.keep, state.policy);
            } else {
                state.history.clear();
            }
        }
        if let Some((label, result)) = copy_plan {
            match result {
                Ok(text) => self.write_clipboard(&text, label, ctx),
                Err(error) => self.toast(ctx, crate::toasts::ToastKind::Error, error, false),
            }
        }
        if let Some((format, shown)) = save_report
            && let Some(state) = self.ui.tools.duplicates.as_ref()
        {
            let path = state.root.join(format.name(shown));
            let report = format.render(state, shown.then_some(shown_groups.as_slice()));
            self.save_duplicate_export(ctx, path, report);
        }
        if let Some(scope) = commit {
            if self.ws.mutations_blocked() {
                let reason = self.ws.mutation_block_reason("moving duplicates to Trash");
                self.toast(
                    ctx,
                    crate::toasts::ToastKind::Info,
                    trash_refused_message(reason),
                    false,
                );
                return;
            }
            // Every non-kept file goes to the Trash; "Keep all" groups are skipped.
            let to_trash: Vec<crate::ports::TrashBatchItem> = {
                let Some(s) = self.ui.tools.duplicates.as_ref() else {
                    return;
                };
                scope.items(s, &shown_groups)
            };
            let requested = to_trash.len();
            if requested == 0 {
                return;
            }
            let repaint = ctx.clone();
            if self
                .ws
                .trash_entries(to_trash, move || repaint.request_repaint())
            {
                self.ui.tools.duplicates = None;
            } else {
                let reason = self.ws.mutation_block_reason("moving duplicates to Trash");
                self.toast(
                    ctx,
                    crate::toasts::ToastKind::Info,
                    trash_refused_message(reason),
                    false,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{copy_label, keep_radio_name, scan_progress_text, trash_refused_message};
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

    fn file(path: &str, modified: Option<u64>) -> crate::dedup::FileKey {
        crate::dedup::FileKey {
            path: PathBuf::from(path),
            identity: crate::panel::ListingIdentity::Unavailable,
            size: 1,
            hash: 1,
            modified: modified.map(|secs| UNIX_EPOCH + Duration::from_secs(secs)),
        }
    }

    #[test]
    fn shown_trash_batch_excludes_hidden_groups_and_kept_copies() {
        let group = |paths: &[&str]| crate::dedup::DupGroup {
            size: 1,
            files: paths.iter().map(|path| file(path, None)).collect(),
        };
        let groups = [
            group(&["/hidden/keeper", "/hidden/copy"]),
            group(&["/shown/copy", "/shown/keeper"]),
            group(&["/skip/a", "/skip/b"]),
        ];
        let keep = [Some(0), Some(1), None];
        let batch = super::duplicate_trash_items(&groups, &keep, [2, 1]);
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].path(), std::path::Path::new("/shown/copy"));
        assert!(matches!(
            batch[0],
            crate::ports::TrashBatchItem::CaptureFailed { .. }
        ));
    }

    #[test]
    fn filtered_trash_totals_count_only_proposed_files_in_each_scope() {
        let group = |size| crate::dedup::DupGroup {
            size,
            files: vec![file("/a", None), file("/b", None), file("/c", None)],
        };
        let groups = [group(10), group(20), group(30), group(40)];
        let keep = [Some(1), Some(0), None, Some(99)];
        assert_eq!(
            super::filtered_trash_totals(&groups, &keep, &[2, 1]),
            [(2, 40), (2, 20)]
        );
        assert_eq!(
            super::filtered_trash_totals(&groups, &keep, &[]),
            [(0, 0), (4, 60)]
        );
    }

    #[test]
    fn keeping_groups_from_folder_preserves_unrelated_plans_and_matches_components() {
        let group = |path: &str| crate::dedup::DupGroup {
            size: 1,
            files: vec![file("/other/copy", None), file(path, None)],
        };
        let groups = [
            group("/data/copy"),
            group("/data/sub/copy"),
            group("/data-old/copy"),
        ];
        let mut keep = [Some(0), Some(1), Some(0)];
        let folder = std::path::Path::new("/data");
        super::apply_folder_plan(
            &groups,
            &mut keep,
            folder,
            false,
            super::FolderPlanAction::KeepGroups,
        );
        assert_eq!(keep, [None, Some(1), Some(0)]);
        super::apply_folder_plan(
            &groups,
            &mut keep,
            folder,
            true,
            super::FolderPlanAction::KeepGroups,
        );
        assert_eq!(keep, [None, None, Some(0)]);
        assert_eq!(crate::dedup::delete_count(&groups, &keep), 1);
    }

    #[test]
    fn preferring_a_folder_retains_matching_choices_and_skips_unmatched_groups() {
        use super::{FolderPlanAction, apply_folder_plan};
        let group = |paths: &[&str]| crate::dedup::DupGroup {
            size: 1,
            files: paths.iter().map(|path| file(path, None)).collect(),
        };
        let groups = [
            group(&["/data/a", "/data/b", "/other/c"]),
            group(&["/other/a", "/data/sub/b"]),
            group(&["/other/a", "/data-old/b"]),
        ];
        let mut keep = [Some(1), Some(0), None];
        let folder = std::path::Path::new("/data");
        apply_folder_plan(
            &groups,
            &mut keep,
            folder,
            false,
            FolderPlanAction::PreferCopy,
        );
        assert_eq!(keep, [Some(1), Some(0), None]);
        apply_folder_plan(
            &groups,
            &mut keep,
            folder,
            true,
            FolderPlanAction::PreferCopy,
        );
        assert_eq!(keep, [Some(1), Some(1), None]);
    }

    #[test]
    fn preferred_folder_keeps_original_member_ids_and_preserves_unmatched_choices() {
        let roots = vec![PathBuf::from("/data"), PathBuf::from("/data/backup")];
        let group = |paths: &[&str]| crate::dedup::DupGroup {
            size: 1,
            files: paths.iter().map(|path| file(path, None)).collect(),
        };
        let groups = vec![
            group(&["/data/backup/a", "/data/a", "/data/b"]),
            group(&["/data/local-a", "/data/local-b"]),
            group(&["/elsewhere/a", "/elsewhere/b"]),
        ];
        let before = groups.clone();
        let mut keep = vec![Some(0), None, Some(1)];
        assert_eq!(super::prefer_root_keepers(&groups, &mut keep, &roots, 0), 2);
        assert_eq!(keep, vec![Some(1), Some(0), Some(1)]);
        assert_eq!(super::prefer_root_keepers(&groups, &mut keep, &roots, 1), 1);
        assert_eq!(keep, vec![Some(0), Some(0), Some(1)]);
        assert_eq!(super::prefer_root_keepers(&groups, &mut keep, &roots, 1), 0);
        assert_eq!(super::prefer_root_keepers(&groups, &mut keep, &roots, 2), 0);
        assert_eq!(groups, before);
        keep[1] = None;
        super::prefer_root_keepers(&groups, &mut keep, &roots, 1);
        assert!(keep[1].is_none());
        let trash = crate::dedup::trashed_members(&groups, &keep)
            .map(|(_, file)| file.path.clone())
            .collect::<Vec<_>>();
        assert!(
            trash.contains(&PathBuf::from("/data/a")) && trash.contains(&PathBuf::from("/data/b"))
        );
        assert!(
            !trash.contains(&PathBuf::from("/data/backup/a"))
                && !trash.contains(&PathBuf::from("/data/local-a"))
        );
    }
    #[test]
    fn pointer_policy_controls_emit_newest_clear_and_explicit_reapply() {
        use super::{KeepAction, keep_policy_controls};
        use crate::dedup::KeepPolicy;
        let ctx = egui::Context::default();
        let actions = std::cell::RefCell::new(Vec::new());
        let frame = |policy, events| {
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(600.0, 400.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    if let Some(action) = keep_policy_controls(
                        ui,
                        policy,
                        crate::dedup::GroupSort::default(),
                        egui::Color32::GRAY,
                    ) {
                        actions.borrow_mut().push(action);
                    }
                },
            ));
        };
        let mut policy = KeepPolicy::ShortestPath;
        frame(policy, vec![]);
        for (label, expected) in [
            ("newest", KeepAction::Apply(KeepPolicy::Newest)),
            ("Keep all groups", KeepAction::KeepAll),
            ("Apply policy", KeepAction::Apply(KeepPolicy::Newest)),
            ("oldest", KeepAction::Apply(KeepPolicy::Oldest)),
            ("name A–Z", KeepAction::Apply(KeepPolicy::FirstName)),
            ("name Z–A", KeepAction::Apply(KeepPolicy::LastName)),
            ("shortest name", KeepAction::Apply(KeepPolicy::ShortestName)),
            ("longest name", KeepAction::Apply(KeepPolicy::LongestName)),
            (
                "shallowest path",
                KeepAction::Apply(KeepPolicy::ShallowestPath),
            ),
            ("deepest path", KeepAction::Apply(KeepPolicy::DeepestPath)),
            ("Copy CSV plan", KeepAction::CopyCsv),
            ("Copy JSON report", KeepAction::CopyJson),
        ] {
            let pos = ctx
                .data(|data| {
                    data.get_temp::<egui::Rect>(egui::Id::new(("duplicate-policy", label)))
                })
                .unwrap()
                .center();
            let before = actions.borrow().len();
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
                frame(policy, events);
            }
            assert_eq!(actions.borrow().len(), before + 1);
            assert_eq!(actions.borrow().last(), Some(&expected));
            if let KeepAction::Apply(value) = expected {
                policy = value;
            }
        }
    }

    #[test]
    fn rescan_retains_preferences_rehashes_and_rebuilds_group_choices() {
        use super::{duplicate_scan_state, publish_duplicate_scan};
        use crate::dedup::{GroupSort, KeepPolicy};
        use crate::panel::FileEntry;

        let dir = crate::testutil::TempDir::new();
        let paths = [
            dir.file("large", &"L".repeat(64)),
            dir.file("large-copy", &"L".repeat(64)),
            dir.file("small-old", "ssssssssss"),
            dir.file("small-middle", "ssssssssss"),
            dir.file("small-new", "ssssssssss"),
        ];
        let candidates: Vec<_> = paths
            .iter()
            .enumerate()
            .map(|(index, path)| {
                std::fs::File::options()
                    .write(true)
                    .open(path)
                    .unwrap()
                    .set_modified(UNIX_EPOCH + Duration::from_secs(100 + index as u64))
                    .unwrap();
                FileEntry::from_meta(path.clone(), &std::fs::metadata(path).unwrap()).unwrap()
            })
            .collect();
        let start = |previous: Option<&super::DupState>| {
            let sizes =
                previous.map_or(crate::dedup_scan::SizeRange::default(), |state| state.sizes);
            duplicate_scan_state(
                crate::dedup_scan::spawn_filtered(
                    candidates.clone(),
                    sizes,
                    previous.map_or_else(Default::default, |s| s.names.clone()),
                    previous.map_or_else(Default::default, |s| s.min_copies),
                    || {},
                ),
                previous,
                dir.path().to_path_buf(),
                dir.path().join("other"),
                false,
            )
        };
        let finish = |state: &mut super::DupState| {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            let groups = loop {
                if let Some(groups) = state.scan.as_ref().unwrap().poll() {
                    break groups;
                }
                assert!(std::time::Instant::now() < deadline, "scan timed out");
                std::thread::yield_now();
            };
            publish_duplicate_scan(state, groups);
        };
        let mut state = start(None);
        assert_eq!(state.policy, KeepPolicy::ShortestPath);
        assert_eq!(state.sort, GroupSort::Scan);
        finish(&mut state);
        assert_eq!(state.groups.len(), 2);
        state.policy = KeepPolicy::Newest;
        state.sort = GroupSort::Savings;
        state.sizes = crate::dedup_scan::SizeRange::parse("10", "").unwrap();
        state.min_size = "10".into();
        state.min_copies = crate::dedup_scan::MinCopies::parse("3").unwrap();
        state.copies_draft = "invalid".into();
        state.max_depth = Some(1);
        state.depth_draft = "invalid".into();
        state.names = crate::duplicate_name_filter::Rules {
            grouping: crate::duplicate_name_group::Component::ParentName,
            grouping_ignore_ascii_case: true,
            extension: crate::duplicate_extension::Mode::IgnoreAsciiCase,
            include: "*".into(),
            ..Default::default()
        }
        .compile()
        .unwrap();
        state.name_draft = crate::duplicate_name_filter::Rules {
            grouping: crate::duplicate_name_group::Component::Stem,
            extension: crate::duplicate_extension::Mode::CaseSensitive,
            include: "[".into(),
            ..Default::default()
        };
        state.group_order = crate::dedup::group_order(&state.groups, state.sort);
        // Clear the small group's proposal and manually keep the older large file.
        for (group, keep) in state.groups.iter().zip(&mut state.keep) {
            *keep = if group.size == 64 { Some(0) } else { None };
        }
        // Same captured listing and sizes; only a new hash can detect this change.
        std::fs::write(&paths[1], "X".repeat(64)).unwrap();
        let mut rescanned = start(Some(&state));
        assert_eq!(rescanned.policy, KeepPolicy::Newest);
        assert_eq!(rescanned.sort, GroupSort::Savings);
        assert_eq!(rescanned.sizes, state.sizes);
        assert_eq!(rescanned.min_size, "10");
        assert_eq!(rescanned.min_copies, state.min_copies);
        assert_eq!(rescanned.copies_draft, "invalid");
        assert_eq!(rescanned.max_depth, Some(1));
        assert_eq!(rescanned.depth_draft, "invalid");
        assert_eq!(rescanned.names.rules, state.names.rules);
        assert_eq!(rescanned.name_draft, state.name_draft);
        assert!(rescanned.name_draft.compile().is_err());
        assert!(rescanned.groups.is_empty());
        assert!(rescanned.keep.is_empty());
        assert!(rescanned.group_order.is_empty());
        assert!(rescanned.scan.is_some());
        finish(&mut rescanned);
        assert_eq!(rescanned.groups.len(), 1);
        assert_eq!(rescanned.groups[0].size, 10);
        assert_eq!(rescanned.group_order, vec![0]);
        assert_eq!(rescanned.keep.len(), 1);
        let keeper = rescanned.keep[0].expect("reapply newest, not the old skip");
        assert_eq!(rescanned.groups[0].files[keeper].path, paths[4]);
        assert_eq!(
            crate::dedup::delete_count(&rescanned.groups, &rescanned.keep),
            2
        );
        assert_eq!(
            crate::dedup::bytes_reclaimed(&rescanned.groups, &rescanned.keep),
            20
        );
        assert!(rescanned.scan.is_none());

        for (index, path) in paths[2..].iter().enumerate() {
            std::fs::write(path, format!("{index:010}")).unwrap();
        }
        let mut empty = start(Some(&rescanned));
        finish(&mut empty);
        assert!(empty.groups.is_empty());
        assert!(empty.keep.is_empty());
        assert!(empty.group_order.is_empty());
        assert!(empty.scan.is_none());
        assert_eq!(empty.policy, KeepPolicy::Newest);
        assert_eq!(empty.sort, GroupSort::Savings);
        assert_eq!(empty.sizes, state.sizes);
        assert_eq!(empty.min_size, "10");
    }

    #[test]
    fn duplicate_scope_retains_captured_other_root_across_reconstruction() {
        let scan = || {
            crate::dedup_scan::spawn_filtered(
                vec![],
                Default::default(),
                Default::default(),
                Default::default(),
                || {},
            )
        };
        let mut first = super::duplicate_scan_state(
            scan(),
            None,
            "/primary".into(),
            "/captured-other".into(),
            false,
        );
        first.include_other = true;
        first.cross_only = true;
        let next = super::duplicate_scan_state(
            scan(),
            Some(&first),
            first.root.clone(),
            "/changed-panel".into(),
            true,
        );
        assert_eq!(next.other_root, std::path::Path::new("/captured-other"));
        assert!(next.include_other && next.fresh_enumeration && next.cross_only);
        assert_eq!(next.root, first.root);
        let now = UNIX_EPOCH;
        assert_eq!(
            super::scoped_copy_label(
                &file("/primary/copy.bin", None),
                now,
                std::path::Path::new("/primary"),
                Some(std::path::Path::new("/other")),
                false
            ),
            "Folder 1 / copy.bin"
        );
        assert_eq!(
            super::scoped_copy_label(
                &file("/other/n/copy.bin", None),
                now,
                std::path::Path::new("/primary"),
                Some(std::path::Path::new("/other")),
                true
            ),
            "Folder 2 / n/copy.bin"
        );
        assert_eq!(
            super::scoped_copy_label(
                &file("/primary/n/copy.bin", None),
                now,
                std::path::Path::new("/primary"),
                Some(std::path::Path::new("/primary/n")),
                true
            ),
            "Folder 2 / copy.bin"
        );
    }

    #[test]
    fn scan_progress_counts_hashed_files() {
        assert_eq!(
            scan_progress_text(2, 5),
            "Comparing file contents\u{2026} 2 of 5 files"
        );
        assert!(scan_progress_text(9, 5).ends_with("5 of 5 files"));
    }

    #[test]
    fn refused_trash_says_why_or_what_to_do() {
        assert_eq!(
            trash_refused_message(Some("Wait for the current Trash operation".to_string())),
            "Wait for the current Trash operation"
        );
        assert!(trash_refused_message(None).contains("try again"));
    }

    #[test]
    fn copies_show_their_age_and_group() {
        let now = UNIX_EPOCH + Duration::from_secs(10 * 86_400);
        let dated = copy_label(&file("/d/a.txt", Some(0)), now, None);
        assert!(dated.starts_with("a.txt  \u{00b7}  "), "{dated}");
        assert_ne!(dated, "a.txt  \u{00b7}  ");
        let root = std::path::Path::new("/d");
        assert_eq!(
            copy_label(&file("/d/nested/copy.bin", None), now, Some(root)),
            "nested/copy.bin"
        );
        assert_eq!(
            copy_label(&file("/d/.hidden/deep/copy.bin", None), now, Some(root)),
            ".hidden/deep/copy.bin"
        );
        assert_eq!(copy_label(&file("/d/b.txt", None), now, None), "b.txt");
        assert_eq!(
            keep_radio_name("a.txt", 0, 2, 3),
            "Keep a.txt (group 1 of 2, 3 copies)"
        );
    }
}
