use super::*;

pub fn focus_session(session: &AgentSession) -> SessionFocusResult {
    match session.focus_target {
        AgentSessionFocusTarget::Transcript { .. } => SessionFocusResult::unsupported(
            "This file-only session has no focusable Windows window.",
        ),
        AgentSessionFocusTarget::None => {
            SessionFocusResult::unsupported("This session has no focus target on Windows.")
        }
        AgentSessionFocusTarget::Process { pid } => {
            if !is_local_host(&session.host) {
                return SessionFocusResult::unsupported(
                    "Remote session focus is not supported from this Windows desktop.",
                );
            }

            focus_process(pid)
        }
    }
}

fn is_local_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost")
        || host == "127.0.0.1"
        || host == "::1"
        || host.is_empty()
    {
        return true;
    }

    std::env::var("COMPUTERNAME")
        .map(|name| name.eq_ignore_ascii_case(host))
        .unwrap_or(false)
}

#[cfg(windows)]
fn focus_process(pid: u32) -> SessionFocusResult {
    use windows::Win32::UI::WindowsAndMessaging::{SW_RESTORE, SetForegroundWindow, ShowWindow};

    let window = match find_visible_window(pid) {
        Ok(Some(window)) => window,
        Ok(None) => {
            return SessionFocusResult::failed("No focusable window was found for this session.");
        }
        Err(_) => {
            return SessionFocusResult::failed("Windows could not enumerate application windows.");
        }
    };
    unsafe {
        let _ = ShowWindow(window, SW_RESTORE);
        if SetForegroundWindow(window).as_bool() {
            SessionFocusResult::focused()
        } else {
            SessionFocusResult::failed("Windows denied the request to focus this session.")
        }
    }
}

/// Finds the first visible top-level window owned by `pid`.
#[cfg(windows)]
fn find_visible_window(
    pid: u32,
) -> windows::core::Result<Option<windows::Win32::Foundation::HWND>> {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
    };
    use windows::core::BOOL;

    struct Search {
        pid: u32,
        window: Option<HWND>,
    }

    unsafe extern "system" fn find_window(hwnd: HWND, data: LPARAM) -> BOOL {
        let search = unsafe { &mut *(data.0 as *mut Search) };
        let mut window_pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut window_pid)) };
        if window_pid == search.pid && unsafe { IsWindowVisible(hwnd).as_bool() } {
            search.window = Some(hwnd);
            return BOOL(0);
        }
        BOOL(1)
    }

    let mut search = Search { pid, window: None };
    let enumerated =
        unsafe { EnumWindows(Some(find_window), LPARAM(&mut search as *mut _ as isize)) };
    // Stopping at the first match (the callback returns FALSE) makes EnumWindows
    // itself return FALSE, which windows-rs reports as an error. A match wins
    // over that return value; only a run that found nothing can be a real
    // enumeration failure.
    if let Some(window) = search.window {
        return Ok(Some(window));
    }
    enumerated.map(|()| None)
}

#[cfg(not(windows))]
fn focus_process(_pid: u32) -> SessionFocusResult {
    SessionFocusResult::unsupported("Process focus requires the Windows desktop shell.")
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::EnumWindows;
    use windows::core::BOOL;

    /// Walks every top-level window without stopping early.
    fn desktop_lists_window(target: HWND) -> bool {
        unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> BOOL {
            let search = unsafe { &mut *(data.0 as *mut (HWND, bool)) };
            if hwnd == search.0 {
                search.1 = true;
            }
            BOOL(1)
        }
        let mut search = (target, false);
        let _ = unsafe { EnumWindows(Some(visit), LPARAM(&mut search as *mut _ as isize)) };
        search.1
    }
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    };
    use windows::core::w;

    #[test]
    fn finds_a_visible_window_of_the_process() {
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!("Ceiling focus test"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                0,
                0,
                200,
                100,
                None,
                None,
                None,
                None,
            )
        }
        .expect("create test window");

        let found = find_visible_window(unsafe { GetCurrentProcessId() });
        let desktop_lists_it = desktop_lists_window(window);
        unsafe {
            let _ = DestroyWindow(window);
        }

        if !desktop_lists_it {
            // Non-interactive sessions (a service or SSH logon) have no desktop
            // that EnumWindows reports this window on.
            eprintln!("skipped: no interactive desktop lists the test window");
            return;
        }
        assert!(
            matches!(found, Ok(Some(_))),
            "expected a visible window for this process, got {found:?}"
        );
    }
}
