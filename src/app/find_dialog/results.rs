//! The virtualized result list with per-row actions and context menus.

use super::*;

pub(super) enum DeselectResults {
    Name(std::ffi::OsString),
    Stem(std::ffi::OsString),
    Extension(String),
    Folder(PathBuf),
}

pub(super) enum ResultTabLayout {
    PerResult,
    ByFolder,
}

#[derive(Clone, Copy)]
pub(super) enum GroupSelectionEdit {
    Add,
    Remove,
    Invert,
}

fn group_summary_tooltip(
    ui: &mut egui::Ui,
    label: &str,
    state: &FindState,
    matches: impl Fn(&crate::search::SearchHit) -> bool,
) {
    let summary = state.visible_result_group_summary(matches);
    let size = |bytes| u64::try_from(bytes).map_or_else(|_| format!("{bytes} B"), format_size);
    ui.strong(crate::display_name::visible_controls(label));
    ui.label(format!(
        "Files: {}   Folders: {}",
        summary.files, summary.folders
    ));
    ui.label(format!("Total file size: {}", size(summary.file_bytes)));
    if summary.unknown_allocation < summary.files {
        ui.label(format!(
            "Known allocated size: {}",
            size(summary.allocated_bytes)
        ));
    }
    if summary.unknown_allocation != 0 {
        ui.label(format!(
            "Allocation unavailable for {} files",
            summary.unknown_allocation
        ));
    }
}

fn copy_group_menu(
    ui: &mut egui::Ui,
    state: &FindState,
    clock: SystemTime,
    actions: &mut ResultActions,
    matches: impl Fn(&crate::search::SearchHit) -> bool,
) -> bool {
    for (label, format, urls) in [
        ("Copy group paths", FindCopyFormat::Paths, false),
        ("Copy group file URLs", FindCopyFormat::FileUrls, true),
    ] {
        if ui.button(label).clicked() {
            actions.copy_result_paths = state
                .group_paths_clipboard(clock, urls, &matches)
                .map(|(text, count)| (text, count, format));
            return true;
        }
    }
    false
}

fn matched_text_menu(ui: &mut egui::Ui, text: &str, actions: &mut ResultActions) -> bool {
    if ui.button("Copy matched text").clicked() {
        actions.copy_result_paths = Some((text.to_owned(), 1, FindCopyFormat::MatchText));
        return true;
    }
    for (label, exclude) in [
        ("Require this exact matched text", false),
        ("Exclude files with this exact text", true),
    ] {
        if ui.button(label).clicked() {
            actions.add_condition = Some(super::state::matched_text_condition(text, exclude));
            return true;
        }
    }
    false
}

fn result_group_menu(
    heading: &egui::Response,
    side: ActivePanel,
    actions: &mut ResultActions,
    state: &FindState,
    clock: SystemTime,
    key: Option<&crate::search_order::GroupKey<'_>>,
    matches: impl Fn(&crate::search::SearchHit) -> bool,
) {
    use crate::search_order::GroupKey;

    heading.context_menu(|ui| {
        if let Some(GroupKey::MatchedText(text)) = key {
            if matched_text_menu(ui, text, actions) {
                ui.close();
                ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                return;
            }
            ui.separator();
        }
        let archive_group = match key {
            Some(GroupKey::Archive(path)) => Some((*path, None)),
            Some(GroupKey::ArchiveFolder(path, folder)) => Some((*path, Some(*folder))),
            _ => None,
        };
        if let Some((path, folder)) = archive_group {
            if folder.is_some()
                && ui
                    .button("Open archive folder and select matches")
                    .clicked()
            {
                let selection = state
                    .visible_result_locations_where(&matches)
                    .into_iter()
                    .filter_map(|location| match location {
                        crate::search::SearchLocation::ArchiveMember { member, index, .. } => {
                            Some((index, member))
                        }
                        _ => None,
                    })
                    .collect();
                actions.browse_archive = Some((
                    path.to_path_buf(),
                    InitialArchiveView::FolderMatches(selection),
                ));
                ui.close();
            }
            if ui.button("Browse archive").clicked() {
                actions.browse_archive = Some((path.to_path_buf(), InitialArchiveView::All));
                ui.close();
            }
            if folder.is_none() && ui.button("Browse archive and select matches").clicked() {
                let selection = state.matching_archive_members(path);
                actions.browse_archive =
                    Some((path.to_path_buf(), InitialArchiveView::Matches(selection)));
                ui.close();
            }
            ui.separator();
        }
        for (label, edit) in [
            ("Add group to selection", GroupSelectionEdit::Add),
            ("Deselect group", GroupSelectionEdit::Remove),
            ("Invert group selection", GroupSelectionEdit::Invert),
        ] {
            if ui.button(label).clicked() {
                actions.edit_group_selection =
                    Some((state.visible_result_locations_where(&matches), edit));
                ui.close();
                ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
            }
        }
        for (label, keep_only) in [
            ("Hide group from results", false),
            ("Keep only this group", true),
        ] {
            if ui.button(label).clicked() {
                actions.hide_group_results =
                    Some(state.visible_result_locations_where(|hit| matches(hit) != keep_only));
                ui.close();
                ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
            }
        }
        ui.separator();
        for (label, destination) in [
            ("Reveal visible group by folder", side),
            ("Reveal visible group in opposite pane", side.other()),
        ] {
            if ui.button(label).clicked() {
                actions.open_selected_tabs = Some((
                    destination,
                    state.visible_result_targets_where(clock, &matches),
                    ResultTabLayout::ByFolder,
                ));
                ui.close();
                ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
            }
        }
        ui.separator();
        if copy_group_menu(ui, state, clock, actions, &matches) {
            ui.close();
            ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
        }
    });
}

