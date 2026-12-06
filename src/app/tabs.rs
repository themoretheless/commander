use super::*;

const FOLDER_TAB_PATH_LIST_LIMIT: usize = 64 * 1024;

pub(super) fn format_folder_tab_paths<'a>(
    paths: impl IntoIterator<Item = &'a std::path::Path>,
) -> Result<String, &'static str> {
    let mut output = String::new();
    for path in paths {
        let Some(line) = path
            .to_str()
            .filter(|line| path.is_absolute() && !line.contains(['\n', '\r', '\0']))
        else {
            return Err("A folder path cannot be represented on one line");
        };
        let separator = usize::from(!output.is_empty());
        if output
            .len()
            .saturating_add(separator)
            .saturating_add(line.len())
            > FOLDER_TAB_PATH_LIST_LIMIT
        {
            return Err("Folder path lists are limited to 64 KiB");
        }
        if separator != 0 {
            output.push('\n');
        }
        output.push_str(line);
    }
    Ok(output)
}

pub(super) fn format_folder_tab_urls(paths: &[PathBuf]) -> Result<String, &'static str> {
    if paths.iter().any(|path| !path.is_absolute()) {
        return Err("Folder links require absolute paths");
    }
    #[cfg(windows)]
    let output = paths
        .iter()
        .map(|path| {
            crate::clipboard::windows_drive_file_url(path)
                .ok_or("Folder links require a local drive path representable as UTF-8")
        })
        .collect::<Result<Vec<_>, _>>()?
        .join("\n");
    #[cfg(not(windows))]
    let output = crate::clipboard::format(paths, crate::clipboard::PathStyle::FileUrl, None);
    if output.len() > FOLDER_TAB_PATH_LIST_LIMIT {
        return Err("Folder link lists are limited to 64 KiB");
    }
    Ok(output)
}

fn folder_tab_path(line: &str) -> Result<PathBuf, &'static str> {
    if crate::pathname::is_file_url(line) {
        return crate::pathname::parse_local_file_url(line)
            .map_err(|_| "Enter a valid local file URL for an absolute folder path");
    }
    let path = PathBuf::from(line);
    if !path.is_absolute() || line.contains(['\r', '\0']) {
        return Err("Enter one absolute folder path or local file URL per line");
    }
    Ok(path)
}

pub(super) fn folder_tab_paths(
    input: &str,
    free: usize,
    mut open_paths: Option<impl Iterator<Item = PathBuf>>,
) -> Result<Vec<PathBuf>, &'static str> {
    if input.len() > FOLDER_TAB_PATH_LIST_LIMIT {
        return Err("Folder path lists are limited to 64 KiB");
    }
    let mut paths = Vec::new();
    let mut seen = open_paths
        .as_mut()
        .map(|paths| paths.collect::<std::collections::HashSet<_>>());
    for line in input.lines().filter(|line| !line.is_empty()) {
        let path = folder_tab_path(line)?;
        if let Some(seen) = &mut seen
            && !seen.insert(path.clone())
        {
            continue;
        }
        if paths.len() == free {
            return Err("Free enough tab slots for the entire list");
        }
        paths.push(path);
    }
    Ok(paths)
}

#[derive(Clone, Debug)]
struct FolderTabDrag {
    side: ActivePanel,
    from: usize,
    revision: u64,
    path: PathBuf,
    can_transfer: bool,
}
#[derive(Clone, Debug)]
struct FolderTabTransfer {
    binding: FolderTabDrag,
    position: usize,
}
const TAB_TRANSFER: &str = "folder-tab-cross-pane-transfer";
fn tab_drag_drop(
    ui: &egui::Ui,
    response: &egui::Response,
    side: ActivePanel,
    index: usize,
    revision: u64,
    path: &std::path::Path,
    can_transfer: bool,
) -> Option<(FolderTabDrag, usize)> {
    response.dnd_set_drag_payload(FolderTabDrag {
        side,
        from: index,
        revision,
        path: path.into(),
        can_transfer,
    });
    let payload = response.dnd_hover_payload::<FolderTabDrag>()?;
    if (payload.side != side && !payload.can_transfer) || payload.revision != revision {
        ui.ctx().set_cursor_icon(egui::CursorIcon::NotAllowed);
        return None;
    }
    let after = ui
        .input(|input| input.pointer.interact_pos())
        .is_some_and(|pos| pos.x > response.rect.center().x);
    let boundary = index + usize::from(after);
    let to = boundary.saturating_sub(usize::from(payload.side == side && payload.from < boundary));
    let x = if after {
        response.rect.right()
    } else {
        response.rect.left()
    };
    ui.painter().vline(
        x,
        response.rect.y_range(),
        egui::Stroke::new(2.0, ui.visuals().selection.stroke.color),
    );
    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    response
        .dnd_release_payload::<FolderTabDrag>()
        .map(|payload| ((*payload).clone(), to))
}
const TAB_CLOSE_WIDTH: f32 = 18.0;

fn folder_tab_button(
    ui: &mut egui::Ui,
    button: egui::Button<'_>,
    close_name: Option<&str>,
) -> (egui::Response, bool) {
    let Some(name) = close_name else {
        return (ui.add(button), false);
    };
    let close_slot = egui::Id::new("folder-tab-close-slot");
    let tab = button
        .right_text(egui::Atom::custom(
            close_slot,
            egui::vec2(TAB_CLOSE_WIDTH, 16.0),
        ))
        .atom_ui(ui);
    let Some(close_rect) = tab.rect(close_slot) else {
        return (tab.response, false);
    };
    let close = ui.interact(close_rect, tab.id.with("close"), egui::Sense::click());
    let label = format!("Close folder tab: {name}");
    close.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, close.enabled(), &label)
    });
    let visuals = ui.style().interact(&close);
    if close.hovered() || close.has_focus() {
        ui.painter()
            .rect_filled(close.rect.shrink(1.0), 3.0, visuals.bg_fill);
    }
    ui.painter().text(
        close.rect.center(),
        egui::Align2::CENTER_CENTER,
        "×",
        egui::TextStyle::Button.resolve(ui.style()),
        visuals.text_color(),
    );
    let clicked = close.on_hover_text(label).clicked();
    (tab.response, clicked)
}

fn show_folder_tab_strip(
    ui: &mut egui::Ui,
    side: ActivePanel,
    wrap: bool,
    draw: impl FnOnce(&mut egui::Ui),
) -> Option<egui::scroll_area::ScrollAreaOutput<()>> {
    if wrap {
        draw(ui);
        None
    } else {
        Some(
            egui::ScrollArea::horizontal()
                .id_salt(("folder_tabs", side))
                .max_height(28.0)
                .show(ui, |ui| {
                    ui.horizontal(draw);
                }),
        )
    }
}

fn tab_drag_targets(ctx: &egui::Context, side: ActivePanel, revision: u64) -> bool {
    egui::DragAndDrop::payload::<FolderTabDrag>(ctx).is_some_and(|payload| {
        (payload.side == side || payload.can_transfer) && payload.revision == revision
    })
}

