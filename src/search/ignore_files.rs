//! Per-search cache of nested ignore rules under the chosen search root.
use super::IgnoredPathExample;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const MAX_RULE_BYTES: u64 = 1024 * 1024;
const MAX_GIT_POINTER_BYTES: u64 = 16 * 1024;

const IGNORE_EXAMPLE_LIMIT: usize = 8;

struct RuleFile {
    identity: crate::panel::PreviewIdentity,
    matcher: Gitignore,
    source: Box<str>,
}

impl RuleFile {
    fn line_of(&self, pattern: &str) -> Option<usize> {
        // The matcher keeps the last matching rule. Its original spelling
        // strips trailing whitespace unless the last space is escaped.
        self.source
            .trim_start_matches('\u{feff}')
            .lines()
            .enumerate()
            .filter_map(|(index, line)| {
                let original = if line.ends_with("\\ ") {
                    line
                } else {
                    line.trim_end()
                };
                (original == pattern).then_some(index + 1)
            })
            .last()
    }

    fn decision(
        &self,
        path: &Path,
        is_dir: bool,
        examples: &mut Vec<IgnoredPathExample>,
    ) -> Option<bool> {
        match self.matcher.matched(path, is_dir) {
            ignore::Match::None => None,
            ignore::Match::Whitelist(_) => Some(false),
            ignore::Match::Ignore(glob) => {
                if examples.len() < IGNORE_EXAMPLE_LIMIT {
                    examples.push(IgnoredPathExample {
                        path: path.to_path_buf(),
                        rule_file: self.identity.clone(),
                        pattern: glob.original().to_owned(),
                        rule_line: self.line_of(glob.original()),
                    });
                }
                Some(true)
            }
        }
    }
}

struct RuleSource {
    filename: &'static str,
    files: HashMap<PathBuf, Option<RuleFile>>,
}

#[derive(Default)]
pub(super) struct Problems {
    pub(super) count: usize,
    pub(super) first: Option<String>,
}

impl Problems {
    fn record(&mut self, path: &Path, error: impl std::fmt::Display) {
        self.count = self.count.saturating_add(1);
        self.first
            .get_or_insert_with(|| format!("Ignore rules — {}: {error}", path.display()));
    }
}

#[derive(Default)]
pub(super) struct RuleSources {
    pub(super) git: bool,
    pub(super) dot_ignore: bool,
    pub(super) fd_ignore: bool,
    pub(super) rg_ignore: bool,
    pub(super) repository: bool,
    pub(super) require_git: bool,
}

pub(super) struct Rules {
    sources: Vec<RuleSource>,
    directories: HashMap<PathBuf, bool>,
    include_parents: bool,
    ignore_case: bool,
    explicit: Vec<RuleFile>,
    global: Option<RuleFile>,
    repository_rules: Option<HashMap<PathBuf, Option<Arc<RuleFile>>>>,
    git_membership: Option<HashMap<PathBuf, bool>>,
    pub(super) problems: Problems,
    pub(super) examples: Vec<IgnoredPathExample>,
}

impl Rules {
    pub(super) fn new(
        root: &Path,
        enabled: RuleSources,
        include_parents: bool,
        ignore_case: bool,
        paths: &[PathBuf],
        global_path: Option<&Path>,
    ) -> Self {
        let mut explicit = Vec::new();
        let mut problems = Problems::default();
        for path in paths {
            if let Some(rules) =
                load_rules(root, &root.join(path), true, ignore_case, &mut problems)
            {
                explicit.push(rules);
            }
        }
        let global =
            global_path.and_then(|path| load_rules(root, path, false, ignore_case, &mut problems));
        // Higher-priority filenames win even if a lower-priority rule is deeper.
        let sources = [
            (".fdignore", enabled.fd_ignore),
            (".rgignore", enabled.rg_ignore),
            (".ignore", enabled.dot_ignore),
            (".gitignore", enabled.git),
        ]
        .into_iter()
        .filter(|(_, enabled)| *enabled)
        .map(|(filename, _)| RuleSource {
            filename,
            files: HashMap::new(),
        })
        .collect();
        Self {
            sources,
            directories: HashMap::new(),
            include_parents: include_parents
                && (enabled.git || enabled.dot_ignore || enabled.fd_ignore || enabled.rg_ignore),
            ignore_case,
            explicit,
            global,
            repository_rules: enabled.repository.then(HashMap::new),
            git_membership: enabled.require_git.then(HashMap::new),
            problems,
            examples: Vec::new(),
        }
    }

