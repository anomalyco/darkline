//! Page transitions and presentation through the C interface: the records Kotlin and Swift read,
//! `/PageMode /FullScreen` among the layout hints, a page's `/Trans` and `/Dur`, `Named` and
//! `GoToR` links (a safe file, a blocked one, a named destination), a remote destination resolved
//! against the target document, and a plan's lifecycle, sampling and mask delta.

use super::{open, pdf};
use reader::*;
use std::ffi::CString;
use std::ptr;

/// One page with `/PageMode /FullScreen`, a Dissolve `/Trans` of 2 s and a 3 s `/Dur`; links to a
/// `Named` action, a safe `GoToR` (page and top), a blocked `GoToR` (a URL) and a `GoToR` named
/// destination; and a `/Names /Dests` tree the last one resolves through.
fn fixture() -> Vec<u8> {
    let content = "0 0 0 rg 0 0 20 20 re f";
    pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /PageMode /FullScreen /Names << /Dests 9 0 R >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 400] /Resources << >> /Contents 4 0 R /Trans << /S /Dissolve /D 2 >> /Dur 3 /Annots [5 0 R 6 0 R 7 0 R 8 0 R] >>".into(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        "<< /Type /Annot /Subtype /Link /Rect [10 10 100 30] /A << /S /Named /N /NextPage >> >>".into(),
        "<< /Type /Annot /Subtype /Link /Rect [10 40 100 60] /A << /S /GoToR /F (report.pdf) /D [0 /XYZ 0 100 0] /NewWindow true >> >>".into(),
        "<< /Type /Annot /Subtype /Link /Rect [10 70 100 90] /A << /S /GoToR /F (https://example.com/x.pdf) /D [0 /Fit] >> >>".into(),
        "<< /Type /Annot /Subtype /Link /Rect [10 100 100 120] /A << /S /GoToR /F (report.pdf) /D (Intro) >> >>".into(),
        "<< /Names [(Intro) [3 0 R /XYZ 0 100 0]] >>".into(),
    ])
}

fn opened() -> *mut ReaderDocument {
    let (s, d) = open(&fixture());
    assert_eq!(s, ReaderStatus::Ok, "{s:?}");
    d
}

#[test]
fn the_abi_and_presentation_record_layouts_are_what_the_apps_read() {
    assert_eq!(reader_abi_version(), 45);
    assert_eq!(std::mem::size_of::<ReaderPagePresentation>(), 40);
    assert_eq!(std::mem::align_of::<ReaderPagePresentation>(), 4);
    assert_eq!(std::mem::offset_of!(ReaderPagePresentation, has_transition), 0);
    assert_eq!(std::mem::offset_of!(ReaderPagePresentation, style), 4);
    assert_eq!(std::mem::offset_of!(ReaderPagePresentation, duration), 8);
    assert_eq!(std::mem::offset_of!(ReaderPagePresentation, dimension), 12);
    assert_eq!(std::mem::offset_of!(ReaderPagePresentation, motion), 16);
    assert_eq!(std::mem::offset_of!(ReaderPagePresentation, direction), 20);
    assert_eq!(std::mem::offset_of!(ReaderPagePresentation, scale), 24);
    assert_eq!(std::mem::offset_of!(ReaderPagePresentation, opaque), 28);
    assert_eq!(std::mem::offset_of!(ReaderPagePresentation, has_duration), 32);
    assert_eq!(std::mem::offset_of!(ReaderPagePresentation, page_duration), 36);
    assert_eq!(std::mem::size_of::<ReaderTransitionLayer>(), 304);
    assert_eq!(std::mem::align_of::<ReaderTransitionLayer>(), 4);
    assert_eq!(std::mem::offset_of!(ReaderTransitionLayer, present), 0);
    assert_eq!(std::mem::offset_of!(ReaderTransitionLayer, source), 4);
    assert_eq!(std::mem::offset_of!(ReaderTransitionLayer, x), 8);
    assert_eq!(std::mem::offset_of!(ReaderTransitionLayer, h), 20);
    assert_eq!(std::mem::offset_of!(ReaderTransitionLayer, offset_x), 24);
    assert_eq!(std::mem::offset_of!(ReaderTransitionLayer, opacity), 36);
    assert_eq!(std::mem::offset_of!(ReaderTransitionLayer, mask), 40);
    assert_eq!(std::mem::offset_of!(ReaderTransitionLayer, clip_count), 44);
    assert_eq!(std::mem::offset_of!(ReaderTransitionLayer, clips), 48);
    assert_eq!(std::mem::size_of::<ReaderTransitionFrame>(), 616);
    assert_eq!(std::mem::align_of::<ReaderTransitionFrame>(), 4);
    assert_eq!(std::mem::offset_of!(ReaderTransitionFrame, layers), 0);
    assert_eq!(std::mem::offset_of!(ReaderTransitionFrame, progress), 608);
    assert_eq!(std::mem::offset_of!(ReaderTransitionFrame, done), 612);
    // The new link fields sit at the end of the 68-byte record.
    assert_eq!(std::mem::size_of::<ReaderLink>(), 68);
    assert_eq!(std::mem::offset_of!(ReaderLink, flags), 56);
    assert_eq!(std::mem::offset_of!(ReaderLink, hint_offset), 60);
    assert_eq!(std::mem::offset_of!(ReaderLink, hint_len), 64);
    // The codes are the numbers Kotlin and Swift name in their constants.
    assert_eq!((READER_TRANS_REPLACE, READER_TRANS_FADE), (0, 11));
    assert_eq!((READER_LINK_NAMED, READER_LINK_GOTOR), (4, 5));
    assert_eq!(READER_HINT_FULL_SCREEN, 8);
    assert_eq!((READER_GOTOR_FLAG_BLOCKED, READER_GOTOR_FLAG_NEW_WINDOW, READER_GOTOR_FLAG_SAME_WINDOW, READER_GOTOR_FLAG_HAS_DEST_NAME), (1, 2, 4, 8));
    assert_eq!((READER_NAMED_CUSTOM, READER_NAMED_GO_FORWARD), (0, 7));
}

