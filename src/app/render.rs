use super::*;
use crate::panel::{FacetSet, KindFacet, SortOrder};

#[derive(Default)]
pub struct PanelRenderOutcome {
    pub tree_toggle: bool,
    /// A row asked for its context menu: the request, or why it has none.
    pub context_menu_request: Option<Result<ui_state::ContextMenuCandidate, String>>,
    pub copy_preview_text: Option<std::sync::Arc<str>>,
    pub(crate) apply_column_preset_to_both: Option<usize>,
    pub(crate) apply_column_preset_to_pane_tabs: Option<usize>,
    pub(crate) copy_column_preset: Option<Result<String, String>>,
    pub(crate) folder_location: Option<super::miller_browser::FolderLocationAction>,
    pub(crate) folder_tab: Option<super::miller_browser::FolderTabRequest>,
}

fn file_name_of(path: &std::path::Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn text_preview_scroll_id(panel_side: &str) -> egui::Id {
    egui::Id::new(("text_preview", panel_side))
}

pub(super) fn request_text_preview_scroll(
    ctx: &egui::Context,
    panel_side: &str,
    command: ScrollCommand,
) {
    ctx.data_mut(|data| {
        data.insert_temp(
            text_preview_scroll_id(panel_side).with("keyboard_scroll"),
            command,
        );
    });
}

/// Whether the pane's text preview now shows a different file than last
/// frame, so its scroll offset should go back to the top. Only the last
/// path per pane is kept, so memory does not grow with every file viewed.
fn text_preview_path_changed(
    ctx: &egui::Context,
    scroll_id: egui::Id,
    path: &std::path::Path,
) -> bool {
    let key = scroll_id.with("last_path");
    ctx.data_mut(|data| {
        let changed = data.get_temp::<std::path::PathBuf>(key).as_deref() != Some(path);
        if changed {
            data.insert_temp(key, path.to_path_buf());
        }
        changed
    })
}

/// What a laid-out text preview depends on. The content is identified by its
/// `Arc`: the key holds a clone, so the allocation cannot be reused for other
/// text while the key lives, and a reloaded file always gets a new `Arc`.
#[derive(Clone)]
struct TextPreviewLayoutKey {
    content: std::sync::Arc<str>,
    wrap_width: f32,
    text_scale: f32,
    pixels_per_point: f32,
    color: Color32,
    format: Option<crate::document_preview::DocumentKind>,
    syntax: Option<&'static str>,
    dark: bool,
}

impl TextPreviewLayoutKey {
    fn same_layout(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.content, &other.content)
            && self.wrap_width.to_bits() == other.wrap_width.to_bits()
            && self.pixels_per_point.to_bits() == other.pixels_per_point.to_bits()
            && self.text_scale.to_bits() == other.text_scale.to_bits()
            && self.color == other.color
            && self.format == other.format
            && self.syntax == other.syntax
            && self.dark == other.dark
    }
}

/// The text preview body laid out once per (content, width, scale, color).
/// A plain wrapped label hashes the whole text (up to 1 MB) every frame to
/// find its cached layout; this keeps the galley per pane instead.
fn text_preview_galley(
    ui: &egui::Ui,
    scroll_id: egui::Id,
    key: TextPreviewLayoutKey,
) -> std::sync::Arc<egui::Galley> {
    let memory_id = scroll_id.with("galley");
    let cached = ui.ctx().data(|data| {
        data.get_temp::<(TextPreviewLayoutKey, std::sync::Arc<egui::Galley>)>(memory_id)
    });
    if let Some((cached_key, galley)) = cached
        && cached_key.same_layout(&key)
    {
        return galley;
    }
    let mut job = match key.format {
        Some(kind) => {
            crate::document_preview::layout(&key.content, kind, key.color, key.wrap_width)
        }
        None if key.syntax.is_some() => crate::code_preview::highlight(
            ui,
            &key.content,
            key.syntax.unwrap(),
            key.wrap_width,
            key.dark,
        ),
        None => egui::text::LayoutJob::simple(
            key.content.to_string(),
            egui::FontId::monospace(12.0),
            key.color,
            key.wrap_width,
        ),
    };
    crate::preview_typography::scale_job(&mut job, key.text_scale);
    let galley = ui.ctx().fonts_mut(|fonts| fonts.layout_job(job));
    ui.ctx()
        .data_mut(|data| data.insert_temp(memory_id, (key, galley.clone())));
    galley
}

/// The close button shared by the image, text and Get Info previews.
fn close_preview_button(ui: &mut egui::Ui) -> bool {
    let response = ui.small_button("\u{00d7}");
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), "Close preview")
    });
    response.on_hover_text("Close preview (Esc)").clicked()
}

/// "Preview unavailable" and its cause, announced to assistive tech as a
/// status update since it replaces a spinner without any focus change.
fn preview_failure_text(ui: &mut egui::Ui, message: &str, t: &ThemeColors) {
    ui.label(
        egui::RichText::new("Preview unavailable")
            .size(13.0)
            .strong()
            .color(t.text_primary),
    );
    ui.add_space(4.0);
    let response = ui.label(
        egui::RichText::new(message)
            .size(11.0)
            .color(t.text_secondary),
    );
    let announcement = format!("Preview unavailable: {message}");
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::Status);
        node.set_live(egui::accesskit::Live::Polite);
        node.set_label(announcement);
    });
}

/// Why image previews are off: the kill switch, the Developer diagnostics
/// toggle, or a staged rollout that has not reached this install.
fn image_preview_disabled_reason(state: crate::feature_flags::FeatureSnapshot) -> &'static str {
    if state.environment_killed {
        "Turned off by COMMANDER_DISABLE_IMAGE_PREVIEW"
    } else if state.runtime_killed {
        "Turned off under Developer diagnostics \u{203a} Runtime controls"
    } else {
        "Not yet rolled out to this install"
    }
}

#[derive(Clone)]
struct BookChoice {
    owner: std::sync::Arc<crate::fictionbook_preview::BookCollection>,
    index: usize,
}
#[allow(clippy::too_many_arguments)]
fn render_book_preview(
    ui: &mut egui::Ui,
    path: &std::path::Path,
    books: &std::sync::Arc<crate::fictionbook_preview::BookCollection>,
    image_cache: &mut crate::image_cache::ImageCache,
    t: &ThemeColors,
    panel_side: &str,
    close: &mut bool,
    copy: &mut Option<std::sync::Arc<str>>,
    high_contrast: bool,
) {
    let id = egui::Id::new(("book-choice", panel_side));
    let mut choice = ui
        .ctx()
        .data(|data| data.get_temp::<BookChoice>(id))
        .filter(|choice| std::sync::Arc::ptr_eq(&choice.owner, books))
        .unwrap_or(BookChoice {
            owner: std::sync::Arc::clone(books),
            index: 0,
        });
    ui.horizontal_wrapped(|ui| {
        ui.label(format!("Book ({})", books.books.len()));
        let menu = egui::ComboBox::from_id_salt(id.with("menu"))
            .width(260.0)
            .truncate()
            .selected_text(
                books
                    .books
                    .get(choice.index)
                    .map_or("", |book| book.name.as_str()),
            )
            .show_ui(ui, |ui| {
                for (index, book) in books.books.iter().enumerate() {
                    let response = ui.selectable_value(&mut choice.index, index, &book.name);
                    #[cfg(any(test, feature = "visual-qa"))]
                    ui.ctx()
                        .data_mut(|data| data.insert_temp(id.with(index), response.rect));
                    #[cfg(not(any(test, feature = "visual-qa")))]
                    let _ = response;
                }
            });
        #[cfg(any(test, feature = "visual-qa"))]
        ui.ctx()
            .data_mut(|data| data.insert_temp(id.with("menu-rect"), menu.response.rect));
        #[cfg(not(any(test, feature = "visual-qa")))]
        let _ = menu;
    });
    let text = books
        .books
        .get(choice.index)
        .map(|book| std::sync::Arc::clone(&book.text));
    #[cfg(feature = "visual-qa")]
    ui.ctx().data_mut(|data| {
        data.insert_temp(
            egui::Id::new(("book-selected", panel_side)),
            (std::sync::Arc::clone(books), choice.index),
        )
    });
    ui.ctx().data_mut(|data| data.insert_temp(id, choice));
    render_text_preview(
        ui,
        path,
        text.as_ref(),
        image_cache,
        t,
        panel_side,
        close,
        copy,
        high_contrast,
    );
}

pub(super) fn queue_search_match_preview(
    ctx: &egui::Context,
    side: ActivePanel,
    path: PathBuf,
    line: usize,
) {
    let side = match side {
        ActivePanel::Left => "left",
        ActivePanel::Right => "right",
    };
    ctx.data_mut(|data| {
        data.insert_temp(egui::Id::new(("document_source", side)), true);
        data.insert_temp(
            text_preview_scroll_id(side).with("search-match"),
            (path, line),
        );
    });
}

#[allow(clippy::too_many_arguments)]
fn render_text_preview(
    ui: &mut egui::Ui,
    path: &std::path::Path,
    content: Option<&std::sync::Arc<str>>,
    image_cache: &mut crate::image_cache::ImageCache,
    t: &ThemeColors,
    panel_side: &str,
    close_preview: &mut bool,
    copy_preview_text: &mut Option<std::sync::Arc<str>>,
    high_contrast: bool,
) {
    let load_state = image_cache.text_preview_load_state(path);
    Frame::NONE
        .fill(t.bg_panel)
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            // The close button is placed first so a long name truncates
            // (full name on hover) instead of pushing it out of the pane.
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if close_preview_button(ui) {
                        *close_preview = true;
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(file_name_of(path))
                                    .size(12.0)
                                    .strong()
                                    .color(t.text_primary),
                            )
                            .truncate(),
                        );
                    });
                });
            });
            let kind = crate::document_preview::kind(path);
            if crate::rtf_preview::supported(path) {
                ui.small("RTF document · text only");
            }
            if crate::fictionbook_preview::supported(path) {
                ui.small(if crate::fictionbook_preview::compressed(path) { "Zipped FB2 book · text only" } else { "FB2 book · text only" });
            }
            if crate::office_preview::supported(path) {
                ui.small(if crate::epub_preview::supported(path) { "EPUB book · text only" } else { "Office document · text only" });
            }
            let route = crate::route_preview::supported(path);
            let json = crate::json_preview::is_json(path);
            let table_delimiter = crate::table_preview::delimiter(path);
            let source_key = egui::Id::new(("document_source", panel_side));
            let mut source = ui
                .ctx()
                .data(|data| data.get_temp::<bool>(source_key).unwrap_or(false));
            if kind.is_some() || table_delimiter.is_some() || json || route {
                ui.horizontal(|ui| {
                    let formatted_mode = ui.selectable_value(
                        &mut source,
                        false,
                        if route { "Route" } else if table_delimiter.is_some() {
                            "Table"
                        } else {
                            "Formatted"
                        },
                    );
                    let source_mode = ui.selectable_value(&mut source, true, "Source");
                    #[cfg(feature = "visual-qa")]
                    if json || route {
                        ui.ctx().data_mut(|data| {
                            data.insert_temp(
                                egui::Id::new(("json-preview-mode", panel_side, false)),
                                formatted_mode.rect,
                            );
                            data.insert_temp(
                                egui::Id::new(("json-preview-mode", panel_side, true)),
                                source_mode.rect,
                            );
                        });
                    }
                    #[cfg(not(feature = "visual-qa"))]
                    let _ = (formatted_mode, source_mode);
                });
                ui.ctx()
                    .data_mut(|data| data.insert_temp(source_key, source));
            }
            let wrap_key = egui::Id::new(("text_preview_wrap", panel_side));
            let syntax_key = egui::Id::new(("text_preview_syntax", panel_side));
            let numbers_key = egui::Id::new(("text_preview_numbers", panel_side));
            let mut whitespace = false;
            let plain_source = (kind.is_none() && table_delimiter.is_none() && !route) || source;
            let mut numbers = ui
                .ctx()
                .data(|data| data.get_temp::<bool>(numbers_key).unwrap_or(true));
            let mut wrap = ui
                .ctx()
                .data(|data| data.get_temp::<bool>(wrap_key).unwrap_or(true));
            let mut syntax = ui
                .ctx()
                .data(|data| data.get_temp::<bool>(syntax_key).unwrap_or(true));
            let language = crate::code_preview::language(path);
            let within_budget =
                content.is_none_or(|text| text.len() <= crate::code_preview::SYNTAX_BYTE_LIMIT);
            if (kind.is_none() && table_delimiter.is_none() && !route) || source {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    ui.checkbox(&mut wrap, "Wrap lines");
                    ui.checkbox(&mut numbers, "Line numbers");
                    whitespace = crate::preview_whitespace::toolbar(ui, text_preview_scroll_id(panel_side).with("whitespace"));
                    if language.is_some() {
                        ui.add_enabled(
                            !high_contrast && within_budget,
                            egui::Checkbox::new(&mut syntax, "Syntax colors"),
                        );
                    }
                });
                if language.is_some() && !within_budget {
                    ui.small(
                        "Syntax colors are limited to 64 KiB; the loaded text remains visible.",
                    );
                }
                ui.ctx().data_mut(|data| {
                    data.insert_temp(wrap_key, wrap);
                    data.insert_temp(syntax_key, syntax);
                    data.insert_temp(numbers_key, numbers);
                });
            }
            ui.add(egui::Separator::default().spacing(4.0));

            // `PreviewContent::Text` owns its body, so show it whenever it is
            // present. The cache's single text slot may since have been
            // cancelled or retargeted by the other pane, which would otherwise
            // leave this pane on a spinner forever.
            if let Some(content) = content {
                if route && !source {
                    if let Some(text)=crate::route_preview::render(ui, content, panel_side) {
                        *copy_preview_text=Some(std::sync::Arc::from(text));
                    }
                    return;
                }
                if let Some(delimiter) = table_delimiter.filter(|_| !source) {
                    if let Some(text) = crate::table_preview::render(ui, content, delimiter, panel_side) {
                        *copy_preview_text = Some(std::sync::Arc::from(text));
                    }
                    return;
                }
                let formatted_json = (json && !source)
                    .then(|| crate::json_preview::formatted(ui, content, panel_side));
                let content = formatted_json.as_ref().unwrap_or(content);
                let text_scale =
                    crate::preview_typography::toolbar(ui, text_preview_scroll_id(panel_side));
                let lines_id = text_preview_scroll_id(panel_side).with("lines");
                let mut lines = plain_source
                    .then(|| crate::preview_lines::PreviewLines::load(ui, lines_id, content));
                let gutter = if numbers {
                    lines.as_ref().map_or(0.0, |lines| lines.gutter_width(ui))
                } else {
                    0.0
                };
                let mut jump_to_match = false;
                if let Some(lines) = &mut lines {
                    let request = ui.ctx().data_mut(|data| {
                        data.remove_temp::<(PathBuf, usize)>(
                            text_preview_scroll_id(panel_side).with("search-match"),
                        )
                    });
                    if let Some((target, line)) = request
                        && target == path
                    {
                        jump_to_match = lines.go_to_line(line);
                        if !jump_to_match {
                            ui.colored_label(t.accent_warning, "The matched line is unavailable in this preview");
                        }
                    }
                }
                if let Some(lines) = &mut lines {
                    lines.toolbar(ui, lines_id);
                }
                let galley = text_preview_galley(
                    ui,
                    text_preview_scroll_id(panel_side),
                    TextPreviewLayoutKey {
                        content: lines
                            .as_ref()
                            .and_then(crate::preview_lines::PreviewLines::display_content)
                            .unwrap_or(content)
                            .clone(),
                        wrap_width: if wrap || (!source && kind.is_some()) {
                            (ui.available_width() - gutter).max(24.0)
                        } else {
                            f32::INFINITY
                        },
                        text_scale,
                        pixels_per_point: ui.ctx().pixels_per_point(),
                        color: t.text_secondary,
                        format: if source { None } else { kind },
                        syntax: if syntax && within_budget && !high_contrast {
                            language
                        } else {
                            None
                        },
                        dark: t.is_dark(),
                    },
                );
                #[cfg(feature="visual-qa")]
                if route && source {ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("gpx-source-shown",panel_side)),galley.text().to_owned()));}
                if let Some(lines) = &mut lines {
                    lines.update_layout(&galley);
                }
                let find_id = text_preview_scroll_id(panel_side).with("find");
                let mut find =
                    crate::preview_find::PreviewFind::toolbar(ui, find_id, path, &galley);
                let copy = ui.add_enabled(!galley.text().is_empty(), egui::Button::new("Copy displayed text"))
                    .on_hover_text("Copy the entire displayed preview text, including portions outside the viewport; loaded text only");
                #[cfg(any(test, feature = "visual-qa"))]
                ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new(("copy-preview-text", panel_side)), copy.rect));
                if copy.clicked() {
                    *copy_preview_text = Some(std::sync::Arc::from(galley.text()));
                }
                if let Some(lines) = &mut lines
                    && let Some(text) = lines.copy_range_control(ui)
                {
                    *copy_preview_text = Some(text);
                }
                if let Some(crate::preview_find::SearchTextAction::Copy(text)) = find.search_text_controls(ui, find_id, None, plain_source.then_some(path)) {
                    *copy_preview_text = Some(text);
                }
                // The preview follows the cursor, and each newly shown file
                // opens at its top.
                let scroll_id = text_preview_scroll_id(panel_side);
                let mut scroll = egui::ScrollArea::both()
                    .id_salt(scroll_id)
                    .animated(!jump_to_match);
                if text_preview_path_changed(ui.ctx(), scroll_id, path) {
                    ui.ctx().data_mut(|data| {
                        data.remove_temp::<ScrollCommand>(scroll_id.with("keyboard_scroll"));
                    });
                    scroll = scroll.scroll_offset(Vec2::ZERO);
                } else if let Some(command) = ui.ctx().data_mut(|data| {
                    data.remove_temp::<ScrollCommand>(scroll_id.with("keyboard_scroll"))
                }) {
                    let offset = ui.ctx().data(|data| {
                        data.get_temp::<Vec2>(scroll_id.with("keyboard_offset"))
                            .unwrap_or(Vec2::ZERO)
                    });
                    scroll = scroll.scroll_offset(apply_scroll_command(
                        offset,
                        command,
                        ui.available_height().max(24.0),
                    ));
                }
                let output = scroll.auto_shrink([false; 2]).show(ui, |ui| {
                    ui.style_mut().interaction.selectable_labels = true;
                    let response = ui
                        .horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            if gutter > 0.0 {
                                ui.allocate_space(Vec2::new(gutter, 0.0));
                            }
                            ui.add(egui::Label::new(galley.clone()))
                        })
                        .inner;
                    find.decorate(ui, response.rect.min, t.text_primary);
                    let whitespace_counts = if whitespace {
                        crate::preview_whitespace::paint(ui, &galley, response.rect.min, t.text_muted)
                    } else { [0, 0] };
                    #[cfg(feature = "visual-qa")]
                    ui.ctx().data_mut(|data| data.insert_temp(scroll_id.with("whitespace-counts"), whitespace_counts));
                    #[cfg(not(feature = "visual-qa"))]
                    let _ = whitespace_counts;
                    if let Some(lines) = &mut lines {
                        lines.paint_and_reveal(ui, response.rect.min, gutter, t.text_muted);
                    }
                });
                ui.ctx().data_mut(|data| {
                    data.insert_temp(scroll_id.with("keyboard_offset"), output.state.offset);
                });
                find.save(ui, find_id);
                if let Some(lines) = lines {
                    lines.save(ui, lines_id);
                }
                return;
            }

            match load_state {
                crate::image_cache::TextPreviewLoadState::Idle
                | crate::image_cache::TextPreviewLoadState::Debouncing
                | crate::image_cache::TextPreviewLoadState::Loading => {
                    ui.centered_and_justified(|ui| {
                        ui.vertical_centered(|ui| {
                            ui.spinner();
                            ui.add_space(8.0);
                            ui.label(
                                egui::RichText::new("Loading preview")
                                    .size(11.0)
                                    .color(t.text_muted),
                            );
                        });
                    });
                }
                crate::image_cache::TextPreviewLoadState::Waiting => {
                    ui.centered_and_justified(|ui| {
                        ui.vertical_centered(|ui| {
                            ui.spinner();
                            ui.add_space(8.0);
                            ui.label(
                                egui::RichText::new("Finishing the previous preview")
                                    .size(11.0)
                                    .color(t.text_muted),
                            );
                        });
                    });
                }
                crate::image_cache::TextPreviewLoadState::Failed(error) => {
                    ui.centered_and_justified(|ui| {
                        ui.vertical_centered(|ui| {
                            preview_failure_text(ui, error.message(), t);
                            ui.add_space(10.0);
                            if ui.button("\u{21bb} Retry").clicked() {
                                image_cache.retry_text_preview(path);
                                ui.ctx().request_repaint();
                            }
                        });
                    });
                }
                // Ready without content: the body is about to be published.
                crate::image_cache::TextPreviewLoadState::Ready => {}
            }
        });
}