    pub(super) fn is_ignored(&mut self, root: &Path, path: &Path, is_dir: bool) -> bool {
        if path == root || !path.starts_with(root) {
            return false;
        }
        let directory = if is_dir {
            path
        } else {
            path.parent().unwrap_or(root)
        };
        let include_parents = self.include_parents;
        let ancestors: Vec<_> = directory
            .ancestors()
            .take_while(|dir| include_parents || *dir != root)
            .collect();
        for dir in ancestors.into_iter().rev() {
            let ignored = if let Some(&ignored) = self.directories.get(dir) {
                ignored
            } else {
                let ignored = self.matches(root, dir, true);
                self.directories.insert(dir.to_path_buf(), ignored);
                ignored
            };
            // A child rule cannot re-include a file inside an excluded parent.
            if ignored {
                return true;
            }
        }
        !is_dir && self.matches(root, path, false)
    }

    fn matches(&mut self, root: &Path, path: &Path, is_dir: bool) -> bool {
        let include_parents = self.include_parents;
        for source in &mut self.sources {
            for parent in path
                .ancestors()
                .skip(1)
                .take_while(|parent| include_parents || parent.starts_with(root))
            {
                let rules = source.files.entry(parent.to_path_buf()).or_insert_with(|| {
                    if source.filename == ".gitignore"
                        && let Some(cache) = &mut self.git_membership
                        && !inside_git_repository(parent, cache, &mut self.problems)
                    {
                        return None;
                    }
                    load_rules(
                        parent,
                        &parent.join(source.filename),
                        false,
                        self.ignore_case,
                        &mut self.problems,
                    )
                });
                if let Some(rules) = rules
                    && let Some(ignored) = rules.decision(path, is_dir, &mut self.examples)
                {
                    return ignored;
                }
            }
        }
        if let Some(cache) = &mut self.repository_rules
            && let Some(parent) = path.parent()
            && let Some(rules) =
                repository_rules(parent, cache, self.ignore_case, &mut self.problems)
            && let Some(ignored) = rules.decision(path, is_dir, &mut self.examples)
        {
            return ignored;
        }
        // Explicit rule files are scoped to the search root.
        if path == root || !path.starts_with(root) {
            return false;
        }
        for rules in self.explicit.iter().rev() {
            if let Some(ignored) = rules.decision(path, is_dir, &mut self.examples) {
                return ignored;
            }
        }
        self.global
            .as_ref()
            .and_then(|rules| rules.decision(path, is_dir, &mut self.examples))
            .unwrap_or(false)
    }
}

fn repository_rules(
    directory: &Path,
    cache: &mut HashMap<PathBuf, Option<Arc<RuleFile>>>,
    ignore_case: bool,
    problems: &mut Problems,
) -> Option<Arc<RuleFile>> {
    let mut visited = Vec::new();
    let mut rules = None;
    for ancestor in directory.ancestors() {
        if let Some(cached) = cache.get(ancestor) {
            rules = cached.clone();
            break;
        }
        visited.push(ancestor);
        match git_directory(ancestor) {
            Ok(None) => {}
            Ok(Some(git_dir)) => {
                rules = load_rules(
                    ancestor,
                    &git_dir.join("info/exclude"),
                    false,
                    ignore_case,
                    problems,
                )
                .map(Arc::new);
                break;
            }
            Err(error) => {
                problems.record(&ancestor.join(".git"), error);
                break;
            }
        }
    }
    for path in visited {
        cache.insert(path.to_path_buf(), rules.clone());
    }
    rules
}

fn inside_git_repository(
    directory: &Path,
    cache: &mut HashMap<PathBuf, bool>,
    problems: &mut Problems,
) -> bool {
    let mut visited = Vec::new();
    let mut inside = false;
    for ancestor in directory.ancestors() {
        if let Some(cached) = cache.get(ancestor) {
            inside = *cached;
            break;
        }
        visited.push(ancestor);
        match git_directory(ancestor) {
            Ok(Some(git_dir)) if git_dir.is_dir() => {
                inside = true;
                break;
            }
            Ok(_) => {}
            Err(error) => {
                problems.record(&ancestor.join(".git"), error);
                break;
            }
        }
    }
    cache.extend(visited.into_iter().map(|path| (path.to_path_buf(), inside)));
    inside
}

