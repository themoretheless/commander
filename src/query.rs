//! Canonical search query model and grammar.
//!
//! Parsing, validation and metadata matching are UI-independent. Recursive I/O
//! and content inspection live in `crate::search`, while panel filters and saved
//! searches share this representation.

use crate::panel::FileEntry;
use crate::selection_summary::{Kind, kind_of};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;
use std::time::SystemTime;

mod patterns;
pub use patterns::*;
mod literals;
pub use literals::parse_age_seconds;
#[cfg(any(unix, test))]
pub use literals::parse_owner;
use literals::*;
pub use literals::{format_bytes, parse_allocated, parse_bytes, parse_depth, parse_size};

const SECONDS_PER_DAY: u64 = 86_400;
pub const MAX_MATCH_CONTEXT_LINES: usize = 5;
pub const MAX_ALTERNATIVE_TERMS: usize = 64;
pub const MAX_ALTERNATIVE_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum MatchMode {
    #[default]
    Exact,
    Fuzzy,
    Regex,
}

impl MatchMode {
    pub const ALL: [Self; 3] = [Self::Exact, Self::Fuzzy, Self::Regex];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Exact => "Exact",
            Self::Fuzzy => "Fuzzy",
            Self::Regex => "Regex",
        }
    }
}

/// Exact elapsed-time comparison for the `age:` field.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum AgeComparison {
    Less,
    AtMost,
    Equal,
    AtLeast,
    Greater,
}

impl AgeComparison {
    fn operator(self) -> &'static str {
        match self {
            Self::Less => "<",
            Self::AtMost => "<=",
            Self::Equal => "=",
            Self::AtLeast => ">=",
            Self::Greater => ">",
        }
    }
    fn matches(self, age: std::time::Duration, bound: std::time::Duration) -> bool {
        match self {
            Self::Less => age < bound,
            Self::AtMost => age <= bound,
            Self::Equal => age == bound,
            Self::AtLeast => age >= bound,
            Self::Greater => age > bound,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum HiddenMode {
    #[default]
    Include,
    Exclude,
    Only,
}
impl HiddenMode {
    fn label(self) -> &'static str {
        match self {
            Self::Include => "include",
            Self::Exclude => "exclude",
            Self::Only => "only",
        }
    }
}

/// Lexical Unix kinds, independent of target-following or content reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpecialFileType {
    Fifo,
    Socket,
    BlockDevice,
    CharDevice,
}

impl SpecialFileType {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Fifo => "fifo",
            Self::Socket => "socket",
            Self::BlockDevice => "block-device",
            Self::CharDevice => "char-device",
        }
    }
    pub const fn bits(self) -> u32 {
        match self {
            Self::Fifo => 0o010000,
            Self::Socket => 0o140000,
            Self::BlockDevice => 0o060000,
            Self::CharDevice => 0o020000,
        }
    }
}

/// Native lexical ownership, without a user/group database lookup or further I/O.
pub fn native_uid(metadata: &std::fs::Metadata) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(u64::from(metadata.uid()))
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}
pub fn native_gid(metadata: &std::fs::Metadata) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(u64::from(metadata.gid()))
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

pub fn parse_numeric_id(value: &str, field: &str) -> Result<(u64, bool), QueryError> {
    let (exclude, digits) = value
        .strip_prefix('!')
        .map_or((false, value), |digits| (true, digits));
    if digits.is_empty() || digits.len() > 20 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(QueryError::new(
            value,
            format!("{field} expects a decimal numeric ID, optionally prefixed by !"),
        ));
    }
    let id = digits.parse::<u64>().map_err(|_| {
        QueryError::new(
            value,
            format!("{field} ID exceeds the unsigned 64-bit range"),
        )
    })?;
    Ok((id, exclude))
}

pub fn native_file_type_bits(metadata: &std::fs::Metadata) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(metadata.mode() & 0o170000)
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

/// A non-recursive type condition for an explicit OR list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TypeCondition {
    File,
    Empty,
    Regular,
    Symlink,
    BrokenSymlink,
    Executable,
    Special(SpecialFileType),
    Kind(Kind),
}

