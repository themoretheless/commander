//! Saved searches ("smart folders"): a named [`Query`] over a root, persisted
//! so a recurring hunt can be re-run with one click. The store is pure and
//! serde-backed; load/save touch a JSON file under the config dir.

use crate::query::Query;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const STORE_NAME: &str = "Saved searches";

/// A named, persisted search.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Definition {
    pub name: String,
    pub root: PathBuf,
    pub query: Query,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_limit: Option<usize>,
}

const TEMPLATE_FORMAT: &str = "commander.search_template";
const MAX_TEMPLATE_BYTES: usize = 64 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchTemplate {
    format: String,
    version: u32,
    name: String,
    expression: String,
    mode: crate::query::MatchMode,
    result_limit: Option<usize>,
}

pub(crate) fn export_template(definition: &Definition) -> Result<String, String> {
    let template = SearchTemplate {
        format: TEMPLATE_FORMAT.into(),
        version: 1,
        name: definition.name.clone(),
        expression: definition.query.to_expression(),
        mode: definition.query.mode,
        result_limit: definition.result_limit,
    };
    let text = serde_json::to_string_pretty(&template).map_err(|error| error.to_string())?;
    if text.len() > MAX_TEMPLATE_BYTES {
        return Err("Search templates must fit in 64 KiB.".into());
    }
    Ok(text)
}

pub(crate) fn import_template(text: &str, root: PathBuf) -> Result<Definition, String> {
    if text.len() > MAX_TEMPLATE_BYTES {
        return Err("Search templates must fit in 64 KiB.".into());
    }
    let template: SearchTemplate = serde_json::from_str(text).map_err(|error| error.to_string())?;
    if template.format != TEMPLATE_FORMAT || template.version != 1 {
        return Err("Unsupported search template format or version.".into());
    }
    let name = template.name.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err("Enter a template name without control characters.".into());
    }
    if template
        .result_limit
        .is_some_and(|limit| !(1..=crate::search::DEFAULT_RESULT_CAP).contains(&limit))
    {
        return Err("The template's result limit is out of range.".into());
    }
    let query =
        Query::parse(&template.expression, template.mode).map_err(|error| error.to_string())?;
    Ok(Definition {
        pinned: false,
        name: name.into(),
        root,
        query,
        result_limit: template.result_limit,
    })
}

/// An ordered set of saved searches, unique by name.
#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
pub struct SmartFolders {
    pub items: Vec<Definition>,
}

impl SmartFolders {
    /// Add `def`, replacing any existing entry with the same name (so
    /// re-saving a name updates it in place rather than duplicating).
    pub fn add(&mut self, def: Definition) {
        if let Some(slot) = self.items.iter_mut().find(|d| d.name == def.name) {
            let pinned = slot.pinned || def.pinned;
            *slot = Definition { pinned, ..def };
        } else {
            self.items.push(def);
        }
    }

    pub fn ordered(&self) -> impl Iterator<Item = &Definition> {
        self.items
            .iter()
            .filter(|item| item.pinned)
            .chain(self.items.iter().filter(|item| !item.pinned))
    }

    pub fn remove(&mut self, name: &str) {
        self.items.retain(|d| d.name != name);
    }

    /// Rename `old` to `new` (trimmed) in place, keeping its position.
    /// Refuses an empty name or one another saved search already uses, so a
    /// rename can never silently replace a different search.
    pub fn rename(&mut self, old: &str, new: &str) -> Result<(), RenameError> {
        let new = new.trim();
        if new.is_empty() {
            return Err(RenameError::Empty);
        }
        if new != old && self.items.iter().any(|d| d.name == new) {
            return Err(RenameError::Taken);
        }
        let slot = self
            .items
            .iter_mut()
            .find(|d| d.name == old)
            .ok_or(RenameError::Missing)?;
        new.clone_into(&mut slot.name);
        Ok(())
    }
}

/// Why [`SmartFolders::rename`] refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RenameError {
    Empty,
    Taken,
    Missing,
}

impl RenameError {
    pub const fn message(self) -> &'static str {
        match self {
            Self::Empty => "Enter a name for the saved search.",
            Self::Taken => "Another saved search already has that name.",
            Self::Missing => "That saved search no longer exists.",
        }
    }
}

fn store_path() -> PathBuf {
    crate::fs_util::config_dir().join("smart_folders.json")
}

/// Load the saved searches, or an empty set if absent/corrupt.
pub fn load() -> SmartFolders {
    load_from(&store_path())
}

fn load_from(path: &Path) -> SmartFolders {
    SmartFolders {
        items: crate::persistence::load_item_store(path, STORE_NAME),
    }
}

/// Save the searches atomically (temp file + rename). Returns `false` if
/// serialization or the atomic write failed, so the caller can surface it.
/// A store that loaded as empty/partial because it was unreadable is moved
/// aside before being replaced (see [`crate::persistence::save_item_store`]).
pub fn save(store: &SmartFolders) -> bool {
    save_to(&store_path(), store)
}

