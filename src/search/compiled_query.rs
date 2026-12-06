//! Query compilation and per-candidate metadata and content evaluation.

use super::*;

#[derive(Clone, Copy, Default)]
pub(super) struct ObservedMetadata {
    pub(super) is_symlink: Option<bool>,
    pub(super) is_executable: Option<bool>,
    pub(super) is_regular: Option<bool>,
    pub(super) unix_mode: Option<u32>,
    pub(super) owner_uid: Option<u64>,
    pub(super) owner_gid: Option<u64>,
    pub(super) device_id: Option<u64>,
    pub(super) inode: Option<u64>,
    pub(super) file_type_bits: Option<u32>,
    pub(super) is_empty: Option<bool>,
    pub(super) is_broken_symlink: Option<bool>,
}

impl ObservedMetadata {
    pub(super) fn matches_types(
        self,
        entry: &FileEntry,
        types: &[crate::query::TypeCondition],
    ) -> Option<bool> {
        use crate::query::TypeCondition;
        let mut unknown = false;
        for kind in types {
            let matched = match kind {
                TypeCondition::File => Some(!entry.is_dir),
                TypeCondition::Empty => self.is_empty,
                TypeCondition::Regular => self.is_regular,
                TypeCondition::Symlink => self.is_symlink,
                TypeCondition::BrokenSymlink => self.is_broken_symlink,
                TypeCondition::Executable => self.is_executable,
                TypeCondition::Special(kind) => self.file_type_bits.map(|bits| bits == kind.bits()),
                TypeCondition::Kind(kind) => {
                    Some(crate::selection_summary::kind_of(entry) == *kind)
                }
            };
            match matched {
                Some(true) => return Some(true),
                None => unknown = true,
                Some(false) => {}
            }
        }
        if unknown { None } else { Some(false) }
    }
}

#[derive(Clone, Copy)]
struct MatchContext {
    before: usize,
    after: usize,
}

pub(super) struct CompiledQuery {
    case_sensitive: bool,
    pub(super) one_file_system: bool,
    pub(super) follow_symlinks: bool,
    pub(super) prune_matching_folders: bool,
    pub(super) search_archives: bool,
    pub(super) git_ignore: bool,
    pub(super) dot_ignore: bool,
    pub(super) fd_ignore: bool,
    pub(super) rg_ignore: bool,
    pub(super) ignore_parents: bool,
    pub(super) git_global_ignore: bool,
    pub(super) git_repository_exclude: bool,
    pub(super) require_git_for_ignore: bool,
    pub(super) ignore_case: bool,
    pub(super) custom_ignore_files: Arc<Vec<PathBuf>>,
    pub(super) hidden_mode: crate::query::HiddenMode,
    pub(super) exclusions: Arc<Vec<regex::Regex>>,
    pub(super) directory_markers: Arc<Vec<String>>,
    pub(super) directory_exclusions: Arc<Vec<crate::query::SearchPathMask>>,
    pub(super) max_depth: Option<usize>,
    pub(super) stop_after: Option<usize>,
    pub(super) predicates: Vec<CompiledPredicate>,
    pub(super) requires_content: bool,
    pub(super) content_read: crate::search_text::ReadOptions,
    pub(super) requires_empty: bool,
    pub(super) requires_broken_symlink: bool,
    requires_complete_content: bool,
    requires_boundary_context: bool,
    match_context: MatchContext,
    list_match_occurrences: bool,
    pub(super) requires_symlink_kind: bool,
    pub(super) requires_executable_kind: bool,
    pub(super) requires_regular_kind: bool,
    pub(super) requires_unix_mode: bool,
    pub(super) requires_file_type_bits: bool,
    pub(super) requires_allocation: bool,
    pub(super) requires_links: bool,
}

#[derive(Clone, Copy)]
pub(super) enum TimestampField {
    Modified,
    Accessed,
    Created,
    Changed,
}
impl TimestampField {
    pub(super) fn observed(self, entry: &FileEntry) -> Option<SystemTime> {
        match self {
            Self::Modified => entry.modified,
            Self::Accessed => entry.accessed,
            Self::Created => entry.created,
            Self::Changed => entry.changed,
        }
    }
}
pub(super) enum CompiledPredicate {
    UnixPermissions {
        pattern: crate::query::PermissionPattern,
        detail: String,
    },
    Timestamp {
        field: TimestampField,
        after: bool,
        boundary: SystemTime,
        detail: String,
    },
    NameGlob {
        original: String,
        regex: regex::Regex,
    },
    AnyExactPath(Vec<crate::query::SearchPathMask>),
    PathMask {
        mask: crate::query::SearchPathMask,
        exclude: bool,
        detail: String,
    },
    ExcludeFileGlob {
        original: String,
        regex: regex::Regex,
    },
    NotText {
        path: bool,
        matcher: TextMatcher,
        detail: String,
    },
    Name(TextMatcher),
    AnyName(Vec<TextMatcher>),
    Path {
        matcher: TextMatcher,
        full: bool,
        exclude: bool,
    },
    Content(TextMatcher),
    AnyContent(Vec<TextMatcher>),
    NotContent {
        matcher: TextMatcher,
        detail: String,
    },
    Metadata(Predicate),
}

pub(super) enum TextMatcher {
    WholeName {
        original: String,
        regex: regex::Regex,
    },
    WholeLine {
        original: String,
        regex: regex::Regex,
    },
    LinePattern {
        original: String,
        regex: regex::Regex,
        invert: bool,
        minimum: usize,
        maximum: Option<usize>,
    },
    WholeWord {
        original: String,
        regex: regex::Regex,
    },
    WholeWordRegex {
        original: String,
        regex: regex::Regex,
    },
    NegatedGlob {
        original: String,
        regex: regex::Regex,
    },
    ExtendedGlob {
        original: String,
        glob: crate::name_filter::ExtendedGlob,
        excluded: bool,
    },
    PanelFilter {
        value: String,
        case_sensitive: bool,
    },
    Exact {
        original: String,
        regex: regex::Regex,
    },
    Fuzzy {
        value: String,
        case_sensitive: bool,
    },
    Regex {
        original: String,
        regex: regex::Regex,
    },
}

pub(super) struct TextMatch {
    score: i32,
    pub(super) matched_ranges: Vec<(usize, usize)>,
    detail: String,
}

impl TextMatcher {
    #[cfg(test)]
    pub(super) fn new(mode: MatchMode, value: String) -> Result<Self, QueryError> {
        Self::new_case(mode, value, false)
    }

    fn new_case(mode: MatchMode, value: String, case_sensitive: bool) -> Result<Self, QueryError> {
        match mode {
            MatchMode::Exact => {
                // An escaped literal always parses, but a huge pasted token
                // can still exceed the compiled-size limit.
                let regex = regex::RegexBuilder::new(&regex::escape(&value))
                    .case_insensitive(!case_sensitive)
                    .build()
                    .map_err(|error| QueryError {
                        token: value.clone(),
                        message: error.to_string(),
                    })?;
                Ok(Self::Exact {
                    original: value,
                    regex,
                })
            }
            MatchMode::Fuzzy => Ok(Self::Fuzzy {
                value,
                case_sensitive,
            }),
            MatchMode::Regex => {
                let regex = regex::RegexBuilder::new(&value)
                    .case_insensitive(!case_sensitive)
                    .build()
                    .map_err(|error| QueryError {
                        token: value.clone(),
                        message: error.to_string(),
                    })?;
                Ok(Self::Regex {
                    original: value,
                    regex,
                })
            }
        }
    }

