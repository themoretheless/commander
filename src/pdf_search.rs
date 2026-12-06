//! Page-at-a-time PDF search. Results never retain document text.
use std::ops::RangeInclusive;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

pub const MAX_PAGES: usize = 4096;
pub const MAX_PAGE_RANGE_INPUT_CHARS: usize = MAX_PAGES * (usize::MAX.ilog10() as usize + 2);
const MAX_MATCHES_PER_PAGE: usize = 4096;
const MAX_DOCUMENT_LOCATIONS: usize = 16_384;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub text: String,
    pub pages: Option<PageRanges>,
    pub case_sensitive: bool,
    pub smart_case: bool,
    pub regex: bool,
    pub literal_alternatives: bool,
    pub match_limit_per_page: Option<usize>,
    pub stop_after_first_matching_page: bool,
    pub search_from_last_page: bool,
    pub dot_all: bool,
    pub line_anchors: bool,
    pub whole_words: bool,
    pub whole_line: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageRanges(Vec<RangeInclusive<usize>>);

impl PageRanges {
    pub fn page_count(&self) -> usize {
        self.0
            .iter()
            .map(|range| range.end() - range.start() + 1)
            .sum()
    }
}

pub fn parse_match_limit(input: &str) -> Result<Option<usize>, String> {
    let input = input.trim();
    if input.is_empty() {
        return Ok(None);
    }
    input
        .parse::<usize>()
        .ok()
        .filter(|limit| (1..=MAX_MATCHES_PER_PAGE).contains(limit))
        .map(Some)
        .ok_or_else(|| format!("Enter a match limit from 1 to {MAX_MATCHES_PER_PAGE}"))
}

pub fn parse_page_ranges(input: &str, total: usize) -> Result<Option<PageRanges>, String> {
    let input = input.trim();
    if input.is_empty() {
        return Ok(None);
    }
    let invalid = || "Use comma-separated pages or ranges, such as -3,8-,!10".to_owned();
    let mut included = Vec::new();
    let mut excluded = Vec::new();
    for entry in input.split(',') {
        let entry = entry.trim();
        let (entry, ranges) = match entry.strip_prefix('!') {
            Some(entry) => (entry, &mut excluded),
            None => (entry, &mut included),
        };
        let (first, last) = entry.split_once('-').unwrap_or((entry, entry));
        let first = first.trim();
        let last = last.trim();
        if first.is_empty() && last.is_empty() {
            return Err(invalid());
        }
        let first = if first.is_empty() {
            1
        } else {
            first.parse::<usize>().map_err(|_| invalid())?
        };
        let last = if last.is_empty() {
            total
        } else {
            last.parse::<usize>().map_err(|_| invalid())?
        };
        if first == 0 || first > last {
            return Err(invalid());
        }
        if last > total {
            return Err(format!("Search pages must be within 1 to {total}"));
        }
        ranges.push(first..=last);
    }
    if included.is_empty() {
        included.push(1..=total);
    }
    let mut included = merge_page_ranges(included);
    for exclusion in merge_page_ranges(excluded) {
        let mut remaining = Vec::new();
        for range in included {
            if range.end() < exclusion.start() || range.start() > exclusion.end() {
                remaining.push(range);
            } else {
                if range.start() < exclusion.start() {
                    remaining.push(*range.start()..=exclusion.start() - 1);
                }
                if range.end() > exclusion.end() {
                    remaining.push(exclusion.end() + 1..=*range.end());
                }
            }
        }
        included = remaining;
    }
    if included.is_empty() {
        return Err("The page exclusions leave no pages to search".into());
    }
    Ok(Some(PageRanges(included)))
}

fn merge_page_ranges(mut ranges: Vec<RangeInclusive<usize>>) -> Vec<RangeInclusive<usize>> {
    ranges.sort_unstable_by_key(|range| *range.start());
    let mut merged: Vec<RangeInclusive<usize>> = Vec::new();
    for range in ranges {
        if let Some(previous) = merged.last_mut()
            && *range.start() <= previous.end().saturating_add(1)
        {
            *previous = *previous.start()..=(*previous.end()).max(*range.end());
        } else {
            merged.push(range);
        }
    }
    merged
}

impl Query {
    pub fn page_find(&self) -> crate::preview_find::PreviewFind {
        crate::preview_find::PreviewFind::with_query_options(
            &self.text,
            self.case_sensitive,
            self.regex,
            crate::preview_find::MatchBoundary::from_options(self.whole_words, self.whole_line),
            self.smart_case,
            self.dot_all,
            self.line_anchors,
        )
        .with_literal_alternatives(self.literal_alternatives)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub page: usize,
    pub count: usize,
    pub limited: bool,
}
#[derive(Debug)]
pub struct Report {
    pub query: Query,
    pub total: usize,
    pub pages_skipped: usize,
    pub hits: Vec<Hit>,
    pub unmatched: Vec<UnmatchedPage>,
    pub locations: Vec<MatchLocation>,
    pub locations_limited: bool,
    pub extracted_bytes: u64,
    pub scan_time: std::time::Duration,
}

#[derive(Debug)]
pub struct MatchLocation {
    pub page: usize,
    pub line: usize,
    pub column: usize,
    pub match_index: usize,
    pub excerpt: String,
}

impl Report {
    pub fn filter_location_indices(
        &self,
        query: &str,
        case: crate::fuzzy::ExcerptCase,
        literal: bool,
        invert: bool,
    ) -> Vec<usize> {
        let filter = crate::fuzzy::compile_excerpt_filter(query, case, literal);
        self.locations
            .iter()
            .enumerate()
            .filter_map(|(index, location)| (filter(&location.excerpt) != invert).then_some(index))
            .collect()
    }

    pub fn locations_text(&self) -> String {
        format_locations(self.locations.iter())
    }

    pub fn locations_with_excerpts(&self) -> Result<String, String> {
        Self::format_excerpts(self.locations.iter())
    }

