//! Our own eSCL (AirScan, Mopria) client, pure Rust: discovery over DNS-SD (`_uscan._tcp`),
//! capabilities, status, and jobs page by page (`POST ScanJobs`, `GET NextDocument` until `404`).
//! Nearly every networked scanner made since about 2018 speaks it, and it hands over the
//! scanner's own JPEG, so a page needs no re-encoding.
//!
//! Behaviour learnt from real devices (sane-airscan's notes, read for behaviour only, and the
//! traffic ImageCaptureCore sends): status is read before the first `NextDocument` (some HP
//! devices keep a job pending until then); `503` means "not yet", retried a second apart up to 30
//! times; some send `404` or `410` meaning "not yet" too, so a `404` while the job is still
//! processing is retried; `Location`'s host isn't trusted (broken IPv6 hosts), only its path; an
//! empty feeder may show as a jam or not at all, so the feeder's state is read before a job and a
//! job that ends with no page is an empty feeder.

#[cfg(target_os = "macos")]
mod dnssd_macos;
#[cfg(windows)]
mod dnssd_windows;
mod http;
mod mdns;
mod xml;

use crate::*;
use http::{Timeouts, Url};
use std::time::Duration;
use xml::El;

/// Control endpoints' XML: kilobytes; 1 MiB is far past any real one.
const CONTROL: Timeouts = Timeouts { connect: Duration::from_secs(5), answer: Duration::from_secs(20), max_body: 1 << 20 };
/// A page at 600 dpi on a slow scanner, its body streamed as it scans: a JPEG of an A3 colour
/// page at 600 dpi is tens of megabytes; 128 MiB is past any.
const PAGE: Timeouts = Timeouts { connect: Duration::from_secs(5), answer: Duration::from_secs(300), max_body: 128 << 20 };
const RETRIES: u32 = 30;

/// eSCL scanners on the network (and, on Linux, USB ones that ipp-usb exposes).
pub struct Backend {
    retry: Duration,
}

impl Default for Backend {
    fn default() -> Self {
        Self { retry: Duration::from_secs(1) }
    }
}

impl Backend {
    pub fn new() -> Self {
        Self::default()
    }

}

impl crate::Backend for Backend {
    fn name(&self) -> &'static str {
        "escl"
    }

    fn discover(&self, timeout: Duration, cancel: &Cancel, found: &mut dyn FnMut(DeviceInfo)) -> Result<()> {
        mdns::discover(timeout, cancel, found)
    }

    fn open(&self, id: &DeviceId) -> Result<Box<dyn Device>> {
        let url = Url::parse(id.key())?;
        let info = DeviceInfo { id: id.clone(), name: url.host.clone(), connection: Connection::Network, uuid: None, address: Some(url.host.clone()) };
        let mut d = Escl { info, url, retry: self.retry, caps: None };
        // Its name and uuid from the device itself (also when it wasn't discovered here).
        let (_, el) = d.capabilities_el()?;
        if let Some(n) = el.text_at(&["MakeAndModel"]).filter(|n| !n.is_empty()) {
            d.info.name = n.to_string();
        }
        d.info.uuid = el.text_at(&["UUID"]).filter(|u| !u.is_empty()).map(str::to_string);
        Ok(Box::new(d))
    }
}

/// The eSCL scanner at `address` ("192.168.1.5", "printer.local:8080", "http://host/eSCL"),
/// checked by reading its capabilities: for adding a scanner by hand.
pub fn probe(address: &str) -> Result<DeviceInfo> {
    let a = address.trim();
    let candidates: Vec<String> = if a.starts_with("http://") || a.starts_with("https://") {
        let u = Url::parse(a)?;
        if u.path.is_empty() { vec![format!("{}/eSCL", u.to_url()), format!("{}/escl", u.to_url())] } else { vec![u.to_url()] }
    } else {
        let host = if a.parse::<std::net::Ipv6Addr>().is_ok() { format!("[{a}]") } else { a.to_string() };
        vec![format!("http://{host}/eSCL"), format!("http://{host}/escl")]
    };
    let mut last = Error::new(ErrorKind::NotFound, format!("no eSCL scanner at {a}"));
    for c in candidates {
        match crate::Backend::open(&Backend::new(), &DeviceId::new("escl", &Url::parse(&c)?.to_url())) {
            Ok(d) => return Ok(d.info().clone()),
            Err(e) if e.kind == ErrorKind::Offline => return Err(e),
            Err(e) => last = e,
        }
    }
    Err(last)
}

