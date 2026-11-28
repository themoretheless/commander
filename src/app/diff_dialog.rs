//! Read-only unified diff sheet. The diff is computed by `crate::textdiff`;
//! this file only reads the files and renders the result.

use super::*;
use crate::diff_navigation::Step;
use crate::hex_preview::{ByteFormat, byte_text};
use crate::hex_search::{self, Direction, InputMode};
use crate::textdiff::{DiffKind, change_counts};
use std::path::Path;

/// Largest file we will read into memory for a diff.
const DIFF_SIZE_CAP: u64 = 2 * 1024 * 1024;

/// Why a file could not be read for a diff.
#[derive(Debug, PartialEq, Eq)]
enum ReadError {
    /// A folder, FIFO, device or other non-regular file.
    NotFile,
    TooLarge,
    /// Not valid UTF-8, most likely a binary file.
    NotText,
    /// The OS refused the read (permission denied, gone, ...).
    Io(String),
}

/// Read a regular file, never more than `DIFF_SIZE_CAP` bytes.
/// FIFOs and devices are rejected (they would block or stream forever on the
/// UI thread), and the read itself is bounded in case the file grows.
fn read_bytes(path: &Path) -> Result<Vec<u8>, ReadError> {
    use std::io::Read;
    let io = |error: std::io::Error| ReadError::Io(error.to_string());
    let meta = std::fs::metadata(path).map_err(io)?;
    if !meta.is_file() {
        return Err(ReadError::NotFile);
    }
    if meta.len() > DIFF_SIZE_CAP {
        return Err(ReadError::TooLarge);
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(io)?
        .take(DIFF_SIZE_CAP + 1)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if bytes.len() as u64 > DIFF_SIZE_CAP {
        return Err(ReadError::TooLarge);
    }
    Ok(bytes)
}

fn read_text(path: &Path) -> Result<String, ReadError> {
    String::from_utf8(read_bytes(path)?).map_err(|_| ReadError::NotText)
}

/// The sheet's message for a file that could not be read: names the file and
/// the reason, and the next step where there is one.
fn read_error_message(path: &Path, error: &ReadError) -> String {
    let name = path.display();
    match error {
        ReadError::NotFile => format!("{name} is not a regular file, so it cannot be diffed."),
        ReadError::TooLarge => format!(
            "{name} is larger than {}, too large to diff.",
            crate::panel::format_size(DIFF_SIZE_CAP)
        ),
        ReadError::NotText => {
            format!("{name} is not UTF-8 text. Use Binary comparison to compare bytes.")
        }
        ReadError::Io(error) => {
            format!("Could not read {name}: {error}. Check that it exists and is readable.")
        }
    }
}

/// Header labels for the two sides. Same-named files (the cross-pane pair)
/// carry their folder too, so the user can tell which side is `-` and `+`.
fn side_labels(a: &Path, b: &Path) -> (String, String) {
    let name = |path: &Path| {
        path.file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default()
    };
    let (name_a, name_b) = (name(a), name(b));
    if !name_a.eq_ignore_ascii_case(&name_b) {
        return (name_a, name_b);
    }
    let parent = |path: &Path| path.parent().map(Path::to_path_buf).unwrap_or_default();
    let (parent_a, parent_b) = (parent(a), parent(b));
    // The folder name alone, unless both folders share it too.
    let folder = |path: &Path| match path.file_name() {
        Some(folder) if parent_a.file_name() != parent_b.file_name() => {
            folder.to_string_lossy().to_string()
        }
        _ => path.display().to_string(),
    };
    (
        format!("{name_a} ({})", folder(&parent_a)),
        format!("{name_b} ({})", folder(&parent_b)),
    )
}

/// Both sides hold the same text. `diff_lines` emits `Equal` rows, so an
/// identical non-empty pair has lines but no insertions or deletions.
fn files_identical(lines: &[crate::textdiff::DiffLine]) -> bool {
    change_counts(lines) == (0, 0)
}

/// One unwrapped monospace row per line, so only the visible rows are laid
/// out: an empty-vs-large diff can hold about two million lines. Returns how
/// many lines were laid out.
struct DiffRender {
    laid_out: usize,
    offset: egui::Vec2,
    visible: Vec<usize>,
    expanded: Option<std::ops::Range<usize>>,
    control_ids: Vec<egui::Id>,
}
#[cfg(test)]
fn render_diff_lines(
    ui: &mut egui::Ui,
    lines: &[crate::textdiff::DiffLine],
    t: &ThemeColors,
    offset: egui::Vec2,
    active: Option<std::ops::Range<usize>>,
    reveal: Option<usize>,
) -> DiffRender {
    let mut view = crate::diff_context::Context::default();
    view.rebuild(lines.len(), &[]);
    render_diff_view(ui, lines, t, offset, active, reveal, (&view, None, None))
}
fn render_diff_view(
    ui: &mut egui::Ui,
    lines: &[crate::textdiff::DiffLine],
    t: &ThemeColors,
    mut scroll_offset: egui::Vec2,
    active: Option<std::ops::Range<usize>>,
    reveal: Option<usize>,
    presentation: (
        &crate::diff_context::Context,
        Option<&crate::diff_navigation::Navigation>,
        Option<&crate::diff_intraline::Intraline>,
    ),
) -> DiffRender {
    let (view, numbers, intraline) = presentation;
    let font = egui::FontId::monospace(12.0);
    let row_h = ui.fonts_mut(|fonts| fonts.row_height(&font));
    if let Some(row) = reveal.and_then(|row| view.display_index(row)) {
        scroll_offset.y = row as f32 * row_h;
    }
    let mut result = DiffRender {
        laid_out: 0,
        offset: scroll_offset,
        visible: Vec::new(),
        expanded: None,
        control_ids: Vec::new(),
    };
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.spacing_mut().interact_size.y = row_h;
        let output = egui::ScrollArea::both()
            .id_salt("diff-lines")
            .max_height((ui.available_height() - 100.0).clamp(row_h, 420.0))
            .auto_shrink([false, false])
            .scroll_offset(scroll_offset)
            .show_rows(ui, row_h, view.row_count(), |ui, range| {
                result.laid_out = range.len();
                for index in range {
                    match view.row(index) {
                        Some(crate::diff_context::Row::Line(original)) => {
                            let line = &lines[original];
                            result.visible.push(original);
                            let (mark, color) = match line.kind {
                                DiffKind::Equal => (" ", t.text_muted),
                                DiffKind::Insert => ("+", t.accent),
                                DiffKind::Delete => ("-", t.accent_red),
                            };
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                if let Some(nav) = numbers {
                                    let digits = lines.len().max(1).ilog10() as usize + 1;
                                    let (minus, plus) = nav.source_numbers[original];
                                    let number = |n: Option<usize>| {
                                        n.map(|n| n.to_string()).unwrap_or_default()
                                    };
                                    let gutter = format!(
                                        "{:>digits$} {:>digits$} |",
                                        number(minus),
                                        number(plus)
                                    );
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(gutter)
                                                .font(font.clone())
                                                .color(t.text_muted),
                                        )
                                        .selectable(false),
                                    );
                                }
                                let background =
                                    if active.as_ref().is_some_and(|r| r.contains(&original)) {
                                        t.bg_hover
                                    } else {
                                        egui::Color32::TRANSPARENT
                                    };
                                if let Some(intraline) =
                                    intraline.filter(|_| line.kind != DiffKind::Equal)
                                {
                                    let whole = 0..line.text.len();
                                    let spans = intraline
                                        .rows
                                        .get(&original)
                                        .map_or(std::slice::from_ref(&whole), Vec::as_slice);
                                    let job = intraline_job(
                                        mark,
                                        &line.text,
                                        spans,
                                        font.clone(),
                                        color,
                                        background,
                                    );
                                    ui.add(egui::Label::new(job).extend());
                                } else {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(format!("{mark} {}", line.text))
                                                .background_color(background)
                                                .font(font.clone())
                                                .color(color),
                                        )
                                        .extend(),
                                    );
                                }
                            });
                        }
                        Some(crate::diff_context::Row::Gap(hidden)) => {
                            let label = format!("{} unchanged lines hidden - Show", hidden.len());
                            let (rect, response) = ui.allocate_exact_size(
                                egui::vec2(
                                    ui.available_width().min(ui.clip_rect().width()).max(1.0),
                                    row_h,
                                ),
                                egui::Sense::click(),
                            );
                            response.widget_info(|| {
                                egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &label)
                            });
                            ui.painter().text(
                                rect.left_center(),
                                egui::Align2::LEFT_CENTER,
                                &label,
                                egui::FontId::monospace(10.0),
                                t.accent,
                            );
                            result.control_ids.push(response.id);
                            #[cfg(any(test, feature = "visual-qa"))]
                            ui.ctx().data_mut(|data| {
                                data.insert_temp(
                                    egui::Id::new(("diff-gap", hidden.start, hidden.end)),
                                    rect,
                                )
                            });
                            if response.clicked() {
                                result.expanded = Some(hidden);
                            }
                        }
                        None => {}
                    }
                }
            });
        ui.ctx().data_mut(|data| {
            data.insert_temp(
                egui::Id::new("diff-viewport-height"),
                output.inner_rect.height(),
            )
        });
        result.offset = output.state.offset;
    });
    result
}

fn intraline_job(
    mark: &str,
    text: &str,
    spans: &[std::ops::Range<usize>],
    font: egui::FontId,
    color: egui::Color32,
    background: egui::Color32,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let format = egui::TextFormat {
        font_id: font,
        color,
        background,
        ..Default::default()
    };
    job.append(&format!("{mark} "), 0.0, format.clone());
    let mut offset = 0;
    for span in spans {
        job.append(&text[offset..span.start], 0.0, format.clone());
        job.append(
            &text[span.clone()],
            0.0,
            egui::TextFormat {
                background: color.gamma_multiply(0.35),
                underline: egui::Stroke::new(1.0, color),
                ..format.clone()
            },
        );
        offset = span.end;
    }
    job.append(&text[offset..], 0.0, format);
    job
}

fn load_sources(a: &Path, b: &Path) -> Result<(String, String), String> {
    match (read_text(a), read_text(b)) {
        (Ok(ta), Ok(tb)) => Ok((ta, tb)),
        (Err(error), _) => Err(read_error_message(a, &error)),
        (_, Err(error)) => Err(read_error_message(b, &error)),
    }
}