#[test]
fn the_page_says_its_transition_hold_and_full_screen() {
    let d = opened();
    unsafe {
        assert_eq!(reader_page_hints(d) & READER_HINT_FULL_SCREEN, READER_HINT_FULL_SCREEN);
        let mut p = ReaderPagePresentation::default();
        assert_eq!(reader_page_presentation(d, 0, &mut p), ReaderStatus::Ok);
        assert_eq!((p.has_transition, p.style), (1, READER_TRANS_DISSOLVE));
        assert!((p.duration - 2.0).abs() < 1e-6, "{}", p.duration);
        assert_eq!((p.dimension, p.motion), (READER_TRANS_DIM_H, READER_TRANS_MOTION_IN));
        assert_eq!(p.direction, 0);
        assert!((p.scale - 1.0).abs() < 1e-6);
        assert_eq!((p.opaque, p.has_duration), (0, 1));
        assert!((p.page_duration - 3.0).abs() < 1e-6, "{}", p.page_duration);
        // Past the last page, and no out pointer: a status, never a write.
        assert_eq!(reader_page_presentation(d, 1, &mut p), ReaderStatus::PageOutOfRange);
        assert_eq!(reader_page_presentation(d, 0, ptr::null_mut()), ReaderStatus::InvalidArgument);
        assert_eq!(reader_page_presentation(ptr::null(), 0, &mut p), ReaderStatus::InvalidArgument);
        reader_close(d);
    }
}

/// A link's strings by its own offsets.
unsafe fn link_texts(link: &ReaderLink, strings: &[u8]) -> (String, String, String) {
    let at = |offset: u32, len: u32| {
        let (a, b) = (offset as usize, (offset + len) as usize);
        if b <= strings.len() { String::from_utf8_lossy(&strings[a..b]).into_owned() } else { String::new() }
    };
    (at(link.uri_offset, link.uri_len), at(link.view_offset, link.view_len), at(link.hint_offset, link.hint_len))
}

