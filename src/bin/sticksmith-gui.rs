//! sticksmith-gui: small native dialog to write an ISO/IMG to a USB drive.
//! Usage: sticksmith-gui.exe [--no-elevate] [IMAGE]
#![windows_subsystem = "windows"]
#![allow(non_snake_case)]

use std::cell::{Cell, RefCell};
use std::ffi::{c_void, OsString};
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use sticksmith::copy::Cancelled;
use sticksmith::win::{self, DiskInfo};
use sticksmith::plan::{self, FileSystem, Layout, FAT32_PART_MAX, MIB};
use sticksmith::writer::{
    self, human_size, BiosBoot, BootTarget, FileCopyInfo, ImageKind, Mode, Options, Phase, WriteSummary,
};

use windows_sys::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontIndirectW, DeleteObject, GetSysColor, GetSysColorBrush, SetBkMode, SetTextColor, HDC,
    HFONT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, OPENFILENAMEW};
use windows_sys::Win32::UI::Controls::{InitCommonControlsEx, INITCOMMONCONTROLSEX};
use windows_sys::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi, SystemParametersInfoForDpi,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SHELLEXECUTEINFOW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetMessageW, IsDialogMessageW, KillTimer, LoadCursorW, LoadIconW,
    MessageBoxW, MoveWindow, PostMessageW, PostQuitMessage, RegisterClassExW, SendMessageW,
    SetTimer, SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage, HMENU, IDC_ARROW, MSG,
    NONCLIENTMETRICSW, WNDCLASSEXW,
};

// ---- numeric constants (kept local so their integer types are unambiguous) ----
const WS_CHILD: u32 = 0x4000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const WS_TABSTOP: u32 = 0x0001_0000;
const WS_GROUP: u32 = 0x0002_0000;
const WS_CAPTION: u32 = 0x00C0_0000;
const WS_SYSMENU: u32 = 0x0008_0000;
const WS_MINIMIZEBOX: u32 = 0x0002_0000;
const WS_CLIPCHILDREN: u32 = 0x0200_0000;
const WS_VSCROLL: u32 = 0x0020_0000;
const BS_PUSHBUTTON: u32 = 0;
const BS_DEFPUSHBUTTON: u32 = 1;
const BS_AUTOCHECKBOX: u32 = 3;
const SS_LEFT: u32 = 0;
const SS_PATHELLIPSIS: u32 = 0x8000;
const SS_SUNKEN: u32 = 0x1000;
const SS_CENTERIMAGE: u32 = 0x200;
const CBS_DROPDOWNLIST: u32 = 3;
const CBS_HASSTRINGS: u32 = 0x200;

const WM_CREATE: u32 = 0x0001;
const WM_DESTROY: u32 = 0x0002;
const WM_CLOSE: u32 = 0x0010;
const WM_SETFONT: u32 = 0x0030;
const WM_COMMAND: u32 = 0x0111;
const WM_TIMER: u32 = 0x0113;
const WM_CTLCOLORSTATIC: u32 = 0x0138;
const WM_DEVICECHANGE: u32 = 0x0219;
const WM_DPICHANGED: u32 = 0x02E0;
const WM_APP_DONE: u32 = 0x8001;
const WM_APP_INSPECT: u32 = 0x8002;
const WM_APP_SCAN: u32 = 0x8003;
const BN_CLICKED: u32 = 0;

const CB_ADDSTRING: u32 = 0x0143;
const CB_GETCURSEL: u32 = 0x0147;
const CB_RESETCONTENT: u32 = 0x014B;
const CB_SETCURSEL: u32 = 0x014E;
const CBN_SELCHANGE: u32 = 1;
const BM_GETCHECK: u32 = 0x00F0;
const BM_SETCHECK: u32 = 0x00F1;
const PBM_SETPOS: u32 = 0x0402;
const PBM_SETRANGE32: u32 = 0x0406;

const MB_OK: u32 = 0;
const MB_YESNO: u32 = 4;
const MB_ICONERROR: u32 = 0x10;
const MB_ICONWARNING: u32 = 0x30;
const MB_ICONINFORMATION: u32 = 0x40;
const MB_DEFBUTTON2: u32 = 0x100;
const IDYES: i32 = 6;
const COLOR_WINDOWTEXT: i32 = 8;
const COLOR_BTNFACE: i32 = 15;
const OFN_HIDEREADONLY: u32 = 0x4;
const OFN_PATHMUSTEXIST: u32 = 0x800;
const OFN_FILEMUSTEXIST: u32 = 0x1000;
const SWP_NOZORDER: u32 = 0x4;
const SWP_NOACTIVATE: u32 = 0x10;
const SPI_GETNONCLIENTMETRICS: u32 = 41;
const ICC_PROGRESS_CLASS: u32 = 0x20;
const ERROR_CANCELLED: u32 = 1223;
const SW_SHOWNORMAL: i32 = 1;
const TRANSPARENT: i32 = 1;

const ID_BROWSE: i32 = 101;
const ID_COMBO: i32 = 102;
const ID_VERIFY: i32 = 103;
const ID_FS: i32 = 104;
const ID_COPY: i32 = 105;
const ID_WRITE: i32 = 1; // IDOK
const ID_CLOSE: i32 = 2; // IDCANCEL

const TIMER_PROGRESS: usize = 1;
const TIMER_DEVICE: usize = 2;

const TITLE: &str = "Write image to USB drive";
const CLIENT_W: i32 = 480;
const CLIENT_H: i32 = 458;

// ---- helpers ----
fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..end]).to_string_lossy().into_owned()
}

fn set_text(h: HWND, s: &str) {
    let ws = w(s);
    // SAFETY: h is a window handle owned by this thread; ws is NUL-terminated.
    unsafe { SetWindowTextW(h, ws.as_ptr()) };
}