    pub fn subset_with_excerpts(
        &self,
        indices: impl IntoIterator<Item = usize>,
    ) -> Result<String, String> {
        Self::format_excerpts(indices.into_iter().map(|index| &self.locations[index]))
    }

    fn format_excerpts<'a>(
        locations: impl Iterator<Item = &'a MatchLocation>,
    ) -> Result<String, String> {
        use std::fmt::Write;

        let mut output = String::new();
        for location in locations {
            let _ = writeln!(
                output,
                "{}:{}:{}:{}",
                location.page, location.line, location.column, location.excerpt
            );
            if output.len() > crate::command_report::MAX_BYTES {
                return Err("PDF match export exceeds 4 MiB".into());
            }
        }
        Ok(output)
    }

    pub fn locations_json_lines(&self) -> Result<String, String> {
        self.format_locations_json_lines(self.locations.iter())
    }

    pub fn subset_json_lines(
        &self,
        indices: impl IntoIterator<Item = usize>,
    ) -> Result<String, String> {
        self.format_locations_json_lines(indices.into_iter().map(|index| &self.locations[index]))
    }

    fn format_locations_json_lines<'a>(
        &self,
        locations: impl Iterator<Item = &'a MatchLocation>,
    ) -> Result<String, String> {
        #[derive(serde::Serialize)]
        struct Record<'a> {
            page: usize,
            line: usize,
            byte_column: usize,
            excerpt: &'a str,
            partial: bool,
        }

        let mut output = String::new();
        for location in locations {
            let record = serde_json::to_string(&Record {
                page: location.page,
                line: location.line,
                byte_column: location.column,
                excerpt: &location.excerpt,
                partial: self.locations_limited,
            })
            .map_err(|error| error.to_string())?;
            if record.len() + 1 > crate::command_report::MAX_BYTES.saturating_sub(output.len()) {
                return Err("PDF match export exceeds 4 MiB".into());
            }
            output.push_str(&record);
            output.push('\n');
        }
        Ok(output)
    }

    pub fn filtered_locations_text(&self, indices: &[usize]) -> String {
        format_locations(indices.iter().map(|&index| &self.locations[index]))
    }

    pub fn matching_page_ranges_text(&self) -> String {
        format_page_ranges(self.hits.iter().map(|hit| hit.page))
    }

    pub fn location_page_ranges(&self, indices: impl IntoIterator<Item = usize>) -> String {
        format_page_ranges(indices.into_iter().map(|index| self.locations[index].page))
    }

    pub fn location_page_counts_csv(&self, indices: &[usize]) -> String {
        use std::fmt::Write;

        let mut counts = std::collections::BTreeMap::new();
        for &index in indices {
            *counts.entry(self.locations[index].page).or_insert(0usize) += 1;
        }
        let mut csv = String::from("page,listed_matches,partial\r\n");
        for (page, count) in counts {
            let _ = write!(csv, "{page},{count},{}\r\n", self.locations_limited);
        }
        csv
    }

    pub fn unmatched_text_page_ranges(&self) -> String {
        format_page_ranges(
            self.unmatched
                .iter()
                .filter(|page| page.has_text)
                .map(|page| page.page),
        )
    }

    pub(crate) fn append_continuation(&mut self, next: Self) {
        debug_assert_eq!(self.pages_skipped, next.total + next.pages_skipped);
        debug_assert_eq!(
            self.query.search_from_last_page,
            next.query.search_from_last_page
        );
        self.total += next.total;
        self.pages_skipped = next.pages_skipped;
        self.extracted_bytes += next.extracted_bytes;
        self.scan_time += next.scan_time;
        self.hits.extend(next.hits);
        self.hits.sort_unstable_by_key(|hit| hit.page);
        self.unmatched.extend(next.unmatched);
        self.unmatched.sort_unstable_by_key(|page| page.page);
        self.locations.extend(next.locations);
        self.locations
            .sort_unstable_by_key(|location| (location.page, location.match_index));
        let overflow = self.locations.len().saturating_sub(MAX_DOCUMENT_LOCATIONS);
        if self.query.search_from_last_page {
            self.locations.drain(..overflow);
        } else {
            self.locations.truncate(MAX_DOCUMENT_LOCATIONS);
        }
        let (matches, limited) = self.match_count();
        self.locations_limited = limited || self.locations.len() < matches;
    }

    pub fn unchecked_page_ranges(&self) -> String {
        let all_pages = 1..=self.total + self.pages_skipped;
        let ranges = self
            .query
            .pages
            .as_ref()
            .map_or(std::slice::from_ref(&all_pages), |pages| &pages.0);
        let pages = ranges.iter().cloned().flatten();
        if self.query.search_from_last_page {
            format_page_ranges(pages.take(self.pages_skipped))
        } else {
            format_page_ranges(pages.skip(self.total))
        }
    }

    pub fn pages_without_text_ranges(&self) -> String {
        format_page_ranges(
            self.unmatched
                .iter()
                .filter(|page| !page.has_text)
                .map(|page| page.page),
        )
    }

    pub fn pages_without_text(&self) -> usize {
        self.unmatched.iter().filter(|page| !page.has_text).count()
    }

    pub fn statistics_json(&self) -> String {
        let without_text = self.pages_without_text();
        let (matches, matches_limited) = self.match_count();
        serde_json::json!({
            "pages_checked": self.total,
            "pages_skipped": self.pages_skipped,
            "pages_with_text": self.total - without_text,
            "pages_without_text": without_text,
            "matching_pages": self.hits.len(),
            "matches": matches,
            "matches_limited": matches_limited,
            "locations_retained": self.locations.len(),
            "locations_limited": self.locations_limited,
            "extracted_bytes": self.extracted_bytes,
            "scan_seconds": self.scan_time.as_secs_f64(),
        })
        .to_string()
    }

    pub fn match_count(&self) -> (usize, bool) {
        self.hits
            .iter()
            .fold((0, self.pages_skipped != 0), |(count, limited), hit| {
                (count + hit.count, limited || hit.limited)
            })
    }

    pub fn page_counts_csv(&self) -> String {
        use std::fmt::Write;

        let mut output = String::from("page,matches,limited,status\r\n");
        let mut hits = self.hits.iter().peekable();
        let mut unmatched = self.unmatched.iter().peekable();
        let all_pages = 1..=self.total + self.pages_skipped;
        let ranges = self
            .query
            .pages
            .as_ref()
            .map_or(std::slice::from_ref(&all_pages), |pages| &pages.0);
        for page in ranges.iter().cloned().flatten() {
            if let Some(hit) = hits.next_if(|hit| hit.page == page) {
                let _ = write!(output, "{page},{},{},matched\r\n", hit.count, hit.limited);
            } else if let Some(entry) = unmatched.next_if(|entry| entry.page == page) {
                let status = if entry.has_text {
                    "no_match"
                } else {
                    "no_extracted_text"
                };
                let _ = write!(output, "{page},0,false,{status}\r\n");
            }
        }
        output
    }
}

