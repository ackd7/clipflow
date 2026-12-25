//! Pure geometry and hit testing for the WinV clipboard panel.
//!
//! All measurements are DIP and all coordinates are window-local: the
//! origin is the top-left corner, +x is right and +y is down.  The module
//! never touches an `HWND` or a device context — [`compute_layout`] turns a
//! list of [`CardInput`] values plus a [`LayoutState`] (filter, query,
//! scroll offset, selection) into a complete [`LayoutState`] snapshot with
//! every rectangle needed for painting and [`LayoutState::hit_test`].
//!
//! The window is the 364 × 460 DIP proportion of the Windows 11 Win+V
//! panel:
//!
//! ```text
//!  0..42    header: centred 32×4 drag capsule, title, 全部清除, ⚙
//! 42..76    search bar: rounded Fluent field (34 DIP)
//! 76..104   filter chips: 全部 / 文本 / 图片 / 文件 / 链接 (28 DIP)
//! 104..460  card viewport: 12 DIP side margins, 8 DIP gaps between cards
//! ```
//!
//! Text cards grow with their 3-line preview height; image cards are
//! 138 DIP and file cards 98 DIP.  Every card reserves the same top-right
//! action column: Pin, an optional direct-open action (`CardOpenUrl` for a
//! link text card, `CardRevealFile` for a file card) and Delete.

use crate::model::{ClipboardItem, ItemKind};
use crate::ui::theme::{FilterKind, TimeFilter};

// ---------------------------------------------------------------------------
// Window chrome constants (DIP)
// ---------------------------------------------------------------------------

/// Logical width of the Win+V popup (spacious Windows 11 23H2/24H2 proportion).
pub const WINDOW_WIDTH: f32 = 384.0;
/// Logical height of the Win+V popup (includes type + time filter bars).
pub const WINDOW_HEIGHT: f32 = 528.0;

/// Header strip height: drag capsule + title + clear-all + settings.
pub const HEADER_HEIGHT: f32 = 44.0;
/// Height of the search bar strip.
pub const SEARCH_BAR_HEIGHT: f32 = 36.0;
/// Height of the content-type filter chip strip.
pub const FILTER_BAR_HEIGHT: f32 = 30.0;
/// Height of the time-range filter chip strip.
pub const TIME_BAR_HEIGHT: f32 = 28.0;
/// First y of the scrollable content: 44 + 36 + 30 + 28 = 138 DIP.
pub const CONTENT_TOP: f32 =
    HEADER_HEIGHT + SEARCH_BAR_HEIGHT + FILTER_BAR_HEIGHT + TIME_BAR_HEIGHT;
/// Width of the left and right content gutters.
pub const SIDE_MARGIN: f32 = 12.0;
/// Gap between two cards.
pub const CARD_GAP: f32 = 10.0;
/// Space after the last card, so its shadow / border is never flush.
pub const CONTENT_BOTTOM_PADDING: f32 = 10.0;
/// Height of the card viewport (500 − 110).
pub const VIEWPORT_HEIGHT: f32 = WINDOW_HEIGHT - CONTENT_TOP;
/// Inner card width: 384 − 2 × 12.
pub const CARD_WIDTH: f32 = WINDOW_WIDTH - 2.0 * SIDE_MARGIN;

/// Fixed right-column icon button size (Windows 11 Win+V vertical column).
pub const CARD_BUTTON_SIZE: f32 = 26.0;
/// Space between two stacked icon buttons.
pub const CARD_BUTTON_GAP: f32 = 4.0;
/// Inset of the right action column from the card edge.
pub const CARD_BUTTON_INSET: f32 = 8.0;
/// Total right-hand width reserved for the vertical action column (Delete / Pin).
pub const CARD_ACTION_COL_WIDTH: f32 = CARD_BUTTON_SIZE + CARD_BUTTON_INSET * 2.0;
/// Standard horizontal inner padding for card content.
pub const CARD_PADDING_X: f32 = 14.0;
/// Standard top inner padding for card content.
pub const CARD_PADDING_TOP: f32 = 12.0;
/// Standard bottom inner padding.
pub const CARD_PADDING_BOTTOM: f32 = 12.0;
/// Height of a footer line (source app + relative time).
pub const FOOTER_HEIGHT: f32 = 15.0;

/// Text preview line height for 14 DIP body font (2–4 lines).
pub const TEXT_LINE_HEIGHT: f32 = 21.0;
/// Gap between the preview block and the hyperlink pill.
pub const TEXT_URL_GAP: f32 = 6.0;
/// Height of a link / reveal pill.
pub const PILL_HEIGHT: f32 = 24.0;
/// Gap between text/pill and the footer.
pub const TEXT_FOOTER_GAP: f32 = 8.0;

/// A three-line text card without URLs is 110 DIP tall.
pub const TEXT_CARD_HEIGHT: f32 = CARD_PADDING_TOP + 3.0 * TEXT_LINE_HEIGHT
    + TEXT_FOOTER_GAP + FOOTER_HEIGHT + CARD_PADDING_BOTTOM;
/// A three-line text card with a URL pill is 140 DIP tall.
pub const TEXT_URL_CARD_HEIGHT: f32 = TEXT_CARD_HEIGHT + TEXT_URL_GAP + PILL_HEIGHT;

/// Image cards are a fixed 156 DIP tall (large thumbnail, badge, footer).
pub const IMAGE_CARD_HEIGHT: f32 = 156.0;
/// Files cards are a fixed 112 DIP tall (file icon, name, meta, pill, footer).
pub const FILES_CARD_HEIGHT: f32 = 112.0;

/// Visible scrollbar width.
pub const SCROLLBAR_WIDTH: f32 = 4.0;
/// Gap between the scrollbar and the window's right edge.
pub const SCROLLBAR_RIGHT_INSET: f32 = 4.0;
/// Smallest scrollbar thumb height, so it is always grabbable.
pub const MIN_SCROLL_THUMB_HEIGHT: f32 = 28.0;

// Fixed chrome geometry derived from the constants above.
const DRAG_HANDLE_W: f32 = 34.0;
const DRAG_HANDLE_H: f32 = 4.0;
const HEADER_CONTROL_TOP: f32 = 10.0;
const SETTINGS_SIZE: f32 = 26.0;
const CLEAR_ALL_WIDTH: f32 = 60.0;
const CLEAR_ALL_GAP: f32 = 6.0;
const SEARCH_BOX_TOP: f32 = HEADER_HEIGHT + 4.0;
const SEARCH_BOX_HEIGHT: f32 = 28.0;
const SEARCH_CLEAR_SIZE: f32 = 20.0;
const FILTER_CHIP_GAP: f32 = 6.0;
const FILTER_CHIP_TOP: f32 = HEADER_HEIGHT + SEARCH_BAR_HEIGHT + 3.0;
const FILTER_CHIP_HEIGHT: f32 = 24.0;
const TIME_CHIP_GAP: f32 = 5.0;
const TIME_CHIP_TOP: f32 = HEADER_HEIGHT + SEARCH_BAR_HEIGHT + FILTER_BAR_HEIGHT + 2.0;
const TIME_CHIP_HEIGHT: f32 = 22.0;

