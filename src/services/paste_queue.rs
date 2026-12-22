//! 临时队列持有捕获快照，只有显式保存或开启历史记录时才访问数据库。
use crate::{
    config::{PasteQueueConfig, QueueCommand as Cmd},
    config_runtime,
    domain::capture::CapturedClipboard,
    platform::clipboard::{self, ClipboardWriteSuppressor},
    services::{capture::CaptureService, paste},
    windows::notification::{NotificationLevel, NotificationService},
};
use gpui::{App, AppContext as _, Global, Task};
use std::{sync::Arc, time::Duration};

const MAX_BYTES: usize = 128 * 1024 * 1024;
fn bytes(c: &CapturedClipboard) -> usize {
    c.formats
        .iter()
        .filter_map(|f| f.bytes.as_ref())
        .map(Vec::len)
        .sum()
}

#[derive(Default, Clone)]
pub(crate) struct Queue {
    pub items: Vec<Arc<CapturedClipboard>>,
    pub position: usize,
    pub reverse: bool,
}
impl Queue {
    fn add(
        &mut self,
        item: Arc<CapturedClipboard>,
        config: PasteQueueConfig,
    ) -> Result<(), String> {
        let start_new = self.position == self.items.len() && !config.retain_completed();
        let retained = if start_new {
            &[][..]
        } else {
            self.items.as_slice()
        };
        if !config.allow_duplicates && retained.iter().any(|i| i.formats == item.formats) {
            return Err("队列已有相同内容".into());
        }
        if retained.len() >= 100
            || retained.iter().map(|i| bytes(i)).sum::<usize>() + bytes(&item) > MAX_BYTES
        {
            return Err("队列已达到 100 条或 128 MB 上限".into());
        }
        if start_new {
            self.items.clear();
            self.position = 0;
        }
        if self.items.is_empty() {
            self.reverse = config.reverse;
        }
        let at = if self.reverse {
            self.position
        } else {
            self.items.len()
        };
        self.items.insert(at, item);
        Ok(())
    }
    pub(crate) fn move_item(&mut self, i: usize, target: Option<usize>) {
        let item = self.items.remove(i);
        let was_pasted = i < self.position;
        if let Some(to) = target {
            let to = to.min(self.items.len());
            let now_pasted = to < self.position;
            self.position = self.position - usize::from(was_pasted) + usize::from(now_pasted);
            self.items.insert(to, item);
        } else if was_pasted {
            self.position -= 1;
        }
    }
    pub fn target(&self, cmd: Cmd, looping: bool) -> Option<usize> {
        cmd.paste_target(self.position, self.items.len(), looping)
    }
    fn reorder_pending(&mut self, cmd: Cmd, looping: bool) {
        // 在循环交界处重新排序时，下一轮的全部条目都属于待贴区。
        if looping && self.position == self.items.len() {
            self.position = 0;
        }
        let pending = &mut self.items[self.position..];
        if cmd == Cmd::Reverse {
            self.reverse = !self.reverse;
            pending.reverse();
        } else {
            pending.swap(0, 1);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn loop_keeps_the_last_position_until_paste_succeeds() {
        let cfg = PasteQueueConfig {
            loop_paste: true,
            reverse: true,
            ..Default::default()
        };
        let mut q = Queue::default();
        assert!(!Cmd::Next.available(0, 0, true));
        for name in ["A", "B", "C"] {
            q.add(
                Arc::new(CapturedClipboard {
                    formats: vec![],
                    primary_format_identity: None,
                    preview_candidate: Some(name.into()),
                    source_application: Default::default(),
                }),
                cfg,
            )
            .unwrap();
        }
        q.position = 3;
        assert_eq!(q.target(Cmd::Next, false), None);
        assert!(Cmd::Next.available(3, 3, true));
        let first = q.target(Cmd::Next, true).unwrap();
        assert_eq!(q.items[first].preview_candidate.as_deref(), Some("C"));
        assert_eq!(q.target(Cmd::Repeat, true), Some(2));
        q.position = first + 1;
        assert_eq!(q.target(Cmd::Previous, true), Some(2));
        q.position = 3;
        q.add(q.items[0].clone(), cfg).unwrap();
        assert_eq!(q.items.len(), 4);
        assert_eq!(q.target(Cmd::Next, true), Some(3));
        assert_eq!(Cmd::Next.paste_target(1, 1, true), Some(0));
        q.position = 4;
        assert!(Cmd::Swap.available(4, 4, true));
        q.reorder_pending(Cmd::Swap, true);
        assert_eq!(q.position, 0);
        assert_eq!(q.items[0].preview_candidate.as_deref(), Some("B"));
    }
    #[test]
    fn progress_back_reverse_and_repeat() {
        let mut q = Queue::default();
        let cfg = PasteQueueConfig::default();
        for name in ["A", "B", "B", "D"] {
            q.add(
                Arc::new(CapturedClipboard {
                    formats: vec![],
                    primary_format_identity: None,
                    preview_candidate: Some(name.into()),
                    source_application: Default::default(),
                }),
                cfg,
            )
            .unwrap();
        }
        assert_eq!(q.items.len(), 4);
        assert_eq!(q.target(Cmd::Previous, false), None);
        q.position = 2;
        q.reorder_pending(Cmd::Reverse, false);
        assert_eq!(
            q.items[q.target(Cmd::Next, false).unwrap()]
                .preview_candidate
                .as_deref(),
            Some("D")
        );
        assert_eq!(q.target(Cmd::Previous, false), Some(0));
        assert_eq!(q.target(Cmd::Repeat, false), Some(1));
        assert_eq!(q.position, 2);
        q.move_item(0, Some(1));
        assert_eq!(q.position, 2, "已贴区域内部排序不改变进度");
        q.move_item(0, None);
        assert_eq!(q.position, 1);
        assert_eq!(q.items[q.position].preview_candidate.as_deref(), Some("D"));
    }
}

pub(crate) struct QueueService {
    pub queue: Queue,
    capture: CaptureService,
    suppressor: ClipboardWriteSuppressor,
    pub busy: bool,
    editing: bool,
    expiry: Option<Task<()>>,
    generation: u64,
}
impl Global for QueueService {}
impl QueueService {
    pub fn install(capture: CaptureService, suppressor: ClipboardWriteSuppressor, cx: &mut App) {
        cx.set_global(Self {
            queue: Queue::default(),
            capture,
            suppressor,
            busy: false,
            editing: false,
            expiry: None,
            generation: 0,
        })
    }
    pub fn replace(capture: CaptureService, cx: &mut App) {
        let s = cx.global_mut::<Self>();
        s.capture = capture;
        s.editing = false;
        s.generation += 1;
        s.busy = false;
        s.queue = Queue::default();
        Self::changed(cx)
    }
    pub fn run(cmd: Cmd, cx: &mut App) {
        if cmd == Cmd::Toggle {
            crate::windows::paste_queue::QueueWindow::toggle(cx);
            return;
        }
        let service = cx.global::<Self>();
        let q = &service.queue;
        if service.editing || service.busy {
            Self::error(crate::i18n::translator(cx).translate("queue.busy"), cx);
            return;
        }
        if cmd == Cmd::Clear {
            let s = cx.global_mut::<Self>();
            s.generation += 1;
            s.queue = Queue::default();
            s.busy = false;
            Self::changed(cx);
            return;
        }
        let cfg = config_runtime::paste_queue_config(cx);
        if crate::windows::main::MainWindowService::blocking_operation(cx).is_some()
            || !cmd.available(q.position, q.items.len(), cfg.loop_paste)
        {
            return;
        }
        if let Some(i) = q.target(cmd, cfg.loop_paste) {
            Self::paste(i, cx);
            return;
        }
        match cmd {
            Cmd::Collect | Cmd::Clipboard => {
                let suppressor = service.suppressor.clone();
                let generation = service.generation;
                Self::begin(cx);
                let task = cx.background_spawn(async move {
                    let item = if cmd == Cmd::Clipboard {
                        clipboard::current_content()?
                    } else {
                        clipboard::capture_queue_selection(&suppressor)
                            .map_err(|e| e.to_string())?
                    }
                    .ok_or("未捕获到内容")?;
                    if !item.formats.iter().any(clipboard::queue_format_supported) {
                        return Err("没有可恢复的格式".to_string());
                    }
                    Ok(Arc::new(item))
                });
                cx.spawn(async move |cx| {
                    let result = task.await;
                    cx.update(|cx| {
                        if generation != cx.global::<Self>().generation {
                            return;
                        }
                        Self::finish(cx);
                        let result = result.and_then(|item| {
                            if crate::services::application_filter::should_skip_clipboard_source(
                                &item.source_application,
                                cx,
                            ) {
                                return Err("当前应用已禁止记录".into());
                            }
                            cx.global_mut::<Self>().queue.add(item.clone(), cfg)?;
                            if cfg.record_history {
                                Self::save(item, cx)
                            }
                            Ok(())
                        });
                        match result {
                            Ok(()) => Self::changed(cx),
                            Err(e) => Self::error(e, cx),
                        }
                    });
                })
                .detach();
                return;
            }
            Cmd::Reverse | Cmd::Swap => cx
                .global_mut::<Self>()
                .queue
                .reorder_pending(cmd, cfg.loop_paste),
            Cmd::Reset => cx.global_mut::<Self>().queue.position = 0,
            _ => return,
        }
        Self::changed(cx)
    }
    fn begin(cx: &mut App) {
        let s = cx.global_mut::<Self>();
        s.busy = true;
        s.expiry = None;
    }
    fn finish(cx: &mut App) {
        cx.global_mut::<Self>().busy = false;
        Self::update_expiry(cx);
        cx.defer(crate::windows::paste_queue::QueueWindow::refresh);
    }
    pub fn set_editing(editing: bool, cx: &mut App) {
        cx.global_mut::<Self>().editing = editing;
        Self::update_expiry(cx);
    }
    pub fn add_items(service: paste::PasteService, ids: Vec<i64>, cx: &mut App) {
        use crate::domain::capture::{FormatKind, RawFormat, is_custom_text_format};
        let s = cx.global::<Self>();
        if s.busy
            || s.editing
            || crate::windows::main::MainWindowService::blocking_operation(cx).is_some()
        {
            Self::error(crate::i18n::translator(cx).translate("queue.busy"), cx);
            return;
        }
        let generation = s.generation;
        // 后台只克隆快照引用；整批通过容量和重复检查后再替换当前队列。
        let mut queue = s.queue.clone();
        let cfg = config_runtime::paste_queue_config(cx);
        Self::begin(cx);
        let task = cx.background_spawn(async move {
            for id in ids {
                let mut data = service
                    .load_payloads_for_item(id)
                    .map_err(|e| e.to_string())?;
                if let Some(i) = data
                    .iter()
                    .position(|p| is_custom_text_format(&p.format_namespace, &p.format_key))
                {
                    let mut text = data.swap_remove(i);
                    text.format_namespace = "windows".into();
                    text.format_key = "CF_UNICODETEXT".into();
                    text.format_name = text.format_key.clone();
                    text.native_format_id = Some(13);
                    data = vec![text];
                }
                let formats = data
                    .into_iter()
                    .enumerate()
                    .map(|(i, p)| {
                        let mut f = RawFormat::captured(
                            p.format_namespace,
                            p.format_key,
                            p.format_name,
                            FormatKind::from_str(&p.format_kind).unwrap_or(FormatKind::Unknown),
                            p.bytes,
                            i as u32,
                            true,
                        );
                        f.native_format_id = p.native_format_id;
                        f
                    })
                    .filter(clipboard::queue_format_supported)
                    .collect::<Vec<_>>();
                let first = formats.first().ok_or("没有可恢复的格式")?;
                let item = CapturedClipboard {
                    primary_format_identity: Some((
                        first.format_namespace.clone(),
                        first.format_key.clone(),
                    )),
                    formats,
                    preview_candidate: None,
                    source_application: Default::default(),
                };
                queue.add(Arc::new(item), cfg)?;
            }
            Ok::<_, String>(queue)
        });
        cx.spawn(async move |cx| {
            let result = task.await;
            cx.update(|cx| {
                if generation != cx.global::<Self>().generation {
                    return;
                }
                Self::finish(cx);
                match result {
                    Ok(q) => {
                        cx.global_mut::<Self>().queue = q;
                        Self::changed(cx)
                    }
                    Err(e) => Self::error(e, cx),
                }
            });
        })
        .detach();
    }
    pub fn paste(i: usize, cx: &mut App) {
        let service = cx.global::<Self>();
        if service.busy
            || service.editing
            || crate::windows::main::MainWindowService::blocking_operation(cx).is_some()
        {
            return;
        }
        let Some(item) = service.queue.items.get(i).cloned() else {
            return;
        };
        let generation = service.generation;
        let suppressor = service.suppressor.clone();
        let cfg = config_runtime::paste_queue_config(cx);
        if let Err(e) = crate::services::focus::ensure_external_paste_target() {
            Self::error(e, cx);
            return;
        }
        Self::begin(cx);
        let task = cx.background_spawn(async move {
            let mut data = clipboard::restorable_payloads(&item);
            if (cfg.plain_text || !paste::formatted_paste_enabled())
                && let Some(text) = paste::preferred_plain_text_payload(&data)
            {
                data = vec![text]
            }
            clipboard::paste_into_active_window(&data, &suppressor)
        });
        cx.spawn(async move |cx| {
            let result = task.await;
            cx.update(|cx| {
                if generation != cx.global::<Self>().generation {
                    return;
                }
                Self::finish(cx);
                match result {
                    Ok(()) => {
                        cx.global_mut::<Self>().queue.position = i + 1;
                        Self::changed(cx)
                    }
                    Err(e) => Self::error(e, cx),
                }
            });
        })
        .detach();
    }
    pub fn move_item(i: usize, target: Option<usize>, cx: &mut App) {
        let s = cx.global_mut::<Self>();
        let q = &mut s.queue;
        if s.busy || s.editing || i >= q.items.len() {
            return;
        }
        q.move_item(i, target);
        Self::changed(cx)
    }
    pub fn edit(i: usize, text: String, cx: &mut App) -> Result<(), String> {
        use crate::domain::capture::{FormatKind, RawFormat};
        let s = cx.global_mut::<Self>();
        if s.busy || text.is_empty() || i >= s.queue.items.len() {
            return Err("无法保存空内容或无效条目".into());
        }
        let other_bytes = s
            .queue
            .items
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .map(|(_, item)| bytes(item))
            .sum::<usize>();
        if other_bytes + (text.encode_utf16().count() + 1) * 2 > MAX_BYTES {
            return Err("队列已达到 128 MB 上限".into());
        }
        let slot = &mut s.queue.items[i];
        let bytes = text
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        let key = "CF_UNICODETEXT";
        *slot = Arc::new(CapturedClipboard {
            formats: vec![RawFormat::captured(
                "windows",
                key,
                key,
                FormatKind::Text,
                bytes,
                0,
                true,
            )],
            source_application: slot.source_application.clone(),
            primary_format_identity: Some(("windows".into(), key.into())),
            preview_candidate: None,
        });
        Self::changed(cx);
        Ok(())
    }
    pub fn copy(item: Arc<CapturedClipboard>, cx: &mut App) {
        let s = cx.global::<Self>();
        let generation = s.generation;
        let suppressor = s.suppressor.clone();
        Self::begin(cx);
        let task = cx.background_spawn(async move {
            clipboard::copy_to_clipboard(&clipboard::restorable_payloads(&item), &suppressor)
        });
        cx.spawn(async move |cx| {
            let result = task.await;
            cx.update(|cx| {
                if generation != cx.global::<Self>().generation {
                    return;
                }
                Self::finish(cx);
                if let Err(e) = result {
                    Self::error(e, cx)
                }
            });
        })
        .detach()
    }
    pub fn save(item: Arc<CapturedClipboard>, cx: &mut App) {
        if crate::windows::main::MainWindowService::blocking_operation(cx).is_some() {
            return;
        }
        let s = cx.global::<Self>();
        let capture = s.capture.clone();
        let generation = s.generation;
        let task = cx.background_spawn(async move { capture.store_captured_clipboard(&item) });
        cx.spawn(async move |cx| {
            let result = task.await;
            cx.update(|cx| {
                if cx.global::<Self>().generation != generation {
                    return;
                }
                match result {
                    Ok(id) => {
                        crate::windows::main::MainWindowService::refresh_captured_history_item(
                            cx, id,
                        )
                    }
                    Err(e) => Self::error(e.to_string(), cx),
                }
            });
        })
        .detach()
    }
    pub fn error(e: String, cx: &mut App) {
        NotificationService::show_message(
            crate::i18n::translator(cx).translate("settings.page.paste_queue"),
            e,
            NotificationLevel::Warning,
            cx,
        )
    }
    pub fn changed(cx: &mut App) {
        let q = &cx.global::<Self>().queue;
        let (p, n) = (q.position, q.items.len());
        crate::hotkey::sync_queue(p, n, cx);
        Self::update_expiry(cx);
        cx.defer(crate::windows::paste_queue::QueueWindow::sync);
    }
    fn update_expiry(cx: &mut App) {
        let service = cx.global::<Self>();
        let q = &service.queue;
        let timer = (!service.editing
            && !service.busy
            && q.position == q.items.len()
            && !q.items.is_empty()
            && !config_runtime::paste_queue_config(cx).retain_completed())
        .then(|| {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(30))
                    .await;
                cx.update(|cx| Self::run(Cmd::Clear, cx));
            })
        });
        cx.global_mut::<Self>().expiry = timer;
    }
}
