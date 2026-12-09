//! Form submits (reader-ops' action::submit through EditDoc, as the apps call it): every trigger
//! (a person's click, or an automatic open, page change, timer, focus, blur or hover), every
//! destination (public https, plain http, loopback, private, link-local, IPv6, `.local`, mailto,
//! file, javascript, a name that resolves to a private address, redirects that downgrade or turn
//! private, a public chain and too many redirects), every format (HTML POST, HTML GET, FDF, XFDF and
//! the whole PDF) and both answers (Send and Cancel). After every step the form's values, the undo
//! history, its revision, its state mark and the document's clean state are checked unchanged;
//! nothing reaches the network without Send, from an automatic trigger, over http or to a local
//! address; and a response body never touches a field.

use crate::common;
use reader_core::url::check_submit_url;
use reader_ops::action::submit::{
    self, PreparedSubmit, SubmitDecision, SubmitFormat, SubmitLookup, SubmitOutcome, SubmitRefusal,
    SubmitRequest, SubmitResponse, SubmitTransport, TransportError, UreqTransport,
};
use reader_ops::edit::forms::{self, Value};
use reader_ops::edit::{self, EditDoc};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tear_host::{
    Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq,
};

/// Planted in this host, not in the core: one of the three rules the suite guards.
pub const BUG_HTTP: &str = "submit-allows-http";
pub const BUG_AUTO: &str = "submit-auto-send";
pub const BUG_PRIVATE: &str = "submit-allows-private-redirect";
const HOST: &str = "session";

/// What asked for the submit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Trigger {
    /// A script push button or a non-script SubmitForm link, clicked by a person.
    Click,
    /// A script's submitForm that a click did not ask for.
    Open,
    PageOpen,
    PageClose,
    Timer,
    Focus,
    Blur,
    Hover,
}

impl Trigger {
    fn user_initiated(self) -> bool {
        matches!(self, Trigger::Click)
    }
}

/// Where it would go, and what the scripted network answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Dest {
    Public,
    Http,
    Localhost,
    Loopback,
    LoopbackShort,
    Lan10,
    Lan172,
    Lan192,
    LinkLocal,
    V6Loopback,
    V6Unique,
    PrinterLocal,
    Mailto,
    File,
    Javascript,
    /// A public name the resolver answers with 127.0.0.1 and 169.254.169.254.
    Rebinding,
    /// 302 to a plain http address.
    RedirectHttp,
    /// 302 to a private address.
    RedirectPrivate,
    /// A public chain of this many redirects, then 200.
    Chain1,
    Chain2,
    Chain3,
    /// Four redirects: one more than the limit.
    TooManyRedirects,
    /// A public destination answering 500.
    ServerError,
    /// A public destination that never connects.
    Network,
}

impl Dest {
    fn url(self) -> &'static str {
        match self {
            Dest::Public | Dest::ServerError | Dest::Network => "https://forms.example.org/submit",
            Dest::Http => "http://forms.example.org/submit",
            Dest::Localhost => "https://localhost/submit",
            Dest::Loopback => "https://127.0.0.1/submit",
            Dest::LoopbackShort => "https://127.1/submit",
            Dest::Lan10 => "https://10.0.0.1/submit",
            Dest::Lan172 => "https://172.16.0.1/submit",
            Dest::Lan192 => "https://192.168.1.1/submit",
            Dest::LinkLocal => "https://169.254.169.254/latest/meta-data",
            Dest::V6Loopback => "https://[::1]/submit",
            Dest::V6Unique => "https://[fc00::1]/submit",
            Dest::PrinterLocal => "https://printer.local/submit",
            Dest::Mailto => "mailto:forms@example.org",
            Dest::File => "file:///etc/passwd",
            Dest::Javascript => "javascript:alert(1)",
            Dest::Rebinding => "https://rebind.example.org/submit",
            Dest::RedirectHttp => "https://forms.example.org/redirect-http",
            Dest::RedirectPrivate => "https://forms.example.org/redirect-private",
            Dest::Chain1 | Dest::Chain2 | Dest::Chain3 => "https://forms.example.org/chain",
            Dest::TooManyRedirects => "https://forms.example.org/loop",
        }
    }

    /// The refusal `prepare_submit` gives before any network, when it gives one.
    fn prepared_refusal(self) -> Option<SubmitRefusal> {
        match self {
            Dest::Http => Some(SubmitRefusal::Unencrypted {
                host: "forms.example.org".into(),
            }),
            Dest::Localhost => Some(SubmitRefusal::PrivateAddress {
                host: "localhost".into(),
            }),
            Dest::Loopback => Some(SubmitRefusal::PrivateAddress {
                host: "127.0.0.1".into(),
            }),
            Dest::LoopbackShort => Some(SubmitRefusal::PrivateAddress {
                host: "127.0.0.1".into(),
            }),
            Dest::Lan10 => Some(SubmitRefusal::PrivateAddress {
                host: "10.0.0.1".into(),
            }),
            Dest::Lan172 => Some(SubmitRefusal::PrivateAddress {
                host: "172.16.0.1".into(),
            }),
            Dest::Lan192 => Some(SubmitRefusal::PrivateAddress {
                host: "192.168.1.1".into(),
            }),
            Dest::LinkLocal => Some(SubmitRefusal::PrivateAddress {
                host: "169.254.169.254".into(),
            }),
            Dest::V6Loopback => Some(SubmitRefusal::PrivateAddress {
                host: "[::1]".into(),
            }),
            Dest::V6Unique => Some(SubmitRefusal::PrivateAddress {
                host: "[fc00::1]".into(),
            }),
            Dest::PrinterLocal => Some(SubmitRefusal::PrivateAddress {
                host: "printer.local".into(),
            }),
            Dest::Mailto | Dest::File | Dest::Javascript => Some(SubmitRefusal::UnsupportedScheme),
            _ => None,
        }
    }
}

