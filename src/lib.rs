//! `@totoodev/nfd` — native file dialogs for Node.js & Bun (napi-rs + rfd).
//!
//! Exposes four async functions — `pickFolder`, `pickFile`, `pickFiles`,
//! `saveFile` — that return a JS `Promise`, resolving to the chosen path(s)
//! or `null` when the user cancels.
//!
//! # Threading
//!
//! The blocking `rfd` call never runs on the JS thread where it can be avoided:
//!
//! * **Windows / Linux** — the dialog runs on a background tokio blocking
//!   thread (`spawn_blocking` on a dedicated runtime owned by this addon), so
//!   the JS event loop stays fully responsive while the dialog is open.
//! * **macOS** — AppKit only allows dialogs on the main thread and `rfd`
//!   panics when called elsewhere in a non-`NSApplication` process like
//!   Node/Bun (`"You are running RFD in NonWindowed environment"`). There the
//!   dialog runs in the task's `resolve` step, i.e. on the JS/main thread:
//!   the call still returns a `Promise` immediately, and the event loop is
//!   only paused while the modal panel is open. Afterwards the addon drains
//!   the main run loop until the panel's window is torn down — see
//!   `macos_teardown`, without which the panel would leave an invisible
//!   window behind that spins the cursor (see the module docs).

// JS-facing object fields are camelCase (e.g. `defaultPath`); the napi macro
// generates matching temporaries, so allow the lint crate-wide.
#![allow(non_snake_case)]

use std::cell::RefCell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{LazyLock, Once};

use log::{Level, LevelFilter, Metadata, Record};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use rfd::FileDialog;
use tokio::runtime::{Builder as TokioBuilder, Runtime as TokioRuntime};

// --------------------------------------------------------- JS-visible types --

/// A file type filter shown in the dialog's format dropdown.
#[napi(object)]
pub struct FileFilter {
    /// Display name of the filter, e.g. `"Images"`.
    pub name: String,
    /// File extensions without the leading dot, e.g. `["png", "jpg"]`.
    /// A leading dot is tolerated and stripped.
    pub extensions: Vec<String>,
}

/// Options shared by all dialogs.
#[napi(object)]
pub struct DialogOptions {
    /// Dialog window title. Platform default when omitted.
    pub title: Option<String>,
    /// Initial directory to start in.
    pub defaultPath: Option<String>,
    /// File type filters. Ignored by `pickFolder`.
    pub filters: Option<Vec<FileFilter>>,
}

/// Options for `saveFile`.
#[napi(object)]
pub struct SaveDialogOptions {
    /// Dialog window title. Platform default when omitted.
    pub title: Option<String>,
    /// Initial directory to start in.
    pub defaultPath: Option<String>,
    /// File type filters.
    pub filters: Option<Vec<FileFilter>>,
    /// Pre-filled file name, e.g. `"report.pdf"`.
    pub defaultName: Option<String>,
}

// ------------------------------------------------------- validated config --

#[derive(Clone, Copy)]
pub enum Kind {
    PickFolder,
    PickFile,
    PickFiles,
    SaveFile,
}

/// Options after validation / normalization.
#[derive(Clone)]
pub struct Config {
    title: Option<String>,
    default_path: Option<PathBuf>,
    default_name: Option<String>,
    /// `(display name, normalized extensions)` pairs.
    filters: Vec<(String, Vec<String>)>,
}

fn non_empty(value: &str, field: &str) -> Result<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(napi::Error::from_reason(format!(
            "nfd: `{field}` must not be empty"
        )));
    }
    Ok(trimmed.to_string())
}

fn build_config(
    title: Option<String>,
    default_path: Option<String>,
    default_name: Option<String>,
    filters: Option<Vec<FileFilter>>,
) -> Result<Config> {
    let title = title.map(|t| non_empty(&t, "title")).transpose()?;
    let default_path = default_path
        .map(|p| non_empty(&p, "defaultPath"))
        .transpose()?
        .map(PathBuf::from);
    let default_name = default_name
        .map(|n| non_empty(&n, "defaultName"))
        .transpose()?;

    let mut normalized = Vec::new();
    for filter in filters.unwrap_or_default() {
        let name = non_empty(&filter.name, "filters[].name")?;
        if filter.extensions.is_empty() {
            return Err(napi::Error::from_reason(
                "nfd: `filters[].extensions` must list at least one extension",
            ));
        }
        let mut exts = Vec::with_capacity(filter.extensions.len());
        for ext in &filter.extensions {
            let ext = ext.trim().trim_start_matches('.').to_string();
            if ext.is_empty() {
                return Err(napi::Error::from_reason(
                    "nfd: `filters[].extensions` must not contain empty extensions",
                ));
            }
            exts.push(ext);
        }
        normalized.push((name, exts));
    }

    Ok(Config {
        title,
        default_path,
        default_name,
        filters: normalized,
    })
}

