use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;

/// Controls a fullscreen, click-through, capture-excluded black overlay on the physical Host
/// display (`WDA_EXCLUDEFROMCAPTURE`) so local viewers see a blank screen while DXGI continues
/// streaming normal desktop frames to the remote Client.
pub struct PrivacyCurtainController {
    active_flag: Arc<AtomicBool>,
    state: Mutex<Option<ActiveCurtain>>,
    on_local_escape: Arc<dyn Fn() + Send + Sync>,
}

struct ActiveCurtain {
    #[cfg(windows)]
    hwnd_raw: isize,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl PrivacyCurtainController {
    pub fn new(on_local_escape: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            active_flag: Arc::new(AtomicBool::new(false)),
            state: Mutex::new(None),
            on_local_escape,
        }
    }

    pub fn is_active(&self) -> bool {
        self.active_flag.load(Ordering::Acquire)
    }

    pub fn set_active(&self, enable: bool) -> Result<(), String> {
        if enable {
            let mut guard = self.state.lock();
            if guard.is_some() && self.active_flag.load(Ordering::Acquire) {
                return Ok(());
            }
            if let Some(mut stale) = guard.take() {
                if let Some(h) = stale.thread.take() {
                    let _ = h.join();
                }
            }
            let spawned = spawn_curtain_window(
                Arc::clone(&self.active_flag),
                Arc::clone(&self.on_local_escape),
            )?;
            *guard = Some(spawned);
            Ok(())
        } else {
            let prev = self.state.lock().take();
            if let Some(mut cur) = prev {
                close_curtain_window(&mut cur);
            }
            self.active_flag.store(false, Ordering::Release);
            Ok(())
        }
    }
}

impl Drop for PrivacyCurtainController {
    fn drop(&mut self) {
        let _ = self.set_active(false);
    }
}