/// The confirmation's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Answer {
    Send,
    Cancel,
}

/// The format the action's flags name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Fmt {
    HtmlPost,
    HtmlGet,
    Fdf,
    Xfdf,
    Pdf,
}

impl Fmt {
    fn flags(self) -> u32 {
        match self {
            Fmt::HtmlPost => 1 << 2,
            Fmt::HtmlGet => (1 << 2) | (1 << 3),
            Fmt::Fdf => 0,
            Fmt::Xfdf => (1 << 2) | (1 << 5),
            Fmt::Pdf => 1 << 8,
        }
    }

    fn expected(self) -> SubmitFormat {
        match self {
            Fmt::HtmlPost => SubmitFormat::HtmlPost,
            Fmt::HtmlGet => SubmitFormat::HtmlGet,
            Fmt::Fdf => SubmitFormat::Fdf,
            Fmt::Xfdf => SubmitFormat::Xfdf,
            Fmt::Pdf => SubmitFormat::Pdf,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Action {
    pub trigger: Trigger,
    pub dest: Dest,
    pub format: Fmt,
    pub answer: Answer,
}

/// What the scripted network does for one send.
#[derive(Clone, Debug)]
enum Step {
    Status(u16),
    Redirect(&'static str),
    Network,
}

fn plan(dest: Dest) -> Vec<Step> {
    match dest {
        Dest::RedirectHttp => vec![Step::Redirect("http://forms.example.org/submit")],
        Dest::RedirectPrivate => vec![Step::Redirect("https://192.168.1.1/submit")],
        Dest::Chain1 => vec![Step::Redirect("/one"), Step::Status(200)],
        Dest::Chain2 => vec![
            Step::Redirect("/one"),
            Step::Redirect("/two"),
            Step::Status(200),
        ],
        Dest::Chain3 => vec![
            Step::Redirect("/one"),
            Step::Redirect("/two"),
            Step::Redirect("/three"),
            Step::Status(200),
        ],
        Dest::TooManyRedirects => vec![
            Step::Redirect("/one"),
            Step::Redirect("/two"),
            Step::Redirect("/three"),
            Step::Redirect("/four"),
        ],
        Dest::ServerError => vec![Step::Status(500)],
        Dest::Network => vec![Step::Network],
        _ => vec![Step::Status(200)],
    }
}

/// The scripted transport: it records every address it is asked to reach, so a rule cannot be
/// broken behind the model's back.
struct Scripted {
    steps: Mutex<Vec<Step>>,
    reached: Arc<Mutex<Vec<String>>>,
}

impl SubmitTransport for Scripted {
    fn send(&self, request: &SubmitRequest<'_>) -> Result<SubmitResponse, TransportError> {
        self.reached.lock().unwrap().push(request.url.to_string());
        let step = {
            let mut steps = self.steps.lock().unwrap();
            if steps.is_empty() {
                Step::Network
            } else {
                steps.remove(0)
            }
        };
        match step {
            Step::Status(status) => Ok(SubmitResponse {
                status,
                location: None,
            }),
            Step::Redirect(location) => Ok(SubmitResponse {
                status: 302,
                location: Some(location.to_string()),
            }),
            Step::Network => Err(TransportError::Network),
        }
    }
}

/// Answers every name with a private address: DNS rebinding, deterministically and offline.
struct Rebinding;

impl SubmitLookup for Rebinding {
    fn resolve(&self, _: &str, port: u16) -> std::io::Result<Vec<SocketAddr>> {
        Ok(vec![
            format!("127.0.0.1:{port}").parse().unwrap(),
            format!("169.254.169.254:{port}").parse().unwrap(),
        ])
    }
}

pub struct Session {
    doc: EditDoc,
    dir: PathBuf,
    bug: Option<String>,
    reached: Arc<Mutex<Vec<String>>>,
    /// The form's values, the history length, revision and state mark as opened.
    fields: Vec<(String, Value)>,
    history: usize,
    revision: u64,
    mark: u64,
    /// Whether anything was sent over the network by this suite (it must never be without Send).
    sent_any: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Reply {
    /// "refused" or "confirm".
    pub decision: String,
    /// The refusal's reason when refused.
    pub reason: Option<String>,
    pub outcome: Option<String>,
    pub status: Option<u16>,
    pub host: Option<String>,
    /// The URLs the scripted transport was asked to reach.
    pub reached: Vec<String>,
    pub history: usize,
    pub revision: u64,
    pub mark: u64,
    pub fields_unchanged: bool,
}

fn fixture() -> Vec<u8> {
    common::pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R 6 0 R] >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Annots [4 0 R 5 0 R 6 0 R] >>".into(),
        "<< /FT /Tx /T (name) /V (Ada) /Type /Annot /Subtype /Widget /Rect [10 10 100 30] /P 3 0 R >>".into(),
        "<< /FT /Btn /T (agree) /V /Yes /Type /Annot /Subtype /Widget /Rect [10 40 30 60] /P 3 0 R /AP << /N << /Yes 7 0 R /Off 7 0 R >> >> >>".into(),
        "<< /FT /Btn /T (send) /Ff 65536 /Type /Annot /Subtype /Widget /Rect [10 70 100 90] /P 3 0 R >>".into(),
        "<< /Length 0 >>\nstream\n\nendstream".into(),
    ])
}

fn field_values(doc: &EditDoc) -> Vec<(String, Value)> {
    forms::fields(doc)
        .into_iter()
        .map(|f| (f.name, f.value))
        .collect()
}

fn reason(refusal: &SubmitRefusal) -> &'static str {
    match refusal {
        SubmitRefusal::Automatic { .. } => "auto",
        SubmitRefusal::Unencrypted { .. } => "http",
        SubmitRefusal::PrivateAddress { .. } => "private",
        SubmitRefusal::UnsupportedScheme => "scheme",
    }
}

fn outcome_name(outcome: &SubmitOutcome) -> String {
    match outcome {
        SubmitOutcome::Sent { .. } => "sent".into(),
        SubmitOutcome::HttpError { .. } => "http_error".into(),
        SubmitOutcome::Unencrypted { .. } => "unencrypted".into(),
        SubmitOutcome::PrivateAddress { .. } => "private".into(),
        SubmitOutcome::NetworkError { .. } => "network".into(),
        SubmitOutcome::BrowserBlocked { .. } => "browser_blocked".into(),
    }
}

pub struct SessionHost;

impl Host for SessionHost {
    type App = Session;
    type Action = Action;
    type Reply = Reply;
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Session, Failure> {
        let dir = common::trial_dir(ctx, "submit")?;
        let file = dir.join("form.pdf");
        common::ok("tmp", std::fs::write(&file, fixture()))?;
        let bytes = common::ok("open", reader_ops::Bytes::open(&file))?;
        let doc = common::ok("open", edit::open(Arc::new(bytes), None, Some(&file)))?;
        Ok(Session {
            fields: field_values(&doc),
            history: doc.history().len(),
            revision: doc.revision(),
            mark: doc.state_mark(),
            doc,
            dir,
            bug: ctx.bug.clone(),
            reached: Arc::new(Mutex::new(Vec::new())),
            sent_any: 0,
        })
    }