// ---------------------------------------------------------------------------
// RectF
// ---------------------------------------------------------------------------

/// A DIP rectangle. `contains` uses a half-open box: the left/top edges are
/// inside and the right/bottom edges are outside.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    /// Construct a rectangle from left, top, width and height.
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    /// Right edge (`x + w`).
    pub fn right(self) -> f32 {
        self.x + self.w
    }

    /// Bottom edge (`y + h`).
    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    /// Centre point.
    pub fn center(self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }

    /// Half-open point containment.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    /// The overlap of two rectangles, or `None` when they do not overlap.
    pub fn intersect(&self, other: &RectF) -> Option<RectF> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        (right > x && bottom > y).then_some(RectF::new(x, y, right - x, bottom - y))
    }

    /// Shrink by `dx` horizontally and `dy` vertically on both sides.
    pub fn inset(&self, dx: f32, dy: f32) -> RectF {
        RectF::new(
            self.x + dx,
            self.y + dy,
            (self.w - 2.0 * dx).max(0.0),
            (self.h - 2.0 * dy).max(0.0),
        )
    }

    /// Whether the rectangle has positive area.
    pub fn is_visible(&self) -> bool {
        self.w > 0.0 && self.h > 0.0
    }
}

fn clip_rect(rect: RectF, clip: &RectF) -> RectF {
    rect.intersect(clip).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Inputs
// ---------------------------------------------------------------------------

/// The layout-relevant facts about one clipboard history item.
///
/// The rest of the item (text, paths, bitmaps) is painted by the renderer;
/// the pure layout pass only needs the kind, how many text preview lines
/// the card shows, whether a URL pill exists and how many files there are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardInput {
    pub kind: ItemKind,
    /// Requested text preview lines; clamped to 1..=3 by [`card_height`].
    pub preview_lines: u8,
    /// Number of links extracted from a text item (0 = no pill).
    pub url_count: usize,
    /// Number of dropped files (used only by file-card meta text).
    pub file_count: usize,
}

impl CardInput {
    pub fn text(preview_lines: u8) -> Self {
        Self { kind: ItemKind::Text, preview_lines, url_count: 0, file_count: 0 }
    }

    pub fn text_with_urls(preview_lines: u8, url_count: usize) -> Self {
        Self { kind: ItemKind::Text, preview_lines, url_count: url_count.max(1), file_count: 0 }
    }

    pub fn image() -> Self {
        Self { kind: ItemKind::Image, preview_lines: 0, url_count: 0, file_count: 0 }
    }

    pub fn files(file_count: usize) -> Self {
        Self { kind: ItemKind::Files, preview_lines: 0, url_count: 0, file_count }
    }

    /// Derive the layout input from a stored clipboard item.
    ///
    /// Estimates wrapped visual lines (accounting for both explicit line breaks
    /// and wide CJK characters) so long single-line text expands to 3–4 lines
    /// while short items keep a generous 2-line Windows 11 card height.
    pub fn from_item(item: &ClipboardItem) -> Self {
        match item.kind {
            ItemKind::Text => {
                let preview = if item.text_preview.is_empty() {
                    item.full_text.as_str()
                } else {
                    item.text_preview.as_str()
                };
                let lines = estimate_wrapped_lines(preview).clamp(2, 4) as u8;
                Self {
                    kind: ItemKind::Text,
                    preview_lines: lines,
                    url_count: item.urls.len(),
                    file_count: 0,
                }
            }
            ItemKind::Image => Self::image(),
            ItemKind::Files => Self::files(item.file_paths.len()),
        }
    }

    /// Whether the card has hyperlinks (shows a link pill).
    pub fn has_urls(&self) -> bool {
        self.kind == ItemKind::Text && self.url_count > 0
    }

    /// Whether this card matches one of the filter chips.
    pub fn matches_filter(&self, filter: FilterKind) -> bool {
        match filter {
            FilterKind::All => true,
            FilterKind::Text => self.kind == ItemKind::Text,
            FilterKind::Image => self.kind == ItemKind::Image,
            FilterKind::Files => self.kind == ItemKind::Files,
            FilterKind::Links => self.has_urls(),
        }
    }
}

/// Approximate visual lines for 14 DIP text inside ~300 DIP content width.
fn estimate_wrapped_lines(text: &str) -> usize {
    const COLS_PER_LINE: usize = 36;
    let mut total = 0usize;
    for line in text.lines() {
        let width: usize = line
            .chars()
            .map(|c| if c.is_ascii() { 1 } else { 2 })
            .sum();
        let wrapped = width.max(1).div_ceil(COLS_PER_LINE);
        total += wrapped;
        if total >= 4 {
            return 4;
        }
    }
    total.max(2)
}

/// Height of the text preview block: 2–4 lines × 21 DIP.
pub fn text_preview_height(preview_lines: u8) -> f32 {
    preview_lines.clamp(2, 4) as f32 * TEXT_LINE_HEIGHT
}

/// Height of one card in DIP for the supplied input.
pub fn card_height(card: &CardInput) -> f32 {
    match card.kind {
        ItemKind::Text => {
            let mut h = CARD_PADDING_TOP
                + text_preview_height(card.preview_lines)
                + TEXT_FOOTER_GAP
                + FOOTER_HEIGHT
                + CARD_PADDING_BOTTOM;
            if card.has_urls() {
                h += TEXT_URL_GAP + PILL_HEIGHT;
            }
            h
        }
        ItemKind::Image => IMAGE_CARD_HEIGHT,
        ItemKind::Files => FILES_CARD_HEIGHT,
    }
}

/// Total scrollable content height: all cards, all 8 DIP gaps and the
/// bottom padding.
pub fn content_height(cards: &[CardInput]) -> f32 {
    if cards.is_empty() {
        return 0.0;
    }
    let sum: f32 = cards.iter().map(card_height).sum();
    sum + CARD_GAP * (cards.len() - 1) as f32 + CONTENT_BOTTOM_PADDING
}

/// Keep `offset` in `0..=(content_height - viewport_height)`.
pub fn clamp_scroll(offset: f32, content_height: f32, viewport_height: f32) -> f32 {
    let max_scroll = (content_height - viewport_height).max(0.0);
    if offset.is_nan() {
        0.0
    } else {
        offset.clamp(0.0, max_scroll)
    }
}

// ---------------------------------------------------------------------------
// Card layout
// ---------------------------------------------------------------------------

/// Unclipped card-local geometry used during painting (inside Direct2D's
/// viewport clip rect), so partially scrolled cards slide smoothly past the
/// top/bottom edges without reflowing text, squishing thumbnails, or distorting icons.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CardPaintGeometry {
    pub preview_rect: Option<RectF>,
    pub link_pill_rect: Option<RectF>,
    pub thumbnail_rect: Option<RectF>,
    pub resolution_badge_rect: Option<RectF>,
    pub file_icon_rect: Option<RectF>,
    pub file_name_rect: Option<RectF>,
    pub file_meta_rect: Option<RectF>,
    pub reveal_pill_rect: Option<RectF>,
    pub footer_rect: RectF,
    pub pin_rect: RectF,
    pub open_url_rect: Option<RectF>,
    pub reveal_file_rect: Option<RectF>,
    pub delete_rect: RectF,
}