fn auto_scroll_tab_drag(
    ui: &egui::Ui,
    output: &egui::scroll_area::ScrollAreaOutput<()>,
    side: ActivePanel,
    revision: u64,
    file_drag: bool,
) -> bool {
    if !file_drag && !tab_drag_targets(ui.ctx(), side, revision) {
        return false;
    }
    let Some(pos) = ui.input(|input| input.pointer.interact_pos()) else {
        return false;
    };
    if !output.inner_rect.contains(pos) {
        return false;
    }
    let direction = if pos.x < output.inner_rect.left() + 24.0 {
        -1.0
    } else if pos.x > output.inner_rect.right() - 24.0 {
        1.0
    } else {
        return false;
    };
    let mut state = output.state;
    let offset = (state.offset.x + direction * 360.0 * ui.input(|input| input.stable_dt).min(0.05))
        .clamp(
            0.0,
            (output.content_size.x - output.inner_rect.width()).max(0.0),
        );
    if offset != state.offset.x {
        state.offset.x = offset;
        state.store(ui.ctx(), output.id);
        ui.ctx().request_repaint();
        true
    } else {
        false
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ClosedTabAction {
    Reopen(usize),
    ReopenInBackground(usize),
    ReopenMatches(ActivePanel, Vec<usize>),
    ReopenInOtherPane(usize),
    FindOpenCopies(usize),
    Forget(usize),
    Clear,
}

fn closed_tabs_popup_id(side: ActivePanel) -> egui::Id {
    egui::Id::new(("closed-folder-tabs-popup", side))
}

fn folder_tab_bar_visible(
    ctx: &egui::Context,
    side: ActivePanel,
    hide_single: bool,
    tab_count: usize,
    dragging: bool,
) -> bool {
    !hide_single
        || tab_count > 1
        || dragging
        || ctx.data(|data| {
            data.get_temp::<ActivePanel>(egui::Id::new("open-closed-tabs-menu")) == Some(side)
        })
        || egui::Popup::is_id_open(ctx, closed_tabs_popup_id(side))
}

pub(super) fn request_closed_tabs_menu(ctx: &egui::Context, side: ActivePanel) {
    ctx.data_mut(|data| data.insert_temp(egui::Id::new("open-closed-tabs-menu"), side));
    ctx.request_repaint();
}

pub(super) fn matching_closed_tabs<'a>(
    snapshot: &'a crate::workspace::tabs::SavedTabs,
    folded_query: &'a str,
    folder: Option<&'a std::path::Path>,
) -> impl Iterator<Item = (usize, &'a crate::workspace::tabs::SavedClosedTab)> {
    snapshot
        .closed
        .iter()
        .enumerate()
        .rev()
        .filter(move |(_, closed)| folder.is_none_or(|folder| closed.tab.path == folder))
        .filter(move |(_, closed)| {
            folded_query.is_empty()
                || closed
                    .tab
                    .display_title()
                    .to_lowercase()
                    .contains(folded_query)
                || closed
                    .tab
                    .path
                    .to_string_lossy()
                    .to_lowercase()
                    .contains(folded_query)
        })
}

fn closed_tabs_menu(
    ui: &mut egui::Ui,
    snapshot: &crate::workspace::tabs::SavedTabs,
    side: ActivePanel,
    other_free: usize,
) -> Option<ClosedTabAction> {
    let requested = ui.ctx().data_mut(|data| {
        let id = egui::Id::new("open-closed-tabs-menu");
        let requested = data.get_temp::<ActivePanel>(id) == Some(side);
        if requested {
            data.remove::<ActivePanel>(id);
        }
        requested
    });
    if snapshot.closed.is_empty() {
        return None;
    }
    let mut action = None;
    let response = ui.button(format!("Closed ({})", snapshot.closed.len()));
    let mut popup = egui::Popup::menu(&response).id(closed_tabs_popup_id(side));
    if requested {
        popup = popup.open_memory(egui::SetOpenCommand::Bool(true));
    }
    popup.close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            let search_id = ui.id().with(("closed-tab-search", side));
            let mut search = ui
                .ctx()
                .data(|d| d.get_temp::<String>(search_id))
                .unwrap_or_default();
            let selection_id = search_id.with("selected-row");
            let movement = if ui.memory(|memory| memory.has_focus(search_id)) {
                ui.input_mut(|input| {
                    let down = input.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown);
                    let up = input.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp);
                    down as isize - up as isize
                })
            } else {
                0
            };
            let keyboard_action = if ui.memory(|memory| memory.has_focus(search_id)) {
                ui.input_mut(|input| {
                    if input.consume_key(egui::Modifiers::SHIFT, egui::Key::Enter) {
                        (other_free > 0).then_some(ClosedTabAction::ReopenInOtherPane as fn(usize) -> ClosedTabAction)
                    } else if input.consume_key(egui::Modifiers::NONE, egui::Key::Enter) {
                        (snapshot.entries.len() < crate::workspace::tabs::MAX_TABS)
                            .then_some(ClosedTabAction::Reopen as fn(usize) -> ClosedTabAction)
                    } else {
                        None
                    }
                })
            } else {
                None
            };
            let search_field = ui.add(
                egui::TextEdit::singleline(&mut search)
                    .id(search_id)
                    .char_limit(128)
                    .hint_text("Filter by title or path"),
            );
            if requested {
                search_field.request_focus();
            }
            #[cfg(test)]
            ui.ctx().data_mut(|d| {
                d.insert_temp(egui::Id::new("closed-tab-search-field"), search_field.rect)
            });
            #[cfg(not(test))]
            let _ = search_field;
            ui.ctx()
                .data_mut(|d| d.insert_temp(search_id, search.clone()));
            let query = search.trim().to_lowercase();
            let matches: Vec<_> = matching_closed_tabs(snapshot, &query, None).collect();
            let selected = if requested || search_field.changed() {
                0
            } else {
                ui.ctx().data(|data| data.get_temp::<usize>(selection_id)).unwrap_or(0)
            }
            .saturating_add_signed(movement)
            .min(matches.len().saturating_sub(1));
            ui.ctx().data_mut(|data| data.insert_temp(selection_id, selected));
            if let (Some((index, _)), Some(action_for_index)) = (matches.get(selected), keyboard_action) {
                action = Some(action_for_index(*index));
            }
            egui::ScrollArea::vertical()
                .max_height(320.0)
                .show(ui, |ui| {
                    for (row, (index, closed)) in matches.iter().copied().enumerate() {
                        let title = closed.tab.display_title();
                        ui.push_id(index, |ui| {
                            ui.horizontal(|ui| {
                                let entry = ui.add_enabled(
                                    snapshot.entries.len() < crate::workspace::tabs::MAX_TABS,
                                    egui::Button::new(format!(
                                        "Reopen {}",
                                        crate::display_name::truncate_preserving_extension(
                                            &title, 32
                                        )
                                    )).selected(row == selected),
                                );
                                if row == selected && movement != 0 {
                                    entry.scroll_to_me(None);
                                }
                                entry.widget_info(|| {
                                    egui::WidgetInfo::labeled(
                                        egui::WidgetType::Button,
                                        entry.enabled(),
                                        format!(
                                            "Reopen closed folder tab: {title}, {}",
                                            closed.tab.path.display()
                                        ),
                                    )
                                });
                                #[cfg(any(test, feature = "visual-qa"))]
                                ui.ctx().data_mut(|d| {
                                    d.insert_temp(
                                        egui::Id::new(("closed-tab-reopen", side, index)),
                                        entry.rect,
                                    )
                                });
                                let entry = entry.on_hover_text(format!(
                                    "{}\nMiddle-click to reopen in the background",
                                    closed.tab.path.display()
                                ));
                                if entry.clicked_by(egui::PointerButton::Middle) {
                                    action = Some(ClosedTabAction::ReopenInBackground(index));
                                } else if entry.clicked() {
                                    action = Some(ClosedTabAction::Reopen(index));
                                }
                                let other = ui.add_enabled(
                                    other_free > 0,
                                    egui::Button::new("Other pane"),
                                ).on_hover_text("Restore this tab in the other pane without switching folders");
                                other.widget_info(|| {
                                    egui::WidgetInfo::labeled(
                                        egui::WidgetType::Button,
                                        other.enabled(),
                                        format!("Reopen {title} in the other pane"),
                                    )
                                });
                                #[cfg(test)]
                                ui.ctx().data_mut(|data| {
                                    data.insert_temp(egui::Id::new(("closed-tab-other", side, index)), other.rect);
                                });
                                if other.clicked() {
                                    action = Some(ClosedTabAction::ReopenInOtherPane(index));
                                }
                                let find = ui.button("Find open tabs").on_hover_text(
                                    format!("Find open tabs for {title} in both panes"),
                                );
                                #[cfg(test)]
                                ui.ctx().data_mut(|data| {
                                    data.insert_temp(egui::Id::new(("closed-tab-find", side, index)), find.rect);
                                });
                                if find.clicked() {
                                    action = Some(ClosedTabAction::FindOpenCopies(index));
                                }
                                let forget = ui.button("Forget").on_hover_text(
                                    "Remove this history entry; files are unchanged",
                                );
                                forget.widget_info(|| {
                                    egui::WidgetInfo::labeled(
                                        egui::WidgetType::Button,
                                        forget.enabled(),
                                        format!("Forget closed folder tab: {title}"),
                                    )
                                });
                                #[cfg(any(test, feature = "visual-qa"))]
                                ui.ctx().data_mut(|d| {
                                    d.insert_temp(
                                        egui::Id::new(("closed-tab-forget", side, index)),
                                        forget.rect,
                                    )
                                });
                                if forget.clicked() {
                                    action = Some(ClosedTabAction::Forget(index));
                                }
                            })
                        });
                    }
                });
            if matches.is_empty() {
                ui.weak("No matching closed tabs");
            }
            ui.separator();
            if matches.len() > 1 {
                let free = crate::workspace::tabs::MAX_TABS.saturating_sub(snapshot.entries.len());
                for (label, destination, free) in [
                    ("Reopen matches in background", side, free),
                    ("Reopen matches in other pane", side.other(), other_free),
                ] {
                    if ui.add_enabled(
                        matches.len() <= free,
                        egui::Button::new(format!("{label} ({})", matches.len())),
                    ).on_disabled_hover_text("Free enough tab slots to restore every match")
                        .clicked()
                    {
                        action = Some(ClosedTabAction::ReopenMatches(
                            destination,
                            matches.iter().map(|(index, _)| *index).collect(),
                        ));
                    }
                }
            }
            let clear = ui
                .button("Clear history")
                .on_hover_text("Clear all closed tabs in this pane");
            #[cfg(any(test, feature = "visual-qa"))]
            ui.ctx()
                .data_mut(|d| d.insert_temp(egui::Id::new(("closed-tab-clear", side)), clear.rect));
            if clear.clicked() {
                action = Some(ClosedTabAction::Clear);
            }
            ui.small("↑/↓ Select · Enter Reopen · Shift+Enter Other pane");
            if action.is_some() {
                ui.close();
            }
        });
    #[cfg(any(test, feature = "visual-qa"))]
    ui.ctx()
        .data_mut(|d| d.insert_temp(egui::Id::new(("closed-tab-menu", side)), response.rect));
    let _ = (side, response);
    action
}

impl App {
    pub(super) fn copy_folder_tab_path_list(
        &mut self,
        paths: &[PathBuf],
        urls: bool,
        ctx: &egui::Context,
    ) {
        if paths.is_empty() {
            return;
        }
        let result = if urls {
            format_folder_tab_urls(paths)
        } else {
            format_folder_tab_paths(paths.iter().map(PathBuf::as_path))
        };
        match result {
            Ok(text) => self.write_clipboard(
                &text,
                if urls {
                    "folder links"
                } else {
                    "folder tab paths"
                },
                ctx,
            ),
            Err(error) => self.toast(ctx, crate::toasts::ToastKind::Error, error, false),
        }
    }

