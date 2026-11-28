//! Bounded, read-only PDF page rasterization. Native documents stay on one worker.
use crate::panel::PreviewIdentity;
use std::{
    io::Read,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::Instant,
};

const MAX_INPUT: u64 = 64 * 1024 * 1024;
const EDGE: usize = 2048;
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug)]
pub struct Page {
    pub size: [usize; 2],
    pub rgba: Vec<u8>,
    pub number: usize,
    pub total: usize,
}

fn dimensions(width: f64, height: f64) -> Result<[usize; 2], String> {
    if !width.is_finite()
        || !height.is_finite()
        || width <= 0.0
        || height <= 0.0
        || width > 1e6
        || height > 1e6
    {
        return Err("PDF page dimensions are invalid or too large".into());
    }
    let scale = EDGE as f64 / width.max(height);
    Ok([
        (width * scale).round().max(1.0) as usize,
        (height * scale).round().max(1.0) as usize,
    ])
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
enum Mode {
    #[default]
    Image,
    Text,
}
#[derive(Debug)]
enum Content {
    Image(Page),
    Search(crate::pdf_search::Report),
    Text {
        text: Arc<str>,
        number: usize,
        total: usize,
    },
}
enum Job {
    Page(Mode),
    Search(crate::pdf_search::Query),
}

#[cfg(test)]
fn load(
    identity: &PreviewIdentity,
    page: usize,
    cancelled: impl Fn() -> bool,
    mode: Mode,
) -> Result<Content, String> {
    load_job(
        identity,
        page,
        cancelled,
        &Job::Page(mode),
        &AtomicUsize::new(0),
    )
}

fn load_job(
    identity: &PreviewIdentity,
    page: usize,
    cancelled: impl Fn() -> bool,
    job: &Job,
    progress: &AtomicUsize,
) -> Result<Content, String> {
    if IN_FLIGHT
        .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
            (count < 2).then_some(count + 1)
        })
        .is_err()
    {
        return Err("PDF renderers are busy; retry after another preview finishes".into());
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
        }
    }
    let _guard = Guard;
    if cancelled() {
        return Err("PDF preview cancelled".into());
    }
    if identity.size > MAX_INPUT {
        return Err("PDF preview is limited to 64 MiB source files".into());
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    let mut file = options
        .open(&identity.path)
        .map_err(|error| error.to_string())?;
    let before = file.metadata().map_err(|error| error.to_string())?;
    if !before.is_file()
        || before.len() != identity.size
        || before.modified().ok() != identity.modified
    {
        return Err("PDF changed since the listing; refresh the panel".into());
    }
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        if cancelled() {
            return Err("PDF preview cancelled".into());
        }
        let count = file.read(&mut chunk).map_err(|error| error.to_string())?;
        if count == 0 {
            break;
        }
        if bytes.len() as u64 + count as u64 > MAX_INPUT {
            return Err("PDF grew beyond the 64 MiB preview limit".into());
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    let after = file.metadata().map_err(|error| error.to_string())?;
    if before.len() != after.len() || before.modified().ok() != after.modified().ok() {
        return Err("PDF changed while being read; refresh the panel".into());
    }
    if cancelled() {
        return Err("PDF preview cancelled".into());
    }
    let rendered = match job {
        Job::Page(Mode::Image) => Content::Image(rasterize(&bytes, page)?),
        Job::Page(Mode::Text) => {
            let (text, total) = crate::pdf_text::extract(&bytes, page)?;
            Content::Text {
                text,
                number: page,
                total,
            }
        }
        Job::Search(query) => Content::Search(crate::pdf_text::search(
            &bytes, query, &cancelled, progress,
        )?),
    };
    if cancelled() {
        return Err("PDF preview cancelled".into());
    }
    Ok(rendered)
}

#[cfg(not(target_os = "macos"))]
fn rasterize(_bytes: &[u8], _page: usize) -> Result<Page, String> {
    Err("Native PDF page previews require macOS; open this PDF in an external viewer".into())
}

#[cfg(target_os = "macos")]
fn rasterize(bytes: &[u8], number: usize) -> Result<Page, String> {
    use std::ffi::c_void;
    type Ref = *mut objc::runtime::Object;
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    }
    #[repr(C)]
    struct Transform {
        a: f64,
        b: f64,
        c: f64,
        d: f64,
        tx: f64,
        ty: f64,
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGDataProviderCreateWithData(
            info: *mut c_void,
            data: *const c_void,
            size: usize,
            release: Option<unsafe extern "C" fn(*mut c_void, *const c_void, usize)>,
        ) -> Ref;
        fn CGDataProviderRelease(provider: Ref);
        fn CGPDFDocumentCreateWithProvider(provider: Ref) -> Ref;
        fn CGPDFDocumentRelease(document: Ref);
        fn CGPDFDocumentIsUnlocked(document: Ref) -> bool;
        fn CGPDFDocumentGetNumberOfPages(document: Ref) -> usize;
        fn CGPDFDocumentGetPage(document: Ref, number: usize) -> Ref;
        fn CGPDFPageGetBoxRect(page: Ref, box_type: i32) -> Rect;
        fn CGPDFPageGetRotationAngle(page: Ref) -> i32;
        fn CGPDFPageGetDrawingTransform(
            page: Ref,
            box_type: i32,
            rect: Rect,
            rotate: i32,
            preserve: bool,
        ) -> Transform;
        static kCGColorSpaceSRGB: *const c_void;
        fn CGColorSpaceCreateWithName(name: *const c_void) -> Ref;
        fn CGColorSpaceRelease(space: Ref);
        fn CGBitmapContextCreate(
            data: *mut u8,
            width: usize,
            height: usize,
            bits: usize,
            stride: usize,
            space: Ref,
            info: u32,
        ) -> Ref;
        fn CGContextRelease(context: Ref);
        fn CGContextSetRGBFillColor(context: Ref, red: f64, green: f64, blue: f64, alpha: f64);
        fn CGContextFillRect(context: Ref, rect: Rect);
        fn CGContextScaleCTM(context: Ref, x: f64, y: f64);
        fn CGContextConcatCTM(context: Ref, transform: Transform);
        fn CGContextDrawPDFPage(context: Ref, page: Ref);
    }
    struct Owned(Ref, unsafe extern "C" fn(Ref));
    impl Drop for Owned {
        fn drop(&mut self) {
            unsafe {
                (self.1)(self.0);
            }
        }
    }
    fn owned(value: Ref, release: unsafe extern "C" fn(Ref), what: &str) -> Result<Owned, String> {
        if value.is_null() {
            Err(format!("Could not create PDF {what}"))
        } else {
            Ok(Owned(value, release))
        }
    }
    if bytes.len() as u64 > MAX_INPUT {
        return Err("PDF input exceeds the preview limit".into());
    }
    // SAFETY: bytes outlive provider and document; all owned CF/CG references
    // are released in reverse order. A page is borrowed only while its document
    // lives. The initialized RGBA buffer outlives its drawing context. No native
    // document or page is shared with another thread.
    unsafe {
        let provider = owned(
            CGDataProviderCreateWithData(
                std::ptr::null_mut(),
                bytes.as_ptr().cast(),
                bytes.len(),
                None,
            ),
            CGDataProviderRelease,
            "data provider",
        )?;
        let document = owned(
            CGPDFDocumentCreateWithProvider(provider.0),
            CGPDFDocumentRelease,
            "document (the file may be damaged)",
        )?;
        if !CGPDFDocumentIsUnlocked(document.0) {
            return Err("This PDF is locked; open it in an external viewer to unlock it".into());
        }
        let total = CGPDFDocumentGetNumberOfPages(document.0);
        if total == 0 || total > 100_000 || number == 0 || number > total {
            return Err("PDF page number/count is outside the supported range".into());
        }
        let page = CGPDFDocumentGetPage(document.0, number);
        if page.is_null() {
            return Err("Could not read this PDF page".into());
        }
        let bounds = CGPDFPageGetBoxRect(page, 1); // kCGPDFCropBox
        let rotation = CGPDFPageGetRotationAngle(page).rem_euclid(180);
        let size = if rotation == 90 {
            dimensions(bounds.h, bounds.w)?
        } else {
            dimensions(bounds.w, bounds.h)?
        };
        let length = size[0]
            .checked_mul(size[1])
            .and_then(|value| value.checked_mul(4))
            .ok_or("PDF raster allocation overflow")?;
        let mut rgba = Vec::new();
        rgba.try_reserve_exact(length)
            .map_err(|_| "Could not allocate the PDF page raster")?;
        rgba.resize(length, 255);
        let color = owned(
            CGColorSpaceCreateWithName(kCGColorSpaceSRGB),
            CGColorSpaceRelease,
            "sRGB color space",
        )?;
        let context = owned(
            CGBitmapContextCreate(
                rgba.as_mut_ptr(),
                size[0],
                size[1],
                8,
                size[0] * 4,
                color.0,
                1,
            ),
            CGContextRelease,
            "drawing context",
        )?;
        let rect = Rect {
            x: 0.0,
            y: 0.0,
            w: size[0] as f64,
            h: size[1] as f64,
        };
        CGContextSetRGBFillColor(context.0, 1.0, 1.0, 1.0, 1.0);
        CGContextFillRect(context.0, rect);
        let (width, height) = if rotation == 90 {
            (bounds.h, bounds.w)
        } else {
            (bounds.w, bounds.h)
        };
        let scale = (size[0] as f64 / width).min(size[1] as f64 / height);
        CGContextScaleCTM(context.0, scale, scale);
        let point_rect = Rect {
            x: 0.0,
            y: 0.0,
            w: size[0] as f64 / scale,
            h: size[1] as f64 / scale,
        };
        CGContextConcatCTM(
            context.0,
            CGPDFPageGetDrawingTransform(page, 1, point_rect, 0, true),
        );
        CGContextDrawPDFPage(context.0, page);
        drop(context);
        Ok(Page {
            size,
            rgba,
            number,
            total,
        })
    }
}

struct Run {
    receiver: mpsc::Receiver<Result<Content, String>>,
    cancelled: Arc<AtomicBool>,
    started: Instant,
    search: bool,
    continuation: bool,
    progress: Arc<AtomicUsize>,
}
impl Drop for Run {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}
fn start(
    identity: PreviewIdentity,
    number: usize,
    ctx: &egui::Context,
    mode: Mode,
) -> Result<Run, String> {
    start_job(identity, number, ctx, Job::Page(mode))
}

fn start_job(
    identity: PreviewIdentity,
    number: usize,
    ctx: &egui::Context,
    job: Job,
) -> Result<Run, String> {
    crate::provider_runtime::activate_builtin_explained(
        "native-preview",
        &crate::provider_runtime::ActivationRequest {
            capability: crate::provider_runtime::ProviderCapability::PreviewImage,
            root: identity.path.parent().unwrap_or(std::path::Path::new("/")),
            extension: Some("pdf"),
            bytes: Some(identity.size),
        },
    )?;
    let (sender, receiver) = mpsc::channel();
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel = cancelled.clone();
    let progress = Arc::new(AtomicUsize::new(0));
    let scanned = progress.clone();
    let search = matches!(&job, Job::Search(_));
    let repaint = ctx.clone();
    crate::workload::submit(
        crate::workload::TaskSpec::new(
            crate::workload::TaskKind::Preview,
            identity.path.parent().unwrap_or(std::path::Path::new("/")),
            0,
        )
        .priority(crate::workload::Priority::Interactive)
        .estimated_bytes(MAX_INPUT),
        move |token| {
            let result = load_job(
                &identity,
                number,
                || token.is_cancelled() || cancel.load(Ordering::Acquire),
                &job,
                &scanned,
            );
            let _ = sender.send(result);
            repaint.request_repaint();
        },
    )
    .map_err(|error| format!("Could not start PDF preview: {error:?}"))?;
    Ok(Run {
        receiver,
        cancelled,
        started: Instant::now(),
        search,
        continuation: false,
        progress,
    })
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum MatchingPageOrder {
    #[default]
    FirstPage,
    LastPage,
    MostMatches,
}

#[derive(Clone, PartialEq, Eq)]
struct SearchHistoryEntry {
    query: crate::pdf_search::Query,
    pages_input: String,
    limit_input: String,
}

impl SearchHistoryEntry {
    fn mode_label(&self) -> &'static str {
        if self.query.regex {
            "Regex"
        } else if self.query.literal_alternatives {
            "Any literal"
        } else {
            "Literal"
        }
    }

    fn pages_label(&self) -> &str {
        if self.pages_input.trim().is_empty() {
            "all pages"
        } else {
            &self.pages_input
        }
    }

    fn matches_filter(&self, filter: &str, case_sensitive: bool) -> bool {
        [&*self.query.text, self.pages_label(), self.mode_label()]
            .into_iter()
            .any(|value| crate::fuzzy::is_match_case(filter, value, case_sensitive))
    }
}

#[derive(Default)]
struct Slot {
    identity: Option<PreviewIdentity>,
    number: usize,
    total: usize,
    zoom: f32,
    page_input: String,
    mode: Mode,
    text: Option<(usize, Arc<str>)>,
    texture: Option<(usize, egui::TextureHandle)>,
    run: Option<Run>,
    error: Option<String>,
    search_query: String,
    search_history: Vec<SearchHistoryEntry>,
    history_filter: String,
    history_menu_open: bool,
    history_menu_cursor: usize,
    history_position: Option<usize>,
    search_draft: Option<SearchHistoryEntry>,
    search_pages: String,
    search_page_count: usize,
    search_case: bool,
    search_smart_case: bool,
    search_regex: bool,
    search_literal_alternatives: bool,
    search_match_limit: String,
    search_stop_after_first_matching_page: bool,
    search_from_last_page: bool,
    open_single_match: bool,
    search_dot_all: bool,
    search_line_anchors: bool,
    search_whole_words: bool,
    search_whole_line: bool,
    search_report: Option<crate::pdf_search::Report>,
    show_unmatched_pages: bool,
    show_only_textless_pages: bool,
    matching_page_order: MatchingPageOrder,
    ranked_page_indices: Option<Vec<usize>>,
    location_filter: crate::preview_find::MatchFilter,
    location_filter_paused: bool,
    location_page_scope: Option<usize>,
    one_match_per_page: bool,
    open_location_list: bool,
    location_filter_history: crate::preview_find::MatchFilterHistory,
    location_cursor: usize,
    reverse_location_list: bool,
    marked_locations: std::collections::BTreeSet<usize>,
    hidden_locations: std::collections::BTreeSet<(usize, usize)>,
    hidden_location_batches: Vec<Vec<(usize, usize)>>,
    redo_location_hides: Vec<Vec<(usize, usize)>>,
    show_only_marked_locations: bool,
    filtered_locations: Option<Vec<usize>>,
    search_error: Option<String>,
}
impl Slot {
    fn search_entry(&self) -> SearchHistoryEntry {
        SearchHistoryEntry {
            query: crate::pdf_search::Query {
                text: self.search_query.clone(),
                case_sensitive: self.search_case,
                smart_case: self.search_smart_case,
                regex: self.search_regex,
                literal_alternatives: self.search_literal_alternatives,
                dot_all: self.search_dot_all,
                line_anchors: self.search_line_anchors,
                stop_after_first_matching_page: self.search_stop_after_first_matching_page,
                search_from_last_page: self.search_from_last_page,
                whole_words: self.search_whole_words,
                whole_line: self.search_whole_line,
                ..Default::default()
            },
            pages_input: self.search_pages.clone(),
            limit_input: self.search_match_limit.clone(),
        }
    }

    fn leave_search_history(&mut self) {
        self.history_position = None;
        self.search_draft = None;
    }

    fn navigate_search_history(&mut self, older: bool) {
        if older {
            let next = self.history_position.map_or(0, |index| index + 1);
            if let Some(entry) = self.search_history.get(next).cloned() {
                if self.history_position.is_none() {
                    self.search_draft = Some(self.search_entry());
                }
                self.history_position = Some(next);
                self.restore_search(entry);
            }
        } else if let Some(index) = self.history_position {
            if index > 0 {
                self.history_position = Some(index - 1);
                self.restore_search(self.search_history[index - 1].clone());
            } else if let Some(draft) = self.search_draft.take() {
                self.history_position = None;
                self.restore_search(draft);
            }
        }
    }