fn msg_box(owner: HWND, text: &str, flags: u32) -> i32 {
    let (t, c) = (w(text), w(TITLE));
    // SAFETY: both strings are NUL-terminated.
    unsafe { MessageBoxW(owner, t.as_ptr(), c.as_ptr(), flags) }
}

fn enable(h: HWND, on: bool) {
    // SAFETY: plain window handle call.
    unsafe { EnableWindow(h, on as i32) };
}

// ---- state ----
struct Shared {
    phase: AtomicU8,
    done: AtomicU64,
    total: AtomicU64,
    cancel: AtomicBool,
    result: Mutex<Option<anyhow::Result<WriteSummary>>>,
    /// Result of the latest image inspection, tagged with its generation.
    inspect: Mutex<Option<(u32, anyhow::Result<ImageKind>)>>,
    inspect_gen: AtomicU32,
    /// Result of a file-copy scan (copy forced on an image not detected as one).
    scan: Mutex<Option<(u32, anyhow::Result<FileCopyInfo>)>>,
}

enum KindState {
    None,
    Checking,
    Ready(ImageKind),
    Failed(String),
}

/// File-copy scan of an image whose detection chose raw (only when the user ticks the box).
enum ScanState {
    None,
    Checking,
    Ready(FileCopyInfo),
    Failed(String),
}

/// What the dialog shows for the current image and choices.
#[derive(Default)]
struct View {
    /// Line under the image path: the plan, or the problem that blocks it.
    info: String,
    info_error: bool,
    /// Red warning (raw Windows image, forced file copy, unrecognized image).
    warning: String,
    /// Grey note: what the boot target does, or the boot caveat of an exFAT-only layout.
    note: String,
    /// The image can be written with the current choices.
    ready: bool,
    /// Write as a file copy.
    copy: bool,
    /// The image is a Windows installer, so the boot target dropdown applies.
    windows: bool,
    /// One FAT32 partition on a drive above the FAT32 size limit (the rest stays unused).
    fat_cap: bool,
    /// The partitions of a file copy.
    layout: Option<Layout>,
    checking: bool,
}

struct Ctl {
    image_lbl: Cell<HWND>,
    path: Cell<HWND>,
    size: Cell<HWND>,
    info: Cell<HWND>,
    browse: Cell<HWND>,
    target_lbl: Cell<HWND>,
    combo: Cell<HWND>,
    copy: Cell<HWND>,
    verify: Cell<HWND>,
    fs_lbl: Cell<HWND>,
    fs_combo: Cell<HWND>,
    warn: Cell<HWND>,
    boot: Cell<HWND>,
    note: Cell<HWND>,
    status: Cell<HWND>,
    progress: Cell<HWND>,
    write: Cell<HWND>,
    close: Cell<HWND>,
}

struct App {
    hwnd: Cell<HWND>,
    ctl: Ctl,
    dpi: Cell<u32>,
    font: Cell<HFONT>,
    elevated: bool,
    image: RefCell<Option<PathBuf>>,
    image_len: Cell<u64>,
    kind: RefCell<KindState>,
    scan: RefCell<ScanState>,
    info_error: Cell<bool>,
    /// The first notice line holds the red warning (otherwise it holds the grey note).
    boot_red: Cell<bool>,
    targets: RefCell<Vec<DiskInfo>>,
    notice: RefCell<String>,
    busy: Cell<bool>,
    closing: Cell<bool>,
    shared: Arc<Shared>,
    worker: RefCell<Option<JoinHandle<()>>>,
    phase_start: Cell<(u8, Instant)>,
}

static CHILD_NOT_ELEVATED: AtomicBool = AtomicBool::new(false);
const ELEVATED_MARKER: &str = "--elevated-child";

static APP: AtomicPtr<App> = AtomicPtr::new(null_mut());

fn app() -> Option<&'static App> {
    // SAFETY: the pointer is set once to a leaked Box<App> and only used on the UI thread.
    unsafe { APP.load(Ordering::Acquire).as_ref() }
}

impl App {
    fn controls(&self) -> [HWND; 18] {
        let c = &self.ctl;
        [
            c.image_lbl.get(),
            c.path.get(),
            c.size.get(),
            c.info.get(),
            c.browse.get(),
            c.target_lbl.get(),
            c.combo.get(),
            c.copy.get(),
            c.verify.get(),
            c.fs_lbl.get(),
            c.fs_combo.get(),
            c.warn.get(),
            c.boot.get(),
            c.note.get(),
            c.status.get(),
            c.progress.get(),
            c.write.get(),
            c.close.get(),
        ]
    }

    fn s(&self, v: i32) -> i32 {
        ((v as i64 * self.dpi.get() as i64 + 48) / 96) as i32
    }
}

// ---- entry ----
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let no_elevate = args.iter().any(|a| a == "--no-elevate");
    let image = args.iter().find(|a| !a.starts_with("--")).map(PathBuf::from);
    let elevated = win::is_elevated().unwrap_or(false);

    let is_child = args.iter().any(|a| a == ELEVATED_MARKER);
    if !elevated && is_child {
        // Relaunch did not yield admin rights: do not loop, just run unelevated.
        CHILD_NOT_ELEVATED.store(true, Ordering::Relaxed);
    } else if !elevated && !no_elevate {
        let mut child_args: Vec<String> = args.clone();
        child_args.push(ELEVATED_MARKER.to_string());
        relaunch_elevated(&child_args);
        return;
    }

    // SAFETY: standard Win32 window setup and message loop on the main thread.
    unsafe { run(elevated, image) }
}

