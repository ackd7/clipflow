//! Win32 native popup window, message loop, clipboard listener, Win+V hotkey
//! orchestration, system tray handling, and keyboard/mouse interaction.

use std::cell::RefCell;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_TRANSIENTWINDOW,
    DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, GetClipboardSequenceNumber, RemoveClipboardFormatListener,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, RegisterHotKey, ReleaseCapture, SetCapture, TrackMouseEvent, UnregisterHotKey,
    MOD_NOREPEAT, MOD_WIN, TME_LEAVE, TRACKMOUSEEVENT, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN,
    VK_ESCAPE, VK_F, VK_P, VK_RETURN, VK_UP, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetForegroundWindow, GetMessageW, IsWindow, LoadCursorW,
    MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW,
    SendMessageW, SetCursor, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    TrackPopupMenu, TranslateMessage, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, GWLP_USERDATA, HMENU,
    HTCAPTION, HWND_TOPMOST, IDC_ARROW, IDC_HAND, IDC_IBEAM, IDYES, MB_ICONINFORMATION,
    MB_ICONQUESTION, MB_YESNO, MF_SEPARATOR, MF_STRING, MSG, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOZORDER, SW_HIDE, SW_SHOW, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    WA_INACTIVE, WM_ACTIVATE, WM_CANCELMODE, WM_CHAR, WM_CLIPBOARDUPDATE, WM_DESTROY,
    WM_DPICHANGED, WM_DWMCOLORIZATIONCOLORCHANGED, WM_ENDSESSION, WM_ERASEBKGND, WM_HOTKEY,
    WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCLBUTTONDOWN,
    WM_NULL, WM_PAINT, WM_QUERYENDSESSION, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_SIZE, WNDCLASSEXW,
    WS_CLIPCHILDREN, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::clipboard::{self, CapturedClipboard};
use crate::hotkey::{self, WM_APP_TOGGLE_POPUP};
use crate::model::{ClipboardItem, ItemKind};
use crate::paste;
use crate::storage::Storage;
use crate::ui::layout::{
    compute_layout, ensure_visible, CardInput, HitTarget, LayoutState, WINDOW_HEIGHT, WINDOW_WIDTH,
};
use crate::ui::renderer::{RenderState, Renderer};
use crate::ui::theme::{dip_to_px_i32, px_to_dip, FilterKind, Palette, TimeFilter};
use crate::ui::tray::{load_embedded_icon, TrayAction, TrayIcon, WM_APP_TRAY};
use crate::win_util::{
    self, compute_popup_position, wide_null, ThemeInfo, MAIN_WINDOW_CLASS, WM_APP_WAKE_EXISTING,
};

const MAX_LIST_ITEMS: usize = 200;
const HOTKEY_ID_WIN_V: i32 = 1;
const TOGGLE_DEBOUNCE_MS: u64 = 120;
const PRUNE_INTERVAL_MS: u64 = 10 * 60 * 1_000;

const CARD_CMD_PASTE: usize = 1001;
const CARD_CMD_OPEN_URL_BASE: usize = 1100;
const CARD_CMD_OPEN_FILE: usize = 1201;
const CARD_CMD_REVEAL_FILE: usize = 1202;
const CARD_CMD_TOGGLE_PIN: usize = 1301;
const CARD_CMD_DELETE: usize = 1302;

struct AppState {
    hwnd: HWND,
    storage: Storage,
    renderer: Option<Renderer>,
    tray: Option<TrayIcon>,

    dpi: u32,
    theme: ThemeInfo,
    palette: Palette,

    items: Vec<ClipboardItem>,
    layout: LayoutState,
    active_filter: FilterKind,
    time_filter: TimeFilter,
    query: String,
    search_focused: bool,
    selected: Option<usize>,
    hovered: HitTarget,
    pressed: HitTarget,
    tracking_mouse: bool,

    dragging_scroll: bool,
    scroll_drag_offset_y: f32,

    prev_foreground: HWND,
    in_menu: bool,
    visible: bool,
    kernel_hotkey_registered: bool,
    wm_taskbar_created: u32,
    last_toggle_tick: u64,
    last_prune_tick: u64,
}

impl AppState {
    fn maybe_prune_expired(&mut self) {
        let now = unsafe { GetTickCount64() };
        if self.last_prune_tick == 0 || now.saturating_sub(self.last_prune_tick) >= PRUNE_INTERVAL_MS
        {
            self.last_prune_tick = now;
            let _ = self.storage.prune_expired();
        }
    }