    fn remember_search(&mut self, entry: SearchHistoryEntry) {
        const HISTORY_LIMIT: usize = 12;
        self.search_history.retain(|previous| previous != &entry);
        self.search_history.insert(0, entry);
        self.search_history.truncate(HISTORY_LIMIT);
    }

    fn restore_search(&mut self, entry: SearchHistoryEntry) {
        let query = entry.query;
        self.search_query = query.text;
        self.search_pages = entry.pages_input;
        self.search_case = query.case_sensitive;
        self.search_smart_case = query.smart_case;
        self.search_regex = query.regex;
        self.search_literal_alternatives = query.literal_alternatives;
        self.search_dot_all = query.dot_all;
        self.search_line_anchors = query.line_anchors;
        self.search_stop_after_first_matching_page = query.stop_after_first_matching_page;
        self.search_from_last_page = query.search_from_last_page;
        self.search_whole_words = query.whole_words;
        self.search_whole_line = query.whole_line;
        self.search_match_limit = entry.limit_input;
        self.search_report = None;
        self.search_error = None;
    }
}

struct DocumentSearchHistory {
    identity: PreviewIdentity,
    entries: Vec<SearchHistoryEntry>,
}

fn archive_search_history(slot: &mut Slot, histories: &mut Vec<DocumentSearchHistory>) {
    const DOCUMENT_LIMIT: usize = 8;
    if let Some(identity) = &slot.identity
        && !slot.search_history.is_empty()
    {
        histories.retain(|history| history.identity.path != identity.path);
        histories.insert(
            0,
            DocumentSearchHistory {
                identity: identity.clone(),
                entries: std::mem::take(&mut slot.search_history),
            },
        );
        histories.truncate(DOCUMENT_LIMIT);
    }
}

#[derive(Default)]
pub struct Cache {
    slots: [Slot; 2],
    search_histories: [Vec<DocumentSearchHistory>; 2],
}
impl Cache {
    pub fn retain(
        &mut self,
        ctx: &egui::Context,
        left: Option<&PreviewIdentity>,
        right: Option<&PreviewIdentity>,
    ) {
        for (((slot, histories), identity), side) in self
            .slots
            .iter_mut()
            .zip(&mut self.search_histories)
            .zip([left, right])
            .zip(["left", "right"])
        {
            if slot.identity.as_ref() != identity {
                archive_search_history(slot, histories);
                *slot = Slot::default();
                let id = egui::Id::new(("pdf-page-text", side));
                ctx.data_mut(|data| {
                    data.remove::<TextLayout>(id);
                    data.remove::<crate::preview_find::PreviewFind>(id.with("find"));
                    data.remove::<(PreviewIdentity, usize)>(id.with("page"));
                });
            }
        }
    }
    #[cfg(any(test, feature = "visual-qa"))]
    pub fn shown_page(&self, side: &str) -> Option<usize> {
        let slot = &self.slots[usize::from(side == "right")];
        match slot.mode {
            Mode::Image => slot.texture.as_ref().map(|(page, _)| *page),
            Mode::Text => slot.text.as_ref().map(|(page, _)| *page),
        }
    }
    #[cfg(feature = "visual-qa")]
    pub fn search_pages(&self, side: &str) -> Option<Vec<usize>> {
        self.slots[usize::from(side == "right")]
            .search_report
            .as_ref()
            .map(|report| report.hits.iter().map(|hit| hit.page).collect())
    }
    #[cfg(feature = "visual-qa")]
    pub fn search_modes(&self, side: &str) -> Option<[bool; 3]> {
        self.slots[usize::from(side == "right")]
            .search_report
            .as_ref()
            .map(|report| {
                [
                    report.query.regex,
                    report.query.whole_words,
                    report.query.smart_case,
                ]
            })
    }
    #[cfg(feature = "visual-qa")]
    pub fn diagnostic(&self, side: &str) -> String {
        let slot = &self.slots[usize::from(side == "right")];
        format!(
            "page={}/{}, shown={:?}, running={}, error={:?}",
            slot.number,
            slot.total,
            self.shown_page(side),
            slot.run.is_some(),
            slot.error
        )
    }
    #[cfg(feature = "visual-qa")]
    pub fn ready(&self, side: &str) -> bool {
        self.shown_page(side).is_some()
    }
    pub fn render(&mut self, ui: &mut egui::Ui, identity: &PreviewIdentity, side: &str) {
        if !cfg!(target_os = "macos") {
            ui.label("Native PDF page previews require macOS. Use Open externally to view this document.");
            return;
        }
        ui.spacing_mut().item_spacing.x = 6.0;
        let index = usize::from(side == "right");
        let slot = &mut self.slots[index];
        let histories = &mut self.search_histories[index];
        if !crate::feature_flags::enabled(crate::feature_flags::RiskyFeature::ImagePreview) {
            archive_search_history(slot, histories);
            *slot = Slot::default();
            ui.label("PDF preview is turned off under Developer diagnostics / Runtime controls");
            return;
        }
        if slot.identity.as_ref() != Some(identity) {
            archive_search_history(slot, histories);
            let search_history = histories
                .iter()
                .position(|history| history.identity == *identity)
                .map(|index| histories.remove(index).entries)
                .unwrap_or_default();
            *slot = Slot {
                identity: Some(identity.clone()),
                search_history,
                number: 1,
                zoom: 1.0,
                page_input: "1".into(),
                ..Default::default()
            };
            match start(identity.clone(), 1, ui.ctx(), Mode::Image) {
                Ok(run) => slot.run = Some(run),
                Err(error) => slot.error = Some(error),
            }
        }
        let mut requested = None;
        if let Some(run) = &slot.run {
            match run.receiver.try_recv() {
                Ok(Ok(Content::Search(mut report))) => {
                    let continuation = run.continuation;
                    let mut marks = std::collections::BTreeSet::new();
                    if continuation && let Some(mut previous) = slot.search_report.take() {
                        let marked_keys: Vec<_> = slot
                            .marked_locations
                            .iter()
                            .map(|&index| {
                                let location = &previous.locations[index];
                                (location.page, location.match_index)
                            })
                            .collect();
                        previous.append_continuation(report);
                        marks.extend(marked_keys.into_iter().filter_map(|key| {
                            previous
                                .locations
                                .binary_search_by_key(&key, |location| {
                                    (location.page, location.match_index)
                                })
                                .ok()
                        }));
                        report = previous;
                    }
                    if slot.open_single_match
                        && report.pages_skipped == 0
                        && let [hit] = report.hits.as_slice()
                        && hit.count == 1
                        && !hit.limited
                    {
                        requested = Some(hit.page);
                        prepare_search_hit(ui, slot, side, report.query.page_find());
                    }
                    slot.location_filter.query.clear();
                    slot.location_filter_history.reset_recall();
                    slot.location_cursor = 0;
                    slot.marked_locations = marks;
                    if continuation {
                        let available = |key: &(usize, usize)| {
                            report
                                .locations
                                .binary_search_by_key(key, |location| {
                                    (location.page, location.match_index)
                                })
                                .is_ok()
                        };
                        slot.hidden_locations.retain(available);
                        for history in [
                            &mut slot.hidden_location_batches,
                            &mut slot.redo_location_hides,
                        ] {
                            history.retain_mut(|batch| {
                                batch.retain(available);
                                !batch.is_empty()
                            });
                        }
                    } else {
                        slot.hidden_locations.clear();
                        slot.hidden_location_batches.clear();
                        slot.redo_location_hides.clear();
                        slot.location_page_scope = None;
                    }
                    slot.show_only_marked_locations = false;
                    slot.filtered_locations = None;
                    slot.ranked_page_indices = None;
                    slot.search_report = Some(report);
                    slot.search_error = None;
                    slot.run = None;
                }
                Ok(Ok(Content::Text {
                    text,
                    number,
                    total,
                })) => {
                    slot.text = Some((number, text));
                    slot.total = total;
                    slot.run = None;
                    slot.error = None;
                }
                Ok(Ok(Content::Image(page))) => {
                    let image = egui::ColorImage::from_rgba_unmultiplied(page.size, &page.rgba);
                    slot.texture = Some((
                        page.number,
                        ui.ctx().load_texture(
                            format!("pdf-{side}"),
                            image,
                            egui::TextureOptions::LINEAR,
                        ),
                    ));
                    slot.total = page.total;
                    slot.run = None;
                    slot.error = None;
                }
                Ok(Err(error)) => {
                    let search = run.search;
                    slot.run = None;
                    if search {
                        slot.search_error = Some(error);
                    } else {
                        slot.error = Some(error);
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    let search = run.search;
                    slot.run = None;
                    if search {
                        slot.search_error =
                            Some("PDF search worker stopped before completing".into());
                    } else {
                        slot.error = Some("PDF worker stopped before completing".into());
                    }
                }
                Err(mpsc::TryRecvError::Empty) if run.started.elapsed() > TIMEOUT => {
                    let search = run.search;
                    slot.run = None;
                    if search {
                        slot.search_error =
                            Some("PDF search timed out; retry or open externally".into());
                    } else {
                        slot.error = Some("PDF preview timed out; retry or open externally".into());
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let old_mode = slot.mode;
        ui.horizontal(|ui| {
            ui.selectable_value(&mut slot.mode, Mode::Image, "Page image");
            let text_button = ui.selectable_value(&mut slot.mode, Mode::Text, "Page text");
            #[cfg(any(test, feature = "visual-qa"))]
            ui.ctx().data_mut(|data| {
                data.insert_temp(egui::Id::new(("pdf-text-mode", side)), text_button.rect)
            });
            text_button.on_hover_text("Search and copy extracted text from this page; no OCR");
        });
        if old_mode != slot.mode {
            slot.run = None;
            slot.error = None;
            let cached = match slot.mode {
                Mode::Image => slot.texture.is_some(),
                Mode::Text => slot.text.is_some(),
            };
            if !cached {
                requested = Some(slot.number);
            }
        }
        ui.horizontal_wrapped(|ui| {
            let previous = ui.add_enabled(
                slot.run.is_none() && slot.number > 1,
                egui::Button::new("Previous page"),
            );
            #[cfg(any(test, feature = "visual-qa"))]
            ui.ctx().data_mut(|data| {
                data.insert_temp(egui::Id::new(("pdf-previous", side)), previous.rect)
            });
            if previous.clicked() {
                #[cfg(feature = "visual-qa")]
                log::info!("PDF UI Previous accepted at page {}", slot.number);
                requested = Some(slot.number - 1);
            }
            ui.label(format!(
                "Page {} / {}",
                slot.number,
                if slot.total == 0 {
                    "…".into()
                } else {
                    slot.total.to_string()
                }
            ));
            let next = ui.add_enabled(
                slot.run.is_none() && slot.number < slot.total,
                egui::Button::new("Next page"),
            );
            #[cfg(any(test, feature = "visual-qa"))]
            ui.ctx()
                .data_mut(|data| data.insert_temp(egui::Id::new(("pdf-next", side)), next.rect));
            if next.clicked() {
                #[cfg(feature = "visual-qa")]
                log::info!("PDF UI Next accepted at page {}", slot.number);
                requested = Some(slot.number + 1);
            }
            let field = ui.add_enabled(
                slot.run.is_none() && slot.total > 0,
                egui::TextEdit::singleline(&mut slot.page_input)
                    .id(egui::Id::new(("pdf-page-input", side)))
                    .desired_width(40.0)
                    .char_limit(6)
                    .hint_text("Page"),
            );
            field.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::TextEdit,
                    field.enabled(),
                    "PDF page number",
                )
            });
            if ui
                .add_enabled(
                    slot.run.is_none() && slot.total > 0,
                    egui::Button::new("Go to page"),
                )
                .clicked()
                || (field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)))
            {
                match slot.page_input.trim().parse::<usize>() {
                    Ok(number) if (1..=slot.total).contains(&number) => requested = Some(number),
                    _ => slot.error = Some(format!("Enter a page number from 1 to {}", slot.total)),
                }
            }
            if ui
                .add_enabled(slot.mode == Mode::Image, egui::Button::new("−"))
                .on_hover_text("Zoom PDF out")
                .clicked()
            {
                slot.zoom = (slot.zoom / 1.25).max(0.25);
            }
            if ui
                .add_enabled(slot.mode == Mode::Image, egui::Button::new("+"))
                .on_hover_text("Zoom PDF in")
                .clicked()
            {
                slot.zoom = (slot.zoom * 1.25).min(4.0);
            }
            if ui
                .add_enabled(slot.mode == Mode::Image, egui::Button::new("Fit"))
                .clicked()
            {
                slot.zoom = 1.0;
            }
            if slot.mode == Mode::Image {
                ui.label(format!("{:.0}% of Fit", slot.zoom * 100.0));
            }
        });
        render_document_search(ui, slot, identity, side, &mut requested);
        if let Some(error) = &slot.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
            if ui.button("Retry PDF page").clicked() {
                requested = Some(slot.number);
            }
        }
        if let Some(number) = requested {
            if number != slot.number {
                slot.texture = None;
                slot.text = None;
            }
            slot.number = number;
            slot.page_input = number.to_string();
            slot.error = None;
            match start(identity.clone(), number, ui.ctx(), slot.mode) {
                Ok(run) => slot.run = Some(run),
                Err(error) => slot.error = Some(error),
            }
        }
        if slot.run.is_some() {
            ui.spinner();
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(50));
        }
        if slot.mode == Mode::Text {
            if let Some((number, text)) = &slot.text {
                render_page_text(ui, identity, side, *number, text);
            }
            return;
        }
        if let Some((number, texture)) = &slot.texture {
            ui.small("Raster preview; links, forms and scripts are inactive. Page text offers search and copying.");
            let available = ui.available_size().max(egui::vec2(1.0, 1.0));
            let pixels = texture.size_vec2();
            let scale = (available.x / pixels.x).min(available.y / pixels.y) * slot.zoom;
            egui::ScrollArea::both()
                .id_salt(("pdf-page", side, number))
                .auto_shrink([false; 2])
                .show(ui, |ui| {
                    ui.add(
                        egui::Image::new((texture.id(), pixels * scale))
                            .alt_text(format!("PDF page {number} of {}", slot.total)),
                    );
                });
        }
    }
}

