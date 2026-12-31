/* The C interface to the reader core: generated from crates/ffi/src by cbindgen
   (cargo run -p reader-ffi --example header); don't edit.

   Threads: every call may block (opening reads the file, a render rasterises); make them off the
   main thread, except the cheap getters on a result (counts, arrays, strings) and
   reader_cancel_cancel, which only sets a flag. A document is safe to use from several threads at
   once (renders of different tiles in parallel are the intended use); closing it must come after
   every other call on it has returned. Results (text, search, outline, links) are immutable and
   may be read from any thread until freed.

   Memory: every pointer a result hands out stays valid until that result is freed. Strings are
   UTF-8, not NUL-terminated, as offsets and lengths into the result's string bytes. Nothing the
   caller passes in is kept after the call returns.

   Errors: a call that can fail returns a ReaderStatus; on failure reader_last_error() gives an
   English message for logs, valid on that thread until its next failing call. No panic crosses
   this interface: one inside a call is READER_STATUS_INTERNAL.

   Media: reader_page_media lists a page's clips (dictionaries only; nothing is decoded), and
   reader_page_media_flags answers whether there are any for the scroll path. Bytes are read
   with reader_media_stream_open and reader_media_stream_read_at, in the chunks a player asks
   for (a 200 MB movie never crosses as one array), or written into the caller's descriptor with
   reader_media_write_fd. Free every list (reader_media_list_free) and stream
   (reader_media_stream_free).

   Layers: reader_layers_open lists the optional content groups as the panel shows them
   (ReaderLayerRow records depth first, and one string buffer of names) with the state they were
   read with (ReaderLayerState: whether there is anything to show, whether it is the file's default
   configuration, and the generation tiles carry). reader_layer_set_visible is the panel's toggle,
   where a /Locked group does not move; reader_layers_apply_ocg_state runs a link's or a bookmark's
   SetOCGState action, as JSON, which does (ISO 32000-2 12.6.4.13). Free the list
   (reader_layers_free).

   Coordinates: page space is points (1/72 inch) from the displayed page's top-left, y down, the
   page's rotation applied. A render's pixels are page space times scale.

   3D: reader_page_models_3d lists a page's /Subtype /3D annotations (dictionaries only);
   reader_3d_open decodes one into a Reader3DScene. The geometry getters point at the scene's
   immutable arena: they stay valid until reader_3d_free, may be read from any thread meanwhile,
   and are destroyed by that call (GPU buffers that alias them first). A scene does not borrow the
   document, so reader_close may come before reader_3d_free, which is the tab-close order. State
   changes (orbit, pan, zoom, views, lighting, cross-section, node visibility) and the camera
   snapshot are serialised by the scene's own lock. Colour is linear, matrices column-major. */


#ifndef READER_H
#define READER_H

#include <stdarg.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>

/**
 * The interface's version: bumped when a call or a record changes, so an app can check the
 * library it loaded is the one it was built against.
 */
#define READER_ABI_VERSION 56

/**
 * Don't draw annotation appearances (form fields, stamps): a render flag.
 */
#define READER_RENDER_NO_ANNOTATIONS 1

/**
 * Opaque RGBX instead of premultiplied RGBA: the same bytes over a page (every pixel's
 * alpha is 255), and paper, not transparent, past the page's edge. Android's
 * `ARGB_8888` `Bitmap` with `setHasAlpha(false)`. A render flag.
 */
#define READER_RENDER_RGBX 2

/**
 * Opaque BGRX: blue, green, red, 255 in memory (32-bit little-endian, the alpha skipped: iOS's
 * `noneSkipFirst | byteOrder32Little`, Core Animation's native format), paper past the page's
 * edge. A render flag; not with READER_RENDER_RGBX.
 */
#define READER_RENDER_BGRX 4

/**
 * The render stopped at its budget (a hostile or absurdly heavy page) and shows what was drawn
 * until then: a flag a render reports.
 */
#define READER_RENDERED_TRUNCATED 1

/**
 * Leave notes off the page (sticky notes, drawn at one size at any zoom): the app draws them as
 * markers (`reader_document_note_markers`). A render flag.
 */
#define READER_RENDER_NO_NOTES 8

/**
 * Draw light text on dark paper for reading. A view-only render flag.
 */
#define READER_RENDER_DARK_PAGES 16

/**
 * Document formats (reader_document_format).
 */
#define READER_FORMAT_PDF 0

#define READER_FORMAT_EPUB 1

#define READER_FORMAT_DJVU 2

#define READER_FORMAT_OFD 3

#define READER_FORMAT_OTHER 255

/**
 * Built-in formats that settings can disable (reader_enabled_formats): PDF is always enabled.
 */
#define READER_FORMAT_BIT_EPUB (1 << 0)

#define READER_FORMAT_BIT_DJVU (1 << 1)

#define READER_FORMAT_BIT_OFD (1 << 2)

/**
 * Document capabilities (reader_document_capabilities): what its format can do.
 */
#define READER_CAP_FIXED_PAGE (1 << 0)

#define READER_CAP_REFLOWABLE (1 << 1)

#define READER_CAP_EDITABLE (1 << 2)

#define READER_CAP_TEXT (1 << 3)

#define READER_CAP_OUTLINE (1 << 4)

#define READER_CAP_LINKS (1 << 5)

#define READER_CAP_FORMS (1 << 6)

#define READER_CAP_LAYERS (1 << 7)

#define READER_CAP_ANNOTATIONS (1 << 8)

#define READER_CAP_SIGNATURES (1 << 9)

#define READER_CAP_VISUAL_SEALS (1 << 10)

#define READER_CAP_ATTACHMENTS (1 << 11)

#define READER_CAP_MEDIA (1 << 12)

#define READER_CAP_MODEL_3D (1 << 13)

#define READER_CAP_SCRIPTS (1 << 14)

#define READER_CAP_DISPLAY_LIST (1 << 15)

#define READER_CAP_OCR_CANDIDATE (1 << 16)

#define READER_CAP_CONVERT_TO_PDF (1 << 17)

#define READER_CAP_SYNCTEX (1 << 18)

/**
 * Page theme bits: bits 0..3 select the kind (0 original, 1 dark, 2 sepia, 3 sage,
 * 4 custom), bit 3 inverts images on dark themes, bits 8..32 hold custom paper as
 * 0xRRGGBB, and bits 32..56 hold custom ink as 0xRRGGBB. Original: white paper,
 * black ink.
 */
#define READER_PAGE_THEME_ORIGINAL 0

/**
 * Dark paper and light ink, colour images kept: kind 1.
 */
#define READER_PAGE_THEME_DARK 1

/**
 * Warm sepia paper and ink: kind 2.
 */
#define READER_PAGE_THEME_SEPIA 2

/**
 * Soft green paper and ink: kind 3.
 */
#define READER_PAGE_THEME_SAGE 3

/**
 * Custom paper and ink, from bits 8..32 and bits 32..56: kind 4.
 */
#define READER_PAGE_THEME_CUSTOM 4

/**
 * Bit 3: on dark themes, invert raster image lightness while keeping hue.
 */
#define READER_PAGE_THEME_INVERT_IMAGES 8

/**
 * Every pixel of the tile is the same (blank paper, a margin): its colour is the first pixel's,
 * so an app can show that colour and let go of the pixels. A flag a render reports.
 */
#define READER_RENDERED_SOLID 2

/**
 * The file asks to be shown two pages side by side (`/PageLayout` `TwoPageLeft`, `TwoPageRight`,
 * `TwoColumnLeft` or `TwoColumnRight`): reader_page_hints.
 */
#define READER_HINT_TWO_PAGES 1

/**
 * Side by side, the first page alone (a cover: `TwoPageRight`, `TwoColumnRight`), as the desktop
 * pairs spreads.
 */
#define READER_HINT_COVER_ALONE 2

/**
 * Its pages are read right to left (`/ViewerPreferences /Direction /R2L`): a spread's first page
 * on the right.
 */
#define READER_HINT_RIGHT_TO_LEFT 4

/**
 * The catalog asks to open in presentation mode (`/PageMode /FullScreen`).
 */
#define READER_HINT_FULL_SCREEN 8

/**
 * reader_page_sizes: read every page's size (a long document: from a worker), not the quick
 * layout.
 */
#define READER_PAGE_SIZES_EXACT 1

/**
 * Search flags.
 */
#define READER_SEARCH_CASE_SENSITIVE 1

#define READER_SEARCH_WHOLE_WORD 2

/**
 * "cafe" finds "café".
 */
#define READER_SEARCH_IGNORE_DIACRITICS 4

/**
 * The query is a regular expression (Rust's `regex` syntax).
 */
#define READER_SEARCH_REGEX 8

/**
 * Selection granularities: a caret between characters, a word, a line.
 */
#define READER_SELECT_CHAR 0

#define READER_SELECT_WORD 1

#define READER_SELECT_LINE 2

/**
 * The ends of a selection, for reader_selection_move: the start (a handle before the text) and
 * the end.
 */
#define READER_SELECTION_START 0

#define READER_SELECTION_END 1

/**
 * Trim levels (reader_trim). MODERATE: memory is getting low (Android's TRIM_MEMORY_RUNNING_LOW):
 * let go of what isn't for the pages drawn last. ALL: memory is short or the app is out of
 * sight (a memory warning on iOS; TRIM_MEMORY_RUNNING_CRITICAL, UI_HIDDEN and above): let go of
 * every cache, rebuilt as pages are drawn again.
 */
#define READER_TRIM_MODERATE 1

#define READER_TRIM_ALL 2

/**
 * What a link's target is (`ReaderLink.kind`).
 *
 * A page in this document: `page` 0-based and `top` (NaN when it names none). A URI: `page` -1
 * and `uri_len` > 0. A `GoTo3DView` action: a 3D annotation and the view it selects. A
 * `SetOCGState` action: the action as JSON (`uri_offset`/`uri_len`, as reader_layers_apply_ocg_state
 * takes it), and, when the action chains to a page (`/Next` to a `GoTo`), that page in `page` and
 * `top` too: a tap switches the layers and turns to the page.
 */
#define READER_LINK_GOTO 0

#define READER_LINK_URI 1

#define READER_LINK_GOTO_3D 2

#define READER_LINK_SET_OCG_STATE 3

/**
 * A viewer command (`/S /Named`): `view_kind` is READER_NAMED_*, and its `/N` name is in the
 * links' strings (the name a CUSTOM command carries).
 */
#define READER_LINK_NAMED 4

/**
 * A place in another file (`/S /GoToR`): the file's display name in `uri_offset`/`uri_len`, its
 * relative hint in `hint_offset`/`hint_len`, READER_GOTOR_FLAG_* in `flags`, and the destination in
 * `page`/`top` or (when it names one) in the links' strings for reader_resolve_remote_dest.
 */
#define READER_LINK_GOTOR 5

/**
 * A `SubmitForm` action: its URL, fields, Table 237 flags, display host and refusal as JSON in
 * `uri_offset`/`uri_len` (as `READER_LINK_SET_OCG_STATE` carries its action). Never sent by the
 * core.
 */
#define READER_LINK_SUBMIT_FORM 6

/**
 * A `Launch` action's file or command in `uri_offset`/`uri_len`: data, never run.
 */
#define READER_LINK_LAUNCH 7

/**
 * A named action's command (a READER_LINK_NAMED link's `view_kind`).
 */
#define READER_NAMED_CUSTOM 0

#define READER_NAMED_NEXT_PAGE 1

#define READER_NAMED_PREV_PAGE 2

#define READER_NAMED_FIRST_PAGE 3

#define READER_NAMED_LAST_PAGE 4

#define READER_NAMED_PRINT 5

#define READER_NAMED_GO_BACK 6

#define READER_NAMED_GO_FORWARD 7

/**
 * What a `GoToR` link's `flags` says.
 */
#define READER_GOTOR_FLAG_BLOCKED 1

#define READER_GOTOR_FLAG_NEW_WINDOW 2

#define READER_GOTOR_FLAG_SAME_WINDOW 4

#define READER_GOTOR_FLAG_HAS_DEST_NAME 8

/**
 * The view a `GoTo3DView` link selects (`ReaderLink.view_kind`): the action's `/V`, as
 * `reader_3d_set_view`'s `kind`.
 */
#define READER_LINK_3D_VIEW_DEFAULT 0

#define READER_LINK_3D_VIEW_FIRST 1

#define READER_LINK_3D_VIEW_LAST 2

#define READER_LINK_3D_VIEW_NEXT 3

#define READER_LINK_3D_VIEW_PREV 4

#define READER_LINK_3D_VIEW_INDEX 5

#define READER_LINK_3D_VIEW_NAME 6

/**
 * Repair kinds: the cross-reference table rebuilt by scanning the file; streams whose length was
 * wrong; the page tree's counts wrong; object streams that couldn't be read (their objects
 * missing); the file's end missing (later changes may be missing).
 */
#define READER_REPAIR_XREF_REBUILT 0

#define READER_REPAIR_STREAM_LENGTH 1

#define READER_REPAIR_PAGE_TREE 2

#define READER_REPAIR_OBJECT_STREAM 3

#define READER_REPAIR_TRUNCATED 4

/**
 * `reader_document_annot_text`'s fields: the text (`/Contents`), who wrote it (`/T`), when
 * it last changed (`/M`, ISO 8601), a reply's review state (`/State`: Accepted …), and the
 * words a highlight, underline or strike-through covers.
 */
#define READER_ANNOT_CONTENTS 0

#define READER_ANNOT_AUTHOR 1

#define READER_ANNOT_MODIFIED 2

#define READER_ANNOT_STATE 3

#define READER_ANNOT_QUOTE 4

/**
 * reader_figure_image's formats: the image's own file as stored (JPEG, JPEG 2000), or a PNG of
 * its pixels (an image stored decoded).
 */
#define READER_IMAGE_JPEG 1

#define READER_IMAGE_JP2 2

#define READER_IMAGE_PNG 3

/**
 * The most pixels reader_figure_image decodes (4096 x 4096): an image stored decoded that's bigger
 * comes back as none, so the app renders the region at screen scale. Decoding one and making it a
 * PNG peaked at about 12 bytes a pixel (noise; a smooth picture 3), and Android copies the file
 * once more: 200 MB at this size, 300 MB at 24 megapixels. A 300 dpi page (8.7 megapixels) and
 * every screen at twice its size fit; a JPEG or JPEG 2000 is returned as stored, whatever its size.
 */
#define READER_FIGURE_IMAGE_MAX_PIXELS (16 << 20)

/**
 * reader_export's formats: Markdown (CommonMark with GFM tables and footnotes, figures left out),
 * plain text (a paragraph a line), Word (.docx: Word's own heading styles, lists, tables,
 * footnotes, links, figures drawn from the page), Excel (.xlsx: a sheet per table, numbers as
 * numbers; with no tables, the paragraphs), and PDF (a PDF copy; other formats as page images
 * with a text layer).
 */
#define READER_EXPORT_MARKDOWN 0

#define READER_EXPORT_TEXT 1

#define READER_EXPORT_DOCX 2

#define READER_EXPORT_XLSX 3

#define READER_EXPORT_PDF 4

/**
 * Annotation kinds (`ReaderAnnot::kind`, and what reader_edit_mark_selection and
 * reader_edit_add_shape make). OTHER: one this interface doesn't edit (a link, a form widget, a
 * stamp): it can be deleted, not changed.
 */
#define READER_MARKUP_OTHER 0

#define READER_MARKUP_HIGHLIGHT 1

#define READER_MARKUP_UNDERLINE 2

#define READER_MARKUP_STRIKE 3

#define READER_MARKUP_NOTE 4

#define READER_MARKUP_INK 5

#define READER_MARKUP_SQUARE 6

#define READER_MARKUP_ARROW 7

#define READER_MARKUP_TEXT_BOX 8

/**
 * A signature placed here (reader_edit_add_signature_*): moved, resized and deleted, not
 * restyled.
 */
#define READER_MARKUP_SIGNATURE 9

/**
 * A stamp placed here (reader_edit_place_stamp): moved, resized, turned and deleted; its text
 * is its words, for a screen reader.
 */
#define READER_MARKUP_STAMP 10

/**
 * A 3D annotation (`/Subtype /3D`): listed by `reader_page_media`; never editable. Appended so
 * the existing kinds' numbers don't move.
 */
#define READER_MARKUP_3D 11

/**
 * Whether the document's file is still the one the edits are on (reader_edit_fit). SAME: it is.
 */
#define READER_FIT_SAME 0

/**
 * It's there, with other bytes (another app, a sync or the desktop wrote it): the edits stay on
 * the bytes they were made on (a recovery replays onto those), and Save refuses
 * (READER_STATUS_CHANGED). Ask: Save as a Copy (reader_edit_save_as), Replace
 * (reader_edit_save_over) or Discard (reader_edit_discard).
 */
#define READER_FIT_CHANGED 1

/**
 * It's gone (moved, renamed or deleted; or the session began from its journal,
 * reader_edit_begin_journal): Save refuses (READER_STATUS_GONE): offer Save As.
 */
#define READER_FIT_MISSING 2

/**
 * What can be done to an annotation (`ReaderAnnot::abilities`): move it, resize it (its
 * rectangle stretched to another), restyle it (colour, opacity, width, a note's or text box's
 * text). Text marks belong to their text: restyled only. Any annotation can be deleted.
 */
#define READER_ANNOT_MOVABLE 1

#define READER_ANNOT_RESIZABLE 2

#define READER_ANNOT_RESTYLABLE 4

/**
 * Turned to any angle about its centre (reader_edit_turn_stamp).
 */
#define READER_ANNOT_TURNABLE 8

/**
 * Reduce File Size's levels (reader_edit_reduce): the lossless rewrite (every page looks the
 * same); also images finer than 150 dpi scaled down and saved as JPEG at quality 75; finer than
 * 72 dpi, at quality 60.
 */
#define READER_REDUCE_LOSSLESS 0

#define READER_REDUCE_BALANCED 1

#define READER_REDUCE_SMALLEST 2

/**
 * Why a match wasn't replaced, in kind (ReaderRefusal::kind).
 */
#define READER_REFUSED_OTHER 0

/**
 * Its line would change: a run continues its words, or the new text would reach one.
 */
#define READER_REFUSED_LAYOUT 1

/**
 * It runs over more than one line.
 */
#define READER_REFUSED_LINES 2

/**
 * It runs over several runs (styles, fonts).
 */
#define READER_REFUSED_STYLES 3

/**
 * Its text can't be edited yet (turned, right to left, an unusual font).
 */
#define READER_REFUSED_TEXT 4

/**
 * Stamp positions (reader_edit_add_stamp), the desktop's Stamp: at an edge or a corner of the
 * page, 28 points in, or across its middle at 45 degrees as a watermark.
 */
#define READER_STAMP_TOP_LEFT 0

#define READER_STAMP_TOP 1

#define READER_STAMP_TOP_RIGHT 2

#define READER_STAMP_LEFT 3

#define READER_STAMP_CENTER 4

#define READER_STAMP_RIGHT 5

#define READER_STAMP_BOTTOM_LEFT 6

#define READER_STAMP_BOTTOM 7

#define READER_STAMP_BOTTOM_RIGHT 8

#define READER_STAMP_WATERMARK 9

/**
 * Form field kinds (`ReaderField::kind`). OTHER: a push button, which isn't filled.
 */
#define READER_FIELD_OTHER 0

#define READER_FIELD_TEXT 1

#define READER_FIELD_CHECKBOX 2

#define READER_FIELD_RADIO 3

/**
 * A combo box (READER_FIELD_COMBO) or a list box.
 */
#define READER_FIELD_CHOICE 4

/**
 * A signature field: where a signature goes (place one in its rectangle).
 */
#define READER_FIELD_SIGNATURE 5

/**
 * Field flags (`ReaderField::flags`).
 */
#define READER_FIELD_READ_ONLY 1

#define READER_FIELD_MULTILINE 2

#define READER_FIELD_PASSWORD 4

/**
 * Text in `max_len` evenly spaced cells.
 */
#define READER_FIELD_COMB 8

#define READER_FIELD_COMBO 16

/**
 * A combo box that takes text of its own besides its options.
 */
#define READER_FIELD_EDITABLE 32

#define READER_FIELD_MULTI_SELECT 64

/**
 * The field's `/Ff` required bit: a value must be there before the form is submitted.
 */
#define READER_FIELD_REQUIRED (1 << 13)

/**
 * A push button (`/Ff` bit 17): it takes no value; a tap runs its action.
 */
#define READER_FIELD_PUSHBUTTON (1 << 7)

/**
 * The widget isn't drawn (`/F` `Hidden`).
 */
#define READER_FIELD_HIDDEN (1 << 14)

/**
 * The widget isn't shown on screen (`/F` `NoView`), though it prints.
 */
#define READER_FIELD_NO_VIEW (1 << 15)

/**
 * The widget doesn't print (`/F` without `Print`).
 */
#define READER_FIELD_NO_PRINT (1 << 16)

/**
 * The widget has an action (`/A`) or additional actions (`/AA`).
 */
#define READER_FIELD_HAS_ACTION (1 << 8)

/**
 * Its `/AA /K` (a keystroke script).
 */
#define READER_FIELD_JS_KEYSTROKE (1 << 9)

/**
 * Its `/AA /V` (a validation script).
 */
#define READER_FIELD_JS_VALIDATE (1 << 10)

/**
 * Its `/AA /C` (a calculation script).
 */
#define READER_FIELD_JS_CALCULATE (1 << 11)

/**
 * Its `/AA /F` (a formatting script).
 */
#define READER_FIELD_JS_FORMAT (1 << 12)

/**
 * What a document's catalog says about scripts (`reader_document_javascript`, reader-core's
 * `JsProbe`): a hint, read at open. A page's, a field's or an annotation's `/AA` isn't in the
 * catalog, so a document whose catalog has none may still run a field's script.
 */
#define READER_JS_HAS_NAMES 1

#define READER_JS_HAS_OPEN_ACTION (1 << 1)

/**
 * Its `/OpenAction`, or an action its `/Next` chains to, is JavaScript.
 */
#define READER_JS_HAS_OPEN_ACTION_JS (1 << 2)

#define READER_JS_HAS_DOC_ACTIONS (1 << 3)

#define READER_JS_HAS_ACROFORM (1 << 4)

#define READER_JS_HAS_CALCULATION_ORDER (1 << 5)

#define READER_JS_HAS_XFA (1 << 6)

/**
 * `reader_js_state`'s bits: a session has scripts (`reader_js_begin` with `enabled`), and its VM
 * is still usable, not poisoned by a limit, read-only (certified `/DocMDP /P = 1`) or holding
 * timers.
 */
#define READER_JS_ACTIVE 1

#define READER_JS_ENABLED (1 << 1)

#define READER_JS_POISONED (1 << 2)

#define READER_JS_READONLY (1 << 3)

#define READER_JS_PENDING_TIMERS (1 << 4)

#define READER_BLOCK_SPLIT 0

#define READER_BLOCK_JOIN 1

/**
 * What a paragraph's edit does where it grows past the room it can make below it.
 */
#define READER_GROW_PUSH 0

#define READER_GROW_OVERLAP 1

#define READER_GROW_FIT 2

/**
 * A library stamp's kind (reader_stamps_kind).
 */
#define READER_STAMP_WORDS 1

#define READER_STAMP_IMAGE 2

/**
 * A text stamp's frame (reader_stamps_add_words).
 */
#define READER_STAMP_BORDER_NONE 0

#define READER_STAMP_BORDER_BOX 1

#define READER_STAMP_BORDER_DOUBLE 2

/**
 * ANDROID_BITMAP_FORMAT_RGBA_8888: `Bitmap.Config.ARGB_8888`, R, G, B, A in memory.
 */
#define RGBA_8888 1

