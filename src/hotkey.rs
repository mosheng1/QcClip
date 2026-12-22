use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use global_hotkey::hotkey::{Code, HotKey, Modifiers as HotkeyModifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use gpui::{App, AppContext as _, BorrowAppContext as _, Global, Keystroke, Modifiers};
use gpui_component::kbd::Kbd;

use crate::config::{
    MainWindowPage, MiddleMouseShortcutConfig, QueueCommand, QuickPasteConfig,
    QuickPasteShortcutConfig, QuickPasteShortcutScope, SessionShortcutId, ShortcutBinding,
    ShortcutsConfig,
};

#[cfg(target_os = "windows")]
mod double_tap;
#[cfg(target_os = "windows")]
mod middle_mouse;

const SESSION_SHORTCUT_INITIAL_REPEAT_DELAY: Duration = Duration::from_millis(250);
const SESSION_SHORTCUT_REPEAT_INTERVAL: Duration = Duration::from_millis(50);
const PLAIN_TEXT_PASTE_INITIAL_REPEAT_DELAY: Duration = Duration::from_millis(300);
const PLAIN_TEXT_PASTE_REPEAT_INTERVAL: Duration = Duration::from_millis(120);
const QUICK_PASTE_NAVIGATION_INITIAL_REPEAT_DELAY: Duration = Duration::from_millis(250);
const QUICK_PASTE_NAVIGATION_REPEAT_INTERVAL: Duration = Duration::from_millis(50);
const QUICK_PASTE_HOLD_SCROLL_INITIAL_DELAY: Duration = Duration::from_millis(350);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RegistrationStatus {
    Registered,
    Disabled,
    Inactive,
    Suspended,
    Failed,
}

pub(crate) struct HotkeyRuntime {
    #[cfg(target_os = "windows")]
    middle_mouse: middle_mouse::MiddleMouseRuntime,
    manager: Option<GlobalHotKeyManager>,
    main_hotkey: Option<HotKey>,
    #[cfg(target_os = "windows")]
    alt_menu_guard: Option<raw_input::AltMenuGuard>,
    settings_hotkey: Option<HotKey>,
    page_hotkeys: HashMap<MainWindowPage, HotKey>,
    page_statuses: HashMap<MainWindowPage, RegistrationStatus>,
    clipboard_monitor_hotkey: Option<HotKey>,
    formatted_paste_hotkey: Option<HotKey>,
    upload_latest_hotkey: Option<HotKey>,
    pull_latest_hotkey: Option<HotKey>,
    plain_text_paste_hotkey: Option<HotKey>,
    quick_paste_hotkey: Option<HotKey>,
    add_favorite_hotkey: Option<HotKey>,
    queue_keys: HashMap<QueueCommand, HotKey>,
    queue_status: HashMap<QueueCommand, RegistrationStatus>,
    queue_progress: (usize, usize, bool),
    active_index_config: Option<QuickPasteShortcutConfig>,
    quick_paste_index_hotkeys: HashMap<u32, HotKey>,
    failed_quick_paste_index_hotkeys: HashMap<String, String>,
    quick_paste_navigation_hotkeys: HashMap<u32, QuickPasteNavigationRegistration>,
    ime_composing_window: Option<isize>,
    space_preview_requested: bool,
    space_preview_pressed: bool,
    session_hotkeys: HashMap<SessionShortcutId, HotKey>,
    failed_session_hotkeys: HashMap<SessionShortcutId, HotKey>,
    last_session_dispatch: HashMap<SessionShortcutId, Instant>,
    pressed_session_hotkeys: HashMap<u32, (u64, u64)>,
    pressed_plain_text_paste: Option<(u32, u64, u64)>,
    pressed_quick_paste: Option<(u32, u64, u64)>,
    pressed_quick_paste_trigger: Option<QuickPasteTriggerPress>,
    pressed_quick_paste_navigation: HashMap<u32, (u64, u64)>,
    suspended_main_status: Option<RegistrationStatus>,
    suspended_settings_status: Option<RegistrationStatus>,
    suspended_clipboard_monitor_status: Option<RegistrationStatus>,
    suspended_formatted_paste_status: Option<RegistrationStatus>,
    suspended_upload_latest_status: Option<RegistrationStatus>,
    suspended_pull_latest_status: Option<RegistrationStatus>,
    suspended_plain_text_paste_status: Option<RegistrationStatus>,
    suspended_quick_paste_status: Option<RegistrationStatus>,
    suspended_add_favorite_status: Option<RegistrationStatus>,
    suspended_quick_paste_index_status: Option<RegistrationStatus>,
    suspended_session_statuses: HashMap<SessionShortcutId, RegistrationStatus>,
    suspended: bool,
    global_enabled: bool,
    status: RegistrationStatus,
    settings_status: RegistrationStatus,
    clipboard_monitor_status: RegistrationStatus,
    formatted_paste_status: RegistrationStatus,
    upload_latest_status: RegistrationStatus,
    pull_latest_status: RegistrationStatus,
    plain_text_paste_status: RegistrationStatus,
    quick_paste_status: RegistrationStatus,
    add_favorite_status: RegistrationStatus,
    quick_paste_index_status: RegistrationStatus,
    active_commands: Arc<RwLock<HashMap<u32, ActiveHotkey>>>,
    next_generation: u64,
    next_press_generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HotkeyCommand {
    ToggleMainWindow,
    OpenSettings,
    OpenPage(MainWindowPage),
    ToggleClipboardMonitor,
    ToggleFormattedPaste,
    UploadLatest,
    PullLatest,
    PlainTextPaste,
    QuickPaste,
    AddFavorite,
    Queue(QueueCommand),
    QuickPasteIndex(usize),
    QuickPasteNavigation(QuickPasteNavigation),
    Session(SessionShortcutId),
    SpacePreview,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuickPasteNavigation {
    Up,
    Down,
    Left,
    Right,
}

impl QuickPasteNavigation {
    const ALL: [Self; 4] = [Self::Up, Self::Down, Self::Left, Self::Right];

    fn is_enabled(self, config: QuickPasteConfig) -> bool {
        match self {
            Self::Up | Self::Down => config.select_with_up_down,
            Self::Left | Self::Right => config.switch_list_with_left_right,
        }
    }

    fn key_code(self) -> Code {
        match self {
            Self::Up => Code::ArrowUp,
            Self::Down => Code::ArrowDown,
            Self::Left => Code::ArrowLeft,
            Self::Right => Code::ArrowRight,
        }
    }
}

#[derive(Clone, Copy)]
struct QuickPasteNavigationRegistration {
    navigation: QuickPasteNavigation,
    hotkey: HotKey,
    registered_by_quick_paste: bool,
}

#[derive(Clone, Copy)]
struct QuickPasteTriggerPress {
    id: u32,
    hotkey_generation: u64,
    press_generation: u64,
    initial_press: bool,
    navigated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ActiveHotkey {
    command: HotkeyCommand,
    generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HotkeyEvent {
    id: u32,
    active: ActiveHotkey,
    state: HotKeyState,
}

impl Global for HotkeyRuntime {}

impl HotkeyRuntime {
    pub(crate) fn install(cx: &mut App) {
        let (sender, receiver) = async_channel::unbounded::<HotkeyEvent>();
        let active_commands = Arc::new(RwLock::new(HashMap::<u32, ActiveHotkey>::new()));
        let commands_for_handler = active_commands.clone();

        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            let active = match commands_for_handler.read() {
                Ok(commands) => commands.get(&event.id).copied(),
                Err(_) => {
                    tracing::error!("读取快捷键分发状态失败：状态锁状态异常");
                    None
                }
            };
            let Some(active) = active else {
                return;
            };

            if sender
                .try_send(HotkeyEvent {
                    id: event.id,
                    active,
                    state: event.state,
                })
                .is_err()
            {
                tracing::debug!("快捷键事件通道已关闭");
            }
        }));

        let manager = match GlobalHotKeyManager::new() {
            Ok(manager) => Some(manager),
            Err(error) => {
                tracing::error!("创建全局快捷键管理器失败：{error}");
                None
            }
        };
        let shortcuts = crate::config_runtime::shortcuts_config(cx);
        let mut runtime = Self {
            #[cfg(target_os = "windows")]
            middle_mouse: middle_mouse::MiddleMouseRuntime::install(
                shortcuts.middle_mouse,
                shortcuts.double_tap,
                cx,
            ),
            manager,
            main_hotkey: None,
            #[cfg(target_os = "windows")]
            alt_menu_guard: None,
            settings_hotkey: None,
            page_hotkeys: HashMap::new(),
            page_statuses: HashMap::new(),
            clipboard_monitor_hotkey: None,
            formatted_paste_hotkey: None,
            upload_latest_hotkey: None,
            pull_latest_hotkey: None,
            plain_text_paste_hotkey: None,
            quick_paste_hotkey: None,
            add_favorite_hotkey: None,
            queue_keys: HashMap::new(),
            queue_status: HashMap::new(),
            queue_progress: (0, 0, false),
            active_index_config: None,
            quick_paste_index_hotkeys: HashMap::new(),
            failed_quick_paste_index_hotkeys: HashMap::new(),
            quick_paste_navigation_hotkeys: HashMap::new(),
            ime_composing_window: None,
            space_preview_requested: false,
            space_preview_pressed: false,
            session_hotkeys: HashMap::new(),
            failed_session_hotkeys: HashMap::new(),
            last_session_dispatch: HashMap::new(),
            pressed_session_hotkeys: HashMap::new(),
            pressed_plain_text_paste: None,
            pressed_quick_paste: None,
            pressed_quick_paste_trigger: None,
            pressed_quick_paste_navigation: HashMap::new(),
            suspended_main_status: None,
            suspended_settings_status: None,
            suspended_clipboard_monitor_status: None,
            suspended_formatted_paste_status: None,
            suspended_upload_latest_status: None,
            suspended_pull_latest_status: None,
            suspended_plain_text_paste_status: None,
            suspended_quick_paste_status: None,
            suspended_add_favorite_status: None,
            suspended_quick_paste_index_status: None,
            suspended_session_statuses: HashMap::new(),
            suspended: false,
            global_enabled: true,
            status: RegistrationStatus::Disabled,
            settings_status: RegistrationStatus::Disabled,
            clipboard_monitor_status: RegistrationStatus::Disabled,
            formatted_paste_status: RegistrationStatus::Disabled,
            upload_latest_status: RegistrationStatus::Disabled,
            pull_latest_status: RegistrationStatus::Disabled,
            plain_text_paste_status: RegistrationStatus::Disabled,
            quick_paste_status: RegistrationStatus::Disabled,
            add_favorite_status: RegistrationStatus::Disabled,
            quick_paste_index_status: RegistrationStatus::Disabled,
            active_commands,
            next_generation: 0,
            next_press_generation: 0,
        };
        if let Err(error) = runtime.apply_main(shortcuts.toggle_main_window.as_ref()) {
            tracing::error!("注册显示/隐藏窗口快捷键失败：{error}");
        }
        if let Err(error) = runtime.apply_settings(shortcuts.open_settings.as_ref()) {
            tracing::error!("注册打开设置快捷键失败：{error}");
        }
        if let Err(error) = runtime.apply_page_shortcuts(&shortcuts) {
            tracing::error!("注册打开页面快捷键失败：{error}");
        }
        if let Err(error) =
            runtime.apply_clipboard_monitor(shortcuts.toggle_clipboard_monitor.as_ref())
        {
            tracing::error!("注册切换剪贴板监听快捷键失败：{error}");
        }
        if let Err(error) = runtime.apply_formatted_paste(shortcuts.toggle_formatted_paste.as_ref())
        {
            tracing::error!("注册切换格式粘贴快捷键失败：{error}");
        }
        if let Err(error) = runtime.apply_upload_latest(shortcuts.upload_latest.as_ref()) {
            tracing::error!("注册上传最新内容快捷键失败：{error}");
        }
        if let Err(error) = runtime.apply_pull_latest(shortcuts.pull_latest.as_ref()) {
            tracing::error!("注册拉取最新内容快捷键失败：{error}");
        }
        if let Err(error) = runtime.apply_plain_text_paste(shortcuts.plain_text_paste.as_ref()) {
            tracing::error!("注册纯文本粘贴快捷键失败：{error}");
        }
        if let Err(error) = runtime.apply_quick_paste(shortcuts.quick_paste.as_ref()) {
            tracing::error!("注册便捷粘贴快捷键失败：{error}");
        }
        if let Err(error) = runtime.apply_add_favorite(shortcuts.add_favorite.as_ref()) {
            tracing::error!("注册快捷收藏快捷键失败：{error}");
        }
        let (visible, inside) = crate::windows::main::MainWindowService::session_shortcut_scope(cx);
        runtime.apply_quick_paste_index(&shortcuts.quick_paste_1_to_9, visible, inside);
        if let Err(error) = runtime.sync_queue(&shortcuts) {
            tracing::warn!("注册队列快捷键失败：{error}");
        }
        cx.set_global(runtime);
        #[cfg(target_os = "windows")]
        {
            let receiver = crate::platform::window::subscribe_ime_composition();
            cx.spawn(async move |cx| {
                while let Ok((window, composing)) = receiver.recv().await {
                    cx.update(|cx| set_ime_composing_window(window, composing, cx));
                }
            })
            .detach();
        }

        cx.spawn(async move |cx| {
            while let Ok(event) = receiver.recv().await {
                cx.update(|cx| {
                    if let Some(navigation) = quick_paste_navigation_for_event(event, cx) {
                        match event.state {
                            HotKeyState::Pressed => {
                                let generation =
                                    cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
                                        runtime.mark_quick_paste_navigation_pressed(event)
                                    });
                                if let Some(generation) = generation {
                                    crate::windows::quick_paste::QuickPasteWindowService::navigate(
                                        navigation, cx,
                                    );
                                    spawn_quick_paste_navigation_repeat(
                                        navigation, event, generation, cx,
                                    );
                                }
                            }
                            HotKeyState::Released => {
                                cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
                                    runtime.mark_quick_paste_navigation_released(event)
                                });
                            }
                        }
                        return;
                    }

                    match (event.active.command, event.state) {
                        (HotkeyCommand::SpacePreview, state)
                            if is_hotkey_event_active(event, cx) =>
                        {
                            let pressed = state == HotKeyState::Pressed;
                            let requested = cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
                                runtime.space_preview_pressed = pressed;
                                runtime.space_preview_requested
                            });
                            if pressed {
                                crate::windows::main::MainWindowService::toggle_space_preview(cx);
                            } else if !requested {
                                sync_space_preview(false, cx);
                            }
                        }
                        (HotkeyCommand::ToggleMainWindow, HotKeyState::Pressed)
                            if is_hotkey_event_active(event, cx) =>
                        {
                            crate::windows::main::toggle_main_window(cx)
                        }
                        (HotkeyCommand::OpenSettings, HotKeyState::Pressed)
                            if is_hotkey_event_active(event, cx) =>
                        {
                            crate::windows::settings::open_settings_window(cx)
                        }
                        (HotkeyCommand::OpenPage(page), HotKeyState::Pressed)
                            if is_hotkey_event_active(event, cx) =>
                        {
                            crate::windows::main::show_main_window_page(page, cx)
                        }
                        (HotkeyCommand::ToggleClipboardMonitor, HotKeyState::Pressed)
                            if is_hotkey_event_active(event, cx) =>
                        {
                            crate::windows::main::MainWindowService::toggle_clipboard_listener(cx)
                        }
                        (HotkeyCommand::ToggleFormattedPaste, HotKeyState::Pressed)
                            if is_hotkey_event_active(event, cx) =>
                        {
                            crate::services::tray::toggle_formatted_paste(cx)
                        }
                        (HotkeyCommand::UploadLatest, HotKeyState::Pressed)
                            if is_hotkey_event_active(event, cx) =>
                        {
                            crate::windows::main::MainWindowService::upload_latest_shortcut(cx)
                        }
                        (HotkeyCommand::PullLatest, HotKeyState::Pressed)
                            if is_hotkey_event_active(event, cx) =>
                        {
                            crate::windows::main::MainWindowService::pull_latest_shortcut(cx)
                        }
                        (HotkeyCommand::PlainTextPaste, HotKeyState::Pressed)
                            if is_hotkey_event_active(event, cx) =>
                        {
                            set_plain_text_paste_trigger_key(event, cx);
                            let repeat_generation =
                                cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
                                    runtime.mark_plain_text_paste_pressed(event)
                                });
                            if let Some(generation) = repeat_generation {
                                crate::windows::main::MainWindowService::paste_plain_text_shortcut(
                                    cx,
                                );
                                spawn_plain_text_paste_repeat(event, generation, cx);
                            }
                        }
                        (HotkeyCommand::PlainTextPaste, HotKeyState::Released)
                            if is_hotkey_event_active(event, cx) =>
                        {
                            #[cfg(target_os = "windows")]
                            let released = !plain_text_paste_is_physically_pressed(event, cx);
                            #[cfg(not(target_os = "windows"))]
                            let released = true;
                            if released {
                                cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
                                    runtime.mark_plain_text_paste_released(event)
                                });
                                #[cfg(target_os = "windows")]
                                crate::platform::input::clear_trigger_key();
                            }
                        }
                        (HotkeyCommand::QuickPaste, HotKeyState::Pressed)
                            if is_hotkey_event_active(event, cx) =>
                        {
                            set_quick_paste_trigger_key(event, cx);
                            let hold_to_scroll = crate::config_runtime::quick_paste_config(cx).mode
                                == crate::config::QuickPasteMode::HoldToScroll;
                            let (started, trigger_press) =
                                cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
                                    let started = runtime.mark_quick_paste_pressed(event);
                                    let trigger_press = hold_to_scroll
                                        .then(|| {
                                            runtime.begin_quick_paste_trigger_press(event, started)
                                        })
                                        .flatten();
                                    (started, trigger_press)
                                });
                            if started {
                                crate::windows::quick_paste::QuickPasteWindowService::show(cx);
                            }
                            if let Some(press_generation) = trigger_press {
                                start_quick_paste_hold_scroll(event, press_generation, cx);
                            }
                        }
                        (HotkeyCommand::QuickPaste, HotKeyState::Released)
                            if is_hotkey_event_active(event, cx) =>
                        {
                            let hold_to_scroll = crate::config_runtime::quick_paste_config(cx).mode
                                == crate::config::QuickPasteMode::HoldToScroll;
                            let tap_to_navigate =
                                cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
                                    runtime.mark_quick_paste_trigger_released(event)
                                });
                            if tap_to_navigate {
                                crate::windows::quick_paste::QuickPasteWindowService::navigate(
                                    QuickPasteNavigation::Down,
                                    cx,
                                );
                            }
                            #[cfg(target_os = "windows")]
                            spawn_quick_paste_release(event, hold_to_scroll, cx);
                            #[cfg(not(target_os = "windows"))]
                            {
                                let was_pressed =
                                    cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
                                        runtime.mark_quick_paste_released(event)
                                    });
                                if was_pressed {
                                    crate::windows::quick_paste::QuickPasteWindowService::finish(
                                        cx,
                                    );
                                }
                            }
                        }
                        (HotkeyCommand::Queue(cmd), state) if is_hotkey_event_active(event, cx) => {
                            if state == HotKeyState::Pressed {
                                set_trigger_key_for(event, cx, |r| r.queue_keys.get(&cmd).copied());
                                crate::services::paste_queue::QueueService::run(cmd, cx);
                            } else {
                                #[cfg(target_os = "windows")]
                                crate::platform::input::clear_trigger_key();
                            }
                        }
                        (HotkeyCommand::AddFavorite, HotKeyState::Pressed)
                            if is_hotkey_event_active(event, cx) =>
                        {
                            set_add_favorite_trigger_key(event, cx);
                            crate::services::quick_favorite::QuickFavoriteService::open(true, cx);
                        }
                        (HotkeyCommand::AddFavorite, HotKeyState::Released)
                            if is_hotkey_event_active(event, cx) =>
                        {
                            #[cfg(target_os = "windows")]
                            crate::platform::input::clear_trigger_key();
                        }
                        (HotkeyCommand::Session(id), HotKeyState::Pressed)
                            if is_hotkey_event_active(event, cx) =>
                        {
                            let repeat_generation =
                                cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
                                    runtime.mark_session_hotkey_pressed(event)
                                });
                            if crate::windows::main::MainWindowService::is_logically_visible(cx) {
                                let should_dispatch =
                                    cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
                                        runtime.should_dispatch_session(id)
                                    });
                                if should_dispatch {
                                    #[cfg(target_os = "windows")]
                                    let trigger_key = if id == SessionShortcutId::ExecutePaste {
                                        cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
                                            runtime
                                                .session_hotkeys
                                                .get(&id)
                                                .copied()
                                                .filter(|hotkey| hotkey.id() == event.id)
                                                .map(|hotkey| hotkey.key)
                                        })
                                    } else {
                                        None
                                    };
                                    #[cfg(target_os = "windows")]
                                    if let Some(trigger_key) = trigger_key {
                                        crate::platform::input::set_trigger_key_code(trigger_key);
                                    }
                                    crate::windows::main::dispatch_session_shortcut(id, cx);
                                }
                            }
                            if let Some(generation) = repeat_generation {
                                spawn_session_shortcut_repeat(id, event, generation, cx);
                            }
                        }
                        (HotkeyCommand::Session(_), HotKeyState::Released)
                            if is_hotkey_event_active(event, cx) =>
                        {
                            cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
                                runtime.mark_session_hotkey_released(event)
                            });
                            #[cfg(target_os = "windows")]
                            if event.active.command
                                == HotkeyCommand::Session(SessionShortcutId::ExecutePaste)
                            {
                                crate::platform::input::clear_trigger_key();
                            }
                        }
                        (HotkeyCommand::QuickPasteIndex(index), HotKeyState::Pressed)
                            if is_hotkey_event_active(event, cx) =>
                        {
                            set_quick_paste_index_trigger_key(event, cx);
                            crate::windows::main::MainWindowService::paste_history_index(index, cx);
                        }
                        (HotkeyCommand::QuickPasteIndex(_), HotKeyState::Released)
                            if is_hotkey_event_active(event, cx) =>
                        {
                            #[cfg(target_os = "windows")]
                            let released = !quick_paste_index_is_physically_pressed(event, cx);
                            #[cfg(not(target_os = "windows"))]
                            let released = true;
                            if released {
                                #[cfg(target_os = "windows")]
                                crate::platform::input::clear_trigger_key();
                            }
                        }
                        _ => {}
                    }
                });
            }
            tracing::debug!("快捷键事件监听任务已退出");
        })
        .detach();
    }

    fn apply_main(&mut self, binding: Option<&ShortcutBinding>) -> Result<(), String> {
        let next = binding.map(binding_to_hotkey).transpose()?;

        if self.main_hotkey == next {
            self.status = if next.is_some() {
                RegistrationStatus::Registered
            } else {
                RegistrationStatus::Disabled
            };
            return Ok(());
        }

        if self.manager.is_none() && next.is_some() {
            self.status = RegistrationStatus::Failed;
            return Err("全局快捷键管理器不可用".to_owned());
        }

        if let Some(current) = self.main_hotkey {
            if self.manager.is_none() {
                self.status = RegistrationStatus::Failed;
                return Err("全局快捷键管理器不可用".to_owned());
            }
            self.remove_active_command(current.id());
            self.unregister(current)?;
            self.main_hotkey = None;
        }

        let Some(next) = next else {
            self.status = RegistrationStatus::Disabled;
            return Ok(());
        };
        let Some(manager) = self.manager.as_ref() else {
            self.status = RegistrationStatus::Failed;
            return Err("全局快捷键管理器不可用".to_owned());
        };
        if self.has_active_command(next.id()) {
            self.status = RegistrationStatus::Failed;
            return Err("快捷键与另一条快捷键重复".to_owned());
        }
        manager
            .register(next)
            .map_err(|error| format!("系统拒绝注册快捷键：{error}"))?;

        self.main_hotkey = Some(next);
        self.set_active_command(next, HotkeyCommand::ToggleMainWindow);
        self.status = RegistrationStatus::Registered;
        Ok(())
    }

    fn apply_settings(&mut self, binding: Option<&ShortcutBinding>) -> Result<(), String> {
        let next = binding.map(binding_to_hotkey).transpose()?;

        if self.settings_hotkey == next {
            self.settings_status = if next.is_some() {
                RegistrationStatus::Registered
            } else {
                RegistrationStatus::Disabled
            };
            return Ok(());
        }

        if self.manager.is_none() && next.is_some() {
            self.settings_status = RegistrationStatus::Failed;
            return Err("全局快捷键管理器不可用".to_owned());
        }

        if let Some(current) = self.settings_hotkey {
            self.remove_active_command(current.id());
            self.unregister(current)?;
            self.settings_hotkey = None;
        }

        let Some(next) = next else {
            self.settings_status = RegistrationStatus::Disabled;
            return Ok(());
        };
        if self.has_active_command(next.id()) {
            self.settings_status = RegistrationStatus::Failed;
            return Err("快捷键与另一条快捷键重复".to_owned());
        }
        let Some(manager) = self.manager.as_ref() else {
            self.settings_status = RegistrationStatus::Failed;
            return Err("全局快捷键管理器不可用".to_owned());
        };
        manager
            .register(next)
            .map_err(|error| format!("系统拒绝注册快捷键：{error}"))?;

        self.settings_hotkey = Some(next);
        self.set_active_command(next, HotkeyCommand::OpenSettings);
        self.settings_status = RegistrationStatus::Registered;
        Ok(())
    }

    fn apply_page_shortcuts(&mut self, shortcuts: &ShortcutsConfig) -> Result<(), String> {
        let mut first_error = None;
        for (page, binding) in shortcuts.page_shortcuts() {
            let status = match self.apply_page_shortcut(page, binding) {
                Ok(()) if binding.is_some() => RegistrationStatus::Registered,
                Ok(()) => RegistrationStatus::Disabled,
                Err(error) => {
                    first_error.get_or_insert_with(|| format!("{}：{error}", page.shortcut_key()));
                    RegistrationStatus::Failed
                }
            };
            self.page_statuses.insert(page, status);
        }
        first_error.map_or(Ok(()), Err)
    }

    fn apply_page_shortcut(
        &mut self,
        page: MainWindowPage,
        binding: Option<&ShortcutBinding>,
    ) -> Result<(), String> {
        let next = binding.map(binding_to_hotkey).transpose()?;
        if self.page_hotkeys.get(&page).copied() == next {
            return Ok(());
        }
        if let Some(current) = self.page_hotkeys.remove(&page) {
            self.remove_active_command(current.id());
            self.unregister(current)?;
        }
        let Some(next) = next else {
            return Ok(());
        };
        if self.has_active_command(next.id()) {
            return Err("快捷键与另一条快捷键重复".to_owned());
        }
        self.manager
            .as_ref()
            .ok_or_else(|| "全局快捷键管理器不可用".to_owned())?
            .register(next)
            .map_err(|error| format!("系统拒绝注册快捷键：{error}"))?;
        self.page_hotkeys.insert(page, next);
        self.set_active_command(next, HotkeyCommand::OpenPage(page));
        Ok(())
    }

    fn apply_clipboard_monitor(&mut self, binding: Option<&ShortcutBinding>) -> Result<(), String> {
        let next = binding.map(binding_to_hotkey).transpose()?;

        if self.clipboard_monitor_hotkey == next {
            self.clipboard_monitor_status = if next.is_some() {
                RegistrationStatus::Registered
            } else {
                RegistrationStatus::Disabled
            };
            return Ok(());
        }

        if self.manager.is_none() && next.is_some() {
            self.clipboard_monitor_status = RegistrationStatus::Failed;
            return Err("全局快捷键管理器不可用".to_owned());
        }

        if let Some(current) = self.clipboard_monitor_hotkey {
            self.remove_active_command(current.id());
            self.unregister(current)?;
            self.clipboard_monitor_hotkey = None;
        }

        let Some(next) = next else {
            self.clipboard_monitor_status = RegistrationStatus::Disabled;
            return Ok(());
        };
        if self.has_active_command(next.id()) {
            self.clipboard_monitor_status = RegistrationStatus::Failed;
            return Err("快捷键与另一条快捷键重复".to_owned());
        }
        let Some(manager) = self.manager.as_ref() else {
            self.clipboard_monitor_status = RegistrationStatus::Failed;
            return Err("全局快捷键管理器不可用".to_owned());
        };
        manager
            .register(next)
            .map_err(|error| format!("系统拒绝注册快捷键：{error}"))?;

        self.clipboard_monitor_hotkey = Some(next);
        self.set_active_command(next, HotkeyCommand::ToggleClipboardMonitor);
        self.clipboard_monitor_status = RegistrationStatus::Registered;
        Ok(())
    }

    fn apply_formatted_paste(&mut self, binding: Option<&ShortcutBinding>) -> Result<(), String> {
        let next = binding.map(binding_to_hotkey).transpose()?;

        if self.formatted_paste_hotkey == next {
            self.formatted_paste_status = if next.is_some() {
                RegistrationStatus::Registered
            } else {
                RegistrationStatus::Disabled
            };
            return Ok(());
        }

        if self.manager.is_none() && next.is_some() {
            self.formatted_paste_status = RegistrationStatus::Failed;
            return Err("全局快捷键管理器不可用".to_owned());
        }

        if let Some(current) = self.formatted_paste_hotkey {
            self.remove_active_command(current.id());
            self.unregister(current)?;
            self.formatted_paste_hotkey = None;
        }

        let Some(next) = next else {
            self.formatted_paste_status = RegistrationStatus::Disabled;
            return Ok(());
        };
        if self.has_active_command(next.id()) {
            self.formatted_paste_status = RegistrationStatus::Failed;
            return Err("快捷键与另一条快捷键重复".to_owned());
        }
        let Some(manager) = self.manager.as_ref() else {
            self.formatted_paste_status = RegistrationStatus::Failed;
            return Err("全局快捷键管理器不可用".to_owned());
        };
        manager
            .register(next)
            .map_err(|error| format!("系统拒绝注册快捷键：{error}"))?;

        self.formatted_paste_hotkey = Some(next);
        self.set_active_command(next, HotkeyCommand::ToggleFormattedPaste);
        self.formatted_paste_status = RegistrationStatus::Registered;
        Ok(())
    }

    fn apply_upload_latest(&mut self, binding: Option<&ShortcutBinding>) -> Result<(), String> {
        let next = binding.map(binding_to_hotkey).transpose()?;

        if self.upload_latest_hotkey == next {
            self.upload_latest_status = if next.is_some() {
                RegistrationStatus::Registered
            } else {
                RegistrationStatus::Disabled
            };
            return Ok(());
        }

        if self.manager.is_none() && next.is_some() {
            self.upload_latest_status = RegistrationStatus::Failed;
            return Err("全局快捷键管理器不可用".to_owned());
        }

        if let Some(current) = self.upload_latest_hotkey {
            self.remove_active_command(current.id());
            self.unregister(current)?;
            self.upload_latest_hotkey = None;
        }

        let Some(next) = next else {
            self.upload_latest_status = RegistrationStatus::Disabled;
            return Ok(());
        };
        if self.has_active_command(next.id()) {
            self.upload_latest_status = RegistrationStatus::Failed;
            return Err("快捷键与另一条快捷键重复".to_owned());
        }
        let Some(manager) = self.manager.as_ref() else {
            self.upload_latest_status = RegistrationStatus::Failed;
            return Err("全局快捷键管理器不可用".to_owned());
        };
        manager
            .register(next)
            .map_err(|error| format!("系统拒绝注册快捷键：{error}"))?;

        self.upload_latest_hotkey = Some(next);
        self.set_active_command(next, HotkeyCommand::UploadLatest);
        self.upload_latest_status = RegistrationStatus::Registered;
        Ok(())
    }

    fn apply_pull_latest(&mut self, binding: Option<&ShortcutBinding>) -> Result<(), String> {
        let next = binding.map(binding_to_hotkey).transpose()?;

        if self.pull_latest_hotkey == next {
            self.pull_latest_status = if next.is_some() {
                RegistrationStatus::Registered
            } else {
                RegistrationStatus::Disabled
            };
            return Ok(());
        }

        if self.manager.is_none() && next.is_some() {
            self.pull_latest_status = RegistrationStatus::Failed;
            return Err("全局快捷键管理器不可用".to_owned());
        }

        if let Some(current) = self.pull_latest_hotkey {
            self.remove_active_command(current.id());
            self.unregister(current)?;
            self.pull_latest_hotkey = None;
        }

        let Some(next) = next else {
            self.pull_latest_status = RegistrationStatus::Disabled;
            return Ok(());
        };
        if self.has_active_command(next.id()) {
            self.pull_latest_status = RegistrationStatus::Failed;
            return Err("快捷键与另一条快捷键重复".to_owned());
        }
        let Some(manager) = self.manager.as_ref() else {
            self.pull_latest_status = RegistrationStatus::Failed;
            return Err("全局快捷键管理器不可用".to_owned());
        };
        manager
            .register(next)
            .map_err(|error| format!("系统拒绝注册快捷键：{error}"))?;

        self.pull_latest_hotkey = Some(next);
        self.set_active_command(next, HotkeyCommand::PullLatest);
        self.pull_latest_status = RegistrationStatus::Registered;
        Ok(())
    }

    fn apply_plain_text_paste(&mut self, binding: Option<&ShortcutBinding>) -> Result<(), String> {
        let next = binding.map(binding_to_hotkey).transpose()?;

        if self.plain_text_paste_hotkey == next {
            self.plain_text_paste_status = if next.is_some() {
                RegistrationStatus::Registered
            } else {
                RegistrationStatus::Disabled
            };
            return Ok(());
        }

        if self.manager.is_none() && next.is_some() {
            self.plain_text_paste_status = RegistrationStatus::Failed;
            return Err("全局快捷键管理器不可用".to_owned());
        }

        if let Some(current) = self.plain_text_paste_hotkey {
            self.remove_active_command(current.id());
            self.unregister(current)?;
            self.plain_text_paste_hotkey = None;
        }

        let Some(next) = next else {
            self.plain_text_paste_status = RegistrationStatus::Disabled;
            return Ok(());
        };
        if self.has_active_command(next.id()) {
            self.plain_text_paste_status = RegistrationStatus::Failed;
            return Err("快捷键与另一条快捷键重复".to_owned());
        }
        let Some(manager) = self.manager.as_ref() else {
            self.plain_text_paste_status = RegistrationStatus::Failed;
            return Err("全局快捷键管理器不可用".to_owned());
        };
        manager
            .register(next)
            .map_err(|error| format!("系统拒绝注册快捷键：{error}"))?;

        self.plain_text_paste_hotkey = Some(next);
        self.set_active_command(next, HotkeyCommand::PlainTextPaste);
        self.plain_text_paste_status = RegistrationStatus::Registered;
        Ok(())
    }

    fn apply_quick_paste(&mut self, binding: Option<&ShortcutBinding>) -> Result<(), String> {
        let next = binding.map(binding_to_hotkey).transpose()?;

        if self.quick_paste_hotkey == next {
            self.quick_paste_status = if next.is_some() {
                RegistrationStatus::Registered
            } else {
                RegistrationStatus::Disabled
            };
            return Ok(());
        }

        if self.manager.is_none() && next.is_some() {
            self.quick_paste_status = RegistrationStatus::Failed;
            return Err("全局快捷键管理器不可用".to_owned());
        }

        if let Some(current) = self.quick_paste_hotkey {
            self.remove_active_command(current.id());
            self.unregister(current)?;
            self.quick_paste_hotkey = None;
        }

        let Some(next) = next else {
            self.quick_paste_status = RegistrationStatus::Disabled;
            return Ok(());
        };
        if self.has_active_command(next.id()) {
            self.quick_paste_status = RegistrationStatus::Failed;
            return Err("快捷键与另一条快捷键重复".to_owned());
        }
        let Some(manager) = self.manager.as_ref() else {
            self.quick_paste_status = RegistrationStatus::Failed;
            return Err("全局快捷键管理器不可用".to_owned());
        };
        manager
            .register(next)
            .map_err(|error| format!("系统拒绝注册快捷键：{error}"))?;

        self.quick_paste_hotkey = Some(next);
        self.set_active_command(next, HotkeyCommand::QuickPaste);
        self.quick_paste_status = RegistrationStatus::Registered;
        Ok(())
    }

    fn sync_queue(&mut self, shortcuts: &ShortcutsConfig) -> Result<(), String> {
        let mut error = None;
        for cmd in QueueCommand::ALL {
            let binding = shortcuts.paste_queue.get(&cmd);
            let (position, len, looping) = self.queue_progress;
            let active =
                cmd.available(position, len, looping) && self.global_enabled && !self.suspended;
            let next = binding.filter(|_| active).map(queue_key).transpose();
            if let Some(old) = self.queue_keys.get(&cmd).copied()
                && next.as_ref().ok().copied().flatten() != Some(old)
            {
                self.remove_active_command(old.id());
                self.queue_keys.remove(&cmd);
                if let Err(e) = self.unregister(old) {
                    error.get_or_insert(e);
                }
            }
            let result = next.and_then(|next| {
                let Some(key) = next else {
                    return Ok(if binding.is_some() {
                        RegistrationStatus::Inactive
                    } else {
                        RegistrationStatus::Disabled
                    });
                };
                if !self.queue_keys.contains_key(&cmd) {
                    if self.has_active_command(key.id()) {
                        return Err("队列快捷键与其他操作重复".into());
                    }
                    self.manager
                        .as_ref()
                        .ok_or("全局快捷键管理器不可用")?
                        .register(key)
                        .map_err(|e| format!("系统拒绝注册队列快捷键 {key}：{e}"))?;
                    self.queue_keys.insert(cmd, key);
                    self.set_active_command(key, HotkeyCommand::Queue(cmd));
                }
                Ok(RegistrationStatus::Registered)
            });
            let status = result.unwrap_or_else(|e| {
                error.get_or_insert(e);
                RegistrationStatus::Failed
            });
            self.queue_status.insert(cmd, status);
        }
        error.map_or(Ok(()), Err)
    }
    fn apply_add_favorite(&mut self, binding: Option<&ShortcutBinding>) -> Result<(), String> {
        let mut current = self.add_favorite_hotkey;
        let result = (|| {
            let next = binding.map(add_favorite_binding_to_hotkey).transpose()?;
            if current == next {
                return Ok(());
            }
            if self.manager.is_none() && next.is_some() {
                return Err("全局快捷键管理器不可用".to_owned());
            }
            if let Some(previous) = current {
                self.remove_active_command(previous.id());
                self.unregister(previous)?;
                current = None;
            }
            let Some(next) = next else {
                return Ok(());
            };
            if self.has_active_command(next.id()) {
                return Err("快捷键与另一条快捷键重复".to_owned());
            }
            let manager = self
                .manager
                .as_ref()
                .ok_or_else(|| "全局快捷键管理器不可用".to_owned())?;
            manager
                .register(next)
                .map_err(|error| format!("系统拒绝注册快捷键：{error}"))?;
            current = Some(next);
            self.set_active_command(next, HotkeyCommand::AddFavorite);
            Ok(())
        })();
        self.add_favorite_hotkey = current;
        self.add_favorite_status = if result.is_err() {
            RegistrationStatus::Failed
        } else if current.is_some() {
            RegistrationStatus::Registered
        } else {
            RegistrationStatus::Disabled
        };
        result
    }

    fn apply_quick_paste_index(
        &mut self,
        config: &QuickPasteShortcutConfig,
        window_visible: bool,
        pointer_inside: bool,
    ) {
        if !self.global_enabled {
            self.quick_paste_index_status = RegistrationStatus::Disabled;
            return;
        }
        if self.suspended {
            self.quick_paste_index_status = RegistrationStatus::Suspended;
            return;
        }
        let session_active = window_visible && self.ime_composing_window.is_none();
        let active = config.enabled
            && match config.scope {
                QuickPasteShortcutScope::Global => true,
                QuickPasteShortcutScope::WindowVisible => session_active,
                QuickPasteShortcutScope::PointerInside => session_active && pointer_inside,
            };
        // 窗口和鼠标状态同步时，避免重复注册整组快捷键。
        if active && self.active_index_config == Some(*config) {
            return;
        }
        self.active_index_config = active.then_some(*config);
        let current = std::mem::take(&mut self.quick_paste_index_hotkeys);
        let mut failures = HashMap::new();
        for hotkey in current.into_values() {
            self.remove_active_command(hotkey.id());
            if let Err(error) = self.unregister(hotkey) {
                failures.insert(hotkey.to_string(), format!("注销快捷键失败：{error}"));
            }
        }
        self.failed_quick_paste_index_hotkeys = failures;
        if !active {
            self.quick_paste_index_status = if !self.failed_quick_paste_index_hotkeys.is_empty() {
                RegistrationStatus::Failed
            } else if config.enabled {
                RegistrationStatus::Inactive
            } else {
                RegistrationStatus::Disabled
            };
            return;
        }
        if self.manager.is_none() {
            self.quick_paste_index_status = RegistrationStatus::Failed;
            for index in 0..9 {
                let binding = config.binding(index);
                self.failed_quick_paste_index_hotkeys.insert(
                    format_shortcut_binding(&binding),
                    "全局快捷键管理器不可用".to_owned(),
                );
            }
            return;
        }
        for index in 0..9 {
            let binding = config.binding(index);
            let label = format_shortcut_binding(&binding);
            let hotkey = match binding_to_hotkey(&binding) {
                Ok(hotkey) => hotkey,
                Err(error) => {
                    self.failed_quick_paste_index_hotkeys.insert(label, error);
                    continue;
                }
            };
            if self.has_active_command(hotkey.id()) {
                self.failed_quick_paste_index_hotkeys
                    .insert(label, "快捷键与另一条快捷键重复".to_owned());
                continue;
            }
            match self.manager.as_ref().unwrap().register(hotkey) {
                Ok(()) => {
                    self.set_active_command(hotkey, HotkeyCommand::QuickPasteIndex(index));
                    self.quick_paste_index_hotkeys.insert(hotkey.id(), hotkey);
                }
                Err(error) => {
                    self.failed_quick_paste_index_hotkeys
                        .insert(label, format!("系统拒绝注册快捷键：{error}"));
                }
            }
        }
        self.quick_paste_index_status = if self.failed_quick_paste_index_hotkeys.is_empty() {
            RegistrationStatus::Registered
        } else {
            RegistrationStatus::Failed
        };
    }

    fn activate_quick_paste_navigation(&mut self, config: QuickPasteConfig) -> Result<(), String> {
        self.deactivate_quick_paste_navigation()?;
        if !self.global_enabled
            || self.suspended
            || (!config.select_with_up_down && !config.switch_list_with_left_right)
        {
            return Ok(());
        }
        let Some(trigger) = self.quick_paste_hotkey else {
            return Ok(());
        };
        let modifiers = trigger.mods
            & (HotkeyModifiers::CONTROL
                | HotkeyModifiers::ALT
                | HotkeyModifiers::SHIFT
                | HotkeyModifiers::SUPER);
        let mut first_error = None;
        for navigation in QuickPasteNavigation::ALL {
            if !navigation.is_enabled(config) {
                continue;
            }
            let hotkey = HotKey::new(Some(modifiers), navigation.key_code());
            let existing_command = self.active_command(hotkey.id());
            let registered_by_quick_paste = existing_command.is_none();
            if let Some(active) = existing_command
                && !matches!(active.command, HotkeyCommand::Session(_))
            {
                first_error
                    .get_or_insert_with(|| format!("便捷粘贴方向键 {} 与另一条快捷键重复", hotkey));
                continue;
            }
            if registered_by_quick_paste {
                let Some(manager) = self.manager.as_ref() else {
                    first_error.get_or_insert_with(|| "全局快捷键管理器不可用".to_owned());
                    continue;
                };
                if let Err(error) = manager.register(hotkey) {
                    first_error.get_or_insert_with(|| {
                        format!("注册便捷粘贴方向键 {} 失败：{error}", hotkey)
                    });
                    continue;
                }
                self.set_active_command(hotkey, HotkeyCommand::QuickPasteNavigation(navigation));
            }
            self.quick_paste_navigation_hotkeys.insert(
                hotkey.id(),
                QuickPasteNavigationRegistration {
                    navigation,
                    hotkey,
                    registered_by_quick_paste,
                },
            );
        }
        first_error.map_or(Ok(()), Err)
    }

    fn deactivate_quick_paste_navigation(&mut self) -> Result<(), String> {
        let registrations = std::mem::take(&mut self.quick_paste_navigation_hotkeys);
        self.pressed_quick_paste_navigation.clear();
        let mut first_error = None;
        for (id, registration) in registrations {
            if !registration.registered_by_quick_paste {
                continue;
            }
            self.failed_session_hotkeys
                .retain(|_, failed_hotkey| failed_hotkey.id() != id);
            if self.active_command(id).is_some_and(|active| {
                active.command == HotkeyCommand::QuickPasteNavigation(registration.navigation)
            }) {
                self.remove_active_command(id);
            }
            if let Err(error) = self.unregister(registration.hotkey) {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    fn active_command(&self, id: u32) -> Option<ActiveHotkey> {
        self.active_commands
            .read()
            .ok()
            .and_then(|commands| commands.get(&id).copied())
    }

    fn sync_session(
        &mut self,
        shortcuts: &ShortcutsConfig,
        window_visible: bool,
        pointer_inside: bool,
    ) -> Result<(), String> {
        self.apply_quick_paste_index(
            &shortcuts.quick_paste_1_to_9,
            window_visible,
            pointer_inside,
        );
        let should_register = window_visible
            && !self.suspended
            && self.global_enabled
            && self.ime_composing_window.is_none();
        let mut first_error = None;
        if !should_register || !pointer_inside {
            first_error = self.sync_space_preview(false).err();
        }
        let mut desired = HashMap::new();
        if should_register {
            for id in SessionShortcutId::ALL {
                let shortcut = shortcuts.session(id);
                if shortcut.only_in_window && !pointer_inside {
                    continue;
                }
                if let Some(binding) = shortcut.binding.as_ref() {
                    desired.insert(id, binding_to_hotkey(binding)?);
                }
            }
        }

        for (id, current) in self.session_hotkeys.clone() {
            let Some(next) = desired.get(&id) else {
                self.remove_active_command(current.id());
                match self.unregister(current) {
                    Ok(()) => {
                        self.session_hotkeys.remove(&id);
                        self.failed_session_hotkeys.remove(&id);
                    }
                    Err(error) => {
                        first_error.get_or_insert(error);
                    }
                }
                continue;
            };

            if *next != current {
                self.remove_active_command(current.id());
                match self.unregister(current) {
                    Ok(()) => {
                        self.session_hotkeys.remove(&id);
                        self.failed_session_hotkeys.remove(&id);
                    }
                    Err(error) => {
                        first_error.get_or_insert(error);
                        desired.remove(&id);
                    }
                }
            } else {
                self.set_active_command(current, HotkeyCommand::Session(id));
            }
        }

        self.failed_session_hotkeys
            .retain(|id, failed| desired.get(id) == Some(failed));
        for (&id, &next) in &desired {
            if self.session_hotkeys.get(&id) == Some(&next) {
                continue;
            }
            if self.failed_session_hotkeys.get(&id) == Some(&next) {
                continue;
            }
            if self.has_active_command(next.id()) {
                let error = format!("快捷键 {} 与另一条快捷键重复", next);
                self.failed_session_hotkeys.insert(id, next);
                first_error.get_or_insert(error);
                continue;
            }
            let Some(manager) = self.manager.as_ref() else {
                let error = "全局快捷键管理器不可用".to_owned();
                self.failed_session_hotkeys.insert(id, next);
                first_error.get_or_insert(error);
                continue;
            };
            match manager.register(next) {
                Ok(()) => {
                    self.session_hotkeys.insert(id, next);
                    self.failed_session_hotkeys.remove(&id);
                    self.set_active_command(next, HotkeyCommand::Session(id));
                }
                Err(error) => {
                    let error = format!("系统拒绝注册快捷键 {}：{error}", next);
                    self.failed_session_hotkeys.insert(id, next);
                    first_error.get_or_insert(error);
                }
            }
        }

        if let Some(error) = first_error {
            Err(error)
        } else {
            Ok(())
        }
    }

    fn unregister(&mut self, hotkey: HotKey) -> Result<(), String> {
        let Some(manager) = self.manager.as_ref() else {
            return Err("全局快捷键管理器不可用".to_owned());
        };
        manager
            .unregister(hotkey)
            .map_err(|error| format!("注销快捷键失败：{error}"))?;
        #[cfg(target_os = "windows")]
        crate::platform::input::update_alt_menu_guard(&mut self.alt_menu_guard, hotkey, false);
        Ok(())
    }

    fn sync_space_preview(&mut self, enabled: bool) -> Result<(), String> {
        let enabled = enabled
            && self.global_enabled
            && !self.suspended
            && self.ime_composing_window.is_none();
        // 已接管的长按必须等到松键再注销，否则跨过行间隙时重复空格会落入前台应用。
        if self.space_preview_pressed {
            self.space_preview_requested = enabled;
            return Ok(());
        }
        if enabled && self.space_preview_requested {
            return Ok(());
        }
        let key = HotKey::new(None, Code::Space);
        let active = self.active_command(key.id());
        if enabled {
            // 注册失败时等下次进入条目再试，避免每帧重复注册。
            self.space_preview_requested = true;
            if active.is_none()
                && let Some(manager) = &self.manager
            {
                manager
                    .register(key)
                    .map_err(|error| format!("注册空格预览失败：{error}"))?;
                self.set_active_command(key, HotkeyCommand::SpacePreview);
            }
        } else {
            if active.is_some_and(|entry| entry.command == HotkeyCommand::SpacePreview) {
                self.unregister(key)?;
                self.remove_active_command(key.id());
            }
            self.space_preview_requested = false;
        }
        Ok(())
    }

    fn unregister_all(&mut self) -> Result<(), String> {
        self.space_preview_pressed = false;
        let space_result = self.sync_space_preview(false);
        let mut first_error = self
            .deactivate_quick_paste_navigation()
            .err()
            .or(space_result.err());
        if let Some(current) = self.main_hotkey.take() {
            self.remove_active_command(current.id());
            if let Err(error) = self.unregister(current) {
                first_error.get_or_insert(error);
            }
        }
        if let Some(current) = self.settings_hotkey.take() {
            self.remove_active_command(current.id());
            if let Err(error) = self.unregister(current) {
                first_error.get_or_insert(error);
            }
        }
        for current in std::mem::take(&mut self.page_hotkeys).into_values() {
            self.remove_active_command(current.id());
            if let Err(error) = self.unregister(current) {
                first_error.get_or_insert(error);
            }
        }
        if let Some(current) = self.clipboard_monitor_hotkey.take() {
            self.remove_active_command(current.id());
            if let Err(error) = self.unregister(current) {
                first_error.get_or_insert(error);
            }
        }
        if let Some(current) = self.formatted_paste_hotkey.take() {
            self.remove_active_command(current.id());
            if let Err(error) = self.unregister(current) {
                first_error.get_or_insert(error);
            }
        }
        if let Some(current) = self.upload_latest_hotkey.take() {
            self.remove_active_command(current.id());
            if let Err(error) = self.unregister(current) {
                first_error.get_or_insert(error);
            }
        }
        if let Some(current) = self.pull_latest_hotkey.take() {
            self.remove_active_command(current.id());
            if let Err(error) = self.unregister(current) {
                first_error.get_or_insert(error);
            }
        }
        if let Some(current) = self.plain_text_paste_hotkey.take() {
            self.remove_active_command(current.id());
            if let Err(error) = self.unregister(current) {
                first_error.get_or_insert(error);
            }
        }
        if let Some(current) = self.quick_paste_hotkey.take() {
            self.remove_active_command(current.id());
            if let Err(error) = self.unregister(current) {
                first_error.get_or_insert(error);
            }
        }
        for key in std::mem::take(&mut self.queue_keys).into_values() {
            self.remove_active_command(key.id());
            if let Err(e) = self.unregister(key) {
                first_error.get_or_insert(e);
            }
        }
        if let Some(current) = self.add_favorite_hotkey.take() {
            self.remove_active_command(current.id());
            if let Err(error) = self.unregister(current) {
                first_error.get_or_insert(error);
            }
        }
        self.active_index_config = None;
        for current in std::mem::take(&mut self.quick_paste_index_hotkeys).into_values() {
            self.remove_active_command(current.id());
            if let Err(error) = self.unregister(current) {
                first_error.get_or_insert(error);
            }
        }
        for (id, current) in self.session_hotkeys.clone() {
            self.remove_active_command(current.id());
            if let Err(error) = self.unregister(current) {
                first_error.get_or_insert(error);
            }
            self.session_hotkeys.remove(&id);
        }
        first_error.map_or(Ok(()), Err)
    }

    fn register_all(
        &mut self,
        shortcuts: &ShortcutsConfig,
        window_visible: bool,
        pointer_inside: bool,
    ) -> Result<(), String> {
        let main_result = self.apply_main(shortcuts.toggle_main_window.as_ref());
        let settings_result = self.apply_settings(shortcuts.open_settings.as_ref());
        let pages_result = self.apply_page_shortcuts(shortcuts);
        let clipboard_monitor_result =
            self.apply_clipboard_monitor(shortcuts.toggle_clipboard_monitor.as_ref());
        let formatted_paste_result =
            self.apply_formatted_paste(shortcuts.toggle_formatted_paste.as_ref());
        let upload_latest_result = self.apply_upload_latest(shortcuts.upload_latest.as_ref());
        let pull_latest_result = self.apply_pull_latest(shortcuts.pull_latest.as_ref());
        let plain_text_paste_result =
            self.apply_plain_text_paste(shortcuts.plain_text_paste.as_ref());
        let quick_paste_result = self.apply_quick_paste(shortcuts.quick_paste.as_ref());
        let add_favorite_result = self.apply_add_favorite(shortcuts.add_favorite.as_ref());
        let session_result = self.sync_session(shortcuts, window_visible, pointer_inside);
        main_result
            .and(settings_result)
            .and(pages_result)
            .and(clipboard_monitor_result)
            .and(formatted_paste_result)
            .and(upload_latest_result)
            .and(pull_latest_result)
            .and(plain_text_paste_result)
            .and(quick_paste_result)
            .and(add_favorite_result)
            .and(self.sync_queue(shortcuts))
            .and(session_result)
    }

    fn set_global_enabled(
        &mut self,
        enabled: bool,
        shortcuts: &ShortcutsConfig,
        window_visible: bool,
        pointer_inside: bool,
    ) -> Result<(), String> {
        if self.global_enabled == enabled {
            return Ok(());
        }
        self.global_enabled = enabled;
        #[cfg(target_os = "windows")]
        self.middle_mouse.configure(
            shortcuts.middle_mouse,
            shortcuts.double_tap,
            enabled && !self.suspended,
        );
        if !enabled {
            return self.unregister_all();
        }
        if self.suspended {
            return Ok(());
        }
        self.register_all(shortcuts, window_visible, pointer_inside)
    }

    fn suspend(&mut self) -> Result<(), String> {
        if self.suspended {
            return Ok(());
        }
        self.suspended_main_status = Some(self.status);
        self.suspended_settings_status = Some(self.settings_status);
        self.suspended_clipboard_monitor_status = Some(self.clipboard_monitor_status);
        self.suspended_formatted_paste_status = Some(self.formatted_paste_status);
        self.suspended_upload_latest_status = Some(self.upload_latest_status);
        self.suspended_pull_latest_status = Some(self.pull_latest_status);
        self.suspended_plain_text_paste_status = Some(self.plain_text_paste_status);
        self.suspended_quick_paste_status = Some(self.quick_paste_status);
        self.suspended_add_favorite_status = Some(self.add_favorite_status);
        self.suspended_quick_paste_index_status = Some(self.quick_paste_index_status);
        self.suspended_session_statuses = SessionShortcutId::ALL
            .into_iter()
            .map(|id| (id, self.status_for_session(id, true)))
            .collect();
        self.suspended = true;
        #[cfg(target_os = "windows")]
        self.middle_mouse
            .configure(Default::default(), Default::default(), false);
        let first_error = self.unregister_all().err();
        self.status = RegistrationStatus::Suspended;
        self.quick_paste_index_status = RegistrationStatus::Suspended;
        first_error.map_or(Ok(()), Err)
    }

    fn resume(
        &mut self,
        shortcuts: &ShortcutsConfig,
        window_visible: bool,
        pointer_inside: bool,
    ) -> Result<(), String> {
        self.suspended = false;
        #[cfg(target_os = "windows")]
        self.middle_mouse.configure(
            shortcuts.middle_mouse,
            shortcuts.double_tap,
            self.global_enabled,
        );
        self.suspended_main_status = None;
        self.suspended_settings_status = None;
        self.suspended_clipboard_monitor_status = None;
        self.suspended_formatted_paste_status = None;
        self.suspended_upload_latest_status = None;
        self.suspended_pull_latest_status = None;
        self.suspended_plain_text_paste_status = None;
        self.suspended_quick_paste_status = None;
        self.suspended_add_favorite_status = None;
        self.suspended_quick_paste_index_status = None;
        self.suspended_session_statuses.clear();
        if !self.global_enabled {
            return Ok(());
        }
        self.register_all(shortcuts, window_visible, pointer_inside)
    }

    fn status_for_session(&self, id: SessionShortcutId, configured: bool) -> RegistrationStatus {
        if !self.global_enabled || !configured {
            RegistrationStatus::Disabled
        } else if self.suspended {
            self.suspended_session_statuses
                .get(&id)
                .copied()
                .unwrap_or(RegistrationStatus::Inactive)
        } else if self.session_hotkeys.contains_key(&id)
            && self.active_commands.read().is_ok_and(|commands| {
                commands
                    .values()
                    .any(|active| active.command == HotkeyCommand::Session(id))
            })
        {
            RegistrationStatus::Registered
        } else if self.failed_session_hotkeys.contains_key(&id) {
            RegistrationStatus::Failed
        } else if self.suspended {
            RegistrationStatus::Suspended
        } else {
            RegistrationStatus::Inactive
        }
    }

    fn has_active_command(&self, id: u32) -> bool {
        self.active_commands
            .read()
            .map(|commands| commands.contains_key(&id))
            .unwrap_or(true)
    }

    fn set_active_command(&mut self, hotkey: HotKey, command: HotkeyCommand) {
        let id = hotkey.id();
        match self.active_commands.write() {
            Ok(mut commands) => {
                if commands
                    .get(&id)
                    .is_some_and(|active| active.command == command)
                {
                    return;
                }
                self.next_generation = self.next_generation.wrapping_add(1);
                commands.insert(
                    id,
                    ActiveHotkey {
                        command,
                        generation: self.next_generation,
                    },
                );
            }
            Err(_) => tracing::error!("更新快捷键分发状态失败：状态锁状态异常"),
        }
        #[cfg(target_os = "windows")]
        crate::platform::input::update_alt_menu_guard(&mut self.alt_menu_guard, hotkey, true);
    }

    fn remove_active_command(&mut self, id: u32) {
        match self.active_commands.write() {
            Ok(mut commands) => {
                commands.remove(&id);
            }
            Err(_) => tracing::error!("更新快捷键分发状态失败：状态锁状态异常"),
        }
        self.pressed_session_hotkeys.remove(&id);
        self.pressed_quick_paste_navigation.remove(&id);
        if self
            .pressed_plain_text_paste
            .is_some_and(|(pressed_id, _, _)| pressed_id == id)
        {
            self.pressed_plain_text_paste = None;
        }
        if self
            .pressed_quick_paste
            .is_some_and(|(pressed_id, _, _)| pressed_id == id)
        {
            self.pressed_quick_paste = None;
        }
    }

    fn should_dispatch_session(&mut self, id: SessionShortcutId) -> bool {
        let now = Instant::now();
        let last_dispatch = self.last_session_dispatch.get(&id).copied();
        if session_shortcut_is_throttled(id, last_dispatch, now) {
            return false;
        }
        if session_shortcut_cooldown(id).is_some() {
            self.last_session_dispatch.insert(id, now);
        }
        true
    }

    fn mark_session_hotkey_pressed(&mut self, event: HotkeyEvent) -> Option<u64> {
        let HotkeyCommand::Session(id) = event.active.command else {
            return None;
        };
        session_shortcut_cooldown(id)?;
        self.next_press_generation = self.next_press_generation.wrapping_add(1);
        let generation = self.next_press_generation;
        self.pressed_session_hotkeys
            .insert(event.id, (event.active.generation, generation));
        Some(generation)
    }

    fn mark_session_hotkey_released(&mut self, event: HotkeyEvent) {
        if self
            .pressed_session_hotkeys
            .get(&event.id)
            .is_some_and(|(active_generation, _)| *active_generation == event.active.generation)
        {
            self.pressed_session_hotkeys.remove(&event.id);
        }
    }

    fn is_session_hotkey_pressed(&self, event: HotkeyEvent, generation: u64) -> bool {
        self.pressed_session_hotkeys.get(&event.id).is_some_and(
            |(active_generation, press_generation)| {
                *active_generation == event.active.generation && *press_generation == generation
            },
        )
    }

    fn mark_plain_text_paste_pressed(&mut self, event: HotkeyEvent) -> Option<u64> {
        self.next_press_generation = self.next_press_generation.wrapping_add(1);
        let generation = self.next_press_generation;
        self.pressed_plain_text_paste = Some((event.id, event.active.generation, generation));
        Some(generation)
    }

    fn mark_plain_text_paste_released(&mut self, event: HotkeyEvent) {
        if self
            .pressed_plain_text_paste
            .is_some_and(|(id, active_generation, _)| {
                id == event.id && active_generation == event.active.generation
            })
        {
            self.pressed_plain_text_paste = None;
        }
    }

    fn is_plain_text_paste_pressed(&self, event: HotkeyEvent, generation: u64) -> bool {
        self.pressed_plain_text_paste
            .is_some_and(|(id, active_generation, press_generation)| {
                id == event.id
                    && active_generation == event.active.generation
                    && press_generation == generation
            })
    }

    fn mark_quick_paste_pressed(&mut self, event: HotkeyEvent) -> bool {
        if self
            .pressed_quick_paste
            .is_some_and(|(id, active_generation, _)| {
                id == event.id && active_generation == event.active.generation
            })
        {
            return false;
        }
        self.next_press_generation = self.next_press_generation.wrapping_add(1);
        self.pressed_quick_paste = Some((
            event.id,
            event.active.generation,
            self.next_press_generation,
        ));
        true
    }

    fn begin_quick_paste_trigger_press(
        &mut self,
        event: HotkeyEvent,
        initial_press: bool,
    ) -> Option<u64> {
        if !self.pressed_quick_paste.is_some_and(|(id, generation, _)| {
            id == event.id && generation == event.active.generation
        }) || self.pressed_quick_paste_trigger.is_some_and(|press| {
            press.id == event.id && press.hotkey_generation == event.active.generation
        }) {
            return None;
        }
        self.next_press_generation = self.next_press_generation.wrapping_add(1);
        let press_generation = self.next_press_generation;
        self.pressed_quick_paste_trigger = Some(QuickPasteTriggerPress {
            id: event.id,
            hotkey_generation: event.active.generation,
            press_generation,
            initial_press,
            navigated: false,
        });
        Some(press_generation)
    }

    fn mark_quick_paste_trigger_released(&mut self, event: HotkeyEvent) -> bool {
        if !self.pressed_quick_paste_trigger.is_some_and(|press| {
            press.id == event.id && press.hotkey_generation == event.active.generation
        }) {
            return false;
        }
        let Some(press) = self.pressed_quick_paste_trigger.take() else {
            return false;
        };
        !press.initial_press && !press.navigated
    }

    fn mark_quick_paste_trigger_navigated(
        &mut self,
        event: HotkeyEvent,
        press_generation: u64,
    ) -> bool {
        let Some(press) = self.pressed_quick_paste_trigger.as_mut() else {
            return false;
        };
        if press.id != event.id
            || press.hotkey_generation != event.active.generation
            || press.press_generation != press_generation
        {
            return false;
        }
        press.navigated = true;
        true
    }

    fn mark_quick_paste_released(&mut self, event: HotkeyEvent) -> bool {
        if self
            .pressed_quick_paste
            .is_some_and(|(id, active_generation, _)| {
                id == event.id && active_generation == event.active.generation
            })
        {
            self.pressed_quick_paste = None;
            self.pressed_quick_paste_trigger = None;
            true
        } else {
            false
        }
    }

    fn mark_quick_paste_navigation_pressed(&mut self, event: HotkeyEvent) -> Option<u64> {
        if self.quick_paste_navigation_hotkeys.get(&event.id).is_none()
            || self.active_command(event.id) != Some(event.active)
            || self
                .pressed_quick_paste_navigation
                .get(&event.id)
                .is_some_and(|(active_generation, _)| *active_generation == event.active.generation)
        {
            return None;
        }
        self.next_press_generation = self.next_press_generation.wrapping_add(1);
        let generation = self.next_press_generation;
        self.pressed_quick_paste_navigation
            .insert(event.id, (event.active.generation, generation));
        Some(generation)
    }

    fn mark_quick_paste_navigation_released(&mut self, event: HotkeyEvent) {
        if self
            .pressed_quick_paste_navigation
            .get(&event.id)
            .is_some_and(|(active_generation, _)| *active_generation == event.active.generation)
        {
            self.pressed_quick_paste_navigation.remove(&event.id);
        }
    }

    fn is_quick_paste_navigation_pressed(&self, event: HotkeyEvent, generation: u64) -> bool {
        self.quick_paste_navigation_hotkeys.contains_key(&event.id)
            && self.active_command(event.id) == Some(event.active)
            && self
                .pressed_quick_paste_navigation
                .get(&event.id)
                .is_some_and(|(active_generation, press_generation)| {
                    *active_generation == event.active.generation && *press_generation == generation
                })
    }
}

fn set_plain_text_paste_trigger_key(event: HotkeyEvent, cx: &App) {
    #[cfg(target_os = "windows")]
    {
        let trigger_key = cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
            runtime
                .plain_text_paste_hotkey
                .filter(|hotkey| hotkey.id() == event.id)
                .map(|hotkey| hotkey.key)
        });
        if let Some(trigger_key) = trigger_key {
            crate::platform::input::set_trigger_key_code(trigger_key);
        }
    }
}

