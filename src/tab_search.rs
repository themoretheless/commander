//! Bounded, snapshot-owned open-tab matching. Search text never identifies a tab.
use crate::{
    favorite_search::{CaseMode, Matcher, Scope as Field, SearchMode},
    workspace::ActivePanel,
};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub side: ActivePanel,
    pub index: usize,
    pub revision: u64,
    pub path: PathBuf,
    pub name: String,
    pub custom_title: bool,
    pub current: bool,
    pub focused: bool,
    pub protected: bool,
    pub full_path_label: bool,
    pub pin: Option<PathBuf>,
    pub return_point: Option<PathBuf>,
}
impl Entry {
    pub const fn side_label(&self) -> &'static str {
        match self.side {
            ActivePanel::Left => "Left",
            ActivePanel::Right => "Right",
        }
    }
    pub fn accessible_label(&self) -> String {
        format!(
            "{} tab {}: {}, {}{}",
            self.side_label(),
            self.index + 1,
            self.name.escape_debug(),
            self.path.to_string_lossy().escape_debug(),
            if self.focused {
                ", focused"
            } else if self.current {
                ", current in pane"
            } else {
                ""
            }
        )
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    #[default]
    All,
    Left,
    Right,
    Current(ActivePanel),
    Other(ActivePanel),
}
impl Scope {
    pub const fn choices(opening_panel: ActivePanel) -> [Self; 5] {
        [
            Self::All,
            Self::Left,
            Self::Right,
            Self::Current(opening_panel),
            Self::Other(opening_panel),
        ]
    }
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "Both panes",
            Self::Left => "Left pane",
            Self::Right => "Right pane",
            Self::Current(_) => "Current pane",
            Self::Other(_) => "Other pane",
        }
    }
    pub fn admits(self, side: ActivePanel) -> bool {
        match self {
            Self::All => true,
            Self::Left => side == ActivePanel::Left,
            Self::Right => side == ActivePanel::Right,
            Self::Current(opening_panel) => side == opening_panel,
            Self::Other(opening_panel) => side != opening_panel,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Any,
    Pinned,
    Protected,
    DuplicateFolder,
}
impl Status {
    pub const ALL: [Self; 4] = [
        Self::Any,
        Self::Pinned,
        Self::Protected,
        Self::DuplicateFolder,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Any => "Any status",
            Self::Pinned => "Pinned",
            Self::Protected => "Protected",
            Self::DuplicateFolder => "Duplicate folders",
        }
    }

    fn admits(self, entry: &Entry, tabs: &[Entry]) -> bool {
        match self {
            Self::Any => true,
            Self::Pinned => entry.pin.is_some(),
            Self::Protected => entry.protected,
            Self::DuplicateFolder => tabs.iter().any(|other| {
                other.side == entry.side && other.index != entry.index && other.path == entry.path
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Activity {
    #[default]
    All,
    Visible,
    Background,
}

impl Activity {
    pub const ALL: [Self; 3] = [Self::All, Self::Visible, Self::Background];

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All tabs",
            Self::Visible => "Visible tabs",
            Self::Background => "Background tabs",
        }
    }

    fn admits(self, entry: &Entry) -> bool {
        match self {
            Self::All => true,
            Self::Visible => entry.current,
            Self::Background => !entry.current,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub scope: Scope,
    pub case: CaseMode,
    pub field: Field,
    pub mode: SearchMode,
    pub status: Status,
    pub activity: Activity,
    pub exclude_matches: bool,
    pub keep_pane_order: bool,
    pub include_pinned_paths: bool,
    pub include_return_points: bool,
    pub match_all_words: bool,
}

pub fn supports_word_matching(mode: SearchMode) -> bool {
    matches!(mode, SearchMode::Fuzzy | SearchMode::Literal)
}

fn score_all(
    matchers: &[Matcher<'_>],
    mut score: impl FnMut(&Matcher<'_>) -> Option<i32>,
) -> Option<i32> {
    matchers.iter().try_fold(0i32, |total, matcher| {
        Some(total.saturating_add(score(matcher)?))
    })
}

#[derive(Default)]
pub struct Search {
    query: Option<(String, Options, Option<PathBuf>)>,
    pub rows: Vec<usize>,
    pub too_long: bool,
    pub error: Option<String>,
}
impl Search {
    #[cfg(test)]
    pub fn refresh(&mut self, entries: &[Entry], query: &str, options: Options) {
        self.refresh_folder(entries, query, options, None);
    }

    pub fn refresh_folder(
        &mut self,
        entries: &[Entry],
        query: &str,
        options: Options,
        folder: Option<&std::path::Path>,
    ) {
        if self.query.as_ref().is_some_and(|(old, previous, path)| {
            old == query && *previous == options && path.as_deref() == folder
        }) {
            return;
        }
        self.query = Some((query.into(), options, folder.map(ToOwned::to_owned)));
        let Options {
            scope,
            case,
            field,
            mode,
            status,
            activity,
            exclude_matches,
            keep_pane_order,
            include_pinned_paths,
            include_return_points,
            match_all_words,
        } = options;
        self.rows.clear();
        self.error = None;
        self.too_long = query.chars().take(129).count() > 128;
        if self.too_long {
            return;
        }
        let eligible = |entry: &Entry| {
            scope.admits(entry.side)
                && status.admits(entry, entries)
                && activity.admits(entry)
                && folder.is_none_or(|folder| entry.path == folder)
        };
        if query.trim().is_empty() {
            self.rows.extend(
                entries
                    .iter()
                    .enumerate()
                    .filter_map(|(i, entry)| eligible(entry).then_some(i)),
            );
            return;
        }
        let terms: Vec<_> = if match_all_words && supports_word_matching(mode) {
            query.split_whitespace().collect()
        } else {
            vec![query]
        };
        let case = if case.sensitive(query) {
            CaseMode::Match
        } else {
            CaseMode::Ignore
        };
        let matchers = match terms
            .into_iter()
            .map(|term| Matcher::compile(term, case, mode))
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(matchers) => matchers,
            Err(error) => {
                self.error = Some(error);
                return;
            }
        };
        let mut matches = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            if !eligible(entry) {
                continue;
            }
            let name_score = if field != Field::Path {
                score_all(&matchers, |matcher| matcher.score(&entry.name)).map(|score| (0, score))
            } else {
                None
            };
            let score = name_score
                .or_else(|| {
                    if field == Field::Name {
                        return None;
                    }
                    score_all(&matchers, |matcher| matcher.score_path(&entry.path))
                        .map(|score| (1, score))
                })
                .or_else(|| {
                    if !include_pinned_paths {
                        return None;
                    }
                    let pin = entry.pin.as_deref()?;
                    score_all(&matchers, |matcher| matcher.score_path(pin)).map(|score| (2, score))
                })
                .or_else(|| {
                    if !include_return_points {
                        return None;
                    }
                    let point = entry.return_point.as_deref()?;
                    score_all(&matchers, |matcher| matcher.score_path(point))
                        .map(|score| (3, score))
                });
            if exclude_matches || keep_pane_order {
                if score.is_some() != exclude_matches {
                    self.rows.push(index);
                }
            } else if let Some((field, score)) = score {
                matches.push((field, std::cmp::Reverse(score), index));
            }
        }
        matches.sort();
        self.rows.extend(matches.into_iter().map(|(_, _, i)| i));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn entry(side: ActivePanel, index: usize, name: &str, path: &str) -> Entry {
        Entry {
            side,
            index,
            revision: 1,
            path: path.into(),
            name: name.into(),
            custom_title: false,
            current: false,
            focused: false,
            protected: false,
            full_path_label: false,
            pin: None,
            return_point: None,
        }
    }
    #[test]
    fn tab_scopes_invalidate_same_query_keep_duplicate_slots_and_recover_errors() {
        let entries = vec![
            entry(ActivePanel::Left, 0, "Work", "/same"),
            entry(ActivePanel::Right, 0, "Work", "/same"),
            entry(ActivePanel::Right, 1, "Other", "/work"),
        ];
        let mut search = Search::default();
        for (scope, expected) in [
            (Scope::All, vec![0, 1, 2]),
            (Scope::Right, vec![1, 2]),
            (Scope::Left, vec![0]),
            (Scope::Current(ActivePanel::Right), vec![1, 2]),
            (Scope::Other(ActivePanel::Right), vec![0]),
            (Scope::Current(ActivePanel::Left), vec![0]),
            (Scope::Other(ActivePanel::Left), vec![1, 2]),
            (Scope::All, vec![0, 1, 2]),
        ] {
            search.refresh(
                &entries,
                "work",
                Options {
                    scope,
                    ..Default::default()
                },
            );
            assert_eq!(search.rows, expected);
        }
        search.refresh(
            &entries,
            &"x".repeat(129),
            Options {
                scope: Scope::Right,
                ..Default::default()
            },
        );
        assert!(search.too_long && search.rows.is_empty());
        search.refresh(
            &entries,
            "",
            Options {
                scope: Scope::Left,
                ..Default::default()
            },
        );
        assert!(!search.too_long);
        assert_eq!(search.rows, [0]);
        search.refresh(
            &entries,
            "",
            Options {
                scope: Scope::Right,
                ..Default::default()
            },
        );
        assert_eq!(search.rows, [1, 2]);
        search.refresh(
            &entries,
            "/same",
            Options {
                scope: Scope::Right,
                ..Default::default()
            },
        );
        assert_eq!(search.rows, [1]);
    }
    #[test]
    fn tab_search_case_modes_rebuild_rows_for_the_same_query() {
        let entries = [
            entry(ActivePanel::Left, 0, "École", "/left"),
            entry(ActivePanel::Left, 1, "école", "/other"),
            entry(ActivePanel::Right, 0, "Archive", "/École"),
        ];
        let mut search = Search::default();
        for (query, case, expected) in [
            ("École", CaseMode::Smart, &[0, 2][..]),
            ("École", CaseMode::Ignore, &[0, 1, 2]),
            ("École", CaseMode::Match, &[0, 2]),
            ("école", CaseMode::Match, &[1]),
            ("école", CaseMode::Smart, &[1, 0, 2]),
        ] {
            search.refresh(
                &entries,
                query,
                Options {
                    case,
                    ..Default::default()
                },
            );
            if case == CaseMode::Ignore || query == "école" && case == CaseMode::Smart {
                assert_eq!(search.rows.len(), expected.len());
                assert!(search.rows.iter().all(|index| expected.contains(index)));
            } else {
                assert_eq!(search.rows, expected);
            }
        }
        search.refresh(
            &entries,
            "École",
            Options {
                scope: Scope::Right,
                case: CaseMode::Smart,
                ..Default::default()
            },
        );
        assert_eq!(search.rows, [2]);
    }

    #[test]
    fn tab_search_can_match_only_names_or_full_paths() {
        let entries = [
            entry(ActivePanel::Left, 0, "Build", "/work"),
            entry(ActivePanel::Right, 0, "Other", "/work/Build"),
            entry(ActivePanel::Right, 1, "build", "/archive"),
        ];
        let mut search = Search::default();
        for (field, expected) in [
            (Field::Both, &[0, 1][..]),
            (Field::Path, &[1]),
            (Field::Name, &[0]),
            (Field::Both, &[0, 1]),
        ] {
            search.refresh(
                &entries,
                "Build",
                Options {
                    case: CaseMode::Smart,
                    field,
                    ..Default::default()
                },
            );
            assert_eq!(search.rows, expected);
        }
        search.refresh(
            &entries,
            "Build",
            Options {
                scope: Scope::Right,
                case: CaseMode::Smart,
                field: Field::Path,
                ..Default::default()
            },
        );
        assert_eq!(search.rows, [1]);
        search.refresh(
            &entries,
            "",
            Options {
                scope: Scope::Right,
                case: CaseMode::Smart,
                field: Field::Path,
                ..Default::default()
            },
        );
        assert_eq!(search.rows, [1, 2]);
    }

    #[test]
    fn tab_search_supports_patterns_and_recovers_from_invalid_queries() {
        let entries = [
            entry(ActivePanel::Left, 0, "Build", "/work"),
            entry(ActivePanel::Right, 0, "Build Log", "/work/build.log"),
            entry(ActivePanel::Right, 1, "Board", "/archive"),
        ];
        let mut search = Search::default();
        for (query, field, mode, expected) in [
            ("Build", Field::Both, SearchMode::Fuzzy, &[0, 1][..]),
            ("Build", Field::Both, SearchMode::Literal, &[0, 1]),
            ("Build", Field::Both, SearchMode::Exact, &[0]),
            ("**/*.log", Field::Path, SearchMode::Glob, &[1]),
            ("^Bo.*d$", Field::Name, SearchMode::Regex, &[2]),
        ] {
            search.refresh(
                &entries,
                query,
                Options {
                    case: CaseMode::Match,
                    field,
                    mode,
                    ..Default::default()
                },
            );
            assert_eq!(search.rows, expected);
            assert!(search.error.is_none());
        }
        search.refresh(
            &entries,
            "[",
            Options {
                scope: Scope::Right,
                case: CaseMode::Match,
                mode: SearchMode::Regex,
                ..Default::default()
            },
        );
        assert!(search.error.is_some() && search.rows.is_empty());
        search.refresh(
            &entries,
            "[",
            Options {
                scope: Scope::Right,
                case: CaseMode::Match,
                mode: SearchMode::Literal,
                ..Default::default()
            },
        );
        assert!(search.error.is_none() && search.rows.is_empty());
    }

    #[test]
    fn folder_filter_keeps_exact_matches_across_panes_and_can_be_cleared() {
        let entries = [
            entry(ActivePanel::Left, 0, "Work", "/work"),
            entry(ActivePanel::Right, 0, "Other title", "/work"),
            entry(ActivePanel::Right, 1, "Work copy", "/work-copy"),
        ];
        let mut search = Search::default();
        let options = Options::default();
        search.refresh_folder(&entries, "", options, Some(std::path::Path::new("/work")));
        assert_eq!(search.rows, [0, 1]);
        search.refresh(&entries, "", options);
        assert_eq!(search.rows, [0, 1, 2]);
    }

    #[test]
    fn duplicate_folder_filter_matches_peers_in_the_same_pane_even_if_hidden() {
        let entries = [
            entry(ActivePanel::Left, 0, "Other title", "/same"),
            entry(ActivePanel::Left, 1, "Work", "/same"),
            entry(ActivePanel::Right, 0, "Work", "/same"),
            entry(ActivePanel::Left, 2, "Work", "/different"),
        ];
        let options = Options {
            status: Status::DuplicateFolder,
            ..Default::default()
        };
        let mut search = Search::default();
        search.refresh(&entries, "", options);
        assert_eq!(search.rows, [0, 1]);
        search.refresh(&entries, "Work", options);
        assert_eq!(search.rows, [1]);
    }

    #[test]
    fn status_filter_combines_with_pane_scope_and_search_text() {
        let mut entries = [
            entry(ActivePanel::Left, 0, "Work", "/left"),
            entry(ActivePanel::Right, 0, "Work", "/right"),
            entry(ActivePanel::Right, 1, "Work", "/other"),
        ];
        entries[0].pin = Some("/left".into());
        entries[1].protected = true;
        entries[2].pin = Some("/other".into());
        entries[2].protected = true;
        entries[0].current = true;
        entries[1].current = true;
        let mut search = Search::default();
        let mut options = Options::default();
        for (status, expected) in [
            (Status::Any, &[0, 1, 2][..]),
            (Status::Pinned, &[0, 2]),
            (Status::Protected, &[1, 2]),
        ] {
            options.status = status;
            search.refresh(&entries, "Work", options);
            assert_eq!(search.rows, expected);
        }
        options.scope = Scope::Left;
        search.refresh(&entries, "", options);
        assert!(search.rows.is_empty());
        options.status = Status::Pinned;
        search.refresh(&entries, "", options);
        assert_eq!(search.rows, [0]);
        options.scope = Scope::All;
        options.activity = Activity::Background;
        search.refresh(&entries, "Work", options);
        assert_eq!(search.rows, [2]);
        options.activity = Activity::Visible;
        search.refresh(&entries, "Work", options);
        assert_eq!(search.rows, [0]);
        options.status = Status::Any;
        search.refresh(&entries, "", options);
        assert_eq!(search.rows, [0, 1]);
    }

    #[test]
    fn excluding_matches_keeps_eligible_tabs_in_pane_order() {
        let mut entries = [
            entry(ActivePanel::Left, 0, "Archive", "/left"),
            entry(ActivePanel::Right, 0, "Notes", "/right"),
            entry(ActivePanel::Right, 1, "Project", "/right/archive"),
            entry(ActivePanel::Right, 2, "Build", "/build"),
        ];
        entries.iter_mut().for_each(|entry| entry.protected = true);
        let mut search = Search::default();
        let mut options = Options {
            scope: Scope::Right,
            status: Status::Protected,
            mode: SearchMode::Regex,
            ..Default::default()
        };
        search.refresh(&entries, "archive$", options);
        assert_eq!(search.rows, [2]);
        options.exclude_matches = true;
        search.refresh(&entries, "archive$", options);
        assert_eq!(search.rows, [1, 3]);
        search.refresh(&entries, "[", options);
        assert!(search.rows.is_empty() && search.error.is_some());
        search.refresh(&entries, "", options);
        assert_eq!(search.rows, [1, 2, 3]);
        assert!(search.error.is_none());
    }

    #[test]
    fn tab_search_can_keep_pane_order_instead_of_ranking_matches() {
        let entries = [
            entry(ActivePanel::Left, 0, "Notes", "/work/build"),
            entry(ActivePanel::Left, 1, "Build", "/left"),
            entry(ActivePanel::Right, 0, "Build", "/right"),
            entry(ActivePanel::Right, 1, "Archive", "/archive"),
        ];
        let mut search = Search::default();
        let mut options = Options::default();
        search.refresh(&entries, "build", options);
        assert_eq!(search.rows, [1, 2, 0]);
        options.keep_pane_order = true;
        search.refresh(&entries, "build", options);
        assert_eq!(search.rows, [0, 1, 2]);
        options.scope = Scope::Right;
        search.refresh(&entries, "build", options);
        assert_eq!(search.rows, [2]);
        options.exclude_matches = true;
        search.refresh(&entries, "build", options);
        assert_eq!(search.rows, [3]);
    }

    #[test]
    fn pinned_path_matches_follow_current_paths_and_respect_exclusion() {
        let mut entries = [
            entry(ActivePanel::Left, 0, "Working", "/other"),
            entry(ActivePanel::Left, 1, "Project", "/active"),
            entry(ActivePanel::Right, 0, "Notes", "/work/project"),
        ];
        entries[0].pin = Some("/pinned/Project".into());
        let mut search = Search::default();
        let mut options = Options {
            mode: SearchMode::Literal,
            ..Default::default()
        };
        search.refresh(&entries, "project", options);
        assert_eq!(search.rows, [1, 2]);
        options.include_pinned_paths = true;
        search.refresh(&entries, "project", options);
        assert_eq!(search.rows, [1, 2, 0]);
        options.scope = Scope::Left;
        options.field = Field::Path;
        search.refresh(&entries, "project", options);
        assert_eq!(search.rows, [0]);
        options.exclude_matches = true;
        search.refresh(&entries, "project", options);
        assert_eq!(search.rows, [1]);
    }

    #[test]
    fn return_point_matches_follow_names_current_paths_and_pins() {
        let mut entries = [
            entry(ActivePanel::Left, 0, "Notes", "/notes"),
            entry(ActivePanel::Left, 1, "Project", "/working"),
            entry(ActivePanel::Right, 0, "Files", "/work/project"),
            entry(ActivePanel::Right, 1, "Archive", "/archive"),
        ];
        entries[0].return_point = Some("/return/project".into());
        entries[3].pin = Some("/pin/project".into());
        let mut options = Options {
            mode: SearchMode::Literal,
            include_pinned_paths: true,
            ..Default::default()
        };
        let mut search = Search::default();
        search.refresh(&entries, "project", options);
        assert_eq!(search.rows, [1, 2, 3]);
        options.include_return_points = true;
        search.refresh(&entries, "project", options);
        assert_eq!(search.rows, [1, 2, 3, 0]);
        options.exclude_matches = true;
        search.refresh(&entries, "project", options);
        assert!(search.rows.is_empty());
    }

    #[test]
    fn all_words_can_match_in_reverse_order_within_one_field() {
        let entries = [
            entry(ActivePanel::Left, 0, "Build release", "/first"),
            entry(ActivePanel::Left, 1, "Release", "/work/build"),
            entry(ActivePanel::Right, 0, "Other", "/build/release"),
            entry(ActivePanel::Right, 1, "build release", "/archive"),
        ];
        let mut search = Search::default();
        let mut options = Options {
            mode: SearchMode::Literal,
            case: CaseMode::Smart,
            ..Default::default()
        };
        search.refresh(&entries, "release Build", options);
        assert!(search.rows.is_empty());
        options.match_all_words = true;
        search.refresh(&entries, "release Build", options);
        assert_eq!(search.rows, [0]);
        search.refresh(&entries, "release build", options);
        assert_eq!(search.rows, [0, 3, 2]);
        options.mode = SearchMode::Fuzzy;
        search.refresh(&entries, "rls Bld", options);
        assert_eq!(search.rows, [0]);
        options.mode = SearchMode::Exact;
        search.refresh(&entries, "Build release", options);
        assert_eq!(search.rows, [0]);
    }

    #[test]
    fn open_tab_search_keeps_duplicates_prioritizes_names_and_bounds_the_query() {
        let entries = vec![
            entry(ActivePanel::Left, 0, "Elsewhere", "/alpha/path"),
            entry(ActivePanel::Left, 1, "Alpha", "/duplicate"),
            entry(ActivePanel::Right, 0, "Alpha", "/duplicate"),
            entry(ActivePanel::Right, 1, "Работа", "/other"),
        ];
        let mut search = Search::default();
        search.refresh(&entries, "", Options::default());
        assert_eq!(search.rows, [0, 1, 2, 3]);
        search.refresh(&entries, "alpha", Options::default());
        assert_eq!(search.rows, [1, 2, 0]);
        search.refresh(&entries, "РБТ", Options::default());
        assert_eq!(search.rows, [3]);
        search.refresh(&entries, &"a".repeat(129), Options::default());
        assert!(search.too_long && search.rows.is_empty());
        search.refresh(&entries, "missing", Options::default());
        assert!(!search.too_long && search.rows.is_empty());
        search.refresh(&entries, "", Options::default());
        assert_eq!(search.rows.len(), 4);
    }
}