/// One quick-filter chip. Its on/off state is shown by fill and published
/// as a toggle, so assistive tech hears "pressed" rather than a plain button.
fn facet_chip(ui: &mut egui::Ui, label: &str, active: bool, t: &ThemeColors) -> egui::Response {
    let fill = if active {
        t.accent.linear_multiply(0.3)
    } else {
        t.bg_card
    };
    let response = ui.add(
        egui::Button::new(egui::RichText::new(label).size(10.0).color(t.text_primary))
            .fill(fill)
            .corner_radius(CornerRadius::same(2)),
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), active, label)
    });
    response
}

/// The kind chips, one exclusive group.
const KIND_CHIPS: &[(&str, KindFacet)] = &[
    ("Folders", KindFacet::Folders),
    ("Images", KindFacet::Images),
    ("Docs", KindFacet::Docs),
    ("Archives", KindFacet::Archives),
    ("Code", KindFacet::Code),
];

const EXTRA_KIND_FILTERS: &[(&str, KindFacet)] = &[
    ("Regular files", KindFacet::RegularFiles),
    ("Empty files", KindFacet::EmptyFiles),
    ("Symlinks", KindFacet::Symlinks),
    ("Broken links", KindFacet::BrokenSymlinks),
    #[cfg(unix)]
    ("Executable files", KindFacet::ExecutableFiles),
    #[cfg(unix)]
    ("Multiple hard links", KindFacet::MultipleHardLinks),
    #[cfg(unix)]
    (
        "FIFO",
        KindFacet::Special(crate::query::SpecialFileType::Fifo),
    ),
    #[cfg(unix)]
    (
        "Sockets",
        KindFacet::Special(crate::query::SpecialFileType::Socket),
    ),
    #[cfg(unix)]
    (
        "Block devices",
        KindFacet::Special(crate::query::SpecialFileType::BlockDevice),
    ),
    #[cfg(unix)]
    (
        "Character devices",
        KindFacet::Special(crate::query::SpecialFileType::CharDevice),
    ),
];

/// The minimum-size chips, one exclusive group.
const SIZE_CHIPS: [(&str, u64); 2] = [(">1MB", 1 << 20), (">100MB", 100 << 20)];

/// Pick `value` in an exclusive chip group, or clear the group when it is
/// already the pick.
fn toggle_choice<T: PartialEq>(slot: &mut Option<T>, value: T) {
    *slot = if slot.as_ref() == Some(&value) {
        None
    } else {
        Some(value)
    };
}

/// A modification-age chip: "within the last N days" (max age) or "older
/// than N days" (min age).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AgeChip {
    Within(u64),
    Older(u64),
}

/// The age chips with their hover text. "24h" rather than "Today": the
/// facet counts back from now, not from midnight.
const AGE_CHIPS: [(&str, &str, AgeChip); 4] = [
    ("24h", "Modified in the last 24 hours", AgeChip::Within(1)),
    ("Week", "Modified in the last 7 days", AgeChip::Within(7)),
    ("Month", "Modified in the last 30 days", AgeChip::Within(30)),
    (
        "Older",
        "Not modified in the last 30 days",
        AgeChip::Older(30),
    ),
];

fn age_chip_active(facets: &FacetSet, chip: AgeChip) -> bool {
    match chip {
        AgeChip::Within(days) => facets.max_age_days == Some(days),
        AgeChip::Older(days) => facets.min_age_days == Some(days),
    }
}

/// The age chips are one exclusive group: picking one clears the others,
/// so "Week" + "Older" can never combine into an always-empty list.
/// Clicking the active chip clears the group.
fn toggle_age_chip(facets: &mut FacetSet, chip: AgeChip) {
    let was_active = age_chip_active(facets, chip);
    facets.max_age_days = None;
    facets.min_age_days = None;
    if !was_active {
        match chip {
            AgeChip::Within(days) => facets.max_age_days = Some(days),
            AgeChip::Older(days) => facets.min_age_days = Some(days),
        }
    }
}

/// Frame margin plus stroke around a breadcrumb label.
const CRUMB_CHROME_WIDTH: f32 = 2.0 * 8.0 + 2.0;
/// Width of the chevron drawn between crumbs.
const CRUMB_SEPARATOR_WIDTH: f32 = 12.0;
const HIDDEN_CRUMBS_LABEL: &str = "Show hidden parent folders";

/// What a breadcrumb chip announces: a link to its folder, or the current
/// folder itself.
fn crumb_chip(
    ui: &mut egui::Ui,
    crumb: &crate::crumbs::Crumb,
    fg: Color32,
    is_current: bool,
    t: &ThemeColors,
) -> egui::Response {
    // One widget owns the entire chip, including its text. A child Label can
    // consume pointer clicks before a surrounding Frame receives them.
    let response = ui
        .scope(|ui| {
            ui.spacing_mut().button_padding = egui::vec2(8.0, 3.0);
            ui.add(
                egui::Button::new(egui::RichText::new(&crumb.label).size(12.0).color(fg))
                    .fill(Color32::TRANSPARENT)
                    .corner_radius(CornerRadius::ZERO)
                    .stroke(Stroke::new(1.0, t.border)),
            )
        })
        .inner;
    let accessible = crumb_accessible_label(&crumb.full_path, is_current);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &accessible)
    });
    response.on_hover_text("Middle-click for a background tab; right-click for tab actions")
}

fn crumb_accessible_label(path: &std::path::Path, is_current: bool) -> String {
    if is_current {
        format!("Current folder {}", path.display())
    } else {
        format!("Go to {}", path.display())
    }
}

/// A step through a pane's navigation history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HistoryStep {
    Back,
    Forward,
}

/// The mouse's side buttons: Extra1 is "back" and Extra2 "forward" on
/// every platform egui supports. Both at once cancel out.
const fn mouse_history_step(back: bool, forward: bool) -> Option<HistoryStep> {
    match (back, forward) {
        (true, false) => Some(HistoryStep::Back),
        (false, true) => Some(HistoryStep::Forward),
        _ => None,
    }
}

/// The history step a mouse side button asks of the pane under the pointer.
/// None while the pane is disabled (a modal dialog traps input), so a side
/// button cannot navigate a pane behind an open dialog.
fn pane_history_step(ui: &egui::Ui, pane_rect: egui::Rect) -> Option<HistoryStep> {
    if !ui.is_enabled() || !ui.rect_contains_pointer(pane_rect) {
        return None;
    }
    ui.input(|input| {
        mouse_history_step(
            input.pointer.button_pressed(egui::PointerButton::Extra1),
            input.pointer.button_pressed(egui::PointerButton::Extra2),
        )
    })
}

/// A painted 28px path-bar button with an accessible name, a tooltip, hover
/// feedback and a focus ring. A disabled button only senses hover: it keeps
/// its tooltip but neither takes focus nor reacts to clicks.
fn path_bar_button(
    ui: &mut egui::Ui,
    enabled: bool,
    label: &str,
    tooltip: &str,
    selected: Option<bool>,
    t: &ThemeColors,
) -> (egui::Rect, egui::Response) {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(28.0, 28.0), sense);
    if enabled && response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::ZERO, t.bg_hover.linear_multiply(0.3));
    }
    ui.painter().rect_stroke(
        rect,
        CornerRadius::ZERO,
        Stroke::new(1.0_f32, t.border),
        egui::StrokeKind::Outside,
    );
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.shrink(1.0),
            CornerRadius::ZERO,
            ui.visuals().selection.stroke,
            egui::StrokeKind::Inside,
        );
    }
    response.widget_info(|| match selected {
        Some(selected) => {
            egui::WidgetInfo::selected(egui::WidgetType::Button, enabled, selected, label)
        }
        None => egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label),
    });
    let response = response.on_hover_text(tooltip);
    (rect, response)
}

/// What the nav-lock badge announces, so a pane that moves on its own has a
/// visible reason for as long as the lock lasts (the toast fades in seconds).
const NAV_LOCK_BADGE_LABEL: &str =
    "Navigation lock on: Enter and Go Up in either pane move both panes";

/// A small, non-interactive "Nav lock" chip drawn in each path bar while the
/// navigation lock is on.
fn nav_lock_badge(ui: &mut egui::Ui, t: &ThemeColors) {
    let response = Frame::NONE
        .fill(Color32::TRANSPARENT)
        .corner_radius(CornerRadius::ZERO)
        .stroke(Stroke::new(1.0_f32, t.accent))
        .inner_margin(Margin::symmetric(6, 3))
        .show(ui, |ui| {
            ui.label(egui::RichText::new("Nav lock").size(11.0).color(t.accent));
        })
        .response
        .interact(Sense::hover());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Label,
            ui.is_enabled(),
            NAV_LOCK_BADGE_LABEL,
        )
    });
    response.on_hover_text(format!(
        "{NAV_LOCK_BADGE_LABEL}.\nTurn it off with \"Toggle navigation lock\" in the command palette."
    ));
}

/// Name a pane's region for assistive tech, so moving focus into a pane
/// announces which one it is and whether it is active.
fn mark_pane_region(ui: &egui::Ui, panel_side: &str, is_active: bool) {
    let label = pane_accessible_label(panel_side, is_active);
    ui.ctx().accesskit_node_builder(ui.unique_id(), |node| {
        node.set_role(egui::accesskit::Role::Group);
        node.set_label(label);
    });
}

fn pane_accessible_label(panel_side: &str, is_active: bool) -> String {
    let mut chars = panel_side.chars();
    let side = chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect::<String>()
    });
    if is_active {
        format!("{side} pane, active")
    } else {
        format!("{side} pane")
    }
}

/// Stable id of a pane's filter box, so a command can focus it.
pub fn pane_filter_id(panel_side: &str) -> egui::Id {
    egui::Id::new(("pane_filter", panel_side))
}

/// The pane's filter box. Both panes share the hint text, so the field is
/// named after its pane for screen readers.
fn filter_range_menu<T: Copy + Ord + std::hash::Hash + std::fmt::Debug + ToString>(
    ui: &mut egui::Ui,
    label: &str,
    hint: &str,
    bounds: (Option<T>, Option<T>),
    error_color: egui::Color32,
    parse_value: impl Fn(&str) -> Result<T, &'static str>,
    display: (bool, impl Fn(T) -> String),
) -> Option<(Option<T>, Option<T>)> {
    let (inclusive, format_bound) = display;
    let mut applied = None;
    let caption = match bounds {
        (Some(min), Some(max)) if inclusive && min == max => {
            format!("{label} = {}", format_bound(min))
        }
        (Some(min), Some(max)) => format!("{label} {}–{}", format_bound(min), format_bound(max)),
        (Some(min), None) => format!(
            "{label} {}{}",
            if inclusive { "≥" } else { ">" },
            format_bound(min)
        ),
        (None, Some(max)) => format!(
            "{label} {}{}",
            if inclusive { "≤" } else { "<" },
            format_bound(max)
        ),
        (None, None) => format!("{label}…"),
    };
    ui.menu_button(caption, |ui| {
        let id = ui.id().with(("range", bounds));
        let mut draft = ui
            .ctx()
            .data(|data| data.get_temp::<(String, String)>(id))
            .unwrap_or_else(|| {
                (
                    bounds.0.map_or_else(String::new, |bytes| bytes.to_string()),
                    bounds.1.map_or_else(String::new, |bytes| bytes.to_string()),
                )
            });
        ui.horizontal(|ui| {
            ui.label("Minimum");
            ui.text_edit_singleline(&mut draft.0);
        });
        ui.horizontal(|ui| {
            ui.label("Maximum");
            ui.text_edit_singleline(&mut draft.1);
        });
        ui.label(hint);
        let parse = |value: &str| {
            let value = value.trim();
            if value.is_empty() {
                Ok(None)
            } else {
                parse_value(value).map(Some)
            }
        };
        let range = parse(&draft.0).and_then(|min| {
            let max = parse(&draft.1)?;
            if matches!((min, max), (Some(min), Some(max)) if min > max || (!inclusive && min == max)) {
                return Err(if inclusive { "Minimum exceeds maximum" } else { "Start must be before end" });
            }
            Ok((min, max))
        });
        if let Err(message) = range {
            ui.colored_label(error_color, message);
        }
        ui.horizontal(|ui| {
            if ui
                .add_enabled(range.is_ok(), egui::Button::new("Apply"))
                .clicked()
                && let Ok(bounds) = range
            {
                applied = Some(bounds);
            }
            if ui
                .add_enabled(bounds != (None, None), egui::Button::new("Clear range"))
                .clicked()
            {
                applied = Some((None, None));
            }
        });
        if applied.is_some() {
            ui.ctx()
                .data_mut(|data| data.remove::<(String, String)>(id));
            ui.close();
        } else {
            ui.ctx().data_mut(|data| data.insert_temp(id, draft));
        }
    });
    applied
}

