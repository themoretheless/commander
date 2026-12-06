//! Presentation-only ordering of retained Find rows; never reads metadata or
//! changes the worker's rank, location ownership or matching result set.
use crate::search::{SearchHit, SearchLocation, TimePivot};
use crate::selection_summary::{Kind, kind_of};
use serde::{Deserialize, Serialize};
use std::{cmp::Ordering, time::SystemTime};
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupSort {
    #[default]
    Default,
    FileBytes,
    FileBytesAscending,
    AllocatedBytes,
    AllocatedBytesAscending,
    ResultCount,
    ResultCountAscending,
}

impl GroupSort {
    pub const ALL: [Self; 7] = [
        Self::Default,
        Self::FileBytes,
        Self::FileBytesAscending,
        Self::AllocatedBytes,
        Self::AllocatedBytesAscending,
        Self::ResultCount,
        Self::ResultCountAscending,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::FileBytes => "Largest file size first",
            Self::FileBytesAscending => "Smallest file size first",
            Self::AllocatedBytes => "Largest allocated size first",
            Self::AllocatedBytesAscending => "Smallest allocated size first",
            Self::ResultCount => "Most results first",
            Self::ResultCountAscending => "Fewest results first",
        }
    }

    pub const fn ascending(self) -> bool {
        matches!(
            self,
            Self::FileBytesAscending | Self::AllocatedBytesAscending | Self::ResultCountAscending
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    #[default]
    Rank,
    Name,
    Path,
    ParentFolder,
    Extension,
    Kind,
    Size,
    Allocated,
    Modified,
    Accessed,
    Created,
    Changed,
    HardLinks,
    OwnerId,
    GroupId,
    MatchPosition,
}
impl Field {
    pub const ALL: [Self; 16] = [
        Self::Rank,
        Self::Name,
        Self::Path,
        Self::ParentFolder,
        Self::Extension,
        Self::Kind,
        Self::Size,
        Self::Allocated,
        Self::Modified,
        Self::Accessed,
        Self::Created,
        Self::Changed,
        Self::HardLinks,
        Self::OwnerId,
        Self::GroupId,
        Self::MatchPosition,
    ];
    pub(crate) fn ownership_value(self, entry: &crate::panel::FileEntry) -> Option<u64> {
        match self {
            Self::OwnerId => entry.owner_uid,
            Self::GroupId => entry.owner_gid,
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Rank => "Original rank",
            Self::Name => "Name",
            Self::Path => "Full path",
            Self::ParentFolder => "Containing folder",
            Self::Extension => "Extension",
            Self::Kind => "File kind",
            Self::Size => "Listed size",
            Self::Allocated => "Allocated size",
            Self::Modified => "Modified",
            Self::Accessed => "Accessed",
            Self::Created => "Created",
            Self::Changed => "Metadata changed",
            Self::HardLinks => "Hard-link count",
            Self::OwnerId => "Owner ID (UID)",
            Self::GroupId => "Group ID (GID)",
            Self::MatchPosition => "First match position",
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sort {
    pub field: Field,
    pub descending: bool,
}
fn direction(order: Ordering, descending: bool) -> Ordering {
    if descending { order.reverse() } else { order }
}
fn observed<T: Ord>(a: Option<T>, b: Option<T>, descending: bool) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => direction(a.cmp(&b), descending),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    #[default]
    None,
    Folder,
    Extension,
    Size,
    Allocated,
    NameInitial,
    Kind,
    Archive,
    ArchiveFolder,
    MatchedText,
    MatchLine,
    OwnerId,
    #[serde(rename = "group_id")]
    UnixGid,
    SameAsSort,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub enum GroupKey<'a> {
    Folder(&'a std::ffi::OsStr, &'a std::path::Path),
    Directory,
    Extension(&'a str),
    NoExtension,
    Size(SizeBand),
    NameNumber,
    NameLetter(char),
    NameOther,
    Kind(Kind),
    Filesystem,
    Archive(&'a std::path::Path),
    ArchiveFolder(&'a std::path::Path, &'a std::path::Path),
    UnknownAllocation,
    MatchedText(&'a str),
    NoMatchedText,
    MatchLine(usize),
    NoMatchPosition,
    OwnerId(u64),
    UnknownOwner,
    GroupId(u64),
    UnknownGroup,
    Unknown,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub enum SizeBand {
    Empty,
    UnderMiB,
    UnderGiB,
    GiBOrMore,
}

impl SizeBand {
    const fn from_bytes(bytes: u64) -> Self {
        match bytes {
            0 => Self::Empty,
            1..=1_048_575 => Self::UnderMiB,
            1_048_576..=1_073_741_823 => Self::UnderGiB,
            _ => Self::GiBOrMore,
        }
    }
}

impl Group {
    pub(crate) fn resolve(self, pivot: TimePivot, field: Field) -> (Self, TimePivot) {
        if self != Self::SameAsSort {
            return (self, pivot);
        }
        match field {
            Field::Name => (Self::NameInitial, TimePivot::None),
            Field::ParentFolder => (Self::Folder, TimePivot::None),
            Field::Extension => (Self::Extension, TimePivot::None),
            Field::Kind => (Self::Kind, TimePivot::None),
            Field::Size => (Self::Size, TimePivot::None),
            Field::Allocated => (Self::Allocated, TimePivot::None),
            Field::Modified => (Self::None, TimePivot::Modified),
            Field::Accessed => (Self::None, TimePivot::Accessed),
            Field::Created => (Self::None, TimePivot::Created),
            Field::Changed => (Self::None, TimePivot::Changed),
            Field::MatchPosition => (Self::MatchLine, TimePivot::None),
            Field::OwnerId => (Self::OwnerId, TimePivot::None),
            Field::GroupId => (Self::UnixGid, TimePivot::None),
            _ => (Self::None, TimePivot::None),
        }
    }

    pub(crate) fn key(self, hit: &SearchHit) -> GroupKey<'_> {
        match self {
            Self::None | Self::SameAsSort => GroupKey::Unknown,
            Self::Folder => containing_folder(hit).map_or(GroupKey::Unknown, |(name, path)| {
                GroupKey::Folder(name, path)
            }),
            Self::Extension if hit.entry.is_dir => GroupKey::Directory,
            Self::Extension if hit.entry.extension.is_empty() => GroupKey::NoExtension,
            Self::Extension => GroupKey::Extension(&hit.entry.extension),
            Self::Size | Self::Allocated if hit.entry.is_dir => GroupKey::Directory,
            Self::Allocated => allocated_bytes(hit).map_or(GroupKey::UnknownAllocation, |bytes| {
                GroupKey::Size(SizeBand::from_bytes(bytes))
            }),
            Self::Size => GroupKey::Size(SizeBand::from_bytes(hit.entry.size)),
            Self::Kind => GroupKey::Kind(kind_of(&hit.entry)),
            Self::Archive => match &hit.location {
                SearchLocation::Native(_) => GroupKey::Filesystem,
                SearchLocation::ArchiveMember { archive, .. } => GroupKey::Archive(archive),
            },
            Self::ArchiveFolder => match &hit.location {
                SearchLocation::Native(_) => GroupKey::Filesystem,
                SearchLocation::ArchiveMember {
                    archive, member, ..
                } => GroupKey::ArchiveFolder(
                    archive,
                    member.parent().unwrap_or_else(|| std::path::Path::new("")),
                ),
            },
            Self::OwnerId => hit
                .entry
                .owner_uid
                .map_or(GroupKey::UnknownOwner, GroupKey::OwnerId),
            Self::UnixGid => hit
                .entry
                .owner_gid
                .map_or(GroupKey::UnknownGroup, GroupKey::GroupId),
            Self::MatchLine => hit
                .explanation
                .first_position()
                .map_or(GroupKey::NoMatchPosition, |position| {
                    GroupKey::MatchLine(position.line)
                }),
            Self::MatchedText => hit
                .explanation
                .first_match_text
                .as_deref()
                .map_or(GroupKey::NoMatchedText, GroupKey::MatchedText),
            Self::NameInitial => match hit.entry.sort_key.chars().next() {
                Some(initial) if initial.is_numeric() => GroupKey::NameNumber,
                Some(initial) if initial.is_alphabetic() => GroupKey::NameLetter(initial),
                _ => GroupKey::NameOther,
            },
        }
    }
}

impl GroupKey<'_> {
    pub(crate) fn compare(&self, other: &Self, descending: bool) -> Ordering {
        let order = self.cmp(other);
        if descending
            && matches!(
                (self, other),
                (Self::Folder(..), Self::Folder(..))
                    | (Self::Extension(_), Self::Extension(_))
                    | (Self::Size(_), Self::Size(_))
                    | (Self::NameLetter(_), Self::NameLetter(_))
                    | (Self::Kind(_), Self::Kind(_))
                    | (Self::MatchLine(_), Self::MatchLine(_))
                    | (Self::OwnerId(_), Self::OwnerId(_))
                    | (Self::GroupId(_), Self::GroupId(_))
            )
        {
            order.reverse()
        } else {
            order
        }
    }

    pub(crate) fn label(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Self::Folder(_, path) => path.to_string_lossy(),
            Self::Directory => "Folders".into(),
            Self::Extension(extension) => format!(".{extension}").into(),
            Self::NoExtension => "No extension".into(),
            Self::Size(SizeBand::Empty) => "0 bytes".into(),
            Self::Size(SizeBand::UnderMiB) => "Under 1 MiB".into(),
            Self::Size(SizeBand::UnderGiB) => "1 MiB to under 1 GiB".into(),
            Self::Size(SizeBand::GiBOrMore) => "1 GiB or more".into(),
            Self::NameNumber => "Numbers".into(),
            Self::NameLetter(letter) => letter.to_uppercase().collect::<String>().into(),
            Self::NameOther => "Other names".into(),
            Self::Kind(kind) => kind.label().into(),
            Self::Filesystem => "Filesystem results".into(),
            Self::Archive(path) => path.to_string_lossy(),
            Self::ArchiveFolder(archive, folder) => {
                format!("{} → /{}", archive.display(), folder.display()).into()
            }
            Self::MatchedText(text) => format!("Match: {text}").into(),
            Self::NoMatchedText => "No retained matched text".into(),
            Self::MatchLine(line) => format!("First match on line {line}").into(),
            Self::NoMatchPosition => "No match coordinates".into(),
            Self::OwnerId(id) => format!("Owner UID {id}").into(),
            Self::UnknownOwner => "Unknown owner".into(),
            Self::GroupId(id) => format!("Group GID {id}").into(),
            Self::UnknownGroup => "Unknown group".into(),
            Self::UnknownAllocation => "Allocation unknown".into(),
            Self::Unknown => "Unknown folder".into(),
        }
    }
}

pub fn containing_folder(hit: &SearchHit) -> Option<(&std::ffi::OsStr, &std::path::Path)> {
    let parent = hit.reveal_path().parent()?;
    Some((parent.file_name().unwrap_or(parent.as_os_str()), parent))
}

pub fn allocated_bytes(hit: &SearchHit) -> Option<u64> {
    match &hit.location {
        SearchLocation::Native(_) => hit.entry.allocated_bytes(),
        SearchLocation::ArchiveMember { .. } => None,
    }
}

/// Date groups always retain their age order; sorting applies within a group.
/// Unknown observations stay last in either direction; ties retain source rank.
pub fn order(hits: &[SearchHit], pivot: TimePivot, sort: Sort, clock: SystemTime) -> Vec<usize> {
    let mut indices: Vec<_> = (0..hits.len()).collect();
    if pivot == TimePivot::None && sort.field == Field::Rank {
        if sort.descending {
            indices.reverse();
        }
        return indices;
    }
    // Compute calendar buckets once rather than in every comparison.
    let buckets: Vec<_> = if pivot == TimePivot::None {
        Vec::new()
    } else {
        hits.iter()
            .map(|h| crate::search::time_bucket(h, pivot, clock))
            .collect()
    };
    let match_positions: Vec<_> = if sort.field == Field::MatchPosition {
        hits.iter()
            .map(|hit| {
                hit.explanation
                    .first_position()
                    .map(|position| (position.line, position.column))
            })
            .collect()
    } else {
        Vec::new()
    };
    indices.sort_by(|&i, &j| {
        let group = if pivot == TimePivot::None {
            Ordering::Equal
        } else {
            buckets[i].cmp(&buckets[j])
        };
        if group != Ordering::Equal {
            return group;
        }
        let (a, b) = (&hits[i], &hits[j]);
        let native = |h: &SearchHit| matches!(h.location, SearchLocation::Native(_));
        let primary = match sort.field {
            Field::Rank => direction(i.cmp(&j), sort.descending),
            Field::Name => direction(
                crate::natural_sort::compare(&a.entry.sort_key, &b.entry.sort_key).then_with(
                    || crate::natural_sort::compare(&a.entry.name_lower, &b.entry.name_lower),
                ),
                sort.descending,
            ),
            Field::Path => direction(a.entry.path.cmp(&b.entry.path), sort.descending),
            Field::ParentFolder => {
                observed(containing_folder(a), containing_folder(b), sort.descending)
            }
            Field::Extension => observed(
                (!a.entry.is_dir && !a.entry.extension.is_empty())
                    .then_some(a.entry.extension.as_str()),
                (!b.entry.is_dir && !b.entry.extension.is_empty())
                    .then_some(b.entry.extension.as_str()),
                sort.descending,
            ),
            Field::Kind => direction(kind_of(&a.entry).cmp(&kind_of(&b.entry)), sort.descending),
            Field::Size => direction(a.entry.size.cmp(&b.entry.size), sort.descending),
            Field::Allocated => observed(allocated_bytes(a), allocated_bytes(b), sort.descending),
            Field::HardLinks => observed(
                native(a).then(|| a.entry.hard_link_count()).flatten(),
                native(b).then(|| b.entry.hard_link_count()).flatten(),
                sort.descending,
            ),
            Field::OwnerId | Field::GroupId => observed(
                sort.field.ownership_value(&a.entry),
                sort.field.ownership_value(&b.entry),
                sort.descending,
            ),
            Field::MatchPosition => {
                observed(match_positions[i], match_positions[j], sort.descending)
            }
            Field::Modified => observed(a.entry.modified, b.entry.modified, sort.descending),
            Field::Accessed => observed(a.accessed, b.accessed, sort.descending),
            Field::Created => observed(
                native(a).then_some(a.entry.created).flatten(),
                native(b).then_some(b.entry.created).flatten(),
                sort.descending,
            ),
            Field::Changed => observed(
                native(a).then_some(a.entry.changed).flatten(),
                native(b).then_some(b.entry.changed).flatten(),
                sort.descending,
            ),
        };
        primary.then_with(|| i.cmp(&j))
    });
    indices
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{FileIdentity, MatchExplanation};
    use std::{path::PathBuf, time::Duration};
    fn hit(name: &str, size: u64) -> SearchHit {
        let path = PathBuf::from("/x").join(name);
        SearchHit {
            entry: crate::search::synthetic_entry(path.clone(), false, size, None, "–".into())
                .unwrap(),
            identity: FileIdentity::Path(path.clone()),
            accessed: None,
            explanation: MatchExplanation::default(),
            location: SearchLocation::Native(path),
        }
    }
    fn names(hits: &[SearchHit], pivot: TimePivot, sort: Sort, now: SystemTime) -> Vec<&str> {
        order(hits, pivot, sort, now)
            .into_iter()
            .map(|i| hits[i].entry.name.as_str())
            .collect()
    }
    #[test]
    fn ownership_groups_keep_unknowns_last_and_distinguish_zero() {
        let mut zero = hit("zero", 0);
        zero.entry.owner_uid = Some(0);
        zero.entry.owner_gid = Some(0);
        let mut high = hit("high", 0);
        high.entry.owner_uid = Some(u64::MAX);
        high.entry.owner_gid = Some(20);
        let unknown = hit("unknown", 0);
        for (field, group) in [
            (Field::OwnerId, Group::OwnerId),
            (Field::GroupId, Group::UnixGid),
        ] {
            assert_eq!(
                Group::SameAsSort.resolve(TimePivot::None, field),
                (group, TimePivot::None)
            );
            assert_eq!(
                group.key(&zero).compare(&group.key(&high), false),
                Ordering::Less
            );
            assert_eq!(
                group.key(&high).compare(&group.key(&zero), true),
                Ordering::Less
            );
            for descending in [false, true] {
                assert_eq!(
                    group.key(&zero).compare(&group.key(&unknown), descending),
                    Ordering::Less
                );
            }
        }
    }

    #[test]
    fn match_position_orders_line_then_column_with_unknowns_last() {
        use crate::search::{MatchComponent, MatchPosition};
        let mut hits = [
            hit("later", 1),
            hit("unknown", 1),
            hit("left", 1),
            hit("right", 1),
            hit("tie", 1),
        ];
        for (index, line, column) in [(0, 9, 1), (2, 2, 3), (3, 2, 8), (4, 2, 3)] {
            hits[index].explanation.components.push(MatchComponent {
                field: "content",
                detail: String::new(),
                score: 0,
                matched_ranges: Vec::new(),
                position: Some(MatchPosition {
                    line,
                    column,
                    byte_column: column,
                    end_line: line,
                    end_byte_column: column + 1,
                }),
                line_context: None,
            });
        }
        assert_eq!(
            Group::SameAsSort.resolve(TimePivot::None, Field::MatchPosition),
            (Group::MatchLine, TimePivot::None)
        );
        assert!(Group::MatchLine.key(&hits[2]) == Group::MatchLine.key(&hits[3]));
        assert_eq!(
            Group::MatchLine
                .key(&hits[0])
                .compare(&Group::MatchLine.key(&hits[2]), true),
            Ordering::Less
        );
        assert_eq!(
            Group::MatchLine
                .key(&hits[1])
                .compare(&Group::MatchLine.key(&hits[0]), true),
            Ordering::Greater
        );
        for (descending, expected) in [(false, [2, 4, 3, 0, 1]), (true, [0, 3, 2, 4, 1])] {
            assert_eq!(
                order(
                    &hits,
                    TimePivot::None,
                    Sort {
                        field: Field::MatchPosition,
                        descending
                    },
                    SystemTime::UNIX_EPOCH
                ),
                expected
            );
        }
    }

    #[test]
    fn kind_groups_use_the_existing_classifier_and_folder_identity() {
        let mut hit = hit("backup.zip", 0);
        assert!(Group::Kind.key(&hit) == GroupKey::Kind(Kind::Archive));
        hit.entry.is_dir = true;
        assert!(Group::Kind.key(&hit) == GroupKey::Kind(Kind::Folder));
        assert_eq!(
            Group::SameAsSort.resolve(TimePivot::None, Field::Kind),
            (Group::Kind, TimePivot::None)
        );
    }

    #[test]
    fn name_groups_use_the_folded_initial() {
        for (name, expected) in [
            ("Éclair", GroupKey::NameLetter('e')),
            ("echo", GroupKey::NameLetter('e')),
            ("Журнал", GroupKey::NameLetter('ж')),
            ("42.txt", GroupKey::NameNumber),
            (".hidden", GroupKey::NameOther),
        ] {
            assert!(Group::NameInitial.key(&hit(name, 0)) == expected);
        }
    }

    #[test]
    fn allocated_groups_distinguish_zero_missing_and_archive_entries() {
        let mut row = hit("sparse.bin", 2_000_000);
        assert!(Group::Allocated.key(&row) == GroupKey::UnknownAllocation);
        row.entry.allocated_size = Some(0);
        assert!(Group::Allocated.key(&row) == GroupKey::Size(SizeBand::Empty));
        row.location = SearchLocation::ArchiveMember {
            archive: "/x/bundle.zip".into(),
            member: "sparse.bin".into(),
            index: 0,
        };
        assert!(Group::Allocated.key(&row) == GroupKey::UnknownAllocation);
        row.entry.is_dir = true;
        assert!(Group::Allocated.key(&row) == GroupKey::Directory);
    }

    #[test]
    fn size_groups_cover_boundaries_and_keep_directories_separate() {
        for (bytes, band) in [
            (0, SizeBand::Empty),
            (1, SizeBand::UnderMiB),
            (1_048_575, SizeBand::UnderMiB),
            (1_048_576, SizeBand::UnderGiB),
            (1_073_741_823, SizeBand::UnderGiB),
            (1_073_741_824, SizeBand::GiBOrMore),
            (u64::MAX, SizeBand::GiBOrMore),
        ] {
            let mut row = hit("entry", bytes);
            assert!(Group::Size.key(&row) == GroupKey::Size(band));
            row.entry.is_dir = true;
            assert!(Group::Size.key(&row) == GroupKey::Directory);
        }
        assert_eq!(
            Group::SameAsSort.resolve(TimePivot::None, Field::Size),
            (Group::Size, TimePivot::None)
        );
    }

    #[test]
    fn extension_sort_retains_rank_ties_and_keeps_missing_extensions_last() {
        let mut hits = [
            hit("a.txt", 0),
            hit("README", 0),
            hit("b.png", 0),
            hit("c.TXT", 0),
        ];
        hits[3].entry.extension = "txt".into();
        for (descending, expected) in [
            (false, ["b.png", "a.txt", "c.TXT", "README"]),
            (true, ["a.txt", "c.TXT", "b.png", "README"]),
        ] {
            assert_eq!(
                names(
                    &hits,
                    TimePivot::None,
                    Sort {
                        field: Field::Extension,
                        descending
                    },
                    SystemTime::UNIX_EPOCH
                ),
                expected
            );
        }
        assert_eq!(
            GroupKey::Extension("txt").compare(&GroupKey::Extension("png"), true),
            Ordering::Less
        );
        assert_eq!(
            GroupKey::NoExtension.compare(&GroupKey::Extension("png"), true),
            Ordering::Greater
        );
    }

    #[test]
    fn same_as_sort_resolves_folder_dates_and_ungrouped_fields() {
        for (field, group, pivot) in [
            (Field::ParentFolder, Group::Folder, TimePivot::None),
            (Field::Extension, Group::Extension, TimePivot::None),
            (Field::Modified, Group::None, TimePivot::Modified),
            (Field::Accessed, Group::None, TimePivot::Accessed),
            (Field::Created, Group::None, TimePivot::Created),
            (Field::Changed, Group::None, TimePivot::Changed),
            (Field::Name, Group::NameInitial, TimePivot::None),
            (Field::Rank, Group::None, TimePivot::None),
        ] {
            assert_eq!(
                Group::SameAsSort.resolve(TimePivot::None, field),
                (group, pivot)
            );
        }
    }

    #[test]
    fn containing_folder_uses_folder_name_before_full_parent_path() {
        let mut hits = vec![hit("a", 0), hit("b", 0), hit("c", 0), hit("d", 0)];
        hits[0].location = SearchLocation::Native("/a/zeta/a".into());
        hits[1].location = SearchLocation::Native("/z/alpha/b".into());
        hits[2].location = SearchLocation::ArchiveMember {
            archive: "/a/alpha/pack.zip".into(),
            member: "nested/c".into(),
            index: 0,
        };
        hits[3].location = SearchLocation::Native("/a/alpha/d".into());
        let sort = Sort {
            field: Field::ParentFolder,
            descending: false,
        };
        assert_eq!(
            names(&hits, TimePivot::None, sort, SystemTime::UNIX_EPOCH),
            ["c", "d", "b", "a"]
        );
        assert_eq!(
            names(
                &hits,
                TimePivot::None,
                Sort {
                    descending: true,
                    ..sort
                },
                SystemTime::UNIX_EPOCH
            ),
            ["a", "b", "c", "d"]
        );
    }

    #[test]
    fn all_fields_keep_exact_values_unknown_last_and_rank_ties_in_both_directions() {
        let mut hits = vec![
            hit("file10", 2),
            hit("file2", 2),
            hit("zero", 0),
            hit("max", u64::MAX),
            hit("unknown", 1),
        ];
        for (i, n) in [2, 2, 0, u64::MAX].into_iter().enumerate() {
            hits[i].entry.allocated_size = Some(n);
            hits[i].entry.hard_links = Some(n);
            hits[i].entry.owner_uid = Some(n);
            hits[i].entry.owner_gid = Some(n);
            let time = SystemTime::UNIX_EPOCH + Duration::from_secs([2, 2, 0, 3][i]);
            hits[i].entry.modified = Some(time);
            hits[i].accessed = Some(time);
            hits[i].entry.created = Some(time);
            hits[i].entry.changed = Some(time);
        }
        hits[4].entry.allocated_size = Some(u64::MAX);
        hits[4].entry.hard_links = Some(u64::MAX);
        hits[4].entry.created = Some(SystemTime::now());
        hits[4].entry.changed = Some(SystemTime::now());
        hits[4].location = SearchLocation::ArchiveMember {
            archive: "/x/a.zip".into(),
            member: "unknown".into(),
            index: 0,
        };
        for field in [
            Field::Allocated,
            Field::HardLinks,
            Field::OwnerId,
            Field::GroupId,
            Field::Modified,
            Field::Accessed,
            Field::Created,
            Field::Changed,
        ] {
            assert_eq!(
                names(
                    &hits,
                    TimePivot::None,
                    Sort {
                        field,
                        descending: false
                    },
                    SystemTime::now()
                ),
                ["zero", "file10", "file2", "max", "unknown"]
            );
            assert_eq!(
                names(
                    &hits,
                    TimePivot::None,
                    Sort {
                        field,
                        descending: true
                    },
                    SystemTime::now()
                ),
                ["max", "file10", "file2", "zero", "unknown"]
            );
        }
        for (field, asc, desc) in [
            (
                Field::Rank,
                vec!["file10", "file2", "zero", "max", "unknown"],
                vec!["unknown", "max", "zero", "file2", "file10"],
            ),
            (
                Field::Name,
                vec!["file2", "file10", "max", "unknown", "zero"],
                vec!["zero", "unknown", "max", "file10", "file2"],
            ),
            (
                Field::Path,
                vec!["file10", "file2", "max", "unknown", "zero"],
                vec!["zero", "unknown", "max", "file2", "file10"],
            ),
            (
                Field::Size,
                vec!["zero", "unknown", "file10", "file2", "max"],
                vec!["max", "file10", "file2", "unknown", "zero"],
            ),
        ] {
            assert_eq!(
                names(
                    &hits,
                    TimePivot::None,
                    Sort {
                        field,
                        descending: false
                    },
                    SystemTime::now()
                ),
                asc
            );
            assert_eq!(
                names(
                    &hits,
                    TimePivot::None,
                    Sort {
                        field,
                        descending: true
                    },
                    SystemTime::now()
                ),
                desc
            );
        }
        for field in Field::ALL {
            for descending in [false, true] {
                let sort = Sort { field, descending };
                assert_eq!(
                    serde_json::from_str::<Sort>(&serde_json::to_string(&sort).unwrap()).unwrap(),
                    sort
                );
            }
        }
    }
    #[test]
    fn age_groups_remain_primary_and_source_rows_never_move() {
        let now = SystemTime::now();
        let mut hits = vec![
            hit("today-large", 7),
            hit("today-small", 1),
            hit("older", u64::MAX),
            hit("unknown", u64::MAX),
        ];
        hits[0].entry.modified = Some(now);
        hits[1].entry.modified = Some(now);
        hits[2].entry.modified = Some(now - Duration::from_secs(400 * 86400));
        let before: Vec<_> = hits.iter().map(|h| h.entry.name.clone()).collect();
        assert_eq!(
            names(
                &hits,
                TimePivot::Modified,
                Sort {
                    field: Field::Size,
                    descending: true
                },
                now
            ),
            ["today-large", "today-small", "older", "unknown"]
        );
        assert_eq!(
            names(
                &hits,
                TimePivot::Modified,
                Sort {
                    field: Field::Size,
                    descending: false
                },
                now
            ),
            ["today-small", "today-large", "older", "unknown"]
        );
        assert_eq!(
            hits.iter()
                .map(|h| h.entry.name.clone())
                .collect::<Vec<_>>(),
            before
        );
    }
    #[cfg(unix)]
    #[test]
    fn full_path_order_retains_non_utf8_distinctions() {
        use std::os::unix::ffi::OsStringExt;
        let mut hits = vec![hit("a", 0), hit("b", 0)];
        hits[0].entry.path = PathBuf::from(std::ffi::OsString::from_vec(b"/x/\xff".to_vec()));
        hits[1].entry.path = PathBuf::from(std::ffi::OsString::from_vec(b"/x/\xfe".to_vec()));
        assert_eq!(
            order(
                &hits,
                TimePivot::None,
                Sort {
                    field: Field::Path,
                    descending: false
                },
                SystemTime::now()
            ),
            [1, 0]
        );
    }
}