struct Escl {
    info: DeviceInfo,
    url: Url,
    retry: Duration,
    caps: Option<(Capabilities, Option<SourceCaps>, String)>,
}

impl Escl {
    fn get(&self, path: &str, cancel: &Cancel) -> Result<El> {
        let r = http::request(&self.url, "GET", &format!("{}/{path}", self.url.path), None, CONTROL, cancel, &mut |_| {})?;
        if r.status != 200 {
            return Err(Error::new(ErrorKind::Failed, format!("{}: {path} answered {}", self.info.name, r.status)));
        }
        El::parse(&r.body).ok_or_else(|| Error::new(ErrorKind::Failed, format!("{}: {path} isn't XML", self.info.name)))
    }

    fn capabilities_el(&mut self) -> Result<(Capabilities, El)> {
        let el = self.get("ScannerCapabilities", &Cancel::new()).map_err(|e| if e.kind == ErrorKind::Failed { Error::new(ErrorKind::NotFound, e.message) } else { e })?;
        let capacity = el.text_at(&["Adf", "FeederCapacity"]).and_then(|v| v.parse().ok());
        let mut sources = Vec::new();
        if let Some(p) = el.at(&["Platen", "PlatenInputCaps"]) {
            sources.push(xml::source_caps(Source::Flatbed, p, false, None));
        }
        let duplex_el = el.at(&["Adf", "AdfDuplexInputCaps"]);
        let duplex_caps = duplex_el.map(|d| xml::source_caps(Source::Feeder, d, true, capacity));
        if let Some(a) = el.at(&["Adf", "AdfSimplexInputCaps"]).or(duplex_el) {
            let mut opts = Vec::new();
            el.all("AdfOption", &mut opts);
            let duplex = duplex_el.is_some() || opts.iter().any(|o| o.text.trim() == "Duplex");
            sources.push(xml::source_caps(Source::Feeder, a, duplex, capacity));
        }
        let caps = Capabilities { sources };
        let version = el.text_at(&["Version"]).filter(|v| !v.is_empty()).unwrap_or("2.0").to_string();
        self.caps = Some((caps.clone(), duplex_caps, version));
        Ok((caps, el))
    }

    fn caps(&mut self) -> Result<(Capabilities, Option<SourceCaps>, String)> {
        match &self.caps {
            Some(c) => Ok(c.clone()),
            None => self.capabilities_el().map(|_| self.caps.clone().expect("just read")),
        }
    }

    /// The scanner's status, the feeder's and, for job `job`, whether it's still going.
    fn status_of(&self, job: Option<&str>, cancel: &Cancel) -> Result<(State, Option<Feeder>, JobState)> {
        let el = self.get("ScannerStatus", cancel)?;
        let (state, feeder) = xml::status(&el);
        let mut infos = Vec::new();
        el.all("JobInfo", &mut infos);
        let job = job.and_then(|j| j.rsplit('/').next()).and_then(|id| infos.into_iter().find(|i| i.text_at(&["JobUri"]).is_some_and(|u| u.trim_end_matches('/').ends_with(id))));
        let js = match job {
            Some(i) => {
                let mut reasons = Vec::new();
                i.all("JobStateReason", &mut reasons);
                JobState {
                    going: matches!(i.text_at(&["JobState"]), Some("Processing" | "Pending")) || i.text_at(&["ImagesToTransfer"]).and_then(|n| n.parse::<u32>().ok()).is_some_and(|n| n > 0),
                    reasons: reasons.iter().map(|r| r.text.trim().to_string()).collect(),
                }
            }
            None => JobState::default(),
        };
        Ok((state, feeder, js))
    }