// ---------------------------------------------------------- dialog runner --

/// Dedicated tokio runtime: the blocking `rfd` call runs on its blocking pool
/// (`spawn_blocking`), never on the JS thread. IO + time drivers must be
/// enabled: the xdg-portal backend (zbus) creates tokio sockets inside
/// `RUNTIME.enter()` and panics without them.
static RUNTIME: LazyLock<TokioRuntime> = LazyLock::new(|| {
    TokioBuilder::new_multi_thread()
        .worker_threads(1)
        .thread_name("nfd")
        .enable_all()
        .build()
        .expect("nfd: failed to build the tokio runtime")
});

fn build_dialog(kind: Kind, cfg: &Config) -> Option<Vec<PathBuf>> {
    let mut dialog = FileDialog::new();
    if let Some(title) = &cfg.title {
        dialog = dialog.set_title(title);
    }
    if let Some(dir) = &cfg.default_path {
        dialog = dialog.set_directory(dir);
    }
    if let Some(name) = &cfg.default_name {
        dialog = dialog.set_file_name(name);
    }
    for (name, exts) in &cfg.filters {
        dialog = dialog.add_filter(name, exts);
    }
    match kind {
        Kind::PickFolder => dialog.pick_folder().map(|p| vec![p]),
        Kind::PickFile => dialog.pick_file().map(|p| vec![p]),
        Kind::PickFiles => dialog.pick_files(),
        Kind::SaveFile => dialog.save_file().map(|p| vec![p]),
    }
}

// Captures `rfd`'s `log` output per thread. `rfd` reports backend failures
// (e.g. no xdg-desktop-portal and no zenity on Linux) only through `log`
// and then returns `None` — indistinguishable from a user cancel. With the
// capture, a `None` that carries error logs becomes a rejected promise with
// the real reason instead of a silent `null`.
thread_local! {
    static CAPTURE: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

struct CaptureLogger;

impl log::Log for CaptureLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= Level::Warn
    }

    fn log(&self, record: &Record) {
        if self.enabled(record.metadata()) {
            CAPTURE.with(|buf| {
                let mut buf = buf.borrow_mut();
                if buf.len() < 32 {
                    buf.push(format!("[{}] {}", record.level(), record.args()));
                }
            });
        }
    }

    fn flush(&self) {}
}

static LOGGER: CaptureLogger = CaptureLogger;

fn install_capture_logger() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // If the host application already installed a `log` logger, rfd's
        // messages go there and the capture stays empty — failures then
        // surface as `null`, as before.
        let _ = log::set_logger(&LOGGER);
        log::set_max_level(LevelFilter::Trace);
    });
}

/// Extracts the panic message from `catch_unwind`'s payload.
fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&'static str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

/// Runs the dialog and converts the outcome to path strings. `Ok(None)` means
/// the user cancelled. A panic inside `rfd` is never allowed to cross the
/// N-API boundary (it would abort the process): it becomes an `Err` that
/// carries the panic message.
fn run_dialog(kind: Kind, cfg: Config) -> Result<Option<Vec<String>>> {
    // Windows: without this the dialog pops up *behind* other windows,
    // because our process owns no foreground window.
    #[cfg(target_os = "windows")]
    let _topmost = win_topmost::TopmostGuard::new();

    install_capture_logger();
    CAPTURE.with(|buf| buf.borrow_mut().clear());
    let paths = catch_unwind(AssertUnwindSafe(|| build_dialog(kind, &cfg)));
    // macOS: complete the panel's close animation / window teardown before
    // returning — afterwards nothing in Node/Bun pumps AppKit's run loop
    // anymore, and an unfinished teardown leaves an invisible window behind
    // that spins the cursor (see `macos_teardown`).
    #[cfg(target_os = "macos")]
    macos_teardown::finish_dialog();
    let captured = CAPTURE.with(|buf| std::mem::take(&mut *buf.borrow_mut()));
    match paths {
        Ok(Some(paths)) => Ok(Some(
            paths
                .into_iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
        )),
        // Cancelled by the user: no error logs — `null`.
        Ok(None) if captured.is_empty() => Ok(None),
        // The dialog could not be shown: surface why instead of a `null`
        // that looks like a cancel.
        Ok(None) => Err(napi::Error::from_reason(format!(
            "nfd: the native dialog failed: {}",
            captured.join("; ")
        ))),
        Err(payload) => Err(napi::Error::from_reason(format!(
            "nfd: the native dialog panicked: {}{}",
            panic_message(payload),
            if captured.is_empty() {
                String::new()
            } else {
                format!(" ({})", captured.join("; "))
            }
        ))),
    }
}

