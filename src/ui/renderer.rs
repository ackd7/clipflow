//! Pure-Rust native Windows 11 renderer using Direct3D 11 + DirectComposition +
//! Direct2D 1.1 + DirectWrite + WIC.
//!
//! Renders onto a premultiplied-alpha DirectComposition swap chain so Windows 11
//! DWM Acrylic (`DWMSBT_TRANSIENTWINDOW`) and native rounded corners shine
//! through cleanly with zero flicker and minimal RAM usage.

use std::mem::ManuallyDrop;
use std::path::Path;

use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{GENERIC_READ, HWND};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
    ID2D1RenderTarget, ID2D1SolidColorBrush, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIDevice3, IDXGIFactory2, IDXGISurface, IDXGISwapChain1, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

use crate::model::{ClipboardItem, ItemKind};
use crate::ui::layout::{
    format_relative_time, CardLayout, HitTarget, LayoutState, RectF,
};
use crate::ui::theme::{CardVisualState, FilterKind, Palette, Rgba, TimeFilter};
use crate::win_util::wide_os_null;

const MAX_CACHED_THUMBS: usize = 24;
const THUMB_MAX_W: u32 = 340;
const THUMB_MAX_H: u32 = 200;

// Segoe Fluent Icons codepoints (built into Windows 11).
const ICON_PINNED: &str = "\u{E718}";
const ICON_UNPINNED: &str = "\u{E840}";
const ICON_DELETE: &str = "\u{E74D}";
const ICON_OPEN_LINK: &str = "\u{E8A7}";
const ICON_OPEN_FOLDER: &str = "\u{E838}";
const ICON_SEARCH: &str = "\u{E721}";
const ICON_SETTINGS: &str = "\u{E713}";
const ICON_CLOSE: &str = "\u{E711}";
const ICON_FILE: &str = "\u{E8A5}";
const ICON_FOLDER: &str = "\u{E8B7}";
const ICON_CLIPBOARD: &str = "\u{F0E3}";

/// Snapshot of UI state needed for one frame.
pub struct RenderState<'a> {
    pub palette: &'a Palette,
    pub layout: &'a LayoutState,
    pub items: &'a [ClipboardItem],
    pub selected: Option<usize>,
    pub hovered: HitTarget,
    pub pressed: HitTarget,
    pub active_filter: FilterKind,
    pub time_filter: TimeFilter,
    pub query: &'a str,
    pub search_focused: bool,
    pub now_ts: i64,
}

struct CachedThumb {
    key: String,
    bitmap: ID2D1Bitmap,
    width: f32,
    height: f32,
}

/// Hardware-accelerated DirectComposition + Direct2D + DirectWrite renderer.
pub struct Renderer {
    _d3d_device: ID3D11Device,
    _d2d_factory: ID2D1Factory1,
    _d2d_device: ID2D1Device,
    d2d_ctx: ID2D1DeviceContext,
    swap_chain: IDXGISwapChain1,
    dcomp_device: IDCompositionDevice,
    _dcomp_target: IDCompositionTarget,
    _dcomp_visual: IDCompositionVisual,
    target_bitmap: Option<ID2D1Bitmap1>,
    brush: ID2D1SolidColorBrush,

    dwrite: IDWriteFactory,
    fmt_title: IDWriteTextFormat,
    fmt_body: IDWriteTextFormat,
    fmt_body_bold: IDWriteTextFormat,
    fmt_small: IDWriteTextFormat,
    fmt_small_center: IDWriteTextFormat,
    fmt_chip: IDWriteTextFormat,
    fmt_icon: IDWriteTextFormat,
    fmt_icon_sm: IDWriteTextFormat,
    fmt_icon_lg: IDWriteTextFormat,

    wic: IWICImagingFactory,
    thumbs: Vec<CachedThumb>,
    width_px: u32,
    height_px: u32,
    dpi: u32,
}

