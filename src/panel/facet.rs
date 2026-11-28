//! Quick-filter facets: kind, size and age chips `ANDed` with the text filter.
//!
//! The age rule lives in one place, [`age_deadline`], which both the
//! predicate and the listing's filter-cache expiry use.

use std::time::{Duration, SystemTime};

use super::FileEntry;
use crate::selection_summary::{Kind, kind_of};

const DAY_SECS: u64 = 24 * 60 * 60;

/// The instant an entry modified at `modified` turns `days` old, or `None`
/// if that lies beyond what `SystemTime` can represent.
fn age_deadline(modified: SystemTime, days: u64) -> Option<SystemTime> {
    modified.checked_add(Duration::from_secs(days.saturating_mul(DAY_SECS)))
}

/// A category facet for the quick-filter chips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum KindFacet {
    Folders,
    Images,
    Docs,
    Archives,
    Code,
    EmptyFiles,
    RegularFiles,
    Symlinks,
    BrokenSymlinks,
    #[cfg(unix)]
    ExecutableFiles,
    #[cfg(unix)]
    MultipleHardLinks,
    #[cfg(unix)]
    Special(crate::query::SpecialFileType),
}

/// Active quick-filter facets, `ANDed` with the substring filter. Default is
/// "no facets" (everything passes).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PermissionFacet {
    pub expression: String,
    #[serde(skip)]
    pattern: crate::query::PermissionPattern,
}

