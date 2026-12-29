//! Drive the native launch planner with real project directories and edited
//! prompts. The desktop host omits the socket feature so it cannot start a
//! background service or launch an external application during a trial.
#[path = "../../../apps/desktop/src/agents/route.rs"]
mod route;
use crate::common;
use route::{NEW, Request};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-opencode-handoff";
const BUG: &str = "handoff-selection-prefill";

pub(super) struct Handoff;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) enum Action {
    Register,
    Disconnect,
    Edit,
    Quote,
    Document,
}

#[derive(Default)]
pub(super) struct Session {
    project: Option<PathBuf>,
    text: String,
}

impl Host for Handoff {
    type App = Session;
    type Action = Action;
    type Reply = ();
    type Snap = ();

    fn open(&self, _: &HostCtx) -> Result<Session, Failure> {
        Ok(Session::default())
    }

    fn act(&self, app: &mut Session, action: Action, ctx: &HostCtx) -> Result<(), Failure> {
        match action {
            Action::Register => {
                let dir = common::trial_dir(ctx, HOST)?.join("plans & dates #1");
                std::fs::create_dir_all(&dir).map_err(|e| Failure::assert(HOST, e.to_string()))?;
                app.project = Some(std::path::absolute(dir).map_err(|e| Failure::assert(HOST, e.to_string()))?);
            }
            Action::Disconnect => app.project = None,
            Action::Edit => app.text.push_str(" %? &date=三\n"),
            Action::Document | Action::Quote => {
                let selection = matches!(action, Action::Quote);
                let text = format!("{}{}", app.text, if selection { "“Budget & terms”" } else { "doc 17" });
                let planted = ctx.bug.as_deref() == Some(BUG) && app.project.is_some();
                let mut request = Request::prompt(text.clone(), selection && !planted);
                let clipboard = request.take_clipboard();
                let url = request.url(app.project.as_deref());
                if selection {
                    if url != NEW || clipboard != Some(text) {
                        return Err(Failure::assert("private passage", "selection escaped clipboard-only delivery"));
                    }
                } else if let Some(dir) = &app.project {
                    let fields = url
                        .strip_prefix("opencode://new-session?")
                        .unwrap_or_default()
                        .split('&')
                        .map(|f| {
                            let (k, v) = f.split_once('=').unwrap_or_default();
                            (k, decode(v))
                        })
                        .collect::<Vec<_>>();
                    if fields != [("directory", dir.to_string_lossy().into_owned()), ("prompt", text)] || clipboard.is_some() {
                        return Err(Failure::assert("document prefill", "directory or draft changed in transit"));
                    }
                } else if url != NEW {
                    return Err(Failure::assert("no project", "a directory was inferred without registration"));
                }
            }
        }
        Ok(())
    }
}

fn decode(s: &str) -> String {
    let mut bytes = s.bytes();
    let mut out = Vec::new();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = bytes.by_ref().take(2).map(char::from).collect::<String>();
            out.push(u8::from_str_radix(&hex, 16).unwrap_or_default());
        } else {
            out.push(b);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Test for Handoff {
    type State = ();
    type Action = Action;
    fn info(&self) -> TestInfo {
        TestInfo { id: HOST.into(), max_steps: Some(12), bug: Some(BUG.into()), ..Default::default() }
    }
    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, Handoff)
    }
    fn state(&self) {}
    fn choices(&self, _: &World<'_, ()>) -> Vec<Choice<Action>> {
        use Action::*;
        [Register, Disconnect, Edit, Quote, Document].into_iter().map(Choice::exact).collect()
    }
    fn act(&self, w: &mut World<'_, ()>, action: Action) -> Result<(), Failure> {
        w.send(HOST, action);
        Ok(())
    }
}