/**
 * The row is a heading from `/Order`, not a group: it has no id and no state.
 */
#define READER_LAYER_FLAG_LABEL 1

/**
 * The group is on in the state the document is in.
 */
#define READER_LAYER_FLAG_VISIBLE 2

/**
 * The group is on in the document's default configuration (`/OCProperties /D`).
 */
#define READER_LAYER_FLAG_DEFAULT_VISIBLE 4

/**
 * `/Locked`: the panel can't toggle it (an action still can).
 */
#define READER_LAYER_FLAG_LOCKED 8

/**
 * The row has rows under it (they follow it in the flattened list).
 */
#define READER_LAYER_FLAG_HAS_CHILDREN 16

/**
 * The group is in a radio-button group (`/RBGroups`): turning it on turns its siblings off.
 */
#define READER_LAYER_FLAG_RADIO_GROUP 32

/**
 * The annotation the clip's bytes came from: `/Sound`.
 */
#define READER_MEDIA_SOUND 1

/**
 * `/Movie`.
 */
#define READER_MEDIA_MOVIE 2

/**
 * `/Screen` with a rendition.
 */
#define READER_MEDIA_SCREEN 3

/**
 * `/RichMedia` (a PDF 2.0 media annotation, or a recovered legacy wrapper).
 */
#define READER_MEDIA_RICH 4

/**
 * `/3D`: listed, never played (see `READER_MEDIA_PLAYABLE`).
 */
#define READER_MEDIA_3D 5

/**
 * The bytes are in this file, so they can be streamed or written out.
 */
#define READER_MEDIA_EMBEDDED 1

/**
 * The clip is a path or a URL the document names: reported, never opened, nothing to stream.
 */
#define READER_MEDIA_EXTERNAL 2

/**
 * The annotation has a normal appearance (a poster the page renderer already draws).
 */
#define READER_MEDIA_HAS_POSTER 4

/**
 * Hidden or NoView: it may still be an action's target, but takes no clicks.
 */
#define READER_MEDIA_HIDDEN 8

/**
 * A video clip (its stream is a video container), not audio.
 */
#define READER_MEDIA_HAS_VIDEO 16

/**
 * `reader_media_stream_open` will serve it: embedded bytes in a container that plays.
 */
#define READER_MEDIA_PLAYABLE 32

/**
 * `/F` bit 4: its on-screen size doesn't scale with zoom.
 */
#define READER_MEDIA_NO_ZOOM 64

/**
 * `/F` bit 5: it keeps its orientation on a rotated page.
 */
#define READER_MEDIA_NO_ROTATE 128

/**
 * The stream's bytes are a window into the PDF's own buffer (no copy, no allocation): a player
 * that can map the file reads them with no copy at all.
 */
#define READER_MEDIA_STREAM_ZERO_COPY 1

/**
 * The stream's bytes are in a private spill file (a compressed or encrypted clip larger than the
 * RAM cap, written only because `/P /TF` allowed it).
 */
#define READER_MEDIA_STREAM_SPILLED 2

/**
 * Per-tab audio indicator states matching `reader_core::media::TabAudio`.
 */
#define READER_TAB_AUDIO_NONE 0

#define READER_TAB_AUDIO_PLAYING 1

#define READER_TAB_AUDIO_MUTED 2

/**
 * The annotation's `/3DD /Subtype` is missing or unrecognised: list it, never decode it.
 */
#define READER_3D_UNKNOWN 0

/**
 * ECMA-363 U3D.
 */
#define READER_3D_U3D 1

/**
 * ISO 14739-1 PRC.
 */
#define READER_3D_PRC 2

/**
 * `/3DA /AIS /L`: live as soon as it is activated.
 */
#define READER_3D_ACTIVATE_AUTO_START 1

/**
 * `/3DA /TB`: show the toolbar.
 */
#define READER_3D_ACTIVATE_TOOLBAR 2

/**
 * `/3DA /NP`: show the model-tree panel.
 */
#define READER_3D_ACTIVATE_NAVIGATION_PANEL 4

/**
 * `/3DA /A /PV`: activate when its page becomes visible.
 */
#define READER_3D_ACTIVATE_PAGE_VISIBLE 8

/**
 * `/3DI`: the author intended orbit/pan/zoom (not a security boundary).
 */
#define READER_3D_FLAG_INTERACTIVE 1

/**
 * A usable `/AP /N` poster exists: draw it before the model is ready.
 */
#define READER_3D_FLAG_HAS_POSTER 2

/**
 * A draw batch indexes `reader_3d_indices`.
 */
#define READER_3D_DRAW_TRIANGLES 1

/**
 * A draw batch indexes `reader_3d_lines`.
 */
#define READER_3D_DRAW_LINES 2

/**
 * A draw batch indexes `reader_3d_points`.
 */
#define READER_3D_DRAW_POINTS 4

/**
 * The scene has a wireframe edge list (`reader_3d_edges`).
 */
#define READER_3D_DRAW_EDGES 8

/**
 * The scene has a boundary/crease edge list (`reader_3d_creases`).
 */
#define READER_3D_DRAW_CREASES 16

/**
 * The node has geometry to draw.
 */
#define READER_3D_NODE_DRAWABLE 1

/**
 * The artwork carries animation for it (ignored: no playback in this version).
 */
#define READER_3D_NODE_ANIMATED 2

/**
 * The material's shader has lighting disabled: draw its base colour.
 */
#define READER_3D_MATERIAL_UNLIT 1

/**
 * The view is the annotation's resolved default (`/3DV`, else `/DV`, else the first).
 */
#define READER_3D_VIEW_FLAG_DEFAULT 1

/**
 * The view names a camera (`/C2W`); without one it shows the artwork's camera.
 */
#define READER_3D_VIEW_FLAG_HAS_CAMERA 2

/**
 * `/P` is orthographic.
 */
#define READER_3D_VIEW_FLAG_ORTHOGRAPHIC 4

/**
 * `/NA` overrides nodes.
 */
#define READER_3D_VIEW_FLAG_NODE_OVERRIDES 8

/**
 * The texture's pixels are sRGB.
 */
#define READER_3D_TEXTURE_SRGB 1

/**
 * The image carries an alpha channel.
 */
#define READER_3D_TEXTURE_HAS_ALPHA 2

/**
 * No codec here reads the encoded bytes: the material draws its base colour.
 */
#define READER_3D_TEXTURE_UNDECODABLE 4

/**
 * The camera's `/P` is orthographic.
 */
#define READER_3D_CAMERA_ORTHOGRAPHIC 1

/**
 * The file's camera frame is mirrored: the projection negates x.
 */
#define READER_3D_CAMERA_MIRROR_X 2

/**
 * The view names no `/BG`: the background is white, and an app may draw its own ground instead.
 */
#define READER_3D_CAMERA_NO_BACKGROUND 4

/**
 * `reader_3d_set_view`'s `kind`: the annotation's default view.
 */
#define READER_3D_VIEW_DEFAULT 0

/**
 * `/VA`'s first entry.
 */
#define READER_3D_VIEW_FIRST 1

/**
 * `/VA`'s last entry.
 */
#define READER_3D_VIEW_LAST 2

/**
 * The next `/VA` entry, wrapping.
 */
#define READER_3D_VIEW_NEXT 3

/**
 * The previous `/VA` entry, wrapping.
 */
#define READER_3D_VIEW_PREV 4

/**
 * A 0-based `/VA` index, in `index`.
 */
#define READER_3D_VIEW_INDEX 5

/**
 * A name matching `/IN` (then `/XN`), in `name`.
 */
#define READER_3D_VIEW_NAME 6

/**
 * Render modes, ISO 32000 Table 379 in declaration order (`/RM /Subtype`).
 */
#define READER_3D_MODE_SOLID 0

#define READER_3D_MODE_SOLID_WIREFRAME 1

#define READER_3D_MODE_TRANSPARENT 2

#define READER_3D_MODE_TRANSPARENT_WIREFRAME 3

#define READER_3D_MODE_BOUNDING_BOX 4

#define READER_3D_MODE_TRANSPARENT_BOUNDING_BOX 5

#define READER_3D_MODE_TRANSPARENT_BOUNDING_BOX_OUTLINE 6

#define READER_3D_MODE_WIREFRAME 7

#define READER_3D_MODE_SHADED_WIREFRAME 8

#define READER_3D_MODE_HIDDEN_WIREFRAME 9

#define READER_3D_MODE_VERTICES 10

#define READER_3D_MODE_SHADED_VERTICES 11

#define READER_3D_MODE_ILLUSTRATION 12

#define READER_3D_MODE_SOLID_OUTLINE 13

#define READER_3D_MODE_SHADED_ILLUSTRATION 14

/**
 * Lighting schemes, ISO 32000 Table 379 in declaration order (`/LS /Subtype`).
 */
#define READER_3D_LIGHT_ARTWORK 0

#define READER_3D_LIGHT_NONE 1

#define READER_3D_LIGHT_WHITE 2

#define READER_3D_LIGHT_DAY 3

#define READER_3D_LIGHT_NIGHT 4

#define READER_3D_LIGHT_HARD 5

#define READER_3D_LIGHT_PRIMARY 6

#define READER_3D_LIGHT_BLUE 7

#define READER_3D_LIGHT_RED 8

#define READER_3D_LIGHT_CUBE 9

#define READER_3D_LIGHT_CAD 10

#define READER_3D_LIGHT_HEADLAMP 11

/**
 * A cross-section plane perpendicular to X (keeps `x <= position`).
 */
#define READER_3D_AXIS_X 0

/**
 * Perpendicular to Y.
 */
#define READER_3D_AXIS_Y 1

/**
 * Perpendicular to Z.
 */
#define READER_3D_AXIS_Z 2

/**
 * A `/Trans` split, blinds or box: horizontal lines or slats (`/Dm /H`, the default).
 */
#define READER_TRANS_DIM_H 0

/**
 * Vertical (`/Dm /V`).
 */
#define READER_TRANS_DIM_V 1

/**
 * Inward, from the edges (`/M /I`, the default).
 */
#define READER_TRANS_MOTION_IN 0

/**
 * Outward, from the centre (`/M /O`).
 */
#define READER_TRANS_MOTION_OUT 1

/**
 * No reveal mask (every style but Dissolve, Glitter and the 315° Wipe).
 */
#define READER_TRANS_MASK_NONE 0

#define READER_TRANS_MASK_DISSOLVE 1

#define READER_TRANS_MASK_GLITTER 2

#define READER_TRANS_MASK_DIAGONAL_WIPE 3

/**
 * The layer draws the page being left.
 */
#define READER_LAYER_OLD 0

/**
 * The layer draws the page being arrived at.
 */
#define READER_LAYER_NEW 1

/**
 * `Replace` (`/R`): the default, a cut. `/D` is ignored.
 */
#define READER_TRANS_REPLACE 0

#define READER_TRANS_SPLIT 1

#define READER_TRANS_BLINDS 2

#define READER_TRANS_BOX 3

#define READER_TRANS_WIPE 4

#define READER_TRANS_DISSOLVE 5

#define READER_TRANS_GLITTER 6

#define READER_TRANS_FLY 7

#define READER_TRANS_PUSH 8

#define READER_TRANS_COVER 9

#define READER_TRANS_UNCOVER 10

#define READER_TRANS_FADE 11

/**
 * A page's colour mode: each page as it needs (colour where it has coloured ink, grey, or black
 * and white).
 */
#define READER_SCAN_AUTO 0

/**
 * Black and white text: lossless JBIG2 or G4, the smallest.
 */
#define READER_SCAN_TEXT 1

/**
 * Colour (JPEG), as photographed.
 */
#define READER_SCAN_COLOUR 2

/**
 * A page is found: no tip (a ReaderSeen's `tip`).
 */
#define READER_TIP_FOUND 0

/**
 * Too dark: more light, or the torch.
 */
#define READER_TIP_DARK 1

/**
 * Something's there but blurred: hold still.
 */
#define READER_TIP_BLURRY 2

/**
 * The page is hardly lighter than what's around it: a darker background, or more light.
 */
#define READER_TIP_LOW_CONTRAST 3

/**
 * Paper runs past the frame's edge: move back, or fit the whole page in.
 */
#define READER_TIP_PARTLY_OUT 4

/**
 * Nothing like a page in view.
 */
#define READER_TIP_NO_PAGE 5

/**
 * What a call did.
 */
typedef enum ReaderStatus {
  READER_STATUS_OK = 0,
  /**
   * A null pointer, a buffer too small for what was asked, a scale or size out of range, a bad
   * regular expression.
   */
  READER_STATUS_INVALID_ARGUMENT = 1,
  /**
   * Reading the file failed.
   */
  READER_STATUS_IO = 2,
  /**
   * Not a PDF the engine can read.
   */
  READER_STATUS_INVALID_PDF = 3,
  /**
   * Encrypted in a way the engine can't decrypt (for a password to ask for, see
   * PASSWORD_NEEDED and PASSWORD_WRONG).
   */
  READER_STATUS_ENCRYPTED = 4,
  READER_STATUS_PAGE_OUT_OF_RANGE = 5,
  READER_STATUS_CANCELLED = 6,
  READER_STATUS_RENDER_FAILED = 7,
  READER_STATUS_UNSUPPORTED = 8,
  /**
   * A bug: a panic caught at the boundary (the message says where).
   */
  READER_STATUS_INTERNAL = 9,
  /**
   * The document opens only with a password, and none was given: ask for one and open again.
   */
  READER_STATUS_PASSWORD_NEEDED = 10,
  /**
   * The password given doesn't open the document.
   */
  READER_STATUS_PASSWORD_WRONG = 11,
  /**
   * The file is a PDF cut short, and none of its pages are in the part that's there.
   */
  READER_STATUS_TRUNCATED = 12,
  /**
   * A count or byte budget was exceeded (a 3D model past its limits; reader_last_error names it).
   */
  READER_STATUS_LIMIT = 13,
  /**
   * Not saved into the document's file: it changed since the edits were made on it (another
   * app or a sync wrote it; READER_FIT_CHANGED). Nothing was written: offer Save as a Copy,
   * Replace (reader_edit_save_over) or Discard.
   */
  READER_STATUS_CHANGED = 14,
  /**
   * Not saved into the document's file: it's gone (moved, renamed or deleted;
   * READER_FIT_MISSING). Nothing was written: offer Save As.
   */
  READER_STATUS_GONE = 15,
  /**
   * The document is protected by digital rights management.
   */
  READER_STATUS_DRM_PROTECTED = 16,
  /**
   * The document's format was recognised but its bytes are invalid.
   */
  READER_STATUS_INVALID_DOCUMENT = 17,
  /**
   * Support for the document's format is turned off in settings.
   */
  READER_STATUS_FORMAT_DISABLED = 18,
} ReaderStatus;

/**
 * What a panel toggle did (`reader_layer_set_visible`).
 */
enum ReaderLayerToggle
#if defined(__cplusplus) || __STDC_VERSION__ >= 202311L
  : uint32_t
#endif // defined(__cplusplus) || __STDC_VERSION__ >= 202311L
 {
  /**
   * Nothing moved: already in the state asked for.
   */
  READER_LAYER_TOGGLE_UNCHANGED = 0,
  /**
   * It moved.
   */
  READER_LAYER_TOGGLE_CHANGED = 1,
  /**
   * `/Locked`: the panel can't toggle it (an action can).
   */
  READER_LAYER_TOGGLE_LOCKED = 2,
  /**
   * No group has that id.
   */
  READER_LAYER_TOGGLE_NOT_FOUND = 3,
};
#ifndef __cplusplus
#if __STDC_VERSION__ >= 202311L
typedef enum ReaderLayerToggle ReaderLayerToggle;
#else
typedef uint32_t ReaderLayerToggle;
#endif // __STDC_VERSION__ >= 202311L
#endif // __cplusplus

/**
 * One decoded model. Opaque: every pointer a getter hands out stays valid until
 * `reader_3d_free`, and the scene outlives the `ReaderDocument` it was opened from.
 */
typedef struct Reader3DScene Reader3DScene;

/**
 * A page's annotations. Opaque.
 */
typedef struct ReaderAnnots ReaderAnnots;

/**
 * Bytes a call made (a figure's image file). Opaque.
 */
typedef struct ReaderBytes ReaderBytes;

/**
 * A flag to stop renders and searches the caller no longer needs. Opaque.
 */
typedef struct ReaderCancel ReaderCancel;

/**
 * Live page detector: one per camera, its smoothing across frames and a 4-frame preview ring
 * buffer for automatic post-capture glare and low-light burst merging.
 */
typedef struct ReaderDetector ReaderDetector;

/**
 * An open document. Opaque.
 */
typedef struct ReaderDocument ReaderDocument;

/**
 * An edit session. Opaque; its calls are serialised (one at a time, from any thread), each may
 * block (it writes the journal): off the main thread.
 */
typedef struct ReaderEdit ReaderEdit;

/**
 * A page's form fields. Opaque.
 */
typedef struct ReaderFields ReaderFields;

/**
 * A document's layers, as the panel lists them. Immutable once made; free it with
 * `reader_layers_free`.
 */
typedef struct ReaderLayerList ReaderLayerList;

/**
 * A page's links. Opaque.
 */
typedef struct ReaderLinks ReaderLinks;

/**
 * A page's media records and the strings they point into. Immutable once made; free it with
 * `reader_media_list_free`.
 */
typedef struct ReaderMediaList ReaderMediaList;

/**
 * A clip's bytes as a random-access stream: the PDF's own window, a bounded decode, or a private
 * spill file. Free it with `reader_media_stream_free`.
 */
typedef struct ReaderMediaStream ReaderMediaStream;

/**
 * A document's outline. Opaque.
 */
typedef struct ReaderOutline ReaderOutline;

/**
 * A paragraph being edited (reader_paragraph_open), worked out once: each keystroke's preview
 * sets only its text. Opaque; one thread at a time.
 */
typedef struct ReaderParagraph ReaderParagraph;

/**
 * Text runs (reader_edit_text_runs). Opaque.
 */
typedef struct ReaderRuns ReaderRuns;

/**
 * A scan in progress, over its draft folder.
 */
typedef struct ReaderScan ReaderScan;

/**
 * Search results. Opaque.
 */
typedef struct ReaderSearch ReaderSearch;

/**
 * A selection of a document's text, from a caret on one page to one on another: core's model
 * (`reader_core::Selection`), as the desktop's. Opaque; calls on it may come from any thread
 * (one at a time is what a gesture makes; they're serialised anyway).
 */
typedef struct ReaderSelection ReaderSelection;

/**
 * The stamps one has made, and the name standard stamps carry: reader_stamps_open. Opaque.
 */
typedef struct ReaderStamps ReaderStamps;

/**
 * A string a call made (a selection's text). Opaque.
 */
typedef struct ReaderString ReaderString;

/**
 * One window's tabs. Opaque.
 */
typedef struct ReaderTabs ReaderTabs;

/**
 * A page's text. Opaque.
 */
typedef struct ReaderText ReaderText;

/**
 * A page's blocks (reader_edit_text_blocks). Opaque.
 */
typedef struct ReaderTextBlocks ReaderTextBlocks;

/**
 * A text box's text as it's set (reader_text_box_layout). Opaque; free it with
 * reader_text_box_free.
 */
typedef struct ReaderTextBox ReaderTextBox;

/**
 * A transition fixed for one page pair and stage. Opaque: immutable once made, sampled per
 * frame, freed with reader_transition_plan_free.
 */
typedef struct ReaderTransitionPlan ReaderTransitionPlan;

/**
 * What reading the file needed repairing: the kind (READER_REPAIR_*) and how much (objects found
 * by scanning, streams, object streams; 1 for a page tree found by searching the file, else 0).
 */
typedef struct ReaderRepair {
  uint32_t kind;
  uint32_t count;
} ReaderRepair;

typedef struct ReaderSize {
  float width;
  float height;
} ReaderSize;

/**
 * A character of a page's text and its glyph box: `quad` is four corners in page space, x then y
 * each, from the glyph's top-left clockwise (top-right, bottom-right, bottom-left), so a turned
 * or skewed glyph is boxed exactly. Characters are in reading order; selection works on their
 * indices.
 */
typedef struct ReaderChar {
  /**
   * A Unicode scalar value.
   */
  uint32_t codepoint;
  /**
   * The line it's on: the page's lines numbered from 0, in reading order.
   */
  uint32_t line;
  float quad[8];
} ReaderChar;

/**
 * `x0, y0` top-left, `x1, y1` bottom-right, page space.
 */
typedef struct ReaderRect {
  float x0;
  float y0;
  float x1;
  float y1;
} ReaderRect;

/**
 * A run of characters (a word): `first` and `count` index the characters.
 */
typedef struct ReaderSpan {
  uint32_t first;
  uint32_t count;
  struct ReaderRect bbox;
  /**
   * 0 (a word's direction isn't kept).
   */
  uint32_t rtl;
} ReaderSpan;

/**
 * A search hit: characters `start..end` of page `page`'s text, highlighted by `rect_count`
 * rectangles from `first_rect` (one per line).
 */
typedef struct ReaderHit {
  uint32_t page;
  uint32_t start;
  uint32_t end;
  uint32_t first_rect;
  uint32_t rect_count;
} ReaderHit;

/**
 * An outline entry, depth first: `depth` 0 at the top. `page` is 0-based, -1 when it goes
 * nowhere in the document; `top` is the destination's top in page space, NaN when it names none.
 * An item whose own action is a `SetOCGState` carries the action as JSON into the items' strings
 * (`action_len` 0: none): tapping it switches the document's layers.
 */
typedef struct ReaderOutlineItem {
  uint32_t title_offset;
  uint32_t title_len;
  int32_t page;
  float top;
  uint32_t depth;
  /**
   * 1 when the file shows it with its children open.
   */
  uint32_t open;
  /**
   * The item's `SetOCGState` action, UTF-8 into the items' strings.
   */
  uint32_t action_offset;
  uint32_t action_len;
} ReaderOutlineItem;

/**
 * An annotation a tap could pick, or a reply to one: its place in the page's `/Annots`
 * (`reader_edit_annot_id` gives an edit session's id for it), what it is by its subtype (a
 * READER_MARKUP_ kind; what can be changed comes from `reader_edit_annots`), its rectangle, the
 * colour it was given (`/C`, when `has_color`), and the place of the annotation it replies to
 * (-1: none). Its words come from `reader_document_annot_text`.
 */
typedef struct ReaderPageAnnot {
  uint32_t index;
  uint32_t kind;
  struct ReaderRect rect;
  bool has_color;
  float color[3];
  int32_t reply_to;
} ReaderPageAnnot;

/**
 * A note's marker, where the app draws it so it never covers text (`reader_document_note_markers`):
 * its annotation's place in the page's `/Annots`, its top left in view points from the page's
 * top left (it may lie just outside the page), its side, and `comment` 1 for a markup's comment
 * (beside its text, not dragged) or 0 for a note (where it was put, dragged to move).
 */
typedef struct ReaderNoteMarker {
  uint32_t index;
  float x;
  float y;
  float side;
  uint32_t comment;
} ReaderNoteMarker;

/**
 * A link: its area and what it targets (`kind`, READER_LINK_*), as the file gives it; callers
 * decide what they open. A 3D link names the annotation's page and place in `/Annots` and the
 * view to apply; its view name, for READER_LINK_3D_VIEW_NAME, is UTF-8 into the links' strings.
 * A named link's command is in `view_kind` (READER_NAMED_*), its `/N` name in the strings; a
 * `GoToR` link's file is in `uri_offset`/`uri_len`, its relative hint in `hint_offset`/`hint_len`,
 * and its destination in `page`/`top` or, when it names one, in the strings.
 */
