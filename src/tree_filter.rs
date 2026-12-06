//! Cached filtering of a completed/stopped disk-usage tree; no filesystem I/O.
use crate::tree_overview::{OverviewNode, OverviewSnapshot};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Largest,
    Smallest,
    Name,
    Newest,
    Oldest,
    MostFiles,
    FewestFiles,
}

impl Sort {
    pub const ALL: [Self; 7] = [
        Self::Largest,
        Self::Smallest,
        Self::Name,
        Self::Newest,
        Self::Oldest,
        Self::MostFiles,
        Self::FewestFiles,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Largest => "Largest first",
            Self::Smallest => "Smallest first",
            Self::Name => "Name",
            Self::Newest => "Newest modification first",
            Self::Oldest => "Oldest modification first",
            Self::MostFiles => "Most files first",
            Self::FewestFiles => "Fewest files first",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Largest => "largest",
            Self::Smallest => "smallest",
            Self::Name => "name",
            Self::Newest => "newest",
            Self::Oldest => "oldest",
            Self::MostFiles => "most_files",
            Self::FewestFiles => "fewest_files",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Share {
    #[default]
    Root,
    Parent,
    Branch,
    LargestSibling,
}

impl Share {
    pub fn key(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Parent => "parent",
            Self::Branch => "focused_branch",
            Self::LargestSibling => "largest_sibling",
        }
    }

    pub fn measure<'a>(
        self,
        view: &View,
        snapshot: &'a OverviewSnapshot,
        index: usize,
    ) -> ShareMeasurement<'a> {
        let base = match self {
            Self::Root => None,
            Self::Parent => view.parents[index],
            Self::Branch => view.branch_index,
            Self::LargestSibling => {
                let parent = view.parents[index].unwrap_or(snapshot.nodes.len());
                view.largest_by_parent[parent]
            }
        };
        let (path, value, measurement) = match base {
            Some(base) => {
                let node = &snapshot.nodes[base];
                (node.path.as_path(), node.bytes, node.measurement)
            }
            None => (
                snapshot.root.as_path(),
                snapshot.progress.bytes,
                snapshot.progress.measurement,
            ),
        };
        let node = &snapshot.nodes[index];
        let tenths = (node.measurement.complete() && measurement.complete())
            .then(|| share_tenths(node.bytes, value))
            .flatten();
        ShareMeasurement {
            path,
            value,
            tenths,
        }
    }
}

pub struct ShareMeasurement<'a> {
    pub path: &'a Path,
    pub value: u64,
    pub tenths: Option<u128>,
}

// Integer tenths preserve precision and allow ratios above 100%.
pub fn share_tenths(value: u64, denominator: u64) -> Option<u128> {
    (u128::from(value) * 1000).checked_div(u128::from(denominator))
}

pub fn format_share(tenths: u128) -> String {
    format!("{}.{}", tenths / 10, tenths % 10)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub query: String,
    pub fuzzy: bool,
    pub match_case: bool,
    pub minimum: u64,
    pub max_levels: Option<usize>,
    pub top_folders: Option<usize>,
    pub require_entries: bool,
    pub sort: Sort,
    pub branch: Option<PathBuf>,
    pub collapsed: BTreeSet<PathBuf>,
}
impl Options {
    pub fn filtering(&self) -> bool {
        !self.query.trim().is_empty() || self.minimum > 0
    }
}