/// One card's paint geometry and clickable sub-rectangles.
///
/// `full_rect` and `paint` hold unclipped geometry for smooth scrolling inside
/// a Direct2D viewport clip, while `rect` and the hit-test rects are clipped to
/// the visible viewport so [`LayoutState::hit_test`] never matches off-screen UI.
#[derive(Debug, Clone, PartialEq)]
pub struct CardLayout {
    /// Index into the full `cards` slice passed to [`compute_layout`].
    pub index: usize,
    pub kind: ItemKind,

    /// Visible part of the card after viewport clipping.
    pub rect: RectF,
    /// Unclipped card rectangle (may extend above/below the viewport).
    pub full_rect: RectF,
    /// Unclipped sub-rectangles for jitter-free rendering under viewport clipping.
    pub paint: CardPaintGeometry,
    /// Main clickable body (everything that is not an action button/pill).
    pub body_rect: RectF,

    // Text-card parts ----------------------------------------------------
    /// 3-line preview block (None for non-text).
    pub preview_rect: Option<RectF>,
    /// Hyperlink pill at the bottom of a text card with URLs.
    pub link_pill_rect: Option<RectF>,

    // Image-card parts ---------------------------------------------------
    /// Rounded thumbnail area (None for non-image).
    pub thumbnail_rect: Option<RectF>,
    /// Resolution badge in the bottom-right corner of the thumbnail.
    pub resolution_badge_rect: Option<RectF>,

    // File-card parts ----------------------------------------------------
    /// File icon block on the left.
    pub file_icon_rect: Option<RectF>,
    /// Primary filename line.
    pub file_name_rect: Option<RectF>,
    /// "N 个文件 · 所在目录" meta line.
    pub file_meta_rect: Option<RectF>,
    /// Quick 打开目录 pill at the bottom left.
    pub reveal_pill_rect: Option<RectF>,

    /// Source application + relative time footer.
    pub footer_rect: RectF,

    // Top-right action column (always present on every card) ------------
    pub pin_rect: RectF,
    /// Direct-open action for a URL text card.
    pub open_url_rect: Option<RectF>,
    /// Direct-open action for a file card.
    pub reveal_file_rect: Option<RectF>,
    pub delete_rect: RectF,

    /// Whether this is the keyboard-selected card.
    pub selected: bool,
}

impl CardLayout {
    /// Whether any part of this card is currently inside the viewport.
    pub fn is_visible(&self) -> bool {
        self.rect.is_visible()
    }

    /// Alias matching the wording "超链接胶囊" / url pill.
    pub fn url_pill_rect(&self) -> Option<RectF> {
        self.link_pill_rect
    }

    /// The single top-right direct action, whichever kind applies.
    pub fn direct_action_rect(&self) -> Option<RectF> {
        self.open_url_rect.or(self.reveal_file_rect)
    }
}

fn make_card(
    index: usize,
    input: &CardInput,
    full: RectF,
    visible: RectF,
    selected: bool,
) -> CardLayout {
    let top = full.y;
    let left = full.x;
    let w = full.w;
    let h = full.h;

    // --- Right-side vertical action column (authentic Windows 11 Win+V layout):
    // Delete at top-right, Pin at bottom-right, direct-open centered in between.
    let action_x = full.right() - CARD_BUTTON_INSET - CARD_BUTTON_SIZE;
    let delete = RectF::new(
        action_x,
        top + CARD_BUTTON_INSET,
        CARD_BUTTON_SIZE,
        CARD_BUTTON_SIZE,
    );
    let pin = RectF::new(
        action_x,
        full.bottom() - CARD_BUTTON_INSET - CARD_BUTTON_SIZE,
        CARD_BUTTON_SIZE,
        CARD_BUTTON_SIZE,
    );
    let mid_y = (delete.bottom() + pin.y - CARD_BUTTON_SIZE) * 0.5;
    let mut open_url = None;
    let mut reveal_file = None;
    if input.kind == ItemKind::Files && input.file_count > 0 {
        reveal_file = Some(RectF::new(action_x, mid_y, CARD_BUTTON_SIZE, CARD_BUTTON_SIZE));
    } else if input.has_urls() {
        open_url = Some(RectF::new(action_x, mid_y, CARD_BUTTON_SIZE, CARD_BUTTON_SIZE));
    }

    // Left content column stops cleanly before the right action column (no overlap).
    let content_x = left + CARD_PADDING_X;
    let content_w = (w - CARD_PADDING_X - CARD_ACTION_COL_WIDTH - 4.0).max(80.0);

    // --- Card-kind specific geometry.
    let mut preview_rect = None;
    let mut link_pill_rect = None;
    let mut thumbnail_rect = None;
    let mut resolution_badge_rect = None;
    let mut file_icon_rect = None;
    let mut file_name_rect = None;
    let mut file_meta_rect = None;
    let mut reveal_pill_rect = None;

    let footer_y = top + h - CARD_PADDING_BOTTOM - FOOTER_HEIGHT;
    let footer_rect = RectF::new(content_x, footer_y, content_w, FOOTER_HEIGHT);

    match input.kind {
        ItemKind::Text => {
            let ph = text_preview_height(input.preview_lines);
            preview_rect = Some(RectF::new(
                content_x,
                top + CARD_PADDING_TOP,
                content_w,
                ph,
            ));
            if input.has_urls() {
                link_pill_rect = Some(RectF::new(
                    content_x,
                    top + CARD_PADDING_TOP + ph + TEXT_URL_GAP,
                    content_w,
                    PILL_HEIGHT,
                ));
            }
        }
        ItemKind::Image => {
            let thumb = RectF::new(
                content_x,
                top + CARD_PADDING_TOP,
                content_w,
                106.0,
            );
            thumbnail_rect = Some(thumb);
            resolution_badge_rect = Some(RectF::new(
                thumb.right() - 6.0 - 68.0,
                thumb.bottom() - 6.0 - 19.0,
                68.0,
                19.0,
            ));
        }
        ItemKind::Files => {
            file_icon_rect = Some(RectF::new(content_x, top + 14.0, 36.0, 36.0));
            let text_x = content_x + 46.0;
            let text_w = (content_w - 46.0).max(60.0);
            file_name_rect = Some(RectF::new(text_x, top + 12.0, text_w, 20.0));
            file_meta_rect = Some(RectF::new(text_x, top + 34.0, text_w, 16.0));
            reveal_pill_rect = Some(RectF::new(text_x, top + 54.0, 96.0, PILL_HEIGHT));
        }
    }

    let paint = CardPaintGeometry {
        preview_rect,
        link_pill_rect,
        thumbnail_rect,
        resolution_badge_rect,
        file_icon_rect,
        file_name_rect,
        file_meta_rect,
        reveal_pill_rect,
        footer_rect,
        pin_rect: pin,
        open_url_rect: open_url,
        reveal_file_rect: reveal_file,
        delete_rect: delete,
    };

    CardLayout {
        index,
        kind: input.kind,
        rect: visible,
        full_rect: full,
        paint,
        body_rect: visible,
        preview_rect: preview_rect.map(|r| clip_rect(r, &visible)),
        link_pill_rect: link_pill_rect.map(|r| clip_rect(r, &visible)),
        thumbnail_rect: thumbnail_rect.map(|r| clip_rect(r, &visible)),
        resolution_badge_rect: resolution_badge_rect.map(|r| clip_rect(r, &visible)),
        file_icon_rect: file_icon_rect.map(|r| clip_rect(r, &visible)),
        file_name_rect: file_name_rect.map(|r| clip_rect(r, &visible)),
        file_meta_rect: file_meta_rect.map(|r| clip_rect(r, &visible)),
        reveal_pill_rect: reveal_pill_rect.map(|r| clip_rect(r, &visible)),
        footer_rect: clip_rect(footer_rect, &visible),
        pin_rect: clip_rect(pin, &visible),
        open_url_rect: open_url.map(|r| clip_rect(r, &visible)),
        reveal_file_rect: reveal_file.map(|r| clip_rect(r, &visible)),
        delete_rect: clip_rect(delete, &visible),
        selected,
    }
}

