//! Layers through the C interface: the records Kotlin and Swift read, the panel's rows and
//! names, a toggle from the panel (a `/Locked` group doesn't move) against an action's (it does),
//! the two JSON shapes a `SetOCGState` action crosses as, resetting to the default configuration,
//! and the links and outline items that carry an action.

use super::open;
use reader::*;
use std::collections::BTreeMap;
use std::ptr;

// ---- A layered fixture: two labels, three groups, one locked, one radio-button pair -----------

/// A PDF of numbered objects, in order, with its cross-reference table.
struct Builder(BTreeMap<u32, String>);

impl Builder {
    fn new() -> Self {
        Self(BTreeMap::new())
    }

    fn set(&mut self, n: u32, body: impl Into<String>) {
        self.0.insert(n, body.into());
    }

    fn finish(self) -> Vec<u8> {
        let max = self.0.keys().copied().max().unwrap_or(0);
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for n in 1..=max {
            offsets.push(out.len());
            out.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
            match self.0.get(&n) {
                Some(body) => out.extend_from_slice(body.as_bytes()),
                None => out.extend_from_slice(b"null"),
            }
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", max + 1).as_bytes());
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n\r\n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", max + 1).as_bytes());
        out
    }
}

fn stream(body: &str) -> String {
    format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len())
}

