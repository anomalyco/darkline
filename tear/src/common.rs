//! What the tests share: a test of one app with its model beside it, small PDFs written by hand,
//! and each trial's own folder.

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

/// What a test's hooks see of a trial: the model, the step, the seed, the planted bug and the
/// trial's folder.
pub struct Ctx<S> {
    pub state: S,
    pub step: usize,
    pub seed: u64,
    pub bug: Option<String>,
    pub data_dir: String,
}

/// A test of one app that keeps its model beside the app: act calls the app, moves the model and
/// compares the two in one place, and check compares them at quiet. tear-host splits a test into
/// hosts that own the apps and a test that only sends to them and reads them; [`test`] serves an
/// AppTest as one host, "app", that holds the app and the model, and a test that sends it each
/// action and runs check against it. The model is the world's state from each reply on, so a
/// failure's steps show it.
pub trait AppTest: Send + Sync + 'static {
    type App: Send + 'static;
    type Action: Serialize + DeserializeOwned + Send;
    type Reply: Serialize;
    type State: Serialize + Send + Default + 'static;

    fn info(&self) -> TestInfo;
    fn open(&self, ctx: &mut Ctx<Self::State>) -> Result<Self::App, Failure>;
    fn choices(&self, app: &Self::App, ctx: &Ctx<Self::State>) -> Vec<Choice<Self::Action>>;
    fn act(&self, app: &mut Self::App, action: Self::Action, ctx: &mut Ctx<Self::State>) -> Result<Self::Reply, Failure>;

    /// A concurrent step's actions, one reply each in order; by default one at a time.
    fn round(&self, app: &mut Self::App, actions: Vec<Self::Action>, ctx: &mut Ctx<Self::State>) -> Result<Vec<Self::Reply>, Failure> {
        actions.into_iter().map(|a| self.act(app, a, ctx)).collect()
    }

    fn check(&self, _app: &Self::App, _ctx: &Ctx<Self::State>) -> Result<(), Failure> {
        Ok(())
    }

    fn observe(&self, _app: &Self::App) -> Value {
        Value::Null
    }

    fn close(&self, app: Self::App) {
        drop(app);
    }
}

const HOST: &str = "app";

pub fn test<T: AppTest>(t: T) -> Box<dyn ErasedTest> {
    Box::new(Single(Arc::new(t)))
}

struct Single<T>(Arc<T>);
struct SingleHost<T>(Arc<T>);

struct Trial<T: AppTest> {
    app: T::App,
    ctx: Ctx<T::State>,
}

impl<T: AppTest> Host for SingleHost<T> {
    type App = Trial<T>;
    type Action = T::Action;
    type Reply = T::Reply;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Trial<T>, Failure> {
        let mut ctx = Ctx { state: T::State::default(), step: 0, seed: ctx.seed, bug: ctx.bug.clone(), data_dir: ctx.data_dir.clone() };
        let app = self.0.open(&mut ctx)?;
        Ok(Trial { app, ctx })
    }

    // A step reaches the host once: as act when it sends one action, as round when several.
    fn act(&self, t: &mut Trial<T>, action: T::Action, _ctx: &HostCtx) -> Result<T::Reply, Failure> {
        t.ctx.step += 1;
        self.0.act(&mut t.app, action, &mut t.ctx)
    }

    fn round(&self, t: &mut Trial<T>, actions: Vec<T::Action>, _ctx: &HostCtx) -> Result<Vec<T::Reply>, Failure> {
        t.ctx.step += 1;
        self.0.round(&mut t.app, actions, &mut t.ctx)
    }

    fn observe(&self, t: &Trial<T>, _ctx: &HostCtx) -> Option<Value> {
        Some(self.0.observe(&t.app))
    }

    fn close(&self, t: Trial<T>, _ctx: &HostCtx) {
        self.0.close(t.app);
    }
}

impl<T: AppTest> Test for Single<T> {
    type State = Value;
    type Action = T::Action;

    fn info(&self) -> TestInfo {
        self.0.info()
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, SingleHost(self.0.clone()))
    }

    fn state(&self) -> Value {
        Value::Null
    }

    fn choices(&self, w: &World<'_, Value>) -> Vec<Choice<T::Action>> {
        let t = w.app::<Trial<T>>(HOST);
        self.0.choices(&t.app, &t.ctx)
    }

    fn act(&self, w: &mut World<'_, Value>, action: T::Action) -> Result<(), Failure> {
        w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, Value>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        let state = serde_json::to_value(&w.app::<Trial<T>>(HOST).ctx.state).map_err(|e| Failure::assert("state", e.to_string()))?;
        *w.state = state;
        Ok(())
    }

    fn check(&self, w: &World<'_, Value>) -> Result<(), Failure> {
        let t = w.app::<Trial<T>>(HOST);
        self.0.check(&t.app, &t.ctx)
    }
}

/// A PDF of `objs` (the first the catalog), with its cross-reference table.
pub fn pdf(objs: &[String]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

/// Blank pages told apart by their widths (each 500 points high).
pub fn pages_by_width(widths: &[u32]) -> Vec<u8> {
    let mut objs = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string()];
    let kids: Vec<String> = (0..widths.len()).map(|i| format!("{} 0 R", i + 3)).collect();
    objs.push(format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), widths.len()));
    let content = widths.len() + 3;
    for w in widths {
        objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} 500] /Contents {content} 0 R >>"));
    }
    objs.push("<< /Length 0 >>\nstream\n\nendstream".to_string());
    pdf(&objs)
}

/// A new, empty folder for one trial, under tear's data folder for it.
pub fn trial_dir<S>(ctx: &Ctx<S>, name: &str) -> Result<PathBuf, Failure> {
    let base = if ctx.data_dir.is_empty() { std::env::temp_dir().join(format!("reader-tear-{}", std::process::id())) } else { PathBuf::from(&ctx.data_dir) };
    let dir = base.join(format!("{name}-{}", ctx.seed));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| Failure::assert("trial-dir", e.to_string()))?;
    Ok(dir)
}

/// Fails a step with `name` when a call into the core returns an error.
pub fn ok<T, E: std::fmt::Display>(name: &str, r: Result<T, E>) -> Result<T, Failure> {
    r.map_err(|e| Failure::assert(name, e.to_string()))
}
