//! `@totoodev/nfd` — native file dialogs for Node.js & Bun (napi-rs + rfd).
//!
//! Exposes four async functions — `pickFolder`, `pickFile`, `pickFiles`,
//! `saveFile` — that return a JS `Promise`, resolving to the chosen path(s)
//! or `null` when the user cancels.
//!
//! Options may carry an `id` — a caller-defined correlation token. When
//! present, the promise resolves to `{ id, path }` / `{ id, paths }` instead
//! of the bare path(s), so a request/response bridge can match every reply
//! (including a cancel, which comes back as `{ id, path: null }`).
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
    /// Caller-defined correlation id, echoed back with the result so a
    /// request/response bridge can match every reply to its request. `string`
    /// (non-empty) or `number` (finite), returned verbatim. When present the
    /// promise resolves to `{ id, path }` / `{ id, paths }` instead of the bare
    /// path(s) — including on cancel, where `path` / `paths` is `null`.
    ///
    /// The overloads on the dialog functions key off this field: pass `id`
    /// inline (or type a variable as `DialogOptions & { id: string | number }`)
    /// to get the `{ id, path }` result type. A `DialogOptions` variable typed
    /// with `id` optional resolves to the bare `string | null` overload — cast
    /// or retype it if you need the tagged shape in TypeScript.
    pub id: Option<Either<String, f64>>,
    /// Keep the dialog above other windows while it is open. Defaults to
    /// `true`: Node/Bun own no foreground window, so without it the dialog
    /// tends to pop up *behind* the app that triggered it. Pass `false` to
    /// let the platform decide stacking. Ignored on macOS, where the modal
    /// panel is always topmost by design of AppKit.
    pub alwaysOnTop: Option<bool>,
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
    /// Caller-defined correlation id, echoed back with the result — see
    /// `DialogOptions.id`.
    pub id: Option<Either<String, f64>>,
    /// Keep the dialog above other windows while it is open — see
    /// `DialogOptions.alwaysOnTop`.
    pub alwaysOnTop: Option<bool>,
}

/// Result of a single-path dialog (`pickFolder` / `pickFile` / `saveFile`)
/// that was called with an `id`.
///
/// Always an object — never `null` — so a cancelled request still echoes its
/// `id` (with `path: null`) and every reply can be matched to its request.
#[napi(object, use_nullable = true)]
pub struct TaggedPathResult {
    /// Echo of the caller-supplied `id`, unchanged.
    pub id: Either<String, f64>,
    /// The chosen path, or `null` when the user cancelled.
    pub path: Option<String>,
}

/// Result of a multi-select dialog (`pickFiles`) that was called with an `id`.
/// Same contract as `TaggedPathResult`, with `paths` for the selection.
#[napi(object, use_nullable = true)]
pub struct TaggedPathsResult {
    /// Echo of the caller-supplied `id`, unchanged.
    pub id: Either<String, f64>,
    /// The chosen paths, or `null` when the user cancelled.
    pub paths: Option<Vec<String>>,
}

/// A correlation id as it crosses the N-API boundary: JS `string | number`.
/// Kept verbatim (never trimmed or coerced) so it can be matched against the
/// request it came from.
type JsId = Either<String, f64>;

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
    /// Caller-defined correlation id, echoed back with the result.
    id: Option<JsId>,
    /// Keep the dialog above other windows (`DialogOptions.alwaysOnTop`,
    /// default `true`). Only consulted on Windows / Linux — the macOS modal
    /// panel is always topmost by design of AppKit.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    always_on_top: bool,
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

/// Validates the caller-supplied correlation id. Strings are echoed back
/// verbatim (unlike `title` & friends they are NOT trimmed — the caller may
/// match on the exact value), so only blank ones are rejected; numbers must be
/// finite (`NaN` / `Infinity` are never meaningful identifiers).
fn valid_id(id: JsId) -> Result<JsId> {
    match &id {
        Either::A(s) => {
            if s.trim().is_empty() {
                return Err(napi::Error::from_reason("nfd: `id` must not be empty"));
            }
        }
        Either::B(n) => {
            if !n.is_finite() {
                return Err(napi::Error::from_reason(
                    "nfd: `id` must be a finite number",
                ));
            }
        }
    }
    Ok(id)
}

