//! The Windows calls. Every `unsafe` block in the program is in this file, so
//! reviewing the platform glue means reviewing one module.

/// Takes the name that marks "a handler is running", reporting whether it was
/// free. The handle is deliberately never closed: the name must stay taken for
/// as long as this process runs, and Windows releases it when the process ends.
pub fn claim_single_instance() -> bool {
    use windows::core::w;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;

    unsafe {
        match CreateMutexW(None, true, w!("Local\\msi-hotkeys-single-instance")) {
            Ok(_) => GetLastError() != ERROR_ALREADY_EXISTS,
            Err(_) => false,
        }
    }
}

/// A windows-subsystem program starts with no console, so the reading modes
/// borrow the one they were launched from and point the standard handles at it.
/// Without re-opening `CONOUT$` the handles stay invalid and nothing is printed.
pub fn attach_parent_console() {
    use windows::core::{s, PCSTR};
    use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileA, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::Console::{
        AttachConsole, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
        STD_OUTPUT_HANDLE,
    };

    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS).is_err() {
            return;
        }

        let open = |name: PCSTR, access: u32| -> Option<HANDLE> {
            CreateFileA(
                name,
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .ok()
        };

        if let Some(out) = open(s!("CONOUT$"), GENERIC_WRITE.0) {
            let _ = SetStdHandle(STD_OUTPUT_HANDLE, out);
            let _ = SetStdHandle(STD_ERROR_HANDLE, out);
        }
        if let Some(input) = open(s!("CONIN$"), GENERIC_READ.0) {
            let _ = SetStdHandle(STD_INPUT_HANDLE, input);
        }
    }
}

/// Hands the buttons back when the console window is closed or Ctrl+C pressed,
/// then leaves.
/// Without it Ctrl+C would leave the buttons with this process, which is
/// survivable but untidy: the firmware should get them back.
pub fn release_buttons_on_console_exit() {
    use windows::core::BOOL;
    use windows::Win32::System::Console::SetConsoleCtrlHandler;

    unsafe extern "system" fn on_exit_signal(_kind: u32) -> BOOL {
        crate::handler::release_buttons();
        std::process::exit(0);
    }

    unsafe {
        let _ = SetConsoleCtrlHandler(Some(on_exit_signal), true);
    }
}

/// Turns on escape-sequence handling for this console, reporting whether it
/// worked. A redirected or very old console will refuse, which is why the caller
/// keeps a fallback.
pub fn enable_virtual_terminal() -> bool {
    use windows::Win32::System::Console::{
        GetConsoleMode, GetStdHandle, SetConsoleMode, CONSOLE_MODE,
        ENABLE_VIRTUAL_TERMINAL_PROCESSING, STD_OUTPUT_HANDLE,
    };

    unsafe {
        let Ok(handle) = GetStdHandle(STD_OUTPUT_HANDLE) else {
            return false;
        };
        let mut mode = CONSOLE_MODE::default();
        if GetConsoleMode(handle, &raw mut mode).is_err() {
            return false;
        }
        SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING).is_ok()
    }
}

/// Drains the thread's message queue. A tray icon is a window behind the scenes,
/// and without this it never hears about a click.
pub fn pump_messages() {
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
    };

    unsafe {
        let mut message = MSG::default();
        while PeekMessageW(&raw mut message, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&raw const message);
            DispatchMessageW(&raw const message);
        }
    }
}

/// A timer on this thread, calling `tick` every `every`. Thread timers carry a
/// callback rather than a window, and `DispatchMessage` runs it from any message
/// loop on the thread — `pump_messages`, or the modal one of an open menu.
///
/// One timer per thread: the callback is kept in a thread-local, since the
/// Windows callback has nowhere to carry it.
pub fn start_timer(every: std::time::Duration, tick: fn()) -> usize {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::SetTimer;

    unsafe extern "system" fn on_timer(_: HWND, _: u32, _: usize, _: u32) {
        if let Some(tick) = TICK.get() {
            tick();
        }
    }

    TICK.set(Some(tick));
    let millis = u32::try_from(every.as_millis()).unwrap_or(u32::MAX);
    unsafe { SetTimer(None, 0, millis, Some(on_timer)) }
}