fn relaunch_elevated(args: &[String]) {
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            msg_box(null_mut(), &format!("Cannot determine program path: {e}"), MB_OK | MB_ICONERROR);
            return;
        }
    };
    let file: Vec<u16> = exe.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let params = w(&args.iter().map(|a| format!("\"{a}\"")).collect::<Vec<_>>().join(" "));
    let verb = w("runas");
    // SAFETY: SHELLEXECUTEINFOW is plain data; zeroed is a valid initial state and the
    // string pointers outlive the call.
    unsafe {
        let mut sei: SHELLEXECUTEINFOW = zeroed();
        sei.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        sei.lpVerb = verb.as_ptr();
        sei.lpFile = file.as_ptr();
        sei.lpParameters = params.as_ptr();
        sei.nShow = SW_SHOWNORMAL;
        if ShellExecuteExW(&mut sei) == 0 {
            let err = GetLastError();
            if err != ERROR_CANCELLED {
                msg_box(
                    null_mut(),
                    &format!("Could not start the elevated process (error {err})."),
                    MB_OK | MB_ICONERROR,
                );
            }
        }
    }
}

#[allow(clippy::manual_dangling_ptr)] // MAKEINTRESOURCE(1)
unsafe fn run(elevated: bool, image: Option<PathBuf>) {
    let icc = INITCOMMONCONTROLSEX {
        dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_PROGRESS_CLASS,
    };
    InitCommonControlsEx(&icc);

    let app = Box::new(App {
        hwnd: Cell::new(null_mut()),
        ctl: Ctl {
            image_lbl: Cell::new(null_mut()),
            path: Cell::new(null_mut()),
            size: Cell::new(null_mut()),
            info: Cell::new(null_mut()),
            browse: Cell::new(null_mut()),
            target_lbl: Cell::new(null_mut()),
            combo: Cell::new(null_mut()),
            copy: Cell::new(null_mut()),
            verify: Cell::new(null_mut()),
            fs_lbl: Cell::new(null_mut()),
            fs_combo: Cell::new(null_mut()),
            warn: Cell::new(null_mut()),
            boot: Cell::new(null_mut()),
            note: Cell::new(null_mut()),
            status: Cell::new(null_mut()),
            progress: Cell::new(null_mut()),
            write: Cell::new(null_mut()),
            close: Cell::new(null_mut()),
        },
        dpi: Cell::new(96),
        font: Cell::new(null_mut()),
        elevated,
        image: RefCell::new(None),
        image_len: Cell::new(0),
        kind: RefCell::new(KindState::None),
        scan: RefCell::new(ScanState::None),
        info_error: Cell::new(false),
        boot_red: Cell::new(false),
        targets: RefCell::new(Vec::new()),
        notice: RefCell::new(String::new()),
        busy: Cell::new(false),
        closing: Cell::new(false),
        shared: Arc::new(Shared {
            phase: AtomicU8::new(0),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            cancel: AtomicBool::new(false),
            result: Mutex::new(None),
            inspect: Mutex::new(None),
            inspect_gen: AtomicU32::new(0),
            scan: Mutex::new(None),
        }),
        worker: RefCell::new(None),
        phase_start: Cell::new((255, Instant::now())),
    });
    APP.store(Box::into_raw(app), Ordering::Release);
    let app = app_ref();

    let hinst = GetModuleHandleW(null());
    let class_name = w("SticksmithWindow");
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(wndproc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinst,
        hIcon: LoadIconW(hinst, 1usize as *const u16),
        hCursor: LoadCursorW(null_mut(), IDC_ARROW),
        hbrBackground: (COLOR_BTNFACE as usize + 1) as *mut c_void,
        lpszMenuName: null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: LoadIconW(hinst, 1usize as *const u16),
    };
    if RegisterClassExW(&wc) == 0 {
        msg_box(null_mut(), "Cannot register the window class.", MB_OK | MB_ICONERROR);
        return;
    }

    let title = w(TITLE);
    let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
    let hwnd = CreateWindowExW(
        0,
        class_name.as_ptr(),
        title.as_ptr(),
        style,
        0,
        0,
        100,
        100,
        null_mut(),
        null_mut(),
        hinst,
        null(),
    );
    if hwnd.is_null() {
        msg_box(null_mut(), "Cannot create the window.", MB_OK | MB_ICONERROR);
        return;
    }

    // DPI-aware sizing and centring.
    let dpi = GetDpiForWindow(hwnd);
    app.dpi.set(if dpi == 0 { 96 } else { dpi });
    apply_font(app);
    layout(app);
    let mut rc = RECT { left: 0, top: 0, right: app.s(CLIENT_W), bottom: app.s(CLIENT_H) };
    AdjustWindowRectExForDpi(&mut rc, style, 0, 0, app.dpi.get());
    let (ww, wh) = (rc.right - rc.left, rc.bottom - rc.top);
    let sw = GetSystemMetricsForDpi(0, app.dpi.get());
    let sh = GetSystemMetricsForDpi(1, app.dpi.get());
    SetWindowPos(hwnd, null_mut(), (sw - ww) / 2, (sh - wh) / 2, ww, wh, SWP_NOZORDER);

    if let Some(p) = image {
        set_image(app, p);
    } else {
        refresh_targets(app);
        update_state(app);
    }
    ShowWindow(hwnd, SW_SHOWNORMAL);

    let mut msg: MSG = zeroed();
    while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
        if IsDialogMessageW(hwnd, &msg) == 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn app_ref() -> &'static App {
    app().expect("app initialised")
}

// ---- controls / layout ----
unsafe fn child(parent: HWND, class: &str, text: &str, style: u32, id: i32) -> HWND {
    let (c, t) = (w(class), w(text));
    CreateWindowExW(
        0,
        c.as_ptr(),
        t.as_ptr(),
        WS_CHILD | WS_VISIBLE | style,
        0,
        0,
        0,
        0,
        parent,
        id as usize as HMENU,
        GetModuleHandleW(null()),
        null(),
    )
}