// ---------------------------------------------------------------------------
// Hit targets
// ---------------------------------------------------------------------------

/// What lies under a point returned by [`LayoutState::hit_test`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HitTarget {
    /// Top header drag area (excluding its buttons).
    DragHeader,
    /// 全部清除 button in the header.
    ClearAll,
    /// ⚙ settings button in the header.
    Settings,
    /// Search input field.
    SearchBox,
    /// X clear button inside the search field (only when `query` is non-empty).
    SearchClear,
    /// One of the five content-type filter chips.
    FilterChip(FilterKind),
    /// One of the six time-range filter chips.
    TimeChip(TimeFilter),
    /// The body of a card (clicking it selects/pastes it).
    CardBody(usize),
    /// The Pin action button of a card.
    CardPin(usize),
    /// The direct-open URL action of a text card (top-right and bottom pill).
    CardOpenUrl(usize),
    /// The reveal-in-Explorer action of a file card.
    CardRevealFile(usize),
    /// The Delete action button of a card.
    CardDelete(usize),
    /// Scrollbar thumb.
    ScrollThumb,
    /// Scrollbar track outside the thumb.
    ScrollTrack,
    /// Nothing interactive (also the default).
    #[default]
    None,
}

// ---------------------------------------------------------------------------
// LayoutState
// ---------------------------------------------------------------------------

/// One complete layout snapshot: the view inputs plus every computed rect.
///
/// Start with [`LayoutState::default`] (or [`LayoutState::new`]), set
/// `filter`, `query`, `scroll_offset` and `selected`, then pass it to
/// [`compute_layout`].  The geometry fields on the returned value are
/// populated by that call.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutState {
    // --- View inputs (kept from the caller) ---------------------------
    pub filter: FilterKind,
    pub query: String,
    pub scroll_offset: f32,
    pub selected: Option<usize>,
    pub hover: Option<HitTarget>,

    // --- Whole window --------------------------------------------------
    pub window: RectF,
    pub header: RectF,
    /// Centred 32×4 drag capsule at the top of the header.
    pub drag_handle: RectF,
    pub title: RectF,
    pub clear_all: RectF,
    pub settings: RectF,
    pub search_bar: RectF,
    pub search_box: RectF,
    /// Present only while the query is non-empty.
    pub search_clear: Option<RectF>,
    pub filter_bar: RectF,
    /// Five chip rectangles in [`FilterKind::ALL`] order.
    pub filter_chips: [RectF; 5],
    pub time_bar: RectF,
    /// Six time-range chip rectangles in [`TimeFilter::ALL`] order.
    pub time_chips: [RectF; 6],

    // --- Card viewport -------------------------------------------------
    pub viewport: RectF,
    /// Every input card, in input order.  `rect` may be empty when clipped out.
    pub cards: Vec<CardLayout>,
    pub scroll_track: RectF,
    pub scroll_thumb: RectF,
    pub content_height: f32,
    pub max_scroll: f32,
}

impl Default for LayoutState {
    fn default() -> Self {
        Self {
            filter: FilterKind::All,
            query: String::new(),
            scroll_offset: 0.0,
            selected: None,
            hover: None,
            window: RectF::default(),
            header: RectF::default(),
            drag_handle: RectF::default(),
            title: RectF::default(),
            clear_all: RectF::default(),
            settings: RectF::default(),
            search_bar: RectF::default(),
            search_box: RectF::default(),
            search_clear: None,
            filter_bar: RectF::default(),
            filter_chips: [RectF::default(); 5],
            time_bar: RectF::default(),
            time_chips: [RectF::default(); 6],
            viewport: RectF::default(),
            cards: Vec::new(),
            scroll_track: RectF::default(),
            scroll_thumb: RectF::default(),
            content_height: 0.0,
            max_scroll: 0.0,
        }
    }
}

impl LayoutState {
    /// A fresh state with the default filter (全部), empty query and no scroll.
    pub fn new() -> Self {
        Self::default()
    }

    /// Builder: set the filter chip selection.
    pub fn with_filter(mut self, filter: FilterKind) -> Self {
        self.filter = filter;
        self
    }

    /// Builder: set the search query.
    pub fn with_query(mut self, query: impl Into<String>) -> Self {
        self.query = query.into();
        self
    }

    /// Builder: set the scroll offset (will be clamped by `compute_layout`).
    pub fn with_scroll_offset(mut self, offset: f32) -> Self {
        self.scroll_offset = offset;
        self
    }

    /// Builder: set the keyboard-selected card index.
    pub fn with_selected(mut self, index: Option<usize>) -> Self {
        self.selected = index;
        self
    }

    /// Change the filter in place.
    pub fn set_filter(&mut self, filter: FilterKind) {
        self.filter = filter;
    }

    /// Add a wheel / drag delta to the scroll offset, clamped to the
    /// content.  Returns the new (clamped) offset.  Re-run `compute_layout`
    /// with the same state to refresh the rectangles.
    pub fn scroll_by(&mut self, delta: f32, cards: &[CardInput]) -> f32 {
        self.scroll_offset = clamp_scroll(
            self.scroll_offset + delta,
            content_height(cards),
            VIEWPORT_HEIGHT,
        );
        self.scroll_offset
    }

    /// Number of cards whose clipped rectangle has positive area.
    pub fn visible_card_count(&self) -> usize {
        self.cards.iter().filter(|c| c.is_visible()).count()
    }