fn render_document_search(
    ui: &mut egui::Ui,
    slot: &mut Slot,
    identity: &PreviewIdentity,
    side: &str,
    requested: &mut Option<usize>,
) {
    let mut start_search = false;
    let mut cancel_search = false;
    let mut picked = None;
    let mut refined_pages = None;
    let mut resume_pages = None;
    let mut finish_remaining = false;
    let mut recalled_search = None;
    let query_id = egui::Id::new(("pdf-document-search-input", side));
    let response = egui::CollapsingHeader::new("Search entire PDF")
        .id_salt(("pdf-document-search", side))
        .show(ui, |ui| {
            let busy = slot.run.is_some();
            if !busy && ui.memory(|memory| memory.has_focus(query_id)) {
                let direction = ui.input_mut(|input| {
                    if input.consume_key(egui::Modifiers::ALT, egui::Key::ArrowUp) {
                        Some(true)
                    } else if input.consume_key(egui::Modifiers::ALT, egui::Key::ArrowDown) {
                        Some(false)
                    } else {
                        None
                    }
                });
                if let Some(older) = direction {
                    slot.navigate_search_history(older);
                }
            }
            ui.horizontal_wrapped(|ui| {
                let query = ui.add_enabled(
                    !busy,
                    egui::TextEdit::singleline(&mut slot.search_query)
                        .id(query_id)
                        .char_limit(256)
                        .desired_width(200.0)
                        .hint_text("Text in all pages"),
                ).on_hover_text("Alt+Up/Down browse search history.");
                let pages = ui.add_enabled(
                    !busy,
                    egui::TextEdit::singleline(&mut slot.search_pages)
                        .char_limit(crate::pdf_search::MAX_PAGE_RANGE_INPUT_CHARS)
                        .desired_width(88.0)
                        .hint_text("All pages"),
                ).on_hover_text("Leave blank for all pages. Use -3 for pages 1–3, 8- for page 8 onward, and ! to skip pages.");
                pages.widget_info(|| egui::WidgetInfo::labeled(
                    egui::WidgetType::TextEdit, !busy, "PDF search page range",
                ));
                let case = ui.add_enabled(
                    !busy,
                    egui::Checkbox::new(&mut slot.search_case, "Match case"),
                );
                let smart = ui.add_enabled(
                    !busy, egui::Checkbox::new(&mut slot.search_smart_case, "Smart case"),
                ).on_hover_text("Ignore case unless the query contains Unicode uppercase characters. Match case overrides this; inline regex flags still apply.");
                let regex =
                    ui.add_enabled(!busy, egui::Checkbox::new(&mut slot.search_regex, "Regex"));
                if regex.changed() {
                    slot.search_literal_alternatives = false;
                }
                let alternatives = ui.add_enabled(
                    !busy, egui::Checkbox::new(&mut slot.search_literal_alternatives, "Any literal"),
                ).on_hover_text("Separate literal alternatives with |, e.g. error | warning.");
                if alternatives.changed() {
                    slot.search_regex = false;
                }
                let dot_all_changed = slot.search_regex && ui.add_enabled(
                    !busy,
                    egui::Checkbox::new(&mut slot.search_dot_all, "Dot matches newline"),
                )
                .on_hover_text("Let . span lines within a page. Inline regex flags can override this setting.")
                .changed();
                let anchors_changed = slot.search_regex && ui.add_enabled(
                    !busy,
                    egui::Checkbox::new(&mut slot.search_line_anchors, "Line anchors"),
                )
                .on_hover_text("Let ^ and $ match each line boundary within a page.")
                .changed();
                let words = ui.add_enabled(
                    !busy,
                    egui::Checkbox::new(&mut slot.search_whole_words, "Whole words"),
                );
                if words.changed() {
                    slot.search_whole_line = false;
                }
                let line = ui.add_enabled(
                    !busy,
                    egui::Checkbox::new(&mut slot.search_whole_line, "Whole line"),
                ).on_hover_text("Require the match to start and end at line boundaries.");
                if line.changed() {
                    slot.search_whole_words = false;
                }
                let match_limit = ui.add_enabled(
                    !busy,
                    egui::TextEdit::singleline(&mut slot.search_match_limit)
                        .desired_width(130.0)
                        .char_limit(8)
                        .hint_text("Matches per page"),
                ).on_hover_text("Leave blank for the default limit of 4096. Enter 1 to stop at the first match.");
                match_limit.widget_info(|| egui::WidgetInfo::labeled(
                    egui::WidgetType::TextEdit, !busy, "Matches per page",
                ));
                let stop_early = ui.add_enabled(
                    !busy,
                    egui::Checkbox::new(&mut slot.search_stop_after_first_matching_page, "Stop after first matching page"),
                ).on_hover_text("Skip later pages after finding a page with a match.");
                let reverse = ui.add_enabled(
                    !busy, egui::Checkbox::new(&mut slot.search_from_last_page, "Search from last page"),
                ).on_hover_text("Check the selected pages from highest to lowest.");
                if query.changed() || pages.changed() || case.changed() || regex.changed() || alternatives.changed() || words.changed() || line.changed() || smart.changed() || dot_all_changed || anchors_changed || match_limit.changed() || stop_early.changed() || reverse.changed() {
                    slot.leave_search_history();
                    slot.search_report = None;
                    slot.search_error = None;
                }
                let search = ui.add_enabled(
                    !busy && slot.total > 0 && !slot.search_query.is_empty(),
                    egui::Button::new(if slot.search_pages.trim().is_empty() { "Search all pages" } else { "Search page range" }),
                );
                start_search = search.clicked()
                    || (!busy
                        && (query.lost_focus() || pages.lost_focus() || match_limit.lost_focus())
                        && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                #[cfg(any(test, feature = "visual-qa"))]
                ui.ctx().data_mut(|data| {
                    data.insert_temp(
                        egui::Id::new(("pdf-document-search-smart", side)),
                        smart.rect,
                    );
                    data.insert_temp(
                        egui::Id::new(("pdf-document-search-regex", side)),
                        regex.rect,
                    );
                    data.insert_temp(
                        egui::Id::new(("pdf-document-search-words", side)),
                        words.rect,
                    );
                    data.insert_temp(
                        egui::Id::new(("pdf-document-search-query", side)),
                        query.rect,
                    );
                    data.insert_temp(
                        egui::Id::new(("pdf-document-search-start", side)),
                        search.rect,
                    );
                });
            });
            if !slot.search_history.is_empty() {
                ui.add_enabled_ui(!busy, |ui| {
                    let opening = !slot.history_menu_open;
                    let menu = egui::ComboBox::from_id_salt(("pdf-search-history", side))
                        .selected_text("Search history")
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                        .show_ui(ui, |ui| {
                            let filter_id = egui::Id::new(("pdf-search-history-filter", side));
                            if opening {
                                slot.history_menu_cursor = 0;
                            }
                            let (up, down, accept) = if !busy && ui.memory(|memory| memory.has_focus(filter_id)) {
                                ui.input_mut(|input| {
                                    let plain = egui::Modifiers::NONE;
                                    (
                                        input.consume_key(plain, egui::Key::ArrowUp),
                                        input.consume_key(plain, egui::Key::ArrowDown),
                                        input.consume_key(plain, egui::Key::Enter),
                                    )
                                })
                            } else {
                                (false, false, false)
                            };
                            if up || down {
                                ui.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
                            }
                            let filter = ui.add(
                                egui::TextEdit::singleline(&mut slot.history_filter)
                                    .id(filter_id)
                                    .hint_text("Filter search history")
                                    .char_limit(104),
                            ).on_hover_text("Up/Down to choose a search, Enter to restore it.");
                            if opening {
                                filter.request_focus();
                            }
                            filter.widget_info(|| egui::WidgetInfo::labeled(
                                egui::WidgetType::TextEdit, true, "Filter search history",
                            ));
                            if filter.changed() {
                                slot.history_menu_cursor = 0;
                            }
                            let query = slot.history_filter.trim();
                            let case_sensitive = query.chars().any(char::is_uppercase);
                            let entries: Vec<_> = slot.search_history.iter().filter(|entry| {
                                query.is_empty() || entry.matches_filter(query, case_sensitive)
                            }).collect();
                            if entries.is_empty() {
                                ui.label("No matching searches");
                                return;
                            }
                            slot.history_menu_cursor = (slot.history_menu_cursor + usize::from(down))
                                .saturating_sub(usize::from(up))
                                .min(entries.len() - 1);
                            let mut selected = accept.then_some(slot.history_menu_cursor);
                            for (index, entry) in entries.iter().enumerate() {
                                let label = format!(
                                    "{} · {} · {}",
                                    crate::display_name::visible_controls(&entry.query.text),
                                    entry.mode_label(), entry.pages_label(),
                                );
                                let response = ui.add(egui::Button::selectable(index == slot.history_menu_cursor, label).truncate());
                                if (up || down) && index == slot.history_menu_cursor {
                                    response.scroll_to_me(Some(egui::Align::Center));
                                }
                                if response.clicked() {
                                    selected = Some(index);
                                }
                            }
                            if let Some(index) = selected {
                                recalled_search = Some(entries[index].clone());
                                ui.close();
                            }
                        });
                    slot.history_menu_open = menu.inner.is_some() && recalled_search.is_none();
                    #[cfg(test)]
                    ui.ctx().data_mut(|data| data.insert_temp(
                        egui::Id::new(("pdf-search-history-button", side)), menu.response.rect,
                    ));
                });
            }
            ui.add_enabled(
                !busy, egui::Checkbox::new(&mut slot.open_single_match, "Open only match automatically"),
            ).on_hover_text("Jump when a completed search finds exactly one match.");
            ui.small("No OCR · up to 4096 pages per search");
            if let Some(run) = slot.run.as_ref().filter(|run| run.search) {
                ui.horizontal(|ui| {
                    let target = slot.search_page_count;
                    ui.label(format!(
                        "Pages searched: {} / {target}",
                        run.progress.load(Ordering::Relaxed),
                    ));
                    if ui.button("Cancel document search").clicked() {
                        cancel_search = true;
                    }
                });
            }
            if let Some(error) = &slot.search_error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            if let Some(report) = &slot.search_report {
                ui.horizontal_wrapped(|ui| {
                    let (count, limited) = report.match_count();
                    let prefix = if limited { "At least " } else { "" };
                    if report.query.match_limit_per_page == Some(1) {
                        ui.label(format!("{} matching pages · first match per page", report.hits.len()));
                    } else {
                        ui.label(format!("{prefix}{count} total matches"));
                    }
                    let copy = ui.add_enabled(!busy, egui::Button::new("Copy page counts as CSV"))
                        .on_hover_text("Copy one row per page, including pages with zero matches.");
                    #[cfg(test)]
                    ui.ctx().data_mut(|data| {
                        data.insert_temp(egui::Id::new(("pdf-page-counts-copy", side)), copy.rect)
                    });
                    if copy.clicked() {
                        ui.ctx().copy_text(report.page_counts_csv());
                    }
                    let ranges = ui.add_enabled(
                        !busy && !report.hits.is_empty(), egui::Button::new("Copy matching page ranges"),
                    ).on_hover_text("Copy a page range expression that can be pasted into another PDF search.");
                    #[cfg(test)]
                    ui.ctx().data_mut(|data| data.insert_temp(
                        egui::Id::new(("pdf-matching-ranges-copy", side)), ranges.rect,
                    ));
                    if ranges.clicked() {
                        ui.ctx().copy_text(report.matching_page_ranges_text());
                    }
                    let refine = ui.add_enabled(
                        !busy && !report.hits.is_empty(), egui::Button::new("Search within matching pages"),
                    ).on_hover_text("Use the matching pages as the range for your next search.");
                    #[cfg(test)]
                    ui.ctx().data_mut(|data| data.insert_temp(
                        egui::Id::new(("pdf-refine-to-matching-pages", side)), refine.rect,
                    ));
                    if refine.clicked() {
                        refined_pages = Some(report.matching_page_ranges_text());
                    }
                    let locations = ui.add_enabled(
                        !busy && !report.locations.is_empty(),
                        egui::Button::new(if report.locations_limited {
                            "Copy match locations (partial)"
                        } else {
                            "Copy match locations"
                        }),
                    ).on_hover_text("Copy page:line:UTF-8 byte column. All coordinates start at 1.");
                    #[cfg(test)]
                    ui.ctx().data_mut(|data| {
                        data.insert_temp(egui::Id::new(("pdf-match-locations-copy", side)), locations.rect)
                    });
                    if locations.clicked() {
                        ui.ctx().copy_text(report.locations_text());
                    }
                    let excerpts = ui.add_enabled(
                        !busy && !report.locations.is_empty(),
                        egui::Button::new(if report.locations_limited {
                            "Copy match excerpts (partial)"
                        } else {
                            "Copy match excerpts"
                        }),
                    ).on_hover_text("Copy each address with its source excerpt as plain text.");
                    #[cfg(test)]
                    ui.ctx().data_mut(|data| data.insert_temp(
                        egui::Id::new(("pdf-match-excerpts-copy", side)), excerpts.rect,
                    ));
                    if excerpts.clicked() {
                        match report.locations_with_excerpts() {
                            Ok(text) => ui.ctx().copy_text(text),
                            Err(error) => slot.search_error = Some(error),
                        }
                    }
                    let json = ui.add_enabled(
                        !busy && !report.locations.is_empty(),
                        egui::Button::new(if report.locations_limited {
                            "Copy matches as JSONL (partial)"
                        } else {
                            "Copy matches as JSONL"
                        }),
                    ).on_hover_text("Copy one JSON object per match, with its page, line, byte column and excerpt.");
                    #[cfg(test)]
                    ui.ctx().data_mut(|data| data.insert_temp(
                        egui::Id::new(("pdf-match-json-copy", side)), json.rect,
                    ));
                    if json.clicked() {
                        match report.locations_json_lines() {
                            Ok(text) => ui.ctx().copy_text(text),
                            Err(error) => slot.search_error = Some(error),
                        }
                    }
                });
                if report.pages_skipped > 0 {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("Stopped after first matching page · {} pages unchecked", report.pages_skipped));
                        let resume = ui.add_enabled(!busy, egui::Button::new("Continue on unchecked pages"));
                        if resume.clicked() {
                            resume_pages = Some(report.unchecked_page_ranges());
                        }
                        let finish = ui.add_enabled(!busy, egui::Button::new("Check all remaining pages"))
                            .on_hover_text("Finish the current search and add results from all unchecked pages.");
                        if finish.clicked() {
                            resume_pages = Some(report.unchecked_page_ranges());
                            finish_remaining = true;
                        }
                    });
                }
                let _statistics = egui::CollapsingHeader::new("Search statistics")
                    .id_salt(("pdf-search-statistics", side))
                    .show(ui, |ui| {
                        let without_text = report.pages_without_text();
                        ui.label(format!(
                            "{} pages checked · {} with text · {without_text} without text",
                            report.total, report.total - without_text,
                        ));
                        ui.label(format!(
                            "{} extracted · {:.3} s scan time",
                            crate::panel::format_size(report.extracted_bytes),
                            report.scan_time.as_secs_f64(),
                        ));
                        let copy = ui.button("Copy statistics as JSON");
                        #[cfg(test)]
                        ui.ctx().data_mut(|data| data.insert_temp(
                            egui::Id::new(("pdf-search-statistics-copy", side)), copy.rect,
                        ));
                        if copy.clicked() {
                            ui.ctx().copy_text(report.statistics_json());
                        }
                    });
                #[cfg(test)]
                ui.ctx().data_mut(|data| data.insert_temp(
                    egui::Id::new(("pdf-search-statistics-header", side)), _statistics.header_response.rect,
                ));
                if !report.hits.is_empty() {
                    let before = report.hits.partition_point(|hit| hit.page < slot.number);
                    let after = report.hits.partition_point(|hit| hit.page <= slot.number);
                    let previous = before.checked_sub(1).and_then(|index| report.hits.get(index));
                    let next = report.hits.get(after);
                    ui.horizontal_wrapped(|ui| {
                        for (label, target) in [
                            ("Previous matching page", previous),
                            ("Next matching page", next),
                        ] {
                            let response = ui.add_enabled(
                                !busy && target.is_some(), egui::Button::new(label),
                            );
                            #[cfg(test)]
                            ui.ctx().data_mut(|data| data.insert_temp(
                                egui::Id::new(("pdf-matching-page", side, label)), response.rect,
                            ));
                            if response.clicked() && let Some(hit) = target {
                                picked = Some((hit.page, Some(report.query.page_find())));
                            }
                        }
                    });
                }
                if !report.locations.is_empty() {
                    let _list = egui::CollapsingHeader::new("Match locations")
                        .id_salt(("pdf-document-match-locations", side))
                        .open(std::mem::take(&mut slot.open_location_list).then_some(true))
                        .show(ui, |ui| {
                            let filter_id = egui::Id::new(("pdf-location-filter", side));
                            let filter_focused = !busy && ui.memory(|memory| memory.has_focus(filter_id));
                            let (older, newer) = if filter_focused {
                                ui.input_mut(|input| (
                                    input.consume_key(egui::Modifiers::CTRL, egui::Key::P),
                                    input.consume_key(egui::Modifiers::CTRL, egui::Key::N),
                                ))
                            } else {
                                (false, false)
                            };
                            let recalled = (older || newer)
                                && slot.location_filter_history.recall(&mut slot.location_filter, older);
                            let clear_filter = filter_focused && !slot.location_filter.query.is_empty()
                                && ui.input_mut(|input| input.consume_key(egui::Modifiers::CTRL, egui::Key::U));
                            if clear_filter {
                                slot.location_filter_history.remember(&slot.location_filter);
                                slot.location_filter.query.clear();
                            }
                            let (previous_mark, next_mark, up, down, previous_page, next_page, page_up, page_down, first, last, mark_current, accept, mut hide_current) = if filter_focused {
                                ui.input_mut(|input| {
                                    let plain = egui::Modifiers::NONE;
                                    (
                                        input.consume_key(egui::Modifiers::ALT, egui::Key::ArrowUp),
                                        input.consume_key(egui::Modifiers::ALT, egui::Key::ArrowDown),
                                        input.consume_key(plain, egui::Key::ArrowUp),
                                        input.consume_key(plain, egui::Key::ArrowDown),
                                        input.consume_key(egui::Modifiers::CTRL, egui::Key::PageUp),
                                        input.consume_key(egui::Modifiers::CTRL, egui::Key::PageDown),
                                        input.consume_key(plain, egui::Key::PageUp),
                                        input.consume_key(plain, egui::Key::PageDown),
                                        input.consume_key(egui::Modifiers::CTRL, egui::Key::Home),
                                        input.consume_key(egui::Modifiers::CTRL, egui::Key::End),
                                        input.consume_key(egui::Modifiers::SHIFT, egui::Key::Enter),
                                        input.consume_key(plain, egui::Key::Enter),
                                        input.consume_key(egui::Modifiers::ALT, egui::Key::Delete),
                                    )
                                })
                            } else {
                                (false, false, false, false, false, false, false, false, false, false, false, false, false)
                            };
                            if up || down {
                                // egui may have queued focus movement before this widget consumed the arrow.
                                ui.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
                            }
                            let filter = ui.add(
                                egui::TextEdit::singleline(&mut slot.location_filter.query)
                                    .id(filter_id)
                                    .event_filter(egui::EventFilter {
                                        horizontal_arrows: true,
                                        vertical_arrows: true,
                                        ..Default::default()
                                    })
                                    .hint_text("Filter match snippets")
                                    .char_limit(crate::preview_find::MatchFilter::MAX_CHARS),
                            ).on_hover_text("Up/Down to choose a match, Page Up/Down to move by a screen, Ctrl+Page Up/Down to move between PDF pages, Ctrl+Home/End for first/last, Alt+Up/Down for marked results, Shift+Enter to toggle a mark, Enter to jump, Alt+Delete to hide, Ctrl+U to clear this filter, Ctrl+P/N for filter history. Use 'word for exact text, 'word' for whole words, ^word or word$ for excerpt boundaries, and !word, !'word', !^word or !word$ to exclude. Put | between alternatives and use \\ before spaces or literal filter operators.");
                            filter.widget_info(|| egui::WidgetInfo::labeled(
                                egui::WidgetType::TextEdit, true, "Filter match snippets",
                            ));
                            #[cfg(test)]
                            ui.ctx().data_mut(|data| data.insert_temp(filter_id, filter.rect));
                            if filter.changed() {
                                slot.location_filter_history.reset_recall();
                            }
                            let chosen = !busy && slot.location_filter_history.menu(
                                ui, filter_id.with("history"), &mut slot.location_filter,
                            );
                            if chosen {
                                ui.memory_mut(|memory| memory.request_focus(filter_id));
                            }
                            let case_changed = crate::preview_find::excerpt_case_control(ui, filter_id, &mut slot.location_filter.case);
                            let syntax_changed = slot.location_filter.syntax_control(ui, filter_id);
                            let pause = ui.checkbox(&mut slot.location_filter_paused, "Pause snippet filter");
                            let invert = ui.checkbox(&mut slot.location_filter.invert, "Invert snippet filter");
                            let filter_changed = recalled || clear_filter || filter.changed() || chosen || case_changed || syntax_changed || pause.changed() || invert.changed();
                            if filter_changed {
                                slot.location_cursor = 0;
                                slot.filtered_locations = None;
                            }
                            let marked_only = ui.checkbox(
                                &mut slot.show_only_marked_locations, "Show only marked",
                            );
                            #[cfg(test)]
                            ui.ctx().data_mut(|data| data.insert_temp(
                                egui::Id::new(("pdf-only-marked", side)), marked_only.rect,
                            ));
                            let order = ui.checkbox(&mut slot.reverse_location_list, "Last match first");
                            #[cfg(test)]
                            ui.ctx().data_mut(|data| data.insert_temp(
                                egui::Id::new(("pdf-reverse-locations", side)), order.rect,
                            ));
                            let order_changed = order.changed();
                            let one_per_page = ui.checkbox(&mut slot.one_match_per_page, "One match per page")
                                .on_hover_text("Keep the first eligible match on each page in the list and its exports.");
                            #[cfg(test)]
                            ui.ctx().data_mut(|data| data.insert_temp(
                                egui::Id::new(("pdf-one-match-per-page", side)), one_per_page.rect,
                            ));
                            if marked_only.changed() || order_changed || one_per_page.changed() {
                                slot.location_cursor = 0;
                            }
                            let mut page_scope_changed = false;
                            if let Some(page) = slot.location_page_scope {
                                let clear = ui.button(format!("Page {page} only · Show all pages"));
                                #[cfg(test)]
                                ui.ctx().data_mut(|data| data.insert_temp(
                                    egui::Id::new(("pdf-clear-location-page-scope", side)), clear.rect,
                                ));
                                if clear.clicked() {
                                    slot.location_page_scope = None;
                                    slot.location_cursor = 0;
                                    page_scope_changed = true;
                                }
                            }
                            if !slot.hidden_locations.is_empty() || !slot.redo_location_hides.is_empty() {
                                ui.horizontal_wrapped(|ui| {
                                    let restore = ui.add_enabled(!busy && !slot.hidden_locations.is_empty(), egui::Button::new(format!(
                                        "Restore {} hidden locations", slot.hidden_locations.len(),
                                    )));
                                    #[cfg(test)]
                                    ui.ctx().data_mut(|data| data.insert_temp(
                                        egui::Id::new(("pdf-restore-hidden", side)), restore.rect,
                                    ));
                                    if restore.clicked() {
                                        slot.hidden_locations.clear();
                                        slot.hidden_location_batches.clear();
                                        slot.redo_location_hides.clear();
                                        slot.location_cursor = 0;
                                    }
                                    let undo = ui.add_enabled(!busy && !slot.hidden_location_batches.is_empty(), egui::Button::new("Undo last hide"));
                                    #[cfg(test)]
                                    ui.ctx().data_mut(|data| data.insert_temp(
                                        egui::Id::new(("pdf-undo-hide", side)), undo.rect,
                                    ));
                                    if undo.clicked() && let Some(batch) = slot.hidden_location_batches.pop() {
                                        for key in &batch {
                                            slot.hidden_locations.remove(key);
                                        }
                                        slot.redo_location_hides.push(batch);
                                        slot.location_cursor = 0;
                                    }
                                    let redo = ui.add_enabled(!busy && !slot.redo_location_hides.is_empty(), egui::Button::new("Redo hide"));
                                    #[cfg(test)]
                                    ui.ctx().data_mut(|data| data.insert_temp(
                                        egui::Id::new(("pdf-redo-hide", side)), redo.rect,
                                    ));
                                    if redo.clicked() && let Some(batch) = slot.redo_location_hides.pop() {
                                        slot.hidden_locations.extend(batch.iter().copied());
                                        slot.hidden_location_batches.push(batch);
                                        slot.location_cursor = 0;
                                    }
                                });
                            }
                            let query = if slot.location_filter_paused { "" } else { slot.location_filter.query_text() };
                            let filtered = if query.is_empty() {
                                None
                            } else {
                                if slot.filtered_locations.is_none() {
                                    let indices = match slot.location_filter.regex_pattern(query) {
                                        Ok(Some(pattern)) => report.locations.iter().enumerate()
                                            .filter_map(|(index, location)| (pattern.is_match(&location.excerpt) != slot.location_filter.invert).then_some(index))
                                            .collect(),
                                        Ok(None) => report.filter_location_indices(query, slot.location_filter.case, slot.location_filter.literal, slot.location_filter.invert),
                                        Err(error) => {
                                            ui.colored_label(ui.visuals().error_fg_color, error.to_string());
                                            return;
                                        }
                                    };
                                    slot.filtered_locations = Some(indices);
                                }
                                slot.filtered_locations.as_ref()
                            };
                            if let Some(page) = slot.location_page_scope && (previous_page || next_page) {
                                let backward = previous_page != slot.reverse_location_list;
                                let mut candidates = (0..filtered.map_or(report.locations.len(), Vec::len))
                                    .map(|position| filtered.map_or(position, |indices| indices[position]));
                                let eligible = |&index: &usize| {
                                    let location = &report.locations[index];
                                    let direction = if backward { location.page < page } else { location.page > page };
                                    direction
                                        && !slot.hidden_locations.contains(&(location.page, location.match_index))
                                        && (!slot.show_only_marked_locations || slot.marked_locations.contains(&index))
                                };
                                let target = if backward { candidates.rfind(eligible) } else { candidates.find(eligible) };
                                if let Some(index) = target {
                                    slot.location_page_scope = Some(report.locations[index].page);
                                    slot.location_cursor = 0;
                                    page_scope_changed = true;
                                    ui.ctx().request_repaint();
                                }
                            }
                            let scoped = (slot.location_page_scope.is_some() || !slot.hidden_locations.is_empty()).then(|| {
                                (0..filtered.map_or(report.locations.len(), Vec::len))
                                    .map(|position| filtered.map_or(position, |indices| indices[position]))
                                    .filter(|&index| {
                                        let location = &report.locations[index];
                                        slot.location_page_scope.is_none_or(|page| page == location.page)
                                            && !slot.hidden_locations.contains(&(location.page, location.match_index))
                                    }).collect::<Vec<_>>()
                            });
                            let filtered = scoped.as_ref().or(filtered);
                            let marked = slot.show_only_marked_locations.then(|| {
                                slot.marked_locations.iter().copied()
                                    .filter(|index| filtered.is_none_or(|indices| indices.binary_search(index).is_ok()))
                                    .collect::<Vec<_>>()
                            });
                            let listed = marked.as_ref().or(filtered);
                            let grouped = slot.one_match_per_page.then(|| {
                                let mut previous_page = None;
                                (0..listed.map_or(report.locations.len(), Vec::len))
                                    .map(|position| listed.map_or(position, |indices| indices[position]))
                                    .filter(|&index| {
                                        let page = report.locations[index].page;
                                        previous_page.replace(page) != Some(page)
                                    }).collect::<Vec<_>>()
                            });
                            let listed = grouped.as_ref().or(listed);
                            let count = listed.map_or(report.locations.len(), Vec::len);
                            if count != report.locations.len() || report.locations_limited {
                                ui.label(crate::preview_find::match_list_status(
                                    count, report.locations.len(), slot.hidden_locations.len(), report.locations_limited,
                                ));
                            }
                            let reverse = slot.reverse_location_list;
                            let original_index = |position| {
                                let position = if reverse { count - 1 - position } else { position };
                                listed.map_or(position, |indices| indices[position])
                            };
                            let mut hide_batch = None;
                            if count > 0 {
                                ui.horizontal_wrapped(|ui| {
                                    let hide = ui.add_enabled(!busy, egui::Button::new("Hide current location"));
                                    hide_current |= hide.clicked();
                                    let hide_listed = ui.add_enabled(!busy, egui::Button::new("Hide listed matches"))
                                        .on_hover_text("Hide every match in this list. Undo restores the group in one step.");
                                    #[cfg(test)]
                                    ui.ctx().data_mut(|data| data.insert_temp(
                                        egui::Id::new(("pdf-hide-listed-matches", side)), hide_listed.rect,
                                    ));
                                    if hide_listed.clicked() {
                                        hide_batch = Some((0..count).map(original_index).collect::<Vec<_>>());
                                    }
                                    if !slot.marked_locations.is_empty() {
                                        let listed_marks = || slot.marked_locations.iter().copied()
                                            .filter(|index| listed.is_none_or(|indices| indices.binary_search(index).is_ok()));
                                        let hide_marked = ui.add_enabled(
                                            !busy && listed_marks().next().is_some(),
                                            egui::Button::new("Hide listed marks"),
                                        ).on_hover_text("Hide marked locations in the current list and keep their marks for copying.");
                                        #[cfg(test)]
                                        ui.ctx().data_mut(|data| data.insert_temp(
                                            egui::Id::new(("pdf-hide-listed-marks", side)), hide_marked.rect,
                                        ));
                                        if hide_marked.clicked() {
                                            hide_batch = Some(listed_marks().collect());
                                        }
                                    }
                                    let mark = ui.add_enabled(!busy && !slot.show_only_marked_locations, egui::Button::new("Mark all listed"));
                                    #[cfg(test)]
                                    ui.ctx().data_mut(|data| data.insert_temp(
                                        egui::Id::new(("pdf-mark-listed", side)), mark.rect,
                                    ));
                                    if mark.clicked() {
                                        slot.marked_locations.extend((0..count).map(original_index));
                                    }
                                    let unmark = ui.add_enabled(
                                        !busy && !slot.marked_locations.is_empty(),
                                        egui::Button::new("Unmark listed"),
                                    );
                                    #[cfg(test)]
                                    ui.ctx().data_mut(|data| data.insert_temp(
                                        egui::Id::new(("pdf-unmark-listed", side)), unmark.rect,
                                    ));
                                    if unmark.clicked() {
                                        for index in (0..count).map(original_index) {
                                            slot.marked_locations.remove(&index);
                                        }
                                    }
                                    let invert = ui.add_enabled(
                                        !busy && !slot.show_only_marked_locations,
                                        egui::Button::new("Invert listed marks"),
                                    ).on_hover_text("Switch the mark on each listed location. Marks outside the filter stay as they are.");
                                    #[cfg(test)]
                                    ui.ctx().data_mut(|data| data.insert_temp(
                                        egui::Id::new(("pdf-invert-listed", side)), invert.rect,
                                    ));
                                    if invert.clicked() {
                                        for index in (0..count).map(original_index) {
                                            if !slot.marked_locations.remove(&index) {
                                                slot.marked_locations.insert(index);
                                            }
                                        }
                                    }
                                });
                            }
                            if let Some(indices) = hide_batch {
                                let batch: Vec<_> = indices.into_iter().map(|index| {
                                    let location = &report.locations[index];
                                    (location.page, location.match_index)
                                }).collect();
                                slot.hidden_locations.extend(batch.iter().copied());
                                slot.hidden_location_batches.push(batch);
                                slot.redo_location_hides.clear();
                                slot.location_cursor = 0;
                                ui.ctx().request_repaint();
                                return;
                            }
                            if !slot.marked_locations.is_empty() {
                                ui.horizontal_wrapped(|ui| {
                                    let count = slot.marked_locations.len();
                                    let copy = ui.add_enabled(!busy, egui::Button::new(format!("Copy {count} marked locations")));
                                    #[cfg(test)]
                                    ui.ctx().data_mut(|data| data.insert_temp(
                                        egui::Id::new(("pdf-marked-locations-copy", side)), copy.rect,
                                    ));
                                    if copy.clicked() {
                                        let indices: Vec<_> = slot.marked_locations.iter().copied().collect();
                                        ui.ctx().copy_text(report.filtered_locations_text(&indices));
                                    }
                                    let excerpts = ui.add_enabled(!busy, egui::Button::new("Copy marked excerpts"));
                                    #[cfg(test)]
                                    ui.ctx().data_mut(|data| data.insert_temp(
                                        egui::Id::new(("pdf-marked-excerpts-copy", side)), excerpts.rect,
                                    ));
                                    if excerpts.clicked() {
                                        match report.subset_with_excerpts(slot.marked_locations.iter().copied()) {
                                            Ok(text) => ui.ctx().copy_text(text),
                                            Err(error) => slot.search_error = Some(error),
                                        }
                                    }
                                    let json = ui.add_enabled(!busy, egui::Button::new("Copy marked as JSONL"));
                                    #[cfg(test)]
                                    ui.ctx().data_mut(|data| data.insert_temp(
                                        egui::Id::new(("pdf-marked-json-copy", side)), json.rect,
                                    ));
                                    if json.clicked() {
                                        match report.subset_json_lines(slot.marked_locations.iter().copied()) {
                                            Ok(text) => ui.ctx().copy_text(text),
                                            Err(error) => slot.search_error = Some(error),
                                        }
                                    }
                                    let refine = ui.add_enabled(!busy, egui::Button::new("Search marked pages"))
                                        .on_hover_text("Use the pages of all marked matches for the next search.");
                                    #[cfg(test)]
                                    ui.ctx().data_mut(|data| data.insert_temp(
                                        egui::Id::new(("pdf-refine-to-marked-pages", side)), refine.rect,
                                    ));
                                    if refine.clicked() {
                                        refined_pages = Some(report.location_page_ranges(slot.marked_locations.iter().copied()));
                                    }
                                    if ui.button("Clear marks").clicked() {
                                        slot.marked_locations.clear();
                                    }
                                });
                            }
                            if count == 0 {
                                ui.label(if slot.show_only_marked_locations {
                                    "No marked locations match the filter"
                                } else {
                                    "No matching snippets"
                                });
                                return;
                            }
                            if let Some(indices) = listed.filter(|_| filtered.is_some() || grouped.is_some()) {
                                ui.horizontal_wrapped(|ui| {
                                    let partial = if report.locations_limited { " (partial)" } else { "" };
                                    let copy = ui.add_enabled(
                                        !busy,
                                        egui::Button::new(format!("Copy {count} filtered locations{partial}")),
                                    );
                                    #[cfg(test)]
                                    ui.ctx().data_mut(|data| data.insert_temp(
                                        egui::Id::new(("pdf-filtered-locations-copy", side)),
                                        copy.rect,
                                    ));
                                    if copy.clicked() {
                                        ui.ctx().copy_text(report.filtered_locations_text(indices));
                                    }
                                    let excerpts = ui.add_enabled(!busy, egui::Button::new(format!("Copy filtered excerpts{partial}")));
                                    #[cfg(test)]
                                    ui.ctx().data_mut(|data| data.insert_temp(
                                        egui::Id::new(("pdf-filtered-excerpts-copy", side)), excerpts.rect,
                                    ));
                                    if excerpts.clicked() {
                                        match report.subset_with_excerpts(indices.iter().copied()) {
                                            Ok(text) => ui.ctx().copy_text(text),
                                            Err(error) => slot.search_error = Some(error),
                                        }
                                    }
                                    let json = ui.add_enabled(
                                        !busy, egui::Button::new(format!("Copy filtered as JSONL{partial}")),
                                    );
                                    #[cfg(test)]
                                    ui.ctx().data_mut(|data| data.insert_temp(
                                        egui::Id::new(("pdf-filtered-json-copy", side)), json.rect,
                                    ));
                                    if json.clicked() {
                                        match report.subset_json_lines(indices.iter().copied()) {
                                            Ok(text) => ui.ctx().copy_text(text),
                                            Err(error) => slot.search_error = Some(error),
                                        }
                                    }
                                    let copy_pages = ui.add_enabled(!busy, egui::Button::new(format!("Copy listed page ranges{partial}")));
                                    #[cfg(test)]
                                    ui.ctx().data_mut(|data| data.insert_temp(
                                        egui::Id::new(("pdf-copy-listed-pages", side)), copy_pages.rect,
                                    ));
                                    if copy_pages.clicked() {
                                        ui.ctx().copy_text(report.location_page_ranges(indices.iter().copied()));
                                    }
                                    let counts = ui.add_enabled(!busy, egui::Button::new(format!("Copy listed page counts as CSV{partial}")));
                                    #[cfg(test)]
                                    ui.ctx().data_mut(|data| data.insert_temp(
                                        egui::Id::new(("pdf-copy-listed-page-counts", side)), counts.rect,
                                    ));
                                    if counts.clicked() {
                                        ui.ctx().copy_text(report.location_page_counts_csv(indices));
                                    }
                                    let refine = ui.add_enabled(!busy, egui::Button::new(format!("Search listed pages{partial}")))
                                        .on_hover_text("Use the pages of the listed matches for the next search.");
                                    #[cfg(test)]
                                    ui.ctx().data_mut(|data| data.insert_temp(
                                        egui::Id::new(("pdf-refine-to-listed-pages", side)), refine.rect,
                                    ));
                                    if refine.clicked() {
                                        refined_pages = Some(report.location_page_ranges(indices.iter().copied()));
                                    }
                                });
                            }
                            let max_height = 120.0;
                            let row_height = ui.spacing().interact_size.y;
                            let stride = row_height + ui.spacing().item_spacing.y;
                            let page_size = ((max_height / stride) as usize).max(1);
                            let previous = slot.location_cursor;
                            slot.location_cursor = if first {
                                0
                            } else if last {
                                count - 1
                            } else {
                                (previous + usize::from(down) + usize::from(page_down) * page_size)
                                    .saturating_sub(usize::from(up) + usize::from(page_up) * page_size)
                                    .min(count - 1)
                            };
                            let is_marked = |position| slot.marked_locations.contains(&original_index(position));
                            let marked_target = if previous_mark {
                                (0..slot.location_cursor).rev().find(|&position| is_marked(position))
                            } else if next_mark {
                                (slot.location_cursor + 1..count).find(|&position| is_marked(position))
                            } else {
                                None
                            };
                            if let Some(position) = marked_target {
                                slot.location_cursor = position;
                            }
                            if slot.location_page_scope.is_none() && (previous_page || next_page) && let Some(position) = crate::preview_find::adjacent_match_group(
                                slot.location_cursor, count, previous_page, |position| report.locations[original_index(position)].page,
                            ) {
                                slot.location_cursor = position;
                            }
                            if mark_current {
                                let index = original_index(slot.location_cursor);
                                if !slot.marked_locations.remove(&index) {
                                    slot.marked_locations.insert(index);
                                }
                            }
                            let mut selected = accept.then_some(slot.location_cursor);
                            let mut hidden = hide_current.then_some(slot.location_cursor);
                            let mut snippet_filter = None;
                            let mut page_scope = None;
                            let mut scroll = egui::ScrollArea::vertical()
                                .id_salt(("pdf-document-match-location-rows", side))
                                .max_height(max_height);
                            if filter_changed || marked_only.changed() || order_changed || page_scope_changed || one_per_page.changed() {
                                scroll = scroll.vertical_scroll_offset(0.0);
                            } else if first || last || previous != slot.location_cursor {
                                let center = (slot.location_cursor as f32 + 0.5) * stride;
                                scroll = scroll.vertical_scroll_offset((center - max_height / 2.0).max(0.0));
                            }
                            scroll.show_rows(ui, row_height, count, |ui, range| {
                                    for position in range {
                                        let index = original_index(position);
                                        let location = &report.locations[index];
                                        let label = format!("Page {} · {}:{}  {}", location.page, location.line, location.column, location.excerpt);
                                        let response = ui.horizontal(|ui| {
                                            let mut marked = slot.marked_locations.contains(&index);
                                            let mark = ui.add_enabled(!busy, egui::Checkbox::without_text(&mut marked))
                                                .on_hover_text("Mark this location for copying");
                                            mark.widget_info(|| egui::WidgetInfo::selected(
                                                egui::WidgetType::Checkbox, !busy, marked,
                                                format!("Mark page {}, line {}, column {}", location.page, location.line, location.column),
                                            ));
                                            #[cfg(test)]
                                            ui.ctx().data_mut(|data| data.insert_temp(
                                                egui::Id::new(("pdf-location-mark", side, index)), mark.rect,
                                            ));
                                            if mark.changed() {
                                                if marked {
                                                    slot.marked_locations.insert(index);
                                                } else {
                                                    slot.marked_locations.remove(&index);
                                                }
                                            }
                                            ui.add_enabled(
                                                !busy,
                                                egui::Button::selectable(
                                                    filter.has_focus() && slot.location_cursor == position,
                                                    label,
                                                ).truncate(),
                                            ).on_hover_text(&location.excerpt)
                                        }).inner;
                                        if response.clicked() {
                                            selected = Some(position);
                                        }
                                        response.context_menu(|ui| {
                                            if ui.add_enabled(!busy && slot.location_page_scope != Some(location.page), egui::Button::new("Show matches on this page")).clicked() {
                                                page_scope = Some(location.page);
                                                ui.close();
                                            }
                                            if ui.add_enabled(!busy && !location.excerpt.is_empty(), egui::Button::new("Filter by this snippet")).clicked() {
                                                let mut filter = slot.location_filter.clone();
                                                filter.set_snippet(&location.excerpt);
                                                snippet_filter = Some(filter);
                                                ui.close();
                                            }
                                            if let Some(filter) = slot.location_filter.snippet_conditions_menu(ui, &location.excerpt, !busy) {
                                                snippet_filter = Some(filter);
                                            }
                                            if ui.add_enabled(!busy, egui::Button::new("Hide location")).clicked() {
                                                hidden = Some(position);
                                                ui.close();
                                            }
                                        });
                                    }
                                });
                            if let Some(page) = page_scope {
                                slot.location_page_scope = Some(page);
                                slot.location_cursor = 0;
                                ui.ctx().request_repaint();
                            } else if let Some(filter) = snippet_filter {
                                slot.location_filter_history.remember(&slot.location_filter);
                                slot.location_filter = filter;
                                slot.location_filter_paused = false;

                                slot.filtered_locations = None;
                                slot.location_cursor = 0;
                                ui.memory_mut(|memory| memory.request_focus(filter_id));
                                ui.ctx().request_repaint();
                            } else if let Some(position) = hidden {
                                let location = &report.locations[original_index(position)];
                                let key = (location.page, location.match_index);
                                if slot.hidden_locations.insert(key) {
                                    slot.hidden_location_batches.push(vec![key]);
                                    slot.redo_location_hides.clear();
                                    ui.ctx().request_repaint();
                                }
                            } else if let Some(position) = selected {
                                slot.location_filter_history.remember(&slot.location_filter);
                                slot.location_cursor = position;
                                let location = &report.locations[original_index(position)];
                                let find = report.query.page_find().with_initial_match(location.match_index);
                                picked = Some((location.page, Some(find)));
                            }
                        });
                    #[cfg(test)]
                    ui.ctx().data_mut(|data| data.insert_temp(
                        egui::Id::new(("pdf-location-list", side)),
                        _list.header_response.rect,
                    ));
                }
                let _toggle = ui.checkbox(&mut slot.show_unmatched_pages, "Pages without matches");
                #[cfg(test)]
                ui.ctx().data_mut(|data| {
                    data.insert_temp(egui::Id::new(("pdf-unmatched-toggle", side)), _toggle.rect)
                });
                if slot.show_unmatched_pages {
                    let filter = ui.checkbox(&mut slot.show_only_textless_pages, "Only pages without text");
                    #[cfg(test)]
                    ui.ctx().data_mut(|data| data.insert_temp(
                        egui::Id::new(("pdf-only-textless-pages", side)), filter.rect,
                    ));
                    let textless = slot.show_only_textless_pages.then(|| {
                        report.unmatched.iter().filter(|page| !page.has_text).collect::<Vec<_>>()
                    });
                    let count = textless.as_ref().map_or(report.unmatched.len(), Vec::len);
                    if slot.show_only_textless_pages {
                        ui.label(format!("{count} pages without text / {} checked", report.total));
                    } else {
                        ui.label(format!("{count} pages without matches / {} checked", report.total));
                    }
                    let refine = ui.add_enabled(
                        !busy && report.unmatched.iter().any(|page| page.has_text),
                        egui::Button::new("Search unmatched text pages"),
                    ).on_hover_text("Use pages with extracted text and no matches as the range for your next search.");
                    #[cfg(test)]
                    ui.ctx().data_mut(|data| data.insert_temp(
                        egui::Id::new(("pdf-refine-to-unmatched-pages", side)), refine.rect,
                    ));
                    if refine.clicked() {
                        refined_pages = Some(report.unmatched_text_page_ranges());
                    }
                    let copy = ui.add_enabled(
                        !busy && report.pages_without_text() > 0,
                        egui::Button::new("Copy pages without text"),
                    ).on_hover_text("Copy the ranges of checked pages with no extracted text.");
                    #[cfg(test)]
                    ui.ctx().data_mut(|data| data.insert_temp(
                        egui::Id::new(("pdf-copy-pages-without-text", side)), copy.rect,
                    ));
                    if copy.clicked() {
                        ui.ctx().copy_text(report.pages_without_text_ranges());
                    }
                    let mut scroll = egui::ScrollArea::vertical()
                        .id_salt(("pdf-document-search-unmatched", side))
                        .max_height(120.0);
                    if filter.changed() {
                        scroll = scroll.vertical_scroll_offset(0.0);
                    }
                    let row_height = ui.spacing().interact_size.y;
                    scroll.show_rows(ui, row_height, count, |ui, range| {
                            for index in range {
                                let entry = match &textless {
                                    Some(pages) => pages[index],
                                    None => &report.unmatched[index],
                                };
                                let label = if entry.has_text {
                                    format!("Page {} · no matches", entry.page)
                                } else {
                                    format!("Page {} · no extracted text", entry.page)
                                };
                                let response = ui.add_enabled(!busy, egui::Button::new(label));
                                #[cfg(test)]
                                ui.ctx().data_mut(|data| {
                                    data.insert_temp(
                                        egui::Id::new(("pdf-unmatched-page", side, entry.page)),
                                        response.rect,
                                    )
                                });
                                if response.clicked() {
                                    picked = Some((entry.page, None));
                                }
                            }
                        });
                } else {
                    ui.label(if report.hits.is_empty() {
                        format!("No matches in {} pages", report.total)
                    } else {
                        format!(
                            "{} matching page(s) / {} searched",
                            report.hits.len(),
                            report.total
                        )
                    });
                    let previous_order = slot.matching_page_order;
                    ui.horizontal_wrapped(|ui| {
                        for (order, label) in [
                            (MatchingPageOrder::FirstPage, "First page first"),
                            (MatchingPageOrder::LastPage, "Last page first"),
                            (MatchingPageOrder::MostMatches, "Most matches first"),
                        ] {
                            let _choice = ui.radio_value(&mut slot.matching_page_order, order, label);
                            #[cfg(test)]
                            ui.ctx().data_mut(|data| data.insert_temp(
                                egui::Id::new(("pdf-matching-page-order", side, label)), _choice.rect,
                            ));
                        }
                    });
                    let order = slot.matching_page_order;
                    let ranked = (order == MatchingPageOrder::MostMatches).then(|| {
                        &*slot.ranked_page_indices.get_or_insert_with(|| {
                            let mut indices: Vec<_> = (0..report.hits.len()).collect();
                            indices.sort_unstable_by_key(|&index| {
                                let hit = &report.hits[index];
                                (std::cmp::Reverse(hit.count), std::cmp::Reverse(hit.limited), hit.page)
                            });
                            indices
                        })
                    });
                    let mut scroll = egui::ScrollArea::vertical()
                        .id_salt(("pdf-document-search-results", side))
                        .max_height(120.0);
                    if previous_order != order {
                        scroll = scroll.vertical_scroll_offset(0.0);
                    }
                    scroll.show_rows(ui, 24.0, report.hits.len(), |ui, range| {
                            for position in range {
                                let index = match order {
                                    MatchingPageOrder::FirstPage => position,
                                    MatchingPageOrder::LastPage => report.hits.len() - 1 - position,
                                    MatchingPageOrder::MostMatches => ranked.expect("ranked matching pages")[position],
                                };
                                let hit = &report.hits[index];
                                ui.horizontal(|ui| {
                                    let response = ui.add_enabled(
                                        !busy,
                                        egui::Button::new(format!(
                                            "Page {} · {}{} matches",
                                            hit.page,
                                            hit.count,
                                            if hit.limited { "+" } else { "" }
                                        )),
                                    );
                                    #[cfg(any(test, feature = "visual-qa"))]
                                    ui.ctx().data_mut(|data| {
                                        data.insert_temp(
                                            egui::Id::new(("pdf-document-search-hit", side, hit.page)),
                                            response.rect,
                                        )
                                    });
                                    if response.clicked() {
                                        picked = Some((hit.page, Some(report.query.page_find())));
                                    }
                                    let has_locations = report.locations.binary_search_by_key(&hit.page, |location| location.page).is_ok();
                                    let list = ui.add_enabled(!busy && has_locations, egui::Button::new("List matches"))
                                        .on_hover_text("Show the stored match locations on this page without opening it.");
                                    #[cfg(test)]
                                    ui.ctx().data_mut(|data| data.insert_temp(
                                        egui::Id::new(("pdf-list-page-matches", side, hit.page)), list.rect,
                                    ));
                                    if list.clicked() {
                                        slot.location_page_scope = Some(hit.page);
                                        slot.location_cursor = 0;
                                        slot.open_location_list = true;
                                        ui.ctx().request_repaint();
                                    }
                                });
                            }
                        });
                }
            }
        });
    #[cfg(any(test, feature = "visual-qa"))]
    ui.ctx().data_mut(|data| {
        data.insert_temp(
            egui::Id::new(("pdf-document-search-toggle", side)),
            response.header_response.rect,
        )
    });
    #[cfg(not(any(test, feature = "visual-qa")))]
    let _ = response;
    let continuation = resume_pages.is_some();
    start_search |= continuation;
    if cancel_search {
        if slot.run.take().is_none_or(|run| !run.continuation) {
            slot.search_report = None;
        }
        slot.search_error = Some("PDF document search cancelled".into());
    } else if let Some(entry) = recalled_search {
        slot.leave_search_history();
        slot.restore_search(entry);
        slot.history_filter.clear();
        ui.memory_mut(|memory| memory.request_focus(query_id));
    } else if start_search {
        slot.leave_search_history();
        *requested = None;
        if !continuation {
            slot.search_report = None;
        }
        slot.search_error = None;
        let range_input = resume_pages.as_deref().unwrap_or(&slot.search_pages);
        let pages = match crate::pdf_search::parse_page_ranges(range_input, slot.total) {
            Ok(pages) => pages,
            Err(error) => {
                slot.search_error = Some(error);
                return;
            }
        };
        let match_limit_per_page =
            match crate::pdf_search::parse_match_limit(&slot.search_match_limit) {
                Ok(limit) => limit,
                Err(error) => {
                    slot.search_error = Some(error);
                    return;
                }
            };
        slot.search_page_count = pages
            .as_ref()
            .map_or(slot.total, |pages| pages.page_count());
        let history = slot.search_entry();
        let query = crate::pdf_search::Query {
            pages,
            match_limit_per_page,
            stop_after_first_matching_page: !finish_remaining
                && history.query.stop_after_first_matching_page,
            ..history.query.clone()
        };
        match start_job(identity.clone(), slot.number, ui.ctx(), Job::Search(query)) {
            Ok(mut run) => {
                run.continuation = continuation;
                if !continuation {
                    slot.remember_search(history);
                }
                slot.run = Some(run);
            }
            Err(error) => slot.search_error = Some(error),
        }
    } else if let Some(pages) = refined_pages {
        slot.leave_search_history();
        if slot.search_pages != pages {
            slot.search_pages = pages;
            slot.search_report = None;
            slot.search_error = None;
        }
        ui.memory_mut(|memory| memory.request_focus(query_id));
    } else if let Some((page, find)) = picked {
        *requested = Some(page);
        if let Some(find) = find {
            prepare_search_hit(ui, slot, side, find);
        }
    }
}

