//! Path input and filename validation shared by the UI and workspace core.
//!
//! These helpers deliberately preserve lexical paths. Filesystem naming
//! policy differs by volume, so case folding and Unicode normalization belong
//! to a future capability-aware layer rather than this validator.

use std::fmt;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirInputError {
    Empty,
    Missing,
    NotDirectory,
    Unavailable,
    UnsupportedTilde,
    UnclosedQuote,
    InvalidFileUrl,
}

impl fmt::Display for DirInputError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Empty => "Path is empty",
            Self::Missing => "Path does not exist",
            Self::NotDirectory => "Not a folder",
            Self::Unavailable => "Path cannot be accessed",
            Self::UnsupportedTilde => "~user expansion is not supported",
            Self::UnclosedQuote => "Close the path with the same quote character",
            Self::InvalidFileUrl => "Enter a valid local file URL",
        })
    }
}

impl std::error::Error for DirInputError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewNameError {
    Empty,
    ContainsSlash,
    ContainsNul,
    DotEntry,
    Collision,
}

impl fmt::Display for NewNameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Empty => "Name cannot be empty",
            Self::ContainsSlash => "Name cannot contain '/'",
            Self::ContainsNul => "Name cannot contain NUL",
            Self::DotEntry => "Invalid name",
            Self::Collision => "Name already in use",
        })
    }
}

impl std::error::Error for NewNameError {}

/// Strip one matching enclosure, retaining every character inside it. This is
/// a path convenience, not shell parsing: embedded quotes/backslashes are literal.
pub fn path_input_text(input: &str) -> Result<&str, DirInputError> {
    let outer = input.trim();
    let text = if let Some(quote) = outer.chars().next().filter(|c| matches!(c, '\'' | '"')) {
        if outer.len() < 2 || !outer.ends_with(quote) {
            return Err(DirInputError::UnclosedQuote);
        }
        &outer[1..outer.len() - 1]
    } else {
        outer
    };
    if text.is_empty() {
        return Err(DirInputError::Empty);
    }
    if text.contains('\0') {
        return Err(DirInputError::Unavailable);
    }
    Ok(text)
}

pub(crate) fn is_file_url(input: &str) -> bool {
    input
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://"))
}

/// A drive path in a file URL must survive ordinary Win32 path parsing.
#[cfg(any(windows, test))]
pub(crate) fn windows_file_url_tail_is_valid(tail: &str) -> bool {
    tail.split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .all(|part| {
            let base = part
                .split('.')
                .next()
                .unwrap_or_default()
                .trim_end_matches(' ')
                .to_ascii_uppercase();
            let device = matches!(
                base.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            ) || ["COM", "LPT"].iter().any(|&prefix| {
                base.strip_prefix(prefix).is_some_and(|suffix| {
                    matches!(
                        suffix,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                })
            });
            !device
                && !part.starts_with(' ')
                && !part.ends_with([' ', '.'])
                && !part.contains(['<', '>', ':', '"', '|', '?', '*'])
                && !part.chars().any(|ch| ch <= '\u{1f}')
        })
}

pub(crate) fn parse_local_file_url(input: &str) -> Result<PathBuf, DirInputError> {
    let error = DirInputError::InvalidFileUrl;
    let bytes = crate::bookmark_exchange::decode_local_file_uri_bytes(input).map_err(|_| error)?;
    if bytes.contains(&0) {
        return Err(error);
    }
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(std::ffi::OsString::from_vec(bytes))
    };
    #[cfg(windows)]
    let path = {
        let [b'/', drive, b':', b'/', ..] = bytes.as_slice() else {
            return Err(error);
        };
        if !drive.is_ascii_alphabetic() {
            return Err(error);
        }
        let path = std::str::from_utf8(&bytes[1..]).map_err(|_| error)?;
        if !windows_file_url_tail_is_valid(&path[3..]) {
            return Err(error);
        }
        PathBuf::from(path.replace('/', "\\"))
    };
    #[cfg(not(any(unix, windows)))]
    let path = PathBuf::from(String::from_utf8(bytes).map_err(|_| error)?);
    path.is_absolute().then_some(path).ok_or(error)
}

/// Parse go-to-path input without touching the filesystem or canonicalizing it.
pub fn parse_dir_input(input: &str, home: &Path) -> Result<PathBuf, DirInputError> {
    let trimmed = path_input_text(input)?;
    if is_file_url(input.trim_start()) {
        return parse_local_file_url(trimmed);
    }
    if trimmed.starts_with('~') && trimmed != "~" && !trimmed.starts_with("~/") {
        return Err(DirInputError::UnsupportedTilde);
    }
    let expanded = if trimmed == "~" {
        home.to_path_buf()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        // Repeated separators must stay inside `home`: joining an absolute
        // remainder would otherwise discard the home prefix entirely.
        home.join(rest.trim_start_matches('/'))
    } else {
        PathBuf::from(trimmed)
    };
    Ok(expanded)
}

