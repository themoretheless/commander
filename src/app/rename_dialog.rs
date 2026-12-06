//! Inline rename editor: a small modal seeded from the cursor entry, with
//! live name validation. Commit orchestration lives in `workspace`; lexical
//! validation lives in `pathname`.

use super::*;
use crate::pathname::rename_suffix;

/// Committing `buffer` would leave the name as it is. The untrimmed buffer is
/// checked too: for a name with edge spaces (" Foo.txt") the trimmed buffer
/// differs from the name, and committing it unedited would strip the spaces.
fn rename_is_noop(buffer: &str, old_name: &str) -> bool {
    buffer == old_name || buffer.trim() == old_name
}

/// The name is not valid UTF-8, so the editor holds a lossy copy and any
/// committed edit writes U+FFFD in place of the original bytes.
fn name_is_lossy(path: &std::path::Path) -> bool {
    path.file_name().is_some_and(|name| name.to_str().is_none())
}

/// Characters to preselect when the editor opens: the stem, so typing
/// replaces the name but keeps the extension. Folders, dotfiles (".bashrc")
/// and names without an extension select the whole name.
fn initial_selection_chars(name: &str, is_dir: bool) -> usize {
    match name.rfind('.') {
        Some(dot) if dot > 0 && !is_dir => name[..dot].chars().count(),
        _ => name.chars().count(),
    }
}

fn opening_rename_selection(name: &str, is_dir: bool, full_name: bool) -> std::ops::Range<usize> {
    let end = if full_name {
        name.chars().count()
    } else {
        initial_selection_chars(name, is_dir)
    };
    0..end
}

fn next_rename_selection(
    name: &str,
    is_dir: bool,
    current: Option<std::ops::Range<usize>>,
) -> std::ops::Range<usize> {
    let end = name.chars().count();
    let stem = initial_selection_chars(name, is_dir);
    if stem + 1 >= end {
        return 0..end;
    }
    match current {
        Some(range) if range == (0..stem) => 0..end,
        Some(range) if range == (0..end) => (stem + 1)..end,
        _ => 0..stem,
    }
}

fn set_extension_lock(buffer: &mut String, suffix: &str, enabled: bool) {
    if enabled {
        if let Some(stem) = buffer.strip_suffix(suffix) {
            buffer.truncate(stem.len());
        }
    } else {
        buffer.push_str(suffix);
    }
}

fn rename_candidate(buffer: &str, locked_suffix: Option<&str>) -> String {
    match locked_suffix {
        Some(suffix) => format!("{buffer}{suffix}"),
        None => buffer.to_owned(),
    }
}

/// Temp-memory slot for the last failed commit: the buffer it was made with
/// and the error. Commit errors arrive after the frame drew its live
/// validation, so they are kept here until the user edits the name.
const COMMIT_ERROR: &str = "rename_commit_error";

/// Temp-memory slot for whether the renamed item lists as a folder, taken
/// from the pane listing when the editor opens (a folder symlink counts as a
/// folder), so the first frame needs no stat on the UI thread.
const RENAME_IS_DIR: &str = "rename_is_dir";
/// Temp-memory key: whether the renamed entry's volume folds name case.
const RENAME_CASE_INSENSITIVE: &str = "rename_case_insensitive";

