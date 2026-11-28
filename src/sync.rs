//! Pure directory-synchronisation planning: given the two panels' entry lists
//! and a policy, compute a per-row plan of what to copy and in which direction.
//! No I/O and no UI, so the whole diff is unit-tested on fabricated entries.
//! Names are matched case-insensitively, matching the default macOS FS.

use crate::panel::FileEntry;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// How to reconcile the two panels.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum SyncPolicy {
    /// Make the right side match the left: copy left's new/changed files over,
    /// leave right-only files alone (copy-only, never deletes).
    MirrorLeftToRight,
    /// Make the left side match the right.
    MirrorRightToLeft,
    /// Each side receives the other's newer or unique files; genuine
    /// same-time-different-size conflicts are left for the user to resolve.
    TwoWay,
    ExistingLeftToRight,
    ExistingRightToLeft,
    MissingLeftToRight,
    MissingRightToLeft,
    NewerLeftToRight,
    NewerRightToLeft,
}

/// How an entry on one side relates to the same-named entry on the other.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SyncStatus {
    /// Present only on the left.
    LeftOnly,
    /// Present only on the right.
    RightOnly,
    /// Present both sides; the left copy is newer (by mtime).
    LeftNewer,
    /// Present both sides; the right copy is newer (by mtime).
    RightNewer,
    /// Present both sides, different size but equal/unknown mtime.
    Differing,
    /// Present both sides with identical size and known, equal mtime (within
    /// [`crate::compare::MTIME_TOLERANCE`]).
    Identical,
    /// Same-named directories exist on both sides, but this shallow plan has
    /// not compared their recursive contents.
    DirectoryPair,
    /// The same name is a file on one side and a directory on the other.
    TypeConflict,
    /// Multiple entries fold to the same case-insensitive name, so choosing a
    /// source by display name would be ambiguous on a case-sensitive volume.
    CaseConflict,
}

