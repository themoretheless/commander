//! Unicode literal and background regex search over displayed preview text.
use egui::{Color32, Galley, Id, Rect, Ui, text::CCursor};
use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

const MAX_MATCHES: usize = 4096;
const MAX_QUERY_CHARS: usize = 256;
const MAX_REGEX_BYTES: usize = 256 * 1024;
type RegexResult = Result<(Vec<Range<usize>>, bool), String>;

struct RegexJob {
    receiver: std::sync::Mutex<std::sync::mpsc::Receiver<RegexResult>>,
    task: crate::workload::TaskHandle,
    finished: std::sync::atomic::AtomicBool,
}
impl Drop for RegexJob {
    fn drop(&mut self) {
        if !self.finished.load(std::sync::atomic::Ordering::Acquire) {
            self.task.cancel();
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum MatchBoundary {
    #[default]
    Anywhere,
    Word,
    Line,
}

impl MatchBoundary {
    pub(crate) fn from_options(whole_words: bool, whole_line: bool) -> Self {
        if whole_line {
            Self::Line
        } else if whole_words {
            Self::Word
        } else {
            Self::Anywhere
        }
    }

    fn wrap(self, query: &str) -> String {
        match self {
            Self::Anywhere => query.to_owned(),
            Self::Word => format!(r"\b(?:{query})\b"),
            Self::Line => format!(r"(?mR:^)(?:{query})(?mR:$)"),
        }
    }
}

#[cfg(test)]
fn regex_matches(
    text: &str,
    query: &str,
    case_sensitive: bool,
    cancelled: &dyn Fn() -> bool,
) -> RegexResult {
    regex_matches_options(
        text,
        query,
        case_sensitive,
        MatchBoundary::Anywhere,
        false,
        false,
        cancelled,
    )
}

#[cfg(test)]
fn matches(text: &str, query: &str, case_sensitive: bool) -> (Vec<Range<usize>>, bool) {
    matches_options(text, query, case_sensitive, false)
}

/// Shared preview policy: explicit Match case wins; Smart case inspects Unicode
/// uppercase characters in the entered query (including regex syntax).
pub fn search_case_sensitive(query: &str, case_sensitive: bool, smart_case: bool) -> bool {
    case_sensitive || (smart_case && query.chars().any(char::is_uppercase))
}

pub fn compile_search_pattern(
    query: &str,
    case_sensitive: bool,
    regex: bool,
    whole_words: bool,
) -> Result<regex::Regex, regex::Error> {
    compile_search_pattern_with_lines(
        query,
        case_sensitive,
        regex,
        MatchBoundary::from_options(whole_words, false),
        false,
        false,
    )
}

pub(crate) fn compile_search_pattern_with_lines(
    query: &str,
    case_sensitive: bool,
    regex: bool,
    boundary: MatchBoundary,
    dot_all: bool,
    line_anchors: bool,
) -> Result<regex::Regex, regex::Error> {
    let source = if regex {
        std::borrow::Cow::Borrowed(query)
    } else {
        std::borrow::Cow::Owned(regex::escape(query))
    };
    let pattern = boundary.wrap(&source);
    let build = |pattern: &str| {
        regex::RegexBuilder::new(pattern)
            .case_insensitive(!case_sensitive)
            .dot_matches_new_line(regex && dot_all)
            .multi_line(regex && line_anchors)
            .crlf(regex && line_anchors)
            .size_limit(1024 * 1024)
            .dfa_size_limit(1024 * 1024)
            .nest_limit(32)
            .build()
    };
    build(&pattern).or_else(|error| {
        // A trailing comment in (?x) mode can consume the generated closing
        // group. Only retry an originally valid expression; a newline ends
        // that comment and is itself ignored by free-spacing mode.
        if regex && boundary != MatchBoundary::Anywhere && build(query).is_ok() {
            build(&boundary.wrap(&format!("{query}\n")))
        } else {
            Err(error)
        }
    })
}

pub(crate) fn compile_literal_alternatives(
    query: &str,
    case_sensitive: bool,
    boundary: MatchBoundary,
) -> Result<regex::Regex, String> {
    let mut alternatives = Vec::new();
    for term in query.split('|') {
        let term = term.trim();
        if term.is_empty() {
            return Err("Enter a literal on both sides of each | separator".into());
        }
        alternatives.push(regex::escape(term));
    }
    compile_search_pattern_with_lines(
        &alternatives.join("|"),
        case_sensitive,
        true,
        boundary,
        false,
        false,
    )
    .map_err(|error| error.to_string())
}

fn regex_matches_options(
    text: &str,
    query: &str,
    case_sensitive: bool,
    boundary: MatchBoundary,
    dot_all: bool,
    line_anchors: bool,
    cancelled: &dyn Fn() -> bool,
) -> RegexResult {
    if cancelled() {
        return Err("Search cancelled".into());
    }
    if text.len() > MAX_REGEX_BYTES {
        return Err("Regex search is limited to 256 KiB of displayed text.".into());
    }
    if query.chars().count() > MAX_QUERY_CHARS {
        return Err("Regex patterns are limited to 256 characters.".into());
    }
    if query.is_empty() {
        return Ok((Vec::new(), false));
    }
    let regex = compile_search_pattern_with_lines(
        query,
        case_sensitive,
        true,
        boundary,
        dot_all,
        line_anchors,
    )
    .map_err(|error| error.to_string())?;
    let mut ranges = Vec::new();
    let mut previous_byte = 0;
    let mut previous_char = 0;
    if cancelled() {
        return Err("Search cancelled".into());
    }
    for found in regex.find_iter(text) {
        if cancelled() {
            return Err("Search cancelled".into());
        }
        if ranges.len() == MAX_MATCHES {
            return Ok((ranges, true));
        }
        let start = previous_char + text[previous_byte..found.start()].chars().count();
        let end = start + found.as_str().chars().count();
        ranges.push(start..end);
        previous_byte = found.end();
        previous_char = end;
    }
    if cancelled() {
        return Err("Search cancelled".into());
    }
    Ok((ranges, false))
}

#[derive(Clone, Copy, Default)]
struct LineCopyOptions {
    before: usize,
    after: usize,
    numbered: bool,
    invert: bool,
    separate_groups: bool,
}

impl LineCopyOptions {
    fn context_controls(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label("Lines before");
            ui.add(egui::DragValue::new(&mut self.before).range(0..=20));
            ui.label("Lines after");
            ui.add(egui::DragValue::new(&mut self.after).range(0..=20));
        });
        ui.checkbox(&mut self.numbered, "Include line numbers");
    }
}

#[derive(Clone)]
struct CapturePreview {
    galley: std::sync::Weak<Galley>,
    text: Arc<str>,
}

#[derive(Clone)]
struct CapturePattern {
    query: String,
    dot_all: bool,
    line_anchors: bool,
    case_sensitive: bool,
    boundary: MatchBoundary,
    compiled: Result<regex::Regex, String>,
}

#[derive(Clone)]
struct CaptureDraft {
    group: String,
    template: String,
    use_template: bool,
    preserve_text: bool,
    error: Option<String>,
    preview: Option<CapturePreview>,
    pattern: Option<CapturePattern>,
}

impl Default for CaptureDraft {
    fn default() -> Self {
        Self {
            group: "1".into(),
            template: "$1".into(),
            use_template: false,
            preserve_text: false,
            error: None,
            preview: None,
            pattern: None,
        }
    }
}

pub enum SearchTextAction {
    Copy(Arc<str>),
    Save(Arc<str>),
    SaveJsonLines(Arc<str>),
}

#[derive(Clone)]
struct MatchRow {
    start: usize,
    line_start: usize,
    line: usize,
    column: usize,
}

impl MatchRow {
    fn excerpt(&self, text: &str) -> String {
        match_excerpt(text, self.line_start, self.start)
    }
}

pub(crate) fn match_excerpt(text: &str, line_start: usize, match_start: usize) -> String {
    let prefix = &text[line_start..match_start];
    let start = prefix
        .char_indices()
        .rev()
        .nth(23)
        .map_or(0, |(offset, _)| offset);
    let tail = &text[match_start..];
    let end = tail
        .char_indices()
        .take(81)
        .enumerate()
        .find(|&(index, (_, ch))| index == 80 || ch == '\n')
        .map_or(tail.len(), |(_, (offset, _))| offset);
    let truncated = end < tail.len() && !tail[end..].starts_with('\n');
    let excerpt = &text[line_start + start..match_start + end];
    let excerpt = excerpt.strip_suffix('\r').unwrap_or(excerpt);
    let mut visible = String::new();
    if start > 0 {
        visible.push('…');
    }
    visible.push_str(&crate::display_name::visible_controls(excerpt));
    if truncated {
        visible.push('…');
    }
    visible
}

struct UnmatchedLine {
    number: usize,
    start_char: usize,
    bytes: Range<usize>,
}

fn unmatched_lines(text: &str, matches: &[Range<usize>]) -> Vec<UnmatchedLine> {
    let mut start_char = 0;
    let mut start_byte = 0;
    let mut rows = Vec::new();
    for (index, (line, matched)) in lines_with_matches(text, matches).enumerate() {
        if !matched {
            let content = line.strip_suffix('\n').unwrap_or(line);
            let content = content.strip_suffix('\r').unwrap_or(content);
            rows.push(UnmatchedLine {
                number: index + 1,
                start_char,
                bytes: start_byte..start_byte + content.len(),
            });
        }
        start_char += line.chars().count();
        start_byte += line.len();
    }
    rows
}

#[derive(Clone, Default)]
pub struct PreviewFind {
    query: String,
    case_sensitive: bool,
    smart_case: bool,
    regex: bool,
    literal_alternatives: bool,
    dot_all: bool,
    line_anchors: bool,
    whole_words: bool,
    whole_line: bool,
    stop_at_edges: bool,
    error: Option<String>,
    pending: Option<Arc<RegexJob>>,
    ready_at: Option<std::time::Instant>,
    last_used: u64,
    matches: Vec<Range<usize>>,
    matching_line_count: usize,
    match_rows: Option<Arc<Vec<MatchRow>>>,
    unmatched_rows: Option<Arc<Vec<UnmatchedLine>>>,
    reveal_line: Option<usize>,
    match_filter: MatchFilter,
    match_filter_paused: bool,
    match_line_scope: Option<usize>,
    one_match_per_line: bool,
    match_filter_history: MatchFilterHistory,
    match_list_cursor: usize,
    reverse_match_list: bool,
    filtered_match_rows: Option<Arc<Vec<usize>>>,
    hidden_match_rows: std::collections::BTreeSet<usize>,
    hidden_match_batches: Vec<Vec<usize>>,
    redo_match_hides: Vec<Vec<usize>>,
    current: usize,
    initial_match: Option<usize>,
    limited: bool,
    galley: Option<Arc<Galley>>,
    path: PathBuf,
    reveal: bool,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct MatchFilter {
    pub(crate) query: String,
    pub(crate) case: crate::fuzzy::ExcerptCase,
    pub(crate) literal: bool,
    pub(crate) regex: bool,
    pub(crate) invert: bool,
}

impl MatchFilter {
    pub(crate) const MAX_CHARS: usize = 256;

    pub(crate) fn query_text(&self) -> &str {
        if self.literal || self.regex {
            &self.query
        } else {
            self.query.trim()
        }
    }

    pub(crate) fn set_snippet(&mut self, snippet: &str) {
        self.query = snippet.chars().take(Self::MAX_CHARS).collect();
        self.literal = true;
        self.regex = false;
        self.invert = false;
    }

    fn with_snippet_condition(&self, snippet: &str, exclude: bool) -> Option<Self> {
        fn append_literal(query: &mut String, text: &str) {
            for ch in text.chars() {
                if ch.is_whitespace() || matches!(ch, '\\' | '|' | '!' | '^' | '$' | '\'') {
                    query.push('\\');
                }
                query.push(ch);
            }
        }

        let snippet = snippet.trim();
        let current = self.query_text();
        if self.regex
            || self.invert
            || snippet.is_empty()
            || (!self.literal && current.split_whitespace().next() == Some("|"))
        {
            return None;
        }
        let mut query = String::new();
        if self.literal && !current.is_empty() {
            query.push('\'');
            append_literal(&mut query, current);
            query.push(' ');
        }
        query.push(if exclude { '!' } else { '\'' });
        append_literal(&mut query, snippet);
        if !self.literal && !current.is_empty() {
            query.push(' ');
            query.push_str(current);
        }
        (query.chars().count() <= Self::MAX_CHARS).then_some(Self {
            query,
            case: self.case,
            literal: false,
            regex: false,
            invert: false,
        })
    }

    pub(crate) fn snippet_conditions_menu(
        &self,
        ui: &mut Ui,
        snippet: &str,
        enabled: bool,
    ) -> Option<Self> {
        for (label, exclude) in [
            ("Require this snippet", false),
            ("Exclude this snippet", true),
        ] {
            let filter = self.with_snippet_condition(snippet, exclude);
            if ui
                .add_enabled(enabled && filter.is_some(), egui::Button::new(label))
                .on_disabled_hover_text(
                    "Requires a nonempty snippet and room in a non-inverted filter.",
                )
                .clicked()
            {
                ui.close();
                return filter;
            }
        }
        None
    }

    fn history_label(&self) -> String {
        use crate::fuzzy::ExcerptCase::{Ignore, Match, Smart};
        let case = match self.case {
            Smart => "Smart case",
            Ignore => "Ignore case",
            Match => "Match case",
        };
        let syntax = if self.regex {
            "Regex"
        } else if self.literal {
            "Literal"
        } else {
            "Extended"
        };
        let inversion = if self.invert { ", Inverted" } else { "" };
        format!("{} · {syntax}, {case}{inversion}", self.query)
    }

    pub(crate) fn syntax_control(&mut self, ui: &mut Ui, id: Id) -> bool {
        let previous = (self.literal, self.regex);
        let mut syntax = previous;
        egui::ComboBox::from_id_salt(id.with("syntax"))
            .selected_text(if self.regex {
                "Filter syntax: Regex"
            } else if self.literal {
                "Filter syntax: Literal"
            } else {
                "Filter syntax: Extended"
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut syntax, (false, false), "Extended");
                ui.selectable_value(&mut syntax, (true, false), "Literal");
                ui.selectable_value(&mut syntax, (false, true), "Regex");
            });
        (self.literal, self.regex) = syntax;
        previous != syntax
    }

    pub(crate) fn regex_pattern(&self, query: &str) -> Result<Option<regex::Regex>, regex::Error> {
        self.regex
            .then(|| {
                compile_search_pattern_with_lines(
                    query,
                    self.case.sensitive(query),
                    true,
                    MatchBoundary::Anywhere,
                    false,
                    false,
                )
            })
            .transpose()
    }
}

#[derive(Clone, Default)]
pub(crate) struct MatchFilterHistory {
    entries: Vec<MatchFilter>,
    recall: Option<(usize, MatchFilter)>,
    menu_query: String,
    menu_cursor: usize,
}

pub(crate) fn excerpt_case_control(
    ui: &mut Ui,
    id: Id,
    case: &mut crate::fuzzy::ExcerptCase,
) -> bool {
    use crate::fuzzy::ExcerptCase::{Ignore, Match, Smart};

    let previous = *case;
    egui::ComboBox::from_id_salt(id.with("case"))
        .selected_text(match *case {
            Smart => "Filter case: Smart",
            Ignore => "Filter case: Ignore",
            Match => "Filter case: Match",
        })
        .show_ui(ui, |ui| {
            ui.selectable_value(case, Smart, "Smart case");
            ui.selectable_value(case, Ignore, "Ignore case");
            ui.selectable_value(case, Match, "Match case");
        });
    previous != *case
}

pub(crate) fn adjacent_match_group(
    cursor: usize,
    count: usize,
    backward: bool,
    group_at: impl Fn(usize) -> usize,
) -> Option<usize> {
    let current_group = group_at(cursor);
    let different = |&position: &usize| group_at(position) != current_group;
    if backward {
        (0..cursor).rev().find(different)
    } else {
        (cursor + 1..count).find(different)
    }
}

pub(crate) fn match_list_status(
    listed: usize,
    total: usize,
    hidden: usize,
    partial: bool,
) -> String {
    let mut status = format!("{listed} of {total} matches listed");
    if partial {
        status.push_str(" (partial search results)");
    }
    if hidden > 0 {
        use std::fmt::Write;
        let _ = write!(status, " · {hidden} manually hidden");
    }
    status
}

impl MatchFilterHistory {
    pub(crate) fn reset_recall(&mut self) {
        self.recall = None;
    }

    pub(crate) fn remember(&mut self, filter: &MatchFilter) {
        self.recall = None;
        if filter.query_text().is_empty() {
            return;
        }
        self.entries.retain(|entry| entry != filter);
        self.entries.push(filter.clone());
        if self.entries.len() > 20 {
            self.entries.remove(0);
        }
    }

    pub(crate) fn recall(&mut self, filter: &mut MatchFilter, older: bool) -> bool {
        let count = self.entries.len();
        if count == 0 || (!older && self.recall.is_none()) {
            return false;
        }
        let (index, draft) = self.recall.get_or_insert_with(|| (count, filter.clone()));
        *index = if older {
            index.saturating_sub(1)
        } else {
            *index + 1
        };
        if *index == count {
            *filter = std::mem::take(draft);
            self.recall = None;
        } else {
            filter.clone_from(&self.entries[*index]);
        }
        true
    }

    pub(crate) fn menu(&mut self, ui: &mut Ui, id: Id, filter: &mut MatchFilter) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        let mut selected = None;
        let button = ui.push_id(id, |ui| ui.button("Recent filters")).inner;
        let menu = egui::Popup::menu(&button)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                let search_id = id.with("search");
                let (up, down, accept) = if ui.memory(|memory| memory.has_focus(search_id)) {
                    ui.input_mut(|input| {
                        (
                            input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                            input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                            input.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
                        )
                    })
                } else {
                    (false, false, false)
                };
                if up || down {
                    ui.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
                }
                let _search = ui.add(
                    egui::TextEdit::singleline(&mut self.menu_query)
                        .id(search_id)
                        .hint_text("Search recent filters")
                        .desired_width(200.0)
                        .char_limit(104),
                );
                if button.clicked() {
                    _search.request_focus();
                }
                #[cfg(test)]
                ui.ctx()
                    .data_mut(|data| data.insert_temp(search_id, _search.rect));
                let query = self.menu_query.trim();
                let sensitive = query.chars().any(char::is_uppercase);
                let entries: Vec<_> = self
                    .entries
                    .iter()
                    .enumerate()
                    .rev()
                    .filter(|(_, entry)| {
                        crate::fuzzy::is_match_case(query, &entry.query, sensitive)
                    })
                    .collect();
                if entries.is_empty() {
                    self.menu_cursor = 0;
                    ui.label("No matching filters");
                    return;
                }
                if _search.changed() {
                    self.menu_cursor = 0;
                } else {
                    self.menu_cursor = (self.menu_cursor + usize::from(down))
                        .saturating_sub(usize::from(up))
                        .min(entries.len() - 1);
                }
                if accept && !_search.changed() {
                    selected = Some(entries[self.menu_cursor].0);
                    ui.close();
                }
                egui::ScrollArea::vertical()
                    .max_height(220.0)
                    .show(ui, |ui| {
                        for (position, (index, entry)) in entries.into_iter().enumerate() {
                            let label = entry.history_label();
                            let row = ui
                                .add(
                                    egui::Button::selectable(position == self.menu_cursor, &label)
                                        .truncate(),
                                )
                                .on_hover_text(label);
                            if (up || down) && position == self.menu_cursor {
                                row.scroll_to_me(Some(egui::Align::Center));
                            }
                            #[cfg(test)]
                            ui.ctx()
                                .data_mut(|data| data.insert_temp(id.with(index), row.rect));
                            if row.clicked() {
                                selected = Some(index);
                                ui.close();
                            }
                        }
                    });
            });
        #[cfg(test)]
        ui.ctx().data_mut(|data| data.insert_temp(id, button.rect));
        if menu.is_none() || selected.is_some() {
            self.menu_query.clear();
            self.menu_cursor = 0;
        }
        let Some(index) = selected else {
            return false;
        };
        self.recall.get_or_insert_with(|| (index, filter.clone())).0 = index;
        filter.clone_from(&self.entries[index]);
        true
    }
}

