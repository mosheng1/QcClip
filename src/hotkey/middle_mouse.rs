use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::App;
use raw_input::{Event, Key, Listen, MouseButton, SubscriptionHandle};

use super::double_tap::DoubleTap;
use crate::config::{DoubleTapShortcutConfig, MiddleMouseShortcutConfig};

pub(super) struct MiddleMouseRuntime {
    state: Arc<Mutex<HoldState>>,
    subscription: Option<SubscriptionHandle>,
}

impl MiddleMouseRuntime {
    pub(super) fn install(
        config: MiddleMouseShortcutConfig,
        double_tap: DoubleTapShortcutConfig,
        cx: &mut App,
    ) -> Self {
        let state = Arc::new(Mutex::new(HoldState {
            double_tap,
            ..HoldState::new(config)
        }));
        let (tap_sender, tap_receiver) = async_channel::unbounded();
        let tap_state = state.clone();
        cx.spawn(async move |cx| {
            while let Ok(generation) = tap_receiver.recv().await {
                cx.update(|cx| {
                    let current = tap_state
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .tap_generation;
                    if current == generation {
                        crate::windows::main::toggle_main_window(cx);
                    }
                });
            }
        })
        .detach();
        let (sender, receiver) = async_channel::unbounded();
        let state_for_input = state.clone();
        let subscription = Listen::subscribe(move |event| {
            let mut state = state_for_input
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if matches!(
                event,
                Event::MouseDown {
                    button: MouseButton::Middle
                }
            ) {
                state.refresh_modifiers(crate::platform::input::modifier_is_physically_pressed);
            }
            let now = Instant::now();
            if state.handle_tap(event, now) {
                let _ = tap_sender.try_send(state.tap_generation);
            }
            if let Some(press) = state.handle_event(event, now) {
                let _ = sender.try_send(press);
            }
        });
        let state_for_events = state.clone();
        cx.spawn(async move |cx| {
            while let Ok((generation, deadline)) = receiver.recv().await {
                let state = state_for_events.clone();
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(deadline.saturating_duration_since(Instant::now()))
                        .await;
                    cx.update(|cx| {
                        let fire = {
                            let mut state = state.lock().unwrap_or_else(|error| error.into_inner());
                            state.refresh_modifiers(
                                crate::platform::input::modifier_is_physically_pressed,
                            );
                            state.complete(generation, Instant::now())
                        };
                        if fire {
                            crate::windows::main::toggle_main_window(cx);
                        }
                    });
                })
                .detach();
            }
        })
        .detach();
        Self {
            state,
            subscription: Some(subscription),
        }
    }

    pub(super) fn configure(
        &self,
        config: MiddleMouseShortcutConfig,
        double_tap: DoubleTapShortcutConfig,
        available: bool,
    ) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.config = config.normalized();
        state.double_tap = double_tap;
        state.tap_generation = state.tap_generation.wrapping_add(1);
        state.tap = DoubleTap::default();
        state.available = available;
        state.pending = None;
    }
}

impl Drop for MiddleMouseRuntime {
    fn drop(&mut self) {
        if let Some(subscription) = self.subscription.take() {
            subscription.unsubscribe();
        }
    }
}

#[cfg(test)]
pub(super) fn runtime_without_subscription() -> MiddleMouseRuntime {
    MiddleMouseRuntime {
        state: Arc::new(Mutex::new(HoldState::new(
            MiddleMouseShortcutConfig::default(),
        ))),
        subscription: None,
    }
}

struct HoldState {
    double_tap: DoubleTapShortcutConfig,
    tap_generation: u64,
    tap: DoubleTap,
    config: MiddleMouseShortcutConfig,
    available: bool,
    keys: HashSet<Key>,
    middle_pressed: bool,
    generation: u64,
    pending: Option<(u64, Instant)>,
}