    /// Why a job stopped, from what the scanner says about its paper.
    fn paper_error(&self, feeder: Option<Feeder>, job: &JobState, pages: u32) -> Option<Error> {
        let has = |w: &str| job.reasons.iter().any(|r| r.contains(w));
        let name = &self.info.name;
        let after = if pages > 0 { format!(" after page {pages}") } else { String::new() };
        match feeder {
            Some(Feeder::Jam) => Some(Error::new(ErrorKind::PaperJam, format!("paper jam in {name}'s feeder{after}"))),
            Some(Feeder::DoubleFeed) => Some(Error::new(ErrorKind::DoubleFeed, format!("two sheets may have fed together in {name}{after}"))),
            Some(Feeder::CoverOpen) => Some(Error::new(ErrorKind::CoverOpen, format!("{name}'s cover is open"))),
            _ if has("Multipick") => Some(Error::new(ErrorKind::DoubleFeed, format!("two sheets may have fed together in {name}{after}"))),
            _ if has("Jam") => Some(Error::new(ErrorKind::PaperJam, format!("paper jam in {name}'s feeder{after}"))),
            _ => None,
        }
    }

    fn delete(&self, job: &str) {
        let _ = http::request(&self.url, "DELETE", job, None, CONTROL, &Cancel::new(), &mut |_| {});
    }
}

#[derive(Default)]
struct JobState {
    going: bool,
    reasons: Vec<String>,
}

impl Device for Escl {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn capabilities(&mut self) -> Result<Capabilities> {
        self.capabilities_el().map(|(c, _)| c)
    }

    fn status(&mut self) -> Result<Status> {
        let has_feeder = self.caps()?.0.source(Source::Feeder).is_some();
        let (state, feeder, _) = self.status_of(None, &Cancel::new())?;
        Ok(Status { state, feeder: has_feeder.then(|| feeder.unwrap_or(Feeder::Unknown)) })
    }