#[cfg(unix)]
impl PermissionFacet {
    pub(crate) fn parse(expression: &str) -> Result<Self, crate::query::QueryError> {
        Ok(Self {
            expression: expression.to_string(),
            pattern: crate::query::parse_permissions(expression)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize)]
pub struct FacetSet {
    pub kind: Option<KindFacet>,
    pub kinds: [bool; 8],
    pub extensions: std::sync::Arc<[String]>,
    pub excluded_extensions: std::sync::Arc<[String]>,
    pub excluded_names: std::sync::Arc<[String]>,
    pub excluded_directories: std::sync::Arc<[String]>,
    /// Minimum file size in bytes (folders are not filtered by size).
    pub min_size: Option<u64>,
    pub permissions: Option<std::sync::Arc<PermissionFacet>>,
    pub owner_uid: Option<(u64, bool)>,
    pub group_gid: Option<(u64, bool)>,
    pub max_size: Option<u64>,
    pub min_allocated: Option<u64>,
    pub max_allocated: Option<u64>,
    pub min_links: Option<u64>,
    pub max_links: Option<u64>,
    #[serde(serialize_with = "serialize_date")]
    pub accessed_after: Option<chrono::NaiveDate>,
    #[serde(serialize_with = "serialize_date")]
    pub accessed_before: Option<chrono::NaiveDate>,
    #[serde(serialize_with = "serialize_date")]
    pub created_after: Option<chrono::NaiveDate>,
    #[serde(serialize_with = "serialize_date")]
    pub created_before: Option<chrono::NaiveDate>,
    #[serde(serialize_with = "serialize_date")]
    pub changed_after: Option<chrono::NaiveDate>,
    #[serde(serialize_with = "serialize_date")]
    pub changed_before: Option<chrono::NaiveDate>,
    #[serde(serialize_with = "serialize_date")]
    pub modified_after: Option<chrono::NaiveDate>,
    #[serde(serialize_with = "serialize_date")]
    pub modified_before: Option<chrono::NaiveDate>,
    /// Maximum age in days by mtime (entries with unknown mtime fail this).
    pub max_age_days: Option<u64>,
    /// Minimum age in days by mtime: the entry must be at least this old
    /// (entries with unknown mtime fail this). Drives the "Older" chip.
    pub min_age_days: Option<u64>,
}

fn serialize_date<S: serde::Serializer>(
    date: &Option<chrono::NaiveDate>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match date {
        Some(date) => serializer.serialize_some(&date.to_string()),
        None => serializer.serialize_none(),
    }
}

impl FacetSet {
    pub(crate) const KINDS: [Kind; 8] = [
        Kind::Folder,
        Kind::Image,
        Kind::Video,
        Kind::Audio,
        Kind::Document,
        Kind::Code,
        Kind::Archive,
        Kind::Other,
    ];

    pub(crate) fn selected_kinds(&self) -> impl Iterator<Item = Kind> + '_ {
        Self::KINDS
            .into_iter()
            .zip(self.kinds)
            .filter_map(|(kind, selected)| selected.then_some(kind))
    }

    pub(crate) fn toggle_category(&mut self, kind: Kind) {
        if let Some(previous) = self.kind.take().and_then(KindFacet::file_kind) {
            self.kinds[Self::KINDS
                .iter()
                .position(|&item| item == previous)
                .unwrap()] = true;
        }
        let index = Self::KINDS.iter().position(|&item| item == kind).unwrap();
        self.kinds[index] = !self.kinds[index];
    }

    /// Whether an entry modified at `modified` passes the age facets at
    /// `now`. A future mtime counts as fresh: it passes "max age" and fails
    /// "min age".
    pub(super) fn age_passes(&self, modified: SystemTime, now: SystemTime) -> bool {
        let within_max = self
            .max_age_days
            .is_none_or(|days| age_deadline(modified, days).is_none_or(|deadline| now <= deadline));
        let old_enough = self.min_age_days.is_none_or(|days| {
            age_deadline(modified, days).is_some_and(|deadline| now >= deadline)
        });
        within_max && old_enough
    }

    /// The next instant after `now` at which `age_passes` flips for an entry
    /// modified at `modified`, so a cached filter result can expire on time.
    fn age_transition(&self, modified: SystemTime, now: SystemTime) -> Option<SystemTime> {
        let max = self
            .max_age_days
            .and_then(|days| age_deadline(modified, days)?.checked_add(Duration::from_nanos(1)));
        let min = self
            .min_age_days
            .and_then(|days| age_deadline(modified, days));
        [max, min]
            .into_iter()
            .flatten()
            .filter(|deadline| *deadline > now)
            .min()
    }

    pub fn is_empty(&self) -> bool {
        self.kind.is_none()
            && !self.kinds.contains(&true)
            && self.extensions.is_empty()
            && self.excluded_extensions.is_empty()
            && self.excluded_names.is_empty()
            && self.excluded_directories.is_empty()
            && self.min_size.is_none()
            && self.permissions.is_none()
            && self.owner_uid.is_none()
            && self.group_gid.is_none()
            && self.max_size.is_none()
            && self.min_allocated.is_none()
            && self.max_allocated.is_none()
            && self.min_links.is_none()
            && self.max_links.is_none()
            && self.accessed_after.is_none()
            && self.accessed_before.is_none()
            && self.created_after.is_none()
            && self.created_before.is_none()
            && self.changed_after.is_none()
            && self.changed_before.is_none()
            && self.modified_after.is_none()
            && self.modified_before.is_none()
            && self.max_age_days.is_none()
            && self.min_age_days.is_none()
    }

    pub fn active_count(&self) -> usize {
        usize::from(self.kind.is_some() || self.kinds.contains(&true))
            + usize::from(!self.extensions.is_empty() || !self.excluded_extensions.is_empty())
            + usize::from(!self.excluded_names.is_empty() || !self.excluded_directories.is_empty())
            + usize::from(self.min_size.is_some())
            + usize::from(self.permissions.is_some())
            + usize::from(self.owner_uid.is_some() || self.group_gid.is_some())
            + usize::from(self.max_size.is_some())
            + usize::from(self.min_allocated.is_some() || self.max_allocated.is_some())
            + usize::from(self.min_links.is_some() || self.max_links.is_some())
            + usize::from(self.accessed_after.is_some() || self.accessed_before.is_some())
            + usize::from(self.created_after.is_some() || self.created_before.is_some())
            + usize::from(self.changed_after.is_some() || self.changed_before.is_some())
            + usize::from(self.modified_after.is_some() || self.modified_before.is_some())
            + usize::from(self.max_age_days.is_some())
            + usize::from(self.min_age_days.is_some())
    }
}

pub fn filter_is_active(search_query: &str, facets: &FacetSet) -> bool {
    !crate::name_filter::normalized_query(search_query).is_empty() || !facets.is_empty()
}

/// The [`Kind`] a chip selects.
impl KindFacet {
    pub(crate) const fn file_kind(self) -> Option<Kind> {
        Some(match self {
            Self::Folders => Kind::Folder,
            Self::Images => Kind::Image,
            Self::Docs => Kind::Document,
            Self::Archives => Kind::Archive,
            Self::Code => Kind::Code,
            Self::RegularFiles | Self::EmptyFiles | Self::Symlinks | Self::BrokenSymlinks => {
                return None;
            }
            #[cfg(unix)]
            Self::ExecutableFiles | Self::MultipleHardLinks | Self::Special(_) => {
                return None;
            }
        })
    }
}

fn is_regular_file(entry: &FileEntry) -> bool {
    !entry.is_dir
        && !entry.is_symlink()
        && matches!(
            &entry.identity,
            super::ListingIdentity::Captured(identity)
                if identity.exists && identity.kind == Some(crate::path_identity::PathKind::File)
        )
}

/// Whether `entry` passes all active facets, relative to `now`. Pure.
pub fn facet_matches(entry: &FileEntry, facets: &FacetSet, now: SystemTime) -> bool {
    if facets.owner_uid.is_some_and(|(uid, exclude)| {
        !entry
            .owner_uid
            .is_some_and(|actual| (actual == uid) != exclude)
    }) || facets.group_gid.is_some_and(|(gid, exclude)| {
        !entry
            .owner_gid
            .is_some_and(|actual| (actual == gid) != exclude)
    }) {
        return false;
    }
    if let Some(permissions) = &facets.permissions {
        let mode = entry.lexical_unix_mode();
        if !mode.is_some_and(|mode| permissions.pattern.matches(mode)) {
            return false;
        }
    }
    if !entry.is_dir
        && facets
            .excluded_extensions
            .iter()
            .any(|extension| crate::query::extension_matches(&entry.name_lower, extension))
    {
        return false;
    }
    if !facets.extensions.is_empty()
        && (entry.is_dir
            || !facets
                .extensions
                .iter()
                .any(|extension| crate::query::extension_matches(&entry.name_lower, extension)))
    {
        return false;
    }
    if facets.kinds.contains(&true) {
        let actual = kind_of(entry);
        if !facets.selected_kinds().any(|kind| kind == actual) {
            return false;
        }
    }
    if let Some(kind) = facets.kind {
        // Classified by the same table saved queries use (`type:` predicates
        // built by `query::from_panel_filter`), so a saved filter matches
        // exactly what the chip shows. Folders are only ever `Folder`, so a
        // folder named `backup.zip` never passes the Archives chip.
        let ok = match kind {
            KindFacet::RegularFiles => is_regular_file(entry),
            KindFacet::EmptyFiles => !entry.is_dir && entry.size == 0,
            KindFacet::Symlinks => entry.is_symlink(),
            KindFacet::BrokenSymlinks => entry
                .symlink
                .as_ref()
                .is_some_and(|link| matches!(link.state, super::LinkTargetState::Missing)),
            #[cfg(unix)]
            KindFacet::ExecutableFiles => {
                is_regular_file(entry)
                    && entry
                        .permissions
                        .as_ref()
                        .and_then(crate::query::unix_mode)
                        .is_some_and(|mode| mode & 0o111 != 0)
            }
            #[cfg(unix)]
            KindFacet::MultipleHardLinks => entry.hard_link_count().is_some_and(|count| count >= 2),
            #[cfg(unix)]
            KindFacet::Special(special) => {
                use std::os::unix::fs::PermissionsExt;
                !entry.is_symlink()
                    && entry
                        .permissions
                        .as_ref()
                        .is_some_and(|permissions| permissions.mode() & 0o170000 == special.bits())
            }
            _ => kind.file_kind() == Some(kind_of(entry)),
        };
        if !ok {
            return false;
        }
    }
    if let Some(min) = facets.min_size {
        // Folders are not filtered by size (their byte size is 0 here).
        if !entry.is_dir && entry.size < min {
            return false;
        }
    }
    if !entry.is_dir && facets.max_size.is_some_and(|max| entry.size > max) {
        return false;
    }
    if (facets.min_allocated.is_some() || facets.max_allocated.is_some())
        && !entry.allocated_bytes().is_some_and(|bytes| {
            facets.min_allocated.is_none_or(|min| bytes >= min)
                && facets.max_allocated.is_none_or(|max| bytes <= max)
        })
    {
        return false;
    }
    if (facets.min_links.is_some() || facets.max_links.is_some())
        && !entry.hard_link_count().is_some_and(|count| {
            facets.min_links.is_none_or(|min| count >= min)
                && facets.max_links.is_none_or(|max| count <= max)
        })
    {
        return false;
    }
    for (time, after, before) in [
        (
            entry.accessed,
            facets.accessed_after,
            facets.accessed_before,
        ),
        (entry.created, facets.created_after, facets.created_before),
        (entry.changed, facets.changed_after, facets.changed_before),
        (
            entry.modified,
            facets.modified_after,
            facets.modified_before,
        ),
    ] {
        if (after.is_some() || before.is_some())
            && !time.is_some_and(|time| {
                let midnight = |date: chrono::NaiveDate| {
                    SystemTime::from(date.and_time(chrono::NaiveTime::MIN).and_utc())
                };
                after.is_none_or(|date| time > midnight(date))
                    && before.is_none_or(|date| time < midnight(date))
            })
        {
            return false;
        }
    }
    // Unknown mtime fails any active age facet.
    let no_age_facet = facets.max_age_days.is_none() && facets.min_age_days.is_none();
    no_age_facet
        || entry
            .modified
            .is_some_and(|modified| facets.age_passes(modified, now))
}

/// The earliest instant after `now` at which any entry's age-facet verdict
/// changes. `None` when no age facet is active or nothing will change.
pub(super) fn next_age_transition(
    entries: &[FileEntry],
    facets: &FacetSet,
    now: SystemTime,
) -> Option<SystemTime> {
    if facets.max_age_days.is_none() && facets.min_age_days.is_none() {
        return None;
    }
    entries
        .iter()
        .filter_map(|entry| entry.modified)
        .filter_map(|modified| facets.age_transition(modified, now))
        .min()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    #[test]
    fn age_verdict_flips_exactly_at_the_reported_transition() {
        let modified = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let now = modified + Duration::from_secs(60);
        for facets in [
            FacetSet {
                max_age_days: Some(1),
                ..FacetSet::default()
            },
            FacetSet {
                min_age_days: Some(1),
                ..FacetSet::default()
            },
        ] {
            let at = facets.age_transition(modified, now).expect("a future flip");
            let before = at - Duration::from_nanos(1);
            assert_eq!(
                facets.age_passes(modified, now),
                facets.age_passes(modified, before)
            );
            assert_ne!(
                facets.age_passes(modified, before),
                facets.age_passes(modified, at)
            );
        }
    }

    fn entry(name: &str, is_dir: bool) -> FileEntry {
        let extension = if is_dir {
            String::new()
        } else {
            std::path::Path::new(name)
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default()
        };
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
            path: std::path::PathBuf::from(format!("/t/{name}")),
            identity: super::super::ListingIdentity::Unavailable,
            is_dir,
            size: 1,
            extension,
            modified: None,
            modified_str: String::new(),
            size_str: String::new(),
        }
    }