#[derive(Debug)]
pub enum ProbedLocation {
    Folder(PathBuf),
    Entry(PathBuf),
}

pub trait DirectoryProbePort: Send + Sync {
    fn probe(&self, path: &Path) -> Result<PathBuf, DirInputError>;

    fn probe_location(&self, path: &Path) -> Result<ProbedLocation, DirInputError> {
        self.probe(path).map(ProbedLocation::Folder)
    }
}

pub struct FsDirectoryProbe;

impl DirectoryProbePort for FsDirectoryProbe {
    fn probe(&self, path: &Path) -> Result<PathBuf, DirInputError> {
        match std::fs::metadata(path) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(DirInputError::NotDirectory),
            Err(error) => {
                return Err(match error.kind() {
                    std::io::ErrorKind::NotFound => DirInputError::Missing,
                    std::io::ErrorKind::NotADirectory => DirInputError::NotDirectory,
                    _ => DirInputError::Unavailable,
                });
            }
        }
        std::fs::canonicalize(path).map_err(|_| DirInputError::Unavailable)
    }

    fn probe_location(&self, path: &Path) -> Result<ProbedLocation, DirInputError> {
        match self.probe(path) {
            Ok(folder) => Ok(ProbedLocation::Folder(folder)),
            Err(DirInputError::NotDirectory | DirInputError::Missing)
                if std::fs::symlink_metadata(path).is_ok() =>
            {
                Ok(ProbedLocation::Entry(path.to_path_buf()))
            }
            Err(error) => Err(error),
        }
    }
}

pub(crate) fn rename_suffix(path: &Path) -> Option<&str> {
    let name = path.file_name()?.to_str()?;
    let extension = path.extension()?.to_str()?;
    if extension.is_empty() {
        return None;
    }
    Some(&name[name.len() - extension.len() - 1..])
}

/// Validate a proposed basename against an exact sibling-name snapshot.
///
/// `siblings` must exclude the entry being renamed. The commit path performs
/// the same validation against a fresh directory listing before its atomic
/// no-replace rename.
pub fn validate_new_name(name: &str, siblings: &[String]) -> Result<(), NewNameError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(NewNameError::Empty);
    }
    if name.contains('/') {
        return Err(NewNameError::ContainsSlash);
    }
    if name.contains('\0') {
        return Err(NewNameError::ContainsNul);
    }
    if name == "." || name == ".." {
        return Err(NewNameError::DotEntry);
    }
    if siblings.iter().any(|sibling| sibling == name) {
        return Err(NewNameError::Collision);
    }
    Ok(())
}

/// [`validate_new_name`] for a volume whose case sensitivity is known. On a
/// case-insensitive volume (APFS and NTFS by default) `readme.md` collides
/// with a sibling `README.md` (compared case-folded and NFC-normalized).
/// `siblings` still excludes the entry being renamed, so a case-only rename
/// of that entry stays valid.
///
/// Known gap: NFC folding matches APFS/HFS+, which are also
/// normalization-insensitive. NTFS and exFAT fold case but not
/// normalization, so there an NFD name beside its NFC twin is reported as a
/// collision although the volume would accept it. The volume profile does
/// not expose normalization behaviour, and such NFD/NFC twin pairs are rare.
pub fn validate_new_name_on_volume(
    name: &str,
    siblings: &[String],
    case_insensitive: bool,
) -> Result<(), NewNameError> {
    validate_new_name(name, siblings)?;
    if case_insensitive {
        let fold = |value: &str| {
            use unicode_normalization::UnicodeNormalization;
            value.nfc().collect::<String>().to_lowercase()
        };
        let folded = fold(name.trim());
        if siblings.iter().any(|sibling| fold(sibling) == folded) {
            return Err(NewNameError::Collision);
        }
    }
    Ok(())
}