    fn evaluate_bounded(&self, candidate: &str, boundary_unknown: bool) -> Option<TextMatch> {
        if let Self::LinePattern {
            original,
            regex,
            invert,
            minimum,
            maximum,
        } = self
        {
            let mut offset = 0;
            let mut matched = 0;
            let mut first_match = None;
            for segment in candidate.split_inclusive(['\r', '\n']) {
                if segment == "\n" && offset > 0 && candidate.as_bytes()[offset - 1] == b'\r' {
                    offset += segment.len();
                    continue;
                }
                let line = if let Some(line) = segment.strip_suffix(['\r', '\n']) {
                    line
                } else if boundary_unknown {
                    break;
                } else {
                    segment
                };
                if regex.is_match(line) != *invert {
                    matched += 1;
                    if let Some(maximum) = maximum {
                        if matched > *maximum {
                            return None;
                        }
                        first_match.get_or_insert((offset, offset + line.len()));
                        offset += segment.len();
                        continue;
                    }
                    if matched < *minimum {
                        offset += segment.len();
                        continue;
                    }
                    let range = byte_range_to_char_range(candidate, offset, offset + line.len());
                    return Some(TextMatch {
                        score: 120 - range.0.min(100) as i32,
                        matched_ranges: vec![range],
                        detail: if *invert {
                            format!("line differs from {original:?}")
                        } else if *minimum > 1 {
                            format!("at least {minimum} lines match {original:?}")
                        } else {
                            format!("whole line regex {original:?}")
                        },
                    });
                }
                offset += segment.len();
            }
            return if maximum.is_some() && !boundary_unknown && matched >= *minimum {
                Some(TextMatch {
                    score: 0,
                    matched_ranges: first_match
                        .into_iter()
                        .map(|(start, end)| byte_range_to_char_range(candidate, start, end))
                        .collect(),
                    detail: format!("{matched} matching lines for {original:?}"),
                })
            } else {
                None
            };
        }
        let (original, regex, detail, whole_line) = match self {
            Self::WholeWord { original, regex } => (original, regex, "whole word literal", false),
            Self::WholeWordRegex { original, regex } => {
                (original, regex, "whole word regex", false)
            }
            Self::WholeLine { original, regex } => (original, regex, "whole line literal", true),
            _ => return self.evaluate(candidate),
        };
        // A lossy replacement at a truncated UTF-8 tail is not a proven delimiter.
        let candidate = if boundary_unknown {
            candidate.trim_end_matches('\u{fffd}')
        } else {
            candidate
        };
        // An empty file has no lines; EOF after a terminator is no extra line.
        if whole_line && candidate.is_empty() {
            return None;
        }
        let found = regex.find_iter(candidate).find(|found| {
            (!boundary_unknown || found.end() < candidate.len())
                && (!whole_line || found.start() < candidate.len())
        })?;
        let range = byte_range_to_char_range(candidate, found.start(), found.end());
        Some(TextMatch {
            score: 120 - range.0.min(100) as i32,
            matched_ranges: vec![range],
            detail: format!("{detail} {original:?}"),
        })
    }

    pub(super) fn evaluate(&self, candidate: &str) -> Option<TextMatch> {
        match self {
            Self::WholeWord { .. }
            | Self::WholeWordRegex { .. }
            | Self::WholeLine { .. }
            | Self::LinePattern { .. } => self.evaluate_bounded(candidate, false),
            Self::NegatedGlob { original, regex } => {
                (!regex.is_match(candidate)).then(|| TextMatch {
                    score: 0,
                    matched_ranges: Vec::new(),
                    detail: format!("name excludes glob {original:?}"),
                })
            }
            Self::ExtendedGlob {
                original,
                glob,
                excluded,
            } => (glob.is_match(candidate) != *excluded).then(|| TextMatch {
                score: 100,
                matched_ranges: Vec::new(),
                detail: format!("extended glob {original:?}"),
            }),
            Self::PanelFilter {
                value,
                case_sensitive,
            } => {
                if crate::name_filter::is_fuzzy_query(value) {
                    return crate::fuzzy::score_case(value, candidate, *case_sensitive).map(
                        |matched| TextMatch {
                            score: matched.score,
                            matched_ranges: matched.matched_ranges,
                            detail: format!("pane filter {value:?}"),
                        },
                    );
                }
                if !crate::name_filter::is_match_case(value, candidate, *case_sensitive) {
                    return None;
                }
                let ranges =
                    crate::name_filter::matched_ranges_case(value, candidate, *case_sensitive);
                let position = ranges.first().map_or(0, |range| range.0.min(100)) as i32;
                Some(TextMatch {
                    score: 120 - position,
                    matched_ranges: ranges,
                    detail: format!("pane filter {value:?}"),
                })
            }
            Self::Exact { original, regex } | Self::WholeName { original, regex } => {
                let found = regex.find(candidate)?;
                let ranges = vec![byte_range_to_char_range(
                    candidate,
                    found.start(),
                    found.end(),
                )];
                let position = ranges[0].0.min(100) as i32;
                Some(TextMatch {
                    score: 120 - position,
                    matched_ranges: ranges,
                    detail: if matches!(self, Self::WholeName { .. }) {
                        format!("whole name literal {original:?}")
                    } else {
                        format!("literal {original:?}")
                    },
                })
            }
            Self::Fuzzy {
                value,
                case_sensitive,
            } => crate::fuzzy::score_case(value, candidate, *case_sensitive).map(|matched| {
                TextMatch {
                    score: matched.score,
                    matched_ranges: matched.matched_ranges,
                    detail: format!("fuzzy {value:?}"),
                }
            }),
            Self::Regex { original, regex } => regex.find(candidate).map(|found| TextMatch {
                score: 100,
                matched_ranges: vec![byte_range_to_char_range(
                    candidate,
                    found.start(),
                    found.end(),
                )],
                detail: format!("regex {original:?}"),
            }),
        }
    }
}

/// Whether `entry` passes `query`'s metadata stage (everything but content),
/// matching `path:` against the full path.
#[cfg(test)]
pub fn query_matches_metadata(query: &Query, entry: &FileEntry, now: SystemTime) -> bool {
    CompiledQuery::new(query.clone()).is_ok_and(|compiled| {
        compiled
            .evaluate_metadata(
                entry,
                Path::new(""),
                now,
                ObservedMetadata {
                    is_symlink: Some(entry.is_symlink()),
                    is_broken_symlink: entry.symlink.as_ref().and_then(|info| match info.state {
                        crate::panel::LinkTargetState::Available => Some(false),
                        crate::panel::LinkTargetState::Missing => Some(true),
                        crate::panel::LinkTargetState::Unavailable(_) => None,
                    }),
                    unix_mode: entry.permissions.as_ref().and_then(crate::query::unix_mode),
                    is_regular: entry.hard_link_count().map(|_| true),
                    owner_uid: entry.owner_uid,
                    owner_gid: entry.owner_gid,
                    device_id: entry.filesystem_id().map(|p| p.0),
                    inode: entry.filesystem_id().map(|p| p.1),
                    ..Default::default()
                },
            )
            .is_some()
    })
}