impl Renderer {
    pub fn new(hwnd: HWND, width_px: u32, height_px: u32, dpi: u32) -> Result<Self, String> {
        let width_px = width_px.max(1);
        let height_px = height_px.max(1);
        let dpi = dpi.max(96);

        unsafe {
            let d3d_device = create_d3d11_device()?;
            let dxgi_device: IDXGIDevice = d3d_device
                .cast()
                .map_err(|e| format!("cast IDXGIDevice failed: {e}"))?;

            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                    .map_err(|e| format!("D2D1CreateFactory failed: {e}"))?;
            let d2d_device = d2d_factory
                .CreateDevice(&dxgi_device)
                .map_err(|e| format!("D2D1 CreateDevice failed: {e}"))?;
            let d2d_ctx = d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .map_err(|e| format!("CreateDeviceContext failed: {e}"))?;

            let dxgi_adapter = dxgi_device
                .GetAdapter()
                .map_err(|e| format!("GetAdapter failed: {e}"))?;
            let dxgi_factory: IDXGIFactory2 = dxgi_adapter
                .GetParent()
                .map_err(|e| format!("GetParent IDXGIFactory2 failed: {e}"))?;

            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width_px,
                Height: height_px,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };

            let swap_chain = dxgi_factory
                .CreateSwapChainForComposition(&dxgi_device, &desc, None)
                .map_err(|e| format!("CreateSwapChainForComposition failed: {e}"))?;

            let dcomp_device: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)
                .map_err(|e| format!("DCompositionCreateDevice failed: {e}"))?;
            let dcomp_target = dcomp_device
                .CreateTargetForHwnd(hwnd, true)
                .map_err(|e| format!("CreateTargetForHwnd failed: {e}"))?;
            let dcomp_visual = dcomp_device
                .CreateVisual()
                .map_err(|e| format!("CreateVisual failed: {e}"))?;
            dcomp_visual
                .SetContent(&swap_chain)
                .map_err(|e| format!("SetContent failed: {e}"))?;
            dcomp_target
                .SetRoot(&dcomp_visual)
                .map_err(|e| format!("SetRoot failed: {e}"))?;
            dcomp_device
                .Commit()
                .map_err(|e| format!("DComposition Commit failed: {e}"))?;

            let target_bitmap = create_target_bitmap(&d2d_ctx, &swap_chain, dpi)?;
            d2d_ctx.SetTarget(&target_bitmap);
            d2d_ctx.SetDpi(dpi as f32, dpi as f32);