fn plain_text_paste_is_physically_pressed(event: HotkeyEvent, cx: &App) -> bool {
    #[cfg(target_os = "windows")]
    {
        let modifiers = cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
            runtime
                .plain_text_paste_hotkey
                .filter(|hotkey| hotkey.id() == event.id)
                .map(|hotkey| hotkey.mods)
        });
        return modifiers.is_some_and(|modifiers| {
            crate::platform::input::trigger_shortcut_is_physically_pressed(modifiers)
        });
    }

    #[cfg(not(target_os = "windows"))]
    {
        true
    }
}

fn set_trigger_key_for(
    event: HotkeyEvent,
    cx: &App,
    select: impl Fn(&HotkeyRuntime) -> Option<HotKey>,
) {
    #[cfg(target_os = "windows")]
    {
        let trigger_key = cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
            select(runtime)
                .filter(|hotkey| hotkey.id() == event.id)
                .map(|hotkey| hotkey.key)
        });
        if let Some(trigger_key) = trigger_key {
            crate::platform::input::set_trigger_key_code(trigger_key);
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (event, cx, select);
    }
}

fn set_quick_paste_trigger_key(event: HotkeyEvent, cx: &App) {
    set_trigger_key_for(event, cx, |runtime| runtime.quick_paste_hotkey);
}