/// Runs the blocking dialog on a background tokio thread and waits for it.
#[cfg_attr(target_os = "macos", allow(dead_code))] // used on Windows / Linux
fn run_dialog_on_tokio(kind: Kind, cfg: Config) -> Result<Option<Vec<String>>> {
    RUNTIME.block_on(async move {
        tokio::task::spawn_blocking(move || {
            // Keep the tokio context alive on this thread: on Linux the
            // xdg-portal backend drives ashpd/zbus futures that expect one.
            let _guard = RUNTIME.enter();
            run_dialog(kind, cfg)
        })
        .await
        .map_err(|e| napi::Error::from_reason(format!("nfd: dialog task failed: {e}")))?
    })
}

// ------------------------------------------------------ windows: topmost --

/// Windows only: this addon has no foreground window, so the common
/// open/save dialog tends to appear *behind* other windows. While a dialog
/// is open, this guard keeps its HWND topmost — the same always-on-top
/// behavior rfd gives the macOS panel (`CGShieldingWindowLevel`).
#[cfg(target_os = "windows")]
mod win_topmost {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, TRUE};
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowThreadProcessId, IsWindowVisible, SetForegroundWindow,
        SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    };

    /// Window class shared by the legacy common dialogs (`GetOpenFileName`)
    /// and the `IFileDialog` common item dialog rfd uses on Windows.
    const DIALOG_CLASS: &str = "#32770";

    const POLL: Duration = Duration::from_millis(50);

    struct Ctx {
        found: bool,
        activate: bool,
    }

    /// Raises every visible dialog-class window of this process (in Z-order);
    /// stops enumerating none, so concurrent dialogs are all covered.
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam as *mut Ctx) };
        unsafe {
            if IsWindowVisible(hwnd) == 0 {
                return TRUE;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid != GetCurrentProcessId() {
                return TRUE;
            }
            let mut class = [0u16; 64];
            let n = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
            if n <= 0 || String::from_utf16_lossy(&class[..n as usize]) != DIALOG_CLASS {
                return TRUE;
            }
            let flags =
                SWP_NOMOVE | SWP_NOSIZE | if ctx.activate { 0 } else { SWP_NOACTIVATE };
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags);
            if ctx.activate {
                // Best effort — the Windows foreground lock may deny this;
                // the topmost positioning above is what keeps the dialog
                // visible regardless.
                SetForegroundWindow(hwnd);
            }
            ctx.found = true;
        }
        TRUE
    }

    /// Returns whether a dialog window of this process was found and raised.
    fn raise(activate: bool) -> bool {
        let mut ctx = Ctx {
            found: false,
            activate,
        };
        unsafe {
            EnumWindows(Some(enum_proc), &mut ctx as *mut Ctx as LPARAM);
        }
        ctx.found
    }

    /// While alive, keeps the process's dialog window(s) topmost.
    pub struct TopmostGuard {
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl TopmostGuard {
        pub fn new() -> Self {
            let stop = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&stop);
            let thread = std::thread::spawn(move || {
                // Activate (focus) only on the first sighting; afterwards just
                // re-assert the topmost position so a later topmost window
                // cannot cover the dialog.
                let mut activated = false;
                while !flag.load(Ordering::Relaxed) {
                    if raise(!activated) {
                        activated = true;
                    }
                    std::thread::sleep(POLL);
                }
            });
            Self {
                stop,
                thread: Some(thread),
            }
        }
    }

    impl Drop for TopmostGuard {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

// ------------------------------------------------- macos: dialog teardown --

/// macOS only: finishes the panel's close animation and window teardown
/// after the modal dialog has returned.
///
/// `rfd` shows `NSOpenPanel` / `NSSavePanel` via `runModal`. When the modal
/// session ends, the panel closes with an animation whose driver — and the
/// final destruction of the panel's window — are ordinary main-run-loop
/// sources. A CLI runtime like Node/Bun never pumps AppKit's run loop again
/// after the dialog call, so that teardown never completes: the panel's
/// window stays on screen (`CGWindowList`: onscreen, alpha ramping to 0) at
/// the frame the dialog had — invisible, but still hit-testable and raised
/// above normal windows (`CGShieldingWindowLevel`). The WindowServer keeps
/// routing mouse events into it, this process never answers them (no AppKit
/// event loop runs here), and macOS shows the spinning wait cursor over
/// exactly that region of the screen — for as long as the process lives.
///
/// The fix: drain the main run loop until this process has no window left
/// on screen, i.e. until the close animation and teardown have finished.
/// When no dialog window exists (failed/preflight calls) this returns
/// immediately without touching the run loop.
///
/// Must be called on the main thread (that is where `run_dialog` runs on
/// macOS); off the main thread it is a no-op.
#[cfg(target_os = "macos")]
mod macos_teardown {
    use std::ffi::c_void;
    use std::time::{Duration, Instant};

    /// `CGWindowListOption::OnScreenOnly`.
    const ON_SCREEN_ONLY: u32 = 1 << 0;
    /// `CFNumberType::SInt32`.
    const NUMBER_SINT32: i32 = 3;
    /// Cap on the run-loop drain: the teardown completes within a few
    /// hundred milliseconds; a stuck one must never hang the host runtime.
    const MAX_DRAIN: Duration = Duration::from_secs(1);
    /// One run-loop slice; while the close animation runs, the animation
    /// source keeps the slices short, so this costs far less in practice.
    const SLICE: f64 = 0.05;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFRunLoopDefaultMode: *const c_void;
        fn CFRunLoopRunInMode(
            mode: *const c_void,
            seconds: f64,
            return_after_source_handled: u8,
        ) -> i32;
        fn CFArrayGetCount(array: *const c_void) -> isize;
        fn CFArrayGetValueAtIndex(array: *const c_void, idx: isize) -> *const c_void;
        fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
        fn CFNumberGetValue(number: *const c_void, the_type: i32, value_ptr: *mut i32) -> u8;
        fn CFRelease(cf: *const c_void);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> *const c_void;
        static kCGWindowOwnerPID: *const c_void;
    }

    extern "C" {
        fn pthread_main_np() -> i32;
    }

    /// How many windows this process currently has on screen.
    fn on_screen_windows() -> usize {
        let list = unsafe { CGWindowListCopyWindowInfo(ON_SCREEN_ONLY, 0) };
        if list.is_null() {
            return 0;
        }
        let pid = std::process::id() as i32;
        let mut count = 0usize;
        unsafe {
            for i in 0..CFArrayGetCount(list) {
                let dict = CFArrayGetValueAtIndex(list, i);
                let num = CFDictionaryGetValue(dict, kCGWindowOwnerPID);
                if num.is_null() {
                    continue;
                }
                let mut owner = 0i32;
                if CFNumberGetValue(num, NUMBER_SINT32, &mut owner) != 0 && owner == pid {
                    count += 1;
                }
            }
            CFRelease(list);
        }
        count
    }

    pub fn finish_dialog() {
        if unsafe { pthread_main_np() } == 0 {
            return; // pumping any other run loop would not drive the panel's teardown
        }
        let started = Instant::now();
        while on_screen_windows() > 0 {
            if started.elapsed() >= MAX_DRAIN {
                break;
            }
            unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, SLICE, 1) };
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// With no window on screen the drain must return at once and never
        /// touch the run loop.
        #[test]
        fn finish_dialog_is_noop_without_windows() {
            let started = Instant::now();
            finish_dialog();
            assert!(started.elapsed() < Duration::from_millis(200));
        }
    }
}

