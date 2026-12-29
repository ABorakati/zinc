//! Headless GPUI surface and security tests for `PluginChatView` (Ely GPUI).

#![cfg(not(target_arch = "wasm32"))]

use std::sync::{Arc, Mutex};

use gpui::{
    AppContext as _, ClickTiming, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, TestAppContext,
    Window, div, px, size,
};
use zn_chat_ui::{
    BlockedImageLog, ChatEventPayload, ChatLimits, ChatMessageSpec, ChatPolicyError, ChatRole,
    ChatStreamStatus, ChatUiEvent, ChatViewSpec, PluginChatConfig, PluginChatView,
    SafeCitationTarget, TrustedCitations, parse_safe_citation_uri, parse_trusted_citation_uri,
    sanitize_untrusted_markdown,
};

#[test]
fn citation_uri_and_trust_allowlist_fail_closed() {
    let empty = TrustedCitations::empty();
    assert!(empty.is_empty());
    assert_eq!(
        parse_trusted_citation_uri("cite:ABCD1234#p=12", &empty),
        None
    );

    let mut trusted = TrustedCitations::from_keys(["ABCD1234", "badkey", "lowercase"]);
    assert_eq!(trusted.len(), 1);
    assert!(!trusted.insert_key("SHORT"));
    assert!(trusted.insert_key("ZX90PQ12"));

    assert_eq!(
        parse_trusted_citation_uri("cite:ABCD1234#p=12", &trusted),
        Some(SafeCitationTarget {
            item_key: "ABCD1234".into(),
            locator: Some("p=12".into()),
        })
    );
    assert_eq!(
        parse_trusted_citation_uri("cite:FAKE9999#p=1", &trusted),
        None
    );
    assert_eq!(
        parse_safe_citation_uri("cite:FAKE9999#p=1").map(|t| t.canonical_uri()),
        Some("cite:FAKE9999#p=1".into())
    );

    for bad in [
        "https://example.com",
        "http://127.0.0.1:23119",
        "file:///C:/Windows/win.ini",
        "javascript:alert(1)",
        "data:text/html,<h1>x</h1>",
        "cite:abcd1234",
        "cite:SHORT",
        "cite:TOOLONG123",
        "cite:ABCD1234#p=12;drop",
        "cite:ABCD1234#p=1234567",
        "cite:ABCD1234#p=",
        "cite:ABCD1234#../../etc",
        "cite:ABCD1234\n",
        " cite:ABCD1234",
        "cite:ABCD1234#p=1\0",
    ] {
        assert_eq!(parse_safe_citation_uri(bad), None, "must reject {bad:?}");
    }
}

#[test]
fn markdown_sanitizer_strips_html_images_and_untrusted_links() {
    let trusted = TrustedCitations::from_keys(["ABCD1234"]);
    let log = BlockedImageLog::new(16);
    let raw = "\
Trusted [Smith 2024](cite:ABCD1234#p=12) and fake [Bad](cite:FAKE9999#p=1).\n\
External [Web](https://evil.invalid) and autolink <https://auto.invalid>.\n\
HTML <script>alert(1)</script> <img src=\"https://evil.invalid/x.png\"> <a href=\"cite:ABCD1234\">Spoof</a>.\n\
Images ![remote](https://evil.invalid/pixel.png) ![inline](data:image/png;base64,iVBORw0KGgo=).\n\
Ref [Bad Ref][r]\n\n[r]: https://evil.invalid\n";
    let clean = sanitize_untrusted_markdown(raw, &trusted, &log);
    assert!(clean.contains("[Smith 2024](cite:ABCD1234#p=12)"));
    assert!(!clean.contains("cite:FAKE9999"));
    assert!(!clean.contains("](https://evil.invalid)"));
    assert!(!clean.contains("pixel.png"));
    assert!(!clean.contains("data:image/png"));
    assert!(!clean.contains("[r]:"));
    assert!(clean.contains("\\<script>"));
    assert!(clean.contains("\\<a href="));
    assert!(clean.contains("\\<img"));
    assert!(clean.contains("\\<https://auto.invalid>"));
    // Every '<' outside fenced code blocks must be backslash-escaped.
    let bytes = clean.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'<' {
            assert!(
                idx > 0 && bytes[idx - 1] == b'\\',
                "unescaped '<' at byte {idx} in: {clean}"
            );
        }
    }
    assert!(clean.contains("Bad Ref"));
    assert!(
        log.samples()
            .iter()
            .any(|u| u == "https://evil.invalid/pixel.png")
    );
    assert!(
        log.samples()
            .iter()
            .any(|u| u.starts_with("data:image/png;base64,"))
    );
    assert!(
        !log.samples()
            .iter()
            .any(|u| u == "https://evil.invalid/x.png")
    );
}

