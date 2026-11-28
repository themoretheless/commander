use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::SelectionStats;
use crate::archive_tree::Tree;

const ROW_HEIGHT: f32 = 20.0;
const LARGEST_FILES_LIMIT: usize = 5;

struct BranchSummary {
    folder: PathBuf,
    stats: SelectionStats,
    truncated: bool,
    largest: Vec<(usize, u64, PathBuf)>,
}

pub(super) enum Action {
    Navigate(PathBuf),
    BrowseBranch(PathBuf),
    Select { folder: PathBuf, select: bool },
    SelectRows(Vec<usize>),
    RevealMember(usize),
    ExtractRows(Vec<usize>),
    Extract(PathBuf),
    TestBranch(PathBuf),
    CopyPath(String),
    ExportListing { folder: PathBuf, save: bool },
    Inspect(PathBuf),
}

fn branch_menu(
    response: &egui::Response,
    folder: &Path,
    destination: Option<&Path>,
    save_directory: Option<&Path>,
    can_test: bool,
    action: &mut Option<Action>,
) {
    response.context_menu(|ui| {
        if ui.button("Browse including subfolders").clicked() {
            *action = Some(Action::BrowseBranch(folder.to_owned()));
            ui.close();
        }
        if ui.button("Branch summary").clicked() {
            *action = Some(Action::Inspect(folder.to_owned()));
            ui.close();
        }
        let path_text = if folder.as_os_str().is_empty() { Some("/") } else { folder.to_str() };
        if ui.add_enabled(path_text.is_some(), egui::Button::new("Copy internal folder path"))
            .on_disabled_hover_text("This folder path cannot be represented as UTF-8")
            .clicked()
            && let Some(path_text) = path_text
        {
            *action = Some(Action::CopyPath(path_text.to_owned()));
            ui.close();
        }
        for (select, label) in [(true, "Select branch members"), (false, "Deselect branch members")] {
            if ui.button(label).on_hover_text("Apply to listed members in this folder and all subfolders, including filtered entries.").clicked() {
                *action = Some(Action::Select { folder: folder.to_owned(), select });
                ui.close();
            }
        }
        for (save, label) in [(false, "Copy branch listing"), (true, "Save branch listing")] {
            let tip = if save {
                save_directory.map_or_else(|| "An archive report is being saved".to_owned(),
                    |path| format!("Save this branch in the current listing format to {}", path.display()))
            } else {
                "Copy listed members in this branch in the current listing format".to_owned()
            };
            if ui.add_enabled(!save || save_directory.is_some(), egui::Button::new(label))
                .on_hover_text(tip).clicked()
            {
                *action = Some(Action::ExportListing { folder: folder.to_owned(), save });
                ui.close();
            }
        }
        let extract = ui.add_enabled(destination.is_some(), egui::Button::new("Extract branch"));
        if let Some(destination) = destination
            && extract.on_hover_text(format!(
                "Extract listed members in this folder and its subfolders into {}", destination.display()
            )).clicked()
        {
            *action = Some(Action::Extract(folder.to_owned()));
            ui.close();
        }
        if ui.add_enabled(can_test, egui::Button::new("Test branch"))
            .on_hover_text("Verify listed ZIP entries in this folder and its subfolders, including entries hidden by filters. No files are extracted.")
            .clicked()
        {
            *action = Some(Action::TestBranch(folder.to_owned()));
            ui.close();
        }
    });
}

#[derive(Default)]
pub(super) struct FolderSidebar {
    pub(super) open: bool,
    expanded: HashSet<usize>,
    current: Option<PathBuf>,
    rows: Option<Vec<(usize, usize)>>,
    summary: Option<BranchSummary>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_branch_largest_files_are_bounded_and_sorted() {
        let mut archive = super::super::tests::listing(&[
            "a/first", "a/second", "a/third", "a/fourth", "a/fifth", "a/sixth", "ab/other",
        ]);
        for (member, size) in archive.members.iter_mut().zip([6, 10, 10, 1, 9, 7, 100]) {
            member.size = size;
        }
        let mut sidebar = FolderSidebar::default();
        sidebar.inspect_branch(&archive, "a".into());
        assert_eq!(
            sidebar.summary.unwrap().largest,
            [
                (1, 10, "a/second".into()),
                (2, 10, "a/third".into()),
                (4, 9, "a/fifth".into()),
                (5, 7, "a/sixth".into()),
                (0, 6, "a/first".into()),
            ]
        );
    }