#[test]
fn named_and_remote_links_are_what_the_apps_read() {
    let d = opened();
    unsafe {
        let mut l = ptr::null_mut();
        assert_eq!(reader_links_open(d, 0, &mut l), ReaderStatus::Ok);
        let mut n = 0usize;
        let items = std::slice::from_raw_parts(reader_links_items(l, &mut n), n).to_vec();
        let mut len = 0usize;
        let strings = std::slice::from_raw_parts(reader_links_strings(l, &mut len), len).to_vec();
        reader_links_free(l);
        assert_eq!(items.len(), 4);

        // A named action: its code, and its `/N` name as the file writes it.
        let named = items.iter().find(|i| i.kind == READER_LINK_NAMED).expect("a named link");
        let (_, command, _) = link_texts(named, &strings);
        assert_eq!((named.view_kind, command.as_str()), (READER_NAMED_NEXT_PAGE, "NextPage"));
        assert_eq!(named.page, -1);

        // A safe remote file: its display name, its relative hint, /NewWindow, and its page and top.
        let remote: Vec<&ReaderLink> = items.iter().filter(|i| i.kind == READER_LINK_GOTOR).collect();
        assert_eq!(remote.len(), 3);
        let safe = remote.iter().find(|i| i.flags & READER_GOTOR_FLAG_BLOCKED == 0 && i.page >= 0).expect("a safe remote link");
        let (file, _, hint) = link_texts(safe, &strings);
        assert_eq!((file.as_str(), hint.as_str()), ("report.pdf", "report.pdf"));
        assert_eq!(safe.flags & READER_GOTOR_FLAG_NEW_WINDOW, READER_GOTOR_FLAG_NEW_WINDOW);
        assert_eq!(safe.page, 0);
        assert!((safe.top - 100.0).abs() < 1.0, "{}", safe.top);

        // A blocked remote file: the raw name as written, and the flag, never a URI the app opens.
        let blocked = remote.iter().find(|i| i.flags & READER_GOTOR_FLAG_BLOCKED != 0).expect("a blocked remote link");
        let (raw, _, _) = link_texts(blocked, &strings);
        assert_eq!(raw, "https://example.com/x.pdf");
        assert_eq!(blocked.flags & READER_GOTOR_FLAG_NEW_WINDOW, 0);

        // A remote named destination: the name for reader_resolve_remote_dest, and no page here.
        let named_dest = remote.iter().find(|i| i.flags & READER_GOTOR_FLAG_HAS_DEST_NAME != 0).expect("a remote named destination");
        let (_, dest, _) = link_texts(named_dest, &strings);
        assert_eq!(dest, "Intro");
        assert_eq!((named_dest.page, named_dest.top.is_nan()), (-1, true));
        reader_close(d);
    }
}

#[test]
fn a_remote_destination_resolves_against_the_target() {
    let d = opened();
    unsafe {
        let (mut page, mut top) = (0u32, 0.0f32);
        // An explicit page, with and without a top in user space.
        assert_eq!(reader_resolve_remote_dest(d, 0, f32::NAN, ptr::null(), &mut page, &mut top), ReaderStatus::Ok);
        assert_eq!((page, top.is_nan()), (0, true));
        assert_eq!(reader_resolve_remote_dest(d, 0, 100.0, ptr::null(), &mut page, &mut top), ReaderStatus::Ok);
        assert!((top - 300.0).abs() < 1.0, "{top}");
        // A named destination through the catalog's /Names /Dests tree.
        let name = CString::new("Intro").unwrap();
        assert_eq!(reader_resolve_remote_dest(d, -1, f32::NAN, name.as_ptr(), &mut page, &mut top), ReaderStatus::Ok);
        assert_eq!(page, 0);
        assert!((top - 300.0).abs() < 1.0, "{top}");
        // A name it doesn't have, and no destination at all.
        let missing = CString::new("Missing").unwrap();
        assert_eq!(reader_resolve_remote_dest(d, -1, f32::NAN, missing.as_ptr(), &mut page, &mut top), ReaderStatus::InvalidArgument);
        assert_eq!(reader_resolve_remote_dest(d, -1, f32::NAN, ptr::null(), &mut page, &mut top), ReaderStatus::InvalidArgument);
        reader_close(d);
    }
}