fn set_add_favorite_trigger_key(event: HotkeyEvent, cx: &App) {
    set_trigger_key_for(event, cx, |runtime| runtime.add_favorite_hotkey);
}

fn quick_paste_is_physically_pressed(event: HotkeyEvent, cx: &App) -> bool {
    #[cfg(target_os = "windows")]
    {
        let modifiers = cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
            runtime
                .quick_paste_hotkey
                .filter(|hotkey| hotkey.id() == event.id)
                .map(|hotkey| hotkey.mods)
        });
        return modifiers.is_some_and(|modifiers| {
            crate::platform::input::trigger_shortcut_is_physically_pressed(modifiers)
        });
    }

    #[cfg(not(target_os = "windows"))]
    {
        true
    }
}

fn set_quick_paste_index_trigger_key(event: HotkeyEvent, cx: &App) {
    #[cfg(target_os = "windows")]
    {
        let trigger_key = cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
            runtime
                .quick_paste_index_hotkeys
                .get(&event.id)
                .map(|hotkey| hotkey.key)
        });
        if let Some(trigger_key) = trigger_key {
            crate::platform::input::set_trigger_key_code(trigger_key);
        }
    }
}

fn quick_paste_index_is_physically_pressed(event: HotkeyEvent, cx: &App) -> bool {
    #[cfg(target_os = "windows")]
    {
        let modifiers = cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
            runtime
                .quick_paste_index_hotkeys
                .get(&event.id)
                .map(|hotkey| hotkey.mods)
        });
        return modifiers.is_some_and(|modifiers| {
            crate::platform::input::trigger_shortcut_is_physically_pressed(modifiers)
        });
    }

    #[cfg(not(target_os = "windows"))]
    {
        true
    }
}

