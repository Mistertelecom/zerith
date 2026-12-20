//! Windows backend of `desktop_inspect`: windows of a process tree, capture
//! of a window that is behind others (`PrintWindow`, no focus change), the UI
//! Automation tree in one cross-process call, and the Windows OCR engine.
//!
//! Nothing here moves a window or takes the foreground except [`focus`],
//! which is what `action: focus` asks for.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use image::{imageops, RgbaImage};
use windows::core::{Interface, BOOL, HSTRING};
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Security::Cryptography::CryptographicBuffer;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetDC,
    ReleaseDC, ScreenToClient, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    HGDIOBJ, SRCCOPY,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::Com::{
    CoCreateInstance, CoIncrementMTAUsage, CoInitializeEx, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_BSTR, VT_I4, VT_R8};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, ChildWindowFromPointEx, EnumChildWindows, EnumWindows, GetAncestor,
    GetClassNameW, GetForegroundWindow, GetWindow, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, IsHungAppWindow, IsIconic, IsWindow, IsWindowVisible, PostMessageW,
    SetForegroundWindow, ShowWindow, CWP_SKIPINVISIBLE, CWP_SKIPTRANSPARENT, GA_ROOT, GW_OWNER,
    SW_RESTORE, WM_CLOSE, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
};

use super::layout::{self, Candidate, Node, Rect, Word};

/// `PW_RENDERFULLCONTENT`: DirectComposition content too (Chromium, WPF,
/// WinUI); without it those windows come out black.
const PW_RENDERFULLCONTENT: u32 = 2;

/// A top-level window, as the tool reports it.
#[derive(Clone, Debug)]
pub(crate) struct Win {
    pub hwnd: isize,
    pub pid: u32,
    pub title: String,
    /// Screen pixels, without the invisible resize border.
    pub rect: RECT,
    pub minimized: bool,
    /// Not answering messages for 5 s (Windows' own "Not Responding").
    pub hung: bool,
    /// A `#32770` dialog (MessageBox, tkinter.messagebox, file pickers).
    pub dialog: bool,
    /// Its owner window, for a dialog or a tool window.
    pub owner: isize,
}

fn h(w: isize) -> HWND {
    HWND(w as *mut _)
}

fn text_of(f: impl FnOnce(&mut [u16]) -> i32) -> String {
    let mut buf = [0u16; 512];
    let n = f(&mut buf);
    if n <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..n as usize])
            .trim()
            .to_string()
    }
}

/// Logical-to-physical mismatches make every rectangle wrong on a 125%/150%
/// screen: this thread asks for physical pixels before any measurement.
pub(crate) fn dpi_aware() {
    // SAFETY: per-thread setting, no pointers.
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

fn cloaked(hwnd: HWND) -> bool {
    let mut v: u32 = 0;
    // SAFETY: `v` is a u32 out-parameter of the size passed.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut v as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        )
    }
    .is_ok()
        && v != 0
}

fn frame(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    // SAFETY: `r` is a RECT out-parameter of the size passed.
    let ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
    }
    .is_ok();
    if !ok || r.right <= r.left {
        // SAFETY: `r` is a valid RECT out-parameter.
        let _ = unsafe { GetWindowRect(hwnd, &mut r) };
    }
    r
}

fn describe(hwnd: HWND) -> Win {
    let mut pid = 0u32;
    // SAFETY: plain queries on a window handle; buffers are local.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        Win {
            hwnd: hwnd.0 as isize,
            pid,
            title: text_of(|b| GetWindowTextW(hwnd, b)),
            dialog: text_of(|b| GetClassNameW(hwnd, b)) == "#32770",
            rect: frame(hwnd),
            minimized: IsIconic(hwnd).as_bool(),
            hung: IsHungAppWindow(hwnd).as_bool(),
            owner: GetWindow(hwnd, GW_OWNER).map_or(0, |o| o.0 as isize),
        }
    }
}

unsafe extern "system" fn collect(hwnd: HWND, lp: LPARAM) -> BOOL {
    // SAFETY: `lp` is the `&mut Vec<isize>` passed by `top_windows`.
    let out = unsafe { &mut *(lp.0 as *mut Vec<isize>) };
    out.push(hwnd.0 as isize);
    BOOL(1)
}

/// Visible, uncloaked top-level windows, front to back (z-order).
pub(crate) fn windows() -> Vec<Win> {
    let mut all: Vec<isize> = Vec::new();
    // SAFETY: `all` outlives the synchronous enumeration.
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut all as *mut Vec<isize> as isize));
    }
    all.into_iter()
        .map(h)
        .filter(|&w| {
            // SAFETY: queries on handles just enumerated.
            (unsafe { IsWindowVisible(w).as_bool() }) && !cloaked(w)
        })
        .map(describe)
        .filter(|w| {
            let (wd, ht) = (w.rect.right - w.rect.left, w.rect.bottom - w.rect.top);
            (w.minimized || (wd > 1 && ht > 1)) && (!w.title.is_empty() || w.dialog)
        })
        .collect()
}

unsafe extern "system" fn collect_static(hwnd: HWND, lp: LPARAM) -> BOOL {
    // SAFETY: `lp` is the `&mut Vec<String>` passed by `dialog_text`.
    let out = unsafe { &mut *(lp.0 as *mut Vec<String>) };
    // SAFETY: plain queries on a child window handle.
    let (class, text) = unsafe {
        (
            text_of(|b| GetClassNameW(hwnd, b)),
            text_of(|b| GetWindowTextW(hwnd, b)),
        )
    };
    if class.eq_ignore_ascii_case("Static") && !text.is_empty() && !out.contains(&text) {
        out.push(text);
    }
    BOOL(1)
}

/// The message of a `#32770` dialog (its `Static` children), read straight
/// from the window: no OCR, no accessibility round trip.
pub(crate) fn dialog_text(hwnd: isize) -> String {
    let mut lines: Vec<String> = Vec::new();
    // SAFETY: `lines` outlives the synchronous enumeration.
    unsafe {
        let _ = EnumChildWindows(
            Some(h(hwnd)),
            Some(collect_static),
            LPARAM(&mut lines as *mut Vec<String> as isize),
        );
    }
    lines.join(" | ").chars().take(400).collect()
}