typedef struct ReaderLink {
  struct ReaderRect rect;
  int32_t page;
  float top;
  uint32_t uri_offset;
  uint32_t uri_len;
  /**
   * READER_LINK_GOTO, _URI, _GOTO_3D, _SET_OCG_STATE, _NAMED, _GOTOR, _SUBMIT_FORM or _LAUNCH.
   */
  uint32_t kind;
  /**
   * A 3D target's place in its page's `/Annots` (-1 when `/TA` didn't resolve).
   */
  int32_t annot;
  /**
   * A 3D target's view: READER_LINK_3D_VIEW_*.
   */
  uint32_t view_kind;
  /**
   * A 3D target's `/VA` index, for READER_LINK_3D_VIEW_INDEX.
   */
  uint32_t view_index;
  /**
   * A 3D target's view name, a named action's `/N` name, a `GoToR` destination's name or (with
   * `READER_LINK_NAMED`) the command's name as the file writes it: UTF-8 into the links' strings.
   */
  uint32_t view_offset;
  uint32_t view_len;
  /**
   * READER_GOTOR_FLAG_* (0 for every other kind).
   */
  uint32_t flags;
  /**
   * A `GoToR` file's relative hint, UTF-8 into the links' strings (0 when it has none).
   */
  uint32_t hint_offset;
  uint32_t hint_len;
} ReaderLink;

/**
 * Where a selection runs: from character `start_index` of page `start_page` to before
 * `end_index` of `end_page` (carets, as the text's character indices). `start_rtl` and
 * `end_rtl` are 1 when the line its first or last character is on reads right to left: that
 * end's caret is then at the right of its line's piece of reader_selection_rects, the start's (at
 * the left left to right), and the end's at the left, so a handle goes there.
 */
typedef struct ReaderSelectionRange {
  uint32_t start_page;
  uint32_t start_index;
  uint32_t end_page;
  uint32_t end_index;
  uint32_t start_rtl;
  uint32_t end_rtl;
} ReaderSelectionRange;

/**
 * A place in reading mode's text, for reader_flow_copy: in the flow of `page_count` pages from
 * `first_page` (0-based, as reader_flow was called for the window the place is in), block `block`
 * (its index in that flow's `blocks`), its piece `piece`, `offset` UTF-16 code units into the
 * piece's text. A block's pieces are the texts a reading view draws for it, in reading order:
 * - `title`, `heading`, `para`, `caption`: one, its spans' text;
 * - `footnote`: one, its spans' text (the mark drawn apart);
 * - `code`: one, its lines joined by "\n";
 * - `list`: one per item, its spans' text (the marker drawn apart), except a contents entry (spans
 *   ending " … " and a page number linked to a page): two, its title and its number;
 * - `table`: one per cell that holds something, row by row, a merged cell where it starts, each
 *   cell's text trimmed (whether the table is shown as text or as its region);
 * - `page` and `figure`: none.
 *
 * `page_count` 0 is the document's start (as `from`) or its end (as `to`); `block`, `piece` or
 * `offset` past the end is clamped (`u32::MAX` is the end of the block, its piece, its text).
 */
typedef struct ReaderFlowPlace {
  uint32_t first_page;
  uint32_t page_count;
  uint32_t block;
  uint32_t piece;
  uint32_t offset;
} ReaderFlowPlace;

/**
 * What an export wrote: the pages exported, the tables found (none: an Excel file holds the
 * paragraphs, so say "No tables found"), blocks by kind, images written and characters written.
 */
typedef struct ReaderExportReport {
  uint32_t pages;
  uint32_t tables;
  uint32_t headings;
  uint32_t paragraphs;
  uint32_t lists;
  uint32_t figures;
  uint32_t footnotes;
  uint32_t images;
  uint64_t chars;
} ReaderExportReport;

/**
 * A session's state after a change.
 */
typedef struct ReaderEditState {
  /**
   * Changes with every change.
   */
  uint64_t revision;
  uint32_t page_count;
  /**
   * 1 when the last change added, removed, moved or resized pages: lay out again, carrying
   * pages over by reader_edit_page_map.
   */
  uint32_t pages_moved;
  uint32_t can_undo;
  uint32_t can_redo;
  /**
   * 1 while there are edits not saved.
   */
  uint32_t unsaved;
  /**
   * 1 when the unsaved edits are journaled: on disk, synced, with the document's bytes they were
   * made on (an encrypted document's sealed with its key). 0 with edits unsaved: the last change
   * couldn't be journaled (a full disk, a folder that can't be written; or no journal folder):
   * say so at once, until a change journals again. What was journaled before stays.
   */
  uint32_t journaled;
} ReaderEditState;

/**
 * What a change redrew: a rectangle of page `page` (page space), or the whole page (`whole` 1).
 */
typedef struct ReaderDirty {
  uint32_t page;
  uint32_t whole;
  struct ReaderRect rect;
} ReaderDirty;

/**
 * How a markup looks: RGB 0..1, opacity 0..1 (highlights are usually translucent), and width:
 * the line's in points for ink, rectangles and arrows, the text's size for a text box (text
 * marks take theirs from the text).
 */
typedef struct ReaderMarkupStyle {
  float color[3];
  float opacity;
  float width;
} ReaderMarkupStyle;

/**
 * A point of an ink stroke: page space, and the pen's pressure 0..1 (1 for full width, as for a
 * finger or a mouse); the stroke's width there is the style's times it.
 */
typedef struct ReaderInkPoint {
  float x;
  float y;
  float pressure;
} ReaderInkPoint;

/**
 * An annotation on a page: its id (for the calls that change it; stable through undo and redo),
 * READER_MARKUP_* kind, READER_ANNOT_* abilities, rectangle (page space), style, and text (a
 * note's or text box's: `text_len` bytes at `text_offset` of the strings).
 */
typedef struct ReaderAnnot {
  uint64_t id;
  uint32_t kind;
  uint32_t abilities;
  struct ReaderRect rect;
  struct ReaderMarkupStyle style;
  uint32_t text_offset;
  uint32_t text_len;
} ReaderAnnot;

/**
 * How a save went: `incremental` 1 when an update was appended (the file's bytes before it
 * untouched), 0 when the file was written whole; its size in bytes.
 */
typedef struct ReaderSaveReport {
  uint32_t incremental;
  uint64_t bytes;
  /**
   * 1 when page text was replaced and the file appended to (a signed file, to keep its
   * signatures): the replaced text is still in it, which the app should say.
   */
  uint32_t kept_text;
} ReaderSaveReport;

/**
 * A reduced copy (reader_edit_reduce): the file's size now (the file the session last read:
 * opened or saved; unsaved edits aren't in it) and the copy's, in bytes; `smaller` 1 when the
 * copy is smaller (0: nothing worth saving); how many images were replaced.
 */
typedef struct ReaderReduceReport {
  uint64_t before;
  uint64_t after;
  uint32_t smaller;
  uint32_t images;
} ReaderReduceReport;

/**
 * A copy reduced to fit a size (reader_edit_reduce_to_target): the sizes and `smaller`/`images`
 * as ReaderReduceReport's; `target_bytes` the size asked for; `met` 1 when the copy is no larger
 * (0: it's the smallest readable copy, still too large); the resolution and JPEG quality images
 * were saved at, 0 and 0 when the copy is the lossless rewrite.
 */
typedef struct ReaderReduceTargetReport {
  uint64_t before;
  uint64_t after;
  uint64_t target_bytes;
  uint32_t smaller;
  uint32_t images;
  uint32_t met;
  float dpi;
  uint32_t quality;
} ReaderReduceTargetReport;

/**
 * A run of a page's text: one text showing operator.
 */
typedef struct ReaderTextRun {
  /**
   * What reader_edit_set_text takes.
   */
  uint32_t index;
  /**
   * Page space.
   */
  struct ReaderRect rect;
  /**
   * Its font size, in points.
   */
  float size;
  /**
   * 1 when it can be edited; else `blocked` says why.
   */
  uint32_t editable;
  /**
   * Its text, its font's name (without a subset's tag), and why it can't be edited: offsets and
   * lengths into reader_runs_strings.
   */
  uint32_t text_offset;
  uint32_t text_len;
  uint32_t font_offset;
  uint32_t font_len;
  uint32_t blocked_offset;
  uint32_t blocked_len;
} ReaderTextRun;

/**
 * How a run would be (or was) set to a text.
 */
typedef struct ReaderTextSetting {
  /**
   * The font that sets the characters the run's font lacks (`Liberation Sans`: one drawn to
   * its widths, or of its kind, or the system's for their script), NUL-terminated; empty when
   * the run's face has them all (the system's copy of it counts as its own).
   */
  char substitute[32];
  /**
   * The distinct characters set in another font: say so, as the desktop does.
   */
  uint32_t substituted;
  /**
   * The distinct characters no font has: reader_edit_set_text refuses such a text
   * (READER_STATUS_UNSUPPORTED).
   */
  uint32_t refused;
} ReaderTextSetting;

/**
 * A match reader_edit_replace didn't replace: its page, its caret range there (as reader_search
 * gives a hit's) and why, in kind (READER_REFUSED_*).
 */
typedef struct ReaderRefusal {
  uint32_t page;
  uint32_t start;
  uint32_t end;
  uint32_t kind;
} ReaderRefusal;

/**
 * An image a page draws.
 */
typedef struct ReaderPageImage {
  /**
   * Its place among the images the page draws, in drawing order (what the calls take).
   */
  uint32_t index;
  /**
   * Page space: its bounding box.
   */
  struct ReaderRect rect;
  /**
   * Page space: where it can go without a clip around it cutting it off.
   */
  struct ReaderRect room;
  /**
   * 1 when it can be moved and resized; 0: only removed (drawn by a pattern, a form, skewed).
   */
  uint32_t movable;
  /**
   * 1 when it was added by an editor (this one or the desktop).
   */
  uint32_t added;
} ReaderPageImage;

/**
 * A form field's widget on a page: the field's id (reader_edit_set_field_text and _choice take
 * it) and this widget's (reader_edit_set_field_bool takes it: a radio button is a widget of its
 * group's field), its READER_FIELD_* kind and flags, `max_len` characters (0: no limit), its
 * rectangle (page space), `checked` (a check box or radio button that is on), and strings at
 * offsets into the fields' string bytes: its full name, its label for people (`/TU`; may be
 * empty) and a text field's value. A choice field's options are `option_count` records from
 * `first_option`. A text field's look, to type over it in place (else zero): its text's size in
 * points (`font_size`; 0: fitted to the box), alignment (`align`: 0 left, 1 centred, 2 right),
 * colour (`color`, RGB 0..1) and turn on the page as shown (`turn`: 0, 90, 180 or 270 degrees
 * clockwise; 0 is upright). Its flags also say whether it must be filled (REQUIRED), is a push
 * button (PUSHBUTTON), is hidden, not shown or not printed (HIDDEN, NO_VIEW, NO_PRINT), has an
 * action (HAS_ACTION), or carries a keystroke, validation, calculation or formatting script
 * (JS_KEYSTROKE, JS_VALIDATE, JS_CALCULATE, JS_FORMAT): route its events through reader_js_fire.
 */
typedef struct ReaderField {
  uint64_t id;
  uint64_t widget;
  uint32_t kind;
  uint32_t flags;
  uint32_t max_len;
  uint32_t checked;
  struct ReaderRect rect;
  uint32_t name_offset;
  uint32_t name_len;
  uint32_t label_offset;
  uint32_t label_len;
  uint32_t value_offset;
  uint32_t value_len;
  uint32_t first_option;
  uint32_t option_count;
  float font_size;
  uint32_t align;
  float color[3];
  uint32_t turn;
} ReaderField;

/**
 * A choice field's option: the value it exports and the text it shows (offsets into the fields'
 * string bytes), and whether it's chosen.
 */
typedef struct ReaderFieldOption {
  uint32_t export_offset;
  uint32_t export_len;
  uint32_t text_offset;
  uint32_t text_len;
  uint32_t selected;
} ReaderFieldOption;

/**
 * A block split or joined by hand (reader_edit_text_blocks): READER_BLOCK_SPLIT before its line
 * whose top-left is `x, y` (page space), or READER_BLOCK_JOIN with the block above, where its first
 * line's top-left is.
 */
typedef struct ReaderBlockManual {
  uint32_t kind;
  float x;
  float y;
} ReaderBlockManual;

/**
 * A block of a page's text.
 */
typedef struct ReaderTextBlock {
  /**
   * Page space: the box its lines make.
   */
  struct ReaderRect rect;
  /**
   * Its lines' boxes (page space, top to bottom): reader_text_blocks_lines from `lines_offset`.
   */
  uint32_t lines_offset;
  uint32_t lines_count;
  /**
   * Its type's size (page points), and its font's name (offset and length into
   * reader_text_blocks_strings).
   */
  float size;
  uint32_t font_offset;
  uint32_t font_len;
  /**
   * 1 when it's edited as a paragraph (reader_paragraph_open); else `why` says why it's edited a
   * line at a time (offset and length into reader_text_blocks_strings).
   */
  uint32_t editable;
  uint32_t why_offset;
  uint32_t why_len;
} ReaderTextBlock;

/**
 * What a paragraph's text as typed would do (reader_paragraph_preview).
 */
typedef struct ReaderParagraphInfo {
  /**
   * Page space: the area reader_paragraph_draw draws in (the lines set anew, and the text below
   * pushed down); empty when nothing changes.
   */
  struct ReaderRect rect;
  /**
   * 1 when it's too long for the room it can make below it: drawn over what's there, and
   * reader_edit_set_paragraph refuses it with READER_GROW_PUSH (reader_paragraph_fit says what
   * setting it smaller takes).
   */
  uint32_t overflow;
  /**
   * The font that sets characters its fonts lack (NUL-terminated; empty: none), and how many.
   */
  char substitute[32];
  uint32_t substituted;
} ReaderParagraphInfo;

/**
 * Where the caret goes at a code unit boundary of the text previewed: x and its line's baseline
 * (page space).
 */
typedef struct ReaderParagraphCaret {
  float x;
  float baseline;
} ReaderParagraphCaret;

/**
 * What an edit that left a paragraph a line or more shorter offers (reader_edit_close_up): 1 in
 * `offered`, and how far up the text below it would come (page points).
 */
typedef struct ReaderCloseUp {
  uint32_t offered;
  float by;
} ReaderCloseUp;

/**
 * What a stamp's fields hold, in the app's language (each UTF-8, may be null: empty): a
 * standard stamp's word ("Approved", "Genehmigt"), the person's name, the date as the language
 * writes it.
 */
typedef struct ReaderStampFill {
  const char *word;
  const char *name;
  const char *date;
} ReaderStampFill;

/**
 * A stamp placed here (reader_edit_stamp_info).
 */
typedef struct ReaderStampInfo {
  /**
   * Degrees clockwise.
   */
  float angle;
  /**
   * Its size before it's scaled and turned, in its own points: its shape, to keep when resized.
   */
  float width;
  float height;
  /**
   * 0.05 to 1.
   */
  float opacity;
  /**
   * Whether reader_stamps_add_placed keeps it (words of one's own or an image, not a standard
   * stamp).
   */
  bool keepable;
} ReaderStampInfo;

/**
 * A line of a text box: the text it shows (`start..end`, UTF-16 code units, as Swift's and
 * Kotlin's strings count; the space a line breaks at belongs to neither), its top and bottom
 * (page points), and where the caret goes (x, page points) at each code unit boundary from
 * `start` to `end`: `end - start + 1` of reader_text_box_carets from `carets_offset` (inside a
 * surrogate pair, its start's).
 */
typedef struct ReaderTextBoxLine {
  uint32_t start;
  uint32_t end;
  float top;
  float bottom;
  uint32_t carets_offset;
} ReaderTextBoxLine;

/**
 * What the panel knows before reading a row: whether the document has anything to show, whether
 * its state is the default configuration, and the generation to compare tiles against.
 */
typedef struct ReaderLayerState {
  /**
   * Rows in the list.
   */
  uint32_t count;
  /**
   * 1 when the panel has a group to show, 0 when the document declares none (count is then 0).
   */
  uint8_t has_layers;
  /**
   * 1 when every group is as the default configuration has it.
   */
  uint8_t is_default;
  /**
   * 0.
   */
  uint8_t _pad[2];
  /**
   * Bumped on every change to the layer state.
   */
  uint64_t generation;
} ReaderLayerState;

/**
 * One row of the layers panel, depth first with parents before their children. Fixed at 32 bytes;
 * no pointers and no `bool`, so Kotlin reads it at fixed offsets.
 */
typedef struct ReaderLayerRow {
  /**
   * The group's id (`LayerId::to_u64`: object number and generation), 0 for a label row.
   */
  uint64_t id;
  /**
   * The row's parent in this list (an index), -1 at the top.
   */
  int32_t parent;
  /**
   * 0 at the top, one more for each row above it.
   */
  uint32_t depth;
  /**
   * READER_LAYER_FLAG_* bits.
   */
  uint32_t flags;
  /**
   * The first radio-button group the group belongs to, -1 for none.
   */
  int32_t radio_group;
  /**
   * The name (or a label's title): UTF-8 into the list's strings.
   */
  uint32_t name_offset;
  uint32_t name_len;
} ReaderLayerRow;

/**
 * One media annotation on a page: its place, what it is, and where its words are in the list's
 * string bytes. Fixed at 72 bytes on every shipped ABI (32-bit and 64-bit ARM and x86-64: a `u64`
 * is 8-byte aligned on each). `reader_media_record_size` is that size, for a runtime check.
 */
typedef struct ReaderMedia {
  /**
   * Its place in the page's `/Annots` (the index the editor and `reader_document_annots` use).
   */
  uint32_t index;
  /**
   * READER_MEDIA_SOUND, _MOVIE, _SCREEN, _RICH or _3D.
   */
  uint32_t kind;
  /**
   * READER_MEDIA_* flags.
   */
  uint32_t flags;
  /**
   * `/P /TF` (ISO 32000-1 Table 275): 0 Never, 1 Extract, 2 Access, 3 Always. A clip may be
   * written to a private spill file only as far as this and the document's rights allow.
   */
  uint32_t temp_policy;
  /**
   * The clip's byte length when the file declares it (0: unknown; the stream says it exactly).
   */
  uint64_t size;
  /**
   * Page space, points from the displayed page's top-left (rotation and `/UserUnit` applied).
   */
  struct ReaderRect rect;
  /**
   * The title (`/T`, else `/Contents`): UTF-8 into the list's strings.
   */
  uint32_t title_offset;
  uint32_t title_len;
  /**
   * The core-resolved extension (`"mp4"`, `"mov"`, `"wav"`, `"mp3"` ...; legacy `/Sound` is
   * `"wav"`): empty when nothing was recognised. No dot.
   */
  uint32_t ext_offset;
  uint32_t ext_len;
  /**
   * The core-resolved MIME type (`"video/mp4"`, `"audio/wav"` ...): empty when unknown.
   */
  uint32_t mime_offset;
  uint32_t mime_len;
  /**
   * The URL an external clip names, for display only: empty for embedded clips.
   */
  uint32_t uri_offset;
  uint32_t uri_len;
} ReaderMedia;

/**
 * One 3D annotation on a page: its place, what it is, and its page area. Fixed at 40 bytes;
 * no pointers and no `bool`, so Kotlin can read it at fixed offsets.
 */
typedef struct ReaderPageModel3D {
  /**
   * Its place in the page's `/Annots` (as `reader_document_annots` and the editor count).
   */
  uint32_t annot_index;
  /**
   * READER_3D_UNKNOWN, _U3D or _PRC.
   */
  uint32_t format;
  /**
   * READER_3D_ACTIVATE_* bits (`/3DA` hints, never policy).
   */
  uint32_t activation;
  /**
   * READER_3D_FLAG_* bits.
   */
  uint32_t flags;
  /**
   * `/VA` entries, plus 1 for an inline `/3DV` view; 0 means the default view only.
   */
  uint32_t view_count;
  /**
   * 0.
   */
  uint32_t reserved;
  /**
   * Page space, rotation applied.
   */
  struct ReaderRect rect;
} ReaderPageModel3D;

/**
 * One vertex, byte-for-byte `reader_3d::Vertex3D` (36 bytes, no padding): the getter points
 * straight at the scene's buffer, so a Metal `newBufferWithBytesNoCopy` or a GLES
 * `glBufferData` takes the decoded geometry with no copy in between.
 */
typedef struct Reader3DVertex {
  /**
   * Object-space position.
   */
  float position[3];
  /**
   * Unit normal.
   */
  float normal[3];
  /**
   * Texture coordinate; (0,0) is the first texel row in memory.
   */
  float uv[2];
  /**
   * Straight sRGB RGBA.
   */
  uint8_t color[4];
} Reader3DVertex;

/**
 * A drawable range in one of the index buffers.
 */
typedef struct Reader3DDraw {
  /**
   * First index in the buffer its topology flag names.
   */
  uint32_t first_index;
  /**
   * Number of indices.
   */
  uint32_t index_count;
  /**
   * Index into the materials; `u32::MAX` for none.
   */
  uint32_t material;
  /**
   * Index into the nodes.
   */
  uint32_t node;
  /**
   * READER_3D_DRAW_TRIANGLES, _LINES or _POINTS.
   */
  uint32_t flags;
  /**
   * 0.
   */
  uint32_t reserved;
} Reader3DDraw;

/**
 * A surface material. Colours are linear, 0..1.
 */
typedef struct Reader3DMaterial {
  /**
   * RGB ambient.
   */
  float ambient[3];
  /**
   * RGBA diffuse (alpha included).
   */
  float diffuse[4];
  /**
   * RGB specular.
   */
  float specular[3];
  /**
   * RGB emissive.
   */
  float emissive[3];
  /**
   * Phong exponent.
   */
  float shininess;
  /**
   * Alpha, 0..1.
   */
  float opacity;
  /**
   * Index into the textures; `u32::MAX` for none.
   */
  uint32_t texture;
  /**
   * READER_3D_MATERIAL_* bits.
   */
  uint32_t flags;
  /**
   * UTF-8 name into `reader_3d_strings`.
   */
  uint32_t name_offset;
  uint32_t name_len;
} Reader3DMaterial;

/**
 * One node instance of the scene graph (depth first, `parent < index`).
 */
typedef struct Reader3DNode {
  /**
   * UTF-8 name into `reader_3d_strings`.
   */
  uint32_t name_offset;
  uint32_t name_len;
  /**
   * Parent node index, or -1 for a root.
   */
  int32_t parent;
  /**
   * Authored visibility, before overrides (1 shown, 0 hidden).
   */
  uint32_t visible;
  /**
   * Authored opacity, 0..1.
   */
  float opacity;
  /**
   * Column-major node-to-scene transform.
   */
  float world[16];
  /**
   * Column-major inverse-transpose of `world`'s 3x3, for normals.
   */
  float normal_matrix[9];
  /**
   * READER_3D_NODE_* bits.
   */
  uint32_t flags;
} Reader3DNode;

/**
 * One `/VA` view (`reader_3d_views`).
 */
typedef struct Reader3DView {
  /**
   * UTF-8 name into `reader_3d_strings`.
   */
  uint32_t name_offset;
  uint32_t name_len;
  /**
   * READER_3D_VIEW_FLAG_* bits.
   */
  uint32_t flags;
  /**
   * 0.
   */
  uint32_t reserved;
} Reader3DView;

/**
 * One encoded texture (`reader_3d_textures`): decode it with `reader_3d_texture_decode`.
 */
typedef struct Reader3DTexture {
  /**
   * UTF-8 name into `reader_3d_strings`.
   */
  uint32_t name_offset;
  uint32_t name_len;
  /**
   * Declared width (the encoded header is authoritative once decoded).
   */
  uint32_t width;
  /**
   * Declared height.
   */
  uint32_t height;
  /**
   * READER_3D_TEXTURE_* bits.
   */
  uint32_t flags;
  /**
   * Encoded bytes the scene holds for the decode.
   */
  uint32_t source_len;
} Reader3DTexture;

