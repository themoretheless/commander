//! Omnibar input grammar: one field for navigation, commands, search, and
//! shell. The leading character selects the mode; the rest is the payload.
//! UI-independent so the routing contract is unit-tested.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OmnibarMode<'a> {
    /// Plain text: recent folders, pinned folders, and commands together.
    Jump(&'a str),
    /// `>`: commands only.
    Command(&'a str),
    /// `>saved:`: saved searches only.
    SavedSearches(&'a str),
    /// `@`: Favorites only, searched across the full opening snapshot.
    Favorites(&'a str),
    /// `#`: existing tabs in both panes.
    Tabs(&'a str),
    /// `/` or `~`: a literal folder path; `./` or `../`: a path relative to
    /// the active folder (see [`resolve_relative`]).
    Path(&'a str),
    /// `?`: recursive search from the active folder.
    Search(&'a str),
    /// `!`: shell command in the active folder.
    Shell(&'a str),
}

impl<'a> OmnibarMode<'a> {
    pub(crate) fn parse(input: &'a str) -> Self {
        let trimmed = input.trim_start();
        let path_input = trimmed.trim_end();
        if let Some(rest) = trimmed.strip_prefix('>') {
            let query = rest.trim();
            if let Some(saved) = query.strip_prefix("saved:") {
                Self::SavedSearches(saved.trim())
            } else {
                Self::Command(query)
            }
        } else if let Some(rest) = trimmed.strip_prefix('@') {
            Self::Favorites(rest.trim())
        } else if let Some(rest) = trimmed.strip_prefix('#') {
            Self::Tabs(rest.trim())
        } else if let Some(rest) = trimmed.strip_prefix('?') {
            Self::Search(rest.trim())
        } else if let Some(rest) = trimmed.strip_prefix('!') {
            Self::Shell(rest.trim())
        } else if trimmed.starts_with(['\'', '"'])
            || trimmed.starts_with('/')
            || trimmed.starts_with('~')
            || crate::pathname::is_file_url(path_input)
            || std::path::Path::new(path_input).is_absolute()
            || is_windows_absolute_path(path_input)
            || is_relative_path(path_input)
        {
            Self::Path(path_input)
        } else {
            // Preserve escaped trailing whitespace for literal recent-path terms.
            let query = trimmed.trim_end();
            Self::Jump(if query.len() < trimmed.len() && query.ends_with('\\') {
                trimmed
            } else {
                query
            })
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Jump(_) => "Go",
            Self::Command(_) => "Command",
            Self::SavedSearches(_) => "Saved searches",
            Self::Favorites(_) => "Favorites",
            Self::Tabs(_) => "Tabs",
            Self::Path(_) => "Path",
            Self::Search(_) => "Search",
            Self::Shell(_) => "Shell",
        }
    }
}

/// Drive-rooted and UNC syntax, recognized independently of the host so the
/// grammar remains testable and pasted Windows paths route consistently.
fn is_windows_absolute_path(input: &str) -> bool {
    let bytes = input.as_bytes();
    let drive_rooted = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    let unc = input.strip_prefix("\\\\").is_some_and(|rest| {
        let mut components = rest.split(['\\', '/']).filter(|part| !part.is_empty());
        components.next().is_some() && components.next().is_some()
    });
    drive_rooted || unc
}

/// `.`, `..`, or anything starting `./` or `../`: a path from the active
/// folder rather than a folder name to jump to.
fn is_relative_path(input: &str) -> bool {
    matches!(input, "." | "..") || input.starts_with("./") || input.starts_with("../")
}

/// For relative Path-mode input, the absolute path it names from `base` (the
/// active folder), with `.` and `..` resolved lexically like a shell `cd`;
/// `None` for absolute or `~` input, which the path probe handles as typed.
/// Fully quoted bare names also resolve relative to `base`, preserving native bytes.
pub fn resolve_relative(input: &str, base: &std::path::Path) -> Option<std::path::PathBuf> {
    use std::path::Component;
    let quoted = input.trim_start().starts_with(['\'', '"']);
    let input = crate::pathname::path_input_text(input).ok()?;
    let quoted_relative = quoted
        && !std::path::Path::new(input).is_absolute()
        && !input.starts_with('~')
        && !is_windows_absolute_path(input);
    if !is_relative_path(input) && !quoted_relative {
        return None;
    }
    let mut resolved = std::path::PathBuf::new();
    for component in base.join(input).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(
                    resolved.components().next_back(),
                    Some(Component::Normal(_))
                ) {
                    resolved.pop();
                }
            }
            other => resolved.push(other),
        }
    }
    Some(resolved)
}

/// Hint row shown under an empty omnibar.
pub const GRAMMAR_HINT: &str = "folder name to jump  \u{00b7}  @ favorites  \u{00b7}  # tabs  \u{00b7}  /, ~, ./, file:// or quoted path  \u{00b7}  > command  \u{00b7}  >saved: saved searches  \u{00b7}  ? search  \u{00b7}  ! shell";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_selects_open_tabs_without_affecting_quoted_path_or_command_modes() {
        assert_eq!(OmnibarMode::parse(" # work "), OmnibarMode::Tabs("work"));
        assert_eq!(OmnibarMode::parse("#"), OmnibarMode::Tabs(""));
        assert_eq!(
            OmnibarMode::parse("'./#folder'"),
            OmnibarMode::Path("'./#folder'")
        );
        assert_eq!(OmnibarMode::parse("> #work"), OmnibarMode::Command("#work"));
    }

    #[test]
    fn quoted_path_routing_and_relative_resolution_preserve_literal_native_identity() {
        use std::path::Path;
        for raw in [
            "\"/tmp/a b\"",
            "'./ a '",
            "'bare folder'",
            "'!echo literal'",
            "\"unterminated",
        ] {
            assert_eq!(OmnibarMode::parse(raw), OmnibarMode::Path(raw));
        }
        assert_eq!(
            resolve_relative("'bare folder '", Path::new("/base")),
            Some(Path::new("/base/bare folder ").into())
        );
        assert_eq!(
            resolve_relative("'../child'", Path::new("/base/here")),
            Some(Path::new("/base/child").into())
        );
        assert!(resolve_relative("\"~/folder\"", Path::new("/base")).is_none());
        assert!(resolve_relative("'C:\\Users\\user'", Path::new("/base")).is_none());
        assert!(resolve_relative("\"./unfinished", Path::new("/base")).is_none());
        assert!(resolve_relative("'./a\0b'", Path::new("/base")).is_none());
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let base =
                std::path::PathBuf::from(std::ffi::OsString::from_vec(b"/native-\xff".to_vec()));
            assert_eq!(
                resolve_relative("' child '", &base),
                Some(base.join(" child "))
            );
        }
    }

    #[test]
    fn jump_keeps_escaped_trailing_whitespace_without_changing_other_modes() {
        assert_eq!(OmnibarMode::parse(r" name\ "), OmnibarMode::Jump(r"name\ "));
        assert_eq!(OmnibarMode::parse(" name "), OmnibarMode::Jump("name"));
        assert_eq!(
            OmnibarMode::parse(r"! name\ "),
            OmnibarMode::Shell(r"name\")
        );
        assert_eq!(OmnibarMode::parse("/name "), OmnibarMode::Path("/name"));
    }

    #[test]
    fn prefixes_select_modes() {
        assert_eq!(OmnibarMode::parse(""), OmnibarMode::Jump(""));
        assert_eq!(OmnibarMode::parse("  docs "), OmnibarMode::Jump("docs"));
        assert_eq!(OmnibarMode::parse("> copy"), OmnibarMode::Command("copy"));
        assert_eq!(
            OmnibarMode::parse(">saved:"),
            OmnibarMode::SavedSearches("")
        );
        assert_eq!(
            OmnibarMode::parse(" > saved: content:ERROR "),
            OmnibarMode::SavedSearches("content:ERROR")
        );
        assert_eq!(
            OmnibarMode::parse(" @ Проект "),
            OmnibarMode::Favorites("Проект")
        );
        assert_eq!(OmnibarMode::parse("@"), OmnibarMode::Favorites(""));
        assert_eq!(
            OmnibarMode::parse("./@folder"),
            OmnibarMode::Path("./@folder")
        );
        assert_eq!(OmnibarMode::parse("?*.rs"), OmnibarMode::Search("*.rs"));
        assert_eq!(OmnibarMode::parse("! ls -la"), OmnibarMode::Shell("ls -la"));
        assert_eq!(OmnibarMode::parse("~/Doc"), OmnibarMode::Path("~/Doc"));
        assert_eq!(OmnibarMode::parse("/tmp/"), OmnibarMode::Path("/tmp/"));
        assert_eq!(
            OmnibarMode::parse(" FILE:///work/My%20Project "),
            OmnibarMode::Path("FILE:///work/My%20Project")
        );
    }

    #[test]
    fn relative_paths_use_path_mode_from_the_active_folder() {
        assert_eq!(OmnibarMode::parse("./sub"), OmnibarMode::Path("./sub"));
        assert_eq!(OmnibarMode::parse(" ../x "), OmnibarMode::Path("../x"));
        assert_eq!(OmnibarMode::parse(".."), OmnibarMode::Path(".."));
        // Dot-names are still folder names to jump to.
        assert_eq!(OmnibarMode::parse(".config"), OmnibarMode::Jump(".config"));

        let base = std::path::Path::new("/home/me/project");
        assert_eq!(
            resolve_relative("./src/app", base).as_deref(),
            Some(std::path::Path::new("/home/me/project/src/app"))
        );
        assert_eq!(
            resolve_relative("../other/./x", base).as_deref(),
            Some(std::path::Path::new("/home/me/other/x"))
        );
        assert_eq!(
            resolve_relative("..", base).as_deref(),
            Some(std::path::Path::new("/home/me"))
        );
        assert_eq!(resolve_relative("~/Docs", base), None);
        assert_eq!(resolve_relative("/tmp", base), None);
    }

    #[test]
    fn path_keeps_inner_spaces() {
        assert_eq!(
            OmnibarMode::parse("~/My Files "),
            OmnibarMode::Path("~/My Files")
        );
    }

    #[test]
    fn windows_absolute_paths_use_path_mode() {
        assert_eq!(
            OmnibarMode::parse(r"C:\Users\me"),
            OmnibarMode::Path(r"C:\Users\me")
        );
        assert_eq!(
            OmnibarMode::parse(r"\\server\share\folder"),
            OmnibarMode::Path(r"\\server\share\folder")
        );
        assert_eq!(
            OmnibarMode::parse(r"C:relative"),
            OmnibarMode::Jump(r"C:relative")
        );
        assert_eq!(
            OmnibarMode::parse(r"\\server"),
            OmnibarMode::Jump(r"\\server")
        );
    }
}