/// `pid` and every process it started, at any depth (a PyInstaller
/// `--onefile` exe runs the real app as its child; `cmd /c start` too).
pub(crate) fn process_tree(pid: u32) -> HashSet<u32> {
    let mut tree = HashSet::from([pid]);
    // SAFETY: snapshot handle closed below; the entry struct is sized.
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return tree;
    };
    let mut parents: Vec<(u32, u32)> = Vec::new();
    let mut e = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: `e` is initialised with its size, as the API requires.
    unsafe {
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                parents.push((e.th32ProcessID, e.th32ParentProcessID));
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    loop {
        let before = tree.len();
        for &(p, parent) in &parents {
            if tree.contains(&parent) && p != parent {
                tree.insert(p);
            }
        }
        if tree.len() == before {
            return tree;
        }
    }
}

/// The exit code of `pid`, `None` while it runs (or when it is not ours to see).
pub(crate) fn exit_code(pid: u32) -> Option<u32> {
    // SAFETY: handle closed before returning.
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut code = 0u32;
        let ok = GetExitCodeProcess(p, &mut code).is_ok();
        let _ = CloseHandle(p);
        (ok && code != 259).then_some(code)
    }
}

/// Full path of the executable of `pid`.
pub(crate) fn exe_path(pid: u32) -> Option<String> {
    // SAFETY: handle closed before returning; buffer sized by `len`.
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            p,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(p);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// Executable file name (lowercase, e.g. `notepad.exe`) of `pid`, read from a
/// Toolhelp snapshot. Works for packaged/Store apps where opening the process
/// for its full image path can be denied.
pub(crate) fn process_name(pid: u32) -> Option<String> {
    // SAFETY: snapshot handle closed below; entry sized as the API requires.
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return None;
    };
    let mut e = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = None;
    // SAFETY: `e` is initialised with its size, as the API requires.
    unsafe {
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                if e.th32ProcessID == pid {
                    let len = e
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(e.szExeFile.len());
                    found = Some(String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase());
                    break;
                }
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    found
}

/// The window is still there (a closed one leaves a stale handle).
pub(crate) fn alive(hwnd: isize) -> bool {
    // SAFETY: `IsWindow` accepts any value.
    unsafe { IsWindow(Some(h(hwnd))).as_bool() }
}

pub(crate) fn foreground() -> isize {
    // SAFETY: no arguments.
    unsafe { GetForegroundWindow().0 as isize }
}

/// The top-level window under a screen point (to tell what covers a target).
pub(crate) fn root_of(hwnd: isize) -> isize {
    // SAFETY: plain query.
    unsafe { GetAncestor(h(hwnd), GA_ROOT).0 as isize }
}

/// Brings the window forward. Windows only lets the foreground process hand
/// focus over, so it may flash in the taskbar instead; the caller re-checks.
pub(crate) fn focus(hwnd: isize) -> bool {
    let w = h(hwnd);
    // SAFETY: plain window calls.
    unsafe {
        if IsIconic(w).as_bool() {
            let _ = ShowWindow(w, SW_RESTORE);
        }
        let _ = BringWindowToTop(w);
        let _ = SetForegroundWindow(w);
    }
    std::thread::sleep(Duration::from_millis(120));
    foreground() == hwnd
}

/// Asks the window to close, as its own X button does (the app may still ask
/// "save changes?").
pub(crate) fn close(hwnd: isize) -> bool {
    // SAFETY: posting WM_CLOSE to a window handle.
    unsafe { PostMessageW(Some(h(hwnd)), WM_CLOSE, WPARAM(0), LPARAM(0)).is_ok() }
}

// --------------------------------------------------------------- capture

/// Clamps `frame` into the `w`×`ht` bitmap captured for `full` without
/// panicking even if the window moved between enumeration and capture.
fn crop_rect(w: i32, ht: i32, full: RECT, frame: RECT) -> (u32, u32, u32, u32) {
    let (fx, fy) = (
        (frame.left - full.left).clamp(0, w - 1),
        (frame.top - full.top).clamp(0, ht - 1),
    );
    let (fw, fh) = (
        (frame.right - frame.left).clamp(1, w - fx),
        (frame.bottom - frame.top).clamp(1, ht - fy),
    );
    (fx as u32, fy as u32, fw as u32, fh as u32)
}

/// A window's pixels, whatever covers it: `PrintWindow` renders it into our
/// own bitmap. A minimized window has nothing to render (`None`).
pub(crate) fn capture(win: &Win) -> Option<RgbaImage> {
    if win.minimized {
        return None;
    }
    let hwnd = h(win.hwnd);
    let mut full = RECT::default();
    // SAFETY: `full` is a RECT out-parameter.
    unsafe { GetWindowRect(hwnd, &mut full).ok()? };
    let (w, ht) = (full.right - full.left, full.bottom - full.top);
    if w <= 0 || ht <= 0 || w > 16_384 || ht > 16_384 {
        return None;
    }
    let img = render(w, ht, |dc| {
        // SAFETY: `dc` is a valid memory DC holding a w×ht bitmap.
        unsafe { PrintWindow(hwnd, dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool() }
    })?;
    // `GetWindowRect` includes the invisible resize border; crop to the frame.
    let (fx, fy, fw, fh) = crop_rect(w, ht, full, win.rect);
    let img = imageops::crop_imm(&img, fx, fy, fw, fh).to_image();
    // An app that ignores WM_PRINT gives back all black: worth no OCR.
    (!is_blank(&img)).then_some(img)
}

/// The whole virtual screen (every monitor), as on screen right now.
pub(crate) fn capture_screen(r: RECT) -> Option<RgbaImage> {
    let (w, ht) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || ht <= 0 || w > 16_384 || ht > 16_384 {
        return None;
    }
    render(w, ht, |dc| {
        // SAFETY: screen DC released below; `dc` holds a w×ht bitmap.
        unsafe {
            let screen = GetDC(None);
            let ok = BitBlt(dc, 0, 0, w, ht, Some(screen), r.left, r.top, SRCCOPY).is_ok();
            ReleaseDC(None, screen);
            ok
        }
    })
}

/// A 32-bit top-down DIB of `w`×`ht`, filled by `draw`, as RGBA.
fn render(
    w: i32,
    ht: i32,
    draw: impl FnOnce(windows::Win32::Graphics::Gdi::HDC) -> bool,
) -> Option<RgbaImage> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -ht,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: GDI objects created here are released on every path; `bits`
    // points to w*ht*4 bytes owned by the DIB section until DeleteObject.
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            return None;
        };
        let old = SelectObject(dc, HGDIOBJ(bmp.0));
        let ok = draw(dc);
        let _ = GdiFlush();
        let out = (ok && !bits.is_null()).then(|| {
            let src = std::slice::from_raw_parts(bits as *const u8, (w * ht * 4) as usize);
            let mut px = Vec::with_capacity(src.len());
            for [b, g, r, _] in src.as_chunks::<4>().0 {
                px.extend_from_slice(&[*r, *g, *b, 255]);
            }
            px
        });
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(dc);
        RgbaImage::from_raw(w as u32, ht as u32, out?)
    }
}