    #[test]
    fn archive_branch_summary_counts_only_records_in_the_branch() {
        let mut archive = super::super::tests::listing(&["a/deep/file", "a/link", "ab/other"]);
        archive.members[0].size = 400;
        archive.members[0].compressed_size = 40;
        archive.members[1].is_symlink = true;
        archive.truncated = true;
        let mut sidebar = FolderSidebar::default();
        sidebar.inspect_branch(&archive, "a".into());
        let BranchSummary {
            folder: path,
            stats,
            truncated: partial,
            largest,
        } = sidebar.summary.unwrap();
        assert_eq!(path, Path::new("a"));
        assert_eq!(
            (stats.files, stats.links, stats.unpacked, stats.packed),
            (1, 1, 400, Some(40))
        );
        assert!(partial);
        assert_eq!(largest, [(0, 400, "a/deep/file".into())]);
    }

    #[test]
    fn recursive_disclosure_only_changes_the_target_branch() {
        let archive = super::super::tests::listing(&["a/deep/nested/file", "b/inside/file"]);
        let tree = Tree::build(&archive.members, || false).unwrap();
        let mut sidebar = FolderSidebar::default();
        let row = |path: &str| {
            tree.directories
                .iter()
                .position(|member| member.path == Path::new(path))
                .unwrap()
        };
        sidebar.set_branch_expanded(&tree, row("b"), true);
        sidebar.set_branch_expanded(&tree, row("a"), true);
        assert_eq!(
            sidebar.current_row(&tree, Path::new("a/deep/nested")),
            Some(2)
        );
        sidebar.set_branch_expanded(&tree, row("a"), false);
        assert!(!sidebar.expanded.contains(&row("a/deep")));
        assert_eq!(sidebar.current_row(&tree, Path::new("a/deep/nested")), None);
        assert_eq!(sidebar.current_row(&tree, Path::new("b/inside")), Some(2));
    }

    #[test]
    fn sidebar_reveals_current_branch_and_preserves_other_expansions() {
        let archive =
            super::super::tests::listing(&["a/deep/file", "a/other/file", "b/inside/file"]);
        let tree = Tree::build(&archive.members, || false).unwrap();
        let mut sidebar = FolderSidebar::default();
        let paths = |sidebar: &mut FolderSidebar| {
            sidebar
                .rows(&tree)
                .iter()
                .map(|&(index, depth)| (tree.directories[index].path.clone(), depth))
                .collect::<Vec<_>>()
        };
        assert_eq!(paths(&mut sidebar), [("a".into(), 0), ("b".into(), 0)]);
        sidebar.reveal_ancestors(&tree, Some(Path::new("a/deep")));
        assert_eq!(
            paths(&mut sidebar),
            [
                ("a".into(), 0),
                ("a/deep".into(), 1),
                ("a/other".into(), 1),
                ("b".into(), 0)
            ]
        );
        assert!(sidebar.reveal_ancestors(&tree, Some(Path::new("b/inside"))));
        assert_eq!(sidebar.current_row(&tree, Path::new("b/inside")), Some(4));
        assert!(!sidebar.reveal_ancestors(&tree, Some(Path::new("b/inside"))));
        assert_eq!(sidebar.current_row(&tree, Path::new("")), None);
        assert_eq!(paths(&mut sidebar).last(), Some(&("b/inside".into(), 1)));
        assert_eq!(paths(&mut sidebar).len(), 5);
        sidebar.set_all_expanded(&tree, false);
        assert_eq!(paths(&mut sidebar), [("a".into(), 0), ("b".into(), 0)]);
        assert_eq!(sidebar.current.as_deref(), Some(Path::new("b/inside")));
        sidebar.set_all_expanded(&tree, true);
        assert_eq!(paths(&mut sidebar).len(), tree.directories.len());
        assert_eq!(sidebar.current_row(&tree, Path::new("b/inside")), Some(4));
    }
}

impl FolderSidebar {
    pub(super) fn inspect_branch(
        &mut self,
        listing: &crate::archive::ArchiveListing,
        folder: PathBuf,
    ) {
        let mut largest: Vec<(usize, u64, &Path)> = Vec::with_capacity(LARGEST_FILES_LIMIT + 1);
        let stats = SelectionStats::from_members(
            listing.kind,
            listing
                .members
                .iter()
                .enumerate()
                .filter(|(_, member)| member.path.starts_with(&folder))
                .map(|(row, member)| {
                    if member.is_regular && !member.is_dir && !member.is_symlink {
                        let index = largest.partition_point(|(_, size, _)| *size >= member.size);
                        if index < LARGEST_FILES_LIMIT {
                            largest.insert(index, (row, member.size, &member.path));
                            largest.truncate(LARGEST_FILES_LIMIT);
                        }
                    }
                    member
                }),
        );
        self.summary = Some(BranchSummary {
            folder,
            stats,
            truncated: listing.truncated,
            largest: largest
                .into_iter()
                .map(|(row, size, path)| (row, size, path.to_owned()))
                .collect(),
        });
    }

