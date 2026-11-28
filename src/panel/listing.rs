use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use super::facet::next_age_transition;
use super::{DirStatus, FacetSet, FileEntry, facet_matches};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ListingRevision(u64);

impl ListingRevision {
    pub(super) const fn value(self) -> u64 {
        self.0
    }
}

struct FilterCache {
    revision: ListingRevision,
    query: String,
    facets: FacetSet,
    valid_until: Option<SystemTime>,
    indices: Arc<[usize]>,
}

impl FilterCache {
    fn stale() -> Self {
        Self {
            revision: ListingRevision(u64::MAX),
            query: String::new(),
            facets: FacetSet::default(),
            valid_until: None,
            indices: Arc::from([]),
        }
    }
}

pub(super) struct ListingState {
    binding: PathBuf,
    entries: Vec<FileEntry>,
    status: DirStatus,
    revision: ListingRevision,
    filter_cache: RefCell<FilterCache>,
}

impl Default for ListingState {
    fn default() -> Self {
        Self::new(PathBuf::new())
    }
}

impl ListingState {
    pub(super) fn new(binding: PathBuf) -> Self {
        Self {
            binding,
            entries: Vec::new(),
            status: DirStatus::Empty,
            revision: ListingRevision(0),
            filter_cache: RefCell::new(FilterCache::stale()),
        }
    }

    pub(super) fn binding(&self) -> &Path {
        &self.binding
    }

    pub(super) fn entries(&self) -> &[FileEntry] {
        &self.entries
    }

    pub(super) const fn status(&self) -> DirStatus {
        self.status
    }

    pub(super) const fn revision(&self) -> ListingRevision {
        self.revision
    }

    pub(super) fn replace(&mut self, binding: PathBuf, entries: Vec<FileEntry>, status: DirStatus) {
        self.binding = binding;
        self.entries = entries;
        self.status = status;
        self.bump_revision();
    }

    /// Publish an incomplete read for `binding`.
    ///
    /// A failure for the current binding keeps its last complete snapshot.
    /// A failure after navigation must retire the previous directory's rows
    /// immediately so they cannot be acted on under the new breadcrumb.
    /// Retire prior rows under a new breadcrumb while an async listing is in flight.
    pub(super) fn begin_loading(&mut self, binding: PathBuf) -> bool {
        if self.binding == binding && self.status == DirStatus::Loading {
            return false;
        }
        let changed = self.binding != binding
            || !self.entries.is_empty()
            || self.status != DirStatus::Loading;
        self.binding = binding;
        self.entries.clear();
        self.status = DirStatus::Loading;
        if changed {
            self.bump_revision();
        }
        changed
    }

    pub(super) fn mark_incomplete(&mut self, binding: PathBuf, status: DirStatus) -> bool {
        debug_assert!(matches!(
            status,
            DirStatus::Denied
                | DirStatus::Unavailable
                | DirStatus::Gone
                | DirStatus::Partial
                | DirStatus::Loading
        ));
        if self.binding != binding {
            self.binding = binding;
            self.entries.clear();
            self.status = status;
            self.bump_revision();
            return true;
        }
        if self.status != status {
            self.status = status;
            self.bump_revision();
        }
        false
    }

    pub(super) fn resort(&mut self, sort: impl FnOnce(&mut [FileEntry])) {
        sort(&mut self.entries);
        self.bump_revision();
    }

    const fn bump_revision(&mut self) {
        self.revision = ListingRevision(
            self.revision
                .0
                .checked_add(1)
                .expect("listing revision space exhausted"),
        );
    }

    pub(super) fn filtered_snapshot(&self, query: &str, facets: FacetSet) -> Arc<[usize]> {
        self.filtered_snapshot_at(query, facets, SystemTime::now())
    }

