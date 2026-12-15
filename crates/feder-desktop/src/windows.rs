//! Native Windows desktop integration: Win32 foreground observer, low-level keyboard hook
//! for push-to-talk, Win32 clipboard publication, and SendInput Ctrl+V paste.

pub(crate) mod observer {
    use crate::DesktopEvent;
    use anyhow::{Context, Result, ensure};
    use feder_core::target::{TargetIdentity, TargetPermit, WeakTargetPermit};
    use std::{
        ffi::OsString,
        os::windows::ffi::OsStringExt,
        path::Path,
        sync::{Arc, Mutex},
        time::Duration,
    };
    use tokio::sync::broadcast;
    use tokio_util::sync::CancellationToken;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HWND},
        System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        },
        UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
    };

    #[derive(Default)]
    pub(crate) struct State {
        pub healthy: bool,
        current: Option<TargetIdentity>,
        permits: Vec<WeakTargetPermit>,
    }

    impl State {
        fn invalidate_departure(&mut self, current: &Option<TargetIdentity>) {
            self.permits.retain(|weak| {
                if let Some(permit) = weak.upgrade() {
                    if current.as_ref() != Some(&permit.identity) {
                        permit.revoke();
                    }
                    permit.is_valid()
                } else {
                    false
                }
            });
        }

        fn observe(&mut self, current: Option<TargetIdentity>) {
            self.invalidate_departure(&current);
            self.current = current;
        }

        fn reserve(&mut self) -> Result<TargetPermit> {
            ensure!(self.healthy, "Windows focus observer is unavailable");
            let current = query_foreground_window().or_else(|| self.current.clone());
            self.observe(current);
            let identity = self.current.clone().context("No active target window")?;
            ensure!(
                !identity.window_id.trim().is_empty()
                    && !identity.application.trim().is_empty()
                    && identity.pid > 0,
                "The active window has no valid process identity"
            );
            ensure!(
                identity.pid != std::process::id(),
                "Feder cannot insert into its own window"
            );
            let permit = TargetPermit::new(identity);
            self.permits
                .retain(|weak| weak.upgrade().is_some_and(|p| p.is_valid()));
            self.permits.push(permit.downgrade());
            Ok(permit)
        }

        pub(crate) fn revoke(&mut self) {
            for weak in &self.permits {
                if let Some(permit) = weak.upgrade() {
                    permit.revoke();
                }
            }
            self.permits.clear();
        }
    }

    pub(crate) fn query_foreground_window() -> Option<TargetIdentity> {
        let hwnd: HWND = unsafe { GetForegroundWindow() };
        if hwnd.is_null() {
            return None;
        }
        let mut pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
        if pid == 0 {
            return None;
        }
        let application = process_name(pid).unwrap_or_else(|| format!("pid-{pid}"));
        Some(TargetIdentity {
            window_id: format!("0x{:x}", hwnd as usize),
            application,
            pid,
        })
    }

    fn process_name(pid: u32) -> Option<String> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) };
        unsafe {
            CloseHandle(handle);
        }
        if ok == 0 || len == 0 {
            return None;
        }
        let full = OsString::from_wide(&buf[..len as usize]);
        Path::new(&full)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
    }

    pub(crate) struct Observer {
        pub state: Arc<Mutex<State>>,
        stop: CancellationToken,
        task: tokio::task::JoinHandle<()>,
    }

    impl Observer {
        pub async fn start(_events: broadcast::Sender<DesktopEvent>) -> Result<Self> {
            let state = Arc::new(Mutex::new(State {
                healthy: true,
                current: query_foreground_window(),
                permits: Vec::new(),
            }));
            let stop = CancellationToken::new();
            let poll_state = state.clone();
            let poll_stop = stop.clone();
            let task = tokio::spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_millis(50));
                loop {
                    tokio::select! {
                        _ = poll_stop.cancelled() => break,
                        _ = interval.tick() => {
                            let current = query_foreground_window();
                            let mut guard = poll_state.lock().unwrap();
                            guard.observe(current);
                        }
                    }
                }
            });
            Ok(Self { state, stop, task })
        }

        pub fn ensure_healthy(&self) -> Result<()> {
            ensure!(
                self.state.lock().unwrap().healthy,
                "Windows focus observer is unavailable"
            );
            Ok(())
        }

        pub fn reserve(&self) -> Result<TargetPermit> {
            self.state.lock().unwrap().reserve()
        }

        pub fn revoke_all(&self) {
            self.state.lock().unwrap().revoke();
        }

        pub async fn snapshot(&self) -> Result<Option<TargetIdentity>> {
            let current = query_foreground_window();
            self.state.lock().unwrap().observe(current.clone());
            Ok(current)
        }

        pub async fn stop(&self) -> Result<()> {
            self.stop.cancel();
            self.task.abort();
            Ok(())
        }
    }
}