const BINARY_ROW_BYTES: usize = 8;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum BinarySearchScope {
    #[default]
    Both,
    First,
    Second,
}

impl BinarySearchScope {
    const OPTIONS: [Self; 3] = [Self::Both, Self::First, Self::Second];

    fn label(self) -> &'static str {
        match self {
            Self::Both => "Both files",
            Self::First => "First file (−)",
            Self::Second => "Second file (+)",
        }
    }

    fn includes(self, side: usize) -> bool {
        match self {
            Self::Both => true,
            Self::First => side == 0,
            Self::Second => side == 1,
        }
    }

    fn swapped(self) -> Self {
        match self {
            Self::Both => Self::Both,
            Self::First => Self::Second,
            Self::Second => Self::First,
        }
    }
}

pub struct BinaryDiff {
    bytes: (Vec<u8>, Vec<u8>),
    offsets: Vec<usize>,
    changed_bytes: usize,
    blocks: Vec<usize>,
    selected_block: usize,
    reveal_block: bool,
    show_all_rows: bool,
    show_ascii: bool,
    offset_input: String,
    offset_error: Option<&'static str>,
    selected_byte: Option<usize>,
    search_input: String,
    search_scope: BinarySearchScope,
    search_mode: InputMode,
    search_message: Option<String>,
    search_match: Option<(std::ops::Range<usize>, [bool; 2])>,
}

impl BinaryDiff {
    fn new(a: Vec<u8>, b: Vec<u8>) -> Self {
        let mut offsets = Vec::new();
        let mut changed_bytes = 0;
        let mut blocks = Vec::new();
        for offset in (0..a.len().max(b.len())).step_by(BINARY_ROW_BYTES) {
            let changes = (offset..offset + BINARY_ROW_BYTES)
                .filter(|&index| a.get(index) != b.get(index))
                .count();
            if changes > 0 {
                if offsets
                    .last()
                    .is_none_or(|&last| last + BINARY_ROW_BYTES != offset)
                {
                    blocks.push(offsets.len());
                }
                offsets.push(offset);
                changed_bytes += changes;
            }
        }
        Self {
            bytes: (a, b),
            offsets,
            changed_bytes,
            blocks,
            selected_block: 0,
            reveal_block: true,
            show_all_rows: false,
            show_ascii: false,
            offset_input: String::new(),
            offset_error: None,
            selected_byte: None,
            search_input: String::new(),
            search_scope: BinarySearchScope::Both,
            search_mode: InputMode::Hex,
            search_message: None,
            search_match: None,
        }
    }

    fn load(a: &Path, b: &Path) -> Result<Self, String> {
        let a = read_bytes(a).map_err(|error| read_error_message(a, &error))?;
        let b = read_bytes(b).map_err(|error| read_error_message(b, &error))?;
        Ok(Self::new(a, b))
    }

    fn with_preferences_from(mut self, previous: Option<&Self>) -> Self {
        if let Some(previous) = previous {
            self.show_all_rows = previous.show_all_rows;
            self.show_ascii = previous.show_ascii;
            self.search_input.clone_from(&previous.search_input);
            self.search_scope = previous.search_scope;
            self.search_mode = previous.search_mode;
        }
        self
    }

    fn block_for(&self, step: Step) -> Option<usize> {
        let last = self.blocks.len().checked_sub(1)?;
        match step {
            Step::First => Some(0),
            Step::Previous => self.selected_block.checked_sub(1),
            Step::Next => (self.selected_block < last).then_some(self.selected_block + 1),
            Step::Last => Some(last),
        }
    }

    pub(super) fn go(&mut self, step: Step) {
        if let Some(block) = self.block_for(step) {
            self.selected_block = block;
            self.selected_byte = None;
            self.search_match = None;
            self.reveal_block = true;
        }
    }

    fn go_to_offset(&mut self) -> Result<(), &'static str> {
        let size = self.bytes.0.len().max(self.bytes.1.len());
        let offset = crate::hex_preview::parse_offset(&self.offset_input, Some(size as u64))?;
        let offset = usize::try_from(offset)
            .ok()
            .filter(|&offset| offset < size)
            .ok_or("Offset is outside both files.")?;
        self.selected_byte = Some(offset);
        self.search_match = None;
        self.show_all_rows = true;
        self.reveal_block = true;
        Ok(())
    }

    fn find_bytes(&mut self, direction: Direction) -> Result<bool, String> {
        let pattern = self.search_mode.parse(&self.search_input)?;
        let max_len = self.bytes.0.len().max(self.bytes.1.len()) as u64;
        let start = match (&self.search_match, direction) {
            (Some((range, _)), Direction::Forward) => Some(range.start as u64 + 1),
            (Some((range, _)), Direction::Backward) => (range.start as u64).checked_sub(1),
            (None, Direction::Forward) => Some(0),
            (None, Direction::Backward) => max_len.checked_sub(1),
        };
        let progress = std::sync::atomic::AtomicU64::new(0);
        let mut found = None;
        let operands = [&self.bytes.0, &self.bytes.1];
        for (side, bytes) in operands.into_iter().enumerate() {
            if !self.search_scope.includes(side) {
                continue;
            }
            let candidate = hex_search::find_options(
                &mut std::io::Cursor::new(bytes),
                bytes.len() as u64,
                &pattern,
                hex_search::Options {
                    start,
                    direction,
                    wrap: false,
                },
                &|| false,
                &progress,
            )?
            .map(|(offset, _)| offset as usize);
            if let Some(offset) = candidate {
                found = Some(found.map_or(offset, |old: usize| match direction {
                    Direction::Forward => old.min(offset),
                    Direction::Backward => old.max(offset),
                }));
            }
        }
        let Some(offset) = found else {
            return Ok(false);
        };
        let range = offset..offset + pattern.len();
        let sides = std::array::from_fn(|side| {
            self.search_scope.includes(side)
                && operands[side].get(range.clone()) == Some(pattern.as_slice())
        });
        self.search_match = Some((range, sides));
        self.selected_byte = Some(offset);
        self.show_all_rows = true;
        self.reveal_block = true;
        Ok(true)
    }

    fn matched_bytes(&self) -> Option<&[u8]> {
        let (range, sides) = self.search_match.as_ref()?;
        let bytes = if sides[0] {
            &self.bytes.0
        } else {
            &self.bytes.1
        };
        bytes.get(range.clone())
    }

    fn byte_selected(&self, index: usize, side: usize) -> bool {
        self.search_match.as_ref().map_or_else(
            || self.selected_byte == Some(index),
            |(range, sides)| sides[side] && range.contains(&index),
        )
    }

    fn visible_row(&self, difference_row: usize) -> usize {
        if self.show_all_rows {
            self.offsets[difference_row] / BINARY_ROW_BYTES
        } else {
            difference_row
        }
    }

    fn show(
        &mut self,
        ui: &mut egui::Ui,
        red: egui::Color32,
        green: egui::Color32,
        copy: &mut Option<String>,
    ) -> bool {
        if self.offsets.is_empty() {
            ui.label("The files are byte-for-byte identical.");
        }
        ui.label(format!(
            "{} differing bytes · − {} bytes / + {} bytes",
            self.changed_bytes,
            self.bytes.0.len(),
            self.bytes.1.len()
        ));
        ui.small("Hex offsets · − first file / + second file · -- missing byte");
        let mut navigated = false;
        ui.horizontal_wrapped(|ui| {
            if ui
                .checkbox(&mut self.show_all_rows, "Show unchanged rows")
                .changed()
            {
                if !self.show_all_rows {
                    self.selected_byte = None;
                    self.search_match = None;
                }
                self.reveal_block = true;
            }
            ui.checkbox(&mut self.show_ascii, "ASCII");
            let field = ui.add(
                egui::TextEdit::singleline(&mut self.offset_input)
                    .hint_text("Byte offset (0x…)")
                    .desired_width(112.0)
                    .char_limit(32),
            );
            if field.changed() {
                self.offset_error = None;
            }
            let enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if ui.button("Go to offset").clicked() || enter {
                self.offset_error = self.go_to_offset().err();
                navigated |= self.offset_error.is_none();
            }
        });
        if let Some(error) = self.offset_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        ui.horizontal_wrapped(|ui| {
            let previous_scope = self.search_scope;
            let previous_mode = self.search_mode;
            egui::ComboBox::from_id_salt("binary-search-scope")
                .selected_text(self.search_scope.label())
                .show_ui(ui, |ui| {
                    for scope in BinarySearchScope::OPTIONS {
                        ui.selectable_value(&mut self.search_scope, scope, scope.label());
                    }
                });
            egui::ComboBox::from_id_salt("binary-search-mode")
                .selected_text(self.search_mode.label())
                .show_ui(ui, |ui| {
                    for mode in InputMode::ALL {
                        ui.selectable_value(&mut self.search_mode, mode, mode.label());
                    }
                });
            let query_id = ui.make_persistent_id("binary-search-query");
            let keyboard_search = if ui.memory(|memory| memory.has_focus(query_id))
                && !self.search_input.is_empty()
            {
                ui.input_mut(|input| {
                    if input.consume_key(egui::Modifiers::SHIFT, egui::Key::Enter)
                        || input.consume_key(egui::Modifiers::SHIFT, egui::Key::F3)
                    {
                        Some(Direction::Backward)
                    } else if input.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                        || input.consume_key(egui::Modifiers::NONE, egui::Key::F3)
                    {
                        Some(Direction::Forward)
                    } else {
                        None
                    }
                })
            } else {
                None
            };
            let field = ui
                .add(
                    egui::TextEdit::singleline(&mut self.search_input)
                        .id(query_id)
                        .hint_text(match self.search_mode {
                            InputMode::Hex => "e.g. FF 00",
                            InputMode::Mixed => "\"Text\" 00 FF",
                            _ => "Text to find",
                        })
                        .desired_width(150.0)
                        .char_limit(1024),
                )
                .on_hover_text(
                    "Enter / F3 finds the next match. Hold Shift to find the previous match.",
                );
            if field.changed()
                || previous_scope != self.search_scope
                || previous_mode != self.search_mode
            {
                if self.search_match.take().is_some() {
                    self.selected_byte = None;
                }
                self.search_message = None;
            }
            let enabled = !self.search_input.is_empty();
            let next = ui
                .add_enabled(enabled, egui::Button::new("Find next bytes"))
                .clicked();
            let previous = ui
                .add_enabled(enabled, egui::Button::new("Find previous bytes"))
                .clicked();
            let direction = keyboard_search.or_else(|| {
                if previous {
                    Some(Direction::Backward)
                } else {
                    next.then_some(Direction::Forward)
                }
            });
            if let Some(direction) = direction {
                self.search_message = match self.find_bytes(direction) {
                    Ok(true) => {
                        navigated = true;
                        None
                    }
                    Ok(false) => Some("No further byte matches.".into()),
                    Err(error) => Some(error),
                };
            }
        });
        if let Some(message) = &self.search_message {
            ui.label(message);
        }
        if !self.show_all_rows && self.offsets.is_empty() {
            return false;
        }
        ui.horizontal_wrapped(|ui| {
            for step in Step::ALL {
                if ui
                    .add_enabled(
                        self.block_for(step).is_some(),
                        egui::Button::new(step.label()),
                    )
                    .clicked()
                {
                    self.go(step);
                    navigated = true;
                }
            }
        });
        let selected = self.blocks.get(self.selected_block).map(|&start| {
            let end = self
                .blocks
                .get(self.selected_block + 1)
                .copied()
                .unwrap_or(self.offsets.len());
            if self.selected_byte.is_none() {
                ui.small(format!(
                    "Block {} of {} · 0x{:08X}",
                    self.selected_block + 1,
                    self.blocks.len(),
                    self.offsets[start]
                ));
            }
            self.visible_row(start)..self.visible_row(end - 1) + 1
        });
        if let Some((range, sides)) = &self.search_match {
            let side = match sides {
                [true, true] => "both files",
                [true, false] => "first file",
                _ => "second file",
            };
            ui.horizontal_wrapped(|ui| {
                ui.small(format!(
                    "{} bytes at 0x{:08X} · {side}",
                    range.len(),
                    range.start
                ));
                if let Some(bytes) = self.matched_bytes() {
                    ui.menu_button("Copy match", |ui| {
                        for (format, label) in [
                            (ByteFormat::Hex, "Hex bytes"),
                            (ByteFormat::Decimal, "Decimal bytes"),
                        ] {
                            if ui.button(label).clicked() {
                                *copy = Some(byte_text(bytes, format));
                                ui.close();
                            }
                        }
                        let text = std::str::from_utf8(bytes).ok();
                        if ui
                            .add_enabled(text.is_some(), egui::Button::new("UTF-8 text"))
                            .clicked()
                        {
                            *copy = text.map(str::to_owned);
                            ui.close();
                        }
                    });
                }
            });
        } else if let Some(offset) = self.selected_byte {
            ui.small(format!("Byte 0x{offset:08X} ({offset})"));
        }
        let row_count = if self.show_all_rows {
            self.bytes
                .0
                .len()
                .max(self.bytes.1.len())
                .div_ceil(BINARY_ROW_BYTES)
        } else {
            self.offsets.len()
        };
        let row_height = ui
            .text_style_height(&egui::TextStyle::Monospace)
            .max(ui.spacing().interact_size.y);
        let mut scroll = egui::ScrollArea::both()
            .id_salt("binary-diff-rows")
            .max_height((ui.available_height() - 46.0).max(row_height));
        if std::mem::take(&mut self.reveal_block) {
            let start = self.selected_byte.map_or_else(
                || selected.as_ref().map_or(0, |range| range.start),
                |offset| offset / BINARY_ROW_BYTES,
            );
            scroll = scroll
                .vertical_scroll_offset(start as f32 * (row_height + ui.spacing().item_spacing.y));
        }
        scroll.show_rows(ui, row_height, row_count, |ui, rows| {
            for row in rows {
                let offset = if self.show_all_rows {
                    row * BINARY_ROW_BYTES
                } else {
                    self.offsets[row]
                };
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let label = egui::RichText::new(format!("{offset:08X}")).monospace();
                    ui.label(
                        if self.selected_byte.is_none()
                            && selected.as_ref().is_some_and(|range| range.contains(&row))
                        {
                            label.background_color(ui.visuals().selection.bg_fill)
                        } else {
                            label
                        },
                    );
                    for (side, (sign, bytes, color)) in [
                        ("   − ", &self.bytes.0, red),
                        ("   + ", &self.bytes.1, green),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        ui.monospace(sign);
                        for index in offset..offset + BINARY_ROW_BYTES {
                            let byte = bytes.get(index);
                            let text = byte
                                .map_or_else(|| "-- ".to_owned(), |byte| format!("{byte:02X} "));
                            let mut label = egui::RichText::new(text).monospace();
                            if self.bytes.0.get(index) != self.bytes.1.get(index) {
                                label = label.color(color);
                            }
                            if self.byte_selected(index, side) {
                                label = label.background_color(ui.visuals().selection.bg_fill);
                            }
                            ui.label(label);
                        }
                        if self.show_ascii {
                            ui.monospace(" |");
                            for index in offset..offset + BINARY_ROW_BYTES {
                                let mut label = egui::RichText::new(
                                    ascii_byte(bytes.get(index).copied()).to_string(),
                                )
                                .monospace();
                                if self.bytes.0.get(index) != self.bytes.1.get(index) {
                                    label = label.color(color);
                                }
                                if self.byte_selected(index, side) {
                                    label = label.background_color(ui.visuals().selection.bg_fill);
                                }
                                ui.label(label);
                            }
                            ui.monospace("|");
                        }
                    }
                });
            }
        });
        navigated
    }
}

