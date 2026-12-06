//! Logical source lines, independent of visual wrapping and syntax colors.
use egui::{Color32, Galley, Id, Pos2, Rect, Ui, Vec2};
use std::sync::Arc;

#[derive(Clone, Default)]
pub struct PreviewLines {
    content: Option<std::sync::Arc<str>>,
    display_content: Option<Arc<str>>,
    galley: Option<Arc<Galley>>,
    rows: std::sync::Arc<Vec<Rect>>,
    count: usize,
    input: String,
    copy_range: String,
    error: bool,
    reveal: Option<usize>,
    #[cfg(any(test, feature = "visual-qa"))]
    revealed: Option<usize>,
    #[cfg(any(test, feature = "visual-qa"))]
    revealed_visible: bool,
}

impl PreviewLines {
    pub fn load(ui: &Ui, id: Id, content: &std::sync::Arc<str>) -> Self {
        let mut state = ui
            .ctx()
            .data(|data| data.get_temp::<Self>(id).unwrap_or_default());
        state.bind(content, true);
        state
    }

    /// Bind caller-owned content without retaining this state in egui memory.
    pub fn bind_content(&mut self, content: &Arc<str>) {
        self.bind(content, false);
    }

    fn bind(&mut self, content: &Arc<str>, normalize: bool) {
        if self
            .content
            .as_ref()
            .is_none_or(|old| !std::sync::Arc::ptr_eq(old, content))
        {
            self.display_content = normalize
                .then(|| normalize_source_line_endings(content))
                .flatten();
            self.count = self
                .display_content
                .as_deref()
                .unwrap_or(content)
                .bytes()
                .filter(|&byte| byte == b'\n')
                .count()
                + 1;
            self.content = Some(content.clone());
            self.input.clear();
            self.copy_range.clear();
            self.error = false;
            self.reveal = None;
            self.galley = None;
            self.rows = Default::default();
            #[cfg(any(test, feature = "visual-qa"))]
            {
                self.revealed = None;
                self.revealed_visible = false;
            }
        }
    }

    pub fn display_content(&self) -> Option<&Arc<str>> {
        self.display_content.as_ref()
    }

    #[cfg(any(test, feature = "visual-qa"))]
    pub fn navigation_state(&self) -> (usize, Option<usize>, bool, bool) {
        (
            self.count,
            self.revealed.map(|line| line + 1),
            self.error,
            self.revealed_visible,
        )
    }

    pub fn gutter_width(&self, ui: &Ui) -> f32 {
        self.gutter_width_for_font(ui, 12.0)
    }

    pub fn gutter_width_for_font(&self, ui: &Ui, font_size: f32) -> f32 {
        let digits = self.count.max(1).ilog10() as usize + 1;
        ui.fonts_mut(|fonts| fonts.glyph_width(&egui::FontId::monospace(font_size), '0'))
            * digits as f32
            + 16.0
    }

    pub fn go_to_line(&mut self, line: usize) -> bool {
        self.error = !(1..=self.count).contains(&line);
        if !self.error {
            self.reveal = Some(line - 1);
        }
        !self.error
    }