fn is_blank(img: &RgbaImage) -> bool {
    let first = img.get_pixel(0, 0);
    let step = (img.width() * img.height() / 4096).max(1) as usize;
    img.pixels().step_by(step).all(|p| p == first)
}

/// True when the window's **client area** is essentially one color. The title
/// bar is skipped: `PrintWindow` of an occluded WebView2/Chromium window often
/// returns only the app background there, while the title bar still paints, so
/// [`is_blank`] (which compares the whole image) misses it. The caller uses
/// this to warn instead of returning a misleading black screenshot.
pub(crate) fn client_is_uniform(img: &RgbaImage) -> bool {
    let (w, h) = img.dimensions();
    // Skip the non-client frame; 4% of the height, capped at 48 px.
    let top = (h / 25).min(48);
    if w < 16 || h <= top + 16 {
        return false;
    }
    let base = *img.get_pixel(1, top + 1);
    let (cw, ch) = (w - 2, h - top - 2);
    let step = ((u64::from(cw) * u64::from(ch) / 4096).max(1)) as u32;
    let (mut sampled, mut different) = (0u32, 0u32);
    let mut y = top + 1;
    while y + 1 < h {
        let mut x = 1;
        while x + 1 < w {
            sampled += 1;
            let p = img.get_pixel(x, y);
            let delta = p[0].abs_diff(base[0]) as u32
                + p[1].abs_diff(base[1]) as u32
                + p[2].abs_diff(base[2]) as u32;
            if delta > 24 {
                different += 1;
            }
            x = x.saturating_add(step);
        }
        y = y.saturating_add(step);
    }
    // < 0.1% of the sampled client area differing from its first pixel.
    sampled > 0 && u64::from(different) * 1000 < u64::from(sampled)
}

#[cfg(test)]
mod blank_tests {
    use super::client_is_uniform;
    use image::{Rgba, RgbaImage};

    #[test]
    fn a_solid_client_area_reads_as_uniform_but_a_panel_does_not() {
        let solid = RgbaImage::from_pixel(200, 200, Rgba([13, 17, 23, 255]));
        assert!(client_is_uniform(&solid));
        let mut ui = solid;
        for y in 80..130 {
            for x in 60..140 {
                ui.put_pixel(x, y, Rgba([220, 220, 220, 255]));
            }
        }
        assert!(!client_is_uniform(&ui));
    }
}

// --------------------------------------------------------- UI Automation

/// Elements read per window: past this the app is a huge grid, and the
/// rest would cost seconds and bury the answer.
pub(crate) const MAX_NODES: usize = 1500;

struct Uia {
    auto: IUIAutomation,
    request: IUIAutomationCacheRequest,
}

thread_local! {
    static UIA: std::cell::RefCell<Option<Uia>> = const { std::cell::RefCell::new(None) };
}

/// Keeps the process's multithreaded apartment alive for good. The `windows`
/// crate caches WinRT activation factories (OCR, imaging, language) in
/// process-wide statics and never releases them; when the last thread in the
/// MTA leaves COM (a retired tool thread), COM unloads their DLLs and the
/// next call jumps into freed code: 0xC0000005 on the second
/// `desktop_inspect launch` of a run. Call before any COM or WinRT use.
fn keep_mta() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: no preconditions. The cookie is never given back, so the
        // apartment outlives every cached factory.
        let _ = unsafe { CoIncrementMTAUsage() };
    });
}

fn uia_new() -> windows::core::Result<Uia> {
    keep_mta();
    // SAFETY: COM on this thread (MTA: UIA wants no message pump on the
    // client side); every interface below is reference-counted.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let auto: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        // A hung app must not hang the tool: give up on it after 2 s.
        if let Ok(a2) = auto.cast::<IUIAutomation2>() {
            let _ = a2.SetConnectionTimeout(2000);
            let _ = a2.SetTransactionTimeout(4000);
        }
        let request = auto.CreateCacheRequest()?;
        for p in [
            UIA_ControlTypePropertyId,
            UIA_NamePropertyId,
            UIA_BoundingRectanglePropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_IsEnabledPropertyId,
            UIA_HasKeyboardFocusPropertyId,
            UIA_IsPasswordPropertyId,
            UIA_ValueValuePropertyId,
            UIA_ToggleToggleStatePropertyId,
            UIA_SelectionItemIsSelectedPropertyId,
            UIA_ExpandCollapseExpandCollapseStatePropertyId,
            UIA_RangeValueValuePropertyId,
            UIA_RangeValueMinimumPropertyId,
            UIA_RangeValueMaximumPropertyId,
            UIA_LegacyIAccessibleValuePropertyId,
        ] {
            request.AddProperty(p)?;
        }
        request.SetTreeScope(TreeScope_Subtree)?;
        request.SetTreeFilter(&auto.ControlViewCondition()?)?;
        // Cached properties only: no live element is kept, so nothing calls
        // back into the app after the one bulk fetch.
        request.SetAutomationElementMode(AutomationElementMode_None)?;
        Ok(Uia { auto, request })
    }
}

