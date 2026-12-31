//! Ely GPUI declarative plugin chat widget (`PluginChatView`).
//!
//! Composed from Ely components (`MessageList`, `MessageBubble`,
//! `MarkdownRenderer`, `CodeBlock`, `PromptInput`, `TextInput`, `SendButton`).
//!
//! The widget treats plugin and agent data as untrusted and treats the broker
//! as the sole authority:
//! - Submitting the composer emits a typed [`ChatUiEvent`] without faking
//!   delivery or optimistically inserting a broker-confirmed message.
//! - Only citations present in the broker-supplied [`TrustedCitations`]
//!   allowlist are clickable or emit `CitationActivate`.

use std::collections::{BTreeMap, HashMap};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};

use ely_chat::{CodeBlock, MessageBubble, MessageList, PromptInput, Role, StreamingCursor};
use ely_core::{
    feedback::Alert,
    forms::{InputEvent, TextInput},
    primitives::Severity,
    theme::{ActiveTheme, TextSize},
};
use ely_documents::MarkdownRenderer;
use gpui::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, Render, SharedString, Styled as _, Subscription, Window, div, px,
};

use crate::contract::{
    ChatEventPayload, ChatLimits, ChatMessageSpec, ChatPolicyError, ChatRole, ChatStreamStatus,
    ChatUiEvent, ChatViewSpec, CitationPreview, SafeCitationTarget, TrustedCitations, contains_nul,
};
use crate::rich_markdown::{
    CitationHandler, MdBlock, RichRenderCtx, parse_safe_markdown_ast, render_safe_markdown_ast,
};
use crate::security::{
    BlockedImageLog, parse_trusted_citation_uri, sanitize_display_text, sanitize_untrusted_markdown,
};

/// Callback sink for WASM-safe events emitted by [`PluginChatView`].
pub type EventSink = Arc<dyn Fn(ChatUiEvent) + Send + Sync>;

/// One transcript row storing bounded sanitized Markdown source.
pub struct ChatMessageItem {
    pub id: SharedString,
    pub role: ChatRole,
    pub sender: SharedString,
    pub status: ChatStreamStatus,
    pub markdown: String,
}

/// Configuration for creating a [`PluginChatView`].
#[derive(Clone)]
pub struct PluginChatConfig {
    pub limits: ChatLimits,
    pub trusted_citations: TrustedCitations,
    pub event_sink: Option<EventSink>,
}

impl Default for PluginChatConfig {
    fn default() -> Self {
        Self {
            limits: ChatLimits::default(),
            trusted_citations: TrustedCitations::empty(),
            event_sink: None,
        }
    }
}

/// Declarative Ely GPUI chat widget for untrusted Zinc WASM plugin UI.
pub struct PluginChatView {
    rev: u64,
    submit_handler: String,
    citation_handler: String,
    composer_node_key: String,
    disabled: bool,
    limits: ChatLimits,
    trusted_citations: Arc<TrustedCitations>,
    messages: Vec<ChatMessageItem>,
    parsed: Vec<Arc<Vec<MdBlock>>>,
    message_index: HashMap<String, usize>,
    composer: Entity<TextInput>,
    event_sink: Option<EventSink>,
    queued_events: Arc<Mutex<Vec<ChatUiEvent>>>,
    blocked_images: BlockedImageLog,
    rejected_clicks: Arc<AtomicUsize>,
    _subscriptions: Vec<Subscription>,
}