// ------------------------------------------------------------ async tasks --

/// What the background step produced.
#[cfg_attr(target_os = "macos", allow(dead_code))] // `Done` is built on Windows / Linux
pub enum Step {
    /// The dialog ran to completion (`None` = user cancelled).
    Done(Option<Vec<String>>),
    /// macOS only: the dialog must run on the main thread, so it is left for
    /// `Task::resolve`, which napi executes on the JS thread.
    RunOnMainThread { kind: Kind, cfg: Config },
}

/// Background work for one dialog. `T` selects the JS value type:
/// `String` for a single path, `Vec<String>` for multi-select.
pub struct DialogTask<T> {
    kind: Kind,
    cfg: Config,
    _marker: std::marker::PhantomData<T>,
}

impl<T> DialogTask<T> {
    fn new(kind: Kind, cfg: Config) -> Self {
        Self {
            kind,
            cfg,
            _marker: std::marker::PhantomData,
        }
    }
}

fn run_step(kind: Kind, cfg: Config) -> Result<Step> {
    // macOS: AppKit dialogs are main-thread only — `resolve` runs there.
    #[cfg(target_os = "macos")]
    {
        Ok(Step::RunOnMainThread { kind, cfg })
    }
    // Everywhere else: blocking dialog on a background tokio thread.
    #[cfg(not(target_os = "macos"))]
    {
        Ok(Step::Done(run_dialog_on_tokio(kind, cfg)?))
    }
}

