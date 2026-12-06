//! Saved-search (smart folder) picker: lists persisted queries; selecting one
//! reopens the Find sheet with it and runs it. Storage lives in
//! `crate::smart_folder`.

use super::*;

#[derive(Debug, PartialEq, Eq)]
enum SavedSearchTransition<T> {
    Stay,
    Close,
    Open(T),
}

fn saved_search_transition<T>(cancel_requested: bool, open: Option<T>) -> SavedSearchTransition<T> {
    if cancel_requested {
        SavedSearchTransition::Close
    } else if let Some(value) = open {
        SavedSearchTransition::Open(value)
    } else {
        SavedSearchTransition::Stay
    }
}

pub(super) fn matches_saved_search(
    definition: &crate::smart_folder::Definition,
    needle: &str,
) -> bool {
    needle.is_empty()
        || definition.name.to_lowercase().contains(needle)
        || definition
            .root
            .to_string_lossy()
            .to_lowercase()
            .contains(needle)
        || definition
            .query
            .to_expression()
            .to_lowercase()
            .contains(needle)
}

/// Temp-memory key of the saved search whose delete is armed.
const DELETE_ARMED: &str = "saved_search_delete_armed";
/// Temp-memory flag: the sheet was open last frame (detects the opening frame).
const SHEET_SHOWN: &str = "saved_search_sheet_shown";
/// Temp-memory `(original name, draft)` of the row being renamed.
const RENAMING: &str = "saved_search_renaming";
/// Temp-memory flag: focus the rename field on its first frame.
const RENAME_FOCUS: &str = "saved_search_rename_focus";

/// A rename row change requested by this frame's buttons.
enum RenameAction {
    Start(String),
    Cancel,
}

/// Rename `old` to `new` and persist. A refused rename changes nothing; a
/// failed save restores the previous list, like [`remove_and_save`].
fn rename_and_save(
    store: &mut crate::smart_folder::SmartFolders,
    old: &str,
    new: &str,
    save: impl FnOnce(&crate::smart_folder::SmartFolders) -> bool,
) -> Result<(), &'static str> {
    let previous = store.clone();
    store.rename(old, new).map_err(|e| e.message())?;
    if save(store) {
        Ok(())
    } else {
        *store = previous;
        Err(
            "Could not save saved searches, so the name was not changed. Check that the settings folder is writable.",
        )
    }
}

/// Remove `name` and persist. A failed save restores the previous list, so
/// the search is not gone in memory yet back after a restart. Returns
/// whether the save succeeded.
fn remove_and_save(
    store: &mut crate::smart_folder::SmartFolders,
    name: &str,
    save: impl FnOnce(&crate::smart_folder::SmartFolders) -> bool,
) -> bool {
    let previous = store.clone();
    store.remove(name);
    if save(store) {
        true
    } else {
        *store = previous;
        false
    }
}

fn pin_and_save(
    store: &mut crate::smart_folder::SmartFolders,
    name: &str,
    pinned: bool,
    save: impl FnOnce(&crate::smart_folder::SmartFolders) -> bool,
) -> bool {
    let Some(index) = store
        .items
        .iter()
        .position(|definition| definition.name == name)
    else {
        return false;
    };
    let previous = std::mem::replace(&mut store.items[index].pinned, pinned);
    if save(store) {
        true
    } else {
        store.items[index].pinned = previous;
        false
    }
}

/// The Find sheet's error for a saved search whose root folder is gone.
fn missing_root_error(root: &std::path::Path, root_is_dir: bool) -> Option<String> {
    (!root_is_dir).then(|| {
        format!(
            "Folder no longer exists: {}. Choose another folder to search, or delete this saved search.",
            root.display()
        )
    })
}

impl App {
    pub(crate) fn open_saved_search(&mut self) {
        self.smart_folders_mut();
        self.ui.modals.saved_search_open = true;
    }

