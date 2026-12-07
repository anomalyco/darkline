//! The app's log: started first thing in `main`, with the debug switch
//! Settings shows (saved with the machine's state, `config::state`) and the file Settings reveals.

use crate::brand;

/// The debug switch's key in the machine's state.
const DEBUG: &str = "debug_logs";

/// The log file's name in the app's log folder (Rune's `AppDirs::logs`).
pub const FILE: &str = "app.log";

pub fn init() {
    let pages = if crate::gpu::enabled() { "GPU" } else { "CPU" };
    reader_log::init(reader_log::Config {
        dir: crate::app::app_dirs().map(|d| d.logs().to_path_buf()),
        file: FILE,
        header: format!(
            "{} {} ({}), pages drawn on the {pages}{}",
            brand::NAME,
            env!("CARGO_PKG_VERSION"),
            reader_log::COMMIT,
            if rune::is_headless() { ", headless" } else { "" }
        ),
        targets: vec!["reader"],
        env: brand::env_var("LOG"),
        // The browser has no stderr (what's written there is dropped), and a line written there
        // reads the system clock, which panics there: its lines go to its console (`sink`).
        stderr: (!cfg!(target_arch = "wasm32")).then_some("warn"),
        eager: true,
        // On until the owner says otherwise.
        debug: true,
        saved: Some(|| crate::config::state().get(DEBUG)),
        sink: console::SINK,
    });
}

/// The browser's console, the page's log (it has no folder for a file): DevTools shows its
/// errors and warnings, and debug lines under Verbose.
#[cfg(target_arch = "wasm32")]
mod console {
    use reader_log::Level;
    use wasm_bindgen::prelude::wasm_bindgen;

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(js_namespace = console)]
        fn error(line: &str);
        #[wasm_bindgen(js_namespace = console)]
        fn warn(line: &str);
        #[wasm_bindgen(js_namespace = console)]
        fn info(line: &str);
        #[wasm_bindgen(js_namespace = console)]
        fn debug(line: &str);
    }

    pub const SINK: Option<reader_log::Sink> = Some(|level, target, line| {
        let line = format!("{target}: {line}");
        match level {
            Level::ERROR => error(&line),
            Level::WARN => warn(&line),
            Level::INFO => info(&line),
            _ => debug(&line),
        }
    });
}

#[cfg(not(target_arch = "wasm32"))]
mod console {
    pub const SINK: Option<reader_log::Sink> = None;
}

/// Settings' switch: on or off at once, and saved for the next launch.
pub fn set_debug(on: bool) {
    reader_log::set_debug(on);
    if let Err(e) = crate::config::state().set(DEBUG, &on) {
        tracing::warn!("can't save the debug logs switch: {e}");
    }
}
