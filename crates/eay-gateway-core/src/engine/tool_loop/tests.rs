use super::*;

#[test]
fn media_tools_stay_off_for_normal_coding_turns() {
    let body = json!({ "messages": [{ "role": "user", "content": "fix the rust borrow checker error in main.rs" }] });
    assert!(!wants_media_tools("fix the rust borrow checker error in main.rs", &body));
}

#[test]
fn media_tools_turn_on_for_image_pdf_docx_and_audio_requests() {
    let empty = json!({ "messages": [] });
    assert!(wants_media_tools("buatkan gambar kucing cyberpunk", &empty));
    assert!(wants_media_tools("export this summary as a pdf", &empty));
    assert!(wants_media_tools("generate a docx proposal", &empty));
    assert!(wants_media_tools("turn this into mp3 audio", &empty));
}