#[cfg(target_os = "windows")]
fn quick_paste_chord_has_pressed_key(event: HotkeyEvent, cx: &App) -> bool {
    let modifiers = cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
        runtime
            .quick_paste_hotkey
            .filter(|hotkey| hotkey.id() == event.id)
            .map(|hotkey| hotkey.mods)
    });
    if crate::platform::input::trigger_key_is_physically_pressed() {
        return true;
    }
    modifiers.is_some_and(|modifiers| {
        (modifiers.contains(HotkeyModifiers::CONTROL)
            && (crate::platform::input::modifier_is_physically_pressed(
                raw_input::Key::ControlLeft,
            ) || crate::platform::input::modifier_is_physically_pressed(
                raw_input::Key::ControlRight,
            )))
            || (modifiers.contains(HotkeyModifiers::ALT)
                && (crate::platform::input::modifier_is_physically_pressed(
                    raw_input::Key::AltLeft,
                ) || crate::platform::input::modifier_is_physically_pressed(
                    raw_input::Key::AltRight,
                )))
            || (modifiers.contains(HotkeyModifiers::SHIFT)
                && (crate::platform::input::modifier_is_physically_pressed(
                    raw_input::Key::ShiftLeft,
                ) || crate::platform::input::modifier_is_physically_pressed(
                    raw_input::Key::ShiftRight,
                )))
            || (modifiers.contains(HotkeyModifiers::SUPER)
                && (crate::platform::input::modifier_is_physically_pressed(
                    raw_input::Key::MetaLeft,
                ) || crate::platform::input::modifier_is_physically_pressed(
                    raw_input::Key::MetaRight,
                )))
    })
}

