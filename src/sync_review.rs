//! Review projection and explicit direction edits; original plan identities are retained.
use crate::{
    name_filter::{ExtendedGlob, compile_extended_glob},
    sync::{SyncAction, SyncDirection, SyncStatus},
};
use std::{cmp::Reverse, collections::VecDeque, ops::RangeInclusive};

const FILTER_HISTORY_LIMIT: usize = 16;
type FilterEdit = Vec<(usize, SyncDirection)>;

pub enum BudgetOrder<'a> {
    Plan,
    Smallest,
    Largest,
    Oldest,
    Newest,
    Patterns(&'a [ExtendedGlob]),
}

pub fn compile_budget_patterns(input: &str) -> Result<Vec<ExtendedGlob>, String> {
    let mut patterns = Vec::new();
    for (line, pattern) in input.lines().map(str::trim).enumerate() {
        if pattern.is_empty() {
            continue;
        }
        if patterns.len() == 32 {
            return Err("Use at most 32 priority patterns".into());
        }
        patterns.push(
            compile_extended_glob(pattern, false).map_err(|error| {
                format!("Invalid priority pattern on line {}: {error}", line + 1)
            })?,
        );
    }
    Ok(patterns)
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    #[default]
    All,
    Planned,
    Skipped,
    Conflicts,
    OneSided,
    PairedFiles,
    MatchingMetadata,
    SizeChanged,
    ModifiedTimeChanged,
    ModifiedTimeUnavailable,
    Folders,
    SameContents,
    DifferentContents,
    UnverifiedContents,
}
impl Scope {
    pub const ALL: [Self; 14] = [
        Self::All,
        Self::Planned,
        Self::Skipped,
        Self::Conflicts,
        Self::OneSided,
        Self::PairedFiles,
        Self::MatchingMetadata,
        Self::SizeChanged,
        Self::ModifiedTimeChanged,
        Self::ModifiedTimeUnavailable,
        Self::Folders,
        Self::SameContents,
        Self::DifferentContents,
        Self::UnverifiedContents,
    ];
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All rows",
            Self::Planned => "Planned",
            Self::Skipped => "Skipped",
            Self::Conflicts => "Conflicts",
            Self::OneSided => "One-sided",
            Self::PairedFiles => "Paired files",
            Self::MatchingMetadata => "Matching metadata",
            Self::SizeChanged => "Size changed",
            Self::ModifiedTimeChanged => "Modified time changed",
            Self::ModifiedTimeUnavailable => "Modified time unavailable",
            Self::Folders => "Folder pairs",
            Self::SameContents => "Same contents",
            Self::DifferentContents => "Different contents",
            Self::UnverifiedContents => "Unverified contents",
        }
    }
    fn accepts(self, row: &SyncAction) -> bool {
        match self {
            Self::All => true,
            Self::Planned => row.direction != SyncDirection::Skip,
            Self::Skipped => row.direction == SyncDirection::Skip,
            Self::Conflicts => {
                row.content.error().is_some()
                    || matches!(
                        row.status,
                        SyncStatus::Differing | SyncStatus::TypeConflict | SyncStatus::CaseConflict
                    )
            }
            Self::OneSided => matches!(row.status, SyncStatus::LeftOnly | SyncStatus::RightOnly),
            Self::PairedFiles => matches!(
                row.status,
                SyncStatus::LeftNewer
                    | SyncStatus::RightNewer
                    | SyncStatus::Differing
                    | SyncStatus::Identical
            ),
            Self::MatchingMetadata => {
                row.status == SyncStatus::Identical
                    && row.content == crate::sync_content::Comparison::Unchecked
            }
            Self::SizeChanged => row.metadata_changes().0 == Some(true),
            Self::ModifiedTimeChanged => row.metadata_changes().1 == Some(true),
            Self::ModifiedTimeUnavailable => {
                let (size, modified) = row.metadata_changes();
                size.is_some() && modified.is_none()
            }
            Self::SameContents => row.content == crate::sync_content::Comparison::Equal,
            Self::DifferentContents => row.content == crate::sync_content::Comparison::Different,
            Self::UnverifiedContents => row.content.error().is_some(),
            Self::Folders => row.status == SyncStatus::DirectoryPair,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    Skip,
    Defaults,
    Reverse,
}
impl Edit {
    pub const ALL: [Self; 3] = [Self::Skip, Self::Defaults, Self::Reverse];
    pub const fn label(self) -> &'static str {
        match self {
            Self::Skip => "Skip shown",
            Self::Defaults => "Restore shown defaults",
            Self::Reverse => "Reverse shown copies",
        }
    }
    pub const fn hint(self) -> &'static str {
        match self {
            Self::Skip => "Skip every currently shown row. Hidden rows keep their directions.",
            Self::Defaults => {
                "Reapply the current policy to shown rows' retained statuses. Does not rescan files."
            }
            Self::Reverse => {
                "Reverse shown planned copies where the opposite source exists. Skipped and unavailable directions stay unchanged."
            }
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    PlanOrder,
    Name,
    Status,
    Direction,
    SourceSize,
}
impl Sort {
    pub const ALL: [Self; 5] = [
        Self::PlanOrder,
        Self::Name,
        Self::Status,
        Self::Direction,
        Self::SourceSize,
    ];
    pub const fn label(self) -> &'static str {
        match self {
            Self::PlanOrder => "Plan order",
            Self::Name => "Name",
            Self::Status => "Status",
            Self::Direction => "Direction",
            Self::SourceSize => "Source size",
        }
    }
    pub const fn key(self) -> &'static str {
        match self {
            Self::PlanOrder => "plan_order",
            Self::Name => "name",
            Self::Status => "status",
            Self::Direction => "direction",
            Self::SourceSize => "source_size",
        }
    }
}
fn status_rank(row: &SyncAction) -> u8 {
    if row.content.error().is_some() {
        return 0;
    }
    if row.content == crate::sync_content::Comparison::Equal {
        return 9;
    }
    match row.status {
        SyncStatus::TypeConflict => 0,
        SyncStatus::CaseConflict => 1,
        SyncStatus::Differing => 2,
        SyncStatus::LeftOnly => 3,
        SyncStatus::RightOnly => 4,
        SyncStatus::LeftNewer => 5,
        SyncStatus::RightNewer => 6,
        SyncStatus::DirectoryPair => 7,
        SyncStatus::Identical => 8,
    }
}
fn direction_rank(direction: SyncDirection) -> u8 {
    match direction {
        SyncDirection::ToLeft => 0,
        SyncDirection::ToRight => 1,
        SyncDirection::Skip => 2,
    }
}
struct Key {
    query: String,
    masks: bool,
    scope: Scope,
    sort: Sort,
    descending: bool,
    actions: Vec<SyncAction>,
}
#[derive(Default)]
pub struct Review {
    pub query: String,
    pub min_copy_size: String,
    pub max_copy_size: String,
    pub masks: bool,
    pub scope: Scope,
    pub sort: Sort,
    pub descending: bool,
    pub indices: Vec<usize>,
    pub hidden_planned: usize,
    key: Option<Key>,
    filter_undo: VecDeque<FilterEdit>,
    filter_redo: Vec<FilterEdit>,
}
impl Review {
    pub fn copy_size_range(&self) -> Result<Option<RangeInclusive<u64>>, &'static str> {
        let min = self.min_copy_size.trim();
        let max = self.max_copy_size.trim();
        if min.is_empty() && max.is_empty() {
            return Ok(None);
        }
        let min = if min.is_empty() {
            0
        } else {
            crate::query::parse_bytes(min)?
        };
        let max = if max.is_empty() {
            u64::MAX
        } else {
            crate::query::parse_bytes(max)?
        };
        if min > max {
            return Err("Minimum file size exceeds maximum file size.");
        }
        Ok(Some(min..=max))
    }

    pub fn skip_copies_outside_size(
        &mut self,
        actions: &mut [SyncAction],
        range: RangeInclusive<u64>,
    ) -> usize {
        let outside: Vec<_> = actions
            .iter()
            .enumerate()
            .filter(|(_, action)| {
                action
                    .planned_file_bytes()
                    .is_some_and(|bytes| !range.contains(&bytes))
            })
            .map(|(index, _)| index)
            .collect();
        self.skip_filtered_copies(actions, &outside)
    }

    pub fn fit_copy_budget(
        &mut self,
        actions: &mut [SyncAction],
        mut remaining: u64,
        order: BudgetOrder<'_>,
    ) -> usize {
        let mut candidates: Vec<_> = actions
            .iter()
            .enumerate()
            .filter(|(_, action)| action.direction != SyncDirection::Skip)
            .map(|(index, action)| (index, action.planned_file_bytes()))
            .collect();
        match order {
            BudgetOrder::Plan => {}
            BudgetOrder::Smallest => {
                candidates.sort_unstable_by_key(|&(index, bytes)| (bytes.is_none(), bytes, index));
            }
            BudgetOrder::Largest => {
                candidates.sort_unstable_by_key(|&(index, bytes)| {
                    (bytes.is_none(), Reverse(bytes), index)
                });
            }
            BudgetOrder::Oldest => {
                candidates.sort_unstable_by_key(|&(index, _)| {
                    let modified = actions[index].planned_source_modified();
                    (modified.is_none(), modified, index)
                });
            }
            BudgetOrder::Newest => {
                candidates.sort_unstable_by_key(|&(index, _)| {
                    let modified = actions[index].planned_source_modified();
                    (modified.is_none(), Reverse(modified), index)
                });
            }
            BudgetOrder::Patterns(patterns) => {
                candidates.sort_by_cached_key(|&(index, _)| {
                    let rank = patterns
                        .iter()
                        .position(|pattern| pattern.is_match(&actions[index].name));
                    (rank.unwrap_or(patterns.len()), index)
                });
            }
        }
        let mut outside = Vec::new();
        for (index, bytes) in candidates {
            if let Some(next) = bytes.and_then(|size| remaining.checked_sub(size)) {
                remaining = next;
            } else {
                outside.push(index);
            }
        }
        self.skip_filtered_copies(actions, &outside)
    }

    pub fn skip_filtered_copies(&mut self, actions: &mut [SyncAction], indices: &[usize]) -> usize {
        let mut undo = Vec::new();
        for &index in indices {
            let action = &mut actions[index];
            if action.direction != SyncDirection::Skip {
                undo.push((index, action.direction));
                action.direction = SyncDirection::Skip;
            }
        }
        let skipped = undo.len();
        if skipped != 0 {
            self.record_filter_edit(undo);
            self.filter_redo.clear();
            self.refresh(actions);
        }
        skipped
    }

    pub fn has_filter_undo(&self) -> bool {
        !self.filter_undo.is_empty()
    }

    pub fn has_filter_redo(&self) -> bool {
        !self.filter_redo.is_empty()
    }

    pub fn clear_filter_history(&mut self) {
        self.filter_undo.clear();
        self.filter_redo.clear();
    }

    fn record_filter_edit(&mut self, edit: FilterEdit) {
        if self.filter_undo.len() == FILTER_HISTORY_LIMIT {
            self.filter_undo.pop_front();
        }
        self.filter_undo.push_back(edit);
    }

    pub fn undo_filter(
        &mut self,
        actions: &mut [SyncAction],
        policy: crate::sync::SyncPolicy,
    ) -> usize {
        let Some(mut edit) = self.filter_undo.pop_back() else {
            return 0;
        };
        edit.retain(|&(index, direction)| {
            let Some(action) = actions.get_mut(index) else {
                return false;
            };
            if action.direction != SyncDirection::Skip || !action.allows_under(direction, policy) {
                return false;
            }
            action.direction = direction;
            true
        });
        let restored = edit.len();
        if restored != 0 {
            self.filter_redo.push(edit);
            self.refresh(actions);
        }
        restored
    }

    pub fn redo_filter(&mut self, actions: &mut [SyncAction]) -> usize {
        let Some(mut edit) = self.filter_redo.pop() else {
            return 0;
        };
        edit.retain(|&(index, direction)| {
            let Some(action) = actions.get_mut(index) else {
                return false;
            };
            if action.direction != direction {
                return false;
            }
            action.direction = SyncDirection::Skip;
            true
        });
        let skipped = edit.len();
        if skipped != 0 {
            self.record_filter_edit(edit);
            self.refresh(actions);
        }
        skipped
    }

    pub fn refresh(&mut self, actions: &[SyncAction]) -> bool {
        if self.key.as_ref().is_some_and(|key| {
            key.query == self.query
                && key.masks == self.masks
                && key.scope == self.scope
                && key.sort == self.sort
                && key.descending == self.descending
                && key.actions == actions
        }) {
            return false;
        }
        let valid = self.query.chars().take(129).count() <= 128;
        let query = self.query.to_lowercase();
        let words: Vec<_> = query.split_whitespace().collect();
        let terms = crate::panel::parse_mask(&self.query);
        self.indices.clear();
        self.hidden_planned = 0;
        for (index, row) in actions.iter().enumerate() {
            let name = row.name.to_lowercase();
            let matches = if self.masks {
                let has_includes = terms.iter().any(|(_, exclude)| !exclude);
                (!has_includes
                    || terms.iter().any(|(pattern, exclude)| {
                        !exclude && crate::panel::glob_match(pattern, &name)
                    }))
                    && !terms.iter().any(|(pattern, exclude)| {
                        *exclude && crate::panel::glob_match(pattern, &name)
                    })
            } else {
                words.iter().all(|word| name.contains(word))
            };
            if valid && self.scope.accepts(row) && matches {
                self.indices.push(index);
            } else if row.direction != SyncDirection::Skip {
                self.hidden_planned += 1;
            }
        }
        let mut ranked: Vec<_> = self
            .indices
            .iter()
            .map(|&index| (index, actions[index].name.to_lowercase()))
            .collect();
        ranked.sort_by(|(a, an), (b, bn)| {
            let primary = match self.sort {
                Sort::PlanOrder => a.cmp(b),
                Sort::Name => crate::natural_sort::compare(an, bn),
                Sort::Status => status_rank(&actions[*a]).cmp(&status_rank(&actions[*b])),
                Sort::Direction => direction_rank(actions[*a].direction)
                    .cmp(&direction_rank(actions[*b].direction)),
                Sort::SourceSize => {
                    let a = actions[*a].planned_file_bytes();
                    let b = actions[*b].planned_file_bytes();
                    let unknown_order = a.is_none().cmp(&b.is_none());
                    if unknown_order != std::cmp::Ordering::Equal {
                        return unknown_order;
                    }
                    a.cmp(&b)
                }
            };
            let primary = if self.descending {
                primary.reverse()
            } else {
                primary
            };
            primary
                .then_with(|| crate::natural_sort::compare(an, bn))
                .then_with(|| actions[*a].name.cmp(&actions[*b].name))
                .then_with(|| a.cmp(b))
        });
        self.indices = ranked.into_iter().map(|(index, _)| index).collect();
        self.key = Some(Key {
            query: self.query.clone(),
            masks: self.masks,
            scope: self.scope,
            sort: self.sort,
            descending: self.descending,
            actions: actions.to_vec(),
        });
        true
    }
    /// Capture targets once, then edit them. Rows leaving Planned/Skipped scope
    /// during the operation cannot cause subsequent original rows to be missed.
    pub fn edit_shown(
        &mut self,
        actions: &mut [SyncAction],
        policy: crate::sync::SyncPolicy,
        edit: Edit,
    ) -> usize {
        self.key = None;
        self.refresh(actions);
        let mut changed = 0;
        for &index in &self.indices {
            let row = &mut actions[index];
            let target = match edit {
                Edit::Skip => SyncDirection::Skip,
                Edit::Defaults => row.default_direction(policy),
                Edit::Reverse => {
                    if matches!(
                        row.status,
                        SyncStatus::DirectoryPair
                            | SyncStatus::TypeConflict
                            | SyncStatus::CaseConflict
                    ) {
                        continue;
                    }
                    match row.direction {
                        SyncDirection::ToLeft => SyncDirection::ToRight,
                        SyncDirection::ToRight => SyncDirection::ToLeft,
                        SyncDirection::Skip => continue,
                    }
                }
            };
            if row.direction != target && row.allows_under(target, policy) {
                row.direction = target;
                changed += 1;
            }
        }
        self.refresh(actions);
        changed
    }
    pub fn show(&mut self, ui: &mut egui::Ui, actions: &[SyncAction]) {
        ui.horizontal_wrapped(|ui| {
            ui.label("Find plan rows");
            let search = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .desired_width(180.0)
                    .char_limit(129)
                    .hint_text(if self.masks { "*.jpg;*.png;!thumb*" } else { "Name contains all words" }),
            );
            let masks = ui.checkbox(&mut self.masks, "Name masks")
                .on_hover_text("Whole-name * and ? masks, separated by commas or semicolons. Includes are OR; !exclusions win. Case insensitive. View only; use Skip shown to exclude matching actions.");
            #[cfg(any(test, feature = "visual-qa"))]
            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("sync-review", "masks")), masks.rect));
            #[cfg(not(any(test, feature = "visual-qa")))]
            let _ = masks;
            let reset = ui.button("Reset view");
            if reset.clicked() {
                self.query.clear();
                self.masks = false;
                self.scope = Scope::All;
                self.sort = Sort::PlanOrder;
                self.descending = false;
            }
            #[cfg(any(test, feature = "visual-qa"))]
            ui.ctx().data_mut(|data| {
                data.insert_temp(egui::Id::new(("sync-review", "query")), search.rect);
                data.insert_temp(egui::Id::new(("sync-review", "reset")), reset.rect);
            });
            #[cfg(not(any(test, feature = "visual-qa")))]
            let _ = search;
        });
        ui.horizontal_wrapped(|ui| {
            for scope in Scope::ALL {
                if matches!(
                    scope,
                    Scope::SameContents | Scope::DifferentContents | Scope::UnverifiedContents
                ) && !actions
                    .iter()
                    .any(|a| a.content != crate::sync_content::Comparison::Unchecked)
                {
                    continue;
                }
                let response = ui.selectable_value(&mut self.scope, scope, scope.label());
                #[cfg(any(test, feature = "visual-qa"))]
                ui.ctx().data_mut(|data| {
                    data.insert_temp(egui::Id::new(("sync-review", scope.label())), response.rect)
                });
                #[cfg(not(any(test, feature = "visual-qa")))]
                let _ = response;
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Sort rows");
            for sort in Sort::ALL {
                let response=ui.selectable_value(&mut self.sort,sort,sort.label()).on_hover_text(match sort {Sort::Status=>"Conflicts, one-sided rows, newer files, folder pairs, then metadata matches. Names break ties.",Sort::Direction=>"To left, to right, then skipped. Names break ties.",Sort::SourceSize=>"Order by the planned source file size. Rows without a source file size stay last.",_=>"Changes the review order only; the original plan stays unchanged."});
                #[cfg(any(test,feature="visual-qa"))]
                ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new(("sync-sort",sort.key())),response.rect));
                #[cfg(not(any(test,feature="visual-qa")))]
                let _=response;
            }
            let descending=ui.checkbox(&mut self.descending,"Descending");
            #[cfg(any(test,feature="visual-qa"))]
            ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new(("sync-sort","descending")),descending.rect));
            #[cfg(not(any(test,feature="visual-qa")))]
            let _=descending;
        });
        self.refresh(actions);
        ui.small(format!(
            "{} / {} rows shown · {} hidden planned actions",
            self.indices.len(),
            actions.len(),
            self.hidden_planned
        ));
        ui.small("View filter only: Sync and All direction buttons include hidden rows.");
        if self.query.chars().take(129).count() > 128 {
            ui.colored_label(
                ui.visuals().error_fg_color,
                "Use at most 128 search characters",
            );
        } else if self.indices.is_empty() && !actions.is_empty() {
            ui.small("No matching rows. Reset view to show the full plan.");
        }
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn sync_filter_undo_restores_only_still_skipped_rows_and_is_consumed_once() {
        use crate::sync::{
            SyncDirection::{Skip, ToLeft, ToRight},
            SyncPolicy, SyncStatus, test_action,
        };
        let mut actions = [
            test_action("a", SyncStatus::LeftNewer, ToRight),
            test_action("b", SyncStatus::RightNewer, ToLeft),
            test_action("c", SyncStatus::Identical, Skip),
        ];
        let mut review = super::Review::default();
        assert_eq!(review.skip_filtered_copies(&mut actions, &[0, 1, 2]), 2);
        assert_eq!(review.skip_filtered_copies(&mut actions, &[2]), 0);
        actions[0].direction = ToLeft;
        assert_eq!(review.undo_filter(&mut actions, SyncPolicy::TwoWay), 1);
        assert_eq!(
            actions.each_ref().map(|action| action.direction),
            [ToLeft, ToLeft, Skip]
        );
        assert!(!review.has_filter_undo());
        assert!(review.has_filter_redo());
        assert_eq!(review.redo_filter(&mut actions), 1);
        assert_eq!(
            actions.each_ref().map(|action| action.direction),
            [ToLeft, Skip, Skip]
        );
        assert_eq!(review.skip_filtered_copies(&mut actions, &[0]), 1);
        assert_eq!(review.undo_filter(&mut actions, SyncPolicy::TwoWay), 1);
        assert_eq!(review.undo_filter(&mut actions, SyncPolicy::TwoWay), 1);
        assert_eq!(review.skip_filtered_copies(&mut actions, &[0]), 1);
        assert!(!review.has_filter_redo());
        review.clear_filter_history();
        assert!(!review.has_filter_undo());
    }

    use super::*;
    fn rows() -> Vec<SyncAction> {
        use crate::sync::test_action;
        vec![
            test_action("text.txt", SyncStatus::Identical, SyncDirection::Skip),
            test_action(
                "Архив FINAL.zip",
                SyncStatus::LeftOnly,
                SyncDirection::ToRight,
            ),
            test_action("collision", SyncStatus::TypeConflict, SyncDirection::Skip),
            test_action("other.zip", SyncStatus::RightOnly, SyncDirection::ToLeft),
            test_action("folder", SyncStatus::DirectoryPair, SyncDirection::Skip),
        ]
    }
    #[test]
    fn name_masks_preserve_plan_until_explicit_shown_edit_and_cache_mode_changes() {
        let mut actions = rows();
        let original = actions.clone();
        let mut view = Review {
            query: "*.ZIP;!other*".into(),
            masks: true,
            ..Default::default()
        };
        assert!(view.refresh(&actions));
        assert_eq!(view.indices, vec![1]);
        assert_eq!(actions, original);
        assert_eq!(view.hidden_planned, 1);
        assert!(!view.refresh(&actions));
        view.masks = false;
        assert!(view.refresh(&actions));
        assert!(view.indices.is_empty());
        view.masks = true;
        assert_eq!(
            view.edit_shown(&mut actions, crate::sync::SyncPolicy::TwoWay, Edit::Skip),
            1
        );
        assert_eq!(actions[1].direction, SyncDirection::Skip);
        for i in [0, 2, 3, 4] {
            assert_eq!(actions[i], original[i]);
        }
        view.query = "!*.zip".into();
        view.refresh(&actions);
        assert_eq!(view.indices, vec![0, 2, 4]);
        view.query = "*.txt;oth?r.zip".into();
        view.refresh(&actions);
        assert_eq!(view.indices, vec![0, 3]);
        view.query.clear();
        view.refresh(&actions);
        assert_eq!(view.indices.len(), actions.len());
    }
    #[test]
    fn content_scopes_and_defaults_distinguish_verified_rows_from_metadata_and_unknowns() {
        use crate::sync::{SyncPolicy, test_action};
        use crate::sync_content::Comparison;
        let mut rows = vec![
            test_action("meta", SyncStatus::Identical, SyncDirection::Skip),
            test_action("different", SyncStatus::Identical, SyncDirection::Skip),
            test_action("equal", SyncStatus::LeftNewer, SyncDirection::ToRight),
            test_action("unknown", SyncStatus::Identical, SyncDirection::Skip),
            test_action("only", SyncStatus::LeftOnly, SyncDirection::ToRight),
        ];
        rows[1].set_content(Comparison::Different, SyncPolicy::TwoWay);
        rows[2].set_content(Comparison::Equal, SyncPolicy::TwoWay);
        rows[3].set_content(
            Comparison::Unavailable("unreadable".into()),
            SyncPolicy::TwoWay,
        );
        let mut review = Review::default();
        for (scope, expected) in [
            (Scope::MatchingMetadata, vec![0]),
            (Scope::SameContents, vec![2]),
            (Scope::DifferentContents, vec![1]),
            (Scope::UnverifiedContents, vec![3]),
            (Scope::Conflicts, vec![1, 3]),
        ] {
            review.scope = scope;
            review.refresh(&rows);
            assert_eq!(review.indices, expected);
        }
        review.scope = Scope::All;
        review.sort = Sort::Status;
        review.refresh(&rows);
        assert_eq!(review.indices, vec![3, 1, 4, 0, 2]);
        rows[2].direction = SyncDirection::ToRight;
        review.scope = Scope::SameContents;
        review.refresh(&rows);
        review.edit_shown(&mut rows, SyncPolicy::TwoWay, Edit::Defaults);
        assert_eq!(rows[2].direction, SyncDirection::Skip);
    }

    #[test]
    fn sort_is_natural_stable_and_cached_without_reordering_the_plan() {
        use crate::sync::test_action;
        let actions = vec![
            test_action("file10", SyncStatus::LeftOnly, SyncDirection::ToRight),
            test_action("file2", SyncStatus::LeftOnly, SyncDirection::ToRight),
            test_action("FILE2", SyncStatus::LeftOnly, SyncDirection::ToRight),
        ];
        let original = actions.clone();
        let mut view = Review {
            sort: Sort::Name,
            ..Default::default()
        };
        assert!(view.refresh(&actions));
        assert_eq!(view.indices, [2, 1, 0]);
        assert!(!view.refresh(&actions));
        view.descending = true;
        assert!(view.refresh(&actions));
        assert_eq!(view.indices, [0, 2, 1]);
        view.sort = Sort::PlanOrder;
        assert!(view.refresh(&actions));
        assert_eq!(view.indices, [2, 1, 0]);
        view.descending = false;
        view.refresh(&actions);
        assert_eq!(view.indices, [0, 1, 2]);
        assert_eq!(actions, original);
    }
    #[test]
    fn status_direction_sort_and_sorted_shown_edits_keep_original_targets() {
        use crate::sync::{SyncPolicy, test_action};
        let mut actions = vec![
            test_action("z10", SyncStatus::Identical, SyncDirection::Skip),
            test_action("z2", SyncStatus::LeftOnly, SyncDirection::ToRight),
            test_action("A", SyncStatus::TypeConflict, SyncDirection::Skip),
            test_action("hidden", SyncStatus::RightOnly, SyncDirection::ToLeft),
        ];
        let hidden = actions[3].clone();
        let mut view = Review {
            sort: Sort::Status,
            ..Default::default()
        };
        view.refresh(&actions);
        assert_eq!(view.indices, [2, 1, 3, 0]);
        view.sort = Sort::Direction;
        view.refresh(&actions);
        assert_eq!(view.indices, [3, 1, 2, 0]);
        view.query = "z".into();
        view.sort = Sort::Name;
        view.descending = true;
        view.refresh(&actions);
        assert_eq!(view.indices, [0, 1]);
        assert_eq!(
            view.edit_shown(&mut actions, SyncPolicy::TwoWay, Edit::Defaults),
            0
        );
        view.scope = Scope::Planned;
        assert_eq!(
            view.edit_shown(&mut actions, SyncPolicy::TwoWay, Edit::Skip),
            1
        );
        assert!(view.indices.is_empty());
        assert_eq!(actions[3], hidden);
        view.query.clear();
        view.scope = Scope::All;
        view.sort = Sort::Direction;
        view.descending = false;
        assert!(view.refresh(&actions));
        assert_eq!(view.indices, [3, 2, 1, 0]);
    }

    #[test]
    fn shown_edits_capture_targets_before_scope_changes_and_never_edit_hidden_rows() {
        use crate::sync::{SyncPolicy, test_action};
        let mut actions = vec![
            test_action("visible one", SyncStatus::LeftNewer, SyncDirection::ToRight),
            test_action("visible two", SyncStatus::RightNewer, SyncDirection::ToLeft),
            test_action(
                "visible conflict",
                SyncStatus::Differing,
                SyncDirection::ToRight,
            ),
            test_action("hidden", SyncStatus::LeftNewer, SyncDirection::ToRight),
        ];
        let original = actions.clone();
        let mut view = Review {
            query: "visible".into(),
            scope: Scope::Planned,
            ..Default::default()
        };
        assert_eq!(
            view.edit_shown(&mut actions, SyncPolicy::TwoWay, Edit::Skip),
            3
        );
        assert!(view.indices.is_empty());
        assert_eq!(actions[3], original[3]);
        view.scope = Scope::Skipped;
        assert_eq!(
            view.edit_shown(&mut actions, SyncPolicy::TwoWay, Edit::Defaults),
            2
        );
        assert_eq!(view.indices, [2]);
        view.scope = Scope::All;
        view.refresh(&actions);
        // The editor derives targets again instead of trusting public cached IDs.
        view.indices = vec![3];
        assert_eq!(
            view.edit_shown(&mut actions, SyncPolicy::TwoWay, Edit::Reverse),
            2
        );
        assert_eq!(actions[0].direction, SyncDirection::ToLeft);
        assert_eq!(actions[1].direction, SyncDirection::ToRight);
        assert_eq!(actions[2].direction, SyncDirection::Skip);
        assert_eq!(actions[3], original[3]);
        for (before, after) in original.iter().zip(&actions) {
            let mut expected = before.clone();
            expected.direction = after.direction;
            assert_eq!(*after, expected);
        }
        view.query = "missing".into();
        let before = actions.clone();
        assert_eq!(
            view.edit_shown(&mut actions, SyncPolicy::TwoWay, Edit::Skip),
            0
        );
        assert_eq!(actions, before);
    }

    #[test]
    fn reverse_requires_actual_opposite_source_and_defaults_follow_each_policy_without_rechecking_files()
     {
        use crate::sync::{SyncPolicy, test_action};
        let temp = crate::testutil::TempDir::new();
        let path = temp.file("one-sided", "data");
        let entry =
            crate::panel::FileEntry::from_meta(path.clone(), &std::fs::metadata(path).unwrap())
                .unwrap();
        let mut actions = crate::sync::sync_diff(&[entry], &[], SyncPolicy::TwoWay);
        let original = actions.clone();
        let mut view = Review::default();
        assert_eq!(
            view.edit_shown(&mut actions, SyncPolicy::TwoWay, Edit::Reverse),
            0
        );
        assert_eq!(actions, original);
        actions.extend([
            test_action(
                "case conflict",
                SyncStatus::CaseConflict,
                SyncDirection::ToRight,
            ),
            test_action(
                "type conflict",
                SyncStatus::TypeConflict,
                SyncDirection::ToRight,
            ),
            test_action(
                "folder pair",
                SyncStatus::DirectoryPair,
                SyncDirection::Skip,
            ),
        ]);
        let before = actions.clone();
        assert_eq!(
            view.edit_shown(&mut actions, SyncPolicy::TwoWay, Edit::Reverse),
            0
        );
        assert_eq!(actions, before);
        for policy in [
            SyncPolicy::TwoWay,
            SyncPolicy::MirrorLeftToRight,
            SyncPolicy::MirrorRightToLeft,
        ] {
            let mut pairs = vec![
                test_action("left-newer", SyncStatus::LeftNewer, SyncDirection::Skip),
                test_action("right-newer", SyncStatus::RightNewer, SyncDirection::Skip),
                test_action("differing", SyncStatus::Differing, SyncDirection::ToRight),
                test_action("matching", SyncStatus::Identical, SyncDirection::ToLeft),
            ];
            view.edit_shown(&mut pairs, policy, Edit::Defaults);
            for row in pairs {
                assert_eq!(
                    row.direction,
                    crate::sync::default_direction(row.status, policy)
                );
            }
        }
        assert_eq!(
            std::fs::read_to_string(temp.path().join("one-sided")).unwrap(),
            "data"
        );
    }

    #[test]
    fn query_projection_keeps_original_ids_and_counts_hidden_planned_without_mutating_plan() {
        let mut actions = rows();
        let original = actions.clone();
        let mut view = Review {
            query: "FINAL АРХИВ".into(),
            scope: Scope::Planned,
            ..Default::default()
        };
        assert!(view.refresh(&actions));
        assert_eq!(view.indices, [1]);
        assert_eq!(view.hidden_planned, 1);
        assert_eq!(actions, original);
        assert!(!view.refresh(&actions));
        actions[view.indices[0]].direction = SyncDirection::Skip;
        assert!(view.refresh(&actions));
        assert!(view.indices.is_empty());
        assert_eq!(actions[3], original[3]);
        assert_eq!(view.hidden_planned, 1);
        view.scope = Scope::Skipped;
        view.refresh(&actions);
        assert_eq!(view.indices, [1]);
        view.query = "x".repeat(129);
        view.refresh(&actions);
        assert!(view.indices.is_empty());
        assert_eq!(view.hidden_planned, 1);
        view.query.clear();
        view.scope = Scope::All;
        view.refresh(&actions);
        assert_eq!(view.indices, [0, 1, 2, 3, 4]);
        assert_eq!(view.hidden_planned, 0);
    }
    #[test]
    fn scopes_distinguish_metadata_matches_conflicts_and_uncompared_directories() {
        let actions = rows();
        let mut view = Review::default();
        for (scope, expected) in [
            (Scope::All, vec![0, 1, 2, 3, 4]),
            (Scope::Planned, vec![1, 3]),
            (Scope::Skipped, vec![0, 2, 4]),
            (Scope::Conflicts, vec![2]),
            (Scope::OneSided, vec![1, 3]),
            (Scope::PairedFiles, vec![0]),
            (Scope::MatchingMetadata, vec![0]),
            (Scope::Folders, vec![4]),
        ] {
            view.scope = scope;
            view.refresh(&actions);
            assert_eq!(view.indices, expected);
        }
        let mut changed = actions.clone();
        changed[0].status = SyncStatus::Differing;
        view.scope = Scope::Conflicts;
        assert!(view.refresh(&changed));
        assert_eq!(view.indices, [0, 2]);
        changed.swap(0, 2);
        assert!(view.refresh(&changed));
        assert_eq!(view.indices, [0, 2]);
    }
}