pub(super) fn can_preview_match(hit: &crate::search::SearchHit) -> bool {
    let crate::search::SearchLocation::Native(path) = &hit.location else {
        return false;
    };
    !hit.entry.is_dir
        && !crate::rtf_preview::supported(path)
        && !crate::fictionbook_preview::supported(path)
        && !crate::office_preview::supported(path)
}

pub(super) fn preview_match_controls(
    ui: &mut egui::Ui,
    hit: &crate::search::SearchHit,
) -> Option<(crate::panel::PreviewIdentity, usize)> {
    if !can_preview_match(hit) {
        return None;
    }
    let position = hit
        .explanation
        .components
        .iter()
        .find_map(|component| component.position)?;
    let multiline = position.end_line > position.line;
    let start = ui.button(if multiline {
        "Preview at match start"
    } else {
        "Preview at matching line"
    });
    if start.clicked() {
        return Some((
            crate::panel::PreviewIdentity::from_entry(&hit.entry),
            position.line,
        ));
    }
    if multiline && ui.button("Preview at match end").clicked() {
        return Some((
            crate::panel::PreviewIdentity::from_entry(&hit.entry),
            position.end_line,
        ));
    }
    None
}

/// What the user asked for in the query field, result toolbar and list; applied after the frame.
#[derive(Clone, Copy)]
pub(super) enum ResultOwnership {
    Owner(u64),
    Group(u64),
}

