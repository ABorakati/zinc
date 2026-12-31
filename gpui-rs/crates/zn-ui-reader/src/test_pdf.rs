//! Small PDFs made up for tests.

/// A PDF of 612 x 792 pt pages, one per content stream. `F1` is Helvetica. `F2` is a font whose
/// characters mean the pairs in `letters`, for scripts the standard fonts do not have.
pub(crate) fn pdf_with_pages(contents: &[String], letters: &[(u8, &str)]) -> Vec<u8> {
    let mut bodies: Vec<Vec<u8>> = Vec::new();
    let kids: String = (0..contents.len())
        .map(|i| format!("{} 0 R ", 6 + 2 * i))
        .collect();
    bodies.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    bodies.push(
        format!(
            "<< /Type /Pages /Kids [ {kids}] /Count {} >>",
            contents.len()
        )
        .into_bytes(),
    );
    let helvetica =
        "/Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding";
    bodies.push(format!("<< {helvetica} >>").into_bytes());
    bodies.push(format!("<< {helvetica} /ToUnicode 5 0 R >>").into_bytes());
    let mut cmap = String::from(
        "/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapType 2 def \
         1 begincodespacerange <00> <FF> endcodespacerange\n",
    );
    if !letters.is_empty() {
        cmap.push_str(&format!("{} beginbfchar\n", letters.len()));
        for (code, text) in letters {
            let utf16: String = text.encode_utf16().map(|u| format!("{u:04X}")).collect();
            cmap.push_str(&format!("<{code:02X}> <{utf16}>\n"));
        }
        cmap.push_str("endbfchar\n");
    }
    cmap.push_str("endcmap end end");
    bodies.push(stream(&cmap));
    for (i, content) in contents.iter().enumerate() {
        bodies.push(
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
                 /Resources << /Font << /F1 3 0 R /F2 4 0 R >> >> /Contents {} 0 R >>",
                7 + 2 * i
            )
            .into_bytes(),
        );
        bodies.push(stream(content));
    }

    let mut out: Vec<u8> = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::with_capacity(bodies.len());
    for (k, body) in bodies.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", k + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    let size = bodies.len() + 1;
    out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    out
}

fn stream(content: &str) -> Vec<u8> {
    format!(
        "<< /Length {} >>\nstream\n{content}\nendstream",
        content.len()
    )
    .into_bytes()
}