fn with_uia<T>(f: impl FnOnce(&Uia) -> windows::core::Result<T>) -> windows::core::Result<T> {
    UIA.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(uia_new()?);
        }
        f(slot.as_ref().expect("set above"))
    })
}

fn prop(e: &IUIAutomationElement, id: UIA_PROPERTY_ID) -> Option<VARIANT> {
    // SAFETY: cached read; `true` returns VT_EMPTY for "not supported".
    let v = unsafe { e.GetCachedPropertyValueEx(id, true) }.ok()?;
    (!v.is_empty()).then_some(v)
}

fn v_str(v: &VARIANT) -> Option<String> {
    // SAFETY: the union field read matches the `vt` tag checked first.
    unsafe {
        let inner = &v.Anonymous.Anonymous;
        (inner.vt == VT_BSTR).then(|| inner.Anonymous.bstrVal.to_string())
    }
}

fn v_i32(v: &VARIANT) -> Option<i32> {
    // SAFETY: as above.
    unsafe {
        let inner = &v.Anonymous.Anonymous;
        (inner.vt == VT_I4).then_some(inner.Anonymous.lVal)
    }
}

fn v_bool(v: &VARIANT) -> Option<bool> {
    // SAFETY: as above.
    unsafe {
        let inner = &v.Anonymous.Anonymous;
        (inner.vt == VT_BOOL).then_some(inner.Anonymous.boolVal.0 != 0)
    }
}

fn v_f64(v: &VARIANT) -> Option<f64> {
    // SAFETY: as above.
    unsafe {
        let inner = &v.Anonymous.Anonymous;
        (inner.vt == VT_R8).then_some(inner.Anonymous.dblVal)
    }
}

/// The window's UI Automation tree, pre-order, boxes relative to `origin`
/// (the window's top-left corner). The whole subtree comes back in a single
/// cross-process request (a cache request with `TreeScope_Subtree`): about
/// 50x faster than walking element by element, and the app is asked once.
pub(crate) fn tree(hwnd: isize, origin: (i32, i32)) -> windows::core::Result<(Vec<Node>, bool)> {
    with_uia(|u| {
        // SAFETY: COM calls on interfaces owned by this thread.
        let root = unsafe { u.auto.ElementFromHandleBuildCache(h(hwnd), &u.request)? };
        let mut out = Vec::new();
        let mut truncated = false;
        let mut stack: Vec<(IUIAutomationElement, usize)> = vec![(root, 0)];
        while let Some((e, depth)) = stack.pop() {
            if out.len() >= MAX_NODES {
                truncated = true;
                break;
            }
            // SAFETY: cached reads.
            let kids = unsafe { e.GetCachedChildren() }.ok();
            let n_kids = kids
                .as_ref()
                .and_then(|k| unsafe { k.Length() }.ok())
                .unwrap_or(0)
                .max(0);
            let r = unsafe { e.CachedBoundingRectangle() }.unwrap_or_default();
            let range = match (
                prop(&e, UIA_RangeValueValuePropertyId).and_then(|v| v_f64(&v)),
                prop(&e, UIA_RangeValueMinimumPropertyId).and_then(|v| v_f64(&v)),
                prop(&e, UIA_RangeValueMaximumPropertyId).and_then(|v| v_f64(&v)),
            ) {
                (Some(v), Some(lo), Some(hi)) => Some((v, lo, hi)),
                _ => None,
            };
            let password = prop(&e, UIA_IsPasswordPropertyId)
                .and_then(|v| v_bool(&v))
                .unwrap_or(false);
            let value = if password {
                None
            } else {
                prop(&e, UIA_ValueValuePropertyId)
                    .and_then(|v| v_str(&v))
                    .or_else(|| {
                        prop(&e, UIA_LegacyIAccessibleValuePropertyId).and_then(|v| v_str(&v))
                    })
                    .filter(|s| !s.is_empty())
            };
            out.push(Node {
                ctype: prop(&e, UIA_ControlTypePropertyId)
                    .and_then(|v| v_i32(&v))
                    .unwrap_or(0),
                name: prop(&e, UIA_NamePropertyId)
                    .and_then(|v| v_str(&v))
                    .unwrap_or_default(),
                value,
                rect: Rect::new(
                    (r.left - origin.0) as f32,
                    (r.top - origin.1) as f32,
                    (r.right - r.left) as f32,
                    (r.bottom - r.top) as f32,
                ),
                offscreen: prop(&e, UIA_IsOffscreenPropertyId)
                    .and_then(|v| v_bool(&v))
                    .unwrap_or(false),
                enabled: prop(&e, UIA_IsEnabledPropertyId)
                    .and_then(|v| v_bool(&v))
                    .unwrap_or(true),
                focused: prop(&e, UIA_HasKeyboardFocusPropertyId)
                    .and_then(|v| v_bool(&v))
                    .unwrap_or(false),
                password,
                toggle: prop(&e, UIA_ToggleToggleStatePropertyId).and_then(|v| v_i32(&v)),
                selected: prop(&e, UIA_SelectionItemIsSelectedPropertyId).and_then(|v| v_bool(&v)),
                expand: prop(&e, UIA_ExpandCollapseExpandCollapseStatePropertyId)
                    .and_then(|v| v_i32(&v)),
                range,
                depth,
                children: n_kids as usize,
            });
            if let Some(k) = kids {
                // Reverse push: children come out in document order.
                for i in (0..n_kids).rev() {
                    if let Ok(c) = unsafe { k.GetElement(i) } {
                        stack.push((c, depth + 1));
                    }
                }
            }
        }
        Ok((out, truncated))
    })
}

// ------------------------------------------------------- click and type

/// What `click` and `type` do to one control.
pub(crate) enum Act<'a> {
    Click,
    Type(&'a str),
}

/// How a `click` or `type` went.
pub(crate) enum Acted {
    /// Done: what was clicked or typed into.
    Done(String),
    /// No control with that name (or of that kind) in the window.
    NoMatch,
    /// Found, but the control refuses the action.
    Refused(String),
}