#[cfg(test)]
fn matches_options(
    text: &str,
    query: &str,
    case_sensitive: bool,
    whole_words: bool,
) -> (Vec<Range<usize>>, bool) {
    literal_matches(
        text,
        query,
        case_sensitive,
        MatchBoundary::from_options(whole_words, false),
    )
}

fn literal_matches(
    text: &str,
    query: &str,
    case_sensitive: bool,
    boundary: MatchBoundary,
) -> (Vec<Range<usize>>, bool) {
    if query.is_empty() {
        return (Vec::new(), false);
    }
    let Ok(pattern) =
        compile_search_pattern_with_lines(query, case_sensitive, false, boundary, false, false)
    else {
        return (Vec::new(), false);
    };
    literal_match_ranges(text, &pattern)
}

fn literal_match_ranges(text: &str, pattern: &regex::Regex) -> (Vec<Range<usize>>, bool) {
    let mut result = Vec::new();
    let mut previous_byte = 0;
    let mut previous_char = 0;
    for found in pattern.find_iter(text) {
        if result.len() == MAX_MATCHES {
            return (result, true);
        }
        let start = previous_char + text[previous_byte..found.start()].chars().count();
        let end = start + found.as_str().chars().count();
        result.push(start..end);
        previous_byte = found.end();
        previous_char = end;
    }
    (result, false)
}

impl PreviewFind {
    #[cfg(feature = "visual-qa")]
    pub fn regex_ready(&self) -> bool {
        self.regex && self.pending.is_none() && self.ready_at.is_none() && self.error.is_none()
    }

    #[cfg(any(test, feature = "visual-qa"))]
    pub fn current_match(&self) -> Option<usize> {
        (!self.matches.is_empty()).then_some(self.current)
    }
    #[cfg(any(test, feature = "visual-qa"))]
    pub fn match_count(&self) -> usize {
        self.matches.len()
    }

    #[cfg(any(test, feature = "visual-qa"))]
    pub fn with_query(query: &str) -> Self {
        Self {
            query: query.chars().take(MAX_QUERY_CHARS).collect(),
            ..Default::default()
        }
    }
    pub fn with_query_case(query: &str, case_sensitive: bool) -> Self {
        Self {
            query: query.chars().take(MAX_QUERY_CHARS).collect(),
            case_sensitive,
            ..Default::default()
        }
    }

    pub fn with_query_options(
        query: &str,
        case_sensitive: bool,
        regex: bool,
        boundary: MatchBoundary,
        smart_case: bool,
        dot_all: bool,
        line_anchors: bool,
    ) -> Self {
        Self {
            regex,
            whole_words: boundary == MatchBoundary::Word,
            whole_line: boundary == MatchBoundary::Line,
            smart_case,
            dot_all,
            line_anchors,
            ..Self::with_query_case(query, case_sensitive)
        }
    }

    pub(crate) fn with_literal_alternatives(mut self, enabled: bool) -> Self {
        self.literal_alternatives = enabled;
        if enabled {
            self.regex = false;
        }
        self
    }

    pub(crate) fn with_initial_match(mut self, index: usize) -> Self {
        self.initial_match = Some(index);
        self
    }

    fn apply_initial_match(&mut self, index: Option<usize>) {
        if let Some(index) = index.filter(|&index| index < self.matches.len()) {
            self.current = index;
            self.reveal = true;
        }
    }

    fn cancel_pending(&mut self) {
        if let Some(job) = self.pending.take() {
            job.task.cancel();
            job.finished
                .store(true, std::sync::atomic::Ordering::Release);
        }
    }
    fn clear_query(&mut self) {
        self.query.clear();
        self.reindex();
    }

    fn effective_case_sensitive(&self) -> bool {
        search_case_sensitive(&self.query, self.case_sensitive, self.smart_case)
    }
    #[cfg(feature = "visual-qa")]
    pub fn smart_case_enabled(&self) -> bool {
        self.smart_case
    }

    fn reindex(&mut self) {
        self.cancel_pending();
        self.error = None;
        self.ready_at = None;
        self.matches.clear();
        self.matching_line_count = 0;
        self.match_rows = None;
        self.unmatched_rows = None;
        self.reveal_line = None;
        self.filtered_match_rows = None;
        self.match_line_scope = None;
        self.match_filter_history.reset_recall();
        self.hidden_match_rows.clear();
        self.hidden_match_batches.clear();
        self.redo_match_hides.clear();
        self.match_list_cursor = 0;
        self.limited = false;
        self.current = 0;
        self.initial_match = None;
        self.reveal = false;
        if self.regex {
            if !self.query.is_empty() {
                self.ready_at =
                    Some(std::time::Instant::now() + std::time::Duration::from_millis(150));
            }
            return;
        }
        let text = self.galley.as_ref().map_or("", |galley| galley.text());
        let boundary = MatchBoundary::from_options(self.whole_words, self.whole_line);
        let case_sensitive = self.effective_case_sensitive();
        (self.matches, self.limited) = if self.literal_alternatives && !self.query.is_empty() {
            match compile_literal_alternatives(&self.query, case_sensitive, boundary) {
                Ok(pattern) => literal_match_ranges(text, &pattern),
                Err(error) => {
                    self.error = Some(error);
                    return;
                }
            }
        } else {
            literal_matches(text, &self.query, case_sensitive, boundary)
        };
        self.update_matching_line_count();
        self.current = 0;
        self.reveal = !self.matches.is_empty();
    }

    fn update_matching_line_count(&mut self) {
        self.matching_line_count = if self.matches.is_empty() {
            0
        } else {
            let text = self.galley.as_ref().map_or("", |galley| galley.text());
            lines_with_matches(text, &self.matches)
                .filter(|(_, matched)| *matched)
                .count()
        };
    }

