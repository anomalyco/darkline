//! Drive the same launch, menu and notice actions through both Rune windows. The planted
//! regression offers an update on first install; the shortest counterexample is one launch.
use crate::common;
use reader_desktop::{app::App, releases, rune::{Env, Key, KeyEvent, Mods, Runtime, rune_json::Value}};
use reader_mobile_view::MobileView;
use serde::{Deserialize, Serialize};
use std::sync::mpsc::{Receiver, Sender, channel};
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "whats-new";
const BUG: &str = "notice-on-first-install";
const WINDOW: (f32, f32) = (1180., 860.);
const PHONE: (f32, f32) = (390., 844.);

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum Action {
    First, Upgrade, Restart, Menu, See, Dismiss, Close, Escape,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
struct Model {
    launched: bool,
    notice: bool,
    open: bool,
}

struct Suite;
impl Test for Suite {
    type State = Model;
    type Action = Action;
    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("What's new: first install, upgrade, notice and menus in desktop and mobile Rune windows".into()),
            max_steps: Some(18),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }
    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, Suite)
    }
    fn state(&self) -> Model {
        Model::default()
    }
    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        use Action::*;
        let mut choices = vec![Choice::exact(First), Choice::exact(Upgrade).weight(3)];
        if w.state.launched {
            choices.push(Choice::exact(Restart).weight(2));
            if w.state.open {
                choices.extend([Choice::exact(Close).weight(4), Choice::exact(Escape).weight(4)]);
            } else {
                choices.push(Choice::exact(Menu).weight(4));
                if w.state.notice {
                    choices.extend([Choice::exact(See).weight(9), Choice::exact(Dismiss).weight(3)]);
                }
            }
        }
        choices
    }
    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        use Action::*;
        w.state.launched = true;
        w.state.notice = matches!(action, Upgrade);
        w.state.open = matches!(action, Menu | See);
        w.send(HOST, (action, *w.state));
        Ok(())
    }
}

// Both runtimes are !Send. Keep them on one trial thread, with isolated preferences.
struct Runner {
    tx: Sender<(Action, Model, bool)>,
    rx: Receiver<Result<(), String>>,
}
impl Host for Suite {
    type App = Runner;
    type Action = (Action, Model);
    type Reply = ();
    type Snap = ();
    fn open(&self, ctx: &HostCtx) -> Result<Runner, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        let (tx, requests) = channel();
        let (replies, rx) = channel();
        std::thread::Builder::new().name(HOST.into()).spawn(move || {
            // SAFETY: Tear runs one trial at a time, as in desktop_ui.
            unsafe {
                std::env::set_var("RUNE_DIRS_ROOT", dir.join("dirs"));
                std::env::set_var("READER_GPU", "0");
            }
            reader_desktop::init_headless_process();
            let app = reader_desktop::build_headless_app(WINDOW);
            let mut desktop = app.headless_runtime(WINDOW, Env::new(false, 1.));
            let mut mobile = Runtime::new(MobileView::new(), |s, _| s.view(reader_mobile_view::kit(s.dark)), PHONE, Env::new(false, 1.));
            let mut desk_seen = None;
            let mut phone_seen = None;
            while let Ok((action, model, bug)) = requests.recv() {
                let result = step(&mut desktop, &mut desk_seen, action, model, bug, |s: &mut App| &mut s.whats_new, false)
                    .map_err(|e| format!("desktop: {e}"))
                    .and_then(|_| step(&mut mobile, &mut phone_seen, action, model, bug, |s| &mut s.whats_new, true).map_err(|e| format!("mobile: {e}")));
                if replies.send(result).is_err() { break; }
            }
        }).map_err(|e| Failure::assert("whats-new-thread", e.to_string()))?;
        Ok(Runner { tx, rx })
    }
    fn act(&self, r: &mut Runner, (action, model): Self::Action, ctx: &HostCtx) -> Result<(), Failure> {
        r.tx.send((action, model, ctx.bug.as_deref() == Some(BUG))).map_err(|e| Failure::assert(HOST, e.to_string()))?;
        r.rx.recv().map_err(|e| Failure::assert(HOST, e.to_string()))?.map_err(|e| Failure::assert("whats-new-property", format!("{action:?}: {e}")))
    }
    fn observe(&self, _: &Runner, _: &HostCtx) -> Option<()> { Some(()) }
}

