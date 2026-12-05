//! P18 reader controls: scroll modes, spreads, layout, keys, and page
//! operations written into the PDF file.
//!
//! A tiny two-level page tree is generated here, so Rotate Pages and Delete
//! Pages are exercised end to end: the edited bytes are re-parsed (the document
//! the reader re-opens) and the page count and per-page `/Rotate` are asserted.

use zn_ui_reader::controls::{
    build_layout, delete_pages_in_pdf, pdf_page_count, pdf_page_rotations, print_command,
    reader_key, rotate_pages_in_pdf, unit_of, unit_starts, ReaderKey, ScrollMode, SpreadMode,
};

/// Build a classic-xref PDF with `pages` letter pages and a flat page tree.
fn mini_pdf(pages: usize) -> Vec<u8> {
    assert!(pages > 0);
    let mut bodies: Vec<(u32, Vec<u8>)> = Vec::new();
    let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", 3 + i)).collect();
    bodies.push((1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()));
    bodies.push((
        2,
        format!(
            "<< /Type /Pages /Kids [ {} ] /Count {pages} >>",
            kids.join(" ")
        )
        .into_bytes(),
    ));
    for i in 0..pages {
        bodies.push((
            3 + i as u32,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_vec(),
        ));
    }

    let mut out: Vec<u8> = b"%PDF-1.7\n".to_vec();
    let mut offsets: Vec<(u32, usize)> = Vec::new();
    for (num, body) in &bodies {
        offsets.push((*num, out.len()));
        out.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", bodies.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for (_, offset) in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            bodies.len() + 1
        )
        .as_bytes(),
    );
    out
}

#[test]
fn rotate_page_is_written_and_reopened_rotated() {
    let bytes = mini_pdf(3);
    let rotated = rotate_pages_in_pdf(&bytes, &[1], 1).expect("rotate page 2");
    assert_eq!(pdf_page_rotations(&rotated), Some(vec![0, 90, 0]));

    // A second quarter turn adds up, and rotating back clears /Rotate.
    let twice = rotate_pages_in_pdf(&rotated, &[1], 1).expect("rotate page 2 again");
    assert_eq!(pdf_page_rotations(&twice), Some(vec![0, 180, 0]));
    let back = rotate_pages_in_pdf(&twice, &[1], -2).expect("rotate page 2 back");
    assert_eq!(pdf_page_rotations(&back), Some(vec![0, 0, 0]));
    assert_eq!(pdf_page_count(&back), Some(3));

    // Rotate acts on every page given, and 450° is 90°.
    let many = rotate_pages_in_pdf(&bytes, &[0, 2], 5).expect("rotate pages 1 and 3");
    assert_eq!(pdf_page_rotations(&many), Some(vec![90, 0, 90]));
}

#[test]
fn delete_page_removes_it_and_keeps_the_rest() {
    let bytes = mini_pdf(3);
    let (out, mapping) = delete_pages_in_pdf(&bytes, &[1]).expect("delete page 2");
    assert_eq!(mapping, vec![Some(0), None, Some(1)]);
    assert_eq!(pdf_page_count(&out), Some(2));

    // Rotating the new page 2 touches the old page 3.
    let out = rotate_pages_in_pdf(&out, &[1], 1).expect("rotate the new page 2");
    assert_eq!(pdf_page_rotations(&out), Some(vec![0, 90]));
}

#[test]
fn delete_keeps_rotations_of_surviving_pages() {
    let bytes = mini_pdf(3);
    let bytes = rotate_pages_in_pdf(&bytes, &[2], 1).expect("rotate page 3");
    let (out, mapping) = delete_pages_in_pdf(&bytes, &[0]).expect("delete page 1");
    assert_eq!(mapping, vec![None, Some(0), Some(1)]);
    assert_eq!(pdf_page_count(&out), Some(2));
    assert_eq!(pdf_page_rotations(&out), Some(vec![0, 90]));
}

#[test]
fn delete_refuses_to_remove_every_page() {
    let bytes = mini_pdf(2);
    assert!(delete_pages_in_pdf(&bytes, &[0, 1]).is_err());
    // An out-of-range page is ignored rather than failing.
    let (out, mapping) = delete_pages_in_pdf(&bytes, &[9]).expect("ignore a missing page");
    assert_eq!(mapping, vec![Some(0), Some(1)]);
    assert_eq!(pdf_page_count(&out), Some(2));
}