#[cfg(target_os = "windows")]
fn spawn_quick_paste_release(event: HotkeyEvent, hold_to_scroll: bool, cx: &mut App) {
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(10))
                .await;
            let released = cx.update(|cx| {
                if !is_hotkey_event_active(event, cx) {
                    return true;
                }
                if hold_to_scroll {
                    !quick_paste_chord_has_pressed_key(event, cx)
                } else {
                    !quick_paste_is_physically_pressed(event, cx)
                }
            });
            if released {
                break;
            }
        }
        cx.update(|cx| {
            let was_pressed = cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
                runtime.mark_quick_paste_released(event)
            });
            crate::platform::input::clear_trigger_key();
            if was_pressed && is_hotkey_event_active(event, cx) {
                crate::windows::quick_paste::QuickPasteWindowService::finish(cx);
            }
        });
    })
    .detach();
}

fn spawn_plain_text_paste_repeat(event: HotkeyEvent, generation: u64, cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(PLAIN_TEXT_PASTE_INITIAL_REPEAT_DELAY)
            .await;
        loop {
            let keep_repeating = cx.update(|cx| {
                if !is_hotkey_event_active(event, cx)
                    || !cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
                        runtime.is_plain_text_paste_pressed(event, generation)
                    })
                {
                    return false;
                }
                if !plain_text_paste_is_physically_pressed(event, cx) {
                    cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
                        runtime.mark_plain_text_paste_released(event)
                    });
                    #[cfg(target_os = "windows")]
                    crate::platform::input::clear_trigger_key();
                    return false;
                }
                set_plain_text_paste_trigger_key(event, cx);
                crate::windows::main::MainWindowService::paste_plain_text_shortcut(cx);
                true
            });
            if !keep_repeating {
                break;
            }
            cx.background_executor()
                .timer(PLAIN_TEXT_PASTE_REPEAT_INTERVAL)
                .await;
        }
    })
    .detach();
}

fn spawn_session_shortcut_repeat(
    id: SessionShortcutId,
    event: HotkeyEvent,
    generation: u64,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(SESSION_SHORTCUT_INITIAL_REPEAT_DELAY)
            .await;
        loop {
            let keep_repeating = cx.update(|cx| {
                if !is_hotkey_event_active(event, cx)
                    || quick_paste_navigation_for_event(event, cx).is_some()
                    || !cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
                        runtime.is_session_hotkey_pressed(event, generation)
                    })
                {
                    return false;
                }
                if crate::windows::main::MainWindowService::is_logically_visible(cx) {
                    let should_dispatch = cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
                        runtime.should_dispatch_session(id)
                    });
                    if should_dispatch {
                        crate::windows::main::dispatch_session_shortcut(id, cx);
                    }
                }
                true
            });
            if !keep_repeating {
                break;
            }
            cx.background_executor()
                .timer(SESSION_SHORTCUT_REPEAT_INTERVAL)
                .await;
        }
    })
    .detach();
}

fn session_shortcut_cooldown(id: SessionShortcutId) -> Option<Duration> {
    matches!(
        id,
        SessionShortcutId::SelectPreviousItem
            | SessionShortcutId::SelectNextItem
            | SessionShortcutId::SelectFirstItem
            | SessionShortcutId::SelectLastItem
            | SessionShortcutId::PreviousTab
            | SessionShortcutId::NextTab
    )
    .then_some(Duration::from_millis(50))
}

fn session_shortcut_is_throttled(
    id: SessionShortcutId,
    last_dispatch: Option<Instant>,
    now: Instant,
) -> bool {
    session_shortcut_cooldown(id)
        .zip(last_dispatch)
        .is_some_and(|(cooldown, last_dispatch)| {
            now.saturating_duration_since(last_dispatch) < cooldown
        })
}

pub(crate) fn registration_status(cx: &App) -> RegistrationStatus {
    cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
        if !runtime.global_enabled {
            RegistrationStatus::Disabled
        } else if runtime.suspended {
            runtime.suspended_main_status.unwrap_or(runtime.status)
        } else {
            runtime.status
        }
    })
}

pub(crate) fn settings_registration_status(cx: &App) -> RegistrationStatus {
    cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
        if !runtime.global_enabled {
            RegistrationStatus::Disabled
        } else if runtime.suspended {
            runtime
                .suspended_settings_status
                .unwrap_or(runtime.settings_status)
        } else {
            runtime.settings_status
        }
    })
}

pub(crate) fn page_registration_status(page: MainWindowPage, cx: &App) -> RegistrationStatus {
    cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
        if !runtime.global_enabled {
            return RegistrationStatus::Disabled;
        }
        runtime
            .page_statuses
            .get(&page)
            .copied()
            .unwrap_or(RegistrationStatus::Disabled)
    })
}

pub(crate) fn clipboard_monitor_registration_status(cx: &App) -> RegistrationStatus {
    cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
        if !runtime.global_enabled {
            RegistrationStatus::Disabled
        } else if runtime.suspended {
            runtime
                .suspended_clipboard_monitor_status
                .unwrap_or(runtime.clipboard_monitor_status)
        } else {
            runtime.clipboard_monitor_status
        }
    })
}

pub(crate) fn formatted_paste_registration_status(cx: &App) -> RegistrationStatus {
    cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
        if !runtime.global_enabled {
            RegistrationStatus::Disabled
        } else if runtime.suspended {
            runtime
                .suspended_formatted_paste_status
                .unwrap_or(runtime.formatted_paste_status)
        } else {
            runtime.formatted_paste_status
        }
    })
}

pub(crate) fn upload_latest_registration_status(cx: &App) -> RegistrationStatus {
    cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
        if !runtime.global_enabled {
            RegistrationStatus::Disabled
        } else if runtime.suspended {
            runtime
                .suspended_upload_latest_status
                .unwrap_or(runtime.upload_latest_status)
        } else {
            runtime.upload_latest_status
        }
    })
}

pub(crate) fn pull_latest_registration_status(cx: &App) -> RegistrationStatus {
    cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
        if !runtime.global_enabled {
            RegistrationStatus::Disabled
        } else if runtime.suspended {
            runtime
                .suspended_pull_latest_status
                .unwrap_or(runtime.pull_latest_status)
        } else {
            runtime.pull_latest_status
        }
    })
}

pub(crate) fn plain_text_paste_registration_status(cx: &App) -> RegistrationStatus {
    cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
        if !runtime.global_enabled {
            RegistrationStatus::Disabled
        } else if runtime.suspended {
            runtime
                .suspended_plain_text_paste_status
                .unwrap_or(runtime.plain_text_paste_status)
        } else {
            runtime.plain_text_paste_status
        }
    })
}

pub(crate) fn quick_paste_registration_status(cx: &App) -> RegistrationStatus {
    cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
        if !runtime.global_enabled {
            RegistrationStatus::Disabled
        } else if runtime.suspended {
            runtime
                .suspended_quick_paste_status
                .unwrap_or(runtime.quick_paste_status)
        } else {
            runtime.quick_paste_status
        }
    })
}

pub(crate) fn add_favorite_registration_status(cx: &App) -> RegistrationStatus {
    cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
        if !runtime.global_enabled {
            RegistrationStatus::Disabled
        } else if runtime.suspended {
            runtime
                .suspended_add_favorite_status
                .unwrap_or(runtime.add_favorite_status)
        } else {
            runtime.add_favorite_status
        }
    })
}

pub(crate) fn session_registration_status(id: SessionShortcutId, cx: &App) -> RegistrationStatus {
    let configured = crate::config_runtime::shortcuts_config(cx)
        .session(id)
        .binding
        .is_some();
    cx.read_global::<HotkeyRuntime, _>(|runtime, _| runtime.status_for_session(id, configured))
}

fn is_hotkey_event_active(event: HotkeyEvent, cx: &App) -> bool {
    cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
        runtime
            .active_commands
            .read()
            .is_ok_and(|commands| commands.get(&event.id) == Some(&event.active))
    })
}

pub(crate) fn quick_paste_index_registration_status(cx: &App) -> RegistrationStatus {
    cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
        if !runtime.global_enabled {
            RegistrationStatus::Disabled
        } else if runtime.suspended {
            runtime
                .suspended_quick_paste_index_status
                .unwrap_or(runtime.quick_paste_index_status)
        } else {
            runtime.quick_paste_index_status
        }
    })
}

pub(crate) fn quick_paste_index_registration_failures(cx: &App) -> Vec<String> {
    cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
        let mut failures = runtime
            .failed_quick_paste_index_hotkeys
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        failures.sort();
        failures
    })
}

fn quick_paste_navigation_for_event(event: HotkeyEvent, cx: &App) -> Option<QuickPasteNavigation> {
    cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
        let registration = runtime.quick_paste_navigation_hotkeys.get(&event.id)?;
        (runtime.active_command(event.id) == Some(event.active)).then_some(registration.navigation)
    })
}

fn spawn_quick_paste_navigation_repeat(
    navigation: QuickPasteNavigation,
    event: HotkeyEvent,
    generation: u64,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(QUICK_PASTE_NAVIGATION_INITIAL_REPEAT_DELAY)
            .await;
        loop {
            let keep_repeating = cx.update(|cx| {
                let pressed = cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
                    runtime.is_quick_paste_navigation_pressed(event, generation)
                });
                if !pressed {
                    return false;
                }
                crate::windows::quick_paste::QuickPasteWindowService::navigate(navigation, cx);
                true
            });
            if !keep_repeating {
                break;
            }
            cx.background_executor()
                .timer(QUICK_PASTE_NAVIGATION_REPEAT_INTERVAL)
                .await;
        }
    })
    .detach();
}

fn start_quick_paste_hold_scroll(event: HotkeyEvent, press_generation: u64, cx: &mut App) {
    #[cfg(target_os = "windows")]
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(QUICK_PASTE_HOLD_SCROLL_INITIAL_DELAY)
            .await;
        loop {
            let keep_repeating = cx.update(|cx| {
                let trigger_pressed = cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
                    runtime.mark_quick_paste_trigger_navigated(event, press_generation)
                });
                if !is_hotkey_event_active(event, cx) || !trigger_pressed {
                    return false;
                }
                crate::windows::quick_paste::QuickPasteWindowService::navigate(
                    QuickPasteNavigation::Down,
                    cx,
                );
                true
            });
            if !keep_repeating {
                break;
            }
            cx.background_executor()
                .timer(QUICK_PASTE_NAVIGATION_REPEAT_INTERVAL)
                .await;
        }
    })
    .detach();
    #[cfg(not(target_os = "windows"))]
    let _ = event;
}

pub(crate) fn activate_quick_paste_navigation(config: QuickPasteConfig, cx: &mut App) {
    let result = cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
        runtime.activate_quick_paste_navigation(config)
    });
    if let Err(error) = result {
        tracing::error!("启用便捷粘贴方向键失败：{error}");
    }
}

pub(crate) fn deactivate_quick_paste_navigation(cx: &mut App) {
    let result = cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
        runtime.deactivate_quick_paste_navigation()
    });
    if let Err(error) = result {
        tracing::error!("停用便捷粘贴方向键失败：{error}");
    }
    let (window_visible, pointer_inside) =
        crate::windows::main::MainWindowService::session_shortcut_scope(cx);
    sync_session_shortcuts(window_visible, pointer_inside, cx);
}

#[cfg(target_os = "windows")]
fn set_ime_composing_window(window: isize, composing: bool, cx: &mut App) {
    let changed = cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
        let previous = runtime.ime_composing_window;
        if composing {
            runtime.ime_composing_window = Some(window);
        } else if previous == Some(window) {
            runtime.ime_composing_window = None;
        }
        previous != runtime.ime_composing_window
    });
    if changed {
        // 系统热键会先于输入法截获按键，组字期间必须注销，不能只跳过快捷键回调。
        let (visible, pointer_inside) =
            crate::windows::main::MainWindowService::session_shortcut_scope(cx);
        sync_session_shortcuts(visible, pointer_inside, cx);
    }
}

pub(crate) fn space_preview_pressed(cx: &App) -> bool {
    cx.try_global::<HotkeyRuntime>()
        .is_some_and(|runtime| runtime.space_preview_pressed)
}