/// Whether the volume holding `path` is known to compare names
/// case-insensitively. Unknown counts as case-sensitive, so validation never
/// refuses a name the volume would accept.
pub fn volume_is_case_insensitive(path: &Path) -> bool {
    crate::volume_profile::profile(path).case_sensitive == Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    #[test]
    fn quoted_folder_paths_keep_interior_spaces_and_literal_quotes_without_shell_parsing() {
        let home = Path::new("/home/test");
        for raw in ["\"/tmp/My Folder\"", "'/tmp/My Folder'"] {
            assert_eq!(
                parse_dir_input(raw, home),
                Ok(PathBuf::from("/tmp/My Folder"))
            );
        }
        assert_eq!(
            parse_dir_input("  \"/tmp/ trailing \"  ", home),
            Ok(PathBuf::from("/tmp/ trailing "))
        );
        assert_eq!(parse_dir_input("' '", home), Ok(PathBuf::from(" ")));
        assert_eq!(
            parse_dir_input("\"~/My Folder\"", home),
            Ok(home.join("My Folder"))
        );
        assert_eq!(
            parse_dir_input("'/tmp/a\"b'", home),
            Ok(PathBuf::from("/tmp/a\"b"))
        );
        assert_eq!(
            parse_dir_input("/tmp/a'b", home),
            Ok(PathBuf::from("/tmp/a'b"))
        );
        assert_eq!(
            parse_dir_input("'$(touch marker)'", home),
            Ok(PathBuf::from("$(touch marker)"))
        );
        for raw in ["'", "\"/tmp/open", "'/tmp/mismatch\""] {
            assert_eq!(
                parse_dir_input(raw, home),
                Err(DirInputError::UnclosedQuote)
            );
        }
        for raw in ["''", "\"\""] {
            assert_eq!(parse_dir_input(raw, home), Err(DirInputError::Empty));
        }
        assert_eq!(
            parse_dir_input("'a\0b'", home),
            Err(DirInputError::Unavailable)
        );
        assert_eq!(
            parse_dir_input("'~other/path'", home),
            Err(DirInputError::UnsupportedTilde)
        );
    }

    #[test]
    fn dir_input_expands_only_exact_tilde_forms() {
        let home = TempDir::new();
        let documents = home.dir("Documents");

        assert_eq!(
            parse_dir_input("~", home.path()),
            Ok(home.path().to_path_buf())
        );
        assert_eq!(parse_dir_input("~/Documents", home.path()), Ok(documents));
        assert_eq!(
            parse_dir_input("  ~/Documents  ", home.path()),
            Ok(home.path().join("Documents"))
        );
        assert_eq!(
            parse_dir_input("~//Documents", home.path()),
            Ok(home.path().join("Documents"))
        );
        assert_eq!(
            parse_dir_input("~/", home.path()),
            Ok(home.path().to_path_buf())
        );
    }

    #[test]
    fn dir_input_reports_unsupported_tilde_user_forms() {
        let home = TempDir::new();

        assert_eq!(
            parse_dir_input("~alice", home.path()),
            Err(DirInputError::UnsupportedTilde)
        );
        assert_eq!(
            parse_dir_input("~alice/docs", home.path()),
            Err(DirInputError::UnsupportedTilde)
        );
    }

    #[test]
    fn dir_input_preserves_lexical_relative_paths() {
        assert_eq!(parse_dir_input(" . ", Path::new("/unused")), Ok(".".into()));
    }

    #[cfg(unix)]
    #[test]
    fn filesystem_probe_returns_the_canonical_directory_for_a_symlink() {
        let root = TempDir::new();
        let target = root.dir("target");
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        assert_eq!(
            parse_dir_input(link.to_str().unwrap(), root.path()),
            Ok(link.clone())
        );
        assert_eq!(
            FsDirectoryProbe.probe(&link),
            Ok(target.canonicalize().unwrap())
        );
    }

    #[test]
    fn filesystem_probe_resolves_parent_components_in_the_validated_path() {
        let root = TempDir::new();
        let parent = root.dir("a");
        root.dir("a/b");
        let lexical = root.path().join("a/b/..");

        assert_eq!(
            parse_dir_input(lexical.to_str().unwrap(), root.path()),
            Ok(lexical.clone())
        );
        assert_eq!(
            FsDirectoryProbe.probe(&lexical),
            Ok(parent.canonicalize().unwrap())
        );
    }

    #[test]
    fn parser_and_probe_distinguish_empty_missing_and_non_directory() {
        let root = TempDir::new();
        let file = root.file("note.txt", "x");
        let missing = root.path().join("missing");

        assert_eq!(
            parse_dir_input("   ", root.path()),
            Err(DirInputError::Empty)
        );
        assert_eq!(
            FsDirectoryProbe.probe(&missing),
            Err(DirInputError::Missing)
        );
        assert_eq!(
            FsDirectoryProbe.probe(&file),
            Err(DirInputError::NotDirectory)
        );
        assert_eq!(
            FsDirectoryProbe.probe(root.path()),
            Ok(root.path().canonicalize().unwrap())
        );
    }

    #[test]
    fn directory_error_copy_remains_stable() {
        assert_eq!(DirInputError::Empty.to_string(), "Path is empty");
        assert_eq!(DirInputError::Missing.to_string(), "Path does not exist");
        assert_eq!(DirInputError::NotDirectory.to_string(), "Not a folder");
        assert_eq!(
            DirInputError::Unavailable.to_string(),
            "Path cannot be accessed"
        );
        assert_eq!(
            DirInputError::UnsupportedTilde.to_string(),
            "~user expansion is not supported"
        );
    }

    #[test]
    fn new_name_rejects_whitespace_separators_nul_dot_entries_and_exact_collision() {
        let siblings = vec!["taken.txt".to_string()];

        assert_eq!(validate_new_name("  ", &siblings), Err(NewNameError::Empty));
        assert_eq!(
            validate_new_name("a/b", &siblings),
            Err(NewNameError::ContainsSlash)
        );
        assert_eq!(
            validate_new_name("a\0b", &siblings),
            Err(NewNameError::ContainsNul)
        );
        assert_eq!(
            validate_new_name(".", &siblings),
            Err(NewNameError::DotEntry)
        );
        assert_eq!(
            validate_new_name("..", &siblings),
            Err(NewNameError::DotEntry)
        );
        assert_eq!(
            validate_new_name("taken.txt", &siblings),
            Err(NewNameError::Collision)
        );
        assert_eq!(validate_new_name(" fresh.txt ", &siblings), Ok(()));
        assert_eq!(validate_new_name("line\nbreak", &siblings), Ok(()));
    }

    #[test]
    fn case_insensitive_volumes_fold_names_before_comparing() {
        let siblings = vec!["README.md".to_string(), "e\u{301}.txt".to_string()];
        assert_eq!(
            validate_new_name_on_volume("readme.md", &siblings, true),
            Err(NewNameError::Collision)
        );
        assert_eq!(
            validate_new_name_on_volume("\u{c9}.TXT", &siblings, true),
            Err(NewNameError::Collision)
        );
        assert_eq!(
            validate_new_name_on_volume("readme.md", &siblings, false),
            Ok(())
        );
        // A case-only rename of the entry itself: it is not among siblings.
        assert_eq!(
            validate_new_name_on_volume("Notes.md", &["README.md".to_string()], true),
            Ok(())
        );
        // The ordinary checks still apply.
        assert_eq!(
            validate_new_name_on_volume("", &siblings, true),
            Err(NewNameError::Empty)
        );
    }

    #[test]
    fn new_name_keeps_case_and_unicode_normalization_distinct() {
        let siblings = vec!["Readme.md".to_string(), "\u{e9}.txt".to_string()];

        assert_eq!(validate_new_name("README.md", &siblings), Ok(()));
        assert_eq!(validate_new_name("e\u{301}.txt", &siblings), Ok(()));
    }

    #[test]
    fn new_name_error_copy_remains_stable() {
        assert_eq!(NewNameError::Empty.to_string(), "Name cannot be empty");
        assert_eq!(
            NewNameError::ContainsSlash.to_string(),
            "Name cannot contain '/'"
        );
        assert_eq!(
            NewNameError::ContainsNul.to_string(),
            "Name cannot contain NUL"
        );
        assert_eq!(NewNameError::DotEntry.to_string(), "Invalid name");
        assert_eq!(NewNameError::Collision.to_string(), "Name already in use");
    }

    #[test]
    fn invalid_path_encoding_is_not_reported_as_missing() {
        assert_eq!(
            parse_dir_input("\0", Path::new("/unused")),
            Err(DirInputError::Unavailable)
        );
        assert_eq!(
            FsDirectoryProbe.probe(Path::new("\0")),
            Err(DirInputError::Unavailable)
        );
    }
    #[cfg(unix)]
    #[test]
    fn go_to_path_accepts_local_file_urls_and_preserves_native_bytes() {
        use std::os::unix::ffi::OsStrExt;

        let home = Path::new("/home");
        let path = parse_dir_input(" FILE://localhost/work/My%20Project%23%FF ", home).unwrap();
        assert_eq!(path.as_os_str().as_bytes(), b"/work/My Project#\xff");
        for url in ["file://server/work", "file:///work/%ZZ", "file:///work/%00"] {
            assert_eq!(
                parse_dir_input(url, home),
                Err(DirInputError::InvalidFileUrl)
            );
        }
    }
    #[test]
    fn windows_file_url_tail_preserves_ordinary_names_and_refuses_devices() {
        for path in [
            "",
            "/My Project #1/Отчёты",
            r"\data\.config",
            "COM10/report",
        ] {
            assert!(windows_file_url_tail_is_valid(path), "{path:?}");
        }
        for path in [
            "folder./child",
            "folder /child",
            " NUL",
            "aux.txt",
            "COM¹/file",
            "data:stream",
            "a/../b",
        ] {
            assert!(!windows_file_url_tail_is_valid(path), "{path:?}");
        }
    }
}