fn ascii_byte(byte: Option<u8>) -> char {
    match byte {
        Some(byte @ b' '..=b'~') => char::from(byte),
        Some(_) => '.',
        None => ' ',
    }
}

/// Re-read the retained operands, independently of current pane selection.
pub(super) fn reload_comparison(state: &mut DiffState) {
    if let Some(previous) = &state.binary {
        state.binary = Some(
            BinaryDiff::load(&state.paths.0, &state.paths.1)
                .map(|binary| binary.with_preferences_from(previous.as_ref().ok())),
        );
        return;
    }
    match load_sources(&state.paths.0, &state.paths.1) {
        Ok(source) => {
            state.source = Some(source);
            state.message = None;
        }
        Err(message) => {
            state.source = None;
            state.message = Some(message);
        }
    }
    refresh_comparison(state);
}

/// Stage the new pair before changing the retained comparison.
fn replace_operand(state: &mut DiffState, first: bool, path: PathBuf) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("Enter an absolute file path.".into());
    }
    let paths = if first {
        (path, state.paths.1.clone())
    } else {
        (state.paths.0.clone(), path)
    };
    if let Some(previous) = &state.binary {
        let binary =
            BinaryDiff::load(&paths.0, &paths.1)?.with_preferences_from(previous.as_ref().ok());
        state.binary = Some(Ok(binary));
        state.source = None;
    } else {
        state.source = Some(load_sources(&paths.0, &paths.1)?);
    }
    state.paths = paths;
    (state.name_a, state.name_b) = side_labels(&state.paths.0, &state.paths.1);
    state.message = None;
    refresh_comparison(state);
    state.keyboard_focused = true;
    Ok(())
}

fn replace_operand_button(
    ui: &mut egui::Ui,
    state: &mut DiffState,
    first: bool,
    dragged: Option<&[PathBuf]>,
) -> Option<Result<(), String>> {
    let button = ui
        .button(if first {
            "Change first file"
        } else {
            "Change second file"
        })
        .on_hover_text("Enter a path or drop one file from the other pane here.");
    if let Some(paths) = dragged
        && button.enabled()
        && button.contains_pointer()
        && !egui::Popup::is_any_open(ui.ctx())
    {
        ui.painter().rect_stroke(
            button.rect.expand(1.0),
            4.0,
            egui::Stroke::new(1.5, ui.visuals().selection.stroke.color),
            egui::StrokeKind::Inside,
        );
        if ui.input(|input| input.pointer.button_released(egui::PointerButton::Primary)) {
            return Some(replace_operand_from_drop(state, first, paths));
        }
    }
    let draft_id = button.id.with("file-path");
    if button.clicked() {
        ui.ctx()
            .data_mut(|data| data.remove::<(String, Option<String>)>(draft_id));
    }
    egui::Popup::menu(&button)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            let (mut path, mut error) = ui.ctx().data(|data| {
                data.get_temp::<(String, Option<String>)>(draft_id)
                    .unwrap_or_default()
            });
            let field = ui.add(
                egui::TextEdit::singleline(&mut path)
                    .hint_text("Absolute file path")
                    .desired_width(280.0),
            );
            if button.clicked() {
                field.request_focus();
            }
            if field.changed() {
                error = None;
            }
            let enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if ui
                .add_enabled(!path.is_empty(), egui::Button::new("Compare"))
                .clicked()
                || (enter && !path.is_empty())
            {
                match replace_operand(state, first, PathBuf::from(&path)) {
                    Ok(()) => {
                        ui.close();
                        return;
                    }
                    Err(message) => error = Some(message),
                }
            }
            if let Some(message) = &error {
                ui.colored_label(ui.visuals().error_fg_color, message);
            }
            ui.ctx()
                .data_mut(|data| data.insert_temp(draft_id, (path, error)));
        });
    None
}

fn replace_operand_from_drop(
    state: &mut DiffState,
    first: bool,
    paths: &[PathBuf],
) -> Result<(), String> {
    let [path] = paths else {
        return Err("Drop one file to replace this side of the comparison.".into());
    };
    replace_operand(state, first, path.clone())
}

/// Reverse the retained comparison without touching the files or panel state.
pub(super) fn swap_sides(state: &mut DiffState) {
    std::mem::swap(&mut state.paths.0, &mut state.paths.1);
    std::mem::swap(&mut state.name_a, &mut state.name_b);
    if let Some((a, b)) = &mut state.source {
        std::mem::swap(a, b);
    }
    if let Some(binary) = &mut state.binary {
        if let Ok(binary) = binary {
            std::mem::swap(&mut binary.bytes.0, &mut binary.bytes.1);
            binary.search_scope = binary.search_scope.swapped();
            if let Some((_, sides)) = &mut binary.search_match {
                sides.swap(0, 1);
            }
        }
        return;
    }
    refresh_comparison(state);
    state.keyboard_focused = true;
}