    pub fn toolbar(&mut self, ui: &mut Ui, id: Id) {
        let enter = ui.memory(|memory| memory.has_focus(id.with("input")))
            && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
        ui.horizontal_wrapped(|ui| {
            ui.label(format!(
                "{} line{}",
                self.count,
                if self.count == 1 { "" } else { "s" }
            ));
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.input)
                    .id(id.with("input"))
                    .desired_width(65.0)
                    .char_limit(10)
                    .hint_text("Line"),
            );
            response.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::TextEdit,
                    ui.is_enabled(),
                    "Go to line number",
                )
            });
            let go = ui.button("Go to line");
            #[cfg(any(test, feature = "visual-qa"))]
            ui.ctx().data_mut(|data| {
                data.insert_temp(id.with("input-control"), response.rect);
                data.insert_temp(id.with("go-control"), go.rect);
            });
            if go.clicked() || enter {
                match self.input.trim().parse::<usize>() {
                    Ok(line) => {
                        self.go_to_line(line);
                    }
                    _ => self.error = true,
                }
            }
            if self.error {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!("Enter 1–{}", self.count),
                );
            }
        });
    }

    pub fn copy_range_control(&mut self, ui: &mut Ui) -> Option<Arc<str>> {
        let button = ui.button("Copy line range");
        egui::Popup::menu(&button)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.copy_range)
                        .hint_text("Line or range, e.g. 12-20")
                        .char_limit(32),
                );
                let range = parse_line_range(&self.copy_range, self.count);
                if range.is_none() && !self.copy_range.is_empty() {
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        format!("Enter lines 1–{}", self.count),
                    );
                }
                if ui
                    .add_enabled(range.is_some(), egui::Button::new("Copy lines"))
                    .clicked()
                    && let (Some((first, last)), Some(content)) = (range, &self.content)
                {
                    ui.close();
                    let displayed = self.display_content.as_deref().unwrap_or(content);
                    return Some(Arc::from(&content[line_range(displayed, first, last)]));
                }
                None
            })
            .and_then(|response| response.inner)
    }

    pub fn update_layout(&mut self, galley: &Arc<Galley>) {
        if self
            .galley
            .as_ref()
            .is_some_and(|old| Arc::ptr_eq(old, galley))
        {
            return;
        }
        let mut rows = Vec::with_capacity(self.count);
        let mut first = true;
        for row in &galley.rows {
            if first {
                rows.push(row.rect());
            }
            first = row.ends_with_newline;
        }
        self.rows = std::sync::Arc::new(rows);
        self.galley = Some(galley.clone());
    }

    pub fn paint_and_reveal(&mut self, ui: &mut Ui, origin: Pos2, width: f32, color: Color32) {
        self.paint_and_reveal_for_font(ui, origin, width, color, 12.0);
    }

    pub fn paint_and_reveal_for_font(
        &mut self,
        ui: &mut Ui,
        origin: Pos2,
        width: f32,
        color: Color32,
        font_size: f32,
    ) {
        if let Some(line) = self.reveal.take()
            && let Some(row) = self.rows.get(line)
        {
            #[cfg(any(test, feature = "visual-qa"))]
            {
                self.revealed = Some(line);
            }
            ui.scroll_to_rect_animation(
                Rect::from_min_size(
                    origin + Vec2::new(0.0, row.top()),
                    Vec2::new(1.0, row.height()),
                ),
                Some(egui::Align::Center),
                egui::style::ScrollAnimation::none(),
            );
        }
        #[cfg(any(test, feature = "visual-qa"))]
        {
            self.revealed_visible = self
                .revealed
                .and_then(|line| self.rows.get(line))
                .is_some_and(|row| ui.clip_rect().intersects(row.translate(origin.to_vec2())));
        }
        if width <= 0.0 {
            return;
        }
        let clip = ui.clip_rect();
        let top = clip.top() - origin.y;
        let bottom = clip.bottom() - origin.y;
        let start = self.rows.partition_point(|row| row.bottom() < top);
        let end = self.rows.partition_point(|row| row.top() <= bottom);
        // Only visible logical-line starts are painted. Wrapped continuation rows
        // have no extra numbers; the original text remains the selectable label.
        for (index, row) in self.rows[start..end].iter().enumerate() {
            ui.painter().text(
                origin + Vec2::new(-8.0, row.top()),
                egui::Align2::RIGHT_TOP,
                (start + index + 1).to_string(),
                egui::FontId::monospace(font_size),
                color,
            );
        }
    }

    pub fn save(self, ui: &Ui, id: Id) {
        ui.ctx().data_mut(|data| data.insert_temp(id, self));
    }
}

fn parse_line_range(input: &str, count: usize) -> Option<(usize, usize)> {
    let (first, last) = input.split_once('-').unwrap_or((input, input));
    let first: usize = first.trim().parse().ok()?;
    let last: usize = last.trim().parse().ok()?;
    (first > 0 && first <= last && last <= count).then_some((first, last))
}

// egui breaks rows at LF. Replace lone CR for layout, preserving byte offsets
// so copied ranges can still be sliced from the original source.
fn normalize_source_line_endings(content: &str) -> Option<Arc<str>> {
    let bytes = content.as_bytes();
    let lone_cr = |offset: usize| bytes[offset] == b'\r' && bytes.get(offset + 1) != Some(&b'\n');
    let first = (0..bytes.len()).find(|&offset| lone_cr(offset))?;
    let mut normalized = bytes.to_vec();
    for (offset, byte) in normalized.iter_mut().enumerate().skip(first) {
        if lone_cr(offset) {
            *byte = b'\n';
        }
    }
    Some(
        String::from_utf8(normalized)
            .expect("ASCII substitutions preserve UTF-8")
            .into(),
    )
}