fn pane_filter_field(
    ui: &mut egui::Ui,
    query: &mut String,
    width: f32,
    panel_side: &str,
    mode: &str,
) -> egui::Response {
    use crate::name_filter::{
        EXCLUDE_EXTENDED_GLOB_PREFIX, EXCLUDE_GLOB_PREFIX, EXTENDED_GLOB_PREFIX, GLOB_PREFIX,
        REGEX_PREFIX,
    };
    let (hint, syntax) = match mode {
        "'" => (
            "Literal: [draft]",
            "Match the exact sequence anywhere in the name, including spaces and punctuation.",
        ),
        GLOB_PREFIX => (
            "Glob: *.rs",
            "Match the whole name. * matches any sequence and ? matches one character.",
        ),
        EXTENDED_GLOB_PREFIX => (
            "Extended glob: report[1-3].txt",
            "Match ranges with brackets and alternatives with braces.",
        ),
        EXCLUDE_GLOB_PREFIX => (
            "Exclude glob: *.tmp",
            "Hide names that match the whole-name wildcard pattern.",
        ),
        EXCLUDE_EXTENDED_GLOB_PREFIX => (
            "Exclude: {*.tmp,*.bak}",
            "Hide names that match any alternative in braces.",
        ),
        REGEX_PREFIX => (
            r"Regex: ^report[0-9]+\.txt$",
            "Match a regular expression anywhere in the name unless you anchor it.",
        ),
        _ => (
            "Filter names…",
            "Fuzzy name filter. Use ^text for a prefix, text$ for a suffix, ^text$ for a whole name, or !text to exclude a literal match. Use spaced && or | to combine conditions. Quote a literal term containing spaces or operators.",
        ),
    };
    let response = ui.add_sized(
        Vec2::new(width, 26.0),
        egui::TextEdit::singleline(query)
            .id(pane_filter_id(panel_side))
            .hint_text(hint)
            .desired_width(f32::INFINITY)
            .margin(egui::vec2(8.0, 4.0)),
    );
    let response = response.on_hover_text(format!("{syntax}\nUse Up and Down to move between filtered results. Press Enter to return to the file list."));
    let label = format!("Filter {panel_side} pane");
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label(label);
    });
    response
}

/// The "×" button that clears the filter text; named "Clear filter" for
/// assistive tech, which would otherwise read the glyph.
fn clear_filter_button(ui: &mut egui::Ui, t: &ThemeColors) -> egui::Response {
    let response = ui.add_sized(
        Vec2::new(26.0, 24.0),
        egui::Button::new(
            egui::RichText::new("\u{00d7}")
                .size(12.0)
                .color(t.text_secondary),
        )
        .fill(t.bg_card)
        .corner_radius(crate::theme::ROUNDING_SM),
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), "Clear filter")
    });
    response.on_hover_text("Clear filter")
}

/// Width a row spends ahead of its name column (selection mark, icon and
/// padding) that the header row does not, so both make the same
/// [`file_row_layout`](crate::accessibility::file_row_layout) call.
///
/// Mirrors the folder row in `file_list.rs`: the 9px selection gutter, the
/// 24px icon plus its 4px item spacing and the 3px gap before the name,
/// less what the header's wider frame margin (10px a side against the
/// row's 6px) already takes. Update it with that row layout.
const ROW_LEAD_WIDTH: f32 = {
    const SELECTION_GUTTER: f32 = 9.0;
    const ICON_WIDTH: f32 = 24.0;
    const ICON_SPACING: f32 = 4.0;
    const NAME_GAP: f32 = 3.0;
    const HEADER_MARGIN_X: f32 = 10.0;
    const ROW_MARGIN_X: f32 = 6.0;
    SELECTION_GUTTER + ICON_WIDTH + ICON_SPACING + NAME_GAP - 2.0 * (HEADER_MARGIN_X - ROW_MARGIN_X)
};

/// Whether the column header shows Size/Modified: only when the rows below
/// show those columns too.
fn header_shows_metadata(header_width: f32) -> bool {
    crate::accessibility::file_row_layout(header_width - ROW_LEAD_WIDTH, false).show_metadata
}

/// The sortable column headers; returns the clicked column. Size and
/// Modified sit right-aligned but are laid out left to right, so Tab
/// visits Name, Size, Modified in the order they appear.
const METADATA_COLUMNS: [(&str, SortColumn); 12] = [
    ("Modified", SortColumn::Modified),
    ("Created", SortColumn::Created),
    ("Accessed", SortColumn::Accessed),
    ("Changed", SortColumn::Changed),
    ("Extension", SortColumn::Extension),
    ("Name bytes", SortColumn::NameLength),
    ("Kind", SortColumn::Kind),
    ("Mode", SortColumn::Permissions),
    ("Owner ID", SortColumn::Owner),
    ("Group ID", SortColumn::Group),
    ("Links", SortColumn::HardLinks),
    ("Inode", SortColumn::Inode),
];

fn metadata_column_label(column: SortColumn) -> &'static str {
    METADATA_COLUMNS
        .iter()
        .find_map(|&(label, candidate)| (column == candidate).then_some(label))
        .unwrap_or("Modified")
}

fn size_column_label(column: SortColumn) -> &'static str {
    if column == SortColumn::Allocated {
        "Allocated"
    } else {
        "Size"
    }
}

fn column_preset_summary(view: crate::panel::ViewConfig) -> String {
    let name = if view.hide_name_extensions() {
        "Name without extension"
    } else {
        "Full filename"
    };
    if view.names_only() {
        return format!("Names only · {name}");
    }
    let size_format = if view.exact_sizes() {
        "exact bytes"
    } else {
        "automatic units"
    };
    let date_format = if view.absolute_dates() {
        "calendar dates"
    } else {
        "relative dates"
    };
    format!(
        "{name} · {} · {} · {size_format} · {date_format}",
        size_column_label(view.size_column()),
        metadata_column_label(view.metadata_column()),
    )
}

enum ColumnHeaderAction {
    Sort(SortColumn),
    ShuffleListing,
    PinSize(Option<SortColumn>),
    PinMetadata(Option<SortColumn>),
    ToggleExactSizes,
    ToggleNameExtensions,
    ToggleNamesOnly,
    SplitNameAndExtension,
    ResetListingColumns,
    SaveListingColumns(usize),
    ApplyListingColumns(usize),
    ApplyListingColumnsToBoth(usize),
    ApplyListingColumnsToPaneTabs(usize),
    ClearListingColumns(usize),
    CopyListingColumns(usize),
    ToggleAbsoluteDates,
}

fn column_headers(
    ui: &mut egui::Ui,
    order_for: impl Fn(SortColumn) -> Option<SortOrder>,
    color: Color32,
    show_metadata: bool,
    view: crate::panel::ViewConfig,
    presets: &mut [Option<crate::panel::ListingColumnPreset>; 3],
) -> Option<ColumnHeaderAction> {
    let show_metadata = show_metadata && !view.names_only();
    let mut clicked = None;
    let name_column = if view.sort_column() == SortColumn::Stem {
        SortColumn::Stem
    } else {
        SortColumn::Name
    };
    let split_names =
        view.hide_name_extensions() && view.pinned_metadata() == Some(SortColumn::Extension);
    let name_label = if view.hide_name_extensions() && (!split_names || show_metadata) {
        "Name (no extension)"
    } else {
        "Name"
    };
    let name_header =
        crate::app::glyphs::sort_header(ui, name_label, order_for(name_column), color);
    if name_header.clicked() {
        clicked = Some(ColumnHeaderAction::Sort(name_column));
    }
    name_header.context_menu(|ui| {
        for (label, column) in [
            ("Sort by name", SortColumn::Name),
            ("Sort by name without extension", SortColumn::Stem),
            ("Sort by filename byte length", SortColumn::NameLength),
        ] {
            if ui.button(label).clicked() {
                clicked = Some(ColumnHeaderAction::Sort(column));
                ui.close();
            }
        }
        if ui.button("Shuffle file list").clicked() {
            clicked = Some(ColumnHeaderAction::ShuffleListing);
            ui.close();
        }
        ui.separator();
        for (label, hidden) in [("Full filename", false), ("Name without extension", true)] {
            let selected = !split_names && view.hide_name_extensions() == hidden;
            if ui.selectable_label(selected, label).clicked() {
                if view.hide_name_extensions() != hidden || split_names {
                    clicked = Some(if split_names && hidden {
                        ColumnHeaderAction::PinMetadata(None)
                    } else {
                        ColumnHeaderAction::ToggleNameExtensions
                    });
                }
                ui.close();
            }
        }
        if ui
            .selectable_label(split_names, "Separate name and extension")
            .clicked()
        {
            if !split_names {
                clicked = Some(ColumnHeaderAction::SplitNameAndExtension);
            }
            ui.close();
        }
        ui.separator();
        if ui
            .selectable_label(view.names_only(), "Names only")
            .clicked()
        {
            clicked = Some(ColumnHeaderAction::ToggleNamesOnly);
            ui.close();
        }
        ui.collapsing("Column presets", |ui| {
            for (slot, preset) in presets.iter_mut().enumerate() {
                ui.push_id(slot, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(format!("Preset {}", slot + 1));
                        if ui
                            .add_enabled(preset.is_some(), egui::Button::new("Apply"))
                            .clicked()
                        {
                            clicked = Some(ColumnHeaderAction::ApplyListingColumns(slot));
                            ui.close();
                        }
                        let label = if preset.is_some() { "Replace" } else { "Save" };
                        if ui.button(label).clicked() {
                            clicked = Some(ColumnHeaderAction::SaveListingColumns(slot));
                            ui.close();
                        }
                        if ui
                            .add_enabled(preset.is_some(), egui::Button::new("Clear"))
                            .clicked()
                        {
                            clicked = Some(ColumnHeaderAction::ClearListingColumns(slot));
                            ui.close();
                        }
                    });
                    if ui
                        .add_enabled(preset.is_some(), egui::Button::new("Apply to both panes"))
                        .clicked()
                    {
                        clicked = Some(ColumnHeaderAction::ApplyListingColumnsToBoth(slot));
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            preset.is_some(),
                            egui::Button::new("Apply to all tabs in this pane"),
                        )
                        .clicked()
                    {
                        clicked = Some(ColumnHeaderAction::ApplyListingColumnsToPaneTabs(slot));
                        ui.close();
                    }
                    if ui
                        .add_enabled(preset.is_some(), egui::Button::new("Copy preset JSON"))
                        .clicked()
                    {
                        clicked = Some(ColumnHeaderAction::CopyListingColumns(slot));
                        ui.close();
                    }
                    if let Some(preset) = preset {
                        let input = ui.add(
                            egui::TextEdit::singleline(&mut preset.name)
                                .hint_text("Preset name")
                                .desired_width(180.0)
                                .char_limit(48),
                        );
                        input.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::WidgetType::TextEdit,
                                true,
                                format!("Name for preset {}", slot + 1),
                            )
                        });
                        let summary = column_preset_summary(preset.view);
                        ui.add(egui::Label::new(&summary).wrap())
                            .on_hover_text(&summary);
                    }
                });
            }
            ui.collapsing("Import preset JSON", |ui| {
                let id = ui.id().with("column-preset-import");
                let mut text = ui
                    .ctx()
                    .data_mut(|data| data.get_temp::<String>(id))
                    .unwrap_or_default();
                ui.add(
                    egui::TextEdit::multiline(&mut text)
                        .hint_text("Paste preset JSON")
                        .desired_width(240.0)
                        .desired_rows(3)
                        .char_limit(4096),
                );
                if let Some(slot) = presets.iter().position(Option::is_none) {
                    let result = crate::panel::ListingColumnPreset::import(&text);
                    if ui
                        .add_enabled(
                            result.is_ok(),
                            egui::Button::new(format!("Import into preset {}", slot + 1)),
                        )
                        .clicked()
                        && let Ok(preset) = result
                    {
                        presets[slot] = Some(preset);
                        text.clear();
                    } else if let Err(error) = result
                        && !text.trim().is_empty()
                    {
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    }
                } else {
                    ui.small("Clear a slot to import a preset.");
                }
                ui.ctx().data_mut(|data| data.insert_temp(id, text));
            });
        });
        ui.separator();
        if ui.button("Reset file list columns").clicked() {
            clicked = Some(ColumnHeaderAction::ResetListingColumns);
            ui.close();
        }
    });
    if !show_metadata {
        return clicked;
    }
    const GAP: f32 = 24.0;
    // `sort_header` draws an 11pt label, plus a 3pt gap and a 9pt triangle
    // when that column is sorted.
    let header_width = |ui: &egui::Ui, label: &str, order: Option<SortOrder>| {
        let text = ui
            .painter()
            .layout_no_wrap(label.to_owned(), egui::FontId::proportional(11.0), color)
            .size()
            .x;
        text + if order.is_some() { 12.0 } else { 0.0 }
    };
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        ui.add_space(8.0);
        let size_column = view.size_column();
        let size_label = size_column_label(size_column);
        let size_order = order_for(size_column);
        let time_column = view.metadata_column();
        let time_label = metadata_column_label(time_column);
        let modified_order = order_for(time_column);
        let width = header_width(ui, size_label, size_order)
            + GAP
            + header_width(ui, time_label, modified_order);
        ui.allocate_ui_with_layout(
            Vec2::new(width, ui.available_height()),
            Layout::left_to_right(Align::Center),
            |ui| {
                let size_header =
                    crate::app::glyphs::sort_header(ui, size_label, size_order, color);
                if size_header.clicked() {
                    clicked = Some(ColumnHeaderAction::Sort(size_column));
                }
                size_header.context_menu(|ui| {
                    let pinned = view.pinned_size().is_some();
                    let pin_label = if pinned {
                        "Follow sorting"
                    } else {
                        "Keep this column visible"
                    };
                    if ui.button(pin_label).clicked() {
                        clicked = Some(ColumnHeaderAction::PinSize(
                            (!pinned).then_some(size_column),
                        ));
                        ui.close();
                    }
                    ui.separator();
                    ui.label("Display column");
                    for (label, column) in [
                        ("Size", SortColumn::Size),
                        ("Allocated", SortColumn::Allocated),
                    ] {
                        if ui.selectable_label(size_column == column, label).clicked() {
                            clicked = Some(ColumnHeaderAction::PinSize(Some(column)));
                            ui.close();
                        }
                    }
                    ui.separator();
                    for (label, exact) in [("Automatic units", false), ("Exact bytes", true)] {
                        if ui
                            .selectable_label(view.exact_sizes() == exact, label)
                            .clicked()
                        {
                            if view.exact_sizes() != exact {
                                clicked = Some(ColumnHeaderAction::ToggleExactSizes);
                            }
                            ui.close();
                        }
                    }
                });
                ui.add_space(GAP);
                let time_header =
                    crate::app::glyphs::sort_header(ui, time_label, modified_order, color);
                if time_header.clicked() {
                    clicked = Some(ColumnHeaderAction::Sort(time_column));
                }
                time_header.context_menu(|ui| {
                    let pinned = view.pinned_metadata().is_some();
                    let pin_label = if pinned {
                        "Follow sorting"
                    } else {
                        "Keep this column visible"
                    };
                    if ui.button(pin_label).clicked() {
                        clicked = Some(ColumnHeaderAction::PinMetadata(
                            (!pinned).then_some(time_column),
                        ));
                        ui.close();
                    }
                    ui.separator();
                    ui.label("Display column");
                    for (label, column) in METADATA_COLUMNS {
                        if ui.selectable_label(time_column == column, label).clicked() {
                            clicked = Some(ColumnHeaderAction::PinMetadata(Some(column)));
                            ui.close();
                        }
                    }
                    ui.separator();
                    for (label, absolute) in [("Relative dates", false), ("Calendar dates", true)] {
                        if ui
                            .selectable_label(view.absolute_dates() == absolute, label)
                            .clicked()
                        {
                            if view.absolute_dates() != absolute {
                                clicked = Some(ColumnHeaderAction::ToggleAbsoluteDates);
                            }
                            ui.close();
                        }
                    }
                });
            },
        );
    });
    clicked
}