impl CompiledQuery {
    pub(super) fn new(query: Query) -> Result<Self, QueryError> {
        query.validate()?;
        let requires_content = query.requires_content();
        let requires_empty = query.predicates.iter().any(|predicate| match predicate {
            Predicate::Empty => true,
            Predicate::TypesAny(types) => types.contains(&crate::query::TypeCondition::Empty),
            _ => false,
        });
        let requires_broken_symlink = query.predicates.iter().any(|p| match p {
            Predicate::BrokenSymlinks => true,
            Predicate::TypesAny(types) => {
                types.contains(&crate::query::TypeCondition::BrokenSymlink)
            }
            _ => false,
        });
        let requires_symlink_kind = query.predicates.contains(&Predicate::SymlinksOnly);
        let requires_executable_kind = query.predicates.contains(&Predicate::ExecutableFiles);
        let requires_regular_kind = query.predicates.contains(&Predicate::RegularFiles);
        let requires_file_type_bits = query
            .predicates
            .iter()
            .any(|p| matches!(p, Predicate::SpecialFileType(_)));
        let requires_unix_mode = query
            .predicates
            .iter()
            .any(|p| matches!(p, Predicate::UnixPermissions(_)));
        let requires_links = query
            .predicates
            .iter()
            .any(|p| matches!(p, Predicate::MinLinks(_) | Predicate::MaxLinks(_)));
        let requires_allocation = query
            .predicates
            .iter()
            .any(|p| matches!(p, Predicate::MinAllocated(_) | Predicate::MaxAllocated(_)));
        let case_sensitive = query.case_sensitive();
        let requires_boundary_context = query.predicates.iter().any(|predicate| {
            matches!(
                predicate,
                Predicate::ContentWord(_)
                    | Predicate::ContentWordExcludes(_)
                    | Predicate::ContentWordRegex(_)
                    | Predicate::ContentWordRegexExcludes(_)
                    | Predicate::ContentLine(_)
                    | Predicate::ContentLineExcludes(_)
                    | Predicate::ContentLineRegex(_)
                    | Predicate::ContentLineRegexExcludes(_)
                    | Predicate::ContentLineMismatch { .. }
                    | Predicate::MinMatchingLines { .. }
                    | Predicate::MaxMatchingLines { .. }
                    | Predicate::MatchingLineRange { .. }
            )
        });
        let requires_complete_content = query.predicates.iter().any(|predicate| {
            matches!(
                predicate,
                Predicate::ContentExcludes(_)
                    | Predicate::ContentRegex(_)
                    | Predicate::ContentRegexExcludes(_)
                    | Predicate::ContentWordExcludes(_)
                    | Predicate::ContentWordRegexExcludes(_)
                    | Predicate::ContentLineExcludes(_)
                    | Predicate::ContentLineRegexExcludes(_)
                    | Predicate::MaxMatchingLines { .. }
                    | Predicate::MatchingLineRange { .. }
            )
        });
        let hidden_mode = query
            .predicates
            .iter()
            .find_map(|predicate| match predicate {
                Predicate::Hidden(mode) => Some(*mode),
                _ => None,
            })
            .unwrap_or_default();
        let one_file_system = query.predicates.contains(&Predicate::OneFileSystem);
        let prune_matching_folders = query.predicates.contains(&Predicate::PruneMatchingFolders);
        let follow_symlinks = query.predicates.contains(&Predicate::FollowSymlinks);
        let mut git_ignore = false;
        let mut local_ignore = false;
        let mut dot_ignore = None;
        let mut fd_ignore = None;
        let mut rg_ignore = None;
        let mut ignore_parents = false;
        let mut git_global_ignore = false;
        let mut git_repository_exclude = None;
        let mut require_git_for_ignore = false;
        let mut ignore_case = false;
        let mut bypass_ignore = false;
        let mut automatic_ignore = true;
        let mut custom_ignore = true;
        for predicate in &query.predicates {
            match *predicate {
                Predicate::GitIgnore(enabled) => git_ignore = enabled,
                Predicate::IgnoreParents(enabled) => ignore_parents = enabled,
                Predicate::GitGlobalIgnore(enabled) => git_global_ignore = enabled,
                Predicate::GitRepositoryExclude(enabled) => git_repository_exclude = Some(enabled),
                Predicate::GitRequiredForIgnore(enabled) => require_git_for_ignore = enabled,
                Predicate::IgnoreRulesCaseInsensitive(enabled) => ignore_case = enabled,
                Predicate::BypassIgnoreFiles(enabled) => bypass_ignore = enabled,
                Predicate::IgnoreFileScope(crate::query::IgnoreFileScope::Automatic, enabled) => {
                    automatic_ignore = enabled
                }
                Predicate::IgnoreFileScope(crate::query::IgnoreFileScope::Custom, enabled) => {
                    custom_ignore = enabled
                }
                Predicate::LocalIgnore(crate::query::LocalIgnoreSource::DotIgnore, enabled) => {
                    dot_ignore = Some(enabled)
                }
                Predicate::LocalIgnore(crate::query::LocalIgnoreSource::FdIgnore, enabled) => {
                    fd_ignore = Some(enabled)
                }
                Predicate::LocalIgnore(crate::query::LocalIgnoreSource::RgIgnore, enabled) => {
                    rg_ignore = Some(enabled)
                }
                Predicate::IgnoreFiles(enabled) => {
                    git_ignore = enabled;
                    local_ignore = enabled;
                }
                _ => {}
            }
        }
        let use_automatic_ignore = !bypass_ignore && automatic_ignore;
        let custom_ignore_files = Arc::new(if bypass_ignore || !custom_ignore {
            Vec::new()
        } else {
            query
                .predicates
                .iter()
                .filter_map(|predicate| match predicate {
                    Predicate::IgnoreFile(path) => Some(PathBuf::from(path)),
                    _ => None,
                })
                .collect()
        });
        let search_archives = !query.predicates.contains(&Predicate::SearchArchives(false));
        let max_depth = query
            .predicates
            .iter()
            .filter_map(|predicate| match predicate {
                Predicate::MaxDepth(depth) => Some(*depth),
                _ => None,
            })
            .min();
        let exclusions = Arc::new(
            query
                .predicates
                .iter()
                .filter_map(|predicate| match predicate {
                    Predicate::ExcludeGlob(value) => {
                        Some(crate::query::compile_name_glob(value, case_sensitive))
                    }
                    _ => None,
                })
                .collect::<Result<Vec<_>, _>>()?,
        );
        let directory_exclusions = Arc::new(
            query
                .predicates
                .iter()
                .filter_map(|predicate| match predicate {
                    Predicate::ExcludeDirGlob(value) => {
                        Some(crate::query::compile_directory_mask(value, case_sensitive))
                    }
                    _ => None,
                })
                .collect::<Result<Vec<_>, _>>()?,
        );
        let directory_markers = Arc::new(
            query
                .predicates
                .iter()
                .filter_map(|predicate| match predicate {
                    Predicate::ExcludeMarkedDir(name) => Some(name.clone()),
                    _ => None,
                })
                .collect(),
        );
        let stop_after = query
            .predicates
            .iter()
            .filter_map(|predicate| match predicate {
                Predicate::StopAfter(count) => Some(*count),
                _ => None,
            })
            .min();
        let mut context = 1;
        let mut context_before = None;
        let mut context_after = None;
        for predicate in &query.predicates {
            match predicate {
                Predicate::MatchContext(count) => context = *count,
                Predicate::MatchContextBefore(count) => context_before = Some(*count),
                Predicate::MatchContextAfter(count) => context_after = Some(*count),
                _ => {}
            }
        }
        let match_context = MatchContext {
            before: context_before.unwrap_or(context),
            after: context_after.unwrap_or(context),
        };
        let mut predicates = Vec::with_capacity(query.predicates.len());
        let content_read = query.content_read_options();
        let list_match_occurrences = query.predicates.contains(&Predicate::ListMatchOccurrences);
        for predicate in query.predicates {
            let compiled = match predicate {
                Predicate::UnixPermissions(value) => {
                    let pattern = crate::query::parse_permissions(&value)?;
                    CompiledPredicate::UnixPermissions {
                        pattern,
                        detail: format!("perm:{value}"),
                    }
                }
                Predicate::PathExactAny(paths) => CompiledPredicate::AnyExactPath(
                    paths
                        .iter()
                        .map(|path| crate::query::compile_search_exact_path(path, case_sensitive))
                        .collect::<Result<Vec<_>, _>>()?,
                ),
                Predicate::PathExact { path, exclude } => CompiledPredicate::PathMask {
                    mask: crate::query::compile_search_exact_path(&path, case_sensitive)?,
                    detail: if exclude {
                        format!("notpathexact:{path}")
                    } else {
                        format!("pathexact:{path}")
                    },
                    exclude,
                },
                Predicate::PathGlob {
                    pattern,
                    exclude,
                    ignore_case,
                    full,
                } => CompiledPredicate::PathMask {
                    mask: crate::query::compile_query_path_mask(
                        &pattern,
                        case_sensitive && !ignore_case,
                        full,
                    )?,
                    detail: format!(
                        "{}:{pattern}",
                        crate::query::path_glob_field(exclude, ignore_case, full)
                    ),
                    exclude,
                },
                Predicate::NameGlob(value) => CompiledPredicate::NameGlob {
                    regex: crate::query::compile_name_glob(&value, case_sensitive)?,
                    original: value,
                },
                Predicate::ExcludeFileGlob(value) => CompiledPredicate::ExcludeFileGlob {
                    regex: crate::query::compile_name_glob(&value, case_sensitive)?,
                    original: value,
                },
                Predicate::NameFilter(value) => {
                    let (value, case_sensitive) =
                        match value.strip_prefix(crate::name_filter::CASE_PREFIX) {
                            Some(pattern) => (
                                crate::name_filter::normalized_query(pattern).to_string(),
                                true,
                            ),
                            None => (value, case_sensitive),
                        };
                    if let Some(pattern) =
                        value.strip_prefix(crate::name_filter::EXCLUDE_GLOB_PREFIX)
                    {
                        CompiledPredicate::Name(TextMatcher::NegatedGlob {
                            original: pattern.to_string(),
                            regex: crate::query::compile_name_glob(pattern, case_sensitive)?,
                        })
                    } else if let Some(pattern) = value
                        .strip_prefix(crate::name_filter::EXTENDED_GLOB_PREFIX)
                        .or_else(|| {
                            value.strip_prefix(crate::name_filter::EXCLUDE_EXTENDED_GLOB_PREFIX)
                        })
                    {
                        let glob =
                            crate::name_filter::compile_extended_glob(pattern, case_sensitive)
                                .map_err(|error| QueryError {
                                    token: value.clone(),
                                    message: error.to_string(),
                                })?;
                        CompiledPredicate::Name(TextMatcher::ExtendedGlob {
                            original: pattern.to_string(),
                            glob,
                            excluded: value
                                .starts_with(crate::name_filter::EXCLUDE_EXTENDED_GLOB_PREFIX),
                        })
                    } else if let Some(pattern) =
                        value.strip_prefix(crate::name_filter::GLOB_PREFIX)
                    {
                        CompiledPredicate::NameGlob {
                            regex: crate::query::compile_name_glob(pattern, case_sensitive)?,
                            original: pattern.to_string(),
                        }
                    } else if let Some(pattern) =
                        value.strip_prefix(crate::name_filter::REGEX_PREFIX)
                    {
                        let regex = crate::name_filter::compile_regex(pattern, case_sensitive)
                            .map_err(|error| QueryError {
                                token: value.clone(),
                                message: error.to_string(),
                            })?;
                        CompiledPredicate::Name(TextMatcher::Regex {
                            original: pattern.to_string(),
                            regex,
                        })
                    } else {
                        CompiledPredicate::Name(TextMatcher::PanelFilter {
                            value,
                            case_sensitive,
                        })
                    }
                }
                Predicate::NameExact(value) => CompiledPredicate::Name(TextMatcher::WholeName {
                    regex: crate::query::compile_exact_name(&value, case_sensitive)?,
                    original: value,
                }),
                Predicate::NameNotExact(value) => CompiledPredicate::NotText {
                    path: false,
                    detail: format!("no whole name literal match for {value:?}"),
                    matcher: TextMatcher::WholeName {
                        regex: crate::query::compile_exact_name(&value, case_sensitive)?,
                        original: value,
                    },
                },
                Predicate::NameExcludes(value) => CompiledPredicate::NotText {
                    path: false,
                    detail: format!("no {} name match for {value:?}", query.mode.label()),
                    matcher: TextMatcher::new_case(query.mode, value, case_sensitive)?,
                },
                Predicate::PathExcludes(value) => CompiledPredicate::NotText {
                    path: true,
                    detail: format!("no {} path match for {value:?}", query.mode.label()),
                    matcher: TextMatcher::new_case(query.mode, value, case_sensitive)?,
                },
                Predicate::NameContains(value) => CompiledPredicate::Name(TextMatcher::new_case(
                    query.mode,
                    value,
                    case_sensitive,
                )?),
                Predicate::PathContains(value) => CompiledPredicate::Path {
                    matcher: TextMatcher::new_case(query.mode, value, case_sensitive)?,
                    full: false,
                    exclude: false,
                },
                Predicate::FullPath { pattern, exclude } => CompiledPredicate::Path {
                    matcher: TextMatcher::new_case(query.mode, pattern, case_sensitive)?,
                    full: true,
                    exclude,
                },
                Predicate::NameExactAny(values) => CompiledPredicate::AnyName(
                    values
                        .into_iter()
                        .map(|value| {
                            Ok(TextMatcher::WholeName {
                                regex: crate::query::compile_exact_name(&value, case_sensitive)?,
                                original: value,
                            })
                        })
                        .collect::<Result<Vec<_>, crate::query::QueryError>>()?,
                ),
                Predicate::NameAny(values) => CompiledPredicate::AnyName(
                    values
                        .into_iter()
                        .map(|value| TextMatcher::new_case(query.mode, value, case_sensitive))
                        .collect::<Result<Vec<_>, _>>()?,
                ),
                Predicate::ContentAny(values) => CompiledPredicate::AnyContent(
                    values
                        .into_iter()
                        .map(|value| TextMatcher::new_case(query.mode, value, case_sensitive))
                        .collect::<Result<Vec<_>, _>>()?,
                ),
                Predicate::ContentLine(value) => {
                    CompiledPredicate::Content(TextMatcher::WholeLine {
                        regex: crate::query::compile_content_line(&value, case_sensitive)?,
                        original: value,
                    })
                }
                Predicate::ContentLineExcludes(value) => CompiledPredicate::NotContent {
                    detail: format!("no whole line literal content match for {value:?}"),
                    matcher: TextMatcher::WholeLine {
                        regex: crate::query::compile_content_line(&value, case_sensitive)?,
                        original: value,
                    },
                },
                Predicate::ContentLineRegex(value) => {
                    CompiledPredicate::Content(TextMatcher::LinePattern {
                        regex: crate::query::compile_content_line_regex(&value, case_sensitive)?,
                        original: value,
                        invert: false,
                        minimum: 1,
                        maximum: None,
                    })
                }
                Predicate::ContentLineRegexExcludes(value) => CompiledPredicate::NotContent {
                    detail: format!("no whole line regex content match for {value:?}"),
                    matcher: TextMatcher::LinePattern {
                        regex: crate::query::compile_content_line_regex(&value, case_sensitive)?,
                        original: value,
                        invert: false,
                        minimum: 1,
                        maximum: None,
                    },
                },
                Predicate::MatchingLineRange {
                    minimum,
                    maximum,
                    pattern,
                } => CompiledPredicate::Content(TextMatcher::LinePattern {
                    regex: crate::query::compile_content_line_regex(&pattern, case_sensitive)?,
                    original: pattern,
                    invert: false,
                    minimum,
                    maximum: Some(maximum),
                }),
                Predicate::MaxMatchingLines { maximum, pattern } => {
                    CompiledPredicate::Content(TextMatcher::LinePattern {
                        regex: crate::query::compile_content_line_regex(&pattern, case_sensitive)?,
                        original: pattern,
                        invert: false,
                        minimum: 0,
                        maximum: Some(maximum),
                    })
                }
                Predicate::MinMatchingLines { minimum, pattern } => {
                    CompiledPredicate::Content(TextMatcher::LinePattern {
                        regex: crate::query::compile_content_line_regex(&pattern, case_sensitive)?,
                        original: pattern,
                        invert: false,
                        minimum,
                        maximum: None,
                    })
                }
                Predicate::ContentLineMismatch { value, regex } => {
                    CompiledPredicate::Content(TextMatcher::LinePattern {
                        regex: crate::query::compile_content_mismatch_line(
                            &value,
                            case_sensitive,
                            regex,
                        )?,
                        original: value,
                        invert: true,
                        minimum: 1,
                        maximum: None,
                    })
                }
                Predicate::ContentWordRegex(value) => {
                    CompiledPredicate::Content(TextMatcher::WholeWordRegex {
                        regex: crate::query::compile_content_word_regex(&value, case_sensitive)?,
                        original: value,
                    })
                }
                Predicate::ContentWordRegexExcludes(value) => CompiledPredicate::NotContent {
                    detail: format!("no whole word regex content match for {value:?}"),
                    matcher: TextMatcher::WholeWordRegex {
                        regex: crate::query::compile_content_word_regex(&value, case_sensitive)?,
                        original: value,
                    },
                },
                Predicate::ContentWord(value) => {
                    CompiledPredicate::Content(TextMatcher::WholeWord {
                        regex: crate::query::compile_content_word(&value, case_sensitive)?,
                        original: value,
                    })
                }
                Predicate::ContentWordExcludes(value) => CompiledPredicate::NotContent {
                    detail: format!("no whole word literal content match for {value:?}"),
                    matcher: TextMatcher::WholeWord {
                        regex: crate::query::compile_content_word(&value, case_sensitive)?,
                        original: value,
                    },
                },
                Predicate::ContentExcludes(value) => CompiledPredicate::NotContent {
                    detail: format!("no {} content match for {value:?}", query.mode.label()),
                    matcher: TextMatcher::new_case(query.mode, value, case_sensitive)?,
                },
                Predicate::ContentRegex(value) => CompiledPredicate::Content(
                    TextMatcher::new_case(MatchMode::Regex, value, case_sensitive)?,
                ),
                Predicate::ContentRegexExcludes(value) => CompiledPredicate::NotContent {
                    detail: format!("no content regex match for {value:?}"),
                    matcher: TextMatcher::new_case(MatchMode::Regex, value, case_sensitive)?,
                },
                Predicate::ContentContains(value) => CompiledPredicate::Content(
                    TextMatcher::new_case(query.mode, value, case_sensitive)?,
                ),
                Predicate::Extension(value) => {
                    CompiledPredicate::Metadata(Predicate::Extension(if case_sensitive {
                        value
                    } else {
                        value.to_lowercase()
                    }))
                }
                Predicate::ExtensionsAny(values) => {
                    CompiledPredicate::Metadata(Predicate::ExtensionsAny(
                        values
                            .into_iter()
                            .map(|value| {
                                if case_sensitive {
                                    value
                                } else {
                                    value.to_lowercase()
                                }
                            })
                            .collect(),
                    ))
                }
                Predicate::ModifiedAfter(value) => CompiledPredicate::Timestamp {
                    field: TimestampField::Modified,
                    after: true,
                    detail: format!("after:{value}"),
                    boundary: crate::query::parse_search_time(&value)?,
                },
                Predicate::ModifiedBefore(value) => CompiledPredicate::Timestamp {
                    field: TimestampField::Modified,
                    after: false,
                    detail: format!("before:{value}"),
                    boundary: crate::query::parse_search_time(&value)?,
                },
                Predicate::AccessedAfter(value) => CompiledPredicate::Timestamp {
                    field: TimestampField::Accessed,
                    after: true,
                    detail: format!("accessed-after:{value}"),
                    boundary: crate::query::parse_search_time(&value)?,
                },
                Predicate::AccessedBefore(value) => CompiledPredicate::Timestamp {
                    field: TimestampField::Accessed,
                    after: false,
                    detail: format!("accessed-before:{value}"),
                    boundary: crate::query::parse_search_time(&value)?,
                },
                Predicate::CreatedAfter(value) => CompiledPredicate::Timestamp {
                    field: TimestampField::Created,
                    after: true,
                    detail: format!("created-after:{value}"),
                    boundary: crate::query::parse_search_time(&value)?,
                },
                Predicate::CreatedBefore(value) => CompiledPredicate::Timestamp {
                    field: TimestampField::Created,
                    after: false,
                    detail: format!("created-before:{value}"),
                    boundary: crate::query::parse_search_time(&value)?,
                },
                Predicate::ChangedAfter(value) => CompiledPredicate::Timestamp {
                    field: TimestampField::Changed,
                    after: true,
                    detail: format!("changed-after:{value}"),
                    boundary: crate::query::parse_search_time(&value)?,
                },
                Predicate::ChangedBefore(value) => CompiledPredicate::Timestamp {
                    field: TimestampField::Changed,
                    after: false,
                    detail: format!("changed-before:{value}"),
                    boundary: crate::query::parse_search_time(&value)?,
                },
                Predicate::MatchContext(_)
                | Predicate::MatchContextBefore(_)
                | Predicate::MatchContextAfter(_)
                | Predicate::FollowSymlinks
                | Predicate::PruneMatchingFolders
                | Predicate::ListMatchOccurrences => continue,
                metadata => CompiledPredicate::Metadata(metadata),
            };
            predicates.push(compiled);
        }
        Ok(Self {
            case_sensitive,
            one_file_system,
            follow_symlinks,
            prune_matching_folders,
            search_archives,
            git_ignore: use_automatic_ignore && git_ignore,
            dot_ignore: use_automatic_ignore && dot_ignore.unwrap_or(local_ignore),
            fd_ignore: use_automatic_ignore && fd_ignore.unwrap_or(local_ignore),
            rg_ignore: use_automatic_ignore && rg_ignore.unwrap_or(local_ignore),
            ignore_parents,
            git_global_ignore: use_automatic_ignore && git_global_ignore,
            git_repository_exclude: use_automatic_ignore
                && git_repository_exclude.unwrap_or(git_ignore),
            require_git_for_ignore,
            ignore_case,
            custom_ignore_files,
            hidden_mode,
            exclusions,
            directory_exclusions,
            directory_markers,
            max_depth,
            stop_after,
            match_context,
            list_match_occurrences,
            predicates,
            requires_content,
            content_read,
            requires_empty,
            requires_broken_symlink,
            requires_complete_content,
            requires_boundary_context,
            requires_symlink_kind,
            requires_executable_kind,
            requires_regular_kind,
            requires_unix_mode,
            requires_file_type_bits,
            requires_allocation,
            requires_links,
        })
    }

