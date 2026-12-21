use std::time::{Duration, Instant};

use raw_input::{Event, Key};

use crate::config::{DoubleTapKey, DoubleTapShortcutConfig};

#[derive(Default)]
pub(super) struct DoubleTap {
    pressed: Option<(Key, Instant)>,
    first_release: Option<(Key, Instant)>,
}

impl DoubleTap {
    pub(super) fn handle(
        &mut self,
        event: Event,
        now: Instant,
        config: DoubleTapShortcutConfig,
        other_pressed: bool,
    ) -> bool {
        let interval = Duration::from_millis(config.interval_ms.into());
        match event {
            Event::KeyDown { key, .. } if !other_pressed && matches_key(config.key, key) => {
                self.pressed = Some((key, now));
            }
            Event::KeyUp { key, .. } => {
                let Some((down, start)) = self.pressed.take() else {
                    self.first_release = None;
                    return false;
                };
                // 第二次松开才触发，避免把连续两次 Ctrl+C 当成双击。
                if down != key || now.duration_since(start) > interval {
                    self.first_release = None;
                } else if self.first_release.take().is_some_and(|(first, time)| {
                    first == key && now.duration_since(time) <= interval
                }) {
                    return true;
                } else {
                    self.first_release = Some((key, now));
                }
            }
            Event::MouseMove { .. } | Event::MouseMoveAbsolute { .. } => {}
            _ => *self = Self::default(),
        }
        false
    }
}

fn matches_key(target: DoubleTapKey, key: Key) -> bool {
    use DoubleTapKey as K;
    matches!(
        (target, key),
        (K::Control | K::ControlLeft, Key::ControlLeft)
            | (K::Control | K::ControlRight, Key::ControlRight)
            | (K::Shift | K::ShiftLeft, Key::ShiftLeft)
            | (K::Shift | K::ShiftRight, Key::ShiftRight)
            | (K::Alt | K::AltLeft, Key::AltLeft)
            | (K::Alt | K::AltRight, Key::AltRight)
    )
}