#[test]
fn blocked_image_log_is_bounded() {
    let log = BlockedImageLog::new(2);
    log.record("https://a.invalid/1.png");
    log.record("https://a.invalid/1.png");
    log.record("https://a.invalid/2.png");
    log.record("https://a.invalid/3.png");

    assert_eq!(log.total_blocked(), 4);
    assert_eq!(log.samples().len(), 2);
}

#[test]
fn event_serializes_to_wit_ui_event_shape() {
    let ev = ChatUiEvent {
        handler: "chat.citation".into(),
        node_key: "msg-1".into(),
        kind: "press".into(),
        rev: 9,
        payload: ChatEventPayload::CitationActivate {
            target: SafeCitationTarget {
                item_key: "ABCD1234".into(),
                locator: Some("p=4".into()),
            },
        },
    };
    let json = ev.to_wit_ui_event_json();
    assert_eq!(json["handler"], "chat.citation");
    assert_eq!(json["nodeKey"], "msg-1");
    assert_eq!(json["kind"], "press");
    assert_eq!(json["rev"], 9);
    assert_eq!(json["payload"]["value"]["text"], "cite:ABCD1234#p=4");
    assert_eq!(json["payload"]["citation"]["itemKey"], "ABCD1234");
}

#[test]
fn spec_validation_enforces_limits_and_rejects_bad_inputs() {
    let limits = ChatLimits {
        max_messages: 2,
        max_message_bytes: 16,
        max_stream_chunk_bytes: 8,
        max_composer_bytes: 10,
        max_id_bytes: 16,
        max_blocked_uris: 4,
    };

    let dup = ChatViewSpec {
        messages: vec![
            ChatMessageSpec::new("m1", ChatRole::User, "You", "hi"),
            ChatMessageSpec::new("m1", ChatRole::Assistant, "AI", "hello"),
        ],
        ..Default::default()
    };
    assert!(matches!(
        dup.validate(&limits),
        Err(ChatPolicyError::DuplicateMessageId { .. })
    ));

    let too_many = ChatViewSpec {
        messages: vec![
            ChatMessageSpec::new("m1", ChatRole::User, "You", "a"),
            ChatMessageSpec::new("m2", ChatRole::User, "You", "b"),
            ChatMessageSpec::new("m3", ChatRole::User, "You", "c"),
        ],
        ..Default::default()
    };
    assert!(matches!(
        too_many.validate(&limits),
        Err(ChatPolicyError::MessageLimitExceeded { max: 2 })
    ));
}

#[gpui::test]
fn composer_submit_is_broker_authoritative_and_supports_text_selection(cx: &mut TestAppContext) {
    cx.update(ely_core::init_for_tests);
    let sink_events = Arc::new(Mutex::new(Vec::new()));
    let sink_clone = sink_events.clone();

    let (view, handle) = {
        let mut out = None;
        let handle = cx.open_window(size(px(640.), px(480.)), |window, cx| {
            let e = cx.new(|cx| {
                PluginChatView::new(
                    window,
                    cx,
                    PluginChatConfig {
                        event_sink: Some(Arc::new(move |ev| {
                            sink_clone.lock().unwrap().push(ev);
                        })),
                        ..Default::default()
                    },
                )
            });
            out = Some(e);
            out.clone().unwrap().read(cx);
            struct Wrap(Entity<PluginChatView>);
            impl Render for Wrap {
                fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                    self.0.clone()
                }
            }
            Wrap(out.clone().unwrap())
        });
        (out.unwrap(), handle)
    };

    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |v, cx| {
            v.composer().update(cx, |input, cx| {
                input.set_text("Summarize Smith 2024", cx);
                input.select(0..9, cx);
                assert_eq!(input.selection(), 0..9);
                assert_eq!(input.text(), "Summarize Smith 2024");
            });
            let ev = v.submit_composer(window, cx).unwrap().unwrap();
            assert_eq!(ev.handler, "chat.submit");
            assert_eq!(v.message_count(), 0, "must not fabricate user bubble");
            assert_eq!(v.composer().read(cx).text(), "");
        });
    })
    .unwrap();
    assert_eq!(sink_events.lock().unwrap().len(), 1);
}