    fn start_regex(
        &mut self,
        ctx: &egui::Context,
        workload: &crate::workload::WorkloadHandle,
        now: std::time::Instant,
    ) {
        let Some(ready) = self.ready_at else {
            return;
        };
        if now < ready {
            ctx.request_repaint_after(ready - now);
            return;
        }
        self.ready_at = None;
        let text = self.galley.as_ref().map_or("", |galley| galley.text());
        if text.len() > MAX_REGEX_BYTES {
            self.error = Some("Regex search is limited to 256 KiB of displayed text.".into());
            return;
        }
        let text: Arc<str> = Arc::from(text);
        let query = self.query.clone();
        let case_sensitive = self.effective_case_sensitive();
        let boundary = MatchBoundary::from_options(self.whole_words, self.whole_line);
        let dot_all = self.dot_all;
        let line_anchors = self.line_anchors;
        let repaint = ctx.clone();
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let spec = crate::workload::TaskSpec::new(
            crate::workload::TaskKind::Search,
            self.path.parent().unwrap_or(Path::new(".")),
            0,
        )
        .priority(crate::workload::Priority::Interactive)
        .estimated_bytes(text.len() as u64 + 2 * 1024 * 1024);
        match workload.submit(spec, move |cancelled| {
            let result = regex_matches_options(
                &text,
                &query,
                case_sensitive,
                boundary,
                dot_all,
                line_anchors,
                &|| cancelled.is_cancelled(),
            );
            let _ = sender.send(result);
            repaint.request_repaint();
        }) {
            Ok(task) => {
                self.pending = Some(Arc::new(RegexJob {
                    receiver: std::sync::Mutex::new(receiver),
                    task,
                    finished: std::sync::atomic::AtomicBool::new(false),
                }))
            }
            Err(error) => self.error = Some(format!("Could not start regex search: {error}")),
        }
    }
    fn poll_regex(&mut self) {
        let Some(job) = self.pending.as_ref() else {
            return;
        };
        let result = match crate::lock_util::recover(&job.receiver).try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err("Search stopped before returning results. Retry to search again.".into())
            }
        };
        job.finished
            .store(true, std::sync::atomic::Ordering::Release);
        self.pending = None;
        let initial_match = self.initial_match.take();
        match result {
            Ok((ranges, limited)) => {
                self.matches = ranges;
                self.update_matching_line_count();
                self.limited = limited;
                self.current = 0;
                self.reveal = !self.matches.is_empty();
                self.apply_initial_match(initial_match);
                self.error = None;
            }
            Err(error) => {
                self.matches.clear();
                self.matching_line_count = 0;
                self.error = Some(error);
            }
        }
    }
    /// Called after both panes render: hidden/closed views must not retain jobs.
    pub fn retire_unused(ctx: &egui::Context) {
        for side in ["left", "right"] {
            for kind in ["text_preview", "pdf-page-text"] {
                let id = Id::new((kind, side)).with("find");
                if let Some(mut state) = ctx.data(|data| data.get_temp::<Self>(id))
                    && state.last_used != ctx.cumulative_frame_nr()
                    && (state.pending.is_some() || state.ready_at.is_some())
                {
                    state.cancel_pending();
                    state.ready_at = None;
                    state.error = Some(
                        "Search paused while this preview is hidden. Retry to search again.".into(),
                    );
                    ctx.data_mut(|data| data.insert_temp(id, state));
                }
            }
        }
    }

    fn update(&mut self, path: &Path, galley: &Arc<Galley>) {
        let same_allocation = self
            .galley
            .as_ref()
            .is_some_and(|old| Arc::ptr_eq(old, galley));
        let changed = self.path != path
            || (!same_allocation
                && self
                    .galley
                    .as_ref()
                    .is_none_or(|old| old.text() != galley.text()));
        let initial_match = self.initial_match.take_if(|_| self.galley.is_none());
        self.path = path.to_path_buf();
        self.galley = Some(galley.clone());
        if changed {
            self.reindex();
            if self.regex {
                self.initial_match = initial_match;
            } else {
                self.apply_initial_match(initial_match);
            }
        }
    }

    fn can_step(&self, forward: bool) -> bool {
        !self.matches.is_empty()
            && (!self.stop_at_edges
                || if forward {
                    self.current + 1 < self.matches.len()
                } else {
                    self.current > 0
                })
    }

    fn step(&mut self, forward: bool) {
        if !self.can_step(forward) {
            return;
        }
        self.current = if forward {
            (self.current + 1) % self.matches.len()
        } else {
            (self.current + self.matches.len() - 1) % self.matches.len()
        };
        self.reveal = true;
    }

    pub fn toolbar(ui: &mut Ui, id: Id, path: &Path, galley: &Arc<Galley>) -> Self {
        let state = ui
            .ctx()
            .data(|data| data.get_temp::<Self>(id).unwrap_or_default());
        Self::toolbar_owned(ui, id, path, galley, state, "Find in preview")
    }

    /// The caller owns the returned state; dropping it cancels pending search.
    /// Unlike `toolbar`/`save`, this does not retain a job in context memory.
    pub fn toolbar_owned(
        ui: &mut Ui,
        id: Id,
        path: &Path,
        galley: &Arc<Galley>,
        mut state: Self,
        label: &str,
    ) -> Self {
        state.update(path, galley);
        state.poll_regex();
        state.last_used = ui.ctx().cumulative_frame_nr();
        let field_id = id.with("query");
        let navigation = if ui.memory(|memory| memory.has_focus(field_id)) {
            ui.input_mut(|input| {
                if input.consume_key(egui::Modifiers::SHIFT, egui::Key::Enter)
                    || input.consume_key(egui::Modifiers::SHIFT, egui::Key::F3)
                {
                    Some(false)
                } else if input.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                    || input.consume_key(egui::Modifiers::NONE, egui::Key::F3)
                {
                    Some(true)
                } else {
                    None
                }
            })
        } else {
            None
        };
        if let Some(forward) = navigation {
            state.step(forward);
            ui.memory_mut(|memory| memory.request_focus(field_id));
        }
        ui.horizontal(|ui| {
            let response = ui.add(
                egui::TextEdit::singleline(&mut state.query)
                    .id(field_id)
                    .hint_text(label)
                    .char_limit(MAX_QUERY_CHARS)
                    .desired_width((ui.available_width() - 56.0).max(40.0)),
            );
            #[cfg(feature = "visual-qa")]
            ui.ctx()
                .data_mut(|data| data.insert_temp(id.with("query-control"), response.rect));
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, response.enabled(), label)
            });
            if response.changed() {
                state.reindex();
            }
            let clear = ui
                .add_enabled(!state.query.is_empty(), egui::Button::new("Clear"))
                .on_hover_text("Clear the preview query and matches; keep search options");
            #[cfg(any(test, feature = "visual-qa"))]
            ui.ctx()
                .data_mut(|data| data.insert_temp(id.with("clear-query"), clear.rect));
            if clear.clicked() {
                state.clear_query();
                ui.memory_mut(|memory| memory.request_focus(field_id));
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if ui
                .checkbox(&mut state.case_sensitive, "Match case")
                .changed()
            {
                state.reindex();
            }
            let smart = ui.checkbox(&mut state.smart_case, "Smart case")
                .on_hover_text("When Match case is off, uppercase characters anywhere in the query make it case-sensitive. Includes regex syntax; inline regex flags still apply.");
            #[cfg(feature = "visual-qa")]
            ui.ctx().data_mut(|data| data.insert_temp(id.with("smart-case-toggle"), smart.rect));
            if smart.changed() { state.reindex(); }
            let words = ui.checkbox(&mut state.whole_words, "Whole words")
                .on_hover_text("Unicode word boundaries: letters, numbers, marks and underscore belong to words. Applies to literal and regex search.");
            #[cfg(feature = "visual-qa")]
            ui.ctx().data_mut(|data| data.insert_temp(id.with("whole-words-toggle"), words.rect));
            if words.changed() {
                state.whole_line = false;
                state.reindex();
            }
            if ui.checkbox(&mut state.whole_line, "Whole line")
                .on_hover_text("Require the match to start and end at line boundaries.")
                .changed()
            {
                state.whole_words = false;
                state.reindex();
            }
            let regex = ui
                .checkbox(&mut state.regex, "Regex")
                .on_hover_text("Rust regex syntax; searches only displayed text");
            #[cfg(feature = "visual-qa")]
            ui.ctx()
                .data_mut(|data| data.insert_temp(id.with("regex-toggle"), regex.rect));
            if regex.changed() {
                state.literal_alternatives = false;
                state.reindex();
            }
            if ui.checkbox(&mut state.literal_alternatives, "Any literal")
                .on_hover_text("Separate literal alternatives with |, e.g. error | warning.")
                .changed()
            {
                state.regex = false;
                state.reindex();
            }
            if state.regex && ui
                .checkbox(&mut state.dot_all, "Dot matches newline")
                .on_hover_text("Let . span lines. Inline regex flags can override this setting.")
                .changed()
            {
                state.reindex();
            }
            if state.regex && ui
                .checkbox(&mut state.line_anchors, "Line anchors")
                .on_hover_text("Let ^ and $ match each line boundary, including Windows CRLF. Inline flags can override this setting.")
                .changed()
            {
                state.reindex();
            }
            let mut wrap = !state.stop_at_edges;
            let wrap_control = ui.checkbox(&mut wrap, "Wrap search")
                .on_hover_text("Continue at the opposite end of the collected matches. Disable to stop at the first or last result.");
            #[cfg(any(test, feature = "visual-qa"))]
            ui.ctx().data_mut(|data| data.insert_temp(id.with("wrap-toggle"), wrap_control.rect));
            #[cfg(not(any(test, feature = "visual-qa")))]
            let _ = wrap_control;
            // Navigation preference only: keep the selected match and in-flight search.
            state.stop_at_edges = !wrap;
            if state.pending.is_some() || state.ready_at.is_some() {
                if ui.button("Cancel search").clicked() {
                    state.cancel_pending();
                    state.ready_at = None;
                    state.error = Some("Search cancelled".into());
                }
            } else if state.regex && state.error.is_some() && ui.button("Retry").clicked() {
                state.reindex();
            }
            let previous = ui.add_enabled(state.can_step(false), egui::Button::new("Prev"));
            previous.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::Button,
                    previous.enabled(),
                    "Previous preview match",
                )
            });
            #[cfg(any(test, feature = "visual-qa"))]
            let previous_enabled = previous.enabled();
            if previous
                .on_hover_text("Previous match (Shift+Enter or Shift+F3 in search)")
                .clicked()
            {
                state.step(false);
            }
            let next = ui.add_enabled(state.can_step(true), egui::Button::new("Next"));
            next.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::Button,
                    next.enabled(),
                    "Next preview match",
                )
            });
            #[cfg(any(test, feature = "visual-qa"))]
            let next_enabled = next.enabled();
            if next.on_hover_text("Next match (Enter or F3 in search)").clicked() {
                state.step(true);
            }
            #[cfg(any(test, feature = "visual-qa"))]
            ui.ctx().data_mut(|data| data.insert_temp(id.with("navigation-enabled"), [previous_enabled, next_enabled]));
            let count = if state.pending.is_some() || state.ready_at.is_some() {
                "Searching…".to_string()
            } else if state.error.is_some() {
                "Search unavailable".to_string()
            } else if state.query.is_empty() {
                "Find text".to_string()
            } else if state.matches.is_empty() {
                "No matches".to_string()
            } else {
                format!(
                    "{} / {}{} · {}{} matching {}",
                    state.current + 1,
                    state.matches.len(),
                    if state.limited { "+" } else { "" },
                    if state.limited { "≥" } else { "" },
                    state.matching_line_count,
                    if state.matching_line_count == 1 { "line" } else { "lines" }
                )
            };
            let status = ui.label(&count);
            ui.ctx().accesskit_node_builder(status.id, |node| {
                node.set_role(egui::accesskit::Role::Status);
                node.set_live(egui::accesskit::Live::Polite);
                node.set_label(format!("Preview search: {count}"));
            });
        });
        state.match_list(ui, id);
        state.unmatched_line_list(ui, id);
        if let Some(error) = &state.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        state.start_regex(
            ui.ctx(),
            &crate::workload::global_handle(),
            std::time::Instant::now(),
        );
        if state.pending.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(50));
        }
        state
    }

    pub fn owns_input(ctx: &egui::Context, id: Id) -> bool {
        ctx.memory(|memory| {
            let filter = id.with("match-list-filter");
            memory.has_focus(id.with("query"))
                || memory.has_focus(filter)
                || memory.has_focus(filter.with("history").with("search"))
        })
    }

    fn match_list(&mut self, ui: &mut Ui, id: Id) {
        if self.matches.is_empty() {
            return;
        }
        let header = egui::CollapsingHeader::new("Match list").id_salt(id.with("match-list"));
        let _response = header.show(ui, |ui| {
            let filter_id = id.with("match-list-filter");
            let (older, newer) = if ui.memory(|memory| memory.has_focus(filter_id)) {
                ui.input_mut(|input| (
                    input.consume_key(egui::Modifiers::CTRL, egui::Key::P),
                    input.consume_key(egui::Modifiers::CTRL, egui::Key::N),
                ))
            } else {
                (false, false)
            };
            let recalled = (older || newer) && self.match_filter_history.recall(&mut self.match_filter, older);
            let clear_filter = !self.match_filter.query.is_empty()
                && ui.memory(|memory| memory.has_focus(filter_id))
                && ui.input_mut(|input| input.consume_key(egui::Modifiers::CTRL, egui::Key::U));
            if clear_filter {
                self.match_filter_history.remember(&self.match_filter);
                self.match_filter.query.clear();
            }
            let (up, down, previous_line, next_line, page_up, page_down, first, last, accept, hide_current) = if ui.memory(|memory| memory.has_focus(filter_id)) {
                ui.input_mut(|input| {
                    let plain = egui::Modifiers::NONE;
                    (
                        input.consume_key(plain, egui::Key::ArrowUp),
                        input.consume_key(plain, egui::Key::ArrowDown),
                        input.consume_key(egui::Modifiers::CTRL, egui::Key::PageUp),
                        input.consume_key(egui::Modifiers::CTRL, egui::Key::PageDown),
                        input.consume_key(plain, egui::Key::PageUp),
                        input.consume_key(plain, egui::Key::PageDown),
                        input.consume_key(egui::Modifiers::CTRL, egui::Key::Home),
                        input.consume_key(egui::Modifiers::CTRL, egui::Key::End),
                        input.consume_key(plain, egui::Key::Enter),
                        input.consume_key(egui::Modifiers::ALT, egui::Key::Delete),
                    )
                })
            } else {
                (false, false, false, false, false, false, false, false, false, false)
            };
            let filter = ui
                .add(
                    egui::TextEdit::singleline(&mut self.match_filter.query)
                        .id(filter_id)
                        .hint_text("Filter match snippets")
                        .char_limit(MatchFilter::MAX_CHARS),
                )
                .on_hover_text("Up/Down to choose a match, Page Up/Down to move by a screen, Ctrl+Page Up/Down to move between source lines, Ctrl+Home/End for first/last, Enter to jump, Alt+Delete to hide, Ctrl+U to clear this filter, Ctrl+P/N for filter history. Use 'word for exact text, 'word' for whole words, ^word or word$ for boundaries, !word, !'word', !^word or !word$ to exclude, | for alternatives, and \\ before spaces or literal filter operators.");
            filter.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, "Filter match snippets")
            });
            #[cfg(test)]
            ui.ctx()
                .data_mut(|data| data.insert_temp(filter_id, filter.rect));
            if filter.changed() {
                self.match_filter_history.reset_recall();
            }
            let chosen = self.match_filter_history.menu(ui, filter_id.with("history"), &mut self.match_filter);
            if chosen {
                ui.memory_mut(|memory| memory.request_focus(filter_id));
            }
            let order = ui.checkbox(&mut self.reverse_match_list, "Last match first");
            #[cfg(test)]
            ui.ctx().data_mut(|data| data.insert_temp(id.with("reverse-match-list"), order.rect));
            let order_changed = order.changed();
            let case_changed = excerpt_case_control(ui, filter_id, &mut self.match_filter.case);
            let syntax_changed = self.match_filter.syntax_control(ui, filter_id);
            let pause = ui.checkbox(&mut self.match_filter_paused, "Pause snippet filter");
            #[cfg(test)]
            ui.ctx().data_mut(|data| data.insert_temp(id.with("pause-match-filter"), pause.rect));
            let invert = ui.checkbox(&mut self.match_filter.invert, "Invert snippet filter");
            #[cfg(test)]
            ui.ctx().data_mut(|data| data.insert_temp(id.with("invert-match-filter"), invert.rect));
            let mut scope_changed = false;
            if let Some(line) = self.match_line_scope {
                let clear = ui.button(format!("Line {line} only · Show all lines"));
                #[cfg(test)]
                ui.ctx().data_mut(|data| data.insert_temp(id.with("clear-match-line-scope"), clear.rect));
                if clear.clicked() {
                    self.match_line_scope = None;
                    scope_changed = true;
                }
            }
            let one_per_line = ui.checkbox(&mut self.one_match_per_line, "One match per line")
                .on_hover_text("Keep the first eligible match on each source line in the list and its exports.");
            #[cfg(test)]
            ui.ctx().data_mut(|data| data.insert_temp(id.with("one-match-per-line"), one_per_line.rect));
            let filter_changed = recalled || clear_filter || filter.changed() || chosen || case_changed || syntax_changed || pause.changed() || invert.changed() || scope_changed || one_per_line.changed();
            if order_changed {
                self.match_list_cursor = 0;
            }
            if filter_changed {
                self.match_list_cursor = 0;
                self.filtered_match_rows = None;
            }
            if !self.hidden_match_batches.is_empty() || !self.redo_match_hides.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    let has_hidden = !self.hidden_match_batches.is_empty();
                    let restore = ui.add_enabled(has_hidden, egui::Button::new(format!("Restore {} hidden matches", self.hidden_match_rows.len())));
                    let undo = ui.add_enabled(has_hidden, egui::Button::new("Undo last hide"));
                    let redo = ui.add_enabled(!self.redo_match_hides.is_empty(), egui::Button::new("Redo hide"));
                    #[cfg(test)]
                    ui.ctx().data_mut(|data| {
                        data.insert_temp(id.with("restore-hidden-matches"), restore.rect);
                        data.insert_temp(id.with("undo-last-match-hide"), undo.rect);
                        data.insert_temp(id.with("redo-match-hide"), redo.rect);
                    });
                    if restore.clicked() {
                        self.hidden_match_rows.clear();
                        self.hidden_match_batches.clear();
                        self.redo_match_hides.clear();
                        self.filtered_match_rows = None;
                        self.match_list_cursor = 0;
                    } else if undo.clicked() && let Some(batch) = self.hidden_match_batches.pop() {
                        for index in &batch {
                            self.hidden_match_rows.remove(index);
                        }
                        self.redo_match_hides.push(batch);
                        self.filtered_match_rows = None;
                        self.match_list_cursor = 0;
                    } else if redo.clicked() && let Some(batch) = self.redo_match_hides.pop() {
                        self.hidden_match_rows.extend(batch.iter().copied());
                        self.hidden_match_batches.push(batch);
                        self.filtered_match_rows = None;
                        self.match_list_cursor = 0;
                    }
                });
            }
            let Some(galley) = &self.galley else {
                return;
            };
            let text = galley.text();
            let rows = self.match_rows.get_or_insert_with(|| {
                Arc::new(
                    match_positions(text, &self.matches)
                        .map(|(bytes, line, column, byte_column)| MatchRow {
                            start: bytes.start,
                            line_start: bytes.start + 1 - byte_column,
                            line,
                            column,
                        })
                        .collect(),
                )
            });
            let query = if self.match_filter_paused { "" } else { self.match_filter.query_text() };
            let move_scope = self.match_line_scope.is_some() && (previous_line || next_line);
            let mut line_scope_changed = false;
            let filtered = if query.is_empty() && self.hidden_match_rows.is_empty() && self.match_line_scope.is_none() && !self.one_match_per_line {
                None
            } else {
                if self.filtered_match_rows.is_none() || move_scope {
                    let regex = match self.match_filter.regex_pattern(query) {
                        Ok(regex) => regex,
                        Err(error) => {
                            ui.colored_label(ui.visuals().error_fg_color, error.to_string());
                            return;
                        }
                    };
                    let filter = crate::fuzzy::compile_excerpt_filter(query, self.match_filter.case, self.match_filter.literal);
                    let eligible = |index: usize, row: &MatchRow| {
                        if self.hidden_match_rows.contains(&index) { return false; }
                        if query.is_empty() { return true; }
                        let excerpt = row.excerpt(text);
                        regex.as_ref().map_or_else(|| filter(&excerpt), |pattern| pattern.is_match(&excerpt)) != self.match_filter.invert
                    };
                    if move_scope && let Some(line) = self.match_line_scope {
                        let backward = previous_line != self.reverse_match_list;
                        let mut rows = rows.iter().enumerate();
                        let candidate = |&(index, row): &(usize, &MatchRow)| {
                            (if backward { row.line < line } else { row.line > line }) && eligible(index, row)
                        };
                        let target = if backward { rows.rfind(candidate) } else { rows.find(candidate) };
                        if let Some((_, row)) = target {
                            self.match_line_scope = Some(row.line);
                            self.match_list_cursor = 0;
                            line_scope_changed = true;
                            ui.ctx().request_repaint();
                        }
                    }
                    let mut previous_line = None;
                    self.filtered_match_rows = Some(Arc::new(rows.iter().enumerate()
                        .filter(|&(index, row)| self.match_line_scope.is_none_or(|line| line == row.line) && eligible(index, row))
                        .filter(|&(_, row)| {
                            !self.one_match_per_line || previous_line.replace(row.line) != Some(row.line)
                        })
                        .map(|(index, _)| index)
                        .collect()));
                }
                self.filtered_match_rows.as_ref()
            };
            let count = filtered
                .as_ref()
                .map_or(rows.len(), |indices| indices.len());
            if count != rows.len() || self.limited {
                ui.label(match_list_status(count, rows.len(), self.hidden_match_rows.len(), self.limited));
            }
            if count == 0 {
                ui.label("No matching snippets");
                return;
            }
            let hide_listed = ui.button("Hide listed matches")
                .on_hover_text("Hide all matches in this list. Undo restores the group in one step.");
            #[cfg(test)]
            ui.ctx().data_mut(|data| data.insert_temp(id.with("hide-listed-matches"), hide_listed.rect));
            if hide_listed.clicked() {
                let batch = filtered.map_or_else(|| (0..count).collect(), |indices| indices.as_ref().clone());
                self.hidden_match_rows.extend(batch.iter().copied());
                self.hidden_match_batches.push(batch);
                self.redo_match_hides.clear();
                self.filtered_match_rows = None;
                self.match_list_cursor = 0;
                ui.ctx().request_repaint();
                return;
            }
            let reverse = self.reverse_match_list;
            let original_index = |position| {
                let position = if reverse { count - 1 - position } else { position };
                filtered
                    .as_ref()
                    .map_or(position, |indices| indices[position])
            };
            if let Some(indices) = filtered.as_ref() {
                let has_text = indices.iter().any(|&index| !self.matches[index].is_empty());
                for (unique, label, _control, help) in [
                    (false, "Copy listed matches", "copy-listed-matches", "Copy the matching text for the listed results in source order."),
                    (true, "Copy unique listed matches", "copy-unique-listed-matches", "Copy each distinct matching text once, in order of its first listed occurrence in the source."),
                ] {
                    let label = if self.limited { std::borrow::Cow::Owned(format!("{label} (partial)")) } else { std::borrow::Cow::Borrowed(label) };
                    let copy = ui.add_enabled(has_text, egui::Button::new(label.as_ref())).on_hover_text(help);
                    #[cfg(test)]
                    ui.ctx().data_mut(|data| data.insert_temp(id.with(_control), copy.rect));
                    if copy.clicked() {
                        let matches: Vec<_> = indices.iter().map(|&index| self.matches[index].clone()).collect();
                        ui.ctx().copy_text(matching_text(text, &matches, unique));
                    }
                }
                let label = if self.limited {
                    "Copy listed lines (partial)"
                } else {
                    "Copy listed lines"
                };
                let copy = ui.button(label)
                    .on_hover_text("Copy each source line touched by a listed match once, in source order.");
                #[cfg(test)]
                ui.ctx().data_mut(|data| data.insert_temp(id.with("copy-listed-lines"), copy.rect));
                if copy.clicked() {
                    let matches: Vec<_> = indices.iter().map(|&index| self.matches[index].clone()).collect();
                    ui.ctx().copy_text(matching_lines(text, &matches, LineCopyOptions::default()));
                }
                let label = if self.limited {
                    "Copy listed context (partial)"
                } else {
                    "Copy listed context"
                };
                let context_id = id.with("copy-listed-context");
                let button = ui.button(label);
                #[cfg(test)]
                ui.ctx().data_mut(|data| data.insert_temp(context_id, button.rect));
                egui::Popup::menu(&button)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| {
                        let mut options = ui.ctx().data(|data| data.get_temp::<LineCopyOptions>(context_id))
                            .unwrap_or(LineCopyOptions { before: 1, after: 1, ..Default::default() });
                        options.context_controls(ui);
                        ui.checkbox(&mut options.separate_groups, "Separate groups with --");
                        ui.ctx().data_mut(|data| data.insert_temp(context_id, options));
                        let copy = ui.button("Copy lines");
                        #[cfg(test)]
                        ui.ctx().data_mut(|data| data.insert_temp(context_id.with("copy"), copy.rect));
                        if copy.clicked() {
                            let matches: Vec<_> = indices.iter().map(|&index| self.matches[index].clone()).collect();
                            ui.ctx().copy_text(matching_lines(text, &matches, options));
                            ui.close();
                        }
                    });
                let label = if self.limited {
                    "Copy listed locations (partial)"
                } else {
                    "Copy listed locations"
                };
                let copy = ui.button(label)
                    .on_hover_text("Copy 1-based line numbers and UTF-8 byte columns from the displayed text.");
                #[cfg(test)]
                ui.ctx().data_mut(|data| data.insert_temp(id.with("copy-listed-locations"), copy.rect));
                if copy.clicked() {
                    use std::fmt::Write;
                    let mut locations = String::new();
                    for &index in indices.iter() {
                        let row = &rows[index];
                        let _ = writeln!(locations, "{}:{}", row.line, row.start - row.line_start + 1);
                    }
                    ui.ctx().copy_text(locations);
                }
                let label = if self.limited {
                    "Copy listed line counts as CSV (partial)"
                } else {
                    "Copy listed line counts as CSV"
                };
                let counts = ui.button(label)
                    .on_hover_text("Count each listed match on the line where it starts.");
                #[cfg(test)]
                ui.ctx().data_mut(|data| data.insert_temp(id.with("copy-listed-line-counts"), counts.rect));
                if counts.clicked() {
                    use std::fmt::Write;
                    let mut counts = std::collections::BTreeMap::new();
                    for &index in indices.iter() {
                        *counts.entry(rows[index].line).or_insert(0usize) += 1;
                    }
                    let mut csv = String::from("line,listed_matches,partial\r\n");
                    for (line, count) in counts {
                        let _ = write!(csv, "{line},{count},{}\r\n", self.limited);
                    }
                    ui.ctx().copy_text(csv);
                }
                let label = if self.limited {
                    "Copy listed matches as JSONL (partial)"
                } else {
                    "Copy listed matches as JSONL"
                };
                let copy = ui.button(label)
                    .on_hover_text("Copy one JSON record per listed match with its text and coordinates.");
                #[cfg(test)]
                ui.ctx().data_mut(|data| data.insert_temp(id.with("copy-listed-json"), copy.rect));
                let error_id = id.with("listed-json-error");
                if copy.clicked() {
                    let matches: Vec<_> = indices.iter().map(|&index| self.matches[index].clone()).collect();
                    match matching_json_lines(text, &matches) {
                        Ok(json) => {
                            ui.ctx().copy_text(json);
                            ui.ctx().data_mut(|data| data.remove::<String>(error_id));
                        }
                        Err(error) => {
                            ui.ctx().data_mut(|data| data.insert_temp(error_id, error));
                        }
                    }
                }
                if let Some(error) = ui.ctx().data(|data| data.get_temp::<String>(error_id)) {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
            }
            let previous = self.match_list_cursor;
            let max_height = 144.0;
            let row_height = ui.spacing().interact_size.y;
            let stride = row_height + ui.spacing().item_spacing.y;
            let page_size = ((max_height / stride) as usize).max(1);
            self.match_list_cursor = if first {
                0
            } else if last {
                count - 1
            } else {
                (previous + usize::from(down) + usize::from(page_down) * page_size)
                    .saturating_sub(usize::from(up) + usize::from(page_up) * page_size)
                    .min(count - 1)
            };
            if !move_scope && (previous_line || next_line) && let Some(position) = adjacent_match_group(
                self.match_list_cursor, count, previous_line, |position| rows[original_index(position)].line,
            ) {
                self.match_list_cursor = position;
            }
            let mut hidden = hide_current.then(|| original_index(self.match_list_cursor));
            let mut picked = accept.then(|| original_index(self.match_list_cursor));
            let mut snippet_filter = None;
            let mut line_scope = None;
            let mut scroll = egui::ScrollArea::vertical()
                .id_salt(id.with("match-list-scroll"))
                .max_height(max_height);
            if filter_changed || order_changed || line_scope_changed {
                scroll = scroll.vertical_scroll_offset(0.0);
            } else if first || last || self.match_list_cursor != previous {
                let center = (self.match_list_cursor as f32 + 0.5) * stride;
                scroll = scroll.vertical_scroll_offset((center - max_height / 2.0).max(0.0));
            }
            scroll.show_rows(ui, row_height, count, |ui, visible| {
                for position in visible {
                    let index = original_index(position);
                    let row = &rows[index];
                    let excerpt = row.excerpt(text);
                    let response = ui.add(
                        egui::Button::selectable(
                            if filter.has_focus() {
                                self.match_list_cursor == position
                            } else {
                                self.current == index
                            },
                            format!("{}:{}  {excerpt}", row.line, row.column),
                        )
                        .truncate(),
                    );
                    #[cfg(test)]
                    ui.ctx().data_mut(|data| {
                        data.insert_temp(id.with(("match-list-row", index)), response.rect)
                    });
                    if response.clicked() {
                        picked = Some(index);
                    }
                    response.context_menu(|ui| {
                        let scope = ui.add_enabled(self.match_line_scope != Some(row.line), egui::Button::new("Show matches on this line"));
                        #[cfg(test)]
                        ui.ctx().data_mut(|data| data.insert_temp(id.with("scope-match-line"), scope.rect));
                        if scope.clicked() {
                            line_scope = Some(row.line);
                            ui.close();
                        }
                        let filter = ui.add_enabled(!excerpt.is_empty(), egui::Button::new("Filter by this snippet"));
                        #[cfg(test)]
                        ui.ctx().data_mut(|data| data.insert_temp(id.with("filter-by-snippet"), filter.rect));
                        if filter.clicked() {
                            let mut filter = self.match_filter.clone();
                            filter.set_snippet(&excerpt);
                            snippet_filter = Some(filter);
                            ui.close();
                        }
                        if let Some(filter) = self.match_filter.snippet_conditions_menu(ui, &excerpt, true) {
                            snippet_filter = Some(filter);
                        }
                        if ui.button("Hide match").clicked() {
                            hidden = Some(index);
                            ui.close();
                        }
                    });
                }
            });
            if let Some(line) = line_scope {
                self.match_line_scope = Some(line);
                self.filtered_match_rows = None;
                self.match_list_cursor = 0;
                ui.ctx().request_repaint();
            } else if let Some(filter) = snippet_filter {
                self.match_filter_history.remember(&self.match_filter);
                self.match_filter = filter;
                self.match_filter_paused = false;

                self.filtered_match_rows = None;
                self.match_list_cursor = 0;
                ui.memory_mut(|memory| memory.request_focus(filter_id));
                ui.ctx().request_repaint();
            } else if let Some(index) = hidden {
                if self.hidden_match_rows.insert(index) {
                    self.hidden_match_batches.push(vec![index]);
                    self.redo_match_hides.clear();
                }
                self.filtered_match_rows = None;
                ui.ctx().request_repaint();
            } else if let Some(index) = picked {
                self.match_filter_history.remember(&self.match_filter);
                self.current = index;
                self.reveal = true;
            }
        });
        #[cfg(test)]
        ui.ctx().data_mut(|data| {
            data.insert_temp(id.with("match-list-header"), _response.header_response.rect)
        });
    }

    fn unmatched_line_list(&mut self, ui: &mut Ui, id: Id) {
        if self.query.is_empty()
            || self.error.is_some()
            || self.pending.is_some()
            || self.ready_at.is_some()
        {
            return;
        }
        let _response = egui::CollapsingHeader::new("Non-matching lines")
            .id_salt(id.with("unmatched-lines"))
            .show(ui, |ui| {
                if self.limited {
                    ui.label("Narrow the search to identify non-matching lines.");
                    return;
                }
                let Some(galley) = &self.galley else {
                    return;
                };
                let text = galley.text();
                let rows = self
                    .unmatched_rows
                    .get_or_insert_with(|| Arc::new(unmatched_lines(text, &self.matches)));
                if rows.is_empty() {
                    ui.label("No non-matching lines");
                    return;
                }
                let row_height = ui.spacing().interact_size.y;
                egui::ScrollArea::vertical()
                    .id_salt(id.with("unmatched-lines-scroll"))
                    .max_height(144.0)
                    .show_rows(ui, row_height, rows.len(), |ui, visible| {
                        for index in visible {
                            let row = &rows[index];
                            let line = &text[row.bytes.clone()];
                            let end = line
                                .char_indices()
                                .nth(100)
                                .map_or(line.len(), |(byte, _)| byte);
                            let excerpt = crate::display_name::visible_controls(&line[..end]);
                            let suffix = if end < line.len() { "…" } else { "" };
                            let response = ui.add(
                                egui::Button::new(format!("{}  {excerpt}{suffix}", row.number))
                                    .truncate(),
                            );
                            #[cfg(test)]
                            ui.ctx().data_mut(|data| {
                                data.insert_temp(id.with(("unmatched-line", index)), response.rect)
                            });
                            if response.clicked() {
                                self.reveal_line = Some(row.start_char);
                                self.reveal = false;
                            }
                        }
                    });
            });
        #[cfg(test)]
        ui.ctx().data_mut(|data| {
            data.insert_temp(
                id.with("unmatched-lines-header"),
                _response.header_response.rect,
            )
        });
    }

    /// Underline the current match across wrapped rows without changing syntax colors.
    pub fn search_text_controls(
        &self,
        ui: &mut Ui,
        id: Id,
        save_available: Option<bool>,
        location_path: Option<&Path>,
    ) -> Option<SearchTextAction> {
        if self.query.is_empty() {
            return None;
        }
        let settled = self.error.is_none() && self.pending.is_none() && self.ready_at.is_none();
        let ready = settled && !self.limited;
        let enabled = ready && !self.matches.is_empty();
        let has_text_matches = ready && self.matches.iter().any(|range| !range.is_empty());
        let current = self
            .matches
            .get(self.current)
            .filter(|range| !range.is_empty());
        let mut context = None;
        let mut listed_context = None;
        let mut listed_unique = None;
        let mut fragments = None;
        let mut capture_action = None;
        let mut json_action = None;
        let mut save = false;
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(enabled, egui::Button::new("Copy matching lines"))
                .on_hover_text(
                    "Copy each matching line of the loaded preview once, in source order",
                )
                .on_disabled_hover_text(
                    "Requires a completed search with matches below the result limit",
                )
                .clicked()
            {
                context = Some(LineCopyOptions::default());
            }
            let only_matches = ui
                .add_enabled(has_text_matches, egui::Button::new("Copy only matches"))
                .on_hover_text("Copy the matching text, with a newline between matches");
            #[cfg(test)]
            ui.ctx()
                .data_mut(|data| data.insert_temp(id.with("copy-only-matches"), only_matches.rect));
            if only_matches.clicked() {
                fragments = Some((self.matches.as_slice(), false));
            }
            let current_match = ui
                .add_enabled(
                    settled && current.is_some(),
                    egui::Button::new("Copy current match"),
                )
                .on_hover_text("Copy the highlighted match");
            #[cfg(test)]
            ui.ctx().data_mut(|data| {
                data.insert_temp(id.with("copy-current-match"), current_match.rect);
            });
            if current_match.clicked() {
                fragments = current.map(|range| (std::slice::from_ref(range), false));
            }
            if self.regex {
                capture_action = self.capture_group_control(ui, id, enabled, save_available);
            }
            let button = ui.add_enabled(ready, egui::Button::new("Copy with context"));
            #[cfg(test)]
            ui.ctx()
                .data_mut(|data| data.insert_temp(id.with("copy-context-button"), button.rect));
            egui::Popup::menu(&button)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    let id = id.with("line-context");
                    let mut options = ui.ctx().data(|data| {
                        data.get_temp::<LineCopyOptions>(id)
                            .unwrap_or(LineCopyOptions {
                                before: 1,
                                after: 1,
                                ..Default::default()
                            })
                    });
                    options.context_controls(ui);
                    ui.checkbox(&mut options.invert, "Use non-matching lines");
                    ui.checkbox(&mut options.separate_groups, "Separate groups with --");
                    ui.ctx().data_mut(|data| data.insert_temp(id, options));
                    if ui
                        .add_enabled(
                            ready && (options.invert || enabled),
                            egui::Button::new("Copy lines"),
                        )
                        .clicked()
                    {
                        context = Some(options);
                        ui.close();
                    }
                    if ui
                        .add_enabled(has_text_matches, egui::Button::new("Copy unique matches"))
                        .clicked()
                    {
                        fragments = Some((self.matches.as_slice(), true));
                        ui.close();
                    }
                    let _positions = ui.collapsing("Export match positions", |ui| {
                        let copy = ui
                            .add_enabled(enabled, egui::Button::new("Copy matches as JSON Lines"))
                            .clicked();
                        let save_json = save_available.is_some_and(|available| {
                            ui.add_enabled(
                                available && enabled,
                                egui::Button::new("Save matches as JSON Lines"),
                            )
                            .clicked()
                        });
                        let mut copy_locations = None;
                        if let Some(path) = location_path {
                            for (label, include_line) in [
                                ("Copy file locations", false),
                                ("Copy Vim quickfix entries", true),
                            ] {
                                if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                                    copy_locations = Some((path, include_line, None));
                                }
                            }
                            if let Some(indices) = self.filtered_match_rows.as_ref().filter(|indices| !indices.is_empty()) {
                                let label = if self.limited {
                                    "Copy listed Vim quickfix entries (partial)"
                                } else {
                                    "Copy listed Vim quickfix entries"
                                };
                                let listed = ui.add_enabled(settled, egui::Button::new(label));
                                #[cfg(test)]
                                ui.ctx().data_mut(|data| data.insert_temp(id.with("copy-listed-quickfix"), listed.rect));
                                if listed.clicked() {
                                    copy_locations = Some((path, true, Some(indices)));
                                }
                            }
                        }
                        let error_id = id.with("match-position-error");
                        if copy || save_json || copy_locations.is_some() {
                            let text = self.galley.as_ref().map_or("", |galley| galley.text());
                            let result = if let Some((path, include_line, indices)) = copy_locations {
                                let listed = indices.map(|indices| {
                                    indices.iter().map(|&index| self.matches[index].clone()).collect::<Vec<_>>()
                                });
                                matching_file_locations(path, text, listed.as_deref().unwrap_or(&self.matches), include_line)
                            } else {
                                matching_json_lines(text, &self.matches)
                            };
                            match result {
                                Ok(json) => {
                                    let json = Arc::from(json);
                                    json_action = Some(if save_json {
                                        SearchTextAction::SaveJsonLines(json)
                                    } else {
                                        SearchTextAction::Copy(json)
                                    });
                                    ui.ctx().data_mut(|data| data.remove::<String>(error_id));
                                    ui.close();
                                }
                                Err(error) => {
                                    ui.ctx().data_mut(|data| data.insert_temp(error_id, error));
                                }
                            }
                        }
                        if let Some(error) = ui.ctx().data(|data| data.get_temp::<String>(error_id))
                        {
                            ui.colored_label(ui.visuals().error_fg_color, error);
                        }
                    });
                    #[cfg(test)]
                    ui.ctx().data_mut(|data| data.insert_temp(id.with("export-match-positions"), _positions.header_response.rect));
                    if let Some(available) = save_available {
                        if let Some(indices) = self
                            .filtered_match_rows
                            .as_ref()
                            .filter(|indices| !indices.is_empty())
                        {
                            let label = if self.limited {
                                "Save listed lines with context (partial)"
                            } else {
                                "Save listed lines with context"
                            };
                            let save_lines = ui.add_enabled(available && settled, egui::Button::new(label))
                                .on_hover_text("Uses the line counts, numbering and separators above for the listed matches.");
                            #[cfg(test)]
                            ui.ctx().data_mut(|data| data.insert_temp(id.with("save-listed-context"), save_lines.rect));
                            if save_lines.clicked() {
                                listed_context = Some((indices, LineCopyOptions { invert: false, ..options }));
                                save = true;
                                ui.close();
                            }
                            let label = if self.limited {
                                "Save unique listed matches (partial)"
                            } else {
                                "Save unique listed matches"
                            };
                            let has_text = indices.iter().any(|&index| !self.matches[index].is_empty());
                            let save_unique = ui.add_enabled(available && settled && has_text, egui::Button::new(label));
                            #[cfg(test)]
                            ui.ctx().data_mut(|data| data.insert_temp(id.with("save-unique-listed-matches"), save_unique.rect));
                            if save_unique.clicked() {
                                listed_unique = Some(indices);
                                save = true;
                                ui.close();
                            }
                            let label = if self.limited {
                                "Save listed matches as JSON Lines (partial)"
                            } else {
                                "Save listed matches as JSON Lines"
                            };
                            let save_listed =
                                ui.add_enabled(available && settled, egui::Button::new(label));
                            #[cfg(test)]
                            ui.ctx().data_mut(|data| {
                                data.insert_temp(id.with("save-listed-json"), save_listed.rect)
                            });
                            let error_id = id.with("save-listed-json-error");
                            if save_listed.clicked() {
                                let text = self.galley.as_ref().map_or("", |galley| galley.text());
                                let matches: Vec<_> = indices
                                    .iter()
                                    .map(|&index| self.matches[index].clone())
                                    .collect();
                                match matching_json_lines(text, &matches) {
                                    Ok(json) => {
                                        json_action =
                                            Some(SearchTextAction::SaveJsonLines(Arc::from(json)));
                                        ui.ctx().data_mut(|data| data.remove::<String>(error_id));
                                        ui.close();
                                    }
                                    Err(error) => {
                                        ui.ctx().data_mut(|data| data.insert_temp(error_id, error));
                                    }
                                }
                            }
                            if let Some(error) =
                                ui.ctx().data(|data| data.get_temp::<String>(error_id))
                            {
                                ui.colored_label(ui.visuals().error_fg_color, error);
                            }
                        }
                        let save_button = ui
                            .add_enabled(
                                available && ready && (options.invert || enabled),
                                egui::Button::new("Save lines to file"),
                            )
                            .on_hover_text("Uses the file name in Save output to file");
                        #[cfg(test)]
                        ui.ctx().data_mut(|data| {
                            data.insert_temp(id.with("save-search-lines"), save_button.rect)
                        });
                        if save_button.clicked() {
                            context = Some(options);
                            save = true;
                            ui.close();
                        }
                        let matches_button = ui
                            .add_enabled(
                                available && has_text_matches,
                                egui::Button::new("Save only matches"),
                            )
                            .on_hover_text("Save the matched text with a newline between matches");
                        #[cfg(test)]
                        ui.ctx().data_mut(|data| {
                            data.insert_temp(id.with("save-only-matches"), matches_button.rect)
                        });
                        if matches_button.clicked() {
                            fragments = Some((self.matches.as_slice(), false));
                            save = true;
                            ui.close();
                        }
                        let unique_button = ui.add_enabled(
                            available && has_text_matches,
                            egui::Button::new("Save unique matches"),
                        );
                        #[cfg(test)]
                        ui.ctx().data_mut(|data| {
                            data.insert_temp(id.with("save-unique-matches"), unique_button.rect)
                        });
                        if unique_button.clicked() {
                            fragments = Some((self.matches.as_slice(), true));
                            save = true;
                            ui.close();
                        }
                    }
                });
        });
        if json_action.is_some() {
            return json_action;
        }
        if capture_action.is_some() {
            return capture_action;
        }
        let text = self.galley.as_ref()?.text();
        let copied = if let Some((matches, unique)) = fragments {
            matching_text(text, matches, unique)
        } else if let Some(indices) = listed_unique {
            let matches: Vec<_> = indices
                .iter()
                .map(|&index| self.matches[index].clone())
                .collect();
            matching_text(text, &matches, true)
        } else if let Some((indices, options)) = listed_context {
            let matches: Vec<_> = indices
                .iter()
                .map(|&index| self.matches[index].clone())
                .collect();
            matching_lines(text, &matches, options)
        } else {
            matching_lines(text, &self.matches, context?)
        };
        (!copied.is_empty()).then(|| {
            let text = Arc::from(copied);
            if save {
                SearchTextAction::Save(text)
            } else {
                SearchTextAction::Copy(text)
            }
        })
    }

    fn capture_group_control(
        &self,
        ui: &mut Ui,
        id: Id,
        ready: bool,
        save_available: Option<bool>,
    ) -> Option<SearchTextAction> {
        let button = ui.add_enabled(ready, egui::Button::new("Extract capture group"));
        egui::Popup::menu(&button)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                let id = id.with("capture-group");
                let mut draft = ui
                    .ctx()
                    .data(|data| data.get_temp::<CaptureDraft>(id).unwrap_or_default());
                let mut changed = ui
                    .checkbox(&mut draft.use_template, "Use a template")
                    .changed();
                if draft.use_template {
                    changed |= ui
                        .checkbox(&mut draft.preserve_text, "Keep surrounding text")
                        .changed();
                }
                let case_sensitive = self.effective_case_sensitive();
                let boundary = MatchBoundary::from_options(self.whole_words, self.whole_line);
                if draft.pattern.as_ref().is_none_or(|pattern| {
                    pattern.query != self.query
                        || pattern.case_sensitive != case_sensitive
                        || pattern.boundary != boundary
                        || pattern.dot_all != self.dot_all
                        || pattern.line_anchors != self.line_anchors
                }) {
                    draft.pattern = Some(CapturePattern {
                        query: self.query.clone(),
                        case_sensitive,
                        boundary,
                        dot_all: self.dot_all,
                        line_anchors: self.line_anchors,
                        compiled: compile_search_pattern_with_lines(
                            &self.query,
                            case_sensitive,
                            true,
                            boundary,
                            self.dot_all,
                            self.line_anchors,
                        )
                        .map_err(|error| error.to_string()),
                    });
                    changed = true;
                }
                let pattern = &draft.pattern.as_ref()?.compiled;
                if let Ok(pattern) = pattern {
                    ui.collapsing("Available capture groups", |ui| {
                        egui::ScrollArea::vertical()
                            .max_height(108.0)
                            .show(ui, |ui| {
                                for (index, name) in pattern.capture_names().enumerate() {
                                    let number = index.to_string();
                                    let value = name.unwrap_or(&number);
                                    let label = match (index, name) {
                                        (0, _) => "0 · Entire match".into(),
                                        (_, Some(name)) => format!("{index} · {name}"),
                                        _ => number.clone(),
                                    };
                                    if draft.use_template {
                                        let reference = format!("${{{value}}}");
                                        let fits = draft.template.chars().count()
                                            + reference.chars().count()
                                            <= 128;
                                        if ui
                                            .add_enabled(fits, egui::Button::new(label))
                                            .on_hover_text(format!(
                                                "Append {reference} to the template"
                                            ))
                                            .clicked()
                                        {
                                            draft.template.push_str(&reference);
                                            changed = true;
                                        }
                                    } else if ui
                                        .selectable_label(draft.group == value, label)
                                        .clicked()
                                    {
                                        draft.group = value.to_owned();
                                        changed = true;
                                    }
                                }
                            });
                    });
                }
                let (input, hint) = if draft.use_template {
                    (&mut draft.template, "e.g. ${name},${id}")
                } else {
                    (&mut draft.group, "Group number or name")
                };
                changed |= ui
                    .add(
                        egui::TextEdit::singleline(input)
                            .char_limit(128)
                            .hint_text(hint),
                    )
                    .changed();
                let enabled = ready
                    && ((draft.use_template && draft.preserve_text) || !input.trim().is_empty());
                let galley = self.galley.as_ref()?;
                if changed
                    || draft
                        .preview
                        .as_ref()
                        .is_some_and(|preview| !preview.galley.ptr_eq(&Arc::downgrade(galley)))
                {
                    draft.preview = None;
                    draft.error = None;
                }
                let preview = ui
                    .add_enabled(enabled, egui::Button::new("Preview extracted text"))
                    .clicked();
                let copy = ui
                    .add_enabled(enabled, egui::Button::new("Copy extracted text"))
                    .clicked();
                let save = save_available.is_some_and(|available| {
                    ui.add_enabled(
                        available && enabled,
                        egui::Button::new("Save extracted text"),
                    )
                    .on_hover_text("Uses the file name in Save output to file")
                    .clicked()
                });
                if preview || copy || save {
                    let result = if let Some(preview) = &draft.preview {
                        Ok(preview.text.clone())
                    } else {
                        pattern
                            .as_ref()
                            .map_err(Clone::clone)
                            .and_then(|pattern| {
                                let text = galley.text();
                                if draft.use_template {
                                    capture_template_text(
                                        text,
                                        &self.matches,
                                        pattern,
                                        &draft.template,
                                        draft.preserve_text,
                                    )
                                } else {
                                    capture_group_text(
                                        text,
                                        &self.matches,
                                        pattern,
                                        draft.group.trim(),
                                    )
                                }
                            })
                            .map(Arc::<str>::from)
                    };
                    match result {
                        Ok(text) => {
                            draft.error = None;
                            draft.preview = Some(CapturePreview {
                                galley: Arc::downgrade(galley),
                                text: text.clone(),
                            });
                            if copy || save {
                                ui.ctx().data_mut(|data| data.insert_temp(id, draft));
                                ui.close();
                                return Some(if save {
                                    SearchTextAction::Save(text)
                                } else {
                                    SearchTextAction::Copy(text)
                                });
                            }
                        }
                        Err(message) => draft.error = Some(message),
                    }
                }
                if let Some(error) = &draft.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                if let Some(preview) = &draft.preview {
                    let (sample, clipped) = capture_preview_sample(&preview.text);
                    if sample.is_empty() {
                        ui.weak("The resulting text is empty");
                    } else {
                        egui::ScrollArea::vertical()
                            .max_height(150.0)
                            .show(ui, |ui| {
                                ui.monospace(sample);
                            });
                    }
                    if clipped {
                        ui.weak("Preview shows the first 2048 characters");
                    }
                }
                ui.ctx().data_mut(|data| data.insert_temp(id, draft));
                None
            })
            .and_then(|response| response.inner)
    }

    pub fn decorate(&mut self, ui: &Ui, origin: egui::Pos2, color: Color32) {
        let Some(galley) = &self.galley else {
            return;
        };
        if let Some(line) = self.reveal_line.take() {
            let cursor = CCursor {
                prefer_next_row: true,
                ..CCursor::new(line)
            };
            ui.scroll_to_rect_animation(
                galley
                    .pos_from_cursor(cursor)
                    .translate(origin.to_vec2())
                    .expand(4.0),
                Some(egui::Align::Center),
                egui::style::ScrollAnimation::none(),
            );
        }
        let Some(range) = self.matches.get(self.current) else {
            return;
        };
        let start_cursor = CCursor {
            prefer_next_row: true,
            ..CCursor::new(range.start)
        };
        let start = galley.layout_from_cursor(start_cursor);
        let end = galley.layout_from_cursor(CCursor::new(range.end));
        let start_rect = galley.pos_from_cursor(start_cursor);
        if self.reveal {
            ui.scroll_to_rect_animation(
                start_rect.translate(origin.to_vec2()).expand(4.0),
                Some(egui::Align::Center),
                egui::style::ScrollAnimation::none(),
            );
            self.reveal = false;
        }
        for row_index in start.row..=end.row {
            let Some(row) = galley.rows.get(row_index) else {
                break;
            };
            let left = if row_index == start.row {
                start_rect.left()
            } else {
                row.rect().left()
            };
            let right = if row_index == end.row {
                galley.pos_from_cursor(CCursor::new(range.end)).left()
            } else {
                row.rect().right()
            };
            let rect = Rect::from_min_max(
                egui::pos2(left, row.rect().bottom() - 2.0),
                egui::pos2(right.max(left + 2.0), row.rect().bottom()),
            );
            if ui.clip_rect().intersects(rect.translate(origin.to_vec2())) {
                ui.painter()
                    .rect_filled(rect.translate(origin.to_vec2()), 0.0, color);
            }
        }
    }

    pub fn save(self, ui: &Ui, id: Id) {
        ui.ctx().data_mut(|data| data.insert_temp(id, self));
    }
}