pub(crate) mod clipboard {
    use anyhow::{Context, Result, ensure};
    use feder_core::target::{DispatchStage, TargetPermit};
    use std::{path::PathBuf, ptr, thread, time::Duration};
    use windows_sys::Win32::{
        Foundation::{GlobalFree, HGLOBAL},
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
            Ole::CF_UNICODETEXT,
        },
    };

    pub const MAX_TEXT: usize = 1024 * 1024;

    pub(crate) struct PublishFailure {
        pub stage: DispatchStage,
        pub detail: String,
    }

    pub(crate) struct ClipboardOwner;

    impl ClipboardOwner {
        pub fn new(_path: PathBuf) -> Self {
            Self
        }

        pub async fn publish(
            &mut self,
            text: &str,
            permit: Option<&TargetPermit>,
        ) -> std::result::Result<(), PublishFailure> {
            let text = text.to_owned();
            if text.len() > MAX_TEXT {
                return Err(PublishFailure {
                    stage: DispatchStage::Unchanged,
                    detail: "Transcript exceeds clipboard limit".into(),
                });
            }
            if let Some(permit) = permit
                && !permit.is_valid()
            {
                return Err(PublishFailure {
                    stage: DispatchStage::Unchanged,
                    detail: "Insertion eligibility was revoked".into(),
                });
            }
            tokio::task::spawn_blocking(move || write_win32_clipboard(&text))
                .await
                .map_err(|e| PublishFailure {
                    stage: DispatchStage::Unchanged,
                    detail: format!("Clipboard task failed: {e}"),
                })?
                .map_err(|e| PublishFailure {
                    stage: DispatchStage::Unchanged,
                    detail: e.to_string(),
                })
        }

        pub fn ensure_serving(&self) -> Result<()> {
            Ok(())
        }

        pub async fn stop(&mut self) -> Result<()> {
            Ok(())
        }
    }

    fn write_win32_clipboard(text: &str) -> Result<()> {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = wide.len() * std::mem::size_of::<u16>();

        let mut opened = false;
        for _ in 0..10 {
            if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
                opened = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        ensure!(opened, "Cannot open Windows clipboard");

        let result = (|| {
            ensure!(
                unsafe { EmptyClipboard() } != 0,
                "Cannot empty Windows clipboard"
            );
            let hmem: HGLOBAL = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes) };
            ensure!(!hmem.is_null(), "GlobalAlloc failed for clipboard text");
            let ptr = unsafe { GlobalLock(hmem) } as *mut u16;
            if ptr.is_null() {
                unsafe {
                    GlobalFree(hmem);
                }
                anyhow::bail!("GlobalLock failed for clipboard text");
            }
            unsafe {
                ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                GlobalUnlock(hmem);
            }
            let set = unsafe { SetClipboardData(CF_UNICODETEXT as u32, hmem) };
            if set.is_null() {
                unsafe {
                    GlobalFree(hmem);
                }
                anyhow::bail!("SetClipboardData failed");
            }
            Ok(())
        })();

        unsafe {
            CloseClipboard();
        }
        result.context("Windows clipboard publication failed")
    }
}

pub(crate) mod shortcuts {
    use crate::{DesktopEvent, observer};
    use anyhow::{Context, Result, anyhow};
    use feder_core::target::TargetPermit;
    use std::{
        mem::size_of,
        ptr,
        sync::{
            Arc, Mutex, OnceLock,
            atomic::{AtomicBool, AtomicU32, Ordering},
        },
        thread,
    };
    use tokio::sync::broadcast;
    use windows_sys::Win32::{
        Foundation::{LPARAM, LRESULT, WPARAM},
        System::Threading::GetCurrentThreadId,
        UI::{
            Input::KeyboardAndMouse::{
                INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VK_CONTROL,
                VK_F1, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_F10, VK_F11,
                VK_F12, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU,
                VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SPACE, VK_V,
            },
            WindowsAndMessaging::{
                CallNextHookEx, GetMessageW, KBDLLHOOKSTRUCT, MSG, PostThreadMessageW,
                SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP,
                WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
            },
        },
    };