impl HoldState {
    fn new(config: MiddleMouseShortcutConfig) -> Self {
        Self {
            double_tap: DoubleTapShortcutConfig::default(),
            tap_generation: 0,
            tap: DoubleTap::default(),
            config: config.normalized(),
            available: true,
            keys: HashSet::new(),
            middle_pressed: false,
            generation: 0,
            pending: None,
        }
    }

    fn refresh_modifiers(&mut self, is_pressed: impl Fn(Key) -> bool) {
        // 锁屏切换桌面时可能丢失松开事件，按系统当前状态校准，避免 Win 键一直残留。
        for key in [
            Key::ControlLeft,
            Key::ControlRight,
            Key::AltLeft,
            Key::AltRight,
            Key::ShiftLeft,
            Key::ShiftRight,
            Key::MetaLeft,
            Key::MetaRight,
        ] {
            if is_pressed(key) {
                self.keys.insert(key);
            } else {
                self.keys.remove(&key);
            }
        }
    }

    fn modifiers_match(&self) -> bool {
        let control =
            self.keys.contains(&Key::ControlLeft) || self.keys.contains(&Key::ControlRight);
        let alt = self.keys.contains(&Key::AltLeft) || self.keys.contains(&Key::AltRight);
        let shift = self.keys.contains(&Key::ShiftLeft) || self.keys.contains(&Key::ShiftRight);
        let platform = self.keys.contains(&Key::MetaLeft) || self.keys.contains(&Key::MetaRight);
        let expected = self
            .config
            .modifier
            .map(|modifier| modifier.binding_flags())
            .unwrap_or((false, false, false));
        !platform && (control, alt, shift) == expected
    }

    fn handle_tap(&mut self, event: Event, now: Instant) -> bool {
        self.available
            && self.double_tap.enabled
            && self.tap.handle(
                event,
                now,
                self.double_tap,
                !self.keys.is_empty() || self.middle_pressed,
            )
    }

    fn handle_event(&mut self, event: Event, now: Instant) -> Option<(u64, Instant)> {
        match event {
            Event::KeyDown { key, .. } => {
                self.keys.insert(key);
            }
            Event::KeyUp { key, .. } => {
                self.keys.remove(&key);
            }
            Event::MouseDown {
                button: MouseButton::Middle,
            } => {
                if self.middle_pressed {
                    return None;
                }
                self.middle_pressed = true;
                if self.available && self.config.enabled && self.modifiers_match() {
                    self.generation = self.generation.wrapping_add(1);
                    let deadline =
                        now + Duration::from_millis(u64::from(self.config.hold_threshold_ms));
                    self.pending = Some((self.generation, deadline));
                    return self.pending;
                }
            }
            Event::MouseUp {
                button: MouseButton::Middle,
            } => {
                self.middle_pressed = false;
                self.pending = None;
            }
            _ => return None,
        }
        // 修饰键一旦不匹配，本次长按即取消，重新按下中键才开始计时。
        if !self.modifiers_match() {
            self.pending = None;
        }
        None
    }

