use serde_json::{Value, json};

use super::*;

fn plain(locale: &str) -> Subtitles {
    Subtitles::for_style("<style/>", locale).0
}

fn changed(rule: Subtitles, item: Value) -> Value {
    let Value::Object(mut item) = item else {
        panic!("not an item: {item}");
    };
    rule.apply(&mut item);
    Value::Object(item)
}

fn title(locale: &str, item: Value) -> String {
    changed(plain(locale), item)["title"].as_str().unwrap_or_default().to_owned()
}

#[test]
fn only_apa_and_styles_like_it_have_capital_subtitles() {
    for id in [
        "apa",
        "http://www.zotero.org/styles/apa",
        "http://www.zotero.org/styles/apa-6th-edition",
        "http://www.zotero.org/styles/academy-of-management-review",
        "https://example.org/freshwater-science",
    ] {
        assert!(applies_to(id), "{id}");
    }
    for id in ["", "apa/", "apasoft", "my-apa", "http://www.zotero.org/styles/vancouver", "http://apa/ieee"] {
        assert!(!applies_to(id), "{id}");
    }
}

/// The right side is what Zotero 11.0.1 makes of the left side.
#[test]
fn subtitles_get_the_capitals_of_zotero() {
    for (before, after) in [
        ("Sleep and memory: a five-year study", "Sleep and memory: A five-year study"),
        // With one subtitle the first word stays; otherwise every part gets a capital.
        ("foo: bar", "foo: Bar"),
        ("foo bar", "Foo bar"),
        ("foo: bar: baz", "Foo: Bar: Baz"),
        // Separators.
        ("Foo. a bar", "Foo. A bar"),
        ("Foo? a bar", "Foo? A bar"),
        ("Foo! a bar. b baz", "Foo! A bar. B baz"),
        ("Foo - bar", "Foo—Bar"),
        ("Foo -- bar", "Foo—Bar"),
        ("Foo—bar", "Foo—Bar"),
        ("Foo – bar", "Foo – bar"),
        ("Foo:bar", "Foo:bar"),
        ("Foo : bar", "Foo: Bar"),
        ("Foo: ", "Foo: "),
        ("Vitamin C: a review", "Vitamin C: a review"),
        ("J. Smith: a life", "J. Smith: A life"),
        // Words that stay as they are.
        ("Foo: eLife", "Foo: eLife"),
        ("Foo: 5-year study", "Foo: 5-year study"),
        ("Foo: α", "Foo: α"),
        ("Foo: β-blockers", "Foo: β-blockers"),
        ("Foo: 研究", "Foo: 研究"),
        ("Foo: دراسة", "Foo: دراسة"),
        ("Foo: исследование", "Foo: Исследование"),
        // Markup.
        ("Foo: <i>bar</i> baz", "Foo: <i>Bar</i> baz"),
        ("Foo: <span class=\"nocase\">bar</span> baz", "Foo: <span class=\"nocase\">bar</span> baz"),
        ("Foo: <sup>a</sup>bar", "Foo: <sup>a</sup>bar"),
        ("Foo: <sc>bar</sc> baz", "Foo: <sc>bar</sc> baz"),
        // Quotation marks.
        ("Foo: “quality” in care", "Foo: “Quality” in care"),
        ("Foo: “quality in care", "Foo: “quality in care"),
        ("Foo: \"quality\" in care", "Foo: \"quality\" in care"),
        ("Foo: 'quality' in care", "Foo: 'quality' in care"),
        ("Foo: <i>“quality”</i>", "Foo: <i>“Quality”</i>"),
        ("Foo: (a study)", "Foo: (A study)"),
    ] {
        assert_eq!(title("en-US", json!({"title": before})), after, "{before}");
    }
}

#[test]
fn language_and_short_title_change_the_result_as_in_zotero() {
    for (locale, item, after) in [
        ("fr-FR", json!({"title": "Foo: bar"}), "Foo\u{202f}: Bar"),
        ("fr-FR", json!({"title": "Foo? bar: baz"}), "Foo\u{202f}? Bar\u{202f}: Baz"),
        ("fr-FR", json!({"title": "Foo? bar: baz", "title-short": "Foo?"}), "Foo? Bar: baz"),
        ("en-US", json!({"title": "Foo: istanbul", "language": "tr-TR"}), "Foo: İstanbul"),
        ("tr-TR", json!({"title": "Foo: istanbul"}), "Foo: İstanbul"),
        ("tr-TR", json!({"title": "Foo: istanbul", "language": "en"}), "Foo: Istanbul"),
        ("en-US", json!({"title": "Foo: ένα", "language": "el"}), "Foo: Ενα"),
        // The short title says which separator counts.
        ("en-US", json!({"title": "foo: bar: baz", "title-short": "FOO"}), "foo: Bar: baz"),
        ("en-US", json!({"title": "foo: bar: baz", "title-short": "Other"}), "Foo: Bar: Baz"),
        ("en-US", json!({"title": "foo: bar", "title-short": "foo: bar"}), "Foo: Bar"),
    ] {
        assert_eq!(title(locale, item.clone()), after, "{locale} {item}");
    }
}

#[test]
fn places_with_a_case_of_their_own_get_the_unchanged_title() {
    let style = r#"<style><text variable="container-title"/><text text-case="title" variable="container-title"/>
        <text form="short" variable="title" text-case="title"/></style>"#;
    let (rule, xml) = Subtitles::for_style(style, "en-US");
    let xml = xml.expect("a changed style");
    assert!(xml.contains(r#"<text variable="container-title"/><text form="short" text-case="title" variable="container-title"/>"#));

    let item = changed(
        rule,
        json!({"title": "About us - foo", "container-title": "Acta - series b", "container-title-short": "Acta B"}),
    );
    assert_eq!(item["container-title"], "Acta—Series b");
    assert_eq!(item["container-title-short"], "Acta - series b");
    assert_eq!(item["title"], "About us—Foo");
    assert_eq!(item["title-short"], "About us - foo");

    // No container: its short form does not appear instead. A plain colon needs no second title.
    let item = changed(rule, json!({"title": "Foo: bar", "container-title-short": "Acta B"}));
    assert_eq!(item, json!({"title": "Foo: Bar"}));
}