fn paint<S: 'static>(rt: &mut Runtime<S>) {
    rt.invalidate();
    for _ in 0..3 {
        rt.frame(1. / 60.);
        rt.settle_all();
    }
}

fn names(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(map) => {
            if let Some(Value::String(name)) = v.get("name") { out.push(name.clone()); }
            for (_, child) in map { names(child, out); }
        }
        Value::Array(items) => for child in items { names(child, out); },
        _ => {}
    }
}

fn expect<S: 'static>(rt: &Runtime<S>, wanted: &[&str]) -> Result<(), String> {
    let mut actual = Vec::new();
    names(&rt.accessibility_json(), &mut actual);
    for text in wanted {
        if !actual.iter().any(|s| s == text) {
            return Err(format!("missing {text:?} in {actual:?}"));
        }
    }
    Ok(())
}

fn notes() -> Result<(), String> {
    let release = releases::current();
    if release.version.is_empty() || release.title.is_empty() || release.sections.is_empty()
        || release.sections.iter().any(|s| s.title.is_empty() || s.bullets.is_empty() || s.bullets.iter().any(|b| b.is_empty()))
    {
        return Err("empty release, heading or bullet".into());
    }
    for malformed in ["", "0.0.0-dev-17", "v", "1..2", "9999999999999999999999999.1.0", "# title\n- orphan", "# title\n## empty"] {
        if Some(releases::for_version(malformed)) != releases::all().last() || releases::parse(malformed, malformed).is_some() {
            return Err(format!("invalid fallback or parser accepted {malformed:?}"));
        }
    }
    Ok(())
}

fn step<S: 'static>(
    rt: &mut Runtime<S>, seen: &mut Option<String>, action: Action, model: Model, bug: bool,
    news: fn(&mut S) -> &mut releases::WhatsNew, mobile: bool,
) -> Result<(), String> {
    use Action::*;
    let release = releases::current();
    let version = release.version;
    let title = format!("What’s new in v{version}");
    let click = |rt: &mut Runtime<S>, key: &str| rt.try_click(key).map_err(|e| format!("{key}: {e}"));
    match action {
        First | Restart | Upgrade => {
            notes()?;
            if matches!(action, First) { *seen = None; }
            if matches!(action, Upgrade) { *seen = Some("0.9.0".into()); }
            *news(&mut rt.state) = if mobile {
                releases::launch(seen)
            } else {
                const KEY: &str = "last_seen_version";
                if !matches!(action, Restart) {
                    reader_desktop::config::state().set(KEY, seen)?;
                }
                let state = reader_desktop::whats_new::launch();
                *seen = reader_desktop::config::state().get(KEY);
                state
            };
            if bug && matches!(action, First) { news(&mut rt.state).notice = true; }
        }
        Menu => {
            click(rt, if mobile { "mobile-settings" } else { "app-menu" })?;
            paint(rt);
            expect(rt, &[&title])?;
            if mobile {
                click(rt, "whats-new")?;
            } else {
                let i = reader_desktop::commands::all().iter().position(|c| c.is_command() && c.id() == "whats-new").ok_or("missing command")?;
                click(rt, &format!("own-menu-{i}"))?;
            }
        }
        See => click(rt, "see-whats-new")?,
        Dismiss => click(rt, "dismiss-whats-new")?,
        Close => click(rt, "close-whats-new")?,
        Escape => { rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() }); }
    }
    paint(rt);
    let actual = news(&mut rt.state);
    if seen.as_deref() != Some(version) || actual.notice != model.notice || actual.open != model.open {
        return Err(format!("last seen {seen:?}, state {actual:?}, expected {version}, notice={} open={}", model.notice, model.open));
    }
    for (key, visible) in [
        ("whats-new-dialog", model.open), ("close-whats-new", model.open),
        ("whats-new-toast", model.notice), ("see-whats-new", model.notice), ("dismiss-whats-new", model.notice),
    ] {
        if rt.find(key).is_some() != visible { return Err(format!("{key}: expected visible={visible}")); }
    }
    if model.notice {
        expect(rt, &[&format!("You’re now using v{version}"), "See what’s new", "Close"])?;
    }
    if model.open {
        let pill = format!("v{version}");
        let mut wanted = vec![title.as_str(), "What’s new", &pill, "Close"];
        for section in &release.sections {
            wanted.push(section.title);
            wanted.extend_from_slice(&section.bullets);
        }
        expect(rt, &wanted)?;
    }
    Ok(())
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(Suite)]
}