#[gpui::test]
fn streaming_limits_deep_nesting_and_citation_trust_in_ely_view(cx: &mut TestAppContext) {
    cx.update(ely_core::init_for_tests);
    let limits = ChatLimits {
        max_message_bytes: 512,
        max_stream_chunk_bytes: 128,
        ..Default::default()
    };
    let trusted = TrustedCitations::from_keys(["ABCD1234"]);

    let (view, handle) = {
        let mut out = None;
        let handle = cx.open_window(size(px(640.), px(480.)), |window, cx| {
            let e = cx.new(|cx| {
                PluginChatView::new(
                    window,
                    cx,
                    PluginChatConfig {
                        limits,
                        trusted_citations: trusted,
                        event_sink: None,
                    },
                )
            });
            out = Some(e.clone());
            struct Wrap(Entity<PluginChatView>);
            impl Render for Wrap {
                fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                    self.0.clone()
                }
            }
            Wrap(e)
        });
        (out.unwrap(), handle)
    };

    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |v, cx| {
            v.push_message(
                ChatMessageSpec::new("a-1", ChatRole::Assistant, "Assistant", "Finding **im")
                    .with_status(ChatStreamStatus::Streaming),
                cx,
            )
            .unwrap();
            v.append_stream_chunk(
                "a-1",
                "portant** ![remote](https://evil.invalid/a.png) ![d](data:image/png;base64,AA==)",
                cx,
            )
            .unwrap();
            assert!(matches!(
                v.append_stream_chunk("a-1", &"x".repeat(200), cx),
                Err(ChatPolicyError::StreamChunkTooLarge { .. })
            ));
            v.set_message_status("a-1", ChatStreamStatus::Complete, cx)
                .unwrap();

            // Deep blockquote nesting (> 32) is capped cleanly and renders.
            let deep = format!("{}deep leaf", "> ".repeat(80));
            v.push_message(
                ChatMessageSpec::new("a-deep", ChatRole::Assistant, "Assistant", &deep),
                cx,
            )
            .unwrap();

            assert!(v.activate_link_for_test("a-1", "cite:ABCD1234#p=12"));
            assert!(!v.activate_link_for_test("a-1", "cite:FAKE9999#p=1"));
            assert!(!v.activate_link_for_test("a-1", "https://evil.invalid"));
            assert_eq!(v.rejected_click_count(), 2);

            v.set_trusted_citations(TrustedCitations::empty(), cx);
            assert!(!v.activate_link_for_test("a-1", "cite:ABCD1234#p=12"));
        });
        let _ = window.draw(cx);
    })
    .unwrap();

    cx.update_window(handle.into(), |_, _, cx| {
        let v = view.read(cx);
        let samples = v.blocked_image_samples();
        assert!(samples.iter().any(|u| u == "https://evil.invalid/a.png"));
        assert!(
            samples
                .iter()
                .any(|u| u.starts_with("data:image/png;base64,"))
        );
    })
    .unwrap();
}

#[gpui::test]
fn embeds_without_external_root_on_patched_gpui(cx: &mut TestAppContext) {
    cx.update(ely_core::init_for_tests);

    struct HostShell {
        chat: Entity<PluginChatView>,
    }

    impl Render for HostShell {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let marker = div()
                .id("zinc-patched-gpui-marker")
                .click_timing(ClickTiming::Press)
                .on_click(|_, _, _| {})
                .h(px(1.))
                .w(px(1.));
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(marker)
                .child(div().flex_1().min_h(px(0.)).child(self.chat.clone()))
        }
    }

    let handle = cx.open_window(size(px(640.), px(480.)), |window, cx| {
        let chat = cx.new(|cx| {
            PluginChatView::new(
                window,
                cx,
                PluginChatConfig {
                    trusted_citations: TrustedCitations::from_keys(["ABCD1234"]),
                    ..Default::default()
                },
            )
        });
        HostShell { chat }
    });

    cx.update_window(handle.into(), |_, window, cx| {
        let _ = window.draw(cx);
    })
    .unwrap();
}
