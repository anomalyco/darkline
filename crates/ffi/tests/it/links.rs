//! SubmitForm and Launch actions through the C interface: links and non-script push buttons
//! carry them as data (READER_LINK_SUBMIT_FORM, READER_LINK_LAUNCH) so the phones can refuse
//! them in the same pill the desktop does.

use super::{open, pdf};
use reader::*;
use std::ptr;

fn links_of(d: *const ReaderDocument, page: u32) -> (Vec<ReaderLink>, Vec<u8>) {
    let mut l = ptr::null_mut();
    assert_eq!(unsafe { reader_links_open(d, page, &mut l) }, ReaderStatus::Ok);
    assert!(!l.is_null());
    let mut n = 0;
    let mut len = 0;
    let items = unsafe { reader_links_items(l, &mut n) };
    let strings = unsafe { reader_links_strings(l, &mut len) };
    let links = unsafe { std::slice::from_raw_parts(items, n) }.to_vec();
    let text = unsafe { std::slice::from_raw_parts(strings, len) }.to_vec();
    unsafe { reader_links_free(l) };
    (links, text)
}

fn widget_actions_of(d: *const ReaderDocument, page: u32, widget: u32) -> (Vec<ReaderLink>, Vec<u8>) {
    let mut l = ptr::null_mut();
    assert_eq!(unsafe { reader_widget_actions_open(d, page, widget, &mut l) }, ReaderStatus::Ok);
    assert!(!l.is_null());
    let mut n = 0;
    let mut len = 0;
    let items = unsafe { reader_links_items(l, &mut n) };
    let strings = unsafe { reader_links_strings(l, &mut len) };
    let links = unsafe { std::slice::from_raw_parts(items, n) }.to_vec();
    let text = unsafe { std::slice::from_raw_parts(strings, len) }.to_vec();
    unsafe { reader_links_free(l) };
    (links, text)
}

fn string(bytes: &[u8], offset: u32, len: u32) -> String {
    String::from_utf8_lossy(&bytes[offset as usize..(offset + len) as usize]).into_owned()
}

/// A submit on a link and on a button, a launch on each, and the private and unencrypted
/// refusals the JSON carries.
#[test]
fn submit_and_launch_reach_the_phones_as_data() {
    assert_eq!(READER_ABI_VERSION, 52);
    let bytes = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Annots [4 0 R 5 0 R 6 0 R 7 0 R 8 0 R 9 0 R] >>".into(),
        "<< /Type /Annot /Subtype /Link /Rect [0 0 100 20] /A << /S /SubmitForm /F (https://forms.example.org/send) /Fields [(name) 10 0 R] /Flags 256 >> >>".into(),
        "<< /Type /Annot /Subtype /Link /Rect [0 30 100 50] /A << /S /Launch /F (report.exe) >> >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Btn /T (send) /Ff 65536 /Rect [0 60 100 80] /P 3 0 R /A << /S /SubmitForm /F (http://forms.example.org/send) /Flags 2 >> >>".into(),
        "<< /Type /Annot /Subtype /Widget /FT /Btn /T (launch) /Ff 65536 /Rect [0 90 100 110] /P 3 0 R /A << /S /Launch /Win << /F (helper.exe) >> >> >>".into(),
        "<< /Type /Annot /Subtype /Link /Rect [0 120 100 140] /A << /S /SubmitForm /F (https://192.168.1.1/send) >> >>".into(),
        "<< /Type /Annot /Subtype /Link /Rect [0 150 100 170] /A << /S /SubmitForm /F (mailto:forms@example.org) >> >>".into(),
        "<< /T (email) >>".into(),
    ]);
    let (status, d) = open(&bytes);
    assert_eq!(status, ReaderStatus::Ok);
    assert!(!d.is_null());
    let (links, text) = links_of(d, 0);
    assert_eq!(links.len(), 4);
    assert_eq!(links[0].kind, READER_LINK_SUBMIT_FORM);
    let submit: serde_json::Value = serde_json::from_str(&string(&text, links[0].uri_offset, links[0].uri_len)).unwrap();
    assert_eq!(submit["url"], "https://forms.example.org/send");
    assert_eq!(submit["fields"], serde_json::json!(["name", "email"]));
    assert_eq!(submit["flags"], 256);
    assert_eq!(submit["display_host"], "forms.example.org");
    assert!(submit["refused"].is_null());
    assert_eq!(links[1].kind, READER_LINK_LAUNCH);
    assert_eq!(string(&text, links[1].uri_offset, links[1].uri_len), "report.exe");
    let private: serde_json::Value = serde_json::from_str(&string(&text, links[2].uri_offset, links[2].uri_len)).unwrap();
    assert_eq!(private["refused"], "private");
    let scheme: serde_json::Value = serde_json::from_str(&string(&text, links[3].uri_offset, links[3].uri_len)).unwrap();
    assert_eq!(scheme["refused"], "scheme");

    let (actions, text) = widget_actions_of(d, 0, 6);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].kind, READER_LINK_SUBMIT_FORM);
    let submit: serde_json::Value = serde_json::from_str(&string(&text, actions[0].uri_offset, actions[0].uri_len)).unwrap();
    assert_eq!(submit["refused"], "http");
    let (actions, text) = widget_actions_of(d, 0, 7);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].kind, READER_LINK_LAUNCH);
    assert_eq!(string(&text, actions[0].uri_offset, actions[0].uri_len), "helper.exe");
    unsafe { reader_close(d) };
}