unsafe fn create_controls(app: &App, hwnd: HWND) {
    app.hwnd.set(hwnd);
    let c = &app.ctl;
    c.image_lbl.set(child(hwnd, "STATIC", "Image file:", SS_LEFT, -1));
    c.path.set(child(hwnd, "STATIC", "", SS_PATHELLIPSIS | SS_SUNKEN | SS_CENTERIMAGE, -1));
    c.size.set(child(hwnd, "STATIC", "", SS_LEFT, -1));
    c.info.set(child(hwnd, "STATIC", "", SS_LEFT, -1));
    c.browse.set(child(hwnd, "BUTTON", "Browse\u{2026}", WS_TABSTOP | BS_PUSHBUTTON, ID_BROWSE));
    c.target_lbl.set(child(hwnd, "STATIC", "Target drive:", SS_LEFT, -1));
    c.combo.set(child(
        hwnd,
        "COMBOBOX",
        "",
        WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST | CBS_HASSTRINGS,
        ID_COMBO,
    ));
    c.copy.set(child(hwnd, "BUTTON", "Copy files (Windows installer)", WS_TABSTOP | BS_AUTOCHECKBOX, ID_COPY));
    c.fs_lbl.set(child(hwnd, "STATIC", "Boot target:", SS_LEFT, -1));
    c.fs_combo.set(child(
        hwnd,
        "COMBOBOX",
        "",
        WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST | CBS_HASSTRINGS,
        ID_FS,
    ));
    for t in BootTarget::ALL {
        let l = w(t.ui_label());
        SendMessageW(c.fs_combo.get(), CB_ADDSTRING, 0, l.as_ptr() as LPARAM);
    }
    // Index 0 is the default (UEFI).
    SendMessageW(c.fs_combo.get(), CB_SETCURSEL, 0, 0);
    c.verify.set(child(hwnd, "BUTTON", "Verify after writing", WS_TABSTOP | BS_AUTOCHECKBOX, ID_VERIFY));
    SendMessageW(c.verify.get(), BM_SETCHECK, 1, 0);
    c.warn.set(child(hwnd, "STATIC", "All data on the selected drive will be erased.", SS_LEFT, -1));
    c.boot.set(child(hwnd, "STATIC", "", SS_LEFT, -1));
    c.note.set(child(hwnd, "STATIC", "", SS_LEFT, -1));
    c.status.set(child(hwnd, "STATIC", "", SS_LEFT, -1));
    c.progress.set(child(hwnd, "msctls_progress32", "", 0, -1));
    SendMessageW(c.progress.get(), PBM_SETRANGE32, 0, 1000);
    c.write.set(child(hwnd, "BUTTON", "Write", WS_TABSTOP | WS_GROUP | BS_DEFPUSHBUTTON, ID_WRITE));
    c.close.set(child(hwnd, "BUTTON", "Close", WS_TABSTOP | BS_PUSHBUTTON, ID_CLOSE));
}

unsafe fn layout(app: &App) {
    // (x, y, w, h) at 96 DPI, same order as App::controls().
    let rects: [(i32, i32, i32, i32); 18] = [
        (16, 16, 448, 18),    // image label
        (16, 36, 336, 24),    // path
        (16, 64, 448, 18),    // size
        (16, 84, 448, 36),    // info (plan / problem)
        (364, 34, 100, 28),   // browse
        (16, 130, 448, 18),   // target label
        (16, 150, 448, 240),  // target combo
        (16, 184, 260, 22),   // copy files checkbox
        (300, 184, 164, 22),  // verify
        (34, 216, 76, 18),    // boot target label (indented under the checkbox)
        (110, 212, 354, 120), // boot target combo
        (16, 246, 448, 36),   // erase warning
        (16, 282, 448, 36),   // red warning, or the boot note when there is no warning
        (16, 318, 448, 36),   // boot note when there is a warning
        (16, 360, 448, 18),   // status
        (16, 384, 448, 20),   // progress
        (264, 418, 96, 28),   // write
        (368, 418, 96, 28),   // close
    ];
    for (h, (x, y, ww, hh)) in app.controls().iter().zip(rects) {
        MoveWindow(*h, app.s(x), app.s(y), app.s(ww), app.s(hh), 1);
    }
}

unsafe fn apply_font(app: &App) {
    let mut ncm: NONCLIENTMETRICSW = zeroed();
    ncm.cbSize = size_of::<NONCLIENTMETRICSW>() as u32;
    if SystemParametersInfoForDpi(
        SPI_GETNONCLIENTMETRICS,
        ncm.cbSize,
        &mut ncm as *mut NONCLIENTMETRICSW as *mut c_void,
        0,
        app.dpi.get(),
    ) == 0
    {
        return;
    }
    let font = CreateFontIndirectW(&ncm.lfMessageFont);
    if font.is_null() {
        return;
    }
    for h in app.controls() {
        SendMessageW(h, WM_SETFONT, font as usize, 1);
    }
    let old = app.font.replace(font);
    if !old.is_null() {
        DeleteObject(old);
    }
}

// ---- state updates ----
fn set_image(app: &App, path: PathBuf) {
    app.notice.borrow_mut().clear();
    *app.scan.borrow_mut() = ScanState::None;
    match writer::image_len(&path) {
        Ok(len) => {
            app.image_len.set(len);
            set_text(app.ctl.path.get(), &path.display().to_string());
            set_text(app.ctl.size.get(), &format!("Size: {}", human_size(len)));
            *app.image.borrow_mut() = Some(path.clone());
            start_inspect(app, path);
        }
        Err(e) => {
            *app.image.borrow_mut() = None;
            // Invalidate any inspection or scan still running for the previous image.
            app.shared.inspect_gen.fetch_add(1, Ordering::SeqCst);
            *app.kind.borrow_mut() = KindState::None;
            set_text(app.ctl.path.get(), "");
            set_text(app.ctl.size.get(), "");
            *app.notice.borrow_mut() = format!("{e:#}");
        }
    }
    // SAFETY: window handle call on the UI thread.
    unsafe { SendMessageW(app.ctl.progress.get(), PBM_SETPOS, 0, 0) };
    refresh_targets(app);
    update_state(app);
}