/// Clicks or types into the control of window `hwnd` whose name contains
/// `want`, through its UI Automation patterns (Invoke, Toggle, Select,
/// Value, LegacyIAccessible), or for a click on a control with none of them
/// a mouse message posted to its window ([`post_click`]). Nothing goes
/// through the keyboard or the real mouse: the window needs no focus, and
/// keys never land in whatever window the user has in front.
pub(crate) fn act(
    hwnd: isize,
    want: &str,
    control: Option<i32>,
    index: Option<usize>,
    what: &Act<'_>,
    cancel: &zerith_providers::Cancel,
) -> windows::core::Result<Acted> {
    let typing = matches!(what, Act::Type(_));
    with_uia(|u| {
        // SAFETY: COM calls on interfaces owned by this thread; the
        // elements are live (no cache request), so each read asks the app.
        unsafe {
            let root = u.auto.ElementFromHandle(h(hwnd))?;
            let by_name = u.auto.CreatePropertyConditionEx(
                UIA_NamePropertyId,
                &VARIANT::from(want.trim()),
                PropertyConditionFlags(
                    PropertyConditionFlags_IgnoreCase.0 | PropertyConditionFlags_MatchSubstring.0,
                ),
            )?;
            let cond = match control {
                Some(t) => u.auto.CreateAndCondition(
                    &by_name,
                    &u.auto
                        .CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(t))?,
                )?,
                None => by_name,
            };
            // Chromium (WebView2) builds its tree on the first UIA query:
            // an empty answer right after launch is retried briefly, but if
            // the window already exposes children we avoid sleeping 3x400ms.
            let mut elems = Vec::new();
            for attempt in 0..4 {
                if cancel.is_cancelled() {
                    return Ok(Acted::Refused("cancelado".into()));
                }
                let found = root.FindAll(TreeScope_Descendants, &cond)?;
                for i in 0..found.Length()?.max(0) {
                    if let Ok(e) = found.GetElement(i) {
                        elems.push(e);
                    }
                }
                if !elems.is_empty() || attempt == 3 {
                    break;
                }
                let tree_populated = u
                    .auto
                    .ControlViewWalker()
                    .and_then(|walker| walker.GetFirstChildElement(&root))
                    .is_ok();
                if tree_populated {
                    break;
                }
                std::thread::sleep(Duration::from_millis(400));
            }
            let cands: Vec<Candidate> = elems
                .iter()
                .map(|e| Candidate {
                    ctype: e.CurrentControlType().map(|t| t.0).unwrap_or(0),
                    name: e.CurrentName().map(|s| s.to_string()).unwrap_or_default(),
                    enabled: e.CurrentIsEnabled().map(|b| b.as_bool()).unwrap_or(true),
                    offscreen: e.CurrentIsOffscreen().map(|b| b.as_bool()).unwrap_or(false),
                })
                .collect();
            let order = layout::rank(&cands, want, typing);
            let pick = index.unwrap_or(1).max(1) - 1;
            let Some(&i) = order.get(pick) else {
                return Ok(Acted::NoMatch);
            };
            let (e, c) = (&elems[i], &cands[i]);
            let label = format!("[{}] \"{}\"", layout::kind_name(c.ctype), c.name);
            let more = if order.len() > 1 {
                format!(
                    " ({} de {} controles com esse nome; `index` escolhe outro)",
                    pick + 1,
                    order.len()
                )
            } else {
                String::new()
            };
            if !c.enabled {
                return Ok(Acted::Refused(format!("{label} está desabilitado")));
            }
            let mut is_offscreen = c.offscreen;
            if is_offscreen {
                if let Ok(scroll) =
                    e.GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId)
                {
                    if scroll.ScrollIntoView().is_ok() {
                        std::thread::sleep(Duration::from_millis(80));
                        is_offscreen = e.CurrentIsOffscreen().map(|b| b.as_bool()).unwrap_or(false);
                    }
                }
            }
            let done = match what {
                Act::Click => {
                    click(e).or_else(|| (!is_offscreen).then(|| post_click(e, hwnd)).flatten())
                }
                Act::Type(text) => set_text(e, text),
            };
            Ok(match done {
                Some(how) => Acted::Done(format!("{how} {label}{more}")),
                None if typing => Acted::Refused(format!(
                    "{label} não aceita texto por UI Automation (sem ValuePattern editável)"
                )),
                None => Acted::Refused(format!(
                    "{label} não aceita clique por UI Automation (sem Invoke, Toggle, Select ou ação padrão) e não tem posição visível na janela"
                )),
            })
        }
    })
}

/// Presses a control through the first pattern it offers.
fn click(e: &IUIAutomationElement) -> Option<String> {
    // SAFETY: COM calls on a live element owned by this thread.
    unsafe {
        if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
            if p.Invoke().is_ok() {
                return Some("clicou em".into());
            }
        }
        if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
            if p.Toggle().is_ok() {
                return Some("alternou".into());
            }
        }
        if let Ok(p) =
            e.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
        {
            if p.Select().is_ok() {
                return Some("selecionou".into());
            }
        }
        if let Ok(p) =
            e.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
        {
            let expanded = p
                .CurrentExpandCollapseState()
                .is_ok_and(|s| s == ExpandCollapseState_Expanded);
            if expanded {
                if p.Collapse().is_ok() {
                    return Some("fechou".into());
                }
            } else if p.Expand().is_ok() {
                return Some("abriu".into());
            }
        }
        if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
            UIA_LegacyIAccessiblePatternId,
        ) {
            // A control with no default action still answers S_OK and does
            // nothing (a WinForms label with a click handler, seen in a live
            // test): only a named action counts.
            let named = p
                .CurrentDefaultAction()
                .is_ok_and(|a| !a.to_string().trim().is_empty());
            if named && p.DoDefaultAction().is_ok() {
                return Some("acionou".into());
            }
        }
    }
    None
}