    fn reload_items(&mut self) {
        let (kind_filter, links_only) = match self.active_filter {
            FilterKind::All => (None, false),
            FilterKind::Text => (Some(ItemKind::Text), false),
            FilterKind::Image => (Some(ItemKind::Image), false),
            FilterKind::Files => (Some(ItemKind::Files), false),
            FilterKind::Links => (None, true),
        };
        let now_ms = unix_now();
        let today_start_ms = win_util::local_today_start_ms(now_ms);
        let time_bounds = self.time_filter.bounds_ms(now_ms, today_start_ms);
        self.items = self
            .storage
            .list_items_with_filters(
                &self.query,
                kind_filter,
                links_only,
                time_bounds,
                MAX_LIST_ITEMS,
            )
            .unwrap_or_default();

        if self.items.is_empty() {
            self.selected = None;
        } else {
            let max_idx = self.items.len() - 1;
            self.selected = Some(self.selected.unwrap_or(0).min(max_idx));
        }

        self.recompute_layout();
    }

    fn recompute_layout(&mut self) {
        let inputs: Vec<CardInput> = self.items.iter().map(CardInput::from_item).collect();
        let seed = LayoutState {
            filter: self.active_filter,
            query: self.query.clone(),
            scroll_offset: self.layout.scroll_offset,
            selected: self.selected,
            hover: if self.hovered == HitTarget::None {
                None
            } else {
                Some(self.hovered)
            },
            ..LayoutState::default()
        };
        self.layout = compute_layout(&inputs, &seed);
    }

    fn refresh_theme(&mut self) {
        if let Ok(info) = ThemeInfo::load() {
            self.theme = info;
            self.palette = Palette::from_theme(&self.theme);
            apply_dwm_style(self.hwnd, self.theme.is_dark);
        }
    }

    fn ensure_renderer(&mut self, w_px: u32, h_px: u32, dpi: u32) {
        if let Some(r) = self.renderer.as_mut() {
            let _ = r.resize(w_px, h_px, dpi);
        } else if let Ok(r) = Renderer::new(self.hwnd, w_px, h_px, dpi) {
            self.renderer = Some(r);
        }
    }

    fn paint_now(&mut self) {
        if !self.visible {
            return;
        }
        let Some(renderer) = self.renderer.as_mut() else {
            return;
        };
        let state = RenderState {
            palette: &self.palette,
            layout: &self.layout,
            items: &self.items,
            selected: self.selected,
            hovered: self.hovered,
            pressed: self.pressed,
            active_filter: self.active_filter,
            time_filter: self.time_filter,
            query: &self.query,
            search_focused: self.search_focused,
            now_ts: unix_now(),
        };
        let _ = renderer.render(&state, self.storage.dir());
    }

