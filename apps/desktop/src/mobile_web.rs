//! Browser services for the touch surface. Selected once, before a desktop App or tabs exist.
use crate::{boot, brand, chrome, drive, ocr, pwa};
use reader_mobile_view::{Host, MobileView, Request};
use rune::{AppSpec, Cx, El, Tx};
use std::{cell::RefCell, rc::Rc, time::Duration};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

#[wasm_bindgen(inline_js = r#"
export function mobileSelected() {
  const view = new URLSearchParams(location.search).get('view');
  if (view === 'desktop' || view === 'mobile') return view === 'mobile';
  return matchMedia('(pointer: coarse)').matches ||
    (navigator.maxTouchPoints > 0 && Math.min(innerWidth,innerHeight) <= 1024);
}
let probe, dirty = false;
export function mobileInit() {
  probe = document.createElement('div');
  probe.style.cssText = 'position:fixed;visibility:hidden;pointer-events:none;padding:env(safe-area-inset-top) env(safe-area-inset-right) env(safe-area-inset-bottom) env(safe-area-inset-left)';
  document.body.append(probe);
  window.addEventListener('beforeunload', e => {if (dirty) {e.preventDefault(); e.returnValue = true;}});
  return matchMedia('(prefers-color-scheme: dark)').matches;
}
export function mobileInsets(changed) {
  dirty = changed;
  const style = getComputedStyle(probe);
  return Float32Array.from([style.paddingTop,style.paddingRight,style.paddingBottom,style.paddingLeft], parseFloat);
}
export function mobileQuery() {return location.search;}
export async function mobileAction(kind,name,bytes,id,keys,exported,user) {
  try {
    if (kind === 'copy') return await navigator.clipboard.writeText(name);
    if (kind === 'external') { if (confirm('Open this link?\n' + name)) window.open(name,'_blank','noopener,noreferrer'); return; }
    if (kind === 'open') {
      const file = await new Promise(resolve => {
        const input = document.createElement('input');
        input.type = 'file';
        input.onchange = () => resolve(input.files[0]);
        input.oncancel = () => resolve(null);
        input.click();
      });
      if (file) return [file.name,new Uint8Array(await file.arrayBuffer())];
      return;
    }
    if (kind === 'drive' || kind === 'upload') {
      if (kind === 'drive' && !id) {
        const source = prompt('Paste a Google Drive file link or ID');
        if (!source) return;
        id = source.match(/\/d\/([a-zA-Z0-9_-]+)/)?.[1] ?? source;
        if (!/^[a-zA-Z0-9_-]+$/.test(id)) throw new Error('Check the Google Drive file link.');
      }
      const drive = await import(new URL('./drive.js',document.baseURI).href);
      await drive.prepare(user);
      if (!drive.signedIn()) await drive.signIn();
      if (kind === 'upload') {
        await drive.upload(null,id || null,keys,name,bytes);
        return true;
      }
      const file = await drive.open(id,keys,exported);
      drive.forget();
      return [file.name,file.bytes];
    }
    const file = new File([bytes],name,{type:name.toLowerCase().endsWith('.pdf')?'application/pdf':'application/octet-stream'});
    if (kind === 'share' && navigator.canShare?.({files:[file]})) {await navigator.share({files:[file]});return;}
    if (kind === 'save' && window.showSaveFilePicker) {
      const handle = await showSaveFilePicker({suggestedName:name});
      const stream = await handle.createWritable();
      await stream.write(file);
      await stream.close();
      return true;
    }
    const link = document.createElement('a');
    link.download = name;
    link.href = URL.createObjectURL(file);
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href),60000);
    return true;
  } catch(e) {
    if (e.name !== 'AbortError' && e.code !== 'cancelled') throw e;
  }
}
"#)]
extern "C" {
    #[wasm_bindgen(js_name=mobileSelected)]
    pub fn selected() -> bool;
    #[wasm_bindgen(js_name=mobileInit)]
    fn init_browser() -> bool;
    #[wasm_bindgen(js_name=mobileInsets)]
    fn insets(dirty: bool) -> Vec<f32>;
    #[wasm_bindgen(js_name=mobileQuery)]
    fn query() -> String;
    #[wasm_bindgen(js_name=mobileAction)]
    fn action(kind: &str, name: &str, bytes: js_sys::Uint8Array, id: &str, keys: &str, exported: bool, user: &str) -> js_sys::Promise;
}