    pub(super) fn filtered_snapshot_at(
        &self,
        query: &str,
        facets: FacetSet,
        now: SystemTime,
    ) -> Arc<[usize]> {
        let query = crate::name_filter::normalized_query(query);
        let narrowed_from = {
            let cache = self.filter_cache.borrow();
            let time_valid = cache.valid_until.is_none_or(|deadline| now < deadline);
            let indices_valid = cache
                .indices
                .last()
                .is_none_or(|index| *index < self.entries.len());
            let reusable = cache.revision == self.revision
                && cache.facets == facets
                && time_valid
                && indices_valid;
            if reusable && cache.query == query {
                return Arc::clone(&cache.indices);
            }
            // A fuzzy pattern that only gained characters matches a subset of
            // what it matched before, so only the previous hits are rescanned.
            (reusable
                && query.starts_with(cache.query.as_str())
                && crate::name_filter::is_fuzzy_query(&cache.query)
                && crate::name_filter::is_fuzzy_query(query))
            .then(|| (Arc::clone(&cache.indices), cache.valid_until))
        };

        let _latency =
            crate::measurement::LatencyGuard::new(crate::measurement::MetricName::FilterResponse);
        let matcher = crate::name_filter::NameMatcher::new(query, false);
        let (indices, valid_until): (Arc<[usize]>, _) = match narrowed_from {
            Some((previous, valid_until)) => (
                previous
                    .iter()
                    .copied()
                    .filter(|&index| matcher.is_match(&self.entries[index].name))
                    .collect::<Vec<_>>()
                    .into(),
                valid_until,
            ),
            None => {
                let compile_exclusions = |masks: &[String]| {
                    masks
                        .iter()
                        .map(|mask| crate::query::compile_name_glob(mask, false))
                        .collect::<Result<Vec<_>, _>>()
                };
                let excluded_names = compile_exclusions(&facets.excluded_names);
                let excluded_directories = compile_exclusions(&facets.excluded_directories);
                let no_facets = facets.is_empty();
                let indices = self
                    .entries
                    .iter()
                    .enumerate()
                    .filter(|(_, entry)| matcher.is_match(&entry.name))
                    .filter(|(_, entry)| {
                        let exclusions = if entry.is_dir && !entry.is_symlink() {
                            &excluded_directories
                        } else if !entry.is_dir {
                            &excluded_names
                        } else {
                            return true;
                        };
                        exclusions.as_ref().is_ok_and(|patterns| {
                            !patterns.iter().any(|pattern| pattern.is_match(&entry.name))
                        })
                    })
                    .filter(|(_, entry)| no_facets || facet_matches(entry, &facets, now))
                    .map(|(index, _)| index)
                    .collect::<Vec<_>>()
                    .into();
                (indices, next_age_transition(&self.entries, &facets, now))
            }
        };
        *self.filter_cache.borrow_mut() = FilterCache {
            revision: self.revision,
            query: query.to_string(),
            facets,
            valid_until,
            indices: Arc::clone(&indices),
        };
        indices
    }

    #[cfg(test)]
    pub(super) fn replace_for_test(&mut self, entries: Vec<FileEntry>) {
        let status = if entries.is_empty() {
            DirStatus::Empty
        } else {
            DirStatus::Listed
        };
        self.replace(self.binding.clone(), entries, status);
    }

    #[cfg(test)]
    pub(super) fn mutate_for_test(&mut self, mutate: impl FnOnce(&mut Vec<FileEntry>)) {
        mutate(&mut self.entries);
        self.bump_revision();
    }

    #[cfg(test)]
    pub(super) fn push_for_test(&mut self, entry: FileEntry) {
        self.mutate_for_test(|entries| entries.push(entry));
    }

    #[cfg(test)]
    pub(super) fn mutate_entries_without_revision_for_test(
        &mut self,
        mutate: impl FnOnce(&mut Vec<FileEntry>),
    ) {
        mutate(&mut self.entries);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

    fn entry(name: &str, modified: SystemTime) -> FileEntry {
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
            path: PathBuf::from("/test").join(name),
            identity: crate::panel::ListingIdentity::Unavailable,
            is_dir: false,
            size: 1,
            extension: String::new(),
            modified: Some(modified),
            modified_str: String::new(),
            size_str: String::new(),
        }
    }

    #[test]
    fn typing_narrows_from_previous_hits_exactly_like_a_full_rescan() {
        let names = [
            "file-1.txt",
            "File-2.rs",
            "fi le",
            "notes.md",
            "^a$",
            "a | b",
            "f",
            "éfil",
            "test.rs",
        ];
        let mut listing = ListingState::default();
        listing.replace_for_test(
            names
                .into_iter()
                .map(|name| entry(name, UNIX_EPOCH))
                .collect(),
        );
        let full = |query: &str| -> Vec<usize> {
            let matcher = crate::name_filter::NameMatcher::new(
                crate::name_filter::normalized_query(query),
                false,
            );
            (0..names.len())
                .filter(|&i| matcher.is_match(names[i]))
                .collect()
        };
        for query in [
            "", "f", "fi", "fil", "file", "file ", "file |", "file | n", "f", "f ", "f i", "!",
            "!f", "'f", "'fi", "^", "^a", "^a$", "t", "te", "test.rs$", "", "e", "é", "éf",
        ] {
            let snapshot = listing.filtered_snapshot_at(query, FacetSet::default(), UNIX_EPOCH);
            assert_eq!(&*snapshot, full(query).as_slice(), "query {query:?}");
        }
    }