/// Which way a row's file should flow when the plan is applied.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SyncDirection {
    ToLeft,
    ToRight,
    Skip,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct DirectionTotals {
    pub known_file_bytes: u128,
    pub unmeasured_entries: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CopyTotals {
    pub to_left: DirectionTotals,
    pub to_right: DirectionTotals,
}

impl CopyTotals {
    pub fn record(&mut self, row: &SyncAction) {
        let totals = match row.direction {
            SyncDirection::ToLeft => &mut self.to_left,
            SyncDirection::ToRight => &mut self.to_right,
            SyncDirection::Skip => return,
        };
        if let Some(bytes) = row.planned_file_bytes() {
            totals.known_file_bytes += u128::from(bytes);
        } else {
            totals.unmeasured_entries += 1;
        }
    }

    pub fn from_rows<'a>(rows: impl IntoIterator<Item = &'a SyncAction>) -> Self {
        let mut totals = Self::default();
        for row in rows {
            totals.record(row);
        }
        totals
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SyncAction {
    pub content: crate::sync_content::Comparison,
    /// Display name (original case from whichever side holds the file).
    pub name: String,
    pub status: SyncStatus,
    /// The default direction for this status under the policy; the UI may flip
    /// it per row before applying.
    pub direction: SyncDirection,
    left_path: Option<PathBuf>,
    right_path: Option<PathBuf>,
    file_bytes: [Option<u64>; 2],
    modified: [Option<std::time::SystemTime>; 2],
    directories: [bool; 2],
    /// Size and modified text of each side, for a pair of files, so a row
    /// can show what differs before the user picks a direction.
    sides: Option<[SideFacts; 2]>,
}

/// One side of a paired file row, as the panels display it.
#[derive(Clone, PartialEq, Eq, Debug)]
struct SideFacts {
    bytes: u64,
    size: String,
    modified: String,
}

impl SideFacts {
    fn of(entry: &FileEntry) -> Self {
        Self {
            bytes: entry.size,
            size: entry.size_str.clone(),
            modified: entry.modified_str.clone(),
        }
    }
}

impl SyncAction {
    pub fn matching(&self) -> bool {
        matches!(self.content, crate::sync_content::Comparison::Equal)
            || (self.content == crate::sync_content::Comparison::Unchecked
                && self.status == SyncStatus::Identical)
    }
    pub fn default_direction(&self, policy: SyncPolicy) -> SyncDirection {
        if matches!(
            self.content,
            crate::sync_content::Comparison::Equal
                | crate::sync_content::Comparison::Unavailable(_)
        ) {
            SyncDirection::Skip
        } else {
            let direction = default_direction(self.status, policy);
            if self.allows_under(direction, policy) {
                direction
            } else {
                SyncDirection::Skip
            }
        }
    }
    pub fn set_content(&mut self, content: crate::sync_content::Comparison, policy: SyncPolicy) {
        if content == crate::sync_content::Comparison::Different
            && self.status == SyncStatus::Identical
        {
            self.status = SyncStatus::Differing;
        }
        self.content = content;
        self.direction = self.default_direction(policy);
    }
    pub fn side_paths(&self) -> [Option<&Path>; 2] {
        [self.left_path.as_deref(), self.right_path.as_deref()]
    }
    /// "Left: 12 KB, <date> · Right: 15 KB, <date>" for a pair of files;
    /// `None` for one-sided rows and folders.
    pub fn comparison_text(&self) -> Option<String> {
        let [left, right] = self.sides.as_ref()?;
        Some(format!(
            "Left: {}, {} \u{b7} Right: {}, {}",
            left.size, left.modified, right.size, right.modified
        ))
    }

    pub fn paired_file_paths(&self) -> Option<(&Path, &Path)> {
        self.sides.as_ref()?;
        self.left_path.as_deref().zip(self.right_path.as_deref())
    }

    pub fn metadata_changes(&self) -> (Option<bool>, Option<bool>) {
        let Some([left, right]) = &self.sides else {
            return (None, None);
        };
        let modified = self.modified[0]
            .zip(self.modified[1])
            .map(|(a, b)| !crate::compare::mtimes_match(Some(a), Some(b)));
        (Some(left.bytes != right.bytes), modified)
    }

    /// Whether this row has a stable source for `direction`.
    pub fn allows(&self, direction: SyncDirection) -> bool {
        if self.content.error().is_some() {
            return direction == SyncDirection::Skip;
        }
        if matches!(
            self.status,
            SyncStatus::DirectoryPair | SyncStatus::TypeConflict
        ) {
            return direction == SyncDirection::Skip;
        }
        match direction {
            SyncDirection::ToLeft => self.right_path.is_some(),
            SyncDirection::ToRight => self.left_path.is_some(),
            SyncDirection::Skip => true,
        }
    }

    pub fn allows_under(&self, direction: SyncDirection, policy: SyncPolicy) -> bool {
        use SyncDirection::{Skip, ToLeft, ToRight};
        let same_filename = || {
            self.left_path
                .as_ref()
                .zip(self.right_path.as_ref())
                .is_some_and(|(left, right)| {
                    left.file_name().is_some() && left.file_name() == right.file_name()
                })
        };
        let allowed = match policy {
            SyncPolicy::ExistingLeftToRight => direction == ToRight && same_filename(),
            SyncPolicy::ExistingRightToLeft => direction == ToLeft && same_filename(),
            SyncPolicy::MissingLeftToRight => {
                direction == ToRight
                    && self.status == SyncStatus::LeftOnly
                    && self.right_path.is_none()
            }
            SyncPolicy::MissingRightToLeft => {
                direction == ToLeft
                    && self.status == SyncStatus::RightOnly
                    && self.left_path.is_none()
            }
            SyncPolicy::NewerLeftToRight => {
                direction == ToRight
                    && (self.status == SyncStatus::LeftOnly
                        || (self.status == SyncStatus::LeftNewer && same_filename()))
            }
            SyncPolicy::NewerRightToLeft => {
                direction == ToLeft
                    && (self.status == SyncStatus::RightOnly
                        || (self.status == SyncStatus::RightNewer && same_filename()))
            }
            _ => true,
        };
        direction == Skip || (allowed && self.allows(direction))
    }

    pub fn planned_file_bytes(&self) -> Option<u64> {
        match self.direction {
            SyncDirection::ToLeft => self.file_bytes[1],
            SyncDirection::ToRight => self.file_bytes[0],
            SyncDirection::Skip => None,
        }
    }

    pub fn planned_source_modified(&self) -> Option<std::time::SystemTime> {
        match self.direction {
            SyncDirection::ToLeft => self.modified[1],
            SyncDirection::ToRight => self.modified[0],
            SyncDirection::Skip => None,
        }
    }

    pub fn source_is_directory(&self) -> bool {
        match self.direction {
            SyncDirection::ToLeft => self.directories[1],
            SyncDirection::ToRight => self.directories[0],
            SyncDirection::Skip => false,
        }
    }

    /// Stable source path for the row's currently selected direction.
    pub fn source_path(&self) -> Option<&Path> {
        match self.direction {
            SyncDirection::ToLeft => self.right_path.as_deref(),
            SyncDirection::ToRight => self.left_path.as_deref(),
            SyncDirection::Skip => None,
        }
    }
}

#[cfg(test)]
pub fn test_action(name: &str, status: SyncStatus, direction: SyncDirection) -> SyncAction {
    SyncAction {
        content: Default::default(),
        name: name.to_string(),
        status,
        direction,
        left_path: Some(PathBuf::from(format!("/left/{name}"))),
        right_path: Some(PathBuf::from(format!("/right/{name}"))),
        file_bytes: [None; 2],
        modified: [None; 2],
        directories: [false; 2],
        sides: None,
    }
}

/// Compare two same-named entries by size and mtime. Mtimes within
/// [`crate::compare::MTIME_TOLERANCE`] count as equal so copies on coarse-time
/// filesystems (FAT, exFAT, SMB) are not recopied on every run, and an unknown
/// mtime never proves two same-size files identical.
pub fn compare(left: &FileEntry, right: &FileEntry) -> SyncStatus {
    use crate::compare::{mtime_newer, mtimes_match};
    if left.is_dir != right.is_dir {
        return SyncStatus::TypeConflict;
    }
    if left.is_dir {
        return SyncStatus::DirectoryPair;
    }
    if left.size == right.size && mtimes_match(left.modified, right.modified) {
        return SyncStatus::Identical;
    }
    if mtime_newer(left.modified, right.modified) {
        SyncStatus::LeftNewer
    } else if mtime_newer(right.modified, left.modified) {
        SyncStatus::RightNewer
    } else {
        // Equal or unknown mtime but the sizes (or contents) may differ.
        SyncStatus::Differing
    }
}

/// The default direction for `status` under `policy`. Mirrors force the target
/// side to match the source (even overwriting a newer target); two-way moves
/// each newer/unique file toward the side that lacks it and skips ambiguous
/// same-time conflicts.
pub const fn default_direction(status: SyncStatus, policy: SyncPolicy) -> SyncDirection {
    use SyncDirection::{Skip, ToLeft, ToRight};
    use SyncStatus::*;
    match policy {
        SyncPolicy::MirrorLeftToRight => match status {
            LeftOnly | LeftNewer | RightNewer | Differing => ToRight,
            RightOnly | Identical | DirectoryPair | TypeConflict | CaseConflict => Skip,
        },
        SyncPolicy::MirrorRightToLeft => match status {
            RightOnly | RightNewer | LeftNewer | Differing => ToLeft,
            LeftOnly | Identical | DirectoryPair | TypeConflict | CaseConflict => Skip,
        },
        SyncPolicy::ExistingLeftToRight => match status {
            LeftNewer | RightNewer | Differing => ToRight,
            _ => Skip,
        },
        SyncPolicy::ExistingRightToLeft => match status {
            LeftNewer | RightNewer | Differing => ToLeft,
            _ => Skip,
        },
        SyncPolicy::MissingLeftToRight if matches!(status, LeftOnly) => ToRight,
        SyncPolicy::MissingRightToLeft if matches!(status, RightOnly) => ToLeft,
        SyncPolicy::MissingLeftToRight | SyncPolicy::MissingRightToLeft => Skip,
        SyncPolicy::NewerLeftToRight if matches!(status, LeftOnly | LeftNewer) => ToRight,
        SyncPolicy::NewerRightToLeft if matches!(status, RightOnly | RightNewer) => ToLeft,
        SyncPolicy::NewerLeftToRight | SyncPolicy::NewerRightToLeft => Skip,
        SyncPolicy::TwoWay => match status {
            LeftOnly | LeftNewer => ToRight,
            RightOnly | RightNewer => ToLeft,
            Differing | Identical | DirectoryPair | TypeConflict | CaseConflict => Skip,
        },
    }
}

/// Build the synchronisation plan between the two panels' entry lists. Left
/// entries are walked first (stable order), then right-only entries.
pub fn sync_diff(left: &[FileEntry], right: &[FileEntry], policy: SyncPolicy) -> Vec<SyncAction> {
    let mut left_counts: HashMap<&str, usize> = HashMap::new();
    for entry in left {
        *left_counts.entry(entry.name_lower.as_str()).or_default() += 1;
    }
    // Right indices by exact and by folded name, ascending, so each left entry
    // finds its partner by hash lookup instead of rescanning `right` (20k-entry
    // folders made that quadratic on the UI thread). Taking the first unused
    // index keeps the order the old linear scan matched in.
    let mut right_exact: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut right_folded: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, entry) in right.iter().enumerate() {
        right_exact.entry(entry.name.as_str()).or_default().push(i);
        right_folded
            .entry(entry.name_lower.as_str())
            .or_default()
            .push(i);
    }
    let right_counts: HashMap<&str, usize> =
        right_folded.iter().map(|(k, v)| (*k, v.len())).collect();

    let mut actions = Vec::with_capacity(left.len() + right.len());
    let mut used_right = vec![false; right.len()];
    let first_unused = |candidates: Option<&Vec<usize>>, used: &[bool]| {
        candidates.and_then(|v| v.iter().copied().find(|&i| !used[i]))
    };

    let is_symlink = |entry: &FileEntry| {
        entry.symlink.is_some()
            || matches!(&entry.identity,
            crate::panel::ListingIdentity::Captured(identity)
                if identity.kind == Some(crate::path_identity::PathKind::Symlink))
    };
    let file_bytes =
        |entry: &FileEntry| (!entry.is_dir && !is_symlink(entry)).then_some(entry.size);
    let is_directory = |entry: &FileEntry| entry.is_dir && !is_symlink(entry);
    for l in left {
        let exact = first_unused(right_exact.get(l.name.as_str()), &used_right);
        let unique_fold = left_counts.get(l.name_lower.as_str()) == Some(&1)
            && right_counts.get(l.name_lower.as_str()) == Some(&1);
        let matched = exact.or_else(|| {
            if !unique_fold {
                return None;
            }
            first_unused(right_folded.get(l.name_lower.as_str()), &used_right)
        });

        let ambiguous = left_counts.get(l.name_lower.as_str()).copied().unwrap_or(0) > 1
            || right_counts
                .get(l.name_lower.as_str())
                .copied()
                .unwrap_or(0)
                > 1;
        let (status, right_path, sides) = match matched {
            Some(i) => {
                used_right[i] = true;
                let r = &right[i];
                let sides = (!l.is_dir && !r.is_dir).then(|| [SideFacts::of(l), SideFacts::of(r)]);
                (compare(l, r), Some(r.path.clone()), sides)
            }
            None if ambiguous => (SyncStatus::CaseConflict, None, None),
            None => (SyncStatus::LeftOnly, None, None),
        };
        let mut action = SyncAction {
            content: Default::default(),
            name: l.name.clone(),
            status,
            direction: SyncDirection::Skip,
            left_path: Some(l.path.clone()),
            right_path,
            file_bytes: [
                file_bytes(l),
                matched.and_then(|index| file_bytes(&right[index])),
            ],
            modified: [l.modified, matched.and_then(|index| right[index].modified)],
            directories: [
                is_directory(l),
                matched.is_some_and(|index| is_directory(&right[index])),
            ],
            sides,
        };
        action.direction = action.default_direction(policy);
        actions.push(action);
    }

    for (i, r) in right.iter().enumerate() {
        if used_right[i] {
            continue;
        }
        let ambiguous = left_counts.get(r.name_lower.as_str()).copied().unwrap_or(0) > 1
            || right_counts
                .get(r.name_lower.as_str())
                .copied()
                .unwrap_or(0)
                > 1;
        let status = if ambiguous {
            SyncStatus::CaseConflict
        } else {
            SyncStatus::RightOnly
        };
        actions.push(SyncAction {
            content: Default::default(),
            name: r.name.clone(),
            status,
            direction: default_direction(status, policy),
            left_path: None,
            right_path: Some(r.path.clone()),
            file_bytes: [None, file_bytes(r)],
            modified: [None, r.modified],
            directories: [false, is_directory(r)],
            sides: None,
        });
    }

    actions
}

/// How the active panel's entries relate to the other panel, as index sets
/// into the active list. Drives "select only-here / differing / identical".
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct PaneRelation {
    /// Present here but not in the other panel (no same-named entry there).
    pub only_here: Vec<usize>,
    /// Present in both with identical size and mtime.
    pub identical: Vec<usize>,
    /// Present in both but differing in size or mtime.
    pub differing: Vec<usize>,
    /// Same-named directories whose recursive contents are not part of this
    /// shallow relation.
    pub directories: Vec<usize>,
}

/// Classify each `active` entry against `other`, reusing [`compare`] for the
/// size/mtime test so the relation stays consistent with the sync diff. Names
/// pair exactly first and case-insensitively only when the folded name is
/// unique in `other`, so `Readme` and `README` are never compared against an
/// arbitrary one of the pair. Pure; indices point into `active`.
pub fn pane_relation(active: &[FileEntry], other: &[FileEntry]) -> PaneRelation {
    let exact: HashMap<&str, &FileEntry> = other.iter().map(|e| (e.name.as_str(), e)).collect();
    let mut folded: HashMap<&str, Option<&FileEntry>> = HashMap::new();
    for e in other {
        folded
            .entry(e.name_lower.as_str())
            .and_modify(|slot| *slot = None)
            .or_insert(Some(e));
    }
    let mut rel = PaneRelation::default();
    for (i, a) in active.iter().enumerate() {
        let paired = exact
            .get(a.name.as_str())
            .copied()
            .or_else(|| folded.get(a.name_lower.as_str()).copied().flatten());
        match paired {
            None => rel.only_here.push(i),
            Some(o) => match compare(a, o) {
                SyncStatus::Identical => rel.identical.push(i),
                SyncStatus::DirectoryPair => rel.directories.push(i),
                _ => rel.differing.push(i),
            },
        }
    }
    rel
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::time::{Duration, UNIX_EPOCH};

    fn entry(name: &str, size: u64, secs: Option<u64>) -> FileEntry {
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
            name: name.to_string(),
            name_lower: name.to_lowercase(),
            sort_key: crate::panel::diacritic_sort_key(&name.to_lowercase()),
            path: std::path::PathBuf::from(format!("/x/{name}")),
            identity: crate::panel::ListingIdentity::Unavailable,
            is_dir: false,
            size,
            extension: String::new(),
            modified: secs.map(|s| UNIX_EPOCH + Duration::from_secs(s)),
            modified_str: "-".to_string(),
            size_str: crate::panel::format_size(size),
        }
    }

    fn directory(name: &str, secs: Option<u64>) -> FileEntry {
        let mut entry = entry(name, 0, secs);
        entry.is_dir = true;
        entry
    }

    #[test]
    fn existing_only_sync_defaults_and_edits_require_an_exact_pair() {
        use SyncDirection::{Skip, ToLeft, ToRight};
        let left = [
            entry("paired", 1, Some(30)),
            entry("left-only", 2, None),
            entry("Case", 3, Some(30)),
        ];
        let right = [
            entry("paired", 4, Some(1)),
            entry("right-only", 5, None),
            entry("case", 6, Some(1)),
        ];
        for (policy, allowed, reversed) in [
            (SyncPolicy::ExistingLeftToRight, ToRight, ToLeft),
            (SyncPolicy::ExistingRightToLeft, ToLeft, ToRight),
        ] {
            let actions = sync_diff(&left, &right, policy);
            let paired = status_of(&actions, "paired");
            assert_eq!(paired.direction, allowed);
            assert!(!paired.allows_under(reversed, policy));
            for name in ["left-only", "right-only", "Case"] {
                let action = status_of(&actions, name);
                assert_eq!(action.direction, Skip);
                assert!(!action.allows_under(allowed, policy));
            }
        }
    }

    #[test]
    fn fit_copy_budget_uses_original_plan_order_across_both_directions() {
        use crate::sync_review::{BudgetOrder, Review, Sort};
        let left = [
            entry("large", 9, None),
            entry("first", 4, Some(100)),
            directory("unmeasured", None),
            entry("fits", 3, Some(200)),
        ];
        let right = [entry("reverse", 2, Some(50))];
        let mut actions = sync_diff(&left, &right, SyncPolicy::TwoWay);
        let original = actions.clone();
        let mut review = Review::default();
        review.sort = Sort::SourceSize;
        review.query = "reverse".into();
        review.refresh(&actions);
        assert_eq!(
            review.fit_copy_budget(&mut actions, 7, BudgetOrder::Plan),
            3
        );
        assert_eq!(
            actions.iter().map(|row| row.direction).collect::<Vec<_>>(),
            [
                SyncDirection::Skip,
                SyncDirection::ToRight,
                SyncDirection::Skip,
                SyncDirection::ToRight,
                SyncDirection::Skip
            ],
        );
        assert_eq!(CopyTotals::from_rows(&actions).to_right.known_file_bytes, 7);
        assert_eq!(review.undo_filter(&mut actions, SyncPolicy::TwoWay), 3);
        assert_eq!(actions, original);
        assert_eq!(
            review.fit_copy_budget(&mut actions, 7, BudgetOrder::Smallest),
            3
        );
        assert_eq!(
            status_of(&actions, "reverse").direction,
            SyncDirection::ToLeft
        );
        assert_eq!(status_of(&actions, "first").direction, SyncDirection::Skip);
        assert_eq!(
            status_of(&actions, "fits").direction,
            SyncDirection::ToRight
        );
        assert_eq!(review.undo_filter(&mut actions, SyncPolicy::TwoWay), 3);
        assert_eq!(actions, original);

        assert_eq!(
            review.fit_copy_budget(&mut actions, 7, BudgetOrder::Oldest),
            3
        );
        assert_eq!(
            status_of(&actions, "reverse").direction,
            SyncDirection::ToLeft
        );
        assert_eq!(
            status_of(&actions, "first").direction,
            SyncDirection::ToRight
        );
        assert_eq!(status_of(&actions, "fits").direction, SyncDirection::Skip);
        assert_eq!(review.undo_filter(&mut actions, SyncPolicy::TwoWay), 3);
        assert_eq!(actions, original);

        assert_eq!(
            review.fit_copy_budget(&mut actions, 9, BudgetOrder::Oldest),
            2
        );
        assert_eq!(status_of(&actions, "large").direction, SyncDirection::Skip);
        let totals = CopyTotals::from_rows(&actions);
        assert_eq!(
            totals.to_left.known_file_bytes + totals.to_right.known_file_bytes,
            9
        );
        assert_eq!(review.undo_filter(&mut actions, SyncPolicy::TwoWay), 2);
        assert_eq!(actions, original);

        assert_eq!(
            review.fit_copy_budget(&mut actions, 9, BudgetOrder::Largest),
            4
        );
        assert_eq!(
            status_of(&actions, "large").direction,
            SyncDirection::ToRight
        );
        assert_eq!(CopyTotals::from_rows(&actions).to_right.known_file_bytes, 9);
        assert_eq!(review.undo_filter(&mut actions, SyncPolicy::TwoWay), 4);
        assert_eq!(actions, original);

        assert_eq!(
            review.fit_copy_budget(&mut actions, 7, BudgetOrder::Newest),
            3
        );
        assert_eq!(
            status_of(&actions, "fits").direction,
            SyncDirection::ToRight
        );
        assert_eq!(
            status_of(&actions, "first").direction,
            SyncDirection::ToRight
        );
        assert_eq!(
            status_of(&actions, "reverse").direction,
            SyncDirection::Skip
        );
        assert_eq!(review.undo_filter(&mut actions, SyncPolicy::TwoWay), 3);
        assert_eq!(actions, original);
    }

    #[test]
    fn fit_copy_budget_prioritizes_first_matching_filename_pattern() {
        use crate::sync_review::{BudgetOrder, Review, compile_budget_patterns};

        assert!(matches!(
            compile_budget_patterns("*.pdf\n["),
            Err(error) if error.contains("line 2")
        ));
        let patterns = compile_budget_patterns("*.pdf\n\nreport.*").unwrap();
        let left = [
            entry("notes.txt", 2, None),
            entry("report.jpg", 2, None),
            entry("report.png", 2, None),
            entry("draft.PDF", 2, None),
        ];
        let right = [entry("report.pdf", 2, None)];
        let mut actions = sync_diff(&left, &right, SyncPolicy::TwoWay);
        let original = actions.clone();
        let mut review = Review::default();
        review.query = "notes".into();
        review.refresh(&actions);

        assert_eq!(
            review.fit_copy_budget(&mut actions, 6, BudgetOrder::Patterns(&patterns)),
            2
        );
        assert_eq!(
            actions.iter().map(|row| row.direction).collect::<Vec<_>>(),
            [
                SyncDirection::Skip,
                SyncDirection::ToRight,
                SyncDirection::Skip,
                SyncDirection::ToRight,
                SyncDirection::ToLeft,
            ]
        );
        assert_eq!(review.undo_filter(&mut actions, SyncPolicy::TwoWay), 2);
        assert_eq!(actions, original);
    }

    #[test]
    fn planned_file_size_follows_the_selected_source_and_omits_directories() {
        let left = [
            entry("shared", 40, Some(100)),
            directory("folder", None),
            entry("tiny", 1, None),
        ];
        let right = [
            entry("shared", 120, Some(10)),
            entry("right only", 50, None),
        ];
        let mut actions = sync_diff(&left, &right, SyncPolicy::TwoWay);
        assert_eq!(status_of(&actions, "shared").planned_file_bytes(), Some(40));
        assert_eq!(status_of(&actions, "folder").planned_file_bytes(), None);
        assert_eq!(
            status_of(&actions, "right only").planned_file_bytes(),
            Some(50)
        );
        actions[0].direction = SyncDirection::ToLeft;
        assert_eq!(actions[0].planned_file_bytes(), Some(120));
        let mut review = crate::sync_review::Review::default();
        review.sort = crate::sync_review::Sort::SourceSize;
        review.refresh(&actions);
        assert_eq!(review.indices, [2, 3, 0, 1]);
        review.descending = true;
        review.refresh(&actions);
        assert_eq!(review.indices, [0, 3, 2, 1]);
        actions[0].direction = SyncDirection::ToRight;
        review.refresh(&actions);
        assert_eq!(review.indices, [3, 0, 2, 1]);
        actions[0].direction = SyncDirection::ToLeft;
        review.query = "right only".into();
        review.refresh(&actions);
        assert_eq!(review.hidden_planned, 3);
        let totals = CopyTotals::from_rows(&actions);
        assert_eq!(totals.to_left.known_file_bytes, 170);
        assert_eq!(totals.to_right.known_file_bytes, 1);
        assert_eq!(totals.to_right.unmeasured_entries, 1);
        assert_eq!(review.copy_size_range(), Ok(None));
        review.min_copy_size = "50 B".into();
        review.max_copy_size = "49 B".into();
        assert!(review.copy_size_range().is_err());
        review.max_copy_size = "50 B".into();
        let range = review.copy_size_range().unwrap().unwrap();
        assert_eq!(review.skip_copies_outside_size(&mut actions, range), 2);
        assert_eq!(review.hidden_planned, 1);
        let totals = CopyTotals::from_rows(&actions);
        assert_eq!(totals.to_left.known_file_bytes, 50);
        assert_eq!(totals.to_right.known_file_bytes, 0);
        assert_eq!(totals.to_right.unmeasured_entries, 1);
        assert_eq!(actions[0].planned_file_bytes(), None);
        assert_eq!(
            status_of(&actions, "right only").direction,
            SyncDirection::ToLeft
        );
        assert_eq!(
            status_of(&actions, "folder").direction,
            SyncDirection::ToRight
        );
    }

    fn status_of<'a>(actions: &'a [SyncAction], name: &str) -> &'a SyncAction {
        actions
            .iter()
            .find(|a| a.name == name)
            .expect("row present")
    }

    #[test]
    fn sync_review_filters_metadata_changes_without_editing_the_plan() {
        use crate::sync_review::{Review, Scope};
        let left = [
            entry("size", 10, Some(100)),
            entry("time", 10, Some(100)),
            entry("both", 10, Some(100)),
            entry("unknown", 10, None),
            entry("unpaired", 10, None),
            directory("folder", None),
        ];
        let right = [
            entry("size", 20, Some(100)),
            entry("time", 10, Some(200)),
            entry("both", 20, Some(200)),
            entry("unknown", 10, Some(100)),
            directory("folder", None),
        ];
        let actions = sync_diff(&left, &right, SyncPolicy::MirrorLeftToRight);
        let before = actions.clone();
        let mut review = Review::default();
        for (scope, indices) in [
            (Scope::SizeChanged, &[0, 2][..]),
            (Scope::ModifiedTimeChanged, &[1, 2][..]),
            (Scope::ModifiedTimeUnavailable, &[3][..]),
        ] {
            review.scope = scope;
            review.refresh(&actions);
            assert_eq!(review.indices, indices);
        }
        review.query = "size".into();
        review.scope = Scope::SizeChanged;
        review.refresh(&actions);
        assert_eq!(review.indices, [0]);
        assert_eq!(actions, before);
    }

    #[test]
    fn paired_files_carry_both_sides_for_the_row_hover() {
        let mut left = entry("report.txt", 12_288, Some(100));
        left.modified_str = "1 Jan 70  00:01".to_string();
        let mut right = entry("report.txt", 15_360, Some(100));
        right.modified_str = "1 Jan 70  00:01".to_string();
        let actions = sync_diff(
            &[left, entry("only.txt", 1, None), directory("dir", None)],
            &[right, directory("dir", None)],
            SyncPolicy::TwoWay,
        );
        let differs = status_of(&actions, "report.txt");
        assert_eq!(differs.status, SyncStatus::Differing);
        assert_eq!(differs.metadata_changes(), (Some(true), Some(false)));
        assert_eq!(
            differs.paired_file_paths(),
            Some((Path::new("/x/report.txt"), Path::new("/x/report.txt")))
        );
        assert!(
            status_of(&actions, "only.txt")
                .paired_file_paths()
                .is_none()
        );
        assert!(status_of(&actions, "dir").paired_file_paths().is_none());
        assert_eq!(
            status_of(&actions, "only.txt").metadata_changes(),
            (None, None)
        );
        let changed = sync_diff(
            &[entry("x", 1, Some(10))],
            &[entry("x", 1, Some(100))],
            SyncPolicy::TwoWay,
        );
        assert_eq!(changed[0].metadata_changes(), (Some(false), Some(true)));
        let unknown = sync_diff(
            &[entry("x", 1, None)],
            &[entry("x", 1, Some(100))],
            SyncPolicy::TwoWay,
        );
        assert_eq!(unknown[0].metadata_changes(), (Some(false), None));
        assert_eq!(
            differs.comparison_text().as_deref(),
            Some("Left: 12.0 KB, 1 Jan 70  00:01 \u{b7} Right: 15.0 KB, 1 Jan 70  00:01")
        );
        assert_eq!(status_of(&actions, "only.txt").comparison_text(), None);
        assert_eq!(status_of(&actions, "dir").comparison_text(), None);
    }

    #[test]
    fn pane_relation_classifies_only_here_identical_and_differing() {
        // Active: a (only here), b (identical to other), c (differs), D (matches
        // other's "d" case-insensitively, identical).
        let active = vec![
            entry("a.txt", 1, Some(10)),
            entry("b.txt", 2, Some(20)),
            entry("c.txt", 3, Some(30)),
            entry("D.txt", 4, Some(40)),
        ];
        let other = vec![
            entry("b.txt", 2, Some(20)),  // identical to active b
            entry("c.txt", 99, Some(30)), // same name, different size -> differing
            entry("d.txt", 4, Some(40)),  // identical to active D (case-insensitive)
            entry("z.txt", 5, Some(50)),  // only in other (ignored)
        ];
        let rel = pane_relation(&active, &other);
        assert_eq!(rel.only_here, vec![0]); // a.txt
        assert_eq!(rel.identical, vec![1, 3]); // b.txt, D.txt
        assert_eq!(rel.differing, vec![2]); // c.txt
    }

    #[test]
    fn pane_relation_pairs_case_variants_exactly() {
        let active = vec![entry("Readme", 1, Some(10)), entry("README", 2, Some(20))];
        let other = vec![entry("Readme", 1, Some(10)), entry("README", 2, Some(20))];
        let rel = pane_relation(&active, &other);
        assert_eq!(rel.identical, vec![0, 1]);
        assert!(rel.differing.is_empty());
        // An ambiguous fold is not paired with an arbitrary variant.
        let rel = pane_relation(&[entry("readme", 1, Some(10))], &other);
        assert_eq!(rel.only_here, vec![0]);
    }

    #[test]
    fn coarse_mtimes_within_tolerance_are_identical() {
        let source = entry("a", 10, Some(1_000));
        let mut fat_copy = entry("a", 10, Some(1_000));
        fat_copy.modified = fat_copy.modified.map(|t| t + Duration::from_millis(1_500));
        assert_eq!(compare(&source, &fat_copy), SyncStatus::Identical);
        assert_eq!(compare(&fat_copy, &source), SyncStatus::Identical);
        let actions = sync_diff(&[source], &[fat_copy], SyncPolicy::TwoWay);
        assert_eq!(actions[0].direction, SyncDirection::Skip);
        // Different sizes within the tolerance are a conflict, not "newer".
        assert_eq!(
            compare(&entry("a", 10, Some(1_001)), &entry("a", 20, Some(1_000))),
            SyncStatus::Differing
        );
        assert_eq!(
            compare(&entry("a", 10, Some(1_003)), &entry("a", 10, Some(1_000))),
            SyncStatus::LeftNewer
        );
    }

    #[test]
    fn unknown_mtimes_are_never_identical() {
        assert_eq!(
            compare(&entry("a", 10, None), &entry("a", 10, None)),
            SyncStatus::Differing
        );
        assert_eq!(
            compare(&entry("a", 10, Some(100)), &entry("a", 10, None)),
            SyncStatus::Differing
        );
    }

    #[test]
    fn pane_relation_empty_other_is_all_only_here() {
        let active = vec![entry("a", 1, Some(1)), entry("b", 2, Some(2))];
        let rel = pane_relation(&active, &[]);
        assert_eq!(rel.only_here, vec![0, 1]);
        assert!(rel.identical.is_empty() && rel.differing.is_empty());
    }

    #[test]
    fn compare_classifies_size_and_mtime() {
        assert_eq!(
            compare(&entry("a", 10, Some(100)), &entry("a", 10, Some(100))),
            SyncStatus::Identical
        );
        assert_eq!(
            compare(&entry("a", 10, Some(200)), &entry("a", 10, Some(100))),
            SyncStatus::LeftNewer
        );
        assert_eq!(
            compare(&entry("a", 10, Some(100)), &entry("a", 10, Some(200))),
            SyncStatus::RightNewer
        );
        // Same mtime, different size -> a genuine conflict.
        assert_eq!(
            compare(&entry("a", 10, Some(100)), &entry("a", 20, Some(100))),
            SyncStatus::Differing
        );
    }

    #[test]
    fn compare_never_claims_directory_identity_or_auto_resolves_type_conflicts() {
        assert_eq!(
            compare(
                &directory("shared", Some(100)),
                &directory("shared", Some(100))
            ),
            SyncStatus::DirectoryPair
        );
        assert_eq!(
            compare(
                &entry("mixed", 0, Some(100)),
                &directory("mixed", Some(100))
            ),
            SyncStatus::TypeConflict
        );

        let actions = sync_diff(
            &[entry("mixed", 0, Some(100))],
            &[directory("mixed", Some(100))],
            SyncPolicy::MirrorLeftToRight,
        );
        assert_eq!(actions[0].direction, SyncDirection::Skip);
        assert!(!actions[0].allows(SyncDirection::ToRight));
    }

    #[test]
    fn pane_relation_keeps_unverified_directories_out_of_identical_selection() {
        let relation = pane_relation(
            &[directory("shared", Some(100))],
            &[directory("shared", Some(100))],
        );
        assert!(relation.identical.is_empty());
        assert!(relation.differing.is_empty());
        assert_eq!(relation.directories, vec![0]);
    }

    #[test]
    fn diff_pairs_by_case_insensitive_name() {
        let left = [entry("Photo.JPG", 10, Some(100))];
        let right = [entry("photo.jpg", 10, Some(100))];
        let actions = sync_diff(&left, &right, SyncPolicy::TwoWay);
        assert_eq!(actions.len(), 1, "matched as the same file");
        assert_eq!(actions[0].status, SyncStatus::Identical);
    }

    #[test]
    fn diff_prefers_exact_pairs_and_folds_only_unique_names() {
        let left = [
            entry("a.txt", 1, Some(100)),
            entry("README", 1, Some(100)),
            entry("Notes", 1, Some(100)),
            entry("x", 1, Some(100)),
        ];
        let right = [
            entry("readme", 2, Some(100)),
            entry("NOTES", 1, Some(100)),
            entry("README", 1, Some(100)),
            entry("a.txt", 1, Some(100)),
            entry("y", 1, Some(100)),
        ];
        let actions = sync_diff(&left, &right, SyncPolicy::TwoWay);
        let rows: Vec<(&str, SyncStatus, Option<&Path>)> = actions
            .iter()
            .map(|a| (a.name.as_str(), a.status, a.right_path.as_deref()))
            .collect();
        assert_eq!(
            rows,
            vec![
                ("a.txt", SyncStatus::Identical, Some(Path::new("/x/a.txt"))),
                // Exact pair wins even though "readme" folds the same way.
                (
                    "README",
                    SyncStatus::Identical,
                    Some(Path::new("/x/README"))
                ),
                // Unique folded name pairs across case.
                ("Notes", SyncStatus::Identical, Some(Path::new("/x/NOTES"))),
                ("x", SyncStatus::LeftOnly, None),
                // Left-over right entries, in right order.
                (
                    "readme",
                    SyncStatus::CaseConflict,
                    Some(Path::new("/x/readme"))
                ),
                ("y", SyncStatus::RightOnly, Some(Path::new("/x/y"))),
            ]
        );
    }

    #[test]
    fn case_collisions_keep_distinct_sources_and_default_to_skip() {
        let left = [
            entry("Photo.JPG", 10, Some(100)),
            entry("photo.jpg", 20, Some(200)),
        ];
        let actions = sync_diff(&left, &[], SyncPolicy::MirrorLeftToRight);

        assert_eq!(actions.len(), 2);
        assert!(actions.iter().all(|a| a.status == SyncStatus::CaseConflict));
        assert!(actions.iter().all(|a| a.direction == SyncDirection::Skip));
        let paths: HashSet<_> = actions
            .iter()
            .map(|a| {
                let mut action = a.clone();
                action.direction = SyncDirection::ToRight;
                action.source_path().unwrap().to_path_buf()
            })
            .collect();
        assert_eq!(paths.len(), 2);
    }

    #[test]
    fn two_way_routes_newer_and_unique_each_way() {
        let left = [
            entry("only_left.txt", 1, Some(100)),
            entry("newer_left.txt", 1, Some(300)),
            entry("conflict.txt", 1, Some(100)),
            entry("same.txt", 5, Some(100)),
        ];
        let right = [
            entry("only_right.txt", 1, Some(100)),
            entry("newer_left.txt", 1, Some(100)), // left is newer
            entry("conflict.txt", 9, Some(100)),   // same mtime, diff size
            entry("same.txt", 5, Some(100)),
        ];
        let a = sync_diff(&left, &right, SyncPolicy::TwoWay);
        assert_eq!(
            status_of(&a, "only_left.txt").direction,
            SyncDirection::ToRight
        );
        assert_eq!(
            status_of(&a, "only_right.txt").direction,
            SyncDirection::ToLeft
        );
        assert_eq!(
            status_of(&a, "newer_left.txt").direction,
            SyncDirection::ToRight
        );
        assert_eq!(status_of(&a, "conflict.txt").status, SyncStatus::Differing);
        assert_eq!(status_of(&a, "conflict.txt").direction, SyncDirection::Skip);
        assert_eq!(status_of(&a, "same.txt").direction, SyncDirection::Skip);
    }

    #[test]
    fn mirror_left_to_right_overwrites_and_ignores_right_only() {
        let left = [
            entry("a.txt", 1, Some(100)), // left only
            entry("b.txt", 1, Some(100)), // right is newer, still overwrite
        ];
        let right = [
            entry("b.txt", 1, Some(500)), // newer on the right
            entry("c.txt", 1, Some(100)), // right only
        ];
        let a = sync_diff(&left, &right, SyncPolicy::MirrorLeftToRight);
        assert_eq!(status_of(&a, "a.txt").direction, SyncDirection::ToRight);
        // Mirror forces right to match left even though right is newer.
        assert_eq!(status_of(&a, "b.txt").status, SyncStatus::RightNewer);
        assert_eq!(status_of(&a, "b.txt").direction, SyncDirection::ToRight);
        // Right-only files are left untouched (copy-only mirror).
        assert_eq!(status_of(&a, "c.txt").direction, SyncDirection::Skip);
    }

    #[test]
    fn one_sided_rows_only_allow_flowing_away_from_their_source() {
        let a = sync_diff(
            &[entry("left.txt", 1, Some(100))],
            &[entry("right.txt", 1, Some(100))],
            SyncPolicy::TwoWay,
        );
        let left_only = status_of(&a, "left.txt");
        assert_eq!(left_only.status, SyncStatus::LeftOnly);
        assert!(left_only.allows(SyncDirection::ToRight));
        assert!(!left_only.allows(SyncDirection::ToLeft));
        assert!(left_only.allows(SyncDirection::Skip));
        let right_only = status_of(&a, "right.txt");
        assert_eq!(right_only.status, SyncStatus::RightOnly);
        assert!(right_only.allows(SyncDirection::ToLeft));
        assert!(!right_only.allows(SyncDirection::ToRight));
    }

    #[test]
    fn mirror_right_to_left_overwrites_and_ignores_left_only() {
        let left = [
            entry("a.txt", 1, Some(100)), // left only
            entry("b.txt", 1, Some(500)), // left is newer, still overwrite
            entry("d.txt", 1, Some(100)), // identical
        ];
        let right = [
            entry("b.txt", 1, Some(100)),
            entry("c.txt", 1, Some(100)), // right only
            entry("d.txt", 1, Some(100)),
        ];
        let a = sync_diff(&left, &right, SyncPolicy::MirrorRightToLeft);
        assert_eq!(status_of(&a, "a.txt").direction, SyncDirection::Skip);
        assert_eq!(status_of(&a, "b.txt").status, SyncStatus::LeftNewer);
        assert_eq!(status_of(&a, "b.txt").direction, SyncDirection::ToLeft);
        assert_eq!(status_of(&a, "c.txt").direction, SyncDirection::ToLeft);
        assert_eq!(status_of(&a, "d.txt").direction, SyncDirection::Skip);
        assert_eq!(
            default_direction(SyncStatus::Differing, SyncPolicy::MirrorRightToLeft),
            SyncDirection::ToLeft
        );
        assert_eq!(
            default_direction(SyncStatus::CaseConflict, SyncPolicy::MirrorRightToLeft),
            SyncDirection::Skip
        );
    }

    #[test]
    fn pane_relation_counts_a_file_versus_folder_clash_as_differing() {
        let relation = pane_relation(
            &[entry("x", 1, Some(100)), directory("y", Some(100))],
            &[directory("x", Some(100)), entry("y", 1, Some(100))],
        );
        assert_eq!(relation.differing, vec![0, 1]);
        assert!(relation.directories.is_empty());
        assert!(relation.identical.is_empty());
    }
}