    /// `root` is the search root: `path:` matches the path below it, as the
    /// Find list shows it, so terms in the root itself do not match every hit.
    pub(super) fn evaluate_metadata(
        &self,
        entry: &FileEntry,
        root: &Path,
        now: SystemTime,
        observed: ObservedMetadata,
    ) -> Option<MatchExplanation> {
        if self.hidden_mode != crate::query::HiddenMode::Include {
            let hidden = dot_hidden_path(&entry.path, root);
            if (self.hidden_mode == crate::query::HiddenMode::Only) != hidden {
                return None;
            }
        }
        if excluded_path(&entry.path, root, &self.exclusions)
            || (entry.is_dir
                && self
                    .directory_exclusions
                    .iter()
                    .any(|pattern| pattern.matches_name(&entry.name)))
        {
            return None;
        }
        let mut explanation = MatchExplanation::default();
        for predicate in &self.predicates {
            match predicate {
                CompiledPredicate::UnixPermissions { pattern, detail } => {
                    let mode = observed.unix_mode?;
                    if !pattern.matches(mode) {
                        return None;
                    }
                    explanation.components.push(MatchComponent {
                        position: None,
                        line_context: None,
                        field: "filter",
                        detail: detail.clone(),
                        score: 0,
                        matched_ranges: Vec::new(),
                    });
                }
                CompiledPredicate::NameGlob { original, regex } => {
                    if !regex.is_match(&entry.name) {
                        return None;
                    }
                    explanation.total_score += 100;
                    explanation.components.push(MatchComponent {
                        position: None,
                        line_context: None,
                        field: "name",
                        detail: format!("glob {original:?}"),
                        score: 100,
                        matched_ranges: vec![(0, entry.name.chars().count())],
                    });
                }
                CompiledPredicate::ExcludeFileGlob { original, regex } => {
                    if !entry.is_dir && regex.is_match(&entry.name) {
                        return None;
                    }
                    explanation.components.push(MatchComponent {
                        position: None,
                        line_context: None,
                        field: "filter",
                        detail: format!("excludefile:{original}"),
                        score: 0,
                        matched_ranges: Vec::new(),
                    });
                }
                CompiledPredicate::NotText {
                    path,
                    matcher,
                    detail,
                } => {
                    let candidate = if *path {
                        entry
                            .path
                            .strip_prefix(root)
                            .unwrap_or(&entry.path)
                            .to_string_lossy()
                    } else {
                        std::borrow::Cow::Borrowed(entry.name.as_str())
                    };
                    if matcher.evaluate(&candidate).is_some() {
                        return None;
                    }
                    explanation.components.push(MatchComponent {
                        position: None,
                        line_context: None,
                        field: if *path { "path" } else { "name" },
                        detail: detail.clone(),
                        score: 0,
                        matched_ranges: Vec::new(),
                    });
                }
                CompiledPredicate::AnyName(matchers) => {
                    let matched = matchers
                        .iter()
                        .find_map(|matcher| matcher.evaluate(&entry.name))?;
                    explanation.total_score += matched.score;
                    explanation.components.push(MatchComponent {
                        position: None,
                        line_context: None,
                        field: "name",
                        detail: format!("any name: {}", matched.detail),
                        score: matched.score,
                        matched_ranges: matched.matched_ranges,
                    });
                }
                CompiledPredicate::Name(matcher) => {
                    let matched = matcher.evaluate(&entry.name)?;
                    explanation.total_score += matched.score;
                    explanation.components.push(MatchComponent {
                        position: None,
                        line_context: None,
                        field: "name",
                        detail: matched.detail,
                        score: matched.score,
                        matched_ranges: matched.matched_ranges,
                    });
                }
                CompiledPredicate::AnyExactPath(paths) => {
                    if !paths
                        .iter()
                        .any(|mask| mask.matches_path(&entry.path, root))
                    {
                        return None;
                    }
                    explanation.components.push(MatchComponent {
                        position: None,
                        line_context: None,
                        field: "path",
                        detail: "one of the exact paths".into(),
                        score: 0,
                        matched_ranges: Vec::new(),
                    });
                }
                CompiledPredicate::PathMask {
                    mask,
                    exclude,
                    detail,
                } => {
                    if mask.matches_path(&entry.path, root) == *exclude {
                        return None;
                    }
                    explanation.components.push(MatchComponent {
                        position: None,
                        line_context: None,
                        field: "path",
                        detail: detail.clone(),
                        score: 0,
                        matched_ranges: Vec::new(),
                    });
                }
                CompiledPredicate::Path {
                    matcher,
                    full,
                    exclude,
                } => {
                    let absolute;
                    let path = if *full {
                        if entry.path.is_absolute() {
                            entry.path.as_path()
                        } else {
                            absolute = std::path::absolute(&entry.path).ok()?;
                            &absolute
                        }
                    } else {
                        entry.path.strip_prefix(root).unwrap_or(&entry.path)
                    };
                    let matched = matcher.evaluate(&path.to_string_lossy());
                    let field = if *full { "full path" } else { "path" };
                    let (score, detail, matched_ranges) = match (*exclude, matched) {
                        (false, Some(matched)) => {
                            (matched.score, matched.detail, matched.matched_ranges)
                        }
                        (true, None) => (
                            0,
                            "excluded full-path pattern did not match".into(),
                            Vec::new(),
                        ),
                        _ => return None,
                    };
                    explanation.total_score += score;
                    explanation.components.push(MatchComponent {
                        position: None,
                        line_context: None,
                        field,
                        detail,
                        score,
                        matched_ranges,
                    });
                }
                CompiledPredicate::Content(_)
                | CompiledPredicate::AnyContent(_)
                | CompiledPredicate::NotContent { .. } => {}
                CompiledPredicate::Timestamp {
                    field,
                    after,
                    boundary,
                    detail,
                } => {
                    let modified = field.observed(entry)?;
                    if !if *after {
                        modified > *boundary
                    } else {
                        modified < *boundary
                    } {
                        return None;
                    }
                    explanation.components.push(MatchComponent {
                        position: None,
                        line_context: None,
                        field: "filter",
                        detail: detail.clone(),
                        score: 0,
                        matched_ranges: Vec::new(),
                    });
                }
                CompiledPredicate::Metadata(predicate) => {
                    let matches = match predicate {
                        Predicate::DeviceId { id, exclude } => observed
                            .device_id
                            .is_some_and(|actual| (actual == *id) != *exclude),
                        Predicate::Inode { id, exclude } => observed
                            .inode
                            .is_some_and(|actual| (actual == *id) != *exclude),
                        Predicate::OwnerId { id, exclude } => observed
                            .owner_uid
                            .is_some_and(|actual| (actual == *id) != *exclude),
                        Predicate::GroupId { id, exclude } => observed
                            .owner_gid
                            .is_some_and(|actual| (actual == *id) != *exclude),
                        Predicate::Empty => observed.is_empty == Some(true),
                        Predicate::TypesAny(types) => {
                            observed.matches_types(entry, types) == Some(true)
                        }
                        Predicate::SymlinksOnly => observed.is_symlink == Some(true),
                        Predicate::BrokenSymlinks => observed.is_broken_symlink == Some(true),
                        Predicate::ExecutableFiles => observed.is_executable == Some(true),
                        Predicate::RegularFiles => observed.is_regular == Some(true),
                        Predicate::SpecialFileType(kind) => {
                            observed.file_type_bits == Some(kind.bits())
                        }
                        Predicate::Extension(value) if self.case_sensitive => {
                            !entry.is_dir && crate::query::extension_matches(&entry.name, value)
                        }
                        Predicate::ExtensionsAny(values) if self.case_sensitive => {
                            !entry.is_dir
                                && values.iter().any(|value| {
                                    crate::query::extension_matches(&entry.name, value)
                                })
                        }
                        Predicate::MinDepth(min) => {
                            search_depth(&entry.path, root).is_some_and(|depth| depth >= *min)
                        }
                        Predicate::MaxDepth(max) => {
                            search_depth(&entry.path, root).is_some_and(|depth| depth <= *max)
                        }
                        Predicate::MinLinks(_) | Predicate::MaxLinks(_) => {
                            observed.is_regular == Some(true)
                                && observed.is_symlink == Some(false)
                                && !entry.is_dir
                                && predicate.matches_metadata(entry, now)
                        }
                        _ => predicate.matches_metadata(entry, now),
                    };
                    if !matches {
                        return None;
                    }
                    explanation.components.push(MatchComponent {
                        position: None,
                        line_context: None,
                        field: "filter",
                        detail: match predicate {
                            Predicate::DeviceId { .. } => format!(
                                "{} (observed device {})",
                                predicate.chip(),
                                observed.device_id?
                            ),
                            Predicate::Inode { .. } => {
                                format!("{} (observed inode {})", predicate.chip(), observed.inode?)
                            }
                            Predicate::MinLinks(_) | Predicate::MaxLinks(_) => format!(
                                "{} (observed {} hard links)",
                                predicate.chip(),
                                entry.hard_link_count()?
                            ),
                            Predicate::MinAllocated(_) | Predicate::MaxAllocated(_) => format!(
                                "{} (observed {} allocated bytes)",
                                predicate.chip(),
                                entry.allocated_bytes()?
                            ),
                            _ => predicate.chip(),
                        },
                        score: 0,
                        matched_ranges: Vec::new(),
                    });
                }
            }
        }
        Some(explanation)
    }