pub(crate) fn sync_space_preview(enabled: bool, cx: &mut App) {
    if cx.has_global::<HotkeyRuntime>()
        && let Err(error) =
            cx.update_global::<HotkeyRuntime, _>(|runtime, _| runtime.sync_space_preview(enabled))
    {
        tracing::error!("{error}");
    }
}

pub(crate) fn sync_session_shortcuts(window_visible: bool, pointer_inside: bool, cx: &mut App) {
    let shortcuts = crate::config_runtime::shortcuts_config(cx);
    let previous = cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
        (
            runtime.session_hotkeys.clone(),
            runtime.failed_session_hotkeys.clone(),
            runtime.quick_paste_index_status,
        )
    });
    let result = cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
        runtime.sync_session(&shortcuts, window_visible, pointer_inside)
    });
    if let Err(error) = result {
        tracing::error!("同步会话级快捷键失败：{error}");
    }
    let changed = cx.read_global::<HotkeyRuntime, _>(|runtime, _| {
        previous
            != (
                runtime.session_hotkeys.clone(),
                runtime.failed_session_hotkeys.clone(),
                runtime.quick_paste_index_status,
            )
    });
    if changed {
        cx.refresh_windows();
    }
}

pub(crate) fn global_hotkeys_enabled(cx: &App) -> bool {
    cx.read_global::<HotkeyRuntime, _>(|runtime, _| runtime.global_enabled)
}

pub(crate) fn toggle_global_hotkeys(cx: &mut App) -> Result<(), String> {
    let enabled = !global_hotkeys_enabled(cx);
    let shortcuts = crate::config_runtime::shortcuts_config(cx);
    let (window_visible, pointer_inside) =
        crate::windows::main::MainWindowService::session_shortcut_scope(cx);
    if !enabled {
        crate::windows::quick_paste::QuickPasteWindowService::cancel(cx);
    }
    let result = cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
        runtime.set_global_enabled(enabled, &shortcuts, window_visible, pointer_inside)
    });
    cx.refresh_windows();
    result
}

fn synchronize_shortcuts(cx: &mut App) -> Result<(), String> {
    let shortcuts = crate::config_runtime::shortcuts_config(cx);
    let (window_visible, pointer_inside) =
        crate::windows::main::MainWindowService::session_shortcut_scope(cx);
    cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
        runtime.resume(&shortcuts, window_visible, pointer_inside)
    })
}

pub(crate) fn set_toggle_main_window_shortcut(
    binding: Option<ShortcutBinding>,
    cx: &mut App,
) -> Result<(), String> {
    let mut shortcuts = crate::config_runtime::shortcuts_config(cx);
    shortcuts.toggle_main_window = binding;
    validate_shortcuts_config(&shortcuts)?;
    crate::config_runtime::set_shortcuts_config(shortcuts, cx)
        .map_err(|error| error.to_string())?;
    synchronize_shortcuts(cx)?;
    cx.refresh_windows();
    Ok(())
}

pub(crate) fn set_middle_mouse_config(
    config: MiddleMouseShortcutConfig,
    cx: &mut App,
) -> Result<(), String> {
    let mut shortcuts = crate::config_runtime::shortcuts_config(cx);
    shortcuts.middle_mouse = config.normalized();
    save_window_triggers(shortcuts, cx)
}

pub(crate) fn set_double_tap_config(
    config: crate::config::DoubleTapShortcutConfig,
    cx: &mut App,
) -> Result<(), String> {
    let mut shortcuts = crate::config_runtime::shortcuts_config(cx);
    shortcuts.double_tap = config.normalized();
    save_window_triggers(shortcuts, cx)
}

fn save_window_triggers(shortcuts: ShortcutsConfig, cx: &mut App) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    let (mouse, tap) = (shortcuts.middle_mouse, shortcuts.double_tap);
    crate::config_runtime::set_shortcuts_config(shortcuts, cx)
        .map_err(|error| error.to_string())?;
    #[cfg(target_os = "windows")]
    cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
        runtime
            .middle_mouse
            .configure(mouse, tap, runtime.global_enabled && !runtime.suspended);
    });
    cx.refresh_windows();
    Ok(())
}

pub(crate) fn set_open_settings_shortcut(
    binding: Option<ShortcutBinding>,
    cx: &mut App,
) -> Result<(), String> {
    let mut shortcuts = crate::config_runtime::shortcuts_config(cx);
    shortcuts.open_settings = binding;
    validate_shortcuts_config(&shortcuts)?;
    crate::config_runtime::set_shortcuts_config(shortcuts, cx)
        .map_err(|error| error.to_string())?;
    synchronize_shortcuts(cx)?;
    cx.refresh_windows();
    Ok(())
}

pub(crate) fn set_page_shortcut(
    page: MainWindowPage,
    binding: Option<ShortcutBinding>,
    cx: &mut App,
) -> Result<(), String> {
    let mut shortcuts = crate::config_runtime::shortcuts_config(cx);
    shortcuts.set_page_shortcut(page, binding);
    validate_shortcuts_config(&shortcuts)?;
    crate::config_runtime::set_shortcuts_config(shortcuts, cx)
        .map_err(|error| error.to_string())?;
    synchronize_shortcuts(cx)?;
    cx.refresh_windows();
    Ok(())
}

pub(crate) fn set_toggle_clipboard_monitor_shortcut(
    binding: Option<ShortcutBinding>,
    cx: &mut App,
) -> Result<(), String> {
    let mut shortcuts = crate::config_runtime::shortcuts_config(cx);
    shortcuts.toggle_clipboard_monitor = binding;
    validate_shortcuts_config(&shortcuts)?;
    crate::config_runtime::set_shortcuts_config(shortcuts, cx)
        .map_err(|error| error.to_string())?;
    synchronize_shortcuts(cx)?;
    cx.refresh_windows();
    Ok(())
}

pub(crate) fn set_toggle_formatted_paste_shortcut(
    binding: Option<ShortcutBinding>,
    cx: &mut App,
) -> Result<(), String> {
    let mut shortcuts = crate::config_runtime::shortcuts_config(cx);
    shortcuts.toggle_formatted_paste = binding;
    validate_shortcuts_config(&shortcuts)?;
    crate::config_runtime::set_shortcuts_config(shortcuts, cx)
        .map_err(|error| error.to_string())?;
    synchronize_shortcuts(cx)?;
    cx.refresh_windows();
    Ok(())
}

pub(crate) fn set_upload_latest_shortcut(
    binding: Option<ShortcutBinding>,
    cx: &mut App,
) -> Result<(), String> {
    let mut shortcuts = crate::config_runtime::shortcuts_config(cx);
    shortcuts.upload_latest = binding;
    validate_shortcuts_config(&shortcuts)?;
    crate::config_runtime::set_shortcuts_config(shortcuts, cx)
        .map_err(|error| error.to_string())?;
    synchronize_shortcuts(cx)?;
    cx.refresh_windows();
    Ok(())
}

pub(crate) fn set_pull_latest_shortcut(
    binding: Option<ShortcutBinding>,
    cx: &mut App,
) -> Result<(), String> {
    let mut shortcuts = crate::config_runtime::shortcuts_config(cx);
    shortcuts.pull_latest = binding;
    validate_shortcuts_config(&shortcuts)?;
    crate::config_runtime::set_shortcuts_config(shortcuts, cx)
        .map_err(|error| error.to_string())?;
    synchronize_shortcuts(cx)?;
    cx.refresh_windows();
    Ok(())
}

pub(crate) fn set_plain_text_paste_shortcut(
    binding: Option<ShortcutBinding>,
    cx: &mut App,
) -> Result<(), String> {
    let mut shortcuts = crate::config_runtime::shortcuts_config(cx);
    shortcuts.plain_text_paste = binding;
    validate_shortcuts_config(&shortcuts)?;
    crate::config_runtime::set_shortcuts_config(shortcuts, cx)
        .map_err(|error| error.to_string())?;
    synchronize_shortcuts(cx)?;
    cx.refresh_windows();
    Ok(())
}

fn queue_key(binding: &ShortcutBinding) -> Result<HotKey, String> {
    let key = binding_to_hotkey(binding)?;
    if (key.mods == HotkeyModifiers::CONTROL
        && matches!(key.key, Code::Insert | Code::KeyC | Code::KeyV))
        || (key.mods == HotkeyModifiers::SHIFT && key.key == Code::Insert)
    {
        return Err("队列快捷键不能占用模拟复制或粘贴组合键".into());
    }
    Ok(key)
}
pub(crate) fn queue_status(cmd: QueueCommand, cx: &App) -> RegistrationStatus {
    let runtime = cx.global::<HotkeyRuntime>();
    if !runtime.global_enabled {
        return RegistrationStatus::Disabled;
    }
    runtime
        .queue_status
        .get(&cmd)
        .copied()
        .unwrap_or(RegistrationStatus::Inactive)
}
pub(crate) fn sync_queue(position: usize, len: usize, cx: &mut App) {
    let looping = crate::config_runtime::paste_queue_config(cx).loop_paste;
    let shortcuts = crate::config_runtime::shortcuts_config(cx);
    cx.update_global::<HotkeyRuntime, _>(|r, _| {
        r.queue_progress = (position, len, looping);
        if !r.suspended
            && r.global_enabled
            && let Err(e) = r.sync_queue(&shortcuts)
        {
            tracing::warn!("更新队列快捷键失败：{e}");
        }
    });
}
pub(crate) fn set_queue_shortcut(
    cmd: QueueCommand,
    binding: Option<ShortcutBinding>,
    cx: &mut App,
) -> Result<(), String> {
    let mut shortcuts = crate::config_runtime::shortcuts_config(cx);
    if let Some(key) = binding {
        shortcuts.paste_queue.insert(cmd, key);
    } else {
        shortcuts.paste_queue.remove(&cmd);
    }
    validate_shortcuts_config(&shortcuts)?;
    crate::config_runtime::set_shortcuts_config(shortcuts, cx).map_err(|e| e.to_string())?;
    synchronize_shortcuts(cx)?;
    cx.refresh_windows();
    Ok(())
}

pub(crate) fn set_add_favorite_shortcut(
    binding: Option<ShortcutBinding>,
    cx: &mut App,
) -> Result<(), String> {
    let mut shortcuts = crate::config_runtime::shortcuts_config(cx);
    shortcuts.add_favorite = binding;
    validate_shortcuts_config(&shortcuts)?;
    crate::config_runtime::set_shortcuts_config(shortcuts, cx)
        .map_err(|error| error.to_string())?;
    synchronize_shortcuts(cx)?;
    cx.refresh_windows();
    Ok(())
}

pub(crate) fn set_add_favorite_open_editor_on_empty(
    enabled: bool,
    cx: &mut App,
) -> Result<(), String> {
    let mut shortcuts = crate::config_runtime::shortcuts_config(cx);
    if shortcuts.add_favorite_open_editor_on_empty == enabled {
        return Ok(());
    }
    shortcuts.add_favorite_open_editor_on_empty = enabled;
    crate::config_runtime::set_shortcuts_config(shortcuts, cx)
        .map_err(|error| error.to_string())?;
    cx.refresh_windows();
    Ok(())
}

pub(crate) fn set_quick_paste_shortcut(
    binding: Option<ShortcutBinding>,
    cx: &mut App,
) -> Result<(), String> {
    let mut shortcuts = crate::config_runtime::shortcuts_config(cx);
    shortcuts.quick_paste = binding;
    validate_shortcuts_config(&shortcuts)?;
    crate::config_runtime::set_shortcuts_config(shortcuts, cx)
        .map_err(|error| error.to_string())?;
    crate::windows::quick_paste::QuickPasteWindowService::cancel(cx);
    synchronize_shortcuts(cx)?;
    cx.refresh_windows();
    Ok(())
}

pub(crate) fn set_quick_paste_index_config(
    config: QuickPasteShortcutConfig,
    cx: &mut App,
) -> Result<(), String> {
    let mut shortcuts = crate::config_runtime::shortcuts_config(cx);
    shortcuts.quick_paste_1_to_9 = config;
    crate::config_runtime::set_shortcuts_config(shortcuts, cx)
        .map_err(|error| error.to_string())?;
    let config = crate::config_runtime::shortcuts_config(cx).quick_paste_1_to_9;
    let (visible, inside) = crate::windows::main::MainWindowService::session_shortcut_scope(cx);
    cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
        runtime.apply_quick_paste_index(&config, visible, inside);
    });
    cx.refresh_windows();
    Ok(())
}

pub(crate) fn set_session_shortcut_binding(
    id: SessionShortcutId,
    binding: Option<ShortcutBinding>,
    cx: &mut App,
) -> Result<(), String> {
    let mut shortcuts = crate::config_runtime::shortcuts_config(cx);
    shortcuts.session_mut(id).binding = binding;
    validate_shortcuts_config(&shortcuts)?;
    crate::config_runtime::set_shortcuts_config(shortcuts, cx)
        .map_err(|error| error.to_string())?;
    synchronize_shortcuts(cx)?;
    cx.refresh_windows();
    Ok(())
}

pub(crate) fn set_session_shortcut_only_in_window(
    id: SessionShortcutId,
    only_in_window: bool,
    cx: &mut App,
) -> Result<(), String> {
    let mut shortcuts = crate::config_runtime::shortcuts_config(cx);
    shortcuts.session_mut(id).only_in_window = only_in_window;
    crate::config_runtime::set_shortcuts_config(shortcuts, cx)
        .map_err(|error| error.to_string())?;
    synchronize_shortcuts(cx)?;
    cx.refresh_windows();
    Ok(())
}

pub(crate) fn set_all_session_shortcuts_only_in_window(
    only_in_window: bool,
    cx: &mut App,
) -> Result<(), String> {
    let mut shortcuts = crate::config_runtime::shortcuts_config(cx);
    for id in SessionShortcutId::ALL {
        shortcuts.session_mut(id).only_in_window = only_in_window;
    }
    crate::config_runtime::set_shortcuts_config(shortcuts, cx)
        .map_err(|error| error.to_string())?;
    synchronize_shortcuts(cx)?;
    cx.refresh_windows();
    Ok(())
}

/// 列出所有可配置的单项快捷键（不含快捷粘贴 1~9），名称用于冲突提示。
fn configured_bindings(
    shortcuts: &ShortcutsConfig,
) -> Vec<(&'static str, Option<&ShortcutBinding>)> {
    let mut bindings = Vec::with_capacity(SessionShortcutId::ALL.len() + 14);
    bindings.push(("全局显示/隐藏窗口", shortcuts.toggle_main_window.as_ref()));
    bindings.push(("全局打开设置", shortcuts.open_settings.as_ref()));
    bindings.extend(
        shortcuts
            .page_shortcuts()
            .into_iter()
            .map(|(page, binding)| (page.label_key(), binding)),
    );
    bindings.push((
        "全局切换剪贴板监听",
        shortcuts.toggle_clipboard_monitor.as_ref(),
    ));
    bindings.push((
        "全局切换格式粘贴",
        shortcuts.toggle_formatted_paste.as_ref(),
    ));
    bindings.push(("全局上传最新内容", shortcuts.upload_latest.as_ref()));
    bindings.push(("全局拉取最新内容", shortcuts.pull_latest.as_ref()));
    bindings.push(("全局纯文本粘贴", shortcuts.plain_text_paste.as_ref()));
    bindings.push(("全局便捷粘贴", shortcuts.quick_paste.as_ref()));
    bindings.push(("全局快捷收藏", shortcuts.add_favorite.as_ref()));
    bindings.extend(
        shortcuts
            .paste_queue
            .iter()
            .map(|(cmd, key)| (cmd.label(), Some(key))),
    );
    bindings.extend(
        SessionShortcutId::ALL
            .into_iter()
            .map(|id| (id.label_key(), shortcuts.session(id).binding.as_ref())),
    );
    bindings
}

/// 统计快捷键中是否占用了系统粘贴组合键，供“自动”粘贴方式避开被本程序拦截的按键。
/// 只有修饰键完全一致才算占用，例如 Ctrl+Shift+V 不会拦截模拟的 Ctrl+V。
pub(crate) fn paste_keys_in_use(
    shortcuts: &ShortcutsConfig,
) -> crate::services::paste_key::PasteKeysInUse {
    let mut in_use = crate::services::paste_key::PasteKeysInUse::default();
    let quick_paste = shortcuts
        .quick_paste_1_to_9
        .enabled
        .then(|| (0..9).map(|index| shortcuts.quick_paste_1_to_9.binding(index)))
        .into_iter()
        .flatten();
    let hotkeys = configured_bindings(shortcuts)
        .into_iter()
        .filter_map(|(_, binding)| binding.cloned())
        .chain(quick_paste)
        .filter_map(|binding| binding_to_hotkey(&binding).ok());
    for hotkey in hotkeys {
        if hotkey.mods == HotkeyModifiers::CONTROL && hotkey.key == Code::KeyV {
            in_use.ctrl_v = true;
        }
        if hotkey.mods == HotkeyModifiers::SHIFT && hotkey.key == Code::Insert {
            in_use.shift_insert = true;
        }
    }
    in_use
}