fn prepare_search_hit(
    ui: &egui::Ui,
    slot: &mut Slot,
    side: &str,
    find: crate::preview_find::PreviewFind,
) {
    slot.mode = Mode::Text;
    slot.text = None;
    ui.ctx().data_mut(|data| {
        data.insert_temp(egui::Id::new(("pdf-page-text", side)).with("find"), find)
    });
}

#[derive(Clone)]
struct TextLayout {
    text: Arc<str>,
    text_scale: f32,
    width: f32,
    ppp: f32,
    color: egui::Color32,
    galley: Arc<egui::Galley>,
}
fn render_page_text(
    ui: &mut egui::Ui,
    identity: &PreviewIdentity,
    side: &str,
    number: usize,
    text: &Arc<str>,
) {
    ui.small("Text of this page only. Reading order depends on the PDF; scanned pages need OCR.");
    if text.trim().is_empty() {
        ui.label("No extractable text on this page.");
        return;
    }
    let copy = ui.button("Copy page text");
    #[cfg(any(test, feature = "visual-qa"))]
    ui.ctx()
        .data_mut(|data| data.insert_temp(egui::Id::new(("pdf-copy-text", side)), copy.rect));
    if copy.clicked() {
        ui.ctx().copy_text(text.to_string());
    }
    let id = egui::Id::new(("pdf-page-text", side));
    let text_scale = crate::preview_typography::toolbar(ui, id);
    let width = ui.available_width();
    let ppp = ui.ctx().pixels_per_point();
    let color = ui.visuals().text_color();
    let cached = ui.ctx().data(|data| data.get_temp::<TextLayout>(id));
    let galley = match cached {
        Some(cached)
            if Arc::ptr_eq(&cached.text, text)
                && cached.width == width
                && cached.text_scale == text_scale
                && cached.ppp == ppp
                && cached.color == color =>
        {
            cached.galley
        }
        _ => {
            let galley = ui.fonts_mut(|fonts| {
                fonts.layout_job(egui::text::LayoutJob::simple(
                    text.to_string(),
                    egui::FontId::proportional(14.0 * text_scale),
                    color,
                    width,
                ))
            });
            ui.ctx().data_mut(|data| {
                data.insert_temp(
                    id,
                    TextLayout {
                        text: text.clone(),
                        text_scale,
                        width,
                        ppp,
                        color,
                        galley: galley.clone(),
                    },
                )
            });
            galley
        }
    };
    let find_id = id.with("find");
    let mut find = crate::preview_find::PreviewFind::toolbar(ui, find_id, &identity.path, &galley);
    let new_page = ui.ctx().data_mut(|data| {
        let key = id.with("page");
        let page = (identity.clone(), number);
        let changed = data.get_temp::<(PreviewIdentity, usize)>(key).as_ref() != Some(&page);
        data.insert_temp(key, page);
        changed
    });
    let mut scroll = egui::ScrollArea::both()
        .id_salt(id.with("scroll"))
        // Search controls can wrap; the page text must fit the remaining height
        // instead of imposing ScrollArea's default minimum on the whole pane.
        .min_scrolled_height(0.0)
        .auto_shrink([false; 2]);
    if new_page {
        scroll = scroll.scroll_offset(egui::Vec2::ZERO);
    }
    scroll.show(ui, |ui| {
        let response = ui.add(egui::Label::new(galley).selectable(true));
        find.decorate(ui, response.rect.min, color);
    });
    find.save(ui, find_id);
}