unsafe fn post_left_click_at(root: HWND, at: POINT) -> bool {
    let target = window_at(root, at);
    let mut p = at;
    if !ScreenToClient(target, &mut p).as_bool() {
        return false;
    }
    let lp = LPARAM(click_lparam(p.x, p.y));
    PostMessageW(Some(target), WM_MOUSEMOVE, WPARAM(0), lp).is_ok()
        && PostMessageW(Some(target), WM_LBUTTONDOWN, WPARAM(MK_LBUTTON), lp).is_ok()
        && PostMessageW(Some(target), WM_LBUTTONUP, WPARAM(0), lp).is_ok()
}

/// Last resort for a control that offers no pattern at all (a node drawn on
/// a canvas or an SVG map, a label with a click handler): a left click
/// posted to the window under the control's center. Posted, not sent
/// through the input queue: the cursor does not move, the window needs no
/// focus, and nothing reaches the window the user has in front.
fn post_click(e: &IUIAutomationElement, root: isize) -> Option<String> {
    // SAFETY: COM calls on a live element owned by this thread; the window
    // calls take handles that may have died since, which they report.
    unsafe {
        if IsIconic(h(root)).as_bool() {
            return None;
        }
        let r = e.CurrentBoundingRectangle().ok()?;
        if r.right <= r.left || r.bottom <= r.top {
            return None;
        }
        let at = POINT {
            x: r.left + (r.right - r.left) / 2,
            y: r.top + (r.bottom - r.top) / 2,
        };
        post_left_click_at(h(root), at)
            .then(|| "clicou (mensagem de mouse na posição do controle) em".into())
    }
}

/// Left-clicks window-relative `(x, y)` without focus or cursor movement.
pub(crate) fn post_click_xy(root: isize, win_rect: RECT, x: i32, y: i32) -> Option<String> {
    let w = win_rect.right - win_rect.left;
    let ht = win_rect.bottom - win_rect.top;
    if x < 0 || y < 0 || x >= w || y >= ht {
        return None;
    }
    // SAFETY: Win32 mouse message posting on handles validated above.
    unsafe {
        let r = h(root);
        if !IsWindow(Some(r)).as_bool() || IsIconic(r).as_bool() {
            return None;
        }
        let at = POINT {
            x: win_rect.left + x,
            y: win_rect.top + y,
        };
        post_left_click_at(r, at).then(|| format!("clicou (mensagem de mouse em ({x}, {y}))"))
    }
}

/// Sends `WM_MOUSEWHEEL` (`delta_notches * 120`) to window `root` without
/// focus or cursor movement. Positive scrolls up, negative scrolls down.
pub(crate) fn scroll_window(
    root: isize,
    win_rect: RECT,
    delta_notches: i32,
    x: Option<i32>,
    y: Option<i32>,
) -> Option<String> {
    if delta_notches == 0 {
        return None;
    }
    let w = win_rect.right - win_rect.left;
    let ht = win_rect.bottom - win_rect.top;
    if w <= 2 || ht <= 2 {
        return None;
    }
    let clamped = delta_notches.clamp(-20, 20);
    let rx = x.map(|v| v.clamp(1, w - 2)).unwrap_or(w / 2);
    let ry = y.map(|v| v.clamp(1, ht - 2)).unwrap_or(ht / 2);
    // SAFETY: Win32 `WM_MOUSEWHEEL` requires screen coordinates in `lParam`.
    unsafe {
        let r = h(root);
        if !IsWindow(Some(r)).as_bool() || IsIconic(r).as_bool() {
            return None;
        }
        let at = POINT {
            x: win_rect.left + rx,
            y: win_rect.top + ry,
        };
        let target = window_at(r, at);
        let wheel_delta = (clamped * 120) as i16 as u16 as usize;
        let wp = WPARAM(wheel_delta << 16);
        let lp = LPARAM(click_lparam(at.x, at.y));
        PostMessageW(Some(target), WM_MOUSEWHEEL, wp, lp)
            .is_ok()
            .then(|| format!("rolou {clamped} notch(es) em ({rx}, {ry})"))
    }
}

/// `MK_LBUTTON`: the left button is down.
const MK_LBUTTON: usize = 0x0001;

/// The `lParam` of a mouse message: client x in the low word, y in the high
/// one, each a signed 16-bit value.
fn click_lparam(x: i32, y: i32) -> isize {
    (((y as u16 as u32) << 16) | x as u16 as u32) as isize
}

/// The deepest visible child of `root` under the screen point `at`, by the
/// window tree and not by what is on top: another app's window over this
/// one does not catch the click.
fn window_at(root: HWND, at: POINT) -> HWND {
    let mut cur = root;
    for _ in 0..32 {
        let mut p = at;
        // SAFETY: plain window calls on handles of a live window tree.
        let next = unsafe {
            if !ScreenToClient(cur, &mut p).as_bool() {
                break;
            }
            ChildWindowFromPointEx(cur, p, CWP_SKIPINVISIBLE | CWP_SKIPTRANSPARENT)
        };
        if next.is_invalid() || next == cur {
            break;
        }
        cur = next;
    }
    cur
}

/// Puts `text` in an edit box (a password box too: Windows lets UIA set a
/// value it will not read back). The text is not echoed in the result.
fn set_text(e: &IUIAutomationElement, text: &str) -> Option<String> {
    let done = Some(format!("escreveu {} caractere(s) em", text.chars().count()));
    // SAFETY: COM calls on a live element owned by this thread.
    unsafe {
        if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) {
            let read_only = p.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(false);
            if !read_only && p.SetValue(&windows::core::BSTR::from(text)).is_ok() {
                return done;
            }
        }
        if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
            UIA_LegacyIAccessiblePatternId,
        ) {
            if p.SetValue(&HSTRING::from(text)).is_ok() {
                return done;
            }
        }
    }
    None
}

// ------------------------------------------------------------------- OCR

thread_local! {
    static ENGINES: std::cell::RefCell<HashMap<String, OcrEngine>> =
        std::cell::RefCell::new(HashMap::new());
}