    fn chip(kind: KindFacet) -> FacetSet {
        FacetSet {
            kind: Some(kind),
            ..FacetSet::default()
        }
    }

    #[test]
    fn kind_chips_agree_with_saved_query_kinds() {
        let now = UNIX_EPOCH;
        for (name, kind, expected) in [
            ("sheet.xlsx", KindFacet::Docs, true),
            ("data.csv", KindFacet::Docs, true),
            ("deck.pptx", KindFacet::Docs, true),
            ("page.html", KindFacet::Code, true),
            ("disk.dmg", KindFacet::Archives, true),
            ("clip.mp4", KindFacet::Images, false),
            ("pic.png", KindFacet::Images, true),
        ] {
            let e = entry(name, false);
            assert_eq!(facet_matches(&e, &chip(kind), now), expected, "{name}");
            let saved = crate::query::from_panel_filter("", &chip(kind));
            assert_eq!(saved.matches(&e, now), expected, "{name} (saved)");
        }
    }

    #[test]
    fn folders_named_like_files_fail_file_kind_chips() {
        let now = UNIX_EPOCH;
        for (name, kind) in [
            ("backup.zip", KindFacet::Archives),
            ("photos.jpg", KindFacet::Images),
            ("three.js", KindFacet::Code),
            ("notes.md", KindFacet::Docs),
        ] {
            let mut e = entry(name, true);
            // Even with an extension recorded, a folder is a folder.
            e.extension = name.rsplit('.').next().unwrap().to_string();
            assert!(!facet_matches(&e, &chip(kind), now), "{name}");
            assert!(facet_matches(&e, &chip(KindFacet::Folders), now));
        }
    }

