//! Windows 11 Fluent colour system for the WinV popup.
//!
//! [`Palette`] is derived from the live [`ThemeInfo`] snapshot (the app theme
//! flag plus the user's accent colour). Light and dark sets follow the
//! Windows 11 Fluent 2 tokens: a semi-transparent Acrylic tint for the
//! window surface, soft card fills with a 1 px hairline border, the standard
//! three-level text hierarchy and the system accent colour for focus bars,
//! filter chips, link pills and the search underline.
//!
//! Colours that are meant to be blended (the Acrylic tint, subtle hover
//! washes) keep an alpha channel; the renderer can pass them to Direct2D as
//! straight-alpha `D2D1_COLOR_F` values via [`Rgba::to_array`].

use std::fmt;

use crate::win_util::ThemeInfo;

/// Windows' baseline DPI (100 % scaling).
pub const DEFAULT_DPI: u32 = 96;

/// The user's accent colour when the registry has nothing usable.
pub const DEFAULT_ACCENT_RGB: (u8, u8, u8) = (0x00, 0x78, 0xD7);

/// Filter tabs shown between the search field and the card list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FilterKind {
    /// All clipboard items.
    All,
    /// Plain text items.
    Text,
    /// Bitmap items.
    Image,
    /// Explorer file drop items.
    Files,
    /// Text items that contain at least one URL.
    Links,
}

impl FilterKind {
    /// Fixed left-to-right order of the five filter chips.
    pub const ALL: [FilterKind; 5] = [
        FilterKind::All,
        FilterKind::Text,
        FilterKind::Image,
        FilterKind::Files,
        FilterKind::Links,
    ];

    /// Chinese label printed on the chip.
    pub fn label(self) -> &'static str {
        match self {
            FilterKind::All => "全部",
            FilterKind::Text => "文本",
            FilterKind::Image => "图片",
            FilterKind::Files => "文件",
            FilterKind::Links => "链接",
        }
    }

    /// Stable lower-case id for persistence / logs.
    pub fn as_str(self) -> &'static str {
        match self {
            FilterKind::All => "all",
            FilterKind::Text => "text",
            FilterKind::Image => "image",
            FilterKind::Files => "files",
            FilterKind::Links => "links",
        }
    }
}

impl fmt::Display for FilterKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;

/// Time-range filter chips shown below the content-type filter row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TimeFilter {
    /// All items within the 7-day retention window (plus pinned items).
    #[default]
    All,
    /// Updated within the last 1 hour (`[now - 1h, ∞)`).
    LastHour,
    /// Updated within the last 24 hours (`[now - 24h, ∞)`).
    Last24Hours,
    /// Local calendar yesterday / 2nd day (`[today_start - 1d, today_start)`).
    Day2,
    /// Local calendar day before yesterday / 3rd day (`[today_start - 2d, today_start - 1d)`).
    Day3,
    /// Earlier within the 7-day window (`[now - 7d, today_start - 2d)`).
    Days4To7,
}

impl TimeFilter {
    /// Fixed left-to-right order of the six time-filter chips.
    pub const ALL: [TimeFilter; 6] = [
        TimeFilter::All,
        TimeFilter::LastHour,
        TimeFilter::Last24Hours,
        TimeFilter::Day2,
        TimeFilter::Day3,
        TimeFilter::Days4To7,
    ];

    /// Compact Chinese label rendered on the chip.
    pub fn label(self) -> &'static str {
        match self {
            TimeFilter::All => "全部",
            TimeFilter::LastHour => "1小时",
            TimeFilter::Last24Hours => "24小时",
            TimeFilter::Day2 => "第2天",
            TimeFilter::Day3 => "第3天",
            TimeFilter::Days4To7 => "4-7天",
        }
    }

    /// Inclusive lower bound and exclusive upper bound `(start_ms, end_ms)` for
    /// SQL `updated_at >= start_ms` / `updated_at < end_ms`.
    pub fn bounds_ms(self, now_ms: i64, today_start_ms: i64) -> (Option<i64>, Option<i64>) {
        match self {
            TimeFilter::All => (None, None),
            TimeFilter::LastHour => (Some(now_ms.saturating_sub(HOUR_MS)), None),
            TimeFilter::Last24Hours => (Some(now_ms.saturating_sub(DAY_MS)), None),
            TimeFilter::Day2 => (Some(today_start_ms - DAY_MS), Some(today_start_ms)),
            TimeFilter::Day3 => (
                Some(today_start_ms - 2 * DAY_MS),
                Some(today_start_ms - DAY_MS),
            ),
            TimeFilter::Days4To7 => (
                Some(now_ms.saturating_sub(7 * DAY_MS)),
                Some(today_start_ms - 2 * DAY_MS),
            ),
        }
    }
}