/// Layer A on, B off (`/OFF`), C on and locked; A and B are a radio-button pair. `/Order` nests
/// A over B and puts the locked C under its own label. Page 1 has links: one changing layers and
/// chaining to page 2, one changing layers only, a link hidden by B's `/OC`, and a plain URI.
fn layered_pdf() -> Vec<u8> {
    let mut p = Builder::new();
    p.set(1, "<< /Type /Catalog /Pages 2 0 R /OCProperties 20 0 R /Outlines 90 0 R >>");
    p.set(2, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>");
    p.set(3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 400] /Resources << >> /Contents 5 0 R /Annots [30 0 R 31 0 R 32 0 R 33 0 R] >>");
    p.set(4, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 400] /Resources << >> /Contents 6 0 R >>");
    p.set(5, stream("0 0 0 rg 0 0 20 20 re f"));
    p.set(6, stream("0 0 0 rg 0 0 20 20 re f"));
    p.set(10, "<< /Type /OCG /Name (Layer A) >>");
    p.set(11, "<< /Type /OCG /Name (Layer B) >>");
    p.set(12, "<< /Type /OCG /Name (Layer C) /Usage << /View << /ViewState /ON >> >> >>");
    p.set(
        20,
        "<< /OCGs [10 0 R 11 0 R 12 0 R] /D << /BaseState /ON /OFF [11 0 R] /Locked [12 0 R] /RBGroups [[10 0 R 11 0 R]] /Order [ (Base) [10 0 R [11 0 R]] (Extras) [12 0 R] ] /ListMode /AllPages >> >>",
    );
    p.set(30, "<< /Type /Annot /Subtype /Link /Rect [10 10 100 30] /A 60 0 R >>");
    p.set(31, "<< /Type /Annot /Subtype /Link /Rect [10 40 100 60] /A 61 0 R >>");
    p.set(32, "<< /Type /Annot /Subtype /Link /Rect [10 70 100 90] /OC 11 0 R /A 62 0 R >>");
    p.set(33, "<< /Type /Annot /Subtype /Link /Rect [10 100 100 120] /A 63 0 R >>");
    p.set(60, "<< /S /SetOCGState /State [/OFF 10 0 R /ON 11 0 R] /PreserveRB true /Next 80 0 R >>");
    p.set(61, "<< /S /SetOCGState /State [/Toggle 10 0 R] >>");
    p.set(62, "<< /S /URI /URI (https://example.com/hidden) >>");
    p.set(63, "<< /S /URI /URI (https://example.com/plain) >>");
    p.set(80, "<< /S /GoTo /D [4 0 R /Fit] >>");
    p.set(90, "<< /Type /Outlines /First 91 0 R /Last 93 0 R /Count 2 >>");
    p.set(91, "<< /Title (Show layers) /Parent 90 0 R /A 92 0 R /Next 93 0 R >>");
    p.set(92, "<< /S /SetOCGState /State [/ON 12 0 R /OFF 10 0 R] >>");
    p.set(93, "<< /Title (Second page) /Parent 90 0 R /Prev 91 0 R /A 94 0 R >>");
    p.set(94, "<< /S /GoTo /D [4 0 R /Fit] >>");
    p.finish()
}

/// A layer's id as the interface gives it (`LayerId::to_u64` of object `obj`, generation 0).
fn layer_id(obj: u32) -> u64 {
    u64::from(obj) << 16
}

fn opened() -> *mut ReaderDocument {
    let (s, d) = open(&layered_pdf());
    assert_eq!(s, ReaderStatus::Ok, "{s:?}");
    assert!(!d.is_null());
    d
}

unsafe fn rows(list: *const ReaderLayerList) -> Vec<ReaderLayerRow> {
    let n = unsafe { reader_layers_items(list, ptr::null_mut(), 0) };
    let mut v = vec![ReaderLayerRow::default(); n];
    assert_eq!(unsafe { reader_layers_items(list, v.as_mut_ptr(), v.len()) }, n);
    v
}

unsafe fn strings(list: *const ReaderLayerList) -> Vec<u8> {
    let n = unsafe { reader_layers_strings(list, ptr::null_mut(), 0) };
    let mut v = vec![0u8; n];
    assert_eq!(unsafe { reader_layers_strings(list, v.as_mut_ptr(), v.len()) }, n);
    v
}

fn name(strings: &[u8], row: &ReaderLayerRow) -> String {
    let (a, b) = (row.name_offset as usize, (row.name_offset + row.name_len) as usize);
    String::from_utf8_lossy(&strings[a..b]).into_owned()
}

unsafe fn snapshot(d: *const ReaderDocument) -> (*mut ReaderLayerList, ReaderLayerState) {
    let mut state = ReaderLayerState::default();
    let list = unsafe { reader_layers_open(d, &mut state) };
    assert!(!list.is_null());
    (list, state)
}

/// Page `page`'s links and the strings they point into.
unsafe fn links_of(d: *const ReaderDocument, page: u32) -> Vec<(ReaderLink, String)> {
    let mut l = ptr::null_mut();
    assert_eq!(unsafe { reader_links_open(d, page, &mut l) }, ReaderStatus::Ok);
    assert!(!l.is_null());
    let mut n = 0usize;
    let items = unsafe { reader_links_items(l, &mut n) };
    let items: Vec<ReaderLink> = if items.is_null() { Vec::new() } else { unsafe { std::slice::from_raw_parts(items, n) }.to_vec() };
    let mut len = 0usize;
    let bytes = unsafe { reader_links_strings(l, &mut len) };
    let bytes: Vec<u8> = if bytes.is_null() { Vec::new() } else { unsafe { std::slice::from_raw_parts(bytes, len) }.to_vec() };
    unsafe { reader_links_free(l) };
    items
        .into_iter()
        .map(|it| {
            let s = String::from_utf8_lossy(&bytes[it.uri_offset as usize..(it.uri_offset + it.uri_len) as usize]).into_owned();
            (it, s)
        })
        .collect()
}

#[test]
fn the_layer_records_are_the_layout_the_apps_read() {
    assert_eq!(READER_ABI_VERSION, 49);
    assert_eq!(std::mem::size_of::<ReaderLayerState>(), 16);
    assert_eq!(std::mem::align_of::<ReaderLayerState>(), 8);
    assert_eq!(std::mem::offset_of!(ReaderLayerState, count), 0);
    assert_eq!(std::mem::offset_of!(ReaderLayerState, has_layers), 4);
    assert_eq!(std::mem::offset_of!(ReaderLayerState, is_default), 5);
    assert_eq!(std::mem::offset_of!(ReaderLayerState, generation), 8);
    assert_eq!(std::mem::size_of::<ReaderLayerRow>(), 32);
    assert_eq!(std::mem::align_of::<ReaderLayerRow>(), 8);
    assert_eq!(std::mem::offset_of!(ReaderLayerRow, id), 0);
    assert_eq!(std::mem::offset_of!(ReaderLayerRow, parent), 8);
    assert_eq!(std::mem::offset_of!(ReaderLayerRow, depth), 12);
    assert_eq!(std::mem::offset_of!(ReaderLayerRow, flags), 16);
    assert_eq!(std::mem::offset_of!(ReaderLayerRow, radio_group), 20);
    assert_eq!(std::mem::offset_of!(ReaderLayerRow, name_offset), 24);
    assert_eq!(std::mem::offset_of!(ReaderLayerRow, name_len), 28);
    assert_eq!(std::mem::size_of::<ReaderOutlineItem>(), 32);
    assert_eq!(std::mem::offset_of!(ReaderOutlineItem, action_offset), 24);
    assert_eq!(std::mem::offset_of!(ReaderOutlineItem, action_len), 28);
    assert_eq!(READER_LAYER_FLAG_LABEL | READER_LAYER_FLAG_VISIBLE, 3);
    assert_eq!(ReaderLayerToggle::NotFound as u32, 3);
}

#[test]
fn the_panel_lists_the_order_tree_and_a_toggle_moves_it() {
    let d = opened();
    unsafe {
        assert!(reader_document_has_layers(d));
        assert_eq!(reader_document_layer_generation(d), 0);
        let (list, state) = snapshot(d);
        assert_eq!((state.count, state.has_layers, state.is_default, state.generation), (5, 1, 1, 0));
        let r = rows(list);
        let s = strings(list);
        // (Base) [A [B]] (Extras) [C], depth first.
        assert_eq!(name(&s, &r[0]), "Base");
        assert_eq!((r[0].parent, r[0].depth, r[0].flags), (-1, 0, READER_LAYER_FLAG_LABEL | READER_LAYER_FLAG_HAS_CHILDREN));
        assert_eq!(name(&s, &r[1]), "Layer A");
        assert_eq!((r[1].parent, r[1].depth), (0, 1));
        assert_eq!(r[1].flags, READER_LAYER_FLAG_VISIBLE | READER_LAYER_FLAG_DEFAULT_VISIBLE | READER_LAYER_FLAG_HAS_CHILDREN | READER_LAYER_FLAG_RADIO_GROUP);
        assert_eq!(r[1].radio_group, 0);
        assert_eq!(name(&s, &r[2]), "Layer B");
        assert_eq!((r[2].parent, r[2].depth), (1, 2));
        assert_eq!(r[2].flags, READER_LAYER_FLAG_RADIO_GROUP, "B starts off in the default configuration");
        assert_eq!(name(&s, &r[3]), "Extras");
        assert_eq!(r[3].flags, READER_LAYER_FLAG_LABEL | READER_LAYER_FLAG_HAS_CHILDREN);
        assert_eq!(name(&s, &r[4]), "Layer C");
        assert_eq!((r[4].parent, r[4].depth), (3, 1));
        assert_eq!(r[4].flags, READER_LAYER_FLAG_VISIBLE | READER_LAYER_FLAG_DEFAULT_VISIBLE | READER_LAYER_FLAG_LOCKED);
        let (a, b, c) = (r[1].id, r[2].id, r[4].id);
        assert_eq!(a, layer_id(10));
        reader_layers_free(list);

        // A off, then B on: the radio-button pair leaves A off.
        let mut generation = 0u64;
        assert_eq!(reader_layer_set_visible(d, a, false, &mut generation), ReaderLayerToggle::Changed as u32);
        assert_eq!(generation, 1);
        assert_eq!(reader_layer_set_visible(d, b, true, &mut generation), ReaderLayerToggle::Changed as u32);
        assert_eq!(generation, 2);
        let (list, state) = snapshot(d);
        assert_eq!((state.is_default, state.generation), (0, 2));
        let r = rows(list);
        assert_eq!(r[1].flags & READER_LAYER_FLAG_VISIBLE, 0, "A was turned off by B's radio group");
        assert_ne!(r[2].flags & READER_LAYER_FLAG_VISIBLE, 0, "B is on");
        reader_layers_free(list);

        // A locked group doesn't move from the panel; the same state asked for changes nothing.
        assert_eq!(reader_layer_set_visible(d, c, false, &mut generation), ReaderLayerToggle::Locked as u32);
        assert_eq!(generation, 2);
        assert_eq!(reader_layer_set_visible(d, b, true, &mut generation), ReaderLayerToggle::Unchanged as u32);
        assert_eq!(generation, 2);
        assert_eq!(reader_layer_set_visible(d, 0, true, &mut generation), ReaderLayerToggle::NotFound as u32);
        assert_eq!(reader_layer_set_visible(d, layer_id(999), true, &mut generation), ReaderLayerToggle::NotFound as u32);

        // An action ignores the lock: C goes off, one generation on.
        let action = std::ffi::CString::new(format!("{{\"ops\":[{{\"op\":\"off\",\"ids\":[{c}]}}],\"preserve_rb\":true}}")).unwrap();
        assert!(reader_layers_apply_ocg_state(d, action.as_ptr(), &mut generation));
        assert_eq!(generation, 3);
        let (list, state) = snapshot(d);
        assert_eq!(state.generation, 3);
        let r = rows(list);
        assert_eq!(r[4].flags & READER_LAYER_FLAG_VISIBLE, 0, "the action turned the locked group off");
        reader_layers_free(list);

        // The same id again: the action ran, nothing moved.
        assert!(!reader_layers_apply_ocg_state(d, action.as_ptr(), &mut generation));
        assert_eq!(generation, 3);
        // Malformed JSON and an unknown id change nothing.
        let bad = std::ffi::CString::new("{\"ops\": [").unwrap();
        assert!(!reader_layers_apply_ocg_state(d, bad.as_ptr(), &mut generation));
        let unknown = std::ffi::CString::new("{\"ops\":[{\"op\":\"on\",\"ids\":[4294967295]}],\"preserve_rb\":true}").unwrap();
        assert!(!reader_layers_apply_ocg_state(d, unknown.as_ptr(), &mut generation));

        // The script shape names groups; A on turns B off through the radio group.
        let changes = std::ffi::CString::new("{\"changes\":[{\"on\":[\"Layer A\"]}],\"preserve_rb\":true}").unwrap();
        assert!(reader_layers_apply_ocg_state(d, changes.as_ptr(), &mut generation));
        assert_eq!(generation, 4);
        let (list, _) = snapshot(d);
        let r = rows(list);
        assert_ne!(r[1].flags & READER_LAYER_FLAG_VISIBLE, 0);
        assert_eq!(r[2].flags & READER_LAYER_FLAG_VISIBLE, 0);
        reader_layers_free(list);

        // Back to the default configuration: C on, B off, A on; then nothing to reset.
        assert!(reader_layers_reset(d, &mut generation));
        assert_eq!(generation, 5);
        let (list, state) = snapshot(d);
        assert_eq!(state.is_default, 1);
        let r = rows(list);
        assert_ne!(r[1].flags & READER_LAYER_FLAG_VISIBLE, 0);
        assert_eq!(r[2].flags & READER_LAYER_FLAG_VISIBLE, 0);
        assert_ne!(r[4].flags & READER_LAYER_FLAG_VISIBLE, 0);
        reader_layers_free(list);
        assert!(!reader_layers_reset(d, &mut generation));
        assert_eq!(generation, 5);

        // Nothing of this happens without a document.
        assert!(!reader_document_has_layers(ptr::null()));
        assert_eq!(reader_document_layer_generation(ptr::null()), 0);
        assert!(reader_layers_open(ptr::null(), ptr::null_mut()).is_null());
        assert_eq!(reader_layers_items(ptr::null(), ptr::null_mut(), 0), 0);
        assert_eq!(reader_layers_strings(ptr::null(), ptr::null_mut(), 0), 0);
        assert_eq!(reader_layer_set_visible(ptr::null(), a, true, ptr::null_mut()), ReaderLayerToggle::NotFound as u32);
        assert!(!reader_layers_reset(ptr::null(), ptr::null_mut()));
        assert!(!reader_layers_apply_ocg_state(ptr::null(), action.as_ptr(), ptr::null_mut()));
        assert!(!reader_layers_apply_ocg_state(d, ptr::null(), ptr::null_mut()));
        reader_layers_free(ptr::null_mut());
        reader_close(d);
    }
}

#[test]
fn links_and_outline_items_carry_their_set_ocg_state_action() {
    let d = opened();
    unsafe {
        // B is off, so the link its /OC hides isn't listed: the two SetOCGState links and the
        // plain URI.
        let links = links_of(d, 0);
        assert_eq!(links.len(), 3, "{links:?}");
        let chained = links.iter().find(|(l, _)| l.kind == READER_LINK_SET_OCG_STATE && l.page >= 0).expect("the link that chains to page 2");
        assert_eq!(chained.0.page, 1);
        assert!(chained.0.top.is_nan());
        assert!(chained.1.contains("\"op\":\"off\"") && chained.1.contains(&layer_id(10).to_string()), "{}", chained.1);
        assert!(chained.1.contains("\"op\":\"on\"") && chained.1.contains(&layer_id(11).to_string()), "{}", chained.1);
        let plain = links.iter().find(|(l, _)| l.kind == READER_LINK_SET_OCG_STATE && l.page < 0).expect("the layers-only link");
        assert!(plain.1.contains("\"op\":\"toggle\"") && plain.1.contains(&layer_id(10).to_string()), "{}", plain.1);

        // The action a link carries runs: A off.
        let mut generation = 0u64;
        let action = std::ffi::CString::new(plain.1.clone()).unwrap();
        assert!(reader_layers_apply_ocg_state(d, action.as_ptr(), &mut generation));
        let (list, _) = snapshot(d);
        let r = rows(list);
        assert_eq!(r[1].flags & READER_LAYER_FLAG_VISIBLE, 0);
        reader_layers_free(list);

        // B on now: the /OC-hidden link shows.
        assert_eq!(reader_layer_set_visible(d, layer_id(11), true, &mut generation), ReaderLayerToggle::Changed as u32);
        let links = links_of(d, 0);
        assert_eq!(links.len(), 4, "{links:?}");
        assert!(links.iter().any(|(l, s)| l.kind == READER_LINK_URI && s.ends_with("/hidden")));
        // A page without links has none.
        assert!(links_of(d, 1).is_empty());

        // The outline: the first item switches layers, the second only turns a page.
        let mut o = ptr::null_mut();
        assert_eq!(reader_outline_open(d, &mut o), ReaderStatus::Ok);
        assert!(!o.is_null());
        let mut n = 0usize;
        let items = reader_outline_items(o, &mut n);
        let items = std::slice::from_raw_parts(items, n);
        let mut len = 0usize;
        let bytes = reader_outline_strings(o, &mut len);
        let bytes = std::slice::from_raw_parts(bytes, len);
        assert_eq!(n, 2);
        let title = |it: &ReaderOutlineItem| String::from_utf8_lossy(&bytes[it.title_offset as usize..(it.title_offset + it.title_len) as usize]).into_owned();
        assert_eq!(title(&items[0]), "Show layers");
        let action = String::from_utf8_lossy(&bytes[items[0].action_offset as usize..(items[0].action_offset + items[0].action_len) as usize]).into_owned();
        assert!(action.contains("\"op\":\"on\"") && action.contains(&layer_id(12).to_string()), "{action}");
        assert_eq!(items[1].action_len, 0);
        assert_eq!(items[1].page, 1);
        reader_outline_free(o);
        reader_close(d);
    }
}

/// G74: committing an edit overlay must preserve the reader's OCG layer visibility state across
/// previews rather than resetting every layer back to its default visibility.
#[test]
fn layer_visibility_survives_edit_overlays() {
    let d = opened();
    unsafe {
        let mut e = ptr::null_mut();
        assert_eq!(reader_edit_begin(d, ptr::null(), 0, ptr::null(), ptr::null(), &mut e), ReaderStatus::Ok);

        // Hide Layer A (default ON) and show Layer B (default OFF) on the base document.
        let mut generation = 0u64;
        assert_eq!(reader_layer_set_visible(d, layer_id(10), false, &mut generation), ReaderLayerToggle::Changed as u32);
        assert_eq!(reader_layer_set_visible(d, layer_id(11), true, &mut generation), ReaderLayerToggle::Changed as u32);

        // Commit an edit so `reader_edit_document` produces an overlay document.
        let style = ReaderMarkupStyle { color: [1.0, 0.8, 0.0], opacity: 1.0, width: 1.0 };
        let mut st = ReaderEditState::default();
        assert_eq!(reader_edit_add_note(e, 0, 50.0, 50.0, c"note".as_ptr(), &style, &mut st), ReaderStatus::Ok);
        let mut edited = ptr::null_mut();
        assert_eq!(reader_edit_document(e, &mut edited), ReaderStatus::Ok);

        let (list, state) = snapshot(edited);
        assert_eq!(state.is_default, 0, "edited preview must keep non-default layer state");
        let r = rows(list);
        assert_eq!(r[1].flags & READER_LAYER_FLAG_VISIBLE, 0, "hidden Layer A must stay hidden after edit");
        assert_ne!(r[2].flags & READER_LAYER_FLAG_VISIBLE, 0, "shown Layer B must stay visible after edit");
        reader_layers_free(list);
        assert!(links_of(edited, 0).iter().any(|(l, s)| l.kind == READER_LINK_URI && s.ends_with("/hidden")));

        // Toggle Layer B back off on the edited preview, then commit another edit: the toggle made
        // on the preview must survive into the next overlay too.
        assert_eq!(reader_layer_set_visible(edited, layer_id(11), false, &mut generation), ReaderLayerToggle::Changed as u32);
        assert_eq!(reader_edit_add_note(e, 0, 80.0, 80.0, c"note 2".as_ptr(), &style, &mut st), ReaderStatus::Ok);
        let mut edited2 = ptr::null_mut();
        assert_eq!(reader_edit_document(e, &mut edited2), ReaderStatus::Ok);

        let (list2, _state2) = snapshot(edited2);
        let r2 = rows(list2);
        assert_eq!(r2[2].flags & READER_LAYER_FLAG_VISIBLE, 0, "Layer B toggled on preview must stay off after next edit");
        reader_layers_free(list2);
        assert!(!links_of(edited2, 0).iter().any(|(l, s)| l.kind == READER_LINK_URI && s.ends_with("/hidden")));

        reader_close(edited2);
        reader_close(edited);
        reader_edit_end(e);
        reader_close(d);
    }
}