    fn act(&self, app: &mut Session, action: Action, _ctx: &HostCtx) -> Result<Reply, Failure> {
        app.reached.lock().unwrap().clear();
        let url = action.dest.url();
        let mut user_initiated = action.trigger.user_initiated();
        // The planted bugs bend one rule each; the model always expects the true behaviour.
        let bug = app.bug.as_deref();
        if bug == Some(BUG_AUTO) && !user_initiated {
            user_initiated = true;
        }
        // The planted bug: a plain http address is sent instead of refused.
        if bug == Some(BUG_HTTP) && action.dest == Dest::Http {
            let prepared = PreparedSubmit {
                url: "https://forms.example.org/submit".into(),
                display_url: "https://forms.example.org/submit".into(),
                host: "forms.example.org".into(),
                format: action.format.expected(),
                method: "POST",
                content_type: Some("application/x-www-form-urlencoded"),
                body: Vec::new(),
                whole_document: false,
                fields: Vec::new(),
            };
            let scripted = Scripted {
                steps: Mutex::new(vec![Step::Status(200)]),
                reached: app.reached.clone(),
            };
            let out = submit::send_submit_with(&prepared, &scripted);
            app.sent_any += 1;
            let reached = app.reached.lock().unwrap().clone();
            return Ok(Reply {
                decision: "confirm".into(),
                reason: None,
                outcome: Some(outcome_name(&out)),
                status: Some(200),
                host: Some(prepared.host),
                reached,
                history: app.doc.history().len() - app.history,
                revision: app.doc.revision() - app.revision,
                mark: app.doc.state_mark() - app.mark,
                fields_unchanged: field_values(&app.doc) == app.fields,
            });
        }
        let decision = common::ok(
            "prepare",
            submit::prepare_submit(&app.doc, url, &[], action.format.flags(), user_initiated),
        )?;
        let (decision_name, reason_value, outcome, status, host) = match decision {
            SubmitDecision::Refused(refusal) => (
                "refused".to_string(),
                Some(reason(&refusal).to_string()),
                None,
                None,
                refusal.host().map(str::to_string),
            ),
            SubmitDecision::Confirm(prepared) => {
                expect_eq!("format", prepared.format, action.format.expected());
                expect_eq!(
                    "whole-document",
                    prepared.whole_document,
                    action.format == Fmt::Pdf
                );
                if action.answer == Answer::Cancel {
                    (
                        "confirm".to_string(),
                        None,
                        None,
                        None,
                        Some(prepared.host.clone()),
                    )
                } else {
                    {
                        let out = if action.dest == Dest::Rebinding {
                            let transport = UreqTransport::new(Arc::new(Rebinding));
                            submit::send_submit_with(&prepared, &transport)
                        } else {
                            let scripted = Scripted {
                                steps: Mutex::new(plan(action.dest)),
                                reached: app.reached.clone(),
                            };
                            let out = submit::send_submit_with(&prepared, &scripted);
                            if bug == Some(BUG_PRIVATE)
                                && matches!(out, SubmitOutcome::PrivateAddress { .. })
                            {
                                SubmitOutcome::Sent {
                                    host: prepared.host.clone(),
                                    status: 200,
                                }
                            } else {
                                out
                            }
                        };
                        if matches!(
                            out,
                            SubmitOutcome::Sent { .. } | SubmitOutcome::HttpError { .. }
                        ) {
                            app.sent_any += 1;
                        }
                        let status = match &out {
                            SubmitOutcome::Sent { status, .. }
                            | SubmitOutcome::HttpError { status, .. } => Some(*status),
                            _ => None,
                        };
                        (
                            "confirm".to_string(),
                            None,
                            Some(outcome_name(&out)),
                            status,
                            Some(out.host().to_string()),
                        )
                    }
                }
            }
        };
        let reached = app.reached.lock().unwrap().clone();
        let fields_unchanged = field_values(&app.doc) == app.fields;
        let reply = Reply {
            decision: decision_name,
            reason: reason_value,
            outcome,
            status,
            host,
            reached,
            history: app.doc.history().len() - app.history,
            revision: app.doc.revision() - app.revision,
            mark: app.doc.state_mark() - app.mark,
            fields_unchanged,
        };
        let _ = &app.dir;
        Ok(reply)
    }