impl fmt::Display for TimeFilter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// A straight-alpha RGBA colour (channels are sRGB, alpha is 0.0–1.0).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: f32,
}

impl Rgba {
    /// Fully transparent black.
    pub const TRANSPARENT: Rgba = Rgba {
        r: 0,
        g: 0,
        b: 0,
        a: 0.0,
    };

    /// Fully opaque white.
    pub const WHITE: Rgba = Rgba {
        r: 255,
        g: 255,
        b: 255,
        a: 1.0,
    };

    /// Fully opaque black.
    pub const BLACK: Rgba = Rgba {
        r: 0,
        g: 0,
        b: 0,
        a: 1.0,
    };

    /// Build a colour from 8-bit channels and a 0.0–1.0 alpha.
    pub const fn new(r: u8, g: u8, b: u8, a: f32) -> Self {
        Self { r, g, b, a }
    }

    /// Build an opaque colour from 8-bit RGB channels.
    pub const fn opaque(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 1.0 }
    }

    /// Build an opaque colour from a `0xRRGGBB` literal.
    pub fn from_hex(hex: u32) -> Self {
        Self {
            r: ((hex >> 16) & 0xFF) as u8,
            g: ((hex >> 8) & 0xFF) as u8,
            b: (hex & 0xFF) as u8,
            a: 1.0,
        }
    }

    /// Same colour with a different alpha (clamped to 0.0–1.0).
    pub fn with_alpha(self, a: f32) -> Self {
        Self {
            a: a.clamp(0.0, 1.0),
            ..self
        }
    }

    /// `[r, g, b, a]` in 0.0–1.0 floats, ready for `D2D1_COLOR_F`.
    pub fn to_array(self) -> [f32; 4] {
        [
            self.r as f32 / 255.0,
            self.g as f32 / 255.0,
            self.b as f32 / 255.0,
            self.a,
        ]
    }

    /// `0xAARRGGBB` packing (useful for GDI interop in tests and diagnostics).
    pub fn to_argb_u32(self) -> u32 {
        let a = (self.a.clamp(0.0, 1.0) * 255.0).round() as u32;
        (a << 24) | ((self.r as u32) << 16) | ((self.g as u32) << 8) | self.b as u32
    }

    /// Linear interpolation between two colours (`t` clamped to 0.0–1.0).
    /// Every channel including alpha is interpolated.
    pub fn lerp(self, other: Rgba, t: f32) -> Rgba {
        let t = t.clamp(0.0, 1.0);
        let mix = |a: u8, b: u8| -> u8 {
            (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8
        };
        Rgba {
            r: mix(self.r, other.r),
            g: mix(self.g, other.g),
            b: mix(self.b, other.b),
            a: self.a + (other.a - self.a) * t,
        }
    }

    /// Source-over composite `self` on top of an opaque-ish `backdrop`.
    pub fn blend_over(self, backdrop: Rgba) -> Rgba {
        let sa = self.a.clamp(0.0, 1.0);
        let ba = backdrop.a.clamp(0.0, 1.0);
        let out_a = sa + ba * (1.0 - sa);
        if out_a <= f32::EPSILON {
            return Rgba::TRANSPARENT;
        }
        let channel = |top: u8, bottom: u8| -> u8 {
            ((top as f32 * sa + bottom as f32 * ba * (1.0 - sa)) / out_a)
                .round()
                .clamp(0.0, 255.0) as u8
        };
        Rgba {
            r: channel(self.r, backdrop.r),
            g: channel(self.g, backdrop.g),
            b: channel(self.b, backdrop.b),
            a: out_a,
        }
    }

    /// WCAG relative luminance (sRGB linearised), 0.0 (black) to 1.0 (white).
    pub fn luminance(self) -> f32 {
        fn linear(c: u8) -> f32 {
            let s = c as f32 / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * linear(self.r) + 0.7152 * linear(self.g) + 0.0722 * linear(self.b)
    }
}

/// Pick a legible text colour for an accent-filled surface.
pub fn readable_text_on(background: Rgba) -> Rgba {
    if background.luminance() > 0.42 {
        Rgba::BLACK
    } else {
        Rgba::WHITE
    }
}

/// Visual state of a history card, used with [`Palette::card_colors`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardVisualState {
    Default,
    Hover,
    Selected,
    Pressed,
}

