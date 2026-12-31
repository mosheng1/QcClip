#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PointerButtons {
    pub(crate) left: bool,
    pub(crate) right: bool,
    pub(crate) middle: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PointerSnapshot {
    pub(crate) position: gpui::Point<f32>,
    pub(crate) buttons: PointerButtons,
    pub(crate) mouse_move_sequence: u64,
}

pub(crate) struct PointerRegionWatch {
    region: Option<gpui::Bounds<f32>>,
    was_inside: bool,
}

impl PointerRegionWatch {
    pub(crate) fn new(
        region: Option<gpui::Bounds<f32>>,
        position: Option<gpui::Point<f32>>,
    ) -> Self {
        Self {
            region,
            was_inside: region
                .zip(position)
                .is_some_and(|(region, position)| Self::contains(region, position)),
        }
    }

    pub(crate) fn contains(region: gpui::Bounds<f32>, position: gpui::Point<f32>) -> bool {
        position.x >= region.origin.x
            && position.x < region.origin.x + region.size.width
            && position.y >= region.origin.y
            && position.y < region.origin.y + region.size.height
    }

    pub(crate) fn should_notify(&mut self, position: gpui::Point<f32>) -> bool {
        let Some(region) = self.region else {
            return true;
        };
        let inside = Self::contains(region, position);
        let changed = inside != self.was_inside;
        self.was_inside = inside;
        changed
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum GlobalMouseEvent {
    MouseDown {
        sequence: u64,
        position: gpui::Point<f32>,
        foreground_window: Option<isize>,
    },
    MouseUp {
        position: gpui::Point<f32>,
        left_pressed: bool,
    },
}

#[cfg(target_os = "windows")]
mod windows_input {
    use std::{
        sync::{Arc, Mutex, OnceLock, mpsc},
        thread,
        time::Duration,
    };

    use raw_input::{Display, Event, Listen, MouseButton, Simulate, SubscriptionHandle};
    use windows::Win32::UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_RCONTROL, VK_RMENU,
            VK_RSHIFT, VK_RWIN,
        },
        WindowsAndMessaging::GetForegroundWindow,
    };

    use super::{GlobalMouseEvent, PointerButtons, PointerRegionWatch, PointerSnapshot};

    static INPUT_STATE: OnceLock<Arc<Mutex<InputState>>> = OnceLock::new();
    static SCROLL_COMPAT_HOOK: Mutex<Option<ScrollCompatHookThread>> = Mutex::new(None);
    static CURRENT_TRIGGER_KEY: Mutex<Option<TriggerKey>> = Mutex::new(None);
    static SHORTCUT_SIMULATION_LOCK: Mutex<()> = Mutex::new(());
    const PHYSICAL_KEY_COUNT: usize = raw_input::Key::Unidentified as usize + 1;
    static PHYSICAL_KEY_STATE: OnceLock<Mutex<PhysicalKeySnapshot>> = OnceLock::new();

    /// 运行低级鼠标钩子的专用线程。
    ///
    /// 低级钩子回调在安装线程的消息循环中执行，系统会等待回调返回后才继续分发鼠标事件。
    /// 放在独立线程里，避免 GPUI 主线程繁忙时拖慢全系统鼠标，或因超时被系统静默移除钩子。
    struct ScrollCompatHookThread {
        thread_id: u32,
        handle: thread::JoinHandle<Result<(), String>>,
    }

    pub(crate) fn set_inactive_window_scroll_compatibility(enabled: bool) -> Result<(), String> {
        use windows::Win32::{
            Foundation::{LPARAM, WPARAM},
            UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT},
        };

        let mut current = match SCROLL_COMPAT_HOOK.lock() {
            Ok(current) => current,
            Err(poisoned) => poisoned.into_inner(),
        };
        if enabled {
            if current.is_none() {
                *current = Some(spawn_scroll_compat_hook_thread()?);
            }
            return Ok(());
        }