    fn close(&self, app: Session, _ctx: &HostCtx) {
        let _ = std::fs::remove_dir_all(&app.dir);
    }
}

/// What the model expects of one action: the decision, and the outcome when send was confirmed.
fn expected(action: Action) -> (&'static str, Option<&'static str>) {
    if action.dest.prepared_refusal().is_some() {
        return ("refused", None);
    }
    if !action.trigger.user_initiated() {
        return ("refused", None);
    }
    if action.answer == Answer::Cancel {
        return ("confirm", None);
    }
    let outcome = match action.dest {
        Dest::Public | Dest::Chain1 | Dest::Chain2 | Dest::Chain3 => "sent",
        Dest::RedirectHttp => "unencrypted",
        Dest::RedirectPrivate | Dest::Rebinding => "private",
        Dest::TooManyRedirects | Dest::Network => "network",
        Dest::ServerError => "http_error",
        _ => "sent",
    };
    ("confirm", Some(outcome))
}

pub struct SubmitTest;

impl Test for SubmitTest {
    type State = ();
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "submit".into(),
            description: Some("Form submits: trigger, destination, format and answer, with the network scripted; nothing leaves without Send, from an automatic trigger, over http or to a private address, and no field, undo history or clean state changes".into()),
            max_steps: Some(3),
            bug: Some(BUG_HTTP.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, SessionHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Action>> {
        let mut c = Vec::new();
        let dests = [
            Dest::Public,
            Dest::Http,
            Dest::Localhost,
            Dest::Loopback,
            Dest::LoopbackShort,
            Dest::Lan10,
            Dest::Lan172,
            Dest::Lan192,
            Dest::LinkLocal,
            Dest::V6Loopback,
            Dest::V6Unique,
            Dest::PrinterLocal,
            Dest::Mailto,
            Dest::File,
            Dest::Javascript,
            Dest::Rebinding,
            Dest::RedirectHttp,
            Dest::RedirectPrivate,
            Dest::Chain1,
            Dest::Chain2,
            Dest::Chain3,
            Dest::TooManyRedirects,
            Dest::ServerError,
            Dest::Network,
        ];
        for trigger in [
            Trigger::Click,
            Trigger::Open,
            Trigger::PageOpen,
            Trigger::PageClose,
            Trigger::Timer,
            Trigger::Focus,
            Trigger::Blur,
            Trigger::Hover,
        ] {
            for dest in dests {
                for format in [Fmt::HtmlPost, Fmt::HtmlGet, Fmt::Fdf, Fmt::Xfdf, Fmt::Pdf] {
                    for answer in [Answer::Send, Answer::Cancel] {
                        let weight = if trigger == Trigger::Click { 4 } else { 1 };
                        c.push(
                            Choice::exact(Action {
                                trigger,
                                dest,
                                format,
                                answer,
                            })
                            .weight(weight),
                        );
                    }
                }
            }
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Action) -> Result<(), Failure> {
        w.send(HOST, action);
        Ok(())
    }

    fn reply(
        &self,
        _w: &mut World<'_, ()>,
        sent: &Sent,
        reply: serde_json::Value,
    ) -> Result<(), Failure> {
        let action: Action = sent.decode()?;
        let reply: Reply =
            serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        let (decision, outcome) = expected(action);
        expect_eq!("decision", reply.decision.as_str(), decision);
        if let Some(reason) = action.dest.prepared_refusal().as_ref().map(reason) {
            expect_eq!("refusal-reason", reply.reason.as_deref(), Some(reason));
        }
        if !action.trigger.user_initiated() && action.dest.prepared_refusal().is_none() {
            expect_eq!("automatic-reason", reply.reason.as_deref(), Some("auto"));
        }
        expect_eq!("outcome", reply.outcome.as_deref(), outcome);
        if action.dest == Dest::ServerError
            && action.trigger.user_initiated()
            && action.answer == Answer::Send
        {
            expect_eq!("status", reply.status, Some(500));
        }
        if outcome == Some("sent") {
            expect_eq!("status", reply.status, Some(200));
        }
        // Nothing is ever sent over http or to a local or private address, including a redirect:
        // every address the transport was asked to reach is a valid public https one.
        for url in &reply.reached {
            if check_submit_url(url).is_err() {
                return Err(Failure::assert(
                    "refused-destination-not-reached",
                    format!("the transport was asked to reach {url}"),
                ));
            }
        }
        // A submit with no Send confirmation (or a refusal) reaches nothing.
        if decision == "refused" || action.answer == Answer::Cancel {
            expect_eq!("nothing-sent", reply.reached.is_empty(), true);
            expect_eq!("no-outcome", reply.outcome.is_some(), false);
        }
        // Sending is not saving: no history, revision, mark or field moved.
        expect_eq!("history-unchanged", reply.history, 0);
        expect_eq!("fields-unchanged", reply.fields_unchanged, true);
        // A revision and mark were captured at open; the reply carries them (0 as opened).
        expect_eq!("revision-unchanged", reply.revision, 0);
        expect_eq!("mark-unchanged", reply.mark, 0);
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(SubmitTest)]
}