fn build_config(
    title: Option<String>,
    default_path: Option<String>,
    default_name: Option<String>,
    filters: Option<Vec<FileFilter>>,
    id: Option<JsId>,
    always_on_top: Option<bool>,
) -> Result<Config> {
    let title = title.map(|t| non_empty(&t, "title")).transpose()?;
    let default_path = default_path
        .map(|p| non_empty(&p, "defaultPath"))
        .transpose()?
        .map(PathBuf::from);
    let default_name = default_name
        .map(|n| non_empty(&n, "defaultName"))
        .transpose()?;
    let id = id.map(valid_id).transpose()?;

    // macOS: make the panel use the system's language (see `macos_locale`).
    #[cfg(target_os = "macos")]
    macos_locale::install_system_language();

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
        id,
        always_on_top: always_on_top.unwrap_or(true),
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
    // because our process owns no foreground window. Only when the caller
    // wants it — `alwaysOnTop: false` opts out and lets the platform decide
    // stacking.
    #[cfg(target_os = "windows")]
    let _topmost = cfg
        .always_on_top
        .then(win_topmost::TopmostGuard::new);

    // Linux/BSD: same problem, different mechanism. The dialog window belongs
    // to the portal backend (`xdg-portal`) or a D-Bus-activated chooser
    // helper (deepin/UOS dde-file-dialog) — not to this process — so there is
    // no HWND-style handle; the guard instead sets `_NET_WM_STATE_ABOVE` on
    // it via the X server. See `x11_topmost`. Again skipped when the caller
    // passes `alwaysOnTop: false`.
    #[cfg(all(unix, not(target_os = "macos")))]
    let _topmost = cfg
        .always_on_top
        .then(x11_topmost::TopmostGuard::new);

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

    use windows_sys::Win32::Foundation::{BOOL, FALSE, HWND, LPARAM, TRUE};
    use windows_sys::Win32::System::Threading::{
        AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId, IsIconic,
        IsWindowVisible, SetForegroundWindow, SetWindowPos, ShowWindow, HWND_TOPMOST,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_RESTORE,
    };

    /// Window class shared by the legacy common dialogs (`GetOpenFileName`)
    /// and the `IFileDialog` common item dialog rfd uses on Windows.
    const DIALOG_CLASS: &str = "#32770";

    const POLL: Duration = Duration::from_millis(50);

    /// How long after the dialog first appears we keep (re-)acquiring the
    /// foreground. The first attempts can legitimately fail — the dialog
    /// window is still materializing, and the foreground app (e.g. the
    /// browser that triggered us) may take focus right back. Afterwards we
    /// stop stealing focus and only re-assert the topmost z-order.
    const ACTIVATE_GRACE: Duration = Duration::from_secs(2);

    struct Ctx {
        found: bool,
        activate: bool,
    }

    /// Returns whether `hwnd` is a dialog-class window of this process.
    unsafe fn is_our_dialog(hwnd: HWND) -> bool {
        unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid != GetCurrentProcessId() {
                return false;
            }
            let mut class = [0u16; 64];
            let n = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
            n > 0 && String::from_utf16_lossy(&class[..n as usize]) == DIALOG_CLASS
        }
    }

    /// Brings `dialog` to the foreground, working around Windows's foreground
    /// lock: a process without a foreground window (ours — the dialog is
    /// typically triggered from a web app calling into Node) is normally
    /// denied `SetForegroundWindow`, leaving the dialog unfocused behind the
    /// browser so users believe nothing opened. Attaching this thread to the
    /// current foreground thread's input queue makes Windows treat the call
    /// as if it came from the foreground app. Returns whether the dialog (or
    /// a sibling dialog) now owns the foreground.
    unsafe fn force_foreground(dialog: HWND) -> bool {
        unsafe {
            let fg = GetForegroundWindow();
            if fg == dialog {
                return true;
            }
            // Concurrent dialogs: don't steal focus from a sibling dialog.
            if !fg.is_null() && is_our_dialog(fg) {
                return true;
            }
            let fg_thread = GetWindowThreadProcessId(fg, std::ptr::null_mut());
            let this_thread = GetCurrentThreadId();
            let attached = fg_thread != 0
                && fg_thread != this_thread
                && AttachThreadInput(this_thread, fg_thread, TRUE) != 0;
            let ok = SetForegroundWindow(dialog) != 0;
            if attached {
                AttachThreadInput(this_thread, fg_thread, FALSE);
            }
            ok
        }
    }

    /// Raises every visible dialog-class window of this process (in Z-order);
    /// stops enumerating none, so concurrent dialogs are all covered.
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam as *mut Ctx) };
        unsafe {
            if IsWindowVisible(hwnd) == 0 {
                return TRUE;
            }
            if !is_our_dialog(hwnd) {
                return TRUE;
            }
            if IsIconic(hwnd) != 0 {
                // A minimized dialog is the worst case: it sits in the
                // taskbar and the user has no idea it is waiting for input.
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            if ctx.activate {
                // Best effort — if `force_foreground` is denied anyway, the
                // topmost positioning above keeps the dialog visible.
                force_foreground(hwnd);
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
                // Keep acquiring the foreground for a short grace period
                // after the dialog first appears: the first attempts can
                // fail while the dialog is materializing, and the app the
                // user was working in may take focus right back. After the
                // grace period only the topmost z-order is re-asserted.
                let mut first_seen: Option<std::time::Instant> = None;
                while !flag.load(Ordering::Relaxed) {
                    let activate = match first_seen {
                        None => true,
                        Some(t) => t.elapsed() < ACTIVATE_GRACE,
                    };
                    if raise(activate) && first_seen.is_none() {
                        first_seen = Some(std::time::Instant::now());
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

// ---------------------------------------------------- macos: panel language --

/// macOS only: makes the file dialog use the system's display language.
///
/// `NSOpenPanel` / `NSSavePanel` localize their buttons ("Open", "Cancel",
/// "Search", …) from the *main bundle's* available localizations. Node and
/// Bun are bare executables with no `.app` bundle and no `Info.plist`, so
/// the main bundle has no localizations at all and AppKit falls back to
/// English — even when the system language is Simplified Chinese (or any
/// other). The fix is to tell the bundle which localizations to offer: the
/// system's preferred languages (`CFLocaleCopyPreferredLanguages`, i.e. the
/// "Preferred Languages" list from System Settings → General → Language &
/// Region) are injected into the main bundle's `CFBundleLocalizations`,
/// after which AppKit picks the best match and shows the localized panel.
///
/// The injection runs at most once per process (before the first dialog) and
/// is a no-op when the host already declares its own localizations — a real
/// `.app` bundle that ships `zh-Hans.lproj` etc. is left untouched.
#[cfg(target_os = "macos")]
mod macos_locale {
    use std::sync::Once;

    use objc2_core_foundation::{
        CFPreferencesCopyAppValue, CFArray, CFBundle, CFMutableDictionary, CFRetained, CFString,
        CFType, kCFPreferencesAnyApplication,
    };

    static INSTALL: Once = Once::new();

    pub fn install_system_language() {
        INSTALL.call_once(|| {
            // Never panic across the napi boundary: an unexpected CFType in
            // the info dictionary would abort the whole host process.
            let _ = std::panic::catch_unwind(set_localizations);
        });
    }

    /// Reads `AppleLanguages` (the per-process override, absent unless the
    /// host sets it) and falls back to the system's preferred languages.
    /// Each entry is a BCP 47 tag like `"zh-Hans-CN"` / `"en-US"`.
    fn preferred_languages() -> Vec<String> {
        // `CFPreferencesCopyAppValue` consults the `AppleLanguages` override
        // first (`defaults write <host> AppleLanguages …`), matching what
        // AppKit would use for a bundled app.
        let langs = apple_languages()
            .or_else(system_preferred_languages)
            .unwrap_or_default();
        // AppKit matches against canonical identifiers; drop empties and
        // de-dup so a repeated tag cannot confuse `CFBundle`.
        let mut out: Vec<String> = Vec::new();
        for lang in langs {
            let lang = lang.trim();
            if lang.is_empty() || out.iter().any(|e| e == lang) {
                continue;
            }
            out.push(lang.to_string());
        }
        out
    }

    /// `AppleLanguages` via CFPreferences, as a list of tags.
    fn apple_languages() -> Option<Vec<String>> {
        let key = CFString::from_str("AppleLanguages");
        // Resolves the current user + host automatically. `kCFPreferences
        // AnyApplication` is an extern static, hence the `unsafe`.
        let app_id = unsafe { kCFPreferencesAnyApplication };
        let value = CFPreferencesCopyAppValue(&key, app_id);
        let value = value?;
        let array = value.downcast_ref::<CFArray>()?;
        Some(strings_in(array))
    }

    /// `CFLocaleCopyPreferredLanguages()` — the system's "Preferred
    /// Languages" list, which is what a bundled app would use.
    fn system_preferred_languages() -> Option<Vec<String>> {
        let array = objc2_core_foundation::CFLocale::preferred_languages()?;
        Some(strings_in(&array))
    }

    /// Collects a `CFArray` of `CFString` values as Rust `String`s. The
    /// array is untyped (`CFArray<Opaque>`), so elements are read through
    /// the raw `value_at_index` accessor and downcast to `CFString`.
    fn strings_in(array: &CFArray) -> Vec<String> {
        let mut out = Vec::new();
        for i in 0..array.count() {
            let item = unsafe { array.value_at_index(i) };
            if item.is_null() {
                continue;
            }
            // SAFETY: `item` is a live CoreFoundation object owned by the
            // array; borrowing it as `&CFType` for the downcast is valid for
            // the duration of this call.
            let cf = unsafe { &*(item as *const CFType) };
            if let Some(s) = cf.downcast_ref::<CFString>() {
                out.push(s.to_string());
            }
        }
        out
    }

    /// Writes the detected languages into the main bundle's
    /// `CFBundleLocalizations`, so AppKit localizes the panel accordingly.
    fn set_localizations() {
        let langs = preferred_languages();
        if langs.is_empty() {
            return; // nothing detected — leave the bundle alone
        }
        let Some(bundle) = CFBundle::main_bundle() else {
            return; // no main bundle at all — nothing AppKit reads
        };
        let key = CFString::from_str("CFBundleLocalizations");
        // Already declared by the host (a real .app bundle): do not override.
        if bundle.value_for_info_dictionary_key(Some(&key)).is_some() {
            return;
        }
        let Some(info) = bundle.info_dictionary() else {
            return;
        };
        let values: Vec<CFRetained<CFString>> =
            langs.iter().map(|l| CFString::from_str(l)).collect();
        let refs: Vec<&CFString> = values.iter().map(|s| s.as_ref()).collect();
        let array = CFArray::from_objects(&refs);
        // `info` is the live `CFBundle` info dictionary, so the write is
        // visible to AppKit immediately. `CFBundleGetInfoDictionary` returns
        // the mutable dictionary behind the bundle, but is typed as the
        // immutable `CFDictionary<Opaque, Opaque>`; cast to the mutable
        // variant to use the safe-ish typed setter.
        let dict = unsafe {
            &*(info.as_opaque() as *const _ as *const objc2_core_foundation::CFMutableDictionary)
        };
        unsafe {
            CFMutableDictionary::set_value(
                Some(dict),
                &*key as *const _ as *const _,
                &*array as *const _ as *const _,
            );
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The detection must return the system's preferred languages —
        /// `zh-Hans-CN` on a Simplified Chinese machine — and never panic.
        #[test]
        fn detects_preferred_languages() {
            let langs = preferred_languages();
            // A macOS system always has at least one preferred language;
            // the exact value depends on the machine, so only assert shape.
            assert!(!langs.is_empty(), "expected at least one preferred language");
            for lang in &langs {
                assert!(!lang.trim().is_empty(), "language tags must be non-empty");
            }
        }

        /// `install_system_language` must be idempotent and panic-free,
        /// even when called repeatedly (as happens across dialogs).
        #[test]
        fn install_is_idempotent() {
            install_system_language();
            install_system_language();
            install_system_language();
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

// ---------------------------------------------------- linux/BSD: topmost --

/// Linux/BSD: the dialog window does not belong to this process — with the
/// `xdg-portal` backend it is rendered by `xdg-desktop-portal-<de>` (GNOME,
/// KDE), or by a D-Bus-activated standalone helper outside any process tree
/// (deepin/UOS `dde-file-dialog`), or it belongs to the spawned zenity child.
/// Without a parent window to attach to, all of these tend to pop up *behind*
/// other windows. While a dialog is open, this guard polls the X server for
/// the dialog window — by owning pid, or by being a `_NET_WM_WINDOW_TYPE_
/// DIALOG` window created after the guard started — and sends EWMH
/// `_NET_WM_STATE_ABOVE` / `_NET_ACTIVE_WINDOW` client messages: the same
/// always-on-top behavior as the Windows `HWND_TOPMOST` guard. On stop it
/// removes the state again from the windows it pinned.
///
/// Limitations, all by design of the platforms involved:
///
/// * **Wayland** has no client-side "always on top" — the compositor decides
///   stacking. Wayland-native dialog windows are invisible to X clients, so
///   the guard simply finds nothing and becomes a no-op; there the portal
///   dialog is normally activated by the compositor anyway.
/// * On machines without an X server (or libxcb) the connection fails and the
///   guard stays inert — never a panic, the dialog is unaffected.
#[cfg(all(unix, not(target_os = "macos")))]
mod x11_topmost {
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use x11rb::connection::Connection;
    use x11rb::cookie::Cookie;
    use x11rb::protocol::xproto::{
        Atom, AtomEnum, ChangeWindowAttributesAux, ClientMessageData, ClientMessageEvent,
        ConnectionExt, EventMask, MapState, PropMode, Window,
    };
    // `change_property8` lives on this narrower trait; import unnamed to
    // avoid clashing with the xproto `ConnectionExt`.
    use x11rb::wrapper::ConnectionExt as _;
    use x11rb::rust_connection::RustConnection;
    use x11rb::x11_utils::TryParse;

    const POLL: Duration = Duration::from_millis(50);

    /// Completes a cookie request, flattening the two error layers (request
    /// enqueueing + reply fetching) into one `Option`.
    fn request_reply<T: TryParse>(cookie: Cookie<'_, RustConnection, T>) -> Option<T> {
        cookie.reply().ok()
    }

    /// A connected X server (missing on Wayland-only / headless machines).
    struct X11Ctx {
        conn: RustConnection,
        root: Window,
        net_wm_state: Atom,
        net_wm_state_above: Atom,
        net_active_window: Atom,
        net_wm_pid: Atom,
        net_wm_window_type: Atom,
        net_wm_window_type_dialog: Atom,
        net_client_list: Atom,
    }

    impl X11Ctx {
        /// `Err` when there is no usable X server — the guard stays inert.
        /// The message names the reason (`DISPLAY` missing, libxcb absent,
        /// …), surfaced via the `NFD_DEBUG` log.
        fn connect() -> Result<Self, String> {
            let (conn, screen) = RustConnection::connect(None)
                .map_err(|e| format!("X connection failed: {e}"))?;
            let root = conn.setup().roots[screen].root;
            let net_wm_state = intern(&conn, "_NET_WM_STATE")
                .ok_or("interning _NET_WM_STATE failed")?;
            Ok(Self {
                net_wm_state_above: intern(&conn, "_NET_WM_STATE_ABOVE")
                    .ok_or("interning _NET_WM_STATE_ABOVE failed")?,
                net_active_window: intern(&conn, "_NET_ACTIVE_WINDOW")
                    .ok_or("interning _NET_ACTIVE_WINDOW failed")?,
                net_wm_pid: intern(&conn, "_NET_WM_PID")
                    .ok_or("interning _NET_WM_PID failed")?,
                net_wm_window_type: intern(&conn, "_NET_WM_WINDOW_TYPE")
                    .ok_or("interning _NET_WM_WINDOW_TYPE failed")?,
                net_wm_window_type_dialog: intern(&conn, "_NET_WM_WINDOW_TYPE_DIALOG")
                    .ok_or("interning _NET_WM_WINDOW_TYPE_DIALOG failed")?,
                net_client_list: intern(&conn, "_NET_CLIENT_LIST")
                    .ok_or("interning _NET_CLIENT_LIST failed")?,
                root,
                net_wm_state,
                conn,
            })
        }
    }

    fn intern(conn: &RustConnection, name: &str) -> Option<Atom> {
        let cookie = conn.intern_atom(false, name.as_bytes()).ok()?;
        Some(cookie.reply().ok()?.atom)
    }

    /// Every PID that may own the dialog window: the xdg-desktop-portal
    /// backends render the portal chooser, and the zenity fallback is spawned
    /// as a direct child of this process. Re-evaluated each poll so dialogs
    /// from portals started later are still covered.
    fn dialog_owner_pids() -> HashSet<u32> {
        let self_pid = std::process::id();
        let mut pids = HashSet::new();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return pids;
        };
        for entry in entries.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            let Ok(cmdline) = std::fs::read_to_string(format!("/proc/{pid}/cmdline")) else {
                continue;
            };
            let argv0 = cmdline.split('\0').next().unwrap_or("");
            let base = argv0.rsplit('/').next().unwrap_or("");
            // `xdg-desktop-portal-…` matches the backends that render the
            // chooser (gtk/gnome/kde/…); the exact daemon name lacks the `-`.
            if base.starts_with("xdg-desktop-portal-") || ppid(pid) == Some(self_pid) {
                pids.insert(pid);
            }
        }
        pids
    }

    fn ppid(pid: u32) -> Option<u32> {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("PPid:") {
                return rest.trim().parse().ok();
            }
        }
        None
    }

    /// Does the window's `_NET_WM_WINDOW_TYPE` contain `DIALOG`?
    fn window_type_is_dialog(ctx: &X11Ctx, window: Window) -> bool {
        ctx.conn
            .get_property(false, window, ctx.net_wm_window_type, AtomEnum::ATOM, 0, 8)
            .ok()
            .and_then(request_reply)
            .and_then(|reply| reply.value32().map(|v| v.collect::<Vec<_>>()))
            .map(|atoms| atoms.contains(&ctx.net_wm_window_type_dialog))
            .unwrap_or(false)
    }

    /// EWMH `_NET_CLIENT_LIST` on the root: every managed top-level client
    /// window in stacking order. This is reparenting-proof — compositing WMs
    /// (kwin, mutter) put client windows inside their frame windows, so
    /// `query_tree(root)` does not list them — and it is what `xprop -root
    /// _NET_CLIENT_LIST` shows.
    fn client_list(ctx: &X11Ctx) -> Option<Vec<u32>> {
        let reply = ctx
            .conn
            .get_property(
                false,
                ctx.root,
                ctx.net_client_list,
                AtomEnum::WINDOW,
                0,
                4096,
            )
            .ok()
            .and_then(request_reply)?;
        reply.value32().map(|v| v.collect())
    }

    /// Viewable client windows belonging to the dialog, matched by either
    /// rule:
    ///
    /// * `_NET_WM_PID` in `owners` — where the portal renders the chooser
    ///   in-process (GNOME/KDE) or zenity is spawned as our child;
    /// * window type contains `_NET_WM_WINDOW_TYPE_DIALOG` and the window
    ///   appeared after the guard started (`baseline`) — where the chooser is
    ///   a D-Bus-activated standalone helper. deepin/UOS `dde-file-dialog`, e.g.,
    ///   is parented to systemd (its own pid is reachable through no process
    ///   tree), but it creates a fresh DIALOG-typed window per invocation.
    ///
    /// The baseline exclusion keeps the type rule from pinning pre-existing
    /// windows of other applications.
    fn dialog_windows(
        ctx: &X11Ctx,
        owners: &HashSet<u32>,
        baseline: &HashSet<u32>,
        debug: bool,
    ) -> Vec<u32> {
        let Some(clients) = client_list(ctx) else {
            if debug {
                eprintln!("[nfd-topmost] _NET_CLIENT_LIST unreadable");
            }
            return Vec::new();
        };
        let mut found = Vec::new();
        for window in clients {
            if baseline.contains(&window) {
                continue;
            }
            let Some(attrs) = ctx
                .conn
                .get_window_attributes(window)
                .ok()
                .and_then(request_reply)
            else {
                continue;
            };
            if attrs.map_state != MapState::VIEWABLE {
                continue;
            }
            let owner_pid = ctx
                .conn
                .get_property(false, window, ctx.net_wm_pid, AtomEnum::CARDINAL, 0, 1)
                .ok()
                .and_then(request_reply)
                .and_then(|pid| pid.value32().and_then(|mut v| v.next()))
                .unwrap_or(0);
            let is_dialog = window_type_is_dialog(ctx, window);
            if debug {
                eprintln!(
                    "[nfd-topmost] candidate {window:#x}: pid={owner_pid} dialog_type={is_dialog} pid_match={}",
                    owners.contains(&owner_pid),
                );
            }
            if owners.contains(&owner_pid) || is_dialog {
                found.push(window);
            }
        }
        found
    }

    /// Sends `data` as a client message for `target` to the root window, as
    /// EWMH requires.
    fn send_root_message(ctx: &X11Ctx, target: Window, type_: Atom, data: [u32; 5]) {
        let event = ClientMessageEvent::new(32, target, type_, ClientMessageData::from(data));
        let _ = ctx.conn.send_event(
            false,
            ctx.root,
            EventMask::SUBSTRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_REDIRECT,
            event,
        );
    }

    /// EWMH-standard timestamp: change a probe property on the root window
    /// and read the time from the resulting PropertyNotify event. Some window
    /// managers ignore `_NET_ACTIVE_WINDOW` carrying `CurrentTime` (0).
    fn x_timestamp(ctx: &X11Ctx) -> Option<u32> {
        let probe = intern(&ctx.conn, "NFD_TOPMOST_TIMESTAMP")?;
        ctx.conn
            .change_window_attributes(
                ctx.root,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )
            .ok()?
            .check()
            .ok()?;
        ctx.conn
            .change_property8(PropMode::REPLACE, ctx.root, probe, AtomEnum::STRING, b"nfd")
            .ok()?
            .check()
            .ok()?;

        let deadline = Instant::now() + Duration::from_millis(200);
        let mut timestamp = None;
        while timestamp.is_none() && Instant::now() < deadline {
            match ctx.conn.poll_for_event() {
                Ok(Some(x11rb::protocol::Event::PropertyNotify(e)))
                    if e.window == ctx.root && e.atom == probe =>
                {
                    timestamp = Some(e.time);
                }
                _ => std::thread::sleep(POLL),
            }
        }

        let _ = ctx.conn.delete_property(ctx.root, probe);
        let _ = ctx
            .conn
            .change_window_attributes(ctx.root, &ChangeWindowAttributesAux::new());
        timestamp
    }

    /// While alive, keeps the portal/zenity dialog window(s) topmost on X11.
    pub struct TopmostGuard {
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl TopmostGuard {
        pub fn new() -> Self {
            let stop = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&stop);
            let thread = std::thread::Builder::new()
                .name("nfd-topmost-x11".into())
                .spawn(move || {
                    let debug = std::env::var_os("NFD_DEBUG").is_some();
                    let ctx = match X11Ctx::connect() {
                        Ok(ctx) => ctx,
                        Err(reason) => {
                            if debug {
                                eprintln!("[nfd-topmost] inert: {reason}");
                            }
                            return;
                        }
                    };
                    if debug {
                        eprintln!("[nfd-topmost] connected (root={:#x})", ctx.root);
                    }
                    // Windows visible before the dialog opened belong to
                    // whatever the user already had on screen — only windows
                    // appearing after this point are dialog candidates.
                    let baseline: HashSet<u32> = match client_list(&ctx) {
                        Some(clients) => {
                            if debug {
                                eprintln!(
                                    "[nfd-topmost] baseline: {} managed client windows",
                                    clients.len()
                                );
                            }
                            clients.into_iter().collect()
                        }
                        None => {
                            if debug {
                                eprintln!("[nfd-topmost] baseline _NET_CLIENT_LIST unreadable");
                            }
                            HashSet::new()
                        }
                    };
                    let timestamp = x_timestamp(&ctx).unwrap_or(0);
                    if debug {
                        eprintln!("[nfd-topmost] timestamp={timestamp}, entering poll loop");
                    }
                    let mut activated = HashSet::new();
                    let mut raised = Vec::new();
                    while !flag.load(Ordering::Relaxed) {
                        let owners = dialog_owner_pids();
                        for window in dialog_windows(&ctx, &owners, &baseline, debug) {
                            // _NET_WM_STATE ADD: data[0]=_ADD, data[1]=ABOVE,
                            // data[2]=0, data[3]=source (1 = application).
                            send_root_message(
                                &ctx,
                                window,
                                ctx.net_wm_state,
                                [1, ctx.net_wm_state_above, 0, 1, 0],
                            );
                            if activated.insert(window) {
                                if debug {
                                    eprintln!("[nfd-topmost] pinning window {window:#x}");
                                }
                                // _NET_ACTIVE_WINDOW: data[0]=source, data[1]
                                // = timestamp, data[2]=target window.
                                send_root_message(
                                    &ctx,
                                    window,
                                    ctx.net_active_window,
                                    [1, timestamp, window, 0, 0],
                                );
                                raised.push(window);
                            }
                        }
                        let _ = ctx.conn.flush();
                        std::thread::sleep(POLL);
                    }
                    // Stop requested: un-pin what we pinned. Windows already
                    // destroyed by their owner make this a harmless no-op.
                    for window in &raised {
                        send_root_message(
                            &ctx,
                            *window,
                            ctx.net_wm_state,
                            [0, ctx.net_wm_state_above, 0, 1, 0], // 0 = remove
                        );
                    }
                    let _ = ctx.conn.flush();
                })
                .ok();
            Self { stop, thread }
        }
    }

    impl Default for TopmostGuard {
        fn default() -> Self {
            Self::new()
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

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Live E2E check of the EWMH wire format: creates a plain top-level
        /// window, sends the add-`_NET_WM_STATE_ABOVE` client message through
        /// `send_root_message`, and requires the window manager to reflect
        /// the state in the window's `_NET_WM_STATE` property. Skips when no
        /// X server is reachable (headless CI / Wayland-only machines).
        #[test]
        fn ewmh_above_state_is_applied_by_the_wm() {
            use x11rb::protocol::xproto::{CreateWindowAux, WindowClass};

            let Ok(ctx) = X11Ctx::connect() else {
                return; // no X server — nothing to verify here
            };
            let white = ctx.conn.setup().roots[0].white_pixel;
            let window = ctx.conn.generate_id().unwrap();
            ctx.conn
                .create_window(
                    0, // CopyFromParent depth
                    window,
                    ctx.root,
                    0,
                    0,
                    200,
                    100,
                    0,
                    WindowClass::INPUT_OUTPUT,
                    0, // CopyFromParent visual
                    &CreateWindowAux::new().background_pixel(white),
                )
                .unwrap()
                .check()
                .unwrap();
            ctx.conn.map_window(window).unwrap().check().unwrap();
            ctx.conn.flush().unwrap();
            std::thread::sleep(Duration::from_millis(300)); // let it map

            send_root_message(
                &ctx,
                window,
                ctx.net_wm_state,
                [1, ctx.net_wm_state_above, 0, 1, 0],
            );
            ctx.conn.flush().unwrap();

            let state = intern(&ctx.conn, "_NET_WM_STATE").unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut above = false;
            while Instant::now() < deadline {
                let atoms = ctx
                    .conn
                    .get_property(false, window, state, AtomEnum::ATOM, 0, 16)
                    .ok()
                    .and_then(request_reply)
                    .and_then(|reply| reply.value32().map(|v| v.collect::<Vec<_>>()))
                    .unwrap_or_default();
                if atoms.contains(&ctx.net_wm_state_above) {
                    above = true;
                    break;
                }
                std::thread::sleep(POLL);
            }
            let _ = ctx
                .conn
                .destroy_window(window)
                .unwrap()
                .check();

            assert!(
                above,
                "window manager did not apply _NET_WM_STATE_ABOVE within 3s"
            );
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

/// Wraps a finished single-path dialog for JS. Without an `id` the bare path
/// comes back (`None` → `null` on cancel, the documented contract). With one,
/// a `TaggedPathResult` comes back instead — including on cancel, where
/// `path` is `None` (→ `null`): the id is echoed on *every* reply so a
/// request/response bridge can close each request with exactly one message.
fn single_value(
    id: &Option<JsId>,
    path: Option<String>,
) -> Option<Either<String, TaggedPathResult>> {
    match id {
        Some(id) => Some(Either::B(TaggedPathResult {
            id: id.clone(),
            path,
        })),
        None => path.map(Either::A),
    }
}

/// Multi-select counterpart of `single_value`.
fn multi_value(
    id: &Option<JsId>,
    paths: Option<Vec<String>>,
) -> Option<Either<Vec<String>, TaggedPathsResult>> {
    match id {
        Some(id) => Some(Either::B(TaggedPathsResult {
            id: id.clone(),
            paths,
        })),
        None => paths.map(Either::A),
    }
}

/// Single-path dialogs: `pickFolder` / `pickFile` / `saveFile`.
impl Task for DialogTask<String> {
    type Output = Step;
    type JsValue = Option<Either<String, TaggedPathResult>>;

    fn compute(&mut self) -> Result<Self::Output> {
        run_step(self.kind, self.cfg.clone())
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        let path = finish_step(output)?.and_then(|paths| paths.into_iter().next());
        Ok(single_value(&self.cfg.id, path))
    }
}

/// Multi-select: `pickFiles`.
impl Task for DialogTask<Vec<String>> {
    type Output = Step;
    type JsValue = Option<Either<Vec<String>, TaggedPathsResult>>;

    fn compute(&mut self) -> Result<Self::Output> {
        run_step(self.kind, self.cfg.clone())
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(multi_value(&self.cfg.id, finish_step(output)?))
    }
}

// ------------------------------------------------------------------ exports --

/// Show a "select folder" dialog.
///
/// Resolves to the folder path, or `null` when the user cancels. With
/// `options.id`, resolves to `{ id, path }` instead (`path` is `null` on
/// cancel), so the reply always carries the request's id.
#[napi(
    ts_type = "(options: DialogOptions & { id: string | number }): Promise<TaggedPathResult>;\nexport declare function pickFolder(options?: DialogOptions | undefined | null): Promise<string | null>"
)]
pub fn pick_folder(options: Option<DialogOptions>) -> Result<AsyncTask<DialogTask<String>>> {
    let cfg = config_from(options)?;
    Ok(AsyncTask::new(DialogTask::new(Kind::PickFolder, cfg)))
}

/// Show an "open file" dialog.
///
/// Resolves to the file path, or `null` when the user cancels. With
/// `options.id`, resolves to `{ id, path }` instead (`path` is `null` on
/// cancel), so the reply always carries the request's id.
#[napi(
    ts_type = "(options: DialogOptions & { id: string | number }): Promise<TaggedPathResult>;\nexport declare function pickFile(options?: DialogOptions | undefined | null): Promise<string | null>"
)]
pub fn pick_file(options: Option<DialogOptions>) -> Result<AsyncTask<DialogTask<String>>> {
    let cfg = config_from(options)?;
    Ok(AsyncTask::new(DialogTask::new(Kind::PickFile, cfg)))
}

/// Show an "open file(s)" multi-select dialog.
///
/// Resolves to the selected file paths, or `null` when the user cancels. With
/// `options.id`, resolves to `{ id, paths }` instead (`paths` is `null` on
/// cancel), so the reply always carries the request's id.
#[napi(
    ts_type = "(options: DialogOptions & { id: string | number }): Promise<TaggedPathsResult>;\nexport declare function pickFiles(options?: DialogOptions | undefined | null): Promise<string[] | null>"
)]
pub fn pick_files(options: Option<DialogOptions>) -> Result<AsyncTask<DialogTask<Vec<String>>>> {
    let cfg = config_from(options)?;
    Ok(AsyncTask::new(DialogTask::new(Kind::PickFiles, cfg)))
}

/// Show a "save file" dialog.
///
/// Resolves to the target path, or `null` when the user cancels. With
/// `options.id`, resolves to `{ id, path }` instead (`path` is `null` on
/// cancel), so the reply always carries the request's id.
#[napi(
    ts_type = "(options: SaveDialogOptions & { id: string | number }): Promise<TaggedPathResult>;\nexport declare function saveFile(options?: SaveDialogOptions | undefined | null): Promise<string | null>"
)]
pub fn save_file(options: Option<SaveDialogOptions>) -> Result<AsyncTask<DialogTask<String>>> {
    let cfg = match options {
        Some(o) => build_config(
            o.title,
            o.defaultPath,
            o.defaultName,
            o.filters,
            o.id,
            o.alwaysOnTop,
        )?,
        None => build_config(None, None, None, None, None, None)?,
    };
    Ok(AsyncTask::new(DialogTask::new(Kind::SaveFile, cfg)))
}

fn config_from(options: Option<DialogOptions>) -> Result<Config> {
    match options {
        Some(o) => build_config(o.title, o.defaultPath, None, o.filters, o.id, o.alwaysOnTop),
        None => build_config(None, None, None, None, None, None),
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

    fn id_str(s: &str) -> JsId {
        Either::A(s.to_string())
    }

    /// `id` is a correlation token: blank strings and non-finite numbers are
    /// caller bugs and must be rejected before any dialog opens.
    #[test]
    fn valid_id_accepts_strings_and_finite_numbers() {
        assert!(valid_id(id_str("task-1")).is_ok());
        assert!(valid_id(id_str(" 0 ")).is_ok()); // kept verbatim
        assert!(valid_id(Either::B(0.0)).is_ok());
        assert!(valid_id(Either::B(-1.5)).is_ok());
    }

    #[test]
    fn valid_id_rejects_blank_and_non_finite() {
        assert!(valid_id(id_str("")).is_err());
        assert!(valid_id(id_str("   ")).is_err());
        assert!(valid_id(Either::B(f64::NAN)).is_err());
        assert!(valid_id(Either::B(f64::INFINITY)).is_err());
    }

    /// `alwaysOnTop` defaults to on; an explicit `false` is honored.
    #[test]
    fn always_on_top_defaults_to_true() {
        let cfg = build_config(None, None, None, None, None, None).unwrap();
        assert!(cfg.always_on_top);
        let cfg = build_config(None, None, None, None, None, Some(true)).unwrap();
        assert!(cfg.always_on_top);
        let cfg = build_config(None, None, None, None, None, Some(false)).unwrap();
        assert!(!cfg.always_on_top);
    }

    /// Asserts the tagged result echoes `id` verbatim.
    fn assert_id(got: &JsId, want: &str) {
        match got {
            Either::A(s) => assert_eq!(s, want),
            Either::B(n) => panic!("expected string id, got number {n}"),
        }
    }

    /// Without `id` the bare shape is returned and cancel is plain `None`
    /// (JS `null`) — the documented contract.
    #[test]
    fn no_id_keeps_the_bare_shape() {
        assert!(single_value(&None, None).is_none());
        match single_value(&None, Some("/tmp/a".into())) {
            Some(Either::A(p)) => assert_eq!(p, "/tmp/a"),
            _ => panic!("expected bare path"),
        }
        assert!(multi_value(&None, None).is_none());
        match multi_value(&None, Some(vec!["/tmp/a".into()])) {
            Some(Either::A(ps)) => assert_eq!(ps, vec!["/tmp/a"]),
            _ => panic!("expected bare paths"),
        }
    }

    /// With `id` the tagged shape is returned on *every* outcome — including
    /// cancel, where the path is `None` (JS `null`) but the id is still echoed,
    /// so a request/response bridge can close each request exactly once.
    #[test]
    fn with_id_echoes_id_even_on_cancel() {
        let id = Some(id_str("task-1"));

        match single_value(&id, None) {
            Some(Either::B(r)) => {
                assert_id(&r.id, "task-1");
                assert_eq!(r.path, None);
            }
            _ => panic!("expected tagged result on cancel"),
        }
        match single_value(&id, Some("/tmp/a".into())) {
            Some(Either::B(r)) => {
                assert_id(&r.id, "task-1");
                assert_eq!(r.path, Some("/tmp/a".into()));
            }
            _ => panic!("expected tagged result"),
        }
        match multi_value(&id, None) {
            Some(Either::B(r)) => {
                assert_id(&r.id, "task-1");
                assert_eq!(r.paths, None);
            }
            _ => panic!("expected tagged result on cancel"),
        }
        match multi_value(&id, Some(vec!["/tmp/a".into(), "/tmp/b".into()])) {
            Some(Either::B(r)) => assert_eq!(r.paths.unwrap().len(), 2),
            _ => panic!("expected tagged result"),
        }
    }

    /// Number ids keep their JS type across the round trip (`42` in, `42`
    /// out — not `"42"`), so `===` matching works either way.
    #[test]
    fn numeric_id_round_trips_as_a_number() {
        let id = Some(Either::B(42.0));
        match single_value(&id, Some("/tmp/a".into())) {
            Some(Either::B(r)) => match r.id {
                Either::B(n) => assert_eq!(n, 42.0),
                Either::A(s) => panic!("expected number id, got string {s}"),
            },
            _ => panic!("expected tagged result"),
        }
    }
}