fn capture_preview_sample(text: &str) -> (&str, bool) {
    match text.char_indices().nth(2048) {
        Some((offset, _)) => (&text[..offset], true),
        None => (text, false),
    }
}

fn match_byte_ranges<'a>(
    text: &'a str,
    matches: &'a [Range<usize>],
) -> impl Iterator<Item = Range<usize>> + 'a {
    let mut chars = text.chars();
    let mut byte = 0;
    let mut previous_end = 0;
    matches.iter().map(move |range| {
        byte += chars
            .by_ref()
            .take(range.start - previous_end)
            .map(char::len_utf8)
            .sum::<usize>();
        let start = byte;
        byte += chars
            .by_ref()
            .take(range.len())
            .map(char::len_utf8)
            .sum::<usize>();
        previous_end = range.end;
        start..byte
    })
}

fn match_positions<'a>(
    text: &'a str,
    matches: &'a [Range<usize>],
) -> impl Iterator<Item = (Range<usize>, usize, usize, usize)> + 'a {
    let mut line = 1;
    let mut column = 1;
    let mut byte_column = 1;
    let mut previous_start = 0;
    match_byte_ranges(text, matches).map(move |range| {
        for character in text[previous_start..range.start].chars() {
            if character == '\n' {
                line += 1;
                column = 1;
                byte_column = 1;
            } else {
                column += 1;
                byte_column += character.len_utf8();
            }
        }
        previous_start = range.start;
        (range, line, column, byte_column)
    })
}