/**
 * One distant light for a shader (`Reader3DCamera.lights`).
 */
typedef struct Reader3DLight {
  /**
   * `xyz` travel direction, `w` unused.
   */
  float direction[4];
  /**
   * `rgb` colour, `w` unused.
   */
  float color[4];
} Reader3DLight;

/**
 * Everything the GPU needs for one frame, in the same space and order the desktop and web
 * renderers use: column-major matrices, linear colours, the resolved lights, the background and
 * the cross-section planes. `projection * view * node.world * position` is the clip-space
 * vertex, so a shader takes `node.world` and these matrices with no camera math of its own.
 * Metal takes them as `simd_float4x4`; GLES passes them with `GL_FALSE`. Fixed at 384 bytes.
 */
typedef struct Reader3DCamera {
  /**
   * World-to-camera (column-major, translation included): pairs with `Reader3DNode.world`,
   * which is in scene space.
   */
  float view[16];
  /**
   * Camera-to-clip (column-major).
   */
  float projection[16];
  /**
   * Eye in scene space.
   */
  float eye[3];
  /**
   * 0.
   */
  float pad0;
  /**
   * Orbit pivot in scene space.
   */
  float target[3];
  /**
   * 0.
   */
  float pad1;
  /**
   * Ambient RGB, alpha unused.
   */
  float ambient[4];
  /**
   * Background RGBA (alpha 0 only for `/3DA /Transparent` posters; white unless the view names
   * a `/BG`, see `READER_3D_CAMERA_NO_BACKGROUND`).
   */
  float background[4];
  /**
   * Up to four resolved lights (the first of the viewer's eight).
   */
  struct Reader3DLight lights[4];
  /**
   * Up to two clip planes, `[nx, ny, nz, d]`.
   */
  float clip_planes[2][4];
  /**
   * Near plane.
   */
  float near_plane;
  /**
   * Far plane.
   */
  float far_plane;
  /**
   * READER_3D_MODE_*.
   */
  uint32_t render_mode;
  /**
   * READER_3D_LIGHT_*.
   */
  uint32_t lighting;
  /**
   * Valid entries in `lights` (at most 4).
   */
  uint32_t light_count;
  /**
   * Valid entries in `clip_planes` (at most 2).
   */
  uint32_t clip_count;
  /**
   * READER_3D_CAMERA_* bits.
   */
  uint32_t flags;
  /**
   * The applied `/VA` index, or `u32::MAX` when the camera was changed since.
   */
  uint32_t active_view;
} Reader3DCamera;

/**
 * What a software render covered, for logs and hash checks.
 */
typedef struct Reader3DRenderStats {
  uint32_t width;
  uint32_t height;
  uint32_t covered_pixels;
  uint32_t dropped_triangles;
  uint32_t non_finite_depth;
  /**
   * 0.
   */
  uint32_t reserved;
  /**
   * FNV-1a over the written bytes: the same scene renders the same hash on every platform.
   */
  uint64_t hash;
} Reader3DRenderStats;

/**
 * One page's `/Trans` and `/Dur`, as presentation plays them.
 */
typedef struct ReaderPagePresentation {
  /**
   * 1 when the page has a `/Trans` (0: a cut, and every other field is empty).
   */
  uint32_t has_transition;
  /**
   * READER_TRANS_*.
   */
  uint32_t style;
  /**
   * The effect's seconds: `/D` clamped to what may play, 0 for Replace.
   */
  float duration;
  /**
   * READER_TRANS_DIM_*.
   */
  uint32_t dimension;
  /**
   * READER_TRANS_MOTION_*.
   */
  uint32_t motion;
  /**
   * `/Di` in degrees (0, 90, 180, 270, 315), or -1 for `/None`.
   */
  int32_t direction;
  /**
   * `/SS`, Fly's start or end scale.
   */
  float scale;
  /**
   * 1 when `/B`, Fly's opaque patch, is set.
   */
  uint32_t opaque;
  /**
   * 1 when the page has a usable `/Dur` (a present 0 is a real hold).
   */
  uint32_t has_duration;
  /**
   * `/Dur`, seconds, capped at a day (0 when absent).
   */
  float page_duration;
} ReaderPagePresentation;

/**
 * One page layer of a transition frame: which texture, where it goes, and how much of it shows.
 */
typedef struct ReaderTransitionLayer {
  /**
   * 1 when this layer is drawn (0: nothing there).
   */
  uint32_t present;
  /**
   * READER_LAYER_OLD or READER_LAYER_NEW.
   */
  uint32_t source;
  /**
   * Its rectangle in stage space (points, origin top-left, y down).
   */
  float x;
  float y;
  float w;
  float h;
  /**
   * Stage points to translate it by.
   */
  float offset_x;
  float offset_y;
  /**
   * Scale about the rectangle's centre.
   */
  float scale;
  /**
   * 0..=1; the new page fades in over the old one.
   */
  float opacity;
  /**
   * READER_TRANS_MASK_*.
   */
  uint32_t mask;
  /**
   * Clips in use, 0..=16; the rest of clips is zero.
   */
  uint32_t clip_count;
  /**
   * Stage-space clips, [16].
   */
  struct ReaderRect clips[16];
} ReaderTransitionLayer;

/**
 * The frame at one progress: at most two layers, the new page over the old one.
 */
typedef struct ReaderTransitionFrame {
  struct ReaderTransitionLayer layers[2];
  /**
   * `t`, clamped to 0..=1.
   */
  float progress;
  /**
   * 1 once the new page is the only one shown.
   */
  uint32_t done;
} ReaderTransitionFrame;

/**
 * A page of a scan.
 */
typedef struct ReaderScanPageInfo {
  /**
   * Where the page is in the photo (TL, TR, BR, BL), when `has_corners`; else the whole photo.
   */
  float corners[8];
  /**
   * Where the detector found it (what Reset goes back to), when `has_found`.
   */
  float found[8];
  uint32_t has_corners;
  uint32_t has_found;
  /**
   * READER_SCAN_*.
   */
  uint32_t mode;
  /**
   * Quarter turns the person added (clockwise).
   */
  uint32_t turn;
  /**
   * Degrees the photo is turned from upright (the camera's): 0, 90, 180, 270.
   */
  uint32_t exif;
  /**
   * Recognised words it has (its text layer).
   */
  uint32_t words;
  /**
   * Its bytes in the file in each mode (indexed by READER_SCAN_*), once reader_scan_process
   * has made it; 0 before.
   */
  uint64_t sizes[3];
  /**
   * Its size as a page, in points, upright, in its mode (0 before it's processed).
   */
  float width;
  float height;
} ReaderScanPageInfo;

/**
 * A recognised word: its UTF-8 text (`text_len` bytes, not NUL-terminated) and its box's
 * corners (TL, TR, BR, BL from the first letter's top-left, x then y), normalised (0..1) to the
 * page as shown: upright, as reader_scan_preview draws it (Apple Vision's boxes, flipped to y down).
 */
typedef struct ReaderScanWord {
  const char *text;
  size_t text_len;
  float quad[8];
} ReaderScanWord;

/**
 * What the detector saw in a frame.
 */
typedef struct ReaderSeen {
  /**
   * The page (TL, TR, BR, BL), normalised to the frame turned upright, when `found` (smoothed
   * across frames, held a moment when it's lost).
   */
  float quad[8];
  uint32_t found;
  /**
   * Still and sharp for long enough to take (auto-capture).
   */
  uint32_t steady;
  /**
   * Found but small in the frame: move closer.
   */
  uint32_t small;
  /**
   * Too dark to see a page: the torch.
   */
  uint32_t dark;
  /**
   * How long the look took, microseconds.
   */
  uint32_t micros;
  /**
   * What would help when there's no page (READER_TIP_*): held a moment before it changes,
   * so it can be shown as it is. READER_TIP_FOUND while there's a page.
   */
  uint32_t tip;
  /**
   * Progress towards `steady` (0 to 1) as the page is held still: it fills, and leaks
   * rather than starting again over a frame of jitter or one where the page was missed, so a
   * countdown shown by it doesn't restart for those. 0 after reader_detector_taken until a
   * page turns or the camera moves. Take the page on `steady` (only ever a frame that found
   * the page, still and sharp).
   */
  float progress;
} ReaderSeen;

/**
 * One of PP-OCR's model files the app fetches: NUL-terminated, static strings.
 */
typedef struct ReaderOcrModel {
  /**
   * Where it goes in the models folder (`PP-OCRv6_small_det/inference.onnx`).
   */
  const char *path;
  /**
   * Where to fetch it (HTTPS).
   */
  const char *url;
  /**
   * Its SHA-256, lowercase hex: anything else isn't it.
   */
  const char *sha256;
} ReaderOcrModel;

