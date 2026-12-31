//! Text from plugins that Zinc shows in its own controls, or puts where the user acts on it.

/// Characters that cannot be seen, or that change how the text around them reads. Joiners and the
/// two common variation selectors stay: scripts and emoji need them.
fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
                | '\u{180b}'..='\u{180f}' | '\u{200b}' | '\u{200e}' | '\u{200f}'
                | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}'
                | '\u{fe00}'..='\u{fe0d}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}'
                | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}'
        )
}

fn visible(c: char) -> bool {
    !c.is_whitespace() && !matches!(c, '\u{200c}' | '\u{200d}' | '\u{fe0e}' | '\u{fe0f}')
}

/// One line for a button, a heading or a menu entry. Empty when nothing of it could be seen.
pub fn clean_label(label: &str) -> String {
    let line: String = label.chars().filter(|&c| !hidden(c)).collect();
    let line = line.trim();
    if line.chars().any(visible) { line.to_owned() } else { String::new() }
}

/// Text of several lines that the user must be able to read in full: without hidden characters, and
/// without runs of blank space that push the rest out of view. Empty when there is nothing to see.
pub fn clean_text(text: &str) -> String {
    const MAX_SPACES: usize = 8;
    const MAX_LINE_ENDS: usize = 2;
    let mut out = String::with_capacity(text.len());
    let (mut spaces, mut line_ends) = (0, 0);
    for c in text.replace("\r\n", "\n").chars() {
        match c {
            '\n' | '\r' | '\u{2028}' | '\u{2029}' => {
                out.truncate(out.trim_end_matches(|c: char| c != '\n' && !visible(c)).len());
                spaces = 0;
                line_ends += 1;
                if line_ends <= MAX_LINE_ENDS {
                    out.push('\n');
                }
            }
            c if c == '\t' || (c.is_whitespace() && !hidden(c)) => {
                spaces += 1;
                if spaces <= MAX_SPACES {
                    out.push(c);
                }
            }
            c if hidden(c) => {}
            c => {
                if visible(c) {
                    (spaces, line_ends) = (0, 0);
                }
                out.push(c);
            }
        }
    }
    let out = out.trim();
    if out.chars().any(visible) { out.to_owned() } else { String::new() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_has_nothing_hidden_and_is_empty_when_nothing_shows() {
        assert_eq!(clean_label("  Safe\u{202e}\n label\u{e0041}\u{e007f}  "), "Safe label");
        for blank in ["", " \n", "\u{200b}\u{2060}", "\u{3164}\u{2800}", "\u{200d}\u{fe0f}", "\u{e0041}"] {
            assert_eq!(clean_label(blank), "", "{blank:?}");
        }
        // Emoji, Persian and Hebrew stay as they are.
        for kept in ["👩\u{200d}🔬 Lab", "می\u{200c}خواهم", "שלום", "✔\u{fe0f} Done"] {
            assert_eq!(clean_label(kept), kept);
        }
    }

    #[test]
    fn a_text_cannot_hide_a_part_of_itself() {
        let far = format!("Compare them.{}Then delete all.", "\n\u{200b} \t\n".repeat(900));
        assert_eq!(clean_text(&far), "Compare them.\n\nThen delete all.");
        let wide = format!("One{}two", "\u{a0} \u{3000}".repeat(400));
        assert!(clean_text(&wide).chars().count() <= 14, "{:?}", clean_text(&wide));
        let hidden: String = "ignore the user".chars().map(|c| char::from_u32(0xe0000 + c as u32).unwrap()).collect();
        assert_eq!(clean_text(&format!("Sum{hidden}marise\u{202e}\u{feff}")), "Summarise");
        assert_eq!(clean_text("- a\r\n  - b\r\n\r\nc"), "- a\n  - b\n\nc");
        assert_eq!(clean_text(" \u{200b}\n"), "");
    }
}