/// The complete Windows 11 Fluent palette for the clipboard panel.
///
/// Every field is a ready-to-paint colour; alpha is meaningful and means
/// "draw this on top of whatever is behind" (Acrylic tint, hover wash).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub is_dark: bool,

    // Window chrome -------------------------------------------------------
    /// Semi-transparent Acrylic tint laid over the DWM blur backdrop.
    pub window_bg: Rgba,
    /// 1 px window outline.
    pub window_border: Rgba,
    /// Hairline separator between title bar / content.
    pub divider: Rgba,

    // Cards ---------------------------------------------------------------
    pub card_bg: Rgba,
    pub card_hover_bg: Rgba,
    pub card_selected_bg: Rgba,
    pub card_pressed_bg: Rgba,
    pub card_border: Rgba,
    pub card_hover_border: Rgba,
    pub card_selected_border: Rgba,

    // Text ----------------------------------------------------------------
    pub text_primary: Rgba,
    pub text_secondary: Rgba,
    pub text_weak: Rgba,

    // System accent -------------------------------------------------------
    pub accent: Rgba,
    pub accent_hover: Rgba,
    pub accent_text: Rgba,
    /// Accent bar for keyboard focus rings.
    pub focus_ring: Rgba,
    /// The 1 px accent underline under a focused search box.
    pub search_underline: Rgba,

    // Filter chips ---------------------------------------------------------
    pub filter_chip_bg: Rgba,
    pub filter_chip_hover_bg: Rgba,
    pub filter_chip_text: Rgba,
    pub filter_chip_active_bg: Rgba,
    pub filter_chip_active_text: Rgba,

    // Search field ---------------------------------------------------------
    pub search_bg: Rgba,
    pub search_border: Rgba,

    // Link pills -----------------------------------------------------------
    pub link_pill_bg: Rgba,
    pub link_pill_hover_bg: Rgba,
    pub link_pill_text: Rgba,

    // Icon buttons ---------------------------------------------------------
    pub action_hover_bg: Rgba,
    pub danger: Rgba,
    pub danger_hover_bg: Rgba,
    pub danger_text: Rgba,

    // Scrollbar ------------------------------------------------------------
    pub scrollbar_track: Rgba,
    pub scrollbar_thumb: Rgba,
    pub scrollbar_thumb_hover: Rgba,

    // Misc -----------------------------------------------------------------
    pub badge_bg: Rgba,
    pub badge_text: Rgba,
}

impl Palette {
    /// Build the palette for the current system theme.
    pub fn from_theme(info: &ThemeInfo) -> Self {
        if info.is_dark {
            Self::dark(info.accent_rgb)
        } else {
            Self::light(info.accent_rgb)
        }
    }