    #[test]
    fn future_mtime_is_fresh() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let future = now + Duration::from_secs(3600);
        let max = FacetSet {
            max_age_days: Some(1),
            ..FacetSet::default()
        };
        let min = FacetSet {
            min_age_days: Some(1),
            ..FacetSet::default()
        };
        assert!(max.age_passes(future, now));
        assert!(!min.age_passes(future, now));
    }

    #[test]
    fn with_both_age_facets_the_earlier_flip_comes_first() {
        let modified = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let facets = FacetSet {
            max_age_days: Some(7),
            min_age_days: Some(1),
            ..FacetSet::default()
        };
        let one_day = modified + Duration::from_secs(DAY_SECS);
        let past_week = modified + Duration::from_secs(7 * DAY_SECS) + Duration::from_nanos(1);

        let fresh = modified + Duration::from_secs(60);
        assert_eq!(facets.age_transition(modified, fresh), Some(one_day));
        assert!(!facets.age_passes(modified, fresh));
        assert!(facets.age_passes(modified, one_day));
        assert_eq!(facets.age_transition(modified, one_day), Some(past_week));
        assert!(!facets.age_passes(modified, past_week));
        assert_eq!(facets.age_transition(modified, past_week), None);
    }

    #[test]
    fn next_age_transition_is_the_earliest_over_dated_entries() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let dated = |name: &str, ago_secs: Option<u64>| {
            let mut e = entry(name, false);
            e.modified = ago_secs.map(|ago| now - Duration::from_secs(ago));
            e
        };
        let entries = [
            dated("unknown", None),
            dated("newer", Some(3_600)),
            dated("older", Some(36_000)),
        ];

        let size_only = FacetSet {
            min_size: Some(1),
            ..FacetSet::default()
        };
        assert_eq!(next_age_transition(&entries, &size_only, now), None);

        let recent = FacetSet {
            max_age_days: Some(1),
            ..FacetSet::default()
        };
        let older_leaves = now - Duration::from_secs(36_000)
            + Duration::from_secs(DAY_SECS)
            + Duration::from_nanos(1);
        assert_eq!(
            next_age_transition(&entries, &recent, now),
            Some(older_leaves)
        );
        assert_eq!(next_age_transition(&entries[..1], &recent, now), None);
    }
}