/// The OCR engine for a BCP-47 tag (`pt-BR`), or the user's profile
/// languages; cached per thread and language.
fn engine(lang: Option<&str>) -> windows::core::Result<OcrEngine> {
    keep_mta();
    let key = lang.unwrap_or("").to_string();
    ENGINES.with(|m| {
        if let Some(e) = m.borrow().get(&key) {
            return Ok(e.clone());
        }
        let e = match lang {
            Some(tag) => {
                OcrEngine::TryCreateFromLanguage(&Language::CreateLanguage(&HSTRING::from(tag))?)?
            }
            None => OcrEngine::TryCreateFromUserProfileLanguages()?,
        };
        m.borrow_mut().insert(key, e.clone());
        Ok(e)
    })
}

/// The words OCR finds in `img`, boxes in `img` pixels divided by `scale`
/// (the caller upscaled by that much).
pub(crate) fn ocr(
    img: &RgbaImage,
    scale: f32,
    lang: Option<&str>,
) -> windows::core::Result<Vec<Word>> {
    let eng = engine(lang)?;
    let max = OcrEngine::MaxImageDimension().unwrap_or(10_000);
    if img.width() > max || img.height() > max {
        return Err(windows::core::Error::new(
            windows::core::HRESULT(0x8007_0057u32 as i32),
            "image larger than the OCR engine accepts",
        ));
    }
    // BGRA, as SoftwareBitmap wants it.
    let mut bgra = img.as_raw().clone();
    for p in bgra.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    let buf = CryptographicBuffer::CreateFromByteArray(&bgra)?;
    let bmp = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &buf,
        BitmapPixelFormat::Bgra8,
        img.width() as i32,
        img.height() as i32,
        BitmapAlphaMode::Premultiplied,
    )?;
    let result = eng.RecognizeAsync(&bmp)?.join()?;
    let mut words = Vec::new();
    for (li, line) in result.Lines()?.into_iter().enumerate() {
        for w in line.Words()? {
            let r = w.BoundingRect()?;
            words.push(Word {
                rect: Rect::new(r.X / scale, r.Y / scale, r.Width / scale, r.Height / scale),
                text: w.Text()?.to_string(),
                line: li,
            });
        }
    }
    Ok(words)
}