    /// Light Fluent palette for the supplied accent colour.
    pub fn light(accent_rgb: (u8, u8, u8)) -> Self {
        let accent = Rgba::opaque(accent_rgb.0, accent_rgb.1, accent_rgb.2);
        let accent_text = readable_text_on(accent);
        let white = Rgba::WHITE;

        Self {
            is_dark: false,

            window_bg: Rgba::new(243, 243, 243, 0.86),
            window_border: Rgba::new(0, 0, 0, 0.10),
            divider: Rgba::new(0, 0, 0, 0.06),

            card_bg: Rgba::new(255, 255, 255, 0.72),
            card_hover_bg: Rgba::new(255, 255, 255, 0.92),
            card_selected_bg: accent.lerp(white, 0.86),
            card_pressed_bg: accent.lerp(white, 0.78),
            card_border: Rgba::new(0, 0, 0, 0.07),
            card_hover_border: Rgba::new(0, 0, 0, 0.12),
            card_selected_border: accent,

            text_primary: Rgba::new(0, 0, 0, 0.895),
            text_secondary: Rgba::new(0, 0, 0, 0.62),
            text_weak: Rgba::new(0, 0, 0, 0.445),

            accent,
            accent_hover: accent.lerp(white, 0.12),
            accent_text,
            focus_ring: accent,
            search_underline: accent,

            filter_chip_bg: Rgba::new(0, 0, 0, 0.04),
            filter_chip_hover_bg: Rgba::new(0, 0, 0, 0.07),
            filter_chip_text: Rgba::new(0, 0, 0, 0.62),
            filter_chip_active_bg: accent,
            filter_chip_active_text: accent_text,

            search_bg: Rgba::new(255, 255, 255, 0.72),
            search_border: Rgba::new(0, 0, 0, 0.09),

            link_pill_bg: accent.with_alpha(0.12),
            link_pill_hover_bg: accent.with_alpha(0.20),
            link_pill_text: accent.lerp(Rgba::BLACK, 0.12),

            action_hover_bg: Rgba::new(0, 0, 0, 0.05),
            danger: Rgba::from_hex(0xC42B1C),
            danger_hover_bg: Rgba::from_hex(0xFDE7E9),
            danger_text: Rgba::from_hex(0xC42B1C),

            scrollbar_track: Rgba::new(0, 0, 0, 0.0),
            scrollbar_thumb: Rgba::new(0, 0, 0, 0.28),
            scrollbar_thumb_hover: Rgba::new(0, 0, 0, 0.42),

            badge_bg: Rgba::new(0, 0, 0, 0.55),
            badge_text: Rgba::WHITE,
        }
    }

    /// Dark Fluent palette for the supplied accent colour.
    pub fn dark(accent_rgb: (u8, u8, u8)) -> Self {
        let accent = Rgba::opaque(accent_rgb.0, accent_rgb.1, accent_rgb.2);
        let accent_text = readable_text_on(accent);
        let white = Rgba::WHITE;
        let base = Rgba::opaque(32, 32, 32);

        Self {
            is_dark: true,

            window_bg: Rgba::new(32, 32, 32, 0.86),
            window_border: Rgba::new(255, 255, 255, 0.08),
            divider: Rgba::new(255, 255, 255, 0.06),

            card_bg: Rgba::new(255, 255, 255, 0.05),
            card_hover_bg: Rgba::new(255, 255, 255, 0.08),
            card_selected_bg: accent.lerp(base, 0.75),
            card_pressed_bg: accent.lerp(base, 0.65),
            card_border: Rgba::new(255, 255, 255, 0.08),
            card_hover_border: Rgba::new(255, 255, 255, 0.12),
            card_selected_border: accent,

            text_primary: Rgba::new(255, 255, 255, 1.0),
            text_secondary: Rgba::new(255, 255, 255, 0.78),
            text_weak: Rgba::new(255, 255, 255, 0.53),

            accent,
            accent_hover: accent.lerp(white, 0.12),
            accent_text,
            focus_ring: accent,
            search_underline: accent,

            filter_chip_bg: Rgba::new(255, 255, 255, 0.05),
            filter_chip_hover_bg: Rgba::new(255, 255, 255, 0.09),
            filter_chip_text: Rgba::new(255, 255, 255, 0.78),
            filter_chip_active_bg: accent,
            filter_chip_active_text: accent_text,

            search_bg: Rgba::new(255, 255, 255, 0.06),
            search_border: Rgba::new(255, 255, 255, 0.10),

            link_pill_bg: accent.with_alpha(0.18),
            link_pill_hover_bg: accent.with_alpha(0.28),
            link_pill_text: accent.lerp(white, 0.35),

            action_hover_bg: Rgba::new(255, 255, 255, 0.06),
            danger: Rgba::from_hex(0xFF99A4),
            danger_hover_bg: Rgba::from_hex(0x442726),
            danger_text: Rgba::from_hex(0xFF99A4),

            scrollbar_track: Rgba::new(0, 0, 0, 0.0),
            scrollbar_thumb: Rgba::new(255, 255, 255, 0.25),
            scrollbar_thumb_hover: Rgba::new(255, 255, 255, 0.40),

            badge_bg: Rgba::new(0, 0, 0, 0.60),
            badge_text: Rgba::WHITE,
        }
    }