    pub(super) fn evaluate_content(
        &self,
        entry: &FileEntry,
        source: &CandidateContent,
        explanation: &mut MatchExplanation,
    ) -> ContentVerdict {
        if !self.requires_content {
            return ContentVerdict::Matched;
        }
        if entry.is_dir {
            return ContentVerdict::NotMatched;
        }
        match source {
            CandidateContent::OnDisk => {
                let Some((mut file, size)) = open_regular_file(&entry.path) else {
                    return ContentVerdict::Skipped;
                };
                let Some(bytes) = read_text_bytes(&mut file, size, self.content_read) else {
                    return ContentVerdict::Skipped;
                };
                let mut boundary_unknown = size > MAX_CONTENT_BYTES;
                if self.requires_complete_content || self.requires_boundary_context {
                    let mut extra = [0u8; 1];
                    let eof = file.read(&mut extra).ok() == Some(0);
                    if self.requires_complete_content && (size > MAX_CONTENT_BYTES || !eof) {
                        return ContentVerdict::Skipped;
                    }
                    boundary_unknown = !eof;
                }
                let content = self.content_read.encoding.decode(&bytes);
                self.evaluate_content_text_with_boundaries(
                    &content,
                    size > MAX_CONTENT_BYTES,
                    boundary_unknown,
                    explanation,
                )
            }
            CandidateContent::Indexed { index, document } => {
                let Some(document) = index.documents.get(*document) else {
                    return ContentVerdict::Skipped;
                };
                let Some(content) = document.content.as_deref() else {
                    return ContentVerdict::Skipped;
                };
                if self.requires_complete_content && !document.content_complete {
                    return ContentVerdict::Skipped;
                }
                self.evaluate_content_text_with_boundaries(
                    content,
                    false,
                    !document.content_complete,
                    explanation,
                )
            }
            CandidateContent::Inline(content) => {
                let Some(content) = content.as_deref() else {
                    return ContentVerdict::Skipped;
                };
                self.evaluate_content_text(content, false, explanation)
            }
        }
    }