    #[test]
    fn conjunction_cache_tracks_precedence_and_incomplete_terms() {
        let mut listing = ListingState::default();
        listing.replace_for_test(
            ["main.rs", "test.rs", "test.toml", "a | b.rs"]
                .into_iter()
                .map(|name| entry(name, UNIX_EPOCH))
                .collect(),
        );
        for (query, expected) in [
            (".rs$ && !^test", vec![0, 3]),
            (".rs$ && !^test | .toml$", vec![0, 2, 3]),
            (r#".rs$ && "a | b""#, vec![3]),
            (".rs$ | .toml$ &&", vec![]),
        ] {
            let snapshot = listing.filtered_snapshot_at(query, FacetSet::default(), UNIX_EPOCH);
            assert_eq!(&*snapshot, expected.as_slice());
            assert!(Arc::ptr_eq(
                &snapshot,
                &listing.filtered_snapshot_at(query, FacetSet::default(), UNIX_EPOCH)
            ));
        }
    }

    #[test]
    fn quoted_alternative_cache_does_not_split_literal_pipes() {
        let mut listing = ListingState::default();
        listing.replace_for_test(
            ["a | b", "a", "main.rs", "^a$"]
                .into_iter()
                .map(|name| entry(name, UNIX_EPOCH))
                .collect(),
        );
        for (query, expected) in [
            (r#""a | b" | .rs$"#, vec![0, 2]),
            (r#".rs$ | "^a$""#, vec![2, 3]),
            (r#""a | b"#, vec![]),
        ] {
            let snapshot = listing.filtered_snapshot_at(query, FacetSet::default(), UNIX_EPOCH);
            assert_eq!(&*snapshot, expected.as_slice());
            assert!(Arc::ptr_eq(
                &snapshot,
                &listing.filtered_snapshot_at(query, FacetSet::default(), UNIX_EPOCH)
            ));
        }
    }

    #[test]
    fn alternative_filters_cache_the_full_expression_and_reject_partial_branches() {
        let mut listing = ListingState::default();
        listing.replace_for_test(
            ["main.rs", "Cargo.toml", "notes.txt", "a-b"]
                .into_iter()
                .map(|name| entry(name, UNIX_EPOCH))
                .collect(),
        );
        for (query, expected) in [
            (".rs$ | .toml$", vec![0, 1]),
            ("ab | .txt$", vec![2, 3]),
            (".rs$ |", vec![]),
            ("'main.rs | Cargo.toml", vec![]),
        ] {
            let snapshot = listing.filtered_snapshot_at(query, FacetSet::default(), UNIX_EPOCH);
            assert_eq!(&*snapshot, expected.as_slice());
            assert!(Arc::ptr_eq(
                &snapshot,
                &listing.filtered_snapshot_at(query, FacetSet::default(), UNIX_EPOCH)
            ));
        }
    }

    #[test]
    fn negated_name_filter_cache_respects_quote_and_anchor_changes() {
        let mut listing = ListingState::default();
        listing.replace_for_test(
            ["temp.txt", "keep.tmp", "keep.txt", "!temp"]
                .into_iter()
                .map(|name| entry(name, UNIX_EPOCH))
                .collect(),
        );
        for (query, expected) in [
            ("!temp", vec![1, 2]),
            ("!^temp", vec![1, 2, 3]),
            ("!.tmp$", vec![0, 2, 3]),
            ("'!temp", vec![3]),
            ("!", vec![]),
        ] {
            let snapshot = listing.filtered_snapshot_at(query, FacetSet::default(), UNIX_EPOCH);
            assert_eq!(&*snapshot, expected.as_slice());
            assert!(Arc::ptr_eq(
                &snapshot,
                &listing.filtered_snapshot_at(query, FacetSet::default(), UNIX_EPOCH)
            ));
        }
    }

    #[test]
    fn anchored_cache_distinguishes_prefix_suffix_whole_and_quoted_marker() {
        let mut listing = ListingState::default();
        listing.replace_for_test(
            ["ab", "a-b", "xab", "abx", "ab\n", "ab$"]
                .into_iter()
                .map(|name| entry(name, UNIX_EPOCH))
                .collect(),
        );
        for (query, expected) in [
            ("^ab", vec![0, 3, 4, 5]),
            ("ab$", vec![0, 2]),
            ("^ab$", vec![0]),
            ("'ab$", vec![5]),
            ("^$", vec![]),
        ] {
            let snapshot = listing.filtered_snapshot_at(query, FacetSet::default(), UNIX_EPOCH);
            assert_eq!(&*snapshot, expected.as_slice());
            assert!(Arc::ptr_eq(
                &snapshot,
                &listing.filtered_snapshot_at(query, FacetSet::default(), UNIX_EPOCH)
            ));
        }
    }

    #[test]
    fn literal_filter_cache_tracks_prefix_and_significant_trailing_spaces() {
        let mut listing = ListingState::default();
        listing.replace_for_test(vec![
            entry("a-b", UNIX_EPOCH),
            entry("ab", UNIX_EPOCH),
            entry("ab ", UNIX_EPOCH),
        ]);
        assert_eq!(
            &*listing.filtered_snapshot_at("ab", FacetSet::default(), UNIX_EPOCH),
            &[0, 1, 2]
        );
        assert_eq!(
            &*listing.filtered_snapshot_at("'ab", FacetSet::default(), UNIX_EPOCH),
            &[1, 2]
        );
        let spaced = listing.filtered_snapshot_at("'ab ", FacetSet::default(), UNIX_EPOCH);
        assert_eq!(&*spaced, &[2]);
        let warm = listing.filtered_snapshot_at("'ab ", FacetSet::default(), UNIX_EPOCH);
        assert!(Arc::ptr_eq(&spaced, &warm));
        assert_eq!(
            &*listing.filtered_snapshot_at("'ab", FacetSet::default(), UNIX_EPOCH),
            &[1, 2]
        );
    }

    #[test]
    fn warm_filter_returns_the_same_shared_snapshot() {
        let mut listing = ListingState::default();
        listing.replace_for_test(vec![entry("alpha", UNIX_EPOCH)]);

        let first = listing.filtered_snapshot_at("al", FacetSet::default(), UNIX_EPOCH);
        let second = listing.filtered_snapshot_at("al", FacetSet::default(), UNIX_EPOCH);
        assert!(Arc::ptr_eq(&first, &second));

        listing.push_for_test(entry("alps", UNIX_EPOCH));
        let changed = listing.filtered_snapshot_at("al", FacetSet::default(), UNIX_EPOCH);
        assert!(!Arc::ptr_eq(&first, &changed));
        assert_eq!(&*changed, &[0, 1]);
    }

    #[test]
    fn resort_bumps_revision_and_invalidates_the_filter_snapshot() {
        let mut listing = ListingState::default();
        listing.replace_for_test(vec![entry("beta", UNIX_EPOCH), entry("alpha", UNIX_EPOCH)]);
        let revision = listing.revision();
        let before = listing.filtered_snapshot_at("", FacetSet::default(), UNIX_EPOCH);

        listing.resort(|entries| entries.sort_by(|a, b| a.name.cmp(&b.name)));

        assert_eq!(listing.revision().value(), revision.value() + 1);
        let after = listing.filtered_snapshot_at("", FacetSet::default(), UNIX_EPOCH);
        assert!(!Arc::ptr_eq(&before, &after));
        assert_eq!(listing.entries()[0].name, "alpha");
    }

    #[test]
    #[should_panic(expected = "listing revision space exhausted")]
    fn revision_exhaustion_fails_closed_instead_of_wrapping() {
        let mut listing = ListingState {
            revision: ListingRevision(u64::MAX),
            ..ListingState::default()
        };
        listing.resort(|_| {});
    }

    #[test]
    fn incomplete_read_for_same_binding_preserves_last_complete_rows() {
        let binding = PathBuf::from("/test");
        let mut listing = ListingState::new(binding.clone());
        listing.replace(
            binding.clone(),
            vec![entry("alpha", UNIX_EPOCH)],
            DirStatus::Listed,
        );

        assert!(!listing.mark_incomplete(binding, DirStatus::Denied));
        assert_eq!(listing.entries().len(), 1);
        assert_eq!(listing.status(), DirStatus::Denied);
    }

    #[test]
    fn incomplete_read_for_new_binding_retires_rows_and_filter_snapshot() {
        let mut listing = ListingState::new(PathBuf::from("/test"));
        listing.replace_for_test(vec![entry("alpha", UNIX_EPOCH)]);
        let old_revision = listing.revision();
        let old_filter = listing.filtered_snapshot_at("", FacetSet::default(), UNIX_EPOCH);

        assert!(listing.mark_incomplete(PathBuf::from("/missing"), DirStatus::Gone));

        assert_eq!(listing.binding(), Path::new("/missing"));
        assert!(listing.entries().is_empty());
        assert_eq!(listing.status(), DirStatus::Gone);
        assert_ne!(listing.revision(), old_revision);
        let new_filter = listing.filtered_snapshot_at("", FacetSet::default(), UNIX_EPOCH);
        assert!(new_filter.is_empty());
        assert!(!Arc::ptr_eq(&old_filter, &new_filter));
    }

    #[test]
    fn age_filter_invalidates_at_its_real_transition() {
        let modified = UNIX_EPOCH + Duration::from_secs(100);
        let mut listing = ListingState::default();
        listing.replace_for_test(vec![entry("report", modified)]);
        let facets = FacetSet {
            min_age_days: Some(1),
            ..FacetSet::default()
        };
        let before = modified + Duration::from_secs(24 * 60 * 60 - 1);
        let at_boundary = modified + Duration::from_secs(24 * 60 * 60);

        let fresh = listing.filtered_snapshot_at("", facets.clone(), before);
        assert!(fresh.is_empty());
        let old = listing.filtered_snapshot_at("", facets, at_boundary);
        assert_eq!(&*old, &[0]);
        assert!(!Arc::ptr_eq(&fresh, &old));
    }

    #[test]
    fn begin_loading_retires_rows_once_per_binding() {
        let mut listing = ListingState::new(PathBuf::from("/old"));
        listing.replace_for_test(vec![entry("alpha", UNIX_EPOCH)]);
        let listed = listing.revision();

        assert!(listing.begin_loading(PathBuf::from("/new")));
        assert_eq!(listing.binding(), Path::new("/new"));
        assert!(listing.entries().is_empty());
        assert_eq!(listing.status(), DirStatus::Loading);
        assert_eq!(listing.revision().value(), listed.value() + 1);

        // Asking again while it still loads changes nothing.
        let loading = listing.revision();
        assert!(!listing.begin_loading(PathBuf::from("/new")));
        assert_eq!(listing.revision(), loading);
    }

    #[test]
    fn begin_loading_the_listed_binding_clears_its_rows() {
        let binding = PathBuf::from("/test");
        let mut listing = ListingState::new(binding.clone());
        listing.replace_for_test(vec![entry("alpha", UNIX_EPOCH)]);
        let warm = listing.filtered_snapshot_at("", FacetSet::default(), UNIX_EPOCH);
        let listed = listing.revision();

        assert!(listing.begin_loading(binding));
        assert!(listing.entries().is_empty());
        assert_eq!(listing.status(), DirStatus::Loading);
        assert_ne!(listing.revision(), listed);
        let loading = listing.filtered_snapshot_at("", FacetSet::default(), UNIX_EPOCH);
        assert!(loading.is_empty());
        assert!(!Arc::ptr_eq(&warm, &loading));
    }

    #[test]
    fn repeating_an_incomplete_status_does_not_bump_the_revision() {
        let binding = PathBuf::from("/test");
        let mut listing = ListingState::new(binding.clone());
        listing.replace_for_test(vec![entry("alpha", UNIX_EPOCH)]);

        assert!(!listing.mark_incomplete(binding.clone(), DirStatus::Denied));
        let denied = listing.revision();
        assert!(!listing.mark_incomplete(binding.clone(), DirStatus::Denied));
        assert_eq!(listing.revision(), denied);
        // A different status for the same binding is a change.
        assert!(!listing.mark_incomplete(binding, DirStatus::Gone));
        assert_eq!(listing.revision().value(), denied.value() + 1);
    }

    #[test]
    fn facet_change_invalidates_a_warm_filter_snapshot() {
        let mut folder = entry("box", UNIX_EPOCH);
        folder.is_dir = true;
        let mut listing = ListingState::default();
        listing.replace_for_test(vec![entry("alpha", UNIX_EPOCH), folder]);
        let all = listing.filtered_snapshot_at("", FacetSet::default(), UNIX_EPOCH);
        assert_eq!(&*all, &[0, 1]);

        let folders = FacetSet {
            kind: Some(super::super::KindFacet::Folders),
            ..FacetSet::default()
        };
        let only_folders = listing.filtered_snapshot_at("", folders, UNIX_EPOCH);
        assert!(!Arc::ptr_eq(&all, &only_folders));
        assert_eq!(&*only_folders, &[1]);
    }
}