fn validate_shortcuts_config(shortcuts: &ShortcutsConfig) -> Result<(), String> {
    if let Some(binding) = shortcuts.add_favorite.as_ref() {
        add_favorite_binding_to_hotkey(binding)?;
    }
    for key in shortcuts.paste_queue.values() {
        queue_key(key)?;
    }
    let mut registered = HashMap::new();
    let bindings = configured_bindings(shortcuts);

    for (name, binding) in bindings {
        let Some(binding) = binding else {
            continue;
        };
        let hotkey = binding_to_hotkey(binding)?;
        if let Some(previous) = registered.insert(hotkey.id(), name) {
            return Err(format!("快捷键与“{previous}”重复"));
        }
    }
    if shortcuts.quick_paste_1_to_9.enabled {
        for index in 0..9 {
            let binding = shortcuts.quick_paste_1_to_9.binding(index);
            let hotkey = binding_to_hotkey(&binding)?;
            if let Some(previous) = registered.insert(hotkey.id(), "按序号粘贴 1~9") {
                return Err(format!("快捷键与“{previous}”重复"));
            }
        }
    }
    Ok(())
}

pub(crate) fn reset_toggle_main_window_shortcut(cx: &mut App) -> Result<(), String> {
    set_toggle_main_window_shortcut(default_toggle_main_window_shortcut(), cx)
}

pub(crate) fn reset_open_settings_shortcut(cx: &mut App) -> Result<(), String> {
    set_open_settings_shortcut(None, cx)
}

pub(crate) fn reset_toggle_clipboard_monitor_shortcut(cx: &mut App) -> Result<(), String> {
    set_toggle_clipboard_monitor_shortcut(None, cx)
}

pub(crate) fn reset_toggle_formatted_paste_shortcut(cx: &mut App) -> Result<(), String> {
    set_toggle_formatted_paste_shortcut(None, cx)
}

pub(crate) fn reset_upload_latest_shortcut(cx: &mut App) -> Result<(), String> {
    set_upload_latest_shortcut(None, cx)
}

pub(crate) fn reset_pull_latest_shortcut(cx: &mut App) -> Result<(), String> {
    set_pull_latest_shortcut(None, cx)
}

pub(crate) fn reset_plain_text_paste_shortcut(cx: &mut App) -> Result<(), String> {
    set_plain_text_paste_shortcut(None, cx)
}

pub(crate) fn reset_quick_paste_shortcut(cx: &mut App) -> Result<(), String> {
    set_quick_paste_shortcut(None, cx)
}

pub(crate) fn reset_add_favorite_shortcut(cx: &mut App) -> Result<(), String> {
    set_add_favorite_shortcut(None, cx)
}

pub(crate) fn reset_session_shortcut_binding(
    id: SessionShortcutId,
    cx: &mut App,
) -> Result<(), String> {
    let binding = ShortcutsConfig::default().session(id).binding.clone();
    set_session_shortcut_binding(id, binding, cx)
}

pub(crate) fn reset_shortcuts(cx: &mut App) -> Result<(), String> {
    crate::windows::quick_paste::QuickPasteWindowService::cancel(cx);
    if let Err(error) = cancel_toggle_main_window_recording(cx) {
        tracing::warn!(%error, "重置快捷键前恢复当前快捷键失败");
    }
    crate::config_runtime::reset_shortcuts_config(cx).map_err(|error| error.to_string())?;
    synchronize_shortcuts(cx)?;
    cx.refresh_windows();
    Ok(())
}

pub(crate) fn begin_toggle_main_window_recording(cx: &mut App) -> Result<(), String> {
    crate::windows::quick_paste::QuickPasteWindowService::cancel(cx);
    let result = cx.update_global::<HotkeyRuntime, _>(|runtime, _| runtime.suspend());
    if result.is_ok() {
        cx.refresh_windows();
    }
    result
}

pub(crate) fn cancel_toggle_main_window_recording(cx: &mut App) -> Result<(), String> {
    let result = synchronize_shortcuts(cx);
    if result.is_ok() {
        cx.refresh_windows();
    }
    result
}

pub(crate) fn reject_shortcut_recording(global_shortcut: bool, cx: &mut App) {
    if let Err(error) = cancel_toggle_main_window_recording(cx) {
        tracing::warn!(%error, "拒绝新快捷键后恢复原快捷键失败");
    }
    if global_shortcut {
        cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
            runtime.status = RegistrationStatus::Failed
        });
    }
    cx.refresh_windows();
}

pub(crate) fn reject_open_settings_recording(cx: &mut App) {
    if let Err(error) = cancel_toggle_main_window_recording(cx) {
        tracing::warn!(%error, "拒绝新快捷键后恢复原快捷键失败");
    }
    cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
        runtime.settings_status = RegistrationStatus::Failed
    });
    cx.refresh_windows();
}

pub(crate) fn reject_toggle_clipboard_monitor_recording(cx: &mut App) {
    if let Err(error) = cancel_toggle_main_window_recording(cx) {
        tracing::warn!(%error, "拒绝新快捷键后恢复原快捷键失败");
    }
    cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
        runtime.clipboard_monitor_status = RegistrationStatus::Failed
    });
    cx.refresh_windows();
}

pub(crate) fn reject_toggle_formatted_paste_recording(cx: &mut App) {
    if let Err(error) = cancel_toggle_main_window_recording(cx) {
        tracing::warn!(%error, "拒绝新快捷键后恢复原快捷键失败");
    }
    cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
        runtime.formatted_paste_status = RegistrationStatus::Failed
    });
    cx.refresh_windows();
}

pub(crate) fn reject_upload_latest_recording(cx: &mut App) {
    if let Err(error) = cancel_toggle_main_window_recording(cx) {
        tracing::warn!(%error, "拒绝新快捷键后恢复原快捷键失败");
    }
    cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
        runtime.upload_latest_status = RegistrationStatus::Failed
    });
    cx.refresh_windows();
}

pub(crate) fn reject_pull_latest_recording(cx: &mut App) {
    if let Err(error) = cancel_toggle_main_window_recording(cx) {
        tracing::warn!(%error, "拒绝新快捷键后恢复原快捷键失败");
    }
    cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
        runtime.pull_latest_status = RegistrationStatus::Failed
    });
    cx.refresh_windows();
}

pub(crate) fn reject_plain_text_paste_recording(cx: &mut App) {
    if let Err(error) = cancel_toggle_main_window_recording(cx) {
        tracing::warn!(%error, "拒绝新快捷键后恢复原快捷键失败");
    }
    cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
        runtime.plain_text_paste_status = RegistrationStatus::Failed
    });
    cx.refresh_windows();
}

pub(crate) fn reject_add_favorite_recording(cx: &mut App) {
    if let Err(error) = cancel_toggle_main_window_recording(cx) {
        tracing::warn!(%error, "拒绝新快捷键后恢复原快捷键失败");
    }
    cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
        runtime.add_favorite_status = RegistrationStatus::Failed
    });
    cx.refresh_windows();
}

pub(crate) fn reject_quick_paste_recording(cx: &mut App) {
    if let Err(error) = cancel_toggle_main_window_recording(cx) {
        tracing::warn!(%error, "拒绝新快捷键后恢复原快捷键失败");
    }
    cx.update_global::<HotkeyRuntime, _>(|runtime, _| {
        runtime.quick_paste_status = RegistrationStatus::Failed
    });
    cx.refresh_windows();
}

pub(crate) fn default_toggle_main_window_shortcut() -> Option<ShortcutBinding> {
    Some(ShortcutBinding::toggle_main_window_default())
}

pub(crate) fn is_win_v_binding(binding: &ShortcutBinding) -> bool {
    !binding.control
        && !binding.alt
        && !binding.shift
        && binding.platform
        && binding.key.eq_ignore_ascii_case("v")
}

pub(crate) fn binding_to_keystroke(binding: &ShortcutBinding) -> Keystroke {
    Keystroke {
        modifiers: Modifiers {
            control: binding.control,
            alt: binding.alt,
            shift: binding.shift,
            platform: binding.platform,
            function: false,
        },
        key: binding.key.clone(),
        key_char: None,
    }
}

pub(crate) fn format_shortcut_binding(binding: &ShortcutBinding) -> String {
    Kbd::format(&binding_to_keystroke(binding))
}

pub(crate) fn shortcut_binding_from_keystroke(
    keystroke: &Keystroke,
) -> Result<ShortcutBinding, String> {
    if keystroke.modifiers.function {
        return Err("快捷键不支持 Fn 修饰键".to_owned());
    }
    if is_modifier_key(&keystroke.key) {
        return Err("请至少选择一个非修饰键".to_owned());
    }

    let (key, shift) = recorded_key(&keystroke.key, keystroke.modifiers.shift);
    Ok(ShortcutBinding {
        control: keystroke.modifiers.control,
        alt: keystroke.modifiers.alt,
        shift,
        platform: keystroke.modifiers.platform,
        key,
    })
}

fn add_favorite_binding_to_hotkey(binding: &ShortcutBinding) -> Result<HotKey, String> {
    let hotkey = binding_to_hotkey(binding)?;
    if hotkey.mods == HotkeyModifiers::CONTROL && hotkey.key == Code::Insert {
        return Err("快捷收藏不能使用 Ctrl+Insert：该组合键用于复制当前选区".to_owned());
    }
    Ok(hotkey)
}

fn binding_to_hotkey(binding: &ShortcutBinding) -> Result<HotKey, String> {
    if binding.key.trim().is_empty() {
        return Err("快捷键缺少主按键".to_owned());
    }

    let mut parts = Vec::with_capacity(5);
    if binding.control {
        parts.push("control".to_owned());
    }
    if binding.alt {
        parts.push("alt".to_owned());
    }
    if binding.shift {
        parts.push("shift".to_owned());
    }
    if binding.platform {
        parts.push("super".to_owned());
    }
    parts.push(global_key_token(&binding.key));
    parts.join("+").parse::<HotKey>().map_err(|error| {
        format!(
            "不支持的快捷键 {}：{error}",
            format_shortcut_binding(binding)
        )
    })
}

fn recorded_key(key: &str, shift: bool) -> (String, bool) {
    let base_key = match key {
        "!" => Some("1"),
        "@" => Some("2"),
        "#" => Some("3"),
        "$" => Some("4"),
        "%" => Some("5"),
        "^" => Some("6"),
        "&" => Some("7"),
        "*" => Some("8"),
        "(" => Some("9"),
        ")" => Some("0"),
        "_" => Some("-"),
        "+" => Some("="),
        "{" => Some("["),
        "}" => Some("]"),
        "|" => Some("\\"),
        ":" => Some(";"),
        "\"" => Some("'"),
        "<" => Some(","),
        ">" => Some("."),
        "?" => Some("/"),
        "~" => Some("`"),
        _ => None,
    };

    match base_key {
        Some(key) => (key.to_owned(), true),
        None => (key.to_ascii_lowercase(), shift),
    }
}

fn global_key_token(key: &str) -> String {
    match key.to_ascii_lowercase().as_str() {
        "up" | "arrowup" => "ArrowUp".to_owned(),
        "down" | "arrowdown" => "ArrowDown".to_owned(),
        "left" | "arrowleft" => "ArrowLeft".to_owned(),
        "right" | "arrowright" => "ArrowRight".to_owned(),
        "-" => "Minus".to_owned(),
        "=" => "Equal".to_owned(),
        "[" => "BracketLeft".to_owned(),
        "]" => "BracketRight".to_owned(),
        "\\" => "Backslash".to_owned(),
        "`" => "Backquote".to_owned(),
        "," => "Comma".to_owned(),
        "." => "Period".to_owned(),
        "'" => "Quote".to_owned(),
        ";" => "Semicolon".to_owned(),
        "/" => "Slash".to_owned(),
        value if value.len() == 1 && value.as_bytes()[0].is_ascii_alphabetic() => {
            format!("Key{}", value.to_ascii_uppercase())
        }
        value if value.len() == 1 && value.as_bytes()[0].is_ascii_digit() => {
            format!("Digit{value}")
        }
        value => value.to_owned(),
    }
}