    fn show_popup(&mut self) {
        unsafe {
            let fg = GetForegroundWindow();
            if !fg.0.is_null() && fg != self.hwnd {
                self.prev_foreground = fg;
            }
        }

        self.refresh_theme();
        self.maybe_prune_expired();
        self.query.clear();
        self.active_filter = FilterKind::All;
        self.time_filter = TimeFilter::All;
        self.layout.scroll_offset = 0.0;
        self.selected = Some(0);
        self.hovered = HitTarget::None;
        self.pressed = HitTarget::None;
        self.search_focused = false;
        self.reload_items();

        let dpi = current_dpi(self.hwnd);
        let w_px = dip_to_px_i32(WINDOW_WIDTH, dpi);
        let h_px = dip_to_px_i32(WINDOW_HEIGHT, dpi);
        let (x, y) = compute_popup_position(w_px, h_px);
        unsafe {
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, w_px, h_px, SWP_NOACTIVATE);
        }
        // Re-check DPI after moving in case the target monitor has a different scale.
        let actual_dpi = current_dpi(self.hwnd);
        self.dpi = actual_dpi;
        let final_w = dip_to_px_i32(WINDOW_WIDTH, actual_dpi);
        let final_h = dip_to_px_i32(WINDOW_HEIGHT, actual_dpi);
        if actual_dpi != dpi {
            let (fx, fy) = compute_popup_position(final_w, final_h);
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    fx,
                    fy,
                    final_w,
                    final_h,
                    SWP_NOACTIVATE,
                );
            }
        }
        self.ensure_renderer(final_w as u32, final_h as u32, actual_dpi);
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd);
        }
        self.visible = true;
        self.paint_now();
    }

    fn hide_popup(&mut self) {
        if !self.visible {
            return;
        }
        self.visible = false;
        self.hovered = HitTarget::None;
        self.pressed = HitTarget::None;
        if self.dragging_scroll {
            self.dragging_scroll = false;
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        // Release GPU thumbnails, trim DXGI memory, and trim working set.
        if let Some(r) = self.renderer.as_mut() {
            r.trim();
        }
        unsafe {
            let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        }
    }

    fn toggle_popup(&mut self) {
        let now = unsafe { GetTickCount64() };
        if now.saturating_sub(self.last_toggle_tick) < TOGGLE_DEBOUNCE_MS {
            return;
        }
        self.last_toggle_tick = now;

        if self.visible {
            self.hide_popup();
        } else {
            self.show_popup();
        }
    }

    /// Try claiming kernel-level `Win+V` via `RegisterHotKey` (works even over
    /// elevated/Administrator windows). Falls back to the dedicated-thread
    /// `WH_KEYBOARD_LL` hook if Explorer still owns `Win+V`.
    fn setup_win_v_binding(&mut self) {
        if self.kernel_hotkey_registered {
            return;
        }
        let ok = unsafe {
            RegisterHotKey(
                self.hwnd,
                HOTKEY_ID_WIN_V,
                MOD_WIN | MOD_NOREPEAT,
                u32::from(VK_V.0),
            )
            .is_ok()
        };
        if ok {
            self.kernel_hotkey_registered = true;
            // Kernel hotkey claimed exclusively: remove LL hook to avoid double-fire.
            let _ = hotkey::uninstall_hotkey_hook();
        } else {
            // System Explorer still owns Win+V; use our dedicated-thread LL hook.
            let _ = hotkey::install_hotkey_hook(self.hwnd);
        }
    }

    fn handle_clipboard_update(&mut self) {
        let seq = unsafe { GetClipboardSequenceNumber() };
        if clipboard::should_ignore_clipboard_sequence(seq) {
            return;
        }

        let captured = match clipboard::read_clipboard() {
            Ok(Some(c)) => c,
            _ => return,
        };
        let source = clipboard::get_clipboard_source_app();
        let src_ref = source.as_deref();

        let saved = match captured {
            CapturedClipboard::Text(text) => {
                if text.trim().is_empty() {
                    return;
                }
                self.storage.upsert_text_with_source(&text, src_ref)
            }
            CapturedClipboard::Image {
                png_bytes,
                width,
                height,
            } => self
                .storage
                .upsert_image_with_source(&png_bytes, width, height, src_ref),
            CapturedClipboard::Files(paths) => {
                if paths.is_empty() {
                    return;
                }
                self.storage.upsert_files_with_source(&paths, src_ref)
            }
        };

        if saved.is_ok() && self.visible {
            self.reload_items();
            self.paint_now();
        }
    }

    fn paste_item_at(&mut self, idx: usize) {
        let Some(item) = self.items.get(idx).cloned() else {
            return;
        };

        let write_result = match item.kind {
            ItemKind::Text => clipboard::write_text(&item.full_text),
            ItemKind::Image => match self.storage.load_image_png(item.id) {
                Ok(png) => clipboard::write_image(&png),
                Err(e) => Err(e.to_string()),
            },
            ItemKind::Files => clipboard::write_files(&item.file_paths),
        };

        if write_result.is_err() {
            return;
        }

        let target = self.prev_foreground;
        self.hide_popup();

        unsafe {
            if !target.0.is_null() && IsWindow(target).as_bool() {
                paste::trigger_paste(target);
            }
        }
    }

    fn open_url_at(&mut self, idx: usize, url_index: usize) {
        let Some(item) = self.items.get(idx) else {
            return;
        };
        let Some(url) = item.urls.get(url_index).cloned() else {
            return;
        };
        self.hide_popup();
        let _ = win_util::open_url(&url);
    }

    fn reveal_file_at(&mut self, idx: usize) {
        let Some(item) = self.items.get(idx) else {
            return;
        };
        let Some(path) = item.file_paths.first().cloned() else {
            return;
        };
        self.hide_popup();
        let _ = win_util::reveal_in_explorer(&path);
    }

    fn open_file_at(&mut self, idx: usize) {
        let Some(item) = self.items.get(idx) else {
            return;
        };
        let Some(path) = item.file_paths.first().cloned() else {
            return;
        };
        self.hide_popup();
        let _ = win_util::open_file(&path);
    }

    fn toggle_pin_at(&mut self, idx: usize) {
        if let Some(item) = self.items.get(idx) {
            let id = item.id;
            if self.storage.toggle_pin(id).is_ok() {
                self.reload_items();
                self.paint_now();
            }
        }
    }

    fn delete_item_at(&mut self, idx: usize) {
        if let Some(item) = self.items.get(idx) {
            let id = item.id;
            if self.storage.delete_item(id).is_ok() {
                self.reload_items();
                self.paint_now();
            }
        }
    }

    fn clear_unpinned(&mut self) {
        if self.storage.clear_unpinned().is_ok() {
            self.layout.scroll_offset = 0.0;
            self.reload_items();
            self.paint_now();
        }
    }

    fn handle_tray_action(&mut self, action: TrayAction) {
        match action {
            TrayAction::ToggleAutostart => {
                let _ = win_util::toggle_autostart();
            }
            TrayAction::ToggleReplaceSystemWinV => {
                let currently_disabled = win_util::is_system_win_v_disabled().unwrap_or(false);
                let target_disabled = !currently_disabled;
                if win_util::set_system_win_v_disabled(target_disabled).is_ok() {
                    self.in_menu = true;
                    let (msg, icon) = if target_disabled {
                        (
                            "已设置彻底禁用系统原版 Win+V 剪贴板。\n\n是否立即重启 Windows 资源管理器（任务栏会闪烁约 1 秒）使其立即生效？\n选择「否」则在下次重启/重新登录电脑后生效。",
                            MB_YESNO | MB_ICONQUESTION,
                        )
                    } else {
                        (
                            "已恢复系统原版 Win+V 剪贴板设置。\n\n是否立即重启 Windows 资源管理器使其立即生效？",
                            MB_YESNO | MB_ICONINFORMATION,
                        )
                    };
                    let msg_w = wide_null(msg);
                    let title_w = wide_null("ClipFlow");
                    let answer = unsafe {
                        MessageBoxW(
                            self.hwnd,
                            PCWSTR(msg_w.as_ptr()),
                            PCWSTR(title_w.as_ptr()),
                            icon,
                        )
                    };
                    self.in_menu = false;
                    if !target_disabled && self.kernel_hotkey_registered {
                        unsafe {
                            let _ = UnregisterHotKey(self.hwnd, HOTKEY_ID_WIN_V);
                        }
                        self.kernel_hotkey_registered = false;
                        let _ = hotkey::install_hotkey_hook(self.hwnd);
                    }
                    if answer == IDYES {
                        self.hide_popup();
                        win_util::restart_explorer();
                    }
                }
            }
            TrayAction::OpenHistoryDir => {
                let _ = win_util::open_path(self.storage.dir());
            }
            TrayAction::ClearUnpinned => self.clear_unpinned(),
            TrayAction::Exit => unsafe {
                let _ = DestroyWindow(self.hwnd);
            },
            TrayAction::None => {}
        }
    }

    fn show_settings_menu(&mut self) {
        let autostart = win_util::is_autostart_enabled().unwrap_or(false);
        let replaced = win_util::is_system_win_v_disabled().unwrap_or(false);
        self.in_menu = true;
        let action = if let Some(tray) = self.tray.as_ref() {
            tray.show_menu(autostart, replaced)
        } else {
            TrayAction::None
        };
        self.in_menu = false;
        self.handle_tray_action(action);
    }

    fn show_card_context_menu(&mut self, idx: usize) {
        let Some(item) = self.items.get(idx).cloned() else {
            return;
        };

        self.in_menu = true;
        let cmd = unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                self.in_menu = false;
                return;
            };
            append_menu_item(menu, CARD_CMD_PASTE, "粘贴到目标窗口 (Enter)");

            if !item.urls.is_empty() {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                for (u_idx, url) in item.urls.iter().take(5).enumerate() {
                    let short: String = url.chars().take(42).collect();
                    let label = if url.chars().count() > 42 {
                        format!("打开链接：{short}...")
                    } else {
                        format!("打开链接：{short}")
                    };
                    append_menu_item(menu, CARD_CMD_OPEN_URL_BASE + u_idx, &label);
                }
            }

            if item.kind == ItemKind::Files && !item.file_paths.is_empty() {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                append_menu_item(menu, CARD_CMD_OPEN_FILE, "直接打开文件");
                append_menu_item(menu, CARD_CMD_REVEAL_FILE, "在资源管理器中显示");
            }

            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            append_menu_item(
                menu,
                CARD_CMD_TOGGLE_PIN,
                if item.pinned { "取消置顶" } else { "置顶此项" },
            );
            append_menu_item(menu, CARD_CMD_DELETE, "删除此项");

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(self.hwnd);
            let res = TrackPopupMenu(
                menu,
                TPM_LEFTALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                pt.x,
                pt.y,
                0,
                self.hwnd,
                None,
            );
            let _ = PostMessageW(self.hwnd, WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            res.0 as usize
        };
        self.in_menu = false;

        match cmd {
            CARD_CMD_PASTE => self.paste_item_at(idx),
            CARD_CMD_OPEN_FILE => self.open_file_at(idx),
            CARD_CMD_REVEAL_FILE => self.reveal_file_at(idx),
            CARD_CMD_TOGGLE_PIN => self.toggle_pin_at(idx),
            CARD_CMD_DELETE => self.delete_item_at(idx),
            c if c >= CARD_CMD_OPEN_URL_BASE && c < CARD_CMD_OPEN_URL_BASE + 10 => {
                self.open_url_at(idx, c - CARD_CMD_OPEN_URL_BASE);
            }
            _ => {}
        }
    }

    fn scroll_to_thumb_y(&mut self, dip_y: f32) {
        if self.layout.max_scroll <= 0.0 {
            return;
        }
        let track = self.layout.scroll_track;
        let thumb_h = self.layout.scroll_thumb.h;
        let usable = (track.h - thumb_h).max(1.0);
        let rel = ((dip_y - self.scroll_drag_offset_y - track.y) / usable).clamp(0.0, 1.0);
        self.layout.scroll_offset = rel * self.layout.max_scroll;
        self.recompute_layout();
        self.paint_now();
    }

    fn move_selection(&mut self, delta: isize) {
        if self.items.is_empty() {
            return;
        }
        let len = self.items.len() as isize;
        let cur = self.selected.unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, len - 1) as usize;
        self.selected = Some(next);
        self.recompute_layout();
        ensure_visible(&mut self.layout, next);
        self.recompute_layout();
        self.paint_now();
    }
}

