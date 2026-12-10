#[derive(Clone)]
pub(super) struct PdfLine {
    text: String,
    bold: bool,
    size: f32,
    leading: f32,
    indent: f32,
    space_before: f32,
}

pub(super) fn to_pdf_ascii(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '—' | '–' => out.push('-'),
            '‘' | '’' => out.push('\''),
            '“' | '”' => out.push('"'),
            '•' => out.push('*'),
            '…' => out.push_str("..."),
            '\t' => out.push_str("    "),
            c if c.is_ascii() && (c >= ' ' || c == '\n') => out.push(c),
            _ => out.push(' '),
        }
    }
    out
}

pub(super) fn escape_pdf_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in to_pdf_ascii(s).chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\n' | '\r' => {}
            c => out.push(c),
        }
    }
    out
}

pub(super) fn wrap_words(text: &str, max_chars: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if current.is_empty() {
            current.push_str(word);
        } else if current.len() + 1 + word.len() <= max_chars {
            current.push(' ');
            current.push_str(word);
        } else {
            lines.push(current);
            current = word.to_string();
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

pub(super) fn strip_inline_md(s: &str) -> String {
    s.replace("**", "").replace("__", "").replace('`', "")
}

/// Builds a multi-page PDF 1.4 document with Helvetica / Helvetica-Bold typography.
pub fn build_pdf_document(title: &str, markdown: &str) -> Vec<u8> {
    let mut layout: Vec<PdfLine> = Vec::new();

    // Title header
    for wrapped in wrap_words(&strip_inline_md(title), 46) {
        layout.push(PdfLine { text: wrapped, bold: true, size: 18.0, leading: 24.0, indent: 0.0, space_before: 0.0 });
    }
    layout.push(PdfLine { text: String::new(), bold: false, size: 10.0, leading: 10.0, indent: 0.0, space_before: 0.0 });

    for raw in markdown.lines() {
        let line = raw.trim_end();
        let trimmed = line.trim();
        if trimmed.is_empty() {
            layout.push(PdfLine { text: String::new(), bold: false, size: 10.5, leading: 8.0, indent: 0.0, space_before: 0.0 });
            continue;
        }
        if trimmed.starts_with("### ") {
            let txt = strip_inline_md(trimmed.trim_start_matches("### "));
            for (i, w) in wrap_words(&txt, 68).into_iter().enumerate() {
                layout.push(PdfLine {
                    text: w,
                    bold: true,
                    size: 12.0,
                    leading: 16.0,
                    indent: 0.0,
                    space_before: if i == 0 { 8.0 } else { 0.0 },
                });
            }
        } else if trimmed.starts_with("## ") {
            let txt = strip_inline_md(trimmed.trim_start_matches("## "));
            for (i, w) in wrap_words(&txt, 60).into_iter().enumerate() {
                layout.push(PdfLine {
                    text: w,
                    bold: true,
                    size: 13.5,
                    leading: 18.0,
                    indent: 0.0,
                    space_before: if i == 0 { 10.0 } else { 0.0 },
                });
            }
        } else if trimmed.starts_with("# ") {
            let txt = strip_inline_md(trimmed.trim_start_matches("# "));
            if txt.eq_ignore_ascii_case(title.trim()) {
                continue;
            }
            for (i, w) in wrap_words(&txt, 54).into_iter().enumerate() {
                layout.push(PdfLine {
                    text: w,
                    bold: true,
                    size: 15.0,
                    leading: 20.0,
                    indent: 0.0,
                    space_before: if i == 0 { 12.0 } else { 0.0 },
                });
            }
        } else if let Some(item) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
            let txt = strip_inline_md(item);
            for (i, w) in wrap_words(&txt, 74).into_iter().enumerate() {
                let prefix = if i == 0 { "- " } else { "  " };
                layout.push(PdfLine {
                    text: format!("{prefix}{w}"),
                    bold: false,
                    size: 10.5,
                    leading: 15.0,
                    indent: 12.0,
                    space_before: 0.0,
                });
            }
        } else {
            let txt = strip_inline_md(trimmed);
            for w in wrap_words(&txt, 82) {
                layout.push(PdfLine { text: w, bold: false, size: 10.5, leading: 15.0, indent: 0.0, space_before: 0.0 });
            }
        }
    }

    // Paginate into Letter pages (612 x 792 pt, margins 54 pt)
    const PAGE_W: f32 = 612.0;
    const PAGE_H: f32 = 792.0;
    const MARGIN_X: f32 = 54.0;
    const TOP_Y: f32 = 738.0;
    const BOTTOM_Y: f32 = 60.0;

    let mut pages: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut y = TOP_Y;

    for item in &layout {
        let needed = item.space_before + item.leading;
        if y - needed < BOTTOM_Y && !cur.is_empty() {
            pages.push(std::mem::take(&mut cur));
            y = TOP_Y;
        }
        y -= item.space_before;
        if !item.text.is_empty() {
            let font = if item.bold { "/F2" } else { "/F1" };
            let x = MARGIN_X + item.indent;
            let escaped = escape_pdf_string(&item.text);
            cur.push_str(&format!("BT {font} {:.1} Tf 1 0 0 1 {:.1} {:.1} Tm ({escaped}) Tj ET\n", item.size, x, y));
        }
        y -= item.leading;
    }
    if !cur.is_empty() || pages.is_empty() {
        pages.push(cur);
    }

    // Add subtle page numbers at bottom right
    let total_pages = pages.len();
    for (idx, content) in pages.iter_mut().enumerate() {
        let footer = format!("Page {} of {}", idx + 1, total_pages);
        content.push_str(&format!(
            "BT /F1 8.5 Tf 1 0 0 1 {:.1} 30.0 Tm ({}) Tj ET\n",
            PAGE_W - MARGIN_X - 55.0,
            escape_pdf_string(&footer)
        ));
    }

    // Assemble PDF objects:
    // 1 = Catalog, 2 = Pages, 3 = F1 Helvetica, 4 = F2 Helvetica-Bold, then per page: (PageObj, ContentObj)
    let mut objects: Vec<Vec<u8>> = Vec::new();
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());

    let mut kids = String::new();
    for i in 0..pages.len() {
        let page_obj_id = 5 + i * 2;
        kids.push_str(&format!("{page_obj_id} 0 R "));
    }
    objects.push(format!("<< /Type /Pages /Kids [ {kids}] /Count {} >>", pages.len()).into_bytes());
    objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec());
    objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>".to_vec());

    for (i, stream_text) in pages.iter().enumerate() {
        let content_obj_id = 6 + i * 2;
        let page_dict = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {PAGE_W:.0} {PAGE_H:.0}] /Resources << /Font << /F1 3 0 R /F2 4 0 R >> >> /Contents {content_obj_id} 0 R >>"
        );
        objects.push(page_dict.into_bytes());
        let stream_bytes = stream_text.as_bytes();
        let mut content_obj = format!("<< /Length {} >>\nstream\n", stream_bytes.len()).into_bytes();
        content_obj.extend_from_slice(stream_bytes);
        content_obj.extend_from_slice(b"endstream");
        objects.push(content_obj);
    }

    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets: Vec<usize> = Vec::with_capacity(objects.len() + 1);
    offsets.push(0);
    for (idx, obj) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", idx + 1).as_bytes());
        pdf.extend_from_slice(obj);
        pdf.extend_from_slice(b"\nendobj\n");
    }

    let xref_offset = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets.iter().skip(1) {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n", objects.len() + 1).as_bytes());
    pdf
}