/// Inspect the image on a worker thread (mounting a Windows ISO takes a few seconds).
fn start_inspect(app: &App, path: PathBuf) {
    *app.kind.borrow_mut() = KindState::Checking;
    let shared = app.shared.clone();
    let generation = shared.inspect_gen.fetch_add(1, Ordering::SeqCst) + 1;
    *shared.inspect.lock().unwrap() = None;
    let hwnd_raw = app.hwnd.get() as isize;
    std::thread::spawn(move || {
        let res = writer::inspect(&path);
        if shared.inspect_gen.load(Ordering::SeqCst) == generation {
            *shared.inspect.lock().unwrap() = Some((generation, res));
            // SAFETY: PostMessageW is safe to call from any thread.
            unsafe { PostMessageW(hwnd_raw as HWND, WM_APP_INSPECT, 0, 0) };
        }
    });
}

fn on_inspected(app: &App) {
    let Some((generation, res)) = app.shared.inspect.lock().unwrap().take() else { return };
    if generation != app.shared.inspect_gen.load(Ordering::SeqCst) {
        return;
    }
    // Tick "Copy files" when the image was detected as a Windows setup (or other
    // non-hybrid UEFI) image; the user can change it.
    let auto = matches!(&res, Ok(k) if plan::auto_copy(k));
    // SAFETY: window handle call on the UI thread.
    unsafe { SendMessageW(app.ctl.copy.get(), BM_SETCHECK, auto as usize, 0) };
    *app.kind.borrow_mut() = match res {
        Ok(k) => KindState::Ready(k),
        Err(e) => KindState::Failed(format!("{e:#}")),
    };
    update_state(app);
}

/// Scan the image's files on a worker thread when the user forces a file copy.
fn start_scan(app: &App) {
    let Some(path) = app.image.borrow().clone() else { return };
    *app.scan.borrow_mut() = ScanState::Checking;
    let shared = app.shared.clone();
    let generation = shared.inspect_gen.load(Ordering::SeqCst);
    *shared.scan.lock().unwrap() = None;
    let hwnd_raw = app.hwnd.get() as isize;
    std::thread::spawn(move || {
        let res = writer::scan_for_copy(&path);
        if shared.inspect_gen.load(Ordering::SeqCst) == generation {
            *shared.scan.lock().unwrap() = Some((generation, res));
            // SAFETY: PostMessageW is safe to call from any thread.
            unsafe { PostMessageW(hwnd_raw as HWND, WM_APP_SCAN, 0, 0) };
        }
    });
}

fn on_scanned(app: &App) {
    let Some((generation, res)) = app.shared.scan.lock().unwrap().take() else { return };
    if generation != app.shared.inspect_gen.load(Ordering::SeqCst) {
        return;
    }
    *app.scan.borrow_mut() = match res {
        Ok(i) => ScanState::Ready(i),
        Err(e) => ScanState::Failed(format!("{e:#}")),
    };
    update_state(app);
}

fn on_copy_clicked(app: &App) {
    let need_scan = copy_checked(app)
        && matches!(*app.scan.borrow(), ScanState::None)
        && matches!(&*app.kind.borrow(), KindState::Ready(k) if !plan::auto_copy(k));
    if need_scan {
        start_scan(app);
    }
    update_state(app);
}

fn copy_checked(app: &App) -> bool {
    // SAFETY: window handle call on the UI thread.
    unsafe { SendMessageW(app.ctl.copy.get(), BM_GETCHECK, 0, 0) == 1 }
}

/// Plan, warnings and readiness for the current image, checkbox and boot target.
fn view(app: &App) -> View {
    let mut v = View::default();
    let kind_state = app.kind.borrow();
    let kind = match &*kind_state {
        KindState::None => return v,
        KindState::Checking => {
            v.info = "Checking image\u{2026}".to_string();
            v.checking = true;
            return v;
        }
        KindState::Failed(msg) => {
            v.info = msg.clone();
            v.info_error = true;
            return v;
        }
        KindState::Ready(k) => k,
    };
    if !copy_checked(app) {
        v.info = if matches!(kind, ImageKind::Hybrid) {
            "Hybrid image: it will be written byte for byte."
        } else {
            "The image will be written raw, byte for byte."
        }
        .to_string();
        v.warning = plan::mode_warning(kind, false, None).unwrap_or_default().to_string();
        v.ready = true;
        return v;
    }
    let scan = app.scan.borrow();
    let info: &FileCopyInfo = match (kind, &*scan) {
        (ImageKind::FileCopy(i), _) => i,
        (_, ScanState::Ready(i)) => i,
        (_, ScanState::Failed(msg)) => {
            v.info = msg.clone();
            v.info_error = true;
            return v;
        }
        (_, ScanState::None | ScanState::Checking) => {
            v.info = "Checking image\u{2026}".to_string();
            v.checking = true;
            return v;
        }
    };
    let target = selected_target(app);
    // Before a drive is chosen only the size-independent parts of the plan are shown.
    let disk_size = selected_disk(app).map(|d| d.size);
    v.copy = true;
    v.windows = info.windows;
    v.warning = plan::mode_warning(kind, true, Some(info)).unwrap_or_default().to_string();
    match plan::plan_layout(info, target, disk_size.unwrap_or(u64::MAX / 2)) {
        Ok(l) => {
            v.info = l.describe(info);
            v.ready = true;
            v.note = if info.windows { target.note().to_string() } else { l.warning.clone().unwrap_or_default() };
            v.fat_cap = l.parts.len() == 1
                && l.parts[0].fs == FileSystem::Fat32
                && disk_size.is_some_and(|n| n > FAT32_PART_MAX + 2 * MIB);
            v.layout = Some(l);
        }
        Err(e) => {
            v.info = format!("{e:#}");
            v.info_error = true;
        }
    }
    v
}