    pub(crate) fn show_saved_search_dialog(&mut self, ctx: &egui::Context) {
        let escape_requested =
            self.take_modal_escape(crate::accessibility::ModalSurface::SavedSearch);
        let shown_id = egui::Id::new(SHEET_SHOWN);
        let armed_id = egui::Id::new(DELETE_ARMED);
        let renaming_id = egui::Id::new(RENAMING);
        let filter_id = egui::Id::new("saved-search-filter");
        if !self.ui.modals.saved_search_open {
            ctx.data_mut(|data| {
                data.remove::<bool>(shown_id);
                data.remove::<String>(filter_id);
                data.remove::<(String, String)>(renaming_id);
            });
            return;
        }
        // `open_saved_search` has no context to mark the modal opened, so
        // the opening frame is the first one shown.
        let just_opened = ctx.data_mut(|data| {
            let shown = data.get_temp::<bool>(shown_id).unwrap_or(false);
            data.insert_temp(shown_id, true);
            !shown
        });
        if just_opened {
            super::ui_state::set_armed_row(ctx, armed_id, None);
        }
        let mut armed = super::ui_state::armed_row(ctx, armed_id);
        let mut filter: String = ctx.data(|data| data.get_temp(filter_id).unwrap_or_default());
        let mut renaming: Option<(String, String)> = ctx.data(|data| data.get_temp(renaming_id));
        // Escape while renaming abandons the rename, not the whole sheet.
        let escape_requested = if escape_requested && renaming.is_some() {
            renaming = None;
            false
        } else {
            escape_requested
        };
        let mut rename_action: Option<RenameAction> = None;
        let mut commit_rename: Option<(String, String)> = None;
        let t = self.colors;
        let mut open_def = None;
        let mut copy_template = None;
        let mut import_name = None;
        let import_id = egui::Id::new("saved-search-template-import");
        let (mut template_input, mut template_error): (String, Option<String>) = if just_opened {
            Default::default()
        } else {
            ctx.data(|data| data.get_temp(import_id).unwrap_or_default())
        };
        let active_root = &self.ws.active_panel_ref().current_path;
        let opposite_root = &self.ws.inactive_panel().current_path;
        let mut delete: Option<String> = None;
        let mut pin = None;
        let mut open_find = false;
        let mut close = false;

        {
            let empty = crate::smart_folder::SmartFolders::default();
            let store = self.smart_folders.as_ref().unwrap_or(&empty);
            let items = &store.items;

            super::sheet_window("Saved searches", t, 14).show(ctx, |ui| {
                ui.set_width(460.0);
                ui.label(
                    egui::RichText::new("Saved searches")
                        .size(13.0)
                        .strong()
                        .color(t.text_primary),
                );
                ui.add_space(8.0);

                let mut first_focus: Option<egui::Response> = None;
                if items.is_empty() {
                    ui.label(
                        egui::RichText::new("None yet. Save one from the Find sheet.")
                            .size(12.0)
                            .color(t.text_muted),
                    );
                    ui.add_space(6.0);
                    let resp = ui.add(super::dialog_button(
                        t,
                        super::ButtonRole::Primary,
                        egui::RichText::new("Open Find").size(13.0),
                    ));
                    if resp.clicked() {
                        open_find = true;
                    }
                    first_focus = Some(resp);
                } else {
                    let filter_input = ui.add(
                        egui::TextEdit::singleline(&mut filter)
                            .hint_text("Filter by name, folder or query")
                            .desired_width(f32::INFINITY),
                    );
                    filter_input.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::WidgetType::TextEdit,
                            true,
                            "Filter saved searches by name, folder or query",
                        )
                    });
                    let mut scroll = egui::ScrollArea::vertical()
                        .max_height(300.0)
                        .auto_shrink([false, true]);
                    if filter_input.changed() {
                        armed = None;
                        scroll = scroll.vertical_scroll_offset(0.0);
                    }
                    let needle = filter.trim().to_lowercase();
                    let matching = store
                        .ordered()
                        .filter(|def| {
                            matches_saved_search(def, &needle)
                                || renaming.as_ref().is_some_and(|(old, _)| old == &def.name)
                        })
                        .collect::<Vec<_>>();
                    if matching.is_empty() {
                        ui.label("No matching saved searches");
                    }
                    scroll.show(ui, |ui| {
                        for def in matching {
                            if let Some((old, draft)) =
                                renaming.as_mut().filter(|(old, _)| *old == def.name)
                            {
                                ui.horizontal(|ui| {
                                    let edit =
                                        ui.add(egui::TextEdit::singleline(draft).desired_width(
                                            (ui.available_width() - 120.0).max(80.0),
                                        ));
                                    edit.widget_info(|| {
                                        egui::WidgetInfo::labeled(
                                            egui::WidgetType::TextEdit,
                                            true,
                                            format!("New name for saved search {old}"),
                                        )
                                    });
                                    let focus_now = ui.ctx().data_mut(|data| {
                                        data.remove_temp::<bool>(egui::Id::new(RENAME_FOCUS))
                                    });
                                    if focus_now == Some(true) {
                                        edit.request_focus();
                                    }
                                    let enter = edit.lost_focus()
                                        && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                    if ui.small_button("Save").clicked() || enter {
                                        commit_rename = Some((old.clone(), draft.clone()));
                                    }
                                    if ui.small_button("Cancel").clicked() {
                                        rename_action = Some(RenameAction::Cancel);
                                    }
                                    if first_focus.is_none() {
                                        first_focus = Some(edit);
                                    }
                                });
                                continue;
                            }
                            ui.horizontal(|ui| {
                                let text = format!(
                                    "{}{}   \u{00b7}   {}",
                                    if def.pinned { "Pinned · " } else { "" },
                                    def.name,
                                    def.root.display()
                                );
                                // A focusable button, so Tab and Enter
                                // open it; it comes before the delete
                                // button in the focus order.
                                let open_width = (ui.available_width() - 120.0).max(0.0);
                                let resp = ui
                                    .scope(|ui| {
                                        ui.set_max_width(open_width);
                                        ui.add(
                                            egui::Button::new(
                                                egui::RichText::new(&text)
                                                    .size(12.0)
                                                    .color(t.text_secondary),
                                            )
                                            .frame(false)
                                            .truncate(),
                                        )
                                    })
                                    .inner
                                    .on_hover_text(&text);
                                if resp.hovered() {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if resp.clicked() {
                                    open_def = Some((def.clone(), true));
                                }
                                resp.context_menu(|ui| {
                                    if ui
                                        .button(if def.pinned {
                                            "Unpin search"
                                        } else {
                                            "Pin search"
                                        })
                                        .clicked()
                                    {
                                        pin = Some((def.name.clone(), !def.pinned));
                                        ui.close();
                                    }
                                    if ui.button("Edit query before searching").clicked() {
                                        open_def = Some((def.clone(), false));
                                        ui.close();
                                    }
                                    if ui.button("Copy search template (JSON)").clicked() {
                                        copy_template =
                                            Some(crate::smart_folder::export_template(def));
                                        ui.close();
                                    }
                                    if &def.root != active_root || &def.root != opposite_root {
                                        ui.separator();
                                        for (label, root) in [
                                            ("Run in active pane folder", active_root),
                                            ("Run in opposite pane folder", opposite_root),
                                        ] {
                                            if ui
                                                .button(label)
                                                .on_hover_text(root.display().to_string())
                                                .clicked()
                                            {
                                                let mut request = def.clone();
                                                request.root = root.clone();
                                                open_def = Some((request, true));
                                                ui.close();
                                            }
                                        }
                                    }
                                });
                                if first_focus.is_none() {
                                    first_focus = Some(resp);
                                }
                                ui.add_space(4.0);
                                let rename_resp = ui
                                    .small_button("Rename")
                                    .on_hover_text("Rename this saved search");
                                rename_resp.widget_info(|| {
                                    egui::WidgetInfo::labeled(
                                        egui::WidgetType::Button,
                                        true,
                                        format!("Rename saved search {}", def.name),
                                    )
                                });
                                if rename_resp.clicked() {
                                    rename_action = Some(RenameAction::Start(def.name.clone()));
                                }
                                let is_armed = armed.as_deref() == Some(def.name.as_str());
                                let (glyph, hover, label) = if is_armed {
                                    (
                                        "Delete?",
                                        "Click again to delete",
                                        format!("Confirm delete saved search {}", def.name),
                                    )
                                } else {
                                    (
                                        "\u{00d7}",
                                        "Delete",
                                        format!("Delete saved search {}", def.name),
                                    )
                                };
                                let delete_resp = ui
                                    .small_button(egui::RichText::new(glyph).color(t.accent_red))
                                    .on_hover_text(hover);
                                delete_resp.widget_info(|| {
                                    egui::WidgetInfo::labeled(
                                        egui::WidgetType::Button,
                                        true,
                                        &label,
                                    )
                                });
                                if delete_resp.clicked()
                                    && super::ui_state::confirm_on_second_click(
                                        &mut armed, &def.name,
                                    )
                                {
                                    delete = Some(def.name.clone());
                                }
                            });
                        }
                    });
                }

                ui.collapsing("Import search template", |ui| {
                    if ui
                        .add(
                            egui::TextEdit::multiline(&mut template_input)
                                .desired_rows(4)
                                .hint_text("Paste a Commander search template"),
                        )
                        .changed()
                    {
                        template_error = None;
                    }
                    if ui
                        .add_enabled(
                            !template_input.trim().is_empty(),
                            egui::Button::new("Open template in active pane folder"),
                        )
                        .clicked()
                    {
                        match crate::smart_folder::import_template(
                            &template_input,
                            active_root.clone(),
                        ) {
                            Ok(definition) => {
                                if !items.iter().any(|item| item.name == definition.name) {
                                    import_name = Some(definition.name.clone());
                                }
                                open_def = Some((definition, false));
                                template_input.clear();
                                template_error = None;
                            }
                            Err(error) => template_error = Some(error),
                        }
                    }
                    if let Some(error) = &template_error {
                        ui.colored_label(t.accent_red, error);
                    }
                });

                ui.add_space(10.0);
                let close_resp = ui.add(super::dialog_button(
                    t,
                    super::ButtonRole::Secondary,
                    egui::RichText::new("Close").size(13.0),
                ));
                if close_resp.clicked() || escape_requested {
                    close = true;
                }
                if just_opened {
                    first_focus.unwrap_or(close_resp).request_focus();
                }
            });
        }
        ctx.data_mut(|data| {
            data.insert_temp(import_id, (template_input, template_error));
            data.insert_temp(filter_id, filter);
        });
        if let Some(result) = copy_template {
            match result {
                Ok(text) => self.write_clipboard(&text, "search template JSON", ctx),
                Err(error) => self.toast(ctx, crate::toasts::ToastKind::Error, error, false),
            }
        }
        super::ui_state::set_armed_row(ctx, armed_id, armed);
        match rename_action {
            Some(RenameAction::Start(name)) => {
                renaming = Some((name.clone(), name));
                ctx.data_mut(|data| data.insert_temp(egui::Id::new(RENAME_FOCUS), true));
            }
            Some(RenameAction::Cancel) => renaming = None,
            None => {}
        }
        if let Some((old, new)) = commit_rename {
            match rename_and_save(
                self.smart_folders_mut(),
                &old,
                &new,
                crate::smart_folder::save,
            ) {
                Ok(()) => renaming = None,
                Err(message) => {
                    self.toast(ctx, crate::toasts::ToastKind::Error, message, false);
                }
            }
        }
        ctx.data_mut(|data| match renaming {
            Some(state) => {
                data.insert_temp(renaming_id, state);
            }
            None => data.remove::<(String, String)>(renaming_id),
        });

        let transition = saved_search_transition(close, open_def);
        if transition == SavedSearchTransition::Close {
            self.ui.modals.saved_search_open = false;
            return;
        }
        if open_find {
            self.ui.modals.saved_search_open = false;
            self.open_find(ctx);
            return;
        }
        if let Some((name, pinned)) = pin
            && !pin_and_save(
                self.smart_folders_mut(),
                &name,
                pinned,
                crate::smart_folder::save,
            )
        {
            self.toast(
                ctx,
                crate::toasts::ToastKind::Error,
                "Could not save the search pin",
                false,
            );
        }
        if let Some(name) = delete
            && !remove_and_save(self.smart_folders_mut(), &name, crate::smart_folder::save)
        {
            self.toast(
                ctx,
                crate::toasts::ToastKind::Error,
                format!(
                    "Could not save saved searches, so \"{name}\" was not deleted. Check that the settings folder is writable."
                ),
                false,
            );
        }
        if let SavedSearchTransition::Open((def, run)) = transition {
            self.open_saved_search_definition(ctx, &def, run);
            if let Some(name) = import_name
                && let Some(state) = self.ui.modals.find.as_mut()
            {
                state.save_name = name;
            }
        }
    }

    pub(super) fn open_saved_search_definition(
        &mut self,
        ctx: &egui::Context,
        definition: &crate::smart_folder::Definition,
        run: bool,
    ) {
        let mut state = FindState::from_definition(definition);
        if !run {
            state.pending_rerun = false;
            state.auto_search = false;
        }
        state.index_exclusions = super::find_dialog::format_index_exclusions(
            &state.root,
            &self.content_index.exclusions(&state.root),
        );
        if let Some(error) = missing_root_error(&state.root, state.root.is_dir()) {
            state.error = Some(error);
            state.pending_rerun = false;
        }
        self.ui.modals.find = Some(state);
        self.ui.modals.saved_search_open = false;
        Self::mark_modal_opened(ctx, UiModal::Find);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        SavedSearchTransition, missing_root_error, pin_and_save, remove_and_save, rename_and_save,
        saved_search_transition,
    };
    use crate::smart_folder::{Definition, SmartFolders};

    fn store(names: &[&str]) -> SmartFolders {
        SmartFolders {
            items: names
                .iter()
                .map(|name| Definition {
                    pinned: false,
                    result_limit: None,
                    name: (*name).to_string(),
                    root: std::path::PathBuf::from("/tmp"),
                    query: crate::query::Query::default(),
                })
                .collect(),
        }
    }

    #[test]
    fn saved_search_pin_moves_only_the_view_and_rolls_back_on_save_failure() {
        let mut store = store(&["a", "b", "c"]);
        assert!(!pin_and_save(&mut store, "b", true, |_| false));
        assert!(!store.items[1].pinned);
        assert!(pin_and_save(&mut store, "b", true, |_| true));
        assert_eq!(
            store
                .ordered()
                .map(|def| def.name.as_str())
                .collect::<Vec<_>>(),
            ["b", "a", "c"]
        );
        let mut replacement = store.items[1].clone();
        replacement.pinned = false;
        store.add(replacement);
        assert!(store.items[1].pinned);
        assert!(pin_and_save(&mut store, "b", false, |_| true));
        assert_eq!(
            store
                .ordered()
                .map(|def| def.name.as_str())
                .collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
    }

    #[test]
    fn cancel_wins_over_saved_search_transition_in_the_same_frame() {
        assert_eq!(
            saved_search_transition(true, Some(7)),
            SavedSearchTransition::Close
        );
        assert_eq!(
            saved_search_transition(false, Some(7)),
            SavedSearchTransition::Open(7)
        );
    }

    #[test]
    fn failed_save_after_delete_restores_the_search() {
        let mut folders = store(&["a", "b"]);
        assert!(!remove_and_save(&mut folders, "a", |_| false));
        assert_eq!(folders, store(&["a", "b"]));
        let mut saved = None;
        assert!(remove_and_save(&mut folders, "a", |s| {
            saved = Some(s.clone());
            true
        }));
        assert_eq!(folders, store(&["b"]));
        assert_eq!(saved, Some(store(&["b"])));
    }

    #[test]
    fn failed_save_after_rename_restores_the_name() {
        let mut folders = store(&["a", "b"]);
        assert!(rename_and_save(&mut folders, "a", "c", |_| false).is_err());
        assert_eq!(folders, store(&["a", "b"]));
        assert!(rename_and_save(&mut folders, "a", "b", |_| panic!("not saved")).is_err());
        assert_eq!(folders, store(&["a", "b"]));
        assert_eq!(rename_and_save(&mut folders, "a", "c", |_| true), Ok(()));
        assert_eq!(folders, store(&["c", "b"]));
    }

    #[test]
    fn missing_root_is_reported_by_path() {
        let root = std::path::Path::new("/gone/photos");
        let error = missing_root_error(root, false).expect("missing root");
        assert!(error.contains(&root.display().to_string()), "{error}");
        assert_eq!(missing_root_error(root, true), None);
    }
}
