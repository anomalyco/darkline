//! The languages the person prefers, most wanted first, as the system says them.

/// macOS and iOS: `NSLocale.preferredLanguages` (the per-app language from System Settings
/// first, then the system's list). Windows: `GetUserPreferredUILanguages`. Linux and other
/// Unixes: `LANGUAGE`'s list, then `LC_ALL`, `LC_MESSAGES` and `LANG`, as gettext reads them.
/// Android has none here: its app passes `Locale.getDefault()`'s tags to [`crate::pick`].
pub fn system_languages() -> Vec<String> {
    platform()
}

#[cfg(target_vendor = "apple")]
fn platform() -> Vec<String> {
    objc2_foundation::NSLocale::preferredLanguages().iter().map(|tag| tag.to_string()).collect()
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn platform() -> Vec<String> {
    use windows_sys::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
    let (mut count, mut len) = (0u32, 0u32);
    // SAFETY: the first call writes only the count and the length it needs.
    if unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, core::ptr::null_mut(), &mut len) } == 0 || len == 0 {
        return Vec::new();
    }
    let mut buffer = vec![0u16; len as usize];
    // SAFETY: `buffer` holds the `len` UTF-16 units the first call asked for.
    if unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, buffer.as_mut_ptr(), &mut len) } == 0 {
        return Vec::new();
    }
    buffer.split(|&u| u == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
}

/// The browser: `navigator.languages`, most wanted first, or `navigator.language` when the
/// browser has no list (`crates/i18n`, the page's `boot.js` picks too, for the download).
#[cfg(target_arch = "wasm32")]
fn platform() -> Vec<String> {
    system_languages_js()
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(inline_js = "
export function systemLanguages() {
  const list = globalThis.navigator?.languages;
  if (Array.isArray(list) && list.length > 0) return list.map(String);
  const one = globalThis.navigator?.language;
  return one ? [String(one)] : [];
}
")]
extern "C" {
    #[wasm_bindgen::prelude::wasm_bindgen(js_name = systemLanguages)]
    fn system_languages_js() -> Vec<String>;
}

#[cfg(all(not(target_arch = "wasm32"), not(any(target_vendor = "apple", windows))))]
fn platform() -> Vec<String> {
    posix(|name| std::env::var(name).ok())
}

/// The POSIX locale variables' languages, read through `var`: `LANGUAGE`'s colon list (which
/// gettext reads only when a locale is set), then `LC_ALL`, `LC_MESSAGES` and `LANG`.
#[cfg_attr(any(target_arch = "wasm32", target_vendor = "apple", windows), allow(dead_code))]
pub(crate) fn posix(var: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let set = |name: &str| var(name).filter(|v| !v.is_empty());
    let locale = set("LC_ALL").or_else(|| set("LC_MESSAGES")).or_else(|| set("LANG"));
    let mut out: Vec<String> = Vec::new();
    if locale.as_deref().is_some_and(|l| l != "C" && l != "POSIX") {
        out.extend(set("LANGUAGE").iter().flat_map(|l| l.split(':')).filter(|l| !l.is_empty()).map(str::to_owned));
    }
    out.extend(locale);
    out
}