/// Boot target chosen in the dropdown (order of `BootTarget::ALL`).
fn selected_target(app: &App) -> BootTarget {
    // SAFETY: window handle call on the UI thread.
    let idx = unsafe { SendMessageW(app.ctl.fs_combo.get(), CB_GETCURSEL, 0, 0) };
    usize::try_from(idx)
        .ok()
        .and_then(|i| BootTarget::ALL.get(i).copied())
        .unwrap_or_default()
}

fn disk_label(d: &DiskInfo) -> String {
    let letters = if d.letters.is_empty() { "(no letter)".to_string() } else { d.letters.join(", ") };
    format!("{letters}  {} \u{2014} {} (Disk {})", d.model, human_size(d.size), d.number)
}

fn selected_disk(app: &App) -> Option<DiskInfo> {
    // SAFETY: window handle call on the UI thread.
    let idx = unsafe { SendMessageW(app.ctl.combo.get(), CB_GETCURSEL, 0, 0) };
    if idx < 0 {
        return None;
    }
    app.targets.borrow().get(idx as usize).cloned()
}

fn refresh_targets(app: &App) {
    let prev = selected_disk(app).map(|d| d.number);
    let image = app.image.borrow().clone();
    let list = match image {
        None => Vec::new(),
        Some(p) => match writer::eligible_targets(&p) {
            Ok(l) => l,
            Err(e) => {
                *app.notice.borrow_mut() = format!("{e:#}");
                Vec::new()
            }
        },
    };
    let combo = app.ctl.combo.get();
    // SAFETY: window handle calls on the UI thread; strings are NUL-terminated.
    unsafe {
        SendMessageW(combo, CB_RESETCONTENT, 0, 0);
        for d in &list {
            let label = w(&disk_label(d));
            SendMessageW(combo, CB_ADDSTRING, 0, label.as_ptr() as LPARAM);
        }
        let sel = prev.and_then(|n| list.iter().position(|d| d.number == n)).unwrap_or(0);
        if !list.is_empty() {
            SendMessageW(combo, CB_SETCURSEL, sel, 0);
        }
    }
    *app.targets.borrow_mut() = list;
}

fn update_state(app: &App) {
    if app.busy.get() {
        return;
    }
    let has_image = app.image.borrow().is_some();
    let n = app.targets.borrow().len();
    let notice = app.notice.borrow().clone();
    let v = view(app);
    app.info_error.set(v.info_error);
    set_text(app.ctl.info.get(), &v.info);
    // Two notice lines: the red warning first, then the grey boot note. Without a warning
    // the note moves up so no empty line sits between them.
    let (first, second) = if v.warning.is_empty() { (&v.note, "") } else { (&v.warning, v.note.as_str()) };
    app.boot_red.set(!v.warning.is_empty());
    set_text(app.ctl.boot.get(), first);
    set_text(app.ctl.note.get(), second);
    let status = if !notice.is_empty() {
        notice
    } else if !app.elevated {
        if CHILD_NOT_ELEVATED.load(Ordering::Relaxed) {
            "Could not get administrator rights."
        } else {
            "Administrator rights are needed to write. Reopen from the right-click menu and accept the prompt."
        }.to_string()
    } else if !has_image {
        "Choose an image file.".to_string()
    } else if v.checking {
        "Checking image\u{2026}".to_string()
    } else if !v.ready {
        "This image cannot be written with these settings.".to_string()
    } else if n == 0 {
        "Insert a USB drive.".to_string()
    } else {
        "Ready.".to_string()
    };
    set_text(app.ctl.status.get(), &status);
    enable(app.ctl.write.get(), app.elevated && has_image && n > 0 && v.ready);
    let cap_note = if v.fat_cap {
        format!(" On drives larger than {0} only the first {0} is used (FAT32 limit).", human_size(FAT32_PART_MAX))
    } else {
        String::new()
    };
    set_text(app.ctl.warn.get(), &format!("All data on the selected drive will be erased.{cap_note}"));
    enable(app.ctl.combo.get(), n > 0);
    enable(app.ctl.browse.get(), true);
    enable(app.ctl.verify.get(), true);
    let kind_ready = matches!(*app.kind.borrow(), KindState::Ready(_));
    enable(app.ctl.copy.get(), kind_ready);
    // The boot target only matters for Windows installers.
    enable(app.ctl.fs_combo.get(), kind_ready && copy_checked(app) && v.windows);
    set_text(app.ctl.close.get(), "Close");
}

// ---- actions ----
fn browse(app: &App) {
    let mut buf = vec![0u16; 4096];
    let filter: Vec<u16> =
        "Disk images (*.iso;*.img)\0*.iso;*.img\0All files (*.*)\0*.*\0\0".encode_utf16().collect();
    let title = w("Select a disk image");
    // SAFETY: OPENFILENAMEW is plain data; all pointers outlive the call.
    let ok = unsafe {
        let mut ofn: OPENFILENAMEW = zeroed();
        ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = app.hwnd.get();
        ofn.lpstrFilter = filter.as_ptr();
        ofn.nFilterIndex = 1;
        ofn.lpstrFile = buf.as_mut_ptr();
        ofn.nMaxFile = buf.len() as u32;
        ofn.lpstrTitle = title.as_ptr();
        ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY;
        GetOpenFileNameW(&mut ofn) != 0
    };
    if ok {
        set_image(app, PathBuf::from(from_wide(&buf)));
    }
}