fn format_page_ranges(pages: impl Iterator<Item = usize>) -> String {
    use std::fmt::Write;

    let mut text = String::new();
    let mut pages = pages.peekable();
    while let Some(first) = pages.next() {
        let mut last = first;
        while let Some(next) = pages.next_if(|&page| page - last <= 1) {
            last = next;
        }
        if !text.is_empty() {
            text.push(',');
        }
        let _ = write!(text, "{first}");
        if last != first {
            let _ = write!(text, "-{last}");
        }
    }
    text
}

fn format_locations<'a>(locations: impl Iterator<Item = &'a MatchLocation>) -> String {
    use std::fmt::Write;

    let mut text = String::new();
    for MatchLocation {
        page, line, column, ..
    } in locations
    {
        let _ = writeln!(text, "{page}:{line}:{column}");
    }
    text
}

#[derive(Debug, PartialEq, Eq)]
pub struct UnmatchedPage {
    pub page: usize,
    pub has_text: bool,
}

pub fn scan(
    total: usize,
    query: &Query,
    cancelled: &dyn Fn() -> bool,
    progress: &AtomicUsize,
    mut page_text: impl FnMut(usize) -> Result<Arc<str>, String>,
) -> Result<Report, String> {
    if query.text.is_empty() || query.text.chars().count() > 256 {
        return Err("Enter between 1 and 256 characters for PDF search".into());
    }
    let match_limit = query.match_limit_per_page.unwrap_or(MAX_MATCHES_PER_PAGE);
    if !(1..=MAX_MATCHES_PER_PAGE).contains(&match_limit) {
        return Err(format!(
            "Enter a match limit from 1 to {MAX_MATCHES_PER_PAGE}"
        ));
    }
    let first_only = match_limit == 1;
    let scan_limit = match_limit + usize::from(!first_only);
    let all_pages = 1..=total;
    let ranges = query
        .pages
        .as_ref()
        .map_or(std::slice::from_ref(&all_pages), |pages| &pages.0);
    if total == 0 || ranges.last().is_none_or(|range| *range.end() > total) {
        return Err(format!("Search pages must be within 1 to {total}"));
    }
    let count = query.pages.as_ref().map_or(total, PageRanges::page_count);
    if count > MAX_PAGES {
        return Err("PDF search is limited to 4096 pages per search".into());
    }
    let boundary =
        crate::preview_find::MatchBoundary::from_options(query.whole_words, query.whole_line);
    let case_sensitive = crate::preview_find::search_case_sensitive(
        &query.text,
        query.case_sensitive,
        query.smart_case,
    );
    let pattern = if query.literal_alternatives {
        crate::preview_find::compile_literal_alternatives(&query.text, case_sensitive, boundary)?
    } else {
        crate::preview_find::compile_search_pattern_with_lines(
            &query.text,
            case_sensitive,
            query.regex,
            boundary,
            query.dot_all,
            query.line_anchors,
        )
        .map_err(|error| error.to_string())?
    };
    let scan_start = std::time::Instant::now();
    let mut extracted_bytes = 0;
    let mut checked = 0;
    let mut hits = Vec::new();
    let mut unmatched = Vec::new();
    let mut locations = Vec::new();
    let mut locations_limited = false;
    progress.store(0, Ordering::Relaxed);
    let mut pages = ranges.iter().cloned().flatten();
    let traversal = std::iter::from_fn(|| {
        if query.search_from_last_page {
            pages.next_back()
        } else {
            pages.next()
        }
    });
    for (index, page) in traversal.enumerate() {
        if cancelled() {
            return Err("PDF document search cancelled".into());
        }
        let text = page_text(page).map_err(|error| format!("Page {page}: {error}"))?;
        if cancelled() {
            return Err("PDF document search cancelled".into());
        }
        if text.len() > crate::pdf_text::MAX_TEXT {
            return Err(format!(
                "Page {page}: PDF text exceeds the 256 KiB page limit"
            ));
        }
        checked = index + 1;
        extracted_bytes += text.len() as u64;
        if text.trim().is_empty() {
            unmatched.push(UnmatchedPage {
                page,
                has_text: false,
            });
            progress.store(checked, Ordering::Relaxed);
            continue;
        }
        let mut count = 0;
        let mut line = 1;
        let mut line_start = 0;
        let mut previous_start = 0;
        for found in pattern.find_iter(&text).take(scan_limit) {
            count += 1;
            if count > match_limit || locations.len() == MAX_DOCUMENT_LOCATIONS {
                locations_limited = true;
                continue;
            }
            let start = found.start();
            for (offset, &byte) in text.as_bytes()[previous_start..start].iter().enumerate() {
                if byte == b'\n' {
                    line += 1;
                    line_start = previous_start + offset + 1;
                }
            }
            previous_start = start;
            let column = start - line_start + 1;
            locations.push(MatchLocation {
                page,
                line,
                column,
                match_index: count - 1,
                excerpt: crate::preview_find::match_excerpt(&text, line_start, start),
            });
        }
        if count > 0 {
            locations_limited |= first_only;
            hits.push(Hit {
                page,
                count: count.min(match_limit),
                limited: first_only || count > match_limit,
            });
        } else {
            unmatched.push(UnmatchedPage {
                page,
                has_text: true,
            });
        }
        progress.store(checked, Ordering::Relaxed);
        if count > 0 && query.stop_after_first_matching_page {
            break;
        }
    }
    if cancelled() {
        return Err("PDF document search cancelled".into());
    }
    if query.search_from_last_page {
        hits.reverse();
        unmatched.reverse();
        locations.sort_unstable_by_key(|location| (location.page, location.match_index));
    }
    Ok(Report {
        query: query.clone(),
        total: checked,
        pages_skipped: count - checked,
        hits,
        unmatched,
        locations,
        locations_limited: locations_limited || checked < count,
        extracted_bytes,
        scan_time: scan_start.elapsed(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn query(text: &str, case_sensitive: bool) -> Query {
        Query {
            text: text.into(),
            case_sensitive,
            ..Default::default()
        }
    }

    #[test]
    fn literal_unicode_search_reports_only_matching_pages_and_uses_page_local_bounds() {
        let progress = AtomicUsize::new(0);
        let pages = ["one.[x]", "ёж ЁЖ ёж", "K K k", "split", "word"];
        let report = scan(
            pages.len(),
            &query("ёж", false),
            &|| false,
            &progress,
            |page| Ok(Arc::from(pages[page - 1])),
        )
        .unwrap();
        assert_eq!(
            report.hits,
            [Hit {
                page: 2,
                count: 3,
                limited: false
            }]
        );
        assert_eq!(progress.load(Ordering::Relaxed), 5);
        assert_eq!(
            scan(5, &query("ёж", true), &|| false, &progress, |p| Ok(
                Arc::from(pages[p - 1])
            ))
            .unwrap()
            .hits[0]
                .count,
            2
        );
        assert_eq!(
            scan(5, &query("k", false), &|| false, &progress, |p| Ok(
                Arc::from(pages[p - 1])
            ))
            .unwrap()
            .hits[0]
                .count,
            3
        );
        assert_eq!(
            scan(5, &query(".[x]", true), &|| false, &progress, |p| Ok(
                Arc::from(pages[p - 1])
            ))
            .unwrap()
            .hits[0]
                .page,
            1
        );
        assert!(
            scan(5, &query("splitword", false), &|| false, &progress, |p| Ok(
                Arc::from(pages[p - 1])
            ))
            .unwrap()
            .hits
            .is_empty()
        );
    }

    #[test]
    fn regex_words_and_page_highlights_share_identical_compilation() {
        let progress = AtomicUsize::new(0);
        let pages = ["xitem-12 ITEM-34 item-56z", "item-78", "ёж xёж ЁЖ"];
        let mut q = query(r"item-\d+", false);
        q.regex = true;
        q.whole_words = true;
        let report = scan(3, &q, &|| false, &progress, |p| Ok(Arc::from(pages[p - 1]))).unwrap();
        assert_eq!(
            report
                .hits
                .iter()
                .map(|h| (h.page, h.count))
                .collect::<Vec<_>>(),
            [(1, 1), (2, 1)]
        );
        let pattern = crate::preview_find::compile_search_pattern(
            &q.text,
            q.case_sensitive,
            q.regex,
            q.whole_words,
        )
        .unwrap();
        for hit in &report.hits {
            assert_eq!(pattern.find_iter(pages[hit.page - 1]).count(), hit.count);
        }
        q = query("ёж", false);
        q.whole_words = true;
        assert_eq!(
            scan(3, &q, &|| false, &progress, |p| Ok(Arc::from(pages[p - 1])))
                .unwrap()
                .hits[0]
                .count,
            2
        );
    }

    #[test]
    fn pdf_location_filter_supports_exact_exclusions_with_fuzzy_inclusions() {
        use crate::fuzzy::ExcerptCase::Smart;

        let report = scan(
            1,
            &query("hit", true),
            &|| false,
            &AtomicUsize::new(0),
            |_| {
                Ok(Arc::from(
                    "first hit DRAFT\nsecond hit\nthird hit draft\n! hit",
                ))
            },
        )
        .unwrap();
        assert_eq!(
            report.filter_location_indices("!draft", Smart, false, false),
            [1, 3]
        );
        assert_eq!(
            report.filter_location_indices("^first | ^second", Smart, false, true),
            [2, 3]
        );
        assert_eq!(
            report.filter_location_indices(r"!'second\ hit'", Smart, false, false),
            [0, 2, 3]
        );
        assert_eq!(
            report.filter_location_indices("ht !DRAFT !second", Smart, false, false),
            [2, 3]
        );
        assert_eq!(
            report.filter_location_indices("scnd !first", Smart, false, false),
            [1]
        );
        assert_eq!(
            report.filter_location_indices("!", Smart, false, false),
            [3]
        );
        assert_eq!(
            report.filter_location_indices("'hit ^second", Smart, false, false),
            [1]
        );
        assert_eq!(
            report.filter_location_indices(
                r"'second\ hit' | 'third\ hit' !draft$",
                Smart,
                false,
                false
            ),
            [1]
        );
        assert_eq!(
            report.filter_location_indices("^third draft$", Smart, false, false),
            [2]
        );
        assert_eq!(
            report.filter_location_indices("hit$ !second", Smart, false, false),
            [3]
        );
        assert!(
            report
                .filter_location_indices("'ht", Smart, false, false)
                .is_empty()
        );
        assert!(
            report
                .filter_location_indices("^second$", Smart, false, false)
                .is_empty()
        );
        assert_eq!(
            report.filter_location_indices("^first | ^second", Smart, false, false),
            [0, 1]
        );
        assert_eq!(
            report.filter_location_indices("!DRAFT ^first | ^second | ^third", Smart, false, false),
            [1, 2]
        );
        assert_eq!(
            report.filter_location_indices("^second | ^second", Smart, false, false),
            [1]
        );
        assert!(
            report
                .filter_location_indices("^second |", Smart, false, false)
                .is_empty()
        );
        assert_eq!(
            report.filter_location_indices(r"^second\ hit$", Smart, false, false),
            [1]
        );
        assert_eq!(
            report.filter_location_indices(
                r"'second\ hit | 'third\ hit !draft",
                Smart,
                false,
                false
            ),
            [1]
        );
        assert_eq!(
            report.filter_location_indices(r"!first\ hit", Smart, false, false),
            [1, 2, 3]
        );
        assert_eq!(
            report.filter_location_indices("ht !^second", Smart, false, false),
            [0, 2, 3]
        );
        assert_eq!(
            report.filter_location_indices("!draft$", Smart, false, false),
            [1, 3]
        );
        assert_eq!(
            report.filter_location_indices("!DRAFT$", Smart, false, false),
            [1, 2, 3]
        );
        assert_eq!(
            report.filter_location_indices(r"!^second\ hit$", Smart, false, false),
            [0, 2, 3]
        );
        assert_eq!(
            report.filter_location_indices("^first | ^third !DRAFT$", Smart, false, false),
            [2]
        );
    }

    #[test]
    fn document_locations_keep_page_line_and_utf8_byte_column_with_bounds() {
        let mut query = query(r"β|(?m:$)", true);
        query.regex = true;
        let report = scan(2, &query, &|| false, &AtomicUsize::new(0), |page| {
            Ok(Arc::from(["αβ\nx β!", "β!"][page - 1]))
        })
        .unwrap();
        assert_eq!(
            report.locations_text(),
            "1:1:3\n1:2:3\n1:2:6\n2:1:1\n2:1:4\n"
        );
        assert_eq!(
            report
                .locations
                .iter()
                .map(|location| location.excerpt.as_str())
                .collect::<Vec<_>>(),
            ["αβ", "x β!", "x β!", "β!", "β!"]
        );
        assert!(!report.locations_limited);

        let dense = "β".repeat(MAX_MATCHES_PER_PAGE);
        let pages = MAX_DOCUMENT_LOCATIONS / MAX_MATCHES_PER_PAGE + 1;
        let report = scan(pages, &query, &|| false, &AtomicUsize::new(0), |_| {
            Ok(Arc::from(dense.as_str()))
        })
        .unwrap();
        assert_eq!(report.locations.len(), MAX_DOCUMENT_LOCATIONS);
        assert_eq!(report.match_count(), (pages * MAX_MATCHES_PER_PAGE, false));
        assert!(report.locations_limited);
    }

    #[test]
    fn page_counts_csv_preserves_order_zero_counts_and_lower_bounds() {
        let dense = "hit ".repeat(MAX_MATCHES_PER_PAGE + 1);
        let pages = ["other", dense.as_str(), "", "hit hit"];
        let report = scan(
            4,
            &query("hit", true),
            &|| false,
            &AtomicUsize::new(0),
            |page| Ok(Arc::from(pages[page - 1])),
        )
        .unwrap();
        assert_eq!(report.match_count(), (MAX_MATCHES_PER_PAGE + 2, true));
        assert_eq!(
            report.page_counts_csv(),
            concat!(
                "page,matches,limited,status\r\n",
                "1,0,false,no_match\r\n",
                "2,4096,true,matched\r\n",
                "3,0,false,no_extracted_text\r\n",
                "4,2,false,matched\r\n",
            )
        );
    }

    #[test]
    fn unmatched_pages_distinguish_searchable_text_and_empty_extraction() {
        let progress = AtomicUsize::new(0);
        let pages = ["target", "other text", " \n", "target twice target", ""];
        let report = scan(
            pages.len(),
            &query("target", true),
            &|| false,
            &progress,
            |page| Ok(Arc::from(pages[page - 1])),
        )
        .unwrap();
        assert_eq!(report.pages_without_text(), 2);
        assert_eq!(report.pages_without_text_ranges(), "3,5");
        assert_eq!(
            report.extracted_bytes,
            pages.iter().map(|page| page.len() as u64).sum::<u64>()
        );
        assert_eq!(report.unmatched_text_page_ranges(), "2");
        assert_eq!(
            report.hits.iter().map(|hit| hit.page).collect::<Vec<_>>(),
            [1, 4]
        );
        assert_eq!(
            report.unmatched,
            [
                UnmatchedPage {
                    page: 2,
                    has_text: true
                },
                UnmatchedPage {
                    page: 3,
                    has_text: false
                },
                UnmatchedPage {
                    page: 5,
                    has_text: false
                },
            ]
        );
    }

    #[test]
    fn whole_line_pdf_search_excludes_partial_lines_in_literal_and_regex_modes() {
        let progress = AtomicUsize::new(0);
        let mut query = query("β", true);
        query.whole_line = true;
        for regex in [false, true] {
            query.regex = regex;
            let report = scan(2, &query, &|| false, &progress, |page| {
                Ok(Arc::from(["xβ\r\nβ\r\nβ ", "xβ"][page - 1]))
            })
            .unwrap();
            assert!(report.query.whole_line);
            assert_eq!(
                report.hits,
                [Hit {
                    page: 1,
                    count: 1,
                    limited: false
                }]
            );
        }
    }

    #[test]
    fn line_anchors_count_inner_lines_in_each_page() {
        let progress = AtomicUsize::new(0);
        let mut query = query("^β$", true);
        query.regex = true;
        let scan_pages = |query: &Query| {
            scan(2, query, &|| false, &progress, |page| {
                Ok(Arc::from(["α\r\nβ\r\nγ\nβ", "β"][page - 1]))
            })
            .unwrap()
        };
        assert_eq!(
            scan_pages(&query).hits,
            [Hit {
                page: 2,
                count: 1,
                limited: false
            }]
        );
        query.line_anchors = true;
        let report = scan_pages(&query);
        assert!(report.query.line_anchors);
        assert_eq!(
            report
                .hits
                .iter()
                .map(|hit| (hit.page, hit.count))
                .collect::<Vec<_>>(),
            [(1, 2), (2, 1)]
        );
    }

    #[test]
    fn dot_all_matches_newlines_within_pages_and_honors_inline_flags() {
        let progress = AtomicUsize::new(0);
        let pages = ["α\nβ", "αxβ", "α", "β"];
        for (pattern, dot_all, expected) in [
            ("α.β", false, &[2][..]),
            ("α.β", true, &[1, 2][..]),
            ("(?-s:α.β)", true, &[2][..]),
        ] {
            let mut query = query(pattern, true);
            query.regex = true;
            query.dot_all = dot_all;
            let report = scan(pages.len(), &query, &|| false, &progress, |page| {
                Ok(Arc::from(pages[page - 1]))
            })
            .unwrap();
            assert_eq!(report.query.dot_all, dot_all);
            assert_eq!(
                report.hits.iter().map(|hit| hit.page).collect::<Vec<_>>(),
                expected
            );
        }
    }

    #[test]
    fn smart_case_preserves_unicode_manual_override_and_inline_regex_flags() {
        let progress = AtomicUsize::new(0);
        for (text, regex, manual, expected) in [
            ("foo", false, false, 3),
            ("Foo", false, false, 1),
            ("ёж", false, false, 3),
            ("Ёж", false, false, 1),
            ("foo", false, true, 1),
            (r"foo\b", true, false, 3),
            (r"Foo\b", true, false, 1),
            (r"(?i)Foo\b", true, true, 3),
            (r"foo\B", true, false, 1),
        ] {
            let q = Query {
                text: text.into(),
                regex,
                case_sensitive: manual,
                smart_case: true,
                ..Default::default()
            };
            let report = scan(1, &q, &|| false, &progress, |_| {
                Ok(Arc::from("foo Foo FOO ёж Ёж ЁЖ foobar"))
            })
            .unwrap();
            // Literal foo also matches foobar; word mode is opt-in.
            let expected = expected + usize::from(text == "foo");
            assert_eq!(report.hits[0].count, expected, "{text}, manual={manual}");
            assert!(report.query.smart_case);
            assert_eq!(report.query.case_sensitive, manual);
        }
        let mut q = query("Foo", false);
        q.smart_case = false;
        assert_eq!(
            scan(1, &q, &|| false, &progress, |_| Ok(Arc::from(
                "foo Foo FOO"
            )))
            .unwrap()
            .hits[0]
                .count,
            3
        );
    }

    #[test]
    fn invalid_regex_fails_before_page_reads_and_free_spacing_comments_remain_valid() {
        let progress = AtomicUsize::new(0);
        let mut q = query("[", false);
        q.regex = true;
        assert!(
            scan(2, &q, &|| false, &progress, |_| panic!(
                "invalid pattern must not read pages"
            ))
            .is_err()
        );
        q.text = "(?x)item # trailing comment".into();
        q.whole_words = true;
        assert_eq!(
            scan(1, &q, &|| false, &progress, |_| Ok(Arc::from(
                "item xitem itemz"
            )))
            .unwrap()
            .hits[0]
                .count,
            1
        );
        q.text = "^|$".into();
        q.whole_words = false;
        let report = scan(3, &q, &|| false, &progress, |p| {
            Ok(Arc::from(["ab", "", " \n "][p - 1]))
        })
        .unwrap();
        assert_eq!(
            report.hits,
            [Hit {
                page: 1,
                count: 2,
                limited: false
            }]
        );
    }

    #[test]
    fn cancellation_and_page_errors_never_return_partial_matches() {
        let progress = AtomicUsize::new(0);
        assert!(
            scan(
                3,
                &query("a", false),
                &|| progress.load(Ordering::Relaxed) >= 1,
                &progress,
                |_| Ok(Arc::from("a"))
            )
            .unwrap_err()
            .contains("cancelled")
        );
        assert_eq!(progress.load(Ordering::Relaxed), 1);
        assert!(
            scan(3, &query("a", false), &|| false, &progress, |page| {
                if page == 2 {
                    Err("unreadable".into())
                } else {
                    Ok(Arc::from("a"))
                }
            })
            .unwrap_err()
            .contains("Page 2: unreadable")
        );
    }

    #[test]
    fn matching_page_ranges_round_trip_in_document_order() {
        let report = scan(
            8,
            &query("hit", true),
            &|| false,
            &AtomicUsize::new(0),
            |page| {
                Ok(Arc::from(if matches!(page, 2 | 3 | 6 | 8) {
                    "hit"
                } else {
                    "other"
                }))
            },
        )
        .unwrap();
        let text = report.matching_page_ranges_text();
        assert_eq!(text, "2-3,6,8");
        assert_eq!(report.unmatched_text_page_ranges(), "1,4-5,7");
        assert_eq!(
            parse_page_ranges(&text, 8).unwrap(),
            Some(PageRanges(vec![2..=3, 6..=6, 8..=8]))
        );
    }

    #[test]
    fn configurable_match_limit_keeps_exact_counts_when_the_page_fits() {
        assert_eq!(parse_match_limit(" ").unwrap(), None);
        assert_eq!(parse_match_limit(" 2 ").unwrap(), Some(2));
        for invalid in ["0", "4097", "-1", "no"] {
            assert!(parse_match_limit(invalid).is_err());
        }
        let mut query = query("hit", true);
        query.match_limit_per_page = Some(2);
        let report = scan(2, &query, &|| false, &AtomicUsize::new(0), |page| {
            Ok(Arc::from(if page == 1 { "hit hit hit" } else { "hit hit" }))
        })
        .unwrap();
        assert_eq!(report.locations_text(), "1:1:1\n1:1:5\n2:1:1\n2:1:5\n");
        assert_eq!(
            report
                .hits
                .iter()
                .map(|hit| (hit.count, hit.limited))
                .collect::<Vec<_>>(),
            [(2, true), (2, false)]
        );
    }

    #[test]
    fn finishing_unchecked_pages_collects_matches_after_the_next_hit() {
        let mut query = query("hit", true);
        query.stop_after_first_matching_page = true;
        query.search_from_last_page = true;
        let progress = AtomicUsize::new(0);
        let mut report = scan(4, &query, &|| false, &progress, |_| Ok(Arc::from("hit"))).unwrap();
        assert_eq!(report.matching_page_ranges_text(), "4");
        let finish = Query {
            pages: parse_page_ranges(&report.unchecked_page_ranges(), 4).unwrap(),
            stop_after_first_matching_page: false,
            ..query.clone()
        };
        report.append_continuation(
            scan(4, &finish, &|| false, &progress, |_| Ok(Arc::from("hit"))).unwrap(),
        );
        assert_eq!(report.query, query);
        assert_eq!(report.total, 4);
        assert_eq!(report.pages_skipped, 0);
        assert_eq!(report.match_count(), (4, false));
        assert_eq!(report.matching_page_ranges_text(), "1-4");
    }

    #[test]
    fn continued_search_accumulates_hits_and_restores_full_coverage() {
        for reverse in [false, true] {
            let mut query = query("hit", true);
            query.search_from_last_page = reverse;
            query.stop_after_first_matching_page = true;
            query.pages = parse_page_ranges("1,3,5", 5).unwrap();
            let progress = AtomicUsize::new(0);
            let extract = |page| Ok(Arc::from(if page == 3 { "other" } else { "hit hit" }));
            let mut report = scan(5, &query, &|| false, &progress, extract).unwrap();
            assert!(report.locations_limited);
            let mut continuation = query.clone();
            continuation.pages = parse_page_ranges(&report.unchecked_page_ranges(), 5).unwrap();
            report.append_continuation(
                scan(5, &continuation, &|| false, &progress, extract).unwrap(),
            );
            assert_eq!(report.query, query);
            assert_eq!(report.total, 3);
            assert_eq!(report.pages_skipped, 0);
            assert_eq!(report.extracted_bytes, 19);
            assert!(!report.locations_limited);
            assert_eq!(report.locations_text(), "1:1:1\n1:1:5\n5:1:1\n5:1:5\n");
            assert_eq!(report.unmatched_text_page_ranges(), "3");
        }
    }

    #[test]
    fn reverse_search_keeps_page_numbers_and_resumes_toward_the_start() {
        let mut query = query("hit", true);
        query.search_from_last_page = true;
        query.stop_after_first_matching_page = true;
        let mut checked = Vec::new();
        let report = scan(5, &query, &|| false, &AtomicUsize::new(0), |page| {
            checked.push(page);
            Ok(Arc::from(if page == 4 { "hit hit" } else { "other" }))
        })
        .unwrap();
        assert_eq!(checked, [5, 4]);
        assert_eq!(report.unchecked_page_ranges(), "1-3");
        assert_eq!(report.locations_text(), "4:1:1\n4:1:5\n");
        assert_eq!(
            report.page_counts_csv(),
            "page,matches,limited,status\r\n4,2,false,matched\r\n5,0,false,no_match\r\n"
        );

        query.stop_after_first_matching_page = false;
        query.pages = parse_page_ranges("1,3,5", 5).unwrap();
        checked.clear();
        let report = scan(5, &query, &|| false, &AtomicUsize::new(0), |page| {
            checked.push(page);
            Ok(Arc::from("hit hit"))
        })
        .unwrap();
        assert_eq!(checked, [5, 3, 1]);
        assert_eq!(report.matching_page_ranges_text(), "1,3,5");
        assert_eq!(
            report.locations_text(),
            "1:1:1\n1:1:5\n3:1:1\n3:1:5\n5:1:1\n5:1:5\n"
        );
    }

    #[test]
    fn stops_after_first_matching_page_and_labels_unchecked_pages() {
        let mut query = query("hit", true);
        query.pages = parse_page_ranges("2,4-5", 5).unwrap();
        query.stop_after_first_matching_page = true;
        let progress = AtomicUsize::new(0);
        let report = scan(5, &query, &|| false, &progress, |page| match page {
            2 => Ok(Arc::from("other")),
            4 => Ok(Arc::from("hit hit")),
            _ => panic!("unexpected page read"),
        })
        .unwrap();
        assert_eq!(report.total, 2);
        assert_eq!(report.pages_skipped, 1);
        assert_eq!(report.unchecked_page_ranges(), "5");
        assert_eq!(progress.load(Ordering::Relaxed), 2);
        query.pages = None;
        let all_pages = scan(5, &query, &|| false, &AtomicUsize::new(0), |_| {
            Ok(Arc::from("hit"))
        })
        .unwrap();
        assert_eq!(all_pages.unchecked_page_ranges(), "2-5");
        query.pages = parse_page_ranges("2,4-5", 5).unwrap();

        assert_eq!(report.match_count(), (2, true));
        assert!(report.locations_limited);

        assert_eq!(
            report.page_counts_csv(),
            "page,matches,limited,status\r\n2,0,false,no_match\r\n4,2,false,matched\r\n"
        );
        let no_hits = scan(5, &query, &|| false, &progress, |_| Ok(Arc::from("other"))).unwrap();
        assert_eq!(no_hits.total, 3);
        assert_eq!(no_hits.pages_skipped, 0);
    }

    #[test]
    fn first_match_per_page_reports_presence_and_only_the_first_location() {
        let mut query = query("hit", true);
        query.match_limit_per_page = Some(1);
        let pages = ["other hit hit", "other", "hit"];
        let report = scan(
            pages.len(),
            &query,
            &|| false,
            &AtomicUsize::new(0),
            |page| Ok(Arc::from(pages[page - 1])),
        )
        .unwrap();
        let stats: serde_json::Value = serde_json::from_str(&report.statistics_json()).unwrap();
        assert_eq!(stats["matching_pages"], 2);
        assert_eq!(stats["matches"], 2);
        assert_eq!(stats["matches_limited"], true);
        assert_eq!(stats["locations_limited"], true);
        assert_eq!(report.match_count(), (2, true));
        assert!(report.locations_limited);
        let json = report.locations_json_lines().unwrap();
        let records = json
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            records,
            [
                serde_json::json!({"page": 1, "line": 1, "byte_column": 7, "excerpt": "other hit hit", "partial": true}),
                serde_json::json!({"page": 3, "line": 1, "byte_column": 1, "excerpt": "hit", "partial": true}),
            ]
        );
        assert_eq!(
            report.locations_with_excerpts().unwrap(),
            "1:1:7:other hit hit\n3:1:1:hit\n"
        );
        assert_eq!(report.locations_text(), "1:1:7\n3:1:1\n");
        assert_eq!(report.unmatched[0].page, 2);
        assert_eq!(
            report.page_counts_csv(),
            concat!(
                "page,matches,limited,status\r\n",
                "1,1,true,matched\r\n2,0,false,no_match\r\n3,1,true,matched\r\n",
            )
        );
    }

    #[test]
    fn any_literal_matches_whole_lines_and_rejects_empty_terms() {
        let mut query = query("α.β | warn", false);
        query.literal_alternatives = true;
        query.whole_line = true;
        let report = scan(1, &query, &|| false, &AtomicUsize::new(0), |_| {
            Ok(Arc::from("α.β\nαxβ\nWARN\nwarning"))
        })
        .unwrap();
        assert_eq!(report.locations_text(), "1:1:1\n1:3:1\n");
        query.text = "warn | ".into();
        assert!(
            scan(1, &query, &|| false, &AtomicUsize::new(0), |_| panic!(
                "invalid query"
            ))
            .is_err()
        );
    }

    #[test]
    fn pdf_page_range_reads_only_requested_pages_and_retains_original_numbers() {
        assert_eq!(parse_page_ranges(" ", 5000).unwrap(), None);
        assert_eq!(
            parse_page_ranges("3", 5000).unwrap(),
            Some(PageRanges(std::iter::once(3..=3).collect()))
        );
        for invalid in ["0", "5-2", "1-2-3", "-", "!-", "1,,3"] {
            assert!(parse_page_ranges(invalid, 5000).is_err(), "{invalid}");
        }
        assert_eq!(
            parse_page_ranges("!2-3,!5", 6).unwrap(),
            Some(PageRanges(vec![1..=1, 4..=4, 6..=6])),
        );
        assert_eq!(
            parse_page_ranges("-2,5-,!6", 8).unwrap(),
            Some(PageRanges(vec![1..=2, 5..=5, 7..=8])),
        );
        assert_eq!(
            parse_page_ranges("!-2,!6-", 8).unwrap(),
            Some(PageRanges(std::iter::once(3..=5).collect())),
        );
        assert!(parse_page_ranges("9-", 8).is_err());
        assert!(parse_page_ranges("!1-6", 6).is_err());
        assert!(parse_page_ranges("!7", 6).is_err());
        let mut query = query("hit", true);
        query.pages =
            parse_page_ranges(" 4104-, 4100 - 4103, 4101, 4100, !4102-4103,!4105- ", 5000).unwrap();
        let progress = AtomicUsize::new(0);
        let mut pages = Vec::new();
        let report = scan(5000, &query, &|| false, &progress, |page| {
            pages.push(page);
            Ok(Arc::from(if page == 4101 { "other" } else { "hit" }))
        })
        .unwrap();
        assert_eq!(pages, [4100, 4101, 4104]);
        assert_eq!(report.total, 3);
        assert_eq!(progress.load(Ordering::Relaxed), 3);
        assert_eq!(report.locations_text(), "4100:1:1\n4104:1:1\n");
        assert_eq!(
            report.page_counts_csv(),
            concat!(
                "page,matches,limited,status\r\n",
                "4100,1,false,matched\r\n4101,0,false,no_match\r\n4104,1,false,matched\r\n",
            )
        );
        assert!(
            scan(4101, &query, &|| false, &progress, |_| panic!(
                "out of range"
            ))
            .is_err()
        );
    }

    #[test]
    fn query_page_and_text_bounds_are_explicit_and_high_counts_are_labelled() {
        let progress = AtomicUsize::new(0);
        for text in ["".to_string(), "я".repeat(257)] {
            assert!(
                scan(1, &query(&text, false), &|| false, &progress, |_| panic!(
                    "invalid query must not read pages"
                ))
                .is_err()
            );
        }
        assert!(
            scan(
                MAX_PAGES + 1,
                &query("a", false),
                &|| false,
                &progress,
                |_| panic!("invalid count must not read pages")
            )
            .is_err()
        );
        assert!(
            scan(1, &query("a", false), &|| false, &progress, |_| Ok(
                Arc::from("a".repeat(crate::pdf_text::MAX_TEXT + 1))
            ))
            .is_err()
        );
        let report = scan(1, &query("a", false), &|| false, &progress, |_| {
            Ok(Arc::from("a".repeat(5000)))
        })
        .unwrap();
        assert_eq!(
            report.hits,
            [Hit {
                page: 1,
                count: 4096,
                limited: true
            }]
        );
    }
}
