use super::*;

#[test]
fn pdf_document_has_valid_header_and_trailer() {
    let bytes = build_pdf_document("Q4 Report", "## Summary\n- Revenue grew 42%\n- Churn fell\n\nDetailed notes here.");
    assert!(bytes.starts_with(b"%PDF-1.4\n"));
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("/Type /Catalog"));
    assert!(text.contains("Q4 Report"));
    assert!(text.contains("Revenue grew 42%"));
    assert!(text.contains("%%EOF"));
}

#[test]
fn docx_document_is_valid_zip_with_ooxml_entries() {
    let bytes = build_docx_document("Project Brief", "## Goals\n- Ship eay_media\n- Zero deps");
    assert!(bytes.starts_with(b"PK\x03\x04"));
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("[Content_Types].xml"));
    assert!(text.contains("word/document.xml"));
    assert!(text.contains("Project Brief"));
    assert!(text.contains("Ship eay_media"));
}

#[test]
fn html_document_wraps_markdown() {
    let html = build_html_document("Invoice", "## Items\n- Plan Pro");
    assert!(html.contains("<!doctype html>"));
    assert!(html.contains("<h1>Invoice</h1>"));
    assert!(html.contains("<li>Plan Pro</li>"));
}

#[test]
fn rejects_path_traversal_filenames() {
    assert!(!is_safe_filename("../secret.txt"));
    assert!(!is_safe_filename("a/b.png"));
    assert!(!is_safe_filename(".hidden"));
    assert!(!is_safe_filename(""));
    assert!(is_safe_filename("report-1234abcd.pdf"));
}