pub(crate) fn is_modifier_key(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "control" | "ctrl" | "alt" | "shift" | "super" | "cmd" | "command" | "win" | "meta" | "fn"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ShortcutsConfig;

    fn runtime_for_test(manager: Option<GlobalHotKeyManager>) -> HotkeyRuntime {
        HotkeyRuntime {
            #[cfg(target_os = "windows")]
            middle_mouse: middle_mouse::runtime_without_subscription(),
            manager,
            main_hotkey: None,
            #[cfg(target_os = "windows")]
            alt_menu_guard: None,
            settings_hotkey: None,
            page_hotkeys: HashMap::new(),
            page_statuses: HashMap::new(),
            clipboard_monitor_hotkey: None,
            formatted_paste_hotkey: None,
            upload_latest_hotkey: None,
            pull_latest_hotkey: None,
            plain_text_paste_hotkey: None,
            quick_paste_hotkey: None,
            add_favorite_hotkey: None,
            queue_keys: HashMap::new(),
            queue_status: HashMap::new(),
            queue_progress: (0, 0, false),
            active_index_config: None,
            quick_paste_index_hotkeys: HashMap::new(),
            failed_quick_paste_index_hotkeys: HashMap::new(),
            quick_paste_navigation_hotkeys: HashMap::new(),
            ime_composing_window: None,
            space_preview_requested: false,
            space_preview_pressed: false,
            session_hotkeys: HashMap::new(),
            failed_session_hotkeys: HashMap::new(),
            last_session_dispatch: HashMap::new(),
            pressed_session_hotkeys: HashMap::new(),
            pressed_plain_text_paste: None,
            pressed_quick_paste: None,
            pressed_quick_paste_trigger: None,
            pressed_quick_paste_navigation: HashMap::new(),
            suspended_main_status: None,
            suspended_settings_status: None,
            suspended_clipboard_monitor_status: None,
            suspended_formatted_paste_status: None,
            suspended_upload_latest_status: None,
            suspended_pull_latest_status: None,
            suspended_plain_text_paste_status: None,
            suspended_quick_paste_status: None,
            suspended_add_favorite_status: None,
            suspended_quick_paste_index_status: None,
            suspended_session_statuses: HashMap::new(),
            suspended: false,
            global_enabled: true,
            status: RegistrationStatus::Disabled,
            settings_status: RegistrationStatus::Disabled,
            clipboard_monitor_status: RegistrationStatus::Disabled,
            formatted_paste_status: RegistrationStatus::Disabled,
            upload_latest_status: RegistrationStatus::Disabled,
            pull_latest_status: RegistrationStatus::Disabled,
            plain_text_paste_status: RegistrationStatus::Disabled,
            quick_paste_status: RegistrationStatus::Disabled,
            add_favorite_status: RegistrationStatus::Disabled,
            quick_paste_index_status: RegistrationStatus::Disabled,
            active_commands: Arc::new(RwLock::new(HashMap::new())),
            next_generation: 0,
            next_press_generation: 0,
        }
    }

    fn ctrl_binding(key: &str) -> ShortcutBinding {
        ShortcutBinding {
            control: true,
            alt: false,
            shift: false,
            platform: false,
            key: key.to_owned(),
        }
    }

    #[test]
    fn held_space_preview_survives_row_gap() {
        let mut runtime = runtime_for_test(None);
        let key = HotKey::new(None, Code::Space);
        runtime.set_active_command(key, HotkeyCommand::SpacePreview);
        runtime.space_preview_requested = true;
        runtime.space_preview_pressed = true;
        let original = runtime.active_command(key.id()).unwrap();
        runtime.sync_space_preview(false).unwrap();
        assert!(!runtime.space_preview_requested);
        runtime.sync_space_preview(true).unwrap();
        assert!(runtime.space_preview_requested);
        assert_eq!(runtime.active_command(key.id()), Some(original));
    }

    #[test]
    fn quick_paste_hold_mode_rearms_after_trigger_release() {
        let mut runtime = runtime_for_test(None);
        let active = ActiveHotkey {
            command: HotkeyCommand::QuickPaste,
            generation: 1,
        };
        let pressed = HotkeyEvent {
            id: 1,
            active,
            state: HotKeyState::Pressed,
        };
        let released = HotkeyEvent {
            state: HotKeyState::Released,
            ..pressed
        };

        assert!(runtime.mark_quick_paste_pressed(pressed));
        let first_press = runtime
            .begin_quick_paste_trigger_press(pressed, true)
            .expect("首次按下应启动长按计时");
        assert!(!runtime.mark_quick_paste_trigger_released(released));

        assert!(!runtime.mark_quick_paste_pressed(pressed));
        let second_press = runtime
            .begin_quick_paste_trigger_press(pressed, false)
            .expect("窗口会话中再次按下应重新启动长按计时");
        assert_ne!(first_press, second_press);
        assert!(runtime.mark_quick_paste_trigger_released(released));

        let held_press = runtime
            .begin_quick_paste_trigger_press(pressed, false)
            .expect("下一次按下仍应可用");
        assert!(runtime.mark_quick_paste_trigger_navigated(pressed, held_press));
        assert!(!runtime.mark_quick_paste_trigger_released(released));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn page_shortcuts_register_independently_and_resume_after_recording() {
        let binding = ShortcutBinding {
            alt: true,
            shift: true,
            ..ctrl_binding("F18")
        };
        let mut shortcuts = ShortcutsConfig {
            toggle_main_window: None,
            paste_queue: Default::default(),
            open_symbols: Some(binding.clone()),
            open_gallery: Some(binding.clone()),
            ..Default::default()
        };
        assert!(validate_shortcuts_config(&shortcuts).is_err());
        shortcuts.open_gallery.as_mut().unwrap().key = "F19".to_owned();
        validate_shortcuts_config(&shortcuts).unwrap();

        let mut runtime = runtime_for_test(Some(GlobalHotKeyManager::new().unwrap()));
        runtime.register_all(&shortcuts, false, false).unwrap();
        let symbols = binding_to_hotkey(&binding).unwrap().id();
        let gallery = binding_to_hotkey(shortcuts.open_gallery.as_ref().unwrap())
            .unwrap()
            .id();
        assert_eq!(
            runtime.active_command(symbols).unwrap().command,
            HotkeyCommand::OpenPage(MainWindowPage::Symbols)
        );
        runtime.suspend().unwrap();
        assert!(runtime.active_command(symbols).is_none());
        assert!(runtime.active_command(gallery).is_none());
        shortcuts.open_symbols = None;
        runtime.resume(&shortcuts, false, false).unwrap();
        assert!(runtime.active_command(symbols).is_none());
        assert_eq!(
            runtime.active_command(gallery).unwrap().command,
            HotkeyCommand::OpenPage(MainWindowPage::Gallery)
        );
        runtime.unregister_all().unwrap();
    }

    #[test]
    fn add_favorite_config_should_reject_simulated_copy_shortcut() {
        for key in ["insert", "Insert"] {
            let shortcuts = ShortcutsConfig {
                add_favorite: Some(ctrl_binding(key)),
                ..Default::default()
            };

            let error =
                validate_shortcuts_config(&shortcuts).expect_err("快捷收藏不能占用系统复制快捷键");

            assert!(error.contains("Ctrl+Insert"), "{key}: {error}");
        }
    }

    #[test]
    fn add_favorite_config_should_allow_ctrl_c_and_modified_insert() {
        assert!(validate_shortcuts_config(&ShortcutsConfig::default()).is_ok());

        for key in ["c", "C", "KeyC"] {
            validate_shortcuts_config(&ShortcutsConfig {
                add_favorite: Some(ctrl_binding(key)),
                ..Default::default()
            })
            .expect("Ctrl+C 不再用于模拟复制，应允许用户绑定");
        }
        for key in ["insert", "Insert"] {
            for (alt, shift, platform) in [
                (true, false, false),
                (false, true, false),
                (false, false, true),
            ] {
                let shortcuts = ShortcutsConfig {
                    add_favorite: Some(ShortcutBinding {
                        alt,
                        shift,
                        platform,
                        ..ctrl_binding(key)
                    }),
                    ..Default::default()
                };

                validate_shortcuts_config(&shortcuts)
                    .expect("带额外修饰键的 Ctrl+Insert 不应被保留键规则拦截");
            }
        }
    }

    #[test]
    fn add_favorite_runtime_should_reject_simulated_copy_before_registration() {
        for key in ["insert", "Insert"] {
            let mut runtime = runtime_for_test(None);
            let binding = ctrl_binding(key);

            let error = runtime
                .apply_add_favorite(Some(&binding))
                .expect_err("配置中的 Ctrl+Insert 必须在注册前被拒绝");

            assert!(error.contains("Ctrl+Insert"), "{key}: {error}");
            assert_eq!(runtime.add_favorite_status, RegistrationStatus::Failed);
            assert_eq!(runtime.add_favorite_hotkey, None);
            assert!(runtime.active_commands.read().unwrap().is_empty());
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn add_favorite_registration_failure_removes_old_dispatch() {
        let modifiers = HotkeyModifiers::CONTROL | HotkeyModifiers::ALT | HotkeyModifiers::SHIFT;
        let occupied = HotKey::new(Some(modifiers), Code::F24);
        let previous = HotKey::new(Some(modifiers), Code::F23);
        let binding = ShortcutBinding {
            alt: true,
            shift: true,
            ..ctrl_binding("F24")
        };
        let previous_binding = ShortcutBinding {
            key: "F23".to_owned(),
            ..binding.clone()
        };
        // Managers own native windows; their same-thread Drop releases registrations,
        // including when a failing assertion unwinds this test.
        let blocker = GlobalHotKeyManager::new().expect("应创建预占快捷键的系统管理器");
        blocker.register(occupied).expect("应预占测试快捷键");

        for replacing in [false, true] {
            let manager = GlobalHotKeyManager::new().expect("应创建被测系统管理器");
            let mut runtime = runtime_for_test(Some(manager));
            if replacing {
                runtime
                    .apply_add_favorite(Some(&previous_binding))
                    .expect("旧快捷键应注册成功");
                assert_eq!(
                    runtime.active_commands.read().unwrap()[&previous.id()].command,
                    HotkeyCommand::AddFavorite
                );
            }

            let error = runtime
                .apply_add_favorite(Some(&binding))
                .expect_err("系统应拒绝被另一管理器占用的快捷键");

            assert!(error.contains("系统拒绝注册快捷键"), "{error}");
            assert_eq!(runtime.add_favorite_status, RegistrationStatus::Failed);
            assert_eq!(runtime.add_favorite_hotkey, None);
            assert!(runtime.active_commands.read().unwrap().is_empty());
            if replacing {
                blocker
                    .register(previous)
                    .expect("失败替换后旧快捷键应已从系统注销");
                blocker
                    .unregister(previous)
                    .expect("应释放已核实的旧快捷键");
            }
        }
    }

    #[test]
    fn add_favorite_reports_validation_and_manager_failures() {
        let mut runtime = runtime_for_test(None);
        for key in ["", "F24"] {
            let error = runtime
                .apply_add_favorite(Some(&ctrl_binding(key)))
                .expect_err("无效快捷键和管理器不可用必须报告失败");
            assert!(error.contains(if key.is_empty() {
                "缺少主按键"
            } else {
                "管理器不可用"
            }));
            assert_eq!(runtime.add_favorite_status, RegistrationStatus::Failed);
            assert_eq!(runtime.add_favorite_hotkey, None);
            assert!(runtime.active_commands.read().unwrap().is_empty());
        }
        runtime
            .apply_add_favorite(None)
            .expect("清空未注册的快捷键不需要系统管理器");
        assert_eq!(runtime.add_favorite_status, RegistrationStatus::Disabled);
        assert_eq!(runtime.add_favorite_hotkey, None);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn alt_menu_guard_is_shared_by_active_hotkeys() {
        let mut runtime = runtime_for_test(Some(GlobalHotKeyManager::new().unwrap()));
        let binding = ShortcutBinding {
            alt: true,
            control: false,
            ..ctrl_binding("F20")
        };
        runtime.apply_plain_text_paste(Some(&binding)).unwrap();
        assert!(runtime.alt_menu_guard.is_some());
        runtime
            .apply_main(Some(&ShortcutBinding {
                shift: true,
                ..binding.clone()
            }))
            .unwrap();
        runtime.apply_plain_text_paste(None).unwrap();
        assert!(runtime.alt_menu_guard.is_some());
        runtime.apply_main(Some(&ctrl_binding("F20"))).unwrap();
        assert!(runtime.alt_menu_guard.is_none());
        runtime.apply_plain_text_paste(Some(&binding)).unwrap();
        runtime.suspend().unwrap();
        assert!(runtime.alt_menu_guard.is_none());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn add_favorite_preserves_unchanged_registration_and_releases_cleared_binding() {
        let binding = ShortcutBinding {
            alt: true,
            shift: true,
            ..ctrl_binding("F22")
        };
        let hotkey = binding_to_hotkey(&binding).unwrap();
        let verifier = GlobalHotKeyManager::new().unwrap();
        let mut runtime = runtime_for_test(Some(GlobalHotKeyManager::new().unwrap()));
        runtime
            .apply_add_favorite(Some(&binding))
            .expect("快捷键应注册成功");
        let active = runtime.active_commands.read().unwrap()[&hotkey.id()];
        assert_eq!(active.command, HotkeyCommand::AddFavorite);
        assert_eq!(runtime.add_favorite_hotkey, Some(hotkey));
        assert_eq!(runtime.add_favorite_status, RegistrationStatus::Registered);

        runtime
            .apply_add_favorite(Some(&binding))
            .expect("相同快捷键应保留现有注册");
        assert_eq!(
            runtime.active_commands.read().unwrap()[&hotkey.id()],
            active
        );

        runtime.apply_add_favorite(None).expect("快捷键应清除成功");
        assert_eq!(runtime.add_favorite_hotkey, None);
        assert_eq!(runtime.add_favorite_status, RegistrationStatus::Disabled);
        assert!(runtime.active_commands.read().unwrap().is_empty());
        verifier
            .register(hotkey)
            .expect("清除后的系统快捷键应可被重新注册");
        verifier.unregister(hotkey).unwrap();
    }

    #[test]
    fn recorded_shortcut_should_convert_to_binding() {
        let keystroke = Keystroke::parse("ctrl-shift-a").expect("应解析测试按键");
        let binding = shortcut_binding_from_keystroke(&keystroke).expect("应转换录制按键");

        assert_eq!(format_shortcut_binding(&binding), "Ctrl+Shift+A");
        assert!(binding_to_hotkey(&binding).is_ok());
    }

    #[test]
    fn modifier_only_shortcut_should_be_rejected() {
        let keystroke = Keystroke {
            modifiers: Modifiers::default(),
            key: "control".to_owned(),
            key_char: None,
        };

        assert!(shortcut_binding_from_keystroke(&keystroke).is_err());
    }

    #[test]
    fn shifted_symbols_should_keep_their_base_key() {
        let keystroke = Keystroke {
            modifiers: Modifiers::default(),
            key: "!".to_owned(),
            key_char: Some("!".to_owned()),
        };

        let binding = shortcut_binding_from_keystroke(&keystroke).expect("应转换移位符号");
        assert_eq!(binding.key, "1");
        assert!(binding.shift);
    }

    #[test]
    fn default_shortcut_config_should_use_ctrl_shift_x() {
        assert_eq!(
            ShortcutsConfig::default().toggle_main_window,
            Some(ShortcutBinding::toggle_main_window_default())
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn quick_paste_scope_releases_system_hotkeys() {
        let mut config: QuickPasteShortcutConfig = serde_json::from_str(
            r#"{"enabled":true,"modifier":"alt-shift","includePinned":false}"#,
        )
        .unwrap();
        assert_eq!(config.scope, QuickPasteShortcutScope::Global);
        assert!(!config.include_pinned);
        let key = binding_to_hotkey(&config.binding(0)).unwrap();
        let verifier = GlobalHotKeyManager::new().unwrap();
        let mut runtime = runtime_for_test(Some(GlobalHotKeyManager::new().unwrap()));
        let mut shortcuts = ShortcutsConfig::default();
        for id in SessionShortcutId::ALL {
            shortcuts.session_mut(id).binding = None;
        }
        for (scope, visible, inside, active) in [
            (QuickPasteShortcutScope::Global, false, false, true),
            (QuickPasteShortcutScope::WindowVisible, false, false, false),
            (QuickPasteShortcutScope::WindowVisible, true, false, true),
            (QuickPasteShortcutScope::PointerInside, true, false, false),
            (QuickPasteShortcutScope::PointerInside, true, true, true),
            (QuickPasteShortcutScope::PointerInside, false, false, false),
        ] {
            config.scope = scope;
            shortcuts.quick_paste_1_to_9 = config;
            runtime.sync_session(&shortcuts, visible, inside).unwrap();
            assert_eq!(runtime.active_command(key.id()).is_some(), active);
            if active {
                assert!(verifier.register(key).is_err());
            } else {
                assert_eq!(
                    runtime.quick_paste_index_status,
                    RegistrationStatus::Inactive
                );
                verifier.register(key).expect("未生效时应释放系统热键");
                verifier.unregister(key).unwrap();
            }
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn ime_composition_releases_and_restores_session_hotkeys() {
        let binding = ShortcutBinding {
            alt: true,
            shift: true,
            ..ctrl_binding("F21")
        };
        let hotkey = binding_to_hotkey(&binding).unwrap();
        let mut shortcuts = ShortcutsConfig::default();
        for id in SessionShortcutId::ALL {
            shortcuts.session_mut(id).binding = None;
        }
        shortcuts.select_next_item.binding = Some(binding);
        let verifier = GlobalHotKeyManager::new().unwrap();
        let mut runtime = runtime_for_test(Some(GlobalHotKeyManager::new().unwrap()));
        runtime.sync_session(&shortcuts, true, true).unwrap();
        let active = runtime.active_command(hotkey.id()).unwrap();
        let event = HotkeyEvent {
            id: hotkey.id(),
            active,
            state: HotKeyState::Pressed,
        };
        let press = runtime.mark_session_hotkey_pressed(event).unwrap();

        runtime.ime_composing_window = Some(1);
        runtime.sync_session(&shortcuts, true, true).unwrap();
        assert!(runtime.session_hotkeys.is_empty());
        assert!(runtime.active_command(hotkey.id()).is_none());
        assert!(!runtime.is_session_hotkey_pressed(event, press));
        verifier.register(hotkey).expect("组字期间应释放系统热键");
        verifier.unregister(hotkey).unwrap();
        runtime.sync_session(&shortcuts, true, true).unwrap();
        assert!(runtime.session_hotkeys.is_empty());

        runtime.ime_composing_window = None;
        runtime.sync_session(&shortcuts, true, true).unwrap();
        let restored = runtime.active_command(hotkey.id()).unwrap();
        assert_eq!(restored.command, active.command);
        assert_ne!(restored.generation, active.generation);
        assert!(
            verifier.register(hotkey).is_err(),
            "组字结束后应恢复系统热键"
        );
        runtime.sync_session(&shortcuts, false, false).unwrap();
    }

    #[test]
    fn default_session_shortcuts_should_be_valid_and_unique() {
        let shortcuts = ShortcutsConfig::default();
        let mut registered_ids = Vec::new();
        let main_hotkey = binding_to_hotkey(
            shortcuts
                .toggle_main_window
                .as_ref()
                .expect("应配置全局快捷键"),
        )
        .expect("全局快捷键应有效");
        registered_ids.push(main_hotkey.id());

        for id in SessionShortcutId::ALL {
            let shortcut = shortcuts.session(id);
            assert!(!shortcut.only_in_window);
            // 拆词默认不绑定，由用户按需设置。
            let Some(binding) = shortcut.binding.as_ref() else {
                assert_eq!(id, SessionShortcutId::SplitWords, "默认窗口快捷键应有绑定");
                continue;
            };
            let hotkey = binding_to_hotkey(binding).expect("默认窗口快捷键应有效");
            assert!(!registered_ids.contains(&hotkey.id()), "默认快捷键不能重复");
            registered_ids.push(hotkey.id());
        }
    }

    #[test]
    fn navigation_shortcuts_should_be_throttled_for_50_milliseconds() {
        let now = Instant::now();
        for id in [
            SessionShortcutId::SelectPreviousItem,
            SessionShortcutId::SelectNextItem,
            SessionShortcutId::PreviousTab,
            SessionShortcutId::NextTab,
        ] {
            assert!(session_shortcut_is_throttled(
                id,
                Some(now),
                now + Duration::from_millis(49)
            ));
            assert!(!session_shortcut_is_throttled(
                id,
                Some(now),
                now + Duration::from_millis(50)
            ));
        }
    }

    #[test]
    fn non_navigation_shortcuts_should_not_be_throttled() {
        assert!(!session_shortcut_is_throttled(
            SessionShortcutId::ExecutePaste,
            Some(Instant::now()),
            Instant::now()
        ));
    }
}