    /// Resolve a window-local point to its topmost interactive target.
    ///
    /// Priority: scrollbar, header buttons, search clear, search field,
    /// filter chips, header drag area, then for each visible card its top
    /// right actions and pills before its body.
    pub fn hit_test(&self, x: f32, y: f32) -> HitTarget {
        if !self.window.contains(x, y) {
            return HitTarget::None;
        }

        // Scrollbar lives in its own right-hand gutter and wins over the
        // viewport because it is drawn on top.
        if self.scroll_thumb.contains(x, y) {
            return HitTarget::ScrollThumb;
        }
        if self.scroll_track.contains(x, y) {
            return HitTarget::ScrollTrack;
        }

        if self.settings.contains(x, y) {
            return HitTarget::Settings;
        }
        if self.clear_all.contains(x, y) {
            return HitTarget::ClearAll;
        }
        if self.search_clear.is_some_and(|r| r.contains(x, y)) {
            return HitTarget::SearchClear;
        }
        if self.search_box.contains(x, y) || self.search_bar.contains(x, y) {
            return HitTarget::SearchBox;
        }
        for (i, chip) in self.filter_chips.iter().enumerate() {
            if chip.contains(x, y) {
                return HitTarget::FilterChip(FilterKind::ALL[i]);
            }
        }
        for (i, chip) in self.time_chips.iter().enumerate() {
            if chip.contains(x, y) {
                return HitTarget::TimeChip(TimeFilter::ALL[i]);
            }
        }
        if self.header.contains(x, y) {
            return HitTarget::DragHeader;
        }

        for card in &self.cards {
            if !card.rect.contains(x, y) {
                continue;
            }
            // Top-right action column first: these sit above the body.
            if card.pin_rect.contains(x, y) {
                return HitTarget::CardPin(card.index);
            }
            if card.open_url_rect.is_some_and(|r| r.contains(x, y)) {
                return HitTarget::CardOpenUrl(card.index);
            }
            if card.reveal_file_rect.is_some_and(|r| r.contains(x, y)) {
                return HitTarget::CardRevealFile(card.index);
            }
            if card.delete_rect.contains(x, y) {
                return HitTarget::CardDelete(card.index);
            }
            // Capsules must win over the surrounding card body.
            if card.link_pill_rect.is_some_and(|r| r.contains(x, y)) {
                return HitTarget::CardOpenUrl(card.index);
            }
            if card.reveal_pill_rect.is_some_and(|r| r.contains(x, y)) {
                return HitTarget::CardRevealFile(card.index);
            }
            return HitTarget::CardBody(card.index);
        }

        HitTarget::None
    }

    /// The scroll offset needed so that `selected_index` is fully visible
    /// (or the current offset if it already is).  Clamped to `max_scroll`.
    pub fn ensure_visible(&self, selected_index: usize) -> f32 {
        if selected_index >= self.cards.len() || !self.viewport.is_visible() {
            return self.scroll_offset;
        }
        let card = &self.cards[selected_index];
        // Content-relative (unscrolled) geometry.
        let top = card.full_rect.y - self.viewport.y + self.scroll_offset;
        let bottom = top + card.full_rect.h;
        let view_h = self.viewport.h;
        let mut target = self.scroll_offset;
        if top < target {
            target = top;
        } else if bottom > target + view_h {
            target = bottom - view_h;
        }
        target.clamp(0.0, self.max_scroll)
    }
}

/// Alias: many call sites refer to the computed snapshot as a `Layout`.
pub type Layout = LayoutState;

// ---------------------------------------------------------------------------
// compute_layout
// ---------------------------------------------------------------------------

/// Compute every rectangle for a 364 × 460 DIP Win+V window.
///
/// `state` supplies the view inputs (`filter`, `query`, `scroll_offset`,
/// `selected`, `hover`).  The supplied `cards` slice is the list to lay out
/// (the caller may pre-filter it); card indices refer to positions in this
/// slice.  Scroll offset is clamped internally and reflected back in the
/// returned state's `scroll_offset` / `max_scroll`.
pub fn compute_layout(cards: &[CardInput], state: &LayoutState) -> LayoutState {
    let mut out = state.clone();

    let window = RectF::new(0.0, 0.0, WINDOW_WIDTH, WINDOW_HEIGHT);
    let header = RectF::new(0.0, 0.0, WINDOW_WIDTH, HEADER_HEIGHT);

    let drag_handle = RectF::new(
        (WINDOW_WIDTH - DRAG_HANDLE_W) / 2.0,
        4.0,
        DRAG_HANDLE_W,
        DRAG_HANDLE_H,
    );
    let title = RectF::new(SIDE_MARGIN, 13.0, 72.0, 20.0);
    let settings = RectF::new(
        WINDOW_WIDTH - SIDE_MARGIN - SETTINGS_SIZE,
        HEADER_CONTROL_TOP,
        SETTINGS_SIZE,
        SETTINGS_SIZE,
    );
    let clear_all = RectF::new(
        settings.x - CLEAR_ALL_GAP - CLEAR_ALL_WIDTH,
        HEADER_CONTROL_TOP,
        CLEAR_ALL_WIDTH,
        SETTINGS_SIZE,
    );

    let search_bar = RectF::new(SIDE_MARGIN, HEADER_HEIGHT, CARD_WIDTH, SEARCH_BAR_HEIGHT);
    let search_box = RectF::new(
        SIDE_MARGIN,
        SEARCH_BOX_TOP,
        CARD_WIDTH,
        SEARCH_BOX_HEIGHT,
    );
    let search_clear = (!state.query.is_empty()).then(|| {
        RectF::new(
            search_box.right() - 6.0 - SEARCH_CLEAR_SIZE,
            search_box.y + (search_box.h - SEARCH_CLEAR_SIZE) / 2.0,
            SEARCH_CLEAR_SIZE,
            SEARCH_CLEAR_SIZE,
        )
    });

    let filter_bar = RectF::new(
        SIDE_MARGIN,
        HEADER_HEIGHT + SEARCH_BAR_HEIGHT,
        CARD_WIDTH,
        FILTER_BAR_HEIGHT,
    );
    let chip_w = (CARD_WIDTH - FILTER_CHIP_GAP * 4.0) / 5.0;
    let filter_chips: [RectF; 5] = std::array::from_fn(|i| {
        RectF::new(
            SIDE_MARGIN + i as f32 * (chip_w + FILTER_CHIP_GAP),
            FILTER_CHIP_TOP,
            chip_w,
            FILTER_CHIP_HEIGHT,
        )
    });

    let time_bar = RectF::new(
        SIDE_MARGIN,
        HEADER_HEIGHT + SEARCH_BAR_HEIGHT + FILTER_BAR_HEIGHT,
        CARD_WIDTH,
        TIME_BAR_HEIGHT,
    );
    let time_chip_w = (CARD_WIDTH - TIME_CHIP_GAP * 5.0) / 6.0;
    let time_chips: [RectF; 6] = std::array::from_fn(|i| {
        RectF::new(
            SIDE_MARGIN + i as f32 * (time_chip_w + TIME_CHIP_GAP),
            TIME_CHIP_TOP,
            time_chip_w,
            TIME_CHIP_HEIGHT,
        )
    });

    let viewport = RectF::new(SIDE_MARGIN, CONTENT_TOP, CARD_WIDTH, VIEWPORT_HEIGHT);

    let total = content_height(cards);
    let max_scroll = (total - VIEWPORT_HEIGHT).max(0.0);
    let scroll_offset = clamp_scroll(state.scroll_offset, total, VIEWPORT_HEIGHT);

    let mut laid_cards = Vec::with_capacity(cards.len());
    let mut y = CONTENT_TOP - scroll_offset;
    for (index, input) in cards.iter().enumerate() {
        let h = card_height(input);
        let full = RectF::new(SIDE_MARGIN, y, CARD_WIDTH, h);
        let visible = full.intersect(&viewport).unwrap_or_default();
        laid_cards.push(make_card(
            index,
            input,
            full,
            visible,
            state.selected == Some(index),
        ));
        y += h + CARD_GAP;
    }

    // Scrollbar geometry in the 12 DIP right gutter.
    let scroll_track = RectF::new(
        WINDOW_WIDTH - SCROLLBAR_RIGHT_INSET - SCROLLBAR_WIDTH,
        CONTENT_TOP,
        SCROLLBAR_WIDTH,
        VIEWPORT_HEIGHT,
    );
    let scroll_thumb = if total <= VIEWPORT_HEIGHT || total <= 0.0 {
        scroll_track
    } else {
        let ratio = (VIEWPORT_HEIGHT / total).clamp(0.0, 1.0);
        let thumb_h = (scroll_track.h * ratio)
            .max(MIN_SCROLL_THUMB_HEIGHT)
            .min(scroll_track.h);
        let travel = scroll_track.h - thumb_h;
        let frac = if max_scroll > 0.0 {
            (scroll_offset / max_scroll).clamp(0.0, 1.0)
        } else {
            0.0
        };
        RectF::new(scroll_track.x, scroll_track.y + travel * frac, scroll_track.w, thumb_h)
    };

    out.window = window;
    out.header = header;
    out.drag_handle = drag_handle;
    out.title = title;
    out.clear_all = clear_all;
    out.settings = settings;
    out.search_bar = search_bar;
    out.search_box = search_box;
    out.search_clear = search_clear;
    out.filter_bar = filter_bar;
    out.filter_chips = filter_chips;
    out.time_bar = time_bar;
    out.time_chips = time_chips;
    out.viewport = viewport;
    out.cards = laid_cards;
    out.scroll_track = scroll_track;
    out.scroll_thumb = scroll_thumb;
    out.content_height = total;
    out.max_scroll = max_scroll;
    out.scroll_offset = scroll_offset;
    out
}