    /// Both panes have rendered before a cross-pane move can replace either owner.
    pub(super) fn apply_tab_drag_transfer(&mut self, ctx: &egui::Context) {
        let Some(request) = ctx.data_mut(|data| {
            let id = egui::Id::new(TAB_TRANSFER);
            let request = data.get_temp::<FolderTabTransfer>(id);
            data.remove::<FolderTabTransfer>(id);
            request
        }) else {
            return;
        };
        let binding = request.binding;
        let visible_changed = self.ws.active_tab_index(binding.side) == binding.from;
        if self.ws.transfer_tab_captured(
            binding.side,
            binding.from,
            request.position,
            binding.revision,
            &binding.path,
        ) {
            self.ui.cancel_context_menu();
            if visible_changed {
                self.compare_cache = None;
                if self.ws.active == binding.side {
                    self.ui.type_ahead = None;
                    self.ui.chord = None;
                }
            }
            ctx.request_repaint();
        }
    }

    /// Applies tab changes after rendering the strip so no row can retarget an action mid-loop.
    pub(super) fn render_folder_tabs(
        &mut self,
        ui: &mut egui::Ui,
        side: ActivePanel,
        dragging: bool,
    ) -> bool {
        let revision = self.ws.tab_revision();
        if !folder_tab_bar_visible(
            ui.ctx(),
            side,
            self.hide_single_folder_tab_bar,
            self.ws.tab_count(side),
            dragging || tab_drag_targets(ui.ctx(), side, revision),
        ) {
            return false;
        }
        let snapshot = self.ws.tab_snapshot(side);
        let can_transfer = snapshot.entries.len() > 1
            && self.ws.tab_count(side.other()) < crate::workspace::tabs::MAX_TABS;
        let mut drag_move = None;
        let mut drop_folders = false;
        let mut file_drop_tab = None;
        let mut scrolling_tabs = false;
        let reveal_key = egui::Id::new(("folder_tab_reveal", side));
        let active_binding = (
            snapshot.active,
            snapshot.entries[snapshot.active].path.clone(),
            snapshot.entries[snapshot.active].full_path_label,
        );
        let reveal_active = ui.ctx().data_mut(|data| {
            let changed = data.get_temp::<(usize, PathBuf, bool)>(reveal_key).as_ref()
                != Some(&active_binding);
            data.insert_temp(reveal_key, active_binding);
            changed
        });
        let mut select = None;
        let mut close = false;
        let mut close_at = None;
        let mut duplicate_at = None;
        let mut copy_other_at = None;
        let mut show_other_at = None;
        let mut copy_path_at = None;
        let mut copy_all_paths = false;
        let mut rename_title = None;
        let mut protection_change = None;
        let mut pin_change = None;
        let mut reset_return_point = None;
        let mut go_to_return_point = None;
        let mut open_return_point = None;
        let mut path_label_change = None;
        let mut transfer_tab = None;
        let mut new_tab = false;
        let mut background_tab = None;
        let mut background_tabs = None;
        let background_folder = match side {
            ActivePanel::Left => &self.ws.left,
            ActivePanel::Right => &self.ws.right,
        }
        .cursor_entry()
        .filter(|entry| entry.is_dir)
        .map(|entry| entry.path.clone());
        let mut move_tab = None;
        let mut deduplicate = false;
        let mut sort_tabs = None;
        let mut copy_tabs = false;
        let mut open_other = false;
        let can_copy_tabs = self.ws.can_copy_tabs_to_other(side);
        let mut close_group = None;
        let mut close_left = None;
        let mut close_folder_copies = None;
        let mut show_folder_copies = None;
        let mut reopen = None;
        let mut history_action = None;
        let duplicate_count = self.ws.duplicate_tab_count(side);
        let wrap_tabs = self.wrap_folder_tabs;
        let per_tab_close = self.show_tab_close_buttons;
        egui::Frame::NONE
            .fill(self.colors.bg_card)
            .inner_margin(egui::Margin::symmetric(6, 3))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                let draw = |ui: &mut egui::Ui| {
                    let new = ui.add_enabled(
                        snapshot.entries.len() < crate::workspace::tabs::MAX_TABS,
                        egui::Button::new("+"),
                    );
                    if dragging
                        && self.ws.drag_session().is_some()
                        && ui.rect_contains_pointer(new.rect)
                        && !egui::Popup::is_any_open(ui.ctx())
                    {
                        ui.painter().rect_stroke(
                            new.rect,
                            4.0,
                            egui::Stroke::new(1.0, self.colors.text_primary),
                            egui::StrokeKind::Inside,
                        );
                        drop_folders = ui.input(|input| input.pointer.primary_released());
                    }
                    new.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::WidgetType::Button,
                            new.enabled(),
                            "New folder tab",
                        )
                    });
                    #[cfg(feature = "visual-qa")]
                    ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("folder-tab-new", side)), new.rect));
                    egui::Popup::context_menu(&new)
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                        .show(|ui| {
                        let background = ui.add_enabled(background_folder.is_some(), egui::Button::new("Open highlighted folder in background tab"));
                        #[cfg(feature = "visual-qa")]
                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("folder-tab-open-background", side)), background.rect));
                        if background.clicked() { background_tab = background_folder.clone(); ui.close(); }
                        ui.separator();
                        let id = ui.id().with(("folder-tab-path-list", side));
                        let mut input = ui.ctx().data(|data| data.get_temp::<String>(id)).unwrap_or_default();
                        ui.label("Paste one folder path or local file URL per line");
                        ui.add(egui::TextEdit::multiline(&mut input).desired_rows(3).desired_width(260.0));
                        let free = crate::workspace::tabs::MAX_TABS.saturating_sub(snapshot.entries.len());
                        let skip_id = id.with("skip-open");
                        let mut skip_open = ui.ctx().data(|data| data.get_temp::<bool>(skip_id)).unwrap_or(false);
                        ui.checkbox(&mut skip_open, "Skip already open folders and repeats");
                        ui.ctx().data_mut(|data| data.insert_temp(skip_id, skip_open));
                        let open_paths = skip_open.then(|| snapshot.entries.iter().map(|tab| tab.path.clone()));
                        let parsed = folder_tab_paths(&input, free, open_paths);
                        if skip_open && input.lines().any(|line| !line.is_empty())
                            && parsed.as_ref().is_ok_and(Vec::is_empty)
                        {
                            ui.weak("All listed folders are already open");
                        }
                        if let Err(error) = &parsed {
                            ui.colored_label(self.colors.accent_red, *error);
                        }
                        if ui.add_enabled(
                            parsed.as_ref().is_ok_and(|paths| !paths.is_empty()),
                            egui::Button::new("Open listed folders in background"),
                        ).clicked() && let Ok(paths) = parsed {
                            background_tabs = Some(paths);
                            ui.ctx().data_mut(|data| data.remove::<String>(id));
                            ui.close();
                        } else {
                            ui.ctx().data_mut(|data| data.insert_temp(id, input));
                        }
                    });
                    new_tab = new.on_hover_text("New folder tab (Cmd+T); drop folders here to open background tabs").clicked();
                    if !per_tab_close && snapshot.entries.len() > 1 {
                        let close_button = ui.add_enabled(!snapshot.entries[snapshot.active].close_protected, egui::Button::new("×"));
                        close_button.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::WidgetType::Button,
                                close_button.enabled(),
                                "Close active folder tab",
                            )
                        });
                        close = close_button
                            .on_hover_text("Close active folder tab (Cmd+Shift+W)")
                            .clicked();
                    }
                    history_action = closed_tabs_menu(ui, &snapshot, side, crate::workspace::tabs::MAX_TABS.saturating_sub(self.ws.tab_count(side.other())));
                    let strip = show_folder_tab_strip(ui, side, wrap_tabs, |ui| {
                                for (index, tab) in snapshot.entries.iter().enumerate() {
                                    let name = tab.display_title();
                                    let label = format!(
                                        "{}{}{} {}",
                                        if tab.pinned_path.is_some() { "[P] " } else { "" },
                                        if tab.close_protected { "*" } else { "" },
                                        index + 1,
                                        if tab.full_path_label { crate::display_name::truncate_path(&name, 40) } else { crate::display_name::truncate_preserving_extension(&name, 18) }
                                    );
                                    let button = egui::Button::selectable(index == snapshot.active, label)
                                        .sense(egui::Sense::CLICK | egui::Sense::DRAG);
                                    let can_close = snapshot.entries.len() > 1 && !tab.close_protected;
                                    let (button, close_clicked) = folder_tab_button(
                                        ui,
                                        if wrap_tabs { button.truncate() } else { button },
                                        (per_tab_close && can_close).then_some(name.as_ref()),
                                    );
                                    if close_clicked {
                                        close_at = Some(index);
                                    }
                                    if let Some(request)=tab_drag_drop(ui,&button,side,index,revision,&tab.path,can_transfer) {drag_move=Some(request);}
                                    if dragging && button.contains_pointer()
                                        && !egui::Popup::is_any_open(ui.ctx())
                                        && self.ws.drag_session().is_some()
                                    {
                                        file_drop_tab = Some((index, tab.path.clone()));
                                        ui.painter().rect_stroke(
                                            button.rect,
                                            4.0,
                                            egui::Stroke::new(1.0, self.colors.accent),
                                            egui::StrokeKind::Inside,
                                        );
                                    }
                                    button.widget_info(|| {
                                        egui::WidgetInfo::selected(
                                            egui::WidgetType::SelectableLabel,
                                            button.enabled(),
                                            index == snapshot.active,
                                            format!(
                                                "Folder tab {}: {} ({})",
                                                index + 1,
                                                name,
                                                tab.path.display()
                                            ),
                                        )
                                    });
                                    #[cfg(any(test,feature = "visual-qa"))]
                                    ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("folder-tab-anchor", side, index)), button.rect));
                                    if button.clicked_by(egui::PointerButton::Middle) && can_close { close_at = Some(index); }
                                    let title_id = egui::Id::new(("folder-tab-title-draft", side, index, &tab.path));
                                    if button.clicked_by(egui::PointerButton::Secondary) {
                                        ui.ctx().data_mut(|data| data.remove::<String>(title_id));
                                    }
                                    egui::Popup::context_menu(&button)
                                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                                        .show(|ui| {
                                        let mut pinned = tab.pinned_path.is_some();
                                        let pin = ui.checkbox(&mut pinned, "Return to pinned folder on activation")
                                            .on_hover_text(tab.pinned_path.as_ref().map_or_else(|| "Pin this tab's current folder. Navigation stays available; switching away and back returns here.".into(), |p| format!("Pinned folder: {}\nUnpin to keep the current location when switching tabs.",p.display())));
                                        #[cfg(any(test, feature = "visual-qa"))]
                                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("folder-tab-pin", side)), pin.rect));
                                        if pin.changed() { pin_change = Some((index, pinned)); }
                                        if let Some(point) = tab.return_point.as_ref().filter(|point| *point != &tab.path) {
                                            if index == snapshot.active
                                                && ui.button("Go to return point")
                                                    .on_hover_text(point.display().to_string())
                                                    .clicked()
                                            {
                                                go_to_return_point = Some((index, tab.path.clone()));
                                                ui.close();
                                            }
                                            if ui.add_enabled(
                                                snapshot.entries.len() < crate::workspace::tabs::MAX_TABS,
                                                egui::Button::new("Open return point in background"),
                                            )
                                            .on_hover_text(point.display().to_string())
                                            .on_disabled_hover_text("This pane has no free tab slots.")
                                            .clicked()
                                            {
                                                open_return_point = Some((index, tab.path.clone(), point.clone()));
                                                ui.close();
                                            }
                                            if ui.button("Reset return point to this folder")
                                                .on_hover_text(format!("Current return point: {}", point.display()))
                                                .clicked()
                                            {
                                                reset_return_point = Some((index, tab.path.clone()));
                                                ui.close();
                                            }
                                        }
                                        let mut protected = tab.close_protected;
                                        let protect = ui.checkbox(&mut protected, "Protect from closing");
                                        #[cfg(feature = "visual-qa")]
                                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("folder-tab-protect", side)), protect.rect));
                                        if protect.changed() { protection_change = Some((index, protected)); }
                                        let mut full_path = tab.full_path_label;
                                        let path_label = ui.checkbox(&mut full_path, "Show full folder path")
                                            .on_hover_text("Use a compact path label on this tab; keep its custom title for switching back");
                                        #[cfg(feature = "visual-qa")]
                                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("folder-tab-full-path", side)), path_label.rect));
                                        if path_label.changed() { path_label_change = Some((index, full_path)); ui.close(); }
                                        let mut title = ui.ctx().data(|data| data.get_temp::<String>(title_id))
                                            .unwrap_or_else(|| tab.title.clone().unwrap_or_default());
                                        ui.label("Tab title");
                                        let edit = ui.add(egui::TextEdit::singleline(&mut title).char_limit(64).hint_text("Use folder name").desired_width(240.0));
                                        #[cfg(feature = "visual-qa")]
                                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("folder-tab-title-input", side)), edit.rect));
                                        ui.ctx().data_mut(|data| data.insert_temp(title_id, title.clone()));
                                        ui.horizontal(|ui| {
                                            let save = ui.add_enabled(crate::workspace::tabs::valid_tab_title(&title), egui::Button::new("Save title"));
                                            #[cfg(feature = "visual-qa")]
                                            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("folder-tab-title-save", side)), save.rect));
                                            if save.clicked() || (edit.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)) && crate::workspace::tabs::valid_tab_title(&title)) {
                                                rename_title = Some((index, title.clone()));
                                                ui.ctx().data_mut(|data| data.remove::<String>(title_id));
                                                ui.close();
                                            }
                                            if ui.add_enabled(tab.title.is_some(), egui::Button::new("Use folder name")).clicked() {
                                                rename_title = Some((index, String::new()));
                                                ui.ctx().data_mut(|data| data.remove::<String>(title_id));
                                                ui.close();
                                            }
                                        });
                                        ui.separator();
                                        if ui.button("Copy this folder path").clicked() {
                                            copy_path_at = Some(index);
                                            ui.close();
                                        }
                                        if ui.button("Copy all open folder tab paths").clicked() {
                                            copy_all_paths = true;
                                            ui.close();
                                        }
                                        let transfer = ui.add_enabled(snapshot.entries.len() > 1 && self.ws.tab_count(side.other()) < crate::workspace::tabs::MAX_TABS, egui::Button::new("Move this folder tab to other pane"))
                                            .on_disabled_hover_text("Keep one tab here and leave room in the other pane (eight tabs maximum)")
                                            .on_hover_text("Move this tab with its selection, filter and history into a background tab in the other pane");
                                        #[cfg(feature = "visual-qa")]
                                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("folder-tab-transfer", side)), transfer.rect));
                                        if transfer.clicked() { transfer_tab = Some(index); ui.close(); }

                                        let duplicate = ui.add_enabled(snapshot.entries.len() < crate::workspace::tabs::MAX_TABS, egui::Button::new("Duplicate this folder tab"))
                                            .on_disabled_hover_text("Each pane supports up to eight tabs")
                                            .on_hover_text("Copy this tab's folder and view settings beside it in the background; keep the current folder and focus");
                                        #[cfg(feature = "visual-qa")]
                                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("folder-tab-duplicate", side)), duplicate.rect));
                                        if duplicate.clicked() { duplicate_at = Some(index); ui.close(); }
                                        if ui.add_enabled(
                                            self.ws.can_show_folder_tab_in_other_pane(side, &tab.path),
                                            egui::Button::new("Show this folder in other pane"),
                                        )
                                        .on_hover_text("Switch the other pane to this folder. Reuse an open tab or create a new one.")
                                        .clicked()
                                        {
                                            show_other_at = Some(index);
                                            ui.close();
                                        }
                                        let copy_other = ui.add_enabled(
                                            self.ws.tab_count(side.other()) < crate::workspace::tabs::MAX_TABS,
                                            egui::Button::new("Copy this folder tab to other pane"),
                                        )
                                        .on_disabled_hover_text("The other pane already has eight tabs")
                                        .on_hover_text("Create a background copy in the other pane");
                                        if copy_other.clicked() {
                                            copy_other_at = Some(index);
                                            ui.close();
                                        }


                                        if ui.add_enabled(snapshot.entries.len() > 1 && !tab.close_protected, egui::Button::new("Close this folder tab")).clicked() { close_at = Some(index); ui.close(); }
                                        ui.checkbox(&mut self.double_click_closes_tab, "Double-click to close folder tabs")
                                            .on_hover_text("Applies to both panes. Protected tabs and the last tab in a pane stay open.");
                                        ui.checkbox(
                                            &mut self.open_folder_shortcut_in_foreground,
                                            "Cmd+Up switches to the new folder tab",
                                        ).on_hover_text("Applies to the highlighted-folder shortcut in both panes.");
                                        ui.separator();

                                        let copy = ui.add_enabled(can_copy_tabs, egui::Button::new("Copy all folder tabs to other pane"))
                                            .on_hover_text(if can_copy_tabs { "Copy the whole group beside the other pane's current tab; both current folders stay open" } else { "The other pane needs room for the whole group (eight tabs maximum)" });
                                        #[cfg(feature = "visual-qa")]
                                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("folder-tabs-copy-other", side)), copy.rect));
                                        if copy.clicked() { copy_tabs = true; ui.close(); }
                                        let open = ui.add_enabled(background_folder.is_some(), egui::Button::new("Open highlighted folder in other pane"))
                                            .on_hover_text("Open the current pane's highlighted folder in the other pane's active tab; keep focus here");
                                        #[cfg(feature = "visual-qa")]
                                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("folder-open-other", side)), open.rect));
                                        if open.clicked() { open_other = true; ui.close(); }

                                        ui.separator();
                                        let folder_copy_count = snapshot.entries.iter().enumerate().filter(|(peer, other)| {
                                            *peer != index && other.path == tab.path && !other.close_protected
                                        }).count();
                                        if ui.button("Find tabs for this folder").clicked() {
                                            show_folder_copies = Some(index);
                                            ui.close();
                                        }
                                        if ui.add_enabled(
                                            folder_copy_count > 0,
                                            egui::Button::new(format!("Close other copies of this folder ({folder_copy_count})")),
                                        ).on_hover_text("Keep this tab and every protected tab.").clicked() {
                                            close_folder_copies = Some(index);
                                            ui.close();
                                        }
                                        let (closable_left, closable_right) = snapshot.closable_sides(index);
                                        let close_others = ui.add_enabled(closable_left + closable_right > 0, egui::Button::new("Close other folder tabs"));
                                        #[cfg(feature = "visual-qa")]
                                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("folder-tab-close-others", side)), close_others.rect));
                                        if close_others.clicked() {
                                            close_group = Some((index, true));
                                            ui.close();
                                        }
                                        let close_prefix = ui.add_enabled(closable_left > 0, egui::Button::new("Close folder tabs to the left"));
                                        #[cfg(feature = "visual-qa")]
                                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("folder-tab-close-left", side)), close_prefix.rect));
                                        if close_prefix.clicked() {
                                            close_left = Some(index);
                                            ui.close();
                                        }
                                        let close_right = ui.add_enabled(closable_right > 0, egui::Button::new("Close folder tabs to the right"));
                                        #[cfg(feature = "visual-qa")]
                                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("folder-tab-close-right", side)), close_right.rect));
                                        if close_right.clicked() {
                                            close_group = Some((index, false));
                                            ui.close();
                                        }
                                        ui.separator();
                                        if ui.add_enabled(index > 0, egui::Button::new("Move tab left")).clicked() {
                                            move_tab = Some((index, index - 1));
                                            ui.close();
                                        }
                                        if ui.add_enabled(index + 1 < snapshot.entries.len(), egui::Button::new("Move tab right")).clicked() {
                                            move_tab = Some((index, index + 1));
                                            ui.close();
                                        }
                                        ui.separator();
                                        for (label, sort) in [
                                            ("Sort folder tabs by title", crate::workspace::tabs::TabSort::Title),
                                            ("Group protected folder tabs first", crate::workspace::tabs::TabSort::ProtectedFirst),
                                            ("Sort folder tabs by path", crate::workspace::tabs::TabSort::Path),
                                        ] {
                                            if ui.add_enabled(snapshot.entries.len() > 1, egui::Button::new(label)).clicked() {
                                                sort_tabs = Some(sort);
                                                ui.close();
                                            }
                                        }
                                        let dedup = ui.add_enabled(duplicate_count > 0, egui::Button::new("Close duplicate folder tabs")).on_hover_text("Keep protected tabs, then custom titles; among equal choices keep the active tab, then the first");
                                        #[cfg(feature = "visual-qa")]
                                        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("folder-tab-deduplicate", side)), dedup.rect));
                                        if dedup.clicked() {
                                            deduplicate = true;
                                            ui.close();
                                        }
                                    });
                                    if !wrap_tabs && reveal_active && index == snapshot.active {
                                        button.scroll_to_me(Some(egui::Align::Center));
                                    }
                                    let double_clicked = button.double_clicked_by(egui::PointerButton::Primary);
                                    if button
                                        .on_hover_text(format!("{}\n{}\nDrag to reorder or move to the other pane\nDrop files here to transfer into this folder; hold to open the tab\nAlt+{} to switch in the active pane\nAlt-click to duplicate this tab\n{}", name, tab.path.display(), index + 1, if tab.close_protected { "Protected from closing; change in this tab menu" } else { "Middle-click to close this tab" }))
                                        .clicked()
                                    {
                                        let modifiers = ui.input(|input| input.modifiers);
                                        if self.double_click_closes_tab
                                            && modifiers.is_none()
                                            && double_clicked
                                            && snapshot.entries.len() > 1
                                            && !tab.close_protected
                                        {
                                            close_at = Some(index);
                                        } else if modifiers == egui::Modifiers::ALT {
                                            if snapshot.entries.len() < crate::workspace::tabs::MAX_TABS {
                                                duplicate_at = Some(index);
                                            }
                                        } else {
                                            select = Some(index);
                                        }
                                    }
                                }
                    });
                    if let Some(strip) = strip {
                        let file_drag = dragging && self.ws.drag_session().is_some()
                            && ui.input(|input| input.pointer.primary_down())
                            && !egui::Popup::is_any_open(ui.ctx());
                        scrolling_tabs = auto_scroll_tab_drag(ui, &strip, side, revision, file_drag);
                    }
                };
                if wrap_tabs {
                    ui.horizontal_wrapped(draw);
                } else {
                    ui.horizontal(draw);
                }
            });
        let hover_id = egui::Id::new(("file-drop-tab-hover", side));
        let hover_tab = file_drop_tab.as_ref().filter(|(index, _)| {
            !scrolling_tabs
                && *index != snapshot.active
                && ui.input(|input| input.pointer.primary_down())
        });
        if let Some((index, _)) = hover_tab {
            const HOVER_DELAY: f64 = 0.65;
            let now = ui.input(|input| input.time);
            let start = ui.ctx().data_mut(|data| {
                let start = data
                    .get_temp::<(usize, u64, f64)>(hover_id)
                    .filter(|(previous, rev, _)| previous == index && *rev == revision)
                    .map_or(now, |(_, _, start)| start);
                data.insert_temp(hover_id, (*index, revision, start));
                start
            });
            let remaining = HOVER_DELAY - (now - start);
            if remaining > 0.0 {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_secs_f64(remaining));
            } else if self.ws.activate_tab_during_file_drag(side, *index) {
                self.ui.cancel_context_menu();
                self.compare_cache = None;
                ui.ctx().request_repaint();
                return true;
            }
        } else {
            ui.ctx()
                .data_mut(|data| data.remove::<(usize, u64, f64)>(hover_id));
        }
        if let Some((_, path)) = file_drop_tab {
            if ui.input(|input| input.pointer.primary_released()) && !path.is_dir() {
                self.ws.cancel_drag();
                self.toast(
                    ui.ctx(),
                    crate::toasts::ToastKind::Info,
                    "The destination tab folder is unavailable",
                    false,
                );
            } else {
                let panel = match side {
                    ActivePanel::Left => &mut self.ws.left,
                    ActivePanel::Right => &mut self.ws.right,
                };
                panel.drag.set_drop_target(path);
            }
        }
        if drop_folders {
            let result = self.ws.open_dragged_folders_in_tabs(side);
            if let Err(message) = result {
                self.toast(ui.ctx(), crate::toasts::ToastKind::Info, message, false);
            }
            ui.ctx().request_repaint();
            return false;
        }
        if let Some((binding, to)) = drag_move {
            if binding.side != side {
                ui.ctx().data_mut(|data| {
                    data.insert_temp(
                        egui::Id::new(TAB_TRANSFER),
                        FolderTabTransfer {
                            binding,
                            position: to,
                        },
                    )
                });
                ui.ctx().request_repaint();
                return false;
            }
            if self
                .ws
                .move_tab_captured(side, binding.from, to, binding.revision, &binding.path)
            {
                self.ui.cancel_context_menu();
                ui.ctx().request_repaint();
            }
            return false;
        }
        match history_action {
            Some(ClosedTabAction::FindOpenCopies(index)) => {
                if self.ws.tab_revision() == revision
                    && let Some(closed) = snapshot.closed.get(index)
                {
                    self.show_tabs_for_folder(ui.ctx(), closed.tab.path.clone());
                    ui.ctx().request_repaint();
                }
                return false;
            }
            Some(ClosedTabAction::Forget(index)) => {
                self.ws.forget_closed_tab_at(side, index);
                ui.ctx().request_repaint();
                return false;
            }
            Some(ClosedTabAction::Clear) => {
                self.ws.clear_closed_tabs(side);
                ui.ctx().request_repaint();
                return false;
            }
            Some(ClosedTabAction::ReopenMatches(destination, indices)) => {
                self.ws
                    .reopen_closed_tabs_in_background(side, destination, indices);
                ui.ctx().request_repaint();
                return false;
            }
            Some(ClosedTabAction::ReopenInBackground(index)) => {
                self.ws.reopen_closed_tab_in_background(side, index);
                ui.ctx().request_repaint();
                return false;
            }
            Some(ClosedTabAction::ReopenInOtherPane(index)) => {
                self.ws.reopen_closed_tab_in_other_pane(side, index);
                ui.ctx().request_repaint();
                return false;
            }
            Some(ClosedTabAction::Reopen(index)) => reopen = Some(index),
            None => {}
        }
        if let Some(index) = transfer_tab {
            let visible_changed = index == snapshot.active;
            if self.ws.move_tab_to_other(side, index) {
                self.ui.cancel_context_menu();
                if visible_changed && self.ws.active == side {
                    self.ui.type_ahead = None;
                    self.ui.chord = None;
                }
                self.compare_cache = None;
                ui.ctx().request_repaint();
                return visible_changed;
            }
            return false;
        }
        if let Some(index) = show_other_at {
            if self.ws.show_folder_tab_in_other_pane(side, index) {
                self.ui.cancel_context_menu();
                self.ui.type_ahead = None;
                self.ui.chord = None;
                self.compare_cache = None;
                ui.ctx().request_repaint();
            }
            return false;
        }
        if let Some(index) = copy_other_at {
            if self.ws.copy_tab_to_other_at(side, index) {
                self.ui.cancel_context_menu();
                ui.ctx().request_repaint();
            }
            return false;
        }
        if let Some(sort) = sort_tabs {
            if self.ws.sort_tabs(side, sort) {
                ui.ctx().request_repaint();
            }
            return false;
        }
        if let Some(index) = duplicate_at {
            if self.ws.duplicate_tab_at(side, index) {
                self.ui.cancel_context_menu();
                self.compare_cache = None;
                ui.ctx().request_repaint();
            }
            return false;
        }
        if let Some((index, full_path)) = path_label_change {
            if self.ws.set_tab_full_path_label(side, index, full_path) {
                self.ui.cancel_context_menu();
                ui.ctx().request_repaint();
            }
            return false;
        }
        if let Some((index, pinned)) = pin_change {
            self.ws.set_tab_pinned(side, index, pinned);
            ui.ctx().request_repaint();
            return false;
        }
        if let Some((index, path)) = reset_return_point {
            if self.ws.reset_tab_return_point(side, index, revision, &path) {
                ui.ctx().request_repaint();
            }
            return false;
        }
        if let Some((index, path)) = go_to_return_point {
            if self.ws.active_tab_index(side) == index
                && self.ws.tab_capture_matches(side, index, revision, &path)
                && self.ws.go_to_folder_return_point(side)
            {
                self.ui.cancel_context_menu();
                self.compare_cache = None;
                ui.ctx().request_repaint();
                return true;
            }
            return false;
        }
        if let Some((index, path, point)) = open_return_point {
            if self
                .ws
                .open_tab_return_point_in_background(side, index, revision, &path, point)
            {
                ui.ctx().request_repaint();
            }
            return false;
        }
        if let Some((index, protected)) = protection_change {
            self.ws.set_tab_close_protection(side, index, protected);
            ui.ctx().request_repaint();
            return false;
        }
        if let Some((index, title)) = rename_title {
            if self.ws.set_tab_title(side, index, &title) {
                self.ui.cancel_context_menu();
                ui.ctx().request_repaint();
            }
            return false;
        }
        if copy_all_paths {
            let text = self.ws.open_tab_paths_for_copy(side);
            self.write_clipboard(&text, "folder tab paths", ui.ctx());
            self.ui.cancel_context_menu();
            return false;
        }
        if let Some(index) = copy_path_at {
            if let Some(text) = self.ws.tab_path_for_copy(side, index) {
                self.write_clipboard(&text, "folder path", ui.ctx());
                self.ui.cancel_context_menu();
            }
            return false;
        }
        if let Some(index) = show_folder_copies {
            let path = &snapshot.entries[index].path;
            if self.ws.tab_capture_matches(side, index, revision, path) {
                self.show_tabs_for_folder(ui.ctx(), path.clone());
                ui.ctx().request_repaint();
            }
            return false;
        }
        if let Some(index) = close_folder_copies {
            if self.ws.tab_revision() != revision {
                return false;
            }
            let targets = self
                .ws
                .tab_choices()
                .into_iter()
                .filter(|entry| {
                    entry.side == side
                        && entry.index != index
                        && entry.path == snapshot.entries[index].path
                        && !entry.protected
                })
                .collect::<Vec<_>>();
            if let Some((_, changed)) = self.ws.close_captured_tabs(&targets) {
                let visible_changed = changed[usize::from(side == ActivePanel::Right)];
                self.ui.cancel_context_menu();
                if visible_changed && self.ws.active == side {
                    self.ui.type_ahead = None;
                    self.ui.chord = None;
                }
                self.compare_cache = None;
                ui.ctx().request_repaint();
                return visible_changed;
            }
            return false;
        }
        if let Some(index) = close_at {
            let visible_changed = index == snapshot.active;
            if self.ws.close_tab_at(side, index) {
                self.ui.cancel_context_menu();
                if visible_changed && self.ws.active == side {
                    self.ui.type_ahead = None;
                    self.ui.chord = None;
                }
                self.compare_cache = None;
                ui.ctx().request_repaint();
                return visible_changed;
            }
            return false;
        }
        if new_tab
            || background_tab.is_some()
            || close
            || move_tab.is_some()
            || deduplicate
            || copy_tabs
            || open_other
            || close_group.is_some()
            || close_left.is_some()
            || reopen.is_some()
        {
            self.ws.active = side;
            self.ui.cancel_context_menu();
            self.ui.type_ahead = None;
            self.ui.chord = None;
            self.compare_cache = None;
        }
        if let Some(index) = reopen {
            return self.ws.reopen_closed_tab_at(side, index);
        }
        if open_other {
            self.ws
                .execute(crate::command::Command::OpenFolderOtherPane);
            ui.ctx().request_repaint();
            return false;
        }
        if copy_tabs {
            if self.ws.copy_tabs_to_other(side) {
                ui.ctx().request_repaint();
            }
            return false;
        }
        if let Some(paths) = background_tabs {
            if self.ws.open_background_folders(side, paths) {
                ui.ctx().request_repaint();
            }
            return false;
        }
        if let Some(path) = background_tab {
            if self.ws.new_background_tab(side, path) {
                ui.ctx().request_repaint();
            }
            // The visible panel has not changed: render it this frame too,
            // keeping its preview/search alive instead of briefly hiding it.
            return false;
        }
        if let Some(anchor) = close_left {
            return self.ws.close_tabs_left(side, anchor);
        }
        if let Some((anchor, others)) = close_group {
            return self.ws.close_tab_group(side, anchor, others);
        }
        if let Some((from, to)) = move_tab {
            if self.ws.move_tab(side, from, to) {
                self.ui.cancel_context_menu();
                ui.ctx().request_repaint();
            }
            return false;
        }
        if deduplicate {
            return self.ws.close_duplicate_tabs(side);
        }
        if new_tab {
            return self.ws.new_tab(side, None);
        }
        if close {
            return self.ws.close_tab(side);
        }
        let Some(index) = select else {
            return false;
        };
        let was_active = self.ws.active == side;
        let take_focus = !self.keep_pane_focus_on_tab_click;
        if !self.ws.select_tab_from_strip(side, index, take_focus) {
            return false;
        }
        self.ui.cancel_context_menu();
        if was_active || take_focus {
            self.ui.type_ahead = None;
            self.ui.chord = None;
        }
        self.compare_cache = None;
        true
    }
}

