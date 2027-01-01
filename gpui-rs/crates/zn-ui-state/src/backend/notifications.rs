//! Toast stack and notification tray state and helpers.

use super::*;

/// Internal sequence counters for toasts and auto-hide timers.
pub(super) struct NotificationRuntimeState {
    pub(super) next_toast_id: u64,
    pub(super) next_toast_hide_token: u64,
}

impl Default for NotificationRuntimeState {
    fn default() -> Self {
        Self {
            next_toast_id: 1,
            next_toast_hide_token: 1,
        }
    }
}

impl NotificationRuntimeState {
    pub(super) fn alloc_id(&mut self) -> u64 {
        let id = self.next_toast_id;
        self.next_toast_id = self.next_toast_id.wrapping_add(1);
        id
    }

    pub(super) fn next_hide_token(&mut self) -> u64 {
        self.next_toast_hide_token = self.next_toast_hide_token.wrapping_add(1);
        self.next_toast_hide_token
    }
}

impl AppState {
    /// Show a temporary toast; errors remain visible a little longer.
    pub fn toast(
        &mut self,
        title: impl Into<String>,
        desc: Option<String>,
        kind: ToastKind,
        cx: &mut Context<Self>,
    ) {
        let id = self.notifications_rt.alloc_id();
        self.push_toast(id, title.into(), desc, kind);
        if let Some(secs) = kind.auto_hide_secs() {
            self.schedule_toast_hide(id, secs, cx);
        }
        cx.notify();
    }

    /// Show an update in the tray until dismissed or replaced by a newer update.
    pub fn update_notification(
        &mut self,
        title: impl Into<String>,
        desc: Option<String>,
        kind: ToastKind,
        cx: &mut Context<Self>,
    ) {
        self.update_notification_with_phase(title, desc, kind, None, cx);
    }

    /// Show an update notification with optional lifecycle phase driving action buttons in both
    /// the live toast and the notification tray.
    pub fn update_notification_with_phase(
        &mut self,
        title: impl Into<String>,
        desc: Option<String>,
        kind: ToastKind,
        phase: Option<UpdateNotificationPhase>,
        cx: &mut Context<Self>,
    ) {
        let mut old: Vec<u64> = self
            .notifications
            .iter()
            .filter(|n| n.is_update)
            .map(|n| n.id)
            .collect();
        for t in &self.toasts {
            if t.update_phase.is_some() && !old.contains(&t.id) {
                old.push(t.id);
            }
        }
        for id in old {
            self.dismiss_notification(id, cx);
        }
        let id = self.notifications_rt.alloc_id();
        let title = title.into();
        let hide_secs = match &phase {
            Some(
                UpdateNotificationPhase::Available { .. }
                | UpdateNotificationPhase::ReadyToRestart { .. },
            ) => Some(TOAST_UPDATE_AUTO_HIDE_SECS),
            Some(UpdateNotificationPhase::Downloading { .. }) => Some(TOAST_PROGRESS_AUTO_HIDE_SECS),
            None => kind.auto_hide_secs(),
        };
        self.push_toast_with_phase(id, title.clone(), desc.clone(), kind, phase.clone());
        if let Some(secs) = hide_secs {
            self.schedule_toast_hide(id, secs, cx);
        }
        self.record_notification_with_phase(id, title, desc, kind, true, phase);
        cx.notify();
    }

    /// Update download progress in place on any live update toast and tray entry without bumping
    /// unread counts or creating duplicate entries.
    pub fn set_update_notification_progress(
        &mut self,
        version: &str,
        received: u64,
        total: u64,
        cx: &mut Context<Self>,
    ) {
        let new_phase = UpdateNotificationPhase::Downloading {
            version: version.to_owned(),
            received,
            total,
        };
        let desc = if total > 0 {
            let pct = ((received.min(total) as f64 / total as f64) * 100.0).round() as u32;
            zn_i18n::tf(
                zn_i18n::MsgId::StateNotifDownloadingPct,
                &[("pct", zn_i18n::Arg::Int(pct as i64))],
            )
        } else {
            zn_i18n::t(zn_i18n::MsgId::StateNotifDownloading).to_string()
        };
        let mut changed = false;
        let mut refreshed_toasts = Vec::new();
        for entry in &mut self.notifications {
            if entry.is_update {
                entry.update_phase = Some(new_phase.clone());
                entry.description = Some(desc.clone());
                changed = true;
            }
        }
        for toast in &mut self.toasts {
            if toast.update_phase.is_some() {
                toast.update_phase = Some(new_phase.clone());
                toast.description = Some(desc.clone());
                refreshed_toasts.push(toast.id);
                changed = true;
            }
        }
        for id in refreshed_toasts {
            self.schedule_toast_hide(id, TOAST_PROGRESS_AUTO_HIDE_SECS, cx);
        }
        if changed {
            cx.notify();
        }
    }