#ifdef __cplusplus
extern "C" {
#endif // __cplusplus

/**
 * A folder of the app's own (Android's cache directory) for private copies of documents over
 * 4 MiB opened from a descriptor (reader_open_fd): copied there, unlinked, and mapped, so a save
 * into the descriptor never changes bytes a document maps. Without one they're read into memory.
 * Set it before opening (null clears it).
 */
enum ReaderStatus reader_set_temp_dir(const char *dir);

/**
 * The interface's version ([`READER_ABI_VERSION`] the library was built with).
 */
uint32_t reader_abi_version(void);

/**
 * The message of this thread's last failed call (empty if none): English, for logs.
 */
const char *reader_last_error(void);

/**
 * Open the PDF at `path` (UTF-8), with `password_len` bytes of UTF-8 `password` (null: none;
 * read during the call only, never copied, so the caller wipes its own). Files up to 4 MiB are
 * read, bigger ones mapped. A protected document fails with READER_STATUS_PASSWORD_NEEDED (no
 * password, or an empty one) or READER_STATUS_PASSWORD_WRONG: ask, and open again.
 */
enum ReaderStatus reader_open_path(const char *path,
                                   const uint8_t *password,
                                   size_t password_len,
                                   struct ReaderDocument **document);

/**
 * Open the PDF an open file descriptor reads (Android's content:// documents, through
 * `ParcelFileDescriptor`), with a password as reader_open_path's, as it opens a path:
 * files up to 4 MiB are read, bigger ones mapped, so a large document isn't copied. The
 * descriptor is duplicated, so the caller may close its own once this returns; the file is read
 * from its start (the duplicate shares the descriptor's offset, which may move).
 * READER_STATUS_UNSUPPORTED where there are no file descriptors (Windows).
 */
enum ReaderStatus reader_open_fd(int fd,
                                 const uint8_t *password,
                                 size_t password_len,
                                 struct ReaderDocument **document);

/**
 * Close a document (null does nothing), after every other call on it has returned.
 */
void reader_close(struct ReaderDocument *document);

/**
 * Pages in the document (0 for null).
 */
uint32_t reader_page_count(const struct ReaderDocument *document);

/**
 * The document's format (READER_FORMAT_*): READER_FORMAT_PDF for null.
 */
uint32_t reader_document_format(const struct ReaderDocument *document);

/**
 * The document's capability bits (READER_CAP_*): 0 for null.
 */
uint64_t reader_document_capabilities(const struct ReaderDocument *document);

/**
 * Whether the document accepts an edit session: false for null.
 */
bool reader_document_is_editable(const struct ReaderDocument *document);

/**
 * The document's format name (e.g. "EPUB", "PDF"), UTF-8: written into `buf` up to
 * `capacity` bytes; the whole length in bytes is returned (0 for null), so a caller can ask
 * again with room enough.
 */
size_t reader_document_format_name(const struct ReaderDocument *document,
                                   uint8_t *buf,
                                   size_t capacity);

/**
 * Which built-in formats may open (READER_FORMAT_BIT_*); set before opening.
 */
void reader_set_enabled_formats(uint32_t mask);

/**
 * The enabled built-in format bits (READER_FORMAT_BIT_*).
 */
uint32_t reader_enabled_formats(void);

/**
 * The registered built-in format bits (READER_FORMAT_BIT_*).
 */
uint32_t reader_registered_formats(void);

/**
 * The formats this build has, as JSON in `out` (free it with reader_string_free):
 * `enabled_extensions`, `enabled_mime_types` and `enabled_ut_types` are what file pickers and
 * share sheets accept now; `formats` lists each registered format's `id`, `code`, `settings_id`,
 * `name`, mask `bit`, `enabled` state and its extensions, MIME types and Unix file types.
 */
enum ReaderStatus reader_formats_json(struct ReaderString **out);

/**
 * Whether the document's pagination may still change: true for a reflowable document whose pages
 * are not all laid out yet; false for a fixed-page document, null, or settled pagination.
 */
bool reader_document_pagination_is_provisional(const struct ReaderDocument *document);

/**
 * The document's current reflow options as JSON in `out` (free it with reader_string_free), or
 * READER_STATUS_UNSUPPORTED when the document is not reflowable.
 */
enum ReaderStatus reader_document_reflow_options_json(const struct ReaderDocument *document,
                                                      struct ReaderString **out);

/**
 * A reflowed copy of a reflowable document from `options_len` bytes of UTF-8 JSON at
 * `options_json` (reader_core::ReflowOptions), in `out` (close it with reader_close). The copy
 * shares the document's bytes and gets a fresh handle; the original stays open. Off the main
 * thread; `cancel` may be null.
 */
enum ReaderStatus reader_document_reflow(const struct ReaderDocument *document,
                                         const uint8_t *options_json,
                                         size_t options_len,
                                         const struct ReaderCancel *cancel,
                                         struct ReaderDocument **out);

/**
 * A copy of the document with its pagination settled (every page laid out), in `out` (close it
 * with reader_close). Sets `*out` null and returns READER_STATUS_OK when pagination is already
 * exact. Off the main thread; `cancel` may be null.
 */
enum ReaderStatus reader_document_settle_pagination(const struct ReaderDocument *document,
                                                    const struct ReaderCancel *cancel,
                                                    struct ReaderDocument **out);

/**
 * A place to return to at page `page` (0-based) and `top` (when `has_top`; points from the
 * page's top), as JSON in `out` (free it with reader_string_free): serde JSON of
 * reader_core::DocLocation.
 */
enum ReaderStatus reader_document_anchor_at_json(const struct ReaderDocument *document,
                                                 uint32_t page,
                                                 bool has_top,
                                                 float top,
                                                 struct ReaderString **out);

/**
 * Where a location is now: `location_json` is `location_len` bytes of UTF-8 JSON of
 * reader_core::DocLocation. Writes its 0-based page into `out_page`, whether it names a top into
 * `out_has_top`, and the top (NaN when none) into `out_top`. When the document has no such
 * place, writes `u32::MAX` into `out_page` and returns READER_STATUS_OK.
 */
enum ReaderStatus reader_document_locate_json(const struct ReaderDocument *document,
                                              const uint8_t *location_json,
                                              size_t location_len,
                                              uint32_t *out_page,
                                              bool *out_has_top,
                                              float *out_top);

/**
 * A note's preview at `link_index` on `page` (0-based), as JSON in `out` (free it with
 * reader_string_free): serde JSON of reader_core::NotePreview. Sets `*out` null and returns
 * READER_STATUS_OK when the page has no such note preview.
 */
enum ReaderStatus reader_document_note_preview_json(const struct ReaderDocument *document,
                                                    uint32_t page,
                                                    uint32_t link_index,
                                                    struct ReaderString **out);

/**
 * What reading the document has needed repairing so far, in memory (none for a sound file; the
 * file on disk is untouched): any, and the desktop's "This file was damaged…" notice applies.
 * Returns how many there are and writes up to `capacity` of them into `repairs` (null with 0:
 * just the count). Cheap: nothing is read to answer; a page read later may add one.
 */
size_t reader_document_repairs(const struct ReaderDocument *document,
                               struct ReaderRepair *repairs,
                               size_t capacity);

/**
 * How the file asks to be laid out (READER_HINT_* flags; 0 for none, or a null document): the
 * desktop's defaults for spreads, which the reader may change.
 */
uint32_t reader_page_hints(const struct ReaderDocument *document);

/**
 * Every page's size, in points as displayed, into `sizes` (room for `capacity`, at least the
 * page count) in one call. Quick by default: a long document (over 500 pages) whose sizes
 * aren't known yet gives every page the first page's size except `exact_pages` (`exact_count`
 * of them, may be null: the pages shown first), read one by one, in a millisecond, with
 * `exact` 0; lay out with them, then call again from a worker with READER_PAGE_SIZES_EXACT,
 * which reads every page (30-40 ms for 10,000) and gives `exact` 1. A document over 1,048,576
 * pages is READER_STATUS_LIMIT: that count came from a forged page tree, not a real document.
 */
enum ReaderStatus reader_page_sizes(const struct ReaderDocument *document,
                                    uint32_t flags,
                                    const uint32_t *exact_pages,
                                    size_t exact_count,
                                    struct ReaderSize *sizes,
                                    size_t capacity,
                                    uint32_t *exact);

/**
 * A new cancel flag (free it with reader_cancel_free).
 */
struct ReaderCancel *reader_cancel_new(void);

/**
 * Stop the renders and searches given this flag (they return READER_STATUS_CANCELLED). Cheap,
 * from any thread.
 */
void reader_cancel_cancel(const struct ReaderCancel *cancel);

void reader_cancel_free(struct ReaderCancel *cancel);

/**
 * Render the `width` × `height` tile at `x, y` of page `page`'s pixel grid at `scale` (pixels
 * per point) into `pixels`: RGBA, 8 bits a channel, premultiplied alpha (or READER_RENDER_RGBX
 * or BGRX, opaque), rows `stride` bytes apart (any; a multiple of 64 suits the platforms'
 * graphics best), `capacity` bytes in all. The paper is opaque white unless READER_RENDER_DARK_PAGES
 * is set. Past the page's edge is transparent (paper for opaque formats). The padding at
 * the end of each row may be written. `cancel` may be null; `flags` are READER_RENDER_*;
 * `rendered` (may be null) gets READER_RENDERED_* flags (SOLID: show the first pixel's colour).
 * Tiles of one document render in parallel from several threads.
 */
enum ReaderStatus reader_render(const struct ReaderDocument *document,
                                uint32_t page,
                                float scale,
                                uint32_t x,
                                uint32_t y,
                                uint32_t width,
                                uint32_t height,
                                uint8_t *pixels,
                                size_t stride,
                                size_t capacity,
                                const struct ReaderCancel *cancel,
                                uint32_t flags,
                                uint32_t *rendered);

/**
 * Render a tile as reader_render does, with the page appearance given as READER_PAGE_THEME_*
 * bits (see reader_page_theme_paper): PageTheme::from_bits(theme) is the single source of truth,
 * so READER_RENDER_DARK_PAGES in `flags` is ignored.
 */
enum ReaderStatus reader_render_themed(const struct ReaderDocument *document,
                                       uint32_t page,
                                       float scale,
                                       uint32_t x,
                                       uint32_t y,
                                       uint32_t width,
                                       uint32_t height,
                                       uint8_t *pixels,
                                       size_t stride,
                                       size_t capacity,
                                       const struct ReaderCancel *cancel,
                                       uint32_t flags,
                                       uint64_t theme,
                                       uint32_t *rendered);

/**
 * Render a tile as reader_render does, with the annotation at place `hidden` of the page's
 * `/Annots` (as reader_document_annots lists it) left out: the page under a text box being moved
 * or typed in, which the app draws itself (reader_text_box_draw).
 */
enum ReaderStatus reader_render_hiding(const struct ReaderDocument *document,
                                       uint32_t page,
                                       float scale,
                                       uint32_t x,
                                       uint32_t y,
                                       uint32_t width,
                                       uint32_t height,
                                       uint8_t *pixels,
                                       size_t stride,
                                       size_t capacity,
                                       const struct ReaderCancel *cancel,
                                       uint32_t flags,
                                       uint32_t hidden,
                                       uint32_t *rendered);

/**
 * Render a tile as reader_render_hiding does, with the page appearance given as
 * READER_PAGE_THEME_* bits: PageTheme::from_bits(theme) is the single source of truth, so
 * READER_RENDER_DARK_PAGES in `flags` is ignored.
 */
enum ReaderStatus reader_render_hiding_themed(const struct ReaderDocument *document,
                                              uint32_t page,
                                              float scale,
                                              uint32_t x,
                                              uint32_t y,
                                              uint32_t width,
                                              uint32_t height,
                                              uint8_t *pixels,
                                              size_t stride,
                                              size_t capacity,
                                              const struct ReaderCancel *cancel,
                                              uint32_t flags,
                                              uint64_t theme,
                                              uint32_t hidden,
                                              uint32_t *rendered);

/**
 * A theme's paper as 0x00RRGGBB, decoded from READER_PAGE_THEME_* bits.
 */
uint32_t reader_page_theme_paper(uint64_t theme);

/**
 * A theme's ink as 0x00RRGGBB, decoded from READER_PAGE_THEME_* bits.
 */
uint32_t reader_page_theme_ink(uint64_t theme);

/**
 * 1 when the theme has dark paper, else 0: READER_PAGE_THEME_* bits.
 */
uint32_t reader_page_theme_is_dark(uint64_t theme);

/**
 * The WCAG 2.1 contrast ratio between two 0x00RRGGBB colours.
 */
float reader_page_theme_contrast(uint32_t paper_rgb, uint32_t ink_rgb);

/**
 * The ink colour (0x00RRGGBB) closest to `ink_rgb` that reads on `paper_rgb`: OKLab hue and chroma
 * are kept while contrast is raised to at least 7:1 where possible.
 */
uint32_t reader_page_theme_improve_ink(uint32_t paper_rgb, uint32_t ink_rgb);

/**
 * Render page `page` whole, scaled to fit `max_width` × `max_height` pixels, into `pixels` (as
 * reader_render's), its size in `width` and `height`.
 */
enum ReaderStatus reader_thumbnail(const struct ReaderDocument *document,
                                   uint32_t page,
                                   uint32_t max_width,
                                   uint32_t max_height,
                                   uint8_t *pixels,
                                   size_t stride,
                                   size_t capacity,
                                   const struct ReaderCancel *cancel,
                                   uint32_t *width,
                                   uint32_t *height);

/**
 * Page `page`'s text: its characters with glyph boxes and the line each is on, and its words
 * (free it with reader_text_free).
 */
enum ReaderStatus reader_text_open(const struct ReaderDocument *document,
                                   uint32_t page,
                                   struct ReaderText **text);

const struct ReaderChar *reader_text_chars(const struct ReaderText *text, size_t *count);

const struct ReaderSpan *reader_text_words(const struct ReaderText *text, size_t *count);

/**
 * The page's whole text, lines joined by newlines (it doesn't index like the characters: for a
 * selection's text use reader_text_range).
 */
const uint8_t *reader_text_utf8(const struct ReaderText *text, size_t *len);

/**
 * The text of characters `start..end` (a selection), as copying it gives (lines joined, a word
 * split by a hyphen at a line's end joined up): written into `buf` up to `capacity` bytes; the
 * whole text's length in bytes is returned, so a caller can ask again with room enough.
 */
size_t reader_text_range(const struct ReaderText *text,
                         size_t start,
                         size_t end,
                         uint8_t *buf,
                         size_t capacity);

void reader_text_free(struct ReaderText *text);

/**
 * Find `query` (UTF-8) on pages `first_page` to `first_page + page_count` (clamped to the
 * document), at most `max_hits` hits (0: no limit), with READER_SEARCH_* `flags`. Search a long
 * document a range at a time to show hits as they come; `cancel` (may be null) stops it.
 */
enum ReaderStatus reader_search(const struct ReaderDocument *document,
                                const char *query,
                                uint32_t flags,
                                uint32_t first_page,
                                uint32_t page_count,
                                uint32_t max_hits,
                                const struct ReaderCancel *cancel,
                                struct ReaderSearch **search);

const struct ReaderHit *reader_search_hits(const struct ReaderSearch *search, size_t *count);

const struct ReaderRect *reader_search_rects(const struct ReaderSearch *search, size_t *count);

void reader_search_free(struct ReaderSearch *search);

/**
 * The document's outline (bookmarks), depth first (free it with reader_outline_free).
 */
enum ReaderStatus reader_outline_open(const struct ReaderDocument *document,
                                      struct ReaderOutline **outline);

const struct ReaderOutlineItem *reader_outline_items(const struct ReaderOutline *outline,
                                                     size_t *count);

/**
 * The bytes the items' titles are offsets into.
 */
const uint8_t *reader_outline_strings(const struct ReaderOutline *outline, size_t *len);

void reader_outline_free(struct ReaderOutline *outline);

/**
 * Page `page`'s annotations a tap could pick (not links, form fields or popups), bottom to top,
 * with no edit session: read from the page once and kept, a few microseconds after that.
 * Returns how many there are and writes up to `capacity` of them into `annots` (null with 0:
 * just the count).
 */
size_t reader_document_annots(const struct ReaderDocument *document,
                              uint32_t page,
                              struct ReaderPageAnnot *annots,
                              size_t capacity);

/**
 * A READER_ANNOT_ field of the annotation at place `index` of page `page` (as
 * `reader_document_annots` lists it), UTF-8: written into `buf` up to `capacity` bytes; the
 * whole length in bytes is returned (0: it has none), so a caller can ask again with room enough.
 */
size_t reader_document_annot_text(const struct ReaderDocument *document,
                                  uint32_t page,
                                  uint32_t index,
                                  uint32_t field,
                                  uint8_t *buf,
                                  size_t capacity);

/**
 * Page `page`'s note markers (notes, and highlights, underlines and strike-throughs with a
 * comment) at `zoom` view points a page point, `room` view points free beside the page, a
 * note's marker `note_side` view points, a comment's `side`, and `badge` for a comment with no
 * room anywhere (over its last line's end): the desktop's rules, so a comment's marker never
 * covers text. In page order. Returns how many there are and writes up to `capacity` of them
 * into `markers` (null with 0: just the count).
 */
size_t reader_document_note_markers(const struct ReaderDocument *document,
                                    uint32_t page,
                                    float zoom,
                                    float room,
                                    float note_side,
                                    float side,
                                    float badge,
                                    struct ReaderNoteMarker *markers,
                                    size_t capacity);

/**
 * Page `page`'s links (free them with reader_links_free).
 */
enum ReaderStatus reader_links_open(const struct ReaderDocument *document,
                                    uint32_t page,
                                    struct ReaderLinks **links);

/**
 * Form widget `widget` (the annotation object) on page `page`'s non-script actions, as
 * [reader_links_open] carries them (free them with reader_links_free): a push button's
 * `SubmitForm` or `Launch` is data the app handles, never a script.
 */
enum ReaderStatus reader_widget_actions_open(const struct ReaderDocument *document,
                                             uint32_t page,
                                             uint32_t widget,
                                             struct ReaderLinks **links);

const struct ReaderLink *reader_links_items(const struct ReaderLinks *links, size_t *count);

/**
 * The bytes the links' URIs are offsets into.
 */
const uint8_t *reader_links_strings(const struct ReaderLinks *links, size_t *len);

void reader_links_free(struct ReaderLinks *links);

/**
 * Bound what the core keeps between calls to about `bytes`, for every document together:
 * recorded pages (display lists, replayed for each tile) up to half of it, each document's
 * search text up to a quarter (documents opened before included), each rendering thread's
 * per-document decoded-image cache up to an eighth, and each rendering thread's glyph bitmaps
 * a sixteenth. Size it from what the system leaves the app
 * (`os_proc_available_memory()` on iOS, the memory class on Android): the desktop keeps 256 MB of
 * recorded pages, a reading view on a phone needs far less. Cheap, any thread.
 */
void reader_set_memory_budget(size_t bytes);

/**
 * Let go of cached memory (READER_TRIM_*): call it from Android's `onTrimMemory` and on iOS's
 * memory warning. What goes is made again as pages are drawn, at some cost to the next frames.
 * Any thread; it doesn't wait for renders running meanwhile (they let go of theirs as they end).
 */
void reader_trim(uint32_t level);

/**
 * An empty selection of `document`'s text (free it with reader_selection_free; it may outlive
 * the document's handle).
 */
enum ReaderStatus reader_selection_new(const struct ReaderDocument *document,
                                       struct ReaderSelection **selection);

void reader_selection_free(struct ReaderSelection *selection);

/**
 * Start the selection at the point `x, y` (page space) of page `page`: with READER_SELECT_CHAR
 * an empty selection at the caret nearest it, which reader_selection_extend grows (a press and
 * drag); with WORD or LINE the word or line under it (a long press, a double or triple tap), or
 * nothing when no text is there.
 */
enum ReaderStatus reader_selection_start(struct ReaderSelection *selection,
                                         uint32_t page,
                                         float x,
                                         float y,
                                         uint32_t granularity);

/**
 * Move the selection's moving end (where the gesture is now) to the caret nearest `x, y` of page
 * `page`, any page, snapped to words or lines as it started. No selection: nothing.
 */
enum ReaderStatus reader_selection_extend(struct ReaderSelection *selection,
                                          uint32_t page,
                                          float x,
                                          float y);

/**
 * Move one end of the selection (READER_SELECTION_START or END: a handle dragged) to the caret
 * nearest `x, y` of page `page`, the other end staying; dragged past it, the ends swap.
 */
enum ReaderStatus reader_selection_move(struct ReaderSelection *selection,
                                        uint32_t end,
                                        uint32_t page,
                                        float x,
                                        float y);

/**
 * Select the whole document.
 */
enum ReaderStatus reader_selection_all(struct ReaderSelection *selection);

void reader_selection_clear(struct ReaderSelection *selection);

/**
 * Where the selection runs, in `range`: 1 when it covers any text, else 0.
 */
uint32_t reader_selection_range(const struct ReaderSelection *selection,
                                struct ReaderSelectionRange *range);

/**
 * The selection's highlight on pages `first_page` to `first_page + page_count` (those in view),
 * read as search results: one hit per page with any of it, characters `start..end` there, and a
 * rectangle per line (free it with reader_search_free).
 */
enum ReaderStatus reader_selection_rects(const struct ReaderSelection *selection,
                                         uint32_t first_page,
                                         uint32_t page_count,
                                         struct ReaderSearch **rects);

/**
 * The selected text as copying gives it (lines joined by newlines, a word split by a hyphen at a
 * line's end joined up, pages joined by a newline), in `text` (free it with reader_string_free).
 * A whole book's selection reads every page: off the main thread.
 */
enum ReaderStatus reader_selection_text(const struct ReaderSelection *selection,
                                        struct ReaderString **text);

/**
 * Pages `first_page..first_page + page_count` (0-based) flowed for reading: their blocks in reading
 * order as JSON (`reader.flow/1`, what `darkline export --to json` writes), in `json` (free it
 * with reader_string_free). Running heads, feet and page numbers are left out, words broken at a
 * line's end joined. The document's own measures (body size, running heads, heading sizes) come
 * from a sample of its pages, taken on the first call and kept with the document, so any window of
 * pages converts on its own. Off the main thread; `cancel` may be null.
 *
 * **The arguments are 0-based; every `page` in the JSON is 1-based** (one `reader.flow/1` for the
 * apps, the CLI and agents): convert where the JSON is parsed.
 *
 * `{"schema": "reader.flow/1", "first_page": 1, "page_count": 3, "body_size": 10, "blocks": [...]}`
 * (`body_size`: the document's body text size in points, to draw a figure at its page's scale to
 * the text; left out when the document has no text). Each block has `kind` and `source`, where it is on the
 * pages: `[{"page", "chars": [start, end], "rects": [[x0, y0, x1, y1], ...]}]`, one entry per page
 * it covers (a paragraph continued on the next page has two), `chars` the span of its characters
 * in that page's text (reader_text_chars' indices), `rects` its lines, in points from the page's
 * top-left. By kind:
 * - `page` (`page`, `empty`, and `reflows`: false on a page that's mostly a form to fill in, best
 *   read and filled as the page): before each page's first block;
 * - `title`, `heading` (`level` 1-6), `para`, `caption`: `spans`;
 * - `list`: `ordered`, `items`: `[{"depth", "number"?, "spans"}]`;
 * - `code`: `lines`;
 * - `footnote`: `n`, `mark`, `spans` (a span's `note` refers to `n`); `n` is the document's,
 *   the same in every window (page p's k-th note, 0-based p, is (p + 1) * 1000 + k), so a mark's
 *   note is looked up among all the loaded windows' blocks;
 * - `figure` (`alt`) and `table` (`rows`, `header_rows`, `method`: lattice, hybrid or
 *   stream): `region`, `{"page", "rect"}`, to render at screen size; a stream (unruled) table
 *   is best shown as its region. A table's `kept` (the source columns that hold something) and
 *   `cells` (`[{"row", "rows", "at", "cols", "text"}]`: each cell where it starts, over `rows`
 *   rows and `cols` kept columns from kept column `at`; the cells a merged cell covers aren't
 *   cells) are its grid as a reading view sets it.
 *
 * At the root, `runs` (left out when there are none): the figures a reading view sets together
 * as a gallery of tiles, `[{"figures": [[block, caption or null]], "shared", "rtl"}]`: each
 * figure's block and its own caption's (indices into `blocks`), a caption under them all, and
 * whether the tiles start at the right. reader_justify packs a run's tiles into rows.
 *
 * A span is `{"text"}` with, when set, `bold`, `italic`, `code`, `sup`, `note`, and `link`:
 * `{"uri"}` or `{"page", "top"?}`.
 */
enum ReaderStatus reader_flow(const struct ReaderDocument *document,
                              uint32_t first_page,
                              uint32_t page_count,
                              const struct ReaderCancel *cancel,
                              struct ReaderString **json);

/**
 * Rows of tiles for `count` pictures of shapes `aspects` (width over height), as reading mode packs
 * a flow's figure run: each row fills `width` (less `gap` between tiles) near `height`, all in
 * the same unit. `json` gets the rows (free it with reader_string_free),
 * `[[first, end, fills]]`: pictures `first..end`, and whether the row fills `width` (the last
 * row doesn't when that would take it past half again `height`).
 */
enum ReaderStatus reader_justify(const float *aspects,
                                 uint32_t count,
                                 float width,
                                 float height,
                                 float gap,
                                 struct ReaderString **json);

/**
 * The text from `from` to `to` (see ReaderFlowPlace) as copying it gives, in `text` (free it with
 * reader_string_free), the same on every platform: a blank line between paragraphs, headings and
 * such; a list's items a line each, their marker ("- ", "1. ") put back when an item is copied from
 * its start; a footnote with its mark ("5 We used…"); a contents entry's title and number
 * tab-separated; a table's rows a line each with a tab between cells, as many as the columns
 * between them, so an empty cell or one a merged cell covers keeps its place when pasted into a
 * spreadsheet (a merged cell's text in its first row and column). Figures have no text. Part of one
 * list item alone comes without its marker.
 *
 * `html`, unless null, gets the same as an HTML fragment (free it with reader_string_free), for the
 * clipboard's rich text beside the plain: headings `<h1>` to `<h6>`, paragraphs `<p>`, code
 * `<pre>`, lists `<ul>` and `<ol>`, tables `<table>` with `<th>` for their header rows and
 * `colspan` and `rowspan` for merged cells (part of a table keeps its grid, the cells not taken
 * empty), so Word, Excel or Pages paste the structure.
 *
 * The windows of `from` and `to` are flowed as reader_flow flows them, the pages between six at a
 * time (their blocks whole). Everything: `from` and `to` with `page_count` 0. Off the main thread;
 * `cancel` may be null.
 */
enum ReaderStatus reader_flow_copy(const struct ReaderDocument *document,
                                   struct ReaderFlowPlace from,
                                   struct ReaderFlowPlace to,
                                   const struct ReaderCancel *cancel,
                                   struct ReaderString **text,
                                   struct ReaderString **html);

/**
 * Every figure of the document in reading order, as reading mode shows them (an image viewer
 * steps through them all, by the same index on every platform), as JSON in `json` (free it with
 * reader_string_free): `{"schema": "reader.figures/1", "figures": [{"page", "rect", "alt",
 * "caption"?}]}`. `page` is 1-based and `rect` is `[x0, y0, x1, y1]` in points from the page's
 * top-left: exactly what reader_flow writes in a figure's `region`, so a tile finds its figure's
 * index by them. `alt` is its caption's start, else "Figure"; `caption` the caption under it (or
 * under the figures beside it, when they share one), left out when it has none. Flows the whole
 * document, six pages at a time, with reader_flow's measures (sampled on the first call of
 * either): off the main thread; `cancel` may be null.
 */
enum ReaderStatus reader_figures(const struct ReaderDocument *document,
                                 const struct ReaderCancel *cancel,
                                 struct ReaderString **json);

/**
 * The image a figure is, when it's exactly one (to show it at its own resolution, save or share
 * it): the one image drawn over `rect` on page `page` (0-based), as a file in `bytes` (free it
 * with reader_bytes_free) and its kind in `format` (READER_IMAGE_*). `rect` is the figure's: its
 * flow `region`'s, or reader_figures' (points from the page's top-left, the page space every call
 * takes). A JPEG or JPEG 2000 comes back as stored; an image stored decoded, as a PNG. A figure
 * that's drawn, or two images, or part of a bigger one, and an image stored decoded with more
 * than READER_FIGURE_IMAGE_MAX_PIXELS: READER_STATUS_OK with `*bytes` null and `*format` 0
 * (render its region instead). Off the main thread; `cancel` may be null.
 */
enum ReaderStatus reader_figure_image(const struct ReaderDocument *document,
                                      uint32_t page,
                                      struct ReaderRect rect,
                                      const struct ReaderCancel *cancel,
                                      struct ReaderBytes **bytes,
                                      uint32_t *format);

/**
 * Write the whole document as `format` (READER_EXPORT_*) into `fd`, a descriptor open for writing
 * on a new, empty file (one to share; the caller closes its own), and what it wrote into `report`
 * (may be null). Word and Excel read the document as reader_flow does. Off the main thread: a
 * long document takes a second or so. READER_STATUS_UNSUPPORTED where there are no file
 * descriptors (Windows).
 */
enum ReaderStatus reader_export(const struct ReaderDocument *document,
                                uint32_t format,
                                int fd,
                                const struct ReaderCancel *cancel,
                                struct ReaderExportReport *report);

/**
 * A string's UTF-8 bytes (not NUL-terminated), valid until it's freed.
 */
const uint8_t *reader_string_utf8(const struct ReaderString *string, size_t *len);

void reader_string_free(struct ReaderString *string);

/**
 * The bytes, valid until they're freed.
 */
const uint8_t *reader_bytes_data(const struct ReaderBytes *bytes, size_t *len);

void reader_bytes_free(struct ReaderBytes *bytes);

/**
 * Begin editing `document` (opened from a path or a file descriptor; READER_STATUS_UNSUPPORTED
 * for one opened from bytes): its file is read again for the edits, with the password as
 * reader_open_path takes it (kept by the session, wiped when it ends, to read the file again
 * after a save). `journal_dir` (UTF-8, may be null: no journal) is a folder of the app's own for
 * recovery journals; `key` (may be null: the path it was opened from) names the document across
 * launches there, as its URI does on Android. Free the session with reader_edit_end; the
 * document handle may be closed before it.
 */
enum ReaderStatus reader_edit_begin(const struct ReaderDocument *document,
                                    const uint8_t *password,
                                    size_t password_len,
                                    const char *journal_dir,
                                    const char *key,
                                    struct ReaderEdit **edit);

/**
 * Begin editing a document whose file can't be opened any more (moved, renamed or deleted; on
 * Android, a document no longer reachable) from its journal: the document as the edits were made
 * on it, kept beside the journal, the edits offered by reader_edit_recoverable as for any session,
 * with the password as reader_edit_begin takes it. reader_edit_document shows it. Its fit is
 * READER_FIT_MISSING: Save refuses (READER_STATUS_GONE), Save As writes a new file, and
 * reader_edit_moved points it at the file found again. READER_STATUS_IO when `journal_dir` holds
 * no journal for `key` with its base.
 */
enum ReaderStatus reader_edit_begin_journal(const char *journal_dir,
                                            const char *key,
                                            const uint8_t *password,
                                            size_t password_len,
                                            struct ReaderEdit **edit);

/**
 * The journals in the folder `journal_dir` (UTF-8; one that isn't there has none), as a JSON array
 * of `{"key", "edits", "base", "sealed", "written"}`: the document's key (reader_edit_begin's), how
 * many unsaved edits it holds (a sealed one's records, one at least when it holds any), whether it
 * keeps the document's bytes they were made on (so they come back even with the document's file
 * gone: reader_edit_begin_journal), whether it's sealed (an encrypted document's), and when it was
 * last written (seconds since 1970). A journal with edits is unsaved work: drop it only when the
 * person discards it, however old (reader_edit_discard). One that doesn't read isn't listed.
 */
enum ReaderStatus reader_journals(const char *journal_dir, struct ReaderString **json);

/**
 * End a session (null does nothing). Unsaved edits stay journaled for the next session on the
 * file to offer; reader_edit_discard first to drop them.
 */
void reader_edit_end(struct ReaderEdit *edit);

/**
 * How many edits a journal holds from a session that ended without saving them (a crash, a kill,
 * or ended with reader_edit_end), whatever the document's file holds now (reader_edit_fit tells):
 * offer to restore them (reader_edit_recover) or drop them (reader_edit_discard). Until one of
 * those, a change is refused (it would replace their journal). 0 when there are none.
 */
uint32_t reader_edit_recoverable(const struct ReaderEdit *edit);

/**
 * Apply the journaled edits (reader_edit_recoverable), each a step to undo, onto the bytes they
 * were made on: the file's, or when it changed since (READER_FIT_CHANGED) the base kept with the
 * journal, which the session then shows and edits (pages_moved 1, every page new in
 * reader_edit_page_map). One that no longer applies (a journal without its base, onto a file that
 * changed) stops it there, with its error; those before it stay. The state's pages_moved,
 * reader_edit_page_map and reader_edit_dirty then tell of the whole restore (where each page was
 * in the document before it), not only its last step: lay out again from them before any edit.
 */
enum ReaderStatus reader_edit_recover(struct ReaderEdit *edit, struct ReaderEditState *state);

/**
 * Drop every unsaved edit, and the journal and its base (recovered or not): Don't Save, or
 * Discard when the file changed. When it did (READER_FIT_CHANGED), the session goes on from the
 * file as it is now (pages_moved 1, every page new in reader_edit_page_map).
 */
enum ReaderStatus reader_edit_discard(struct ReaderEdit *edit, struct ReaderEditState *state);

/**
 * Whether the document's file is still the one the edits are on (READER_FIT_*): while
 * reader_edit_recoverable offers a journal's edits, the one they were made on. Reads the file's
 * size and its first and last 64 KiB: ask when the app comes back to the document and before
 * saving, not every frame.
 */
uint32_t reader_edit_fit(const struct ReaderEdit *edit);

/**
 * The session's state now.
 */
enum ReaderStatus reader_edit_state(const struct ReaderEdit *edit, struct ReaderEditState *state);

/**
 * The document as edited now: a new handle (close it), to render and read as any other. Text,
 * search and selections work on it; it can't begin a session of its own.
 */
enum ReaderStatus reader_edit_document(const struct ReaderEdit *edit,
                                       struct ReaderDocument **document);

/**
 * What the last change redrew: up to `capacity` records copied into `out` (may be null to ask
 * how many); returns how many there are. A copy, made under the session's lock, so another
 * thread's change can't free what's being read.
 */
size_t reader_edit_dirty(const struct ReaderEdit *edit, struct ReaderDirty *out, size_t capacity);

/**
 * For each page now, the page it was before the last change (-1: new): up to `capacity` copied
 * into `out` (may be null); returns how many pages. What to carry over when pages moved
 * (ReaderEditState::pages_moved).
 */
size_t reader_edit_page_map(const struct ReaderEdit *edit, int32_t *out, size_t capacity);

/**
 * Undo the last step (a selection marked over several pages is one).
 */
enum ReaderStatus reader_edit_undo(struct ReaderEdit *edit, struct ReaderEditState *state);

enum ReaderStatus reader_edit_redo(struct ReaderEdit *edit, struct ReaderEditState *state);

/**
 * Mark `selection`'s text (READER_MARKUP_HIGHLIGHT, UNDERLINE or STRIKE): one annotation per
 * page it covers, a rectangle per line, one step to undo. The selection may be of the session's
 * document or of the one it began from (same pages).
 */
enum ReaderStatus reader_edit_mark_selection(struct ReaderEdit *edit,
                                             const struct ReaderSelection *selection,
                                             uint32_t kind,
                                             const struct ReaderMarkupStyle *style,
                                             struct ReaderEditState *state);

/**
 * Add ink to page `page`: `strokes` strokes, stroke i the next `stroke_lengths[i]` of `points`.
 */
enum ReaderStatus reader_edit_add_ink(struct ReaderEdit *edit,
                                      uint32_t page,
                                      const struct ReaderInkPoint *points,
                                      const uint32_t *stroke_lengths,
                                      size_t strokes,
                                      const struct ReaderMarkupStyle *style,
                                      struct ReaderEditState *state);

/**
 * Add a note to page `page`, its icon's top-left at `x, y`, saying `text` (UTF-8, may be null).
 */
enum ReaderStatus reader_edit_add_note(struct ReaderEdit *edit,
                                       uint32_t page,
                                       float x,
                                       float y,
                                       const char *text,
                                       const struct ReaderMarkupStyle *style,
                                       struct ReaderEditState *state);

/**
 * Add a shape to page `page`: READER_MARKUP_SQUARE, the rectangle `x0, y0`-`x1, y1`; or
 * READER_MARKUP_ARROW, from its tail `x0, y0` to its head `x1, y1`.
 */
enum ReaderStatus reader_edit_add_shape(struct ReaderEdit *edit,
                                        uint32_t page,
                                        uint32_t kind,
                                        float x0,
                                        float y0,
                                        float x1,
                                        float y1,
                                        const struct ReaderMarkupStyle *style,
                                        struct ReaderEditState *state);

/**
 * Add a text box to page `page`: `text` (UTF-8) set in `rect`, wrapped at its width, at the
 * style's width as its size. Its text is set in Helvetica, and letters Helvetica lacks (Japanese,
 * Greek, Arabic) in an embedded subset of a font of the device's that has them
 * (READER_STATUS_UNSUPPORTED when no font has one).
 */
enum ReaderStatus reader_edit_add_text_box(struct ReaderEdit *edit,
                                           uint32_t page,
                                           struct ReaderRect rect,
                                           const char *text,
                                           const struct ReaderMarkupStyle *style,
                                           struct ReaderEditState *state);

/**
 * Page `page`'s annotations as edited now, bottom to top (free them with reader_annots_free).
 */
enum ReaderStatus reader_edit_annots(const struct ReaderEdit *edit,
                                     uint32_t page,
                                     struct ReaderAnnots **annots);

const struct ReaderAnnot *reader_annots_items(const struct ReaderAnnots *annots, size_t *count);

/**
 * The bytes the annotations' texts are offsets into.
 */
const uint8_t *reader_annots_strings(const struct ReaderAnnots *annots, size_t *len);

void reader_annots_free(struct ReaderAnnots *annots);

/**
 * The topmost annotation under `x, y` of page `page` (a text mark by its lines, the rest by
 * their rectangles, a little slack around: the desktop's pick), its id in `id`: 0 when there's
 * none.
 */
enum ReaderStatus reader_edit_hit(const struct ReaderEdit *edit,
                                  uint32_t page,
                                  float x,
                                  float y,
                                  uint64_t *id);

/**
 * The session's id (as `reader_edit_annots` gives it) for the annotation at place `index` of
 * page `page`'s `/Annots`: what `reader_document_annots` found on the document the session
 * shows.
 */
enum ReaderStatus reader_edit_annot_id(const struct ReaderEdit *edit,
                                       uint32_t page,
                                       uint32_t index,
                                       uint64_t *id);

/**
 * Move annotation `id` of page `page` so its rectangle is `rect`: moved when it's the same size
 * (READER_ANNOT_MOVABLE), stretched to it when not (READER_ANNOT_RESIZABLE).
 */
enum ReaderStatus reader_edit_move_annot(struct ReaderEdit *edit,
                                         uint32_t page,
                                         uint64_t id,
                                         struct ReaderRect rect,
                                         struct ReaderEditState *state);

/**
 * The annotation the last change added (the first, when it added several: a selection marked
 * over pages): its page, its place in that page's `/Annots` (as `reader_document_annots` lists
 * it on `reader_edit_document`) and its id. False when the last change added none.
 */
bool reader_edit_last_added(const struct ReaderEdit *edit,
                            uint32_t *page,
                            uint32_t *index,
                            uint64_t *id);

/**
 * Restyle annotation `id` of page `page` (READER_ANNOT_RESTYLABLE): its colour, opacity and
 * width, and its `text` (UTF-8; null keeps it): a note's or a text box's words, a highlight's,
 * underline's or strike-through's comment.
 */
enum ReaderStatus reader_edit_restyle_annot(struct ReaderEdit *edit,
                                            uint32_t page,
                                            uint64_t id,
                                            const struct ReaderMarkupStyle *style,
                                            const char *text,
                                            struct ReaderEditState *state);

/**
 * Delete `count` annotations (`ids`) of page `page`, one step to undo.
 */
enum ReaderStatus reader_edit_delete_annots(struct ReaderEdit *edit,
                                            uint32_t page,
                                            const uint64_t *ids,
                                            size_t count,
                                            struct ReaderEditState *state);

/**
 * Save the edits into the document's own file. `fd` -1: the path it was opened from, written
 * beside it, checked and renamed over it, so a crash leaves the old file or the new one: what iOS
 * passes for a file in place (its security-scoped URL's path, inside its access). Else `fd`, a
 * descriptor open for reading and writing on that file (Android's ParcelFileDescriptor in "rw"
 * mode, from the storage access framework), written in place: an incremental update appended
 * after the bytes as they were (taken off again if it doesn't read back), else the whole file
 * rewritten from a copy checked in memory; that isn't atomic, so the journal stays until the
 * descriptor is synced. The policy is the desktop's: appended where the file allows it, written
 * whole when it was damaged, signed files appended, an encrypted file stays encrypted with the
 * password it opened with. Then the session goes on from the saved file: no undo past it, the
 * journal and its base gone (only now: a save that fails leaves the file as it was, or for a
 * descriptor the document as it was in the journal's base, and the edits journaled).
 * READER_STATUS_CHANGED when the file holds other bytes than the ones the edits are on, and
 * READER_STATUS_GONE when it's gone (reader_edit_fit): nothing written.
 */
enum ReaderStatus reader_edit_save(struct ReaderEdit *edit,
                                   int fd,
                                   struct ReaderSaveReport *report,
                                   struct ReaderEditState *state);

/**
 * Replace: save the edits, on the bytes they were made on, over the document's file that changed
 * since (READER_FIT_CHANGED), as the person chose; written whole as Save writes it, to the path
 * (`fd` -1) or into `fd` (open read-write on it). Then the session goes on from it, as after a
 * save. READER_STATUS_GONE when the file is gone.
 */
enum ReaderStatus reader_edit_save_over(struct ReaderEdit *edit,
                                        int fd,
                                        struct ReaderSaveReport *report,
                                        struct ReaderEditState *state);

/**
 * The document's key changed (Android: renaming a document gives it another URI): its journal and
 * base go under `key` (UTF-8) from now on, so its edits stay journaled without a save. The base is
 * linked under the new name and the journal written whole for it before the old ones go, so a
 * crash at any point leaves one whole. READER_STATUS_IO when the journal folder can't be written:
 * everything stays under the old key. Refused while a journal found at the start waits
 * (reader_edit_recover or reader_edit_discard first).
 */
enum ReaderStatus reader_edit_rekey(struct ReaderEdit *edit, const char *key);

/**
 * The document's file was renamed or moved to `path` (UTF-8): the same file, so what's open reads
 * on as it was; saves (reader_edit_save with `fd` -1, a copy's too) go by `path` from now on. For
 * a session on a document opened from a path: iOS renames a file in place, then says so here; or
 * one begun from its journal (reader_edit_begin_journal), its file found again (reader_edit_fit
 * then tells whether it's still the bytes the edits are on).
 */
enum ReaderStatus reader_edit_moved(struct ReaderEdit *edit, const char *path);

/**
 * Reduce File Size: a smaller copy of the document as edited (its unsaved edits with it) at
 * `level` (READER_REDUCE_*), written whole to `path` (UTF-8), or with `path` null to `fd` (open
 * for writing, emptied first). Kept encrypted as the document is, then opened again and checked
 * to have every page (READER_STATUS_INVALID_PDF, nothing at `path`, when it doesn't). The sizes
 * in `report` (may be null), and whether it's smaller: when not, offer no save. The session's
 * document doesn't change, and the session isn't held while it works (seconds for a big book of
 * scans): run it off the main thread, edits and saves go on meanwhile. `cancel` (may be null)
 * stops it between batches of pages and before the write (READER_STATUS_CANCELLED, nothing at
 * `path`): when another level is picked, or the sheet closes. The write itself runs to its end.
 */
enum ReaderStatus reader_edit_reduce(const struct ReaderEdit *edit,
                                     uint32_t level,
                                     const char *path,
                                     int fd,
                                     const struct ReaderCancel *cancel,
                                     struct ReaderReduceReport *report);

/**
 * Reduce File Size to fit a size: the finest copy of the document as edited no larger than
 * `max_bytes` (an upload limit; aimed 1% under it): the lossless rewrite when it fits, else
 * images scaled down and saved as JPEG as little as fits, but never coarser than 72 dpi at quality
 * 60, the smallest still readable; that one, `met` 0, when nothing fits. Written and checked as
 * reader_edit_reduce's copy, to `path` or `fd` likewise, with `cancel` likewise (and between the
 * copies it tries, at most six, each beside `path`: nothing at or beside `path` when it stops or
 * fails). `max_bytes` 0 is READER_STATUS_INVALID_ARGUMENT. The sizes, whether it fits and the
 * resolution and quality chosen in `report` (may be null).
 */
enum ReaderStatus reader_edit_reduce_to_target(const struct ReaderEdit *edit,
                                               uint64_t max_bytes,
                                               const char *path,
                                               int fd,
                                               const struct ReaderCancel *cancel,
                                               struct ReaderReduceTargetReport *report);

/**
 * Save the document as edited to a new file: `path` (UTF-8), or with `path` null `fd` (a
 * descriptor open for reading and writing, emptied first), written whole and compact (appended
 * to a copy for a signed file, which keeps its signatures). Then the session goes on from that
 * file, named `key` for its journal (may be null: `path`); the old file's journal goes.
 */
enum ReaderStatus reader_edit_save_as(struct ReaderEdit *edit,
                                      const char *path,
                                      int fd,
                                      const char *key,
                                      struct ReaderSaveReport *report,
                                      struct ReaderEditState *state);

/**
 * Write the document as edited to a new file, as reader_edit_save_as writes it (`path`, UTF-8,
 * or with `path` null `fd`, emptied first), without going on from it: the session, its undo
 * steps, its journal and its base stay as they were, so a copy that's never put anywhere (the
 * person cancels where it goes) loses nothing. The app goes on from the copy only once it's
 * placed. The session is held only to copy the document, as reader_edit_reduce holds it.
 */
enum ReaderStatus reader_edit_write_copy(const struct ReaderEdit *edit,
                                         const char *path,
                                         int fd,
                                         struct ReaderSaveReport *report);

/**
 * The page's text runs that touch `area` (page space; a point is an area of no size), topmost
 * (drawn last) first, blank ones left out (free them with reader_runs_free).
 */
enum ReaderStatus reader_edit_text_runs(const struct ReaderEdit *edit,
                                        uint32_t page,
                                        struct ReaderRect area,
                                        struct ReaderRuns **runs);

const struct ReaderTextRun *reader_runs_items(const struct ReaderRuns *runs, size_t *count);

const uint8_t *reader_runs_strings(const struct ReaderRuns *runs, size_t *len);

void reader_runs_free(struct ReaderRuns *runs);

/**
 * What setting run `index` of page `page` to `text` (UTF-8) would do, changing nothing: as the
 * person types, to say a standard font stands in, or that a character can't be set.
 */
enum ReaderStatus reader_edit_check_text(const struct ReaderEdit *edit,
                                         uint32_t page,
                                         uint32_t index,
                                         const char *text,
                                         struct ReaderTextSetting *setting);

/**
 * Set run `index` of page `page` to `text` (UTF-8), one undo step: the glyphs kept as they were,
 * the changed part in the run's font, what it lacks in a standard font (`setting`, may be null,
 * says which). READER_STATUS_UNSUPPORTED, nothing changed, when a character is in neither.
 */
enum ReaderStatus reader_edit_set_text(struct ReaderEdit *edit,
                                       uint32_t page,
                                       uint32_t index,
                                       const char *text,
                                       struct ReaderTextSetting *setting,
                                       struct ReaderEditState *state);

/**
 * Replace `query`'s matches (UTF-8, with READER_SEARCH_* `flags`) with `with` (UTF-8), as the
 * desktop's find bar and agents do (reader-export's replace: a paragraph set anew, else the
 * match's run; refused, with its kind, what can't be edited cleanly): every match in the
 * document, or with `page` 0 or more only the match at caret range `start`..`end` of that page
 * (a hit as reader_search gives it). One undo step. `replaced` (may be null) is how many were;
 * the matches refused, up to `capacity` of them, go into `refused` (may be null), and how many
 * there were into `refused_count` (may be null). READER_STATUS_INVALID_ARGUMENT, nothing changed:
 * no match, or more than 2,000.
 */
enum ReaderStatus reader_edit_replace(struct ReaderEdit *edit,
                                      const char *query,
                                      uint32_t flags,
                                      int32_t page,
                                      uint32_t start,
                                      uint32_t end,
                                      const char *with,
                                      uint32_t *replaced,
                                      struct ReaderRefusal *refused,
                                      size_t capacity,
                                      size_t *refused_count,
                                      struct ReaderEditState *state);

/**
 * The images page `page` draws, in drawing order (the topmost last): up to `capacity` copied into
 * `out` (may be null to ask how many); returns how many there are (0 on a failure).
 */
size_t reader_edit_page_images(const struct ReaderEdit *edit,
                               uint32_t page,
                               struct ReaderPageImage *out,
                               size_t capacity);

/**
 * The topmost image page `page` draws under `x`, `y` (page space) in `index`, or -1.
 */
enum ReaderStatus reader_edit_image_at(const struct ReaderEdit *edit,
                                       uint32_t page,
                                       float x,
                                       float y,
                                       int32_t *index);

/**
 * Move or resize image `index` of page `page` to fill `rect` (page space), one undo step.
 */
enum ReaderStatus reader_edit_move_image(struct ReaderEdit *edit,
                                         uint32_t page,
                                         uint32_t index,
                                         struct ReaderRect rect,
                                         struct ReaderEditState *state);

/**
 * Remove image `index` of page `page`, one undo step.
 */
enum ReaderStatus reader_edit_delete_image(struct ReaderEdit *edit,
                                           uint32_t page,
                                           uint32_t index,
                                           struct ReaderEditState *state);

/**
 * Add an image (`len` bytes of a PNG or JPEG file at `data`) to page `page`, filling `rect`
 * (page space; keep the image's aspect, the caller's), one undo step.
 */
enum ReaderStatus reader_edit_add_image(struct ReaderEdit *edit,
                                        uint32_t page,
                                        struct ReaderRect rect,
                                        const uint8_t *data,
                                        size_t len,
                                        struct ReaderEditState *state);

/**
 * Turn pages `pages` (`count` indices) by `degrees` clockwise (a multiple of 90), one undo step.
 */
enum ReaderStatus reader_edit_rotate_pages(struct ReaderEdit *edit,
                                           const uint32_t *pages,
                                           size_t count,
                                           int32_t degrees,
                                           struct ReaderEditState *state);

/**
 * The document's pages as they'll be: `count` indices of its pages now, in their new order (a
 * page left out is removed; one given twice is duplicated), one undo step. reader_edit_page_map
 * then says where each page came from.
 */
enum ReaderStatus reader_edit_set_pages(struct ReaderEdit *edit,
                                        const uint32_t *order,
                                        size_t count,
                                        struct ReaderEditState *state);

/**
 * Stamp `text` on pages `pages` (`count` indices) at `place` (READER_STAMP_*), as the desktop's
 * Stamp does: bold Helvetica in `style`'s colour and opacity, its width the size in points (the
 * desktop's: 36 at opacity 0.6 at an edge, 72 at 0.25 as a watermark), drawn into the pages'
 * content, not an annotation. `{page}` (its number), `{pages}` (the count) and `{file}` (the
 * file's name, opened from a path; else nothing) are filled in on each page. One undo step.
 * READER_STATUS_INVALID_ARGUMENT for a character the standard fonts can't show (they have
 * Western European text only), nothing changed.
 */
enum ReaderStatus reader_edit_add_stamp(struct ReaderEdit *edit,
                                        const uint32_t *pages,
                                        size_t count,
                                        const char *text,
                                        uint32_t place,
                                        const struct ReaderMarkupStyle *style,
                                        struct ReaderEditState *state);

/**
 * A blank page after page `after` (-1: before the first), `width` by `height` points; both 0:
 * the size of page `after` as shown (the first page's for -1), as the desktop's Insert blank page.
 * One undo step; reader_edit_page_map then has -1 for it (new).
 */
enum ReaderStatus reader_edit_insert_blank_page(struct ReaderEdit *edit,
                                                int32_t after,
                                                float width,
                                                float height,
                                                struct ReaderEditState *state);

/**
 * Every page of a PDF file before page `at` (0: before the first; the page count: after the last),
 * as the desktop's Insert pages from a file: `path` (UTF-8), or with `path` null `fd` (open for
 * reading, read whole now; the caller closes its own), with `password` (`password_len` UTF-8
 * bytes; null: none) for one that's encrypted. One undo step; reader_edit_page_map then has -1 for
 * each page it added. The file is kept with the edits as its bytes (a recovery doesn't need it
 * again); an encrypted one turns the journal off, as any encrypted document does.
 * READER_STATUS_PASSWORD_NEEDED or _WRONG for an encrypted file without its password, nothing
 * changed.
 */
enum ReaderStatus reader_edit_insert_file(struct ReaderEdit *edit,
                                          const char *path,
                                          int fd,
                                          const uint8_t *password,
                                          size_t password_len,
                                          uint32_t at,
                                          struct ReaderEditState *state);

/**
 * A new document of pages `pages` (`count` indices, in this order) as edited now: `path`
 * (UTF-8), or with `path` null `fd` (open for writing, emptied first). The session's own document
 * doesn't change.
 */
enum ReaderStatus reader_edit_extract_pages(const struct ReaderEdit *edit,
                                            const uint32_t *pages,
                                            size_t count,
                                            const char *path,
                                            int fd);

/**
 * Page `page`'s form fields as filled now, a record per widget (free them with
 * reader_fields_free).
 */
enum ReaderStatus reader_edit_form_fields(const struct ReaderEdit *edit,
                                          uint32_t page,
                                          struct ReaderFields **fields);

const struct ReaderField *reader_fields_items(const struct ReaderFields *fields, size_t *count);

const struct ReaderFieldOption *reader_fields_options(const struct ReaderFields *fields,
                                                      size_t *count);

/**
 * The bytes the fields' and options' strings are offsets into.
 */
const uint8_t *reader_fields_strings(const struct ReaderFields *fields, size_t *len);

void reader_fields_free(struct ReaderFields *fields);

/**
 * The document's certification (`/Perms /DocMDP`), as the desktop reads it: 0 when it isn't
 * certified, else its level: 1, no changes (filling breaks the certification: say so, as the
 * desktop does, before the first value), 2 filling and signing allowed, 3 annotating too. Filling
 * keeps the certification in the file (an incremental save, appended after it).
 */
uint32_t reader_edit_is_certified(const struct ReaderEdit *edit);

/**
 * How many digital signatures the document has (`EditDoc::signatures`, as the save policy counts
 * them): 0 when it isn't signed. A save appends an update to keep them, so a rewrite (Reduce file
 * size) removes them: the apps say so before it, as the desktop does.
 */
uint32_t reader_edit_signatures(const struct ReaderEdit *edit);

/**
 * Verify the saved document's digital signatures offline and write a JSON array of
 * `SignatureReport` objects (including any eIDAS `qualification`) into `json` (free with
 * `reader_string_free`). When `eutl_dir` is non-null and non-empty, loads a verified local
 * EU Trusted List cache (`eutl-v1.bin` or signed `eu-lotl.xml` bundle) from that directory;
 * never performs network requests.
 */
enum ReaderStatus reader_edit_verify_signatures(const struct ReaderEdit *edit,
                                                const char *eutl_dir,
                                                struct ReaderString **json);

/**
 * The size in points text widget `widget` shows `text` (UTF-8) at, as its appearance sets it: its
 * field's /DA size, else fitted to the box (the core's `forms::text_size`). What to type over the
 * field at, so the text keeps its size as it's committed; 0 when there's no such text widget.
 */
float reader_edit_field_text_size(const struct ReaderEdit *edit, uint64_t widget, const char *text);

/**
 * Fill text field `field` with `text` (UTF-8), or an editable combo box with text of its own.
 */
enum ReaderStatus reader_edit_set_field_text(struct ReaderEdit *edit,
                                             uint64_t field,
                                             const char *text,
                                             struct ReaderEditState *state);

/**
 * Turn the check box or radio button `widget` (ReaderField::widget) on (`on` 1: a radio group's
 * other buttons go off) or off.
 */
enum ReaderStatus reader_edit_set_field_bool(struct ReaderEdit *edit,
                                             uint64_t widget,
                                             uint32_t on,
                                             struct ReaderEditState *state);

/**
 * Choose options `indices` (`count` of them; 0 clears it) of choice field `field`: one for a
 * combo box or a list box, several for a multiple-selection list.
 */
enum ReaderStatus reader_edit_set_field_choice(struct ReaderEdit *edit,
                                               uint64_t field,
                                               const uint32_t *indices,
                                               size_t count,
                                               struct ReaderEditState *state);

/**
 * Place a drawn signature on page `page` in `rect` (as large as fits, its aspect kept):
 * `strokes` strokes, stroke i the next `stroke_lengths[i]` of `points`, in the pad's own
 * coordinates (only their shape counts; pressures aside), drawn at the style's width in its
 * colour (the desktop's Draw).
 */
enum ReaderStatus reader_edit_add_signature_ink(struct ReaderEdit *edit,
                                                uint32_t page,
                                                struct ReaderRect rect,
                                                const struct ReaderInkPoint *points,
                                                const uint32_t *stroke_lengths,
                                                size_t strokes,
                                                const struct ReaderMarkupStyle *style,
                                                struct ReaderEditState *state);

/**
 * Place a typed signature on page `page` in `rect`: `text` (UTF-8) set in the font of
 * `font_len` bytes at `font` (TrueType or OpenType, a script face the app ships; letters it
 * lacks in a font of the device's that has them), as outlines in the style's colour (the
 * desktop's Type).
 */
enum ReaderStatus reader_edit_add_signature_text(struct ReaderEdit *edit,
                                                 uint32_t page,
                                                 struct ReaderRect rect,
                                                 const char *text,
                                                 const uint8_t *font,
                                                 size_t font_len,
                                                 const struct ReaderMarkupStyle *style,
                                                 struct ReaderEditState *state);

/**
 * Place a signature from an image on page `page` in `rect`, its paper taken out (the desktop's
 * Image): with `width` 0, `len` bytes of a PNG or JPEG file; else `width` × `height` RGBA pixels,
 * 8 bits a channel, straight alpha, rows packed (`len` = width × height × 4).
 */
enum ReaderStatus reader_edit_add_signature_image(struct ReaderEdit *edit,
                                                  uint32_t page,
                                                  struct ReaderRect rect,
                                                  const uint8_t *data,
                                                  size_t len,
                                                  uint32_t width,
                                                  uint32_t height,
                                                  struct ReaderEditState *state);

/**
 * The print job of the document as edited, written to `path` (UTF-8): every page, form values
 * drawn and annotations flattened by their Print flag, with no form, actions or JavaScript left in
 * it (reader-ops' print-ready PDF), so whatever spools it can't run a document's scripts or redraw
 * its fields. A scripted document prints this after its Will Print scripts ran; any other prints
 * its own file. READER_STATUS_UNSUPPORTED when the document doesn't allow printing.
 */
enum ReaderStatus reader_edit_print_copy(const struct ReaderEdit *edit, const char *path);

/**
 * What the document's catalog says about scripts (`READER_JS_*` bits): cheap (a few dictionary
 * lookups, no VM, no page scan), and zero for a document without scripts. 0 without a document.
 */
uint32_t reader_document_javascript(const struct ReaderDocument *document);

/**
 * Give the session its document's scripts (`enabled` true), building the VM lazily on the first
 * event, or take them away (`enabled` false: the VM is dropped). A session with scripts that
 * never runs an event pays no VM. Returns READER_STATUS_OK, or a status for a failure.
 */
int reader_js_begin(const struct ReaderEdit *edit, bool enabled);

/**
 * End the session's scripts: a document's `/AA /WC` runs if it has scripts, then the VM and its
 * state are dropped. Null does nothing.
 */
void reader_js_end(struct ReaderEdit *edit);

/**
 * `READER_JS_*` bits for the session now: active, enabled, poisoned, read-only, timers pending.
 * 0 for no session.
 */
uint32_t reader_js_state(const struct ReaderEdit *edit);

/**
 * Run one event (`reader.js_event/1` JSON) with the answers already given (`reader.js_answers/1`
 * JSON, null for none), synchronously, and return `reader.js/1` JSON: `complete` (false: a prompt
 * waits), `pending` (each with `id`, and an alert's icon, title and message or a response's
 * question, default and password), `effects` (goto, open_uri, beep, print, reset_form,
 * submit_form, focus, set_ocg_state, field_error, log, launch; an `open_uri` also carries
 * `display_host` and `leaked_fields`, the form's fields whose values its query or fragment
 * holds), `converged`, `diagnostics`,
 * `dirty_pages`, `timers` (each armed timer's `id` and when it's due, `at` in epoch ms, earliest
 * first: fire it as a `timer` event), and for a keystroke or a commit `accepted`, `text`,
 * `sel_start`, `sel_end`. Kinds besides the page's, the document's and a field's own: `toggle` (a
 * check box or radio group, by `name`), `choose` (a choice's `picked` option indices), `reset`
 * (`fields` back to their defaults, every one but them with `exclude`, all with none) and `timer`
 * (`id`).
 * A complete run's field changes are applied as one undo step before it returns. A paused run
 * changes nothing: answer it, then call again with the same event. The JSON is UTF-8, valid on
 * this thread until its next reader_js_fire; null on failure (reader_last_error).
 */
char *reader_js_fire(struct ReaderEdit *edit, const char *event, const char *answers);

/**
 * Page `page`'s blocks of running text, as reading mode tells them, with `manual`'s splits and
 * joins (may be null with `count` 0) made in turn, each checked as a paragraph's edit is (free them
 * with reader_text_blocks_free). `cancel` may be null.
 */
enum ReaderStatus reader_edit_text_blocks(const struct ReaderEdit *edit,
                                          uint32_t page,
                                          const struct ReaderBlockManual *manual,
                                          size_t count,
                                          const struct ReaderCancel *cancel,
                                          struct ReaderTextBlocks **blocks);

const struct ReaderTextBlock *reader_text_blocks_items(const struct ReaderTextBlocks *blocks,
                                                       size_t *count);

const struct ReaderRect *reader_text_blocks_lines(const struct ReaderTextBlocks *blocks,
                                                  size_t *count);

const uint8_t *reader_text_blocks_strings(const struct ReaderTextBlocks *blocks, size_t *len);

void reader_text_blocks_free(struct ReaderTextBlocks *blocks);

/**
 * Open run `run` of page `page` (a line, reader_edit_text_runs' index) for typing in place as a
 * paragraph is (reader_paragraph_preview, _carets, _draw: drawn on paper throughout), set with
 * reader_edit_set_text; as reader_paragraph_open, what its previews take first done here.
 * READER_STATUS_INVALID_ARGUMENT when it can't be edited (reader_last_error says why).
 */
enum ReaderStatus reader_paragraph_open_run(const struct ReaderEdit *edit,
                                            uint32_t page,
                                            uint32_t run,
                                            float scale,
                                            struct ReaderParagraph **paragraph);

/**
 * Open the paragraph of page `page` whose lines' boxes are `lines` (`count` of them, a block's from
 * reader_edit_text_blocks), its previews' glyphs hinted for a screen at `scale` pixels per point
 * (0: unhinted). The session's document as it is now; free it with reader_paragraph_free. What its
 * previews take first is done here (its glyphs placed and hinted, the layout's work), so the first
 * keys typed are as quick as the rest: call it off the thread that draws.
 * READER_STATUS_INVALID_ARGUMENT when it can't be edited as a paragraph.
 */
enum ReaderStatus reader_paragraph_open(const struct ReaderEdit *edit,
                                        uint32_t page,
                                        const struct ReaderRect *lines,
                                        size_t count,
                                        float scale,
                                        struct ReaderParagraph **paragraph);

/**
 * The paragraph's text as editing starts (UTF-8): up to `capacity` bytes copied into `buf` (may be
 * null to ask); returns its length.
 */
size_t reader_paragraph_text(const struct ReaderParagraph *paragraph,
                             uint8_t *buf,
                             size_t capacity);

/**
 * The paragraph as an edit to `text` (UTF-8) would set it: `info` says what that does, and
 * reader_paragraph_carets and reader_paragraph_draw give its carets and glyphs, until the next
 * preview. READER_STATUS_INVALID_ARGUMENT when it can't be set (reader_last_error says why: a
 * character no font has, which it names).
 */
enum ReaderStatus reader_paragraph_preview(struct ReaderParagraph *paragraph,
                                           const char *text,
                                           struct ReaderParagraphInfo *info);

/**
 * The paragraph as an edit setting `text` (UTF-8) at `fit` of its size would set it (READER_GROW_FIT,
 * `fit` as reader_paragraph_fit gave), as reader_paragraph_preview: what an app keeps drawn while
 * the edit's new page is drawn. READER_STATUS_INVALID_ARGUMENT for a line, or a `fit` out of range.
 */
enum ReaderStatus reader_paragraph_preview_fit(struct ReaderParagraph *paragraph,
                                               const char *text,
                                               float fit,
                                               struct ReaderParagraphInfo *info);

/**
 * The last preview's carets, one at each UTF-16 code unit boundary of its text (its length + 1).
 */
const struct ReaderParagraphCaret *reader_paragraph_carets(const struct ReaderParagraph *paragraph,
                                                           size_t *count);

/**
 * Draw the last preview by the rasteriser the page's tiles use, at `scale` pixels per point, into
 * `pixels` (`width` x `height`, RGBA premultiplied, rows `stride` bytes apart, `capacity` bytes in all,
 * as reader_render's) whose top-left is page point `x, y`: the lines set anew over paper (white unless `flags` includes READER_RENDER_DARK_PAGES),
 * each word in its colour, the text below pushed down in its place; transparent elsewhere (the
 * lines it keeps are the page's own).
 */
enum ReaderStatus reader_paragraph_draw(const struct ReaderParagraph *paragraph,
                                        float scale,
                                        float x,
                                        float y,
                                        uint32_t width,
                                        uint32_t height,
                                        uint8_t *pixels,
                                        size_t stride,
                                        size_t capacity,
                                        uint32_t flags);

/**
 * Draw the last preview as reader_paragraph_draw does, with the page appearance given as
 * READER_PAGE_THEME_* bits: PageTheme::from_bits(theme) is the single source of truth, so
 * READER_RENDER_DARK_PAGES in `flags` is ignored.
 */
enum ReaderStatus reader_paragraph_draw_themed(const struct ReaderParagraph *paragraph,
                                               float scale,
                                               float x,
                                               float y,
                                               uint32_t width,
                                               uint32_t height,
                                               uint8_t *pixels,
                                               size_t stride,
                                               size_t capacity,
                                               uint32_t flags,
                                               uint64_t theme);

/**
 * How much of its size the paragraph needs to be set at to fit `text` (UTF-8) in the room it can
 * make below it (half a point smaller at a time, a tenth at most), into `fit`, and the type's size so
 * (page points) into `size`: 1 where it fits as it is; 0 where a tenth isn't enough.
 */
enum ReaderStatus reader_paragraph_fit(struct ReaderParagraph *paragraph,
                                       const char *text,
                                       float *fit,
                                       float *size);

void reader_paragraph_free(struct ReaderParagraph *paragraph);

/**
 * Set the paragraph of page `page` whose lines' boxes are `lines` to `text` (UTF-8), one undo step,
 * as reader_paragraph_preview drew it. Where it grows past the room it can make below it,
 * `grow` says what it does: READER_GROW_PUSH refuses (READER_STATUS_INVALID_ARGUMENT), _OVERLAP
 * sets it over what's below (never off the page), _FIT sets it at `fit` of its size (as
 * reader_paragraph_fit gave). `close_up` (may be null) says whether it offers to close up the
 * space it left (reader_edit_close_up).
 */
enum ReaderStatus reader_edit_set_paragraph(struct ReaderEdit *edit,
                                            uint32_t page,
                                            const struct ReaderRect *lines,
                                            size_t count,
                                            const char *text,
                                            uint32_t grow,
                                            float fit,
                                            struct ReaderCloseUp *close_up,
                                            struct ReaderEditState *state);

/**
 * Close up the space the last reader_edit_set_paragraph left, as it offered, one undo step: the
 * text below pulled up by exactly that much. READER_STATUS_INVALID_ARGUMENT when it offered
 * none, or the document has changed since.
 */
enum ReaderStatus reader_edit_close_up(struct ReaderEdit *edit, struct ReaderEditState *state);

/**
 * Open the library in `dir` (UTF-8: a folder of the app's own; made when a stamp is first
 * kept). Free it with reader_stamps_free.
 */
enum ReaderStatus reader_stamps_open(const char *dir, struct ReaderStamps **stamps);

void reader_stamps_free(struct ReaderStamps *stamps);

/**
 * How many stamps the library has.
 */
size_t reader_stamps_count(const struct ReaderStamps *stamps);

/**
 * Stamp `index`'s id (what reader_stamps_render and reader_edit_place_stamp take), UTF-8 into
 * `buf` up to `capacity` bytes; its whole length (0: no such stamp).
 */
size_t reader_stamps_id(const struct ReaderStamps *stamps,
                        size_t index,
                        uint8_t *buf,
                        size_t capacity);

/**
 * Stamp `index`'s label (what the person called it), as reader_stamps_id.
 */
size_t reader_stamps_label(const struct ReaderStamps *stamps,
                           size_t index,
                           uint8_t *buf,
                           size_t capacity);

/**
 * Stamp `index`'s kind: READER_STAMP_WORDS or IMAGE (0: no such stamp).
 */
uint32_t reader_stamps_kind(const struct ReaderStamps *stamps, size_t index);

/**
 * The name standard stamps carry (Settings), as reader_stamps_id.
 */
size_t reader_stamps_name(const struct ReaderStamps *stamps, uint8_t *buf, size_t capacity);

enum ReaderStatus reader_stamps_set_name(const struct ReaderStamps *stamps, const char *name);

/**
 * Keep a stamp of words: `text` (UTF-8; `{date}`, `{name}`, `{page}` and `{pages}` filled in
 * when placed, lines after the first smaller), `color` RGB 0..1, `border` READER_STAMP_BORDER_*,
 * called `label` (may be null: its first words). It goes last.
 */
enum ReaderStatus reader_stamps_add_words(const struct ReaderStamps *stamps,
                                          const char *label,
                                          const char *text,
                                          const float *color,
                                          uint32_t border);

/**
 * Keep an image stamp from `len` bytes at `data`: a PNG, a JPEG or a PDF (its first page);
 * `paper_out` takes the paper out (a photo or scan of a seal), else its own transparency is kept;
 * drawn at `opacity` (0.05..1); called `label`. It goes last.
 */
enum ReaderStatus reader_stamps_add_image(const struct ReaderStamps *stamps,
                                          const char *label,
                                          const uint8_t *data,
                                          size_t len,
                                          bool paper_out,
                                          float opacity);

/**
 * Forget library stamp `id` (UTF-8).
 */
enum ReaderStatus reader_stamps_remove(const struct ReaderStamps *stamps, const char *id);

/**
 * Write the library's stamps into one file at `path` (UTF-8), to import on another device.
 */
enum ReaderStatus reader_stamps_export(const struct ReaderStamps *stamps, const char *path);

/**
 * Add the stamps in an exported file at `path` (those already here skipped); `added` (may be
 * null) gets how many.
 */
enum ReaderStatus reader_stamps_import(const struct ReaderStamps *stamps,
                                       const char *path,
                                       uint32_t *added);

/**
 * Stamp `key` with its fields filled in, drawn `height` pixels tall into `pixels` (RGBA,
 * premultiplied, transparent around it; rows `stride` bytes apart, `capacity` bytes in all, at
 * most `max_width` pixels wide: scaled down to fit). `width` and `out_height` get its size.
 * `pixels` null: just the size.
 */
enum ReaderStatus reader_stamps_render(const struct ReaderStamps *stamps,
                                       const char *key,
                                       const struct ReaderStampFill *fill,
                                       uint32_t height,
                                       uint32_t max_width,
                                       uint8_t *pixels,
                                       size_t stride,
                                       size_t capacity,
                                       uint32_t *width,
                                       uint32_t *out_height);

/**
 * Place stamp `key` on page `page`, centred on `x, y` (page space), `width` points wide
 * before it's turned `angle` degrees clockwise, its fields filled in from `fill` (its page and
 * the page count from where it goes); its author the fill's name. One undo step; the annotation
 * is reader_edit_last_added's.
 */
enum ReaderStatus reader_edit_place_stamp(struct ReaderEdit *edit,
                                          const struct ReaderStamps *stamps,
                                          const char *key,
                                          const struct ReaderStampFill *fill,
                                          uint32_t page,
                                          float x,
                                          float y,
                                          float width,
                                          float angle,
                                          struct ReaderEditState *state);

/**
 * Turn stamp `id` of page `page` (READER_ANNOT_TURNABLE) to `angle` degrees clockwise, about
 * its centre, its size kept. One undo step.
 */
enum ReaderStatus reader_edit_turn_stamp(struct ReaderEdit *edit,
                                         uint32_t page,
                                         uint64_t id,
                                         float angle,
                                         struct ReaderEditState *state);

/**
 * What stamp `id` of page `page` is now, into `info`: false when it isn't a stamp placed here.
 */
bool reader_edit_stamp_info(const struct ReaderEdit *edit,
                            uint32_t page,
                            uint64_t id,
                            struct ReaderStampInfo *info);

/**
 * Draw stamp `id` of page `page` at `opacity` (0.05 to 1). One undo step.
 */
enum ReaderStatus reader_edit_stamp_opacity(struct ReaderEdit *edit,
                                            uint32_t page,
                                            uint64_t id,
                                            float opacity,
                                            struct ReaderEditState *state);

/**
 * Keep stamp `id` of page `page` in the library (Save to my stamps; reader_edit_stamp_info's
 * `keepable`), called `label` (may be null: its first words). It goes last.
 */
enum ReaderStatus reader_stamps_add_placed(const struct ReaderStamps *stamps,
                                           const struct ReaderEdit *edit,
                                           uint32_t page,
                                           uint64_t id,
                                           const char *label);

/**
 * Prepare a form submit (`reader.edit_submit/1`): `url`, `fields_json` (see
 * [`parse_fields`]), ISO 32000-1 Table 237 `flags`, and whether a person's click asked for it.
 * Returns `{"decision":"refused","reason":"auto"|"http"|"private"|"scheme","host":"…"}` or
 * `{"decision":"confirm","host":"…","url":"…","display_url":"…","format":"html"|"fdf"|"xfdf"|"pdf",
 * "whole_document":bool,"fields":[{"name":"…","value":"…"}]}`. The document is read only: no
 * undo step, journal write or clean-state change. Null on failure (reader_last_error).
 */
char *reader_edit_submit_prepare(const struct ReaderEdit *edit,
                                 const char *url,
                                 const char *fields_json,
                                 uint32_t flags,
                                 bool user_initiated);

/**
 * Prepare and send a form submit, re-checking the destination (and every redirect) inside the
 * core; the response body is ignored. Returns `{"outcome":"sent"|"http_error"|"unencrypted"|
 * "private"|"network"|"browser_blocked","host":"…","status":200}` (`status` only for the first
 * two). Called on a background thread by the apps; never touches save, dirty or journal state.
 * Null on failure (reader_last_error).
 */
char *reader_edit_submit_send(const struct ReaderEdit *edit,
                              const char *url,
                              const char *fields_json,
                              uint32_t flags);

/**
 * `text` (UTF-8; null: none) set in a text box at `rect` (page points; its width the width it
 * wraps at, its top-left where it starts), `size` points high, as the saved file will draw it
 * (`reader_edit_add_text_box`, `reader_edit_set_text_box`): its lines, carets and extent.
 * READER_STATUS_UNSUPPORTED when a character has no font.
 */
enum ReaderStatus reader_text_box_layout(const char *text,
                                         struct ReaderRect rect,
                                         float size,
                                         struct ReaderTextBox **layout);

/**
 * The box's lines, top to bottom (as many as `count`; empty text has one).
 */
const struct ReaderTextBoxLine *reader_text_box_lines(const struct ReaderTextBox *layout,
                                                      size_t *count);

/**
 * The carets the lines' `carets_offset` are into.
 */
const float *reader_text_box_carets(const struct ReaderTextBox *layout, size_t *count);

/**
 * How wide its widest line and how tall its lines are, its padding included (points): the box
 * that just holds the text, from the rectangle's top-left.
 */
void reader_text_box_extent(const struct ReaderTextBox *layout, float *width, float *height);

/**
 * Draw the box's glyphs in `color` (RGB, 0 to 1) by the rasteriser the page's tiles use, at
 * `scale` pixels per point, into `pixels` (`width` x `height`, RGBA premultiplied, rows `stride`
 * bytes apart, `capacity` bytes in all, as reader_render's) whose top-left is page point `x, y`:
 * transparent where there's no glyph.
 */
enum ReaderStatus reader_text_box_draw(const struct ReaderTextBox *layout,
                                       const float *color,
                                       float scale,
                                       float x,
                                       float y,
                                       uint32_t width,
                                       uint32_t height,
                                       uint8_t *pixels,
                                       size_t stride,
                                       size_t capacity);

void reader_text_box_free(struct ReaderTextBox *layout);

/**
 * Where annotation `id` of page `page` is in its `/Annots` (as reader_document_annots lists it on
 * reader_edit_document), into `index`: what reader_render_hiding leaves out.
 */
enum ReaderStatus reader_edit_annot_place(const struct ReaderEdit *edit,
                                          uint32_t page,
                                          uint64_t id,
                                          uint32_t *index);

/**
 * Set text box `id` of page `page`: its `text` (UTF-8, not empty), its rectangle `rect` (as
 * reader_edit_add_text_box's) and the style's colour and width as its size; one step to undo.
 * What a box typed in place keeps.
 */
enum ReaderStatus reader_edit_set_text_box(struct ReaderEdit *edit,
                                           uint32_t page,
                                           uint64_t id,
                                           struct ReaderRect rect,
                                           const char *text,
                                           const struct ReaderMarkupStyle *style,
                                           struct ReaderEditState *state);

/**
 * Whether the document declares layers the panel can show (0 for null): cheap, nothing built.
 */
bool reader_document_has_layers(const struct ReaderDocument *document);

/**
 * The layer state's generation (0 for null): tile keys carry it, so a change makes them stale.
 */
uint64_t reader_document_layer_generation(const struct ReaderDocument *document);

/**
 * The document's layers for the panel (free it with reader_layers_free), with the state in
 * `out_state` (may be null). A document without layers gives an empty list, not null: rows are
 * read with reader_layers_items and their names with reader_layers_strings.
 */
struct ReaderLayerList *reader_layers_open(const struct ReaderDocument *document,
                                           struct ReaderLayerState *out_state);

/**
 * Copy up to `capacity` rows into `out`; the list's row count is returned, so a caller can ask
 * again with room enough (a null `out` only counts).
 */
size_t reader_layers_items(const struct ReaderLayerList *list,
                           struct ReaderLayerRow *out,
                           size_t capacity);

/**
 * Copy up to `capacity` bytes of the names into `out`; the buffer's length in bytes is returned,
 * so a caller can ask again with room enough (a null `out` only counts).
 */
size_t reader_layers_strings(const struct ReaderLayerList *list, uint8_t *out, size_t capacity);

/**
 * Free a list (null does nothing).
 */
void reader_layers_free(struct ReaderLayerList *list);

/**
 * Turn layer `layer_id` on or off from the panel: a READER_LAYER_TOGGLE value, and the new
 * generation in `out_generation` (may be null). A `/Locked` group doesn't move (an action can
 * still change it).
 */
uint32_t reader_layer_set_visible(const struct ReaderDocument *document,
                                  uint64_t layer_id,
                                  bool visible,
                                  uint64_t *out_generation);

/**
 * Back to the document's default configuration: whether it moved, and the new generation in
 * `out_generation` (may be null).
 */
bool reader_layers_reset(const struct ReaderDocument *document, uint64_t *out_generation);

/**
 * Run a `SetOCGState` action written as JSON: `{"ops":[{"op":"on"|"off"|"toggle","ids":[u64,…]}],
 * "preserve_rb":true}`, or the script shape `{"changes":[{"on":["Layer A"]},…],"preserve_rb":true}`
 * (names resolved by id, object number or exact name). The action is the document's own
 * instruction, so a `/Locked` group moves (ISO 32000-2 12.6.4.13). Writes the new generation into
 * `out_generation` (may be null) and returns whether a layer's visibility changed; malformed JSON
 * changes nothing.
 */
bool reader_layers_apply_ocg_state(const struct ReaderDocument *document,
                                   const char *json,
                                   uint64_t *out_generation);

/**
 * Compute the shared `READER_TAB_AUDIO_*` indicator state from a native player's playing and
 * muted flags (matching `reader_core::media::TabAudio::from_playback`).
 */
uint8_t reader_tab_audio_state(bool playing, bool muted);

/**
 * Whether the document contains any playable audio or video (Sound, Movie, Screen or RichMedia
 * annotations, or sound/rendition actions). Computed once at open; O(1).
 */
bool reader_document_has_media(const struct ReaderDocument *document);

/**
 * Whether `page` has media, as a bitmask (bit 1 `READER_MEDIA_SOUND`, ... bit 5 `_3D`; 0: none),
 * in `out_flags`. The scroll path's question: it reuses the page's media list, read once and kept
 * (a page without media included, as nothing), and allocates no records or strings.
 */
enum ReaderStatus reader_page_media_flags(const struct ReaderDocument *document,
                                          uint32_t page,
                                          uint32_t *out_flags);

/**
 * Page `page`'s media (Sound, Movie, Screen, RichMedia and 3D annotations), in `/Annots` order, as
 * a list handle for `reader_media_items`, `reader_media_strings` and `reader_media_list_free`.
 * Reads dictionaries only: no clip is decoded. A page with none is `READER_STATUS_OK` with an
 * empty list.
 */
enum ReaderStatus reader_page_media(const struct ReaderDocument *document,
                                    uint32_t page,
                                    struct ReaderMediaList **out_list);

/**
 * The list's `ReaderMedia` records (72 bytes each), valid until the list is freed.
 */
const struct ReaderMedia *reader_media_items(const struct ReaderMediaList *list, size_t *count);

/**
 * The UTF-8 bytes the records' offsets are into, valid until the list is freed.
 */
const uint8_t *reader_media_strings(const struct ReaderMediaList *list, size_t *len);

void reader_media_list_free(struct ReaderMediaList *list);

/**
 * Open the media at `index` (the record's `/Annots` place, or its position in the page's media)
 * of page `page` as a random-access stream: a window into the PDF for an unfiltered clip, a
 * bounded in-RAM decode, or a private spill file when `/P /TF` and the document's rights allow it.
 * Gives the stream, its exact length and its READER_MEDIA_STREAM_* flags. Off the main thread;
 * `cancel` may be null (checked before and after the decode).
 */
enum ReaderStatus reader_media_stream_open(const struct ReaderDocument *document,
                                           uint32_t page,
                                           uint32_t index,
                                           const struct ReaderCancel *cancel,
                                           struct ReaderMediaStream **out_stream,
                                           uint64_t *out_byte_len,
                                           uint32_t *out_flags);

/**
 * The stream's MIME type, as sniffed from its bytes (`"video/mp4"`, `"audio/wav"` ...), UTF-8,
 * valid until the stream is freed.
 */
const uint8_t *reader_media_stream_mime(const struct ReaderMediaStream *stream, size_t *out_len);

/**
 * The stream's extension, as sniffed from its bytes (`"mp4"`, `"wav"` ...; no dot), UTF-8, valid
 * until the stream is freed.
 */
const uint8_t *reader_media_stream_ext(const struct ReaderMediaStream *stream, size_t *out_len);

/**
 * Copy at most `len` bytes from `offset` of the stream into `dst`, giving how many were read (0 at
 * or past the end). Reads the stream's own backing: no buffer of the whole clip is made.
 */
enum ReaderStatus reader_media_stream_read_at(const struct ReaderMediaStream *stream,
                                              uint64_t offset,
                                              uint8_t *dst,
                                              size_t len,
                                              size_t *out_read);

void reader_media_stream_free(struct ReaderMediaStream *stream);

/**
 * Write the whole clip at `index` of page `page` into `fd`, a descriptor open for writing (one
 * to share, which the caller closes: the descriptor is duplicated here, as `reader_export`
 * does), giving the bytes written. The core decodes once and streams to the file: a 100 MB movie
 * never enters the app's heap. Off the main thread; `cancel` may be null.
 */
enum ReaderStatus reader_media_write_fd(const struct ReaderDocument *document,
                                        uint32_t page,
                                        uint32_t index,
                                        int fd,
                                        const struct ReaderCancel *cancel,
                                        uint64_t *out_written);

/**
 * `sizeof(ReaderMedia)` in bytes (72): the app checks it once, so a record's offsets can't drift
 * silently between the core, Kotlin and Swift.
 */
uint32_t reader_media_record_size(void);

/**
 * Page `page`'s 3D annotations, in `/Annots` order. Count-then-fill, as
 * `reader_document_annots`: `out_list` null (or 0 capacity) gives the count; a short array is
 * filled up to `capacity`; the total is returned. Dictionaries only: no stream is decoded, and a
 * page with no 3D allocates nothing.
 */
size_t reader_page_models_3d(const struct ReaderDocument *document,
                             uint32_t page,
                             struct ReaderPageModel3D *out_list,
                             size_t capacity);

/**
 * Decode the 3D annotation at place `annot_index` of page `page` (as `reader_page_models_3d`
 * lists it) into a scene, opening on the annotation's resolved default view. Off the main thread;
 * `cancel` may be null. A model past its budget is READER_STATUS_LIMIT; malformed bytes
 * READER_STATUS_INVALID_PDF; a feature this decoder leaves out READER_STATUS_UNSUPPORTED.
 */
enum ReaderStatus reader_3d_open(const struct ReaderDocument *document,
                                 uint32_t page,
                                 uint32_t annot_index,
                                 const struct ReaderCancel *cancel,
                                 struct Reader3DScene **out_scene);

/**
 * Free a scene (null does nothing). Every pointer it handed out is invalid afterwards, and any
 * GPU buffer that aliases its arena must be destroyed first: call this after the last command
 * buffer that read it has completed. The document may already be closed.
 */
void reader_3d_free(struct Reader3DScene *scene);

/**
 * Scenes currently alive in this process: 0 when every scene opened has been freed (a leak
 * guard for tests and the apps).
 */
size_t reader_3d_live_scenes(void);

/**
 * The scene's vertices (36-byte READER_3D_VERTEX records), valid until `reader_3d_free`. The
 * pointer is the decoded arena itself: no copy is made here.
 */
const struct Reader3DVertex *reader_3d_vertices(const struct Reader3DScene *scene, size_t *count);

/**
 * Triangle indices.
 */
const uint32_t *reader_3d_indices(const struct Reader3DScene *scene, size_t *count);

/**
 * Deduplicated triangle edges (wireframe): two indices per edge. Built on the first call, then
 * kept; may take a pass over every triangle for a large model.
 */
const uint32_t *reader_3d_edges(const struct Reader3DScene *scene, size_t *count);

/**
 * Boundary and crease edges (dihedral at least 30 degrees): two indices per edge, built with the
 * edges.
 */
const uint32_t *reader_3d_creases(const struct Reader3DScene *scene, size_t *count);

/**
 * Line indices.
 */
const uint32_t *reader_3d_lines(const struct Reader3DScene *scene, size_t *count);

/**
 * Point indices.
 */
const uint32_t *reader_3d_points(const struct Reader3DScene *scene, size_t *count);

/**
 * Draw batches (24-byte READER_3D_DRAW records).
 */
const struct Reader3DDraw *reader_3d_draws(const struct Reader3DScene *scene, size_t *count);

/**
 * Materials (76-byte READER_3D_MATERIAL records).
 */
const struct Reader3DMaterial *reader_3d_materials(const struct Reader3DScene *scene,
                                                   size_t *count);

/**
 * Nodes (124-byte READER_3D_NODE records).
 */
const struct Reader3DNode *reader_3d_nodes(const struct Reader3DScene *scene, size_t *count);

/**
 * Views (16-byte READER_3D_VIEW records).
 */
const struct Reader3DView *reader_3d_views(const struct Reader3DScene *scene, size_t *count);

/**
 * Textures (24-byte READER_3D_TEXTURE records).
 */
const struct Reader3DTexture *reader_3d_textures(const struct Reader3DScene *scene, size_t *count);

/**
 * The UTF-8 bytes every record's name offset is into, valid until `reader_3d_free`.
 */
const uint8_t *reader_3d_strings(const struct Reader3DScene *scene, size_t *len);

/**
 * Decode texture `index` to straight RGBA8, once, giving its width, height and total byte count
 * in `out_w`, `out_h` and `out_needed`. With `out_rgba` null (or `capacity` 0) it only reports
 * the size; otherwise at least `needed` bytes must be writable there. The decoded pixels are
 * kept for the scene's life (a GL context loss re-uploads without re-decoding).
 */
enum ReaderStatus reader_3d_texture_decode(const struct Reader3DScene *scene,
                                           uint32_t tex_index,
                                           uint32_t *out_w,
                                           uint32_t *out_h,
                                           uint8_t *out_rgba,
                                           size_t capacity,
                                           size_t *out_needed);

/**
 * Set the viewport size in pixels (the camera's aspect and pan scale).
 */
enum ReaderStatus reader_3d_resize(struct Reader3DScene *scene, uint32_t width, uint32_t height);

/**
 * Orbit by yaw and pitch in degrees (a drag's full height is about 180).
 */
enum ReaderStatus reader_3d_orbit(struct Reader3DScene *scene, float dyaw_deg, float dpitch_deg);

/**
 * Pan by pixels at the pivot's depth.
 */
enum ReaderStatus reader_3d_pan(struct Reader3DScene *scene, float dx_px, float dy_px);

/**
 * Dolly by a multiplicative factor (greater than 1 moves closer).
 */
enum ReaderStatus reader_3d_zoom(struct Reader3DScene *scene, float factor);

/**
 * Restore the default view, authored node state, solid rendering and no cross-section.
 */
enum ReaderStatus reader_3d_reset(struct Reader3DScene *scene);

/**
 * Apply a view: `kind` READER_3D_VIEW_*; `index` for INDEX; `name`/`name_len` UTF-8 for NAME
 * (null with 0 for none). An index past `/VA` or a name that resolves to nothing is
 * READER_STATUS_INVALID_ARGUMENT; FIRST/LAST/NEXT/PREV with no views is a no-op.
 */
enum ReaderStatus reader_3d_set_view(struct Reader3DScene *scene,
                                     uint32_t kind,
                                     uint32_t index,
                                     const uint8_t *name,
                                     size_t name_len);

/**
 * Replace the render mode (READER_3D_MODE_*).
 */
enum ReaderStatus reader_3d_set_render_mode(struct Reader3DScene *scene, uint32_t mode);

/**
 * Replace the lighting scheme (READER_3D_LIGHT_*); ARTWORK uses the payload's own lights.
 */
enum ReaderStatus reader_3d_set_lighting(struct Reader3DScene *scene, uint32_t scheme);

/**
 * Show or hide a node (`visible` 0 hides); its children inherit it.
 */
enum ReaderStatus reader_3d_set_node_visible(struct Reader3DScene *scene,
                                             uint32_t node_index,
                                             uint32_t visible);

/**
 * Set one cross-section plane perpendicular to `axis` (READER_3D_AXIS_X/Y/Z; any negative value
 * turns cross-sections off) at `position_0_1` along the scene's bounds. The side past the plane
 * is removed, so 0 keeps almost nothing and 1 the whole model. This version has no section caps
 * (the cut is hollow).
 */
enum ReaderStatus reader_3d_set_cross_section(struct Reader3DScene *scene,
                                              int32_t axis,
                                              float position_0_1);

/**
 * The frame's camera, lights, background and clip planes (a 384-byte READER_3D_CAMERA record).
 */
enum ReaderStatus reader_3d_camera(const struct Reader3DScene *scene,
                                   struct Reader3DCamera *out_cam);

/**
 * The effective visibility of every node, as `ceil(nodes / 32)` `u32` words (bit `i % 32` of
 * word `i / 32` is node `i`; 1 shown, also when every ancestor is). A short `out_vis_flags` is
 * filled up to `len` words; the required word count is returned either way.
 */
size_t reader_3d_node_visibility(const struct Reader3DScene *scene,
                                 uint32_t *out_vis_flags,
                                 size_t len);

/**
 * Rasterise the current frame in software into `pixels` (rows `stride` bytes apart, `capacity`
 * bytes in all), as the poster fallback and GPU-off path: RGBA8 by default, or
 * READER_RENDER_RGBX / READER_RENDER_BGRX (opaque, background-filled). Off the main thread;
 * `cancel` may be null; `out_stats` may be null.
 */
enum ReaderStatus reader_3d_render_software(const struct Reader3DScene *scene,
                                            uint32_t width,
                                            uint32_t height,
                                            uint32_t flags,
                                            uint8_t *pixels,
                                            size_t stride,
                                            size_t capacity,
                                            const struct ReaderCancel *cancel,
                                            struct Reader3DRenderStats *out_stats);

/**
 * Page `page`'s `/Trans` and `/Dur` into `out_presentation`. A page without either leaves the
 * record empty; a page past the end is READER_STATUS_PAGE_OUT_OF_RANGE.
 */
enum ReaderStatus reader_page_presentation(const struct ReaderDocument *document,
                                           uint32_t page,
                                           struct ReaderPagePresentation *out_presentation);

/**
 * Resolve a `/GoToR` destination against this (target) document: `dest_name` (null: none) is a
 * named destination in it, else page `page` (0-based) and `top` (NaN: the page's top) are used.
 * `out_page` (0-based) and `out_top` (NaN when the destination names none) say where to land;
 * READER_STATUS_INVALID_ARGUMENT when the destination names no page it has.
 */
enum ReaderStatus reader_resolve_remote_dest(const struct ReaderDocument *document,
                                             int32_t page,
                                             float top,
                                             const char *dest_name,
                                             uint32_t *out_page,
                                             float *out_top);

/**
 * A transition plan from a page's `spec` (its style), as `reduced_motion` (0 through `spec`)
 * plays it, for the pair `from_page` to `to_page` (the mask's seed), on a `stage_w` x `stage_h`
 * stage with the pages at `old_rect` and `new_rect` (stage space, points from the top-left).
 * Free it with reader_transition_plan_free.
 */
enum ReaderStatus reader_transition_plan_new(const struct ReaderPagePresentation *spec,
                                             uint32_t reduced_motion,
                                             uint32_t from_page,
                                             uint32_t to_page,
                                             float stage_w,
                                             float stage_h,
                                             struct ReaderRect old_rect,
                                             struct ReaderRect new_rect,
                                             struct ReaderTransitionPlan **plan_out);

/**
 * How long the transition runs, milliseconds (0 for a cut).
 */
uint64_t reader_transition_plan_duration_ms(const struct ReaderTransitionPlan *plan);

/**
 * Whether the plan has a reveal mask (Dissolve, Glitter, the 315° Wipe): paint it with
 * reader_transition_plan_apply_mask_delta, or upload the mask to a shader.
 */
uint32_t reader_transition_plan_has_mask(const struct ReaderTransitionPlan *plan);

/**
 * The frame at progress `t` (0..=1; NaN is 0) into `out`.
 */
enum ReaderStatus reader_transition_plan_sample(const struct ReaderTransitionPlan *plan,
                                                float t,
                                                struct ReaderTransitionFrame *frame_out);

/**
 * Copy the cells a mask reveals in `(prev_t, next_t]` from `new_rgba` into `dst_rgba` (both
 * `width` x `height` RGBA8, `byte_len` bytes). A CPU fallback paints a dissolve at 120 fps with
 * no per-frame allocation: the cost is the cells that changed, not the page. A plan without a
 * mask changes nothing and says READER_STATUS_INVALID_ARGUMENT.
 */
enum ReaderStatus reader_transition_plan_apply_mask_delta(const struct ReaderTransitionPlan *plan,
                                                          uint8_t *dst_rgba,
                                                          const uint8_t *new_rgba,
                                                          size_t byte_len,
                                                          uint32_t width,
                                                          uint32_t height,
                                                          float prev_t,
                                                          float next_t);

void reader_transition_plan_free(struct ReaderTransitionPlan *plan);

/**
 * Open the scan whose draft is the folder `dir` (UTF-8), made if it isn't there, its pages read
 * back from it if it is (a scan resumed after a crash or a close). Close it with
 * reader_scan_close (the draft stays) or reader_scan_discard (it goes).
 */
enum ReaderStatus reader_scan_open(const char *dir, struct ReaderScan **scan);

/**
 * Close the scan; its draft stays on the disk.
 */
void reader_scan_close(struct ReaderScan *scan);

/**
 * Close the scan and delete its draft folder (the pages are in a document now, or thrown away).
 */
enum ReaderStatus reader_scan_discard(struct ReaderScan *scan);

uint32_t reader_scan_page_count(const struct ReaderScan *scan);

/**
 * Page `page` of the scan.
 */
enum ReaderStatus reader_scan_page(const struct ReaderScan *scan,
                                   uint32_t page,
                                   struct ReaderScanPageInfo *info);

/**
 * Add a photo: `len` bytes of the camera's JPEG at `jpeg`, kept as they are, with the page's
 * `corners` in it (8 floats; null: the whole photo), which are also what the detector found, and
 * `exif` the degrees it's turned from upright. Appended (`replace` -1), or in place of page
 * `replace` (a retake: its mode kept, its turns and words not). Synced to the draft, with the
 * manifest, before this returns; the page's index in `page` (may be null). A new page is Auto,
 * not turned.
 */
enum ReaderStatus reader_scan_add(struct ReaderScan *scan,
                                  const uint8_t *jpeg,
                                  size_t len,
                                  const float *corners,
                                  uint32_t exif,
                                  int32_t replace,
                                  uint32_t *page);

/**
 * The path (UTF-8) of page `page`'s photo in the draft, the camera's JPEG as it came (free it
 * with reader_string_free): for the corner editor, which shows the whole photo. Valid while the
 * page keeps that photo (a retake or a delete removes it).
 */
enum ReaderStatus reader_scan_photo_path(const struct ReaderScan *scan,
                                         uint32_t page,
                                         struct ReaderString **path);

/**
 * Change page `page`: its `corners` (8 floats; null: the whole photo), colour `mode`
 * (READER_SCAN_*) and `turn` (quarter turns, clockwise). Saved in the draft. New corners clear
 * its words; a turn turns them with the page (nothing is made or recognised again).
 */
enum ReaderStatus reader_scan_set(struct ReaderScan *scan,
                                  uint32_t page,
                                  const float *corners,
                                  uint32_t mode,
                                  uint32_t turn);

/**
 * Move page `from` to index `to` (the others shift). Saved in the draft.
 */
enum ReaderStatus reader_scan_move(struct ReaderScan *scan, uint32_t from, uint32_t to);

/**
 * Delete page `page` (its photo goes from the draft).
 */
enum ReaderStatus reader_scan_delete(struct ReaderScan *scan, uint32_t page);

/**
 * Where the pages go, the app's own: a JSON object (UTF-8, at most 4 KB; null: none), kept in
 * the draft's manifest as its `target`.
 */
enum ReaderStatus reader_scan_set_target(struct ReaderScan *scan, const char *json);

/**
 * The target set, or null when there's none (free it with reader_string_free).
 */
enum ReaderStatus reader_scan_target(const struct ReaderScan *scan, struct ReaderString **target);

/**
 * Make page `page` as it will go into the document: cut along its corners and flattened,
 * turned, straightened, upright found, encoded in each mode (Auto's result is Text's or
 * Colour's for most pages, so it's rarely three encodes), its sizes and page size in `info` (may
 * be null). Kept in memory until the page changes. A 12 MP photo is a few hundred milliseconds
 * on a phone; `cancel` may be null.
 */
enum ReaderStatus reader_scan_process(const struct ReaderScan *scan,
                                      uint32_t page,
                                      const struct ReaderCancel *cancel,
                                      struct ReaderScanPageInfo *info);

/**
 * Draw page `page` as it will be (processed first if it isn't), upright, scaled to fit
 * `max_width` × `max_height`, into `pixels` as reader_render's (`flags` READER_RENDER_RGBX or
 * BGRX, or 0), its size in `width` and `height`.
 */
enum ReaderStatus reader_scan_preview(const struct ReaderScan *scan,
                                      uint32_t page,
                                      uint32_t max_width,
                                      uint32_t max_height,
                                      uint8_t *pixels,
                                      size_t stride,
                                      size_t capacity,
                                      uint32_t flags,
                                      uint32_t *width,
                                      uint32_t *height);

/**
 * Page `page`'s recognised words (iOS: Apple Vision's on the preview), replacing any it had;
 * kept in the draft, and laid over the page as invisible text when it goes into a document.
 */
enum ReaderStatus reader_scan_set_words(struct ReaderScan *scan,
                                        uint32_t page,
                                        const struct ReaderScanWord *words,
                                        size_t count);

/**
 * Recognise page `page`'s words with PP-OCR (the models reader_ocr_set_models found), as
 * reader_scan_set_words keeps them. `languages`: BCP 47 tags, comma-separated (null: the
 * models' default). READER_STATUS_UNSUPPORTED on iOS (Vision is the app's) or before the models
 * are set. Seconds a page on a phone: off the main thread, `cancel` may be null.
 */
enum ReaderStatus reader_scan_recognize(struct ReaderScan *scan,
                                        uint32_t page,
                                        const char *languages,
                                        const struct ReaderCancel *cancel);

/**
 * The scan as a new document: `path` (UTF-8), or with `path` null `fd` (open for writing,
 * emptied first); every page processed, in order, with its text layer. A path's file is written
 * beside it, synced and renamed into place, so it's whole or not there; discard the draft only
 * once this returns READER_STATUS_OK.
 */
enum ReaderStatus reader_scan_write_pdf(const struct ReaderScan *scan,
                                        const char *path,
                                        int32_t fd,
                                        const struct ReaderCancel *cancel);

/**
 * Put the scan's pages into the edit session's document at index `at` (0: before the first page;
 * after page N is N + 1), each processed in its mode with its text layer, as one undo step (one
 * reader_edit_undo takes them all out). Keep the draft until the document is saved
 * (reader_edit_save): until then it's what has the pages for certain (the session's journal has
 * them too when ReaderEditState.journaled is 1); discard it after.
 */
enum ReaderStatus reader_edit_insert_scan(struct ReaderEdit *edit,
                                          const struct ReaderScan *scan,
                                          uint32_t at,
                                          struct ReaderEditState *state);

/**
 * Attach the live detector's recent buffered preview frames (up to 4) to page `page` so
 * `reader_scan_process` can automatically run glare or low-light burst merging when needed.
 */
enum ReaderStatus reader_scan_attach_burst(struct ReaderScan *scan,
                                           uint32_t page,
                                           const struct ReaderDetector *detector);

/**
 * Non-destructive thumb-over-text hint for page `page` (`*detected = 1` if a finger/thumb
 * touches printed text; `0` otherwise). Call after `reader_scan_process`.
 */
enum ReaderStatus reader_scan_thumb_over_text(const struct ReaderScan *scan,
                                              uint32_t page,
                                              uint32_t *detected);

/**
 * Apply a user-painted manual margin brush mask (`mask_w` × `mask_h`, non-zero = brush) to page
 * `page` using text-safe harmonic fill (0 printed-ink pixels touched). Returns the share of the
 * painted mask protected by the ink guard (`0..1`) in `guarded_share` (if non-null).
 */
enum ReaderStatus reader_scan_fill_margin(struct ReaderScan *scan,
                                          uint32_t page,
                                          const uint8_t *mask,
                                          size_t mask_len,
                                          uint32_t mask_w,
                                          uint32_t mask_h,
                                          float *guarded_share);

/**
 * Clear any manual margin brush strokes on page `page`, restoring the untouched original page.
 */
enum ReaderStatus reader_scan_clear_margin(struct ReaderScan *scan, uint32_t page);

/**
 * A page detector for one camera (free it with reader_detector_free).
 */
enum ReaderStatus reader_detector_new(struct ReaderDetector **detector);

void reader_detector_free(struct ReaderDetector *detector);

/**
 * Forget what it saw (the camera moved to another page, or came back).
 */
void reader_detector_reset(struct ReaderDetector *detector);

/**
 * A page was just taken (by Auto or the shutter): `steady` waits until a page turns or the
 * camera moves, so a page held still isn't taken twice. (A hand's jolt can count as a turn.)
 */
void reader_detector_taken(struct ReaderDetector *detector);

/**
 * Look for a page in a frame's luma plane: `width` × `height` bytes, rows `row_stride` apart
 * (`len` bytes in all, CameraX's plane 0), `rotation` the degrees the frame is turned from
 * upright. About 640 × 480 is what it's made for (bigger frames are sampled down). Timed as it's
 * called: holding a page, steady and tips go by time, so frames may come at any rate (fewer to
 * save power); a pause longer than half a second starts afresh.
 */
enum ReaderStatus reader_detector_look(struct ReaderDetector *detector,
                                       const uint8_t *luma,
                                       size_t len,
                                       uint32_t width,
                                       uint32_t height,
                                       uint32_t row_stride,
                                       uint32_t rotation,
                                       struct ReaderSeen *seen);

/**
 * Look for a page in a camera's YUV 4:2:0 frame (luma + half-resolution Cb and Cr planes,
 * `uv_px` = 1 for planar I420 or 2 for semi-planar NV12/NV21): uses colour-agnostic coarse
 * silhouette detection on misses and keeps a tiny 4-frame preview ring buffer for automatic
 * post-capture glare and low-light burst merging.
 */
enum ReaderStatus reader_detector_look_yuv(struct ReaderDetector *detector,
                                           const uint8_t *luma,
                                           size_t luma_len,
                                           uint32_t width,
                                           uint32_t height,
                                           uint32_t luma_stride,
                                           const uint8_t *cb,
                                           size_t cb_len,
                                           const uint8_t *cr,
                                           size_t cr_len,
                                           uint32_t uv_stride,
                                           uint32_t uv_px,
                                           uint32_t rotation,
                                           struct ReaderSeen *seen);

/**
 * How many model files PP-OCR needs (reader_ocr_model).
 */
size_t reader_ocr_model_count(void);

/**
 * Model file `index`: where it goes, where to fetch it, and its SHA-256.
 */
enum ReaderStatus reader_ocr_model(size_t index, struct ReaderOcrModel *model);

/**
 * Whether the file at `path` is model file `index` (its SHA-256): check a download before it's
 * moved into place. READER_STATUS_INVALID_ARGUMENT when it isn't.
 */
enum ReaderStatus reader_ocr_check_model(size_t index, const char *path);

/**
 * Use the models in folder `dir` (each file at its reader_ocr_model path, every one checked):
 * READER_STATUS_INVALID_ARGUMENT naming the first missing or wrong one.
 */
enum ReaderStatus reader_ocr_set_models(const char *dir);

/**
 * A window's tabs from the `len` bytes of saved JSON at `saved` (reader_tabs_saved's), or none
 * (null or empty): an empty strip. Saved JSON that doesn't read also starts empty, and says so
 * on stderr: a launch never fails over a lost tab list. The window joins the app's (one clip
 * heard among them) until reader_tabs_free.
 */
enum ReaderStatus reader_tabs_new(const uint8_t *saved, size_t len, struct ReaderTabs **out_tabs);

/**
 * The window's id in a reply's `others` (0 for null): unique in the process, never reused.
 */
uint64_t reader_tabs_window(const struct ReaderTabs *tabs);

/**
 * Step the tabs by one event, `len` bytes of JSON (`{"type": "open", ...}`); `out_json` gets
 * `{"effects": [...], "view": {...} | null, "others": [...]}` (others only when the step started
 * a clip and that paused another window's) to free with reader_string_free. An event that
 * doesn't read is READER_STATUS_INVALID_ARGUMENT and changes nothing.
 */
enum ReaderStatus reader_tabs_step(struct ReaderTabs *tabs,
                                   const uint8_t *event,
                                   size_t len,
                                   struct ReaderString **out_json);

/**
 * The tabs as JSON to persist (iOS SceneStorage, Android preferences) and hand back to
 * reader_tabs_new; free with reader_string_free. Ask for it after a `persist` effect.
 */
enum ReaderStatus reader_tabs_saved(const struct ReaderTabs *tabs, struct ReaderString **out_json);

/**
 * Free a window's tabs; it leaves the app's windows.
 */
void reader_tabs_free(struct ReaderTabs *tabs);

#ifdef __cplusplus
}  // extern "C"
#endif  // __cplusplus

#endif  /* READER_H */