    pub(crate) struct PasteFailure {
        pub dispatched: bool,
        pub error: anyhow::Error,
    }

    #[derive(Clone, Copy)]
    struct HotkeySpec {
        ctrl: bool,
        alt: bool,
        shift: bool,
        win: bool,
        vk: u32,
    }

    struct HookContext {
        spec: HotkeySpec,
        events: broadcast::Sender<DesktopEvent>,
        ctrl_down: AtomicBool,
        alt_down: AtomicBool,
        shift_down: AtomicBool,
        win_down: AtomicBool,
        active: AtomicBool,
    }

    static ACTIVE_HOOK: OnceLock<Mutex<Option<Arc<HookContext>>>> = OnceLock::new();

    fn hook_slot() -> &'static Mutex<Option<Arc<HookContext>>> {
        ACTIVE_HOOK.get_or_init(|| Mutex::new(None))
    }

    unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code >= 0 {
            let kb = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
            let vk = kb.vkCode;
            let is_down = wparam as u32 == WM_KEYDOWN || wparam as u32 == WM_SYSKEYDOWN;
            let is_up = wparam as u32 == WM_KEYUP || wparam as u32 == WM_SYSKEYUP;

            if let Ok(guard) = hook_slot().try_lock()
                && let Some(ctx) = guard.as_ref()
            {
                if is_down || is_up {
                    match vk as u16 {
                        VK_CONTROL | VK_LCONTROL | VK_RCONTROL => {
                            ctx.ctrl_down.store(is_down, Ordering::Relaxed);
                        }
                        VK_MENU | VK_LMENU | VK_RMENU => {
                            ctx.alt_down.store(is_down, Ordering::Relaxed);
                        }
                        VK_SHIFT | VK_LSHIFT | VK_RSHIFT => {
                            ctx.shift_down.store(is_down, Ordering::Relaxed);
                        }
                        VK_LWIN | VK_RWIN => {
                            ctx.win_down.store(is_down, Ordering::Relaxed);
                        }
                        _ => {}
                    }

                    let mods_match = (!ctx.spec.ctrl || ctx.ctrl_down.load(Ordering::Relaxed))
                        && (!ctx.spec.alt || ctx.alt_down.load(Ordering::Relaxed))
                        && (!ctx.spec.shift || ctx.shift_down.load(Ordering::Relaxed))
                        && (!ctx.spec.win || ctx.win_down.load(Ordering::Relaxed));

                    if is_down && vk == ctx.spec.vk && mods_match {
                        if !ctx.active.swap(true, Ordering::AcqRel) {
                            let _ = ctx.events.send(DesktopEvent::HoldPressed);
                        }
                    } else if is_up && ctx.active.load(Ordering::Acquire) {
                        let released_trigger = vk == ctx.spec.vk
                            || (ctx.spec.ctrl && !ctx.ctrl_down.load(Ordering::Relaxed))
                            || (ctx.spec.alt && !ctx.alt_down.load(Ordering::Relaxed))
                            || (ctx.spec.shift && !ctx.shift_down.load(Ordering::Relaxed))
                            || (ctx.spec.win && !ctx.win_down.load(Ordering::Relaxed));
                        if released_trigger && ctx.active.swap(false, Ordering::AcqRel) {
                            let _ = ctx.events.send(DesktopEvent::HoldReleased);
                        }
                    }
                }
            }
        }
        unsafe { CallNextHookEx(ptr::null_mut(), code, wparam, lparam) }
    }

    fn parse_hotkey(raw: &str) -> (HotkeySpec, String) {
        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        let mut win = false;
        let mut vk: Option<u32> = None;

        for token in raw.split('+').map(str::trim).filter(|s| !s.is_empty()) {
            match token.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => ctrl = true,
                "alt" => alt = true,
                "shift" => shift = true,
                "meta" | "super" | "win" => win = true,
                "space" => vk = Some(VK_SPACE as u32),
                "f1" => vk = Some(VK_F1 as u32),
                "f2" => vk = Some(VK_F2 as u32),
                "f3" => vk = Some(VK_F3 as u32),
                "f4" => vk = Some(VK_F4 as u32),
                "f5" => vk = Some(VK_F5 as u32),
                "f6" => vk = Some(VK_F6 as u32),
                "f7" => vk = Some(VK_F7 as u32),
                "f8" => vk = Some(VK_F8 as u32),
                "f9" => vk = Some(VK_F9 as u32),
                "f10" => vk = Some(VK_F10 as u32),
                "f11" => vk = Some(VK_F11 as u32),
                "f12" => vk = Some(VK_F12 as u32),
                single if single.len() == 1 => {
                    let ch = single.as_bytes()[0].to_ascii_uppercase();
                    if ch.is_ascii_alphanumeric() {
                        vk = Some(ch as u32);
                    }
                }
                _ => {}
            }
        }

        let spec = HotkeySpec {
            ctrl,
            alt,
            shift,
            win,
            vk: vk.unwrap_or(VK_F8 as u32),
        };
        let label = if vk.is_some() {
            raw.trim().to_owned()
        } else {
            "F8".to_owned()
        };
        (spec, label)
    }

    pub(crate) struct HoldSession {
        pub binding: Arc<Mutex<String>>,
        thread_id: Arc<AtomicU32>,
        thread: Option<thread::JoinHandle<()>>,
    }

    impl HoldSession {
        pub async fn start(
            preferred: &str,
            events: broadcast::Sender<DesktopEvent>,
            _state: Arc<Mutex<observer::State>>,
        ) -> Result<Self> {
            let (spec, label) = parse_hotkey(preferred);
            let ctx = Arc::new(HookContext {
                spec,
                events,
                ctrl_down: AtomicBool::new(false),
                alt_down: AtomicBool::new(false),
                shift_down: AtomicBool::new(false),
                win_down: AtomicBool::new(false),
                active: AtomicBool::new(false),
            });
            *hook_slot().lock().unwrap() = Some(ctx);

            let thread_id = Arc::new(AtomicU32::new(0));
            let tid_clone = thread_id.clone();
            let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<()>>(1);

            let handle = thread::spawn(move || {
                let tid = unsafe { GetCurrentThreadId() };
                tid_clone.store(tid, Ordering::Release);
                let hook = unsafe {
                    SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), ptr::null_mut(), 0)
                };
                if hook.is_null() {
                    let _ = ready_tx.send(Err(anyhow!("SetWindowsHookExW failed")));
                    return;
                }
                let _ = ready_tx.send(Ok(()));
                let mut msg: MSG = unsafe { std::mem::zeroed() };
                while unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) } > 0 {}
                unsafe {
                    UnhookWindowsHookEx(hook);
                }
            });

            ready_rx
                .recv()
                .context("Windows keyboard hook thread exited early")??;

            Ok(Self {
                binding: Arc::new(Mutex::new(label)),
                thread_id,
                thread: Some(handle),
            })
        }

        pub async fn restore(
            events: broadcast::Sender<DesktopEvent>,
            state: Arc<Mutex<observer::State>>,
        ) -> Result<Option<Self>> {
            Self::start("Ctrl+Space", events, state).await.map(Some)
        }

        pub async fn stop(mut self) -> Result<()> {
            *hook_slot().lock().unwrap() = None;
            let tid = self.thread_id.load(Ordering::Acquire);
            if tid != 0 {
                unsafe {
                    PostThreadMessageW(tid, WM_QUIT, 0, 0);
                }
            }
            if let Some(handle) = self.thread.take() {
                let _ = tokio::task::spawn_blocking(move || handle.join()).await;
            }
            Ok(())
        }
    }

    pub(crate) async fn paste(permit: &TargetPermit) -> std::result::Result<(), PasteFailure> {
        if !permit.is_valid() {
            return Err(PasteFailure {
                dispatched: false,
                error: anyhow!("Insertion permit was revoked before Paste"),
            });
        }
        tokio::task::spawn_blocking(|| {
            let key_input = |vk: u16, flags: u32| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        wScan: 0,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            let inputs = [
                key_input(VK_CONTROL, 0),
                key_input(VK_V, 0),
                key_input(VK_V, KEYEVENTF_KEYUP),
                key_input(VK_CONTROL, KEYEVENTF_KEYUP),
            ];
            let sent = unsafe {
                SendInput(
                    inputs.len() as u32,
                    inputs.as_ptr(),
                    size_of::<INPUT>() as i32,
                )
            };
            if sent as usize != inputs.len() {
                return Err(PasteFailure {
                    dispatched: sent > 0,
                    error: anyhow!("SendInput dispatched {sent} of {} events", inputs.len()),
                });
            }
            Ok(())
        })
        .await
        .map_err(|e| PasteFailure {
            dispatched: false,
            error: anyhow!("Paste task failed: {e}"),
        })?
    }
}