    /// Handle clicking an action button on an update toast or notification tray entry.
    pub fn trigger_update_notification_action(
        &mut self,
        id: u64,
        action: PendingUpdateNotificationAction,
        cx: &mut Context<Self>,
    ) {
        let version = self
            .notifications
            .iter()
            .find(|n| n.id == id)
            .and_then(|n| n.update_phase.as_ref())
            .or_else(|| {
                self.toasts
                    .iter()
                    .find(|t| t.id == id)
                    .and_then(|t| t.update_phase.as_ref())
            })
            .map(|phase| match phase {
                UpdateNotificationPhase::Available { version, .. }
                | UpdateNotificationPhase::Downloading { version, .. }
                | UpdateNotificationPhase::ReadyToRestart { version, .. } => version.clone(),
            });

        match action {
            PendingUpdateNotificationAction::IgnoreForNow => {
                if let Some(ver) = version {
                    self.ignored_update_version = Some(ver);
                }
                let mut remove_ids = vec![id];
                for n in &self.notifications {
                    if n.is_update && !remove_ids.contains(&n.id) {
                        remove_ids.push(n.id);
                    }
                }
                for t in &self.toasts {
                    if t.update_phase.is_some() && !remove_ids.contains(&t.id) {
                        remove_ids.push(t.id);
                    }
                }
                for rm_id in remove_ids {
                    self.dismiss_notification(rm_id, cx);
                }
                self.pending_update_action = Some(PendingUpdateNotificationAction::IgnoreForNow);
            }
            PendingUpdateNotificationAction::Download => {
                self.pending_update_action = Some(PendingUpdateNotificationAction::Download);
            }
            PendingUpdateNotificationAction::RestartToUpdate => {
                self.notification_tray_open = false;
                self.dismiss_toast(id, cx);
                self.pending_update_action =
                    Some(PendingUpdateNotificationAction::RestartToUpdate);
            }
            PendingUpdateNotificationAction::OpenUpdatesSettings => {
                self.dismiss_toast(id, cx);
                self.notification_tray_open = false;
                self.open_settings(Some("updates"), cx);
            }
        }
        cx.notify();
    }

    /// Update a toast in place (progress), keeping one tray entry and restarting its timer.
    /// A non-error toast therefore lives `TOAST_PROGRESS_AUTO_HIDE_SECS` past its last update.
    pub fn upsert_toast(
        &mut self,
        id: Option<u64>,
        title: impl Into<String>,
        desc: Option<String>,
        kind: ToastKind,
        cx: &mut Context<Self>,
    ) -> u64 {
        let title = title.into();
        if let Some(existing_id) = id {
            if let Some(t) = self.toasts.iter_mut().find(|t| t.id == existing_id) {
                t.title = title;
                t.description = desc;
                t.kind = kind;
                self.mirror_notification(existing_id);
                if kind.auto_hide_secs().is_some() {
                    self.schedule_toast_hide(existing_id, TOAST_PROGRESS_AUTO_HIDE_SECS, cx);
                }
                cx.notify();
                return existing_id;
            }
        }
        let new_id = if let Some(existing_id) =
            id.filter(|id| self.notifications.iter().any(|n| n.id == *id))
        {
            existing_id
        } else {
            let new_id = self.notifications_rt.alloc_id();
            self.record_notification(new_id, title.clone(), desc.clone(), kind, false);
            new_id
        };
        self.push_toast(new_id, title, desc, kind);
        self.mirror_notification(new_id);
        if kind.auto_hide_secs().is_some() {
            self.schedule_toast_hide(new_id, TOAST_PROGRESS_AUTO_HIDE_SECS, cx);
        }
        cx.notify();
        new_id
    }

    pub fn dismiss_toast(&mut self, id: u64, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        self.plugin_toast_dismissed(id, cx);
        let dismissed_legacy_model_notice = self
            .toasts
            .iter()
            .any(|t| t.id == id && t.action == Some(ToastAction::DownloadSemanticModel));
        if self.is_search_index_message(id) {
            // The index goes on without its message. It is shown in the status bar.
            self.notifications.retain(|n| n.id != id);
            self.refresh_unread_count();
        }
        self.toasts.retain(|t| t.id != id);
        if dismissed_legacy_model_notice && !self.semantic.legacy_notice_dismissed {
            self.semantic.legacy_notice_dismissed = true;
            self.save_prefs_now();
        }
        cx.notify();
    }

    /// Show a persistent toast with an explicit action (stays visible until the user clicks
    /// the action button or dismisses it).
    pub(super) fn push_action_toast(
        &mut self,
        title: impl Into<String>,
        desc: Option<String>,
        kind: ToastKind,
        action: ToastAction,
        cx: &mut Context<Self>,
    ) -> u64 {
        let id = self.notifications_rt.alloc_id();
        self.toasts.push(ToastMessage {
            id,
            title: title.into(),
            description: desc,
            kind,
            update_phase: None,
            action: Some(action),
            hide_token: 0,
        });
        if self.toasts.len() > TOAST_HISTORY_LIMIT {
            self.toasts.remove(0);
        }
        cx.notify();
        id
    }