fn matching_file_locations(
    path: &Path,
    text: &str,
    matches: &[Range<usize>],
    include_line: bool,
) -> Result<String, String> {
    use std::fmt::Write;

    let path = path
        .to_str()
        .filter(|text| path.is_absolute() && !text.contains(['\r', '\n', '\0']))
        .ok_or("File locations require an absolute UTF-8 path without line breaks")?;
    let mut output = String::new();
    let mut previous_line = 0;
    let mut source_line = "";
    for (range, line, _, byte_column) in match_positions(text, matches) {
        let _ = write!(output, "{path}:{line}:{byte_column}");
        if include_line {
            if previous_line != line {
                let start = range.start - (byte_column - 1);
                let tail = &text[start..];
                source_line = tail
                    .split_once('\n')
                    .map_or(tail, |(line, _)| line.strip_suffix('\r').unwrap_or(line));
                previous_line = line;
            }
            if source_line.len() + 2 > crate::command_report::MAX_BYTES.saturating_sub(output.len())
            {
                return Err("Match locations exceed 4 MiB".into());
            }
            output.push(':');
            output.push_str(source_line);
        }
        output.push('\n');
        if output.len() > crate::command_report::MAX_BYTES {
            return Err("Match locations exceed 4 MiB".into());
        }
    }
    Ok(output)
}

fn matching_json_lines(text: &str, matches: &[Range<usize>]) -> Result<String, String> {
    #[derive(serde::Serialize)]
    struct MatchRecord<'a> {
        line: usize,
        column: usize,
        byte_start: usize,
        byte_end: usize,
        text: &'a str,
    }

    let mut output = String::new();
    for (range, line, column, _) in match_positions(text, matches) {
        let record = serde_json::to_string(&MatchRecord {
            line,
            column,
            byte_start: range.start,
            byte_end: range.end,
            text: &text[range],
        })
        .map_err(|error| error.to_string())?;
        if record.len() + 1 > crate::command_report::MAX_BYTES.saturating_sub(output.len()) {
            return Err("Match export exceeds 4 MiB".into());
        }
        output.push_str(&record);
        output.push('\n');
    }
    Ok(output)
}

fn matching_text(text: &str, matches: &[Range<usize>], unique: bool) -> String {
    let mut copied = String::new();
    let mut seen = std::collections::HashSet::new();
    for range in match_byte_ranges(text, matches).filter(|range| !range.is_empty()) {
        let matched = &text[range];
        if unique && !seen.insert(matched) {
            continue;
        }
        if !copied.is_empty() {
            copied.push('\n');
        }
        copied.push_str(matched);
    }
    copied
}

fn capture_group_text(
    text: &str,
    matches: &[Range<usize>],
    pattern: &regex::Regex,
    group: &str,
) -> Result<String, String> {
    let group = group.strip_prefix('$').unwrap_or(group);
    let index = group
        .parse::<usize>()
        .ok()
        .or_else(|| pattern.capture_names().position(|name| name == Some(group)))
        .filter(|&index| index < pattern.captures_len())
        .ok_or("No such capture group")?;
    capture_output(text, matches, pattern, false, |captures, line| {
        if let Some(value) = captures.get(index) {
            line.push_str(value.as_str());
        }
    })
}

fn capture_template_text(
    text: &str,
    matches: &[Range<usize>],
    pattern: &regex::Regex,
    template: &str,
    preserve_text: bool,
) -> Result<String, String> {
    // Use the same grammar as Captures::expand, including its longest
    // unbraced name, Unicode braced names, and escaped dollar signs.
    let mut missing_number = None;
    let mut missing_name = None;
    regex_automata::util::interpolate::string(
        template,
        |index, _| {
            if index >= pattern.captures_len() {
                missing_number.get_or_insert(index);
            }
        },
        |name| {
            let index = pattern
                .capture_names()
                .position(|candidate| candidate == Some(name));
            if index.is_none() && missing_name.is_none() {
                missing_name = Some(name.to_owned());
            }
            index
        },
        &mut String::new(),
    );
    if let Some(name) = missing_name {
        return Err(format!("No capture group named {name:?}"));
    }
    if let Some(index) = missing_number {
        return Err(format!("No capture group numbered {index}"));
    }
    capture_output(text, matches, pattern, preserve_text, |captures, line| {
        captures.expand(template, line);
    })
}

