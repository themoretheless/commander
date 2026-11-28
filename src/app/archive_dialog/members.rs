//! The member list: folder navigation, view filters, copy actions, sortable rows and extraction.

use super::*;

/// What the user asked for while the member list was drawn; applied after the frame.
#[derive(Default)]
pub(super) struct ListingActions {
    pub(super) extract: Option<ExtractScope>,
    pub(super) test_member: Option<usize>,
    pub(super) reveal_member: Option<usize>,
    pub(super) copy_member_path: Option<String>,
    pub(super) check_output_space: Option<PathBuf>,
    pub(super) copy_members: Option<Result<(String, usize), String>>,
    pub(super) save_members: Option<Result<(PathBuf, String), String>>,
    pub(super) sort_requested: Option<ArchiveField>,
    pub(super) navigate: Option<Option<PathBuf>>,
    pub(super) flat_view: Option<bool>,
    pub(super) browse_branch: Option<PathBuf>,
    pub(super) history_requested: Option<(bool, usize)>,
}

fn folder_crumb(
    ui: &mut egui::Ui,
    tree: &crate::archive_tree::Tree,
    folder: &std::path::Path,
    label: &str,
    actions: &mut ListingActions,
) {
    let children = tree.children(folder);
    let response = ui.button(label);
    if response.clicked() {
        actions.navigate = Some(Some(folder.to_owned()));
    }
    if children.is_empty() {
        return;
    }
    let response = response.on_hover_text("Right-click to open a direct subfolder.");
    let menu_id = ui.make_persistent_id(("archive-crumb-children", folder));
    egui::Popup::context_menu(&response).id(menu_id).show(|ui| {
        ui.set_width(260.0);
        let row_height = ui.spacing().interact_size.y;
        egui::ScrollArea::vertical().max_height(240.0).show_rows(
            ui,
            row_height,
            children.len(),
            |ui, range| {
                for &child in &children[range] {
                    let path = &tree.directories[child].path;
                    let name = path
                        .file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy();
                    if ui
                        .add(egui::Button::new(name).truncate())
                        .on_hover_text(path.display().to_string())
                        .clicked()
                    {
                        actions.navigate = Some(Some(path.clone()));
                        ui.close();
                    }
                }
            },
        );
    });
}