/// Runs the native Win32 clipboard manager event loop until exit.
pub fn run(storage: Storage) -> Result<(), String> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let result = run_inner(storage);

    unsafe {
        CoUninitialize();
    }
    result
}

fn run_inner(storage: Storage) -> Result<(), String> {
    let class_w = wide_null(MAIN_WINDOW_CLASS);
    let title_w = wide_null("ClipFlow");

    unsafe {
        let hinstance = GetModuleHandleW(None)
            .map_err(|e| format!("GetModuleHandleW failed: {e}"))?;

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            hIcon: load_embedded_icon(32).unwrap_or_default(),
            hIconSm: load_embedded_icon(16).unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(class_w.as_ptr()),
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            return Err("RegisterClassExW failed".to_string());
        }

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
            PCWSTR(class_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            WS_POPUP | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            WINDOW_WIDTH as i32,
            WINDOW_HEIGHT as i32,
            None,
            None,
            hinstance,
            None,
        )
        .map_err(|e| format!("CreateWindowExW failed: {e}"))?;

        let dpi = current_dpi(hwnd);
        let w_px = dip_to_px_i32(WINDOW_WIDTH, dpi);
        let h_px = dip_to_px_i32(WINDOW_HEIGHT, dpi);
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, w_px, h_px, SWP_NOMOVE | SWP_NOACTIVATE);

        let theme = ThemeInfo::load().unwrap_or(ThemeInfo {
            is_dark: false,
            accent_rgb: (0x00, 0x78, 0xD7),
        });
        apply_dwm_style(hwnd, theme.is_dark);

        let tray = TrayIcon::with_accent(hwnd, theme.accent_rgb).ok();
        let wm_taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));

        let _ = AddClipboardFormatListener(hwnd);

        let palette = Palette::from_theme(&theme);
        let mut app = AppState {
            hwnd,
            storage,
            renderer: None,
            tray,
            dpi,
            theme,
            palette,
            items: Vec::new(),
            layout: LayoutState::default(),
            active_filter: FilterKind::All,
            time_filter: TimeFilter::All,
            query: String::new(),
            search_focused: false,
            selected: None,
            hovered: HitTarget::None,
            pressed: HitTarget::None,
            tracking_mouse: false,
            dragging_scroll: false,
            scroll_drag_offset_y: 0.0,
            prev_foreground: HWND::default(),
            in_menu: false,
            visible: false,
            kernel_hotkey_registered: false,
            wm_taskbar_created,
            last_toggle_tick: 0,
            last_prune_tick: 0,
        };
        app.setup_win_v_binding();
        app.reload_items();

        let boxed = Box::new(RefCell::new(app));
        let raw_ptr = Box::into_raw(boxed);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_ptr as isize);

        // Standard Win32 message loop.
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Cleanup hotkeys, clipboard listener, and flush WAL to disk.
        let _ = UnregisterHotKey(hwnd, HOTKEY_ID_WIN_V);
        let _ = hotkey::uninstall_hotkey_hook();
        let _ = RemoveClipboardFormatListener(hwnd);

        let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, GWLP_USERDATA)
            as *mut RefCell<AppState>;
        if !ptr.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let recovered = Box::from_raw(ptr);
            let _ = recovered.borrow().storage.checkpoint();
        }
    }

    Ok(())
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, GWLP_USERDATA)
        as *const RefCell<AppState>;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let state_cell = &*ptr;

    match msg {
        WM_ERASEBKGND => return LRESULT(1),

        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                st.paint_now();
            }
            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        }

        WM_SIZE => {
            let w_px = (lparam.0 & 0xFFFF) as u32;
            let h_px = ((lparam.0 >> 16) & 0xFFFF) as u32;
            if w_px > 0 && h_px > 0 {
                if let Ok(mut st) = state_cell.try_borrow_mut() {
                    let dpi = current_dpi(hwnd);
                    st.dpi = dpi;
                    if let Some(r) = st.renderer.as_mut() {
                        let _ = r.resize(w_px, h_px, dpi);
                    }
                    st.paint_now();
                }
            }
            return LRESULT(0);
        }

        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            let suggested = lparam.0 as *const RECT;
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                let dpi = new_dpi.max(96);
                st.dpi = dpi;
                let w_px = dip_to_px_i32(WINDOW_WIDTH, dpi);
                let h_px = dip_to_px_i32(WINDOW_HEIGHT, dpi);
                let (x, y) = if !suggested.is_null() {
                    ((*suggested).left, (*suggested).top)
                } else {
                    (0, 0)
                };
                let _ = SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    x,
                    y,
                    w_px,
                    h_px,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                if let Some(r) = st.renderer.as_mut() {
                    let _ = r.resize(w_px as u32, h_px as u32, dpi);
                }
                st.paint_now();
            }
            return LRESULT(0);
        }

        WM_SETTINGCHANGE | WM_DWMCOLORIZATIONCOLORCHANGED => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                st.refresh_theme();
                st.paint_now();
            }
            return LRESULT(0);
        }

        WM_CLIPBOARDUPDATE => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                st.handle_clipboard_update();
            }
            return LRESULT(0);
        }

        WM_HOTKEY => {
            if wparam.0 == HOTKEY_ID_WIN_V as usize {
                if let Ok(mut st) = state_cell.try_borrow_mut() {
                    st.toggle_popup();
                }
            }
            return LRESULT(0);
        }

        WM_APP_TOGGLE_POPUP => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                st.toggle_popup();
            }
            return LRESULT(0);
        }

        WM_APP_WAKE_EXISTING => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                st.show_popup();
            }
            return LRESULT(0);
        }

        WM_APP_TRAY => {
            let event = (lparam.0 & 0xFFFF) as u32;
            if event == WM_LBUTTONUP {
                if let Ok(mut st) = state_cell.try_borrow_mut() {
                    st.toggle_popup();
                }
            } else if event == WM_RBUTTONUP {
                if let Ok(mut st) = state_cell.try_borrow_mut() {
                    st.show_settings_menu();
                }
            }
            return LRESULT(0);
        }

        WM_ACTIVATE => {
            let active_state = (wparam.0 & 0xFFFF) as u32;
            if active_state == WA_INACTIVE {
                if let Ok(mut st) = state_cell.try_borrow_mut() {
                    if !st.in_menu {
                        st.hide_popup();
                    }
                }
            }
            return LRESULT(0);
        }

        WM_CANCELMODE => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                if st.dragging_scroll {
                    st.dragging_scroll = false;
                    st.pressed = HitTarget::None;
                    let _ = ReleaseCapture();
                    st.paint_now();
                }
            }
            return LRESULT(0);
        }

        WM_MOUSEMOVE => {
            let (dx, dy) = lparam_to_dip(lparam, state_cell);
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                if !st.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    st.tracking_mouse = true;
                }

                if st.dragging_scroll {
                    st.scroll_to_thumb_y(dy);
                    return LRESULT(0);
                }

                let hit = st.layout.hit_test(dx, dy);
                update_cursor_for_hit(hit);
                if hit != st.hovered {
                    st.hovered = hit;
                    st.paint_now();
                }
            }
            return LRESULT(0);
        }

        WM_MOUSELEAVE => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                st.tracking_mouse = false;
                if st.hovered != HitTarget::None {
                    st.hovered = HitTarget::None;
                    st.paint_now();
                }
            }
            return LRESULT(0);
        }

        WM_LBUTTONDOWN => {
            let (dx, dy) = lparam_to_dip(lparam, state_cell);
            let mut start_drag = false;
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                let hit = st.layout.hit_test(dx, dy);
                st.pressed = hit;
                st.search_focused = matches!(hit, HitTarget::SearchBox | HitTarget::SearchClear);

                match hit {
                    HitTarget::DragHeader => {
                        start_drag = true;
                        st.pressed = HitTarget::None;
                    }
                    HitTarget::ScrollThumb => {
                        st.dragging_scroll = true;
                        st.scroll_drag_offset_y = dy - st.layout.scroll_thumb.y;
                        SetCapture(hwnd);
                    }
                    HitTarget::ScrollTrack => {
                        st.scroll_drag_offset_y = st.layout.scroll_thumb.h * 0.5;
                        st.scroll_to_thumb_y(dy);
                    }
                    _ => {
                        st.paint_now();
                    }
                }
            }
            if start_drag {
                let _ = ReleaseCapture();
                SendMessageW(hwnd, WM_NCLBUTTONDOWN, WPARAM(HTCAPTION as usize), LPARAM(0));
            }
            return LRESULT(0);
        }

        WM_LBUTTONUP => {
            let (dx, dy) = lparam_to_dip(lparam, state_cell);
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                if st.dragging_scroll {
                    st.dragging_scroll = false;
                    st.pressed = HitTarget::None;
                    let _ = ReleaseCapture();
                    st.paint_now();
                    return LRESULT(0);
                }

                let pressed = st.pressed;
                st.pressed = HitTarget::None;
                let hit = st.layout.hit_test(dx, dy);

                if hit == pressed {
                    match hit {
                        HitTarget::ClearAll => st.clear_unpinned(),
                        HitTarget::Settings => st.show_settings_menu(),
                        HitTarget::SearchBox => {
                            st.search_focused = true;
                            st.paint_now();
                        }
                        HitTarget::SearchClear => {
                            st.query.clear();
                            st.layout.scroll_offset = 0.0;
                            st.reload_items();
                            st.paint_now();
                        }
                        HitTarget::FilterChip(kind) => {
                            st.active_filter = kind;
                            st.layout.scroll_offset = 0.0;
                            st.reload_items();
                            st.paint_now();
                        }
                        HitTarget::TimeChip(tf) => {
                            st.time_filter = tf;
                            st.layout.scroll_offset = 0.0;
                            st.reload_items();
                            st.paint_now();
                        }
                        HitTarget::CardBody(idx) => st.paste_item_at(idx),
                        HitTarget::CardPin(idx) => st.toggle_pin_at(idx),
                        HitTarget::CardOpenUrl(idx) => st.open_url_at(idx, 0),
                        HitTarget::CardRevealFile(idx) => st.reveal_file_at(idx),
                        HitTarget::CardDelete(idx) => st.delete_item_at(idx),
                        _ => st.paint_now(),
                    }
                } else {
                    st.paint_now();
                }
            }
            return LRESULT(0);
        }

        WM_RBUTTONUP => {
            let (dx, dy) = lparam_to_dip(lparam, state_cell);
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                let hit = st.layout.hit_test(dx, dy);
                let card_idx = match hit {
                    HitTarget::CardBody(i)
                    | HitTarget::CardPin(i)
                    | HitTarget::CardOpenUrl(i)
                    | HitTarget::CardRevealFile(i)
                    | HitTarget::CardDelete(i) => Some(i),
                    _ => None,
                };
                if let Some(idx) = card_idx {
                    st.selected = Some(idx);
                    st.recompute_layout();
                    st.paint_now();
                    st.show_card_context_menu(idx);
                }
            }
            return LRESULT(0);
        }

        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as f32;
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                let step = -(delta / 120.0) * 48.0;
                st.layout.scroll_offset =
                    (st.layout.scroll_offset + step).clamp(0.0, st.layout.max_scroll);
                st.recompute_layout();
                st.paint_now();
            }
            return LRESULT(0);
        }

        WM_KEYDOWN => {
            let vk = (wparam.0 & 0xFFFF) as u16;
            let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                if vk == VK_ESCAPE.0 {
                    if !st.query.is_empty() {
                        st.query.clear();
                        st.layout.scroll_offset = 0.0;
                        st.reload_items();
                        st.paint_now();
                    } else {
                        st.hide_popup();
                    }
                    return LRESULT(0);
                } else if vk == VK_DOWN.0 {
                    st.move_selection(1);
                    return LRESULT(0);
                } else if vk == VK_UP.0 {
                    st.move_selection(-1);
                    return LRESULT(0);
                } else if vk == VK_RETURN.0 {
                    if let Some(idx) = st.selected {
                        if ctrl {
                            if let Some(item) = st.items.get(idx) {
                                if !item.urls.is_empty() {
                                    st.open_url_at(idx, 0);
                                } else if item.kind == ItemKind::Files {
                                    st.reveal_file_at(idx);
                                } else {
                                    st.paste_item_at(idx);
                                }
                            }
                        } else {
                            st.paste_item_at(idx);
                        }
                    }
                    return LRESULT(0);
                } else if vk == VK_BACK.0 {
                    let changed = if ctrl {
                        let had = !st.query.is_empty();
                        st.query.clear();
                        had
                    } else {
                        st.query.pop().is_some()
                    };
                    if changed {
                        st.search_focused = true;
                        st.layout.scroll_offset = 0.0;
                        st.reload_items();
                        st.paint_now();
                    }
                    return LRESULT(0);
                } else if vk == VK_DELETE.0 {
                    if st.query.is_empty() {
                        if let Some(idx) = st.selected {
                            st.delete_item_at(idx);
                        }
                    }
                    return LRESULT(0);
                } else if ctrl && vk == VK_P.0 {
                    if let Some(idx) = st.selected {
                        st.toggle_pin_at(idx);
                    }
                    return LRESULT(0);
                } else if ctrl && vk == VK_F.0 {
                    st.search_focused = true;
                    st.paint_now();
                    return LRESULT(0);
                }
            }
        }

        WM_CHAR => {
            let code = (wparam.0 & 0xFFFF) as u32;
            if let Some(ch) = char::from_u32(code) {
                if !ch.is_control() {
                    if let Ok(mut st) = state_cell.try_borrow_mut() {
                        st.query.push(ch);
                        st.search_focused = true;
                        st.layout.scroll_offset = 0.0;
                        st.reload_items();
                        st.paint_now();
                    }
                    return LRESULT(0);
                }
            }
        }

        WM_QUERYENDSESSION => {
            if let Ok(st) = state_cell.try_borrow() {
                let _ = st.storage.checkpoint();
            }
            return LRESULT(1);
        }

        WM_ENDSESSION => {
            if wparam.0 != 0 {
                if let Ok(st) = state_cell.try_borrow() {
                    let _ = st.storage.checkpoint();
                }
            }
            return LRESULT(0);
        }

        WM_DESTROY => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                if let Some(mut tray) = st.tray.take() {
                    tray.destroy();
                }
                let _ = st.storage.checkpoint();
            }
            PostQuitMessage(0);
            return LRESULT(0);
        }

        _ => {
            // Re-register tray icon & attempt kernel-level RegisterHotKey after Explorer restarts.
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                if st.wm_taskbar_created != 0 && msg == st.wm_taskbar_created {
                    if let Some(mut old) = st.tray.take() {
                        old.destroy();
                    }
                    st.tray = TrayIcon::with_accent(hwnd, st.theme.accent_rgb).ok();
                    st.setup_win_v_binding();
                    return LRESULT(0);
                }
            }
        }
    }

    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn apply_dwm_style(hwnd: HWND, is_dark: bool) {
    unsafe {
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

        let dark_val: BOOL = is_dark.into();
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_val as *const _ as *const _,
            std::mem::size_of::<BOOL>() as u32,
        );

        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const _,
            std::mem::size_of_val(&corner) as u32,
        );

        // Windows 11 22H2+ native Acrylic transient popup backdrop.
        let backdrop = DWMSBT_TRANSIENTWINDOW;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop as *const _ as *const _,
            std::mem::size_of_val(&backdrop) as u32,
        );
    }
}