fn line_range(content: &str, first: usize, last: usize) -> std::ops::Range<usize> {
    let mut start = 0;
    let mut end = content.len();
    for (index, (offset, _)) in content.match_indices('\n').enumerate() {
        let line = index + 1;
        if line + 1 == first {
            start = offset + 1;
        }
        if line == last {
            end = offset + 1;
            break;
        }
    }
    start..end
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn enter_jumps_to_a_distant_line_and_invalid_input_does_not_scroll() {
        let ctx = egui::Context::default();
        let id = Id::new("jump-test");
        let text: std::sync::Arc<str> = "long line
"
        .repeat(250)
        .into();
        let mut state = PreviewLines::default();
        let mut greatest_offset = 0.0_f32;
        for frame in 0..4 {
            let mut input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(500.0, 400.0))),
                ..Default::default()
            };
            if frame == 1 {
                input.events.push(egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Default::default(),
                });
            }
            crate::testutil::discard_egui_output(ctx.run_ui(input, |ui| {
                if frame == 0 {
                    state = PreviewLines::load(ui, id, &text);
                    state.input = "200".into();
                    ui.memory_mut(|memory| memory.request_focus(id.with("input")));
                }
                state.toolbar(ui, id);
                let galley = ui.fonts_mut(|fonts| {
                    fonts.layout_job(egui::text::LayoutJob::simple(
                        text.to_string(),
                        egui::FontId::monospace(12.0),
                        Color32::WHITE,
                        300.0,
                    ))
                });
                state.update_layout(&galley);
                let output = egui::ScrollArea::vertical()
                    .id_salt("line-scroll")
                    .max_height(100.0)
                    .show(ui, |ui| {
                        let response = ui.add(egui::Label::new(galley));
                        state.paint_and_reveal(ui, response.rect.min, 0.0, Color32::WHITE);
                    });
                greatest_offset = greatest_offset.max(output.state.offset.y);
            }));
        }
        assert!(
            greatest_offset > 2000.0,
            "line 200 must become visible: {greatest_offset}"
        );
        assert!(!state.error);
        assert!(state.reveal.is_none());
        state.input = "0".into();
        ctx.memory_mut(|memory| memory.request_focus(id.with("input")));
        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
            ..Default::default()
        };
        crate::testutil::discard_egui_output(ctx.run_ui(input, |ui| state.toolbar(ui, id)));
        assert!(state.error);
        assert!(state.reveal.is_none());
    }

    #[test]
    fn logical_lines_survive_unicode_crlf_empty_lines_and_wrapping() {
        let ctx = egui::Context::default();
        let text: std::sync::Arc<str> = "日本語 long wrapped source line\r\n\nlast\n".into();
        crate::testutil::discard_egui_output(ctx.run_ui(Default::default(), |ui| {
            let mut lines = PreviewLines::load(ui, Id::new("test"), &text);
            let galley = ui.fonts_mut(|fonts| {
                fonts.layout_job(egui::text::LayoutJob::simple(
                    text.to_string(),
                    egui::FontId::monospace(12.0),
                    Color32::WHITE,
                    50.0,
                ))
            });
            assert_eq!(lines.count, 4);
            assert!(galley.rows.len() > lines.count);
            lines.update_layout(&galley);
            assert_eq!(lines.rows.len(), 4);
            assert_eq!(lines.rows[0], galley.rows[0].rect());
            assert!(lines.rows[1].top() > galley.rows[1].rect().top());
            let cached = lines.rows.clone();
            lines.update_layout(&galley);
            assert!(std::sync::Arc::ptr_eq(&cached, &lines.rows));
            lines.input = "3".into();
            lines.save(ui, Id::new("test"));
            let reused = PreviewLines::load(ui, Id::new("test"), &text);
            assert_eq!(reused.input, "3");
            assert!(std::sync::Arc::ptr_eq(&cached, &reused.rows));
            let changed = PreviewLines::load(ui, Id::new("test"), &std::sync::Arc::from("new"));
            assert_eq!(changed.count, 1);
            assert!(changed.input.is_empty());
        }));
    }
}

#[cfg(test)]
mod range_tests {
    use super::*;

    #[test]
    fn copying_a_line_range_preserves_unicode_empty_lines_and_original_endings() {
        let text = "α\r\n\rβ\nlast";
        let displayed = normalize_source_line_endings(text).expect("mixed endings");
        assert_eq!(&*displayed, "α\r\n\nβ\nlast");
        assert!(normalize_source_line_endings(&displayed).is_none());
        assert_eq!(parse_line_range(" 2 - 3 ", 4), Some((2, 3)));
        assert_eq!(parse_line_range("4", 4), Some((4, 4)));
        assert_eq!(&text[line_range(&displayed, 2, 3)], "\rβ\n");
        assert_eq!(&text[line_range(&displayed, 4, 4)], "last");
        assert_eq!(&"one\n"[line_range("one\n", 2, 2)], "");
        for invalid in ["0", "3-1", "2-5", "2-", "3-4-5"] {
            assert!(parse_line_range(invalid, 4).is_none());
        }
    }
}