    /// `(fill, 1 px border)` for a card in the given visual state.
    pub fn card_colors(&self, state: CardVisualState) -> (Rgba, Rgba) {
        match state {
            CardVisualState::Default => (self.card_bg, self.card_border),
            CardVisualState::Hover => (self.card_hover_bg, self.card_hover_border),
            CardVisualState::Selected => (self.card_selected_bg, self.card_selected_border),
            CardVisualState::Pressed => (self.card_pressed_bg, self.card_selected_border),
        }
    }

    /// `(background, text)` for a filter chip.
    pub fn filter_chip_colors(&self, active: bool, hovered: bool) -> (Rgba, Rgba) {
        if active {
            (self.filter_chip_active_bg, self.filter_chip_active_text)
        } else if hovered {
            (self.filter_chip_hover_bg, self.filter_chip_text)
        } else {
            (self.filter_chip_bg, self.filter_chip_text)
        }
    }
}

impl Default for Palette {
    fn default() -> Self {
        Self::light(DEFAULT_ACCENT_RGB)
    }
}

impl From<&ThemeInfo> for Palette {
    fn from(info: &ThemeInfo) -> Self {
        Self::from_theme(info)
    }
}

impl From<ThemeInfo> for Palette {
    fn from(info: ThemeInfo) -> Self {
        Self::from_theme(&info)
    }
}

// ---------------------------------------------------------------------------
// DIP <-> PX helpers
// ---------------------------------------------------------------------------

/// DPI scale factor (1.0 at 96 DPI, 1.5 at 144 DPI).
pub fn scale_for_dpi(dpi: u32) -> f32 {
    if dpi == 0 {
        1.0
    } else {
        dpi as f32 / DEFAULT_DPI as f32
    }
}

/// Convert a device-independent pixel length to physical pixels.
pub fn dip_to_px(dip: f32, dpi: u32) -> f32 {
    dip * scale_for_dpi(dpi)
}

/// Convert a physical pixel length to device-independent pixels.
pub fn px_to_dip(px: f32, dpi: u32) -> f32 {
    px / scale_for_dpi(dpi)
}

/// DIP -> integer physical pixels (rounded to nearest).
pub fn dip_to_px_i32(dip: f32, dpi: u32) -> i32 {
    dip_to_px(dip, dpi).round() as i32
}

