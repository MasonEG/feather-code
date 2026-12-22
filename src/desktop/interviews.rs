//! Questions agents ask the user, queued and shown one at a time.
use super::*;

pub(crate) struct PendingInterview {
    pub(super) tab_id: usize,
    pub(super) caller_label: String,
    pub(super) request: InterviewRequest,
    pub(crate) reply_slot: Arc<(Mutex<Option<InterviewResponse>>, Condvar)>,
    pub(super) shutdown_flag: Arc<AtomicBool>,
    pub(super) deadline: Option<Instant>,
}

impl Desktop {
    pub(crate) fn cancel_interviews_for_tab(&mut self, tab_id: usize) {
        let mut i = 0;
        while i < self.interview_queue.len() {
            if self.interview_queue[i].tab_id == tab_id {
                if let Some(item) = self.interview_queue.remove(i) {
                    let (lock, cvar) = &*item.reply_slot;
                    if let Ok(mut guard) = lock.lock() {
                        *guard = Some(InterviewResponse {
                            cancelled: true,
                            ..Default::default()
                        });
                    }
                    cvar.notify_all();
                }
            } else {
                i += 1;
            }
        }
    }

    pub(super) fn drain_interviews(&mut self) {
        if self.interview_active {
            return;
        }
        self.interview_active = true;
        while let Some(item) = self.interview_queue.pop_front() {
            if item.shutdown_flag.load(Ordering::Acquire) {
                let (lock, cvar) = &*item.reply_slot;
                if let Ok(mut guard) = lock.lock() {
                    *guard = Some(InterviewResponse {
                        cancelled: true,
                        ..Default::default()
                    });
                }
                cvar.notify_all();
                continue;
            }
            if item.deadline.is_some_and(|d| Instant::now() >= d) {
                let (lock, cvar) = &*item.reply_slot;
                if let Ok(mut guard) = lock.lock() {
                    *guard = Some(InterviewResponse {
                        timed_out: true,
                        ..Default::default()
                    });
                }
                cvar.notify_all();
                continue;
            }
            let Some(tab_idx) = self.tabs.iter().position(|t| t.id == item.tab_id) else {
                let (lock, cvar) = &*item.reply_slot;
                if let Ok(mut guard) = lock.lock() {
                    *guard = Some(InterviewResponse {
                        cancelled: true,
                        ..Default::default()
                    });
                }
                cvar.notify_all();
                continue;
            };

            let tab_title = self.tabs[tab_idx].title();
            let fg_active = self.ui.window_focused && tab_idx == self.active;
            if should_notify_attention_event(&self.cfg, fg_active) {
                let _ = sys::desktop_notify(
                    &format!("Interview requested: {tab_title}"),
                    &format!("{} is waiting for your input", item.caller_label),
                );
            }
            if tab_idx != self.active {
                self.select(tab_idx);
            }
            let resp = interview_ui::show_with_deadline(
                &tab_title,
                &item.caller_label,
                &item.request,
                &self.theme,
                Some(&item.shutdown_flag),
                item.deadline,
            );
            {
                let (lock, cvar) = &*item.reply_slot;
                if let Ok(mut guard) = lock.lock() {
                    *guard = Some(resp);
                }
                cvar.notify_all();
            }
        }
        self.interview_active = false;
    }
}