#[derive(Default)]
pub struct View {
    pub options: Options,
    pub indices: Vec<usize>,
    pub direct: Vec<bool>,
    pub matches: usize,
    pub base_depth: usize,
    pub branch_index: Option<usize>,
    /// Nearest represented ancestor in the full snapshot, independent of filtering.
    pub parents: Vec<Option<usize>>,
    pub largest_by_parent: Vec<Option<usize>>,
    pub has_children: Vec<bool>,
    pub hidden_by_collapse: usize,
    ready: bool,
    applied: Options,
}
impl View {
    pub fn new(options: Options) -> Self {
        Self {
            options,
            ..Default::default()
        }
    }
    pub fn invalidate(&mut self) {
        self.ready = false;
    }
    pub fn search_changed(&self) -> bool {
        !self.ready
            || self.options.query != self.applied.query
            || self.options.fuzzy != self.applied.fuzzy
            || self.options.match_case != self.applied.match_case
            || self.options.minimum != self.applied.minimum
            || self.options.max_levels != self.applied.max_levels
            || self.options.top_folders != self.applied.top_folders
            || self.options.require_entries != self.applied.require_entries
            || self.options.sort != self.applied.sort
            || self.options.branch != self.applied.branch
    }
    pub fn is_current(&self) -> bool {
        self.ready && self.options == self.applied
    }
    pub fn collapse_named(&mut self, root: &Path, nodes: &[OverviewNode], name: &str) {
        self.refresh(root, nodes);
        let name = std::ffi::OsStr::new(name);
        let scope = self.options.branch.as_deref().unwrap_or(root);
        for (index, node) in nodes.iter().enumerate() {
            if !self.has_children[index] || !node.path.starts_with(scope) {
                continue;
            }
            let parent = self.parents[index].map_or(root, |parent| nodes[parent].path.as_path());
            let matches = if node.path == scope {
                scope.file_name() == Some(name)
            } else {
                let base = if parent.starts_with(scope) {
                    parent
                } else {
                    scope
                };
                node.path
                    .strip_prefix(base)
                    .is_ok_and(|segment| segment.components().any(|part| part.as_os_str() == name))
            };
            if matches {
                self.options.collapsed.insert(node.path.clone());
            }
        }
    }
    #[cfg(feature = "visual-qa")]
    pub fn is_ready(&self) -> bool {
        self.is_current()
    }
    /// Returns true when the view is rebuilt, including an empty result.
    pub fn refresh(&mut self, root: &Path, nodes: &[OverviewNode]) -> bool {
        if self.ready && self.options == self.applied {
            return false;
        }
        self.applied = self.options.clone();
        self.ready = true;
        self.indices.clear();
        self.direct = vec![false; nodes.len()];
        self.matches = 0;
        let by_path: HashMap<_, _> = nodes
            .iter()
            .enumerate()
            .map(|(index, node)| (node.path.as_path(), index))
            .collect();
        self.parents = nodes
            .iter()
            .map(|node| {
                node.path
                    .ancestors()
                    .skip(1)
                    .take_while(|path| *path != root && path.starts_with(root))
                    .find_map(|path| by_path.get(path).copied())
            })
            .collect();
        let mut largest = vec![None::<usize>; nodes.len() + 1];
        for (index, node) in nodes.iter().enumerate() {
            let group = self.parents[index].unwrap_or(nodes.len());
            let best = &mut largest[group];
            if best.is_none_or(|best| {
                let best = &nodes[best];
                node.bytes > best.bytes || (node.bytes == best.bytes && node.path < best.path)
            }) {
                *best = Some(index);
            }
        }
        self.largest_by_parent = largest;
        self.has_children = vec![false; nodes.len()];
        for parent in self.parents.iter().flatten() {
            self.has_children[*parent] = true;
        }
        self.hidden_by_collapse = 0;
        if self.options.query.chars().take(257).count() > 256 {
            return true;
        }
        self.base_depth = 0;
        self.branch_index = None;
        let scope = if let Some(path) = &self.options.branch {
            let Some(&index) = by_path.get(path.as_path()) else {
                return true;
            };
            self.base_depth = nodes[index].depth;
            self.branch_index = Some(index);
            path.as_path()
        } else {
            root
        };
        let query = self.options.query.trim();
        let lower = (!self.options.match_case && !self.options.fuzzy).then(|| query.to_lowercase());
        for (index, node) in nodes.iter().enumerate() {
            let path = node
                .path
                .strip_prefix(root)
                .unwrap_or(&node.path)
                .to_string_lossy();
            self.direct[index] = node.path.starts_with(scope)
                && (!self.options.require_entries || node.files > 0)
                && self
                    .options
                    .max_levels
                    .is_none_or(|levels| node.depth.saturating_sub(self.base_depth) < levels)
                && node.bytes >= self.options.minimum
                && (query.is_empty()
                    || if self.options.fuzzy {
                        crate::fuzzy::is_match_case(query, &path, self.options.match_case)
                    } else if let Some(lower) = &lower {
                        path.to_lowercase().contains(lower)
                    } else {
                        path.contains(query)
                    });
        }
        self.matches = self.direct.iter().filter(|&&matched| matched).count();
        let mut visible = self.direct.clone();
        if self.options.filtering() && self.matches > 0 {
            let mut seen = HashSet::new();
            for (index, node) in nodes.iter().enumerate() {
                if !self.direct[index] {
                    continue;
                }
                let mut parent = node.path.parent();
                while let Some(path) = parent.filter(|path| path.starts_with(scope)) {
                    if !seen.insert(path) {
                        break;
                    }
                    if let Some(&index) = by_path.get(path) {
                        visible[index] = true;
                    }
                    parent = path.parent();
                }
            }
        }
        // Searching reveals matches without changing the saved collapse choices.
        if !self.options.filtering() {
            for (index, node) in nodes.iter().enumerate() {
                if visible[index]
                    && node
                        .path
                        .ancestors()
                        .skip(1)
                        .take_while(|path| *path != root && path.starts_with(scope))
                        .any(|path| self.options.collapsed.contains(path))
                {
                    visible[index] = false;
                    self.hidden_by_collapse += 1;
                }
            }
        }
        if let Some(limit) = self.options.top_folders {
            let mut ranked: Vec<_> = visible
                .iter()
                .zip(&self.direct)
                .enumerate()
                .filter_map(|(index, (&visible, &direct))| (visible && direct).then_some(index))
                .collect();
            if limit < ranked.len() {
                ranked.select_nth_unstable_by(limit, |&a, &b| {
                    nodes[b]
                        .bytes
                        .cmp(&nodes[a].bytes)
                        .then_with(|| nodes[a].path.cmp(&nodes[b].path))
                        .then_with(|| a.cmp(&b))
                });
                ranked.truncate(limit);
            }
            self.direct.fill(false);
            let mut shown = vec![false; nodes.len()];
            for index in ranked {
                self.direct[index] = true;
                let mut ancestor = Some(index);
                while let Some(index) = ancestor.filter(|&index| visible[index] && !shown[index]) {
                    shown[index] = true;
                    ancestor = self.parents[index];
                }
            }
            visible = shown;
        }
        self.indices = visible
            .iter()
            .enumerate()
            .filter_map(|(index, &shown)| shown.then_some(index))
            .collect();
        if self.options.sort != Sort::Largest {
            let root_bucket = nodes.len();
            let mut children = vec![Vec::new(); root_bucket + 1];
            for &index in &self.indices {
                let mut parent = self.parents[index];
                while let Some(candidate) = parent.filter(|&candidate| !visible[candidate]) {
                    parent = self.parents[candidate];
                }
                children[parent.unwrap_or(root_bucket)].push(index);
            }
            for siblings in &mut children {
                siblings.sort_by(|&a, &b| match self.options.sort {
                    Sort::Smallest => nodes[a].bytes.cmp(&nodes[b].bytes),
                    Sort::Name => crate::natural_sort::compare(&nodes[a].label, &nodes[b].label),
                    Sort::Newest | Sort::Oldest => {
                        let a = nodes[a].latest_modified;
                        let b = nodes[b].latest_modified;
                        a.is_none().cmp(&b.is_none()).then_with(|| {
                            if self.options.sort == Sort::Newest {
                                b.cmp(&a)
                            } else {
                                a.cmp(&b)
                            }
                        })
                    }
                    Sort::MostFiles => nodes[b].files.cmp(&nodes[a].files),
                    Sort::FewestFiles => nodes[a].files.cmp(&nodes[b].files),
                    Sort::Largest => std::cmp::Ordering::Equal,
                });
            }
            self.indices.clear();
            let mut pending = std::mem::take(&mut children[root_bucket]);
            pending.reverse();
            while let Some(index) = pending.pop() {
                self.indices.push(index);
                pending.extend(children[index].iter().rev().copied());
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn node(path: &str, depth: usize) -> OverviewNode {
        OverviewNode {
            latest_modified: None,
            measurement: Default::default(),
            path: path.into(),
            label: path.rsplit('/').next().unwrap().into(),
            depth,
            bytes: 10,
            files: 1,
            unreadable: false,
        }
    }
    #[test]
    fn branch_focus_rebases_levels_and_keeps_context_inside_the_branch() {
        let nodes = [
            node("/root/outer", 0),
            node("/root/outer/branch", 1),
            node("/root/outer/branch/target", 2),
            node("/root/other/target", 0),
        ];
        let root = Path::new("/root");
        let mut view = View::default();
        view.options.branch = Some(nodes[1].path.clone());
        view.options.max_levels = Some(1);
        view.refresh(root, &nodes);
        assert_eq!(view.base_depth, 1);
        assert_eq!(view.indices, [1]);
        view.options.max_levels = Some(2);
        view.options.query = "target".into();
        view.refresh(root, &nodes);
        assert_eq!(view.indices, [1, 2]);
        assert_eq!(view.direct, [false, false, true, false]);
        view.options.branch = None;
        view.options.max_levels = None;
        view.refresh(root, &nodes);
        assert_eq!(view.indices, [0, 1, 2, 3]);
    }

    #[test]
    fn named_collapse_matches_compressed_components_and_respects_branch_scope() {
        let nodes = [
            node("/root/work", 0),
            node("/root/work/target/debug", 1),
            node("/root/work/target/debug/artifact", 2),
            node("/root/work/targeted", 1),
            node("/root/work/targeted/other", 2),
            node("/root/target", 0),
            node("/root/target/artifact", 1),
        ];
        let root = Path::new("/root");
        let mut view = View::default();
        view.options.branch = Some(nodes[0].path.clone());
        view.refresh(root, &nodes);
        view.collapse_named(root, &nodes, "target");
        view.refresh(root, &nodes);
        assert_eq!(
            view.options.collapsed,
            BTreeSet::from([nodes[1].path.clone()])
        );
        assert_eq!(view.indices, [0, 1, 3, 4]);
        view.options.query = "artifact".into();
        view.refresh(root, &nodes);
        assert_eq!(view.indices, [0, 1, 2]);
        view.options.query.clear();
        view.options.collapsed.remove(&nodes[1].path);
        view.refresh(root, &nodes);
        assert_eq!(view.indices, [0, 1, 2, 3, 4]);
    }

    #[test]
    fn entry_filter_keeps_folders_with_zero_byte_files() {
        let root = Path::new("/root");
        let mut empty = node("/root/empty", 0);
        empty.files = 0;
        empty.bytes = 0;
        let mut matched = node("/root/matched", 0);
        matched.bytes = 0;
        let nodes = [empty, matched];
        let mut view = View::default();
        view.options.require_entries = true;
        view.refresh(root, &nodes);
        assert_eq!(view.indices, [1]);
    }

    #[test]
    fn top_folders_ranks_across_branches_and_keeps_context_and_display_order() {
        let root = Path::new("/root");
        let mut nodes = [
            node("/root/z", 0),
            node("/root/z/match", 1),
            node("/root/a", 0),
            node("/root/a/match", 1),
            node("/root/b/match", 0),
        ];
        for (node, bytes) in nodes.iter_mut().zip([150, 90, 120, 95, 95]) {
            node.bytes = bytes;
        }
        let mut view = View::default();
        view.options.query = "match".into();
        view.options.top_folders = Some(1);
        view.options.sort = Sort::Name;
        view.refresh(root, &nodes);
        assert_eq!(view.matches, 3);
        assert_eq!(view.indices, [2, 3]);
        assert_eq!(view.direct, [false, false, false, true, false]);
        view.options.top_folders = Some(2);
        view.refresh(root, &nodes);
        assert_eq!(view.indices, [2, 3, 4]);
        view.options.branch = Some(nodes[0].path.clone());
        view.refresh(root, &nodes);
        assert_eq!(view.indices, [0, 1]);
        view.options.query.clear();
        view.options.collapsed.insert(nodes[0].path.clone());
        view.refresh(root, &nodes);
        assert_eq!(view.indices, [0]);
    }

    #[test]
    fn tree_sort_reorders_siblings_and_keeps_each_subtree_together() {
        let mut nodes = [
            node("/root/folder10", 0),
            node("/root/folder10/child", 1),
            node("/root/folder2", 0),
            node("/root/folder2/child", 1),
        ];
        nodes[0].bytes = 30;
        nodes[2].bytes = 20;
        let mut view = View::default();
        let root = Path::new("/root");
        for (sort, expected) in [
            (Sort::Largest, [0, 1, 2, 3]),
            (Sort::Smallest, [2, 3, 0, 1]),
            (Sort::Name, [2, 3, 0, 1]),
        ] {
            view.options.sort = sort;
            assert!(view.search_changed());
            view.refresh(root, &nodes);
            assert_eq!(view.indices, expected);
        }
        view.options.collapsed.insert(nodes[2].path.clone());
        view.refresh(root, &nodes);
        assert_eq!(view.indices, [2, 0, 1]);
    }

    #[test]
    fn tree_sort_by_timestamp_or_file_count_preserves_groups_and_stable_ties() {
        let mut nodes = [
            node("/root/unknown", 0),
            node("/root/old", 0),
            node("/root/old/child", 1),
            node("/root/new", 0),
            node("/root/new/tied-child", 1),
            node("/root/new/tied-sibling", 1),
        ];
        let start = std::time::UNIX_EPOCH;
        let newer = start + std::time::Duration::from_secs(1);
        nodes[1].latest_modified = Some(start);
        nodes[2].latest_modified = Some(start);
        for node in &mut nodes[3..] {
            node.latest_modified = Some(newer);
        }
        nodes[0].files = 0;
        nodes[1].files = 2;
        nodes[3].files = 10;
        let mut view = View::default();
        for (sort, expected) in [
            (Sort::Newest, [3, 4, 5, 1, 2, 0]),
            (Sort::Oldest, [1, 2, 3, 4, 5, 0]),
            (Sort::MostFiles, [3, 4, 5, 1, 2, 0]),
            (Sort::FewestFiles, [0, 1, 2, 3, 4, 5]),
        ] {
            view.options.sort = sort;
            view.refresh(Path::new("/root"), &nodes);
            assert_eq!(view.indices, expected);
        }
    }

    #[test]
    fn depth_limit_uses_displayed_levels_and_preserves_collapse_and_totals() {
        let nodes = [
            node("/root/branch/compressed", 0),
            node("/root/branch/compressed/child", 1),
            node("/root/branch/compressed/child/leaf", 2),
            node("/root/other", 0),
        ];
        let root = Path::new("/root");
        let mut view = View::default();
        view.options.max_levels = Some(1);
        view.refresh(root, &nodes);
        assert_eq!(view.indices, [0, 3]);
        assert_eq!(nodes[0].bytes, 10);
        view.options.max_levels = Some(2);
        assert!(view.search_changed());
        view.refresh(root, &nodes);
        assert_eq!(view.indices, [0, 1, 3]);
        view.options.collapsed.insert(nodes[0].path.clone());
        view.refresh(root, &nodes);
        assert_eq!(view.indices, [0, 3]);
        view.options.query = "leaf".into();
        view.refresh(root, &nodes);
        assert!(view.indices.is_empty());
    }

    #[test]
    fn minimum_observed_total_combines_with_name_and_restores_collapse() {
        let mut nodes = [
            node("/root/branch", 0),
            node("/root/branch/target", 1),
            node("/root/other-target", 0),
        ];
        nodes[1].bytes = 100;
        let mut view = View::default();
        view.options.collapsed.insert("/root/branch".into());
        view.options.minimum = 50;
        view.options.query = "target".into();
        assert!(view.search_changed());
        view.refresh(Path::new("/root"), &nodes);
        assert_eq!(view.indices, [0, 1]);
        assert_eq!(view.direct, [false, true, false]);
        view.options.minimum = 0;
        view.options.query.clear();
        view.refresh(Path::new("/root"), &nodes);
        assert_eq!(view.indices, [0, 2]);
        assert_eq!(view.hidden_by_collapse, 1);
    }

    #[test]
    fn filtering_keeps_only_real_ancestors_and_source_order_without_changing_totals() {
        let nodes = vec![
            node("/root/branch", 0),
            node("/root/branch/other", 1),
            node("/root/branch/compressed/target", 1),
            node("/root/branch-extra", 0),
        ];
        let mut view = View::default();
        view.options.query = "target".into();
        assert!(view.refresh(Path::new("/root"), &nodes));
        assert_eq!(view.indices, [0, 2]);
        assert_eq!(view.parents, [None, Some(0), Some(0), None]);
        assert_eq!(view.matches, 1);
        assert_eq!(view.direct, [false, false, true, false]);
        assert_eq!(nodes[0].bytes, 10);
        assert_eq!(nodes[2].depth, 1);
        assert!(!view.refresh(Path::new("/root"), &nodes));
    }
    #[test]
    fn collapse_uses_physical_ancestry_search_reveals_and_rescan_keeps_path_choices() {
        let mut nodes = vec![
            node("/root/branch", 0),
            node("/root/branch/chain/target", 1),
            node("/root/branch-extra", 0),
            node("/root/branch-extra/child", 1),
        ];
        let mut view = View::default();
        view.options.collapsed.insert("/root/branch".into());
        view.refresh(Path::new("/root"), &nodes);
        assert_eq!(view.indices, [0, 2, 3]);
        assert_eq!(view.has_children, [true, false, true, false]);
        assert_eq!(view.hidden_by_collapse, 1);
        assert!(!view.refresh(Path::new("/root"), &nodes));
        view.options.query = "target".into();
        view.refresh(Path::new("/root"), &nodes);
        assert_eq!(view.indices, [0, 1]);
        assert_eq!(view.hidden_by_collapse, 0);
        assert!(view.options.collapsed.contains(Path::new("/root/branch")));
        view.options.query.clear();
        nodes[1].path = "/root/branch/new-child".into();
        view.invalidate();
        view.refresh(Path::new("/root"), &nodes);
        assert_eq!(view.indices, [0, 2, 3]);
        view.options.collapsed.insert("/root/branch-extra".into());
        view.refresh(Path::new("/root"), &nodes);
        assert_eq!(view.indices, [0, 2]);
        assert_eq!(view.hidden_by_collapse, 2);
        view.options.collapsed.clear();
        view.refresh(Path::new("/root"), &nodes);
        assert_eq!(view.indices, [0, 1, 2, 3]);
        assert_eq!(nodes[0].bytes, 10);
    }
    #[test]
    fn unicode_case_fuzzy_and_relative_path_queries_compose() {
        let nodes = vec![
            node("/root/projects/target", 0),
            node("/root/папка/Пример", 0),
        ];
        let mut view = View::default();
        view.options.query = "pjtg".into();
        view.refresh(Path::new("/root"), &nodes);
        assert!(view.indices.is_empty());
        view.options.fuzzy = true;
        view.refresh(Path::new("/root"), &nodes);
        assert_eq!(view.indices, [0]);
        view.options.query = "Pjtg".into();
        view.options.match_case = true;
        view.refresh(Path::new("/root"), &nodes);
        assert!(view.indices.is_empty());
        view.options.fuzzy = false;
        view.options.match_case = false;
        view.options.query = "пример".into();
        view.refresh(Path::new("/root"), &nodes);
        assert_eq!(view.indices, [1]);
        view.options.query = "projects/target".into();
        view.refresh(Path::new("/root"), &nodes);
        assert_eq!(view.indices, [0]);
        view.options.query = "root".into();
        view.refresh(Path::new("/root"), &nodes);
        assert!(
            view.indices.is_empty(),
            "root prefix must not match every row"
        );
    }
    #[test]
    fn empty_results_are_cached_and_new_snapshots_require_explicit_invalidation() {
        let mut nodes = vec![node("/root/target", 0)];
        let mut view = View::default();
        view.options.query = "target".into();
        view.refresh(Path::new("/root"), &nodes);
        assert_eq!(view.indices, [0]);
        nodes[0].path = "/root/renamed".into();
        view.invalidate();
        view.refresh(Path::new("/root"), &nodes);
        assert!(view.indices.is_empty());
        assert!(!view.refresh(Path::new("/root"), &nodes));
        view.options.query = "x".repeat(257);
        view.refresh(Path::new("/root"), &nodes);
        assert!(view.indices.is_empty());
        view.options.query = "  ".into();
        view.refresh(Path::new("/root"), &nodes);
        assert_eq!(view.indices, [0]);
        assert_eq!(view.matches, 1);
    }
}