#[cfg(test)]
mod closed_menu_tests {
    use super::*;
    fn frame(
        ctx: &egui::Context,
        snapshot: &crate::workspace::tabs::SavedTabs,
        events: Vec<egui::Event>,
        time: &mut f64,
    ) -> Option<ClosedTabAction> {
        *time += 0.1;
        let mut action = None;
        crate::testutil::discard_egui_output(ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 700.0),
                )),
                time: Some(*time),
                events,
                ..Default::default()
            },
            |ui| {
                action = closed_tabs_menu(ui, snapshot, ActivePanel::Left, 1);
            },
        ));
        action
    }
    fn click(
        ctx: &egui::Context,
        snapshot: &crate::workspace::tabs::SavedTabs,
        id: egui::Id,
        time: &mut f64,
    ) -> Option<ClosedTabAction> {
        click_with_button(ctx, snapshot, id, egui::PointerButton::Primary, time)
    }

    fn click_with_button(
        ctx: &egui::Context,
        snapshot: &crate::workspace::tabs::SavedTabs,
        id: egui::Id,
        button: egui::PointerButton,
        time: &mut f64,
    ) -> Option<ClosedTabAction> {
        let pos = ctx.data(|d| d.get_temp::<egui::Rect>(id)).unwrap().center();
        let mut result = None;
        for pressed in [true, false] {
            result = result.or(frame(
                ctx,
                snapshot,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                time,
            ));
        }
        result
    }
    #[test]
    fn tab_drag_payload_routes_permitted_panes_and_refuses_stale_or_outside_drops() {
        for case in 0..5 {
            let ctx = egui::Context::default();
            let mut time = 0.0;
            let mut render = |events, revision| {
                time += 0.1;
                let mut dropped = None;
                crate::testutil::discard_egui_output(ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(700.0, 400.0),
                        )),
                        time: Some(time),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        for side in [ActivePanel::Left, ActivePanel::Right] {
                            ui.push_id(side, |ui| {
                                ui.horizontal(|ui| {
                                    for index in 0..3 {
                                        let path = PathBuf::from(format!("/folder-{index}"));
                                        let response = ui.add(
                                            egui::Button::selectable(
                                                index == 0,
                                                format!("Tab {index}"),
                                            )
                                            .sense(egui::Sense::CLICK | egui::Sense::DRAG),
                                        );
                                        ui.ctx().data_mut(|data| {
                                            data.insert_temp(
                                                egui::Id::new(("drag-test", side, index)),
                                                response.rect,
                                            )
                                        });
                                        dropped = tab_drag_drop(
                                            ui,
                                            &response,
                                            side,
                                            index,
                                            revision,
                                            &path,
                                            case == 4,
                                        )
                                        .or(dropped.take());
                                    }
                                });
                            });
                        }
                    },
                ));
                dropped
            };
            for _ in 0..3 {
                assert!(render(vec![], 1).is_none());
            }
            let source = ctx
                .data(|data| {
                    data.get_temp::<egui::Rect>(egui::Id::new((
                        "drag-test",
                        ActivePanel::Left,
                        2usize,
                    )))
                })
                .unwrap()
                .center();
            let destination = if case == 3 {
                egui::pos2(650.0, 350.0)
            } else {
                let side = if case == 1 || case == 4 {
                    ActivePanel::Right
                } else {
                    ActivePanel::Left
                };
                let rect = ctx
                    .data(|data| {
                        data.get_temp::<egui::Rect>(egui::Id::new(("drag-test", side, 0usize)))
                    })
                    .unwrap();
                egui::pos2(rect.left() + 2.0, rect.center().y)
            };
            let pointer = |pos, pressed| {
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]
            };
            assert!(render(pointer(source, true), 1).is_none());
            assert!(
                render(
                    vec![egui::Event::PointerMoved(source + egui::vec2(12.0, 0.0))],
                    1
                )
                .is_none()
            );
            let revision = if case == 2 { 2 } else { 1 };
            assert!(render(vec![egui::Event::PointerMoved(destination)], revision).is_none());
            let request = render(pointer(destination, false), revision);
            if case == 0 || case == 4 {
                let (binding, to) = request.unwrap();
                assert_eq!(binding.from, 2);
                assert_eq!(binding.path, PathBuf::from("/folder-2"));
                assert_eq!(binding.revision, 1);
                assert_eq!(to, 0);
            } else {
                assert!(request.is_none());
            }
            render(vec![], revision);
            assert!(egui::DragAndDrop::payload::<FolderTabDrag>(&ctx).is_none());
        }
    }
    #[test]
    fn tab_drag_edge_scroll_respects_transfer_permission() {
        let ctx = egui::Context::default();
        let mut id = None;
        let mut viewport = None;
        let mut time = 0.0;
        let mut frame = |side, can_transfer, file_drag: bool, position: Option<egui::Pos2>| {
            time += 0.1;
            crate::testutil::discard_egui_output(
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(220.0, 100.0),
                        )),
                        time: Some(time),
                        events: position
                            .map(|pos| vec![egui::Event::PointerMoved(pos)])
                            .unwrap_or_default(),
                        ..Default::default()
                    },
                    |ui| {
                        let output =
                            egui::ScrollArea::horizontal()
                                .id_salt("edge-test")
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        for _ in 0..8 {
                                            ui.add_sized([90.0, 24.0], egui::Button::new("Tab"));
                                        }
                                    });
                                });
                        id = Some(output.id);
                        viewport = Some(output.inner_rect);
                        if !file_drag {
                            egui::DragAndDrop::set_payload(
                                ui.ctx(),
                                FolderTabDrag {
                                    side,
                                    from: 0,
                                    revision: 1,
                                    path: "/folder".into(),
                                    can_transfer,
                                },
                            );
                        }
                        auto_scroll_tab_drag(ui, &output, ActivePanel::Left, 1, file_drag);
                    },
                ),
            );
            (id.unwrap(), viewport.unwrap())
        };
        let (id, rect) = frame(ActivePanel::Left, false, false, None);
        let right = egui::pos2(rect.right() - 2.0, rect.center().y);
        frame(ActivePanel::Left, false, false, Some(right));
        let offset = egui::scroll_area::State::load(&ctx, id).unwrap().offset.x;
        assert!(offset > 0.0);
        frame(ActivePanel::Right, false, false, Some(right));
        assert_eq!(
            egui::scroll_area::State::load(&ctx, id).unwrap().offset.x,
            offset
        );
        frame(ActivePanel::Right, true, false, Some(right));
        let allowed_offset = egui::scroll_area::State::load(&ctx, id).unwrap().offset.x;
        assert!(allowed_offset > offset);
        frame(
            ActivePanel::Left,
            false,
            false,
            Some(egui::pos2(rect.left() + 2.0, rect.center().y)),
        );
        let previous = egui::scroll_area::State::load(&ctx, id).unwrap().offset.x;
        assert!(previous < allowed_offset);
        egui::DragAndDrop::clear_payload(&ctx);
        frame(ActivePanel::Left, false, true, Some(right));
        assert!(egui::scroll_area::State::load(&ctx, id).unwrap().offset.x > previous);
    }
    #[test]
    fn closed_tab_filter_middle_click_reopens_the_matching_original_slot_in_background() {
        let root = crate::testutil::TempDir::new();
        let mut ws = crate::workspace::Workspace::new(root.path().into(), root.path().into());
        for title in ["Project alpha", "Project beta"] {
            assert!(ws.new_tab(ActivePanel::Left, None));
            assert!(ws.set_tab_title(ActivePanel::Left, 1, title));
            assert!(ws.close_tab(ActivePanel::Left));
        }
        let snapshot = ws.tab_snapshot(ActivePanel::Left);
        let ctx = egui::Context::default();
        let mut time = 0.0;
        frame(&ctx, &snapshot, vec![], &mut time);
        click(
            &ctx,
            &snapshot,
            egui::Id::new(("closed-tab-menu", ActivePanel::Left)),
            &mut time,
        );
        frame(&ctx, &snapshot, vec![], &mut time);
        assert_eq!(
            click(
                &ctx,
                &snapshot,
                egui::Id::new("closed-tab-search-field"),
                &mut time
            ),
            None
        );
        frame(
            &ctx,
            &snapshot,
            vec![egui::Event::Text("ALPHA".into())],
            &mut time,
        );
        let hidden = egui::Id::new(("closed-tab-reopen", ActivePanel::Left, 1usize));
        ctx.data_mut(|d| d.remove::<egui::Rect>(hidden));
        frame(&ctx, &snapshot, vec![], &mut time);
        assert!(ctx.data(|d| d.get_temp::<egui::Rect>(hidden)).is_none());
        assert_eq!(
            click_with_button(
                &ctx,
                &snapshot,
                egui::Id::new(("closed-tab-reopen", ActivePanel::Left, 0usize)),
                egui::PointerButton::Middle,
                &mut time
            ),
            Some(ClosedTabAction::ReopenInBackground(0)),
        );
    }

    #[test]
    fn folder_tab_close_button_handles_its_click_without_selecting_the_tab() {
        let ctx = egui::Context::default();
        let frame = |events| {
            let mut result = None;
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    let button = egui::Button::selectable(false, "Folder")
                        .sense(egui::Sense::CLICK | egui::Sense::DRAG);
                    result = Some(folder_tab_button(ui, button, Some("Folder")));
                },
            ));
            result.take().unwrap()
        };
        let (tab, _) = frame(vec![]);
        let pos = ctx
            .read_response(tab.id.with("close"))
            .unwrap()
            .rect
            .center();
        frame(vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            let (tab, closed) = frame(vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }]);
            assert!(!tab.clicked());
            assert_eq!(closed, !pressed);
        }
    }

    #[test]
    fn wrapped_folder_tabs_fit_a_narrow_pane_on_multiple_rows() {
        let ctx = egui::Context::default();
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let rect = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(180.0, 240.0));
            let mut pane = ui.new_child(egui::UiBuilder::new().max_rect(rect));
            let mut tabs = Vec::new();
            pane.horizontal_wrapped(|ui| {
                let _ = ui.button("+");
                let strip = show_folder_tab_strip(ui, ActivePanel::Left, true, |ui| {
                    for title in [
                        "Project notes",
                        "Reference photos",
                        "A very long folder name that needs to be clipped",
                    ] {
                        tabs.push(ui.add(egui::Button::new(title).truncate()).rect);
                    }
                });
                assert!(strip.is_none());
            });
            assert!(tabs[0].top() < tabs[2].top());
            assert!(tabs.iter().all(|tab| tab.right() <= rect.right() + 1.0));
        });
        crate::testutil::discard_egui_output(output);
    }

    #[test]
    fn single_folder_tab_bar_stays_available_during_drag_and_history_access() {
        let ctx = egui::Context::default();
        let side = ActivePanel::Left;
        let visible =
            |side, hide, count, dragging| folder_tab_bar_visible(&ctx, side, hide, count, dragging);
        assert!(visible(side, false, 1, false));
        assert!(!visible(side, true, 1, false));
        assert!(visible(side, true, 2, false));
        assert!(visible(side, true, 1, true));

        request_closed_tabs_menu(&ctx, side);
        assert!(visible(side, true, 1, false));
        assert!(!visible(side.other(), true, 1, false));

        let root = crate::testutil::TempDir::new();
        let mut ws = crate::workspace::Workspace::new(root.path().into(), root.path().into());
        assert!(ws.new_tab(side, None));
        assert!(ws.close_tab(side));
        let snapshot = ws.tab_snapshot(side);
        let mut time = 0.0;
        frame(&ctx, &snapshot, vec![], &mut time);
        assert!(egui::Popup::is_id_open(&ctx, closed_tabs_popup_id(side)));
        assert!(visible(side, true, 1, false));
        egui::Popup::close_all(&ctx);
        assert!(!visible(side, true, 1, false));
    }

    #[test]
    fn keyboard_can_open_the_closed_tabs_menu_and_restore_the_filtered_entry() {
        let root = crate::testutil::TempDir::new();
        let side = ActivePanel::Left;
        let mut ws = crate::workspace::Workspace::new(root.path().into(), root.path().into());
        for title in ["Project alpha", "Project beta"] {
            assert!(ws.new_tab(side, None));
            assert!(ws.set_tab_title(side, 1, title));
            assert!(ws.close_tab(side));
        }
        let snapshot = ws.tab_snapshot(side);
        for (filter, move_down, modifiers, expected) in [
            (
                "alpha",
                false,
                egui::Modifiers::NONE,
                ClosedTabAction::Reopen(0),
            ),
            (
                "project",
                true,
                egui::Modifiers::SHIFT,
                ClosedTabAction::ReopenInOtherPane(0),
            ),
            (
                "project",
                false,
                egui::Modifiers::NONE,
                ClosedTabAction::Reopen(1),
            ),
        ] {
            let ctx = egui::Context::default();
            let mut time = 0.0;
            request_closed_tabs_menu(&ctx, side);
            frame(&ctx, &snapshot, vec![], &mut time);
            frame(
                &ctx,
                &snapshot,
                vec![egui::Event::Text(filter.into())],
                &mut time,
            );
            if move_down {
                frame(
                    &ctx,
                    &snapshot,
                    vec![egui::Event::Key {
                        key: egui::Key::ArrowDown,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    }],
                    &mut time,
                );
            }
            let action = frame(
                &ctx,
                &snapshot,
                vec![egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                }],
                &mut time,
            );
            assert_eq!(action, Some(expected));
        }
    }

    #[test]
    fn history_menu_remains_actionable_when_its_pane_is_full() {
        let root = crate::testutil::TempDir::new();
        let mut ws = crate::workspace::Workspace::new(root.path().into(), root.path().into());
        assert!(ws.new_tab(ActivePanel::Left, None));
        assert!(ws.set_tab_title(ActivePanel::Left, 1, "Saved project"));
        assert!(ws.close_tab(ActivePanel::Left));
        let mut snapshot = ws.tab_snapshot(ActivePanel::Left);
        let entry = snapshot.entries[0].clone();
        snapshot
            .entries
            .resize(crate::workspace::tabs::MAX_TABS, entry);
        for (action, id) in [
            (
                None,
                egui::Id::new(("closed-tab-reopen", ActivePanel::Left, 0usize)),
            ),
            (
                Some(ClosedTabAction::ReopenInOtherPane(0)),
                egui::Id::new(("closed-tab-other", ActivePanel::Left, 0usize)),
            ),
            (
                Some(ClosedTabAction::Forget(0)),
                egui::Id::new(("closed-tab-forget", ActivePanel::Left, 0usize)),
            ),
            (
                Some(ClosedTabAction::FindOpenCopies(0)),
                egui::Id::new(("closed-tab-find", ActivePanel::Left, 0usize)),
            ),
            (
                Some(ClosedTabAction::Clear),
                egui::Id::new(("closed-tab-clear", ActivePanel::Left)),
            ),
        ] {
            let ctx = egui::Context::default();
            let mut time = 0.0;
            frame(&ctx, &snapshot, vec![], &mut time);
            click(
                &ctx,
                &snapshot,
                egui::Id::new(("closed-tab-menu", ActivePanel::Left)),
                &mut time,
            );
            for _ in 0..2 {
                frame(&ctx, &snapshot, vec![], &mut time);
            }
            assert_eq!(click(&ctx, &snapshot, id, &mut time), action);
        }
        snapshot.entries.truncate(1);
        let ctx = egui::Context::default();
        let mut time = 0.0;
        frame(&ctx, &snapshot, vec![], &mut time);
        click(
            &ctx,
            &snapshot,
            egui::Id::new(("closed-tab-menu", ActivePanel::Left)),
            &mut time,
        );
        for _ in 0..2 {
            frame(&ctx, &snapshot, vec![], &mut time);
        }
        assert_eq!(
            click(
                &ctx,
                &snapshot,
                egui::Id::new(("closed-tab-reopen", ActivePanel::Left, 0usize)),
                &mut time
            ),
            Some(ClosedTabAction::Reopen(0))
        );
    }

    #[test]
    fn closed_history_folder_filter_uses_exact_paths_and_keeps_original_indices() {
        let root = crate::testutil::TempDir::new();
        let folder = root.dir("work");
        let sibling = root.dir("work-copy");
        let side = ActivePanel::Left;
        let mut ws = crate::workspace::Workspace::new(root.path().into(), root.path().into());
        for path in [&folder, &sibling, &folder] {
            assert!(ws.new_tab(side, Some(path.clone())));
            assert!(ws.close_tab(side));
        }
        let snapshot = ws.tab_snapshot(side);
        let indices = matching_closed_tabs(&snapshot, "work", Some(&folder))
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        assert_eq!(indices, [2, 0]);
        assert_eq!(
            matching_closed_tabs(&snapshot, "copy", Some(&folder)).count(),
            0
        );
    }
}