fn refresh_comparison(state: &mut DiffState) {
    if !state.manual_compare {
        state.applied_options = state.options;
    }
    rebuild_text_comparison(state);
}

fn recompare(state: &mut DiffState) {
    state.applied_options = state.options;
    rebuild_text_comparison(state);
}

/// Rebuild against the retained bounded snapshot, with no filesystem I/O.
fn rebuild_text_comparison(state: &mut DiffState) {
    let lines = match &state.source {
        Some((a, b)) => match if state.applied_options == crate::textdiff::Options::default() {
            crate::textdiff::diff_lines(a, b)
        } else {
            crate::textdiff::diff_lines_with_options(a, b, state.applied_options)
        } {
            Ok(lines) => {
                state.message = None;
                lines
            }
            Err(_) => {
                state.message = Some(
                    "These files contain too many line combinations to compare safely.".into(),
                );
                Vec::new()
            }
        },
        None => Vec::new(),
    };
    let numbers = state.navigation.show_numbers;
    state.navigation = crate::diff_navigation::Navigation::new(&lines);
    state.navigation.show_numbers = numbers;
    let (compact, context) = (state.context_view.compact, state.context_view.context);
    state.context_view = Default::default();
    state.context_view.compact = compact;
    state.context_view.context = context;
    state
        .context_view
        .rebuild(lines.len(), &state.navigation.hunks);
    let (query, case, regex, words) = (
        state.find.query.clone(),
        state.find.case,
        state.find.regex,
        state.find.words,
    );
    state.find = Default::default();
    state.find.query = query;
    state.find.case = case;
    state.find.regex = regex;
    state.find.words = words;
    state.find.refresh(&lines);
    state.find.focused = false;
    state.jump = Default::default();
    state.scroll_offset = egui::Vec2::ZERO;
    state.intraline.rebuild(&lines);
    state.lines = lines;
}

pub(super) fn compare_paths(a: PathBuf, b: PathBuf) -> DiffState {
    let (name_a, name_b) = side_labels(&a, &b);
    let mut state = DiffState {
        intraline: Default::default(),
        source: None,
        binary: None,
        options: Default::default(),
        applied_options: Default::default(),
        manual_compare: false,
        paths: (a, b),
        jump: Default::default(),
        find: Default::default(),
        context_view: Default::default(),
        navigation: Default::default(),
        name_a,
        name_b,
        lines: Vec::new(),
        message: None,
        keyboard_focused: false,
        scroll_offset: egui::Vec2::ZERO,
    };
    reload_comparison(&mut state);
    state
}

impl App {
    pub(crate) fn open_diff(&mut self, ctx: &egui::Context) {
        match self.ws.diff_targets() {
            None => {
                self.toast(
                    ctx,
                    crate::toasts::ToastKind::Info,
                    "Select two files or place a cursor on a file in each pane",
                    false,
                );
            }
            Some((a, b)) => {
                self.ui.tools.replace_on(self.ws.active.other());
                self.ui.tools.diff = Some(compare_paths(a, b));
            }
        }
    }