            let brush = d2d_ctx
                .CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: 1.0,
                    },
                    None,
                )
                .map_err(|e| format!("CreateSolidColorBrush failed: {e}"))?;

            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| format!("DWriteCreateFactory failed: {e}"))?;

            let ui_font = w!("Segoe UI Variable Text");
            let icon_font = w!("Segoe Fluent Icons");

            let fmt_title = make_text_format(
                &dwrite,
                ui_font,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                15.5,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?;
            let fmt_body = make_text_format(
                &dwrite,
                ui_font,
                DWRITE_FONT_WEIGHT_NORMAL,
                14.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
                true,
            )?;
            let fmt_body_bold = make_text_format(
                &dwrite,
                ui_font,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                14.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?;
            let fmt_small = make_text_format(
                &dwrite,
                ui_font,
                DWRITE_FONT_WEIGHT_NORMAL,
                11.5,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?;
            let fmt_small_center = make_text_format(
                &dwrite,
                ui_font,
                DWRITE_FONT_WEIGHT_NORMAL,
                11.5,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?;
            let fmt_chip = make_text_format(
                &dwrite,
                ui_font,
                DWRITE_FONT_WEIGHT_NORMAL,
                12.0,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?;
            let fmt_icon = make_text_format(
                &dwrite,
                icon_font,
                DWRITE_FONT_WEIGHT_NORMAL,
                13.5,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?;
            let fmt_icon_sm = make_text_format(
                &dwrite,
                icon_font,
                DWRITE_FONT_WEIGHT_NORMAL,
                11.5,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?;
            let fmt_icon_lg = make_text_format(
                &dwrite,
                icon_font,
                DWRITE_FONT_WEIGHT_NORMAL,
                22.0,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?;

            let wic: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("CoCreateInstance WICImagingFactory failed: {e}"))?;

            Ok(Self {
                _d3d_device: d3d_device,
                _d2d_factory: d2d_factory,
                _d2d_device: d2d_device,
                d2d_ctx,
                swap_chain,
                dcomp_device,
                _dcomp_target: dcomp_target,
                _dcomp_visual: dcomp_visual,
                target_bitmap: Some(target_bitmap),
                brush,
                dwrite,
                fmt_title,
                fmt_body,
                fmt_body_bold,
                fmt_small,
                fmt_small_center,
                fmt_chip,
                fmt_icon,
                fmt_icon_sm,
                fmt_icon_lg,
                wic,
                thumbs: Vec::with_capacity(MAX_CACHED_THUMBS),
                width_px,
                height_px,
                dpi,
            })
        }
    }

    pub fn resize(&mut self, width_px: u32, height_px: u32, dpi: u32) -> Result<(), String> {
        let width_px = width_px.max(1);
        let height_px = height_px.max(1);
        let dpi = dpi.max(96);
        if width_px == self.width_px && height_px == self.height_px && dpi == self.dpi {
            return Ok(());
        }

        unsafe {
            self.d2d_ctx.SetTarget(None);
            self.target_bitmap = None;

            self.swap_chain
                .ResizeBuffers(
                    2,
                    width_px,
                    height_px,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )
                .map_err(|e| format!("ResizeBuffers failed: {e}"))?;

            let target = create_target_bitmap(&self.d2d_ctx, &self.swap_chain, dpi)?;
            self.d2d_ctx.SetTarget(&target);
            self.d2d_ctx.SetDpi(dpi as f32, dpi as f32);
            self.target_bitmap = Some(target);
            self.dcomp_device
                .Commit()
                .map_err(|e| format!("DComposition Commit on resize failed: {e}"))?;
        }

        self.width_px = width_px;
        self.height_px = height_px;
        self.dpi = dpi;
        Ok(())
    }

    /// Releases cached GPU thumbnail bitmaps to keep idle memory footprint low.
    pub fn clear_thumbnail_cache(&mut self) {
        self.thumbs.clear();
        self.thumbs.shrink_to_fit();
    }

    /// Release cached thumbnails and hint DXGI to trim GPU driver memory while
    /// the popup is hidden.
    pub fn trim(&mut self) {
        self.clear_thumbnail_cache();
        if let Ok(dxgi3) = self._d3d_device.cast::<IDXGIDevice3>() {
            unsafe {
                dxgi3.Trim();
            }
        }
    }

    pub fn render(&mut self, state: &RenderState, storage_dir: &Path) -> Result<(), String> {
        let p = state.palette;
        let layout = state.layout;

        unsafe {
            self.d2d_ctx.BeginDraw();
            self.d2d_ctx.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));

            // Semi-transparent Fluent Acrylic tint + subtle outer border.
            self.fill_round_rect(layout.window, 8.0, p.window_bg);
            self.stroke_round_rect(layout.window.inset(0.5, 0.5), 8.0, 1.0, p.window_border);

            // Header chrome.
            self.draw_header(state);
            self.draw_search_bar(state);
            self.draw_filter_chips(state);
            self.draw_time_chips(state);

            // Divider line under chrome.
            self.fill_rect(
                RectF::new(0.0, layout.viewport.y - 1.0, layout.window.w, 1.0),
                p.divider,
            );

            // Clipped card list.
            self.d2d_ctx.PushAxisAlignedClip(
                &to_d2d_rect(layout.viewport),
                D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            );

            if state.items.is_empty() {
                self.draw_empty_state(state);
            } else {
                for card in &layout.cards {
                    if !card.is_visible() {
                        continue;
                    }
                    if let Some(item) = state.items.get(card.index) {
                        self.draw_card(card, item, state, storage_dir);
                    }
                }
            }

            self.d2d_ctx.PopAxisAlignedClip();

            // Slim overlay scrollbar.
            if layout.max_scroll > 0.0 && layout.scroll_thumb.is_visible() {
                let thumb_hovered = matches!(
                    state.hovered,
                    HitTarget::ScrollThumb | HitTarget::ScrollTrack
                ) || state.pressed == HitTarget::ScrollThumb;
                let thumb_color = if thumb_hovered {
                    p.scrollbar_thumb_hover
                } else {
                    p.scrollbar_thumb
                };
                self.fill_round_rect(layout.scroll_track, 2.0, p.scrollbar_track);
                self.fill_round_rect(layout.scroll_thumb, 2.0, thumb_color);
            }

            self.d2d_ctx
                .EndDraw(None, None)
                .map_err(|e| format!("EndDraw failed: {e}"))?;

            self.swap_chain
                .Present(1, windows::Win32::Graphics::Dxgi::DXGI_PRESENT(0))
                .ok()
                .map_err(|e| format!("SwapChain Present failed: {e}"))?;
        }

        Ok(())
    }

    fn draw_header(&self, state: &RenderState) {
        let p = state.palette;
        let layout = state.layout;

        // Top centered drag grip capsule (Windows 11 Win+V signature).
        self.fill_round_rect(layout.drag_handle, 2.0, p.text_weak.with_alpha(0.45));

        // Title "剪贴板".
        self.draw_text("剪贴板", &self.fmt_title, layout.title, p.text_primary);

        // "全部清除" button.
        let clear_bg = if state.pressed == HitTarget::ClearAll {
            p.card_pressed_bg
        } else if state.hovered == HitTarget::ClearAll {
            p.action_hover_bg
        } else {
            p.card_bg.with_alpha(0.55)
        };
        self.fill_round_rect(layout.clear_all, 4.0, clear_bg);
        self.stroke_round_rect(layout.clear_all.inset(0.5, 0.5), 4.0, 1.0, p.card_border);
        self.draw_text(
            "全部清除",
            &self.fmt_small_center,
            layout.clear_all,
            p.text_primary,
        );

        // Settings gear icon button.
        if state.hovered == HitTarget::Settings || state.pressed == HitTarget::Settings {
            let bg = if state.pressed == HitTarget::Settings {
                p.card_pressed_bg
            } else {
                p.action_hover_bg
            };
            self.fill_round_rect(layout.settings, 4.0, bg);
        }
        self.draw_text(
            ICON_SETTINGS,
            &self.fmt_icon,
            layout.settings,
            p.text_secondary,
        );
    }

    fn draw_search_bar(&self, state: &RenderState) {
        let p = state.palette;
        let layout = state.layout;
        let box_r = layout.search_box;

        self.fill_round_rect(box_r, 4.0, p.search_bg);
        self.stroke_round_rect(box_r.inset(0.5, 0.5), 4.0, 1.0, p.search_border);

        // Fluent bottom accent underline when focused or active query.
        if state.search_focused || !state.query.is_empty() {
            let underline = RectF::new(box_r.x + 2.0, box_r.bottom() - 2.0, box_r.w - 4.0, 2.0);
            self.fill_round_rect(underline, 1.0, p.search_underline);
        }

        // Magnifier icon on the left.
        let icon_rect = RectF::new(box_r.x + 4.0, box_r.y, 22.0, box_r.h);
        self.draw_text(ICON_SEARCH, &self.fmt_icon_sm, icon_rect, p.text_weak);

        let right_pad = if layout.search_clear.is_some() {
            26.0
        } else {
            8.0
        };
        let text_rect = RectF::new(
            box_r.x + 26.0,
            box_r.y,
            (box_r.w - 26.0 - right_pad).max(10.0),
            box_r.h,
        );

        if state.query.is_empty() {
            self.draw_text(
                "搜索剪贴板历史...",
                &self.fmt_small,
                text_rect,
                p.text_weak,
            );
            if state.search_focused {
                let caret = RectF::new(text_rect.x, box_r.y + 5.0, 1.2, box_r.h - 10.0);
                self.fill_rect(caret, p.accent);
            }
        } else {
            let display = if state.search_focused {
                format!("{}|", state.query)
            } else {
                state.query.to_string()
            };
            self.draw_text(&display, &self.fmt_small, text_rect, p.text_primary);
        }

        if let Some(clear_r) = layout.search_clear {
            if state.hovered == HitTarget::SearchClear {
                self.fill_round_rect(clear_r, 4.0, p.action_hover_bg);
            }
            self.draw_text(ICON_CLOSE, &self.fmt_icon_sm, clear_r, p.text_secondary);
        }
    }

    fn draw_filter_chips(&self, state: &RenderState) {
        let p = state.palette;
        let layout = state.layout;

        for (idx, kind) in FilterKind::ALL.iter().copied().enumerate() {
            let rect = layout.filter_chips[idx];
            let active = state.active_filter == kind;
            let hovered = state.hovered == HitTarget::FilterChip(kind);
            let (bg, fg) = p.filter_chip_colors(active, hovered);

            self.fill_round_rect(rect, 11.0, bg);
            if !active {
                self.stroke_round_rect(rect.inset(0.5, 0.5), 11.0, 1.0, p.card_border);
            }
            self.draw_text(kind.label(), &self.fmt_chip, rect, fg);
        }
    }

    fn draw_time_chips(&self, state: &RenderState) {
        let p = state.palette;
        let layout = state.layout;

        for (idx, tf) in TimeFilter::ALL.iter().copied().enumerate() {
            let rect = layout.time_chips[idx];
            let active = state.time_filter == tf;
            let hovered = state.hovered == HitTarget::TimeChip(tf);
            let (bg, fg) = p.filter_chip_colors(active, hovered);

            self.fill_round_rect(rect, 10.0, bg);
            if !active {
                self.stroke_round_rect(rect.inset(0.5, 0.5), 10.0, 1.0, p.card_border);
            }
            self.draw_text(tf.label(), &self.fmt_small_center, rect, fg);
        }
    }

    fn draw_empty_state(&self, state: &RenderState) {
        let p = state.palette;
        let vp = state.layout.viewport;
        let center_y = vp.y + vp.h * 0.38;

        let icon_r = RectF::new(vp.x, center_y - 34.0, vp.w, 30.0);
        self.draw_text(ICON_CLIPBOARD, &self.fmt_icon_lg, icon_r, p.text_weak);

        let is_unfiltered = state.query.is_empty()
            && state.active_filter == FilterKind::All
            && state.time_filter == TimeFilter::All;
        let title = if is_unfiltered {
            "剪贴板历史为空"
        } else {
            "没有匹配的剪贴板记录"
        };
        let sub = if is_unfiltered {
            "复制文本、图片、文件或链接后将自动保留 7 天"
        } else if state.time_filter != TimeFilter::All {
            "当前时间范围内暂无记录，可切换上方时间筛选"
        } else {
            "试试切换筛选或清空搜索关键词"
        };

        self.draw_text(
            title,
            &self.fmt_small_center,
            RectF::new(vp.x + 16.0, center_y + 2.0, vp.w - 32.0, 20.0),
            p.text_secondary,
        );
        self.draw_text(
            sub,
            &self.fmt_small_center,
            RectF::new(vp.x + 16.0, center_y + 24.0, vp.w - 32.0, 20.0),
            p.text_weak,
        );
    }

    fn draw_card(
        &mut self,
        card: &CardLayout,
        item: &ClipboardItem,
        state: &RenderState,
        storage_dir: &Path,
    ) {
        let p = state.palette;
        let idx = card.index;
        let is_selected = state.selected == Some(idx);
        let is_card_hovered = matches!(
            state.hovered,
            HitTarget::CardBody(i)
                | HitTarget::CardPin(i)
                | HitTarget::CardOpenUrl(i)
                | HitTarget::CardRevealFile(i)
                | HitTarget::CardDelete(i)
                if i == idx
        );
        let is_card_pressed = state.pressed == HitTarget::CardBody(idx);

        let visual_state = if is_card_pressed {
            CardVisualState::Pressed
        } else if is_selected {
            CardVisualState::Selected
        } else if is_card_hovered {
            CardVisualState::Hover
        } else {
            CardVisualState::Default
        };

        let (bg, border) = p.card_colors(visual_state);
        self.fill_round_rect(card.full_rect, 8.0, bg);
        self.stroke_round_rect(card.full_rect.inset(0.5, 0.5), 8.0, 1.0, border);

        // Windows 11 left vertical accent indicator pill on selected card.
        if is_selected {
            let bar = RectF::new(
                card.full_rect.x + 1.5,
                card.full_rect.y + 12.0,
                3.0,
                (card.full_rect.h - 24.0).max(12.0),
            );
            self.fill_round_rect(bar, 1.5, p.focus_ring);
        }

        // Card content by kind.
        match item.kind {
            ItemKind::Text => self.draw_text_card(card, item, state),
            ItemKind::Image => self.draw_image_card(card, item, storage_dir, state),
            ItemKind::Files => self.draw_files_card(card, item, state),
        }

        // Footer (source app + relative time + pin label).
        let footer_text = build_footer_text(item, state.now_ts);
        self.draw_text(
            &footer_text,
            &self.fmt_small,
            card.paint.footer_rect,
            p.text_weak,
        );

        // Right-side action buttons (always shown when hovered/selected/pinned, subtle otherwise).
        let show_actions = is_card_hovered || is_selected || item.pinned;

        // Pin button (bottom-right, Windows 11 Win+V style).
        if show_actions {
            let pin_hovered = state.hovered == HitTarget::CardPin(idx);
            if pin_hovered {
                self.fill_round_rect(card.paint.pin_rect, 4.0, p.action_hover_bg);
            }
            let (pin_glyph, pin_color) = if item.pinned {
                (ICON_PINNED, p.accent)
            } else {
                (ICON_UNPINNED, p.text_secondary)
            };
            self.draw_text(pin_glyph, &self.fmt_icon, card.paint.pin_rect, pin_color);
        }

        // Direct open URL / Reveal File button.
        if let Some(open_r) = card.paint.open_url_rect {
            if is_card_hovered || is_selected {
                if state.hovered == HitTarget::CardOpenUrl(idx) {
                    self.fill_round_rect(open_r, 4.0, p.link_pill_hover_bg);
                }
                self.draw_text(ICON_OPEN_LINK, &self.fmt_icon_sm, open_r, p.link_pill_text);
            }
        } else if let Some(rev_r) = card.paint.reveal_file_rect {
            if is_card_hovered || is_selected {
                if state.hovered == HitTarget::CardRevealFile(idx) {
                    self.fill_round_rect(rev_r, 4.0, p.action_hover_bg);
                }
                self.draw_text(
                    ICON_OPEN_FOLDER,
                    &self.fmt_icon_sm,
                    rev_r,
                    p.text_secondary,
                );
            }
        }

        // Delete button (top-right).
        if is_card_hovered || is_selected {
            let del_hovered = state.hovered == HitTarget::CardDelete(idx);
            if del_hovered {
                self.fill_round_rect(card.paint.delete_rect, 4.0, p.danger_hover_bg);
            }
            let del_color = if del_hovered {
                p.danger_text
            } else {
                p.text_secondary
            };
            self.draw_text(
                ICON_DELETE,
                &self.fmt_icon_sm,
                card.paint.delete_rect,
                del_color,
            );
        }
    }

    fn draw_text_card(&self, card: &CardLayout, item: &ClipboardItem, state: &RenderState) {
        let p = state.palette;
        if let Some(preview_r) = card.paint.preview_rect {
            let text = if item.text_preview.is_empty() {
                item.full_text.as_str()
            } else {
                item.text_preview.as_str()
            };
            self.draw_text(text, &self.fmt_body, preview_r, p.text_primary);
        }

        if let (Some(pill_r), Some(first_url)) = (card.paint.link_pill_rect, item.urls.first()) {
            let hovered = state.hovered == HitTarget::CardOpenUrl(card.index);
            let bg = if hovered {
                p.link_pill_hover_bg
            } else {
                p.link_pill_bg
            };
            self.fill_round_rect(pill_r, 4.0, bg);

            let icon_r = RectF::new(pill_r.x + 4.0, pill_r.y, 16.0, pill_r.h);
            self.draw_text(ICON_OPEN_LINK, &self.fmt_icon_sm, icon_r, p.link_pill_text);

            let label = format_url_pill(first_url, item.urls.len());
            let text_r = RectF::new(
                pill_r.x + 21.0,
                pill_r.y,
                (pill_r.w - 27.0).max(10.0),
                pill_r.h,
            );
            self.draw_text(&label, &self.fmt_small, text_r, p.link_pill_text);
        }
    }

    fn draw_image_card(
        &mut self,
        card: &CardLayout,
        item: &ClipboardItem,
        storage_dir: &Path,
        state: &RenderState,
    ) {
        let p = state.palette;
        if let Some(thumb_r) = card.paint.thumbnail_rect {
            // Subtle backdrop frame behind thumbnail.
            let frame_bg = if p.is_dark {
                Rgba::new(0, 0, 0, 0.28)
            } else {
                Rgba::new(0, 0, 0, 0.05)
            };
            self.fill_round_rect(thumb_r, 4.0, frame_bg);

            if let Some(rel) = item.image_path.as_deref() {
                let abs = storage_dir.join(rel);
                if let Some((bmp, bw, bh)) = self.get_or_load_thumbnail(rel, &abs) {
                    let dst = fit_aspect_rect(thumb_r.inset(2.0, 2.0), bw, bh);
                    unsafe {
                        ID2D1RenderTarget::DrawBitmap(
                            &self.d2d_ctx,
                            &bmp,
                            Some(&to_d2d_rect(dst)),
                            1.0,
                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            None,
                        );
                    }
                } else {
                    self.draw_text(
                        "图片加载失败",
                        &self.fmt_small_center,
                        thumb_r,
                        p.text_weak,
                    );
                }
            }
        }

        if let Some(badge_r) = card.paint.resolution_badge_rect {
            if item.image_width > 0 && item.image_height > 0 {
                let label = format!("{}×{}", item.image_width, item.image_height);
                self.fill_round_rect(badge_r, 3.0, p.badge_bg);
                self.draw_text(&label, &self.fmt_small_center, badge_r, p.badge_text);
            }
        }
    }

    fn draw_files_card(&self, card: &CardLayout, item: &ClipboardItem, state: &RenderState) {
        let p = state.palette;
        let first_path = item.file_paths.first().map(|s| s.as_str()).unwrap_or("");
        let is_dir = looks_like_directory(first_path);

        if let Some(icon_r) = card.paint.file_icon_rect {
            self.fill_round_rect(icon_r, 6.0, p.link_pill_bg);
            let glyph = if is_dir { ICON_FOLDER } else { ICON_FILE };
            self.draw_text(glyph, &self.fmt_icon, icon_r, p.accent);
        }

        if let Some(name_r) = card.paint.file_name_rect {
            let name = Path::new(first_path)
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(first_path);
            self.draw_text(name, &self.fmt_body_bold, name_r, p.text_primary);
        }

        if let Some(meta_r) = card.paint.file_meta_rect {
            let parent = Path::new(first_path)
                .parent()
                .and_then(|d| d.to_str())
                .unwrap_or("");
            let count = item.file_paths.len();
            let meta = if count > 1 {
                format!("共 {count} 个项目 · {parent}")
            } else {
                parent.to_string()
            };
            self.draw_text(&meta, &self.fmt_small, meta_r, p.text_secondary);
        }

        if let Some(pill_r) = card.paint.reveal_pill_rect {
            let hovered = state.hovered == HitTarget::CardRevealFile(card.index);
            let bg = if hovered {
                p.link_pill_hover_bg
            } else {
                p.link_pill_bg
            };
            self.fill_round_rect(pill_r, 4.0, bg);
            let icon_r = RectF::new(pill_r.x + 4.0, pill_r.y, 16.0, pill_r.h);
            self.draw_text(
                ICON_OPEN_FOLDER,
                &self.fmt_icon_sm,
                icon_r,
                p.link_pill_text,
            );
            let text_r = RectF::new(
                pill_r.x + 21.0,
                pill_r.y,
                (pill_r.w - 25.0).max(10.0),
                pill_r.h,
            );
            self.draw_text("打开所在目录", &self.fmt_small, text_r, p.link_pill_text);
        }
    }

    fn get_or_load_thumbnail(
        &mut self,
        key: &str,
        abs_path: &Path,
    ) -> Option<(ID2D1Bitmap, f32, f32)> {
        if let Some(pos) = self.thumbs.iter().position(|t| t.key == key) {
            let entry = self.thumbs.remove(pos);
            let res = (entry.bitmap.clone(), entry.width, entry.height);
            self.thumbs.push(entry);
            return Some(res);
        }

        let (bmp, w, h) = self.load_wic_bitmap(abs_path)?;
        if self.thumbs.len() >= MAX_CACHED_THUMBS {
            self.thumbs.remove(0);
        }
        self.thumbs.push(CachedThumb {
            key: key.to_string(),
            bitmap: bmp.clone(),
            width: w,
            height: h,
        });
        Some((bmp, w, h))
    }

    fn load_wic_bitmap(&self, path: &Path) -> Option<(ID2D1Bitmap, f32, f32)> {
        let wide = wide_os_null(path);
        unsafe {
            let decoder = self
                .wic
                .CreateDecoderFromFilename(
                    PCWSTR(wide.as_ptr()),
                    None,
                    GENERIC_READ,
                    WICDecodeMetadataCacheOnDemand,
                )
                .ok()?;
            let frame = decoder.GetFrame(0).ok()?;
            let mut orig_w = 0u32;
            let mut orig_h = 0u32;
            frame.GetSize(&mut orig_w, &mut orig_h).ok()?;
            if orig_w == 0 || orig_h == 0 {
                return None;
            }

            let scale = (THUMB_MAX_W as f32 / orig_w as f32)
                .min(THUMB_MAX_H as f32 / orig_h as f32)
                .min(1.0);
            let dst_w = ((orig_w as f32 * scale).round() as u32).max(1);
            let dst_h = ((orig_h as f32 * scale).round() as u32).max(1);

            let converter = self.wic.CreateFormatConverter().ok()?;
            if dst_w < orig_w || dst_h < orig_h {
                let scaler = self.wic.CreateBitmapScaler().ok()?;
                scaler
                    .Initialize(&frame, dst_w, dst_h, WICBitmapInterpolationModeFant)
                    .ok()?;
                converter
                    .Initialize(
                        &scaler,
                        &GUID_WICPixelFormat32bppPBGRA,
                        WICBitmapDitherTypeNone,
                        None,
                        0.0,
                        WICBitmapPaletteTypeCustom,
                    )
                    .ok()?;
            } else {
                converter
                    .Initialize(
                        &frame,
                        &GUID_WICPixelFormat32bppPBGRA,
                        WICBitmapDitherTypeNone,
                        None,
                        0.0,
                        WICBitmapPaletteTypeCustom,
                    )
                    .ok()?;
            }

            let bmp = self
                .d2d_ctx
                .CreateBitmapFromWicBitmap(&converter, None)
                .ok()?;
            Some((bmp.into(), dst_w as f32, dst_h as f32))
        }
    }

    fn set_color(&self, c: Rgba) {
        unsafe {
            self.brush.SetColor(&to_d2d_color(c));
        }
    }

    fn fill_rect(&self, r: RectF, c: Rgba) {
        if c.a <= 0.0 || !r.is_visible() {
            return;
        }
        self.set_color(c);
        unsafe {
            self.d2d_ctx.FillRectangle(&to_d2d_rect(r), &self.brush);
        }
    }

    fn fill_round_rect(&self, r: RectF, radius: f32, c: Rgba) {
        if c.a <= 0.0 || !r.is_visible() {
            return;
        }
        self.set_color(c);
        let rr = D2D1_ROUNDED_RECT {
            rect: to_d2d_rect(r),
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.d2d_ctx.FillRoundedRectangle(&rr, &self.brush);
        }
    }

    fn stroke_round_rect(&self, r: RectF, radius: f32, width: f32, c: Rgba) {
        if c.a <= 0.0 || !r.is_visible() {
            return;
        }
        self.set_color(c);
        let rr = D2D1_ROUNDED_RECT {
            rect: to_d2d_rect(r),
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.d2d_ctx
                .DrawRoundedRectangle(&rr, &self.brush, width, None);
        }
    }

    fn draw_text(&self, text: &str, format: &IDWriteTextFormat, rect: RectF, c: Rgba) {
        if text.is_empty() || !rect.is_visible() || c.a <= 0.0 {
            return;
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let Ok(layout): windows::core::Result<IDWriteTextLayout> =
                self.dwrite
                    .CreateTextLayout(&wide, format, rect.w.max(1.0), rect.h.max(1.0))
            else {
                return;
            };
            self.set_color(c);
            self.d2d_ctx.DrawTextLayout(
                D2D_POINT_2F {
                    x: rect.x,
                    y: rect.y,
                },
                &layout,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            );
        }
    }
}

unsafe fn create_d3d11_device() -> Result<ID3D11Device, String> {
    let mut device: Option<ID3D11Device> = None;
    let hr = D3D11CreateDevice(
        None,
        D3D_DRIVER_TYPE_HARDWARE,
        None,
        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        None,
        D3D11_SDK_VERSION,
        Some(&mut device),
        None,
        None,
    );
    if hr.is_ok() {
        if let Some(dev) = device {
            return Ok(dev);
        }
    }

    // Fallback to WARP software adapter (e.g. RDP / headless GPU).
    let mut warp_device: Option<ID3D11Device> = None;
    D3D11CreateDevice(
        None,
        D3D_DRIVER_TYPE_WARP,
        None,
        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        None,
        D3D11_SDK_VERSION,
        Some(&mut warp_device),
        None,
        None,
    )
    .map_err(|e| format!("D3D11CreateDevice (HARDWARE & WARP) failed: {e}"))?;
    warp_device.ok_or_else(|| "D3D11CreateDevice returned null device".to_string())
}

unsafe fn create_target_bitmap(
    d2d_ctx: &ID2D1DeviceContext,
    swap_chain: &IDXGISwapChain1,
    dpi: u32,
) -> Result<ID2D1Bitmap1, String> {
    let surface: IDXGISurface = swap_chain
        .GetBuffer(0)
        .map_err(|e| format!("SwapChain GetBuffer(0) failed: {e}"))?;
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: dpi as f32,
        dpiY: dpi as f32,
        bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
        colorContext: ManuallyDrop::new(None),
    };
    d2d_ctx
        .CreateBitmapFromDxgiSurface(&surface, Some(&props))
        .map_err(|e| format!("CreateBitmapFromDxgiSurface failed: {e}"))
}

unsafe fn make_text_format(
    dwrite: &IDWriteFactory,
    family: PCWSTR,
    weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
    size: f32,
    h_align: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
    v_align: windows::Win32::Graphics::DirectWrite::DWRITE_PARAGRAPH_ALIGNMENT,
    wrap: bool,
) -> Result<IDWriteTextFormat, String> {
    let fmt = dwrite
        .CreateTextFormat(
            family,
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("zh-CN"),
        )
        .map_err(|e| format!("CreateTextFormat failed: {e}"))?;

    let _ = fmt.SetTextAlignment(h_align);
    let _ = fmt.SetParagraphAlignment(v_align);
    let _ = fmt.SetWordWrapping(if wrap {
        DWRITE_WORD_WRAPPING_WRAP
    } else {
        DWRITE_WORD_WRAPPING_NO_WRAP
    });

    if let Ok(ellipsis) = dwrite.CreateEllipsisTrimmingSign(&fmt) {
        let trimming = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            delimiter: 0,
            delimiterCount: 0,
        };
        let _ = fmt.SetTrimming(&trimming, Some(&ellipsis));
    }

    Ok(fmt)
}