#[allow(clippy::too_many_arguments)]
pub(super) fn listing_ui(
    ui: &mut egui::Ui,
    state: &mut ArchiveState,
    t: crate::theme::ThemeColors,
    cursor_move: Option<MemberCursorMove>,
    toggle_cursor: bool,
    rows_height: f32,
    other_panel_path: &std::path::Path,
    favorites: &[crate::bookmarks::Bookmark],
    recent_outputs: &std::collections::VecDeque<PathBuf>,
    default_output: &mut Option<PathBuf>,
    export_idle: bool,
) -> ListingActions {
    let mut actions = ListingActions::default();
    let Some(listing) = &state.listing else {
        return actions;
    };
    if let Ok(tree) = &listing.tree {
        egui::CollapsingHeader::new("Go to folder")
            .id_salt("archive-goto-folder")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let response = ui.add(egui::TextEdit::singleline(&mut state.member_filter.folder_input)
                        .char_limit(4096).desired_width(280.0).hint_text("From archive root, e.g. src/nested"));
                    if response.changed() { state.member_filter.folder_input_error = None; }
                    let enter = response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                    if ui.button("Go").clicked() || enter {
                        match tree.resolve_folder(&state.member_filter.folder_input) {
                            Ok(folder) => {
                                state.member_filter.folder_input_error = None;
                                actions.navigate = Some(Some(folder));
                            }
                            Err(error) => { state.member_filter.folder_input_error = Some(error); }
                        }
                    }
                    ui.menu_button("Suggestions", |ui| {
                        ui.set_max_width(420.0);
                        if state.member_filter.folder_completions.as_ref().is_none_or(|(query, _, _)| query != &state.member_filter.folder_input) {
                            let (rows, more) = tree.complete_folders(&state.member_filter.folder_input);
                            state.member_filter.folder_completions = Some((state.member_filter.folder_input.clone(), rows, more));
                        }
                        let (_, rows, more) = state.member_filter.folder_completions.as_ref().unwrap();
                        if rows.is_empty() { ui.label("No indexed folder matches this prefix."); }
                        for folder in rows {
                            let response = ui.add(egui::Label::new(folder.to_string_lossy()).truncate().sense(Sense::click()))
                                .on_hover_text(folder.to_string_lossy());
                            if response.clicked() {
                                state.member_filter.folder_input = folder.to_str().unwrap().to_owned();
                                state.member_filter.folder_input_error = None;
                                actions.navigate = Some(Some(folder.clone()));
                                ui.close();
                            }
                        }
                        if *more { ui.small("More folders match; type a longer prefix (showing first 12)."); }
                    });
                });
                if let Some(error) = &state.member_filter.folder_input_error { ui.colored_label(t.accent_red, error); }
                ui.small("Internal folder path; empty or / opens archive root. Existing filters stay active.");
                let filter = &mut state.member_filter;
                let search_id = ui.make_persistent_id("archive-folder-search");
                let (movement, enter) = if ui.memory(|memory| memory.has_focus(search_id)) {
                    ui.input_mut(|input| {
                        let up = input.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp);
                        let down = input.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown);
                        let enter = input.consume_key(egui::Modifiers::NONE, egui::Key::Enter);
                        (down as isize - up as isize, enter)
                    })
                } else {
                    (0, false)
                };
                ui.add(egui::TextEdit::singleline(&mut filter.folder_search)
                    .id(search_id)
                    .char_limit(256)
                    .hint_text("Find folders by name or path"))
                    .on_hover_text("Use Up and Down to choose a result, then Enter to open it.");
                if !filter.folder_search.trim().is_empty() {
                    const PAGE_SIZE: usize = 12;
                    if filter.folder_search_results.as_ref().is_none_or(|(query, _)| query != &filter.folder_search) {
                        let rows = tree.find_folders(&filter.folder_search);
                        filter.folder_search_results = Some((filter.folder_search.clone(), rows));
                        filter.folder_search_selected = 0;
                    }
                    let (_, rows) = filter.folder_search_results.as_ref().unwrap();
                    if rows.is_empty() {
                        ui.weak("No matching folders");
                    }
                    filter.folder_search_selected = filter.folder_search_selected
                        .saturating_add_signed(movement)
                        .min(rows.len().saturating_sub(1));
                    let start = filter.folder_search_selected / PAGE_SIZE * PAGE_SIZE;
                    let end = (start + PAGE_SIZE).min(rows.len());
                    let mut target = if enter { rows.get(filter.folder_search_selected).copied() } else { None };
                    for (index, &row) in (start..end).zip(&rows[start..end]) {
                        let folder = &tree.directories[row].path;
                        let label = folder.to_string_lossy().escape_debug().to_string();
                        if ui.add(egui::Button::new(&label).small().truncate()
                            .selected(index == filter.folder_search_selected))
                            .on_hover_text(label).clicked()
                        {
                            filter.folder_search_selected = index;
                            target = Some(row);
                        }
                    }
                    if let Some(row) = target {
                        let folder = &tree.directories[row].path;
                        filter.folder_input = folder.to_str().unwrap_or_default().to_owned();
                        filter.folder_input_error = None;
                        actions.navigate = Some(Some(folder.clone()));
                    }
                    if rows.len() > PAGE_SIZE {
                        ui.horizontal(|ui| {
                            if ui.add_enabled(start > 0, egui::Button::new("Previous").small()).clicked() {
                                filter.folder_search_selected = start.saturating_sub(PAGE_SIZE);
                                ui.memory_mut(|memory| memory.request_focus(search_id));
                            }
                            ui.small(format!("{}–{} of {}", start + 1, end, rows.len()));
                            if ui.add_enabled(end < rows.len(), egui::Button::new("Next").small()).clicked() {
                                filter.folder_search_selected = end;
                                ui.memory_mut(|memory| memory.request_focus(search_id));
                            }
                        });
                    }
                } else {
                    filter.folder_search_results = None;
                    filter.folder_search_selected = 0;
                }
            });
    }
    ui.horizontal_wrapped(|ui| {
        for (back, label) in [(true, "Back"), (false, "Forward")] {
            let history = if back {
                &state.member_filter.past
            } else {
                &state.member_filter.future
            };
            let enabled = !history.is_empty();
            let response = ui
                .add_enabled(enabled, egui::Button::new(label))
                .on_hover_text(if back {
                    "Previous view inside this archive. Right-click to choose a history entry."
                } else {
                    "Next view inside this archive. Right-click to choose a history entry."
                });
            if response.clicked() {
                actions.history_requested = Some((back, 1));
            }
            if enabled {
                response.context_menu(|ui| {
                    ui.set_width(260.0);
                    egui::ScrollArea::vertical()
                        .max_height(240.0)
                        .show(ui, |ui| {
                            for (offset, point) in history.iter().rev().enumerate() {
                                let mut label = match point.folder.as_ref() {
                                    None => "All members".to_owned(),
                                    Some(path) if path.as_os_str().is_empty() => {
                                        "Archive root".to_owned()
                                    }
                                    Some(path) => path.to_string_lossy().escape_debug().to_string(),
                                };
                                if point.recursive {
                                    label.push_str(" (including subfolders)");
                                }
                                if ui
                                    .add(egui::Button::new(&label).truncate())
                                    .on_hover_text(label)
                                    .clicked()
                                {
                                    actions.history_requested = Some((back, offset + 1));
                                    ui.close();
                                }
                            }
                        });
                });
            }
        }

        let flat = state.member_filter.folder.is_none();
        let folders_available = listing.tree.is_ok();
        if folders_available
            && ui.input_mut(|input| {
                input.events.iter().any(|event| matches!(
                event,
                egui::Event::Key { key: egui::Key::F6, pressed: true, repeat: false, modifiers, .. }
                    if modifiers.is_none()
            )) && input.consume_key(egui::Modifiers::NONE, egui::Key::F6)
            })
        {
            actions.flat_view = Some(!flat);
        }
        if ui
            .selectable_label(flat, "All members")
            .on_hover_text("Show the flat archive list. F6 switches views.")
            .clicked()
        {
            actions.flat_view = Some(true);
        }
        if ui
            .add_enabled(
                folders_available,
                egui::Button::new("Folders").selected(!flat),
            )
            .on_hover_text("Return to the last folder view. F6 switches views.")
            .clicked()
        {
            actions.flat_view = Some(false);
        }
    });
    if let Err(error) = &listing.tree {
        ui.small(error);
    }
    if let (Some(folder), Ok(tree)) = (&state.member_filter.folder, &listing.tree) {
        ui.horizontal_wrapped(|ui| {
            let mut recursive = state.member_filter.recursive;
            if ui.checkbox(&mut recursive, "Include subfolders").changed() {
                if recursive {
                    actions.browse_branch = Some(folder.clone());
                } else {
                    actions.navigate = Some(Some(folder.clone()));
                }
            }
            if ui.button("Select folder contents").on_hover_text("Add all listed members in this folder and its subfolders, including filtered-out members").clicked() {
                change_folder_selection(listing, folder, &mut state.selected, true);
            }
        });
        egui::ScrollArea::horizontal()
            .id_salt("archive-breadcrumbs")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(!folder.as_os_str().is_empty(), egui::Button::new("Up"))
                        .clicked()
                    {
                        actions.navigate = Some(Some(
                            folder.parent().unwrap_or(std::path::Path::new("")).into(),
                        ));
                    }
                    folder_crumb(
                        ui,
                        tree,
                        std::path::Path::new(""),
                        "Archive root",
                        &mut actions,
                    );
                    let mut prefix = PathBuf::new();
                    for part in folder.components() {
                        prefix.push(part.as_os_str());
                        folder_crumb(
                            ui,
                            tree,
                            &prefix,
                            &part.as_os_str().to_string_lossy(),
                            &mut actions,
                        );
                    }
                });
            });
    }
    ui.horizontal_wrapped(|ui| {
        if ui.button("Narrow to selection")
            .on_hover_text("Show a snapshot of selected real members in All members, keeping the path filter. Empty selection removes narrowing; later deselection does not hide snapshot rows.")
            .clicked()
        {
            state.member_filter.narrow(&state.selected, listing.members.len());
        }
        if ui.add_enabled(state.member_filter.narrowed.is_some(), egui::Button::new("Remove narrowing"))
            .on_hover_text("Show all members allowed by the current folder and path filter; keep selection")
            .clicked()
        {
            state.member_filter.unnarrow();
        }
        if let Some(rows) = &state.member_filter.narrowed {
            ui.label(format!("Narrowed to {} members", rows.len()));
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.menu_button("Types", |ui| {
            let kinds = &mut state.member_filter.kinds;
            ui.checkbox(&mut kinds.files, "Regular files");
            ui.checkbox(&mut kinds.folders, "Directories");
            ui.checkbox(&mut kinds.links, "Symbolic links");
            ui.checkbox(&mut kinds.other, "Other members");
            ui.separator();
            ui.checkbox(&mut kinds.executable_only, "Executable files only")
                .on_hover_text("Require a regular file with explicitly declared executable status. Unknown metadata, directories, links and other records do not match. This intersects the type choices above and does not execute or read payloads.");
            if ui.button("Show all types").clicked() { *kinds = crate::archive_filter::Kinds { hide_dotfiles: kinds.hide_dotfiles, ..Default::default() }; }
            ui.label("Navigation folders stay available. Hidden selections are kept.");
        });
        if state.member_filter.kinds != Default::default() { ui.label("Types / visibility filtered"); }
        ui.label("Sort:");
        let order = &mut state.member_filter.order;
        let previous = order.field;
        egui::ComboBox::from_id_salt("archive-sort")
            .selected_text(order.field.label())
            .show_ui(ui, |ui| {
                for field in ArchiveField::ALL {
                    if field.available(listing.kind) {
                        ui.selectable_value(&mut order.field, field, field.label());
                    }
                }
            });
        if previous != order.field {
            order.descending = order.field.default_descending();
        }
        ui.checkbox(&mut order.descending, "Reverse");
        ui.checkbox(&mut order.natural, "Natural names").on_hover_text("Numbers in names sort by value: file2 before file10. Also breaks ties in other columns.");
        let browsing_folders = state.member_filter.folder.is_some();
        let mut folders_first = browsing_folders || order.folders_first;
        ui.add_enabled(
            !browsing_folders,
            egui::Checkbox::new(&mut folders_first, "Folders first"),
        );
        if !browsing_folders {
            order.folders_first = folders_first;
        }
    });
    state.member_filter.visible(listing, &state.filter);
    if let Some(Err(error)) = &state.member_filter.pattern {
        ui.colored_label(ui.visuals().error_fg_color, format!("Filter: {error}"));
    }
    if let Some(Err(error)) = &state.member_filter.size_pattern {
        ui.colored_label(ui.visuals().error_fg_color, format!("Size: {error}"));
    }
    if let Some(Err(error)) = &state.member_filter.depth_pattern {
        ui.colored_label(ui.visuals().error_fg_color, format!("Depth: {error}"));
    }
    if let Some(Err(error)) = &state.member_filter.exclusion.pattern {
        ui.colored_label(
            ui.visuals().error_fg_color,
            format!("Exclude glob: {error}"),
        );
    }
    if let Some(Err(error)) = &state.member_filter.extensions_pattern {
        ui.colored_label(ui.visuals().error_fg_color, format!("Extensions: {error}"));
    }
    if let Some(Err(error)) = &state.member_filter.modified_pattern {
        ui.colored_label(ui.visuals().error_fg_color, format!("Modified: {error}"));
    }
    let sfv_directory =
        archive_sfv_directory(state, other_panel_path).map(std::borrow::Cow::into_owned);
    let listing_directory = ui.horizontal_wrapped(|ui| {
        ui.label("Copy:");
        for format in crate::archive_export::Format::ALL {
            if format == crate::archive_export::Format::Sfv && listing.kind != crate::archive::ArchiveKind::Zip {
                continue;
            }
            let response = ui.selectable_value(&mut state.copy_format, format, format.label());
            let response = response.on_hover_text(match format {
                crate::archive_export::Format::NamesWithoutExtension => "Remove only the final suffix lexically: archive.tar.gz becomes archive.tar; .env stays .env. Applies to directory names too.",
                crate::archive_export::Format::ParentFolders => "Copy distinct internal parent folders in displayed order; . means the archive root. The count on Copy refers to source members.",
                crate::archive_export::Format::Sfv => "Export declared ZIP CRC-32 values without reading file data. Verify from the extraction root with the archive folder structure preserved.",
                _ => "Copy listing metadata only, without extracting or reading member contents.",
            });
            #[cfg(feature = "visual-qa")]
            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("archive-copy-format", format.label())), response.rect));
            #[cfg(not(feature = "visual-qa"))]
            let _ = response;
        }
        for (selected_only, label) in [(false, "Copy visible"), (true, "Copy selected")] {
            let count = if selected_only { state.selected.iter().filter(|&&id| id < listing.members.len()).count() } else { state.member_filter.visible.iter().filter(|&&id| id < listing.members.len()).count() };
            let response = ui.add_enabled(count > 0, egui::Button::new(format!("{label} ({count})")))
                .on_hover_text(if selected_only { "Copy every selected real member, including outside this folder/filter, in current sort order. No extraction." } else { "Copy visible real members in displayed order; synthetic navigation folders are excluded. No extraction." });
            #[cfg(feature = "visual-qa")]
            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("archive-copy", selected_only)), response.rect));
            if response.clicked() {
                let rows = state.member_filter.copy_rows(listing, &state.selected, selected_only);
                actions.copy_members = Some(crate::archive_export::format(&state.path, listing, &rows, state.copy_format).map(|text| (text, count)));
            }
        }
        let match_count = state.search_match_rows.len();
        if match_count > 0 && ui.button(format!("Copy search matches ({match_count})"))
            .on_hover_text("Copy the original search matches in archive order, including entries hidden by the current view.")
            .clicked()
        {
            actions.copy_members = Some(crate::archive_export::format(
                &state.path, listing, &state.search_match_rows, state.copy_format,
            ).map(|text| (text, match_count)));
        }
        let directory = if state.copy_format == crate::archive_export::Format::Sfv {
            sfv_directory.as_deref()
        } else {
            Some(other_panel_path)
        };
        let save = ui.add_enabled(export_idle && directory.is_some(), egui::Button::new("Save listing"))
            .on_hover_text(directory.as_ref().map_or_else(
                || "Choose an extraction folder and wait for any active extraction".to_owned(),
                |directory| format!("Save the chosen format in {}", directory.display()),
            ));
        egui::Popup::menu(&save).show(|ui| {
            let Some(directory) = directory else { return; };
            let mut save_rows = |rows: &[usize]| {
                actions.save_members = Some(crate::archive_export::format(&state.path, listing, rows, state.copy_format)
                    .map(|text| (directory.join(state.copy_format.listing_filename()), text)));
            };
            for (selected_only, label) in [(false, "Save visible"), (true, "Save selected")] {
                let enabled = if selected_only {
                    state.selected.iter().any(|&row| row < listing.members.len())
                } else {
                    state.member_filter.visible.iter().any(|&row| row < listing.members.len())
                };
                if ui.add_enabled(export_idle && enabled, egui::Button::new(label)).clicked() {
                    let rows = state.member_filter.copy_rows(listing, &state.selected, selected_only);
                    save_rows(&rows);
                    ui.close();
                }
            }
            if match_count > 0 && ui.add_enabled(export_idle, egui::Button::new("Save search matches"))
                .on_hover_text("Save the original search matches in archive order, including entries hidden by the current view.")
                .clicked()
            {
                save_rows(&state.search_match_rows);
                ui.close();
            }
            let all_label = if listing.truncated {
                format!("Save all {} listed", listing.members.len())
            } else {
                "Save all members".to_owned()
            };
            if ui.add_enabled(export_idle && !listing.members.is_empty(), egui::Button::new(all_label))
                .on_hover_text("Save all real listed members in the current sort order, including those hidden by filters or folder navigation.")
                .clicked()
            {
                save_rows(&state.member_filter.all_export_rows(listing));
                ui.close();
            }
        });
        directory
    }).inner;
    let order = state.member_filter.order;
    let member_actions_idle =
        state.run.is_none() && state.check.is_none() && state.extract.is_none();
    let zip = listing.kind == crate::archive::ArchiveKind::Zip;
    let folder_mode = state.member_filter.folder.is_some();
    let recursive_folder = state.member_filter.recursive;
    let has_filters = state.member_filter.has_filters(&state.filter);
    let MemberFilter {
        folder,
        visible,
        visible_set,
        focused,
        scroll_to_focused,
        range_anchor,
        selection_memory,
        selection_mask,
        selection_stats,
        compression_method,
        encrypted,
        lower_paths,
        reset_scroll,
        ..
    } = &mut state.member_filter;
    let visible: &[usize] = visible;
    if let Some(cursor) = cursor_move {
        let previous = *focused;
        *focused = step_member_cursor(visible, *focused, !cursor.down, cursor.down, cursor.rows);
        if cursor.extend {
            let anchor = range_anchor.or(previous).or(*focused);
            *range_anchor = anchor;
            select_member_range(
                visible,
                anchor,
                *focused,
                listing.members.len(),
                &mut state.selected,
            );
        } else {
            *range_anchor = *focused;
        }
        *scroll_to_focused = true;
    }
    if toggle_cursor && let Some(index) = *focused {
        if index >= listing.members.len() {
            if let Ok(tree) = &listing.tree {
                actions.navigate = Some(Some(
                    tree.directories[index - listing.members.len()].path.clone(),
                ));
            }
        } else if !state.selected.remove(&index) {
            state.selected.insert(index);
        }
    }
    let declared_bytes = listing
        .declared_uncompressed_bytes
        .min(u128::from(u64::MAX)) as u64;
    ui.horizontal_wrapped(|ui| {
        ui.label(
            egui::RichText::new(format!(
                "{} · {} rows · {} archive members | {} unpacked",
                listing.kind.label(),
                visible.len(),
                listing.declared_members,
                format_size(declared_bytes)
            ))
            .size(11.0)
            .color(t.text_muted),
        );
        if listing.unsafe_members > 0 {
            ui.label(
                egui::RichText::new(format!(
                    "{} with unsafe paths hidden",
                    listing.unsafe_members
                ))
                .size(11.0)
                .color(t.accent_warning),
            )
            .on_hover_text(
                "These entries have absolute paths or ../ parts that would \
                 write outside the destination, so they are left out",
            );
        }
        if listing.unreadable_members > 0 {
            ui.label(
                egui::RichText::new(format!("{} unreadable", listing.unreadable_members))
                    .size(11.0)
                    .color(t.accent_warning),
            );
        }
        if listing.truncated {
            ui.label(
                egui::RichText::new("Scan limit reached: partial listing")
                    .size(11.0)
                    .color(t.accent_warning),
            );
        }
    });
    ui.add_space(4.0);
    ui.separator();
    let show_modified = ui.available_width() >= 560.0;
    let show_crc =
        listing.kind == crate::archive::ArchiveKind::Zip && ui.available_width() >= 500.0;
    let (summary_field, summary_width) = match order.field {
        ArchiveField::Compression | ArchiveField::Encryption => (order.field, 112.0),
        _ => (ArchiveField::Ratio, 54.0),
    };
    let tail_width = 176.0
        + summary_width
        + if show_crc { 86.0 } else { 0.0 }
        + if show_modified { 126.0 } else { 0.0 };
    let name_width = (ui.available_width() - 8.0 - tail_width).max(40.0);
    let mut columns = vec![
        (ArchiveField::Name, name_width),
        (ArchiveField::Size, 72.0),
        (ArchiveField::Packed, 72.0),
        (summary_field, summary_width),
    ];
    if show_crc {
        columns.push((ArchiveField::Crc32, 80.0));
    }
    if show_modified {
        columns.push((ArchiveField::Modified, 120.0));
    }
    ui.horizontal(|ui| {
        ui.add_space(4.0);
        for &(field, width) in &columns {
            let label = if order.field == field {
                format!(
                    "{} {}",
                    field.label(),
                    if order.descending { "v" } else { "^" }
                )
            } else {
                field.label().to_string()
            };
            let header = ui.add_enabled(
                field.available(listing.kind),
                egui::Button::new(egui::RichText::new(label).size(10.0).color(t.text_muted))
                    .frame(false)
                    .min_size(egui::vec2(width, 20.0)),
            );
            header.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::Button,
                    header.enabled(),
                    format!("Sort archive by {}", field.label()),
                )
            });
            #[cfg(feature = "visual-qa")]
            ui.ctx().data_mut(|d| {
                d.insert_temp(
                    egui::Id::new(("archive-sort-header", field.label())),
                    header.rect,
                )
            });
            let header =
                header.on_hover_text("Click to sort; right-click to save the visible list.");
            if header.clicked() {
                actions.sort_requested = Some(field);
            }
            header.context_menu(|ui| {
                let format = crate::archive_export::Format::Paths;
                let output = other_panel_path.join(format.listing_filename());
                if ui
                    .add_enabled(
                        export_idle && !visible_set.is_empty(),
                        egui::Button::new("Save visible paths as TXT"),
                    )
                    .on_hover_text(format!("Save to {}", output.display()))
                    .on_disabled_hover_text(if visible_set.is_empty() {
                        "No archive members match the current view."
                    } else {
                        "An archive report is being saved."
                    })
                    .clicked()
                {
                    let rows: Vec<_> = visible
                        .iter()
                        .copied()
                        .filter(|&row| row < listing.members.len())
                        .collect();
                    actions.save_members = Some(
                        crate::archive_export::format(&state.path, listing, &rows, format)
                            .map(|text| (output, text)),
                    );
                    ui.close();
                }
            });
        }
    });
    ui.separator();

    // The outer sheet scrolls controls/details/actions as they grow.
    // Keep member virtualization bounded even in its unbounded content UI.
    #[cfg(feature = "visual-qa")]
    let mut rendered_rows = Vec::new();
    let mut member_scroll = egui::ScrollArea::vertical().id_salt("archive-members");
    if std::mem::take(reset_scroll) {
        member_scroll = member_scroll.vertical_scroll_offset(0.0);
    }
    let member_rows = member_scroll
        .min_scrolled_height(0.0)
        .auto_shrink([false, false])
        .max_height(rows_height)
        .show_rows(ui, 30.0, visible.len(), |ui, rows| {
            // The cursor row may lie outside the rows drawn,
            // so scroll to where it would be.
            if std::mem::take(scroll_to_focused)
                && let Some(row) =
                    focused.and_then(|index| visible.iter().position(|&v| v == index))
            {
                let pitch = 30.0 + ui.spacing().item_spacing.y;
                let top = ui.max_rect().top() + (row as f32 - rows.start as f32) * pitch;
                ui.scroll_to_rect(
                    egui::Rect::from_min_size(
                        egui::pos2(ui.max_rect().left(), top),
                        egui::vec2(1.0, pitch),
                    ),
                    None,
                );
            }
            for row in rows {
                let index = visible[row];
                let synthetic = index >= listing.members.len();
                let member = if synthetic {
                    &listing
                        .tree
                        .as_ref()
                        .expect("folder IDs require tree")
                        .directories[index - listing.members.len()]
                } else {
                    &listing.members[index]
                };
                let selected = state.selected.contains(&index);
                let response = Frame::NONE
                    .fill(if selected {
                        t.bg_selected.linear_multiply(0.55)
                    } else if row % 2 == 0 {
                        t.bg_card.linear_multiply(0.18)
                    } else {
                        Color32::TRANSPARENT
                    })
                    .stroke(if *focused == Some(index) {
                        Stroke::new(1.0_f32, t.accent)
                    } else {
                        Stroke::NONE
                    })
                    .inner_margin(Margin::symmetric(4, 3))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let path = if folder_mode && !recursive_folder {
                                member
                                    .path
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .into_owned()
                            } else {
                                member.path.display().to_string()
                            };
                            let path = if synthetic {
                                format!("[Folder] {path}")
                            } else {
                                path
                            };
                            left_cell(
                                ui,
                                name_width,
                                22.0,
                                egui::Label::new(
                                    egui::RichText::new(path).size(11.0).color(t.text_secondary),
                                )
                                .truncate(),
                            );
                            let size = if member.is_dir {
                                String::new()
                            } else {
                                format_size(member.size)
                            };
                            let packed = if member.is_dir {
                                String::new()
                            } else if listing.kind != crate::archive::ArchiveKind::Zip {
                                "n/a".to_string()
                            } else {
                                format_size(member.compressed_size)
                            };
                            let ratio = if member.is_dir || member.compressed_size == 0 {
                                String::new()
                            } else {
                                format!(
                                    "{:.1}x",
                                    member.size as f64 / member.compressed_size as f64
                                )
                            };
                            let modified = crate::search::modified_label(member.modified);
                            let summary = match summary_field {
                                ArchiveField::Compression => member
                                    .zip_info
                                    .as_ref()
                                    .map_or_else(|| "—".into(), |info| info.compression.clone()),
                                ArchiveField::Encryption => member
                                    .zip_info
                                    .as_ref()
                                    .map_or_else(|| "—".into(), |info| info.encryption.clone()),
                                _ => ratio,
                            };
                            let mut values =
                                vec![(size, 72.0), (packed, 72.0), (summary, summary_width)];
                            if show_crc {
                                values.push((
                                    member
                                        .zip_info
                                        .as_ref()
                                        .and_then(|info| info.crc32)
                                        .map(|crc| format!("{crc:08X}"))
                                        .unwrap_or_else(|| "—".into()),
                                    80.0,
                                ));
                            }
                            if show_modified {
                                values.push((modified, 120.0));
                            }
                            for (value, width) in values {
                                ui.add_sized(
                                    [width, 22.0],
                                    egui::Label::new(
                                        egui::RichText::new(value).size(10.0).color(t.text_muted),
                                    ),
                                );
                            }
                        });
                    })
                    .response
                    .interact(Sense::click());
                #[cfg(feature = "visual-qa")]
                if !synthetic {
                    rendered_rows.push((member.path.clone(), response.rect));
                    ui.ctx().data_mut(|d| {
                        d.insert_temp(
                            egui::Id::new(("archive-member-row", member.path.clone())),
                            response.rect,
                        )
                    });
                }
                response.widget_info(|| {
                    if synthetic {
                        return egui::WidgetInfo::labeled(
                            egui::WidgetType::Button,
                            true,
                            format!("Open archive folder {}", member.path.display()),
                        );
                    }
                    egui::WidgetInfo::selected(
                        egui::WidgetType::SelectableLabel,
                        true,
                        selected,
                        member.path.display().to_string(),
                    )
                });
                if !synthetic && !member.is_dir {
                    let menu_id = ui.make_persistent_id((
                        "archive-entry-actions",
                        &state.path,
                        member.index,
                        &member.path,
                    ));
                    egui::Popup::context_menu(&response).id(menu_id).show(|ui| {
                        if let Some(parent) = member.path.parent()
                            && listing.tree.is_ok()
                            && (recursive_folder || folder.as_deref() != Some(parent))
                            && ui.button("Show in folder").clicked()
                        {
                            actions.reveal_member = Some(index);
                            ui.close();
                        }

                        let path = member.path.to_str();
                        if ui
                            .add_enabled(path.is_some(), egui::Button::new("Copy internal path"))
                            .on_disabled_hover_text("This path cannot be represented as UTF-8.")
                            .clicked()
                            && let Some(path) = path
                        {
                            actions.copy_member_path = Some(path.to_owned());
                            ui.close();
                        }

                        let format = state.copy_format;
                        let entry_listing = || {
                            crate::archive_export::format(&state.path, listing, &[index], format)
                        };
                        if ui
                            .button("Copy entry listing")
                            .on_hover_text(format!("Copy this entry as {}", format.label()))
                            .clicked()
                        {
                            actions.copy_members = Some(entry_listing().map(|text| (text, 1)));
                            ui.close();
                        }
                        let save = ui.add_enabled(
                            export_idle && listing_directory.is_some(),
                            egui::Button::new("Save entry listing"),
                        );
                        if let Some(directory) = listing_directory {
                            let output = directory.join(format.listing_filename());
                            if save
                                .on_hover_text(format!("Save to {}", output.display()))
                                .on_disabled_hover_text("An archive report is being saved.")
                                .clicked()
                            {
                                actions.save_members =
                                    Some(entry_listing().map(|text| (output, text)));
                                ui.close();
                            }
                        } else {
                            save.on_disabled_hover_text(
                                "Choose an extraction folder and wait for any active extraction.",
                            );
                        }

                        let destination = state.extract_destination.resolve(
                            &state.path,
                            other_panel_path,
                            &state.custom_extract_folder,
                        );
                        let extract = ui.add_enabled(
                            member_actions_idle && destination.is_some(),
                            egui::Button::new("Extract this entry"),
                        );
                        if let Some(destination) = destination {
                            if extract
                                .on_hover_text(format!("Extract into {}", destination.display()))
                                .on_disabled_hover_text("An archive operation is running.")
                                .clicked()
                            {
                                actions.extract = Some(ExtractScope::Rows(vec![index]));
                                ui.close();
                            }
                        } else {
                            extract.on_disabled_hover_text("Choose a valid extraction folder.");
                        }

                        if zip
                            && ui
                                .add_enabled(
                                    member_actions_idle,
                                    egui::Button::new("Test this entry"),
                                )
                                .on_hover_text("Verify this ZIP entry without extracting it.")
                                .clicked()
                        {
                            actions.test_member = Some(index);
                            ui.close();
                        }
                    });
                }
                if response.clicked() {
                    let previous = *focused;
                    *focused = Some(index);
                    if ui.input(|input| input.modifiers.shift) {
                        let anchor = range_anchor.or(previous).or(Some(index));
                        *range_anchor = anchor;
                        select_member_range(
                            visible,
                            anchor,
                            Some(index),
                            listing.members.len(),
                            &mut state.selected,
                        );
                    } else if synthetic {
                        actions.navigate = Some(Some(member.path.clone()));
                    } else {
                        *range_anchor = Some(index);
                        if !state.selected.remove(&index) {
                            state.selected.insert(index);
                        }
                    }
                }
                if response.double_clicked()
                    && !ui.input(|input| input.modifiers.shift)
                    && member.is_dir
                    && listing.tree.is_ok()
                {
                    actions.navigate = Some(Some(member.path.clone()));
                }
            }
        });
    #[cfg(feature = "visual-qa")]
    ui.ctx().data_mut(|d| {
        d.insert_temp(egui::Id::new("archive-current-member-rows"), rendered_rows);
        d.insert_temp(
            egui::Id::new("archive-member-clip"),
            member_rows.inner_rect.intersect(ui.clip_rect()),
        );
    });
    #[cfg(not(feature = "visual-qa"))]
    let _ = member_rows;
    if visible.is_empty() {
        ui.label(
            egui::RichText::new("No matching members")
                .size(11.0)
                .color(t.text_muted),
        );
    }
    // The member last clicked or moved to, not the lowest
    // selected index.
    if let Some(member) = focused
        .or_else(|| state.selected.iter().next().copied())
        .and_then(|index| listing.members.get(index))
    {
        ui.separator();
        ui.label(
            egui::RichText::new(format!("#{}  |  {}", member.index, member.path.display()))
                .size(10.0)
                .color(t.text_muted),
        );
        let details = egui::CollapsingHeader::new("Member details")
            .id_salt("archive-member-details")
            .show(ui, |ui| {
                #[cfg(feature = "visual-qa")]
                let mut observed = Vec::new();
                egui::Grid::new("archive-member-metadata").num_columns(2).show(ui, |ui| {
                    for (label, value) in member_details(listing.kind, member) {
                        let name = ui.label(label);
                        let text = ui.label(&value);
                        #[cfg(feature = "visual-qa")]
                        observed.push((label.to_owned(), value.clone(), ui.clip_rect().contains_rect(name.rect.shrink(0.5)) && ui.clip_rect().contains_rect(text.rect.shrink(0.5))));
                        #[cfg(not(feature = "visual-qa"))]
                        let _ = (name, text);
                        ui.end_row();
                    }
                });
                if let Some(info) = &member.zip_info {
                    ui.horizontal_wrapped(|ui| {
                        let same_method = compression_method.as_deref() == Some(info.compression.as_str());
                        if ui.selectable_label(same_method, "Same compression")
                            .on_hover_text(format!("Toggle the compression filter for {}", info.compression))
                            .clicked()
                        {
                            *compression_method = (!same_method).then(|| info.compression.clone());
                            ui.ctx().request_repaint();
                        }
                        let same_encryption = *encrypted == Some(info.encrypted);
                        if ui.selectable_label(same_encryption, "Same encryption status")
                            .on_hover_text(if info.encrypted {
                                "Toggle the filter for encrypted ZIP entries"
                            } else {
                                "Toggle the filter for unencrypted ZIP entries"
                            })
                            .clicked()
                        {
                            *encrypted = (!same_encryption).then_some(info.encrypted);
                            ui.ctx().request_repaint();
                        }
                    });
                    if !info.comment.is_empty() {
                        ui.label("File comment");
                        egui::ScrollArea::vertical().id_salt(("zip-member-comment", member.index))
                            .max_height(100.0).show(ui, |ui| {
                                ui.add(egui::Label::new(&info.comment).wrap().selectable(true));
                            });
                    }
                }
                #[cfg(feature = "visual-qa")]
                ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("archive-rendered-details"), (member.path.clone(), observed)));
                ui.small("Declared archive metadata; not verified file contents or extraction permissions.");
            });
        #[cfg(feature = "visual-qa")]
        ui.ctx().data_mut(|d| {
            d.insert_temp(
                egui::Id::new("archive-details-header"),
                details.header_response.rect,
            )
        });
        #[cfg(not(feature = "visual-qa"))]
        let _ = details;
    }

    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(!visible_set.is_empty(), egui::Button::new(if folder_mode { "Select visible files" } else { "Select all" }))
            .on_hover_text("Add every visible real member; navigation folders are not extraction entries")
            .clicked()
        {
            state.selected.extend(visible_set.iter().copied());
        }
        for (invert, label) in [(true, "Invert visible"), (false, "Clear visible")] {
            let enabled = if invert { !visible_set.is_empty() } else { visible_set.iter().any(|id| state.selected.contains(id)) };
            if ui.add_enabled(enabled, egui::Button::new(label))
                .on_hover_text(if invert { "Toggle visible real members; keep hidden selections and exclude navigation folders" } else { "Deselect visible real members only; keep hidden selections" })
                .clicked()
            {
                change_visible_selection(visible_set, &mut state.selected, invert);
            }
        }
        let clear = ui.add_enabled(!state.selected.is_empty(), egui::Button::new("Clear")).on_hover_text("Clear the selection");
        #[cfg(feature = "visual-qa")]
        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("archive-clear-selection"), clear.rect));
        if clear.clicked() { state.selected.clear(); }
        if listing.kind == crate::archive::ArchiveKind::Zip {
            let repeated = ui.add_enabled(!visible_set.is_empty(), egui::Button::new("Select repeated CRC + size"))
                .on_hover_text("Add visible regular files sharing the same declared CRC-32 and size with another visible entry. Keep hidden selections; ignore unavailable CRCs and navigation folders. Candidates only: this does not verify equal file contents or read payloads.");
            #[cfg(feature = "visual-qa")]
            ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("archive-repeated-crc"), repeated.rect));
            if repeated.clicked() { state.selected.extend(repeated_crc_rows(listing, visible)); }
        }
        if ui.button("Save selection")
            .on_hover_text("Replace the saved set with all selected archive members, including hidden ones; an empty set can be saved")
            .clicked()
        {
            selection_memory.save(&state.selected, listing.members.len());
        }
        let saved_count = selection_memory.0.as_ref().map_or(0, Vec::len);
        if ui.add_enabled(selection_memory.0.is_some(), egui::Button::new(format!("Restore selection ({saved_count})")))
            .on_hover_text("Replace the current selection with the saved set, including hidden members; no extraction")
            .clicked()
        {
            selection_memory.restore(&mut state.selected, listing.members.len());
            *range_anchor = None;
        }
        let can_match_extension = focused.is_some_and(|id| visible.contains(&id) && listing.members.get(id).is_some_and(|member| member.is_regular && !member.is_dir));
        // A nested enabled UI consumes the remaining row width
        // before the parent can wrap this menu as one button.
        let extension_menu = ui.add_enabled(can_match_extension,
            egui::Button::new("Same extension").wrap_mode(egui::TextWrapMode::Extend));
        egui::Popup::menu(&extension_menu).show(|ui| {
                for (select, label) in [(true, "Select visible matches"), (false, "Deselect visible matches")] {
                    if ui.button(label).on_hover_text("Use the focused regular file's final suffix, ignoring case. Only visible regular files change; hidden selections stay intact.").clicked() {
                        let rows = same_extension_rows(listing, lower_paths.as_deref().unwrap_or(&[]), visible, *focused);
                        for id in rows {
                            if select { state.selected.insert(id); } else { state.selected.remove(&id); }
                        }
                        ui.close();
                    }
                }
        });
        for mode in [SimilarMember::Name, SimilarMember::Initial, SimilarMember::Folder, SimilarMember::Size, SimilarMember::ModifiedDay] {
            if similar_selection_menu(ui, listing, lower_paths.as_deref().unwrap_or(&[]), visible, *focused, &mut state.selected, mode) {
                *range_anchor = None;
            }
        }
        if listing.kind == crate::archive::ArchiveKind::Zip
            && similar_selection_menu(ui, listing, &[], visible, *focused, &mut state.selected, SimilarMember::Crc32)
        {
            *range_anchor = None;
        }
    });
    ui.add_space(4.0);
    ui.collapsing("Select by comparison", |ui| {
        ui.horizontal_wrapped(|ui| {
            for mode in [
                SimilarMember::Smaller,
                SimilarMember::Larger,
                SimilarMember::Older,
                SimilarMember::Newer,
            ] {
                if similar_selection_menu(
                    ui,
                    listing,
                    &[],
                    visible,
                    *focused,
                    &mut state.selected,
                    mode,
                ) {
                    *range_anchor = None;
                }
            }
        });
    });
    ui.collapsing("Select by mask", |ui| {
        if selection_mask.ui(
            ui,
            listing,
            lower_paths.as_deref().unwrap_or(&[]),
            visible,
            &mut state.selected,
        ) {
            *range_anchor = None;
        }
    });
    if !state.selected.is_empty() {
        ui.label(selection_stats.get(listing, &state.selected).label())
            .on_hover_text("Declared metadata for all selected real members, including hidden ones. Byte totals cover regular files only; directories do not expand implicitly. Not verified payload sizes or required disk space.");
    }
    if listing.kind == crate::archive::ArchiveKind::Zip
        && listing
            .members
            .iter()
            .any(|member| member.zip_info.as_ref().is_some_and(|info| info.encrypted))
    {
        ui.add_enabled_ui(state.extract.is_none() && state.check.is_none(), |ui| {
            let _ = archive_password_input(ui, &mut state.password);
        });
    }
    let idle = state.extract.is_none() && state.check.is_none();
    if idle && state.run.is_none() {
        let destination = ui.input_mut(|input| {
            let (event, path) =
                input
                    .events
                    .iter()
                    .enumerate()
                    .rev()
                    .find_map(|(event, input)| {
                        let egui::Event::Key {
                            key,
                            pressed: true,
                            repeat: false,
                            modifiers,
                            ..
                        } = input
                        else {
                            return None;
                        };
                        if !modifiers.ctrl || modifiers.alt || modifiers.shift || modifiers.mac_cmd
                        {
                            return None;
                        }
                        let path = match key {
                            egui::Key::Num0 => recent_outputs.front(),
                            key => [
                                egui::Key::Num1,
                                egui::Key::Num2,
                                egui::Key::Num3,
                                egui::Key::Num4,
                                egui::Key::Num5,
                                egui::Key::Num6,
                                egui::Key::Num7,
                                egui::Key::Num8,
                            ]
                            .iter()
                            .position(|digit| digit == key)
                            .and_then(|index| favorites.get(index))
                            .map(|favorite| &favorite.path),
                        }?;
                        path.is_absolute().then_some((event, path))
                    })?;
            input.events.remove(event);
            Some(path)
        });
        if let Some(path) = destination {
            state.extract_destination = ExtractDestination::SavedFolder(path.clone());
        }
    }
    ui.add_enabled_ui(idle, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label("Extract to");
            ui.selectable_value(
                &mut state.extract_destination,
                ExtractDestination::OtherPanel,
                "Other panel",
            );
            ui.selectable_value(
                &mut state.extract_destination,
                ExtractDestination::ArchiveFolder,
                "Beside archive",
            );
            ui.selectable_value(
                &mut state.extract_destination,
                ExtractDestination::NewFolder,
                "New folder",
            )
            .on_hover_text("Create a folder named after the archive beside it");
            ui.selectable_value(
                &mut state.extract_destination,
                ExtractDestination::Custom,
                "Custom folder",
            );
            ui.menu_button("Places", |ui| {
                let mut available = false;
                for (label, path) in [
                    ("Desktop", dirs::desktop_dir()),
                    ("Documents", dirs::document_dir()),
                    ("Downloads", dirs::download_dir()),
                ] {
                    let Some(path) = path.filter(|path| path.is_absolute()) else {
                        continue;
                    };
                    available = true;
                    let selected = matches!(
                        &state.extract_destination,
                        ExtractDestination::SavedFolder(current) if current == &path
                    );
                    if ui
                        .add(egui::Button::new(label).selected(selected))
                        .on_hover_text(path.display().to_string())
                        .clicked()
                    {
                        state.extract_destination = ExtractDestination::SavedFolder(path);
                        ui.close();
                    }
                }
                if !available {
                    ui.weak("No standard folders are configured.");
                }
            });
            if !favorites.is_empty() {
                ui.menu_button("Favorites", |ui| {
                    ui.set_width(250.0);
                    egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                        for (index, favorite) in favorites.iter().enumerate() {
                            let selected = matches!(
                                &state.extract_destination,
                                ExtractDestination::SavedFolder(path) if path == &favorite.path
                            );
                            let button = egui::Button::new(&favorite.name).selected(selected).truncate();
                            let button = if index < 8 {
                                button.shortcut_text(format!("Ctrl+{}", index + 1))
                            } else {
                                button
                            };
                            if ui.add_enabled(
                                favorite.path.is_absolute(),
                                button,
                            )
                            .on_hover_text(favorite.path.display().to_string())
                            .clicked() {
                                state.extract_destination = ExtractDestination::SavedFolder(favorite.path.clone());
                                ui.close();
                            }
                        }
                    });
                });
            }
            if !recent_outputs.is_empty() {
                ui.menu_button("Recent outputs", |ui| {
                    ui.set_width(290.0);
                    egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                        for (index, path) in recent_outputs.iter().enumerate() {
                            let selected = matches!(
                                &state.extract_destination,
                                ExtractDestination::SavedFolder(current) if current == path
                            );
                            let label = path.display().to_string();
                            let button = egui::Button::new(&label).selected(selected).truncate();
                            let button = if index == 0 { button.shortcut_text("Ctrl+0") } else { button };
                            if ui.add(button)
                                .on_hover_text(label)
                                .clicked()
                            {
                                state.extract_destination = ExtractDestination::SavedFolder(path.clone());
                                ui.close();
                            }
                        }
                    });
                });
            }
        });
        if state.extract_destination == ExtractDestination::Custom {
            ui.add(
                egui::TextEdit::singleline(&mut state.custom_extract_folder)
                    .hint_text("Absolute folder path")
                    .desired_width(f32::INFINITY),
            );
        }
        if listing.kind == crate::archive::ArchiveKind::Zip {
            ui.checkbox(&mut state.zip_extract_options.rename_existing, "Rename incoming files on conflict")
                .on_hover_text("Keep existing entries and save incoming ZIP files with a numbered suffix. Conflicting symbolic links are skipped.");
            ui.checkbox(&mut state.zip_extract_options.flatten, "Extract without folders")
                .on_hover_text("Save files directly in the output folder. Directory entries and symbolic links are skipped.");
        }
        ui.checkbox(
            &mut state.open_output_after_extract,
            "Open output folder after extraction",
        );
    });
    let resolved_dest = state.extract_destination.resolve(
        &state.path,
        other_panel_path,
        &state.custom_extract_folder,
    );
    let dest = resolved_dest.as_deref();
    ui.add_enabled_ui(idle, |ui| {
        ui.horizontal_wrapped(|ui| {
            if let Some(path) = dest.filter(|path| {
                state.extract_destination != ExtractDestination::NewFolder
                    && crate::session::valid_default_archive_output(path)
                    && default_output.as_deref() != Some(*path)
            }) && ui
                .small_button("Save as default")
                .on_hover_text("Use this folder when opening another archive")
                .clicked()
            {
                *default_output = Some(path.to_owned());
            }
            if let Some(path) = default_output.as_ref()
                && ui
                    .small_button("Clear default")
                    .on_hover_text(format!("Default: {}", path.display()))
                    .clicked()
            {
                *default_output = None;
            }
        });
    });
    if state.extract_destination != ExtractDestination::Custom
        && let Some(dest) = dest
    {
        let path = dest.display().to_string();
        ui.add(egui::Label::new(&path).truncate())
            .on_hover_text(path);
    }
    if let Some(path) = dest {
        let check = state.archive_space_check.as_ref();
        let pending = check.is_some_and(|check| check.receiver.is_some());
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    idle && !pending,
                    egui::Button::new("Check free space").small(),
                )
                .clicked()
            {
                actions.check_output_space = Some(path.to_owned());
            }
            if let Some(check) = check.filter(|check| check.path == path) {
                use crate::ports::{SpacePrecision, SpaceProbeOutcome};
                match &check.result {
                    Some((volume_path, SpaceProbeOutcome::Known { bytes, precision })) => {
                        let qualifier = if *precision == SpacePrecision::Exact {
                            ""
                        } else {
                            "at least "
                        };
                        ui.label(format!("Free space: {qualifier}{}", format_size(*bytes)))
                            .on_hover_text(format!(
                                "Measured at {}. Available space can change before extraction.",
                                volume_path.display()
                            ));
                    }
                    Some((_, SpaceProbeOutcome::Unknown(failure))) => {
                        ui.label("Free space unavailable")
                            .on_hover_text(&failure.message);
                    }
                    None if pending => {
                        ui.label("Checking free space…");
                    }
                    None => {
                        ui.label("Free space unavailable");
                    }
                }
            }
        });
    }
    let can_extract = idle && dest.is_some();
    let destination_error = if state.extract_destination == ExtractDestination::Custom {
        "Enter a valid absolute folder path"
    } else {
        "Could not derive a destination from the archive name"
    };
    let dest_hint = dest.map_or_else(
        || destination_error.to_owned(),
        |path| format!("Extract into {}", path.display()),
    );
    let measured_space = state
        .archive_space_check
        .as_ref()
        .filter(|check| Some(check.path.as_path()) == dest)
        .and_then(|check| check.result.as_ref())
        .map(|(_, outcome)| outcome);
    let estimate = |ui: &mut egui::Ui, scope: ExtractScope| {
        use crate::ports::{SpacePrecision, SpaceProbeOutcome};

        let bytes = scope.estimated_bytes(listing, &state.selected, visible);
        let size = u64::try_from(bytes).map_or_else(|_| format!("{bytes} B"), format_size);
        ui.label(format!("Declared unpacked file size: {size}"));
        if let Some(SpaceProbeOutcome::Known {
            bytes: free,
            precision: SpacePrecision::Exact,
        }) = measured_space
            && bytes > u128::from(*free)
        {
            ui.colored_label(t.accent_red, "Declared size exceeds measured free space");
        }
        ui.small("Estimate from archive metadata before skipping conflicts. Filesystem overhead and temporary data are excluded.");
    };
    ui.horizontal_wrapped(|ui| {
        let n = state.selected.len();
        let hidden = if !folder_mode && !has_filters
        {
            0
        } else {
            state
                .selected
                .iter()
                .filter(|index| !visible_set.contains(*index))
                .count()
        };
        if ui
            .add_enabled(
                n > 0 && can_extract,
                super::dialog_button(
                    t,
                    super::ButtonRole::Primary,
                    egui::RichText::new(extract_selected_label(n, hidden, &state.extract_destination)).size(13.0),
                ),
            )
            .on_hover_text(&dest_hint)
            .on_hover_ui(|ui| estimate(ui, ExtractScope::Selected))
            .on_disabled_hover_text(if dest.is_none() {
                destination_error
            } else if n == 0 {
                "Click members, or move with Up/Down and press Enter, to \
                 select them"
            } else {
                "An archive operation is running"
            })
            .clicked()
        {
            actions.extract = Some(ExtractScope::Selected);
        }
        let visible_count = visible_set.len();
        if visible_count < listing.members.len()
            && ui
                .add_enabled(
                    visible_count > 0 && can_extract,
                    super::dialog_button(
                        t,
                        super::ButtonRole::Secondary,
                        egui::RichText::new(format!("Extract visible ({visible_count})")).size(13.0),
                    ),
                )
                .on_hover_text(format!(
                    "{dest_hint}. Use all displayed archive entries, including rows outside the viewport. Navigation folders do not expand into their contents."
                ))
                .on_hover_ui(|ui| estimate(ui, ExtractScope::Visible))
                .on_disabled_hover_text(if dest.is_none() {
                    destination_error
                } else if visible_count == 0 {
                    "No archive entries match this view"
                } else {
                    "An archive operation is running"
                })
                .clicked()
        {
            actions.extract = Some(ExtractScope::Visible);
        }
        let match_count = state.search_match_rows.len();
        if match_count > 0
            && ui
                .add_enabled(
                    can_extract && state.run.is_none(),
                    super::dialog_button(
                        t,
                        super::ButtonRole::Secondary,
                        egui::RichText::new(format!("Extract search matches ({match_count})")).size(13.0),
                    ),
                )
                .on_hover_text(format!(
                    "{dest_hint}. Use the original search matches, including those hidden by the current view."
                ))
                .on_disabled_hover_text(if dest.is_none() {
                    destination_error
                } else {
                    "An archive operation is running"
                })
                .clicked()
        {
            actions.extract = Some(ExtractScope::Rows(state.search_match_rows.clone()));
        }
        let all_hint = if listing.truncated {
            format!(
                "{dest_hint}. Scan limit reached: only the {} listed members \
                 are extracted",
                listing.members.len()
            )
        } else {
            dest_hint.clone()
        };
        let all_button = ui
            .add_enabled(
                !listing.members.is_empty() && can_extract,
                super::dialog_button(
                    t,
                    super::ButtonRole::Secondary,
                    egui::RichText::new(extract_all_label(listing)).size(13.0),
                ),
            )
            .on_hover_text(all_hint)
            .on_hover_ui(|ui| estimate(ui, ExtractScope::All))
            .on_disabled_hover_text(if dest.is_none() {
                destination_error
            } else if listing.members.is_empty() {
                "This archive has no listed entries"
            } else {
                "An archive operation is running"
            });
        #[cfg(feature = "visual-qa")]
        ui.ctx().data_mut(|data| {
            data.insert_temp(egui::Id::new("archive-extract-all"), all_button.rect)
        });
        if all_button.clicked() {
            actions.extract = Some(ExtractScope::All);
        }
    });
    actions
}