    pub(crate) fn show_diff_tool(&mut self, ui: &mut egui::Ui) {
        let escape_requested =
            self.take_escape_request(crate::accessibility::EscapeRoute::PaneTool);
        let Some(state) = &mut self.ui.tools.diff else {
            return;
        };
        let t = self.colors;
        let mut close = false;
        let mut copy = None;
        let mut operand_drop = None;
        let mut planned_direction = None;
        let sync_row = self.ui.tools.sync_compare_row;
        let sync = self.ui.tools.sync.as_ref();
        let dragged = self.ws.drag_session();

        ui.vertical(|ui| {
            let mut navigation_ids=Vec::new();
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("- {}  vs  + {}", state.name_a, state.name_b))
                        .size(13.0)
                        .strong()
                        .color(t.text_primary),
                );
                if state.binary.is_none() && state.message.is_none() {
                    let (ins, del) = change_counts(&state.lines);
                    ui.add_space(10.0);
                    ui.label(
                        egui::RichText::new(format!("+{ins}"))
                            .size(11.0)
                            .color(t.accent),
                    );
                    ui.label(
                        egui::RichText::new(format!("-{del}"))
                            .size(11.0)
                            .color(t.accent_red),
                    );
                }
            });
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                let response=ui.button("Reload compared files").on_hover_text("Cmd/Ctrl+R · reread the same two paths");
                #[cfg(any(test,feature="visual-qa"))]
                ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new("diff-reload"),response.rect));
                navigation_ids.push(response.id);
                if response.clicked() {reload_comparison(state);}
                let response=ui.button("Swap compared sides").on_hover_text("Ctrl+U while comparison keyboard navigation is active · reverse - / + using the loaded text; Reload follows the reversed paths");
                #[cfg(any(test,feature="visual-qa"))]
                ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new("diff-swap"),response.rect));
                navigation_ids.push(response.id);
                if response.clicked() {swap_sides(state);}
                for first in [true, false] {
                    let paths = dragged.as_ref().filter(|_| operand_drop.is_none()).map(|drag| drag.entries);
                    if let Some(result) = replace_operand_button(ui, state, first, paths) {
                        operand_drop = Some(result);
                    }
                }
                let mut binary = state.binary.is_some();
                if ui.checkbox(&mut binary, "Binary comparison").changed() {
                    if binary {
                        state.binary = Some(BinaryDiff::load(&state.paths.0, &state.paths.1));
                        state.keyboard_focused = true;
                        state.find.focused = false;
                    } else {
                        state.binary = None;
                        reload_comparison(state);
                    }
                }
            });
            if let Some(binary) = &mut state.binary {
                match binary {
                    Ok(binary) => {
                        state.keyboard_focused |= binary.show(ui, t.accent_red, t.accent, &mut copy);
                    }
                    Err(message) => { ui.label(message.as_str()); }
                }
            } else {
            ui.horizontal_wrapped(|ui| {
                let spaces=ui.add_enabled(state.source.is_some() && !state.options.all_spaces,egui::Checkbox::new(&mut state.options.space_changes,"Ignore space changes"))
                    .on_hover_text("Compare each run of ASCII spaces/tabs as one space; keep absent spaces and line endings distinct");
                let all=ui.add_enabled(state.source.is_some(),egui::Checkbox::new(&mut state.options.all_spaces,"Ignore all spaces"))
                    .on_hover_text("Ignore ASCII spaces and tabs, including their absence; preserve line boundaries, endings and original display text. Overrides Ignore space changes while enabled.");
                let tabs=ui.add_enabled(state.source.is_some() && !state.options.all_spaces && !state.options.space_changes,egui::Checkbox::new(&mut state.options.expand_tabs,"Expand tabs for comparison"))
                    .on_hover_text("Compare tabs as spaces up to the next 8-character tab stop. Columns count Unicode characters, not screen width. Other spacing remains significant; space-ignore modes override this setting.");
                let endings=ui.add_enabled(state.source.is_some(),egui::Checkbox::new(&mut state.options.ignore_crlf,"Ignore CRLF/LF differences"))
                    .on_hover_text("Compare CRLF and LF line endings as equal; keep missing final newlines and CR characters inside text distinct. Does not modify files.");
                let case=ui.add_enabled(state.source.is_some(),egui::Checkbox::new(&mut state.options.ignore_case,"Ignore case"))
                    .on_hover_text("Compare Unicode lowercase text; keep original text for display");
                #[cfg(any(test,feature="visual-qa"))]
                ui.ctx().data_mut(|d| {d.insert_temp(egui::Id::new("diff-expand-tabs"),tabs.rect);d.insert_temp(egui::Id::new("diff-ignore-crlf"),endings.rect);d.insert_temp(egui::Id::new("diff-ignore-all-spaces"),all.rect);d.insert_temp(egui::Id::new("diff-ignore-spaces"),spaces.rect);d.insert_temp(egui::Id::new("diff-ignore-case"),case.rect);});
                #[cfg(feature="visual-qa")]
                if ui.input(|i|i.pointer.any_pressed() || i.pointer.any_released()) {
                    log::info!("Tab checkbox input: pressed={} released={} clicked={} changed={} enabled={} value={}",ui.input(|i|i.pointer.any_pressed()),ui.input(|i|i.pointer.any_released()),tabs.clicked(),tabs.changed(),tabs.enabled(),state.options.expand_tabs);
                }
                navigation_ids.extend([spaces.id,all.id,tabs.id,endings.id,case.id]);
            let response=ui.checkbox(&mut state.intraline.enabled,"Highlight changes within lines")
                .on_hover_text("Original character differences within ordinally paired changed lines; unpaired lines are highlighted in full");
            navigation_ids.push(response.id);
            #[cfg(any(test,feature="visual-qa"))]
            ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new("diff-intraline"),response.rect));
            if response.changed() {state.intraline.rebuild(&state.lines);state.keyboard_focused=true;}
            });
            ui.horizontal_wrapped(|ui| {
                let trailing=ui.add_enabled(state.source.is_some() && !state.options.all_spaces,egui::Checkbox::new(&mut state.options.trailing_spaces,"Ignore trailing spaces"))
                    .on_hover_text("Ignore ASCII spaces/tabs only at line ends. Leading/interior spaces, line endings and original display text remain significant. Combines with other comparison options.");
                navigation_ids.push(trailing.id);
                #[cfg(any(test,feature="visual-qa"))]
                ui.ctx().data_mut(|d|d.insert_temp(egui::Id::new("diff-ignore-trailing-spaces"),trailing.rect));
                let mut auto_compare = !state.manual_compare;
                let auto = ui.checkbox(&mut auto_compare, "Auto compare")
                    .on_hover_text("Recalculate immediately when comparison options change.");
                navigation_ids.push(auto.id);
                state.manual_compare = !auto_compare;
                let pending = state.options != state.applied_options;
                if state.manual_compare {
                    let apply = ui.add_enabled(pending && state.source.is_some(), egui::Button::new("Apply comparison options"));
                    navigation_ids.push(apply.id);
                    if apply.clicked() { recompare(state); state.keyboard_focused=true; }
                } else if pending && state.source.is_some() {
                    recompare(state);
                    state.keyboard_focused=true;
                }
            });
            if state.options != state.applied_options {
                ui.small("Unapplied options · showing the previous comparison settings");
            }
            if state.intraline.enabled && state.intraline.simplified_pairs>0 {
                ui.small(format!("{} line pairs use a simplified changed span (highlight limit)",state.intraline.simplified_pairs));
            }
            if state.applied_options != crate::textdiff::Options::default() {
                ui.small("Comparison options active · shared rows show the - file's original text");
            }

            if let Some(msg) = &state.message {
                ui.label(egui::RichText::new(msg).size(12.0).color(t.text_muted));
            } else if files_identical(&state.lines) {
                ui.label(
                    egui::RichText::new(if state.applied_options == crate::textdiff::Options::default() { "The files are identical." } else { "No differences under the selected comparison options." })
                        .size(12.0)
                        .color(t.text_muted),
                );
            } else {
                ui.horizontal_wrapped(|ui| {
                    for step in crate::diff_navigation::Step::ALL {
                        let response=ui.add_enabled(state.navigation.enabled(step),egui::Button::new(step.label()));
                        navigation_ids.push(response.id);
                        #[cfg(any(test,feature="visual-qa"))]
                        ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new(("diff-hunk",step.key())),response.rect));
                        if response.clicked() {state.navigation.go(step);state.find.focused=false;state.jump.selected=None;state.keyboard_focused=true;}
                    }
                });
                let (changed,ids)=state.context_view.toolbar(ui,state.lines.len(),&state.navigation.hunks);navigation_ids.extend(ids);
                if changed {state.navigation.reveal_current();state.find.focused=false;state.jump.selected=None;}
                let response=ui.checkbox(&mut state.navigation.show_numbers,"Source line numbers (- / +)");
                navigation_ids.push(response.id);
                #[cfg(any(test,feature="visual-qa"))]
                ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new("diff-line-numbers"),response.rect));
                ui.small(state.navigation.position_label());
                let (found,ids)=state.find.toolbar(ui,&state.lines);navigation_ids.extend(ids);
                if let Some(row)=found {state.context_view.reveal(row,&state.navigation.hunks);state.jump.selected=None;}
                let (jumped,ids)=state.jump.toolbar(ui,&state.navigation.source_numbers);navigation_ids.extend(ids);
                if let Some(row)=jumped {state.context_view.reveal(row,&state.navigation.hunks);state.find.focused=false;}
                let active=state.navigation.selected().map(|h|h.rows.clone());let reveal=state.navigation.take_reveal();
                let active=if state.find.focused {state.find.selected().map(|row|row..row+1)}else{active};
                let active=state.jump.selected.map(|row|row..row+1).or(active);
                let reveal=jumped.or(found).or(reveal);
                let rendered=render_diff_view(ui,&state.lines,&t,state.scroll_offset,active,reveal,(&state.context_view,state.navigation.show_numbers.then_some(&state.navigation),state.intraline.enabled.then_some(&state.intraline)));
                #[cfg(any(test,feature="visual-qa"))]
                ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new("diff-visible-rows"),rendered.visible.clone()));
                let _=(rendered.laid_out,&rendered.visible);
                navigation_ids.extend(rendered.control_ids);
                state.scroll_offset=rendered.offset;
                if let Some(range)=rendered.expanded {state.context_view.expand(range,&state.navigation.hunks);state.keyboard_focused=true;ui.ctx().request_repaint();}

            }

            }
            ui.ctx().data_mut(|data|data.insert_temp(egui::Id::new("diff-navigation-widget-ids"),navigation_ids));
            if state.binary.is_some() && state.keyboard_focused {
                ui.small("Alt+Up/Down · previous/next difference · Alt+Home/End · first/last");
            }
            if state.binary.is_none() && state.keyboard_focused {
                ui.label(
                    egui::RichText::new("Keyboard active · Ctrl+U swap · Cmd/Ctrl+F or F7 find · F3 / Shift+F3 matches · Alt+Up/Down differences · Alt+Home/End first/last · Tab or Esc returns to files")
                        .size(11.0)
                        .color(t.accent),
                );
            }

            ui.add_space(10.0);
            if let Some((sync, index)) = sync.zip(sync_row) {
                if let Some(row) = super::sync_dialog::compared_row(sync, index, &state.paths) {
                    ui.horizontal_wrapped(|ui| {
                        use crate::sync::SyncDirection;
                        for (direction, label) in [
                            (SyncDirection::ToLeft, "Plan copy to left"),
                            (SyncDirection::Skip, "Skip in plan"),
                            (SyncDirection::ToRight, "Plan copy to right"),
                        ] {
                            let response = ui.add_enabled(
                                row.allows_under(direction, sync.policy),
                                egui::Button::selectable(row.direction == direction, label),
                            ).on_hover_text("Update the plan and return to synchronization review.");
                            if response.clicked() {
                                planned_direction = Some((index, state.paths.clone(), direction));
                            }
                        }
                    });
                }
            }
            ui.horizontal(|ui| {
                if ui
                    .add(super::dialog_button(
                        t,
                        super::ButtonRole::Secondary,
                        egui::RichText::new("Close").size(13.0),
                    ))
                    .clicked()
                    || escape_requested
                {
                    close = true;
                }
            });
        });

        if let Some((index, paths, direction)) = planned_direction
            && let Some(sync) = self.ui.tools.sync.as_mut()
        {
            close |= super::sync_dialog::set_compared_direction(sync, index, &paths, direction);
        }
        if close {
            self.ui.tools.diff = None;
            self.ui.tools.sync_compare_row = None;
        }
        if let Some(result) = operand_drop {
            self.ws.cancel_drag();
            if let Err(message) = result {
                self.toast(ui.ctx(), crate::toasts::ToastKind::Error, &message, false);
            }
        }
        if let Some(text) = copy {
            self.write_clipboard(&text, "binary comparison match", ui.ctx());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ReadError, files_identical, read_error_message, read_text, render_diff_lines, side_labels,
    };
    use std::path::Path;

    fn retained_pair(a: std::path::PathBuf, b: std::path::PathBuf) -> super::DiffState {
        super::DiffState {
            intraline: Default::default(),
            source: None,
            binary: None,
            options: Default::default(),
            applied_options: Default::default(),
            manual_compare: false,
            paths: (a, b),
            jump: Default::default(),
            find: Default::default(),
            context_view: Default::default(),
            navigation: Default::default(),
            name_a: "a".into(),
            name_b: "b".into(),
            lines: vec![],
            message: None,
            keyboard_focused: true,
            scroll_offset: egui::Vec2::ZERO,
        }
    }
    #[test]
    fn manual_comparison_retains_applied_options_until_explicitly_applied() {
        let dir = crate::testutil::TempDir::new();
        let a = dir.file("a", "Hello \n");
        let b = dir.file("b", "hello\n");
        let mut state = retained_pair(a, b);
        super::reload_comparison(&mut state);
        state.manual_compare = true;
        state.options.ignore_case = true;
        state.options.trailing_spaces = true;
        assert!(!files_identical(&state.lines));

        super::swap_sides(&mut state);
        super::reload_comparison(&mut state);
        assert!(!files_identical(&state.lines));
        assert_ne!(state.options, state.applied_options);

        super::recompare(&mut state);
        assert!(files_identical(&state.lines));
        assert_eq!(state.options, state.applied_options);
        state.options.ignore_case = false;
        state.manual_compare = false;
        super::refresh_comparison(&mut state);
        assert!(!files_identical(&state.lines));
    }

    #[test]
    fn replacing_an_operand_keeps_the_pair_on_error_and_respects_the_active_mode() {
        let dir = crate::testutil::TempDir::new();
        let a = dir.file("old.txt", "before");
        let b = dir.file("other.txt", "after");
        let replacement = dir.file("new file.txt", "after");
        let mut state = retained_pair(a.clone(), b.clone());
        super::reload_comparison(&mut state);
        assert!(super::replace_operand(&mut state, true, dir.path().join("missing")).is_err());
        assert_eq!(state.paths, (a, b.clone()));
        assert!(!files_identical(&state.lines));

        assert!(
            super::replace_operand_from_drop(&mut state, true, &[replacement.clone(), b.clone()])
                .is_err()
        );
        assert!(
            super::replace_operand_from_drop(&mut state, true, &[dir.path().to_path_buf()])
                .is_err()
        );
        super::replace_operand_from_drop(&mut state, true, std::slice::from_ref(&replacement))
            .unwrap();
        assert_eq!(state.paths, (replacement.clone(), b.clone()));
        assert_eq!(state.name_a, "new file.txt");
        assert!(files_identical(&state.lines));

        let mut binary = super::BinaryDiff::load(&replacement, &b).unwrap();
        binary.show_ascii = true;
        state.binary = Some(Ok(binary));
        let raw = dir.file("raw.bin", "");
        std::fs::write(&raw, [0xff, 0]).unwrap();
        super::replace_operand(&mut state, false, raw.clone()).unwrap();
        assert_eq!(state.paths, (replacement, raw));
        let binary = state.binary.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(binary.bytes.1, [0xff, 0]);
        assert!(binary.show_ascii);
    }

    #[test]
    fn binary_match_copy_uses_the_matching_operand_without_surrounding_bytes() {
        use crate::hex_search::Direction;
        let mut diff = super::BinaryDiff::new(vec![1, 2, 3, 4], vec![1, 0xff, 0x00, 4]);
        assert!(diff.matched_bytes().is_none());
        diff.search_input = "FF 00".into();
        assert_eq!(diff.find_bytes(Direction::Forward), Ok(true));
        let bytes = diff.matched_bytes().unwrap();
        assert_eq!(super::byte_text(bytes, super::ByteFormat::Hex), "FF 00");
        assert_eq!(
            super::byte_text(bytes, super::ByteFormat::Decimal),
            "255 000"
        );
        assert!(std::str::from_utf8(bytes).is_err());
        diff.go_to_offset().unwrap_err();
        assert_eq!(diff.matched_bytes(), Some(&[0xff, 0x00][..]));
        diff.go(crate::diff_navigation::Step::First);
        assert!(diff.matched_bytes().is_none());
    }

    #[test]
    fn binary_search_encodes_text_before_comparing_bytes() {
        use crate::hex_search::{Direction, InputMode};
        let mut diff = super::BinaryDiff::new(
            vec![0, 0x16, 0x04, 0, 0x04, 0x16],
            vec![0, 0xc6, 0, 0xe9, b'A', 0, 0xff],
        );
        for (mode, query, range, sides) in [
            (InputMode::Utf16Le, "Ж", 1..3, [true, false]),
            (InputMode::Utf16Be, "Ж", 4..6, [true, false]),
            (InputMode::Windows1251, "Ж", 1..2, [false, true]),
            (InputMode::Windows1252, "é", 3..4, [false, true]),
            (InputMode::Mixed, "\"A\" 00 FF", 4..7, [false, true]),
        ] {
            diff.search_match = None;
            diff.search_input = query.into();
            diff.search_mode = mode;
            assert_eq!(diff.find_bytes(Direction::Forward), Ok(true));
            assert_eq!(diff.search_match, Some((range, sides)));
        }
        diff.search_mode = InputMode::Windows1252;
        diff.search_input = "Ж".into();
        assert!(diff.find_bytes(Direction::Forward).is_err());
    }

    #[test]
    fn binary_search_limits_utf8_matches_to_the_chosen_file() {
        use crate::hex_search::{Direction, InputMode};
        let mut diff =
            super::BinaryDiff::new("ёж".as_bytes().to_vec(), "xёжёж".as_bytes().to_vec());
        diff.search_input = "ёж".into();
        diff.search_mode = InputMode::Utf8;
        diff.search_scope = super::BinarySearchScope::Second;
        assert_eq!(diff.find_bytes(Direction::Forward), Ok(true));
        assert_eq!(diff.search_match, Some((1..5, [false, true])));
        assert_eq!(diff.find_bytes(Direction::Forward), Ok(true));
        assert_eq!(diff.search_match, Some((5..9, [false, true])));
        assert_eq!(diff.find_bytes(Direction::Backward), Ok(true));
        assert_eq!(diff.search_match, Some((1..5, [false, true])));
        assert_eq!(diff.find_bytes(Direction::Backward), Ok(false));
        diff.search_match = None;
        diff.search_scope = diff.search_scope.swapped();
        assert_eq!(diff.find_bytes(Direction::Forward), Ok(true));
        assert_eq!(diff.search_match, Some((0..4, [true, false])));
    }

    #[test]
    fn binary_search_orders_offsets_across_both_sides_and_keeps_overlaps() {
        use crate::hex_search::Direction;
        let mut diff = super::BinaryDiff::new(vec![0, 0xaa, 0xaa, 0xaa], vec![0, 0, 0xaa, 0xaa]);
        diff.search_input = "AA aa".into();
        assert_eq!(diff.find_bytes(Direction::Forward), Ok(true));
        assert_eq!(diff.search_match, Some((1..3, [true, false])));
        assert!(!diff.byte_selected(1, 1));
        assert_eq!(diff.find_bytes(Direction::Backward), Ok(false));
        assert_eq!(diff.find_bytes(Direction::Forward), Ok(true));
        assert_eq!(diff.search_match, Some((2..4, [true, true])));
        assert_eq!(diff.find_bytes(Direction::Forward), Ok(false));
        assert_eq!(diff.find_bytes(Direction::Backward), Ok(true));
        assert_eq!(diff.search_match, Some((1..3, [true, false])));
    }

    #[test]
    fn binary_offset_accepts_hex_and_unchanged_bytes_and_rejects_eof() {
        let mut diff = super::BinaryDiff::new(vec![0; 16], vec![0; 20]);
        diff.offset_input = "0x0B".into();
        assert_eq!(diff.go_to_offset(), Ok(()));
        assert_eq!(diff.selected_byte, Some(11));
        assert!(diff.show_all_rows && diff.reveal_block);

        diff.offset_input = "19".into();
        assert_eq!(diff.go_to_offset(), Ok(()));
        assert_eq!(diff.selected_byte, Some(19));
        diff.offset_input = "20".into();
        assert!(diff.go_to_offset().is_err());
        assert_eq!(diff.selected_byte, Some(19));
        diff.go(crate::diff_navigation::Step::First);
        assert_eq!(diff.selected_byte, None);
    }

    #[test]
    fn binary_navigation_groups_adjacent_rows_and_stops_at_the_ends() {
        use crate::diff_navigation::Step;
        let before = vec![0; 48];
        let mut after = before.clone();
        for index in [0, 15, 25, 47] {
            after[index] = 1;
        }
        let mut diff = super::BinaryDiff::new(before, after);
        assert_eq!(diff.offsets, [0, 8, 24, 40]);
        assert_eq!(diff.blocks, [0, 2, 3]);
        assert_eq!(diff.block_for(Step::Previous), None);
        diff.go(Step::Next);
        assert_eq!(diff.offsets[diff.blocks[diff.selected_block]], 24);
        diff.go(Step::Last);
        assert_eq!(diff.offsets[diff.blocks[diff.selected_block]], 40);
        assert_eq!(diff.block_for(Step::Next), None);
        diff.go(Step::Previous);
        assert_eq!(diff.selected_block, 1);
        diff.go(Step::First);
        assert_eq!(diff.selected_block, 0);
        assert!(diff.reveal_block);
        assert_eq!(diff.visible_row(2), 2);
        diff.show_all_rows = true;
        assert_eq!(diff.visible_row(2), 3);
        assert_eq!(diff.visible_row(3), 5);
        assert_eq!(
            [
                Some(b'A'),
                Some(b' '),
                Some(b'~'),
                Some(0),
                Some(0xff),
                None
            ]
            .map(super::ascii_byte),
            ['A', ' ', '~', '.', '.', ' ']
        );
    }

    #[test]
    fn binary_comparison_keeps_offsets_and_reloads_the_swapped_pair() {
        let dir = crate::testutil::TempDir::new();
        let a = dir.file("a", "");
        let b = dir.file("b", "");
        std::fs::write(&a, [0xff, 1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        std::fs::write(&b, [0xff, 1, 2, 3, 4, 5, 6, 7, 9, 10]).unwrap();
        let mut state = retained_pair(a.clone(), b.clone());
        super::reload_comparison(&mut state);
        assert!(
            state
                .message
                .as_ref()
                .unwrap()
                .contains("Binary comparison")
        );

        state.binary = Some(super::BinaryDiff::load(&a, &b));
        let report = state.binary.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(report.offsets, [8]);
        assert_eq!(report.changed_bytes, 2);

        std::fs::write(&b, [0xff, 1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        super::swap_sides(&mut state);
        assert_eq!(state.paths, (b, a));
        assert_eq!(
            state.binary.as_ref().unwrap().as_ref().unwrap().bytes.0[8],
            9
        );
        super::reload_comparison(&mut state);
        let report = state.binary.as_ref().unwrap().as_ref().unwrap();
        assert!(report.offsets.is_empty());
        assert_eq!(report.changed_bytes, 0);
    }

    #[test]
    fn expand_tabs_recomputes_retained_text_and_survives_reload_swap() {
        let dir = crate::testutil::TempDir::new();
        let a = dir.file("a", "x\tz\n");
        let b = dir.file("b", "x       z\n");
        let mut state = retained_pair(a.clone(), b.clone());
        super::reload_comparison(&mut state);
        assert_eq!(crate::textdiff::change_counts(&state.lines), (1, 1));
        state.options.expand_tabs = true;
        super::recompare(&mut state);
        assert_eq!(crate::textdiff::change_counts(&state.lines), (0, 0));
        assert_eq!(state.lines[0].text, "x\tz");
        super::swap_sides(&mut state);
        super::reload_comparison(&mut state);
        assert!(state.options.expand_tabs);
        assert_eq!(state.lines[0].text, "x       z");
        std::fs::remove_file(a).unwrap();
        std::fs::remove_file(b).unwrap();
        state.options.expand_tabs = false;
        super::recompare(&mut state);
        assert!(state.message.is_none());
        assert_eq!(crate::textdiff::change_counts(&state.lines), (1, 1));
    }

    #[test]
    fn ignore_crlf_rebuilds_retained_rows_coordinates_and_survives_reload_swap() {
        let dir = crate::testutil::TempDir::new();
        let a = dir.file("a", "head\r\nold\r\nend\r\n");
        let b = dir.file("b", "head\nnew\nend\n");
        let mut state = retained_pair(a.clone(), b.clone());
        super::reload_comparison(&mut state);
        assert_eq!(crate::textdiff::change_counts(&state.lines), (3, 3));
        state.options.ignore_crlf = true;
        state.intraline.enabled = true;
        state.navigation.show_numbers = true;
        super::recompare(&mut state);
        assert_eq!(crate::textdiff::change_counts(&state.lines), (1, 1));
        assert_eq!(state.navigation.hunks.len(), 1);
        assert_eq!(state.navigation.hunks[0].left_start, 2);
        assert_eq!(state.navigation.hunks[0].right_start, 2);
        super::swap_sides(&mut state);
        super::reload_comparison(&mut state);
        assert!(
            state.options.ignore_crlf && state.navigation.show_numbers && state.intraline.enabled
        );
        assert_eq!(crate::textdiff::change_counts(&state.lines), (1, 1));
        std::fs::remove_file(a).unwrap();
        std::fs::remove_file(b).unwrap();
        state.options.ignore_crlf = false;
        super::recompare(&mut state);
        assert!(state.message.is_none());
        assert_eq!(crate::textdiff::change_counts(&state.lines), (3, 3));
    }

    #[test]
    fn trailing_spaces_recompare_swap_reload_preserve_original_owners() {
        let dir = crate::testutil::TempDir::new();
        let a = dir.file("a", "row \t\n");
        let b = dir.file("b", "row\n");
        let mut state = retained_pair(a.clone(), b.clone());
        super::reload_comparison(&mut state);
        assert_eq!(crate::textdiff::change_counts(&state.lines), (1, 1));
        state.options.trailing_spaces = true;
        super::recompare(&mut state);
        assert_eq!(crate::textdiff::change_counts(&state.lines), (0, 0));
        assert_eq!(state.lines[0].text, "row \t");
        super::swap_sides(&mut state);
        assert!(state.options.trailing_spaces);
        assert_eq!(state.lines[0].text, "row");
        std::fs::write(&a, " row\n").unwrap();
        super::recompare(&mut state);
        assert_eq!(crate::textdiff::change_counts(&state.lines), (0, 0));
        super::reload_comparison(&mut state);
        assert!(state.options.trailing_spaces);
        assert_eq!(crate::textdiff::change_counts(&state.lines), (1, 1));
    }

    #[test]
    fn all_spaces_rebuilds_retained_sources_and_survives_swap_reload() {
        let dir = crate::testutil::TempDir::new();
        let a = dir.file("a", " a + b\n");
        let b = dir.file("b", "a+b\n");
        let mut state = retained_pair(a.clone(), b.clone());
        super::reload_comparison(&mut state);
        assert_eq!(crate::textdiff::change_counts(&state.lines), (1, 1));
        state.options.all_spaces = true;
        state.navigation.show_numbers = true;
        state.intraline.enabled = true;
        state.find.query = "a".into();
        super::recompare(&mut state);
        assert_eq!(crate::textdiff::change_counts(&state.lines), (0, 0));
        assert!(state.navigation.hunks.is_empty() && state.intraline.rows.is_empty());
        super::swap_sides(&mut state);
        assert!(
            state.options.all_spaces && state.navigation.show_numbers && state.intraline.enabled
        );
        assert_eq!(state.lines[0].text, "a+b");
        std::fs::write(&b, "a-b\n").unwrap();
        super::recompare(&mut state);
        assert_eq!(crate::textdiff::change_counts(&state.lines), (0, 0));
        super::reload_comparison(&mut state);
        assert!(state.options.all_spaces);
        assert_eq!(crate::textdiff::change_counts(&state.lines), (1, 1));
        std::fs::remove_file(a).unwrap();
        std::fs::remove_file(b).unwrap();
        state.options.all_spaces = false;
        super::recompare(&mut state);
        assert!(state.message.is_none());
    }

    #[test]
    fn swap_rebuilds_direction_from_retained_sources_and_preserves_view_policies() {
        let dir = crate::testutil::TempDir::new();
        let a = dir.file(
            "minus/report.txt",
            "HEAD  a\r\nsame\nleft one\nleft two\nend",
        );
        let b = dir.file("plus/report.txt", "head a\r\nsame\nright\nend\n");
        let mut state = retained_pair(a.clone(), b.clone());
        (state.name_a, state.name_b) = side_labels(&a, &b);
        state.options = crate::textdiff::Options {
            trailing_spaces: false,
            space_changes: true,
            all_spaces: false,
            expand_tabs: false,
            ignore_crlf: false,
            ignore_case: true,
        };
        state.intraline.enabled = true;
        state.navigation.show_numbers = true;
        state.context_view.compact = true;
        state.context_view.context = 0;
        state.find.query = "left|right".into();
        state.find.regex = true;
        super::reload_comparison(&mut state);
        let source = state.source.clone().unwrap();
        let lines = state.lines.clone();
        let labels = (state.name_a.clone(), state.name_b.clone());
        let numbers = state.navigation.source_numbers.clone();
        assert_eq!(crate::textdiff::change_counts(&lines), (2, 3));
        std::fs::remove_file(&a).unwrap();
        std::fs::remove_file(&b).unwrap();
        state.scroll_offset = egui::vec2(20., 300.);
        state.jump.query = "7".into();
        state.jump.selected = Some(7);
        state.find.pending_reveal = Some(7);
        super::swap_sides(&mut state);
        assert_eq!(state.paths, (b.clone(), a.clone()));
        assert_eq!((&state.name_a, &state.name_b), (&labels.1, &labels.0));
        assert_eq!(state.source, Some((source.1.clone(), source.0.clone())));
        assert_eq!(
            state.lines,
            crate::textdiff::diff_lines_with_options(&source.1, &source.0, state.options).unwrap()
        );
        assert_eq!(crate::textdiff::change_counts(&state.lines), (3, 2));
        assert_eq!(state.lines[0].text, "head a");
        assert!(
            state.message.is_none() && state.intraline.enabled && !state.intraline.rows.is_empty()
        );
        assert!(
            state.navigation.show_numbers && state.context_view.compact && state.keyboard_focused
        );
        assert_eq!(state.context_view.context, 0);
        assert_eq!(state.find.query, "left|right");
        assert!(state.find.regex && !state.find.focused && state.find.pending_reveal.is_none());
        let expected: Vec<_> = state
            .lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.text.contains("left") || l.text.contains("right"))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(state.find.rows, expected);
        assert_eq!(state.jump.selected, None);
        assert!(state.jump.query.is_empty());
        assert_eq!(state.scroll_offset, egui::Vec2::ZERO);
        super::swap_sides(&mut state);
        assert_eq!(state.paths, (a.clone(), b.clone()));
        assert_eq!(state.source, Some(source.clone()));
        assert_eq!(state.lines, lines);
        assert_eq!(state.navigation.source_numbers, numbers);
        assert_eq!((state.name_a.clone(), state.name_b.clone()), labels);
        super::swap_sides(&mut state);
        std::fs::write(&a, "new minus\n").unwrap();
        std::fs::write(&b, "new plus\n").unwrap();
        super::reload_comparison(&mut state);
        assert_eq!(
            state.source,
            Some(("new plus\n".into(), "new minus\n".into()))
        );
        assert_eq!(state.paths, (b, a));
    }

    #[test]
    fn swap_keeps_failed_read_diagnostic_and_reload_recovers_in_reversed_order() {
        let dir = crate::testutil::TempDir::new();
        let a = dir.path().join("gone-a");
        let b = dir.file("b", "same\n");
        let mut state = retained_pair(a.clone(), b.clone());
        super::reload_comparison(&mut state);
        let message = state.message.clone().unwrap();
        super::swap_sides(&mut state);
        assert_eq!(state.paths, (b.clone(), a.clone()));
        assert_eq!(state.message.as_deref(), Some(message.as_str()));
        assert!(state.source.is_none() && state.lines.is_empty());
        std::fs::write(&a, "same\n").unwrap();
        super::reload_comparison(&mut state);
        assert!(state.message.is_none() && super::files_identical(&state.lines));
        super::swap_sides(&mut state);
        assert_eq!(state.paths, (a, b));
        assert!(super::files_identical(&state.lines));
    }

    #[test]
    fn intraline_layout_keeps_exact_text_and_rebuilds_when_comparison_is_replaced() {
        let dir = crate::testutil::TempDir::new();
        let mut state = retained_pair(dir.path().join("a"), dir.path().join("b"));
        state.source = Some(("pre old 12 tail\n".into(), "pre new 13 tail\n".into()));
        state.intraline.enabled = true;
        super::recompare(&mut state);
        assert_eq!(state.intraline.rows[&0], vec![4..7, 9..10]);
        let job = super::intraline_job(
            "-",
            &state.lines[0].text,
            &state.intraline.rows[&0],
            egui::FontId::monospace(12.0),
            egui::Color32::RED,
            egui::Color32::TRANSPARENT,
        );
        assert_eq!(job.text, "- pre old 12 tail");
        let marked: String = job
            .sections
            .iter()
            .filter(|s| s.format.underline.width > 0.0)
            .map(|s| &job.text[s.byte_range.start.0..s.byte_range.end.0])
            .collect();
        assert_eq!(marked, "old2");
        state.source = Some(("SAME\n".into(), "same\n".into()));
        state.options.ignore_case = true;
        super::recompare(&mut state);
        assert!(state.intraline.enabled && state.intraline.rows.is_empty());
        state.options.ignore_case = false;
        super::recompare(&mut state);
        assert_eq!(state.intraline.rows.len(), 2);
        super::reload_comparison(&mut state);
        assert!(
            state.message.is_some() && state.intraline.enabled && state.intraline.rows.is_empty()
        );
    }

    #[test]
    fn options_rebuild_cached_sources_after_files_disappear_and_reload_preserves_policy() {
        let dir = crate::testutil::TempDir::new();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        let ta = "alpha  beta\nSAME\nkept\nold\nend\n";
        let tb = "alpha beta\nsame\nkept\nnew\nend\n";
        std::fs::write(&a, ta).unwrap();
        std::fs::write(&b, tb).unwrap();
        let mut state = retained_pair(a.clone(), b.clone());
        state.navigation.show_numbers = true;
        state.context_view.compact = true;
        state.context_view.context = 0;
        state.find.query = "old".into();
        super::reload_comparison(&mut state);
        assert_eq!(crate::textdiff::change_counts(&state.lines), (3, 3));
        std::fs::remove_file(&a).unwrap();
        std::fs::remove_file(&b).unwrap();
        state.jump.selected = Some(7);
        state.scroll_offset = egui::vec2(7.0, 300.0);
        state.options = crate::textdiff::Options {
            trailing_spaces: false,
            space_changes: true,
            all_spaces: false,
            expand_tabs: false,
            ignore_crlf: false,
            ignore_case: true,
        };
        super::recompare(&mut state);
        assert!(state.message.is_none());
        assert_eq!(crate::textdiff::change_counts(&state.lines), (1, 1));
        assert_eq!(state.navigation.hunks.len(), 1);
        assert_eq!(state.navigation.hunks[0].left_start, 4);
        assert_eq!(state.find.rows, [3]);
        assert_eq!(state.jump.selected, None);
        assert_eq!(state.scroll_offset, egui::Vec2::ZERO);
        assert!(state.navigation.show_numbers && state.context_view.compact);
        assert_eq!(state.context_view.context, 0);
        assert_eq!(
            state.source.as_ref().unwrap(),
            &(ta.to_owned(), tb.to_owned())
        );
        state.options = Default::default();
        super::recompare(&mut state);
        assert_eq!(crate::textdiff::change_counts(&state.lines), (3, 3));
        state.options.ignore_case = true;
        super::reload_comparison(&mut state);
        assert!(state.source.is_none() && state.lines.is_empty() && state.message.is_some());
        assert!(state.navigation.hunks.is_empty() && state.find.rows.is_empty());
        assert!(state.options.ignore_case);
        std::fs::write(&a, "NEW\n").unwrap();
        std::fs::write(&b, "new\n").unwrap();
        super::reload_comparison(&mut state);
        assert!(state.source.is_some() && state.message.is_none());
        assert!(super::files_identical(&state.lines));
    }

    #[test]
    fn options_can_recover_matrix_limit_from_retained_sources_without_reloading() {
        let mut state = retained_pair("unread-a".into(), "unread-b".into());
        state.source = Some((
            (0..3000).map(|i| format!("row {i} A\n")).collect(),
            (0..3000).map(|i| format!("row {i} a\n")).collect(),
        ));
        super::recompare(&mut state);
        assert!(state.message.is_some() && state.lines.is_empty());
        state.options.ignore_case = true;
        super::recompare(&mut state);
        assert!(state.message.is_none() && super::files_identical(&state.lines));
        state.options.ignore_case = false;
        super::recompare(&mut state);
        assert!(state.message.is_some() && state.lines.is_empty());
    }

    #[test]
    fn reload_uses_retained_paths_and_rebuilds_all_coordinates_search_and_context() {
        let dir = crate::testutil::TempDir::new();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::write(&a, "a\nold\ntail\n").unwrap();
        std::fs::write(&b, "a\nnew\ntail\n").unwrap();
        let mut state = retained_pair(a.clone(), b.clone());
        state.navigation.show_numbers = true;
        state.context_view.compact = true;
        state.context_view.context = 0;
        state.find.query = "tail".into();
        state.find.case = true;
        super::reload_comparison(&mut state);
        assert_eq!(state.find.rows, [3]);
        assert!(state.context_view.hidden > 0);
        assert!(state.context_view.reveal(3, &state.navigation.hunks));
        state.jump.selected = Some(3);
        state.scroll_offset = egui::vec2(30.0, 200.0);
        std::fs::write(&a, "tail\nleft\n").unwrap();
        std::fs::write(&b, "tail\nright\nextra\n").unwrap();
        super::reload_comparison(&mut state);
        assert_eq!(state.paths, (a, b));
        assert!(state.message.is_none());
        assert_eq!(state.find.rows, [0]);
        assert!(!state.find.focused);
        assert!(state.find.case);
        assert_eq!(state.jump.selected, None);
        assert_eq!(state.scroll_offset, egui::Vec2::ZERO);
        assert!(state.navigation.show_numbers);
        assert!(state.context_view.compact);
        assert_eq!(state.context_view.context, 0);
        assert_eq!(state.navigation.current, Some(0));
        assert_eq!(state.navigation.source_numbers.last().unwrap().1, Some(3));
        assert!(matches!(
            state.context_view.row(0),
            Some(crate::diff_context::Row::Gap(_))
        ));
    }
    #[test]
    fn reload_error_clears_stale_success_and_recovers_after_repair() {
        let dir = crate::testutil::TempDir::new();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::write(&a, "old\n").unwrap();
        std::fs::write(&b, "new\n").unwrap();
        let mut state = retained_pair(a, b.clone());
        super::reload_comparison(&mut state);
        assert_eq!(state.navigation.hunks.len(), 1);
        std::fs::remove_file(&b).unwrap();
        super::reload_comparison(&mut state);
        assert!(state.message.is_some());
        assert!(state.lines.is_empty());
        assert!(state.navigation.hunks.is_empty());
        assert!(state.navigation.source_numbers.is_empty());
        assert!(state.find.rows.is_empty());
        std::fs::write(&b, [0xff]).unwrap();
        super::reload_comparison(&mut state);
        assert!(state.message.as_ref().unwrap().contains("UTF-8"));
        std::fs::write(&b, "old\n").unwrap();
        super::reload_comparison(&mut state);
        assert!(state.message.is_none());
        assert!(super::files_identical(&state.lines));
        assert_eq!(state.lines.len(), 1);
    }
    #[test]
    fn compact_renderer_maps_original_hunks_before_and_after_expanding_a_gap() {
        let lines: Vec<_> = (0..1000)
            .map(|i| crate::textdiff::DiffLine {
                kind: match i {
                    400 | 800 => crate::textdiff::DiffKind::Delete,
                    401 | 801 => crate::textdiff::DiffKind::Insert,
                    _ => crate::textdiff::DiffKind::Equal,
                },
                text: format!("line {i}"),
            })
            .collect();
        let navigation = crate::diff_navigation::Navigation::new(&lines);
        let mut view = crate::diff_context::Context::default();
        view.compact = true;
        view.rebuild(lines.len(), &navigation.hunks);
        let ctx = egui::Context::default();
        let mut visible = Vec::new();
        crate::testutil::discard_egui_output(ctx.run_ui(Default::default(), |ui| {
            let rendered = super::render_diff_view(
                ui,
                &lines,
                &crate::theme::ThemeColors::dark(),
                egui::Vec2::ZERO,
                Some(800..802),
                Some(800),
                (&view, Some(&navigation), None),
            );
            assert!(rendered.laid_out <= view.row_count());
            visible = rendered.visible;
        }));
        assert!(visible.contains(&800));
        assert!(visible.contains(&400));
        assert!(!visible.contains(&500));
        assert!(view.expand(405..797, &navigation.hunks));
        crate::testutil::discard_egui_output(ctx.run_ui(Default::default(), |ui| {
            let rendered = super::render_diff_view(
                ui,
                &lines,
                &crate::theme::ThemeColors::dark(),
                egui::Vec2::ZERO,
                Some(800..802),
                Some(800),
                (&view, Some(&navigation), None),
            );
            assert!(rendered.laid_out < 100);
            assert!(rendered.visible.contains(&800));
            assert!(rendered.offset.y > 0.0);
        }));
    }
    #[test]
    fn distant_hunk_reveal_scrolls_to_original_rows_without_laying_out_the_whole_diff() {
        let lines: Vec<_> = (0..1000)
            .map(|i| crate::textdiff::DiffLine {
                kind: match i {
                    400 | 800 => crate::textdiff::DiffKind::Delete,
                    401 | 801 => crate::textdiff::DiffKind::Insert,
                    _ => crate::textdiff::DiffKind::Equal,
                },
                text: format!("line {i}"),
            })
            .collect();
        let original = lines.clone();
        let mut navigation = crate::diff_navigation::Navigation::new(&lines);
        navigation.go(crate::diff_navigation::Step::Last);
        let hunk = navigation.selected().unwrap().rows.clone();
        let ctx = egui::Context::default();
        let mut offset = egui::Vec2::ZERO;
        let mut visible = Vec::new();
        let mut laid = 0;
        for _ in 0..2 {
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(600.0, 600.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    let rendered = super::render_diff_lines(
                        ui,
                        &lines,
                        &crate::theme::ThemeColors::dark(),
                        offset,
                        Some(hunk.clone()),
                        navigation.take_reveal(),
                    );
                    laid = rendered.laid_out;
                    offset = rendered.offset;
                    visible = rendered.visible;
                },
            ));
        }
        assert!(offset.y > 5000.0);
        assert!(visible.contains(&hunk.start));
        assert!(laid > 0 && laid < 100);
        assert_eq!(lines, original);
    }
    #[test]
    fn large_diff_lays_out_only_visible_lines() {
        let lines: Vec<_> = (0..50_000)
            .map(|index| crate::textdiff::DiffLine {
                kind: crate::textdiff::DiffKind::Insert,
                text: format!("line {index}"),
            })
            .collect();
        let ctx = egui::Context::default();
        let t = crate::theme::ThemeColors::light();
        let mut laid_out = 0;
        crate::testutil::discard_egui_output(ctx.run_ui(egui::RawInput::default(), |ui| {
            laid_out = render_diff_lines(ui, &lines, &t, egui::Vec2::ZERO, None, None).laid_out;
        }));
        assert!(laid_out > 0);
        assert!(
            laid_out < 100,
            "{laid_out} lines laid out for a 420 px viewport"
        );
    }

    #[test]
    fn reads_regular_text_files() {
        let dir = crate::testutil::TempDir::new();
        let path = dir.file("a.txt", "one\ntwo\n");
        assert_eq!(read_text(&path), Ok("one\ntwo\n".to_string()));
        std::fs::write(&path, [0xff, 0xfe]).unwrap();
        assert_eq!(read_text(&path), Err(ReadError::NotText));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_devices_instead_of_streaming_them() {
        // A device reports length 0, so only the file-type check stops it.
        assert_eq!(
            read_text(std::path::Path::new("/dev/null")),
            Err(ReadError::NotFile)
        );
    }

    #[test]
    fn read_errors_name_the_file_and_the_reason() {
        let dir = crate::testutil::TempDir::new();
        let missing = dir.path().join("gone.txt");
        let Err(error) = read_text(&missing) else {
            panic!("a missing file cannot be read");
        };
        assert!(matches!(error, ReadError::Io(_)), "{error:?}");
        let message = read_error_message(&missing, &error);
        assert!(message.contains("gone.txt"), "{message}");
        assert!(message.starts_with("Could not read"), "{message}");

        assert_eq!(read_text(dir.path()), Err(ReadError::NotFile));
        let big = dir.path().join("big.txt");
        std::fs::write(&big, vec![b'a'; super::DIFF_SIZE_CAP as usize + 1]).unwrap();
        assert_eq!(read_text(&big), Err(ReadError::TooLarge));
        let message = read_error_message(&big, &ReadError::TooLarge);
        assert!(
            message.contains("big.txt") && message.contains("too large"),
            "{message}"
        );
    }

    #[test]
    fn identical_non_empty_files_are_reported_identical() {
        let same = crate::textdiff::diff_lines("one\ntwo\n", "one\ntwo\n").unwrap();
        assert!(!same.is_empty(), "equal rows are still emitted");
        assert!(files_identical(&same));
        assert!(files_identical(&[]));
        let changed = crate::textdiff::diff_lines("one\n", "two\n").unwrap();
        assert!(!files_identical(&changed));
    }

    #[test]
    fn same_named_sides_show_their_folder() {
        assert_eq!(
            side_labels(Path::new("/x/a.txt"), Path::new("/x/b.txt")),
            ("a.txt".to_string(), "b.txt".to_string())
        );
        assert_eq!(
            side_labels(Path::new("/left/a.txt"), Path::new("/right/A.txt")),
            ("a.txt (left)".to_string(), "A.txt (right)".to_string())
        );
        // Folders with the same name fall back to their full path.
        let (a, b) = side_labels(Path::new("/one/src/a.txt"), Path::new("/two/src/a.txt"));
        assert_eq!(a, format!("a.txt ({})", Path::new("/one/src").display()));
        assert_eq!(b, format!("a.txt ({})", Path::new("/two/src").display()));
    }
}