        let Some(hook_thread) = current.take() else {
            return Ok(());
        };
        // SAFETY: thread_id 来自仍在运行的钩子线程，且该线程已创建消息队列。
        if let Err(error) =
            unsafe { PostThreadMessageW(hook_thread.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) }
        {
            *current = Some(hook_thread);
            return Err(format!("通知非焦点窗口滚轮兼容线程退出失败：{error}"));
        }
        hook_thread
            .handle
            .join()
            .map_err(|_| "非焦点窗口滚轮兼容线程异常退出".to_owned())?
    }

    fn spawn_scroll_compat_hook_thread() -> Result<ScrollCompatHookThread, String> {
        use windows::Win32::{
            System::Threading::GetCurrentThreadId,
            UI::WindowsAndMessaging::{
                GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, SetWindowsHookExW,
                UnhookWindowsHookEx, WH_MOUSE_LL,
            },
        };

        let (ready_sender, ready_receiver) = mpsc::channel::<Result<u32, String>>();
        let handle = thread::Builder::new()
            .name("qcclip-scroll-compat-hook".to_owned())
            .spawn(move || {
                let mut message = MSG::default();
                // SAFETY: 预先创建本线程消息队列，确保之后能收到 PostThreadMessageW 发来的 WM_QUIT。
                unsafe {
                    let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
                }
                // SAFETY: 钩子回调为静态函数，只转发鼠标位于本进程非前台窗口上的滚轮消息。
                let hook = match unsafe {
                    SetWindowsHookExW(WH_MOUSE_LL, Some(scroll_compat_hook), None, 0)
                } {
                    Ok(hook) => hook,
                    Err(error) => {
                        let error = format!("安装非焦点窗口滚轮兼容钩子失败：{error}");
                        let _ = ready_sender.send(Err(error.clone()));
                        return Err(error);
                    }
                };
                // SAFETY: 仅查询当前线程 ID。
                let _ = ready_sender.send(Ok(unsafe { GetCurrentThreadId() }));

                // 消息循环负责驱动钩子回调，收到 WM_QUIT 时返回 0，出错时返回 -1。
                // SAFETY: message 为本线程栈上的有效 MSG。
                while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {}

                // SAFETY: hook 由本线程创建，且只在此处释放一次。
                unsafe { UnhookWindowsHookEx(hook) }
                    .map_err(|error| format!("卸载非焦点窗口滚轮兼容钩子失败：{error}"))
            })
            .map_err(|error| format!("无法启动非焦点窗口滚轮兼容线程：{error}"))?;

        match ready_receiver.recv() {
            Ok(Ok(thread_id)) => Ok(ScrollCompatHookThread { thread_id, handle }),
            Ok(Err(error)) => {
                let _ = handle.join();
                Err(error)
            }
            Err(_) => {
                let _ = handle.join();
                Err("非焦点窗口滚轮兼容线程启动前异常退出".to_owned())
            }
        }
    }

    unsafe extern "system" fn scroll_compat_hook(
        code: i32,
        message: windows::Win32::Foundation::WPARAM,
        data: windows::Win32::Foundation::LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        use windows::Win32::{
            Foundation::{HWND, LPARAM, LRESULT},
            System::Threading::GetCurrentProcessId,
            UI::WindowsAndMessaging::{
                CallNextHookEx, GA_ROOT, GetAncestor, GetForegroundWindow,
                GetWindowThreadProcessId, HC_ACTION, MSLLHOOKSTRUCT, PostMessageW, WM_MOUSEHWHEEL,
                WM_MOUSEWHEEL, WindowFromPoint,
            },
        };

        if code == HC_ACTION as i32
            && matches!(message.0 as u32, WM_MOUSEWHEEL | WM_MOUSEHWHEEL)
            && data.0 != 0
        {
            // SAFETY: WH_MOUSE_LL 在 HC_ACTION 时提供有效的 MSLLHOOKSTRUCT 指针。
            let event = unsafe { &*(data.0 as *const MSLLHOOKSTRUCT) };
            let target = unsafe { WindowFromPoint(event.pt) };
            let root = unsafe { GetAncestor(target, GA_ROOT) };
            if !target.0.is_null() && !root.0.is_null() {
                let mut process_id = 0;
                // SAFETY: target、root 和前台句柄均来自刚才的 Win32 查询。
                let target_thread =
                    unsafe { GetWindowThreadProcessId(root, Some(&mut process_id)) };
                let foreground = unsafe { GetForegroundWindow() };
                let foreground_root = unsafe { GetAncestor(foreground, GA_ROOT) };
                if target_thread != 0
                    && process_id == unsafe { GetCurrentProcessId() }
                    && root != foreground_root
                {
                    // 保留原始滚轮增量和屏幕坐标，让 GPUI 按鼠标命中位置分发。
                    // SAFETY: root 属于当前进程且仍是鼠标下方窗口。
                    let _ = unsafe {
                        PostMessageW(
                            Some(HWND(root.0)),
                            message.0 as u32,
                            windows::Win32::Foundation::WPARAM(event.mouseData as usize),
                            LPARAM(
                                (event.pt.x as u16 as u32 | ((event.pt.y as u16 as u32) << 16))
                                    as isize,
                            ),
                        )
                    };
                    return LRESULT(1);
                }
            }
        }

        // SAFETY: 将未处理事件继续交给后续钩子与系统。
        unsafe { CallNextHookEx(None, code, message, LPARAM(data.0)) }
    }

    #[derive(Clone, Copy)]
    struct TriggerKey {
        key: raw_input::Key,
    }

    #[derive(Clone, Copy)]
    struct PhysicalKeySnapshot {
        pressed: [bool; PHYSICAL_KEY_COUNT],
        releases: [u64; PHYSICAL_KEY_COUNT],
    }

    impl Default for PhysicalKeySnapshot {
        fn default() -> Self {
            Self {
                pressed: [false; PHYSICAL_KEY_COUNT],
                releases: [0; PHYSICAL_KEY_COUNT],
            }
        }
    }

    struct InputState {
        snapshot: Option<PointerSnapshot>,
        mouse_move_sequence: u64,
        mouse_down_sequence: u64,
        mouse_event_senders: Vec<(u64, async_channel::Sender<GlobalMouseEvent>)>,
        pointer_change_sender: Option<async_channel::Sender<()>>,
        pointer_region_watch: PointerRegionWatch,
        next_mouse_event_subscription: u64,
    }

    impl InputState {
        fn new() -> Self {
            Self {
                snapshot: cursor_position().map(|position| PointerSnapshot {
                    position,
                    buttons: PointerButtons::default(),
                    mouse_move_sequence: 0,
                }),
                mouse_move_sequence: 0,
                mouse_down_sequence: 0,
                mouse_event_senders: Vec::new(),
                pointer_change_sender: None,
                pointer_region_watch: PointerRegionWatch::new(None, None),
                next_mouse_event_subscription: 0,
            }
        }
    }

    pub(crate) fn start() -> Result<(), String> {
        if INPUT_STATE.get().is_some() {
            return Ok(());
        }

        let state = Arc::new(Mutex::new(InputState::new()));
        INPUT_STATE
            .set(state.clone())
            .map_err(|_| "全局鼠标监听状态已初始化".to_owned())?;

        let _subscription: SubscriptionHandle = Listen::subscribe(move |event| {
            handle_event(&state, event);
        });

        // 只监听输入，不拦截或阻断输入。
        Listen::start();
        Listen::mouse_move(true);
        Listen::mouse_button(true);
        Listen::mouse_wheel(false);
        Listen::keyboard(true);

        let result = thread::Builder::new()
            .name("qcclip-raw-input".to_owned())
            .spawn(|| match raw_input::Core::start() {
                Ok(()) => tracing::debug!("全局鼠标事件处理线程已退出"),
                Err(error) => tracing::error!("全局鼠标事件处理线程启动失败：{error:?}"),
            })
            .map(|_| ())
            .map_err(|error| format!("无法启动全局鼠标事件线程：{error}"));
        result
    }

    fn physical_key_state() -> &'static Mutex<PhysicalKeySnapshot> {
        PHYSICAL_KEY_STATE.get_or_init(|| Mutex::new(PhysicalKeySnapshot::default()))
    }

    fn update_physical_key(key: raw_input::Key, pressed: bool) {
        let index = key as usize;
        if index < PHYSICAL_KEY_COUNT {
            let mut state = match physical_key_state().lock() {
                Ok(state) => state,
                Err(poisoned) => poisoned.into_inner(),
            };
            state.pressed[index] = pressed;
            if !pressed {
                state.releases[index] = state.releases[index].wrapping_add(1);
            }
        }
    }

    fn is_physical_key_pressed(key: raw_input::Key) -> bool {
        let index = key as usize;
        match physical_key_state().lock() {
            Ok(state) => state.pressed[index],
            Err(poisoned) => poisoned.into_inner().pressed[index],
        }
    }

    pub(crate) fn modifier_is_physically_pressed(key: raw_input::Key) -> bool {
        let virtual_key = match key {
            raw_input::Key::ControlLeft => VK_LCONTROL,
            raw_input::Key::ControlRight => VK_RCONTROL,
            raw_input::Key::AltLeft => VK_LMENU,
            raw_input::Key::AltRight => VK_RMENU,
            raw_input::Key::ShiftLeft => VK_LSHIFT,
            raw_input::Key::ShiftRight => VK_RSHIFT,
            raw_input::Key::MetaLeft => VK_LWIN,
            raw_input::Key::MetaRight => VK_RWIN,
            _ => return is_physical_key_pressed(key),
        };
        // GetAsyncKeyState 的高位表示当前按下状态，不依赖 Raw Input 是否漏掉了边沿。
        unsafe { GetAsyncKeyState(virtual_key.0 as i32) < 0 }
    }

    pub(crate) fn subscribe_mouse_events() -> (u64, async_channel::Receiver<GlobalMouseEvent>) {
        let (sender, receiver) = async_channel::unbounded();
        let state = INPUT_STATE
            .get()
            .expect("全局鼠标监听状态尚未初始化")
            .clone();
        let mut state = lock_state(&state);
        let subscription_id = state.next_mouse_event_subscription;
        state.next_mouse_event_subscription = state.next_mouse_event_subscription.wrapping_add(1);
        state.mouse_event_senders.push((subscription_id, sender));
        (subscription_id, receiver)
    }

    pub(crate) fn unsubscribe_mouse_events(subscription_id: u64) {
        if let Some(state) = INPUT_STATE.get() {
            lock_state(state)
                .mouse_event_senders
                .retain(|(id, _)| *id != subscription_id);
        }
    }

    pub(crate) fn set_pointer_change_notifier(
        sender: Option<async_channel::Sender<()>>,
        region: Option<gpui::Bounds<f32>>,
    ) {
        if let Some(state) = INPUT_STATE.get() {
            let mut state = lock_state(state);
            state.pointer_change_sender = sender;
            state.pointer_region_watch = PointerRegionWatch::new(region, cursor_position());
        }
    }

    pub(crate) fn pointer_snapshot() -> Option<PointerSnapshot> {
        // 虚拟机、远程桌面等设备可能只上报绝对坐标移动，不能只依赖 Raw Input 的相对移动事件。
        let position = cursor_position();
        let state = INPUT_STATE.get()?.clone();
        let mut state = lock_state(&state);
        if let Some(position) = position {
            if let Some(snapshot) = state.snapshot.as_mut() {
                snapshot.position = position;
            } else {
                state.snapshot = Some(PointerSnapshot {
                    position,
                    buttons: PointerButtons::default(),
                    mouse_move_sequence: state.mouse_move_sequence,
                });
            }
        }
        state.snapshot
    }

    pub(crate) fn latest_mouse_down_sequence() -> Option<u64> {
        let state = INPUT_STATE.get()?.clone();
        let sequence = lock_state(&state).mouse_down_sequence;
        (sequence != 0).then_some(sequence)
    }

    fn handle_event(state: &Arc<Mutex<InputState>>, event: Event) {
        match event {
            Event::KeyDown { key, .. } => {
                update_physical_key(key, true);
                return;
            }
            Event::KeyUp { key, .. } => {
                update_physical_key(key, false);
                return;
            }
            _ => {}
        }

        let mut global_event = None;
        let senders;
        {
            let mut state = lock_state(state);
            if matches!(
                event,
                Event::MouseMove { .. } | Event::MouseMoveAbsolute { .. }
            ) {
                state.mouse_move_sequence = state.mouse_move_sequence.wrapping_add(1);
                let sequence = state.mouse_move_sequence;
                if let Some(snapshot) = state.snapshot.as_mut() {
                    snapshot.mouse_move_sequence = sequence;
                }
                // 普通隐藏时只维护移动序号，不读取坐标或唤醒界面。
                if state.pointer_change_sender.is_none() {
                    return;
                }
            }
            let position = match event {
                Event::MouseMoveAbsolute { position } => Some(gpui::Point {
                    x: position.x as f32,
                    y: position.y as f32,
                }),
                Event::MouseMove { .. } | Event::MouseDown { .. } | Event::MouseUp { .. } => {
                    cursor_position()
                }
                Event::MouseWheel { .. } | Event::KeyDown { .. } | Event::KeyUp { .. } => None,
            };
            if let Some(position) = position {
                if let Some(snapshot) = state.snapshot.as_mut() {
                    snapshot.position = position;
                } else {
                    state.snapshot = Some(PointerSnapshot {
                        position,
                        buttons: PointerButtons::default(),
                        mouse_move_sequence: state.mouse_move_sequence,
                    });
                }
            }

            match event {
                Event::MouseMove { .. } | Event::MouseMoveAbsolute { .. } => {}
                Event::MouseDown { button } => {
                    state.mouse_down_sequence = state.mouse_down_sequence.wrapping_add(1);
                    let sequence = state.mouse_down_sequence;
                    let Some(snapshot) = state.snapshot.as_mut() else {
                        return;
                    };
                    set_button(&mut snapshot.buttons, button, true);
                    let event = GlobalMouseEvent::MouseDown {
                        sequence,
                        position: snapshot.position,
                        foreground_window: current_foreground_window(),
                    };
                    global_event = Some(event);
                }
                Event::MouseUp { button } => {
                    let Some(snapshot) = state.snapshot.as_mut() else {
                        return;
                    };
                    set_button(&mut snapshot.buttons, button, false);
                }
                Event::MouseWheel { .. } | Event::KeyDown { .. } | Event::KeyUp { .. } => return,
            }
            global_event = match event {
                Event::MouseUp { .. } => state.snapshot.map(|snapshot| GlobalMouseEvent::MouseUp {
                    position: snapshot.position,
                    left_pressed: snapshot.buttons.left,
                }),
                _ => global_event,
            };
            senders = if global_event.is_some() {
                state.mouse_event_senders.clone()
            } else {
                Vec::new()
            };
            let should_notify =
                position.is_some_and(|position| state.pointer_region_watch.should_notify(position));
            if should_notify && let Some(sender) = &state.pointer_change_sender {
                // 通道容量为 1，合并高频移动，仅在输入变化时唤醒窗口检查。
                let _ = sender.try_send(());
            }
        }

        if let Some(event) = global_event {
            for (_, sender) in senders {
                let _ = sender.try_send(event);
            }
        }
    }

    fn set_button(buttons: &mut PointerButtons, button: MouseButton, pressed: bool) {
        match button {
            MouseButton::Left => buttons.left = pressed,
            MouseButton::Right => buttons.right = pressed,
            MouseButton::Middle => buttons.middle = pressed,
            MouseButton::Back | MouseButton::Forward => {}
        }
    }

    fn cursor_position() -> Option<gpui::Point<f32>> {
        Display::get_cursor_position().map(|(x, y)| gpui::Point {
            x: x as f32,
            y: y as f32,
        })
    }

    fn current_foreground_window() -> Option<isize> {
        // SAFETY: GetForegroundWindow 只读取系统当前前台窗口句柄。
        let hwnd = unsafe { GetForegroundWindow() };
        (!hwnd.0.is_null()).then_some(hwnd.0 as isize)
    }

    fn lock_state(state: &Arc<Mutex<InputState>>) -> std::sync::MutexGuard<'_, InputState> {
        match state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    pub(crate) fn update_alt_menu_guard(
        guard: &mut Option<raw_input::AltMenuGuard>,
        hotkey: global_hotkey::hotkey::HotKey,
        registered: bool,
    ) {
        use global_hotkey::hotkey::{Code, Modifiers};
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VK_E, VK_MEDIA_NEXT_TRACK,
            VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP, VK_PAUSE, VK_PLAY,
            VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP,
        };

        if !hotkey.mods.contains(Modifiers::ALT) {
            return;
        }
        // 与 global-hotkey 的 Windows 注册键码一致，普通按键复用 raw-input 的映射。
        let vk = match hotkey.key {
            Code::AudioVolumeDown => VK_VOLUME_DOWN.0.into(),
            Code::AudioVolumeUp => VK_VOLUME_UP.0.into(),
            Code::AudioVolumeMute => VK_VOLUME_MUTE.0.into(),
            Code::MediaPlay => VK_PLAY.0.into(),
            Code::MediaPlayPause => VK_MEDIA_PLAY_PAUSE.0.into(),
            Code::MediaPause => VK_PAUSE.0.into(),
            Code::MediaStop => VK_MEDIA_STOP.0.into(),
            Code::MediaTrackNext => VK_MEDIA_NEXT_TRACK.0.into(),
            Code::MediaTrackPrevious => VK_MEDIA_PREV_TRACK.0.into(),
            Code::NumpadEqual => VK_E.0.into(),
            key => {
                let Some(vk) = raw_input_key(key).and_then(raw_input::key_to_code) else {
                    tracing::warn!("无法获取 Alt 快捷键的虚拟键码：{key:?}");
                    return;
                };
                vk
            }
        };
        let mut modifiers = MOD_ALT;
        if hotkey.mods.contains(Modifiers::CONTROL) {
            modifiers |= MOD_CONTROL;
        }
        if hotkey.mods.contains(Modifiers::SHIFT) {
            modifiers |= MOD_SHIFT;
        }
        if hotkey.mods.intersects(Modifiers::SUPER | Modifiers::META) {
            modifiers |= MOD_WIN;
        }
        if registered && guard.is_none() {
            *guard = raw_input::AltMenuGuard::install()
                .inspect_err(|error| tracing::warn!("安装快捷键 Alt 菜单保护失败：{error}"))
                .ok();
        }
        if let Some(active) = guard {
            active.set_hotkey(vk, modifiers, registered);
            if !registered && active.is_empty() {
                *guard = None;
            }
        }
    }

    pub(crate) fn set_trigger_key_code(code: global_hotkey::hotkey::Code) {
        *lock_trigger_key() = raw_input_key(code).map(|key| TriggerKey { key });
    }

    pub(crate) fn clear_trigger_key() {
        lock_trigger_key().take();
    }

    pub(crate) fn trigger_key_is_physically_pressed() -> bool {
        current_trigger_key().is_some_and(|trigger_key| is_physical_key_pressed(trigger_key.key))
    }

    pub(crate) fn trigger_shortcut_is_physically_pressed(
        modifiers: global_hotkey::hotkey::Modifiers,
    ) -> bool {
        if !trigger_key_is_physically_pressed() {
            return false;
        }
        (!modifiers.contains(global_hotkey::hotkey::Modifiers::CONTROL)
            || modifier_is_physically_pressed(raw_input::Key::ControlLeft)
            || modifier_is_physically_pressed(raw_input::Key::ControlRight))
            && (!modifiers.contains(global_hotkey::hotkey::Modifiers::ALT)
                || modifier_is_physically_pressed(raw_input::Key::AltLeft)
                || modifier_is_physically_pressed(raw_input::Key::AltRight))
            && (!modifiers.contains(global_hotkey::hotkey::Modifiers::SHIFT)
                || modifier_is_physically_pressed(raw_input::Key::ShiftLeft)
                || modifier_is_physically_pressed(raw_input::Key::ShiftRight))
            && (!modifiers.contains(global_hotkey::hotkey::Modifiers::SUPER)
                || modifier_is_physically_pressed(raw_input::Key::MetaLeft)
                || modifier_is_physically_pressed(raw_input::Key::MetaRight))
    }

    pub(crate) fn simulate_ctrl_v() {
        simulate_shortcut(raw_input::Key::ControlLeft, raw_input::Key::KeyV);
    }

    pub(crate) fn simulate_shift_insert() {
        simulate_shortcut(raw_input::Key::ShiftLeft, raw_input::Key::Insert);
    }

    pub(crate) fn simulate_ctrl_c() {
        simulate_shortcut(raw_input::Key::ControlLeft, raw_input::Key::KeyC);
    }

    pub(crate) fn simulate_ctrl_insert() {
        simulate_shortcut(raw_input::Key::ControlLeft, raw_input::Key::Insert);
    }

    /// 模拟“单个修饰键 + 主按键”组合，`modifier` 只能是 Ctrl 或 Shift。
    fn simulate_shortcut(modifier: raw_input::Key, key: raw_input::Key) {
        let _shortcut_guard = match SHORTCUT_SIMULATION_LOCK.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };

        let modifiers = ModifierState::record();
        // Ctrl、Shift、Win 不能参与下面的组合键；Alt 必须等触发键释放后再释放，
        // 否则前台程序可能把 Alt 解释成菜单导航。
        modifiers.release_conflicting();
        if let Some(trigger_key) = current_trigger_key() {
            Simulate::keyboard(trigger_key.key, false);
        }
        modifiers.release_alt();

        Simulate::keyboard(modifier, true);
        Simulate::keyboard(key, true);
        thread::sleep(Duration::from_millis(8));
        Simulate::keyboard(key, false);
        Simulate::keyboard(modifier, false);

        // 不重新按下触发键：触发键若先于 Ctrl 等修饰键恢复，会被前台程序
        // 当作普通字符；若与修饰键同时恢复，又可能再次触发全局快捷键。
        modifiers.restore_physical();
    }

    #[derive(Clone, Copy)]
    struct ModifierState {
        keys: [ModifierKeyState; 8],
    }

    #[derive(Clone, Copy)]
    struct ModifierKeyState {
        key: raw_input::Key,
        was_pressed: bool,
        release_generation: u64,
    }

    impl ModifierState {
        fn record() -> Self {
            let keys = [
                raw_input::Key::ControlLeft,
                raw_input::Key::ControlRight,
                raw_input::Key::AltLeft,
                raw_input::Key::AltRight,
                raw_input::Key::ShiftLeft,
                raw_input::Key::ShiftRight,
                raw_input::Key::MetaLeft,
                raw_input::Key::MetaRight,
            ];
            let physical_state = match physical_key_state().lock() {
                Ok(state) => *state,
                Err(poisoned) => *poisoned.into_inner(),
            };
            Self {
                keys: keys.map(|key| ModifierKeyState {
                    key,
                    was_pressed: modifier_is_physically_pressed(key),
                    release_generation: physical_state.releases[key as usize],
                }),
            }
        }

        fn release_conflicting(&self) {
            let mut released = false;
            for modifier in self.keys {
                if modifier.was_pressed
                    && modifier.key != raw_input::Key::AltLeft
                    && modifier.key != raw_input::Key::AltRight
                {
                    Simulate::keyboard(modifier.key, false);
                    released = true;
                }
            }
            if released {
                thread::sleep(Duration::from_millis(10));
            }
        }

        fn release_alt(&self) {
            for modifier in self.keys {
                if modifier.was_pressed
                    && matches!(
                        modifier.key,
                        raw_input::Key::AltLeft | raw_input::Key::AltRight
                    )
                {
                    Simulate::keyboard(modifier.key, false);
                }
            }
        }

        fn restore_physical(&self) {
            // 临时用于粘贴/复制组合键的左 Ctrl 或左 Shift 不属于物理状态，只恢复粘贴前已按下的修饰键。
            let physical_state = match physical_key_state().lock() {
                Ok(state) => *state,
                Err(poisoned) => *poisoned.into_inner(),
            };
            for modifier in self.keys {
                if should_restore_modifier(
                    modifier.was_pressed,
                    modifier.release_generation,
                    physical_state.releases[modifier.key as usize],
                ) {
                    Simulate::restore_modifier(modifier.key);
                }
            }
        }
    }

    fn should_restore_modifier(
        was_pressed: bool,
        release_generation: u64,
        current_release_generation: u64,
    ) -> bool {
        was_pressed && release_generation == current_release_generation
    }

    fn lock_trigger_key() -> std::sync::MutexGuard<'static, Option<TriggerKey>> {
        match CURRENT_TRIGGER_KEY.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn current_trigger_key() -> Option<TriggerKey> {
        lock_trigger_key().as_ref().copied()
    }

    fn raw_input_key(code: global_hotkey::hotkey::Code) -> Option<raw_input::Key> {
        use global_hotkey::hotkey::Code;

        // global-hotkey 已经完成快捷键字符串到 Code 的解析；这里只做两个库之间
        // 的物理按键类型转换，Windows 扫描码和虚拟键码仍由 raw-input 负责。
        Some(match code {
            Code::Backquote => raw_input::Key::Backquote,
            Code::Backslash => raw_input::Key::Backslash,
            Code::BracketLeft => raw_input::Key::BracketLeft,
            Code::BracketRight => raw_input::Key::BracketRight,
            Code::Comma => raw_input::Key::Comma,
            Code::Digit0 => raw_input::Key::Digit0,
            Code::Digit1 => raw_input::Key::Digit1,
            Code::Digit2 => raw_input::Key::Digit2,
            Code::Digit3 => raw_input::Key::Digit3,
            Code::Digit4 => raw_input::Key::Digit4,
            Code::Digit5 => raw_input::Key::Digit5,
            Code::Digit6 => raw_input::Key::Digit6,
            Code::Digit7 => raw_input::Key::Digit7,
            Code::Digit8 => raw_input::Key::Digit8,
            Code::Digit9 => raw_input::Key::Digit9,
            Code::Equal => raw_input::Key::Equal,
            Code::IntlBackslash => raw_input::Key::IntlBackslash,
            Code::IntlRo => raw_input::Key::IntlRo,
            Code::IntlYen => raw_input::Key::IntlYen,
            Code::KeyA => raw_input::Key::KeyA,
            Code::KeyB => raw_input::Key::KeyB,
            Code::KeyC => raw_input::Key::KeyC,
            Code::KeyD => raw_input::Key::KeyD,
            Code::KeyE => raw_input::Key::KeyE,
            Code::KeyF => raw_input::Key::KeyF,
            Code::KeyG => raw_input::Key::KeyG,
            Code::KeyH => raw_input::Key::KeyH,
            Code::KeyI => raw_input::Key::KeyI,
            Code::KeyJ => raw_input::Key::KeyJ,
            Code::KeyK => raw_input::Key::KeyK,
            Code::KeyL => raw_input::Key::KeyL,
            Code::KeyM => raw_input::Key::KeyM,
            Code::KeyN => raw_input::Key::KeyN,
            Code::KeyO => raw_input::Key::KeyO,
            Code::KeyP => raw_input::Key::KeyP,
            Code::KeyQ => raw_input::Key::KeyQ,
            Code::KeyR => raw_input::Key::KeyR,
            Code::KeyS => raw_input::Key::KeyS,
            Code::KeyT => raw_input::Key::KeyT,
            Code::KeyU => raw_input::Key::KeyU,
            Code::KeyV => raw_input::Key::KeyV,
            Code::KeyW => raw_input::Key::KeyW,
            Code::KeyX => raw_input::Key::KeyX,
            Code::KeyY => raw_input::Key::KeyY,
            Code::KeyZ => raw_input::Key::KeyZ,
            Code::Minus => raw_input::Key::Minus,
            Code::Period => raw_input::Key::Period,
            Code::Quote => raw_input::Key::Quote,
            Code::Semicolon => raw_input::Key::Semicolon,
            Code::Slash => raw_input::Key::Slash,
            Code::Backspace => raw_input::Key::Backspace,
            Code::CapsLock => raw_input::Key::CapsLock,
            Code::ContextMenu => raw_input::Key::ContextMenu,
            Code::ControlLeft => raw_input::Key::ControlLeft,
            Code::ControlRight => raw_input::Key::ControlRight,
            Code::Enter => raw_input::Key::Enter,
            Code::AltLeft => raw_input::Key::AltLeft,
            Code::AltRight => raw_input::Key::AltRight,
            Code::MetaLeft => raw_input::Key::MetaLeft,
            Code::MetaRight => raw_input::Key::MetaRight,
            Code::ShiftLeft => raw_input::Key::ShiftLeft,
            Code::ShiftRight => raw_input::Key::ShiftRight,
            Code::Space => raw_input::Key::Space,
            Code::Tab => raw_input::Key::Tab,
            Code::Convert => raw_input::Key::Convert,
            Code::NonConvert => raw_input::Key::NonConvert,
            Code::Delete => raw_input::Key::Delete,
            Code::End => raw_input::Key::End,
            Code::Help => raw_input::Key::Help,
            Code::Home => raw_input::Key::Home,
            Code::Insert => raw_input::Key::Insert,
            Code::PageDown => raw_input::Key::PageDown,
            Code::PageUp => raw_input::Key::PageUp,
            Code::ArrowDown => raw_input::Key::ArrowDown,
            Code::ArrowLeft => raw_input::Key::ArrowLeft,
            Code::ArrowRight => raw_input::Key::ArrowRight,
            Code::ArrowUp => raw_input::Key::ArrowUp,
            Code::NumLock => raw_input::Key::NumLock,
            Code::Numpad0 => raw_input::Key::Numpad0,
            Code::Numpad1 => raw_input::Key::Numpad1,
            Code::Numpad2 => raw_input::Key::Numpad2,
            Code::Numpad3 => raw_input::Key::Numpad3,
            Code::Numpad4 => raw_input::Key::Numpad4,
            Code::Numpad5 => raw_input::Key::Numpad5,
            Code::Numpad6 => raw_input::Key::Numpad6,
            Code::Numpad7 => raw_input::Key::Numpad7,
            Code::Numpad8 => raw_input::Key::Numpad8,
            Code::Numpad9 => raw_input::Key::Numpad9,
            Code::NumpadAdd => raw_input::Key::NumpadAdd,
            Code::NumpadDecimal => raw_input::Key::NumpadDecimal,
            Code::NumpadDivide => raw_input::Key::NumpadDivide,
            Code::NumpadEnter => raw_input::Key::NumpadEnter,
            Code::NumpadMultiply => raw_input::Key::NumpadMultiply,
            Code::NumpadSubtract => raw_input::Key::NumpadSubtract,
            Code::Escape => raw_input::Key::Escape,
            Code::F1 => raw_input::Key::F1,
            Code::F2 => raw_input::Key::F2,
            Code::F3 => raw_input::Key::F3,
            Code::F4 => raw_input::Key::F4,
            Code::F5 => raw_input::Key::F5,
            Code::F6 => raw_input::Key::F6,
            Code::F7 => raw_input::Key::F7,
            Code::F8 => raw_input::Key::F8,
            Code::F9 => raw_input::Key::F9,
            Code::F10 => raw_input::Key::F10,
            Code::F11 => raw_input::Key::F11,
            Code::F12 => raw_input::Key::F12,
            Code::F13 => raw_input::Key::F13,
            Code::F14 => raw_input::Key::F14,
            Code::F15 => raw_input::Key::F15,
            Code::F16 => raw_input::Key::F16,
            Code::F17 => raw_input::Key::F17,
            Code::F18 => raw_input::Key::F18,
            Code::F19 => raw_input::Key::F19,
            Code::F20 => raw_input::Key::F20,
            Code::F21 => raw_input::Key::F21,
            Code::F22 => raw_input::Key::F22,
            Code::F23 => raw_input::Key::F23,
            Code::F24 => raw_input::Key::F24,
            Code::PrintScreen => raw_input::Key::PrintScreen,
            Code::ScrollLock => raw_input::Key::ScrollLock,
            Code::Pause => raw_input::Key::Pause,
            _ => return None,
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn modifier_restore_respects_physical_release_during_paste() {
            assert!(!should_restore_modifier(true, 4, 5));
            assert!(should_restore_modifier(true, 4, 4));
            assert!(!should_restore_modifier(false, 4, 4));
        }

        #[test]
        fn normal_hidden_mouse_moves_keep_sequence_without_reading_position_or_sending_events() {
            let state = Arc::new(Mutex::new(InputState::new()));
            let position = gpui::Point {
                x: -100000.0,
                y: -100000.0,
            };
            let (sender, receiver) = async_channel::unbounded();
            {
                let mut state = lock_state(&state);
                state.snapshot = Some(PointerSnapshot {
                    position,
                    buttons: PointerButtons::default(),
                    mouse_move_sequence: 0,
                });
                state.mouse_event_senders.push((0, sender));
            }
            for _ in 0..1000 {
                handle_event(
                    &state,
                    Event::MouseMove {
                        delta: raw_input::Point { x: 1.0, y: 1.0 },
                    },
                );
            }
            let state = lock_state(&state);
            let snapshot = state.snapshot.unwrap();
            assert_eq!(snapshot.position, position);
            assert_eq!(snapshot.mouse_move_sequence, 1000);
            assert!(receiver.try_recv().is_err());
        }

        #[test]
        fn absolute_mouse_move_updates_snapshot_and_wakes_edge_region_check() {
            let state = Arc::new(Mutex::new(InputState::new()));
            let (sender, receiver) = async_channel::bounded(1);
            let origin = gpui::Point { x: -1920.0, y: 0.0 };
            {
                let mut state = lock_state(&state);
                state.pointer_change_sender = Some(sender);
                state.pointer_region_watch = PointerRegionWatch::new(
                    Some(gpui::Bounds {
                        origin,
                        size: gpui::Size {
                            width: 2.0,
                            height: 1080.0,
                        },
                    }),
                    None,
                );
            }
            handle_event(
                &state,
                Event::MouseMoveAbsolute {
                    position: raw_input::Point { x: -1920.0, y: 0.0 },
                },
            );
            let snapshot = lock_state(&state).snapshot.unwrap();
            assert_eq!(snapshot.position, origin);
            assert_eq!(snapshot.mouse_move_sequence, 1);
            assert_eq!(receiver.try_recv(), Ok(()));
        }

        #[test]
        fn normal_hidden_mouse_buttons_still_update_and_reach_subscribers() {
            let state = Arc::new(Mutex::new(InputState::new()));
            let (sender, receiver) = async_channel::unbounded();
            lock_state(&state).mouse_event_senders.push((0, sender));
            handle_event(
                &state,
                Event::MouseDown {
                    button: MouseButton::Left,
                },
            );
            assert!(lock_state(&state).snapshot.unwrap().buttons.left);
            assert!(matches!(
                receiver.try_recv(),
                Ok(GlobalMouseEvent::MouseDown { sequence: 1, .. })
            ));
            handle_event(
                &state,
                Event::MouseUp {
                    button: MouseButton::Left,
                },
            );
            assert!(!lock_state(&state).snapshot.unwrap().buttons.left);
            assert!(matches!(
                receiver.try_recv(),
                Ok(GlobalMouseEvent::MouseUp {
                    left_pressed: false,
                    ..
                })
            ));
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod windows_input {
    use super::{GlobalMouseEvent, PointerSnapshot};

    pub(crate) fn start() -> Result<(), String> {
        Ok(())
    }

    pub(crate) fn pointer_snapshot() -> Option<PointerSnapshot> {
        None
    }

    pub(crate) fn subscribe_mouse_events() -> (u64, async_channel::Receiver<GlobalMouseEvent>) {
        let (_sender, receiver) = async_channel::unbounded();
        (0, receiver)
    }

    pub(crate) fn unsubscribe_mouse_events(_subscription_id: u64) {}

    pub(crate) fn latest_mouse_down_sequence() -> Option<u64> {
        None
    }
}

pub(crate) use windows_input::{pointer_snapshot, start};

pub(crate) fn set_inactive_window_scroll_compatibility(enabled: bool) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        windows_input::set_inactive_window_scroll_compatibility(enabled)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = enabled;
        Ok(())
    }
}

pub(crate) use windows_input::{
    latest_mouse_down_sequence, subscribe_mouse_events, unsubscribe_mouse_events,
};

#[cfg(target_os = "windows")]
pub(crate) use windows_input::{
    clear_trigger_key, modifier_is_physically_pressed, set_pointer_change_notifier,
    set_trigger_key_code, simulate_ctrl_c, simulate_ctrl_insert, simulate_ctrl_v,
    simulate_shift_insert, trigger_key_is_physically_pressed,
    trigger_shortcut_is_physically_pressed, update_alt_menu_guard,
};

/// Ctrl 键是否按下。Windows 下同时读取物理键状态，避免窗口未收到键盘消息时漏判。
#[cfg(target_os = "windows")]
pub(crate) fn control_key_pressed() -> bool {
    windows_input::modifier_is_physically_pressed(raw_input::Key::ControlLeft)
        || windows_input::modifier_is_physically_pressed(raw_input::Key::ControlRight)
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn control_key_pressed() -> bool {
    false
}