// ── Pure-Rust DOCX (OOXML + ZIP Store) generator ────────────────────────────

pub(super) fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

pub(super) fn docx_paragraph(text: &str, bold: bool, half_pts: u32, space_after: u32) -> String {
    let b_tag = if bold { "<w:b/>" } else { "" };
    format!(
        "<w:p><w:pPr><w:spacing w:after=\"{space_after}\"/></w:pPr><w:r><w:rPr>{b_tag}<w:sz w:val=\"{half_pts}\"/><w:szCs w:val=\"{half_pts}\"/></w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
        xml_escape(text)
    )
}

/// Builds a valid `.docx` (OOXML ZIP Store) document from Markdown content.
pub fn build_docx_document(title: &str, markdown: &str) -> Vec<u8> {
    let mut body = String::new();
    body.push_str(&docx_paragraph(&strip_inline_md(title), true, 36, 200));

    for raw in markdown.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(h) = trimmed.strip_prefix("### ") {
            body.push_str(&docx_paragraph(&strip_inline_md(h), true, 24, 100));
        } else if let Some(h) = trimmed.strip_prefix("## ") {
            body.push_str(&docx_paragraph(&strip_inline_md(h), true, 28, 120));
        } else if let Some(h) = trimmed.strip_prefix("# ") {
            let clean = strip_inline_md(h);
            if !clean.eq_ignore_ascii_case(title.trim()) {
                body.push_str(&docx_paragraph(&clean, true, 32, 160));
            }
        } else if let Some(item) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
            body.push_str(&docx_paragraph(&format!("• {}", strip_inline_md(item)), false, 22, 80));
        } else {
            body.push_str(&docx_paragraph(&strip_inline_md(trimmed), false, 22, 120));
        }
    }

    let document_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
         <w:body>{body}<w:sectPr><w:pgSz w:w=\"12240\" w:h=\"15840\"/><w:pgMar w:top=\"1440\" w:right=\"1440\" w:bottom=\"1440\" w:left=\"1440\"/></w:sectPr></w:body>\
         </w:document>"
    );

    let content_types = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
        <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
        <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
        <Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/>\
        </Types>";

    let rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
        <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/>\
        </Relationships>";

    let doc_rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
        <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"/>";

    build_zip_store(&[
        ("[Content_Types].xml", content_types.as_bytes()),
        ("_rels/.rels", rels.as_bytes()),
        ("word/_rels/document.xml.rels", doc_rels.as_bytes()),
        ("word/document.xml", document_xml.as_bytes()),
    ])
}