fn capture_output(
    text: &str,
    matches: &[Range<usize>],
    pattern: &regex::Regex,
    preserve_text: bool,
    render: impl Fn(&regex::Captures<'_>, &mut String),
) -> Result<String, String> {
    const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
    let mut extracted = String::new();
    let mut line = String::new();
    let mut previous_end = 0;
    for range in match_byte_ranges(text, matches) {
        if !preserve_text && range.is_empty() {
            continue;
        }
        let Some(captures) = pattern.captures_at(text, range.start) else {
            return Err("Search results changed. Run the search again.".into());
        };
        if captures
            .get(0)
            .is_none_or(|matched| matched.range() != range)
        {
            return Err("Search results changed. Run the search again.".into());
        }
        line.clear();
        render(&captures, &mut line);
        if preserve_text {
            let gap = &text[previous_end..range.start];
            if gap.len() + line.len() > MAX_OUTPUT_BYTES.saturating_sub(extracted.len()) {
                return Err("Transformed text exceeds 4 MiB".into());
            }
            extracted.push_str(gap);
            extracted.push_str(&line);
            previous_end = range.end;
        } else if !line.is_empty() {
            let separator = usize::from(!extracted.is_empty());
            if line.len() + separator > MAX_OUTPUT_BYTES.saturating_sub(extracted.len()) {
                return Err("Extracted text exceeds 4 MiB".into());
            }
            if separator != 0 {
                extracted.push('\n');
            }
            extracted.push_str(&line);
        }
    }
    if preserve_text {
        let tail = &text[previous_end..];
        if tail.len() > MAX_OUTPUT_BYTES.saturating_sub(extracted.len()) {
            return Err("Transformed text exceeds 4 MiB".into());
        }
        extracted.push_str(tail);
    } else if extracted.is_empty() {
        return Err("No nonempty text was extracted".into());
    }
    Ok(extracted)
}

fn lines_with_matches<'a>(
    text: &'a str,
    matches: &'a [Range<usize>],
) -> impl Iterator<Item = (&'a str, bool)> + 'a {
    let mut start = 0;
    let mut next = 0;
    text.split_inclusive('\n').map(move |line| {
        let end = start + line.chars().count();
        while matches
            .get(next)
            .is_some_and(|range| range.end < start || (range.end == start && !range.is_empty()))
        {
            next += 1;
        }
        let matched = matches.get(next).is_some_and(|range| {
            range.start < end || (range.start == end && range.is_empty() && !line.ends_with('\n'))
        });
        start = end;
        (line, matched)
    })
}

fn matching_lines(text: &str, matches: &[Range<usize>], options: LineCopyOptions) -> String {
    let mut copied = String::new();
    let mut last_line = None;
    let mut append = |index, line: &str| {
        if options.separate_groups && last_line.is_some_and(|last| index > last + 1) {
            copied.push_str("--\n");
        }
        last_line = Some(index);
        if options.numbered {
            use std::fmt::Write;
            let _ = write!(copied, "{}:", index + 1);
        }
        copied.push_str(line);
    };
    let mut before = std::collections::VecDeque::with_capacity(options.before);
    let mut after = 0;
    for (index, (line, matched)) in lines_with_matches(text, matches).enumerate() {
        if matched != options.invert {
            for (index, previous) in before.drain(..) {
                append(index, previous);
            }
            append(index, line);
            after = options.after;
        } else if after > 0 {
            append(index, line);
            after -= 1;
        } else if options.before > 0 {
            if before.len() == options.before {
                before.pop_front();
            }
            before.push_back((index, line));
        }
    }
    copied
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_and_regex_filters_preserve_edge_spaces() {
        let mut filter = MatchFilter::default();
        filter.set_snippet("  pending ");
        assert_eq!(filter.query_text(), "  pending ");
        let matches =
            crate::fuzzy::compile_excerpt_filter(filter.query_text(), filter.case, filter.literal);
        assert!(matches("log:  pending now"));
        assert!(!matches("log: pending now"));
        let narrower = filter.with_snippet_condition("now", false).unwrap();
        let matches = crate::fuzzy::compile_excerpt_filter(
            narrower.query_text(),
            narrower.case,
            narrower.literal,
        );
        assert!(matches("log:  pending now"));
        assert!(!matches("log:  pending"));
        assert!(!matches("log: pending now"));

        let regex = MatchFilter {
            query: "  pending +".into(),
            regex: true,
            ..Default::default()
        };
        let pattern = regex.regex_pattern(regex.query_text()).unwrap().unwrap();
        assert!(pattern.is_match("log:  pending now"));
        assert!(!pattern.is_match("log: pending now"));
        let spaces = MatchFilter {
            query: "  ".into(),
            literal: true,
            ..Default::default()
        };
        let mut history = MatchFilterHistory::default();
        history.remember(&spaces);
        let mut restored = MatchFilter::default();
        assert!(history.recall(&mut restored, true));
        assert!(restored == spaces);
    }

    #[test]
    fn snippet_conditions_preserve_alternatives_and_literal_operators() {
        let filter = MatchFilter {
            query: "^warn | ^error".into(),
            ..Default::default()
        };
        let required = filter
            .with_snippet_condition("skip | retry$", false)
            .unwrap();
        let matches =
            crate::fuzzy::compile_excerpt_filter(&required.query, required.case, required.literal);
        assert!(matches("warn skip | retry$"));
        assert!(matches("error skip | retry$"));
        assert!(!matches("info skip | retry$"));
        assert!(!matches("warn skip retry$"));
        let filter = filter
            .with_snippet_condition("skip | retry$", true)
            .unwrap();
        let matches =
            crate::fuzzy::compile_excerpt_filter(&filter.query, filter.case, filter.literal);
        assert!(matches("warn retry$"));
        assert!(!matches("warn skip | retry$"));
        assert!(!matches("error skip | retry$"));
        assert!(matches("error skip retry$"));
        assert!(!matches("info retry$"));

        let filter = MatchFilter {
            query: "a | b".into(),
            literal: true,
            ..Default::default()
        };
        let filter = filter.with_snippet_condition("done", true).unwrap();
        let matches =
            crate::fuzzy::compile_excerpt_filter(&filter.query, filter.case, filter.literal);
        assert!(matches("a | b pending"));
        assert!(!matches("a | b done"));
        assert!(!matches("a b pending"));
    }

    #[test]
    fn filter_history_keeps_modes_and_restores_the_full_draft() {
        use crate::fuzzy::ExcerptCase::{Ignore, Match};
        let mut history = MatchFilterHistory::default();
        let literal = MatchFilter {
            query: "ERR | WARN".into(),
            case: Ignore,
            literal: true,
            regex: false,
            invert: true,
        };
        let extended = MatchFilter {
            case: Match,
            literal: false,
            regex: true,
            invert: false,
            ..literal.clone()
        };
        history.remember(&literal);
        history.remember(&extended);
        let draft = MatchFilter {
            query: "draft".into(),
            ..Default::default()
        };
        let mut filter = draft.clone();
        assert!(history.recall(&mut filter, true));
        assert!(filter == extended);
        assert!(history.recall(&mut filter, true));
        assert!(filter == literal);
        assert!(filter.history_label().ends_with(", Inverted"));
        assert!(filter.with_snippet_condition("warn", false).is_none());
        assert!(history.recall(&mut filter, false));
        assert!(filter == extended);
        assert!(history.recall(&mut filter, false));
        assert!(filter == draft);
    }
    #[test]
    fn match_list_status_labels_partial_counts_and_manual_hides() {
        assert_eq!(
            match_list_status(0, 5, 2, true),
            "0 of 5 matches listed (partial search results) · 2 manually hidden"
        );
        assert_eq!(match_list_status(3, 5, 0, false), "3 of 5 matches listed");
    }

    fn line_options(before: usize, after: usize, numbered: bool, invert: bool) -> LineCopyOptions {
        LineCopyOptions {
            before,
            after,
            numbered,
            invert,
            ..Default::default()
        }
    }

    #[test]
    fn line_count_distinguishes_repeated_matches_from_multiline_matches() {
        let text = "α α\nstart\nfinish\nno match";
        let (ranges, _) = regex_matches(text, "α|start\nfinish", true, &|| false).unwrap();
        assert_eq!(ranges.len(), 3);
        let marked: Vec<_> = lines_with_matches(text, &ranges)
            .map(|(_, matched)| matched)
            .collect();
        assert_eq!(marked, [true, true, true, false]);
        let (repeated, _) = matches(text, "α", true);
        assert_eq!(repeated.len(), 2);
        assert_eq!(
            lines_with_matches(text, &repeated)
                .filter(|(_, matched)| *matched)
                .count(),
            1
        );
    }

    #[test]
    fn capture_preview_limits_display_at_a_unicode_boundary() {
        let text = "é".repeat(2048) + "尾";
        let (sample, clipped) = capture_preview_sample(&text);
        assert!(clipped);
        assert_eq!(sample, "é".repeat(2048));
        assert_eq!(capture_preview_sample("α\nβ"), ("α\nβ", false));
        assert_eq!(capture_preview_sample(""), ("", false));
    }

    #[test]
    fn capture_template_can_replace_matches_without_dropping_surrounding_text() {
        let text = "α id=42\r\nno match\nid=7";
        let query = r"id=(\d+)|\z";
        let pattern = compile_search_pattern(query, true, true, false).unwrap();
        let (ranges, _) = regex_matches(text, query, true, &|| false).unwrap();
        assert_eq!(
            capture_output(text, &ranges, &pattern, true, |captures, line| {
                captures.expand("[${1}]", line);
            })
            .unwrap(),
            "α [42]\r\nno match\n[7]"
        );
        let query = r"(?m)^";
        let pattern = compile_search_pattern(query, true, true, false).unwrap();
        let (ranges, _) = regex_matches(text, query, true, &|| false).unwrap();
        assert_eq!(
            capture_output(text, &ranges, &pattern, true, |_, line| line.push('>')).unwrap(),
            ">α id=42\r\n>no match\n>id=7"
        );
    }

    #[test]
    fn file_locations_use_source_lines_and_one_based_utf8_byte_columns() {
        let root = crate::testutil::TempDir::new();
        let path = root.path().join("source file.txt");
        let text = "é α\nβ α";
        let (ranges, _) = matches(text, "α", true);
        assert_eq!(
            matching_file_locations(&path, text, &ranges, false).unwrap(),
            format!("{}:1:4\n{}:2:4\n", path.display(), path.display())
        );
        assert!(matching_file_locations(Path::new("relative"), text, &ranges, false).is_err());
    }

    #[test]
    fn quickfix_entries_include_the_starting_line_and_repeat_it_for_each_match() {
        let temp = crate::testutil::TempDir::new();
        let path = temp.path().join("source.txt");
        let text = "é α α\r\nβ";
        let (ranges, _) = regex_matches(text, r"α(?:\r\nβ)?", true, &|| false).unwrap();
        let output = matching_file_locations(&path, text, &ranges, true).unwrap();
        assert_eq!(
            output,
            format!(
                "{}:1:4:é α α\n{}:1:7:é α α\n",
                path.display(),
                path.display()
            )
        );
    }

    #[test]
    fn json_lines_export_keeps_unicode_positions_multiline_matches_and_anchors() {
        let text = "é α\r\nβ tail";
        let (ranges, _) = regex_matches(text, r"α\r\nβ|$", true, &|| false).unwrap();
        let output = matching_json_lines(text, &ranges).unwrap();
        let records: Vec<serde_json::Value> = output
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            records,
            [
                serde_json::json!({"line": 1, "column": 3, "byte_start": 3, "byte_end": 9, "text": "α\r\nβ"}),
                serde_json::json!({"line": 2, "column": 7, "byte_start": 14, "byte_end": 14, "text": ""}),
            ]
        );
    }

    #[test]
    fn capture_templates_reject_unknown_groups_but_allow_escaped_and_optional_groups() {
        let text = "id=42 city=Zürich\nid=7";
        let query = r"id=(\d+)(?: city=(?P<city>[^\n]+))?";
        let pattern = compile_search_pattern(query, true, true, false).unwrap();
        let (ranges, _) = regex_matches(text, query, true, &|| false).unwrap();
        let expand = |template| capture_template_text(text, &ranges, &pattern, template, false);
        assert_eq!(
            expand("${1}:${city}:$$missing").unwrap(),
            "42:Zürich:$missing\n7::$missing"
        );
        assert_eq!(
            expand("$missing").unwrap_err(),
            "No capture group named \"missing\""
        );
        assert_eq!(expand("${99}").unwrap_err(), "No capture group numbered 99");
        assert!(expand("$1suffix").is_err());
        assert_eq!(expand("${1}suffix").unwrap(), "42suffix\n7suffix");
    }

    #[test]
    fn capture_templates_expand_multiple_groups_and_bound_the_output() {
        let text = "name=Zürich id=123\nname=Oslo id=456";
        let query = r"name=(?P<name>[^ ]+) id=(\d+)";
        let pattern = compile_search_pattern(query, true, true, false).unwrap();
        let (ranges, _) = regex_matches(text, query, true, &|| false).unwrap();
        assert_eq!(
            capture_output(text, &ranges, &pattern, false, |captures, line| {
                captures.expand("${name},${2},$$", line);
            })
            .unwrap(),
            "Zürich,123,$\nOslo,456,$"
        );

        let text = "x".repeat(MAX_REGEX_BYTES);
        let pattern = compile_search_pattern("(x+)", true, true, false).unwrap();
        let (ranges, _) = regex_matches(&text, "(x+)", true, &|| false).unwrap();
        let template = "$1".repeat(17);
        assert!(
            capture_output(&text, &ranges, &pattern, false, |captures, line| {
                captures.expand(&template, line);
            })
            .is_err()
        );
    }

    #[test]
    fn capture_group_export_keeps_original_anchors_unicode_and_optional_group_semantics() {
        let text = "α\norder:123 city=Zürich\norder:789\norder:456 city=Oslo";
        let query = r"(?m)^order:(\d+)(?: city=(?P<city>[^\n]+))?$";
        let pattern = compile_search_pattern(query, true, true, false).unwrap();
        let (ranges, _) = regex_matches(text, query, true, &|| false).unwrap();
        assert_eq!(
            capture_group_text(text, &ranges, &pattern, "$1").unwrap(),
            "123\n789\n456"
        );
        assert_eq!(
            capture_group_text(text, &ranges, &pattern, "city").unwrap(),
            "Zürich\nOslo"
        );
        assert!(capture_group_text(text, &ranges, &pattern, "missing").is_err());
    }

    #[test]
    fn match_list_excerpt_shows_bounded_unicode_context_on_the_source_line() {
        let prefix = "日".repeat(30);
        let suffix = "界".repeat(100);
        let text = format!("first\n{prefix}α\t{suffix}\r\nnext");
        let row = MatchRow {
            start: "first\n".len() + prefix.len(),
            line_start: "first\n".len(),
            line: 2,
            column: 31,
        };
        assert_eq!(
            row.excerpt(&text),
            format!(
                "…{}α{}{}…",
                "日".repeat(24),
                crate::display_name::visible_controls("\t"),
                "界".repeat(78)
            )
        );
        let short = MatchRow {
            start: 2,
            line_start: 0,
            line: 1,
            column: 3,
        };
        assert_eq!(short.excerpt("a α here\r\nnext"), "a α here");
        assert_eq!(MatchRow { start: 0, ..short }.excerpt("\nnext"), "");
    }

    #[test]
    fn keyboard_and_pointer_pick_original_indices_in_the_filtered_match_list() {
        let ctx = egui::Context::default();
        for theme in [egui::Theme::Dark, egui::Theme::Light] {
            ctx.style_mut_of(theme, |style| style.animation_time = 0.0);
        }
        let time = std::cell::Cell::new(0.0);
        let id = Id::new("match-list-test");
        let mut find = PreviewFind::with_query("α");
        let source = std::cell::Cell::new("first α\nsecond α\nsecond again α\nrest");
        let copied = std::cell::RefCell::new(None);
        let frame = |find: &mut PreviewFind, events| {
            time.set(time.get() + 0.1);
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(700.0, 450.0),
                    )),
                    time: Some(time.get()),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let galley = ui.fonts_mut(|fonts| {
                        fonts.layout_no_wrap(
                            source.get().into(),
                            egui::FontId::monospace(12.0),
                            Color32::WHITE,
                        )
                    });
                    find.update(Path::new("/source"), &galley);
                    find.match_list(ui, id);
                    find.unmatched_line_list(ui, id);
                },
            );
            for command in &output.platform_output.commands {
                if let egui::OutputCommand::CopyText(text) = command {
                    *copied.borrow_mut() = Some(text.clone());
                }
            }
            crate::testutil::discard_egui_output(output);
        };
        let click = |find: &mut PreviewFind, control| {
            let point = ctx.data(|data| data.get_temp::<Rect>(control).unwrap().center());
            let pointer = |pressed| egui::Event::PointerButton {
                pos: point,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            frame(find, vec![egui::Event::PointerMoved(point)]);
            frame(find, vec![pointer(true)]);
            frame(find, vec![pointer(false)]);
        };
        frame(&mut find, vec![]);
        click(&mut find, id.with("match-list-header"));
        frame(&mut find, vec![]);
        click(&mut find, id.with("match-list-filter"));
        frame(
            &mut find,
            vec![egui::Event::Text(
                r"^second\ α$ | ^second\ again\ α$ !first".into(),
            )],
        );
        assert_eq!(
            find.filtered_match_rows.as_deref().unwrap().as_slice(),
            &[1, 2]
        );
        assert_eq!(find.matches.len(), 3);
        assert_eq!(find.current_match(), Some(0));
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        find.reveal = false;
        let ctrl_key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::CTRL,
        };
        frame(&mut find, vec![ctrl_key(egui::Key::End)]);
        assert_eq!(find.match_list_cursor, 1);
        frame(&mut find, vec![key(egui::Key::PageUp)]);
        assert_eq!(find.match_list_cursor, 0);
        frame(&mut find, vec![key(egui::Key::PageDown)]);
        assert_eq!(find.match_list_cursor, 1);
        frame(&mut find, vec![ctrl_key(egui::Key::Home)]);
        assert_eq!(find.match_list_cursor, 0);
        frame(&mut find, vec![ctrl_key(egui::Key::PageDown)]);
        assert_eq!(find.match_list_cursor, 1);
        frame(&mut find, vec![ctrl_key(egui::Key::PageUp)]);
        assert_eq!(find.match_list_cursor, 0);
        frame(&mut find, vec![key(egui::Key::ArrowDown)]);
        assert_eq!(find.current_match(), Some(0));
        assert!(!find.reveal);
        frame(&mut find, vec![key(egui::Key::Enter)]);
        assert_eq!(find.current_match(), Some(2));
        assert!(find.reveal);
        let hide_key = egui::Event::Key {
            key: egui::Key::Delete,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::ALT,
        };
        frame(&mut find, vec![hide_key.clone()]);
        assert!(find.hidden_match_rows.contains(&2));
        assert_eq!(find.matches.len(), 3);
        assert_eq!(find.current_match(), Some(2));
        frame(&mut find, vec![key(egui::Key::Enter)]);
        assert_eq!(find.current_match(), Some(1));
        assert_eq!(
            find.filtered_match_rows.as_deref().unwrap().as_slice(),
            &[1]
        );
        click(&mut find, id.with("copy-listed-matches"));
        assert_eq!(copied.borrow().as_deref(), Some("α"));
        click(&mut find, id.with("copy-listed-locations"));
        assert_eq!(copied.borrow().as_deref(), Some("2:8\n"));
        click(&mut find, id.with("copy-listed-line-counts"));
        assert_eq!(
            copied.borrow().as_deref(),
            Some("line,listed_matches,partial\r\n2,1,false\r\n")
        );
        click(&mut find, id.with("copy-listed-lines"));
        assert_eq!(copied.borrow().as_deref(), Some("second α\n"));
        let context = id.with("copy-listed-context");
        click(&mut find, context);
        frame(&mut find, vec![]);
        click(&mut find, context.with("copy"));
        assert_eq!(
            copied.borrow().as_deref(),
            Some("first α\nsecond α\nsecond again α\n")
        );
        click(&mut find, id.with("copy-listed-json"));
        let record: serde_json::Value =
            serde_json::from_str(copied.borrow().as_deref().unwrap()).unwrap();
        assert_eq!(
            record,
            serde_json::json!({"line": 2, "column": 8, "byte_start": 16, "byte_end": 18, "text": "α"})
        );
        let query = find.match_filter.query.clone();
        let pause = id.with("pause-match-filter");
        click(&mut find, pause);
        assert!(find.match_filter_paused);
        assert_eq!(find.match_filter.query, query);
        assert_eq!(
            find.filtered_match_rows.as_deref().unwrap().as_slice(),
            &[0, 1]
        );
        click(&mut find, pause);
        assert!(!find.match_filter_paused);
        assert_eq!(
            find.filtered_match_rows.as_deref().unwrap().as_slice(),
            &[1]
        );
        let invert = id.with("invert-match-filter");
        click(&mut find, invert);
        assert_eq!(
            find.filtered_match_rows.as_deref().unwrap().as_slice(),
            &[0]
        );
        assert!(find.hidden_match_rows.contains(&2));
        click(&mut find, invert);
        assert_eq!(
            find.filtered_match_rows.as_deref().unwrap().as_slice(),
            &[1]
        );
        click(&mut find, id.with("match-list-filter"));
        frame(&mut find, vec![ctrl_key(egui::Key::U)]);
        assert!(find.match_filter.query.is_empty());
        assert_eq!(find.match_list_cursor, 0);
        assert_eq!(find.current_match(), Some(1));
        assert_eq!(find.query, "α");
        assert!(find.hidden_match_rows.contains(&2));
        assert_eq!(
            find.filtered_match_rows.as_deref().unwrap().as_slice(),
            &[0, 1]
        );
        frame(&mut find, vec![ctrl_key(egui::Key::P)]);
        assert_eq!(find.match_filter.query, query);
        assert_eq!(
            find.filtered_match_rows.as_deref().unwrap().as_slice(),
            &[1]
        );
        frame(&mut find, vec![ctrl_key(egui::Key::N)]);
        assert!(find.match_filter.query.is_empty());
        assert_eq!(find.current_match(), Some(1));
        let history = id.with("match-list-filter").with("history");
        find.match_filter_history.remember(&MatchFilter {
            query: "second unrelated".into(),
            ..Default::default()
        });
        click(&mut find, history);
        frame(&mut find, vec![]);
        frame(&mut find, vec![egui::Event::Text("second".into())]);
        assert_eq!(find.match_filter_history.menu_query, "second");
        assert!(find.match_filter.query.is_empty());
        frame(&mut find, vec![key(egui::Key::ArrowDown)]);
        assert_eq!(find.match_filter_history.menu_cursor, 1);
        frame(&mut find, vec![key(egui::Key::Enter)]);
        assert_eq!(find.match_filter.query, query);
        assert!(find.match_filter_history.menu_query.is_empty());
        assert_eq!(find.current_match(), Some(1));
        frame(&mut find, vec![hide_key]);
        assert_eq!(find.hidden_match_batches, [vec![2], vec![1]]);
        frame(&mut find, vec![]);
        click(&mut find, id.with("undo-last-match-hide"));
        frame(&mut find, vec![]);
        assert_eq!(find.hidden_match_batches, [vec![2]]);
        click(&mut find, id.with("undo-last-match-hide"));
        frame(&mut find, vec![]);
        assert!(find.hidden_match_rows.is_empty());
        click(&mut find, id.with("redo-match-hide"));
        frame(&mut find, vec![]);
        assert_eq!(find.hidden_match_batches, [vec![2]]);
        assert!(!find.hidden_match_rows.contains(&1));
        assert!(find.hidden_match_rows.contains(&2));
        assert_eq!(
            find.filtered_match_rows.as_deref().unwrap().as_slice(),
            &[1]
        );
        click(&mut find, id.with("restore-hidden-matches"));
        frame(&mut find, vec![]);
        assert!(find.hidden_match_rows.is_empty());
        assert!(find.hidden_match_batches.is_empty());
        assert!(find.redo_match_hides.is_empty());
        click(&mut find, id.with("hide-listed-matches"));
        assert_eq!(find.hidden_match_batches, [vec![1, 2]]);
        assert!(!find.hidden_match_rows.contains(&0));
        frame(&mut find, vec![]);
        click(&mut find, id.with("undo-last-match-hide"));
        assert!(find.hidden_match_rows.is_empty());
        frame(&mut find, vec![]);
        click(&mut find, id.with("redo-match-hide"));
        assert_eq!(find.hidden_match_batches, [vec![1, 2]]);
        frame(&mut find, vec![]);
        click(&mut find, id.with("restore-hidden-matches"));
        frame(&mut find, vec![]);
        click(&mut find, id.with("copy-listed-matches"));
        assert_eq!(copied.borrow().as_deref(), Some("α\nα"));
        click(&mut find, id.with("copy-unique-listed-matches"));
        assert_eq!(copied.borrow().as_deref(), Some("α"));
        click(&mut find, id.with("copy-listed-locations"));
        assert_eq!(copied.borrow().as_deref(), Some("2:8\n3:14\n"));
        click(&mut find, id.with("copy-listed-lines"));
        assert_eq!(
            copied.borrow().as_deref(),
            Some("second α\nsecond again α\n")
        );
        assert_eq!(
            find.filtered_match_rows.as_deref().unwrap().as_slice(),
            &[1, 2]
        );
        find.reveal = false;
        click(&mut find, id.with(("match-list-row", 1usize)));
        assert_eq!(find.current_match(), Some(1));
        assert!(find.reveal);
        click(&mut find, id.with("unmatched-lines-header"));
        frame(&mut find, vec![]);
        click(&mut find, id.with(("unmatched-line", 0usize)));
        assert_eq!(
            find.reveal_line,
            Some("first α\nsecond α\nsecond again α\n".chars().count())
        );
        assert_eq!(find.current_match(), Some(1));
        assert!(!find.reveal);
        click(&mut find, id.with("reverse-match-list"));
        assert!(find.reverse_match_list);
        click(&mut find, id.with("match-list-filter"));
        frame(&mut find, vec![key(egui::Key::Enter)]);
        assert_eq!(find.current_match(), Some(2));
        click(&mut find, id.with("copy-listed-locations"));
        assert_eq!(copied.borrow().as_deref(), Some("2:8\n3:14\n"));
        let open_row_menu = |find: &mut PreviewFind, index: usize| {
            let point = ctx.data(|data| {
                data.get_temp::<Rect>(id.with(("match-list-row", index)))
                    .unwrap()
                    .center()
            });
            frame(find, vec![egui::Event::PointerMoved(point)]);
            for pressed in [true, false] {
                frame(
                    find,
                    vec![egui::Event::PointerButton {
                        pos: point,
                        button: egui::PointerButton::Secondary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    }],
                );
            }
            frame(find, vec![]);
        };
        open_row_menu(&mut find, 2);
        click(&mut find, id.with("filter-by-snippet"));
        frame(&mut find, vec![]);
        assert!(find.match_filter.literal);
        assert_eq!(find.match_filter.query, "second again α");
        assert_eq!(
            find.filtered_match_rows.as_deref().unwrap().as_slice(),
            &[2]
        );
        find.match_filter.query = "^SECOND (?:again )?α$".into();
        find.match_filter.regex = true;
        find.match_filter.literal = false;
        find.match_filter.case = crate::fuzzy::ExcerptCase::Ignore;
        find.filtered_match_rows = None;
        frame(&mut find, vec![]);
        assert_eq!(
            find.filtered_match_rows.as_deref().unwrap().as_slice(),
            &[1, 2]
        );
        open_row_menu(&mut find, 1);
        click(&mut find, id.with("scope-match-line"));
        frame(&mut find, vec![]);
        assert_eq!(find.match_line_scope, Some(2));
        assert_eq!(
            find.filtered_match_rows.as_deref().unwrap().as_slice(),
            &[1]
        );
        click(&mut find, id.with("match-list-filter"));
        frame(&mut find, vec![ctrl_key(egui::Key::PageUp)]);
        assert_eq!(find.match_line_scope, Some(3));
        assert_eq!(
            find.filtered_match_rows.as_deref().unwrap().as_slice(),
            &[2]
        );
        frame(&mut find, vec![ctrl_key(egui::Key::PageDown)]);
        assert_eq!(find.match_line_scope, Some(2));
        frame(&mut find, vec![]);
        click(&mut find, id.with("clear-match-line-scope"));
        assert!(find.match_line_scope.is_none());
        assert_eq!(
            find.filtered_match_rows.as_deref().unwrap().as_slice(),
            &[1, 2]
        );
        find.match_filter.query = "[".into();
        find.filtered_match_rows = None;
        frame(&mut find, vec![]);
        assert!(find.filtered_match_rows.is_none());
        assert_eq!(find.matches.len(), 3);
        source.set("α α\nα\n");
        find.match_filter = MatchFilter::default();
        frame(&mut find, vec![]);
        click(&mut find, id.with("one-match-per-line"));
        assert_eq!(
            find.filtered_match_rows.as_deref().unwrap().as_slice(),
            &[0, 2]
        );
        find.hidden_match_rows.insert(0);
        find.filtered_match_rows = None;
        frame(&mut find, vec![]);
        assert_eq!(
            find.filtered_match_rows.as_deref().unwrap().as_slice(),
            &[1, 2]
        );
        assert_eq!(find.matches.len(), 3);
    }

    #[test]
    fn context_separator_marks_gaps_but_not_adjacent_or_overlapping_groups() {
        let text = "before\nmatch\nshared\nmatch\nafter\nskip\nbefore\nmatch";
        let (ranges, _) = matches(text, "match", true);
        let options = LineCopyOptions {
            separate_groups: true,
            ..line_options(1, 1, true, false)
        };
        assert_eq!(
            matching_lines(text, &ranges, options),
            "1:before\n2:match\n3:shared\n4:match\n5:after\n--\n7:before\n8:match"
        );
    }

    #[test]
    fn save_lines_emits_the_context_payload_without_a_clipboard_action() {
        let ctx = egui::Context::default();
        for theme in [egui::Theme::Dark, egui::Theme::Light] {
            ctx.style_mut_of(theme, |style| style.animation_time = 0.0);
        }
        let id = Id::new("save-preview-search");
        let mut find = PreviewFind::with_query("match");
        let source = std::cell::Cell::new("skip\nbefore\nmatch\nafter\nskip");
        let frame = |find: &mut PreviewFind, events| {
            let mut action = None;
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(700.0, 1000.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let galley = ui.fonts_mut(|fonts| {
                        fonts.layout_no_wrap(
                            source.get().into(),
                            egui::FontId::monospace(12.0),
                            Color32::WHITE,
                        )
                    });
                    find.update(Path::new("/output"), &galley);
                    action =
                        find.search_text_controls(ui, id, Some(true), Some(Path::new("/output")));
                },
            ));
            action
        };
        let click = |find: &mut PreviewFind, control| {
            let point = ctx.data(|data| data.get_temp::<Rect>(control).unwrap().center());
            let pointer = |pressed| egui::Event::PointerButton {
                pos: point,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            frame(find, vec![egui::Event::PointerMoved(point)]);
            frame(find, vec![pointer(true)]);
            frame(find, vec![pointer(false)])
        };
        assert!(frame(&mut find, vec![]).is_none());
        source.set("match\nMATCH\nmatch");
        assert!(frame(&mut find, vec![]).is_none());
        assert_eq!(find.matches.len(), 3);
        find.filtered_match_rows = Some(Arc::new(vec![0, 2]));
        assert!(click(&mut find, id.with("copy-context-button")).is_none());
        assert!(frame(&mut find, vec![]).is_none());
        let action = click(
            &mut find,
            id.with("line-context").with("save-unique-listed-matches"),
        );
        let Some(SearchTextAction::Save(text)) = action else {
            panic!("expected unique listed matches save action")
        };
        assert_eq!(&*text, "match");
        source.set("skip\nbefore\nmatch\nafter\nskip");
        assert!(frame(&mut find, vec![]).is_none());
        for (button, expected) in [
            ("save-search-lines", "before\nmatch\nafter\n"),
            ("save-only-matches", "match"),
            ("save-unique-matches", "match"),
        ] {
            assert!(click(&mut find, id.with("copy-context-button")).is_none());
            assert!(frame(&mut find, vec![]).is_none());
            let action = click(&mut find, id.with("line-context").with(button));
            assert!(matches!(action, Some(SearchTextAction::Save(text)) if &*text == expected));
            assert!(frame(&mut find, vec![]).is_none());
        }
        find.filtered_match_rows = Some(Arc::new(vec![0]));
        assert!(click(&mut find, id.with("copy-context-button")).is_none());
        assert!(frame(&mut find, vec![]).is_none());
        let action = click(
            &mut find,
            id.with("line-context").with("save-listed-context"),
        );
        assert!(
            matches!(action, Some(SearchTextAction::Save(text)) if &*text == "before\nmatch\nafter\n")
        );
        assert!(frame(&mut find, vec![]).is_none());
        assert!(click(&mut find, id.with("copy-context-button")).is_none());
        assert!(frame(&mut find, vec![]).is_none());
        let Some(SearchTextAction::SaveJsonLines(text)) =
            click(&mut find, id.with("line-context").with("save-listed-json"))
        else {
            panic!("expected listed JSON Lines save action");
        };
        let record: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            record,
            serde_json::json!({"line": 3, "column": 1, "byte_start": 12, "byte_end": 17, "text": "match"})
        );
        assert!(click(&mut find, id.with("copy-context-button")).is_none());
        assert!(frame(&mut find, vec![]).is_none());
        let positions = id.with("line-context");
        assert!(click(&mut find, positions.with("export-match-positions")).is_none());
        assert!(frame(&mut find, vec![]).is_none());
        let action = click(&mut find, positions.with("copy-listed-quickfix"));
        assert!(
            matches!(action, Some(SearchTextAction::Copy(text)) if &*text == "/output:3:1:match\n")
        );
    }

    #[test]
    fn copying_only_matches_preserves_unicode_repeats_and_multiline_text() {
        let text = "skip α, α\nβ end";
        let (ranges, _) = regex_matches(text, r"^|α(?:\nβ)?", true, &|| false).unwrap();
        assert_eq!(matching_text(text, &ranges, false), "α\nα\nβ");
        let (anchors, _) = regex_matches(text, r"^|$", true, &|| false).unwrap();
        assert!(matching_text(text, &anchors, false).is_empty());
    }

    #[test]
    fn unique_matches_keep_the_first_occurrence_and_preserve_case_distinctions() {
        let text = "β α β Α α";
        let (ranges, _) = regex_matches(text, r"\p{Greek}", true, &|| false).unwrap();
        assert_eq!(matching_text(text, &ranges, false), "β\nα\nβ\nΑ\nα");
        assert_eq!(matching_text(text, &ranges, true), "β\nα\nΑ");
    }

    #[test]
    fn matching_line_context_merges_overlaps_without_copying_unrelated_lines() {
        let text = "skip\r\nbefore\r\nmatch\nshared\nmatch\nafter\nskip\nbefore\nmatch";
        let (ranges, _) = matches(text, "match", true);
        assert_eq!(
            matching_lines(text, &ranges, line_options(1, 1, false, false)),
            "before\r\nmatch\nshared\nmatch\nafter\nbefore\nmatch"
        );
        let (single, _) = matches("match", "match", true);
        assert_eq!(
            matching_lines("match", &single, line_options(3, 3, false, false)),
            "match"
        );
        assert!(matching_lines(text, &[], line_options(3, 3, false, false)).is_empty());
        assert_eq!(
            matching_lines(text, &ranges, line_options(1, 0, false, false)),
            "before\r\nmatch\nshared\nmatch\nbefore\nmatch"
        );
        assert_eq!(
            matching_lines(text, &ranges, line_options(0, 1, false, false)),
            "match\nshared\nmatch\nafter\nmatch"
        );
    }

    #[test]
    fn unmatched_line_locations_skip_every_line_of_multiline_matches() {
        let source = "α\r\nstart\nend\n\nω";
        let ranges = [3..12];
        let rows = unmatched_lines(source, &ranges);
        let locations = rows
            .iter()
            .map(|row| (row.number, row.start_char, &source[row.bytes.clone()]))
            .collect::<Vec<_>>();
        assert_eq!(locations, [(1, 0, "α"), (4, 13, ""), (5, 14, "ω")]);
        assert_eq!(unmatched_lines(source, &[]).len(), 5);
    }

    #[test]
    fn inverted_copy_excludes_every_line_touched_by_a_match() {
        let text = "keep α\r\nmatch\ncontinued\nkeep β";
        let (ranges, _) = regex_matches(text, "match\ncontinued", true, &|| false).unwrap();
        assert_eq!(
            matching_lines(text, &ranges, line_options(0, 0, true, true)),
            "1:keep α\r\n4:keep β"
        );
        assert_eq!(
            matching_lines(text, &[], line_options(0, 0, false, true)),
            text
        );
    }

    #[test]
    fn numbered_copy_retains_source_positions_across_disjoint_context() {
        let text = "before\r\nmatch\r\nafter\nunused\nbefore\nmatch";
        let (ranges, _) = matches(text, "match", true);
        assert_eq!(
            matching_lines(text, &ranges, line_options(1, 1, true, false)),
            "1:before\r\n2:match\r\n3:after\n5:before\n6:match"
        );
    }

    #[test]
    fn matching_lines_keep_original_text_and_emit_each_touched_line_once() {
        let text = "é yes yes\r\nignored\nα\nlast";
        let (ranges, _) = matches(text, "yes", false);
        assert_eq!(
            matching_lines(text, &ranges, line_options(0, 0, false, false)),
            "é yes yes\r\n"
        );
        let (ranges, _) = regex_matches(text, "α\nlast$", true, &|| false).unwrap();
        assert_eq!(
            matching_lines(text, &ranges, line_options(0, 0, false, false)),
            "α\nlast"
        );
        let (ranges, _) = regex_matches(text, "t$", true, &|| false).unwrap();
        assert_eq!(
            matching_lines(text, &ranges, line_options(0, 0, false, false)),
            "last"
        );
        let (ranges, _) = regex_matches(text, "$", true, &|| false).unwrap();
        assert_eq!(
            matching_lines(text, &ranges, line_options(0, 0, false, false)),
            "last"
        );
    }

    #[test]
    fn whole_words_exclude_unicode_word_interiors_and_keep_character_offsets() {
        assert_eq!(
            matches_options(
                "cat catalog cat_name Cat 猫cat cat2 cat!",
                "cat",
                false,
                true
            )
            .0,
            [0..3, 21..24, 35..38]
        );
        assert_eq!(
            matches_options("ёж ёжик ЁЖ", "ёж", false, true).0,
            [0..2, 8..10]
        );
        assert!(
            matches_options("cafe\u{301}", "cafe", true, true)
                .0
                .is_empty()
        );
        assert_eq!(
            matches_options("[cat]", "cat", true, true).0,
            [Range { start: 1, end: 4 }]
        );
        assert!(matches_options("catalog", "cat", true, true).0.is_empty());
        assert_eq!(
            matches_options("catalog", "cat", true, false).0,
            [Range { start: 0, end: 3 }]
        );
    }

    #[test]
    fn whole_word_regex_groups_alternation_and_retains_limits() {
        let found = regex_matches_options(
            "catalog cat dog dogma",
            "cat|catalog|dog",
            true,
            MatchBoundary::Word,
            false,
            false,
            &|| false,
        )
        .unwrap()
        .0;
        assert_eq!(found, [0..7, 8..11, 12..15]);
        assert_eq!(
            regex_matches_options(
                "item-12 xitem-34 ITEM-56",
                r"item-\d+",
                false,
                MatchBoundary::Word,
                false,
                false,
                &|| false
            )
            .unwrap()
            .0,
            [0..7, 17..24]
        );
        assert!(
            regex_matches_options("abc", "[", true, MatchBoundary::Word, false, false, &|| {
                false
            })
            .is_err()
        );
        assert!(
            regex_matches_options("abc", "a", true, MatchBoundary::Word, false, false, &|| {
                true
            })
            .is_err()
        );
        assert!(
            regex_matches_options("abc", "", true, MatchBoundary::Word, false, false, &|| {
                false
            })
            .unwrap()
            .0
            .is_empty()
        );
    }

    #[test]
    fn whole_word_regex_keeps_trailing_free_spacing_comments_valid() {
        assert_eq!(
            regex_matches_options(
                "cat catalog",
                "(?x)cat # comment",
                true,
                MatchBoundary::Word,
                false,
                false,
                &|| false
            )
            .unwrap()
            .0,
            [Range { start: 0, end: 3 }]
        );
        assert!(
            regex_matches_options(
                "cat",
                "(?x)[ # broken",
                true,
                MatchBoundary::Word,
                false,
                false,
                &|| false
            )
            .is_err()
        );
    }

    #[test]
    fn whole_word_toggle_discards_pending_regex_results() {
        let ctx = egui::Context::default();
        let runtime = crate::workload::DeterministicWorkload::new(Default::default());
        let mut state = regex_state(&ctx, "item-12 xitem-34");
        state.start_regex(
            &ctx,
            &runtime.handle(),
            std::time::Instant::now() + std::time::Duration::from_secs(1),
        );
        assert!(runtime.run_next());
        state.whole_words = true;
        state.reindex();
        state.poll_regex();
        assert!(state.matches.is_empty());
        state.start_regex(
            &ctx,
            &runtime.handle(),
            std::time::Instant::now() + std::time::Duration::from_secs(1),
        );
        assert!(runtime.run_next());
        state.poll_regex();
        assert_eq!(state.matches, [Range { start: 0, end: 7 }]);
    }

    #[test]
    fn regex_unicode_anchors_capture_groups_and_zero_width_are_character_ranges() {
        let indexed =
            |text, query, sensitive| regex_matches(text, query, sensitive, &|| false).unwrap().0;
        assert_eq!(indexed("Ёж ёж", "ёж", false), [0..2, 3..5]);
        assert_eq!(indexed("Ёж ёж", "ёж", true), [Range { start: 3, end: 5 }]);
        assert_eq!(
            indexed("item-12\nITEM-34", r"item-(\d+)", false),
            [0..7, 8..15]
        );
        assert_eq!(indexed("ёж\né É", r"(?m)^", true), [0..0, 3..3]);
        assert_eq!(indexed("ёж\né É", r"$", true), [Range { start: 6, end: 6 }]);
        assert_eq!(
            indexed("a[x]", r"\[x\]", true),
            [Range { start: 1, end: 4 }]
        );
        assert!(indexed("abc", "", true).is_empty());
    }

    #[test]
    fn regex_errors_limits_and_cancellation_are_explicit() {
        for query in ["[", "(?<=a)b", "a{1000000000}"] {
            assert!(
                regex_matches("abc", query, true, &|| false).is_err(),
                "{query}"
            );
        }
        let nested = "(".repeat(40) + "a" + &")".repeat(40);
        assert!(regex_matches("a", &nested, true, &|| false).is_err());
        assert!(
            regex_matches(&"a".repeat(MAX_REGEX_BYTES + 1), "a", true, &|| false)
                .unwrap_err()
                .contains("256 KiB")
        );
        assert!(regex_matches("a", &"a".repeat(257), true, &|| false).is_err());
        assert!(
            regex_matches("a", "a", true, &|| true)
                .unwrap_err()
                .contains("cancelled")
        );
        let ticks = std::cell::Cell::new(0);
        assert!(
            regex_matches("a a a", "a", true, &|| {
                ticks.set(ticks.get() + 1);
                ticks.get() >= 4
            })
            .unwrap_err()
            .contains("cancelled")
        );
        let (ranges, limited) =
            regex_matches(&"я".repeat(MAX_MATCHES + 1), "(?:)", true, &|| false).unwrap();
        assert!(limited);
        assert_eq!(ranges.len(), MAX_MATCHES);
        assert_eq!(ranges.last(), Some(&(MAX_MATCHES - 1..MAX_MATCHES - 1)));
    }

    fn regex_state(ctx: &egui::Context, text: &str) -> PreviewFind {
        let mut state = PreviewFind {
            query: r"item-\d+".into(),
            regex: true,
            ..Default::default()
        };
        crate::testutil::discard_egui_output(ctx.run_ui(egui::RawInput::default(), |ui| {
            let galley = ui.ctx().fonts_mut(|fonts| {
                fonts.layout_job(egui::text::LayoutJob::simple(
                    text.into(),
                    egui::FontId::monospace(12.0),
                    Color32::WHITE,
                    400.0,
                ))
            });
            state.update(Path::new("/regex.txt"), &galley);
        }));
        state
    }

    #[test]
    fn dropping_owned_toolbar_state_cancels_queued_regex_without_context_retention() {
        let ctx = egui::Context::default();
        let runtime = crate::workload::DeterministicWorkload::new(Default::default());
        let mut state = regex_state(&ctx, "item-12");
        let id = Id::new("owned-find");
        let galley = state.galley.as_ref().unwrap().clone();
        // Queue on the deterministic runtime before rendering: a slow frame
        // must not let toolbar_owned submit this job to the global runtime.
        state.start_regex(
            &ctx,
            &runtime.handle(),
            std::time::Instant::now() + std::time::Duration::from_secs(1),
        );
        crate::testutil::discard_egui_output(ctx.run_ui(Default::default(), |ui| {
            state = PreviewFind::toolbar_owned(
                ui,
                id,
                Path::new("/regex.txt"),
                &galley,
                std::mem::take(&mut state),
                "Find in output",
            );
        }));
        assert!(state.pending.is_some());
        assert!(ctx.data(|data| data.get_temp::<PreviewFind>(id)).is_none());
        drop(state);
        assert_eq!(runtime.stats().cancelled, 1);
        assert!(!runtime.run_next());
    }

    #[test]
    fn regex_jobs_debounce_discard_old_results_and_preserve_normal_completion_counts() {
        let ctx = egui::Context::default();
        let runtime = crate::workload::DeterministicWorkload::new(Default::default());
        let mut state = regex_state(&ctx, "item-12 ITEM-34");
        state.start_regex(
            &ctx,
            &runtime.handle(),
            state.ready_at.unwrap() - std::time::Duration::from_millis(1),
        );
        assert_eq!(runtime.stats().queued, 0);
        state.start_regex(
            &ctx,
            &runtime.handle(),
            std::time::Instant::now() + std::time::Duration::from_secs(1),
        );
        assert!(runtime.run_next());
        state.query = "ITEM-34".into();
        state.reindex(); // an old result is waiting but must not be accepted
        state.poll_regex();
        assert!(state.matches.is_empty());
        state.start_regex(
            &ctx,
            &runtime.handle(),
            std::time::Instant::now() + std::time::Duration::from_secs(1),
        );
        assert!(runtime.run_next());
        state.poll_regex();
        assert_eq!(state.matches, [Range { start: 8, end: 15 }]);
        assert!(state.pending.is_none() && state.error.is_none());
        assert_eq!(runtime.stats().cancelled, 0);
    }

    #[test]
    fn hidden_previews_cancel_jobs_and_admission_failure_is_visible() {
        let ctx = egui::Context::default();
        let runtime = crate::workload::DeterministicWorkload::new(Default::default());
        let mut state = regex_state(&ctx, "item-12");
        state.start_regex(
            &ctx,
            &runtime.handle(),
            std::time::Instant::now() + std::time::Duration::from_secs(1),
        );
        state.last_used = u64::MAX;
        let id = Id::new(("text_preview", "right")).with("find");
        ctx.data_mut(|data| data.insert_temp(id, state));
        PreviewFind::retire_unused(&ctx);
        assert_eq!(runtime.stats().cancelled, 1);
        assert!(!runtime.run_next());
        let state = ctx.data(|data| data.get_temp::<PreviewFind>(id)).unwrap();
        assert!(state.pending.is_none() && state.error.as_deref().unwrap().contains("hidden"));
        let denied =
            crate::workload::DeterministicWorkload::new(crate::workload::SchedulerLimits {
                max_queued: 0,
                ..Default::default()
            });
        let mut state = regex_state(&ctx, "item-12");
        state.start_regex(
            &ctx,
            &denied.handle(),
            std::time::Instant::now() + std::time::Duration::from_secs(1),
        );
        assert!(state.pending.is_none() && state.ready_at.is_none());
        assert!(state.error.as_deref().unwrap().contains("queue is full"));
    }

    #[test]
    fn retiring_one_pane_keeps_the_other_job_and_abandonment_can_be_retried() {
        let ctx = egui::Context::default();
        let runtime = crate::workload::DeterministicWorkload::new(Default::default());
        let mut left = regex_state(&ctx, "item-12");
        let mut right = regex_state(&ctx, "item-34");
        left.start_regex(
            &ctx,
            &runtime.handle(),
            std::time::Instant::now() + std::time::Duration::from_secs(1),
        );
        right.start_regex(
            &ctx,
            &runtime.handle(),
            std::time::Instant::now() + std::time::Duration::from_secs(1),
        );
        left.last_used = ctx.cumulative_frame_nr();
        right.last_used = u64::MAX;
        let left_id = Id::new(("text_preview", "left")).with("find");
        let right_id = Id::new(("pdf-page-text", "right")).with("find");
        ctx.data_mut(|data| {
            data.insert_temp(left_id, left);
            data.insert_temp(right_id, right);
        });
        PreviewFind::retire_unused(&ctx);
        assert_eq!(runtime.stats().cancelled, 1);
        assert_eq!(runtime.stats().queued, 1);
        assert!(runtime.run_next());
        let mut left = ctx
            .data(|data| data.get_temp::<PreviewFind>(left_id))
            .unwrap();
        left.poll_regex();
        assert_eq!(left.matches.len(), 1);
        left.reindex();
        left.start_regex(
            &ctx,
            &runtime.handle(),
            std::time::Instant::now() + std::time::Duration::from_secs(1),
        );
        assert!(left.pending.as_ref().unwrap().task.cancel());
        left.poll_regex();
        assert!(left.pending.is_none());
        assert!(left.error.as_deref().unwrap().contains("stopped"));
        left.reindex();
        left.start_regex(
            &ctx,
            &runtime.handle(),
            std::time::Instant::now() + std::time::Duration::from_secs(1),
        );
        assert!(runtime.run_next());
        left.poll_regex();
        assert!(left.error.is_none());
        assert_eq!(left.matches.len(), 1);
    }

    #[test]
    fn clear_query_cancels_regex_and_preserves_options() {
        let ctx = egui::Context::default();
        let runtime = crate::workload::DeterministicWorkload::new(Default::default());
        let mut state = regex_state(&ctx, "item-12 item-34");
        state.smart_case = true;
        state.whole_words = true;
        state.stop_at_edges = true;
        state.start_regex(
            &ctx,
            &runtime.handle(),
            std::time::Instant::now() + std::time::Duration::from_secs(1),
        );
        assert!(state.pending.is_some());
        state.error = Some("stale error".into());
        state.clear_query();
        assert!(state.query.is_empty() && state.matches.is_empty());
        assert!(state.pending.is_none() && state.ready_at.is_none() && state.error.is_none());
        assert!(state.regex && state.smart_case && state.whole_words && state.stop_at_edges);
        assert_eq!(state.current, 0);
        assert!(!state.reveal && !state.limited);
        runtime.run_next();
        state.poll_regex();
        assert!(state.matches.is_empty());
    }

    #[test]
    fn clear_button_removes_matches_and_returns_focus_to_query() {
        let ctx = egui::Context::default();
        let id = Id::new("clear-preview-find-test");
        ctx.data_mut(|data| data.insert_temp(id, PreviewFind::with_query("one")));
        for frame in 0..4 {
            let mut input = egui::RawInput::default();
            if frame == 1 || frame == 2 {
                let rect = ctx
                    .data(|data| data.get_temp::<Rect>(id.with("clear-query")))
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
            crate::testutil::discard_egui_output(ctx.run_ui(input, |ui| {
                let galley = ui.ctx().fonts_mut(|fonts| {
                    fonts.layout_job(egui::text::LayoutJob::simple(
                        "one one".into(),
                        egui::FontId::monospace(12.0),
                        Color32::WHITE,
                        400.0,
                    ))
                });
                let state = PreviewFind::toolbar(ui, id, Path::new("/a"), &galley);
                if frame >= 2 {
                    assert!(state.query.is_empty() && state.matches.is_empty());
                    assert!(!state.can_step(true) && !state.can_step(false));
                    assert!(ui.memory(|memory| memory.has_focus(id.with("query"))));
                }
                state.save(ui, id);
            }));
        }
    }

    #[test]
    fn zero_width_regex_matches_draw_a_marker_without_modifying_text() {
        let ctx = egui::Context::default();
        let mut state = PreviewFind::default();
        let output =
            crate::testutil::take_egui_output(ctx.run_ui(egui::RawInput::default(), |ui| {
                let galley = ui.ctx().fonts_mut(|fonts| {
                    fonts.layout_job(egui::text::LayoutJob::simple(
                        "ёж".into(),
                        egui::FontId::monospace(12.0),
                        Color32::WHITE,
                        400.0,
                    ))
                });
                state.update(Path::new("/a"), &galley);
                state.matches = vec![Range { start: 2, end: 2 }];
                state.decorate(ui, egui::pos2(20.0, 20.0), Color32::RED);
                assert_eq!(galley.text(), "ёж");
            }));
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(rect) if rect.fill == Color32::RED && rect.rect.width() >= 2.0)));
    }

    #[test]
    fn literal_unicode_search_uses_character_offsets() {
        assert_eq!(matches("ёж É é [x]", "é", false).0, [3..4, 5..6]);
        let sensitive = matches("ёж É é [x]", "é", true).0;
        assert_eq!(sensitive.len(), 1);
        assert_eq!(sensitive[0], 5..6);
        let literal = matches("ёж É é [x]", "[x]", false).0;
        assert_eq!(literal.len(), 1);
        assert_eq!(literal[0], 7..10);
        assert!(matches("anything", "", false).0.is_empty());
        assert!(matches("anything", "missing", false).0.is_empty());
        let non_overlapping = matches("aaa", "aa", true).0;
        assert_eq!(non_overlapping.len(), 1);
        assert_eq!(non_overlapping[0], 0..2);
    }
    #[test]
    fn match_budget_is_explicit_and_navigation_wraps() {
        let (found, limited) = matches(&"я".repeat(MAX_MATCHES + 1), "я", false);
        assert_eq!(found.len(), MAX_MATCHES);
        assert!(limited);
        let mut state = PreviewFind {
            matches: vec![0..1, 2..3],
            ..Default::default()
        };
        state.step(false);
        assert_eq!(state.current, 1);
        state.step(true);
        assert_eq!(state.current, 0);
        state.matches.clear();
        state.step(false);
    }
    #[test]
    fn finding_a_distant_match_scrolls_the_preview_into_view() {
        let ctx = egui::Context::default();
        let mut state = PreviewFind::with_query("needle");
        let text = format!("{}needle", "line\n".repeat(200));
        let mut greatest_offset = 0.0_f32;
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600.0, 400.0),
                )),
                ..Default::default()
            };
            crate::testutil::discard_egui_output(ctx.run_ui(input, |ui| {
                let galley = ui.ctx().fonts_mut(|fonts| {
                    fonts.layout_job(egui::text::LayoutJob::simple(
                        text.clone(),
                        egui::FontId::monospace(12.0),
                        Color32::WHITE,
                        400.0,
                    ))
                });
                state.update(Path::new("/long.txt"), &galley);
                let scroll = egui::ScrollArea::vertical()
                    .id_salt("find-scroll")
                    .max_height(100.0)
                    .show(ui, |ui| {
                        let response = ui.add(egui::Label::new(galley));
                        state.decorate(ui, response.rect.min, Color32::WHITE);
                    });
                greatest_offset = greatest_offset.max(scroll.state.offset.y);
            }));
        }
        assert!(
            greatest_offset > 100.0,
            "the distant match must become visible"
        );
        assert!(!state.reveal);
    }

    #[test]
    fn formatted_search_indexes_visible_text_and_skips_hidden_html() {
        let ctx = egui::Context::default();
        crate::testutil::discard_egui_output(ctx.run_ui(egui::RawInput::default(), |ui| {
            let job = crate::document_preview::layout(
                "<script>hidden</script><p>Visible Ёж</p>",
                crate::document_preview::DocumentKind::Html,
                Color32::WHITE,
                300.0,
            );
            let galley = ui.ctx().fonts_mut(|fonts| fonts.layout_job(job));
            let mut state = PreviewFind::with_query("hidden");
            state.update(Path::new("/a.html"), &galley);
            assert!(state.matches.is_empty());
            state.query = "ёж".into();
            state.reindex();
            assert_eq!(state.matches.len(), 1);
        }));
    }

    #[test]
    fn pdf_query_transfer_keeps_smart_case_instead_of_freezing_effective_case() {
        let ctx = egui::Context::default();
        crate::testutil::discard_egui_output(ctx.run_ui(Default::default(), |ui| {
            let galley = ui.painter().layout_no_wrap(
                "foo Foo FOO ёж Ёж ЁЖ".into(),
                egui::FontId::monospace(12.0),
                Color32::WHITE,
            );
            let mut state = PreviewFind::with_query_options(
                "foo",
                false,
                false,
                MatchBoundary::Word,
                true,
                false,
                false,
            );
            state.update(Path::new("/book.pdf"), &galley);
            assert_eq!(state.matches.len(), 3);
            assert!(state.smart_case && !state.case_sensitive && state.whole_words);
            state.query = "Foo".into();
            state.reindex();
            assert_eq!(state.matches.len(), 1);
            state.query = "Ёж".into();
            state.reindex();
            assert_eq!(state.matches.len(), 1);
            state.query = "ёж".into();
            state.reindex();
            assert_eq!(state.matches.len(), 3);
        }));
    }

    #[test]
    fn smart_case_uses_unicode_uppercase_and_manual_match_case_overrides_it() {
        let ctx = egui::Context::default();
        crate::testutil::discard_egui_output(ctx.run_ui(Default::default(), |ui| {
            let galley = ui.painter().layout_no_wrap(
                "foo Foo FOO ёж Ёж ЁЖ".into(),
                egui::FontId::monospace(12.0),
                Color32::WHITE,
            );
            for (query, smart_case, case_sensitive, expected) in [
                ("foo", false, false, 3),
                ("Foo", false, false, 3),
                ("foo", true, false, 3),
                ("Foo", true, false, 1),
                ("ёж", true, false, 3),
                ("Ёж", true, false, 1),
                ("foo", true, true, 1),
            ] {
                let mut state = PreviewFind {
                    query: query.into(),
                    smart_case,
                    case_sensitive,
                    ..Default::default()
                };
                state.update(Path::new("/a.txt"), &galley);
                assert_eq!(
                    state.matches.len(),
                    expected,
                    "{query}, smart={smart_case}, manual={case_sensitive}"
                );
            }
        }));
    }

    #[test]
    fn whole_line_matches_literal_crlf_and_groups_regex_alternation() {
        let source = " α\r\nα\r\nβ\nxβ\nα.β";
        assert_eq!(
            literal_matches(source, "α", true, MatchBoundary::Line).0,
            [4..5]
        );
        assert_eq!(
            literal_matches(source, "α.β", true, MatchBoundary::Line).0,
            [12..15]
        );
        let query = "(α|β)";
        let (ranges, _) = regex_matches_options(
            source,
            query,
            true,
            MatchBoundary::Line,
            false,
            false,
            &|| false,
        )
        .unwrap();
        assert_eq!(ranges, [4..5, 7..8]);
        let pattern =
            compile_search_pattern_with_lines(query, true, true, MatchBoundary::Line, false, false)
                .unwrap();
        assert_eq!(
            capture_group_text(source, &ranges, &pattern, "1").unwrap(),
            "α\nβ"
        );
        assert!(
            compile_search_pattern_with_lines(
                "(?x)α # comment",
                true,
                true,
                MatchBoundary::Line,
                false,
                false
            )
            .unwrap()
            .is_match(source)
        );
    }

    #[test]
    fn line_anchors_match_crlf_without_changing_source_offsets() {
        let source = "α\r\nβ\r\nβ\nγ";
        let (ranges, limited) = regex_matches_options(
            source,
            "^(β)$",
            true,
            MatchBoundary::Anywhere,
            false,
            true,
            &|| false,
        )
        .unwrap();
        assert!(!limited);
        assert_eq!(ranges, [3..4, 6..7]);
        let locations =
            matching_file_locations(Path::new("/report"), source, &ranges, true).unwrap();
        assert_eq!(locations, "/report:2:1:β\n/report:3:1:β\n");

        let pattern = compile_search_pattern_with_lines(
            "^(β)$",
            true,
            true,
            MatchBoundary::Anywhere,
            false,
            true,
        )
        .unwrap();
        assert_eq!(
            capture_group_text(source, &ranges, &pattern, "1").unwrap(),
            "β\nβ"
        );

        let endings = compile_search_pattern_with_lines(
            "$",
            true,
            true,
            MatchBoundary::Anywhere,
            false,
            true,
        )
        .unwrap();
        assert_eq!(
            endings
                .find_iter("α\r\nβ")
                .map(|hit| hit.start())
                .collect::<Vec<_>>(),
            [2, 6]
        );
    }

    #[test]
    fn pdf_literal_alternatives_retain_match_order_after_page_handoff() {
        let ctx = egui::Context::default();
        let galley = regex_state(&ctx, "α.β\nother\nWARN").galley.unwrap();
        let query = crate::pdf_search::Query {
            text: "α.β | warn".into(),
            literal_alternatives: true,
            ..Default::default()
        };
        let mut state = query.page_find().with_initial_match(1);
        state.update(Path::new("/document.pdf"), &galley);
        assert_eq!(state.matches, [0..3, 10..14]);
        assert_eq!(state.current_match(), Some(1));
    }

    #[test]
    fn initial_pdf_match_is_selected_in_both_literal_and_background_regex_search() {
        let ctx = egui::Context::default();
        let runtime = crate::workload::DeterministicWorkload::new(Default::default());
        let galley = regex_state(&ctx, "one hit\ntwo hit").galley.unwrap();
        for regex in [false, true] {
            let query = crate::pdf_search::Query {
                text: "hit".into(),
                regex,
                ..Default::default()
            };
            let mut state = query.page_find().with_initial_match(1);
            state.update(Path::new("/document.pdf"), &galley);
            if regex {
                state.start_regex(
                    &ctx,
                    &runtime.handle(),
                    std::time::Instant::now() + std::time::Duration::from_secs(1),
                );
                assert!(runtime.run_next());
                state.poll_regex();
            }
            assert_eq!(state.current_match(), Some(1));
            assert!(state.reveal);
            assert!(state.initial_match.is_none());
        }
    }

    #[test]
    fn line_anchors_survive_pdf_handoff_and_respect_inline_overrides() {
        let ctx = egui::Context::default();
        let runtime = crate::workload::DeterministicWorkload::new(Default::default());
        let source = "α\nβ\nγ";
        let galley = regex_state(&ctx, source).galley.unwrap();
        let query = crate::pdf_search::Query {
            text: "^β$".into(),
            regex: true,
            line_anchors: true,
            ..Default::default()
        };
        let mut state = query.page_find();
        state.update(Path::new("/document.pdf"), &galley);
        state.start_regex(
            &ctx,
            &runtime.handle(),
            std::time::Instant::now() + std::time::Duration::from_secs(1),
        );
        assert!(runtime.run_next());
        state.poll_regex();
        assert_eq!(state.matches, [Range { start: 2, end: 3 }]);
        assert!(
            !compile_search_pattern("^β$", true, true, false)
                .unwrap()
                .is_match(source)
        );
        assert!(
            !compile_search_pattern_with_lines(
                "(?-m:^β$)",
                true,
                true,
                MatchBoundary::Anywhere,
                false,
                true
            )
            .unwrap()
            .is_match(source)
        );
    }

    #[test]
    fn dot_all_restarts_pending_search_and_keeps_inline_overrides() {
        let ctx = egui::Context::default();
        let runtime = crate::workload::DeterministicWorkload::new(Default::default());
        let mut state = regex_state(&ctx, "α\nβ");
        let galley = state.galley.clone().unwrap();
        let query = crate::pdf_search::Query {
            text: "(α.β)".into(),
            regex: true,
            dot_all: true,
            ..Default::default()
        };
        let mut transferred = query.page_find();
        assert!(transferred.dot_all);
        transferred.update(Path::new("/document.pdf"), &galley);
        let now = std::time::Instant::now() + std::time::Duration::from_secs(1);
        transferred.start_regex(&ctx, &runtime.handle(), now);
        assert!(runtime.run_next());
        transferred.poll_regex();
        assert_eq!(transferred.matches, [Range { start: 0, end: 3 }]);

        state.query = query.text;
        state.reindex();
        let now = || std::time::Instant::now() + std::time::Duration::from_secs(1);
        state.start_regex(&ctx, &runtime.handle(), now());
        state.dot_all = true;
        state.reindex();
        assert!(!runtime.run_next());
        assert_eq!(runtime.stats().cancelled, 1);
        state.start_regex(&ctx, &runtime.handle(), now());
        assert!(runtime.run_next());
        state.poll_regex();
        assert_eq!(state.matches, [Range { start: 0, end: 3 }]);

        let pattern = compile_search_pattern_with_lines(
            &state.query,
            true,
            true,
            MatchBoundary::Anywhere,
            true,
            false,
        )
        .unwrap();
        assert_eq!(
            capture_group_text("α\nβ", &state.matches, &pattern, "1").unwrap(),
            "α\nβ"
        );
        assert!(
            !compile_search_pattern_with_lines(
                "(?-s:α.β)",
                true,
                true,
                MatchBoundary::Anywhere,
                true,
                false
            )
            .unwrap()
            .is_match("α\nβ")
        );
        assert!(
            !compile_search_pattern("α.β", true, true, false)
                .unwrap()
                .is_match("α\nβ")
        );
    }

    #[test]
    fn smart_case_changes_cancel_stale_regex_and_keep_inline_flags() {
        let ctx = egui::Context::default();
        let runtime = crate::workload::DeterministicWorkload::new(Default::default());
        let mut state = regex_state(&ctx, "foo Foo FOO foobar");
        state.query = "Foo".into();
        state.whole_words = true;
        state.reindex();
        let now = || std::time::Instant::now() + std::time::Duration::from_secs(1);
        state.start_regex(&ctx, &runtime.handle(), now());
        assert!(state.pending.is_some());
        state.smart_case = true;
        state.reindex();
        assert!(state.pending.is_none());
        assert!(!runtime.run_next());
        assert_eq!(runtime.stats().cancelled, 1);
        state.start_regex(&ctx, &runtime.handle(), now());
        assert!(runtime.run_next());
        state.poll_regex();
        assert_eq!(state.matches.len(), 1);
        assert_eq!(
            &state.galley.as_ref().unwrap().text()[state.matches[0].clone()],
            "Foo"
        );
        state.query = "(?i)Foo".into();
        state.reindex();
        state.start_regex(&ctx, &runtime.handle(), now());
        assert!(runtime.run_next());
        state.poll_regex();
        assert_eq!(state.matches.len(), 3);
    }

    #[test]
    fn wrap_toggle_keeps_current_result_and_disables_edges_for_buttons_and_f3() {
        let ctx = egui::Context::default();
        let id = Id::new("nowrap-find-test");
        ctx.data_mut(|data| data.insert_temp(id, PreviewFind::with_query("one")));
        for frame in 0..6 {
            let mut events = Vec::new();
            if frame == 1 || frame == 2 {
                let rect = ctx
                    .data(|data| data.get_temp::<Rect>(id.with("wrap-toggle")))
                    .unwrap();
                events = vec![
                    egui::Event::PointerMoved(rect.center()),
                    egui::Event::PointerButton {
                        pos: rect.center(),
                        button: egui::PointerButton::Primary,
                        pressed: frame == 1,
                        modifiers: Default::default(),
                    },
                ];
            } else if frame >= 3 {
                ctx.memory_mut(|memory| memory.request_focus(id.with("query")));
                let modifiers = egui::Modifiers {
                    shift: frame >= 4,
                    ..Default::default()
                };
                events = vec![
                    egui::Event::ModifiersChanged(modifiers),
                    egui::Event::Key {
                        key: egui::Key::F3,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers,
                    },
                ];
            }
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    events,
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1000.0, 500.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    let galley = ui.painter().layout_no_wrap(
                        "one two one".into(),
                        egui::FontId::monospace(12.0),
                        Color32::WHITE,
                    );
                    let mut state = PreviewFind::toolbar(ui, id, Path::new("/a.txt"), &galley);
                    if frame == 0 {
                        state.current = 1;
                    }
                    if frame >= 2 {
                        assert!(state.stop_at_edges);
                        assert_eq!(state.current, if frame < 4 { 1 } else { 0 });
                        assert_eq!(
                            ctx.data(
                                |data| data.get_temp::<[bool; 2]>(id.with("navigation-enabled"))
                            ),
                            Some(if frame < 4 {
                                [true, false]
                            } else {
                                [false, true]
                            })
                        );
                    }
                    assert_eq!(state.matches.len(), 2);
                    state.save(ui, id);
                },
            ));
        }
        let mut empty = PreviewFind {
            stop_at_edges: true,
            ..Default::default()
        };
        empty.step(true);
        empty.step(false);
        assert!(!empty.can_step(true) && !empty.can_step(false));
        empty.matches.push(0..1);
        assert!(!empty.can_step(true) && !empty.can_step(false));
    }

    #[test]
    fn f3_navigates_both_directions_wraps_and_does_not_consume_without_focus() {
        let ctx = egui::Context::default();
        let id = Id::new("f3-find-test");
        ctx.data_mut(|data| data.insert_temp(id, PreviewFind::with_query("one")));
        for (frame, focused, shift, expected) in [
            (0, false, false, 0),
            (1, true, false, 1),
            (2, true, false, 0),
            (3, true, true, 1),
            (4, true, true, 0),
            (5, false, false, 0),
        ] {
            if focused {
                ctx.memory_mut(|memory| memory.request_focus(id.with("query")));
            } else {
                ctx.memory_mut(|memory| memory.surrender_focus(id.with("query")));
            }
            let modifiers = egui::Modifiers {
                shift,
                ..Default::default()
            };
            let events = if frame == 0 {
                vec![]
            } else {
                vec![
                    egui::Event::ModifiersChanged(modifiers),
                    egui::Event::Key {
                        key: egui::Key::F3,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers,
                    },
                ]
            };
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    let galley = ui.painter().layout_no_wrap(
                        "one two one".into(),
                        egui::FontId::monospace(12.0),
                        Color32::WHITE,
                    );
                    let state = PreviewFind::toolbar(ui, id, Path::new("/a.txt"), &galley);
                    assert_eq!(state.current_match(), Some(expected));
                    if frame == 5 {
                        assert!(ui.input(|input| input.key_pressed(egui::Key::F3)));
                    }
                    assert_eq!(galley.text(), "one two one");
                    state.save(ui, id);
                },
            ));
        }
    }

    #[test]
    fn enter_and_shift_enter_navigate_only_the_focused_search_field() {
        let ctx = egui::Context::default();
        let id = Id::new("find-test");
        ctx.data_mut(|data| data.insert_temp(id, PreviewFind::with_query("one")));
        for (step, shift) in [false, false, true].into_iter().enumerate() {
            let modifiers = egui::Modifiers {
                shift,
                ..Default::default()
            };
            let mut input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600.0, 400.0),
                )),
                ..Default::default()
            };
            if step > 0 {
                ctx.memory_mut(|memory| memory.request_focus(id.with("query")));
                input.events.push(egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                });
            }
            crate::testutil::discard_egui_output(ctx.run_ui(input, |ui| {
                let galley = ui.ctx().fonts_mut(|fonts| {
                    fonts.layout_job(egui::text::LayoutJob::simple(
                        "one two one".into(),
                        egui::FontId::monospace(12.0),
                        Color32::WHITE,
                        400.0,
                    ))
                });
                let state = PreviewFind::toolbar(ui, id, Path::new("/a"), &galley);
                assert_eq!(state.current, usize::from(step == 1));
                state.save(ui, id);
            }));
        }
    }

    #[test]
    fn query_edits_and_content_changes_reset_results_but_reflow_keeps_current() {
        let ctx = egui::Context::default();
        let mut state = PreviewFind {
            query: "one".into(),
            ..Default::default()
        };
        crate::testutil::discard_egui_output(ctx.run_ui(egui::RawInput::default(), |ui| {
            let layout = |text: &str, width| {
                ui.ctx().fonts_mut(|fonts| {
                    fonts.layout_job(egui::text::LayoutJob::simple(
                        text.into(),
                        egui::FontId::monospace(12.0),
                        Color32::WHITE,
                        width,
                    ))
                })
            };
            let original = layout("one two one", 400.0);
            state.update(Path::new("/a"), &original);
            state.step(true);
            assert_eq!(state.current, 1);
            state.update(Path::new("/a"), &layout("one two one", 40.0));
            assert_eq!(state.current, 1);
            state.update(Path::new("/a"), &layout("nothing", 40.0));
            assert!(state.matches.is_empty());
            state.update(Path::new("/b"), &original);
            assert_eq!(state.current, 0);
            assert_eq!(state.matches.len(), 2);
        }));
    }
}