    /// Toasts the overlay draws, oldest first: the newest `TOAST_VISIBLE_LIMIT` still on screen.
    /// Older ones stay in the tray only.
    pub fn visible_toasts(&self) -> &[ToastMessage] {
        let start = self.toasts.len().saturating_sub(TOAST_VISIBLE_LIMIT);
        &self.toasts[start..]
    }

    /// Put a temporary toast on screen, dropping the oldest once the stack is full.
    pub(super) fn push_toast(
        &mut self,
        id: u64,
        title: String,
        desc: Option<String>,
        kind: ToastKind,
    ) {
        self.push_toast_with_phase(id, title, desc, kind, None);
    }

    fn push_toast_with_phase(
        &mut self,
        id: u64,
        title: String,
        desc: Option<String>,
        kind: ToastKind,
        update_phase: Option<UpdateNotificationPhase>,
    ) {
        self.toasts.push(ToastMessage {
            update_phase,
            ..ToastMessage::new(id, title, desc, kind)
        });
        if self.toasts.len() > TOAST_HISTORY_LIMIT {
            self.toasts.remove(0);
        }
    }

    /// Add a notification (newest first, capped) and count it unread unless the tray is open.
    fn record_notification(
        &mut self,
        id: u64,
        title: String,
        desc: Option<String>,
        kind: ToastKind,
        is_update: bool,
    ) {
        self.record_notification_with_phase(id, title, desc, kind, is_update, None);
    }

    fn record_notification_with_phase(
        &mut self,
        id: u64,
        title: String,
        desc: Option<String>,
        kind: ToastKind,
        is_update: bool,
        update_phase: Option<UpdateNotificationPhase>,
    ) {
        let unread = !self.notification_tray_open;
        self.notifications.insert(
            0,
            NotificationEntry {
                id,
                is_update,
                title,
                description: desc,
                kind,
                update_phase,
                created_at_ms: notifications_now_ms(),
                unread,
            },
        );
        self.notifications.truncate(TOAST_HISTORY_LIMIT);
        self.refresh_unread_count();
    }

    /// Copy the toast's current text into its tray entry, without adding a second entry.
    pub(super) fn mirror_notification(&mut self, id: u64) {
        let Some(toast) = self.toasts.iter().find(|t| t.id == id) else {
            return;
        };
        let (title, desc, kind) = (toast.title.clone(), toast.description.clone(), toast.kind);
        if let Some(entry) = self.notifications.iter_mut().find(|n| n.id == id) {
            entry.title = title;
            entry.description = desc;
            entry.kind = kind;
        }
    }

    fn refresh_unread_count(&mut self) {
        self.unread_notifications = self.notifications.iter().filter(|n| n.unread).count();
    }

    pub fn open_notification_tray(&mut self, cx: &mut Context<Self>) {
        self.notification_tray_open = true;
        self.mark_notifications_read();
        cx.notify();
    }

    pub fn close_notification_tray(&mut self, cx: &mut Context<Self>) {
        if self.notification_tray_open {
            self.notification_tray_open = false;
            cx.notify();
        }
    }

    pub fn toggle_notification_tray(&mut self, cx: &mut Context<Self>) {
        if self.notification_tray_open {
            self.close_notification_tray(cx);
        } else {
            self.open_notification_tray(cx);
        }
    }

    /// Opening the tray clears the badge.
    pub fn mark_notifications_read(&mut self) {
        for entry in &mut self.notifications {
            entry.unread = false;
        }
        self.unread_notifications = 0;
    }

    /// Drop one notification from the tray and its toast from the screen.
    pub fn dismiss_notification(&mut self, id: u64, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        self.plugin_toast_dismissed(id, cx);
        self.notifications.retain(|n| n.id != id);
        self.toasts.retain(|t| t.id != id);
        self.refresh_unread_count();
        cx.notify();
    }

    /// Clear the tray history and the toasts still on screen.
    pub fn clear_notifications(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        for id in self.toasts.iter().map(|toast| toast.id).collect::<Vec<_>>() {
            self.plugin_toast_dismissed(id, cx);
        }
        self.notifications.clear();
        self.toasts.clear();
        self.unread_notifications = 0;
        cx.notify();
    }

    /// Hide toast `id` after `secs` unless a newer call for it replaces this timer.
    pub(super) fn schedule_toast_hide(&mut self, id: u64, secs: u64, cx: &mut Context<Self>) {
        let token = self.notifications_rt.next_hide_token();
        let Some(toast) = self.toasts.iter_mut().find(|t| t.id == id) else {
            return;
        };
        toast.hide_token = token;
        let delay = Duration::from_millis(secs.saturating_mul(1000));
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |st, cx| {
                let current = st
                    .toasts
                    .iter()
                    .any(|t| t.id == id && t.hide_token == token);
                if !current {
                    return;
                }
                st.toasts.retain(|t| t.id != id);
                #[cfg(not(target_arch = "wasm32"))]
                st.plugin_toast_expired(id);
                cx.notify();
            });
        })
        .detach();
    }
}