    fn set_branch_expanded(&mut self, tree: &Tree, root: usize, expand: bool) {
        let mut pending = vec![root];
        while let Some(index) = pending.pop() {
            let children = tree.children(&tree.directories[index].path);
            if children.is_empty() {
                continue;
            }
            if expand {
                self.expanded.insert(index);
            } else {
                self.expanded.remove(&index);
            }
            pending.extend_from_slice(children);
        }
        self.rows = None;
    }

    fn set_all_expanded(&mut self, tree: &Tree, expanded: bool) {
        self.expanded.clear();
        if expanded {
            self.expanded
                .extend(
                    tree.directories
                        .iter()
                        .enumerate()
                        .filter_map(|(index, folder)| {
                            (!tree.children(&folder.path).is_empty()).then_some(index)
                        }),
                );
        }
        self.rows = None;
    }

    fn reveal_ancestors(&mut self, tree: &Tree, folder: Option<&Path>) -> bool {
        if self.current.as_deref() == folder {
            return false;
        }
        self.current = folder.map(Path::to_owned);
        if let Some(folder) = folder {
            for parent in folder.ancestors().skip(1) {
                if let Ok(index) = tree
                    .directories
                    .binary_search_by(|entry| entry.path.as_path().cmp(parent))
                {
                    self.expanded.insert(index);
                }
            }
            self.rows = None;
        }
        true
    }