fn save_to(path: &Path, store: &SmartFolders) -> bool {
    crate::persistence::save_item_store(path, STORE_NAME, store)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::Predicate;
    use crate::selection_summary::Kind;

    fn def(name: &str, root: &str) -> Definition {
        Definition {
            pinned: false,
            result_limit: None,
            name: name.to_string(),
            root: PathBuf::from(root),
            query: Query {
                predicates: vec![Predicate::NameContains("x".into())],
                mode: crate::query::MatchMode::Exact,
            },
        }
    }

    #[test]
    fn add_replaces_same_name_no_dupes() {
        let mut s = SmartFolders::default();
        s.add(def("Logs", "/a"));
        s.add(def("Photos", "/b"));
        s.add(def("Logs", "/c")); // same name, new root -> replace in place
        assert_eq!(s.items.len(), 2);
        let logs = s.items.iter().find(|d| d.name == "Logs").unwrap();
        assert_eq!(logs.root, PathBuf::from("/c"));
        // Order is preserved (Logs stays first).
        assert_eq!(s.items[0].name, "Logs");
    }

    #[test]
    fn rename_keeps_position_and_refuses_collisions() {
        let mut s = SmartFolders::default();
        for name in ["a", "b", "c"] {
            s.add(def(name, "/r"));
        }
        assert_eq!(s.rename("a", "  z "), Ok(()));
        let names: Vec<&str> = s.items.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["z", "b", "c"]);
        assert_eq!(s.rename("z", "b"), Err(RenameError::Taken));
        assert_eq!(s.rename("z", "   "), Err(RenameError::Empty));
        assert_eq!(s.rename("gone", "y"), Err(RenameError::Missing));
        assert_eq!(s.rename("z", "z"), Ok(()));
        let names: Vec<&str> = s.items.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["z", "b", "c"]);
    }

    #[test]
    fn remove_drops_by_name() {
        let mut s = SmartFolders::default();
        s.add(def("Logs", "/a"));
        assert!(s.items.iter().any(|d| d.name == "Logs"));
        s.remove("Logs");
        assert!(s.items.is_empty());
    }

    #[test]
    fn round_trips_every_predicate_through_json() {
        for mode in crate::query::MatchMode::ALL {
            let d = Definition {
                pinned: false,
                result_limit: None,
                name: "Everything".into(),
                root: PathBuf::from("/root"),
                query: Query {
                    predicates: vec![
                        Predicate::NameContains("report".into()),
                        Predicate::PathContains("Finance/2026".into()),
                        Predicate::ContentContains("revenue".into()),
                        Predicate::Kind(Kind::Document),
                        Predicate::MinSize(1024),
                        Predicate::MaxSize(1 << 30),
                        Predicate::MaxAgeDays(30),
                        Predicate::MinAgeDays(365),
                    ],
                    mode,
                },
            };
            let json = serde_json::to_string(&d).unwrap();
            let back: Definition = serde_json::from_str(&json).unwrap();
            assert_eq!(d, back);
        }
    }

    #[test]
    fn save_preserves_a_partly_unreadable_store() {
        let temp = crate::testutil::TempDir::new();
        let mut stored = SmartFolders::default();
        stored.add(def("Logs", "/a"));
        let mut value = serde_json::to_value(&stored).unwrap();
        value["items"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({ "name": 7 }));
        let original = value.to_string();
        let path = temp.file("smart_folders.json", &original);

        let mut loaded = load_from(&path);
        assert_eq!(loaded, stored, "the valid search still loads");
        loaded.add(def("Photos", "/b"));
        assert!(save_to(&path, &loaded));
        assert_eq!(load_from(&path), loaded);

        let backup = std::fs::read_dir(temp.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|p| p.to_string_lossy().contains(".unreadable-"))
            .expect("original moved aside");
        assert_eq!(std::fs::read_to_string(backup).unwrap(), original);

        // A clean store is replaced in place without another backup.
        assert!(save_to(&path, &loaded));
        let backups = std::fs::read_dir(temp.path())
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".unreadable-")
            })
            .count();
        assert_eq!(backups, 1);
    }

    #[test]
    fn old_saved_search_defaults_to_exact_mode() {
        let definition = def("Legacy", "/root");
        let mut value = serde_json::to_value(&definition).unwrap();
        value
            .get_mut("query")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("mode");
        let back: Definition = serde_json::from_value(value).unwrap();
        assert_eq!(back.query.mode, crate::query::MatchMode::Exact);
    }
}

#[cfg(test)]
mod template_tests {
    use super::*;

    #[test]
    fn template_round_trips_query_and_limit_into_the_receiving_folder() {
        let definition = Definition {
            pinned: false,
            name: "Errors".into(),
            root: "/old/project".into(),
            query: Query::parse(
                "content:ERROR context-before:0 context-after:3",
                crate::query::MatchMode::Exact,
            )
            .unwrap(),
            result_limit: Some(30),
        };
        let text = export_template(&definition).unwrap();
        assert!(!text.contains("/old/project"));
        let imported = import_template(&text, "/new/project".into()).unwrap();
        assert_eq!(imported.root, Path::new("/new/project"));
        assert_eq!(imported.name, definition.name);
        assert_eq!(imported.query, definition.query);
        assert_eq!(imported.result_limit, definition.result_limit);

        for invalid in [
            text.replace("\"version\": 1", "\"version\": 2"),
            text.replace("context-after:3", "context-after:100"),
            text.replace("\"result_limit\": 30", "\"result_limit\": 0"),
            " ".repeat(MAX_TEMPLATE_BYTES + 1),
        ] {
            assert!(import_template(&invalid, "/new/project".into()).is_err());
        }
    }
}