#[cfg(test)]
mod path_list_tests {
    use super::*;

    #[test]
    fn skipping_open_paths_counts_only_new_distinct_folders_against_capacity() {
        let temp = crate::testutil::TempDir::new();
        let existing = temp.dir("open");
        let new = temp.dir("new");
        let input = format!(
            "{}\n{}\n{}\n{}",
            existing.display(),
            new.display(),
            existing.display(),
            new.display()
        );
        assert_eq!(
            folder_tab_paths(&input, 1, Some([existing.clone()].into_iter())).unwrap(),
            [new],
        );
        assert!(folder_tab_paths(&input, 0, Some([existing].into_iter())).is_err());
    }

    #[test]
    fn exported_folder_tab_paths_round_trip_order_and_duplicates() {
        let temp = crate::testutil::TempDir::new();
        let first = temp.path().join(" Project ");
        let second = temp.path().join("Отчёт");
        let paths = [second, first.clone(), first];
        let text = format_folder_tab_paths(paths.iter().map(PathBuf::as_path)).unwrap();
        assert_eq!(
            folder_tab_paths(&text, 3, None::<std::iter::Empty<PathBuf>>).unwrap(),
            paths
        );
        let bad = temp.path().join("broken\nline");
        assert!(format_folder_tab_paths([paths[0].as_path(), bad.as_path()]).is_err());
        let long = temp.path().join("x".repeat(FOLDER_TAB_PATH_LIST_LIMIT));
        assert!(format_folder_tab_paths([long.as_path()]).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn exported_folder_tab_urls_round_trip_local_windows_drives() {
        let paths = [PathBuf::from(r"C:\My Project #1"), PathBuf::from(r"D:\")];
        let urls = format_folder_tab_urls(&paths).unwrap();
        assert_eq!(urls, "file:///C:/My%20Project%20%231\nfile:///D:/");
        assert_eq!(
            crate::clipboard::format(&paths, crate::clipboard::PathStyle::FileUrl, None),
            urls
        );
        assert_eq!(
            format_folder_tab_urls(&[PathBuf::from(r"\\?\C:\My Project #1")]).unwrap(),
            "file:///C:/My%20Project%20%231"
        );
        assert!(format_folder_tab_urls(&[PathBuf::from(r"\\?\C:\literal.")]).is_err());
        assert!(format_folder_tab_urls(&[PathBuf::from(r"\\?\C:\NUL.txt")]).is_err());
        assert_eq!(
            folder_tab_paths(&urls, 2, None::<std::iter::Empty<PathBuf>>).unwrap(),
            paths
        );
        assert!(format_folder_tab_urls(&[PathBuf::from(r"\\server\share")]).is_err());
        assert!(folder_tab_path("file://server/share").is_err());
        assert!(folder_tab_path("file:///C:relative").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn exported_folder_tab_urls_preserve_native_bytes_order_and_duplicates() {
        use std::os::unix::ffi::OsStringExt;

        let raw = PathBuf::from(std::ffi::OsString::from_vec(b"/raw/\xff\n".to_vec()));
        let spaced = PathBuf::from("/work/My Project #1");
        let paths = [raw.clone(), spaced, raw];
        let urls = format_folder_tab_urls(&paths).unwrap();
        assert_eq!(
            urls,
            "file:///raw/%FF%0A\nfile:///work/My%20Project%20%231\nfile:///raw/%FF%0A"
        );
        assert_eq!(
            folder_tab_paths(&urls, 3, None::<std::iter::Empty<PathBuf>>).unwrap(),
            paths
        );
        assert_eq!(
            folder_tab_paths(
                "/work/Project\nFILE://localhost/work/Project\nfile:///work/Other%20Folder",
                1,
                Some([PathBuf::from("/work/Project")].into_iter()),
            )
            .unwrap(),
            [PathBuf::from("/work/Other Folder")]
        );
        for invalid in [
            "file://remote/work",
            "file:///bad%ZZ",
            "file:///bad%00",
            "file:///a#b",
        ] {
            assert!(
                folder_tab_paths(
                    &format!("file:///valid\n{invalid}"),
                    8,
                    None::<std::iter::Empty<PathBuf>>,
                )
                .is_err()
            );
        }
        assert!(format_folder_tab_urls(&[PathBuf::from("relative")]).is_err());
        assert!(
            format_folder_tab_urls(&[PathBuf::from(format!("/{}", " ".repeat(23_000)))]).is_err()
        );
    }

    #[test]
    fn tab_path_lists_keep_order_duplicates_and_spaces_and_refuse_partial_groups() {
        let temp = crate::testutil::TempDir::new();
        let a = temp.dir("folder a ");
        let b = temp.dir("folder b");
        let input = format!("{}\r\n\r\n{}\r\n{}", a.display(), b.display(), a.display());
        assert_eq!(
            folder_tab_paths(&input, 3, None::<std::iter::Empty<PathBuf>>).unwrap(),
            [a, b, temp.path().join("folder a ")]
        );
        assert!(folder_tab_paths(&input, 2, None::<std::iter::Empty<PathBuf>>).is_err());
        assert!(
            folder_tab_paths(
                &format!("{input}\nrelative"),
                8,
                None::<std::iter::Empty<PathBuf>>
            )
            .is_err()
        );
    }
}