    fn rows(&mut self, tree: &Tree) -> &[(usize, usize)] {
        self.rows.get_or_insert_with(|| {
            fn visit(
                tree: &Tree,
                folder: &Path,
                expanded: &HashSet<usize>,
                rows: &mut Vec<(usize, usize)>,
                depth: usize,
            ) {
                for &index in tree.children(folder) {
                    rows.push((index, depth));
                    if expanded.contains(&index) {
                        visit(
                            tree,
                            &tree.directories[index].path,
                            expanded,
                            rows,
                            depth + 1,
                        );
                    }
                }
            }
            let mut rows = Vec::new();
            visit(tree, Path::new(""), &self.expanded, &mut rows, 0);
            rows
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        tree: &Tree,
        current: Option<&Path>,
        width: f32,
        height: f32,
        destination: Option<&Path>,
        save_directory: Option<&Path>,
        can_test: bool,
    ) -> Option<Action> {
        let reveal = self.reveal_ancestors(tree, current);
        ui.set_width(width);
        let root = ui.selectable_label(current == Some(Path::new("")), "Archive root");
        let mut target = root.clicked().then(|| Action::Navigate(PathBuf::new()));
        branch_menu(
            &root,
            Path::new(""),
            destination,
            save_directory,
            can_test,
            &mut target,
        );
        let expand_all = ui
            .menu_button("Tree options", |ui| {
                for (expand, label) in [(true, "Expand all"), (false, "Collapse all")] {
                    if ui.button(label).clicked() {
                        ui.close();
                        return Some(expand);
                    }
                }
                None
            })
            .inner
            .flatten();
        if let Some(expanded) = expand_all {
            self.set_all_expanded(tree, expanded);
        }
        if let Some(BranchSummary {
            folder,
            stats,
            truncated,
            largest,
        }) = &self.summary
        {
            let name = if folder.as_os_str().is_empty() {
                "/".into()
            } else {
                folder.display().to_string()
            };
            ui.add(egui::Label::new(&name).truncate())
                .on_hover_text(name);
            ui.small(format!(
                "{} files · {} directory entries",
                stats.files, stats.folders
            ));
            ui.small(format!(
                "{} links · {} other entries",
                stats.links, stats.other
            ));
            ui.small(format!("{} unpacked bytes", stats.unpacked));
            if let Some(packed) = stats.packed {
                ui.small(format!("{packed} packed bytes"));
            }
            if *truncated {
                ui.small("Partial listing");
            }
            if !largest.is_empty() {
                ui.collapsing("Largest files", |ui| {
                    let extract = ui.add_enabled(
                        destination.is_some(),
                        egui::Button::new("Extract largest files").small(),
                    );
                    if let Some(destination) = destination
                        && extract
                            .on_hover_text(format!(
                                "Extract the {} files listed below into {}",
                                largest.len(),
                                destination.display()
                            ))
                            .clicked()
                    {
                        target = Some(Action::ExtractRows(
                            largest.iter().map(|(row, _, _)| *row).collect(),
                        ));
                    }
                    if ui
                        .small_button("Select largest files")
                        .on_hover_text("Add these files to the archive selection")
                        .clicked()
                    {
                        target = Some(Action::SelectRows(
                            largest.iter().map(|(row, _, _)| *row).collect(),
                        ));
                    }
                    for (row, size, path) in largest {
                        let name = path
                            .file_name()
                            .unwrap_or(path.as_os_str())
                            .to_string_lossy();
                        let label = format!("{} · {name}", crate::panel::format_size(*size));
                        let response = ui
                            .add(egui::Button::new(label).small().truncate())
                            .on_hover_text(format!(
                                "{}\n{size} declared unpacked bytes",
                                path.display()
                            ));
                        if response.clicked() {
                            target = Some(Action::SelectRows(vec![*row]));
                        }
                        response.context_menu(|ui| {
                            if ui.button("Show in folder").clicked() {
                                target = Some(Action::RevealMember(*row));
                                ui.close();
                            }
                            let extract = ui.add_enabled(
                                destination.is_some(),
                                egui::Button::new("Extract this file"),
                            );
                            if let Some(destination) = destination
                                && extract
                                    .on_hover_text(format!(
                                        "Extract into {}",
                                        destination.display()
                                    ))
                                    .clicked()
                            {
                                target = Some(Action::ExtractRows(vec![*row]));
                                ui.close();
                            }
                        });
                    }
                });
            }
            if ui.small_button("Close summary").clicked() {
                self.summary = None;
            }
        }
        let mut toggle = None;
        let mut branch_change = None;
        let current_row = if reveal || expand_all == Some(true) {
            current.and_then(|path| self.current_row(tree, path))
        } else {
            None
        };
        self.rows(tree);
        let rows = self.rows.as_deref().unwrap_or_default();
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt("archive-folder-sidebar")
            .max_height(height)
            .auto_shrink([false, false]);
        if let Some(row) = current_row {
            let stride = ROW_HEIGHT + ui.spacing().item_spacing.y;
            scroll = scroll.vertical_scroll_offset((row as f32 * stride - height * 0.5).max(0.0));
        } else if expand_all == Some(false) {
            scroll = scroll.vertical_scroll_offset(0.0);
        }
        scroll.show_rows(ui, ROW_HEIGHT, rows.len(), |ui, range| {
            for &(index, depth) in &rows[range] {
                let path = &tree.directories[index].path;
                let name = path
                    .file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy();
                ui.push_id(index, |ui| {
                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width(), ROW_HEIGHT),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.add_space((depth as f32 * 10.0).min(width * 0.30));
                            if tree.children(path).is_empty() {
                                ui.add_space(20.0);
                            } else {
                                let expanded = self.expanded.contains(&index);
                                let (symbol, tip) = if expanded {
                                    ("▾", "Collapse folder. Shift-click to collapse the branch.")
                                } else {
                                    ("▸", "Expand folder. Shift-click to expand the branch.")
                                };
                                let disclosure = ui.small_button(symbol).on_hover_text(tip);
                                if disclosure.clicked() {
                                    if ui.input(|input| input.modifiers.shift) {
                                        branch_change = Some((index, !expanded));
                                    } else {
                                        toggle = Some(index);
                                    }
                                }
                            }
                            let response = ui
                                .add(
                                    egui::Button::new(name)
                                        .small()
                                        .truncate()
                                        .selected(current == Some(path.as_path())),
                                )
                                .on_hover_text(format!(
                                    "{}\nRight-click for selection actions",
                                    path.display()
                                ));
                            if response.clicked() {
                                target = Some(Action::Navigate(path.clone()));
                            }
                            branch_menu(
                                &response,
                                path,
                                destination,
                                save_directory,
                                can_test,
                                &mut target,
                            );
                        },
                    );
                });
            }
        });
        if let Some(index) = toggle {
            if !self.expanded.remove(&index) {
                self.expanded.insert(index);
            }
            self.rows = None;
        }
        if let Some((index, expand)) = branch_change {
            self.set_branch_expanded(tree, index, expand);
        }
        target
    }

    fn current_row(&mut self, tree: &Tree, folder: &Path) -> Option<usize> {
        let index = tree
            .directories
            .binary_search_by(|entry| entry.path.as_path().cmp(folder))
            .ok()?;
        self.rows(tree).iter().position(|&(row, _)| row == index)
    }
}