#[cfg(all(test, unix))]
#[test]
fn special_file_facets_use_observed_lexical_kind() {
    use crate::query::SpecialFileType;
    let root = crate::testutil::TempDir::new();
    let fifo = root.path().join("fifo");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let socket = root.path().join("socket");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let link = root.path().join("link");
    std::os::unix::fs::symlink(&fifo, &link).unwrap();
    let fifo = FileEntry::observe_lexical(fifo).unwrap();
    let socket = FileEntry::observe_lexical(socket).unwrap();
    let link = FileEntry::observe_lexical(link).unwrap();
    let now = SystemTime::UNIX_EPOCH;
    for (kind, yes, no) in [
        (SpecialFileType::Fifo, &fifo, &socket),
        (SpecialFileType::Socket, &socket, &fifo),
    ] {
        let facets = FacetSet {
            kind: Some(KindFacet::Special(kind)),
            ..Default::default()
        };
        assert!(facet_matches(yes, &facets, now));
        assert!(!facet_matches(no, &facets, now));
        assert!(!facet_matches(&link, &facets, now));
        assert_eq!(
            crate::query::from_panel_filter("", &facets).predicates,
            [crate::query::Predicate::SpecialFileType(kind)]
        );
    }
}

#[cfg(all(test, unix))]
#[test]
fn permission_facet_reads_symlink_mode_without_following_target() {
    use std::os::unix::fs::PermissionsExt;
    let root = crate::testutil::TempDir::new();
    let file = root.file("file", "data");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let link = root.path().join("link");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    let file = FileEntry::observe_lexical(file).unwrap();
    let link = FileEntry::observe_lexical(link).unwrap();
    let facets = FacetSet {
        permissions: Some(std::sync::Arc::new(PermissionFacet::parse("ux+").unwrap())),
        ..Default::default()
    };
    assert!(!facet_matches(&file, &facets, SystemTime::UNIX_EPOCH));
    assert!(facet_matches(&link, &facets, SystemTime::UNIX_EPOCH));
    let query = crate::query::from_panel_filter("", &facets);
    assert_eq!(query.to_expression(), "perm:ux+");
}