/// Waits up to `limit` for `cond`, checking every 100 ms.
pub(crate) fn wait_for<T>(limit: Duration, mut cond: impl FnMut() -> Option<T>) -> Option<T> {
    let end = Instant::now() + limit;
    loop {
        if let Some(v) = cond() {
            return Some(v);
        }
        if Instant::now() >= end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod click_tests {
    use super::click_lparam;

    #[test]
    fn the_click_position_packs_x_low_and_y_high() {
        assert_eq!(click_lparam(10, 20), (20 << 16) | 10);
        // A negative coordinate keeps its 16-bit two's complement.
        assert_eq!(click_lparam(-1, 0), 0xFFFF);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `type` and `click` reach a real window's controls without the
    /// keyboard: the form opens without taking focus, so if anything went
    /// through global input it would land elsewhere and the title would not
    /// change.
    #[test]
    #[ignore = "opens a real window"]
    fn type_and_click_reach_a_real_window_without_focus() {
        let script = r#"
Add-Type -AssemblyName System.Windows.Forms
Add-Type -ReferencedAssemblies System.Windows.Forms -TypeDefinition 'public class NoActivateForm : System.Windows.Forms.Form { protected override bool ShowWithoutActivation { get { return true; } } }'
$f = New-Object NoActivateForm
$f.Text = 'zerith-act-test'
$f.ShowInTaskbar = $false
$t = New-Object Windows.Forms.TextBox
$t.AccessibleName = 'Campo de teste'
$t.Top = 10; $t.Left = 10; $t.Width = 200
$b = New-Object Windows.Forms.Button
$b.Text = 'Confirmar'
$b.Top = 40; $b.Left = 10
$b.Add_Click({ $f.Text = 'zerith-act-test ok:' + $t.Text })
$f.Controls.Add($t); $f.Controls.Add($b)
[Windows.Forms.Application]::Run($f)
"#;
        let mut child = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", script])
            .spawn()
            .unwrap();
        let hwnd = wait_for(Duration::from_secs(30), || {
            windows()
                .into_iter()
                .find(|w| w.title == "zerith-act-test")
                .map(|w| w.hwnd)
        });
        let result = std::panic::catch_unwind(|| {
            let hwnd = hwnd.expect("the test form opened");
            let cancel = zerith_providers::Cancel::default();
            let typed = act(
                hwnd,
                "campo de teste",
                None,
                None,
                &Act::Type("olá 123"),
                &cancel,
            )
            .unwrap();
            assert!(matches!(typed, Acted::Done(ref s) if s.contains("7 caractere")));
            let missing = act(hwnd, "nada assim", None, None, &Act::Click, &cancel).unwrap();
            assert!(matches!(missing, Acted::NoMatch));
            let clicked = act(
                hwnd,
                "confirmar",
                Some(layout::ct::BUTTON),
                None,
                &Act::Click,
                &cancel,
            )
            .unwrap();
            assert!(matches!(clicked, Acted::Done(ref s) if s.starts_with("clicou em [button]")));
            wait_for(Duration::from_secs(5), || {
                windows()
                    .into_iter()
                    .find(|w| w.title.starts_with("zerith-act-test ok:"))
                    .map(|w| w.title)
            })
        });
        let _ = child.kill();
        let _ = child.wait();
        let title = result.unwrap();
        assert_eq!(title.as_deref(), Some("zerith-act-test ok:olá 123"));
    }

    /// A label with a click handler offers no UIA pattern: the click goes as
    /// a mouse message posted to its window, and the real cursor stays put.
    #[test]
    #[ignore = "opens a real window"]
    fn a_control_without_patterns_is_clicked_by_a_posted_message() {
        use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
        let script = r#"
Add-Type -AssemblyName System.Windows.Forms
Add-Type -ReferencedAssemblies System.Windows.Forms -TypeDefinition 'public class NoActivateForm : System.Windows.Forms.Form { protected override bool ShowWithoutActivation { get { return true; } } }'
$f = New-Object NoActivateForm
$f.Text = 'zerith-post-test'
$f.ShowInTaskbar = $false
$l = New-Object Windows.Forms.Label
$l.Text = 'No Centro'
$l.Top = 20; $l.Left = 20; $l.Width = 120
$l.Add_Click({ $f.Text = 'zerith-post-test ok' })
$f.Controls.Add($l)
[Windows.Forms.Application]::Run($f)
"#;
        let mut child = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", script])
            .spawn()
            .unwrap();
        let hwnd = wait_for(Duration::from_secs(30), || {
            windows()
                .into_iter()
                .find(|w| w.title == "zerith-post-test")
                .map(|w| w.hwnd)
        });
        let mut before = POINT::default();
        // SAFETY: writes the cursor position into a local.
        unsafe { GetCursorPos(&mut before).unwrap() };
        let result = std::panic::catch_unwind(|| {
            let hwnd = hwnd.expect("the test form opened");
            let clicked = act(
                hwnd,
                "no centro",
                None,
                None,
                &Act::Click,
                &zerith_providers::Cancel::default(),
            )
            .unwrap();
            let how = match clicked {
                Acted::Done(s) => s,
                Acted::Refused(s) => panic!("refused: {s}"),
                Acted::NoMatch => panic!("no match"),
            };
            println!("{how}");
            wait_for(Duration::from_secs(5), || {
                windows()
                    .into_iter()
                    .find(|w| w.title == "zerith-post-test ok")
                    .map(|w| w.title)
            })
        });
        let _ = child.kill();
        let _ = child.wait();
        assert!(result.unwrap().is_some(), "the label's click handler ran");
        let mut after = POINT::default();
        // SAFETY: as above.
        unsafe { GetCursorPos(&mut after).unwrap() };
        assert_eq!((before.x, before.y), (after.x, after.y), "the cursor moved");
    }

    /// The same on Chromium (the WebView2 engine): an SVG node with a click
    /// handler, the kind a network map draws.
    #[test]
    #[ignore = "opens a real Edge window"]
    fn an_svg_node_in_chromium_is_clicked_without_focus() {
        let dir = tempfile::tempdir().unwrap();
        let page = dir.path().join("map.html");
        std::fs::write(
            &page,
            r##"<!doctype html><title>zerith-svg-test</title>
<body style="margin:0"><svg width="400" height="200">
<circle cx="200" cy="100" r="40" fill="#8cf"/>
<text x="170" y="105" onclick="document.title='zerith-svg-test ok'">No Centro</text>
</svg></body>"##,
        )
        .unwrap();
        let profile = dir.path().join("profile");
        let mut child = std::process::Command::new(
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        )
        .arg(format!("--user-data-dir={}", profile.display()))
        .args([
            "--no-first-run",
            "--window-size=500,320",
            "--window-position=40,40",
        ])
        .arg(format!(
            "--app=file:///{}",
            page.display().to_string().replace('\\', "/")
        ))
        .spawn()
        .unwrap();
        let hwnd = wait_for(Duration::from_secs(30), || {
            windows()
                .into_iter()
                .find(|w| w.title.starts_with("zerith-svg-test"))
                .map(|w| w.hwnd)
        });
        let result = std::panic::catch_unwind(|| {
            let hwnd = hwnd.expect("the Edge window opened");
            std::thread::sleep(Duration::from_millis(800));
            let clicked = act(
                hwnd,
                "no centro",
                None,
                None,
                &Act::Click,
                &zerith_providers::Cancel::default(),
            )
            .unwrap();
            let how = match clicked {
                Acted::Done(s) => s,
                Acted::Refused(s) => panic!("refused: {s}"),
                Acted::NoMatch => panic!("no match"),
            };
            println!("{how}");
            wait_for(Duration::from_secs(5), || {
                windows()
                    .into_iter()
                    .find(|w| w.title.starts_with("zerith-svg-test ok"))
                    .map(|w| w.title)
            })
        });
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/T", "/PID", &child.id().to_string()])
            .output();
        let _ = child.wait();
        assert!(
            result.unwrap().is_some(),
            "the SVG node's click handler ran"
        );
    }

    /// The second `desktop_inspect launch` of a run crashed the process
    /// (0xC0000005 in the OCR factory): the tool thread that first made an
    /// engine had left COM, the apartment went away with the OCR DLL, and the
    /// factory the `windows` crate cached process-wide pointed at freed code.
    #[test]
    fn ocr_still_works_after_the_first_ocr_thread_left_com() {
        use windows::Win32::System::Com::CoUninitialize;
        let first = std::thread::spawn(|| {
            // SAFETY: balanced init/uninit on this thread, as a pool thread
            // that retires would leave it.
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            let made = engine(None).is_ok();
            ENGINES.with(|m| m.borrow_mut().clear());
            // SAFETY: pairs the init above; the engine was released first.
            unsafe { CoUninitialize() };
            made
        })
        .join()
        .unwrap();
        // A new thread, a new apartment: this call jumped into the unloaded
        // DLL before the fix.
        let again = std::thread::spawn(|| {
            // SAFETY: COM init on a fresh thread, as `uia_new` does.
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            engine(None).is_ok()
        })
        .join()
        .unwrap();
        assert_eq!(first, again, "the engine must still be available");
    }

    #[test]
    fn crop_rect_stays_in_bounds_when_frame_moves_past_bitmap() {
        let full = RECT {
            left: 100,
            top: 100,
            right: 500,
            bottom: 400,
        };
        let moved = RECT {
            left: 700,
            top: 600,
            right: 1100,
            bottom: 900,
        };
        let (fx, fy, fw, fh) = crop_rect(400, 300, full, moved);
        assert!(fx + fw <= 400);
        assert!(fy + fh <= 300);
        assert!(fw >= 1 && fh >= 1);
    }

    #[test]
    fn capture_screen_rejects_empty_and_oversized_rects() {
        for r in [
            RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 100,
            },
            RECT {
                left: 50,
                top: 50,
                right: 10,
                bottom: 100,
            },
            RECT {
                left: 0,
                top: 0,
                right: 20_000,
                bottom: 100,
            },
        ] {
            assert!(capture_screen(r).is_none());
        }
    }
}