    fn scan(&mut self, settings: &Settings, cancel: &Cancel, sink: &mut dyn FnMut(Event)) -> Result<Done> {
        let name = self.info.name.clone();
        let (caps, duplex_caps, version) = self.caps()?;
        let feeder_caps = caps.source(settings.source).ok_or_else(|| Error::new(ErrorKind::Unsupported, format!("{name} has no {}", if settings.source == Source::Feeder { "document feeder" } else { "glass" })))?;
        let feeder = settings.source == Source::Feeder;
        if feeder && settings.duplex && !feeder_caps.duplex {
            return Err(Error::new(ErrorKind::Unsupported, format!("{name} scans one side of a sheet only")));
        }
        // Use the scanner's duplex input profile when scanning duplex: many feeders support a
        // narrower set of resolutions, colour modes, or page bounds in duplex than in simplex.
        let src = if feeder && settings.duplex {
            duplex_caps.as_ref().unwrap_or(feeder_caps)
        } else {
            feeder_caps
        };
        let dpi = src.resolutions.iter().copied().min_by_key(|r| r.abs_diff(settings.dpi)).unwrap_or(settings.dpi);
        if dpi != settings.dpi {
            sink(Event::Warning(Warning { kind: WarningKind::SettingChanged, message: format!("{name} scans at {dpi} dpi, not {}", settings.dpi) }));
        }
        // Black and white comes as grey and is thresholded after: most scanners give one bit a
        // pixel only as PDF or TIFF, and our threshold beats theirs on uneven paper.
        let want = if settings.colour == ColourMode::Colour { ColourMode::Colour } else { ColourMode::Grey };
        let mode = if src.colour_modes.contains(&want) || src.colour_modes.is_empty() { want } else { src.colour_modes[0] };
        let colour = if mode == ColourMode::Colour { "RGB24" } else { "Grayscale8" };
        let mut area = settings.size.unwrap_or(src.max_size);
        if src.max_size.w > 0.0 && src.max_size.h > 0.0 {
            area = Size { w: area.w.min(src.max_size.w), h: area.h.min(src.max_size.h) };
        }

        let (state, feeder_state, _) = self.status_of(None, cancel)?;
        if feeder {
            if let Some(e) = self.paper_error(feeder_state, &JobState::default(), 0) {
                return Err(e);
            }
            if feeder_state == Some(Feeder::Empty) {
                return Err(Error::new(ErrorKind::NoPaper, format!("{name}'s feeder is empty")));
            }
        }
        let body = xml::scan_settings(&version, settings, dpi, area, colour);
        let r = http::request(&self.url, "POST", &format!("{}/ScanJobs", self.url.path), Some(("text/xml", body.as_bytes())), CONTROL, cancel, &mut |_| {})?;
        let job = match r.status {
            200 | 201 => r.header("Location").map(|l| job_path(l, &self.url.path)).filter(|p| http::path_ok(p)).ok_or_else(|| Error::new(ErrorKind::Failed, format!("{name} started a job without saying where (or where it said isn't a path)")))?,
            409 | 503 => {
                let (_, f, _) = self.status_of(None, cancel)?;
                return Err(match f {
                    Some(Feeder::Empty) if feeder => Error::new(ErrorKind::NoPaper, format!("{name}'s feeder is empty")),
                    _ => self.paper_error(f, &JobState::default(), 0).filter(|_| feeder).unwrap_or_else(|| Error::new(ErrorKind::Busy, format!("{name} is busy{}", if state == State::Busy { " with another job" } else { "" }))),
                });
            }
            s => return Err(Error::new(ErrorKind::Failed, format!("{name} refused the scan ({s}): {}", String::from_utf8_lossy(&r.body).chars().take(200).collect::<String>()))),
        };
        // HP: a job stays pending until its status is read.
        let _ = self.status_of(Some(&job), cancel);

        let mut pages = 0u32;
        let mut retries = 0u32;
        let result = loop {
            if cancel.is_cancelled() {
                break Err(Error::cancelled());
            }
            let side = if feeder && settings.duplex && pages % 2 == 1 { Side::Back } else { Side::Front };
            let page = pages;
            let r = http::request(&self.url, "GET", &format!("{job}/NextDocument"), None, PAGE, cancel, &mut |status| {
                if status == 200 {
                    sink(Event::PageStarted { page, side });
                }
            });
            let r = match r {
                Ok(r) => r,
                Err(e) => break Err(e),
            };
            match r.status {
                200 => {
                    retries = 0;
                    let image = match Image::jpeg(r.body) {
                        Some(i) => i,
                        None => break Err(Error::new(ErrorKind::Failed, format!("{name} sent page {} in a format other than JPEG", page + 1))),
                    };
                    sink(Event::Page(Page { page, side, image, dpi: [dpi as f32; 2], blank: None }));
                    pages += 1;
                }
                503 if retries < RETRIES => {
                    retries += 1;
                    if cancel.sleep(self.retry) {
                        break Err(Error::cancelled());
                    }
                }
                404 | 410 => {
                    let (_, f, js) = self.status_of(Some(&job), cancel)?;
                    // The feeder's state says nothing about a scan from the glass.
                    if let Some(e) = self.paper_error(f, &js, pages).filter(|_| feeder) {
                        break Err(e);
                    }
                    if js.going && retries < RETRIES {
                        retries += 1;
                        if cancel.sleep(self.retry) {
                            break Err(Error::cancelled());
                        }
                        continue;
                    }
                    break if pages > 0 {
                        Ok(())
                    } else if feeder {
                        // A job "completed" with no page: the feeder was empty.
                        Err(Error::new(ErrorKind::NoPaper, format!("{name}'s feeder is empty")))
                    } else {
                        Err(Error::new(ErrorKind::Failed, format!("{name} sent no page")))
                    };
                }
                s => {
                    let (_, f, js) = self.status_of(Some(&job), cancel).unwrap_or((State::Unknown, None, JobState::default()));
                    break Err(self.paper_error(f, &js, pages).filter(|_| feeder).unwrap_or_else(|| Error::new(ErrorKind::Failed, format!("{name} failed on page {} ({s})", pages + 1))));
                }
            }
        };
        match result {
            Ok(()) => {
                let d = Done { pages };
                sink(Event::Done(d));
                Ok(d)
            }
            Err(e) => {
                // Stop the scanner (a cancel, or a job that may still hold it).
                if e.kind != ErrorKind::Offline {
                    self.delete(&job);
                }
                Err(e)
            }
        }
    }
}

/// A job's path from its `Location`: only the path is trusted, and a relative one is under the
/// scanner's root.
fn job_path(location: &str, root: &str) -> String {
    let l = location.trim();
    let path = match l.find("://") {
        Some(i) => l[i + 3..].find('/').map_or("/", |p| &l[i + 3 + p..]),
        None => l,
    };
    let path = if path.starts_with('/') { path.to_string() } else { format!("{root}/{path}") };
    path.trim_end_matches('/').to_string()
}
