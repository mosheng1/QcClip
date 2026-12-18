use super::*;

impl MainWindow {
    /// 以任务标题的翻译键区分任务，传入 None 移除对应进度条。
    pub(crate) fn set_background_progress(
        &mut self,
        title: &'static str,
        progress: Option<(u64, u64)>,
        cx: &mut Context<Self>,
    ) {
        if let Some(progress) = progress {
            self.background_progress.insert(title, progress);
        } else {
            self.background_progress.remove(title);
        }
        cx.notify();
    }

    pub(crate) fn start_preview_rebuild(&mut self, cx: &mut Context<Self>) {
        const TITLE: &str = "main.background.preview_rebuild";
        let service = self.capture_service.clone();
        self.background_progress.remove(TITLE);
        self.preview_rebuild_task = Some(cx.spawn(async move |this, cx| {
            let capture = service.clone();
            match cx
                .background_executor()
                .spawn(async move { capture.preview_rebuild_pending() })
                .await
            {
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => {
                    tracing::warn!(%error, "无法检查历史文本预览重建进度");
                    return;
                }
            }
            if this
                .update(cx, |main, cx| {
                    main.set_background_progress(TITLE, Some((0, 0)), cx)
                })
                .is_err()
            {
                return;
            }
            let mut changed = false;
            loop {
                let capture = service.clone();
                let batch = cx
                    .background_executor()
                    .spawn(async move { capture.rebuild_preview_batch() })
                    .await;
                let (completed, total, updated) = match batch {
                    Ok(Some(progress)) => progress,
                    Ok(None) => break,
                    Err(error) => {
                        tracing::warn!(%error, "历史文本预览重建中断，下次启动时继续");
                        let _ = this
                            .update(cx, |main, cx| main.set_background_progress(TITLE, None, cx));
                        return;
                    }
                };
                changed |= updated;
                if this
                    .update(cx, |main, cx| {
                        main.set_background_progress(
                            TITLE,
                            Some((completed as u64, total as u64)),
                            cx,
                        );
                    })
                    .is_err()
                {
                    return;
                }
                if completed == total {
                    cx.background_executor()
                        .timer(Duration::from_millis(600))
                        .await;
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
            }
            let _ = this.update(cx, |main, cx| {
                main.set_background_progress(TITLE, None, cx);
                if changed {
                    main.refresh_history(cx);
                }
            });
        }));
    }
}