    fn complete(&mut self, generation: u64, now: Instant) -> bool {
        if !self
            .pending
            .is_some_and(|(pending, deadline)| pending == generation && now >= deadline)
            || !self.available
            || !self.config.enabled
        {
            return false;
        }
        self.pending = None;
        self.middle_pressed && self.modifiers_match()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::QuickPasteShortcutModifier;

    const DOWN: Event = Event::MouseDown {
        button: MouseButton::Middle,
    };
    const UP: Event = Event::MouseUp {
        button: MouseButton::Middle,
    };

    fn state(modifier: Option<QuickPasteShortcutModifier>) -> HoldState {
        HoldState::new(MiddleMouseShortcutConfig {
            enabled: true,
            modifier,
            hold_threshold_ms: 200,
        })
    }

    #[test]
    fn double_tap_requires_two_clean_releases_of_the_same_key() {
        let mut state = state(None);
        state.double_tap.enabled = true;
        let start = Instant::now();
        let down = |key| Event::KeyDown { key, code: None };
        let up = |key| Event::KeyUp { key, code: None };
        let left = Key::ControlLeft;
        let right = Key::ControlRight;
        let mut feed = |event, ms| {
            let now = start + Duration::from_millis(ms);
            let fired = state.handle_tap(event, now);
            state.handle_event(event, now);
            fired
        };
        for (event, ms) in [
            (down(left), 0),
            (up(left), 40),
            (down(right), 80),
            (up(right), 120),
            (down(right), 150),
            (down(Key::KeyC), 160),
            (up(Key::KeyC), 170),
            (up(right), 180),
            (down(right), 190),
            (up(right), 200),
            (DOWN, 210),
            (UP, 220),
            (down(right), 230),
            (up(right), 240),
            (down(right), 250),
            (down(right), 260),
            (up(right), 270),
            (down(right), 280),
            (up(right), 300),
            (down(right), 620),
            (up(right), 650),
            (down(right), 680),
        ] {
            assert!(!feed(event, ms), "不应在 {ms} ms 时触发");
        }
        assert!(feed(up(right), 710));
        assert!(!feed(down(right), 720));
        assert!(!feed(up(right), 730));
    }

    #[test]
    fn double_tap_does_not_span_a_shortcut_pause() {
        let runtime = runtime_without_subscription();
        let config = DoubleTapShortcutConfig {
            enabled: true,
            key: crate::config::DoubleTapKey::ShiftRight,
            ..Default::default()
        };
        let tap = |key| {
            let mut state = runtime.state.lock().unwrap();
            let now = Instant::now();
            state.handle_tap(Event::KeyDown { key, code: None }, now);
            state.handle_tap(Event::KeyUp { key, code: None }, now)
        };
        runtime.configure(Default::default(), config, true);
        assert!(!tap(Key::ShiftRight));
        runtime.configure(Default::default(), config, false);
        assert!(!tap(Key::ShiftRight));
        runtime.configure(Default::default(), config, true);
        assert!(!tap(Key::ShiftLeft));
        assert!(!tap(Key::ShiftLeft));
        assert!(!tap(Key::ShiftRight));
        assert!(tap(Key::ShiftRight));
    }

    #[test]
    fn middle_mouse_fires_once_and_requires_a_new_press() {
        let mut state = state(None);
        let now = Instant::now();
        let (generation, deadline) = state.handle_event(DOWN, now).unwrap();
        assert_eq!(deadline - now, Duration::from_millis(200));
        assert!(!state.complete(generation, deadline - Duration::from_millis(1)));
        assert!(state.handle_event(DOWN, deadline).is_none());
        assert!(state.complete(generation, deadline));
        assert!(!state.complete(generation, deadline));
        state.handle_event(UP, deadline);
        let (next, next_deadline) = state.handle_event(DOWN, deadline).unwrap();
        assert!(!state.complete(generation, next_deadline));
        assert!(state.complete(next, next_deadline));
    }

    #[test]
    fn middle_mouse_short_press_and_modifier_change_cancel_the_hold() {
        let mut state = state(Some(QuickPasteShortcutModifier::Control));
        let now = Instant::now();
        assert!(state.handle_event(DOWN, now).is_none());
        state.handle_event(UP, now);
        state.handle_event(
            Event::KeyDown {
                key: Key::ControlRight,
                code: None,
            },
            now,
        );
        let (generation, deadline) = state.handle_event(DOWN, now).unwrap();
        state.handle_event(UP, deadline - Duration::from_millis(1));
        assert!(!state.complete(generation, deadline));
        let (generation, deadline) = state.handle_event(DOWN, now).unwrap();
        state.handle_event(
            Event::KeyUp {
                key: Key::ControlRight,
                code: None,
            },
            now,
        );
        state.handle_event(
            Event::KeyDown {
                key: Key::ControlRight,
                code: None,
            },
            now,
        );
        assert!(!state.complete(generation, deadline));
    }

    #[test]
    fn middle_mouse_none_rejects_modifiers_and_pause_cancels_pending() {
        let mut state = state(None);
        let now = Instant::now();
        state.handle_event(
            Event::KeyDown {
                key: Key::MetaLeft,
                code: None,
            },
            now,
        );
        assert!(state.handle_event(DOWN, now).is_none());
        state.handle_event(UP, now);
        state.handle_event(
            Event::KeyUp {
                key: Key::MetaLeft,
                code: None,
            },
            now,
        );
        let (generation, deadline) = state.handle_event(DOWN, now).unwrap();
        let runtime = MiddleMouseRuntime {
            state: Arc::new(Mutex::new(state)),
            subscription: None,
        };
        let config = MiddleMouseShortcutConfig {
            enabled: true,
            ..Default::default()
        };
        runtime.configure(config, Default::default(), false);
        runtime.configure(config, Default::default(), true);
        assert!(!runtime.state.lock().unwrap().complete(generation, deadline));
    }

    #[test]
    fn middle_mouse_requires_exact_modifiers_and_supports_both_sides() {
        for key in [Key::ControlLeft, Key::ControlRight] {
            let mut state = state(Some(QuickPasteShortcutModifier::Control));
            let now = Instant::now();
            state.handle_event(Event::KeyDown { key, code: None }, now);
            state.handle_event(
                Event::KeyDown {
                    key: Key::ShiftLeft,
                    code: None,
                },
                now,
            );
            assert!(state.handle_event(DOWN, now).is_none());
            state.handle_event(UP, now);
            state.handle_event(
                Event::KeyUp {
                    key: Key::ShiftLeft,
                    code: None,
                },
                now,
            );
            let (generation, deadline) = state.handle_event(DOWN, now).unwrap();
            assert!(state.complete(generation, deadline));
        }
    }

    #[test]
    fn middle_mouse_recovers_when_lock_screen_loses_modifier_key_up() {
        for win_key in [Key::MetaLeft, Key::MetaRight] {
            let mut state = state(None);
            let now = Instant::now();
            state.handle_event(
                Event::KeyDown {
                    key: win_key,
                    code: None,
                },
                now,
            );
            state.handle_event(
                Event::KeyDown {
                    key: Key::KeyL,
                    code: None,
                },
                now,
            );
            // 锁屏桌面吞掉松开事件，解锁后 Win 键实际上已松开。
            state.refresh_modifiers(|_| false);
            let (generation, deadline) = state.handle_event(DOWN, now).unwrap();
            assert!(state.complete(generation, deadline));
            state.handle_event(UP, deadline);

            // 实际仍按着 Win 键时，中键不能误触发。
            state.refresh_modifiers(|key| key == win_key);
            assert!(state.handle_event(DOWN, deadline).is_none());
            state.handle_event(UP, deadline);
            state.refresh_modifiers(|_| false);
            let (generation, deadline) = state.handle_event(DOWN, deadline).unwrap();
            // 长按期间漏收修饰键按下事件，也必须在触发前取消。
            state.refresh_modifiers(|key| key == Key::ControlLeft);
            assert!(!state.complete(generation, deadline));
        }
    }

    #[test]
    fn middle_mouse_disabled_and_config_changes_cancel_pending() {
        let mut state = HoldState::new(MiddleMouseShortcutConfig::default());
        let now = Instant::now();
        assert!(state.handle_event(DOWN, now).is_none());
        state.handle_event(UP, now);
        state.config.enabled = true;
        let (generation, deadline) = state.handle_event(DOWN, now).unwrap();
        let runtime = MiddleMouseRuntime {
            state: Arc::new(Mutex::new(state)),
            subscription: None,
        };
        runtime.configure(
            MiddleMouseShortcutConfig {
                enabled: true,
                hold_threshold_ms: 1000,
                ..Default::default()
            },
            Default::default(),
            true,
        );
        let mut state = runtime.state.lock().unwrap();
        assert!(!state.complete(generation, deadline));
        assert!(state.handle_event(DOWN, deadline).is_none());
    }
}