impl App {
    /// A row of toggleable quick-filter chips under the filter box.
    fn facet_chips(ui: &mut egui::Ui, panel: &mut PanelState, t: &ThemeColors) -> bool {
        let before = panel.facets();
        let mut facets = before.clone();
        let has_text = !crate::name_filter::normalized_query(panel.search_query()).is_empty();
        let mut clear_all = false;
        Frame::NONE
            .fill(Color32::TRANSPARENT)
            .inner_margin(Margin {
                left: 10,
                right: 10,
                top: 0,
                bottom: 2,
            })
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);

                    let chip = |ui: &mut egui::Ui, label: &str, active: bool| -> bool {
                        facet_chip(ui, label, active, t).clicked()
                    };

                    let f = &mut facets;
                    // Kind and size chips are each one exclusive group:
                    // clicking the active one clears it.
                    for &(label, kind) in KIND_CHIPS {
                        let category = kind.file_kind();
                        let active = f.kind == Some(kind)
                            || f.selected_kinds()
                                .any(|selected| Some(selected) == category);
                        if facet_chip(ui, label, active, t)
                            .on_hover_text(
                                "Shift-click to add or remove this category from a combination",
                            )
                            .clicked()
                        {
                            if ui.input(|input| input.modifiers.shift)
                                && let Some(category) = category
                            {
                                f.toggle_category(category);
                            } else {
                                toggle_choice(&mut f.kind, kind);
                                f.kinds.fill(false);
                            }
                        }
                    }
                    let extra_kind = EXTRA_KIND_FILTERS
                        .iter()
                        .find(|(_, kind)| f.kind == Some(*kind));
                    let label = extra_kind.map_or("More file types…", |(label, _)| *label);
                    ui.menu_button(label, |ui| {
                        for &(label, kind) in EXTRA_KIND_FILTERS {
                            if ui.selectable_label(f.kind == Some(kind), label).clicked() {
                                toggle_choice(&mut f.kind, kind);
                                f.kinds.fill(false);
                                ui.close();
                            }
                        }
                    });
                    let selected_kinds = f.selected_kinds().count();
                    let label = if selected_kinds > 0 {
                        format!("File categories ({selected_kinds})")
                    } else {
                        "Combine file categories…".to_string()
                    };
                    ui.menu_button(label, |ui| {
                        for (kind, selected) in FacetSet::KINDS.into_iter().zip(&mut f.kinds) {
                            if ui.checkbox(selected, kind.label()).changed() {
                                f.kind = None;
                            }
                        }
                    });
                    let extension_count = f.extensions.len() + f.excluded_extensions.len();
                    let label = if extension_count == 0 {
                        "Extensions…".to_string()
                    } else {
                        format!("Extensions ({extension_count})")
                    };
                    ui.menu_button(label, |ui| {
                        let id = ui.id().with("extension-filter");
                        for (label, extensions) in [
                            ("Remove included extension", &mut f.extensions),
                            ("Remove excluded extension", &mut f.excluded_extensions),
                        ] {
                            if extensions.is_empty() {
                                continue;
                            }
                            let mut remove = None;
                            ui.menu_button(label, |ui| {
                                for extension in extensions.iter() {
                                    if ui.button(extension.as_str()).clicked() {
                                        remove = Some(extension.clone());
                                        ui.close();
                                    }
                                }
                            });
                            if let Some(remove) = remove {
                                *extensions = extensions.iter()
                                    .filter(|extension| **extension != remove)
                                    .cloned()
                                    .collect();
                                ui.ctx().data_mut(|data| data.remove::<(String, String)>(id));
                                return;
                            }
                        }
                        let mut draft = ui
                            .ctx()
                            .data(|data| data.get_temp::<(String, String)>(id))
                            .unwrap_or_else(|| {
                                (f.extensions.join(", "), f.excluded_extensions.join(", "))
                            });
                        ui.label("Include extensions");
                        ui.text_edit_singleline(&mut draft.0);
                        ui.label("Exclude extensions");
                        ui.text_edit_singleline(&mut draft.1);
                        ui.label("Separate extensions with commas, e.g. png, tar.gz. Use no extension for files without a suffix.");
                        let parse = |draft: &str| -> Vec<String> {
                            if draft.trim().is_empty() {
                                return Vec::new();
                            }
                            draft
                                .split(',')
                                .map(|part| {
                                    let part = part.trim();
                                    part.strip_prefix('.').unwrap_or(part).to_lowercase()
                                })
                                .collect()
                        };
                        let include = parse(&draft.0);
                        let exclude = parse(&draft.1);
                        let valid = include.len() <= 32
                            && exclude.len() <= 32
                            && include.iter().chain(&exclude).all(|extension| {
                                extension == crate::query::NO_EXTENSION
                                    || crate::query::valid_panel_extension(extension)
                            });
                        if !valid {
                            ui.colored_label(
                                t.accent_red,
                                "Enter up to 32 valid extensions in each list",
                            );
                        }
                        if ui.add_enabled(valid, egui::Button::new("Apply")).clicked() {
                            f.extensions = include.into();
                            f.excluded_extensions = exclude.into();
                            ui.ctx()
                                .data_mut(|data| data.remove::<(String, String)>(id));
                            ui.close();
                        } else {
                            ui.ctx().data_mut(|data| data.insert_temp(id, draft));
                        }
                    });
                    let exclusion_count = f.excluded_names.len() + f.excluded_directories.len();
                    let label = if exclusion_count == 0 {
                        "Exclude names…".to_string()
                    } else {
                        format!("Exclude names ({exclusion_count})")
                    };
                    ui.menu_button(label, |ui| {
                        let id = ui.id().with("excluded-name-patterns");
                        let mut draft = ui
                            .ctx()
                            .data(|data| data.get_temp::<(String, String)>(id))
                            .unwrap_or_else(|| {
                                (
                                    f.excluded_names.join(", "),
                                    f.excluded_directories.join(", "),
                                )
                            });
                        ui.label("File masks");
                        ui.text_edit_singleline(&mut draft.0);
                        ui.label("Folder masks");
                        ui.text_edit_singleline(&mut draft.1);
                        ui.label("Separate masks with commas, e.g. *.tmp, *.bak");
                        let parse = |text: &str| -> Vec<String> {
                            if text.trim().is_empty() {
                                Vec::new()
                            } else {
                                text.split(',').map(str::trim).map(str::to_owned).collect()
                            }
                        };
                        let files = parse(&draft.0);
                        let folders = parse(&draft.1);
                        let valid = files.len() <= 32
                            && folders.len() <= 32
                            && files.iter().chain(&folders).all(|pattern| {
                                !pattern.is_empty()
                                    && !pattern.contains('/')
                                    && crate::query::compile_name_glob(pattern, false).is_ok()
                            });
                        if !valid {
                            ui.colored_label(
                                t.accent_red,
                                "Enter up to 32 name masks in each list",
                            );
                        }
                        let preview_id = id.with("preview");
                        let visible = panel.filtered_indices();
                        if ui
                            .add_enabled(valid, egui::Button::new("Preview matches"))
                            .clicked()
                        {
                            let compile = |patterns: &[String]| {
                                patterns
                                    .iter()
                                    .map(|pattern| crate::query::compile_name_glob(pattern, false))
                                    .collect::<Result<Vec<_>, _>>()
                            };
                            if let (Ok(file_masks), Ok(folder_masks)) =
                                (compile(&files), compile(&folders))
                            {
                                let mut counts = (0usize, 0usize);
                                let mut samples = Vec::new();
                                for &index in visible.iter() {
                                    let entry = &panel.entries()[index];
                                    let masks = if entry.is_dir {
                                        if entry.is_symlink() {
                                            continue;
                                        }
                                        &folder_masks
                                    } else {
                                        &file_masks
                                    };
                                    if !masks.iter().any(|mask| mask.is_match(&entry.name)) {
                                        continue;
                                    }
                                    if entry.is_dir {
                                        counts.1 += 1;
                                    } else {
                                        counts.0 += 1;
                                    }
                                    if samples.len() < 8 {
                                        samples.push((entry.name.clone(), entry.is_dir));
                                    }
                                }
                                ui.ctx().data_mut(|data| {
                                    data.insert_temp(
                                        preview_id,
                                        (
                                            draft.clone(),
                                            panel.current_path.clone(),
                                            visible.clone(),
                                            counts,
                                            samples,
                                        ),
                                    )
                                });
                            }
                        }
                        type ExclusionPreview = (
                            (String, String),
                            std::path::PathBuf,
                            std::sync::Arc<[usize]>,
                            (usize, usize),
                            Vec<(String, bool)>,
                        );
                        if let Some((_, _, _, (files, folders), samples)) = ui
                            .ctx()
                            .data(|data| data.get_temp::<ExclusionPreview>(preview_id))
                            .filter(|(preview_draft, path, snapshot, _, _)| {
                                preview_draft == &draft
                                    && path == &panel.current_path
                                    && std::sync::Arc::ptr_eq(snapshot, &visible)
                            })
                        {
                            ui.label(format!(
                                "Visible matches to hide: {files} files, {folders} folders"
                            ));
                            for (name, directory) in &samples {
                                let name = crate::display_name::visible_controls(name);
                                let kind = if *directory { "Folder" } else { "File" };
                                ui.add(egui::Label::new(format!("{kind}: {name}")).truncate());
                            }
                            let remaining = files + folders - samples.len();
                            if remaining > 0 {
                                ui.label(format!("{remaining} more matches"));
                            }
                        }
                        if ui
                            .add_enabled(
                                exclusion_count > 0,
                                egui::Button::new("Clear name exclusions"),
                            )
                            .clicked()
                        {
                            f.excluded_names = Default::default();
                            f.excluded_directories = Default::default();
                            ui.ctx()
                                .data_mut(|data| data.remove::<(String, String)>(id));
                            ui.close();
                            return;
                        }
                        if ui.add_enabled(valid, egui::Button::new("Apply")).clicked() {
                            f.excluded_names = files.into();
                            f.excluded_directories = folders.into();
                            ui.ctx()
                                .data_mut(|data| data.remove::<(String, String)>(id));
                            ui.close();
                        } else {
                            ui.ctx().data_mut(|data| data.insert_temp(id, draft));
                        }
                    });
                    ui.add_space(6.0);
                    for (label, bytes) in SIZE_CHIPS {
                        if chip(ui, label, f.min_size == Some(bytes)) {
                            toggle_choice(&mut f.min_size, bytes);
                        }
                    }
                    ui.add_space(6.0);
                    for (label, bytes) in [("≤1 MiB", 1 << 20), ("≤100 MiB", 100 << 20)] {
                        if chip(ui, label, f.max_size == Some(bytes)) {
                            toggle_choice(&mut f.max_size, bytes);
                        }
                    }
                    ui.add_space(6.0);
                    if let Some((min, max)) = filter_range_menu(
                        ui,
                        "Size range",
                        "Use bytes, KiB, MiB or GiB. Leave a bound empty to omit it.",
                        (f.min_size, f.max_size),
                        t.accent_red,
                        crate::query::parse_bytes,
                        (true, crate::query::format_bytes),
                    ) {
                        f.min_size = min;
                        f.max_size = max;
                    }
                    if let Some((min, max)) = filter_range_menu(
                        ui,
                        "Allocated size",
                        "Space on disk in bytes, KiB, MiB or GiB. Unknown sizes are excluded.",
                        (f.min_allocated, f.max_allocated),
                        t.accent_red,
                        crate::query::parse_bytes,
                        (true, crate::query::format_bytes),
                    ) {
                        f.min_allocated = min;
                        f.max_allocated = max;
                    }
                    #[cfg(unix)]
                    if let Some((min, max)) = filter_range_menu(
                        ui,
                        "Hard-link count",
                        "Enter inclusive bounds. Unknown counts are excluded.",
                        (f.min_links, f.max_links),
                        t.accent_red,
                        |value| {
                            value
                                .parse::<u64>()
                                .map_err(|_| "Enter a non-negative whole number")
                        },
                        (true, |count: u64| count.to_string()),
                    ) {
                        f.min_links = min;
                        f.max_links = max;
                    }
                    if let Some((min, max)) = filter_range_menu(
                        ui,
                        "Modified age",
                        "Days since modification. Leave a bound empty to omit it.",
                        (f.min_age_days, f.max_age_days),
                        t.accent_red,
                        |value| {
                            value
                                .parse::<u64>()
                                .ok()
                                .filter(|days| days.checked_mul(86_400).is_some())
                                .ok_or("Enter a non-negative number of whole days")
                        },
                        (true, |days| format!("{days}d")),
                    ) {
                        f.min_age_days = min;
                        f.max_age_days = max;
                    }
                    #[cfg(unix)]
                    ui.menu_button(
                        if f.permissions.is_some() {
                            "Permissions ✓"
                        } else {
                            "Permissions…"
                        },
                        |ui| {
                            let id = ui.id().with("permission-filter");
                            let mut draft = ui
                                .ctx()
                                .data(|data| data.get_temp::<String>(id))
                                .unwrap_or_else(|| {
                                    f.permissions.as_ref().map_or_else(String::new, |filter| {
                                        filter.expression.clone()
                                    })
                                });
                            ui.label("Unix mode pattern, e.g. ux+ or 022-");
                            ui.text_edit_singleline(&mut draft);
                            let parsed = if draft.trim().is_empty() {
                                Ok(None)
                            } else {
                                crate::panel::PermissionFacet::parse(draft.trim())
                                    .map(|filter| Some(std::sync::Arc::new(filter)))
                            };
                            if let Err(error) = &parsed {
                                ui.colored_label(t.accent_red, &error.message);
                            }
                            if ui
                                .add_enabled(parsed.is_ok(), egui::Button::new("Apply"))
                                .clicked()
                                && let Ok(filter) = parsed
                            {
                                f.permissions = filter;
                                ui.ctx().data_mut(|data| data.remove::<String>(id));
                                ui.close();
                            } else {
                                ui.ctx().data_mut(|data| data.insert_temp(id, draft));
                            }
                        },
                    );
                    #[cfg(unix)]
                    ui.menu_button(
                        if f.owner_uid.is_some() || f.group_gid.is_some() {
                            "Ownership ✓"
                        } else {
                            "Ownership…"
                        },
                        |ui| {
                            let id = ui.id().with(("ownership-filter", f.owner_uid, f.group_gid));
                            let format_id =
                                |(id, exclude)| format!("{}{id}", if exclude { "!" } else { "" });
                            let mut draft = ui
                                .ctx()
                                .data(|data| data.get_temp::<(String, String)>(id))
                                .unwrap_or_else(|| {
                                    (
                                        f.owner_uid.map_or_else(String::new, format_id),
                                        f.group_gid.map_or_else(String::new, format_id),
                                    )
                                });
                            ui.label("Owner UID");
                            ui.text_edit_singleline(&mut draft.0);
                            ui.label("Group GID");
                            ui.text_edit_singleline(&mut draft.1);
                            ui.label("Use ! before an ID to exclude it");
                            let parse = |value: &str, field| {
                                let value = value.trim();
                                if value.is_empty() {
                                    Ok(None)
                                } else {
                                    crate::query::parse_numeric_id(value, field).map(Some)
                                }
                            };
                            let values = parse(&draft.0, "uid")
                                .and_then(|uid| parse(&draft.1, "gid").map(|gid| (uid, gid)));
                            if values.is_err() {
                                ui.colored_label(
                                    t.accent_red,
                                    "Enter a numeric ID or !ID to exclude it",
                                );
                            }
                            if ui
                                .add_enabled(values.is_ok(), egui::Button::new("Apply"))
                                .clicked()
                                && let Ok((uid, gid)) = values
                            {
                                f.owner_uid = uid;
                                f.group_gid = gid;
                                ui.ctx()
                                    .data_mut(|data| data.remove::<(String, String)>(id));
                                ui.close();
                            } else {
                                ui.ctx().data_mut(|data| data.insert_temp(id, draft));
                            }
                        },
                    );
                    let date_count = [
                        (f.accessed_after, f.accessed_before),
                        (f.modified_after, f.modified_before),
                        (f.created_after, f.created_before),
                        (f.changed_after, f.changed_before),
                    ]
                    .into_iter()
                    .filter(|(after, before)| after.is_some() || before.is_some())
                    .count();
                    let dates = if date_count == 0 {
                        "Dates…".to_string()
                    } else {
                        format!("Dates ({date_count})")
                    };
                    ui.menu_button(dates, |ui| {
                        for (label, after, before) in [
                            (
                                "Last accessed",
                                &mut f.accessed_after,
                                &mut f.accessed_before,
                            ),
                            (
                                "Modified date",
                                &mut f.modified_after,
                                &mut f.modified_before,
                            ),
                            ("Created", &mut f.created_after, &mut f.created_before),
                            (
                                "Metadata changed",
                                &mut f.changed_after,
                                &mut f.changed_before,
                            ),
                        ] {
                            if let Some(bounds) = filter_range_menu(
                                ui,
                                label,
                                "Use YYYY-MM-DD. Bounds are exclusive at midnight UTC.",
                                (*after, *before),
                                t.accent_red,
                                |value| {
                                    crate::query::parse_absolute_time(value)
                                        .map_err(|_| "Enter a date as YYYY-MM-DD")?;
                                    chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
                                        .map_err(|_| "Enter a date as YYYY-MM-DD")
                                },
                                (false, |date: chrono::NaiveDate| date.to_string()),
                            ) {
                                (*after, *before) = bounds;
                            }
                        }
                    });
                    for (label, hover, age) in AGE_CHIPS {
                        if facet_chip(ui, label, age_chip_active(f, age), t)
                            .on_hover_text(hover)
                            .clicked()
                        {
                            toggle_age_chip(f, age);
                        }
                    }
                    let active_count = f.active_count();
                    if active_count > 0 {
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(format!("{active_count} active"))
                                .size(10.0)
                                .color(t.text_muted),
                        );
                    }
                    if !f.is_empty() && chip(ui, "\u{00d7} Clear", false) {
                        *f = FacetSet::default();
                    }
                    if has_text || !before.is_empty() {
                        let label = if panel.filters_paused() {
                            "Resume filters"
                        } else {
                            "Pause filters"
                        };
                        if ui.small_button(label).clicked() {
                            panel.toggle_filter_pause();
                        }
                    }
                    if has_text && !before.is_empty() {
                        clear_all = ui
                            .small_button("Clear all filters")
                            .on_hover_text(
                                "Clear the name filter and all filter chips in this pane",
                            )
                            .clicked();
                    }
                });
            });
        if clear_all {
            panel.clear_filters();
            return true;
        }
        if facets != before {
            panel.set_facets(facets);
            true
        } else {
            false
        }
    }

    /// Render one file panel and return deferred UI effects after its borrows
    /// end (the tree and context-menu port are owned by [`App`]).
    // The arguments are mutable borrows of disjoint `self` fields (panel,
    // image_cache) plus the shared theme/opener; a bundling struct can't
    // hold them together without fighting the borrow checker.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_panel(
        panel: &mut PanelState,
        ui: &mut egui::Ui,
        is_active: bool,
        close_preview_on_escape: bool,
        t: &ThemeColors,
        image_cache: &mut crate::image_cache::ImageCache,
        pdf_cache: &mut crate::pdf_preview::Cache,
        image_metadata: &mut crate::image_metadata::Cache,
        panel_side: &str,
        tree_open: bool,
        size_bars: bool,
        compare: Option<&crate::compare::CompareMap>,
        staged_files: Option<&crate::workspace::StagedFiles>,
        opener: &dyn Fn(crate::ports::OpenRequest),
        dragging: bool,
        dragged: &[std::path::PathBuf],
        metrics: crate::density::DensityMetrics,
        reduced_motion: bool,
        nav_locked: bool,
        high_contrast: bool,
        tab_revision: u64,
        column_presets: &mut [Option<crate::panel::ListingColumnPreset>; 3],
    ) -> PanelRenderOutcome {
        let panel_bg = t.bg_panel;
        let mut tree_toggle = false;
        let mut context_menu_request = None;
        let mut folder_tab = None;
        let mut folder_location = None;
        let mut listed_folder_tab = None;
        let mut copy_preview_text = None;
        let mut copy_column_preset = None;
        let mut apply_column_preset_to_both = None;
        let mut apply_column_preset_to_pane_tabs = None;

        // The mouse's side buttons step through this pane's history while
        // the pointer is over it, like the Back/Forward buttons.
        let pane_rect = ui.available_rect_before_wrap();
        match pane_history_step(ui, pane_rect) {
            Some(HistoryStep::Back) if panel.can_go_back() => panel.go_back(),
            Some(HistoryStep::Forward) if panel.can_go_forward() => panel.go_forward(),
            _ => {}
        }

        Frame::NONE
            .fill(panel_bg)
            .inner_margin(Margin::same(0))
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::ZERO)
            .show(ui, |ui| {
                mark_pane_region(ui, panel_side, is_active);
                ui.spacing_mut().item_spacing = egui::vec2(0.0, 10.0);

                // Path bar: back/forward + breadcrumb arrows
                let mut filter_changed = false;
                Frame::NONE
                    .fill(Color32::TRANSPARENT)
                    .inner_margin(Margin {
                        left: 6,
                        right: 6,
                        top: 6,
                        bottom: 0,
                    })
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        ui.horizontal(|ui| {
                            let can_back = panel.can_go_back();
                            let (back_rect, back_resp) =
                                path_bar_button(ui, can_back, "Back", "Back (Cmd+[) · right-click for earlier folders", None, t);
                            let back_color = if can_back {
                                t.text_primary
                            } else {
                                t.text_muted
                            };
                            crate::app::glyphs::navigation_triangle(
                                ui, back_rect, false, back_color,
                            );
                            #[cfg(any(test,feature="visual-qa"))]
                            ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("history-button",panel_side,true)),back_rect));
                            super::navigation_history::history_menu(&back_resp,panel,tab_revision,panel_side,true,&mut folder_tab,&mut folder_location);
                            if back_resp.clicked() && can_back {
                                panel.go_back();
                            }

                            let can_fwd = panel.can_go_forward();
                            let (fwd_rect, fwd_resp) =
                                path_bar_button(ui, can_fwd, "Forward", "Forward (Cmd+]) · right-click for later folders", None, t);
                            let fwd_color = if can_fwd {
                                t.text_primary
                            } else {
                                t.text_muted
                            };
                            crate::app::glyphs::navigation_triangle(ui, fwd_rect, true, fwd_color);
                            #[cfg(any(test,feature="visual-qa"))]
                            ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("history-button",panel_side,false)),fwd_rect));
                            super::navigation_history::history_menu(&fwd_resp,panel,tab_revision,panel_side,false,&mut folder_tab,&mut folder_location);
                            if fwd_resp.clicked() && can_fwd {
                                panel.go_forward();
                            }

                            // Tree toggle button
                            let tree_color = if tree_open { t.accent } else { t.text_muted };
                            let tree_tip = if tree_open {
                                "Hide folder tree"
                            } else {
                                "Show folder tree"
                            };
                            let (tree_rect, tree_resp) =
                                path_bar_button(
                                    ui,
                                    true,
                                    "Folder tree",
                                    tree_tip,
                                    Some(tree_open),
                                    t,
                                );
                            // Mini folder icon
                            {
                                let p = ui.painter();
                                let cx = tree_rect.center().x;
                                let cy = tree_rect.center().y;
                                let c = tree_color;
                                // Back
                                p.rect_filled(
                                    egui::Rect::from_center_size(
                                        egui::pos2(cx, cy + 1.0),
                                        egui::vec2(14.0, 10.0),
                                    ),
                                    CornerRadius::same(2),
                                    c.linear_multiply(0.5),
                                );
                                // Tab
                                p.rect_filled(
                                    egui::Rect::from_min_size(
                                        egui::pos2(cx - 7.0, cy - 5.5),
                                        egui::vec2(6.0, 3.0),
                                    ),
                                    CornerRadius {
                                        nw: 2,
                                        ne: 2,
                                        sw: 0,
                                        se: 0,
                                    },
                                    c.linear_multiply(0.7),
                                );
                                // Front
                                p.rect_filled(
                                    egui::Rect::from_center_size(
                                        egui::pos2(cx, cy + 2.0),
                                        egui::vec2(14.0, 8.0),
                                    ),
                                    CornerRadius::same(1),
                                    c,
                                );
                            }
                            if tree_resp.clicked() {
                                tree_toggle = true;
                            }

                            if nav_locked {
                                ui.add_space(6.0);
                                nav_lock_badge(ui, t);
                            }

                            ui.add_space(6.0);

                            // Breadcrumbs: elide deep paths behind a "..." menu
                            // so the root and the current folder stay visible.
                            let mut nav_to_crumb: Option<std::path::PathBuf> = None;
                            let all = crate::crumbs::crumbs(&panel.current_path);
                            // Keep the deepest crumbs that fit the measured
                            // width of their labels; always keep two.
                            let crumb_width = |label: &str| {
                                ui.painter()
                                    .layout_no_wrap(
                                        label.to_owned(),
                                        egui::FontId::proportional(12.0),
                                        t.text_primary,
                                    )
                                    .size()
                                    .x
                                    + CRUMB_CHROME_WIDTH
                                    + CRUMB_SEPARATOR_WIDTH
                            };
                            let widths: Vec<f32> =
                                all.iter().map(|c| crumb_width(&c.label)).collect();
                            let ellipsis_width = ui
                                .painter()
                                .layout_no_wrap(
                                    "\u{2026}".to_owned(),
                                    egui::TextStyle::Button.resolve(ui.style()),
                                    t.text_primary,
                                )
                                .size()
                                .x
                                + 2.0 * ui.spacing().button_padding.x
                                + CRUMB_SEPARATOR_WIDTH;
                            let max_visible = crate::crumbs::visible_crumb_count(
                                &widths,
                                ellipsis_width,
                                ui.available_width(),
                            );
                            let layout = crate::crumbs::elide_crumbs(&all, max_visible);

                            let chip=|ui:&mut egui::Ui,crumb:&crate::crumbs::Crumb,fg:Color32,is_current:bool|crumb_chip(ui,crumb,fg,is_current,t);
                            let sep = |ui: &mut egui::Ui| {
                                crate::app::glyphs::breadcrumb_chevron(ui, t.text_muted);
                            };

                            let crumb_owner=panel.current_path.clone();
                            let crumb_generation=panel.entries_gen();
                            let mut crumb_drop = None;
                            let mut crumb_can_enter = false;
                            let mut crumb_actions=|response:&egui::Response,path:&std::path::Path,collapsed:bool| {
                                super::miller_browser::folder_tab_actions_with_location(response,&crumb_owner,crumb_generation,path,if collapsed {super::miller_browser::FolderOrigin::CollapsedBreadcrumb(tab_revision)}else{super::miller_browser::FolderOrigin::Breadcrumb(tab_revision)},&mut folder_tab,Some(&mut folder_location));
                                if dragging && !dragged.is_empty()
                                    && response.contains_pointer()
                                    && (collapsed || !egui::Popup::is_any_open(&response.ctx))
                                {
                                    crumb_drop = Some(path.to_path_buf());
                                    if super::file_list::accepts_row_drop(path, dragged) {
                                        crumb_can_enter = !collapsed && path != crumb_owner;
                                        response.ctx.layer_painter(response.layer_id).rect_stroke(
                                            response.rect,
                                            CornerRadius::same(4),
                                            Stroke::new(1.0, t.accent),
                                            egui::StrokeKind::Inside,
                                        );
                                    }
                                }
                                #[cfg(any(test,feature="visual-qa"))]
                                response.ctx.data_mut(|d|d.insert_temp(egui::Id::new(("breadcrumb-tab-target",panel_side,path)),response.rect));
                            };
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 0.0;

                                // Head (root). It is itself the current dir only
                                // when the path has a single segment.
                                let head_is_current = layout.tail.is_empty();
                                let fg = if head_is_current {
                                    t.text_primary
                                } else {
                                    t.text_secondary
                                };
                                let resp = chip(ui, &layout.head, fg, head_is_current);
                                crumb_actions(&resp,&layout.head.full_path,false);
                                if resp.clicked() && !head_is_current {
                                    nav_to_crumb = Some(layout.head.full_path.clone());
                                }
                                if resp.hovered() && !head_is_current {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if !head_is_current {
                                    sep(ui);
                                }

                                // Collapsed ancestors behind a "..." menu.
                                if layout.is_elided() {
                                    let menu = super::miller_browser::path_components_menu(ui, dragging && !dragged.is_empty(), |ui| {
                                        for c in &layout.collapsed {
                                            let row=ui.button(&c.label);
                                            crumb_actions(&row,&c.full_path,true);
                                            if row.clicked() {
                                                nav_to_crumb = Some(c.full_path.clone());
                                                ui.close();
                                            }
                                        }
                                    });
                                    menu.widget_info(|| {
                                        egui::WidgetInfo::labeled(
                                            egui::WidgetType::Button,
                                            ui.is_enabled(),
                                            HIDDEN_CRUMBS_LABEL,
                                        )
                                    });
                                    menu.on_hover_text(HIDDEN_CRUMBS_LABEL);
                                    sep(ui);
                                }

                                // Tail, ending at the current directory.
                                let tlen = layout.tail.len();
                                for (i, c) in layout.tail.iter().enumerate() {
                                    let is_last = i == tlen - 1;
                                    let fg = if is_last {
                                        t.text_primary
                                    } else {
                                        t.text_secondary
                                    };
                                    let resp = chip(ui, c, fg, is_last);
                                    crumb_actions(&resp,&c.full_path,false);
                                    if resp.clicked() && !is_last {
                                        nav_to_crumb = Some(c.full_path.clone());
                                    }
                                    if resp.hovered() && !is_last {
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                    }
                                    if !is_last {
                                        sep(ui);
                                    }
                                }
                            });
                            let hover_id = egui::Id::new(("breadcrumb-drag-hover", panel_side));
                            let hovered = crumb_drop.as_ref().filter(|_| {
                                crumb_can_enter && ui.input(|input| input.pointer.primary_down())
                            });
                            if let Some(path) = hovered {
                                const OPEN_DELAY: f64 = 0.65;
                                let now = ui.input(|input| input.time);
                                let start = ui.ctx().data_mut(|data| {
                                    let start = data.get_temp::<(std::path::PathBuf, f64)>(hover_id)
                                        .filter(|(previous, _)| previous == path)
                                        .map_or(now, |(_, start)| start);
                                    data.insert_temp(hover_id, (path.clone(), start));
                                    start
                                });
                                let remaining = OPEN_DELAY - (now - start);
                                if remaining > 0.0 {
                                    ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(remaining));
                                } else if path.is_dir() {
                                    let entries = panel.drag.take_entries();
                                    panel.navigate_to(path.clone());
                                    panel.drag.set(entries);
                                    ui.ctx().data_mut(|data| data.remove::<(std::path::PathBuf, f64)>(hover_id));
                                    ui.ctx().request_repaint();
                                }
                            } else {
                                ui.ctx().data_mut(|data| data.remove::<(std::path::PathBuf, f64)>(hover_id));
                            }
                            if let Some(path) = crumb_drop {
                                panel.drag.set_drop_target(path);
                            }
                            if let Some(path) = nav_to_crumb {
                                panel.navigate_to(path);
                            }
                        });
                    });

                // Search bar
                Frame::NONE
                    .fill(panel_bg)
                    .inner_margin(Margin::symmetric(10, 4))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            for (mode, label) in [(crate::panel::BrowserMode::List, "List"), (crate::panel::BrowserMode::Icons, "Icons"), (crate::panel::BrowserMode::Miller, "Columns")] {
                                let choice=ui.selectable_label(panel.browser_mode() == mode, label);
                                #[cfg(feature="visual-qa")]
                                ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new(("browser-mode",panel_side,label)),choice.rect));
                                if choice.clicked() { panel.set_browser_mode(mode); }
                            }
                            let stored_query = panel.search_query();
                            let case_prefix = crate::name_filter::CASE_PREFIX;
                            let case_query = stored_query.trim_start().strip_prefix(case_prefix);
                            let mut case_sensitive = case_query.is_some();
                            let stored_query = case_query.unwrap_or(stored_query);
                            let exclude_extended = crate::name_filter::EXCLUDE_EXTENDED_GLOB_PREFIX;
                            let exclude_glob = crate::name_filter::EXCLUDE_GLOB_PREFIX;
                            let extended_glob = crate::name_filter::EXTENDED_GLOB_PREFIX;
                            let glob_prefix = crate::name_filter::GLOB_PREFIX;
                            let regex_prefix = crate::name_filter::REGEX_PREFIX;
                            let mut mode = "";
                            let mut query = stored_query.to_string();
                            for prefix in ["'", glob_prefix, extended_glob, exclude_glob, exclude_extended, regex_prefix] {
                                if let Some(pattern) = stored_query.trim_start().strip_prefix(prefix) {
                                    mode = prefix;
                                    query = pattern.to_string();
                                    break;
                                }
                            }
                            let previous_mode = mode;
                            egui::ComboBox::from_id_salt(("pane-filter-mode", panel_side))
                                .selected_text(match mode { "'" => "Literal", "regex:" => "Regex", "glob:" => "Glob", "xglob:" => "Extended glob", "notglob:" => "Exclude glob", "notxglob:" => "Exclude extended glob", _ => "Fuzzy" })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut mode, "", "Fuzzy");
                                    ui.selectable_value(&mut mode, "'", "Literal");
                                    ui.selectable_value(&mut mode, glob_prefix, "Glob");
                                    ui.selectable_value(&mut mode, extended_glob, "Extended glob");
                                    ui.selectable_value(&mut mode, exclude_glob, "Exclude glob");
                                    ui.selectable_value(&mut mode, exclude_extended, "Exclude extended glob").on_hover_text("Use braces for multiple patterns, such as {*.tmp,*.bak}");
                                    ui.selectable_value(&mut mode, regex_prefix, "Regex");
                                });
                            filter_changed |= mode != previous_mode;
                            let case = ui.toggle_value(&mut case_sensitive, "Aa")
                                .on_hover_text("Match case");
                            ui.ctx().accesskit_node_builder(case.id, |node| node.set_label("Match case"));
                            filter_changed |= case.changed();
                            let text_filter_active = if mode.is_empty() { !query.trim().is_empty() } else { !query.is_empty() };
                            let clear_width = if text_filter_active { 30.0 } else { 0.0 };
                            let input_width = (ui.available_width() - clear_width).max(80.0);
                            let filter_id = pane_filter_id(panel_side);
                            let finish_filter = ui.memory(|memory| memory.has_focus(filter_id))
                                && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
                            let filter_step = if text_filter_active
                                && ui.memory(|memory| memory.has_focus(pane_filter_id(panel_side)))
                            {
                                ui.input_mut(|input| {
                                    if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                                        Some(true)
                                    } else if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                                        Some(false)
                                    } else {
                                        None
                                    }
                                })
                            } else { None };
                            let field = pane_filter_field(ui, &mut query, input_width, panel_side, mode);
                            filter_changed |= field.changed();
                            if text_filter_active && clear_filter_button(ui, t).clicked() {
                                query.clear();
                                filter_changed = true;
                            }
                            if matches!(mode, "regex:" | "glob:" | "xglob:" | "notglob:" | "notxglob:") && !query.is_empty() {
                                let id = egui::Id::new(("pane-filter-pattern-error", panel_side, mode, case_sensitive));
                                let cached = ui.ctx().data(|data| data.get_temp::<(String, Option<String>)>(id));
                                let diagnostic = cached.filter(|(pattern, _)| pattern == &query).map_or_else(|| {
                                    let diagnostic = if mode == extended_glob || mode == exclude_extended {
                                        crate::name_filter::compile_extended_glob(&query, case_sensitive).err().map(|error| error.to_string())
                                    } else if mode == glob_prefix || mode == exclude_glob {
                                        crate::query::compile_name_glob(&query, case_sensitive)
                                            .err().map(|error| error.message)
                                    } else {
                                        crate::name_filter::compile_regex(&query, case_sensitive)
                                            .err().map(|error| error.to_string())
                                    }.map(|message| message.lines().last().unwrap_or(&message).to_string());
                                    ui.ctx().data_mut(|data| data.insert_temp(id, (query.clone(), diagnostic.clone())));
                                    diagnostic
                                }, |(_, diagnostic)| diagnostic);
                                if let Some(diagnostic) = diagnostic {
                                    let kind = if mode != regex_prefix { "Invalid glob pattern" } else { "Invalid regular expression" };
                                    let message = format!("{kind}: {diagnostic}");
                                    ui.painter().rect_stroke(field.rect, 4.0, Stroke::new(1.0, t.accent_red), egui::StrokeKind::Inside);
                                    ui.ctx().accesskit_node_builder(field.id, |node| node.set_description(message.clone()));
                                    field.on_hover_text(message);
                                }
                            }
                            query.insert_str(0, mode);
                            if case_sensitive { query.insert_str(0, case_prefix); }
                            if query != panel.search_query() {
                                panel.set_search_query(query);
                            }
                            if let Some(forward) = filter_step {
                                panel.step_filter_match(forward);
                            }
                            if finish_filter {
                                if text_filter_active && panel.cursor_entry().is_none() {
                                    panel.step_filter_match(true);
                                }
                                ui.memory_mut(|memory| memory.surrender_focus(filter_id));
                            }
                        });
                    });

                // Quick-filter facet chips.
                let facets_changed = Self::facet_chips(ui, panel, t);
                if filter_changed || facets_changed {
                    panel.ensure_cursor_valid();
                }

                // Column headers
                let header_bg = if is_active {
                    Color32::from_rgb(
                        t.bg_panel.r().saturating_sub(10),
                        t.bg_panel.g().saturating_sub(10),
                        t.bg_panel.b().saturating_sub(10),
                    )
                } else {
                    Color32::TRANSPARENT
                };
                let header_text = if is_active {
                    t.text_primary
                } else {
                    t.text_muted
                };
                let header = Frame::NONE
                    .fill(header_bg)
                    .inner_margin(Margin::symmetric(10, 4))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            // Measured before the "ACTIVE" tag, like the rows.
                            let show_metadata = panel.browser_mode() == crate::panel::BrowserMode::List && header_shows_metadata(ui.available_width());
                            if is_active {
                                ui.label(
                                    egui::RichText::new("ACTIVE")
                                        .size(9.0)
                                        .strong()
                                        .color(t.accent),
                                );
                                ui.add_space(4.0);
                            }
                            if let Some(action) = column_headers(
                                ui,
                                |column| panel.sort_order_for(column),
                                header_text,
                                show_metadata,
                                panel.view_config(),
                                column_presets,
                            ) {
                                match action {
                                    ColumnHeaderAction::ShuffleListing => panel.shuffle_listing(),
                                    ColumnHeaderAction::Sort(column) => panel.set_sort(column),
                                    ColumnHeaderAction::PinSize(column) => panel.set_pinned_size(column),
                                    ColumnHeaderAction::PinMetadata(column) => panel.set_pinned_metadata(column),
                                    ColumnHeaderAction::ToggleNamesOnly => panel.toggle_names_only(),
                                    ColumnHeaderAction::ToggleExactSizes => panel.toggle_exact_sizes(),
                                    ColumnHeaderAction::ToggleNameExtensions => {
                                        let view = panel.view_config();
                                        if view.hide_name_extensions()
                                            && view.pinned_metadata() == Some(SortColumn::Extension)
                                        {
                                            panel.set_pinned_metadata(None);
                                        }
                                        panel.toggle_name_extensions();
                                    }
                                    ColumnHeaderAction::SaveListingColumns(slot) => {
                                        crate::panel::ListingColumnPreset::save(
                                            &mut column_presets[slot], panel.view_config(),
                                        );
                                    }
                                    ColumnHeaderAction::ApplyListingColumns(slot) => {
                                        if let Some(preset) = &column_presets[slot] {
                                            panel.copy_listing_columns_from(preset.view);
                                        }
                                    }
                                    ColumnHeaderAction::ApplyListingColumnsToBoth(slot) => {
                                        apply_column_preset_to_both = Some(slot);
                                    }
                                    ColumnHeaderAction::ApplyListingColumnsToPaneTabs(slot) => {
                                        apply_column_preset_to_pane_tabs = Some(slot);
                                    }
                                    ColumnHeaderAction::CopyListingColumns(slot) => {
                                        copy_column_preset = column_presets[slot].as_ref()
                                            .map(crate::panel::ListingColumnPreset::export);
                                    }
                                    ColumnHeaderAction::ClearListingColumns(slot) => {
                                        column_presets[slot] = None;
                                    }
                                    ColumnHeaderAction::ResetListingColumns => panel.reset_listing_columns(),
                                    ColumnHeaderAction::SplitNameAndExtension => {
                                        if !panel.view_config().hide_name_extensions() {
                                            panel.toggle_name_extensions();
                                        }
                                        panel.set_pinned_metadata(Some(SortColumn::Extension));
                                    }
                                    ColumnHeaderAction::ToggleAbsoluteDates => panel.toggle_absolute_dates(),
                                }
                            }
                        });
                    });
                if is_active {
                    ui.painter().line_segment(
                        [
                            header.response.rect.left_top(),
                            header.response.rect.right_top(),
                        ],
                        Stroke::new(2.0, t.accent),
                    );
                }

                ui.add(egui::Separator::default().spacing(0.0));

                // Preview mode (image or text)
                if let Some(preview) = &panel.preview {
                    use crate::panel::PreviewContent;
                    // Borrow the preview rather than cloning its (up to 1MB) text
                    // body every frame; defer the close so the immutable borrow
                    // ends before we clear it.
                    let mut close_preview = close_preview_on_escape;
                    match preview {
                        PreviewContent::Image(path) => {
                            let path = path.clone();
                            let preview_extent = ui.available_size();
                            image_cache.set_preview_extent(
                                preview_extent.x,
                                preview_extent.y,
                                ui.ctx().pixels_per_point(),
                            );
                            let close_button = close_preview_button;
                            if let Some(texture) = image_cache.get(&path) {
                                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                                    close_preview |= close_button(ui);
                                });
                                let (target, _) = crate::image_preview::render(ui, texture, &path, panel_side);
                                image_cache.set_preview_extent(target.x, target.y, ui.ctx().pixels_per_point());
                            } else {
                                match image_cache.load_state(&path) {
                                    crate::image_cache::PreviewLoadState::Disabled => {
                                        ui.centered_and_justified(|ui| {
                                            ui.vertical_centered(|ui| {
                                                ui.label(
                                                    egui::RichText::new("Image preview disabled")
                                                        .size(12.0)
                                                        .color(t.text_muted),
                                                );
                                                ui.add_space(4.0);
                                                ui.label(
                                                    egui::RichText::new(
                                                        image_preview_disabled_reason(
                                                            crate::feature_flags::snapshot(
                                                                crate::feature_flags::RiskyFeature::ImagePreview,
                                                            ),
                                                        ),
                                                    )
                                                    .size(11.0)
                                                    .color(t.text_muted),
                                                );
                                                ui.add_space(10.0);
                                                close_preview |= close_button(ui);
                                            });
                                        });
                                    }
                                    crate::image_cache::PreviewLoadState::Failed(failure) => {
                                        ui.centered_and_justified(|ui| {
                                            ui.vertical_centered(|ui| {
                                                preview_failure_text(ui, failure.message(), t);
                                                ui.add_space(10.0);
                                                ui.horizontal_centered(|ui| {
                                                    if ui.button("\u{21bb} Retry").clicked() {
                                                        image_cache.retry(&path);
                                                        ui.ctx().request_repaint();
                                                    }
                                                    close_preview |= close_button(ui);
                                                });
                                            });
                                        });
                                    }
                                    crate::image_cache::PreviewLoadState::Loading
                                    | crate::image_cache::PreviewLoadState::Idle => {
                                        ui.centered_and_justified(|ui| {
                                            ui.vertical_centered(|ui| {
                                                ui.spinner();
                                                ui.add_space(10.0);
                                                close_preview |= close_button(ui);
                                            });
                                        });
                                    }
                                }
                            }
                        }
                        PreviewContent::Pdf(identity) => {
                            Frame::NONE.fill(t.bg_panel).inner_margin(Margin::same(8)).show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    if close_preview_button(ui) { close_preview = true; }
                                    if ui.button("Open externally").clicked() { opener(crate::ports::OpenRequest::OpenPath(identity.path.clone())); }
                                    ui.add(egui::Label::new(file_name_of(&identity.path)).truncate());
                                });
                                pdf_cache.render(ui, identity, panel_side);
                            });
                        }
                        PreviewContent::Pending(identity) => render_text_preview(
                            ui,
                            &identity.path,
                            None,
                            image_cache,
                            t,
                            panel_side,
                            &mut close_preview,
                            &mut copy_preview_text,
                            high_contrast,
                        ),
                        PreviewContent::Books { identity, books } => render_book_preview(ui,&identity.path,books,image_cache,t,panel_side,&mut close_preview,&mut copy_preview_text,high_contrast),
                        PreviewContent::Text { identity, content } => render_text_preview(
                            ui,
                            &identity.path,
                            Some(content),
                            image_cache,
                            t,
                            panel_side,
                            &mut close_preview,
                            &mut copy_preview_text,
                            high_contrast,
                        ),
                        PreviewContent::Info(card) => {
                            Frame::NONE
                                .fill(t.bg_panel)
                                .inner_margin(Margin::same(14))
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.x=8.0;
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            egui::RichText::new("Get Info")
                                                .size(13.0)
                                                .strong()
                                                .color(t.text_primary),
                                        );
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if close_preview_button(ui) {
                                                    close_preview = true;
                                                }
                                            },
                                        );
                                    });
                                    ui.add(egui::Separator::default().spacing(8.0));
                                    ui.add_space(4.0);
                                    egui::ScrollArea::vertical().id_salt(("info-body",panel_side)).auto_shrink([false,false]).show(ui,|ui|{
                                    ui.label(
                                        egui::RichText::new(&card.name)
                                            .size(15.0)
                                            .strong()
                                            .color(t.text_primary),
                                    );
                                    ui.add_space(8.0);
                                    let mut row = |k: &str, v: &str| {
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                egui::RichText::new(k)
                                                    .size(11.0)
                                                    .color(t.text_muted),
                                            );
                                            ui.add(egui::Label::new(
                                                egui::RichText::new(v)
                                                    .size(11.0)
                                                    .color(t.text_secondary)).wrap());
                                        });
                                    };
                                    row("Kind", &card.kind);
                                    row("Size", &card.size);
                                    row("Allocated size", &card.allocated_size);
                                    row("Filesystem ID", &card.filesystem_id);
                                    row("Hard links", &card.hard_links);
                                    row("Owner UID", &card.owner_uid);
                                    row("Group GID", &card.owner_gid);
                                    if let Some(n) = card.children {
                                        row("Items", &n.to_string());
                                    }
                                    row("Modified", &card.modified);
                                    row("Accessed", &card.accessed);
                                    row("Created", &card.created);
                                    row("Metadata changed", &card.changed);
                                    row("Permissions", &card.permissions);
                                    if let Some(status)=&card.link_status {row("Link status",status);}
                                    if let Some(identity)=&card.image_metadata {copy_preview_text=image_metadata.render(ui,identity,panel_side);}
                                    ui.small("Hard-link count includes this name. Shared blocks do not predict space freed by deletion.");
                                    ui.add_space(6.0);
                                    ui.label(
                                        egui::RichText::new(&card.path)
                                            .size(10.0)
                                            .color(t.text_muted),
                                    );
                                    });
                                });
                        }
                    }
                    if close_preview {
                        if let Some(
                            PreviewContent::Pending(identity)
                            | PreviewContent::Books { identity, .. }
                            | PreviewContent::Text { identity, .. },
                        ) = panel.preview.as_ref()
                        {
                            image_cache.cancel_text_preview_if_active(identity);
                        }
                        ui.ctx().data_mut(|data| {
                            data.remove_temp::<(PathBuf, usize)>(
                                text_preview_scroll_id(panel_side).with("search-match"),
                            );
                        });
                        panel.preview = None;
                        panel.preview_pinned = false;
                    }
                    return;
                }

                // File list
                // Keep the scroll viewport inside the parent panel after the
                // final separator stroke and egui's cursor rounding.
                let list_size = (ui.available_size() - Vec2::new(0.0, 1.0)).max(Vec2::ZERO);
                ui.allocate_ui_with_layout(list_size, Layout::top_down(Align::Min), |list_ui| {
                    list_ui.set_min_size(list_size);
                    list_ui.set_max_size(list_size);
                    context_menu_request = Self::render_file_list(
                        list_ui,
                        panel,
                        image_cache,
                        is_active,
                        t,
                        panel_side,
                        size_bars,
                        compare,
                        staged_files,
                        opener,
                        dragging,
                        dragged,
                        metrics,
                        reduced_motion,
                        &mut listed_folder_tab,
                        &mut folder_location,
                    );
                });
            });

        PanelRenderOutcome {
            tree_toggle,
            context_menu_request,
            copy_preview_text,
            copy_column_preset,
            apply_column_preset_to_both,
            apply_column_preset_to_pane_tabs,
            folder_location,
            // The list renderer resets its own output; it must not discard
            // an action already emitted by the path bar in this frame.
            folder_tab: folder_tab.or(listed_folder_tab),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breadcrumb_header_action_survives_body_render_in_all_views() {
        let temp = crate::testutil::TempDir::new();
        let owner = temp.dir("owner");
        temp.file("owner/keep.txt", "kept");
        for mode in [
            crate::panel::BrowserMode::List,
            crate::panel::BrowserMode::Icons,
            crate::panel::BrowserMode::Miller,
        ] {
            for target in [
                owner.clone(),
                owner.ancestors().last().unwrap().to_path_buf(),
            ] {
                let ctx = egui::Context::default();
                let mut time = 0.0;
                let mut panel = PanelState::new(owner.clone());
                panel.set_browser_mode(mode);
                panel.refresh();
                let mut images = crate::image_cache::ImageCache::new();
                let mut pdf = crate::pdf_preview::Cache::default();
                let mut metadata = crate::image_metadata::Cache::default();
                let mut frame = |events| {
                    time += 0.1;
                    let mut request = None;
                    crate::testutil::discard_egui_output(ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(egui::Rect::from_min_size(
                                egui::Pos2::ZERO,
                                egui::vec2(637.0, 760.0),
                            )),
                            time: Some(time),
                            events,
                            ..Default::default()
                        },
                        |ui| {
                            let colors = ThemeColors::dark();
                            request = App::render_panel(
                                &mut panel,
                                ui,
                                true,
                                false,
                                &colors,
                                &mut images,
                                &mut pdf,
                                &mut metadata,
                                "left",
                                false,
                                false,
                                None,
                                None,
                                &|_| {},
                                false,
                                &[],
                                crate::density::metrics(crate::density::Density::Comfortable),
                                true,
                                false,
                                false,
                                7,
                                &mut [const { None }; 3],
                            )
                            .folder_tab;
                        },
                    ));
                    request
                };
                for _ in 0..3 {
                    assert!(frame(vec![]).is_none());
                }
                let pos = ctx
                    .data(|d| {
                        d.get_temp::<egui::Rect>(egui::Id::new((
                            "breadcrumb-tab-target",
                            "left",
                            target.as_path(),
                        )))
                    })
                    .unwrap()
                    .center();
                let mut request = None;
                for pressed in [true, false] {
                    request = frame(vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Middle,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ])
                    .or(request);
                }
                let request = request.expect("body rendering must retain the path-bar action");
                assert_eq!(request.owner, owner);
                assert_eq!(request.folder, target);
                assert_eq!(
                    request.origin,
                    super::super::miller_browser::FolderOrigin::Breadcrumb(7)
                );
                assert!(!request.activate);
            }
        }
    }

    #[test]
    fn book_picker_switches_real_menu_copy_owner_and_resets_on_new_collection() {
        use std::sync::Arc;
        let ctx = egui::Context::default();
        let mut cache = crate::image_cache::ImageCache::new();
        let mut copied = None;
        let books = Arc::new(crate::fictionbook_preview::BookCollection {
            books: vec![
                crate::fictionbook_preview::Book {
                    name: "one.fb2".into(),
                    text: Arc::from("first book"),
                },
                crate::fictionbook_preview::Book {
                    name: "two.fb2".into(),
                    text: Arc::from("second book"),
                },
            ],
        });
        let mut frame = |books: &Arc<crate::fictionbook_preview::BookCollection>, events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 650.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    super::render_book_preview(
                        ui,
                        std::path::Path::new("book.fb2.zip"),
                        books,
                        &mut cache,
                        &ThemeColors::dark(),
                        "right",
                        &mut false,
                        &mut copied,
                        false,
                    );
                },
            );
            output.textures_delta.clear();
        };
        let id = egui::Id::new(("book-choice", "right"));
        let click = |frame: &mut dyn FnMut(
            &Arc<crate::fictionbook_preview::BookCollection>,
            Vec<egui::Event>,
        ),
                     books: &Arc<crate::fictionbook_preview::BookCollection>,
                     key| {
            let pos = ctx
                .data(|data| data.get_temp::<egui::Rect>(key))
                .unwrap()
                .center();
            for phase in 0..3 {
                let mut events = vec![egui::Event::PointerMoved(pos)];
                if phase > 0 {
                    events.push(egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: phase == 1,
                        modifiers: Default::default(),
                    });
                }
                frame(books, events);
            }
        };
        frame(&books, vec![]);
        click(&mut frame, &books, id.with("menu-rect"));
        click(&mut frame, &books, id.with(1usize));
        assert_eq!(
            ctx.data(|data| data.get_temp::<super::BookChoice>(id))
                .unwrap()
                .index,
            1
        );
        click(
            &mut frame,
            &books,
            egui::Id::new(("copy-preview-text", "right")),
        );
        assert_eq!(copied.as_deref(), Some("second book"));
        let replaced = Arc::new(books.as_ref().clone());
        let mut output = ctx.run_ui(Default::default(), |ui| {
            super::render_book_preview(
                ui,
                std::path::Path::new("book.fb2.zip"),
                &replaced,
                &mut cache,
                &ThemeColors::dark(),
                "right",
                &mut false,
                &mut copied,
                false,
            )
        });
        output.textures_delta.clear();
        assert_eq!(
            ctx.data(|data| data.get_temp::<super::BookChoice>(id))
                .unwrap()
                .index,
            0
        );
    }

    #[test]
    fn copy_displayed_text_uses_current_galley_and_defers_clipboard_io() {
        for (path, raw, source) in [
            ("/p.json", r#"{"a":1}"#, false),
            ("/p.json", r#"{"a":1}"#, true),
            ("/p.md", "# Heading\n\nHello **world**.\n", false),
            ("/p.txt", "first\nsecond\tёж\n", false),
            ("/empty.txt", "", false),
        ] {
            let ctx = egui::Context::default();
            ctx.data_mut(|data| {
                data.insert_temp(egui::Id::new(("document_source", "right")), source)
            });
            let content: std::sync::Arc<str> = raw.into();
            let mut cache = crate::image_cache::ImageCache::new();
            let mut copied = None;
            let mut displayed = String::new();
            for frame in 0..3 {
                let mut input = egui::RawInput::default();
                if frame > 0 {
                    let rect = ctx
                        .data(|data| {
                            data.get_temp::<egui::Rect>(egui::Id::new((
                                "copy-preview-text",
                                "right",
                            )))
                        })
                        .unwrap();
                    input.events = vec![
                        egui::Event::PointerMoved(rect.center()),
                        egui::Event::PointerButton {
                            pos: rect.center(),
                            button: egui::PointerButton::Primary,
                            pressed: frame == 1,
                            modifiers: Default::default(),
                        },
                    ];
                }
                let output = crate::testutil::take_egui_output(ctx.run_ui(input, |ui| {
                    render_text_preview(
                        ui,
                        std::path::Path::new(path),
                        Some(&content),
                        &mut cache,
                        &ThemeColors::high_contrast_dark(),
                        "right",
                        &mut false,
                        &mut copied,
                        true,
                    );
                }));
                assert!(
                    !output
                        .platform_output
                        .commands
                        .iter()
                        .any(|command| matches!(command, egui::OutputCommand::CopyText(_))),
                    "render must use the deferred port bridge"
                );
                displayed = ctx
                    .data(|data| {
                        data.get_temp::<(TextPreviewLayoutKey, std::sync::Arc<egui::Galley>)>(
                            text_preview_scroll_id("right").with("galley"),
                        )
                    })
                    .unwrap()
                    .1
                    .text()
                    .to_owned();
            }
            if raw.is_empty() {
                assert!(copied.is_none());
            } else {
                assert_eq!(copied.as_deref(), Some(displayed.as_str()));
                if path.ends_with(".json") && !source {
                    assert_eq!(copied.as_deref(), Some("{\n  \"a\": 1\n}"));
                }
                if path.ends_with(".md") {
                    assert!(!copied.as_deref().unwrap().contains("**world**"));
                }
                if source || path.ends_with(".txt") {
                    assert_eq!(copied.as_deref(), Some(raw));
                }
            }
        }
    }

    #[test]
    fn json_formatted_source_round_trip_retains_tokens_and_search() {
        let ctx = egui::Context::default();
        let raw: std::sync::Arc<str> =
            r#"{"message":"one","message":"two","n":9007199254740993123456789}"#.into();
        let mut cache = crate::image_cache::ImageCache::new();
        let find_id = text_preview_scroll_id("right").with("find");
        ctx.data_mut(|data| {
            data.insert_temp(
                find_id,
                crate::preview_find::PreviewFind::with_query("message"),
            )
        });
        for source in [false, true, false] {
            ctx.data_mut(|data| {
                data.insert_temp(egui::Id::new(("document_source", "right")), source)
            });
            crate::testutil::discard_egui_output(ctx.run_ui(Default::default(), |ui| {
                render_text_preview(
                    ui,
                    std::path::Path::new("/preview.json"),
                    Some(&raw),
                    &mut cache,
                    &ThemeColors::high_contrast_dark(),
                    "right",
                    &mut false,
                    &mut None,
                    true,
                );
            }));
            let (_, galley) = ctx
                .data(|data| {
                    data.get_temp::<(TextPreviewLayoutKey, std::sync::Arc<egui::Galley>)>(
                        text_preview_scroll_id("right").with("galley"),
                    )
                })
                .unwrap();
            if source {
                assert_eq!(galley.text(), raw.as_ref());
            } else {
                assert!(galley.text().lines().count() > 1);
                assert!(galley.text().contains("9007199254740993123456789"));
                assert_eq!(galley.text().matches("\"message\"").count(), 2);
            }
            assert_eq!(
                ctx.data(|data| data.get_temp::<crate::preview_find::PreviewFind>(find_id))
                    .unwrap()
                    .match_count(),
                2
            );
        }
    }

    #[test]
    fn text_preview_layout_is_reused_until_content_or_width_changes() {
        let ctx = egui::Context::default();
        let content: std::sync::Arc<str> = std::sync::Arc::from("line one\nline two");
        let key = |content: &std::sync::Arc<str>, wrap_width: f32, text_scale: f32| {
            TextPreviewLayoutKey {
                content: content.clone(),
                wrap_width,
                text_scale,
                pixels_per_point: 1.0,
                color: Color32::WHITE,
                format: None,
                syntax: None,
                dark: false,
            }
        };
        let scroll_id = text_preview_scroll_id("left");
        let mut galleys = Vec::new();
        for (text, width, scale) in [
            (&content, 300.0, 1.0),
            (&content, 300.0, 1.0),
            (&content, 200.0, 1.0),
            (&std::sync::Arc::from("line one\nline two"), 200.0, 1.0),
            (&content, 300.0, 2.0),
            (&content, 300.0, 2.0),
        ] {
            let _ =
                crate::testutil::take_egui_output(ctx.run_ui(egui::RawInput::default(), |ui| {
                    galleys.push(text_preview_galley(ui, scroll_id, key(text, width, scale)));
                }));
        }
        assert!(std::sync::Arc::ptr_eq(&galleys[0], &galleys[1]));
        assert!(
            !std::sync::Arc::ptr_eq(&galleys[1], &galleys[2]),
            "width changed"
        );
        // Equal text in a new allocation is a reloaded file: lay it out again
        // (epaint's own cache may still hand back an equal galley).
        let reloaded: std::sync::Arc<str> = std::sync::Arc::from("line one\nline two");
        assert!(!key(&content, 200.0, 1.0).same_layout(&key(&reloaded, 200.0, 1.0)));
        assert!(key(&content, 200.0, 1.0).same_layout(&key(&content, 200.0, 1.0)));
        assert_eq!(galleys[3].text(), "line one\nline two");
        assert_eq!(galleys[4].text(), galleys[0].text());
        assert!(galleys[4].size().y > galleys[0].size().y * 1.5);
        assert!(!std::sync::Arc::ptr_eq(&galleys[0], &galleys[4]));
        assert!(std::sync::Arc::ptr_eq(&galleys[4], &galleys[5]));
    }

    #[test]
    fn high_contrast_code_preview_disables_syntax_but_keeps_wrap_control_available() {
        let mut cache = crate::image_cache::ImageCache::new();
        let content: std::sync::Arc<str> = std::sync::Arc::from("fn main() {}\n");
        let nodes = accesskit_nodes(|ui| {
            render_text_preview(
                ui,
                std::path::Path::new("/preview.rs"),
                Some(&content),
                &mut cache,
                &ThemeColors::high_contrast_dark(),
                "right",
                &mut false,
                &mut None,
                true,
            );
        });
        assert!(node_labelled(&nodes, "Syntax colors").is_disabled());
        assert!(!node_labelled(&nodes, "Wrap lines").is_disabled());
    }

    #[test]
    fn search_match_preview_opens_formatted_document_at_source_line() {
        let mut cache = crate::image_cache::ImageCache::new();
        let path = PathBuf::from("/notes.md");
        let content: std::sync::Arc<str> = "one\rnext\r\nlast\n".repeat(100).into();
        let ctx = egui::Context::default();
        let lines_id = text_preview_scroll_id("right").with("lines");
        queue_search_match_preview(&ctx, ActivePanel::Right, path.clone(), 190);
        for body in [None, Some(&content), Some(&content)] {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600.0, 480.0),
                )),
                ..Default::default()
            };
            let _ = crate::testutil::take_egui_output(ctx.run_ui(input, |ui| {
                render_text_preview(
                    ui,
                    &path,
                    body,
                    &mut cache,
                    &ThemeColors::high_contrast_dark(),
                    "right",
                    &mut false,
                    &mut None,
                    true,
                );
            }));
        }
        let lines = ctx
            .data(|data| data.get_temp::<crate::preview_lines::PreviewLines>(lines_id))
            .expect("source line state");
        assert_eq!(lines.navigation_state(), (301, Some(190), false, true));
    }

    #[test]
    fn source_preview_exposes_line_controls_but_formatted_documents_do_not() {
        let mut cache = crate::image_cache::ImageCache::new();
        let content: std::sync::Arc<str> = "first\nsecond\n".into();
        for (path, expected) in [("/source.rs", true), ("/notes.md", false)] {
            let nodes = accesskit_nodes(|ui| {
                render_text_preview(
                    ui,
                    std::path::Path::new(path),
                    Some(&content),
                    &mut cache,
                    &ThemeColors::high_contrast_dark(),
                    "right",
                    &mut false,
                    &mut None,
                    true,
                );
            });
            assert_eq!(
                nodes
                    .iter()
                    .any(|(_, node)| node.label() == Some("Line numbers")),
                expected
            );
            assert_eq!(
                nodes
                    .iter()
                    .any(|(_, node)| node.label() == Some("Go to line number")),
                expected
            );
            if expected {
                assert!(!node_labelled(&nodes, "Go to line").is_disabled());
            }
        }
    }

    #[test]
    fn csv_preview_offers_table_and_source_controls() {
        let mut cache = crate::image_cache::ImageCache::new();
        let content: std::sync::Arc<str> = std::sync::Arc::from("name,value\nёж,=SUM(A1:A2)\n");
        let nodes = accesskit_nodes(|ui| {
            render_text_preview(
                ui,
                std::path::Path::new("/preview.csv"),
                Some(&content),
                &mut cache,
                &ThemeColors::high_contrast_dark(),
                "right",
                &mut false,
                &mut None,
                true,
            );
        });
        node_labelled(&nodes, "Table");
        node_labelled(&nodes, "Source");
        assert!(
            !nodes
                .iter()
                .any(|(_, node)| node.label() == Some("Wrap lines"))
        );
        let source_nodes = accesskit_nodes(|ui| {
            ui.ctx().data_mut(|data| {
                data.insert_temp(egui::Id::new(("document_source", "right")), true)
            });
            render_text_preview(
                ui,
                std::path::Path::new("/preview.csv"),
                Some(&content),
                &mut cache,
                &ThemeColors::high_contrast_dark(),
                "right",
                &mut false,
                &mut None,
                true,
            );
        });
        assert!(!node_labelled(&source_nodes, "Wrap lines").is_disabled());
    }

    fn accesskit_nodes(
        add: impl FnMut(&mut egui::Ui),
    ) -> Vec<(egui::accesskit::NodeId, egui::accesskit::Node)> {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let output = crate::testutil::take_egui_output(ctx.run_ui(egui::RawInput::default(), add));
        output
            .platform_output
            .accesskit_update
            .expect("headless AccessKit output")
            .nodes
    }

    fn node_labelled<'a>(
        nodes: &'a [(egui::accesskit::NodeId, egui::accesskit::Node)],
        label: &str,
    ) -> &'a egui::accesskit::Node {
        nodes
            .iter()
            .map(|(_, node)| node)
            .find(|node| node.label() == Some(label))
            .unwrap_or_else(|| panic!("no node labelled {label:?}"))
    }

    #[test]
    fn facet_chips_publish_their_toggle_state() {
        let t = ThemeColors::dark();
        let nodes = accesskit_nodes(|ui| {
            facet_chip(ui, "Images", true, &t);
            facet_chip(ui, "Docs", false, &t);
        });
        assert_eq!(
            node_labelled(&nodes, "Images").toggled(),
            Some(egui::accesskit::Toggled::True)
        );
        assert_eq!(
            node_labelled(&nodes, "Docs").toggled(),
            Some(egui::accesskit::Toggled::False)
        );
    }

    #[test]
    fn age_chips_are_one_exclusive_group() {
        let mut facets = FacetSet::default();
        toggle_age_chip(&mut facets, AgeChip::Within(7));
        toggle_age_chip(&mut facets, AgeChip::Older(30));
        assert_eq!(facets.max_age_days, None);
        assert_eq!(facets.min_age_days, Some(30));
        toggle_age_chip(&mut facets, AgeChip::Within(1));
        assert_eq!(facets.max_age_days, Some(1));
        assert_eq!(facets.min_age_days, None);
        // Clicking the active chip clears the group.
        toggle_age_chip(&mut facets, AgeChip::Within(1));
        assert_eq!(facets, FacetSet::default());
    }

    #[test]
    fn exclusive_chips_switch_and_clear() {
        let mut facets = FacetSet::default();
        toggle_choice(&mut facets.min_size, SIZE_CHIPS[0].1);
        assert_eq!(facets.min_size, Some(1 << 20));
        // Another chip of the group replaces the pick instead of adding.
        toggle_choice(&mut facets.min_size, SIZE_CHIPS[1].1);
        assert_eq!(facets.min_size, Some(100 << 20));
        toggle_choice(&mut facets.min_size, SIZE_CHIPS[1].1);
        assert_eq!(facets.min_size, None);
        toggle_choice(&mut facets.kind, KindFacet::Images);
        toggle_choice(&mut facets.kind, KindFacet::Images);
        assert_eq!(facets, FacetSet::default());
    }

    #[test]
    fn the_one_day_age_chip_does_not_claim_calendar_today() {
        let (label, hover, chip) = AGE_CHIPS[0];
        assert_eq!(chip, AgeChip::Within(1));
        assert_eq!(label, "24h");
        assert!(hover.contains("24 hours"));
        assert!(AGE_CHIPS.iter().all(|(label, ..)| *label != "Today"));
    }

    #[test]
    fn path_bar_buttons_are_named_and_disabled_ones_are_marked() {
        let t = ThemeColors::dark();
        let nodes = accesskit_nodes(|ui| {
            path_bar_button(ui, false, "Back", "Back", None, &t);
            path_bar_button(ui, true, "Forward", "Forward", None, &t);
            path_bar_button(ui, true, "Folder tree", "Hide", Some(true), &t);
        });
        assert!(node_labelled(&nodes, "Back").is_disabled());
        let forward = node_labelled(&nodes, "Forward");
        assert!(!forward.is_disabled());
        assert_eq!(forward.role(), egui::accesskit::Role::Button);
        assert_eq!(
            node_labelled(&nodes, "Folder tree").toggled(),
            Some(egui::accesskit::Toggled::True)
        );
    }

    #[test]
    fn crumbs_announce_their_target_folder() {
        let path = std::path::Path::new("/a/b");
        assert_eq!(crumb_accessible_label(path, false), "Go to /a/b");
        assert_eq!(crumb_accessible_label(path, true), "Current folder /a/b");
    }

    #[test]
    fn mouse_side_buttons_step_through_history() {
        assert_eq!(mouse_history_step(true, false), Some(HistoryStep::Back));
        assert_eq!(mouse_history_step(false, true), Some(HistoryStep::Forward));
        assert_eq!(mouse_history_step(false, false), None);
        assert_eq!(mouse_history_step(true, true), None);
    }

    /// Press the Extra1 (back) side button over the middle of the screen on
    /// the second frame and report what `pane_history_step` saw there.
    fn side_button_step(enabled: bool) -> Option<HistoryStep> {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(400.0, 300.0));
        let pos = screen.center();
        let mut step = None;
        for frame in 0..2 {
            let mut input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            input.events.push(egui::Event::PointerMoved(pos));
            if frame == 1 {
                input.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Extra1,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let output = ctx.run_ui(input, |ui| {
                ui.add_enabled_ui(enabled, |ui| {
                    let rect = ui.available_rect_before_wrap();
                    ui.allocate_rect(rect, Sense::hover());
                    if frame == 1 {
                        step = pane_history_step(ui, rect);
                    }
                });
            });
            crate::testutil::take_egui_output(output);
        }
        step
    }

    #[test]
    fn side_buttons_do_not_navigate_a_disabled_pane() {
        assert_eq!(side_button_step(true), Some(HistoryStep::Back));
        assert_eq!(side_button_step(false), None);
    }

    /// Labels of the nodes in AccessKit tree order (depth first), which is
    /// the order widgets were created in and so the Tab order.
    fn labels_in_tree_order(ctx_run: impl FnMut(&mut egui::Ui)) -> Vec<String> {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let output =
            crate::testutil::take_egui_output(ctx.run_ui(egui::RawInput::default(), ctx_run));
        let update = output
            .platform_output
            .accesskit_update
            .expect("headless AccessKit output");
        let nodes: std::collections::HashMap<_, _> = update.nodes.into_iter().collect();
        let mut stack = vec![update.tree.expect("full tree").root];
        let mut labels = Vec::new();
        while let Some(id) = stack.pop() {
            let Some(node) = nodes.get(&id) else { continue };
            if let Some(label) = node.label() {
                labels.push(label.to_string());
            }
            stack.extend(node.children().iter().rev());
        }
        labels
    }

    #[test]
    fn nav_lock_badge_announces_what_the_lock_does() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let output =
            crate::testutil::take_egui_output(ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.horizontal(|ui| nav_lock_badge(ui, &crate::theme::ThemeColors::dark()));
            }));
        let update = output
            .platform_output
            .accesskit_update
            .expect("headless AccessKit output");
        // egui announces a Label role's text as its value.
        let values: Vec<String> = update
            .nodes
            .iter()
            .filter_map(|(_, node)| node.value().map(str::to_string))
            .collect();
        assert!(
            values.iter().any(|value| value == NAV_LOCK_BADGE_LABEL),
            "no nav-lock badge in {values:?}"
        );
    }

    #[test]
    fn filtered_selected_pane_does_not_expand_its_resizable_container() {
        let dir = crate::testutil::TempDir::new();
        let a = dir.file("sparse.bin", "a");
        let b = dir.file("dense.bin", "b");
        let hidden = dir.file("notes.md", "c");
        let mut panel = crate::panel::PanelState::new(dir.path().to_path_buf());
        panel.refresh();
        panel.replace_selection([a, b, hidden]);
        panel.set_search_query(".bin");
        panel.set_sort(SortColumn::Allocated);
        let ctx = egui::Context::default();
        let mut images = crate::image_cache::ImageCache::new();
        let mut pdf = crate::pdf_preview::Cache::default();
        for frame in 0..12 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 760.0),
                )),
                events: vec![egui::Event::PointerMoved(egui::pos2(318.0, 324.0))],
                ..Default::default()
            };
            let output = ctx.run_ui(input, |ui| {
                let response = egui::Panel::left("filtered-test")
                    .default_size(637.0)
                    .min_size(237.0)
                    .resizable(true)
                    .show(ui, |ui| {
                        super::App::render_panel(
                            &mut panel,
                            ui,
                            true,
                            false,
                            &crate::theme::ThemeColors::dark(),
                            &mut images,
                            &mut pdf,
                            &mut crate::image_metadata::Cache::default(),
                            "left",
                            false,
                            false,
                            None,
                            None,
                            &|_| {},
                            false,
                            &[],
                            crate::density::metrics(crate::density::Density::Comfortable),
                            true,
                            false,
                            false,
                            0,
                            &mut [const { None }; 3],
                        );
                    });
                assert!(
                    response.response.rect.width() <= 640.0,
                    "frame {frame}: {:?}",
                    response.response.rect
                );
            });
            let _ = crate::testutil::take_egui_output(output);
        }
    }

    #[test]
    fn column_headers_tab_in_visual_order() {
        let labels = labels_in_tree_order(|ui| {
            ui.horizontal(|ui| {
                column_headers(
                    ui,
                    |_| None,
                    Color32::WHITE,
                    true,
                    Default::default(),
                    &mut [const { None }; 3],
                );
            });
        });
        let position = |name: &str| {
            labels
                .iter()
                .position(|label| label.starts_with(name))
                .unwrap_or_else(|| panic!("no {name} header in {labels:?}"))
        };
        assert!(position("Name") < position("Size"));
        assert!(position("Size") < position("Modified"));
    }

    #[test]
    fn alternate_sorts_expose_the_matching_metadata_header() {
        for (header, sort) in METADATA_COLUMNS {
            let labels = labels_in_tree_order(|ui| {
                ui.horizontal(|ui| {
                    column_headers(
                        ui,
                        |column| (column == sort).then_some(SortOrder::Asc),
                        Color32::WHITE,
                        true,
                        crate::panel::ViewConfig::default().with_sort(sort, SortOrder::Asc),
                        &mut [const { None }; 3],
                    );
                });
            });
            assert!(labels.iter().any(|label| label.starts_with(header)));
            if sort != SortColumn::Modified {
                assert!(!labels.iter().any(|label| label.starts_with("Modified")));
            }
        }
    }

    #[test]
    fn column_preset_summary_uses_effective_columns_and_formats() {
        let view = crate::panel::ViewConfig::default()
            .with_sort(SortColumn::Owner, SortOrder::Asc)
            .with_pinned_size(Some(SortColumn::Allocated))
            .with_hidden_name_extensions(true)
            .with_exact_sizes(true)
            .with_absolute_dates(true);
        assert_eq!(
            column_preset_summary(view),
            "Name without extension · Allocated · Owner ID · exact bytes · calendar dates",
        );
    }

    #[test]
    fn pinned_headers_remain_visible_when_sorting_by_name() {
        let labels = labels_in_tree_order(|ui| {
            ui.horizontal(|ui| {
                column_headers(
                    ui,
                    |column| (column == SortColumn::Name).then_some(SortOrder::Asc),
                    Color32::WHITE,
                    true,
                    crate::panel::ViewConfig::default()
                        .with_pinned_metadata(Some(SortColumn::Owner))
                        .with_pinned_size(Some(SortColumn::Allocated)),
                    &mut [const { None }; 3],
                );
            });
        });
        assert!(labels.iter().any(|label| label.starts_with("Owner ID")));
        assert!(labels.iter().any(|label| label.starts_with("Allocated")));
        assert!(
            labels
                .iter()
                .any(|label| label.starts_with("Name, sorted ascending"))
        );
    }

    #[test]
    fn split_names_show_extension_only_when_metadata_fits() {
        let view = crate::panel::ViewConfig::default()
            .with_hidden_name_extensions(true)
            .with_pinned_metadata(Some(SortColumn::Extension));
        for wide in [false, true] {
            let labels = labels_in_tree_order(|ui| {
                ui.horizontal(|ui| {
                    column_headers(
                        ui,
                        |_| None,
                        Color32::WHITE,
                        wide,
                        view,
                        &mut [const { None }; 3],
                    );
                });
            });
            assert_eq!(
                labels.iter().any(|label| label.starts_with("Extension")),
                wide
            );
            assert_eq!(
                labels
                    .iter()
                    .any(|label| label.starts_with("Name (no extension)")),
                wide
            );
        }
    }

    #[test]
    fn names_only_hides_metadata_even_in_a_wide_listing() {
        let labels = labels_in_tree_order(|ui| {
            column_headers(
                ui,
                |_| None,
                Color32::WHITE,
                true,
                crate::panel::ViewConfig::default().with_names_only(true),
                &mut [const { None }; 3],
            );
        });
        assert!(labels.iter().any(|label| label.starts_with("Name")));
        assert!(
            !labels
                .iter()
                .any(|label| label.starts_with("Size") || label.starts_with("Modified"))
        );
        let row = crate::accessibility::file_row_layout(400.0, true);
        assert!(!row.show_metadata);
        assert_eq!(row.name_width, 400.0);
    }

    #[test]
    fn narrow_headers_drop_the_columns_the_rows_drop() {
        assert!(!header_shows_metadata(150.0));
        assert!(header_shows_metadata(400.0));
        // The rows lose their metadata below 160 px of name space.
        assert!(!header_shows_metadata(160.0 + ROW_LEAD_WIDTH - 1.0));
        let labels = labels_in_tree_order(|ui| {
            column_headers(
                ui,
                |_| None,
                Color32::WHITE,
                false,
                Default::default(),
                &mut [const { None }; 3],
            );
        });
        assert!(labels.iter().all(|label| !label.starts_with("Size")));
    }

    #[test]
    fn filter_controls_are_named_for_their_pane() {
        let t = ThemeColors::dark();
        let nodes = accesskit_nodes(|ui| {
            let mut query = String::from("abc");
            pane_filter_field(ui, &mut query, 120.0, "left", "");
            clear_filter_button(ui, &t);
        });
        assert_eq!(
            node_labelled(&nodes, "Filter left pane").role(),
            egui::accesskit::Role::TextInput
        );
        assert_eq!(
            node_labelled(&nodes, "Clear filter").role(),
            egui::accesskit::Role::Button
        );
    }

    #[test]
    fn panes_are_named_regions() {
        assert_eq!(pane_accessible_label("left", true), "Left pane, active");
        assert_eq!(pane_accessible_label("right", false), "Right pane");
        let nodes = accesskit_nodes(|ui| {
            ui.scope(|ui| mark_pane_region(ui, "right", false));
        });
        assert_eq!(
            node_labelled(&nodes, "Right pane").role(),
            egui::accesskit::Role::Group
        );
    }

    #[test]
    fn preview_close_buttons_share_name_and_tooltip() {
        let nodes = accesskit_nodes(|ui| {
            close_preview_button(ui);
        });
        assert_eq!(
            node_labelled(&nodes, "Close preview").role(),
            egui::accesskit::Role::Button
        );
    }

    #[test]
    fn preview_failures_are_announced() {
        let t = ThemeColors::dark();
        let nodes = accesskit_nodes(|ui| preview_failure_text(ui, "Binary file", &t));
        let status = node_labelled(&nodes, "Preview unavailable: Binary file");
        assert_eq!(status.role(), egui::accesskit::Role::Status);
        assert_eq!(status.live(), Some(egui::accesskit::Live::Polite));
    }

    #[test]
    fn disabled_image_preview_names_the_switch() {
        let state = |environment_killed, runtime_killed| crate::feature_flags::FeatureSnapshot {
            feature: crate::feature_flags::RiskyFeature::ImagePreview,
            runtime_killed,
            environment_killed,
            rollout_percent: 100,
            bucket: 0,
            enabled: false,
        };
        assert!(
            image_preview_disabled_reason(state(true, true))
                .contains("COMMANDER_DISABLE_IMAGE_PREVIEW")
        );
        assert!(image_preview_disabled_reason(state(false, true)).contains("Runtime controls"));
        assert!(image_preview_disabled_reason(state(false, false)).contains("rolled out"));
    }

    #[test]
    fn image_alt_text_is_the_file_name() {
        assert_eq!(
            file_name_of(std::path::Path::new("/photos/cat.png")),
            "cat.png"
        );
    }

    #[test]
    fn a_newly_previewed_file_opens_at_its_top() {
        let ctx = egui::Context::default();
        let a = std::path::Path::new("/a.txt");
        let b = std::path::Path::new("/b.txt");
        let left = text_preview_scroll_id("left");
        assert_ne!(left, text_preview_scroll_id("right"));
        assert!(text_preview_path_changed(&ctx, left, a));
        assert!(!text_preview_path_changed(&ctx, left, a));
        assert!(text_preview_path_changed(&ctx, left, b));
        // Coming back to a file starts at the top again.
        assert!(text_preview_path_changed(&ctx, left, a));
        // The other pane keeps its own last path.
        assert!(text_preview_path_changed(
            &ctx,
            text_preview_scroll_id("right"),
            a
        ));
    }

    #[test]
    fn text_preview_keyboard_scroll_requests_are_isolated_per_pane() {
        let ctx = egui::Context::default();
        request_text_preview_scroll(&ctx, "left", ScrollCommand::PageDown);
        let left = text_preview_scroll_id("left").with("keyboard_scroll");
        let right = text_preview_scroll_id("right").with("keyboard_scroll");
        assert_eq!(
            ctx.data_mut(|data| data.remove_temp::<ScrollCommand>(left)),
            Some(ScrollCommand::PageDown)
        );
        assert_eq!(
            ctx.data_mut(|data| data.remove_temp::<ScrollCommand>(right)),
            None
        );
    }
}