impl PluginChatView {
    /// Creates a new chat view with fail-closed defaults (empty citation allowlist,
    /// blocked images, raw HTML escaped, broker-authoritative submit).
    pub fn new(window: &mut Window, cx: &mut Context<Self>, config: PluginChatConfig) -> Self {
        let composer = cx.new(|cx| {
            TextInput::new(window, cx)
                .multi_line(1, 4)
                .placeholder(zn_ui_theme::tr(zn_i18n::MsgId::ChatAskLibraryPh))
        });

        let sub = cx.subscribe_in(&composer, window, |this, _, ev: &InputEvent, window, cx| {
            if *ev == InputEvent::Submit {
                let _ = this.submit_composer(window, cx);
            }
        });

        let default_spec = ChatViewSpec::default();
        let blocked_images = BlockedImageLog::new(config.limits.max_blocked_uris);

        Self {
            rev: default_spec.rev,
            submit_handler: default_spec.submit_handler,
            citation_handler: default_spec.citation_handler,
            composer_node_key: default_spec.composer_node_key,
            disabled: default_spec.disabled,
            limits: config.limits,
            trusted_citations: Arc::new(config.trusted_citations),
            messages: Vec::new(),
            parsed: Vec::new(),
            message_index: HashMap::new(),
            composer,
            event_sink: config.event_sink,
            queued_events: Arc::new(Mutex::new(Vec::new())),
            blocked_images,
            rejected_clicks: Arc::new(AtomicUsize::new(0)),
            _subscriptions: vec![sub],
        }
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    pub fn message_count(&self) -> usize {
        self.messages.len()
    }

    pub fn is_disabled(&self) -> bool {
        self.disabled
    }

    pub fn composer(&self) -> &Entity<TextInput> {
        &self.composer
    }

    pub fn blocked_image_count(&self) -> usize {
        self.blocked_images.total_blocked()
    }

    pub fn blocked_image_samples(&self) -> Vec<String> {
        self.blocked_images.samples()
    }

    pub fn rejected_click_count(&self) -> usize {
        self.rejected_clicks.load(Ordering::SeqCst)
    }

    /// Drains queued events emitted since the last call.
    pub fn drain_events(&self) -> Vec<ChatUiEvent> {
        let mut guard = self.queued_events.lock().unwrap_or_else(|p| p.into_inner());
        std::mem::take(&mut *guard)
    }

    /// Replaces the broker-authoritative trusted citation allowlist and redraws.
    pub fn set_trusted_citations(&mut self, trusted: TrustedCitations, cx: &mut Context<Self>) {
        if *self.trusted_citations == trusted {
            return;
        }
        self.trusted_citations = Arc::new(trusted);
        for (item, blocks) in self.messages.iter().zip(self.parsed.iter_mut()) {
            if matches!(item.role, ChatRole::Assistant) {
                *blocks = Arc::new(parse_safe_markdown_ast(
                    &item.markdown,
                    &self.trusted_citations,
                    &self.blocked_images,
                ));
            }
        }
        cx.notify();
    }

    /// Atomically validates and applies a full declarative [`ChatViewSpec`].
    pub fn apply_spec(
        &mut self,
        spec: ChatViewSpec,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), ChatPolicyError> {
        spec.validate(&self.limits)?;

        let mut new_messages = Vec::with_capacity(spec.messages.len());
        let mut new_parsed = Vec::with_capacity(spec.messages.len());
        let mut new_index = HashMap::with_capacity(spec.messages.len());
        for (ix, msg) in spec.messages.into_iter().enumerate() {
            let blocks = if matches!(msg.role, ChatRole::Assistant) {
                self.message_index
                    .get(&msg.id)
                    .and_then(|&old_ix| {
                        let old = self.messages.get(old_ix)?;
                        (old.role == msg.role && old.markdown == msg.markdown)
                            .then(|| self.parsed.get(old_ix).cloned())
                            .flatten()
                    })
                    .unwrap_or_else(|| {
                        Arc::new(parse_safe_markdown_ast(
                            &msg.markdown,
                            &self.trusted_citations,
                            &self.blocked_images,
                        ))
                    })
            } else {
                Arc::new(Vec::new())
            };
            new_index.insert(msg.id.clone(), ix);
            new_parsed.push(blocks);
            new_messages.push(ChatMessageItem {
                id: msg.id.into(),
                role: msg.role,
                sender: msg.sender.into(),
                status: msg.status,
                markdown: msg.markdown,
            });
        }

        self.rev = spec.rev;
        self.submit_handler = spec.submit_handler;
        self.citation_handler = spec.citation_handler;
        self.composer_node_key = spec.composer_node_key;
        self.disabled = spec.disabled;
        self.messages = new_messages;
        self.parsed = new_parsed;
        self.message_index = new_index;

        let disabled = spec.disabled;
        self.composer.update(cx, |input, cx| {
            input.set_disabled(disabled, cx);
        });
        cx.notify();
        Ok(())
    }

    /// Validates and appends one message row to the transcript.
    pub fn push_message(
        &mut self,
        spec: ChatMessageSpec,
        cx: &mut Context<Self>,
    ) -> Result<usize, ChatPolicyError> {
        if self.messages.len() >= self.limits.max_messages {
            return Err(ChatPolicyError::MessageLimitExceeded {
                max: self.limits.max_messages,
            });
        }
        spec.validate(&self.limits)?;
        if self.message_index.contains_key(&spec.id) {
            return Err(ChatPolicyError::DuplicateMessageId { id: spec.id });
        }

        let idx = self.messages.len();
        let blocks = if matches!(spec.role, ChatRole::Assistant) {
            Arc::new(parse_safe_markdown_ast(
                &spec.markdown,
                &self.trusted_citations,
                &self.blocked_images,
            ))
        } else {
            Arc::new(Vec::new())
        };
        self.message_index.insert(spec.id.clone(), idx);
        self.parsed.push(blocks);
        self.messages.push(ChatMessageItem {
            id: spec.id.into(),
            role: spec.role,
            sender: spec.sender.into(),
            status: spec.status,
            markdown: spec.markdown,
        });
        self.rev = self.rev.saturating_add(1);
        cx.notify();
        Ok(idx)
    }

    /// Safely appends a streamed Markdown chunk to an existing streaming message.
    pub fn append_stream_chunk(
        &mut self,
        message_id: &str,
        chunk: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), ChatPolicyError> {
        if contains_nul(chunk) {
            return Err(ChatPolicyError::ContainsNulByte {
                field: "stream.chunk",
            });
        }
        if chunk.len() > self.limits.max_stream_chunk_bytes {
            return Err(ChatPolicyError::StreamChunkTooLarge {
                len: chunk.len(),
                max: self.limits.max_stream_chunk_bytes,
            });
        }
        let Some(&idx) = self.message_index.get(message_id) else {
            return Err(ChatPolicyError::UnknownMessage {
                id: message_id.to_owned(),
            });
        };
        let item = &mut self.messages[idx];
        if item.status != ChatStreamStatus::Streaming {
            return Err(ChatPolicyError::MessageNotStreaming {
                id: message_id.to_owned(),
            });
        }
        let next_len = item.markdown.len().checked_add(chunk.len()).ok_or(
            ChatPolicyError::MessageTooLarge {
                len: usize::MAX,
                max: self.limits.max_message_bytes,
            },
        )?;
        if next_len > self.limits.max_message_bytes {
            return Err(ChatPolicyError::MessageTooLarge {
                len: next_len,
                max: self.limits.max_message_bytes,
            });
        }
        if chunk.is_empty() {
            return Ok(());
        }
        item.markdown.push_str(chunk);
        if matches!(item.role, ChatRole::Assistant)
            && let Some(slot) = self.parsed.get_mut(idx)
        {
            *slot = Arc::new(parse_safe_markdown_ast(
                &item.markdown,
                &self.trusted_citations,
                &self.blocked_images,
            ));
        }
        self.rev = self.rev.saturating_add(1);
        cx.notify();
        Ok(())
    }

    /// Transitions a message's lifecycle status.
    pub fn set_message_status(
        &mut self,
        message_id: &str,
        status: ChatStreamStatus,
        cx: &mut Context<Self>,
    ) -> Result<(), ChatPolicyError> {
        if let ChatStreamStatus::Error { message } = &status
            && contains_nul(message)
        {
            return Err(ChatPolicyError::ContainsNulByte {
                field: "message.status.message",
            });
        }
        let Some(&idx) = self.message_index.get(message_id) else {
            return Err(ChatPolicyError::UnknownMessage {
                id: message_id.to_owned(),
            });
        };
        self.messages[idx].status = status;
        self.rev = self.rev.saturating_add(1);
        cx.notify();
        Ok(())
    }

    /// Validates and submits the current composer text as a [`ChatUiEvent`].
    pub fn submit_composer(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Option<ChatUiEvent>, ChatPolicyError> {
        if self.disabled {
            return Err(ChatPolicyError::ComposerDisabled);
        }
        let raw = self.composer.read(cx).text().to_owned();
        if contains_nul(&raw) {
            return Err(ChatPolicyError::ContainsNulByte { field: "composer" });
        }
        if raw.len() > self.limits.max_composer_bytes {
            return Err(ChatPolicyError::ComposerTooLarge {
                len: raw.len(),
                max: self.limits.max_composer_bytes,
            });
        }
        let trimmed = raw.trim().to_owned();
        if trimmed.is_empty() {
            return Ok(None);
        }

        let event = ChatUiEvent {
            handler: self.submit_handler.clone(),
            node_key: self.composer_node_key.clone(),
            kind: "submit".to_owned(),
            rev: self.rev,
            payload: ChatEventPayload::Submit { text: trimmed },
        };
        self.emit_event(event.clone());
        self.composer.update(cx, |input, cx| {
            input.set_text("", cx);
        });
        cx.notify();
        Ok(Some(event))
    }

    /// Simulates a link click through the exact trust filter used by `MarkdownRenderer::on_link`.
    pub fn activate_link_for_test(&self, message_id: &str, url: &str) -> bool {
        if let Some(target) = parse_trusted_citation_uri(url, &self.trusted_citations) {
            let event = ChatUiEvent {
                handler: self.citation_handler.clone(),
                node_key: message_id.to_owned(),
                kind: "press".to_owned(),
                rev: self.rev,
                payload: ChatEventPayload::CitationActivate { target },
            };
            self.emit_event(event);
            true
        } else {
            self.rejected_clicks.fetch_add(1, Ordering::SeqCst);
            false
        }
    }

    fn emit_event(&self, event: ChatUiEvent) {
        if let Some(sink) = &self.event_sink {
            sink(event.clone());
        }
        let mut guard = self.queued_events.lock().unwrap_or_else(|p| p.into_inner());
        guard.push(event);
    }

    #[allow(clippy::too_many_arguments)]
    fn render_message_row(
        item: &ChatMessageItem,
        parsed: &[MdBlock],
        rev: u64,
        rem_size: Pixels,
        citation_handler: String,
        trusted: Arc<TrustedCitations>,
        event_sink: Option<EventSink>,
        queued_events: Arc<Mutex<Vec<ChatUiEvent>>>,
        blocked_images: BlockedImageLog,
        rejected_clicks: Arc<AtomicUsize>,
        cx: &gpui::App,
    ) -> impl IntoElement {
        let is_streaming = matches!(item.status, ChatStreamStatus::Streaming);
        let node_key = item.id.to_string();

        let body = if matches!(item.role, ChatRole::Assistant) {
            if is_streaming && parsed.is_empty() && item.markdown.trim().is_empty() {
                StreamingCursor::new(SharedString::from(format!("cur-{}", item.id)))
                    .into_any_element()
            } else {
                let empty_previews: Arc<BTreeMap<String, CitationPreview>> =
                    Arc::new(BTreeMap::new());
                let dummy_seq = Arc::new(AtomicU64::new(0));
                let dummy_queue = Arc::new(Mutex::new(Vec::new()));
                let no_sink = None;
                let trusted_click = trusted.clone();
                let on_citation: CitationHandler =
                    Arc::new(move |target: SafeCitationTarget, _cx: &mut gpui::App| {
                        if !trusted_click.allows(&target) {
                            rejected_clicks.fetch_add(1, Ordering::SeqCst);
                            return;
                        }
                        let event = ChatUiEvent {
                            handler: citation_handler.clone(),
                            node_key: node_key.clone(),
                            kind: "press".to_owned(),
                            rev,
                            payload: ChatEventPayload::CitationActivate { target },
                        };
                        if let Some(sink) = &event_sink {
                            sink(event.clone());
                        }
                        let mut guard = queued_events.lock().unwrap_or_else(|p| p.into_inner());
                        guard.push(event);
                    });
                let mut rctx = RichRenderCtx {
                    id_prefix: item.id.as_ref(),
                    rev,
                    rem_size,
                    streaming: is_streaming,
                    trusted: &trusted,
                    citation_previews: &empty_previews,
                    next_seq: &dummy_seq,
                    event_sink: &no_sink,
                    queued_events: &dummy_queue,
                    on_citation: Some(on_citation),
                    widget_host: None,
                    counter: 0,
                    pieces: Vec::new(),
                    span: None,
                    lead: String::new(),
                };
                render_safe_markdown_ast(parsed, &mut rctx, cx)
            }
        } else {
            let sanitized = sanitize_untrusted_markdown(&item.markdown, &trusted, &blocked_images);
            let trusted_for_click = trusted.clone();
            if is_streaming && sanitized.is_empty() {
                StreamingCursor::new(SharedString::from(format!("cur-{}", item.id)))
                    .into_any_element()
            } else {
                MarkdownRenderer::new(SharedString::from(format!("md-{}", item.id)), sanitized)
                    .text_size(TextSize::Sm)
                    .code(|id, lang, code| {
                        let block = CodeBlock::new(id, code);
                        match lang {
                            Some(l) => block.language(l),
                            None => block,
                        }
                        .into_any_element()
                    })
                    .on_link(move |url, _window, _cx| {
                        // Defense in depth: never invoke `cx.open_url`.
                        if let Some(target) = parse_trusted_citation_uri(url, &trusted_for_click) {
                            let event = ChatUiEvent {
                                handler: citation_handler.clone(),
                                node_key: node_key.clone(),
                                kind: "press".to_owned(),
                                rev,
                                payload: ChatEventPayload::CitationActivate { target },
                            };
                            if let Some(sink) = &event_sink {
                                sink(event.clone());
                            }
                            let mut guard = queued_events.lock().unwrap_or_else(|p| p.into_inner());
                            guard.push(event);
                        } else {
                            rejected_clicks.fetch_add(1, Ordering::SeqCst);
                        }
                    })
                    .into_any_element()
            }
        };

        let row = match item.role {
            ChatRole::User => MessageBubble::new(Role::User)
                .child(body)
                .into_any_element(),
            ChatRole::Assistant => div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(body)
                .into_any_element(),
            ChatRole::Note => div()
                .w_full()
                .min_w_0()
                .opacity(0.7)
                .child(body)
                .into_any_element(),
        };

        match &item.status {
            ChatStreamStatus::Error { message } => div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(row)
                .child(Alert::new(
                    SharedString::from(format!("err-{}", item.id)),
                    Severity::Danger,
                    sanitize_display_text(message, 160, false),
                ))
                .into_any_element(),
            _ => row,
        }
    }
}

impl Render for PluginChatView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity().clone();
        let count = self.messages.len();
        let bg = cx.theme().colors.bg;
        let weak = cx.entity().downgrade();

        div()
            .id("plugin-chat-root")
            .size_full()
            .flex()
            .flex_col()
            .min_h(px(0.))
            .bg(bg)
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .px(px(10.))
                    .py(px(6.))
                    .child(MessageList::new(
                        "plugin-chat-messages",
                        count,
                        move |ix, window, cx| {
                            let this = view.read(cx);
                            let Some(item) = this.messages.get(ix) else {
                                return div().into_any_element();
                            };
                            let parsed = this
                                .parsed
                                .get(ix)
                                .map(|b| b.as_slice())
                                .unwrap_or(&[]);
                            div()
                                .pb(px(10.))
                                .child(Self::render_message_row(
                                    item,
                                    parsed,
                                    this.rev,
                                    window.rem_size(),
                                    this.citation_handler.clone(),
                                    this.trusted_citations.clone(),
                                    this.event_sink.clone(),
                                    this.queued_events.clone(),
                                    this.blocked_images.clone(),
                                    this.rejected_clicks.clone(),
                                    cx,
                                ))
                                .into_any_element()
                        },
                    )),
            )
            .child(
                div()
                    .flex_none()
                    .px(px(10.))
                    .pb(px(10.))
                    .child(PromptInput::new(
                        "chat",
                        &self.composer,
                        move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                let _ = this.submit_composer(window, cx);
                            });
                        },
                    )),
            )
    }
}