#[derive(Default)]
pub(super) struct ResultActions {
    pub(super) search_folder: Option<PathBuf>,
    pub(super) exclude_folder: Option<PathBuf>,
    pub(super) search_selected_names: Option<bool>,
    pub(super) search_selected_paths: Option<bool>,
    pub(super) preview_match: Option<(crate::panel::PreviewIdentity, usize)>,
    pub(super) add_condition: Option<crate::query::Predicate>,
    pub(super) keep_extension: Option<String>,
    pub(super) reveal: Option<PathBuf>,
    pub(super) open_path: Option<PathBuf>,
    pub(super) browse_archive: Option<(PathBuf, InitialArchiveView)>,
    pub(super) open_folder_tab: Option<(crate::workspace::ActivePanel, PathBuf)>,
    pub(super) open_tab: Option<(crate::workspace::ActivePanel, PathBuf)>,
    pub(super) open_selected_folders: Option<(crate::workspace::ActivePanel, Vec<PathBuf>)>,
    pub(super) open_selected_tabs: Option<(ActivePanel, Vec<PathBuf>, ResultTabLayout)>,
    pub(super) copy_archive_path: Option<(String, &'static str)>,
    pub(super) copy_missing_result_paths: Option<String>,
    pub(super) copy_result_paths: Option<(String, usize, FindCopyFormat)>,
    pub(super) copy_group_summary: Option<Result<(String, usize), &'static str>>,
    pub(super) explanation_change: Option<Option<ExplainKey>>,
    pub(super) hide_result: Option<crate::search::SearchLocation>,
    pub(super) hide_folder_results: Option<PathBuf>,
    pub(super) hide_group_results: Option<Vec<crate::search::SearchLocation>>,
    pub(super) hide_selected_results: bool,
    pub(super) select_result: Option<(crate::search::SearchLocation, bool)>,
    pub(super) deselect_results: Option<DeselectResults>,
    pub(super) edit_group_selection:
        Option<(Vec<crate::search::SearchLocation>, GroupSelectionEdit)>,
    pub(super) select_name_results: Option<std::ffi::OsString>,
    pub(super) select_stem_results: Option<std::ffi::OsString>,
    pub(super) select_extension_results: Option<String>,
    pub(super) select_ownership_results: Option<ResultOwnership>,
    pub(super) add_extension_results: Option<String>,
    pub(super) add_folder_results: Option<PathBuf>,
    pub(super) select_folder_results: Option<PathBuf>,
    pub(super) context_select_only: Option<crate::search::SearchLocation>,
}

pub(super) fn results_ui(
    ui: &mut egui::Ui,
    state: &mut FindState,
    t: crate::theme::ThemeColors,
    clock: SystemTime,
    tab_side: crate::workspace::ActivePanel,
    actions: &mut ResultActions,
) {
    let indices = state.visible_result_order(clock);
    #[cfg(feature = "visual-qa")]
    ui.ctx()
        .data_mut(|d| d.insert_temp(egui::Id::new("find-rendered-order"), indices.clone()));
    let (group, pivot) = state
        .result_group
        .resolve(state.time_pivot, state.result_sort.field);
    let custom_group = group != crate::search_order::Group::None;
    let row_height = result_row_height(custom_group || pivot != crate::search::TimePivot::None);
    let root = state.result_root().to_path_buf();
    let open_explanation = state.explanation_open.clone();
    state.highlighted_result = state.highlighted_result.filter(|&row| row < indices.len());
    let mut results_scroll = egui::ScrollArea::vertical()
        .id_salt("search-results")
        .auto_shrink([false, false])
        .max_height((ui.available_height() - 90.0).max(140.0));
    if state.highlight_scroll_pending {
        let offset = state.highlighted_result.unwrap_or(0) as f32 * row_height;
        results_scroll = results_scroll.vertical_scroll_offset(offset);
        state.highlight_scroll_pending = false;
    }
    results_scroll.show_rows(ui, row_height, indices.len(), |ui, rows| {
        for row in rows {
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), row_height),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_min_height(row_height);
                    let index = indices[row];
                    let hit = &state.results[index];
                    let key = explain_key(hit);
                    let path = hit.reveal_path().to_path_buf();
                    let relative = hit.relative_to(&root).display().to_string();
                    let relative=match crate::display_name::visible_controls(&relative) {
                        std::borrow::Cow::Borrowed(_)=>relative,
                        std::borrow::Cow::Owned(visible)=>visible,
                    };
                    let size = if hit.entry.is_dir {
                        String::new()
                    } else {
                        format_size(hit.entry.size)
                    };
                    let explanation = hit.explanation.summary();
                    if custom_group {
                        let key = group.key(hit);
                        let starts_group = row == 0
                            || group.key(&state.results[indices[row - 1]]) != key;
                        if starts_group {
                            let label = key.label();
                            let heading_text = if group == crate::search_order::Group::MatchedText {
                                crate::display_name::truncate_path(&label, 160)
                            } else {
                                crate::display_name::visible_controls(&label)
                            };
                            let heading = ui.add(egui::Label::new(egui::RichText::new(
                                heading_text.as_ref()
                            ).size(10.0).strong().color(t.text_muted)).truncate().sense(Sense::click()))
                            .on_hover_ui(|ui| group_summary_tooltip(ui, heading_text.as_ref(), state, |hit| group.key(hit) == key));
                            if group == crate::search_order::Group::Folder
                                && let Some((_, folder)) = crate::search_order::containing_folder(hit)
                            {
                                heading.context_menu(|ui| {
                                    let changed = if ui.button("Add folder results to selection").clicked() {
                                        actions.add_folder_results = Some(folder.to_path_buf());
                                        true
                                    } else if ui.button("Deselect results in this folder").clicked() {
                                        actions.deselect_results = Some(DeselectResults::Folder(folder.to_path_buf()));
                                        true
                                    } else if ui.button("Invert group selection").clicked() {
                                        actions.edit_group_selection = Some((
                                            state.visible_result_locations_where(|hit| group.key(hit) == key),
                                            GroupSelectionEdit::Invert,
                                        ));
                                        true
                                    } else if ui.button("Open folder in background tab").clicked() {
                                        actions.open_folder_tab = Some((tab_side, folder.to_path_buf()));
                                        true
                                    } else if ui.button("Open folder in opposite pane").clicked() {
                                        actions.open_folder_tab = Some((tab_side.other(), folder.to_path_buf()));
                                        true
                                    } else if ui.button("Reveal visible results in this folder").clicked() {
                                        actions.open_selected_tabs = Some((
                                            tab_side,
                                            state.visible_result_group_targets(group, &key, clock),
                                            ResultTabLayout::ByFolder,
                                        ));
                                        true
                                    } else if ui.button("Search again in this folder").clicked() {
                                        actions.search_folder = Some(folder.to_path_buf());
                                        true
                                    } else if state.result_folder_exclusion(folder).is_some()
                                        && ui.button("Exclude this folder from search").clicked()
                                    {
                                        actions.exclude_folder = Some(folder.to_path_buf());
                                        true
                                    } else if ui.button("Copy folder path").clicked() {
                                        actions.copy_result_paths = Some((
                                            crate::clipboard::format(
                                                &[folder.to_path_buf()],
                                                crate::clipboard::PathStyle::FullPath,
                                                None,
                                            ),
                                            1,
                                            FindCopyFormat::ParentFolders,
                                        ));
                                        true
                                    } else if ui.button("Hide results in this folder").clicked() {
                                        actions.hide_folder_results = Some(folder.to_path_buf());
                                        true
                                    } else if ui.button("Keep only this group").clicked() {
                                        actions.hide_group_results = Some(state.visible_result_locations_where(|hit| group.key(hit) != key));
                                        true
                                    } else {
                                        copy_group_menu(ui, state, clock, actions, |hit| group.key(hit) == key)
                                    };
                                    if changed {
                                        ui.close();
                                        ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                    }
                                });
                            } else if matches!(&key, crate::search_order::GroupKey::Extension(_) | crate::search_order::GroupKey::NoExtension) {
                                heading.context_menu(|ui| {
                                    let changed = if ui.button("Add group to selection").clicked() {
                                        actions.add_extension_results = Some(hit.entry.extension.clone());
                                        true
                                    } else if ui.button("Deselect group").clicked() {
                                        actions.deselect_results = Some(DeselectResults::Extension(hit.entry.extension.clone()));
                                        true
                                    } else if ui.button("Invert group selection").clicked() {
                                        actions.edit_group_selection = Some((
                                            state.visible_result_locations_where(|hit| group.key(hit) == key),
                                            GroupSelectionEdit::Invert,
                                        ));
                                        true
                                    } else if ui.button("Reveal visible group by folder").clicked() {
                                        actions.open_selected_tabs = Some((
                                            tab_side,
                                            state.visible_result_group_targets(group, &key, clock),
                                            ResultTabLayout::ByFolder,
                                        ));
                                        true
                                    } else if ui.button("Hide group from results").clicked() {
                                        actions.hide_group_results = Some(state.visible_result_locations_where(|hit| group.key(hit) == key));
                                        true
                                    } else if ui.button("Keep only this group").clicked() {
                                        actions.hide_group_results = Some(state.visible_result_locations_where(|hit| group.key(hit) != key));
                                        true
                                    } else if !hit.entry.extension.contains(['\r', '\n'])
                                        && ui.button("Search only this extension group").clicked()
                                    {
                                        actions.keep_extension = Some(hit.entry.extension.clone());
                                        true
                                    } else if let Some(exclusion) = FindState::result_extension_exclusion(&hit.entry)
                                        && ui.button("Exclude this extension group from search").clicked()
                                    {
                                        actions.add_condition = Some(exclusion);
                                        true
                                    } else {
                                        copy_group_menu(ui, state, clock, actions, |hit| group.key(hit) == key)
                                    };
                                    if changed {
                                        ui.close();
                                        ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor")));
                                    }
                                });
                            } else {
                                result_group_menu(&heading, tab_side, actions, state, clock, Some(&key), |hit| {
                                    group.key(hit) == key
                                });
                            }
                        } else {
                            ui.add_space(12.0);
                        }
                    } else if pivot != crate::search::TimePivot::None {
                        let bucket = crate::search::time_bucket(hit, pivot, clock);
                        let previous = row.checked_sub(1).map(|prior_row| {
                            crate::search::time_bucket(
                                &state.results[indices[prior_row]],
                                pivot,
                                clock,
                            )
                        });
                        if previous != Some(bucket) {
                            let heading = ui.add(egui::Label::new(
                                egui::RichText::new(bucket.label())
                                    .size(10.0)
                                    .strong()
                                    .color(t.text_muted),
                            ).sense(Sense::click())).on_hover_ui(|ui| {
                                group_summary_tooltip(ui, bucket.label(), state, |hit| {
                                    crate::search::time_bucket(hit, pivot, clock) == bucket
                                });
                            });
                            result_group_menu(&heading, tab_side, actions, state, clock, None, |hit| {
                                crate::search::time_bucket(hit, pivot, clock) == bucket
                            });
                        } else {
                            ui.add_space(12.0);
                        }
                    } else {
                        ui.add_space(4.0);
                    }
                    ui.horizontal(|ui| {
                        let mut selected = state.selected_results.contains(&hit.location);
                        let checkbox = ui.checkbox(&mut selected, "").on_hover_text("Select result for Copy selected; Shift-click adds a visible range");
                        checkbox.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, selected, format!("Select result: {relative}")));
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("find-select-result", relative.as_str())), checkbox.rect));
                        if checkbox.changed() {
                            actions.select_result = Some((hit.location.clone(), ui.input(|input| input.modifiers.shift)));
                        }
                        let folder = crate::search_order::containing_folder(hit);
                        let show_folder = state.result_folders_visible();
                        let folder_width = if show_folder {
                            ((ui.available_width() - 190.0) * 0.3).clamp(0.0, 160.0)
                        } else {
                            0.0
                        };
                        let folder_space = if folder_width >= 60.0 {
                            folder_width + ui.spacing().item_spacing.x
                        } else {
                            0.0
                        };
                        let response = ui
                            .add_sized(
                                [(ui.available_width() - 190.0 - folder_space).max(0.0), 22.0],
                                egui::Label::new(
                                    egui::RichText::new(&relative)
                                        .size(12.0)
                                        .color(t.text_secondary)
                                        .background_color(
                                            if state.highlighted_result == Some(row) || state.selected_results.contains(&hit.location)
                                            {
                                                ui.visuals().selection.bg_fill
                                            } else {
                                                egui::Color32::TRANSPARENT
                                            },
                                        ),
                                )
                                .truncate()
                                .sense(Sense::click()),
                            )
                            .on_hover_ui(|ui| {
                                ui.label(&relative);
                                if show_folder && let Some((_, path)) = folder {
                                    ui.label(format!("Containing folder: {}", path.display()));
                                }
                                ui.label("Click to reveal, double-click to open. Cmd-click toggles selection. Shift-click adds a range.");
                            });
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("find-result-row", relative.as_str())), response.rect));
                        response.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::WidgetType::Button,
                                true,
                                format!("Reveal {relative}"),
                            )
                        });
                        if response.secondary_clicked() && !state.selected_results.contains(&hit.location) {
                            actions.context_select_only = Some(hit.location.clone());
                        }
                        response.context_menu(|ui| {
                            let mut menu_action = false;
                            if let crate::search::SearchLocation::ArchiveMember { archive, member, index } = &hit.location {
                                if ui.button("Browse containing archive").clicked() {
                                    actions.browse_archive = Some((archive.clone(), InitialArchiveView::All));
                                    ui.close();
                                    menu_action = true;
                                }
                                for (label, view) in [
                                    ("Browse archive and select this member", InitialArchiveView::Matches(vec![(*index, member.clone())])),
                                    ("Show in archive folder", InitialArchiveView::FolderMatches(vec![(*index, member.clone())])),
                                ] {
                                    if ui.button(label).clicked() {
                                        actions.browse_archive = Some((archive.clone(), view));
                                        ui.close();
                                        menu_action = true;
                                    }
                                }
                                for (label, description, path) in [
                                    ("Copy internal archive path", "internal archive path", member),
                                    ("Copy containing archive path", "containing archive path", archive),
                                ] {
                                    let text = path.to_str();
                                    if ui.add_enabled(text.is_some(), egui::Button::new(label))
                                        .on_disabled_hover_text("This path cannot be represented as UTF-8.")
                                        .clicked()
                                        && let Some(text) = text
                                    {
                                        actions.copy_archive_path = Some((text.to_owned(), description));
                                        ui.close();
                                        menu_action = true;
                                    }
                                }
                            }
                            if let Some((mut identity, line)) = preview_match_controls(ui, hit) {
                                identity.search_read_options = state.applied_preview_read_options();
                                actions.preview_match = Some((identity, line));
                                ui.close();
                                menu_action = true;
                            }
                            if ui.button("Reveal in panel").clicked() { actions.reveal = Some(path.clone()); ui.close(); menu_action = true; }
                            if ui.add_enabled(!hit.entry.is_dir, egui::Button::new("Open file")).clicked() { actions.open_path = Some(path.clone()); ui.close(); menu_action = true; }
                            if ui.button("Open background tab").clicked() { actions.open_tab = Some((tab_side, path.clone())); ui.close(); menu_action = true; }
                            for (label, side, layout) in [
                                ("Open selected tabs", tab_side, ResultTabLayout::PerResult),
                                ("Open selected tabs in opposite pane", tab_side.other(), ResultTabLayout::PerResult),
                                ("Reveal selected by folder", tab_side, ResultTabLayout::ByFolder),
                                ("Reveal selected by folder in opposite pane", tab_side.other(), ResultTabLayout::ByFolder),
                            ] {
                                if ui.button(label).clicked() {
                                    let targets = if state.selected_results.contains(&hit.location) {
                                        state.selected_result_tab_targets(clock)
                                    } else {
                                        vec![path.clone()]
                                    };
                                    actions.open_selected_tabs = Some((side, targets, layout));
                                    ui.close();
                                    menu_action = true;
                                }
                            }
                            ui.separator();
                            if let Some((_, parent)) = folder {
                                ui.menu_button("Open containing folder in background tab", |ui| {
                                    for (label, side) in [
                                        ("In current pane", tab_side),
                                        ("In opposite pane", tab_side.other()),
                                    ] {
                                        if ui.button(label).clicked() {
                                            actions.open_folder_tab = Some((side, parent.to_path_buf()));
                                            ui.close();
                                            menu_action = true;
                                        }
                                    }
                                });
                            }
                            if let Some((_, parent)) = folder
                                && ui.button("Search again in containing folder").clicked()
                            {
                                actions.search_folder = Some(parent.to_path_buf());
                                ui.close();
                                menu_action = true;
                            }
                            if hit.entry.is_dir
                                && let crate::search::SearchLocation::Native(folder) = &hit.location
                                && ui.button("Search inside this folder").clicked()
                            {
                                actions.search_folder = Some(folder.clone());
                                ui.close();
                                menu_action = true;
                            }
                            if hit.entry.is_dir
                                && !hit.entry.is_symlink()
                                && let crate::search::SearchLocation::Native(folder) = &hit.location
                                && state.result_folder_exclusion(folder).is_some()
                                && ui.button("Exclude this folder from search").clicked()
                            {
                                actions.exclude_folder = Some(folder.clone());
                                ui.close();
                                menu_action = true;
                            }
                            if let Some((_, parent)) = folder
                                && state.result_folder_exclusion(parent).is_some()
                                && ui.button("Exclude containing folder from search").clicked()
                            {
                                actions.exclude_folder = Some(parent.to_path_buf());
                                ui.close();
                                menu_action = true;
                            }
                            if state.selected_results.contains(&hit.location)
                                && state.selected_results.len() > 1
                            {
                                for (label, exclude) in [
                                    ("Search for selected exact names", false),
                                    ("Exclude selected exact names", true),
                                ] {
                                    if ui.button(label).clicked() {
                                        actions.search_selected_names = Some(exclude);
                                        ui.close();
                                        menu_action = true;
                                    }
                                }
                                if state.root == state.result_root() {
                                    for (label, exclude) in [
                                        ("Search for selected exact paths", false),
                                        ("Exclude selected exact paths", true),
                                    ] {
                                        if ui.button(label).clicked() {
                                            actions.search_selected_paths = Some(exclude);
                                            ui.close();
                                            menu_action = true;
                                        }
                                    }
                                }
                            }
                            if let Some(name) = hit.entry.path.file_name().and_then(std::ffi::OsStr::to_str)
                                && ui.button("Search for this exact name").clicked()
                            {
                                actions.add_condition = Some(crate::query::Predicate::NameExact(name.into()));
                                ui.close();
                                menu_action = true;
                            }
                            if let Some(path) = state.result_exact_path(&hit.location) {
                                for (label, exclude) in [
                                    ("Search for this exact path", false),
                                    ("Exclude this exact path", true),
                                ] {
                                    if ui.button(label)
                                        .on_hover_text("Match this path relative to the search folder using the query’s case setting.")
                                        .clicked()
                                    {
                                        actions.add_condition = Some(crate::query::Predicate::PathExact {
                                            path: path.clone(),
                                            exclude,
                                        });
                                        ui.close();
                                        menu_action = true;
                                    }
                                }
                            }
                            if let Some(exclusion) = FindState::result_file_name_exclusion(&hit.entry)
                                && ui.button("Exclude files with this name").clicked()
                            {
                                actions.add_condition = Some(exclusion);
                                ui.close();
                                menu_action = true;
                            }
                            if !hit.entry.is_dir
                                && !hit.entry.extension.contains(['\r', '\n'])
                                && ui.button(if hit.entry.extension.is_empty() {
                                    "Search only files without an extension"
                                } else {
                                    "Search only files with this extension"
                                }).clicked()
                            {
                                actions.keep_extension = Some(hit.entry.extension.clone());
                                ui.close();
                                menu_action = true;
                            }
                            if let Some(exclusion) = FindState::result_extension_exclusion(&hit.entry)
                                && ui.button(if hit.entry.extension.is_empty() {
                                    "Exclude files without an extension"
                                } else {
                                    "Exclude files with this extension"
                                }).clicked()
                            {
                                actions.add_condition = Some(exclusion);
                                ui.close();
                                menu_action = true;
                            }
                            if hit.entry.owner_uid.is_some() || hit.entry.owner_gid.is_some() {
                                let mut condition = None;
                                ui.menu_button("Ownership", |ui| {
                                    use crate::query::Predicate;
                                    if let Some(id) = hit.entry.owner_uid {
                                        if ui.button("Select results with this owner").clicked() {
                                            actions.select_ownership_results = Some(ResultOwnership::Owner(id));
                                            ui.close();
                                        }
                                        for (label, exclude) in [("Only owner", false), ("Exclude owner", true)] {
                                            if ui.button(format!("{label} (UID {id})")).clicked() {
                                                condition = Some(Predicate::OwnerId { id, exclude });
                                            }
                                        }
                                    }
                                    if let Some(id) = hit.entry.owner_gid {
                                        if ui.button("Select results in this group").clicked() {
                                            actions.select_ownership_results = Some(ResultOwnership::Group(id));
                                            ui.close();
                                        }
                                        for (label, exclude) in [("Only group", false), ("Exclude group", true)] {
                                            if ui.button(format!("{label} (GID {id})")).clicked() {
                                                condition = Some(Predicate::GroupId { id, exclude });
                                            }
                                        }
                                    }
                                });
                                if actions.select_ownership_results.is_some() {
                                    ui.close();
                                    menu_action = true;
                                }
                                if let Some(condition) = condition {
                                    actions.add_condition = Some(condition);
                                    ui.close();
                                    menu_action = true;
                                }
                            }
                            let copy_path = ui.button("Copy full path");
                            #[cfg(feature = "visual-qa")]
                            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("find-context-copy-path", relative.as_str())), copy_path.rect));
                            if copy_path.clicked() {
                                actions.copy_result_paths = Some((crate::clipboard::format(std::slice::from_ref(&hit.entry.path), crate::clipboard::PathStyle::FullPath, None), 1, FindCopyFormat::Paths));
                                ui.close(); menu_action = true;
                            }
                            if let Some(text) = &hit.explanation.first_match_text
                                && matched_text_menu(ui, text, actions)
                            {
                                ui.close();
                                menu_action = true;
                            }
                            if let Some(location) = state.copyable_match_location(hit)
                                && ui.button("Copy match location").clicked()
                            {
                                actions.copy_result_paths =
                                    Some((location, 1, FindCopyFormat::MatchLocations));
                                ui.close();
                                menu_action = true;
                            }
                            let relative_path = state.result_relative_path(&hit.location);
                            let copy_relative = ui.add_enabled(
                                relative_path.is_ok(),
                                egui::Button::new("Copy path relative to search root"),
                            );
                            match relative_path {
                                Ok(path) if copy_relative.clicked() => {
                                    let paths = [PathBuf::from(path)];
                                    actions.copy_result_paths = Some((
                                        crate::clipboard::format(&paths, crate::clipboard::PathStyle::FullPath, None),
                                        1,
                                        FindCopyFormat::RelativePaths,
                                    ));
                                    ui.close();
                                    menu_action = true;
                                }
                                Err(reason) => { copy_relative.on_disabled_hover_text(reason); }
                                _ => {}
                            }
                            if let Some((_, parent)) = folder
                                && ui.button("Copy containing folder path").clicked()
                            {
                                let paths = [parent.to_path_buf()];
                                actions.copy_result_paths = Some((
                                    crate::clipboard::format(&paths, crate::clipboard::PathStyle::FullPath, None),
                                    1,
                                    FindCopyFormat::ParentFolders,
                                ));
                                ui.close();
                                menu_action = true;
                            }
                            if let Some((_, parent)) = folder
                                && ui.button("Select results in this folder").clicked()
                            {
                                actions.select_folder_results = Some(parent.to_path_buf());
                                ui.close();
                                menu_action = true;
                            }
                            if selected && let Some((_, parent)) = folder
                                && ui.button("Deselect results in this folder").clicked()
                            {
                                actions.deselect_results = Some(DeselectResults::Folder(parent.to_path_buf()));
                                ui.close();
                                menu_action = true;
                            }
                            if !hit.entry.is_dir && !hit.entry.extension.is_empty()
                                && ui.button("Select results with this extension").clicked()
                            {
                                actions.select_extension_results = Some(hit.entry.extension.clone());
                                ui.close();
                                menu_action = true;
                            }
                            if !hit.entry.is_dir
                                && let Some(stem) = hit.entry.path.file_stem()
                                && ui.button("Select results with this name (ignore extension)").clicked()
                            {
                                actions.select_stem_results = Some(stem.to_owned());
                                ui.close();
                                menu_action = true;
                            }
                            if !hit.entry.is_dir
                                && let Some(name) = hit.entry.path.file_name()
                                && ui.button("Select results with this exact name").clicked()
                            {
                                actions.select_name_results = Some(name.to_owned());
                                ui.close();
                                menu_action = true;
                            }
                            if selected && !hit.entry.is_dir
                                && let Some(name) = hit.entry.path.file_name()
                                && ui.button("Deselect results with this exact name").clicked()
                            {
                                actions.deselect_results = Some(DeselectResults::Name(name.to_owned()));
                                ui.close();
                                menu_action = true;
                            }
                            if selected && !hit.entry.is_dir {
                                if !hit.entry.extension.is_empty()
                                    && ui.button("Deselect results with this extension").clicked()
                                {
                                    actions.deselect_results = Some(DeselectResults::Extension(hit.entry.extension.clone()));
                                    ui.close();
                                    menu_action = true;
                                }
                                if let Some(stem) = hit.entry.path.file_stem()
                                    && ui.button("Deselect results with this name (ignore extension)").clicked()
                                {
                                    actions.deselect_results = Some(DeselectResults::Stem(stem.to_owned()));
                                    ui.close();
                                    menu_action = true;
                                }
                            }
                            let copy_name = ui.button("Copy name");
                            #[cfg(feature = "visual-qa")]
                            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("find-context-copy-name", relative.as_str())), copy_name.rect));
                            if copy_name.clicked() {
                                actions.copy_result_paths = Some((crate::clipboard::format(std::slice::from_ref(&hit.entry.path), crate::clipboard::PathStyle::NameOnly, None), 1, FindCopyFormat::Names));
                                ui.close(); menu_action = true;
                            }
                            ui.separator();
                            if ui.button("Hide result").clicked() { actions.hide_result = Some(hit.location.clone()); ui.close(); menu_action = true; }
                            if ui.button("Hide selected").clicked() {
                                if state.selected_results.contains(&hit.location) { actions.hide_selected_results = true; } else { actions.hide_result = Some(hit.location.clone()); }
                                ui.close(); menu_action = true;
                            }
                            if ui.button("Why matched").clicked() { actions.explanation_change = Some(Some(key.clone())); ui.close(); menu_action = true; }
                            if menu_action { ui.memory_mut(|memory| memory.request_focus(egui::Id::new("find-query-editor"))); }
                        });
                        let modifiers = ui.input(|input| input.modifiers);
                        if response.double_clicked() && !hit.entry.is_dir && !modifiers.command && !modifiers.shift {
                            actions.open_path = Some(path.clone());
                        }
                        if response.clicked() {
                            if modifiers.command || modifiers.shift {
                                actions.select_result = Some((hit.location.clone(), modifiers.shift));
                            } else {
                                actions.reveal = Some(path);
                            }
                        }
                        if folder_space > 0.0 {
                            let name = folder.map_or_else(|| "–".into(), |(name, _)| name.to_string_lossy());
                            let column = ui.add_sized(
                                [folder_width, 22.0],
                                egui::Label::new(egui::RichText::new(name).size(11.0).color(t.text_muted))
                                    .truncate(),
                            );
                            if let Some((_, path)) = folder {
                                column.on_hover_text(format!("Containing folder: {}", path.display()));
                            }
                        }
                        ui.label(
                            egui::RichText::new(size)
                                .size(10.0)
                                .color(t.text_muted),
                        );
                        let sort_field = state.result_sort.field;
                        if matches!(sort_field, crate::search_order::Field::OwnerId | crate::search_order::Field::GroupId) {
                            let ownership = sort_field.ownership_value(&hit.entry);
                            ui.small(ownership.map_or_else(|| "—".into(), |id| id.to_string()))
                                .on_hover_text(sort_field.label());
                        }
                        if state.result_sort.field == crate::search_order::Field::MatchPosition
                            && let Some(position) = hit.explanation.first_position()
                        {
                            ui.small(format!("{}:{}", position.line, position.column))
                                .on_hover_text("First matching line and column");
                        }
                        let tab = ui.small_button("Tab").on_hover_text("Reveal in a new background tab; keep Search open (Cmd+Enter for keyboard selection)");
                        tab.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("Open background tab: {relative}")));
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("find-background-tab", relative.as_str())), tab.rect));
                        if tab.clicked() { actions.open_tab = Some((tab_side, hit.reveal_path().to_path_buf())); }
                        let hide = ui.small_button("×").on_hover_text("Hide this search result; the file is not changed");
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("find-hide-result", relative.as_str())), hide.rect));
                        hide.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("Hide result: {relative}")));
                        if hide.clicked() {
                            actions.hide_result = Some(hit.location.clone());
                        }
                        let explaining = open_explanation.as_ref() == Some(&key);
                        let why = ui
                            .add(egui::Button::selectable(explaining, "?").small())
                            .on_hover_text(&explanation);
                        why.widget_info(|| {
                            egui::WidgetInfo::selected(
                                egui::WidgetType::Button,
                                true,
                                explaining,
                                format!("Why matched: {relative}"),
                            )
                        });
                        if why.clicked() {
                            actions.explanation_change = Some((!explaining).then_some(key));
                        }
                    });
                },
            );
        }
    });
}