pub(super) fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

pub(super) fn build_zip_store(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();

    for &(name, data) in entries {
        let name_bytes = name.as_bytes();
        let crc = crc32_ieee(data);
        let size = data.len() as u32;
        let local_offset = out.len() as u32;

        // Local file header
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // method: store
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory header
        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0u16.to_le_bytes()); // flags
        central.extend_from_slice(&0u16.to_le_bytes()); // method: store
        central.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&local_offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let central_offset = out.len() as u32;
    let central_size = central.len() as u32;
    out.extend_from_slice(&central);

    // End of central directory
    let count = entries.len() as u16;
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&central_size.to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

// ── Clean Print-Ready HTML generator ────────────────────────────────────────

pub fn build_html_document(title: &str, content: &str) -> String {
    let trimmed = content.trim();
    if trimmed.to_ascii_lowercase().contains("<html") {
        return content.to_string();
    }
    let mut body = String::new();
    let mut in_list = false;
    for raw in content.lines() {
        let t = raw.trim();
        if t.is_empty() {
            if in_list {
                body.push_str("</ul>\n");
                in_list = false;
            }
            continue;
        }
        if let Some(item) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
            if !in_list {
                body.push_str("<ul>\n");
                in_list = true;
            }
            body.push_str(&format!("  <li>{}</li>\n", xml_escape(&strip_inline_md(item))));
            continue;
        }
        if in_list {
            body.push_str("</ul>\n");
            in_list = false;
        }
        if let Some(h) = t.strip_prefix("### ") {
            body.push_str(&format!("<h3>{}</h3>\n", xml_escape(&strip_inline_md(h))));
        } else if let Some(h) = t.strip_prefix("## ") {
            body.push_str(&format!("<h2>{}</h2>\n", xml_escape(&strip_inline_md(h))));
        } else if let Some(h) = t.strip_prefix("# ") {
            body.push_str(&format!("<h1>{}</h1>\n", xml_escape(&strip_inline_md(h))));
        } else {
            body.push_str(&format!("<p>{}</p>\n", xml_escape(&strip_inline_md(t))));
        }
    }
    if in_list {
        body.push_str("</ul>\n");
    }
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\"/>\n<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"/>\n<title>{}</title>\n<style>\n@page {{ margin: 18mm; }}\nbody {{ font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif; color: #111827; max-width: 780px; margin: 32px auto; padding: 0 20px; line-height: 1.65; }}\nh1 {{ font-size: 1.85rem; margin-bottom: 0.5rem; border-bottom: 1px solid #e5e7eb; padding-bottom: 0.5rem; }}\nh2 {{ font-size: 1.3rem; margin-top: 1.6rem; }}\nh3 {{ font-size: 1.05rem; margin-top: 1.2rem; }}\np, li {{ font-size: 0.98rem; }}\nul {{ padding-left: 1.3rem; }}\n</style>\n</head>\n<body>\n<h1>{}</h1>\n{body}</body>\n</html>\n",
        xml_escape(title),
        xml_escape(title)
    )
}