fn current_dpi(hwnd: HWND) -> u32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        96
    } else {
        dpi
    }
}

fn lparam_to_dip(lparam: LPARAM, state_cell: &RefCell<AppState>) -> (f32, f32) {
    let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
    let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    let dpi = state_cell.try_borrow().map(|s| s.dpi).unwrap_or(96);
    (px_to_dip(x_px, dpi), px_to_dip(y_px, dpi))
}

unsafe fn update_cursor_for_hit(hit: HitTarget) {
    let id = match hit {
        HitTarget::SearchBox => IDC_IBEAM,
        HitTarget::ClearAll
        | HitTarget::Settings
        | HitTarget::SearchClear
        | HitTarget::FilterChip(_)
        | HitTarget::TimeChip(_)
        | HitTarget::CardBody(_)
        | HitTarget::CardPin(_)
        | HitTarget::CardOpenUrl(_)
        | HitTarget::CardRevealFile(_)
        | HitTarget::CardDelete(_)
        | HitTarget::ScrollThumb => IDC_HAND,
        _ => IDC_ARROW,
    };
    if let Ok(cursor) = LoadCursorW(None, id) {
        SetCursor(cursor);
    }
}

unsafe fn append_menu_item(menu: HMENU, id: usize, label: &str) {
    let wide = wide_null(label);
    let _ = AppendMenuW(menu, MF_STRING, id, PCWSTR(wide.as_ptr()));
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