#[cfg(any(test, feature = "visual-qa"))]
pub fn fixture() -> Vec<u8> {
    fixture_text("Commander PDF")
}

#[cfg(any(test, feature = "visual-qa"))]
pub fn fixture_text(title: &str) -> Vec<u8> {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 500] /CropBox [50 60 350 460] /Resources << /Font << /F1 5 0 R >> >> /Contents 6 0 R >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Rotate 90 /Resources << /Font << /F1 5 0 R >> >> /Contents 7 0 R >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        { let s = "1 0 0 rg 50 410 300 50 re f 0 0 1 rg 50 60 300 50 re f 0 0 0 rg BT /F1 24 Tf 80 330 Td (Commander PDF) Tj ET".replace("Commander PDF", title); format!("<< /Length {} >>\nstream\n{s}\nendstream", s.len()) },
        { let s = "0 0.6 0 rg 0 0 400 300 re f 1 1 1 rg BT /F1 24 Tf 40 150 Td (Second page) Tj ET"; format!("<< /Length {} >>\nstream\n{s}\nendstream", s.len()) },
    ];
    let mut bytes = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![0];
    for (index, object) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
    }
    let xref = bytes.len();
    bytes.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
    for offset in &offsets[1..] {
        bytes.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    bytes.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    #[test]
    fn page_field_enters_a_real_worker_and_closing_releases_the_cache() {
        let temp = crate::testutil::TempDir::new();
        let path = temp.path().join("pages.pdf");
        std::fs::write(&path, fixture()).unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        let identity = PreviewIdentity {
            path,
            size: metadata.len(),
            modified: metadata.modified().ok(),
            search_read_options: None,
        };
        let ctx = egui::Context::default();
        let mut cache = Cache::default();
        let frame = |cache: &mut Cache, enter: bool| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(640.0, 480.0),
                )),
                events: if enter {
                    vec![egui::Event::Key {
                        key: egui::Key::Enter,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: Default::default(),
                    }]
                } else {
                    vec![]
                },
                ..Default::default()
            };
            crate::testutil::discard_egui_output(
                ctx.run_ui(input, |ui| cache.render(ui, &identity, "right")),
            );
        };
        for number in [1, 2] {
            if number == 2 {
                cache.slots[1].page_input = "2".into();
                ctx.memory_mut(|memory| {
                    memory.request_focus(egui::Id::new(("pdf-page-input", "right")))
                });
                frame(&mut cache, true);
                assert_eq!(cache.slots[1].number, 2);
            }
            let deadline = Instant::now() + std::time::Duration::from_secs(5);
            while cache.shown_page("right") != Some(number) {
                assert!(Instant::now() < deadline, "PDF worker did not finish");
                frame(&mut cache, false);
                assert!(cache.slots[1].error.is_none(), "{:?}", cache.slots[1].error);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        cache.slots[1].page_input = "0".into();
        ctx.memory_mut(|memory| memory.request_focus(egui::Id::new(("pdf-page-input", "right"))));
        frame(&mut cache, true);
        assert_eq!(cache.shown_page("right"), Some(2));
        assert!(cache.slots[1].error.as_deref().unwrap().contains("1 to 2"));
        cache.retain(&ctx, None, None);
        assert!(cache.shown_page("right").is_none());
        assert!(cache.slots[1].identity.is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn completed_pdf_search_only_auto_opens_a_proven_single_match() {
        let ctx = egui::Context::default();
        let identity = PreviewIdentity {
            path: "search.pdf".into(),
            size: 0,
            modified: None,
            search_read_options: None,
        };
        for (text, limit, enabled, expected) in [
            ("hit", None, true, 4),
            ("hit hit", None, true, 1),
            ("hit", Some(1), true, 1),
            ("hit", None, false, 1),
        ] {
            let report = crate::pdf_search::scan(
                5,
                &crate::pdf_search::Query {
                    text: "hit".into(),
                    pages: crate::pdf_search::parse_page_ranges("4", 5).unwrap(),
                    match_limit_per_page: limit,
                    ..Default::default()
                },
                &|| false,
                &AtomicUsize::new(0),
                |_| Ok(Arc::from(text)),
            )
            .unwrap();
            let (sender, receiver) = mpsc::channel();
            sender.send(Ok(Content::Search(report))).unwrap();
            let mut cache = Cache::default();
            cache.slots[1] = Slot {
                identity: Some(identity.clone()),
                number: 1,
                total: 5,
                page_input: "1".into(),
                open_single_match: enabled,
                run: Some(Run {
                    receiver,
                    cancelled: Arc::new(AtomicBool::new(false)),
                    started: Instant::now(),
                    search: true,
                    continuation: false,
                    progress: Arc::new(AtomicUsize::new(1)),
                }),
                ..Default::default()
            };
            crate::testutil::discard_egui_output(ctx.run_ui(egui::RawInput::default(), |ui| {
                cache.render(ui, &identity, "right");
            }));
            let slot = &cache.slots[1];
            assert_eq!(slot.number, expected);
            assert_eq!(slot.total, 5);
            assert_eq!(slot.mode == Mode::Text, expected == 4);
            assert_eq!(slot.search_report.as_ref().unwrap().total, 1);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn pdf_search_history_survives_leaving_a_document_in_the_same_pane() {
        let ctx = egui::Context::default();
        let identity = PreviewIdentity {
            path: "history.pdf".into(),
            size: 10,
            modified: None,
            search_read_options: None,
        };
        let mut cache = Cache::default();
        let slot = &mut cache.slots[1];
        slot.identity = Some(identity.clone());
        slot.search_query = "previous query".into();
        slot.search_pages = "2-4".into();
        slot.remember_search(slot.search_entry());

        cache.retain(&ctx, None, None);
        assert!(cache.slots[1].search_history.is_empty());
        let mut changed = identity.clone();
        changed.size = 11;
        for (side, document, expected) in [
            ("left", &identity, 0),
            ("right", &changed, 0),
            ("right", &identity, 1),
        ] {
            crate::testutil::discard_egui_output(ctx.run_ui(egui::RawInput::default(), |ui| {
                cache.render(ui, document, side);
            }));
            let slot = &cache.slots[usize::from(side == "right")];
            assert_eq!(slot.search_history.len(), expected);
            assert!(slot.search_report.is_none());
        }
        let entry = &cache.slots[1].search_history[0];
        assert_eq!(entry.query.text, "previous query");
        assert_eq!(entry.pages_input, "2-4");
    }

    #[test]
    fn pdf_search_history_restores_options_and_keeps_recent_unique_entries() {
        let mut slot = Slot::default();
        let entry = SearchHistoryEntry {
            query: crate::pdf_search::Query {
                text: "^hit$".into(),
                regex: true,
                line_anchors: true,
                match_limit_per_page: Some(7),
                ..Default::default()
            },
            pages_input: "2-7,!4".into(),
            limit_input: "7".into(),
        };
        assert!(entry.matches_filter("ht", false));
        assert!(entry.matches_filter("2-7", false));
        assert!(entry.matches_filter("rgx", false));
        assert!(!entry.matches_filter("unrelated", false));
        slot.remember_search(entry.clone());
        for number in 0..12 {
            let mut other = entry.clone();
            other.query.text = number.to_string();
            slot.remember_search(other);
        }
        assert_eq!(slot.search_history.len(), 12);
        slot.remember_search(entry.clone());
        slot.remember_search(entry.clone());
        assert_eq!(slot.search_history.len(), 12);
        assert_eq!(
            slot.search_history
                .iter()
                .filter(|previous| **previous == entry)
                .count(),
            1
        );
        slot.search_query = "draft".into();
        slot.search_pages = "incomplete".into();
        slot.search_match_limit = "unfinished".into();
        slot.navigate_search_history(true);
        assert_eq!(slot.search_query, "^hit$");
        assert_eq!(slot.search_pages, "2-7,!4");
        assert_eq!(slot.search_match_limit, "7");
        assert!(slot.search_regex && slot.search_line_anchors);
        slot.navigate_search_history(true);
        assert_eq!(slot.search_query, "11");
        slot.navigate_search_history(false);
        assert_eq!(slot.search_query, "^hit$");
        slot.navigate_search_history(false);
        assert_eq!(slot.search_query, "draft");
        assert_eq!(slot.search_pages, "incomplete");
        assert_eq!(slot.search_match_limit, "unfinished");
        assert!(slot.run.is_none());
    }

    #[test]
    fn pdf_unmatched_page_click_reuses_report_and_preserves_preview_mode() {
        let ctx = egui::Context::default();
        for theme in [egui::Theme::Dark, egui::Theme::Light] {
            ctx.style_mut_of(theme, |style| style.animation_time = 0.0);
        }
        let side = "right";
        let identity = PreviewIdentity {
            path: "search.pdf".into(),
            size: 0,
            modified: None,
            search_read_options: None,
        };
        let mut slot = Slot {
            total: 2,
            mode: Mode::Image,
            search_report: Some(
                crate::pdf_search::scan(
                    2,
                    &crate::pdf_search::Query {
                        text: "hit".into(),
                        ..Default::default()
                    },
                    &|| false,
                    &AtomicUsize::new(0),
                    |page| {
                        Ok(Arc::from(if page == 1 {
                            "hit\nsecond hit"
                        } else {
                            "other"
                        }))
                    },
                )
                .unwrap(),
            ),
            ..Default::default()
        };
        let header = egui::Id::new(("pdf-document-search-toggle", side));
        let toggle = egui::Id::new(("pdf-unmatched-toggle", side));
        let result = egui::Id::new(("pdf-unmatched-page", side, 2usize));
        let copied = std::cell::RefCell::new(None);
        let time = std::cell::Cell::new(0.0);
        let frame = |slot: &mut Slot, events| {
            let mut requested = None;
            time.set(time.get() + 0.1);
            let output = crate::testutil::take_egui_output(ctx.run_ui(
                egui::RawInput {
                    time: Some(time.get()),
                    events,
                    ..Default::default()
                },
                |ui| render_document_search(ui, slot, &identity, side, &mut requested),
            ));
            for command in output.platform_output.commands {
                if let egui::OutputCommand::CopyText(text) = command {
                    *copied.borrow_mut() = Some(text);
                }
            }
            requested
        };
        let click = |slot: &mut Slot, id| {
            let pos = ctx.data(|data| data.get_temp::<egui::Rect>(id).unwrap().center());
            let event = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            frame(slot, vec![egui::Event::PointerMoved(pos)]);
            frame(slot, vec![event(true)]);
            frame(slot, vec![event(false)])
        };
        frame(&mut slot, vec![]);
        click(&mut slot, header);
        frame(&mut slot, vec![]);
        click(&mut slot, toggle);
        assert!(slot.show_unmatched_pages);
        frame(&mut slot, vec![]);
        assert_eq!(click(&mut slot, result), Some(2));
        assert!(matches!(slot.mode, Mode::Image));
        assert!(slot.run.is_none());
        assert_eq!(
            click(&mut slot, egui::Id::new(("pdf-page-counts-copy", side))),
            None
        );
        assert_eq!(
            copied.borrow().as_deref(),
            Some("page,matches,limited,status\r\n1,2,false,matched\r\n2,0,false,no_match\r\n")
        );
        assert_eq!(
            click(&mut slot, egui::Id::new(("pdf-match-locations-copy", side))),
            None,
        );
        assert_eq!(copied.borrow().as_deref(), Some("1:1:1\n1:2:8\n"));
        assert_eq!(
            click(&mut slot, egui::Id::new(("pdf-match-excerpts-copy", side))),
            None
        );
        assert_eq!(
            copied.borrow().as_deref(),
            Some("1:1:1:hit\n1:2:8:second hit\n")
        );
        assert_eq!(
            click(&mut slot, egui::Id::new(("pdf-matching-ranges-copy", side))),
            None
        );
        assert_eq!(copied.borrow().as_deref(), Some("1"));
        assert_eq!(
            click(&mut slot, egui::Id::new(("pdf-match-json-copy", side))),
            None
        );
        let json = copied.borrow();
        let records = json
            .as_deref()
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(records.len(), 2);
        assert_eq!(
            records[1],
            serde_json::json!({
                "page": 1, "line": 2, "byte_column": 8, "excerpt": "second hit", "partial": false
            })
        );
        drop(json);
        let stats_header = egui::Id::new(("pdf-search-statistics-header", side));
        click(&mut slot, stats_header);
        frame(&mut slot, vec![]);
        assert_eq!(
            click(
                &mut slot,
                egui::Id::new(("pdf-search-statistics-copy", side))
            ),
            None
        );
        let stats: serde_json::Value =
            serde_json::from_str(copied.borrow().as_deref().unwrap()).unwrap();
        assert_eq!(stats["pages_checked"], 2);
        assert_eq!(stats["matching_pages"], 1);
        assert_eq!(stats["locations_retained"], 2);
        assert_eq!(stats["matches_limited"], false);
        click(&mut slot, stats_header);
        frame(&mut slot, vec![]);
        click(&mut slot, egui::Id::new(("pdf-location-list", side)));
        frame(&mut slot, vec![]);
        click(&mut slot, egui::Id::new(("pdf-location-filter", side)));
        let key_with = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        let key = |key| key_with(key, egui::Modifiers::NONE);
        assert_eq!(frame(&mut slot, vec![key(egui::Key::ArrowDown)]), None);
        assert_eq!(slot.location_cursor, 1);
        assert_eq!(frame(&mut slot, vec![key(egui::Key::ArrowUp)]), None);
        assert_eq!(slot.location_cursor, 0);
        assert_eq!(frame(&mut slot, vec![key(egui::Key::PageDown)]), None);
        assert_eq!(slot.location_cursor, 1);
        assert_eq!(frame(&mut slot, vec![key(egui::Key::PageUp)]), None);
        assert_eq!(slot.location_cursor, 0);
        assert_eq!(
            frame(
                &mut slot,
                vec![key_with(egui::Key::End, egui::Modifiers::CTRL)]
            ),
            None
        );
        assert_eq!(slot.location_cursor, 1);
        assert_eq!(
            frame(
                &mut slot,
                vec![key_with(egui::Key::Home, egui::Modifiers::CTRL)]
            ),
            None
        );
        assert_eq!(slot.location_cursor, 0);
        let mark_key = || key_with(egui::Key::Enter, egui::Modifiers::SHIFT);
        assert_eq!(frame(&mut slot, vec![mark_key()]), None);
        assert!(slot.marked_locations.contains(&0));
        assert_eq!(frame(&mut slot, vec![key(egui::Key::ArrowDown)]), None);
        assert_eq!(frame(&mut slot, vec![mark_key()]), None);
        assert_eq!(
            frame(
                &mut slot,
                vec![key_with(egui::Key::ArrowUp, egui::Modifiers::ALT)]
            ),
            None
        );
        assert_eq!(slot.location_cursor, 0);
        assert_eq!(
            frame(
                &mut slot,
                vec![key_with(egui::Key::ArrowDown, egui::Modifiers::ALT)]
            ),
            None
        );
        assert_eq!(slot.location_cursor, 1);
        assert_eq!(frame(&mut slot, vec![mark_key()]), None);
        assert!(!slot.marked_locations.contains(&1));
        assert_eq!(
            frame(
                &mut slot,
                vec![key_with(egui::Key::ArrowUp, egui::Modifiers::ALT)]
            ),
            None
        );
        assert_eq!(frame(&mut slot, vec![mark_key()]), None);
        assert!(!slot.marked_locations.contains(&0));
        frame(&mut slot, vec![]);
        assert_eq!(
            click(
                &mut slot,
                egui::Id::new(("pdf-location-mark", side, 0usize))
            ),
            None
        );
        click(&mut slot, egui::Id::new(("pdf-location-filter", side)));
        frame(
            &mut slot,
            vec![egui::Event::Text(r"^second\ hit$ | ^missing !first".into())],
        );
        assert_eq!(slot.filtered_locations.as_deref(), Some(&[1][..]));
        assert_eq!(slot.search_report.as_ref().unwrap().locations.len(), 2);
        assert_eq!(
            frame(
                &mut slot,
                vec![key_with(egui::Key::Delete, egui::Modifiers::ALT)]
            ),
            None
        );
        assert_eq!(slot.hidden_locations.len(), 1);
        assert_eq!(slot.search_report.as_ref().unwrap().locations.len(), 2);
        assert!(slot.marked_locations.contains(&0));
        frame(&mut slot, vec![]);
        click(&mut slot, egui::Id::new(("pdf-location-filter", side)));
        assert_eq!(frame(&mut slot, vec![key(egui::Key::Enter)]), None);
        let filter = slot.location_filter.query.clone();
        assert_eq!(
            frame(
                &mut slot,
                vec![key_with(egui::Key::U, egui::Modifiers::CTRL)]
            ),
            None
        );
        assert!(slot.location_filter.query.is_empty());
        assert!(slot.filtered_locations.is_none());
        assert_eq!(slot.location_cursor, 0);
        assert_eq!(slot.hidden_locations.len(), 1);
        assert!(slot.marked_locations.contains(&0));
        assert_eq!(slot.search_report.as_ref().unwrap().query.text, "hit");
        frame(
            &mut slot,
            vec![key_with(egui::Key::P, egui::Modifiers::CTRL)],
        );
        assert_eq!(slot.location_filter.query, filter);
        frame(
            &mut slot,
            vec![key_with(egui::Key::N, egui::Modifiers::CTRL)],
        );
        assert!(slot.location_filter.query.is_empty());
        frame(
            &mut slot,
            vec![key_with(egui::Key::P, egui::Modifiers::CTRL)],
        );
        assert_eq!(slot.filtered_locations.as_deref(), Some(&[1][..]));
        assert_eq!(
            click(&mut slot, egui::Id::new(("pdf-restore-hidden", side))),
            None
        );
        assert!(slot.hidden_locations.is_empty());
        frame(&mut slot, vec![]);
        assert_eq!(
            click(
                &mut slot,
                egui::Id::new(("pdf-filtered-locations-copy", side))
            ),
            None,
        );
        assert_eq!(copied.borrow().as_deref(), Some("1:2:8\n"));
        assert_eq!(
            click(
                &mut slot,
                egui::Id::new(("pdf-filtered-excerpts-copy", side))
            ),
            None
        );
        assert_eq!(copied.borrow().as_deref(), Some("1:2:8:second hit\n"));
        assert_eq!(
            click(&mut slot, egui::Id::new(("pdf-filtered-json-copy", side))),
            None
        );
        let filtered: serde_json::Value =
            serde_json::from_str(copied.borrow().as_deref().unwrap()).unwrap();
        assert_eq!(filtered["excerpt"], "second hit");
        let mark_listed = egui::Id::new(("pdf-mark-listed", side));
        let unmark_listed = egui::Id::new(("pdf-unmark-listed", side));
        let invert_listed = egui::Id::new(("pdf-invert-listed", side));
        assert_eq!(click(&mut slot, invert_listed), None);
        assert_eq!(
            slot.marked_locations.iter().copied().collect::<Vec<_>>(),
            [0, 1]
        );
        assert_eq!(click(&mut slot, invert_listed), None);
        assert_eq!(
            slot.marked_locations.iter().copied().collect::<Vec<_>>(),
            [0]
        );
        assert_eq!(click(&mut slot, mark_listed), None);
        assert_eq!(
            slot.marked_locations.iter().copied().collect::<Vec<_>>(),
            [0, 1]
        );
        frame(&mut slot, vec![]);
        assert_eq!(
            click(&mut slot, egui::Id::new(("pdf-hide-listed-marks", side))),
            None
        );
        let location = &slot.search_report.as_ref().unwrap().locations[1];
        assert_eq!(
            slot.hidden_locations.iter().copied().collect::<Vec<_>>(),
            [(location.page, location.match_index)]
        );
        assert_eq!(
            slot.marked_locations.iter().copied().collect::<Vec<_>>(),
            [0, 1]
        );
        frame(&mut slot, vec![]);
        assert_eq!(
            click(&mut slot, egui::Id::new(("pdf-restore-hidden", side))),
            None
        );
        frame(&mut slot, vec![]);
        assert_eq!(click(&mut slot, unmark_listed), None);
        assert_eq!(
            slot.marked_locations.iter().copied().collect::<Vec<_>>(),
            [0]
        );
        let only_marked = egui::Id::new(("pdf-only-marked", side));
        assert_eq!(click(&mut slot, only_marked), None);
        assert!(slot.show_only_marked_locations);
        click(&mut slot, egui::Id::new(("pdf-location-filter", side)));
        assert_eq!(frame(&mut slot, vec![key(egui::Key::Enter)]), None);
        assert_eq!(click(&mut slot, only_marked), None);
        assert!(!slot.show_only_marked_locations);
        frame(&mut slot, vec![]);
        assert_eq!(click(&mut slot, mark_listed), None);
        frame(&mut slot, vec![]);
        assert_eq!(
            click(
                &mut slot,
                egui::Id::new(("pdf-marked-locations-copy", side))
            ),
            None
        );
        assert_eq!(copied.borrow().as_deref(), Some("1:1:1\n1:2:8\n"));
        assert_eq!(
            click(&mut slot, egui::Id::new(("pdf-marked-excerpts-copy", side))),
            None
        );
        assert_eq!(
            copied.borrow().as_deref(),
            Some("1:1:1:hit\n1:2:8:second hit\n")
        );
        assert_eq!(
            click(&mut slot, egui::Id::new(("pdf-marked-json-copy", side))),
            None
        );
        let marked = copied.borrow();
        let lines = marked
            .as_deref()
            .unwrap()
            .lines()
            .map(|line| {
                serde_json::from_str::<serde_json::Value>(line).unwrap()["line"]
                    .as_u64()
                    .unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(lines, [1, 2]);
        drop(marked);
        let filter = std::mem::take(&mut slot.location_filter.query);
        frame(&mut slot, vec![]);
        assert_eq!(
            click(&mut slot, egui::Id::new(("pdf-hide-listed-marks", side))),
            None
        );
        assert_eq!(slot.hidden_locations.len(), 2);
        assert_eq!(slot.hidden_location_batches.len(), 1);
        frame(&mut slot, vec![]);
        assert_eq!(
            click(&mut slot, egui::Id::new(("pdf-undo-hide", side))),
            None
        );
        assert!(slot.hidden_locations.is_empty());
        assert!(slot.hidden_location_batches.is_empty());
        assert_eq!(slot.marked_locations.len(), 2);
        frame(&mut slot, vec![]);
        assert_eq!(
            click(&mut slot, egui::Id::new(("pdf-redo-hide", side))),
            None
        );
        assert_eq!(slot.hidden_locations.len(), 2);
        assert_eq!(slot.marked_locations.len(), 2);
        frame(&mut slot, vec![]);
        assert_eq!(
            click(&mut slot, egui::Id::new(("pdf-restore-hidden", side))),
            None
        );
        assert!(slot.hidden_locations.is_empty());
        frame(&mut slot, vec![]);
        let reverse = egui::Id::new(("pdf-reverse-locations", side));
        assert_eq!(click(&mut slot, reverse), None);
        assert!(slot.reverse_location_list);
        click(&mut slot, egui::Id::new(("pdf-location-filter", side)));
        assert_eq!(
            frame(
                &mut slot,
                vec![key_with(egui::Key::Delete, egui::Modifiers::ALT)]
            ),
            None
        );
        let last = &slot.search_report.as_ref().unwrap().locations[1];
        assert_eq!(
            slot.hidden_locations.iter().copied().collect::<Vec<_>>(),
            [(last.page, last.match_index)]
        );
        frame(&mut slot, vec![]);
        assert_eq!(
            click(&mut slot, egui::Id::new(("pdf-restore-hidden", side))),
            None
        );
        frame(&mut slot, vec![]);
        assert_eq!(click(&mut slot, reverse), None);
        assert!(!slot.reverse_location_list);
        slot.location_filter.query = filter;
        frame(&mut slot, vec![]);
        click(&mut slot, egui::Id::new(("pdf-location-filter", side)));
        assert_eq!(frame(&mut slot, vec![key(egui::Key::Enter)]), Some(1));
        assert!(matches!(slot.mode, Mode::Text));
        crate::testutil::discard_egui_output(ctx.run_ui(egui::RawInput::default(), |ui| {
            render_page_text(ui, &identity, side, 1, &Arc::from("hit\nsecond hit"));
        }));
        let find = ctx.data(|data| {
            data.get_temp::<crate::preview_find::PreviewFind>(
                egui::Id::new(("pdf-page-text", side)).with("find"),
            )
            .unwrap()
        });
        assert_eq!(find.current_match(), Some(1));
        let previous = egui::Id::new(("pdf-matching-page", side, "Previous matching page"));
        let next = egui::Id::new(("pdf-matching-page", side, "Next matching page"));
        slot.number = 1;
        frame(&mut slot, vec![]);
        assert_eq!(click(&mut slot, next), None);
        slot.number = 2;
        frame(&mut slot, vec![]);
        assert_eq!(click(&mut slot, previous), Some(1));
        assert_eq!(click(&mut slot, next), None);
        slot.search_report = Some(
            crate::pdf_search::scan(
                4,
                &crate::pdf_search::Query {
                    text: "hit".into(),
                    ..Default::default()
                },
                &|| false,
                &AtomicUsize::new(0),
                |page| {
                    Ok(Arc::from(match page {
                        1 => "hit",
                        4 => "hit hit",
                        _ => "other",
                    }))
                },
            )
            .unwrap(),
        );
        frame(&mut slot, vec![]);
        assert_eq!(click(&mut slot, next), Some(4));
        click(&mut slot, toggle);
        frame(&mut slot, vec![]);
        let sort = egui::Id::new(("pdf-matching-page-order", side, "Most matches first"));
        assert_eq!(click(&mut slot, sort), None);
        frame(&mut slot, vec![]);
        let hit_rect = |page| {
            ctx.data(|data| {
                data.get_temp::<egui::Rect>(egui::Id::new(("pdf-document-search-hit", side, page)))
                    .unwrap()
            })
        };
        assert!(hit_rect(4usize).top() < hit_rect(1usize).top());
        assert_eq!(slot.ranked_page_indices.as_deref(), Some(&[1, 0][..]));
        assert_eq!(
            click(
                &mut slot,
                egui::Id::new(("pdf-list-page-matches", side, 4usize))
            ),
            None
        );
        assert_eq!(slot.location_page_scope, Some(4));
        assert!(slot.search_report.is_some());
        frame(&mut slot, vec![]);
        assert_eq!(
            click(
                &mut slot,
                egui::Id::new(("pdf-clear-location-page-scope", side))
            ),
            None
        );
        frame(&mut slot, vec![]);
        assert_eq!(
            click(
                &mut slot,
                egui::Id::new(("pdf-document-search-hit", side, 4usize))
            ),
            Some(4)
        );
        let first = egui::Id::new(("pdf-matching-page-order", side, "First page first"));
        let last = egui::Id::new(("pdf-matching-page-order", side, "Last page first"));
        assert_eq!(click(&mut slot, first), None);
        frame(&mut slot, vec![]);
        assert!(hit_rect(1usize).top() < hit_rect(4usize).top());
        assert_eq!(click(&mut slot, last), None);
        frame(&mut slot, vec![]);
        assert!(hit_rect(4usize).top() < hit_rect(1usize).top());
        assert_eq!(slot.search_report.as_ref().unwrap().hits[0].page, 1);
        slot.search_query = "hit".into();
        assert_eq!(
            click(
                &mut slot,
                egui::Id::new(("pdf-refine-to-matching-pages", side))
            ),
            None
        );
        assert_eq!(slot.search_pages, "1,4");
        assert_eq!(slot.search_query, "hit");
        assert!(slot.search_report.is_none());
        slot = Slot {
            total: 4,
            search_query: slot.search_query,
            search_report: Some(
                crate::pdf_search::scan(
                    4,
                    &crate::pdf_search::Query {
                        text: "hit".into(),
                        ..Default::default()
                    },
                    &|| false,
                    &AtomicUsize::new(0),
                    |page| {
                        Ok(Arc::from(match page {
                            1 => "hit",
                            2 | 4 => "other",
                            _ => "",
                        }))
                    },
                )
                .unwrap(),
            ),
            ..Default::default()
        };
        frame(&mut slot, vec![]);
        click(&mut slot, toggle);
        frame(&mut slot, vec![]);
        assert_eq!(
            click(
                &mut slot,
                egui::Id::new(("pdf-copy-pages-without-text", side))
            ),
            None
        );
        assert_eq!(copied.borrow().as_deref(), Some("3"));
        let textless = egui::Id::new(("pdf-only-textless-pages", side));
        assert_eq!(click(&mut slot, textless), None);
        assert!(slot.show_only_textless_pages);
        let hidden_page = egui::Id::new(("pdf-unmatched-page", side, 2usize));
        ctx.data_mut(|data| data.remove::<egui::Rect>(hidden_page));
        frame(&mut slot, vec![]);
        assert!(ctx.data(|data| data.get_temp::<egui::Rect>(hidden_page).is_none()));
        assert_eq!(
            click(
                &mut slot,
                egui::Id::new(("pdf-unmatched-page", side, 3usize))
            ),
            Some(3)
        );
        assert_eq!(click(&mut slot, textless), None);
        frame(&mut slot, vec![]);
        assert_eq!(
            click(
                &mut slot,
                egui::Id::new(("pdf-refine-to-unmatched-pages", side))
            ),
            None
        );
        assert_eq!(slot.search_pages, "2,4");
        assert!(slot.search_report.is_none());
        assert!(slot.run.is_none());
        assert!(
            ctx.memory(
                |memory| memory.has_focus(egui::Id::new(("pdf-document-search-input", side)))
            )
        );
        let report = || {
            crate::pdf_search::scan(
                4,
                &crate::pdf_search::Query {
                    text: "hit".into(),
                    ..Default::default()
                },
                &|| false,
                &AtomicUsize::new(0),
                |page| {
                    Ok(Arc::from(match page {
                        1 => "hit hit",
                        2 | 4 => "hit",
                        _ => "",
                    }))
                },
            )
            .unwrap()
        };
        slot.search_report = Some(report());
        slot.marked_locations.extend([0, 1, 3]);
        frame(&mut slot, vec![]);
        assert_eq!(
            click(
                &mut slot,
                egui::Id::new(("pdf-refine-to-marked-pages", side))
            ),
            None
        );
        assert_eq!(slot.search_pages, "1,4");
        assert!(slot.run.is_none());
        slot.search_report = Some(report());
        slot.location_filter.query.clear();
        slot.filtered_locations = None;
        frame(&mut slot, vec![]);
        let one_per_page = egui::Id::new(("pdf-one-match-per-page", side));
        assert_eq!(click(&mut slot, one_per_page), None);
        assert!(slot.one_match_per_page);
        frame(&mut slot, vec![]);
        assert_eq!(
            click(
                &mut slot,
                egui::Id::new(("pdf-copy-listed-page-counts", side))
            ),
            None
        );
        assert_eq!(
            copied.borrow().as_deref(),
            Some("page,listed_matches,partial\r\n1,1,false\r\n2,1,false\r\n4,1,false\r\n")
        );
        assert_eq!(slot.search_report.as_ref().unwrap().locations.len(), 4);
        assert_eq!(click(&mut slot, one_per_page), None);
        slot.location_filter.query = "^hit$".into();
        slot.filtered_locations = None;
        slot.location_cursor = 0;
        frame(&mut slot, vec![]);
        click(&mut slot, egui::Id::new(("pdf-location-filter", side)));
        assert_eq!(
            frame(
                &mut slot,
                vec![key_with(egui::Key::PageDown, egui::Modifiers::CTRL)]
            ),
            None
        );
        assert_eq!(slot.location_cursor, 1);
        assert_eq!(
            frame(
                &mut slot,
                vec![key_with(egui::Key::PageDown, egui::Modifiers::CTRL)]
            ),
            None
        );
        assert_eq!(slot.location_cursor, 1);
        assert_eq!(
            frame(
                &mut slot,
                vec![key_with(egui::Key::PageUp, egui::Modifiers::CTRL)]
            ),
            None
        );
        assert_eq!(slot.location_cursor, 0);
        assert_eq!(
            click(&mut slot, egui::Id::new(("pdf-copy-listed-pages", side))),
            None
        );
        assert_eq!(copied.borrow().as_deref(), Some("2,4"));
        assert_eq!(
            click(
                &mut slot,
                egui::Id::new(("pdf-copy-listed-page-counts", side))
            ),
            None
        );
        assert_eq!(
            copied.borrow().as_deref(),
            Some("page,listed_matches,partial\r\n2,1,false\r\n4,1,false\r\n")
        );
        slot.location_page_scope = Some(4);
        frame(&mut slot, vec![]);
        click(&mut slot, egui::Id::new(("pdf-location-filter", side)));
        assert_eq!(
            frame(
                &mut slot,
                vec![key_with(egui::Key::PageUp, egui::Modifiers::CTRL)]
            ),
            None
        );
        assert_eq!(slot.location_page_scope, Some(2));
        assert_eq!(
            frame(
                &mut slot,
                vec![key_with(egui::Key::PageUp, egui::Modifiers::CTRL)]
            ),
            None
        );
        assert_eq!(slot.location_page_scope, Some(2));
        assert_eq!(
            frame(
                &mut slot,
                vec![key_with(egui::Key::PageDown, egui::Modifiers::CTRL)]
            ),
            None
        );
        assert_eq!(slot.location_page_scope, Some(4));
        frame(&mut slot, vec![]);
        assert_eq!(
            click(&mut slot, egui::Id::new(("pdf-copy-listed-pages", side))),
            None
        );
        assert_eq!(copied.borrow().as_deref(), Some("4"));
        assert_eq!(
            click(
                &mut slot,
                egui::Id::new(("pdf-clear-location-page-scope", side))
            ),
            None
        );
        assert!(slot.location_page_scope.is_none());
        assert_eq!(slot.location_filter.query, "^hit$");
        frame(&mut slot, vec![]);
        assert_eq!(
            click(&mut slot, egui::Id::new(("pdf-hide-listed-matches", side))),
            None
        );
        assert_eq!(
            slot.hidden_locations
                .iter()
                .map(|&(page, _)| page)
                .collect::<Vec<_>>(),
            [2, 4]
        );
        assert_eq!(slot.hidden_location_batches.len(), 1);
        frame(&mut slot, vec![]);
        assert_eq!(
            click(&mut slot, egui::Id::new(("pdf-undo-hide", side))),
            None
        );
        assert!(slot.hidden_locations.is_empty());
        frame(&mut slot, vec![]);
        assert_eq!(
            click(
                &mut slot,
                egui::Id::new(("pdf-refine-to-listed-pages", side))
            ),
            None
        );
        assert_eq!(slot.search_pages, "2,4");
        assert_eq!(slot.search_query, "hit");
        assert!(slot.search_report.is_none());
        assert!(slot.run.is_none());
        for (text, pages) in [("other", "1"), ("second hit", "2-3"), ("first hit", "1-2")] {
            slot.search_query = text.into();
            slot.search_pages = pages.into();
            slot.remember_search(slot.search_entry());
        }
        frame(&mut slot, vec![]);
        click(
            &mut slot,
            egui::Id::new(("pdf-search-history-button", side)),
        );
        frame(&mut slot, vec![]);
        assert!(slot.history_menu_open);
        let history_filter = egui::Id::new(("pdf-search-history-filter", side));
        assert!(ctx.memory(|memory| memory.has_focus(history_filter)));
        frame(&mut slot, vec![egui::Event::Text("ht".into())]);
        frame(&mut slot, vec![key(egui::Key::ArrowDown)]);
        assert_eq!(slot.history_menu_cursor, 1);
        assert_eq!(frame(&mut slot, vec![key(egui::Key::Enter)]), None);
        assert_eq!(slot.search_query, "second hit");
        assert_eq!(slot.search_pages, "2-3");
        assert!(!slot.history_menu_open);
        assert!(slot.run.is_none());
    }

    #[test]
    fn closing_a_pdf_cancels_document_search_and_discards_late_completion() {
        let ctx = egui::Context::default();
        let cancelled = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::channel();
        let report = || crate::pdf_search::Report {
            query: crate::pdf_search::Query {
                text: "second".into(),
                case_sensitive: false,
                ..Default::default()
            },
            total: 2,
            pages_skipped: 0,
            unmatched: Vec::new(),
            locations: Vec::new(),
            locations_limited: false,
            extracted_bytes: 0,
            scan_time: Default::default(),
            hits: vec![crate::pdf_search::Hit {
                page: 2,
                count: 1,
                limited: false,
            }],
        };
        let mut cache = Cache::default();
        cache.slots[1] = Slot {
            identity: Some(PreviewIdentity {
                path: "search.pdf".into(),
                size: 0,
                modified: None,
                search_read_options: None,
            }),
            search_report: Some(report()),
            run: Some(Run {
                receiver,
                cancelled: cancelled.clone(),
                started: Instant::now(),
                search: true,
                continuation: false,
                progress: Arc::new(AtomicUsize::new(1)),
            }),
            ..Default::default()
        };
        cache.retain(&ctx, None, None);
        assert!(cancelled.load(Ordering::Acquire));
        assert!(cache.slots[1].search_report.is_none());
        assert!(sender.send(Ok(Content::Search(report()))).is_err());
    }

    #[test]
    fn page_text_search_and_copy_leave_source_unchanged_and_close_clears_layout() {
        let ctx = egui::Context::default();
        let identity = PreviewIdentity {
            path: "/pages.pdf".into(),
            size: 0,
            modified: None,
            search_read_options: None,
        };
        let text: Arc<str> = "Commander PDF\nЁж on this page\n".into();
        let id = egui::Id::new(("pdf-page-text", "right"));
        ctx.data_mut(|data| {
            data.insert_temp(
                id.with("find"),
                crate::preview_find::PreviewFind::with_query("ёж"),
            )
        });
        let mut copied = None;
        for frame in 0..3 {
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(640.0, 480.0),
                )),
                ..Default::default()
            };
            if frame > 0 {
                let rect = ctx.data(|data| {
                    data.get_temp::<egui::Rect>(egui::Id::new(("pdf-copy-text", "right")))
                        .unwrap()
                });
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
                render_page_text(ui, &identity, "right", 1, &text)
            }));
            for command in output.platform_output.commands {
                if let egui::OutputCommand::CopyText(value) = command {
                    copied = Some(value);
                }
            }
        }
        assert_eq!(copied.as_deref(), Some(text.as_ref()));
        let find = ctx.data(|data| {
            data.get_temp::<crate::preview_find::PreviewFind>(id.with("find"))
                .unwrap()
        });
        assert_eq!(find.match_count(), 1);
        assert_eq!(
            ctx.data(|data| data
                .get_temp::<TextLayout>(id)
                .unwrap()
                .galley
                .text()
                .to_owned()),
            text.as_ref()
        );
        {
            let original = ctx.data(|data| data.get_temp::<TextLayout>(id)).unwrap();
            ctx.data_mut(|data| data.insert_temp(id.with("text-percent"), 150u16));
            crate::testutil::discard_egui_output(ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(640.0, 480.0),
                    )),
                    ..Default::default()
                },
                |ui| render_page_text(ui, &identity, "right", 1, &text),
            ));
            let enlarged = ctx.data(|data| data.get_temp::<TextLayout>(id)).unwrap();
            assert_eq!(enlarged.text_scale, 1.5);
            assert!(!Arc::ptr_eq(&original.galley, &enlarged.galley));
            assert!(enlarged.galley.size().y > original.galley.size().y);
            assert_eq!(enlarged.galley.text(), text.as_ref());
            assert_eq!(
                ctx.data(|data| data.get_temp::<crate::preview_find::PreviewFind>(id.with("find")))
                    .unwrap()
                    .match_count(),
                1
            );
        }
        let mut cache = Cache::default();
        cache.slots[1] = Slot {
            identity: Some(identity),
            number: 1,
            total: 2,
            mode: Mode::Text,
            text: Some((1, text.clone())),
            ..Default::default()
        };
        cache.retain(&ctx, None, None);
        assert!(ctx.data(|data| data.get_temp::<TextLayout>(id)).is_none());
        assert!(
            ctx.data(|data| data.get_temp::<crate::preview_find::PreviewFind>(id.with("find")))
                .is_none()
        );
        assert!(cache.slots[1].text.is_none());
        assert_eq!(Arc::strong_count(&text), 1);
    }

    #[test]
    fn bounded_dimensions_reject_invalid_input() {
        assert_eq!(dimensions(300.0, 400.0).unwrap(), [1536, 2048]);
        for (w, h) in [
            (0.0, 1.0),
            (f64::NAN, 1.0),
            (1.0, f64::INFINITY),
            (1e7, 1.0),
        ] {
            assert!(dimensions(w, h).is_err());
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn native_pdf_pages_preserve_crop_rotation_and_upright_pixel_order() {
        let bytes = fixture();
        let first = rasterize(&bytes, 1).unwrap();
        assert_eq!(first.total, 2);
        assert_eq!(first.size, [1536, 2048]);
        let pixel = |x: usize, y: usize| &first.rgba[(y * first.size[0] + x) * 4..][..4];
        assert_eq!(pixel(10, 10), [255, 0, 0, 255], "red is at the page top");
        assert_eq!(
            pixel(10, 2000),
            [0, 0, 255, 255],
            "blue is at the page bottom"
        );
        let second = rasterize(&bytes, 2).unwrap();
        assert_eq!(second.number, 2);
        assert_eq!(second.size, [1536, 2048]);
        assert_eq!(
            &second.rgba[..4],
            &[0, 153, 0, 255],
            "the rotated page must actually be rendered"
        );
        assert!(rasterize(&bytes, 0).is_err());
        assert!(rasterize(&bytes, 3).is_err());
        assert!(rasterize(b"not a PDF", 1).is_err());
    }
    #[test]
    fn worker_refuses_stale_oversized_and_cancelled_sources() {
        let temp = crate::testutil::TempDir::new();
        let path = temp.file("test.pdf", "original");
        let metadata = std::fs::metadata(&path).unwrap();
        let identity = PreviewIdentity {
            path,
            size: metadata.len(),
            modified: metadata.modified().ok(),
            search_read_options: None,
        };
        assert!(
            load(&identity, 1, || true, Mode::Image)
                .unwrap_err()
                .contains("cancelled")
        );
        let mut stale = identity.clone();
        stale.size += 1;
        assert!(
            load(&stale, 1, || false, Mode::Image)
                .unwrap_err()
                .contains("changed")
        );
        stale.size = MAX_INPUT + 1;
        assert!(
            load(&stale, 1, || false, Mode::Image)
                .unwrap_err()
                .contains("64 MiB")
        );
    }
}