#[cfg(windows)]
fn spawn_curtain_window(
    active_flag: Arc<AtomicBool>,
    on_local_escape: Arc<dyn Fn() + Send + Sync>,
) -> Result<ActiveCurtain, String> {
    use std::sync::mpsc;
    use windows::core::w;
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, EndPaint, FillRect, GetStockObject, BLACK_BRUSH, HBRUSH, HDC, PAINTSTRUCT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
        GetMessageW, GetSystemMetrics, PostQuitMessage, RegisterClassW, SetLayeredWindowAttributes,
        SetWindowDisplayAffinity, TranslateMessage, CS_HREDRAW, CS_VREDRAW, LWA_ALPHA, MSG,
        SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN, WDA_EXCLUDEFROMCAPTURE, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_HOTKEY,
        WM_PAINT, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
    };

    const HOTKEY_DISABLE_PRIVACY: i32 = 1;

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_HOTKEY if wparam.0 == HOTKEY_DISABLE_PRIVACY as usize => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_ERASEBKGND => {
                let mut rc = windows::Win32::Foundation::RECT::default();
                if GetClientRect(hwnd, &mut rc).is_ok() {
                    let brush = HBRUSH(GetStockObject(BLACK_BRUSH).0);
                    let _ = FillRect(HDC(wparam.0 as *mut _), &rc, brush);
                    return LRESULT(1);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                if !hdc.is_invalid() {
                    let brush = HBRUSH(GetStockObject(BLACK_BRUSH).0);
                    let _ = FillRect(hdc, &ps.rcPaint, brush);
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                let _ = UnregisterHotKey(Some(hwnd), HOTKEY_DISABLE_PRIVACY);
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    let (ready_tx, ready_rx) = mpsc::channel::<Result<isize, String>>();
    let active_thread = Arc::clone(&active_flag);

    let thread = std::thread::Builder::new()
        .name("fastdesk-privacy-curtain".into())
        .spawn(move || unsafe {
            let hinstance = GetModuleHandleW(None).unwrap_or_default();
            let class_name = w!("FastDeskPrivacyCurtain");
            // Stock BLACK_BRUSH is owned by Windows and stays valid across RegisterClassW reuse.
            let stock_black_brush = HBRUSH(GetStockObject(BLACK_BRUSH).0);

            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinstance.into(),
                hbrBackground: stock_black_brush,
                lpszClassName: class_name,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let mut vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let mut vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let mut vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let mut vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            if vw <= 0 || vh <= 0 {
                vx = 0;
                vy = 0;
                vw = GetSystemMetrics(SM_CXSCREEN).max(1280);
                vh = GetSystemMetrics(SM_CYSCREEN).max(720);
            }

            let ex_style = WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_TRANSPARENT
                | WS_EX_LAYERED
                | WS_EX_NOACTIVATE;
            let style = WS_POPUP | WS_VISIBLE;

            let hwnd = match CreateWindowExW(
                ex_style,
                class_name,
                w!("FastDesk Privacy"),
                style,
                vx,
                vy,
                vw,
                vh,
                None,
                None,
                Some(hinstance.into()),
                None,
            ) {
                Ok(h) => h,
                Err(err) => {
                    let _ = ready_tx.send(Err(format!("CreateWindowExW failed: {err}")));
                    return;
                }
            };

            if let Err(err) = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA) {
                let _ = DestroyWindow(hwnd);
                let _ = ready_tx.send(Err(format!("SetLayeredWindowAttributes failed: {err}")));
                return;
            }

            // Exclude from DXGI / BitBlt screen capture (Windows 10 2004+).
            if let Err(err) = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
                let _ = DestroyWindow(hwnd);
                let _ = ready_tx.send(Err(format!(
                    "SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE) unsupported: {err}"
                )));
                return;
            }

            // Register Ctrl+Alt+P as local emergency hotkey to turn off Privacy Mode.
            let _ = RegisterHotKey(
                Some(hwnd),
                HOTKEY_DISABLE_PRIVACY,
                MOD_CONTROL | MOD_ALT,
                0x50,
            );

            active_thread.store(true, Ordering::Release);
            let _ = ready_tx.send(Ok(hwnd.0 as isize));

            let mut msg = MSG::default();
            let mut closed_by_hotkey = false;
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message == WM_HOTKEY && msg.wParam.0 == HOTKEY_DISABLE_PRIVACY as usize {
                    closed_by_hotkey = true;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let was_active = active_thread.swap(false, Ordering::AcqRel);
            if closed_by_hotkey || was_active {
                // Notify Host UI only if closed externally (e.g. Ctrl+Alt+P hotkey).
                if closed_by_hotkey {
                    on_local_escape();
                }
            }
        })
        .map_err(|e| format!("Failed spawning privacy curtain thread: {e}"))?;

    match ready_rx.recv() {
        Ok(Ok(hwnd_raw)) => {
            tracing::info!(
                session_id = "privacy",
                event = "privacy_curtain_enabled",
                "Host Privacy Mode enabled (WDA_EXCLUDEFROMCAPTURE)"
            );
            Ok(ActiveCurtain {
                hwnd_raw,
                thread: Some(thread),
            })
        }
        Ok(Err(err)) => {
            let _ = thread.join();
            Err(err)
        }
        Err(err) => {
            let _ = thread.join();
            Err(format!("Privacy curtain init channel failed: {err}"))
        }
    }
}

#[cfg(windows)]
fn close_curtain_window(cur: &mut ActiveCurtain) {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

    if cur.hwnd_raw != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(cur.hwnd_raw as *mut _)),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
    if let Some(h) = cur.thread.take() {
        let _ = h.join();
    }
    tracing::info!(
        session_id = "privacy",
        event = "privacy_curtain_disabled",
        "Host Privacy Mode disabled; local screen restored"
    );
}

#[cfg(not(windows))]
fn spawn_curtain_window(
    _active_flag: Arc<AtomicBool>,
    _on_local_escape: Arc<dyn Fn() + Send + Sync>,
) -> Result<ActiveCurtain, String> {
    Err("Privacy Mode overlay is only supported on Windows".into())
}

#[cfg(not(windows))]
fn close_curtain_window(_cur: &mut ActiveCurtain) {}