#[test]
fn a_transition_plan_samples_and_paints_its_mask() {
    let d = opened();
    unsafe {
        let mut p = ReaderPagePresentation::default();
        assert_eq!(reader_page_presentation(d, 0, &mut p), ReaderStatus::Ok);
        let rect = ReaderRect { x0: 0.0, y0: 0.0, x1: 400.0, y1: 400.0 };
        let mut plan = ptr::null_mut();
        assert_eq!(reader_transition_plan_new(&p, 0, 0, 1, 400.0, 400.0, rect, rect, &mut plan), ReaderStatus::Ok);
        assert!(!plan.is_null());
        assert_eq!(reader_transition_plan_duration_ms(plan), 2000);
        assert_eq!(reader_transition_plan_has_mask(plan), 1);

        // The cut at 0, both pages halfway (the new one behind the Dissolve mask), the new alone.
        let mut f = ReaderTransitionFrame::default();
        assert_eq!(reader_transition_plan_sample(plan, 0.0, &mut f), ReaderStatus::Ok);
        assert_eq!((f.layers[0].present, f.layers[1].present, f.done), (1, 0, 0));
        assert!((f.progress - 0.0).abs() < 1e-6);
        assert_eq!(reader_transition_plan_sample(plan, 0.5, &mut f), ReaderStatus::Ok);
        assert_eq!((f.layers[0].present, f.layers[1].present, f.done), (1, 1, 0));
        assert_eq!((f.layers[0].source, f.layers[1].source), (READER_LAYER_OLD, READER_LAYER_NEW));
        assert_eq!(f.layers[1].mask, READER_TRANS_MASK_DISSOLVE);
        assert!((f.progress - 0.5).abs() < 1e-6);
        assert_eq!(reader_transition_plan_sample(plan, 1.0, &mut f), ReaderStatus::Ok);
        assert_eq!((f.layers[0].present, f.layers[1].present, f.done), (0, 1, 1));

        // The cells revealed by (0, 1] come from the new page: the whole 4 x 4 tile.
        let (w, h) = (4u32, 4u32);
        let mut dst = vec![0u8; (w * h * 4) as usize];
        let new = vec![200u8; (w * h * 4) as usize];
        assert_eq!(reader_transition_plan_apply_mask_delta(plan, dst.as_mut_ptr(), new.as_ptr(), dst.len(), w, h, 0.0, 1.0), ReaderStatus::Ok);
        assert!(dst.iter().all(|&b| b == 200));
        // A buffer too small, a plan without a mask, and a null plan.
        assert_eq!(reader_transition_plan_apply_mask_delta(plan, dst.as_mut_ptr(), new.as_ptr(), 8, w, h, 0.0, 0.5), ReaderStatus::InvalidArgument);
        assert_eq!(reader_transition_plan_sample(ptr::null(), 0.5, &mut f), ReaderStatus::InvalidArgument);
        reader_transition_plan_free(plan);
        reader_transition_plan_free(ptr::null_mut());
        assert_eq!(reader_transition_plan_duration_ms(ptr::null()), 0);
        assert_eq!(reader_transition_plan_has_mask(ptr::null()), 0);

        // Reduce Motion plays the same page as a short fade, with no mask and no travel.
        let mut calm = ptr::null_mut();
        assert_eq!(reader_transition_plan_new(&p, 1, 0, 1, 400.0, 400.0, rect, rect, &mut calm), ReaderStatus::Ok);
        assert_eq!(reader_transition_plan_duration_ms(calm), 150);
        assert_eq!(reader_transition_plan_has_mask(calm), 0);
        reader_transition_plan_free(calm);

        // A null spec, a stage that isn't a size, and a cut with no transition at all.
        assert_eq!(reader_transition_plan_new(ptr::null(), 0, 0, 1, 400.0, 400.0, rect, rect, &mut plan), ReaderStatus::InvalidArgument);
        assert_eq!(reader_transition_plan_new(&p, 0, 0, 1, f32::NAN, 400.0, rect, rect, &mut plan), ReaderStatus::InvalidArgument);
        let cut = ReaderPagePresentation::default();
        assert_eq!(reader_transition_plan_new(&cut, 0, 0, 1, 400.0, 400.0, rect, rect, &mut plan), ReaderStatus::Ok);
        assert_eq!((reader_transition_plan_duration_ms(plan), reader_transition_plan_has_mask(plan)), (0, 0));
        assert_eq!(reader_transition_plan_sample(plan, 0.5, &mut f), ReaderStatus::Ok);
        reader_transition_plan_free(plan);
        reader_close(d);
    }
}