fn to_d2d_rect(r: RectF) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.x,
        top: r.y,
        right: r.right(),
        bottom: r.bottom(),
    }
}

fn to_d2d_color(c: Rgba) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.r as f32 / 255.0,
        g: c.g as f32 / 255.0,
        b: c.b as f32 / 255.0,
        a: c.a,
    }
}

fn fit_aspect_rect(bounds: RectF, img_w: f32, img_h: f32) -> RectF {
    if img_w <= 0.0 || img_h <= 0.0 || bounds.w <= 0.0 || bounds.h <= 0.0 {
        return bounds;
    }
    let scale = (bounds.w / img_w).min(bounds.h / img_h);
    let w = img_w * scale;
    let h = img_h * scale;
    RectF::new(
        bounds.x + (bounds.w - w) * 0.5,
        bounds.y + (bounds.h - h) * 0.5,
        w,
        h,
    )
}

fn format_url_pill(url: &str, total: usize) -> String {
    let trimmed = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    if total > 1 {
        format!("{trimmed} (+{})", total - 1)
    } else {
        trimmed.to_string()
    }
}

/// Pure path heuristic so painting never blocks on disk/SMB metadata syscalls.
fn looks_like_directory(path: &str) -> bool {
    if path.ends_with('\\') || path.ends_with('/') {
        return true;
    }
    let name = Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if name.is_empty() {
        return true;
    }
    !name.contains('.')
}

fn build_footer_text(item: &ClipboardItem, now_ts: i64) -> String {
    let rel = format_relative_time(item.updated_at, now_ts);
    let mut parts: Vec<String> = Vec::with_capacity(3);
    if let Some(app) = item.source_app.as_deref().filter(|s| !s.is_empty()) {
        let short = app.strip_suffix(".exe").or_else(|| app.strip_suffix(".EXE")).unwrap_or(app);
        parts.push(short.to_string());
    }
    parts.push(rel);
    if item.pinned {
        parts.push("已置顶".to_string());
    }
    parts.join(" · ")
}