    pub(super) fn evaluate_content_text(
        &self,
        content: &str,
        partial: bool,
        explanation: &mut MatchExplanation,
    ) -> ContentVerdict {
        self.evaluate_content_text_with_boundaries(content, partial, partial, explanation)
    }

    fn evaluate_content_text_with_boundaries(
        &self,
        content: &str,
        partial: bool,
        boundary_unknown: bool,
        explanation: &mut MatchExplanation,
    ) -> ContentVerdict {
        if (partial || boundary_unknown) && self.requires_complete_content {
            return ContentVerdict::Skipped;
        }
        for predicate in &self.predicates {
            if let CompiledPredicate::NotContent { matcher, detail } = predicate {
                if matcher.evaluate(content).is_some() {
                    return ContentVerdict::NotMatched;
                }
                explanation.components.push(MatchComponent {
                    position: None,
                    line_context: None,
                    field: "content",
                    detail: detail.clone(),
                    score: 0,
                    matched_ranges: Vec::new(),
                });
            }
            if let CompiledPredicate::AnyContent(matchers) = predicate {
                let Some(matched) = matchers
                    .iter()
                    .find_map(|matcher| matcher.evaluate(content))
                else {
                    return ContentVerdict::NotMatched;
                };
                explanation.total_score += matched.score;
                let (position, line_context) = content_match_location(
                    content,
                    &matched.matched_ranges,
                    explanation,
                    boundary_unknown,
                    partial,
                    self.match_context,
                );
                explanation.components.push(MatchComponent {
                    position,
                    line_context,
                    field: "content",
                    detail: if partial {
                        format!("any content: {}, first 16MB", matched.detail)
                    } else {
                        format!("any content: {}", matched.detail)
                    },
                    score: matched.score,
                    matched_ranges: matched.matched_ranges,
                });
            }
            if let CompiledPredicate::Content(matcher) = predicate {
                let Some(matched) = matcher.evaluate_bounded(content, boundary_unknown) else {
                    return if boundary_unknown
                        && matches!(
                            matcher,
                            TextMatcher::WholeWord { .. }
                                | TextMatcher::WholeWordRegex { .. }
                                | TextMatcher::WholeLine { .. }
                                | TextMatcher::LinePattern { .. }
                        ) {
                        ContentVerdict::Skipped
                    } else {
                        ContentVerdict::NotMatched
                    };
                };
                explanation.total_score += matched.score;
                let (position, line_context) = content_match_location(
                    content,
                    &matched.matched_ranges,
                    explanation,
                    boundary_unknown,
                    partial,
                    self.match_context,
                );
                explanation.components.push(MatchComponent {
                    position,
                    line_context,
                    field: "content",
                    detail: if partial {
                        format!("{}, first 16MB", matched.detail)
                    } else if boundary_unknown
                        && matches!(
                            matcher,
                            TextMatcher::WholeWord { .. }
                                | TextMatcher::WholeWordRegex { .. }
                                | TextMatcher::WholeLine { .. }
                                | TextMatcher::LinePattern { .. }
                        )
                    {
                        format!("{}, bounded cached text", matched.detail)
                    } else {
                        matched.detail
                    },
                    score: matched.score,
                    matched_ranges: matched.matched_ranges,
                });
            }
        }
        if self.list_match_occurrences {
            explanation.occurrences = self.match_occurrences(content, partial || boundary_unknown);
        }
        ContentVerdict::Matched
    }