/// The error line under the field: live validation first, else the failed
/// commit's error while the buffer is still the one that was committed.
fn shown_error(
    live: Option<String>,
    commit: Option<&(String, String)>,
    buffer: &str,
) -> Option<String> {
    live.or_else(|| {
        commit
            .filter(|(committed, _)| committed == buffer)
            .map(|(_, error)| error.clone())
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RenameMode {
    FullName,
    KeepExtension,
    NewFolder,
}

impl App {
    pub(crate) fn open_rename(&mut self, path: PathBuf, mode: RenameMode, ctx: &egui::Context) {
        let mut name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        let is_dir = [self.ws.active_panel_ref(), self.ws.inactive_panel()]
            .into_iter()
            .flat_map(|panel| panel.entries())
            .find(|entry| entry.path == path)
            .is_some_and(|entry| entry.is_dir);
        let keep_extension = if mode == RenameMode::KeepExtension {
            let Some(suffix) = rename_suffix(&path).filter(|_| !is_dir) else {
                return;
            };
            set_extension_lock(&mut name, suffix, true);
            true
        } else {
            false
        };
        let case_insensitive = path
            .parent()
            .is_some_and(crate::pathname::volume_is_case_insensitive);
        self.ui.modals.renaming = Some(RenameState {
            siblings: crate::workspace::Workspace::rename_siblings(&path),
            path,
            new_folder: mode == RenameMode::NewFolder,
            buffer: name,
            keep_extension,
            error: None,
        });
        ctx.data_mut(|data| {
            data.remove::<(String, String)>(egui::Id::new(COMMIT_ERROR));
            data.insert_temp(egui::Id::new(RENAME_IS_DIR), is_dir);
            data.insert_temp(egui::Id::new(RENAME_CASE_INSENSITIVE), case_insensitive);
        });
        Self::mark_modal_opened(ctx, UiModal::Rename);
    }

    pub(crate) fn show_rename_dialog(&mut self, ctx: &egui::Context) {
        let escape_requested = self.take_modal_escape(crate::accessibility::ModalSurface::Rename);

        let Some(state) = &mut self.ui.modals.renaming else {
            return;
        };
        let t = self.colors;

        let mut commit = false;
        let mut cancel = false;
        let mut forgotten = None;

        super::sheet_window("Rename", t, 14).show(ctx, |ui| {
            ui.set_width(360.0);
            let is_dir = state.new_folder || ui
                .ctx()
                .data(|data| data.get_temp::<bool>(egui::Id::new(RENAME_IS_DIR)))
                .unwrap_or(false);
            let suffix = (!is_dir).then(|| rename_suffix(&state.path)).flatten();
            let mut extension_interaction = false;
            if let Some(suffix) = suffix {
                let lock = ui.checkbox(&mut state.keep_extension, format!("Keep extension {suffix}"));
                extension_interaction = lock.has_focus() || lock.lost_focus() || lock.clicked();
                if lock.changed() {
                    set_extension_lock(&mut state.buffer, suffix, state.keep_extension);
                }
            }
            let locked_suffix = suffix.filter(|_| state.keep_extension);
            let label = ui.label(
                egui::RichText::new(if locked_suffix.is_some() { "Name without extension:" } else { "Rename to:" })
                    .size(12.0)
                    .color(t.text_muted),
            );
            ui.add_space(6.0);

            let edit = egui::TextEdit::singleline(&mut state.buffer)
                .desired_width(f32::INFINITY)
                .margin(egui::vec2(8.0, 6.0));
            let resp = ui.add(edit).labelled_by(label.id);

            let opened = Self::take_modal_opened(ui.ctx(), UiModal::Rename);
            if opened {
                resp.request_focus();
            }
            let cycle = locked_suffix.is_none() && resp.has_focus()
                && ui.input_mut(|input| {
                    input.modifiers.is_none()
                        && input.consume_key(egui::Modifiers::NONE, egui::Key::F2)
                });
            if opened || cycle {
                let mut text_state =
                    egui::TextEdit::load_state(ui.ctx(), resp.id).unwrap_or_default();
                let selection = if opened {
                    opening_rename_selection(
                        &state.buffer,
                        is_dir,
                        self.select_full_name_on_rename || locked_suffix.is_some(),
                    )
                } else {
                    next_rename_selection(
                        &state.buffer,
                        is_dir,
                        text_state.cursor.char_range().map(|range| {
                            let range = range.as_sorted_char_range();
                            range.start.0..range.end.0
                        }),
                    )
                };
                text_state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(selection.start),
                    egui::text::CCursor::new(selection.end),
                )));
                text_state.store(ui.ctx(), resp.id);
            }
            if let Some(suffix) = locked_suffix {
                ui.small(format!("Result: {}", rename_candidate(&state.buffer, Some(suffix))));
            } else if initial_selection_chars(&state.buffer, is_dir) + 1 < state.buffer.chars().count() {
                ui.small("F2 switches between the name, full name, and extension.");
            }

            // Validate against the directory snapshot captured when the
            // editor opened. Commit validates once more against live disk.
            let old_name = state
                .path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let case_insensitive = ui
                .ctx()
                .data(|data| data.get_temp::<bool>(egui::Id::new(RENAME_CASE_INSENSITIVE)))
                .unwrap_or(false);
            let mut recent_name_interaction = false;
            if state.new_folder {
                let recent = &self.recent_folder_names;
                let prefix = state.buffer.trim();
                if !prefix.is_empty() && !rename_is_noop(prefix, &old_name) {
                    let folded = prefix.to_lowercase();
                    if let Some(name) = recent.iter().find(|name| {
                        let name_folded = name.to_lowercase();
                        name_folded != folded
                            && name_folded.starts_with(&folded)
                            && crate::pathname::validate_new_name_on_volume(
                                name,
                                &state.siblings,
                                case_insensitive,
                            )
                            .is_ok()
                    }) {
                        let suggestion = ui.add(
                            egui::Button::new(format!("Use {name}")).truncate(),
                        );
                        recent_name_interaction = suggestion.has_focus()
                            || suggestion.lost_focus()
                            || suggestion.clicked();
                        if suggestion.clicked() {
                            state.buffer.clone_from(name);
                            resp.request_focus();
                        }
                    }
                }
                if !recent.is_empty() {
                    let menu = ui.menu_button("Recent folder names", |ui| {
                        ui.set_width(280.0);
                        for name in recent {
                            ui.push_id(name, |ui| ui.horizontal(|ui| {
                                let available = crate::pathname::validate_new_name_on_volume(
                                    name, &state.siblings, case_insensitive,
                                ).is_ok();
                                let recall = ui
                                    .add_enabled(
                                        available,
                                        egui::Button::new(name).truncate().min_size(egui::vec2(208.0, 0.0)),
                                    )
                                    .on_disabled_hover_text("This name is unavailable in this folder.");
                                let forget = ui.button("Forget");
                                forget.widget_info(|| egui::WidgetInfo::labeled(
                                    egui::WidgetType::Button,
                                    true,
                                    format!("Forget recent folder name {name}"),
                                ));
                                if forget.clicked() {
                                    forgotten = Some(name.clone());
                                } else if recall.clicked() {
                                    state.buffer.clone_from(name);
                                    resp.request_focus();
                                    ui.close();
                                }
                            }));
                        }
                    });
                    recent_name_interaction |= menu.inner.is_some()
                        || menu.response.has_focus()
                        || menu.response.lost_focus()
                        || menu.response.clicked();
                }
            }
            let candidate = rename_candidate(&state.buffer, locked_suffix);
            let live_error = if locked_suffix.is_some() && state.buffer.trim().is_empty() {
                Some("Enter a name before the extension.".to_owned())
            } else if rename_is_noop(&candidate, &old_name) {
                None
            } else {
                crate::pathname::validate_new_name_on_volume(
                    &candidate,
                    &state.siblings,
                    case_insensitive,
                )
                .err()
                .map(|error| error.to_string())
            };
            let valid = live_error.is_none();
            let commit_error = ui
                .ctx()
                .data(|data| data.get_temp::<(String, String)>(egui::Id::new(COMMIT_ERROR)));
            state.error = shown_error(live_error, commit_error.as_ref(), &candidate);

            if name_is_lossy(&state.path) {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(
                        "This name has bytes that are not valid UTF-8; renaming replaces them with \u{fffd}.",
                    )
                    .size(11.0)
                    .color(t.accent_warning),
                );
            }

            if let Some(err) = &state.error {
                ui.add_space(4.0);
                let r = ui.label(egui::RichText::new(err).size(11.0).color(t.accent_red));
                ui.ctx().accesskit_node_builder(r.id, |node| {
                    node.set_role(egui::accesskit::Role::Status);
                    node.set_live(egui::accesskit::Live::Polite);
                });
            }

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let can_commit = valid;
                if ui
                    .add_enabled(
                        can_commit,
                        super::dialog_button(
                            t,
                            super::ButtonRole::Primary,
                            egui::RichText::new("Rename").size(13.0),
                        ),
                    )
                    .clicked()
                {
                    commit = true;
                }
                ui.add_space(8.0);
                if ui
                    .add(super::dialog_button(
                        t,
                        super::ButtonRole::Secondary,
                        egui::RichText::new("Cancel").size(13.0),
                    ))
                    .clicked()
                {
                    cancel = true;
                }

                let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                if enter && can_commit && !recent_name_interaction && !extension_interaction {
                    commit = true;
                }
                if escape_requested {
                    cancel = true;
                }
            });
        });

        if let Some(forgotten) = forgotten {
            self.recent_folder_names.retain(|name| name != &forgotten);
            self.save_recent_folder_names();
            ctx.request_repaint();
        }
        if cancel {
            self.ui.modals.renaming = None;
            return;
        }
        if commit {
            let (path, buffer, changed, new_folder) = {
                let s = self.ui.modals.renaming.as_ref().unwrap();
                let old_name = s
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy())
                    .unwrap_or_default();
                let locked_suffix = s.keep_extension.then(|| rename_suffix(&s.path)).flatten();
                let candidate = rename_candidate(&s.buffer, locked_suffix);
                let changed = !rename_is_noop(&candidate, &old_name);
                (s.path.clone(), candidate, changed, s.new_folder)
            };
            if !changed {
                self.ui.modals.renaming = None;
                return;
            }
            match self.ws.commit_rename(&path, &buffer) {
                Ok(()) => {
                    self.ui.modals.renaming = None;
                    if new_folder {
                        let name = buffer.trim();
                        self.recent_folder_names.retain(|previous| previous != name);
                        self.recent_folder_names.insert(0, name.to_string());
                        self.recent_folder_names
                            .truncate(crate::session::RECENT_FOLDER_NAME_LIMIT);
                        self.save_recent_folder_names();
                    }
                    ctx.data_mut(|data| {
                        data.remove::<(String, String)>(egui::Id::new(COMMIT_ERROR))
                    });
                    if changed {
                        let now = ctx.input(|i| i.time);
                        self.toast(
                            ctx,
                            crate::toasts::ToastKind::Success,
                            "Renamed 1 item",
                            true,
                        );
                        self.push_receipt_for_top_undo(now);
                    }
                }
                Err(msg) => {
                    // Shown from the next frame on, until the name is edited.
                    ctx.data_mut(|data| {
                        data.insert_temp(egui::Id::new(COMMIT_ERROR), (buffer, msg.clone()));
                    });
                    if let Some(s) = &mut self.ui.modals.renaming {
                        s.error = Some(msg);
                    }
                }
            }
        }
    }

    fn save_recent_folder_names(&mut self) {
        let session = self.to_session();
        crate::persistence::report_save(
            "Session",
            crate::session::save_with(self.persistence.as_ref(), &session, &mut self.session_gate),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{
        initial_selection_chars, name_is_lossy, next_rename_selection, opening_rename_selection,
        rename_is_noop, shown_error,
    };

    #[test]
    fn locked_extension_round_trips_and_keeps_original_case() {
        use super::{rename_candidate, rename_suffix, set_extension_lock};
        use std::path::Path;

        let suffix = rename_suffix(Path::new("archive.tar.GZ")).unwrap();
        assert_eq!(suffix, ".GZ");
        let mut buffer = "archive.tar.GZ".to_owned();
        set_extension_lock(&mut buffer, suffix, true);
        assert_eq!(buffer, "archive.tar");
        buffer = "release.v2".to_owned();
        assert_eq!(rename_candidate(&buffer, Some(suffix)), "release.v2.GZ");
        set_extension_lock(&mut buffer, suffix, false);
        assert_eq!(buffer, "release.v2.GZ");
        assert_eq!(rename_suffix(Path::new(".gitignore")), None);
        assert_eq!(rename_suffix(Path::new("README")), None);
    }

    #[test]
    fn f2_cycles_unicode_stem_whole_name_and_extension() {
        let name = "café.final.pdf";
        let stem = next_rename_selection(name, false, None);
        let whole = next_rename_selection(name, false, Some(stem.clone()));
        let extension = next_rename_selection(name, false, Some(whole.clone()));
        assert_eq!(stem, 0..10);
        assert_eq!(whole, 0..14);
        assert_eq!(extension, 11..14);
        assert_eq!(next_rename_selection(name, false, Some(extension)), stem);
        assert_eq!(next_rename_selection(".bashrc", false, None), 0..7);
        assert_eq!(next_rename_selection("folder.ext", true, None), 0..10);
        assert_eq!(next_rename_selection("file.", false, None), 0..5);
    }

    #[test]
    fn unedited_name_with_edge_spaces_is_a_noop() {
        assert!(rename_is_noop(" Foo.txt", " Foo.txt"));
        assert!(rename_is_noop("Foo.txt ", "Foo.txt"));
        assert!(!rename_is_noop("Bar.txt", "Foo.txt"));
        assert!(!rename_is_noop("Foo.txt", " Foo.txt"));
    }

    #[test]
    fn utf8_names_are_not_lossy() {
        assert!(!name_is_lossy(std::path::Path::new("/tmp/caf\u{e9}.txt")));
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_names_are_flagged_as_lossy() {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::OsStr::from_bytes(b"bad\xffname");
        assert!(name_is_lossy(&std::path::Path::new("/tmp").join(name)));
    }

    #[test]
    fn commit_error_stays_until_the_name_is_edited() {
        let commit = ("b.txt".to_string(), "b.txt already exists".to_string());
        // Live validation passed (the commit button was enabled): the commit
        // error is what the user sees.
        assert_eq!(
            shown_error(None, Some(&commit), "b.txt").as_deref(),
            Some("b.txt already exists")
        );
        assert_eq!(shown_error(None, Some(&commit), "c.txt"), None);
        assert_eq!(
            shown_error(Some("Invalid".to_string()), Some(&commit), "b.txt").as_deref(),
            Some("Invalid")
        );
        assert_eq!(shown_error(None, None, "b.txt"), None);
    }

    #[test]
    fn opening_selects_the_stem_of_files_only() {
        assert_eq!(opening_rename_selection("café.pdf", false, false), 0..4);
        assert_eq!(opening_rename_selection("café.pdf", false, true), 0..8);
        assert_eq!(opening_rename_selection("café.pdf", true, false), 0..8);
        assert_eq!(initial_selection_chars("report.final.pdf", false), 12);
        assert_eq!(initial_selection_chars("caf\u{e9}.txt", false), 4);
        assert_eq!(initial_selection_chars(".bashrc", false), 7);
        assert_eq!(initial_selection_chars("Makefile", false), 8);
        assert_eq!(initial_selection_chars("photos.2024", true), 11);
    }
}