fn finish_step(step: Step) -> Result<Option<Vec<String>>> {
    match step {
        Step::Done(paths) => Ok(paths),
        Step::RunOnMainThread { kind, cfg } => run_dialog(kind, cfg),
    }
}

/// Single-path dialogs: `pickFolder` / `pickFile` / `saveFile`.
impl Task for DialogTask<String> {
    type Output = Step;
    type JsValue = Option<String>;

    fn compute(&mut self) -> Result<Self::Output> {
        run_step(self.kind, self.cfg.clone())
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(finish_step(output)?
            .and_then(|paths| paths.into_iter().next()))
    }
}

/// Multi-select: `pickFiles`.
impl Task for DialogTask<Vec<String>> {
    type Output = Step;
    type JsValue = Option<Vec<String>>;

    fn compute(&mut self) -> Result<Self::Output> {
        run_step(self.kind, self.cfg.clone())
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        finish_step(output)
    }
}

// ------------------------------------------------------------------ exports --

/// Show a "select folder" dialog.
///
/// Resolves to the folder path, or `null` when the user cancels.
#[napi(ts_return_type = "Promise<string | null>")]
pub fn pick_folder(options: Option<DialogOptions>) -> Result<AsyncTask<DialogTask<String>>> {
    let cfg = config_from(options)?;
    Ok(AsyncTask::new(DialogTask::new(Kind::PickFolder, cfg)))
}

/// Show an "open file" dialog.
///
/// Resolves to the file path, or `null` when the user cancels.
#[napi(ts_return_type = "Promise<string | null>")]
pub fn pick_file(options: Option<DialogOptions>) -> Result<AsyncTask<DialogTask<String>>> {
    let cfg = config_from(options)?;
    Ok(AsyncTask::new(DialogTask::new(Kind::PickFile, cfg)))
}

/// Show an "open file(s)" multi-select dialog.
///
/// Resolves to the selected file paths, or `null` when the user cancels.
#[napi(ts_return_type = "Promise<string[] | null>")]
pub fn pick_files(options: Option<DialogOptions>) -> Result<AsyncTask<DialogTask<Vec<String>>>> {
    let cfg = config_from(options)?;
    Ok(AsyncTask::new(DialogTask::new(Kind::PickFiles, cfg)))
}

/// Show a "save file" dialog.
///
/// Resolves to the target path, or `null` when the user cancels.
#[napi(ts_return_type = "Promise<string | null>")]
pub fn save_file(options: Option<SaveDialogOptions>) -> Result<AsyncTask<DialogTask<String>>> {
    let cfg = match options {
        Some(o) => build_config(o.title, o.defaultPath, o.defaultName, o.filters)?,
        None => build_config(None, None, None, None)?,
    };
    Ok(AsyncTask::new(DialogTask::new(Kind::SaveFile, cfg)))
}

fn config_from(options: Option<DialogOptions>) -> Result<Config> {
    match options {
        Some(o) => build_config(o.title, o.defaultPath, None, o.filters),
        None => build_config(None, None, None, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The runtime must have its IO driver enabled: zbus (the xdg-portal
    /// backend) creates tokio sockets inside `RUNTIME.enter()` and panics
    /// with "A Tokio 1.x context was found, but IO is disabled" when the
    /// driver is missing — the dialog then fails on every Linux machine.
    #[test]
    fn runtime_io_driver_enabled() {
        let probe = std::panic::catch_unwind(|| {
            RUNTIME.block_on(async {
                // Binding a listener registers it with the reactor, so this
                // panics when the IO driver is missing; connecting to port 0
                // fails first and would not.
                let _ = tokio::net::TcpListener::bind("127.0.0.1:0").await;
            })
        });
        assert!(
            probe.is_ok(),
            "tokio runtime must have its IO driver enabled (enable_all/net)"
        );
    }
}
