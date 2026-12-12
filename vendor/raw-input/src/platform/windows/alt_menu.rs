use std::{
    cell::OnceCell,
    io,
    mem::size_of,
    sync::{
        Arc,
        atomic::{AtomicU16, Ordering},
        mpsc,
    },
    thread,
};

use windows::Win32::{
    Foundation::{LPARAM, LRESULT, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, HOT_KEY_MODIFIERS, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
            KEYEVENTF_KEYUP, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, SendInput, VIRTUAL_KEY,
            VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
        },
        WindowsAndMessaging::{
            CallNextHookEx, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, MSG, PM_NOREMOVE,
            PeekMessageW, PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx,
            WH_KEYBOARD_LL, WM_KEYDOWN, WM_QUIT, WM_SYSKEYDOWN,
        },
    },
};

use super::SIMULATED_KEYBOARD_EXTRA_INFO;

// 每个虚拟键用 16 位记录四个修饰键的组合，避免钩子线程等待注册线程的锁。
type Hotkeys = Arc<[AtomicU16; 256]>;
thread_local! {
    static HOTKEYS: OnceCell<Hotkeys> = const { OnceCell::new() };
}

/// 让前台窗口能区分已注册的 Alt 热键与单按 Alt。释放时移除钩子。
pub struct AltMenuGuard {
    hotkeys: Hotkeys,
    thread_id: u32,
    thread: Option<thread::JoinHandle<()>>,
}

impl AltMenuGuard {
    pub fn install() -> io::Result<Self> {
        let hotkeys = Arc::new([const { AtomicU16::new(0) }; 256]);
        let hook_hotkeys = hotkeys.clone();
        let (ready, receiver) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("raw-input-alt-menu".into())
            .spawn(move || {
                let _ = HOTKEYS.with(|keys| keys.set(hook_hotkeys));
                let mut msg = MSG::default();
                // SAFETY: 先创建消息队列；低级钩子只在当前线程的消息循环中回调。
                unsafe {
                    let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                    let hook = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), None, 0)
                    {
                        Ok(hook) => hook,
                        Err(error) => {
                            let _ = ready.send(Err(io::Error::other(error)));
                            return;
                        }
                    };
                    if ready.send(Ok(GetCurrentThreadId())).is_ok() {
                        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {}
                    }
                    let _ = UnhookWindowsHookEx(hook);
                }
            })?;
        let thread_id = receiver.recv().map_err(io::Error::other)??;
        Ok(Self {
            hotkeys,
            thread_id,
            thread: Some(thread),
        })
    }

    pub fn set_hotkey(&mut self, vk: u32, modifiers: HOT_KEY_MODIFIERS, registered: bool) {
        let Some(keys) = self.hotkeys.get(vk as usize) else {
            return;
        };
        let bit = 1u16 << (modifiers.0 & 0xF);
        if registered {
            keys.fetch_or(bit, Ordering::Relaxed);
        } else {
            keys.fetch_and(!bit, Ordering::Relaxed);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.hotkeys
            .iter()
            .all(|keys| keys.load(Ordering::Relaxed) == 0)
    }
}

impl Drop for AltMenuGuard {
    fn drop(&mut self) {
        // SAFETY: 安装成功后线程消息队列已经就绪。
        if unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) }.is_ok() {
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

unsafe extern "system" fn keyboard_hook(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && matches!(message.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN) {
        // SAFETY: HC_ACTION 的 lParam 指向回调期间有效的 KBDLLHOOKSTRUCT。
        let event = unsafe { &*(data.0 as *const KBDLLHOOKSTRUCT) };
        let vk = event.vkCode;
        let registered = HOTKEYS.with(|keys| {
            keys.get()
                .and_then(|keys| keys.get(vk as usize))
                .map_or(0, |keys| keys.load(Ordering::Relaxed))
        });
        if registered != 0
            && event.dwExtraInfo != SIMULATED_KEYBOARD_EXTRA_INFO as usize
            && registered & (1 << current_modifiers().0) != 0
            // 与 RegisterHotKey 的 MOD_NOREPEAT 一致，长按时只处理首次按下。
            && unsafe { GetAsyncKeyState(vk as i32) } >= 0
        {
            // RegisterHotKey 会消耗主键按下。趁 Alt 仍按住时补一对未分配的虚拟键，
            // 打断单按 Alt 的菜单判定，同时让真实按键照常送达系统。
            let inputs = menu_mask_inputs();
            // SAFETY: 两个 INPUT 在调用期间有效，按下与松开一次提交。
            unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
        }
    }
    // SAFETY: 原样传递当前钩子参数。
    unsafe { CallNextHookEx(None, code, message, data) }
}

fn current_modifiers() -> HOT_KEY_MODIFIERS {
    // SAFETY: 只查询主键按下前已生效的修饰键，兼容 Ctrl+Alt 的 WM_KEYDOWN。
    let down = |key: VIRTUAL_KEY| unsafe { GetAsyncKeyState(key.0 as i32) < 0 };
    let mut modifiers = HOT_KEY_MODIFIERS(0);
    if down(VK_MENU) {
        modifiers |= MOD_ALT;
    }
    if down(VK_CONTROL) {
        modifiers |= MOD_CONTROL;
    }
    if down(VK_SHIFT) {
        modifiers |= MOD_SHIFT;
    }
    if down(VK_LWIN) || down(VK_RWIN) {
        modifiers |= MOD_WIN;
    }
    modifiers
}

pub(super) fn menu_mask_inputs() -> [INPUT; 2] {
    [Default::default(), KEYEVENTF_KEYUP].map(|flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0xE8),
                dwFlags: flags,
                dwExtraInfo: SIMULATED_KEYBOARD_EXTRA_INFO as usize,
                ..Default::default()
            },
        },
    })
}