fn git_directory(worktree: &Path) -> io::Result<Option<PathBuf>> {
    let dot_git = worktree.join(".git");
    let metadata = match std::fs::symlink_metadata(&dot_git) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if metadata.is_dir() {
        return Ok(Some(dot_git));
    }
    if !metadata.is_file() {
        return Ok(None);
    }
    let pointer = read_text(&dot_git, MAX_GIT_POINTER_BYTES)?
        .ok_or_else(|| io::Error::other("Git worktree pointer is unavailable"))?;
    let target = pointer
        .trim_end_matches(['\r', '\n'])
        .strip_prefix("gitdir: ")
        .filter(|path| !path.is_empty() && !path.contains(['\0', '\r', '\n']))
        .ok_or_else(|| io::Error::other("Invalid Git worktree pointer"))?;
    let git_dir = worktree.join(target);
    let common_dir = read_text(&git_dir.join("commondir"), MAX_GIT_POINTER_BYTES)?;
    if let Some(common_dir) = common_dir {
        let common_dir = common_dir.trim_end_matches(['\r', '\n']);
        if common_dir.is_empty() || common_dir.contains(['\0', '\r', '\n']) {
            return Err(io::Error::other("Invalid Git common directory"));
        }
        return Ok(Some(git_dir.join(common_dir)));
    }
    Ok(Some(git_dir))
}

fn load_rules(
    directory: &Path,
    path: &Path,
    required: bool,
    ignore_case: bool,
    problems: &mut Problems,
) -> Option<RuleFile> {
    let (text, metadata) = match read_text_snapshot(path, MAX_RULE_BYTES) {
        Ok(Some(snapshot)) => snapshot,
        Ok(None) => {
            if required {
                problems.record(path, "file is missing or is not a regular file");
            }
            return None;
        }
        Err(error) => {
            problems.record(path, error);
            return None;
        }
    };
    let mut builder = GitignoreBuilder::new(directory);
    if let Err(error) = builder.case_insensitive(ignore_case) {
        problems.record(path, error);
        return None;
    }
    let mut invalid = None;
    for (index, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        if let Err(error) = builder.add_line(None, line) {
            invalid.get_or_insert_with(|| format!("line {}: {error}", index + 1));
        }
    }
    match builder.build() {
        Ok(rules) => {
            if let Some(error) = invalid {
                problems.record(path, error);
            }
            Some(RuleFile {
                identity: crate::panel::PreviewIdentity {
                    path: path.to_path_buf(),
                    size: metadata.len(),
                    modified: metadata.modified().ok(),
                    search_read_options: None,
                },
                matcher: rules,
                source: text.into_boxed_str(),
            })
        }
        Err(error) => {
            problems.record(path, error);
            None
        }
    }
}

fn read_text(path: &Path, limit: u64) -> io::Result<Option<String>> {
    read_text_snapshot(path, limit).map(|snapshot| snapshot.map(|(text, _)| text))
}

fn read_text_snapshot(path: &Path, limit: u64) -> io::Result<Option<(String, std::fs::Metadata)>> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Ok(None);
    }
    let mut text = String::new();
    (&file).take(limit + 1).read_to_string(&mut text)?;
    if text.len() as u64 > limit {
        return Err(io::Error::other(
            "Ignore rules or Git pointer exceed the read limit",
        ));
    }
    let after = file.metadata()?;
    if after.len() != metadata.len() || after.modified().ok() != metadata.modified().ok() {
        return Err(io::Error::other(
            "Ignore rules or Git pointer changed while being read",
        ));
    }
    Ok(Some((text, metadata)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_rules_are_rooted_case_configurable_and_lowest_priority() {
        let tmp = crate::testutil::TempDir::new();
        let root = tmp.dir("project");
        let global = tmp.file("global", "/GLOBAL.TXT\nkeep.txt\ncustom.txt\n");
        tmp.file("project/.gitignore", "!keep.txt\n");
        let custom = tmp.file("project/custom-ignore", "!custom.txt\n");
        let mut rules = Rules::new(
            &root,
            RuleSources {
                git: true,
                repository: true,
                ..Default::default()
            },
            false,
            true,
            &[custom],
            Some(&global),
        );
        assert!(rules.is_ignored(&root, &root.join("global.txt"), false));
        assert!(!rules.is_ignored(&root, &root.join("sub/global.txt"), false));
        assert!(!rules.is_ignored(&root, &root.join("keep.txt"), false));
        assert!(!rules.is_ignored(&root, &root.join("custom.txt"), false));

        let mut rules = Rules::new(
            &root,
            RuleSources::default(),
            false,
            false,
            &[],
            Some(&global),
        );
        assert!(!rules.is_ignored(&root, &root.join("global.txt"), false));
        assert!(rules.is_ignored(&root, &root.join("GLOBAL.TXT"), false));
    }
}