fn start_write(app: &App) {
    if app.busy.get() {
        return;
    }
    let Some(image) = app.image.borrow().clone() else { return };
    let Some(disk) = selected_disk(app) else { return };
    let hwnd = app.hwnd.get();
    let letters = if disk.letters.is_empty() { "(no drive letter)".to_string() } else { disk.letters.join(", ") };
    let name = image.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let v = view(app);
    if !v.ready {
        return;
    }
    let file_copy = v.copy;
    let target = selected_target(app);
    let mut text = format!(
        "All data on drive {letters} ({}, {}, Disk {}) will be erased.\n\n",
        disk.model,
        human_size(disk.size),
        disk.number
    );
    if let Some(l) = v.layout.as_ref().filter(|_| file_copy) {
        text.push_str(&format!(
            "The drive will be partitioned ({}) and formatted, and the files of \"{name}\" copied to it.
",
            l.format_text()
        ));
        if v.fat_cap {
            text.push_str(&format!(
                "On drives larger than {0} only the first {0} is used (FAT32 limit); the rest stays unallocated.
",
                human_size(FAT32_PART_MAX)
            ));
        }
        if let Some(w) = &l.warning {
            text.push_str(&format!("{w}
"));
        }
    } else {
        text.push_str(&format!("\"{name}\" will be written raw, byte for byte.\n"));
    }
    if !v.warning.is_empty() {
        text.push_str(&format!("\nWarning: {}\n", v.warning));
    }
    text.push_str("\nContinue?");
    if msg_box(hwnd, &text, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) != IDYES {
        return;
    }
    // SAFETY: window handle call on the UI thread.
    let verify = unsafe { SendMessageW(app.ctl.verify.get(), BM_GETCHECK, 0, 0) } == 1;
    app.notice.borrow_mut().clear();

    let shared = app.shared.clone();
    shared.phase.store(0, Ordering::Relaxed);
    shared.done.store(0, Ordering::Relaxed);
    shared.total.store(0, Ordering::Relaxed);
    shared.cancel.store(false, Ordering::Relaxed);
    *shared.result.lock().unwrap() = None;
    app.phase_start.set((255, Instant::now()));

    app.busy.set(true);
    enable(app.ctl.write.get(), false);
    enable(app.ctl.combo.get(), false);
    enable(app.ctl.browse.get(), false);
    enable(app.ctl.verify.get(), false);
    enable(app.ctl.copy.get(), false);
    enable(app.ctl.fs_combo.get(), false);
    set_text(app.ctl.close.get(), "Cancel");
    set_text(app.ctl.status.get(), "Starting\u{2026}");

    let hwnd_raw = hwnd as isize;
    let mode = if file_copy { Mode::FileCopy } else { Mode::Raw };
    let opts = Options { verify, allow_non_usb: false, mode, target };
    let handle = std::thread::spawn(move || {
        let res = writer::write_image(
            &image,
            &disk,
            &opts,
            |p, d, t| {
                shared.phase.store(
                    match p {
                        Phase::Writing => 0,
                        Phase::Verifying => 1,
                        Phase::Preparing => 2,
                        Phase::Finalizing => 3,
                        Phase::Copying => 4,
                        Phase::Splitting => 5,
                        Phase::Formatting => 6,
                        Phase::BootCode => 7,
                    },
                    Ordering::Relaxed,
                );
                shared.done.store(d, Ordering::Relaxed);
                shared.total.store(t, Ordering::Relaxed);
            },
            &shared.cancel,
        );
        *shared.result.lock().unwrap() = Some(res);
        // SAFETY: PostMessageW is safe to call from any thread.
        unsafe { PostMessageW(hwnd_raw as HWND, WM_APP_DONE, 0, 0) };
    });
    *app.worker.borrow_mut() = Some(handle);
    // SAFETY: timer on our own window.
    unsafe { SetTimer(hwnd, TIMER_PROGRESS, 100, None) };
}

fn update_progress(app: &App) {
    let sh = &app.shared;
    let done = sh.done.load(Ordering::Relaxed);
    let total = sh.total.load(Ordering::Relaxed);
    let phase = sh.phase.load(Ordering::Relaxed);
    let (ph, t0) = app.phase_start.get();
    let t0 = if ph != phase {
        let now = Instant::now();
        app.phase_start.set((phase, now));
        now
    } else {
        t0
    };
    let elapsed = t0.elapsed().as_secs_f64().max(0.001);
    let mbps = done as f64 / 1e6 / elapsed;
    let pct = (done * 100).checked_div(total).unwrap_or(0);
    let permille = (done * 1000).checked_div(total).unwrap_or(0);
    let verb = match phase {
        0 => "Writing",
        1 => "Verifying",
        2 => "Preparing drive",
        4 => "Copying files",
        5 => "Splitting install.wim",
        6 => "Partitioning and formatting",
        7 => "Installing BIOS boot code",
        // File-copy mode reports Finalizing with no total: the drive letter step.
        3 if total == 0 => "Assigning drive letter",
        _ => "Finalizing",
    };
    if sh.cancel.load(Ordering::Relaxed) {
        set_text(app.ctl.status.get(), "Cancelling\u{2026}");
    } else {
        let text = match phase {
            2 | 6 | 7 => format!("{verb}\u{2026}"),
            3 if total == 0 => format!("{verb}\u{2026}"),
            3 | 5 => format!("{verb}\u{2026} {pct}%"),
            _ => format!("{verb}\u{2026} {pct}%  ({mbps:.1} MB/s)"),
        };
        set_text(app.ctl.status.get(), &text);
    }
    // SAFETY: window handle call on the UI thread.
    unsafe { SendMessageW(app.ctl.progress.get(), PBM_SETPOS, permille as usize, 0) };
}

fn on_done(app: &App) {
    if let Some(h) = app.worker.borrow_mut().take() {
        let _ = h.join();
    }
    // SAFETY: timer on our own window.
    unsafe { KillTimer(app.hwnd.get(), TIMER_PROGRESS) };
    app.busy.set(false);
    let res = app
        .shared
        .result
        .lock()
        .unwrap()
        .take()
        .unwrap_or_else(|| Err(anyhow::anyhow!("the write thread stopped unexpectedly")));

    if app.closing.get() {
        // SAFETY: destroying our own window.
        unsafe { DestroyWindow(app.hwnd.get()) };
        return;
    }

    let mut popup: Option<(String, u32)> = None;
    match res {
        Ok(summary) => {
            *app.notice.borrow_mut() = "Done \u{2014} the drive is ready.".to_string();
            // SAFETY: window handle call on the UI thread.
            unsafe { SendMessageW(app.ctl.progress.get(), PBM_SETPOS, 1000, 0) };
            let msg = if summary.file_copy {
                format!("The drive is {}.", summary.ready_text())
            } else {
                "The image was written successfully.".to_string()
            };
            match &summary.bios_boot {
                Some(BiosBoot::Failed(_)) => {
                    *app.notice.borrow_mut() =
                        "Done, but the BIOS boot code could not be installed (UEFI PCs only).".to_string();
                    popup = Some((
                        format!("{msg}\n\n{}", summary.bios_boot.as_ref().map(BiosBoot::message).unwrap_or_default()),
                        MB_OK | MB_ICONWARNING,
                    ));
                }
                Some(b) => popup = Some((format!("{msg}\n\n{}", b.message()), MB_OK | MB_ICONINFORMATION)),
                None => popup = Some((msg, MB_OK | MB_ICONINFORMATION)),
            }
        }
        Err(e) if e.downcast_ref::<Cancelled>().is_some() => {
            *app.notice.borrow_mut() =
                "Cancelled. The drive is unusable until it is written again or reformatted.".to_string();
        }
        Err(e) => {
            *app.notice.borrow_mut() = "Failed.".to_string();
            popup = Some((format!("{e:#}"), MB_OK | MB_ICONERROR));
        }
    }
    // Keep the notice across the refresh.
    let notice = app.notice.borrow().clone();
    refresh_targets(app);
    *app.notice.borrow_mut() = notice;
    update_state(app);
    if let Some((text, flags)) = popup {
        msg_box(app.hwnd.get(), &text, flags);
    }
}

/// Ask whether to stop a running write. Returns true if cancellation was requested.
fn request_cancel(app: &App, closing: bool) -> bool {
    let text = "Stop writing? The drive will be unusable until it is written again or reformatted.";
    if msg_box(app.hwnd.get(), text, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) != IDYES {
        return false;
    }
    if app.busy.get() {
        app.shared.cancel.store(true, Ordering::Relaxed);
        if closing {
            app.closing.set(true);
        }
        enable(app.ctl.close.get(), false);
        set_text(app.ctl.status.get(), "Cancelling\u{2026}");
    } else if closing {
        // The write finished while the question was open.
        // SAFETY: destroying our own window.
        unsafe { DestroyWindow(app.hwnd.get()) };
    }
    true
}

// ---- window procedure ----
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(app) = app() else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    match msg {
        WM_CREATE => {
            create_controls(app, hwnd);
            0
        }
        WM_COMMAND => {
            let id = (wp & 0xFFFF) as i32;
            let code = ((wp >> 16) & 0xFFFF) as u32;
            match id {
                ID_BROWSE => browse(app),
                ID_COMBO if code == CBN_SELCHANGE => {
                    app.notice.borrow_mut().clear();
                    update_state(app);
                }
                ID_FS if code == CBN_SELCHANGE => update_state(app),
                ID_COPY if code == BN_CLICKED => on_copy_clicked(app),
                ID_WRITE => start_write(app),
                ID_CLOSE => {
                    if app.busy.get() {
                        request_cancel(app, false);
                    } else {
                        DestroyWindow(hwnd);
                    }
                }
                _ => {}
            }
            0
        }
        WM_TIMER => {
            match wp {
                TIMER_PROGRESS => update_progress(app),
                TIMER_DEVICE => {
                    KillTimer(hwnd, TIMER_DEVICE);
                    if !app.busy.get() {
                        refresh_targets(app);
                        update_state(app);
                    }
                }
                _ => {}
            }
            0
        }
        WM_DEVICECHANGE => {
            if !app.busy.get() {
                SetTimer(hwnd, TIMER_DEVICE, 500, None);
            }
            1
        }
        WM_APP_DONE => {
            on_done(app);
            0
        }
        WM_APP_INSPECT => {
            on_inspected(app);
            0
        }
        WM_APP_SCAN => {
            on_scanned(app);
            0
        }
        WM_CTLCOLORSTATIC => {
            let hdc = wp as HDC;
            let target = lp as HWND;
            let color = if (target == app.ctl.boot.get() && app.boot_red.get())
                || (target == app.ctl.info.get() && app.info_error.get())
            {
                0x0000_00C0 // RGB(192, 0, 0)
            } else {
                GetSysColor(COLOR_WINDOWTEXT)
            };
            SetTextColor(hdc, color);
            SetBkMode(hdc, TRANSPARENT);
            GetSysColorBrush(COLOR_BTNFACE) as LRESULT
        }
        WM_DPICHANGED => {
            app.dpi.set((wp & 0xFFFF) as u32);
            let r = &*(lp as *const RECT);
            SetWindowPos(
                hwnd,
                null_mut(),
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            apply_font(app);
            layout(app);
            0
        }
        WM_CLOSE => {
            if app.busy.get() {
                request_cancel(app, true);
            } else {
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            let old = app.font.replace(null_mut());
            if !old.is_null() {
                DeleteObject(old);
            }
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