    fn match_occurrences(&self, content: &str, incomplete: bool) -> Option<Box<MatchOccurrences>> {
        const ROW_LIMIT: usize = 32;
        const EXCERPT_CHARS: usize = 96;
        let mut spans = std::collections::BTreeSet::new();
        let mut capped = false;
        let mut supported = false;
        for predicate in &self.predicates {
            let matchers = match predicate {
                CompiledPredicate::Content(matcher) => std::slice::from_ref(matcher),
                CompiledPredicate::AnyContent(matchers) => matchers.as_slice(),
                _ => continue,
            };
            for matcher in matchers {
                let regex = match matcher {
                    TextMatcher::Exact { regex, .. }
                    | TextMatcher::Regex { regex, .. }
                    | TextMatcher::WholeLine { regex, .. }
                    | TextMatcher::WholeWord { regex, .. }
                    | TextMatcher::WholeWordRegex { regex, .. } => regex,
                    _ => continue,
                };
                supported = true;
                let visible_content = if incomplete
                    && matches!(
                        matcher,
                        TextMatcher::WholeWord { .. }
                            | TextMatcher::WholeWordRegex { .. }
                            | TextMatcher::WholeLine { .. }
                    ) {
                    content.trim_end_matches('\u{fffd}')
                } else {
                    content
                };
                for found in regex
                    .find_iter(visible_content)
                    .filter(|found| {
                        !found.is_empty() && (!incomplete || found.end() < visible_content.len())
                    })
                    .take(ROW_LIMIT + 1)
                {
                    spans.insert((found.start(), found.end()));
                    if spans.len() > ROW_LIMIT {
                        spans.pop_last();
                        capped = true;
                    }
                }
            }
        }
        if !supported {
            return None;
        }
        let mut cursor = 0;
        let mut line = 1;
        let mut column = 1;
        let mut byte_column = 1;
        let rows = spans
            .into_iter()
            .map(|(start, end)| {
                for (offset, character) in content[cursor..start].char_indices() {
                    if character == '\n'
                        || (character == '\r'
                            && content.as_bytes().get(cursor + offset + 1) != Some(&b'\n'))
                    {
                        line += 1;
                        column = 1;
                        byte_column = 1;
                    } else if character != '\r' {
                        column += 1;
                        byte_column += character.len_utf8();
                    }
                }
                cursor = start;
                let matched = &content[start..end];
                let clip_at = matched
                    .char_indices()
                    .nth(EXCERPT_CHARS)
                    .map(|(offset, _)| offset);
                let mut end_line = line;
                let mut end_byte_column = byte_column;
                let mut characters = matched.char_indices().peekable();
                while let Some((offset, character)) = characters.next() {
                    if character == '\n'
                        || (character == '\r'
                            && content.as_bytes().get(start + offset + 1) != Some(&b'\n'))
                    {
                        if characters.peek().is_some() {
                            end_line += 1;
                            end_byte_column = 1;
                        }
                    } else if character != '\r' {
                        end_byte_column += character.len_utf8();
                    }
                }
                MatchOccurrence {
                    start_byte_offset: start,
                    end_byte_offset: end,
                    line,
                    column,
                    byte_column,
                    end_line,
                    end_byte_column,
                    text: matched[..clip_at.unwrap_or(matched.len())].to_owned(),
                    text_clipped: clip_at.is_some(),
                }
            })
            .collect();
        Some(Box::new(MatchOccurrences {
            rows,
            incomplete: incomplete || capped,
        }))
    }
}