pub fn stop_timer(id: usize) {
    use windows::Win32::UI::WindowsAndMessaging::KillTimer;

    TICK.set(None);
    unsafe {
        let _ = KillTimer(None, id);
    }
}

thread_local! {
    static TICK: std::cell::Cell<Option<fn()>> = const { std::cell::Cell::new(None) };
}

/// Arranges for `callback` to run when Windows ends the session — shutdown,
/// restart or sign-out — reporting whether that could be set up.
///
/// The notice comes as `WM_ENDSESSION` to top-level windows only, and the tray
/// icon's own window belongs to its crate, so a hidden window is made here for
/// the purpose. It lives on the calling thread, which must keep pumping
/// messages, and is never destroyed: it is wanted for as long as the process
/// runs. Windows allows a few seconds for the callback before it ends the
/// process regardless.
pub fn on_session_end(callback: fn()) -> bool {
    use windows::core::w;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, RegisterClassW, WINDOW_EX_STYLE, WM_ENDSESSION,
        WM_QUERYENDSESSION, WNDCLASSW, WS_OVERLAPPED,
    };

    unsafe extern "system" fn procedure(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match message {
            // No objection to the session ending.
            WM_QUERYENDSESSION => LRESULT(1),
            WM_ENDSESSION => {
                // Zero means the shutdown was called off after the query.
                if wparam.0 != 0 {
                    if let Some(callback) = SESSION_END.get() {
                        callback();
                    }
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
        }
    }

    let _ = SESSION_END.set(callback);

    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return false;
        };
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: module.into(),
            lpszClassName: w!("msi-hotkeys-session"),
            ..Default::default()
        };
        if RegisterClassW(&raw const class) == 0 {
            return false;
        }
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("msi-hotkeys-session"),
            w!("msi-hotkeys"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(module.into()),
            None,
        )
        .is_ok()
    }
}

static SESSION_END: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Repaints any popup menu this thread has open. A menu draws its items when it
/// opens and on hover, so text changed underneath it stays stale until this.
pub fn redraw_open_menus() {
    use windows::core::BOOL;
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::Graphics::Gdi::InvalidateRect;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{EnumThreadWindows, GetClassNameW};

    unsafe extern "system" fn each(window: HWND, _: LPARAM) -> BOOL {
        let mut class = [0u16; 16];
        let length = unsafe { GetClassNameW(window, &mut class) };
        // "#32768" is the system class of a popup menu's window.
        let length = usize::try_from(length).unwrap_or(0);
        if String::from_utf16_lossy(&class[..length]) == "#32768" {
            unsafe {
                let _ = InvalidateRect(Some(window), None, false);
            }
        }
        BOOL(1)
    }

    unsafe {
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(each), LPARAM(0));
    }
}

/// Whether the taskbar uses the light theme, as Windows 10 1903 and later allow.
/// Older systems have no such value and a dark taskbar, which is the default.
pub fn taskbar_is_light() -> bool {
    use windows::core::w;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

    let mut value: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&raw mut size),
        )
    };
    status.is_ok() && value != 0
}

/// Shows a toast. An unpackaged Win32 program has no `AppUserModelID` of its own
/// and a toast sent without one is silently dropped, so PowerShell's registered
/// id is borrowed — the usual way around that.
pub fn notify(title: &str, body: &str) {
    use tauri_winrt_notification::Toast;

    if let Err(e) = Toast::new(Toast::POWERSHELL_APP_ID)
        .title(title)
        .text1(body)
        .show()
    {
        eprintln!("toast failed: {e}");
    }
}