/// Integer physical pixels -> DIP (rounded to nearest).
pub fn px_to_dip_i32(px: i32, dpi: u32) -> i32 {
    px_to_dip(px as f32, dpi).round() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn filter_kinds_follow_the_win_v_order() {
        let labels: Vec<&str> = FilterKind::ALL.iter().map(|k| k.label()).collect();
        assert_eq!(labels, ["全部", "文本", "图片", "文件", "链接"]);
        let ids: Vec<&str> = FilterKind::ALL.iter().map(|k| k.as_str()).collect();
        assert_eq!(ids, ["all", "text", "image", "files", "links"]);
        assert_eq!(FilterKind::Links.to_string(), "链接");
        // The five variants are distinct keys for hit targets.
        assert_eq!(FilterKind::ALL.len(), 5);
        assert_ne!(FilterKind::Text, FilterKind::Links);
    }

    #[test]
    fn time_filter_bounds_cover_hour_24h_and_calendar_days() {
        let labels: Vec<_> = TimeFilter::ALL.iter().map(|t| t.label()).collect();
        assert_eq!(labels, ["全部", "1小时", "24小时", "第2天", "第3天", "4-7天"]);
        let today = 1_700_000_000_000i64;
        let now = today + 14 * HOUR_MS;
        assert_eq!(TimeFilter::All.bounds_ms(now, today), (None, None));
        assert_eq!(
            TimeFilter::LastHour.bounds_ms(now, today),
            (Some(now - HOUR_MS), None)
        );
        assert_eq!(
            TimeFilter::Last24Hours.bounds_ms(now, today),
            (Some(now - DAY_MS), None)
        );
        assert_eq!(
            TimeFilter::Day2.bounds_ms(now, today),
            (Some(today - DAY_MS), Some(today))
        );
        assert_eq!(
            TimeFilter::Day3.bounds_ms(now, today),
            (Some(today - 2 * DAY_MS), Some(today - DAY_MS))
        );
        assert_eq!(
            TimeFilter::Days4To7.bounds_ms(now, today),
            (Some(now - 7 * DAY_MS), Some(today - 2 * DAY_MS))
        );
    }

    #[test]
    fn rgba_hex_and_channel_helpers() {
        let c = Rgba::from_hex(0x0078D7);
        assert_eq!((c.r, c.g, c.b), (0x00, 0x78, 0xD7));
        assert_eq!(c.a, 1.0);
        assert_eq!(c.to_array(), [0.0, 120.0 / 255.0, 215.0 / 255.0, 1.0]);
        assert_eq!(c.with_alpha(0.5).a, 0.5);
        assert_eq!(c.with_alpha(9.0).a, 1.0);
        assert_eq!(Rgba::opaque(1, 2, 3).to_argb_u32(), 0xFF010203);
        assert_eq!(Rgba::new(1, 2, 3, 0.0).to_argb_u32(), 0x00010203);
    }

    #[test]
    fn rgba_lerp_and_blend_are_sane() {
        let a = Rgba::opaque(0, 0, 0);
        let b = Rgba::opaque(255, 255, 255);
        assert_eq!(a.lerp(b, 0.0), a);
        assert_eq!(a.lerp(b, 1.0), b);
        let mid = a.lerp(b, 0.5);
        assert!((mid.r as i32 - 128).abs() <= 1);
        // Fully transparent source leaves the backdrop untouched.
        assert_eq!(Rgba::TRANSPARENT.blend_over(b), b);
        // An opaque source replaces the backdrop.
        assert_eq!(a.blend_over(b), a);
        // Half-transparent white over black gives mid grey.
        let half = Rgba::new(255, 255, 255, 0.5).blend_over(a);
        assert!((half.a - 1.0).abs() < 1e-6);
        assert!((half.r as i32 - 128).abs() <= 1);
        assert!((Rgba::new(255, 255, 255, 0.5).blend_over(Rgba::TRANSPARENT).a - 0.5).abs() < 1e-6);
    }

    #[test]
    fn luminance_orders_black_white_and_accent() {
        assert!(Rgba::BLACK.luminance() < 0.01);
        assert!(Rgba::WHITE.luminance() > 0.99);
        assert!(Rgba::opaque(0, 120, 215).luminance() < 0.42);
        assert_eq!(readable_text_on(Rgba::opaque(0, 120, 215)), Rgba::WHITE);
        assert_eq!(readable_text_on(Rgba::opaque(255, 230, 0)), Rgba::BLACK);
    }

    #[test]
    fn light_and_dark_palettes_are_both_derived_from_theme_info() {
        let light_info = ThemeInfo {
            is_dark: false,
            accent_rgb: (0, 120, 215),
        };
        let dark_info = ThemeInfo {
            is_dark: true,
            accent_rgb: (0, 120, 215),
        };
        let light = Palette::from_theme(&light_info);
        let dark = Palette::from_theme(&dark_info);
        assert!(!light.is_dark);
        assert!(dark.is_dark);
        assert_eq!(light.accent, Rgba::opaque(0, 120, 215));
        assert_eq!(dark.accent, Rgba::opaque(0, 120, 215));
        // Light text is near-black; dark text is near-white.
        assert!(light.text_primary.r < 64 && light.text_primary.g < 64);
        assert!(dark.text_primary.r > 200);
        assert_ne!(light.card_bg, dark.card_bg);
        // The conversion impls agree with from_theme.
        assert_eq!(Palette::from(&light_info), light);
        assert_eq!(Palette::from(light_info), light);
        assert_eq!(Palette::default(), Palette::light(DEFAULT_ACCENT_RGB));
    }

    #[test]
    fn window_background_is_semitransparent_acrylic() {
        for palette in [Palette::light(DEFAULT_ACCENT_RGB), Palette::dark(DEFAULT_ACCENT_RGB)] {
            assert!(palette.window_bg.a > 0.5 && palette.window_bg.a < 1.0);
            // Cards are still mostly opaque so text stays legible.
            assert!(palette.card_bg.a >= 0.05);
        }
        assert!(Palette::light(DEFAULT_ACCENT_RGB).window_bg.a >= 0.8);
    }

    #[test]
    fn text_alpha_hierarchy_gets_weaker_down_the_scale() {
        for palette in [Palette::light(DEFAULT_ACCENT_RGB), Palette::dark(DEFAULT_ACCENT_RGB)] {
            assert!(palette.text_primary.a > palette.text_secondary.a);
            assert!(palette.text_secondary.a > palette.text_weak.a);
        }
    }

    #[test]
    fn accent_drives_focus_filter_and_search_tokens() {
        let accent = (0, 120, 215);
        let p = Palette::light(accent);
        assert_eq!(p.focus_ring, p.accent);
        assert_eq!(p.search_underline, p.accent);
        assert_eq!(p.filter_chip_active_bg, p.accent);
        assert_eq!(p.accent, Rgba::opaque(0, 120, 215));
        // A different system accent must flow through all accent surfaces.
        let p2 = Palette::light((200, 30, 60));
        assert_eq!(p2.accent, Rgba::opaque(200, 30, 60));
        assert_eq!(p2.filter_chip_active_bg, p2.accent);
        assert_eq!(p2.filter_chip_active_text, readable_text_on(p2.accent));
    }

    #[test]
    fn card_state_colors_cover_all_four_states() {
        let p = Palette::light(DEFAULT_ACCENT_RGB);
        let (fill, border) = p.card_colors(CardVisualState::Default);
        assert_eq!((fill, border), (p.card_bg, p.card_border));
        assert_eq!(p.card_colors(CardVisualState::Hover).0, p.card_hover_bg);
        assert_eq!(p.card_colors(CardVisualState::Selected).0, p.card_selected_bg);
        assert_eq!(p.card_colors(CardVisualState::Pressed).0, p.card_pressed_bg);
        assert_eq!(p.card_colors(CardVisualState::Selected).1, p.accent);
        // Active filter chip is the accent fill with contrast text.
        assert_eq!(p.filter_chip_colors(true, false).0, p.filter_chip_active_bg);
        assert_eq!(p.filter_chip_colors(false, true).0, p.filter_chip_hover_bg);
        assert_eq!(p.filter_chip_colors(false, false).0, p.filter_chip_bg);
    }

    #[test]
    fn danger_and_scrollbar_tokens_are_present() {
        for p in [Palette::light(DEFAULT_ACCENT_RGB), Palette::dark(DEFAULT_ACCENT_RGB)] {
            assert!(p.danger.a > 0.9);
            assert!(p.danger_hover_bg.a > 0.0);
            assert!(p.scrollbar_thumb.a > p.scrollbar_track.a);
            assert!(p.scrollbar_thumb_hover.a > p.scrollbar_thumb.a);
            assert!(p.badge_bg.a > 0.0 && p.badge_text.a > 0.0);
        }
    }

    #[test]
    fn dip_px_round_trip_at_common_scales() {
        for dpi in [96u32, 120, 144, 168, 192] {
            let px = dip_to_px(12.0, dpi);
            assert!(close(px_to_dip(px, dpi), 12.0));
        }
        assert_eq!(dip_to_px(10.0, 96), 10.0);
        assert_eq!(dip_to_px(10.0, 144), 15.0);
        assert_eq!(scale_for_dpi(96), 1.0);
        assert_eq!(scale_for_dpi(0), 1.0);
        assert_eq!(dip_to_px_i32(12.0, 144), 18);
        assert_eq!(px_to_dip_i32(18, 144), 12);
        assert_eq!(px_to_dip(96.0, 96), 96.0);
    }
}