/// Leading bytes checked for NULs to tell binary files from text.
pub(super) const BINARY_SNIFF_BYTES: u64 = 8_192;

/// Up to `MAX_CONTENT_BYTES` of a text file, or `None` for a binary file or
/// a read error. The head is sniffed before the rest is read, so a binary
/// file costs one small read instead of up to 16 MB.
pub(super) fn read_text_bytes(
    reader: impl Read,
    size: u64,
    options: crate::search_text::ReadOptions,
) -> Option<Vec<u8>> {
    let mut reader = reader.take(MAX_CONTENT_BYTES);
    let mut bytes = Vec::with_capacity(usize::try_from(size.min(BINARY_SNIFF_BYTES)).ok()?);
    Read::by_ref(&mut reader)
        .take(BINARY_SNIFF_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    if options.rejects(&bytes) {
        return None;
    }
    bytes.reserve(
        usize::try_from(size.min(MAX_CONTENT_BYTES))
            .unwrap_or(0)
            .saturating_sub(bytes.len()),
    );
    reader.read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// Open `path` for a content read only if it is a regular file, returning the
/// handle and its size. FIFOs, sockets and devices are refused: opening a
/// FIFO for reading blocks until a writer appears, which would hang the
/// search worker. The path is stat-ed first so devices are never opened;
/// unix then opens non-blocking (and without acquiring a controlling tty) and
/// re-checks the type on the handle itself.
pub(super) fn open_regular_file(path: &Path) -> Option<(std::fs::File, u64)> {
    // Refuse devices, FIFOs and sockets before opening: opening a tty, serial
    // or tape device can have side effects. The fstat below covers the race
    // where the path is swapped after this check.
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY);
    }
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    metadata.is_file().then_some((file, metadata.len()))
}

/// Locate the first displayed range and keep one context excerpt per result.
fn content_match_location(
    content: &str,
    ranges: &[(usize, usize)],
    explanation: &mut MatchExplanation,
    boundary_unknown: bool,
    partial: bool,
    context: MatchContext,
) -> (Option<MatchPosition>, Option<String>) {
    let Some(&(start, end)) = ranges.iter().min_by_key(|range| range.0) else {
        return (None, None);
    };
    let Some(start_byte) = char_offset(content, start) else {
        return (None, None);
    };
    let prefix = &content[..start_byte];
    let mut line = 1;
    let mut line_start = 0;
    for (offset, _) in prefix.match_indices('\n') {
        line += 1;
        line_start = offset + 1;
    }
    for (offset, _) in prefix.match_indices('\r') {
        if content.as_bytes().get(offset + 1) != Some(&b'\n') {
            line += 1;
            line_start = line_start.max(offset + 1);
        }
    }
    // A CR immediately before the starting LF is part of the terminator,
    // so it does not add to the previous line's column.
    let line_prefix = prefix[line_start..]
        .strip_suffix('\r')
        .unwrap_or(&prefix[line_start..]);
    let column = line_prefix.chars().count() + 1;
    let byte_column = line_prefix.len() + 1;
    let mut chars = content[start_byte..]
        .char_indices()
        .map(|(offset, character)| (start_byte + offset, character))
        .peekable();
    let mut end_line = line;
    let mut end_line_start = line_start;
    let mut end_column = column;
    let mut end_byte_column = byte_column;
    // A line terminator belongs to its own line. Advance only when
    // another character of the match follows it.
    for _ in start..end.saturating_sub(1) {
        let Some((offset, character)) = chars.next() else {
            break;
        };
        if character == '\n'
            || (character == '\r' && !chars.peek().is_some_and(|(_, next)| *next == '\n'))
        {
            end_line += 1;
            end_line_start = offset + 1;
            end_column = 1;
            end_byte_column = 1;
        } else if character != '\r' {
            end_column += 1;
            end_byte_column += character.len_utf8();
        }
    }
    if end > start
        && let Some((_, character)) = chars.peek()
        && !matches!(character, '\r' | '\n')
    {
        end_byte_column += character.len_utf8();
    }
    let position = MatchPosition {
        line,
        column,
        byte_column,
        end_line,
        end_byte_column,
    };
    if explanation
        .components
        .iter()
        .any(|component| component.line_context.is_some())
    {
        return (Some(position), None);
    }

    const MAX_MATCH_TEXT_BYTES: usize = 4096;
    if !partial
        && !boundary_unknown
        && ranges.len() == 1
        && end > start
        && let Some((offset, character)) = chars.peek()
    {
        let end_byte = offset + character.len_utf8();
        if end_byte - start_byte <= MAX_MATCH_TEXT_BYTES {
            explanation.first_match_text = Some(content[start_byte..end_byte].to_owned());
        }
    }

    let mut preceding = Vec::with_capacity(context.before);
    let mut prefix = &content[..line_start];
    for _ in 0..context.before {
        let Some(body) = prefix
            .strip_suffix("\r\n")
            .or_else(|| prefix.strip_suffix(['\r', '\n']))
        else {
            break;
        };
        let start = body.rfind(['\r', '\n']).map_or(0, |offset| offset + 1);
        preceding.push(&body[start..]);
        prefix = &body[..start];
    }
    let mut excerpt = String::new();
    for (index, previous) in preceding.iter().rev().enumerate() {
        excerpt.push_str(&format!(
            "{}  {}\n",
            line - preceding.len() + index,
            clip_context_line(previous, 0, false)
        ));
    }
    let mut tail = &content[line_start..];
    let mut offset = 0;
    let last_match_offset = end_line - line;
    while offset <= last_match_offset + context.after {
        if offset == 3 && last_match_offset > 3 {
            excerpt.push_str("\n…");
            tail = &content[end_line_start..];
            offset = last_match_offset;
        }
        let end = tail.find(['\r', '\n']).unwrap_or(tail.len());
        if offset > 0 {
            excerpt.push('\n');
        }
        let skip = if offset == 0 {
            column.saturating_sub(49)
        } else if offset == last_match_offset {
            end_column.saturating_sub(100)
        } else {
            0
        };
        excerpt.push_str(&format!(
            "{}  {}",
            line + offset,
            clip_context_line(&tail[..end], skip, boundary_unknown && end == tail.len(),)
        ));
        let Some(next) = tail[end..]
            .strip_prefix("\r\n")
            .or_else(|| tail[end..].strip_prefix(['\r', '\n']))
            .filter(|rest| !rest.is_empty())
        else {
            break;
        };
        tail = next;
        offset += 1;
    }
    (Some(position), Some(excerpt))
}

fn char_offset(text: &str, index: usize) -> Option<usize> {
    if text.as_bytes().get(..index).is_some_and(<[u8]>::is_ascii) {
        return Some(index);
    }
    let mut chars = text.char_indices();
    if index == 0 {
        return Some(0);
    }
    chars
        .nth(index - 1)
        .map(|(offset, character)| offset + character.len_utf8())
}

fn clip_context_line(line: &str, skip: usize, partial: bool) -> String {
    let start = char_offset(line, skip).unwrap_or(line.len());
    let mut chars = line[start..].chars();
    let mut excerpt = String::new();
    if skip > 0 {
        excerpt.push('…');
    }
    excerpt.extend(
        chars
            .by_ref()
            .take(120)
            .map(crate::display_name::visible_char),
    );
    if partial || chars.next().is_some() {
        excerpt.push('…');
    }
    excerpt
}