impl TypeCondition {
    fn parse(value: &str) -> Option<Self> {
        Some(match value.to_ascii_lowercase().as_str() {
            "file" | "files" => Self::File,
            "empty" => Self::Empty,
            "regular" | "regular-file" => Self::Regular,
            "symlink" | "link" => Self::Symlink,
            "broken-link" | "broken-symlink" => Self::BrokenSymlink,
            "executable" | "exec" => Self::Executable,
            "fifo" | "pipe" => Self::Special(SpecialFileType::Fifo),
            "socket" => Self::Special(SpecialFileType::Socket),
            "block" | "block-device" => Self::Special(SpecialFileType::BlockDevice),
            "char" | "char-device" => Self::Special(SpecialFileType::CharDevice),
            _ => Self::Kind(parse_kind(value)?),
        })
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Empty => "empty",
            Self::Regular => "regular",
            Self::Symlink => "symlink",
            Self::BrokenSymlink => "broken-link",
            Self::Executable => "executable",
            Self::Special(kind) => kind.label(),
            Self::Kind(kind) => kind.label(),
        }
    }
    pub fn predicate(self) -> Predicate {
        match self {
            Self::File => Predicate::FilesOnly,
            Self::Empty => Predicate::Empty,
            Self::Regular => Predicate::RegularFiles,
            Self::Symlink => Predicate::SymlinksOnly,
            Self::BrokenSymlink => Predicate::BrokenSymlinks,
            Self::Executable => Predicate::ExecutableFiles,
            Self::Special(kind) => Predicate::SpecialFileType(kind),
            Self::Kind(kind) => Predicate::Kind(kind),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LocalIgnoreSource {
    #[serde(rename = "DotIgnore")]
    Dot,
    #[serde(rename = "FdIgnore")]
    Fd,
    #[serde(rename = "RgIgnore")]
    Rg,
}

impl LocalIgnoreSource {
    fn query_field(self) -> &'static str {
        match self {
            Self::Dot => "dotignore",
            Self::Fd => "fdignore",
            Self::Rg => "rgignore",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum IgnoreFileScope {
    Automatic,
    Custom,
}

impl IgnoreFileScope {
    fn query_field(self) -> &'static str {
        match self {
            Self::Automatic => "ignore-auto",
            Self::Custom => "ignore-custom",
        }
    }
}

/// One condition a found entry must satisfy. Ordinary text predicates use the
/// query's [`MatchMode`]; `NameFilter` retains file-pane matching semantics.
/// Content is deliberately deferred to the search provider.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum Predicate {
    NameContains(String),
    NameExact(String),
    NameNotExact(String),
    NameAny(Vec<String>),
    NameExactAny(Vec<String>),
    NameExcludes(String),
    NameGlob(String),
    PathGlob {
        pattern: String,
        exclude: bool,
        #[serde(default)]
        ignore_case: bool,
        #[serde(default)]
        full: bool,
    },
    PathExact {
        path: String,
        exclude: bool,
    },
    PathExactAny(Vec<String>),
    ExcludeGlob(String),
    ExcludeFileGlob(String),
    ExcludeDirGlob(String),
    ExcludeMarkedDir(String),
    /// Preserve file-pane fuzzy/literal/anchor semantics independently of `MatchMode`.
    NameFilter(String),
    Extension(String),
    ExtensionsAny(Vec<String>),
    ExcludeNoExtension,
    ExcludeExtension(String),
    OnlyExtension(String),
    ExcludeExtensionSuffix(String),
    PathContains(String),
    FullPath {
        pattern: String,
        exclude: bool,
    },
    PathExcludes(String),
    /// Exact lexical immediate parent; independent of text matching mode.
    Parent(String),
    ContentContains(String),
    ContentAny(Vec<String>),
    ContentExcludes(String),
    ContentRegex(String),
    ContentRegexExcludes(String),
    ContentWord(String),
    ContentWordExcludes(String),
    ContentWordRegex(String),
    ContentWordRegexExcludes(String),
    ContentLine(String),
    ContentLineExcludes(String),
    ContentLineRegex(String),
    ContentLineRegexExcludes(String),
    ContentLineMismatch {
        value: String,
        regex: bool,
    },
    MinMatchingLines {
        minimum: usize,
        pattern: String,
    },
    MaxMatchingLines {
        maximum: usize,
        pattern: String,
    },
    MatchingLineRange {
        minimum: usize,
        maximum: usize,
        pattern: String,
    },
    SearchArchives(bool),
    GitIgnore(bool),
    IgnoreFiles(bool),
    BypassIgnoreFiles(bool),
    IgnoreFileScope(IgnoreFileScope, bool),
    LocalIgnore(LocalIgnoreSource, bool),
    IgnoreParents(bool),
    GitGlobalIgnore(bool),
    GitRepositoryExclude(bool),
    GitRequiredForIgnore(bool),
    IgnoreRulesCaseInsensitive(bool),
    IgnoreFile(String),
    OneFileSystem,
    FollowSymlinks,
    PruneMatchingFolders,
    Hidden(HiddenMode),
    CaseSensitive(bool),
    SmartCase,
    TypesAny(Vec<TypeCondition>),
    Empty,
    FilesOnly,
    RegularFiles,
    SpecialFileType(SpecialFileType),
    SymlinksOnly,
    BrokenSymlinks,
    ExecutableFiles,
    UnixPermissions(String),
    OwnerId {
        id: u64,
        exclude: bool,
    },
    GroupId {
        id: u64,
        exclude: bool,
    },
    DeviceId {
        id: u64,
        exclude: bool,
    },
    Inode {
        id: u64,
        exclude: bool,
    },
    Kind(Kind),
    MinDepth(usize),
    MaxDepth(usize),
    StopAfter(usize),
    SearchBinaryAsText,
    SearchEncoding(crate::search_text::SearchEncoding),
    MatchContext(usize),
    MatchContextBefore(usize),
    MatchContextAfter(usize),
    ListMatchOccurrences,
    MinSize(u64),
    MinAllocated(u64),
    MinLinks(u64),
    MaxLinks(u64),
    MaxAllocated(u64),
    MaxSize(u64),
    ModifiedAfter(String),
    ModifiedBefore(String),
    AccessedAfter(String),
    AccessedBefore(String),
    CreatedAfter(String),
    CreatedBefore(String),
    ChangedAfter(String),
    ChangedBefore(String),
    AgeSeconds {
        comparison: AgeComparison,
        seconds: u64,
    },
    MaxAgeDays(u64),
    MinAgeDays(u64),
}

pub fn path_glob_field(exclude: bool, ignore_case: bool, full: bool) -> &'static str {
    match (exclude, ignore_case, full) {
        (false, false, false) => "pathglob",
        (true, false, false) => "notpathglob",
        (false, true, false) => "ipathglob",
        (true, true, false) => "notipathglob",
        (false, false, true) => "fullpathglob",
        (true, false, true) => "notfullpathglob",
        (false, true, true) => "ifullpathglob",
        (true, true, true) => "notifullpathglob",
    }
}

impl Predicate {
    /// Whether `e` satisfies this predicate's metadata condition (type, size,
    /// age). Text predicates (name, path, content) are not metadata: they
    /// are evaluated by the search provider's compiled matchers, so they pass here.
    pub(crate) fn matches_metadata(&self, e: &FileEntry, now: SystemTime) -> bool {
        match self {
            Self::NameExact(_)
            | Self::NameNotExact(_)
            | Self::NameAny(_)
            | Self::NameExactAny(_)
            | Self::NameContains(_)
            | Self::NameExcludes(_)
            | Self::PathExcludes(_)
            | Self::NameGlob(_)
            | Self::PathGlob { .. }
            | Self::PathExact { .. }
            | Self::PathExactAny(_)
            | Self::ExcludeGlob(_)
            | Self::ExcludeFileGlob(_)
            | Self::ExcludeDirGlob(_)
            | Self::ExcludeMarkedDir(_)
            | Self::NameFilter(_)
            | Self::PathContains(_)
            | Self::FullPath { .. }
            | Self::ContentContains(_)
            | Self::ContentAny(_)
            | Self::ContentExcludes(_)
            | Self::ContentRegex(_)
            | Self::ContentRegexExcludes(_)
            | Self::ContentWord(_)
            | Self::ContentWordExcludes(_)
            | Self::ContentWordRegex(_)
            | Self::ContentWordRegexExcludes(_)
            | Self::ContentLine(_)
            | Self::ContentLineExcludes(_)
            | Self::ContentLineRegex(_)
            | Self::ContentLineRegexExcludes(_)
            | Self::ContentLineMismatch { .. }
            | Self::MinMatchingLines { .. }
            | Self::MaxMatchingLines { .. }
            | Self::MatchingLineRange { .. }
            | Self::SearchArchives(_)
            | Self::GitIgnore(_)
            | Self::IgnoreFiles(_)
            | Self::BypassIgnoreFiles(_)
            | Self::IgnoreFileScope(_, _)
            | Self::LocalIgnore(_, _)
            | Self::IgnoreParents(_)
            | Self::GitGlobalIgnore(_)
            | Self::GitRepositoryExclude(_)
            | Self::GitRequiredForIgnore(_)
            | Self::IgnoreRulesCaseInsensitive(_)
            | Self::IgnoreFile(_)
            | Self::OneFileSystem
            | Self::FollowSymlinks
            | Self::PruneMatchingFolders
            | Self::Hidden(_)
            | Self::CaseSensitive(_)
            | Self::SmartCase
            | Self::UnixPermissions(_)
            | Self::OwnerId { .. }
            | Self::GroupId { .. } => true,
            Self::Extension(value) => !e.is_dir && extension_matches(&e.name_lower, value),
            Self::ExtensionsAny(values) => {
                !e.is_dir
                    && values
                        .iter()
                        .any(|value| extension_matches(&e.name_lower, value))
            }
            Self::OnlyExtension(value) => !e.is_dir && e.extension == *value,
            Self::ExcludeExtension(value) => e.is_dir || e.extension != *value,
            Self::ExcludeExtensionSuffix(value) => {
                e.is_dir || !extension_matches(&e.name_lower, value)
            }
            Self::ExcludeNoExtension => e.is_dir || !extension_matches(&e.name_lower, NO_EXTENSION),
            Self::Parent(value) => e.path.parent() == Some(Path::new(value)),
            Self::DeviceId { id, exclude } => e
                .filesystem_id()
                .is_some_and(|(device, _)| (device == *id) != *exclude),
            Self::Inode { id, exclude } => e
                .filesystem_id()
                .is_some_and(|(_, inode)| (inode == *id) != *exclude),
            Self::MinDepth(_) | Self::MaxDepth(_) => true, // Requires the provider root.
            Self::StopAfter(_)
            | Self::SearchBinaryAsText
            | Self::SearchEncoding(_)
            | Self::MatchContext(_)
            | Self::MatchContextBefore(_)
            | Self::MatchContextAfter(_)
            | Self::ListMatchOccurrences => true, // Applied by the search worker.
            Self::TypesAny(_) => true, // Requires provider observations for each alternative.
            Self::Empty => true, // Requires a provider observation, including directory entries.
            Self::FilesOnly => !e.is_dir,
            Self::SpecialFileType(_) => true, // Requires provider lexical file-type metadata.
            Self::RegularFiles => true,       // Requires provider lexical file-type metadata.
            Self::SymlinksOnly => e.is_symlink(),
            Self::BrokenSymlinks => true, // Requires an observed target state.
            Self::ExecutableFiles => true, // Requires provider lexical mode/type metadata.
            Self::Kind(kind) => kind_of(e) == *kind,
            Self::MinSize(min) => e.size >= *min,
            Self::MinLinks(min) => e.hard_link_count().is_some_and(|n| n >= *min),
            Self::MaxLinks(max) => e.hard_link_count().is_some_and(|n| n <= *max),
            Self::MinAllocated(min) => e.allocated_bytes().is_some_and(|bytes| bytes >= *min),
            Self::MaxAllocated(max) => e.allocated_bytes().is_some_and(|bytes| bytes <= *max),
            Self::MaxSize(max) => e.size <= *max,
            Self::AccessedAfter(value) => e
                .accessed
                .zip(parse_search_time(value).ok())
                .is_some_and(|(time, boundary)| time > boundary),
            Self::AccessedBefore(value) => e
                .accessed
                .zip(parse_search_time(value).ok())
                .is_some_and(|(time, boundary)| time < boundary),
            Self::CreatedAfter(value) => e
                .created
                .zip(parse_search_time(value).ok())
                .is_some_and(|(time, boundary)| time > boundary),
            Self::CreatedBefore(value) => e
                .created
                .zip(parse_search_time(value).ok())
                .is_some_and(|(time, boundary)| time < boundary),
            Self::ChangedAfter(value) => e
                .changed
                .zip(parse_search_time(value).ok())
                .is_some_and(|(time, boundary)| time > boundary),
            Self::ChangedBefore(value) => e
                .changed
                .zip(parse_search_time(value).ok())
                .is_some_and(|(time, boundary)| time < boundary),
            Self::ModifiedAfter(value) => e
                .modified
                .zip(parse_search_time(value).ok())
                .is_some_and(|(modified, boundary)| modified > boundary),
            Self::ModifiedBefore(value) => e
                .modified
                .zip(parse_search_time(value).ok())
                .is_some_and(|(modified, boundary)| modified < boundary),
            Self::AgeSeconds {
                comparison,
                seconds,
            } => e.modified.is_some_and(|modified| {
                comparison.matches(
                    now.duration_since(modified).unwrap_or_default(),
                    std::time::Duration::from_secs(*seconds),
                )
            }),
            Self::MaxAgeDays(days) => age_days(e.modified, now).is_some_and(|d| d <= *days),
            Self::MinAgeDays(days) => age_days(e.modified, now).is_some_and(|d| d >= *days),
        }
    }

    pub fn chip(&self) -> String {
        match self {
            Self::NameExcludes(value) => format!("notname:{value}"),
            Self::PathExcludes(value) => format!("notpath:{value}"),
            Self::PathExact { path, exclude } => {
                let field = if *exclude {
                    "notpathexact"
                } else {
                    "pathexact"
                };
                format!("{field}:{path}")
            }
            Self::NameContains(value) => format!("name:{value}"),
            Self::NameExact(value) => format!("nameexact:{}", quote_if_needed(value)),
            Self::NameNotExact(value) => format!("notnameexact:{}", quote_if_needed(value)),
            Self::ExcludeGlob(value) => format!("exclude:{value}"),
            Self::ExcludeFileGlob(value) => format!("excludefile:{value}"),
            Self::ExcludeDirGlob(value) => format!("excludedir:{value}"),
            Self::ExcludeMarkedDir(value) => format!("ignore-contain:{value}"),
            Self::NameGlob(value) => format!("glob:{value}"),
            Self::PathGlob {
                pattern,
                exclude,
                ignore_case,
                full,
            } => {
                let field = path_glob_field(*exclude, *ignore_case, *full);
                format!("{field}:{pattern}")
            }
            Self::NameFilter(value) => format!("filter:{value}"),
            Self::Extension(value) => format!("ext:{value}"),
            Self::OnlyExtension(value) => format!("onlyext:{value}"),
            Self::ExcludeExtension(value) => format!("excludeext:{value}"),
            Self::ExcludeExtensionSuffix(value) => format!("notext:{value}"),
            Self::ExcludeNoExtension => "notext:\"no extension\"".into(),
            Self::ExtensionsAny(values) => format!("exts:{}", values.join(",")),
            Self::PathContains(value) => format!("path:{value}"),
            Self::FullPath { pattern, exclude } => {
                let field = if *exclude { "notfullpath" } else { "fullpath" };
                format!("{field}:{pattern}")
            }
            Self::Parent(value) => format!("parent:{value}"),
            Self::ContentExcludes(value) => format!("notcontent:{value}"),
            Self::ContentContains(value) => format!("content:{value}"),
            Self::ContentRegex(value) => format!("contentregex:{value}"),
            Self::ContentRegexExcludes(value) => format!("notcontentregex:{value}"),
            Self::NameExactAny(values) => format!("Exact names ({})", values.len()),
            Self::PathExactAny(values) => format!("Exact paths ({})", values.len()),
            Self::NameAny(values) => format!(
                "anyname:({})",
                values
                    .iter()
                    .map(|value| format!("{value:?}"))
                    .collect::<Vec<_>>()
                    .join(" OR ")
            ),
            Self::ContentAny(values) => format!(
                "anycontent:({})",
                values
                    .iter()
                    .map(|value| format!("{value:?}"))
                    .collect::<Vec<_>>()
                    .join(" OR ")
            ),
            Self::ContentLine(value) => format!("contentline:{value}"),
            Self::ContentLineExcludes(value) => format!("notcontentline:{value}"),
            Self::ContentLineRegex(value) => format!("contentlineregex:{value}"),
            Self::ContentLineRegexExcludes(value) => format!("notcontentlineregex:{value}"),
            Self::MinMatchingLines { minimum, pattern } => {
                format!("minlineregex:{minimum} {pattern}")
            }
            Self::MaxMatchingLines { maximum, pattern } => {
                format!("maxlineregex:{maximum} {pattern}")
            }
            Self::MatchingLineRange {
                minimum,
                maximum,
                pattern,
            } => {
                format!("lineregexcount:{minimum}..{maximum} {pattern}")
            }
            Self::ContentLineMismatch { value, regex } => {
                let field = if *regex {
                    "mismatchlineregex"
                } else {
                    "mismatchline"
                };
                format!("{field}:{value}")
            }
            Self::ContentWord(value) => format!("contentword:{value}"),
            Self::ContentWordExcludes(value) => format!("notcontentword:{value}"),
            Self::ContentWordRegex(value) => format!("contentwordregex:{value}"),
            Self::ContentWordRegexExcludes(value) => format!("notcontentwordregex:{value}"),
            Self::OneFileSystem => "filesystem:same".into(),
            Self::FollowSymlinks => "follow:symlinks".into(),
            Self::PruneMatchingFolders => "prune:matches".into(),
            Self::SearchArchives(enabled) => {
                format!("archives:{}", if *enabled { "on" } else { "off" })
            }
            Self::GitIgnore(enabled) => {
                format!("gitignore:{}", if *enabled { "on" } else { "off" })
            }
            Self::IgnoreFiles(enabled) => format!("ignore:{}", if *enabled { "on" } else { "off" }),
            Self::BypassIgnoreFiles(enabled) => {
                format!("ignore-bypass:{}", if *enabled { "on" } else { "off" })
            }
            Self::IgnoreFileScope(scope, enabled) => format!(
                "{}:{}",
                scope.query_field(),
                if *enabled { "on" } else { "off" }
            ),
            Self::LocalIgnore(source, enabled) => format!(
                "{}:{}",
                source.query_field(),
                if *enabled { "on" } else { "off" }
            ),
            Self::IgnoreParents(enabled) => {
                format!("ignore-parents:{}", if *enabled { "on" } else { "off" })
            }
            Self::GitGlobalIgnore(enabled) => {
                format!("git-global:{}", if *enabled { "on" } else { "off" })
            }
            Self::GitRepositoryExclude(enabled) => {
                format!("git-exclude:{}", if *enabled { "on" } else { "off" })
            }
            Self::GitRequiredForIgnore(enabled) => {
                format!("git-required:{}", if *enabled { "on" } else { "off" })
            }
            Self::IgnoreRulesCaseInsensitive(enabled) => {
                format!("ignore-case:{}", if *enabled { "on" } else { "off" })
            }
            Self::IgnoreFile(path) => format!("ignore-file:{path}"),
            Self::Hidden(mode) => format!("hidden:{}", mode.label()),
            Self::SmartCase => "case:smart".to_string(),
            Self::CaseSensitive(enabled) => format!(
                "case:{}",
                if *enabled { "sensitive" } else { "insensitive" }
            ),
            Self::TypesAny(types) => format!(
                "types:{}",
                types
                    .iter()
                    .map(|kind| kind.label())
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            Self::Empty => "type:empty".to_string(),
            Self::FilesOnly => "type:file".to_string(),
            Self::UnixPermissions(value) => format!("perm:{value}"),
            Self::DeviceId { id, exclude } => {
                format!("device:{}{id}", if *exclude { "!" } else { "" })
            }
            Self::Inode { id, exclude } => format!("inode:{}{id}", if *exclude { "!" } else { "" }),
            Self::OwnerId { id, exclude } => format!("uid:{}{id}", if *exclude { "!" } else { "" }),
            Self::GroupId { id, exclude } => format!("gid:{}{id}", if *exclude { "!" } else { "" }),
            Self::RegularFiles => "type:regular".to_string(),
            Self::SpecialFileType(kind) => format!("type:{}", kind.label()),
            Self::SymlinksOnly => "type:symlink".to_string(),
            Self::BrokenSymlinks => "type:broken-link".to_string(),
            Self::ExecutableFiles => "type:executable".to_string(),
            Self::Kind(kind) => format!("type:{}", kind.label()),
            Self::MinDepth(depth) => format!("depth:>={depth}"),
            Self::MaxDepth(depth) => format!("depth:<={depth}"),
            Self::StopAfter(count) => format!("stop-after:{count}"),
            Self::SearchBinaryAsText => "binary:text".into(),
            Self::SearchEncoding(encoding) => format!("encoding:{}", encoding.label()),
            Self::MatchContext(count) => format!("context:{count}"),
            Self::MatchContextBefore(count) => format!("context-before:{count}"),
            Self::MatchContextAfter(count) => format!("context-after:{count}"),
            Self::ListMatchOccurrences => "occurrences:list".into(),
            Self::MinSize(bytes) => format!("size:>={}", format_bytes(*bytes)),
            Self::MinLinks(n) => format!("links:>={n}"),
            Self::MaxLinks(n) => format!("links:<={n}"),
            Self::MinAllocated(bytes) => format!("allocated:>={}", format_bytes(*bytes)),
            Self::MaxAllocated(bytes) => format!("allocated:<={}", format_bytes(*bytes)),
            Self::MaxSize(bytes) => format!("size:<={}", format_bytes(*bytes)),
            Self::ModifiedAfter(value) => format!("after:{}", quote_if_needed(value)),
            Self::ModifiedBefore(value) => format!("before:{}", quote_if_needed(value)),
            Self::AccessedAfter(value) => format!("accessed-after:{}", quote_if_needed(value)),
            Self::AccessedBefore(value) => format!("accessed-before:{}", quote_if_needed(value)),
            Self::CreatedAfter(value) => format!("created-after:{}", quote_if_needed(value)),
            Self::CreatedBefore(value) => format!("created-before:{}", quote_if_needed(value)),
            Self::ChangedAfter(value) => format!("changed-after:{}", quote_if_needed(value)),
            Self::ChangedBefore(value) => format!("changed-before:{}", quote_if_needed(value)),
            Self::AgeSeconds {
                comparison,
                seconds,
            } => format!("age:{}{seconds}s", comparison.operator()),
            Self::MaxAgeDays(days) => format!("date:<={days}d"),
            Self::MinAgeDays(days) => format!("date:>={days}d"),
        }
    }

    fn expression(&self) -> String {
        match self {
            // A bare `a:b` would reparse as field `a`, so spell the field out.
            Self::NameContains(value) if value.contains(':') => {
                format!("name:{}", quote_if_needed(value))
            }
            Self::NameContains(value) => quote_if_needed(value),
            Self::NameExact(value) => format!("nameexact:{}", quote_if_needed(value)),
            Self::NameNotExact(value) => format!("notnameexact:{}", quote_if_needed(value)),
            Self::ExcludeGlob(value) => format!("exclude:{}", quote_if_needed(value)),
            Self::ExcludeFileGlob(value) => format!("excludefile:{}", quote_if_needed(value)),
            Self::ExcludeDirGlob(value) => format!("excludedir:{}", quote_if_needed(value)),
            Self::ExcludeMarkedDir(value) => format!("ignore-contain:{}", quote_if_needed(value)),
            Self::NameGlob(value) => format!("glob:{}", quote_if_needed(value)),
            Self::PathGlob {
                pattern,
                exclude,
                ignore_case,
                full,
            } => {
                let field = path_glob_field(*exclude, *ignore_case, *full);
                format!("{field}:{}", quote_if_needed(pattern))
            }
            Self::NameFilter(value) => format!("filter:{}", quote_if_needed(value)),
            Self::Extension(value) => format!("ext:{}", quote_if_needed(value)),
            Self::OnlyExtension(value) => format!("onlyext:{}", quote_if_needed(value)),
            Self::ExcludeExtension(value) => format!("excludeext:{}", quote_if_needed(value)),
            Self::ExcludeExtensionSuffix(value) => format!("notext:{}", quote_if_needed(value)),
            Self::ExcludeNoExtension => "notext:\"no extension\"".into(),
            Self::ExtensionsAny(values) => format!("exts:{}", quote_if_needed(&values.join(","))),
            Self::NameExcludes(value) => format!("notname:{}", quote_if_needed(value)),
            Self::PathExcludes(value) => format!("notpath:{}", quote_if_needed(value)),
            Self::PathExact { path, exclude } => {
                let field = if *exclude {
                    "notpathexact"
                } else {
                    "pathexact"
                };
                format!("{field}:{}", quote_if_needed(path))
            }
            Self::PathContains(value) => format!("path:{}", quote_if_needed(value)),
            Self::FullPath { pattern, exclude } => {
                let field = if *exclude { "notfullpath" } else { "fullpath" };
                format!("{field}:{}", quote_if_needed(pattern))
            }
            Self::Parent(value) => format!("parent:{}", quote_if_needed(value)),
            Self::ContentExcludes(value) => format!("notcontent:{}", quote_if_needed(value)),
            Self::ContentContains(value) => format!("content:{}", quote_if_needed(value)),
            Self::ContentRegex(value) => format!("contentregex:{}", quote_if_needed(value)),
            Self::ContentRegexExcludes(value) => {
                format!("notcontentregex:{}", quote_if_needed(value))
            }
            Self::PathExactAny(values) => values
                .iter()
                .map(|value| format!("anypathexact:{}", quote_if_needed(value)))
                .collect::<Vec<_>>()
                .join(" "),
            Self::NameExactAny(values) => values
                .iter()
                .map(|value| format!("anynameexact:{}", quote_if_needed(value)))
                .collect::<Vec<_>>()
                .join(" "),
            Self::NameAny(values) => values
                .iter()
                .map(|value| format!("anyname:{}", quote_if_needed(value)))
                .collect::<Vec<_>>()
                .join(" "),
            Self::ContentAny(values) => values
                .iter()
                .map(|value| format!("anycontent:{}", quote_if_needed(value)))
                .collect::<Vec<_>>()
                .join(" "),
            Self::ContentLine(value) => format!("contentline:{}", quote_if_needed(value)),
            Self::ContentLineExcludes(value) => {
                format!("notcontentline:{}", quote_if_needed(value))
            }
            Self::ContentLineRegex(value) => format!("contentlineregex:{}", quote_if_needed(value)),
            Self::ContentLineRegexExcludes(value) => {
                format!("notcontentlineregex:{}", quote_if_needed(value))
            }
            Self::ContentWordRegex(value) => format!("contentwordregex:{}", quote_if_needed(value)),
            Self::ContentWordRegexExcludes(value) => {
                format!("notcontentwordregex:{}", quote_if_needed(value))
            }
            Self::MatchingLineRange {
                minimum,
                maximum,
                pattern,
            } => {
                format!(
                    "lineregexcount:{}",
                    quote_if_needed(&format!("{minimum}..{maximum} {pattern}"))
                )
            }
            Self::MaxMatchingLines { maximum, pattern } => {
                format!(
                    "maxlineregex:{}",
                    quote_if_needed(&format!("{maximum} {pattern}"))
                )
            }
            Self::MinMatchingLines { minimum, pattern } => {
                format!(
                    "minlineregex:{}",
                    quote_if_needed(&format!("{minimum} {pattern}"))
                )
            }
            Self::ContentLineMismatch { value, regex } => {
                let field = if *regex {
                    "mismatchlineregex"
                } else {
                    "mismatchline"
                };
                format!("{field}:{}", quote_if_needed(value))
            }
            Self::ContentWord(value) => format!("contentword:{}", quote_if_needed(value)),
            Self::ContentWordExcludes(value) => {
                format!("notcontentword:{}", quote_if_needed(value))
            }
            Self::OneFileSystem => "filesystem:same".into(),
            Self::FollowSymlinks => "follow:symlinks".into(),
            Self::PruneMatchingFolders => "prune:matches".into(),
            Self::SearchArchives(enabled) => {
                format!("archives:{}", if *enabled { "on" } else { "off" })
            }
            Self::GitIgnore(enabled) => {
                format!("gitignore:{}", if *enabled { "on" } else { "off" })
            }
            Self::IgnoreFiles(enabled) => format!("ignore:{}", if *enabled { "on" } else { "off" }),
            Self::BypassIgnoreFiles(enabled) => {
                format!("ignore-bypass:{}", if *enabled { "on" } else { "off" })
            }
            Self::IgnoreFileScope(scope, enabled) => format!(
                "{}:{}",
                scope.query_field(),
                if *enabled { "on" } else { "off" }
            ),
            Self::LocalIgnore(source, enabled) => format!(
                "{}:{}",
                source.query_field(),
                if *enabled { "on" } else { "off" }
            ),
            Self::IgnoreParents(enabled) => {
                format!("ignore-parents:{}", if *enabled { "on" } else { "off" })
            }
            Self::GitGlobalIgnore(enabled) => {
                format!("git-global:{}", if *enabled { "on" } else { "off" })
            }
            Self::GitRepositoryExclude(enabled) => {
                format!("git-exclude:{}", if *enabled { "on" } else { "off" })
            }
            Self::GitRequiredForIgnore(enabled) => {
                format!("git-required:{}", if *enabled { "on" } else { "off" })
            }
            Self::IgnoreRulesCaseInsensitive(enabled) => {
                format!("ignore-case:{}", if *enabled { "on" } else { "off" })
            }
            Self::IgnoreFile(path) => format!("ignore-file:{}", quote_if_needed(path)),
            Self::Hidden(mode) => format!("hidden:{}", mode.label()),
            Self::SmartCase => "case:smart".to_string(),
            Self::CaseSensitive(enabled) => format!(
                "case:{}",
                if *enabled { "sensitive" } else { "insensitive" }
            ),
            Self::TypesAny(types) => format!(
                "types:{}",
                types
                    .iter()
                    .map(|kind| kind.label())
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            Self::Empty => "type:empty".to_string(),
            Self::FilesOnly => "type:file".to_string(),
            Self::UnixPermissions(value) => format!("perm:{value}"),
            Self::DeviceId { id, exclude } => {
                format!("device:{}{id}", if *exclude { "!" } else { "" })
            }
            Self::Inode { id, exclude } => format!("inode:{}{id}", if *exclude { "!" } else { "" }),
            Self::OwnerId { id, exclude } => format!("uid:{}{id}", if *exclude { "!" } else { "" }),
            Self::GroupId { id, exclude } => format!("gid:{}{id}", if *exclude { "!" } else { "" }),
            Self::RegularFiles => "type:regular".to_string(),
            Self::SpecialFileType(kind) => format!("type:{}", kind.label()),
            Self::SymlinksOnly => "type:symlink".to_string(),
            Self::BrokenSymlinks => "type:broken-link".to_string(),
            Self::ExecutableFiles => "type:executable".to_string(),
            Self::Kind(kind) => format!("type:{}", kind.label()),
            Self::MinDepth(depth) => format!("depth:>={depth}"),
            Self::MaxDepth(depth) => format!("depth:<={depth}"),
            Self::StopAfter(count) => format!("stop-after:{count}"),
            Self::SearchBinaryAsText => "binary:text".into(),
            Self::SearchEncoding(encoding) => format!("encoding:{}", encoding.label()),
            Self::MatchContext(count) => format!("context:{count}"),
            Self::MatchContextBefore(count) => format!("context-before:{count}"),
            Self::MatchContextAfter(count) => format!("context-after:{count}"),
            Self::ListMatchOccurrences => "occurrences:list".into(),
            Self::MinSize(bytes) => format!("size:>={}", format_bytes(*bytes)),
            Self::MinLinks(n) => format!("links:>={n}"),
            Self::MaxLinks(n) => format!("links:<={n}"),
            Self::MinAllocated(bytes) => format!("allocated:>={}", format_bytes(*bytes)),
            Self::MaxAllocated(bytes) => format!("allocated:<={}", format_bytes(*bytes)),
            Self::MaxSize(bytes) => format!("size:<={}", format_bytes(*bytes)),
            Self::ModifiedAfter(value) => format!("after:{}", quote_if_needed(value)),
            Self::ModifiedBefore(value) => format!("before:{}", quote_if_needed(value)),
            Self::AccessedAfter(value) => format!("accessed-after:{}", quote_if_needed(value)),
            Self::AccessedBefore(value) => format!("accessed-before:{}", quote_if_needed(value)),
            Self::CreatedAfter(value) => format!("created-after:{}", quote_if_needed(value)),
            Self::CreatedBefore(value) => format!("created-before:{}", quote_if_needed(value)),
            Self::ChangedAfter(value) => format!("changed-after:{}", quote_if_needed(value)),
            Self::ChangedBefore(value) => format!("changed-before:{}", quote_if_needed(value)),
            Self::AgeSeconds {
                comparison,
                seconds,
            } => format!("age:{}{seconds}s", comparison.operator()),
            Self::MaxAgeDays(days) => format!("date:<={days}d"),
            Self::MinAgeDays(days) => format!("date:>={days}d"),
        }
    }
}

pub fn parse_search_time(value: &str) -> Result<SystemTime, QueryError> {
    let Some(seconds) = value.strip_prefix('@') else {
        return parse_absolute_time(value);
    };
    let invalid = || {
        QueryError::new(
            value.to_string(),
            "expected @ followed by whole Unix seconds",
        )
    };
    let seconds = seconds.parse::<i64>().map_err(|_| invalid())?;
    let duration = std::time::Duration::from_secs(seconds.unsigned_abs());
    let time = if seconds.is_negative() {
        std::time::UNIX_EPOCH.checked_sub(duration)
    } else {
        std::time::UNIX_EPOCH.checked_add(duration)
    };
    time.ok_or_else(invalid)
}

/// Parse a strict calendar date at midnight UTC or an explicit RFC 3339 instant.
/// Leap seconds are rejected because `SystemTime` cannot represent them distinctly.
pub fn parse_absolute_time(value: &str) -> Result<SystemTime, QueryError> {
    let invalid = || {
        QueryError::new(
            value.to_string(),
            "expected YYYY-MM-DD (UTC) or RFC 3339 time with offset",
        )
    };
    if value.len() == 10 {
        jiff::civil::Date::strptime("%Y-%m-%d", value)
            .ok()
            .and_then(crate::clock::utc_midnight)
            .ok_or_else(invalid)
    } else {
        crate::clock::OffsetTimestamp::parse(value)
            .and_then(|t| t.instant.try_into().ok())
            .ok_or_else(invalid)
    }
}

/// Whether lexical metadata describes a regular Unix file with any execute bit.
/// This is a mode filter, not a promise of permission for the current user.
pub fn executable_file(metadata: &std::fs::Metadata) -> Option<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Some(metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

/// Observed Unix permission bits, never access checks or inferred file kinds.
pub fn unix_mode(permissions: &std::fs::Permissions) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Some(permissions.mode() & 0o7777)
    }
    #[cfg(not(unix))]
    {
        let _ = permissions;
        None
    }
}

/// Whole days since `modified`. A future mtime (clock skew, a copy from a
/// machine ahead of us) counts as modified today, as search's time buckets do.
fn age_days(modified: Option<SystemTime>, now: SystemTime) -> Option<u64> {
    Some(
        now.duration_since(modified?)
            .map_or(0, |d| d.as_secs() / SECONDS_PER_DAY),
    )
}

/// A conjunction (AND) of predicates. An empty query matches everything.
#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
pub struct Query {
    pub predicates: Vec<Predicate>,
    #[serde(default)]
    pub mode: MatchMode,
}

impl Query {
    pub fn parse(expression: &str, mode: MatchMode) -> Result<Self, QueryError> {
        let mut predicates = Vec::new();
        for (token, quoted) in tokenize(expression)? {
            // A token that opens with a quote is literal name text, so
            // `"note: draft"` searches for the colon instead of a field.
            let split = if quoted { None } else { token.split_once(':') };
            let Some((field, value)) = split else {
                predicates.push(Predicate::NameContains(token));
                continue;
            };
            if value.is_empty()
                && !field.eq_ignore_ascii_case("mismatchline")
                && !field.eq_ignore_ascii_case("contentline")
                && !field.eq_ignore_ascii_case("notcontentline")
            {
                return Err(QueryError::new(token, "field value is empty"));
            }
            match field.to_ascii_lowercase().as_str() {
                "name" => predicates.push(Predicate::NameContains(value.to_string())),
                "nameexact" => predicates.push(Predicate::NameExact(value.to_string())),
                "notnameexact" => predicates.push(Predicate::NameNotExact(value.to_string())),
                "notname" => predicates.push(Predicate::NameExcludes(value.to_string())),
                "notpath" => predicates.push(Predicate::PathExcludes(value.to_string())),
                "glob" => predicates.push(Predicate::NameGlob(value.to_string())),
                "pathexact" | "notpathexact" => predicates.push(Predicate::PathExact {
                    path: value.to_string(),
                    exclude: field.eq_ignore_ascii_case("notpathexact"),
                }),
                mask @ ("pathglob" | "notpathglob" | "ipathglob" | "notipathglob"
                | "fullpathglob" | "notfullpathglob" | "ifullpathglob"
                | "notifullpathglob") => predicates.push(Predicate::PathGlob {
                    pattern: value.to_string(),
                    exclude: mask.starts_with("not"),
                    ignore_case: mask.trim_start_matches("not").starts_with('i'),
                    full: mask.contains("full"),
                }),
                "exclude" => predicates.push(Predicate::ExcludeGlob(value.to_string())),
                "excludefile" => predicates.push(Predicate::ExcludeFileGlob(value.to_string())),
                "excludedir" => predicates.push(Predicate::ExcludeDirGlob(value.to_string())),
                "ignore-contain" => predicates.push(Predicate::ExcludeMarkedDir(value.to_string())),
                "filter" => predicates.push(Predicate::NameFilter(value.to_string())),
                "ext" => predicates.push(Predicate::Extension(
                    value.strip_prefix('.').unwrap_or(value).to_string(),
                )),
                "onlyext" => predicates.push(Predicate::OnlyExtension(
                    value.strip_prefix('.').unwrap_or(value).to_lowercase(),
                )),
                "excludeext" => predicates.push(Predicate::ExcludeExtension(
                    value.strip_prefix('.').unwrap_or(value).to_lowercase(),
                )),
                "notext" if value == NO_EXTENSION => predicates.push(Predicate::ExcludeNoExtension),
                "notext" => predicates.push(Predicate::ExcludeExtensionSuffix(
                    value.strip_prefix('.').unwrap_or(value).to_lowercase(),
                )),
                "exts" => predicates.push(Predicate::ExtensionsAny(
                    value
                        .split(',')
                        .map(|value| {
                            value
                                .trim()
                                .strip_prefix('.')
                                .unwrap_or(value.trim())
                                .to_string()
                        })
                        .collect(),
                )),
                "perm" => predicates.push(Predicate::UnixPermissions(value.to_string())),
                "device" | "inode" => {
                    let (id, exclude) = parse_numeric_id(value, field)?;
                    predicates.push(if field.eq_ignore_ascii_case("device") {
                        Predicate::DeviceId { id, exclude }
                    } else {
                        Predicate::Inode { id, exclude }
                    });
                }
                "owner" => predicates.extend(parse_owner(value)?),
                "uid" | "gid" => {
                    let (id, exclude) = parse_numeric_id(value, field)?;
                    predicates.push(if field.eq_ignore_ascii_case("uid") {
                        Predicate::OwnerId { id, exclude }
                    } else {
                        Predicate::GroupId { id, exclude }
                    });
                }
                "path" => predicates.push(Predicate::PathContains(value.to_string())),
                "fullpath" | "notfullpath" => predicates.push(Predicate::FullPath {
                    pattern: value.to_string(),
                    exclude: field.eq_ignore_ascii_case("notfullpath"),
                }),
                "parent" => predicates.push(Predicate::Parent(value.to_string())),
                "anyname" | "anynameexact" => {
                    let exact = field.eq_ignore_ascii_case("anynameexact");
                    if value.len() > MAX_ALTERNATIVE_BYTES {
                        return Err(QueryError::new(field, "alternative names exceed 64 KiB"));
                    }
                    let group = predicates.iter_mut().find_map(|predicate| match predicate {
                        Predicate::NameAny(values) if !exact => Some(values),
                        Predicate::NameExactAny(values) if exact => Some(values),
                        _ => None,
                    });
                    if let Some(values) = group {
                        let bytes = values.iter().fold(value.len(), |total, value| {
                            total.saturating_add(value.len())
                        });
                        if values.len() >= MAX_ALTERNATIVE_TERMS || bytes > MAX_ALTERNATIVE_BYTES {
                            return Err(QueryError::new(
                                field,
                                "expected at most 64 alternatives and 64 KiB",
                            ));
                        }
                        values.push(value.to_string());
                    } else if exact {
                        predicates.push(Predicate::NameExactAny(vec![value.to_string()]));
                    } else {
                        predicates.push(Predicate::NameAny(vec![value.to_string()]));
                    }
                }
                "anypathexact" => {
                    let group = predicates.iter_mut().find_map(|predicate| match predicate {
                        Predicate::PathExactAny(paths) => Some(paths),
                        _ => None,
                    });
                    if let Some(paths) = group {
                        if paths.len() >= MAX_ALTERNATIVE_TERMS {
                            return Err(QueryError::new(field, "expected at most 64 exact paths"));
                        }
                        paths.push(value.to_string());
                    } else {
                        predicates.push(Predicate::PathExactAny(vec![value.to_string()]));
                    }
                }
                "anycontent" => {
                    if value.len() > MAX_ALTERNATIVE_BYTES {
                        return Err(QueryError::new(
                            "anycontent",
                            "alternative content patterns exceed 64 KiB",
                        ));
                    }
                    if let Some(Predicate::ContentAny(values)) = predicates
                        .iter_mut()
                        .find(|predicate| matches!(predicate, Predicate::ContentAny(_)))
                    {
                        let bytes = values.iter().fold(value.len(), |total, value| {
                            total.saturating_add(value.len())
                        });
                        if values.len() >= MAX_ALTERNATIVE_TERMS || bytes > MAX_ALTERNATIVE_BYTES {
                            return Err(QueryError::new(
                                "anycontent",
                                "anycontent allows at most 64 patterns and 64 KiB",
                            ));
                        }
                        values.push(value.to_string());
                    } else {
                        predicates.push(Predicate::ContentAny(vec![value.to_string()]));
                    }
                }
                "content" => predicates.push(Predicate::ContentContains(value.to_string())),
                "notcontent" => predicates.push(Predicate::ContentExcludes(value.to_string())),
                "contentregex" => predicates.push(Predicate::ContentRegex(value.to_string())),
                "notcontentregex" => {
                    predicates.push(Predicate::ContentRegexExcludes(value.to_string()))
                }
                "contentline" => predicates.push(Predicate::ContentLine(value.to_string())),
                "notcontentline" => {
                    predicates.push(Predicate::ContentLineExcludes(value.to_string()))
                }
                "lineregexcount" => {
                    let invalid = || {
                        QueryError::new(
                            &token,
                            "expected a count or a count range followed by a regex",
                        )
                    };
                    let (bounds, pattern) =
                        value.split_once(char::is_whitespace).ok_or_else(invalid)?;
                    let (minimum, maximum) = bounds.split_once("..").unwrap_or((bounds, bounds));
                    predicates.push(Predicate::MatchingLineRange {
                        minimum: minimum.parse().map_err(|_| invalid())?,
                        maximum: maximum.parse().map_err(|_| invalid())?,
                        pattern: pattern.to_owned(),
                    });
                }
                "minlineregex" | "maxlineregex" => {
                    let invalid =
                        || QueryError::new(&token, "expected a line count followed by a regex");
                    let (count, pattern) =
                        value.split_once(char::is_whitespace).ok_or_else(invalid)?;
                    let count = count.parse::<usize>().map_err(|_| invalid())?;
                    let pattern = pattern.to_owned();
                    predicates.push(if field.eq_ignore_ascii_case("maxlineregex") {
                        Predicate::MaxMatchingLines {
                            maximum: count,
                            pattern,
                        }
                    } else {
                        Predicate::MinMatchingLines {
                            minimum: count,
                            pattern,
                        }
                    });
                }
                "mismatchline" | "mismatchlineregex" => {
                    predicates.push(Predicate::ContentLineMismatch {
                        value: value.to_string(),
                        regex: field.eq_ignore_ascii_case("mismatchlineregex"),
                    })
                }
                "contentlineregex" => {
                    predicates.push(Predicate::ContentLineRegex(value.to_string()))
                }
                "notcontentlineregex" => {
                    predicates.push(Predicate::ContentLineRegexExcludes(value.to_string()))
                }
                "contentwordregex" => {
                    predicates.push(Predicate::ContentWordRegex(value.to_string()))
                }
                "notcontentwordregex" => {
                    predicates.push(Predicate::ContentWordRegexExcludes(value.to_string()))
                }
                "contentword" => predicates.push(Predicate::ContentWord(value.to_string())),
                "notcontentword" => {
                    predicates.push(Predicate::ContentWordExcludes(value.to_string()))
                }
                "case" if value.eq_ignore_ascii_case("smart") => {
                    predicates.push(Predicate::SmartCase)
                }
                "case" => predicates.push(Predicate::CaseSensitive(
                    match value.to_ascii_lowercase().as_str() {
                        "sensitive" => true,
                        "insensitive" => false,
                        _ => {
                            return Err(QueryError::new(
                                token.clone(),
                                "case expects sensitive, insensitive or smart",
                            ));
                        }
                    },
                )),
                "hidden" => predicates.push(Predicate::Hidden(
                    match value.to_ascii_lowercase().as_str() {
                        "include" | "on" | "true" => HiddenMode::Include,
                        "exclude" | "off" | "false" => HiddenMode::Exclude,
                        "only" => HiddenMode::Only,
                        _ => {
                            return Err(QueryError::new(
                                token.clone(),
                                "hidden expects include, exclude or only",
                            ));
                        }
                    },
                )),
                "filesystem" if value == "same" => predicates.push(Predicate::OneFileSystem),
                "prune" if value == "matches" => predicates.push(Predicate::PruneMatchingFolders),
                "follow" if value == "symlinks" => predicates.push(Predicate::FollowSymlinks),
                "ignore-file" => predicates.push(Predicate::IgnoreFile(value.to_string())),
                "gitignore" | "ignore" | "ignore-parents" | "ignore-case" | "git-global"
                | "git-exclude" | "git-required" | "dotignore" | "fdignore" | "rgignore"
                | "ignore-bypass" | "ignore-auto" | "ignore-custom" => {
                    let enabled = match value.to_ascii_lowercase().as_str() {
                        "on" => true,
                        "off" => false,
                        _ => return Err(QueryError::new(token.clone(), "expected on or off")),
                    };
                    predicates.push(match field.to_ascii_lowercase().as_str() {
                        "gitignore" => Predicate::GitIgnore(enabled),
                        "ignore-parents" => Predicate::IgnoreParents(enabled),
                        "git-global" => Predicate::GitGlobalIgnore(enabled),
                        "git-exclude" => Predicate::GitRepositoryExclude(enabled),
                        "git-required" => Predicate::GitRequiredForIgnore(enabled),
                        "dotignore" => Predicate::LocalIgnore(LocalIgnoreSource::Dot, enabled),
                        "fdignore" => Predicate::LocalIgnore(LocalIgnoreSource::Fd, enabled),
                        "rgignore" => Predicate::LocalIgnore(LocalIgnoreSource::Rg, enabled),
                        "ignore-case" => Predicate::IgnoreRulesCaseInsensitive(enabled),
                        "ignore-bypass" => Predicate::BypassIgnoreFiles(enabled),
                        "ignore-auto" => {
                            Predicate::IgnoreFileScope(IgnoreFileScope::Automatic, enabled)
                        }
                        "ignore-custom" => {
                            Predicate::IgnoreFileScope(IgnoreFileScope::Custom, enabled)
                        }
                        _ => Predicate::IgnoreFiles(enabled),
                    });
                }
                "binary" if value == "text" => predicates.push(Predicate::SearchBinaryAsText),
                "encoding" => {
                    let encoding = crate::search_text::SearchEncoding::parse(value)
                        .ok_or_else(|| QueryError::new(token.clone(), "unknown search encoding"))?;
                    predicates.push(Predicate::SearchEncoding(encoding));
                }
                "archives" => predicates.push(Predicate::SearchArchives(
                    match value.to_ascii_lowercase().as_str() {
                        "on" | "true" => true,
                        "off" | "false" => false,
                        _ => {
                            return Err(QueryError::new(
                                token.clone(),
                                "archives expects on or off",
                            ));
                        }
                    },
                )),
                "type" => predicates.push(
                    TypeCondition::parse(value)
                        .ok_or_else(|| QueryError::new(token.clone(), "unknown type"))?
                        .predicate(),
                ),
                "types" => {
                    let mut types = Vec::new();
                    for value in value.split(',') {
                        if types.len() == MAX_ALTERNATIVE_TERMS {
                            return Err(QueryError::new(
                                token.clone(),
                                "types allows at most 64 alternatives",
                            ));
                        }
                        types.push(TypeCondition::parse(value.trim()).ok_or_else(|| {
                            QueryError::new(
                                token.clone(),
                                "types expects a comma-separated list of known types",
                            )
                        })?);
                    }
                    predicates.push(Predicate::TypesAny(types));
                }
                context @ ("context" | "context-before" | "context-after") => {
                    let count = value.parse().map_err(|_| {
                        QueryError::new(token.clone(), "expected 0–5 context lines")
                    })?;
                    predicates.push(match context {
                        "context-before" => Predicate::MatchContextBefore(count),
                        "context-after" => Predicate::MatchContextAfter(count),
                        _ => Predicate::MatchContext(count),
                    });
                }
                "occurrences" if value == "list" => {
                    predicates.push(Predicate::ListMatchOccurrences)
                }
                "stop-after" => {
                    predicates.push(Predicate::StopAfter(value.parse().map_err(|_| {
                        QueryError::new(token.clone(), "expected a positive match count")
                    })?))
                }
                "depth" => predicates.extend(
                    parse_depth(value)
                        .map_err(|message| QueryError::new(token.clone(), message))?,
                ),
                "links" => predicates.extend(
                    parse_links(value)
                        .map_err(|message| QueryError::new(token.clone(), message))?,
                ),
                "allocated" => predicates.extend(
                    parse_allocated(value)
                        .map_err(|message| QueryError::new(token.clone(), message))?,
                ),
                "size" => predicates.extend(
                    parse_size(value).map_err(|message| QueryError::new(token.clone(), message))?,
                ),
                "accessed-after" | "accessed-before" => {
                    parse_search_time(value)?;
                    predicates.push(if field.eq_ignore_ascii_case("accessed-after") {
                        Predicate::AccessedAfter(value.to_string())
                    } else {
                        Predicate::AccessedBefore(value.to_string())
                    });
                }
                "created-after" | "created-before" => {
                    parse_search_time(value)?;
                    predicates.push(if field.eq_ignore_ascii_case("created-after") {
                        Predicate::CreatedAfter(value.to_string())
                    } else {
                        Predicate::CreatedBefore(value.to_string())
                    });
                }
                "changed-after" | "changed-before" => {
                    parse_search_time(value)?;
                    predicates.push(if field.eq_ignore_ascii_case("changed-after") {
                        Predicate::ChangedAfter(value.to_string())
                    } else {
                        Predicate::ChangedBefore(value.to_string())
                    });
                }
                "after" | "before" => {
                    parse_search_time(value)?;
                    predicates.push(if field.eq_ignore_ascii_case("after") {
                        Predicate::ModifiedAfter(value.to_string())
                    } else {
                        Predicate::ModifiedBefore(value.to_string())
                    });
                }
                "age" => predicates.push(
                    parse_age(value).map_err(|message| QueryError::new(token.clone(), message))?,
                ),
                "date" => predicates.push(
                    parse_date(value).map_err(|message| QueryError::new(token.clone(), message))?,
                ),
                _ => return Err(QueryError::new(token, "unknown query field")),
            }
        }
        let query = Self { predicates, mode };
        query.validate()?;
        Ok(query)
    }

    pub(crate) fn search_encoding(&self) -> crate::search_text::SearchEncoding {
        self.predicates
            .iter()
            .rev()
            .find_map(|predicate| match predicate {
                Predicate::SearchEncoding(encoding) => Some(*encoding),
                _ => None,
            })
            .unwrap_or_default()
    }

    pub(crate) fn content_read_options(&self) -> crate::search_text::ReadOptions {
        crate::search_text::ReadOptions {
            encoding: self.search_encoding(),
            include_binary: self.predicates.contains(&Predicate::SearchBinaryAsText),
        }
    }

    pub(crate) fn requires_live_search(&self) -> bool {
        self.search_encoding() != crate::search_text::SearchEncoding::Auto
            || self.predicates.iter().any(|predicate| {
                matches!(
                    predicate,
                    Predicate::OneFileSystem
                        | Predicate::FollowSymlinks
                        | Predicate::PruneMatchingFolders
                        | Predicate::SearchBinaryAsText
                )
            })
    }

    pub fn case_sensitive(&self) -> bool {
        if self.predicates.contains(&Predicate::CaseSensitive(true)) {
            return true;
        }
        if !self.predicates.contains(&Predicate::SmartCase) {
            return false;
        }
        let mut evidence = CaseEvidence::default();
        for predicate in &self.predicates {
            match predicate {
                Predicate::NameExactAny(values) | Predicate::PathExactAny(values) => {
                    for value in values {
                        evidence.literal(value);
                    }
                }
                Predicate::NameAny(values) | Predicate::ContentAny(values) => {
                    for value in values {
                        if self.mode == MatchMode::Regex {
                            evidence.merge(regex_case_evidence(value));
                        } else {
                            evidence.literal(value);
                        }
                    }
                }
                Predicate::NameContains(value)
                | Predicate::NameExcludes(value)
                | Predicate::PathContains(value)
                | Predicate::FullPath { pattern: value, .. }
                | Predicate::PathExcludes(value)
                | Predicate::ContentContains(value)
                | Predicate::ContentExcludes(value) => {
                    if self.mode == MatchMode::Regex {
                        evidence.merge(regex_case_evidence(value));
                    } else {
                        evidence.literal(value);
                    }
                }
                Predicate::NameGlob(value)
                | Predicate::PathGlob {
                    pattern: value,
                    ignore_case: false,
                    ..
                }
                | Predicate::ExcludeGlob(value)
                | Predicate::ExcludeFileGlob(value)
                | Predicate::ExcludeDirGlob(value) => {
                    for character in value.chars().filter(|ch| !matches!(ch, '*' | '?')) {
                        evidence.character(character);
                    }
                }
                Predicate::MinMatchingLines { pattern, .. }
                | Predicate::MaxMatchingLines { pattern, .. }
                | Predicate::MatchingLineRange { pattern, .. } => {
                    evidence.merge(regex_case_evidence(pattern));
                }
                Predicate::ContentLineMismatch { value, regex } => {
                    if *regex {
                        evidence.merge(regex_case_evidence(value));
                    } else {
                        evidence.literal(value);
                    }
                }
                Predicate::ContentLineRegex(value)
                | Predicate::ContentLineRegexExcludes(value)
                | Predicate::ContentWordRegex(value)
                | Predicate::ContentWordRegexExcludes(value) => {
                    evidence.merge(regex_case_evidence(value));
                }
                Predicate::NameFilter(value) => {
                    // Pane-filter syntax (glob/regex/xglob prefixes) carries
                    // its own case rules; only its literal payload may drive
                    // smart case, never class syntax such as `\D` or `[A-Z]`.
                    let payload = value
                        .strip_prefix(crate::name_filter::CASE_PREFIX)
                        .map_or(value.as_str(), crate::name_filter::normalized_query);
                    if let Some(pattern) = payload.strip_prefix(crate::name_filter::REGEX_PREFIX) {
                        evidence.merge(regex_case_evidence(pattern));
                    } else if let Some(pattern) = payload
                        .strip_prefix(crate::name_filter::EXTENDED_GLOB_PREFIX)
                        .or_else(|| {
                            payload.strip_prefix(crate::name_filter::EXCLUDE_EXTENDED_GLOB_PREFIX)
                        })
                        .or_else(|| payload.strip_prefix(crate::name_filter::EXCLUDE_GLOB_PREFIX))
                        .or_else(|| payload.strip_prefix(crate::name_filter::GLOB_PREFIX))
                    {
                        for character in pattern.chars().filter(|ch| !matches!(ch, '*' | '?')) {
                            evidence.character(character);
                        }
                    } else {
                        evidence.literal(payload);
                    }
                }
                Predicate::NameExact(value)
                | Predicate::NameNotExact(value)
                | Predicate::ContentWord(value)
                | Predicate::ContentWordExcludes(value)
                | Predicate::ContentLine(value)
                | Predicate::ContentLineExcludes(value)
                | Predicate::PathExact { path: value, .. }
                | Predicate::Extension(value) => evidence.literal(value),
                Predicate::ExtensionsAny(values) => {
                    for value in values {
                        evidence.literal(value);
                    }
                }
                _ => {}
            }
            if evidence.uppercase {
                return true;
            }
        }
        // Regex classes without literals must retain their intrinsic case meaning.
        !evidence.literal
    }

    pub fn validate(&self) -> Result<(), QueryError> {
        if !cfg!(unix) && self.predicates.contains(&Predicate::OneFileSystem) {
            return Err(QueryError::new(
                "filesystem:same",
                "same-filesystem search requires Unix",
            ));
        }
        if self.predicates.contains(&Predicate::StopAfter(0)) {
            return Err(QueryError::new(
                "stop-after:0",
                "expected a positive match count",
            ));
        }
        for predicate in &self.predicates {
            if let Predicate::MatchContext(count)
            | Predicate::MatchContextBefore(count)
            | Predicate::MatchContextAfter(count) = predicate
                && *count > MAX_MATCH_CONTEXT_LINES
            {
                return Err(QueryError::new(
                    predicate.expression(),
                    "expected 0–5 context lines",
                ));
            }
            if let Predicate::IgnoreFile(path) = predicate
                && (path.contains(['\0', '\r', '\n']) || Path::new(path).file_name().is_none())
            {
                return Err(QueryError::new(
                    path,
                    "expected a file path for ignore rules",
                ));
            }
            if let Predicate::ModifiedAfter(value)
            | Predicate::ModifiedBefore(value)
            | Predicate::AccessedAfter(value)
            | Predicate::AccessedBefore(value)
            | Predicate::CreatedAfter(value)
            | Predicate::CreatedBefore(value)
            | Predicate::ChangedAfter(value)
            | Predicate::ChangedBefore(value) = predicate
            {
                parse_search_time(value)?;
            }
        }
        let mut case = None;
        for predicate in &self.predicates {
            let current = match predicate {
                Predicate::CaseSensitive(false) => Some(0),
                Predicate::CaseSensitive(true) => Some(1),
                Predicate::SmartCase => Some(2),
                _ => None,
            };
            if let Some(current) = current {
                if case.is_some_and(|previous| previous != current) {
                    return Err(QueryError::new(
                        "case".to_string(),
                        "conflicting case options",
                    ));
                }
                case = Some(current);
            }
        }
        let mut alternative_groups = [false; 4];
        for predicate in &self.predicates {
            let (values, index, field) = match predicate {
                Predicate::NameAny(values) => (values, 0, "anyname"),
                Predicate::ContentAny(values) => (values, 1, "anycontent"),
                Predicate::NameExactAny(values) => (values, 2, "anynameexact"),
                Predicate::PathExactAny(values) => (values, 3, "anypathexact"),
                _ => continue,
            };
            if alternative_groups[index]
                || values.is_empty()
                || values.len() > MAX_ALTERNATIVE_TERMS
                || values.iter().any(String::is_empty)
                || values
                    .iter()
                    .fold(0usize, |total, value| total.saturating_add(value.len()))
                    > MAX_ALTERNATIVE_BYTES
            {
                return Err(QueryError::new(
                    field,
                    "expected one group of 1..64 nonempty patterns, at most 64 KiB",
                ));
            }
            alternative_groups[index] = true;
        }
        for predicate in &self.predicates {
            if let Predicate::Parent(value) = predicate {
                let path = Path::new(value);
                if !path.is_absolute()
                    || value.contains('\0')
                    || path
                        .components()
                        .any(|part| matches!(part, std::path::Component::ParentDir))
                {
                    return Err(QueryError::new(
                        value.clone(),
                        "parent expects an absolute lexical folder path without .. or NUL",
                    ));
                }
            }
        }
        let case_sensitive = self.case_sensitive();
        let mut hidden = None;
        for predicate in &self.predicates {
            if let Predicate::Hidden(mode) = predicate {
                if hidden.is_some_and(|previous| previous != *mode) {
                    return Err(QueryError::new(
                        "hidden".to_string(),
                        "conflicting hidden-file options",
                    ));
                }
                hidden = Some(*mode);
            }
        }
        let mut archives = None;
        for predicate in &self.predicates {
            if let Predicate::SearchArchives(enabled) = predicate {
                if archives.is_some_and(|previous| previous != *enabled) {
                    return Err(QueryError::new(
                        "archives".to_string(),
                        "conflicting archive search options",
                    ));
                }
                archives = Some(*enabled);
            }
        }
        for predicate in &self.predicates {
            if let Predicate::TypesAny(types) = predicate
                && (types.is_empty() || types.len() > MAX_ALTERNATIVE_TERMS)
            {
                return Err(QueryError::new("types", "expected 1..64 type alternatives"));
            }
            if let Predicate::NameExact(value) | Predicate::NameNotExact(value) = predicate {
                compile_exact_name(value, case_sensitive)?;
            }
            if let Predicate::UnixPermissions(value) = predicate {
                parse_permissions(value)?;
            }
            if let Predicate::ExcludeGlob(value) | Predicate::ExcludeFileGlob(value) = predicate
                && (value.is_empty() || value.contains('/'))
            {
                return Err(QueryError::new(
                    value.clone(),
                    "exclusion expects a non-empty name mask, not a path",
                ));
            }
            if let Predicate::NameGlob(value)
            | Predicate::ExcludeGlob(value)
            | Predicate::ExcludeFileGlob(value) = predicate
            {
                compile_name_glob(value, case_sensitive)?;
            }
            if let Predicate::NameFilter(value) = predicate {
                crate::name_filter::validate(value, case_sensitive)
                    .map_err(|message| QueryError::new(value.clone(), message))?;
            }
            if let Predicate::PathExactAny(paths) = predicate {
                for path in paths {
                    compile_search_exact_path(path, case_sensitive)?;
                }
            }
            if let Predicate::PathExact { path, .. } = predicate {
                compile_search_exact_path(path, case_sensitive)?;
            }
            if let Predicate::PathGlob {
                pattern,
                ignore_case,
                full,
                ..
            } = predicate
            {
                compile_query_path_mask(pattern, case_sensitive && !ignore_case, *full)?;
            }
            if let Predicate::ExcludeMarkedDir(value) = predicate
                && (value.contains(['/', '\\', '\0', '\r', '\n'])
                    || Path::new(value).file_name() != Some(std::ffi::OsStr::new(value)))
            {
                return Err(QueryError::new(
                    value.clone(),
                    "expected one literal marker name",
                ));
            }
            if let Predicate::ExcludeDirGlob(value) = predicate {
                compile_directory_mask(value, case_sensitive)?;
            }
            if let Predicate::ContentLine(value) | Predicate::ContentLineExcludes(value) = predicate
            {
                compile_content_line(value, case_sensitive)?;
            }
            if let Predicate::MatchingLineRange {
                minimum,
                maximum,
                pattern,
            } = predicate
            {
                if minimum > maximum || pattern.is_empty() {
                    return Err(QueryError::new(
                        "lineregexcount",
                        "expected an ordered count range followed by a regex",
                    ));
                }
                compile_content_line_regex(pattern, case_sensitive)?;
            }
            if let Predicate::MaxMatchingLines { pattern, .. } = predicate {
                if pattern.is_empty() {
                    return Err(QueryError::new(
                        "maxlineregex",
                        "expected a line count followed by a regex",
                    ));
                }
                compile_content_line_regex(pattern, case_sensitive)?;
            }
            if let Predicate::MinMatchingLines { minimum, pattern } = predicate {
                if *minimum == 0 || pattern.is_empty() {
                    return Err(QueryError::new(
                        "minlineregex",
                        "expected a positive line count followed by a regex",
                    ));
                }
                compile_content_line_regex(pattern, case_sensitive)?;
            }
            if let Predicate::ContentLineMismatch { value, regex } = predicate {
                compile_content_mismatch_line(value, case_sensitive, *regex)?;
            }
            if let Predicate::ContentRegex(value) | Predicate::ContentRegexExcludes(value) =
                predicate
            {
                regex::RegexBuilder::new(value)
                    .case_insensitive(!case_sensitive)
                    .build()
                    .map_err(|error| QueryError::new(value.clone(), error.to_string()))?;
            }
            if let Predicate::ContentLineRegex(value) | Predicate::ContentLineRegexExcludes(value) =
                predicate
            {
                compile_content_line_regex(value, case_sensitive)?;
            }
            if let Predicate::ContentWordRegex(value) | Predicate::ContentWordRegexExcludes(value) =
                predicate
            {
                compile_content_word_regex(value, case_sensitive)?;
            }
            if let Predicate::ContentWord(value) | Predicate::ContentWordExcludes(value) = predicate
            {
                compile_content_word(value, case_sensitive)?;
            }
            if let Predicate::Extension(value) = predicate
                && !valid_extension(value)
            {
                return Err(QueryError::new(
                    value.clone(),
                    "expected a literal extension such as rs or tar.gz",
                ));
            }
            if let Predicate::ExcludeExtensionSuffix(value) = predicate
                && !valid_extension(value)
            {
                return Err(QueryError::new(
                    value.clone(),
                    "expected a literal extension such as rs or tar.gz",
                ));
            }
            if let Predicate::ExcludeExtension(value) | Predicate::OnlyExtension(value) = predicate
                && (value.is_empty() || value.contains(['.', '/', '\r', '\n']))
            {
                return Err(QueryError::new(
                    value.clone(),
                    "expected one file extension",
                ));
            }
            if let Predicate::ExtensionsAny(values) = predicate
                && (values.is_empty()
                    || values.iter().any(|value| {
                        value != NO_EXTENSION && (!valid_extension(value) || value.contains(','))
                    }))
            {
                return Err(QueryError::new(
                    values.join(","),
                    "exts expects a non-empty comma-separated list of literal extensions",
                ));
            }
        }

        if self.mode == MatchMode::Regex {
            for predicate in &self.predicates {
                let values: &[String] = match predicate {
                    Predicate::NameContains(value)
                    | Predicate::NameExcludes(value)
                    | Predicate::PathExcludes(value)
                    | Predicate::PathContains(value)
                    | Predicate::FullPath { pattern: value, .. }
                    | Predicate::ContentContains(value)
                    | Predicate::ContentExcludes(value) => std::slice::from_ref(value),
                    Predicate::NameAny(values) | Predicate::ContentAny(values) => values,
                    _ => continue,
                };
                for value in values {
                    regex::RegexBuilder::new(value)
                        .case_insensitive(!case_sensitive)
                        .build()
                        .map_err(|error| QueryError::new(value.clone(), error.to_string()))?;
                }
            }
        }
        Ok(())
    }

    /// Metadata-only matching, through the same compiled matchers Find uses
    /// (name and path text under the query's mode; `path:` sees the full
    /// path). Content predicates are deferred and therefore pass this stage;
    /// the search provider evaluates them before emitting a hit.
    #[cfg(test)]
    pub fn matches_metadata(&self, e: &FileEntry, now: SystemTime) -> bool {
        crate::search::query_matches_metadata(self, e, now)
    }

    /// Match only queries that require no file reads. Kept for lightweight
    /// panel filters and direct unit tests.
    #[cfg(test)]
    pub fn matches(&self, e: &FileEntry, now: SystemTime) -> bool {
        !self.requires_content() && self.matches_metadata(e, now)
    }

    pub fn requires_content(&self) -> bool {
        self.predicates.iter().any(|predicate| {
            matches!(
                predicate,
                Predicate::ContentContains(_)
                    | Predicate::ContentAny(_)
                    | Predicate::ContentExcludes(_)
                    | Predicate::ContentRegex(_)
                    | Predicate::ContentRegexExcludes(_)
                    | Predicate::ContentWord(_)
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
        })
    }

    pub fn chips(&self) -> Vec<String> {
        self.predicates.iter().map(Predicate::chip).collect()
    }

    pub fn to_expression(&self) -> String {
        self.predicates
            .iter()
            .map(Predicate::expression)
            .collect::<Vec<_>>()
            .join(" ")
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct QueryError {
    pub token: String,
    pub message: String,
}

impl QueryError {
    fn new(token: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            token: token.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.token, self.message)
    }
}

/// An extension-list entry for files whose final suffix is absent or empty.
pub const NO_EXTENSION: &str = "no extension";

pub fn valid_panel_extension(extension: &str) -> bool {
    valid_extension(extension)
}

/// Convert the active panel's lightweight filter controls into a reusable
/// smart-folder query.
pub fn from_panel_filter(search: &str, facets: &crate::panel::FacetSet) -> Query {
    let mut predicates = Vec::new();
    let text = crate::name_filter::normalized_query(search);
    if !text.is_empty() {
        predicates.push(Predicate::NameFilter(text.to_string()));
    }
    if let Some(facet) = facets.kind {
        match facet {
            crate::panel::KindFacet::EmptyFiles => {
                predicates.extend([Predicate::FilesOnly, Predicate::MaxSize(0)])
            }
            crate::panel::KindFacet::RegularFiles => predicates.push(Predicate::RegularFiles),
            crate::panel::KindFacet::Symlinks => predicates.push(Predicate::SymlinksOnly),
            crate::panel::KindFacet::BrokenSymlinks => predicates.push(Predicate::BrokenSymlinks),
            #[cfg(unix)]
            crate::panel::KindFacet::ExecutableFiles => predicates.push(Predicate::ExecutableFiles),
            #[cfg(unix)]
            crate::panel::KindFacet::MultipleHardLinks => predicates.push(Predicate::MinLinks(2)),
            #[cfg(unix)]
            crate::panel::KindFacet::Special(kind) => {
                predicates.push(Predicate::SpecialFileType(kind))
            }
            _ => predicates.extend(facet.file_kind().map(Predicate::Kind)),
        }
    }
    let kinds: Vec<_> = facets.selected_kinds().map(TypeCondition::Kind).collect();
    if !kinds.is_empty() {
        predicates.push(Predicate::TypesAny(kinds));
    }
    if !facets.extensions.is_empty() {
        predicates.push(Predicate::ExtensionsAny(facets.extensions.to_vec()));
    }
    predicates.extend(facets.excluded_extensions.iter().map(|extension| {
        if extension == NO_EXTENSION {
            Predicate::ExcludeNoExtension
        } else {
            Predicate::ExcludeExtensionSuffix(extension.clone())
        }
    }));
    predicates.extend(
        facets
            .excluded_names
            .iter()
            .cloned()
            .map(Predicate::ExcludeFileGlob),
    );
    predicates.extend(
        facets
            .excluded_directories
            .iter()
            .cloned()
            .map(Predicate::ExcludeDirGlob),
    );
    predicates.extend(
        facets
            .owner_uid
            .map(|(id, exclude)| Predicate::OwnerId { id, exclude }),
    );
    predicates.extend(
        facets
            .group_gid
            .map(|(id, exclude)| Predicate::GroupId { id, exclude }),
    );
    if let Some(permissions) = &facets.permissions {
        predicates.push(Predicate::UnixPermissions(permissions.expression.clone()));
    }
    if let Some(min) = facets.min_size {
        predicates.push(Predicate::MinSize(min));
    }
    if let Some(max) = facets.max_size {
        predicates.push(Predicate::MaxSize(max));
    }
    predicates.extend(facets.min_allocated.map(Predicate::MinAllocated));
    predicates.extend(facets.max_allocated.map(Predicate::MaxAllocated));
    predicates.extend(facets.min_links.map(Predicate::MinLinks));
    predicates.extend(facets.max_links.map(Predicate::MaxLinks));
    predicates.extend(
        facets
            .accessed_after
            .map(|date| Predicate::AccessedAfter(date.to_string())),
    );
    predicates.extend(
        facets
            .accessed_before
            .map(|date| Predicate::AccessedBefore(date.to_string())),
    );
    predicates.extend(
        facets
            .created_after
            .map(|date| Predicate::CreatedAfter(date.to_string())),
    );
    predicates.extend(
        facets
            .created_before
            .map(|date| Predicate::CreatedBefore(date.to_string())),
    );
    predicates.extend(
        facets
            .changed_after
            .map(|date| Predicate::ChangedAfter(date.to_string())),
    );
    predicates.extend(
        facets
            .changed_before
            .map(|date| Predicate::ChangedBefore(date.to_string())),
    );
    predicates.extend(
        facets
            .modified_after
            .map(|date| Predicate::ModifiedAfter(date.to_string())),
    );
    predicates.extend(
        facets
            .modified_before
            .map(|date| Predicate::ModifiedBefore(date.to_string())),
    );
    if let Some(days) = facets.max_age_days {
        predicates.push(Predicate::MaxAgeDays(days));
    }
    if let Some(days) = facets.min_age_days {
        predicates.push(Predicate::MinAgeDays(days));
    }
    Query {
        predicates,
        mode: MatchMode::Exact,
    }
}

#[cfg(test)]
mod tests;