#[test]
fn layout_applies_the_stored_scroll_mode_and_spread() {
    let sizes = |_| (612.0f32, 792.0f32);
    let vertical = build_layout(
        4,
        ScrollMode::from_pref("vertical"),
        SpreadMode::from_pref("none"),
        900.0,
        16.0,
        12.0,
        14.0,
        |p| p,
        |p| sizes(p).0,
        |p| sizes(p).1,
    );
    assert_eq!(vertical.rows, vec![vec![0], vec![1], vec![2], vec![3]]);

    let odd = build_layout(
        4,
        ScrollMode::from_pref("vertical"),
        SpreadMode::from_pref("odd"),
        900.0,
        16.0,
        12.0,
        14.0,
        |p| p,
        |p| sizes(p).0,
        |p| sizes(p).1,
    );
    assert_eq!(odd.rows, vec![vec![0, 1], vec![2, 3]]);

    let even = build_layout(
        4,
        ScrollMode::from_pref("vertical"),
        SpreadMode::from_pref("even"),
        900.0,
        16.0,
        12.0,
        14.0,
        |p| p,
        |p| sizes(p).0,
        |p| sizes(p).1,
    );
    assert_eq!(even.rows, vec![vec![0], vec![1, 2], vec![3]]);

    // Wrapped packs two 612 px pages into a 1400 px viewport.
    let wrapped = build_layout(
        4,
        ScrollMode::from_pref("wrapped"),
        SpreadMode::from_pref("none"),
        1400.0,
        16.0,
        12.0,
        14.0,
        |p| p,
        |p| sizes(p).0,
        |p| sizes(p).1,
    );
    assert_eq!(wrapped.rows, vec![vec![0, 1], vec![2, 3]]);

    // Horizontal scrolls the same rows sideways.
    let horizontal = build_layout(
        4,
        ScrollMode::from_pref("horizontal"),
        SpreadMode::from_pref("odd"),
        900.0,
        16.0,
        12.0,
        14.0,
        |p| p,
        |p| sizes(p).0,
        |p| sizes(p).1,
    );
    assert!(horizontal.scroll.is_horizontal());
    assert_eq!(horizontal.rows, vec![vec![0, 1], vec![2, 3]]);
    assert!(horizontal.total > 0.0);
    assert_eq!(unit_starts(4, SpreadMode::Odd), vec![0, 2]);
    assert_eq!(unit_of(4, SpreadMode::Odd, 3), (2, 4));
}

#[test]
fn keys_move_pages_zoom_and_print() {
    // Arrows and PageUp/PageDown move the view; Home/End go to the first/last row.
    assert_eq!(
        reader_key("pagedown", false, false, false),
        Some(ReaderKey::ScrollPages(1))
    );
    assert_eq!(
        reader_key("pageup", false, false, false),
        Some(ReaderKey::ScrollPages(-1))
    );
    assert_eq!(
        reader_key("space", false, false, false),
        Some(ReaderKey::ScrollPages(1))
    );
    assert_eq!(
        reader_key("space", false, true, false),
        Some(ReaderKey::ScrollPages(-1))
    );
    assert_eq!(
        reader_key("down", false, false, false),
        Some(ReaderKey::ScrollStep(1))
    );
    assert_eq!(
        reader_key("home", false, false, false),
        Some(ReaderKey::FirstRow)
    );
    assert_eq!(
        reader_key("end", false, false, false),
        Some(ReaderKey::LastRow)
    );

    // Ctrl/Cmd zoom, fit, go to page, rotate and print.
    assert_eq!(reader_key("+", true, false, false), Some(ReaderKey::ZoomIn));
    assert_eq!(
        reader_key("-", true, false, false),
        Some(ReaderKey::ZoomOut)
    );
    assert_eq!(
        reader_key("0", true, false, false),
        Some(ReaderKey::FitWidth)
    );
    assert_eq!(
        reader_key("g", true, false, false),
        Some(ReaderKey::NextPage)
    );
    assert_eq!(
        reader_key("g", true, true, false),
        Some(ReaderKey::PreviousPage)
    );
    assert_eq!(
        reader_key("]", true, false, false),
        Some(ReaderKey::RotateDoc(90))
    );
    assert_eq!(
        reader_key("]", true, true, false),
        Some(ReaderKey::RotatePage(90))
    );
    assert_eq!(reader_key("p", true, false, false), Some(ReaderKey::Print));

    // A plain letter is not a reader key.
    assert_eq!(reader_key("a", false, false, false), None);
}

#[test]
fn print_uses_the_platform_dialog_and_skips_the_sample() {
    assert!(print_command(None, false).is_none());
    assert!(print_command(Some("C:\\docs\\paper.pdf"), true).is_none());
    let cmd = print_command(Some("C:\\docs\\paper.pdf"), false).expect("a print command");
    assert!(!cmd.description.is_empty());
    #[cfg(target_os = "windows")]
    {
        assert_eq!(cmd.program, "powershell");
        assert!(cmd.args.iter().any(|a| a.contains("-Verb Print")));
    }
    #[cfg(target_os = "macos")]
    {
        assert_eq!(cmd.program, "open");
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        assert_eq!(cmd.program, "xdg-open");
    }
}