/// Free-function form of [`LayoutState::hit_test`].
pub fn hit_test(layout: &LayoutState, x: f32, y: f32) -> HitTarget {
    layout.hit_test(x, y)
}

/// Free-function form of [`LayoutState::ensure_visible`].
pub fn ensure_visible(layout: &LayoutState, selected_index: usize) -> f32 {
    layout.ensure_visible(selected_index)
}

/// Convenience: lay out `cards` at the given scroll offset with defaults.
pub fn compute_layout_at(cards: &[CardInput], scroll_offset: f32) -> LayoutState {
    let state = LayoutState::new().with_scroll_offset(scroll_offset);
    compute_layout(cards, &state)
}

// ---------------------------------------------------------------------------
// Relative time
// ---------------------------------------------------------------------------

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;

/// Human-readable age of a Unix-millisecond timestamp.
///
/// `刚刚` under one minute, then `N分钟前`, `N小时前`, `昨天`, `N天前`,
/// `N个月前`, `N年前`.  Future timestamps (clock skew) are treated as just
/// now instead of producing negative text.
pub fn format_relative_time(ts: i64, now: i64) -> String {
    let delta = now.saturating_sub(ts).max(0);
    if delta < MINUTE_MS {
        "刚刚".to_string()
    } else if delta < HOUR_MS {
        format!("{}分钟前", delta / MINUTE_MS)
    } else if delta < DAY_MS {
        format!("{}小时前", delta / HOUR_MS)
    } else if delta < 2 * DAY_MS {
        "昨天".to_string()
    } else if delta < 30 * DAY_MS {
        format!("{}天前", delta / DAY_MS)
    } else if delta < 365 * DAY_MS {
        format!("{}个月前", delta / (30 * DAY_MS))
    } else {
        format!("{}年前", delta / (365 * DAY_MS))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.01
    }

    fn sample_cards() -> Vec<CardInput> {
        vec![
            CardInput::text(3),
            CardInput::text_with_urls(3, 1),
            CardInput::image(),
            CardInput::files(2),
        ]
    }

    #[test]
    fn chrome_geometry_matches_win_v_spec() {
        let layout = compute_layout(&[], &LayoutState::default());
        assert_eq!(layout.window, RectF::new(0.0, 0.0, WINDOW_WIDTH, WINDOW_HEIGHT));
        assert_eq!(layout.header, RectF::new(0.0, 0.0, WINDOW_WIDTH, HEADER_HEIGHT));

        // Centred drag capsule at the top.
        assert_eq!(layout.drag_handle.w, 34.0);
        assert_eq!(layout.drag_handle.h, 4.0);
        assert!(close(layout.drag_handle.center().0, WINDOW_WIDTH / 2.0));

        // Right-hand header buttons.
        assert!(layout.settings.right() <= WINDOW_WIDTH);
        assert!(layout.settings.right() == WINDOW_WIDTH - SIDE_MARGIN);
        assert!(layout.clear_all.right() < layout.settings.x);
        assert!(layout.header.contains(layout.clear_all.x, layout.clear_all.y));
        assert!(layout.header.contains(layout.settings.x, layout.settings.y));

        // Search bar + optional clear.
        assert_eq!(layout.search_bar.y, HEADER_HEIGHT);
        assert_eq!(layout.search_bar.h, SEARCH_BAR_HEIGHT);
        assert_eq!(layout.search_box.h, 28.0);
        assert!(layout.search_clear.is_none());
        let with_query = compute_layout(&[], &LayoutState::new().with_query("foo"));
        let clear = with_query.search_clear.expect("query => clear button");
        assert!(with_query.search_box.contains(clear.x, clear.y));
        assert!(clear.right() <= with_query.search_box.right());

        // Filter chip bar: five equal chips from x=12 to x=372.
        assert_eq!(layout.filter_bar.h, FILTER_BAR_HEIGHT);
        assert_eq!(layout.filter_chips.len(), 5);
        assert!(close(layout.filter_chips[0].x, SIDE_MARGIN));
        assert!(close(layout.filter_chips[4].right(), WINDOW_WIDTH - SIDE_MARGIN));
        for i in 1..5 {
            assert!(close(
                layout.filter_chips[i].x,
                layout.filter_chips[i - 1].right() + 6.0
            ));
        }
        assert_eq!(layout.filter_chips[0].h, 24.0);
        let first_chip = layout.filter_chips[0].center();
        assert_eq!(layout.hit_test(first_chip.0, first_chip.1), HitTarget::FilterChip(FilterKind::All));
        let image_chip = layout.filter_chips[2].center();
        assert_eq!(
            layout.hit_test(image_chip.0, image_chip.1),
            HitTarget::FilterChip(FilterKind::Image)
        );

        // Time filter chip bar: six equal chips from x=12 to x=372.
        assert_eq!(layout.time_bar.h, TIME_BAR_HEIGHT);
        assert_eq!(layout.time_chips.len(), 6);
        assert!(close(layout.time_chips[0].x, SIDE_MARGIN));
        assert!(close(layout.time_chips[5].right(), WINDOW_WIDTH - SIDE_MARGIN));
        let day2_chip = layout.time_chips[3].center();
        assert_eq!(
            layout.hit_test(day2_chip.0, day2_chip.1),
            HitTarget::TimeChip(TimeFilter::Day2)
        );

        // Viewport starts right below the filter bar.
        assert_eq!(layout.viewport.y, CONTENT_TOP);
        assert_eq!(layout.viewport.h, VIEWPORT_HEIGHT);
        assert_eq!(layout.viewport.x, SIDE_MARGIN);
        assert_eq!(layout.viewport.w, CARD_WIDTH);
    }

    #[test]
    fn text_card_heights_preview_and_url_pill() {
        // Minimum 2 lines → 89 DIP; 3 lines → 110 DIP; 4 lines → 131 DIP; 3 lines + URL → 140 DIP.
        assert_eq!(card_height(&CardInput::text(1)), 89.0);
        assert_eq!(card_height(&CardInput::text(2)), 89.0);
        assert_eq!(card_height(&CardInput::text(3)), 110.0);
        assert_eq!(card_height(&CardInput::text(4)), 131.0);
        assert_eq!(card_height(&CardInput::text_with_urls(3, 1)), 140.0);
        assert_eq!(TEXT_CARD_HEIGHT, 110.0);
        assert_eq!(TEXT_URL_CARD_HEIGHT, 140.0);

        let cards = [CardInput::text(3), CardInput::text_with_urls(3, 3)];
        let layout = compute_layout(&cards, &LayoutState::default());
        assert_eq!(layout.cards[0].rect, RectF::new(SIDE_MARGIN, CONTENT_TOP, CARD_WIDTH, 110.0));
        assert_eq!(layout.cards[1].rect.y, CONTENT_TOP + 110.0 + CARD_GAP);
        assert_eq!(layout.cards[1].rect.h, 140.0);
        assert_eq!(layout.cards[0].kind, ItemKind::Text);
        // Preview never overlaps right-side vertical action column.
        let preview = layout.cards[0].preview_rect.unwrap();
        assert!(preview.right() < layout.cards[0].delete_rect.x);
        assert!(preview.right() < layout.cards[0].pin_rect.x);
        assert!(layout.cards[0].pin_rect.y > layout.cards[0].delete_rect.y);
        assert!(layout.cards[0].link_pill_rect.is_none());
        assert!(layout.cards[0].open_url_rect.is_none());
        assert!(layout.cards[1].link_pill_rect.is_some());
        assert!(layout.cards[1].open_url_rect.is_some());
        assert_eq!(layout.cards[1].link_pill_rect.unwrap().h, PILL_HEIGHT);
        assert!(layout.cards[1].footer_rect.bottom() <= layout.cards[1].rect.bottom());
    }

    #[test]
    fn image_and_file_card_geometry() {
        let cards = [CardInput::image(), CardInput::files(2)];
        let layout = compute_layout(&cards, &LayoutState::default());
        let image = &layout.cards[0];
        assert_eq!(image.rect.h, IMAGE_CARD_HEIGHT);
        assert!(image.thumbnail_rect.is_some());
        assert!(image.resolution_badge_rect.is_some());
        assert!(image.file_icon_rect.is_none());
        assert!(image.preview_rect.is_none());
        let badge = image.resolution_badge_rect.unwrap();
        let thumb = image.thumbnail_rect.unwrap();
        assert!(thumb.contains(badge.x, badge.y));
        assert!(thumb.right() < image.delete_rect.x);
        assert!(image.footer_rect.bottom() <= image.rect.bottom());

        let files = &layout.cards[1];
        assert_eq!(files.rect.h, FILES_CARD_HEIGHT);
        assert!(files.file_icon_rect.is_some());
        assert!(files.file_name_rect.is_some());
        assert!(files.file_meta_rect.is_some());
        assert!(files.reveal_pill_rect.is_some());
        assert!(files.reveal_file_rect.is_some());
        assert!(files.open_url_rect.is_none());
        assert!(files.footer_rect.bottom() <= files.rect.bottom());
    }

    #[test]
    fn clamp_scroll_and_scroll_clipping() {
        let cards: Vec<CardInput> = (0..8).map(|_| CardInput::text(3)).collect();
        let total = content_height(&cards);
        assert_eq!(total, 8.0 * TEXT_CARD_HEIGHT + 7.0 * CARD_GAP + CONTENT_BOTTOM_PADDING);
        assert_eq!(clamp_scroll(-10.0, total, VIEWPORT_HEIGHT), 0.0);
        assert_eq!(clamp_scroll(9999.0, total, VIEWPORT_HEIGHT), total - VIEWPORT_HEIGHT);
        assert_eq!(clamp_scroll(50.0, 100.0, 200.0), 0.0);

        let top = compute_layout(&cards, &LayoutState::default());
        assert!(top.scroll_offset == 0.0);
        assert_eq!(top.max_scroll, total - VIEWPORT_HEIGHT);
        assert!(top.visible_card_count() < cards.len());
        for c in &top.cards {
            if c.is_visible() {
                assert!(c.rect.y >= top.viewport.y);
                assert!(c.rect.bottom() <= top.viewport.bottom() + 0.01);
                assert!(c.rect.x >= top.viewport.x);
                assert!(c.rect.right() <= top.viewport.right() + 0.01);
            }
        }

        let bottom = compute_layout(&cards, &LayoutState::new().with_scroll_offset(9999.0));
        assert_eq!(bottom.scroll_offset, bottom.max_scroll);
        assert!(bottom.cards.last().unwrap().is_visible());
        // Everything still drawn stays inside the viewport.
        for c in &bottom.cards {
            if c.is_visible() {
                assert!(c.rect.y >= top.viewport.y && c.rect.bottom() <= top.viewport.bottom() + 0.01);
            }
        }

        let mut state = LayoutState::default();
        assert_eq!(state.scroll_by(60.0, &cards), 60.0);
        assert_eq!(state.scroll_by(9999.0, &cards), state.scroll_offset.max(0.0).min(total - VIEWPORT_HEIGHT));
    }

    #[test]
    fn scrollbar_thumb_and_track_hit_targets() {
        let cards: Vec<CardInput> = (0..8).map(|_| CardInput::text(3)).collect();
        let layout = compute_layout(&cards, &LayoutState::default());
        assert!(layout.scroll_thumb.h >= MIN_SCROLL_THUMB_HEIGHT);
        assert!(layout.scroll_thumb.h < layout.scroll_track.h);
        let center = layout.scroll_thumb.center();
        assert_eq!(layout.hit_test(center.0, center.1), HitTarget::ScrollThumb);
        // Bottom part of the track is outside the top-anchored thumb.
        assert_eq!(layout.hit_test(layout.scroll_track.x + 1.0, WINDOW_HEIGHT - 10.0), HitTarget::ScrollTrack);
    }

    #[test]
    fn ensure_visible_scrolls_the_selected_card_into_view() {
        let cards: Vec<CardInput> = (0..8).map(|_| CardInput::text(3)).collect();
        let layout = compute_layout(&cards, &LayoutState::default());
        let target = layout.ensure_visible(7);
        assert!(target > 0.0 && target <= layout.max_scroll);
        let after = compute_layout(&cards, &LayoutState::new().with_scroll_offset(target));
        let last = &after.cards[7];
        assert!(last.is_visible());
        assert!(last.rect.bottom() <= after.viewport.bottom() + 0.01);
        // An already visible card needs no movement.
        assert_eq!(layout.ensure_visible(0), 0.0);
        assert_eq!(after.ensure_visible(7), target);
        assert_eq!(layout.ensure_visible(999), 0.0);
    }

    #[test]
    fn url_pill_hit_wins_over_card_body() {
        let cards = [CardInput::text_with_urls(3, 2)];
        let layout = compute_layout(&cards, &LayoutState::default());
        let card = &layout.cards[0];
        let pill = card.link_pill_rect.unwrap();
        let (px, py) = pill.center();
        assert_eq!(layout.hit_test(px, py), HitTarget::CardOpenUrl(0));

        // A point in the preview is ordinary card body.
        let preview = card.preview_rect.unwrap();
        assert_eq!(layout.hit_test(preview.x + 4.0, preview.y + 4.0), HitTarget::CardBody(0));
        // A point lower in the card body (footer) is still body.
        assert_eq!(layout.hit_test(card.footer_rect.x + 4.0, card.footer_rect.y + 4.0), HitTarget::CardBody(0));
    }

    #[test]
    fn hit_test_covers_every_chrome_target_and_actions() {
        let cards = sample_cards();
        let mut state = LayoutState::default();
        state.query = "a".to_string();
        state.selected = Some(1);
        state.scroll_offset = 100.0;
        let layout = compute_layout(&cards, &state);

        assert_eq!(layout.hit_test(1.0, 1.0), HitTarget::DragHeader);
        let cc = layout.clear_all.center();
        assert_eq!(layout.hit_test(cc.0, cc.1), HitTarget::ClearAll);
        let st = layout.settings.center();
        assert_eq!(layout.hit_test(st.0, st.1), HitTarget::Settings);
        let sc = layout.search_clear.unwrap();
        assert_eq!(layout.hit_test(sc.center().0, sc.center().1), HitTarget::SearchClear);
        assert_eq!(layout.hit_test(20.0, 54.0), HitTarget::SearchBox);

        // Card action column (text-with-url card index 1).
        let c1 = &layout.cards[1];
        assert_eq!(layout.hit_test(c1.pin_rect.center().0, c1.pin_rect.center().1), HitTarget::CardPin(1));
        let ou = c1.open_url_rect.unwrap();
        assert_eq!(layout.hit_test(ou.center().0, ou.center().1), HitTarget::CardOpenUrl(1));
        assert_eq!(layout.hit_test(c1.delete_rect.center().0, c1.delete_rect.center().1), HitTarget::CardDelete(1));

        // File card reveal action, both right column and pill (scrolled into view).
        let scroll3 = layout.ensure_visible(3);
        let layout3 = compute_layout(&cards, &state.with_scroll_offset(scroll3));
        let c3 = &layout3.cards[3];
        let rf = c3.reveal_file_rect.unwrap();
        assert_eq!(layout3.hit_test(rf.center().0, rf.center().1), HitTarget::CardRevealFile(3));
        let rp = c3.reveal_pill_rect.unwrap();
        assert_eq!(layout3.hit_test(rp.center().0, rp.center().1), HitTarget::CardRevealFile(3));

        assert_eq!(layout.hit_test(-5.0, 0.0), HitTarget::None);
        assert_eq!(layout.hit_test(10.0, WINDOW_HEIGHT - 1.0), HitTarget::None);
        assert!(layout.cards[1].selected);
        assert!(!layout.cards[0].selected);
    }

    #[test]
    fn relative_time_boundaries() {
        let t0 = 1_700_000_000_000i64;
        assert_eq!(format_relative_time(t0, t0), "刚刚");
        assert_eq!(format_relative_time(t0, t0 + 59_999), "刚刚");
        assert_eq!(format_relative_time(t0, t0 + 60_000), "1分钟前");
        assert_eq!(format_relative_time(t0, t0 + 3_599_999), "59分钟前");
        assert_eq!(format_relative_time(t0, t0 + 3_600_000), "1小时前");
        assert_eq!(format_relative_time(t0, t0 + 86_399_999), "23小时前");
        assert_eq!(format_relative_time(t0, t0 + 86_400_000), "昨天");
        assert_eq!(format_relative_time(t0, t0 + 2 * 86_400_000), "2天前");
        assert_eq!(format_relative_time(t0, t0 + 30 * 86_400_000), "1个月前");
        assert_eq!(format_relative_time(t0, t0 + 365 * 86_400_000), "1年前");
        // Future clock skew is clamped to "just now".
        assert_eq!(format_relative_time(t0 + 5000, t0), "刚刚");
    }

    #[test]
    fn card_input_filter_matching_and_item_conversion() {
        assert!(CardInput::text(1).matches_filter(FilterKind::All));
        assert!(CardInput::text(1).matches_filter(FilterKind::Text));
        assert!(!CardInput::text(1).matches_filter(FilterKind::Links));
        assert!(CardInput::text_with_urls(1, 1).matches_filter(FilterKind::Links));
        assert!(CardInput::image().matches_filter(FilterKind::Image));
        assert!(CardInput::files(1).matches_filter(FilterKind::Files));
        assert!(!CardInput::files(1).matches_filter(FilterKind::Image));

        let item = ClipboardItem {
            id: 1,
            kind: ItemKind::Text,
            content_hash: "h".into(),
            text_preview: "one\ntwo".into(),
            full_text: String::new(),
            urls: vec!["https://example.com".into()],
            image_path: None,
            image_width: 0,
            image_height: 0,
            file_paths: vec![],
            pinned: false,
            created_at: 0,
            updated_at: 0,
            source_app: None,
        };
        let ci = CardInput::from_item(&item);
        assert_eq!(ci.kind, ItemKind::Text);
        assert_eq!(ci.preview_lines, 2);
        assert_eq!(ci.url_count, 1);
    }
}