enum ResultEvent {
    File(String, Vec<u8>),
    Saved(u64, u64),
    Failed(String),
}
struct Browser {
    reader: MobileView,
    events: Rc<RefCell<Vec<ResultEvent>>>,
    launch: Option<drive::Launch>,
    worker: Option<ocr::Ocr>,
    recognizing: Option<u64>,
}
impl Host for Browser {
    fn mobile(&mut self) -> &mut MobileView {
        &mut self.reader
    }
}
fn init() -> Browser {
    let mut reader = MobileView::new();
    reader.brand = brand::NAME.into();
    reader.dark = init_browser();
    reader.whats_new = crate::whats_new::launch();
    let launch = drive::launch(&query());
    if matches!(launch, Some(drive::Launch::Open { .. })) {
        reader.request(Request::DriveOpen);
    }
    if matches!(launch, Some(drive::Launch::Create { .. })) {
        let _ = reader.open("Untitled.pdf", reader_ops::edit::blank_pdf(595., 842.).into());
    }
    Browser { reader, events: Default::default(), launch, worker: None, recognizing: None }
}
fn setup(_: &mut Browser, w: rune::Waker) {
    boot::set_waker(w.clone());
    ocr::set_waker(w.clone());
    pwa::listen(move || w());
    crate::edit::text_fonts::fetch();
}
fn view(b: &Browser, _: &mut Cx<Browser>) -> El {
    b.reader.embedded::<Browser>(chrome::kit(b.reader.dark))
}
fn poll(b: &mut Browser, now: f64, tx: &mut Tx) -> bool {
    let s = &mut b.reader;
    let mut changed = false;
    if let Ok(values) = <[f32; 4]>::try_from(insets(s.dirty()))
        && s.insets != values
    {
        s.insets = values;
        changed = true;
    }
    b.events.borrow_mut().extend(pwa::launched().into_iter().map(|(name, bytes)| ResultEvent::File(name, bytes)));
    for event in b.events.take() {
        changed = true;
        match event {
            ResultEvent::File(name, bytes) => {
                if let Err(e) = s.open_bytes(name, bytes) {
                    s.report(format!("Couldn’t open this PDF. {e}"));
                }
            }
            ResultEvent::Saved(id, mark) => {
                if s.document().is_some_and(|doc| doc.id() == id) {
                    s.saved(mark);
                }
            }
            ResultEvent::Failed(e) => s.report(e),
        }
    }
    while let Some(request) = s.take_request() {
        let saving = matches!(request, Request::Save(..) | Request::DriveSave(..));
        let (kind, name, bytes) = match request {
            Request::Open => ("open", String::new(), vec![]),
            Request::Copy(text) => ("copy", text, vec![]),
            Request::External(url) => ("external", url, vec![]),
            Request::Download(name, data) => ("download", name, data),
            Request::Share(name, data) => ("share", drive::file_name(&name, "Document"), data),
            Request::Save(name, data) => ("save", drive::file_name(&name, "Document"), data),
            Request::DriveOpen => ("drive", String::new(), vec![]),
            Request::DriveSave(name, data) => ("upload", drive::file_name(&name, "Document"), data),
            Request::Ocr(doc) => {
                b.recognizing = Some(doc.id());
                b.worker.get_or_insert_with(Default::default).recognize_document(doc);
                continue;
            }
        };
        let (id, keys, exported, user) = match (&b.launch, kind) {
            (Some(drive::Launch::Open { files, exported, user }), "drive") => {
                (&*files[0].id, &*files[0].keys, *exported, user.as_deref().unwrap_or_default())
            }
            (Some(drive::Launch::Create { folder, keys, user }), "upload") => {
                (folder.as_deref().unwrap_or_default(), keys.as_str(), false, user.as_deref().unwrap_or_default())
            }
            _ => ("", "", false, ""),
        };
        let pending = action(kind, &name, js_sys::Uint8Array::from(bytes.as_slice()), id, keys, exported, user);
        let events = b.events.clone();
        let mark = s.revision();
        let document = s.document().map_or(0, |d| d.id());
        wasm_bindgen_futures::spawn_local(async move {
            let event = match JsFuture::from(pending).await {
                Ok(v) if js_sys::Array::is_array(&v) => {
                    let a = js_sys::Array::from(&v);
                    ResultEvent::File(a.get(0).as_string().unwrap_or_default(), js_sys::Uint8Array::new(&a.get(1)).to_vec())
                }
                Ok(v) if saving && v.as_bool() == Some(true) => ResultEvent::Saved(document, mark),
                Ok(_) => return,
                Err(e) => {
                    ResultEvent::Failed(pwa::string(&e, "message").unwrap_or_else(|| "Couldn’t complete this action. Try again.".into()))
                }
            };
            events.borrow_mut().push(event);
            boot::wake();
        });
    }
    if let (Some(id), Some(ocr)) = (b.recognizing, &mut b.worker) {
        if !s.document().is_some_and(|doc| doc.id() == id) {
            ocr.forget(id);
            b.recognizing = None;
            s.progress = None;
        } else {
            changed |= !ocr.advance().is_empty();
            let progress = match ocr.progress() {
                Ok(value) => value,
                Err(e) => {
                    s.report(e);
                    None
                }
            };
            changed |= s.progress != progress;
            s.progress = progress;
            if s.progress.is_none() {
                b.recognizing = None;
            } else {
                tx.wake_after(Duration::from_millis(30));
            }
        }
    }
    if s.reading && s.serif && crate::reading::serif_gen() == 0 {
        crate::edit::text_fonts::fetch_serif();
    }
    if s.tick(now) {
        changed = true;
        tx.wake_after(Duration::from_millis(8));
    }
    changed
}
pub fn run() {
    let spec = AppSpec { setup: Some(setup), poll: Some(poll), ..AppSpec::new(brand::NAME, (390., 844.), init, view) };
    rune::App::new(spec).run();
}
