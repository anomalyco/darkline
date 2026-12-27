//! Sign successive revisions of a form with the CLI's self-signed fixture. Keep each accepted
//! copy independently of the verifier's byte ranges. `--plant-bug` exports the latest document
//! instead of the selected historical revision.

use crate::common::{ok, pdf, trial_dir};
use cms::{
    cert::{CertificateChoices, IssuerAndSerialNumber},
    content_info::{CmsVersion, ContentInfo},
    signed_data::{EncapsulatedContentInfo, SignedData, SignerIdentifier, SignerInfo},
};
use der::{
    Any, Encode, Sequence,
    asn1::{GeneralizedTime, Int, ObjectIdentifier, OctetString},
};
use p256::ecdsa::{DerSignature, SigningKey};
use reader_ops::Bytes;
use reader_ops::edit::{
    self, EditDoc, Op, SaveMode, SaveOptions,
    certificate::{self, Identity, LongTerm, Options, Placement, Source, TimestampServer, Trust},
    forms,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use signature::Signer;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Test, TestInfo, World, expect_eq, g};
use x509_cert::{
    Certificate, TbsCertificate,
    attr::{Attribute, Attributes},
    builder::{Builder, CertificateBuilder, Result as BuildResult, profile::BuilderProfile},
    ext::{
        Extension,
        pkix::{BasicConstraints, ExtendedKeyUsage, KeyUsage, KeyUsages},
    },
    name::Name,
    serial_number::SerialNumber,
    spki::{AlgorithmIdentifierOwned, SubjectPublicKeyInfo, SubjectPublicKeyInfoRef},
    time::Validity,
};

const HOST: &str = "signatures";
const BUG: &str = "signatures-export-latest";
/// Planted via `--bug-name`: encodes `signedAttrs` with a BER indefinite length (`A0 80 ... 00 00`)
/// inside the supposedly valid BER CMS envelope so the verifier rejects it as non-canonical.
const BUG_BER_SIGNED_ATTRS: &str = "signatures-ber-indefinite-signed-attrs";

const OID_SIGNED_DATA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.7.2");
const OID_CONTENT_TYPE: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.3");
const OID_MESSAGE_DIGEST: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.4");
const OID_SIGNING_CERT_V2: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.16.2.47");
const OID_SIGNATURE_TIMESTAMP: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.16.2.14");
const OID_TST_INFO: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.16.1.4");
const OID_TIME_STAMPING: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.8");
const OID_SHA256: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.1");
const OID_ECDSA_SHA256: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.2");
const FIELDS: [&str; 5] = ["Alice", "Bob", "Carol", "Dan", "Eve"];
const PAGE: &str = "20 30 80 90 re f";

fn form() -> Vec<u8> {
    let refs = "5 0 R 6 0 R 7 0 R 8 0 R 9 0 R 10 0 R";
    let mut objects = vec![
        format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{refs}] >> >>"),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 500] /Contents 4 0 R /Annots [{refs}] >>"),
        format!("<< /Length {} >>\nstream\n{PAGE}\nendstream", PAGE.len()),
    ];
    for (i, name) in FIELDS.iter().enumerate() {
        let y = 150 + i * 60;
        objects.push(format!("<< /Type /Annot /Subtype /Widget /P 3 0 R /FT /Sig /T ({name}) /Rect [10 {y} 210 {}] >>", y + 50));
    }
    objects.push(
        "<< /Type /Annot /Subtype /Widget /P 3 0 R /FT /Tx /T (Comment) /Rect [10 100 210 130] /DA (/Helv 11 Tf 0 g)
            /AA << /F << /S /JavaScript /JS (event.value = 'Note: ' + event.value;) >>
                   /V << /S /JavaScript /JS (if (event.value == 'Require') this.getField('Comment').required = true;) >> >> >>".into(),
    );
    pdf(&objects)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Sign {
    field: Option<String>,
    certify: Option<u8>,
    pkcs7: bool,
    file: bool,
    trust_fixture: bool,
    archive: bool,
    change: usize,
    #[serde(default)]
    edit: usize,
    #[serde(default)]
    reference: usize,
    /// Bitmask of CMS containers rewritten to BER indefinite length (1..=15; 0 skips BER checks):
    /// bit 0 = outer ContentInfo + [0], bit 1 = SignedData + encapContentInfo,
    /// bit 2 = certificates [0], bit 3 = signerInfos + SignerInfo.
    #[serde(default)]
    ber_mask: u8,
    /// Attach an offline RFC 3161 signature timestamp token (also BER-wrapped with constructed
    /// indefinite-length `eContent`) as `unsignedAttrs [1]` on the repacked signature.
    #[serde(default)]
    ber_timestamp: bool,
    /// Negative BER mutation to check: 0 = tampered signed bytes, 1 = tampered `signedAttrs`,
    /// 2 = reordered `signedAttrs`, 3 = indefinite-length `signedAttrs`, 4 = unclosed `0x80`.
    #[serde(default)]
    ber_mutation: usize,
    /// Also build and verify a standalone `/ETSI.RFC3161` document timestamp PDF in BER.
    #[serde(default)]
    ber_rfc3161: bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Model {
    fields: Vec<String>,
    pkcs7: Vec<bool>,
    certification: Option<u8>,
}

impl Model {
    fn accepts(&self, sign: &Sign) -> bool {
        // This trial has neither a timestamp server nor revocation evidence.
        if sign.archive || sign.certify.is_some_and(|p| !(1..=3).contains(&p) || !self.fields.is_empty()) {
            return false;
        }
        match &sign.field {
            Some(name) => self.certification != Some(1) && !self.fields.contains(name),
            None => self.certification.is_none(),
        }
    }

    fn available(&self) -> Vec<String> {
        FIELDS
            .into_iter()
            .filter(|&name| self.certification != Some(1) && !self.fields.iter().any(|f| f == name))
            .map(String::from)
            .collect()
    }
}

struct Suite;

impl Test for Suite {
    type State = Model;
    type Action = Sign;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Offline approvals and certification, exact signed revisions and detection of changed signed bytes".into()),
            max_steps: Some(5),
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

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Sign>> {
        let n = w.state.fields.len();
        let mut targets = vec![(3, g::constant(None::<String>))];
        for field in FIELDS {
            let used = w.state.fields.iter().any(|f| f == field);
            targets.push((if used { 1 } else { 6 }, g::constant(field)));
        }
        vec![Choice::generated(
            "sign",
            g::object([
                ("field", g::frequency(targets)),
                (
                    "certify",
                    g::frequency(vec![(if n == 0 { 4 } else { 24 }, g::constant(None::<u8>)), (3, g::int(1, 3)), (1, g::constant(4))]),
                ),
                ("pkcs7", g::boolean()),
                ("file", g::boolean()),
                ("trust_fixture", g::boolean()),
                ("archive", g::frequency(vec![(15, g::constant(false)), (1, g::constant(true))])),
                ("change", g::int(0, n as i64 + 1)),
                ("edit", g::int(0, 3)),
                ("reference", g::int(0, 3)),
                ("ber_mask", g::int(1, 15)),
                ("ber_timestamp", g::boolean()),
                ("ber_mutation", g::int(0, 4)),
                ("ber_rfc3161", g::boolean()),
            ]),
        )]
    }

    fn act(&self, w: &mut World<'_, Model>, sign: Sign) -> Result<(), Failure> {
        let accepted = w.state.accepts(&sign);
        if accepted {
            if sign.certify.is_some() {
                w.state.certification = sign.certify;
            }
            let field = sign.field.clone().unwrap_or_else(|| {
                let created = w.state.fields.iter().filter(|f| f.starts_with("Signature")).count();
                format!("Signature{}", created + 1)
            });
            w.state.fields.push(field);
            w.state.pkcs7.push(sign.pkcs7);
        }
        w.send(HOST, (sign, accepted, w.state.clone()));
        Ok(())
    }
}

struct Session {
    dir: PathBuf,
    identity: Identity,
    root: Trust,
    root_with_tsa: Trust,
    tsa_only: Trust,
    tsa: Tsa,
    copies: Vec<Vec<u8>>,
}

fn open(bytes: &[u8]) -> Result<EditDoc, Failure> {
    ok("reopen", edit::open(Arc::new(Bytes::Owned(bytes.to_vec())), None, None))
}

fn check_credential_files(dir: &Path, certificates: &Path) -> Result<(), Failure> {
    let oversized = dir.join("oversized.pem");
    ok("copy-root", fs::copy(certificates, &oversized))?;
    ok(
        "size-root",
        ok(
            "open-root",
            fs::OpenOptions::new().write(true).open(&oversized),
        )?
        .set_len((16 << 20) + 1),
    )?;
    for (path, error) in [
        (dir, "not a regular file"),
        (oversized.as_path(), "exceeds 16 MiB"),
    ] {
        for (label, result) in [
            (
                "pkcs12-input",
                Source::Pkcs12(path.into()).identities("").map(drop),
            ),
            (
                "pem-input",
                Source::Pem {
                    certificates: path.into(),
                    key: None,
                }
                .identities("")
                .map(drop),
            ),
            (
                "private-key-input",
                Source::Pem {
                    certificates: certificates.into(),
                    key: Some(path.into()),
                }
                .identities("")
                .map(drop),
            ),
            ("signer-root-input", Trust::new(Some(path), None).map(drop)),
            (
                "timestamp-root-input",
                Trust::default().with_timestamp_root(Some(path)).map(drop),
            ),
            (
                "timestamp-server-root-input",
                TimestampServer::new("http://timestamp.invalid", Some(path)).map(drop),
            ),
        ] {
            expect_eq!(
                label,
                result.is_err_and(|e| e.to_string().contains(error)),
                true
            );
        }
    }
    Ok(())
}

impl Host for Suite {
    type App = Session;
    type Action = (Sign, bool, Model);
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Session, Failure> {
        let certificates = Path::new(env!("CARGO_MANIFEST_DIR")).join("../apps/cli/tests/fixtures/signing/test.pem");
        let dir = trial_dir(ctx, HOST)?;
        check_credential_files(&dir, &certificates)?;
        let tsa = Tsa::new()?;
        let tsa_root = dir.join("tsa-root.der");
        ok("write-tsa-root", fs::write(&tsa_root, &tsa.root_der))?;
        let root = ok("fixture-root", Trust::new(Some(&certificates), None))?;
        let root_with_tsa = ok("fixture-tsa-root", Trust::new(Some(&certificates), Some(&tsa_root)))?;
        let tsa_only = ok("tsa-root", Trust::default().with_timestamp_root(Some(&tsa_root)))?;
        let source = Source::Pem { certificates, key: None };
        let identity = ok("identity", source.identities(""))?.pop().ok_or_else(|| Failure::assert("identity", "missing fixture"))?;
        Ok(Session { dir, identity, root, root_with_tsa, tsa_only, tsa, copies: vec![form()] })
    }

    fn act(&self, app: &mut Session, (sign, accepted, model): Self::Action, ctx: &HostCtx) -> Result<(), Failure> {
        // Optional independently produced examples exercise historical timestamps
        // without putting an online timestamp service on the replay path.
        if let Some(dir) = std::env::var_os("READER_SIGNATURE_REFERENCES") {
            check_reference(Path::new(&dir), sign.reference)?;
        }
        let n = app.copies.len();
        let base = &app.copies[n - 1];
        let doc = open(base)?;
        let reason = format!("Approval {n}");
        let evidence = LongTerm { crls: vec![], ocsps: vec![], archive: true };
        let options = Options {
            identity: &app.identity,
            pin: None,
            timestamp: None,
            long_term: sign.archive.then_some(&evidence),
            pkcs7: sign.pkcs7,
            certify: sign.certify,
            placement: sign.field.map_or(Placement::Invisible, Placement::Field),
            appearance: None,
            show_details: false,
            reason: &reason,
            location: "",
            contact: "",
        };
        let bytes = if sign.file {
            let path = app.dir.join(format!("{n}.pdf"));
            let result = certificate::sign_copy(doc, &path, options);
            if !accepted {
                expect_eq!("refused-copy", result.is_err(), true);
                expect_eq!("not-published", path.exists(), false);
                return Ok(());
            }
            let (field, length) = ok("sign-copy", result)?;
            let bytes = ok("read-copy", fs::read(path))?;
            expect_eq!("copy-length", length, bytes.len() as u64);
            expect_eq!("copy-field", field, model.fields[n - 1]);
            bytes
        } else {
            let result = certificate::sign_bytes(doc, options);
            if !accepted {
                expect_eq!("refused-download", result.is_err(), true);
                return Ok(());
            }
            ok("sign-bytes", result)?
        };
        expect_eq!("incremental", bytes.starts_with(base), true);
        app.copies.push(bytes);
        let latest = &app.copies[n];
        if let Some(level) = model.certification {
            check_edit(latest, level, sign.edit)?;
        }
        let doc = open(latest)?;
        expect_eq!("certification", forms::certification(&doc), model.certification);
        expect_eq!("available-fields", certificate::unsigned_fields(&doc), model.available());
        app.check(&doc, &model, sign.trust_fixture, None, ctx.bug.as_deref() == Some(BUG))?;
        check_redrawn(latest, &model)?;
        if sign.ber_mask != 0 {
            let bug_ber = ctx.bug.as_deref() == Some(BUG_BER_SIGNED_ATTRS);
            app.check_ber_detached(
                latest,
                &model.fields[n - 1],
                sign.pkcs7,
                sign.trust_fixture,
                sign.ber_mask,
                sign.ber_timestamp,
                sign.ber_mutation,
                bug_ber,
            )?;
            if sign.ber_rfc3161 {
                app.check_ber_rfc3161(sign.ber_mask, sign.ber_mutation, bug_ber)?;
            }
        }

        // Change a single digit without shifting offsets. The page affects all signatures;
        // a reason affects that revision and those following it, never earlier ones.
        let marker = if sign.change == 0 { PAGE.to_string() } else { format!("Approval {}", sign.change.min(n)) };
        let mut changed = latest.clone();
        let start =
            changed.windows(marker.len()).position(|w| w == marker.as_bytes()).ok_or_else(|| Failure::assert("signed-text", &marker))?;
        let at = if sign.change == 0 { start } else { start + marker.len() - 1 };
        changed[at] ^= 1;
        app.check(&open(&changed)?, &model, sign.trust_fixture, Some(at), false)
    }

    fn observe(&self, _: &Session, _: &HostCtx) -> Option<()> {
        Some(())
    }
}

impl Session {
    fn check(&self, doc: &EditDoc, model: &Model, trust_fixture: bool, changed: Option<usize>, bug: bool) -> Result<(), Failure> {
        let unchecked = Trust::default();
        let reports = ok("verify", certificate::verify(doc, if trust_fixture { &self.root } else { &unchecked }))?;
        expect_eq!("signature-count", reports.len(), model.fields.len());
        for (i, field) in model.fields.iter().enumerate() {
            let report = reports.iter().find(|r| r.field == *field).ok_or_else(|| Failure::assert("missing-signature", field))?;
            let original = &self.copies[i + 1];
            let affected = changed.is_some_and(|at| at < original.len());
            let v = &report.verification;
            let filter = if model.pkcs7[i] { "adbe.pkcs7.detached" } else { "ETSI.CAdES.detached" };
            expect_eq!("subfilter", report.subfilter.as_deref(), Some(filter));
            expect_eq!("offline-revocation", v.revocation.as_str(), "not_checked");
            expect_eq!("offline-ltv", v.ltv || report.document_timestamp, false);
            expect_eq!("signed-length", report.signed_bytes, Some(original.len() as u64));
            let later = &model.fields[i + 1..];
            expect_eq!("later-revision", report.later_revision, Some(!later.is_empty()));
            expect_eq!("coverage", report.coverage.as_str(), if later.is_empty() { "entire_document" } else { "signed_revision" });
            expect_eq!("trailing-bytes", report.trailing_bytes, Some(0));
            expect_eq!("certifier", report.doc_mdp, if i == 0 { model.certification } else { None });
            expect_eq!("has-changes", report.changes.is_some(), !later.is_empty());
            if let Some(changes) = &report.changes {
                expect_eq!("revision-count", changes.later_revisions, later.len());
                expect_eq!("later-signatures", changes.signatures.len(), later.len());
                expect_eq!("later-fields", later.iter().all(|name| changes.signatures.contains(name)), true);
                expect_eq!(
                    "permissions",
                    changes.permissions.as_str(),
                    if report.doc_mdp.is_some() { "permitted" } else { "unrestricted" }
                );
                expect_eq!("offline-evidence", changes.dss || !changes.document_timestamps.is_empty(), false);
            }
            expect_eq!("content-changed", v.content_changed, Some(affected));
            expect_eq!("integrity", v.integrity.as_str(), if affected { "invalid" } else { "valid" });
            expect_eq!("valid", report.valid(), !affected);
            if affected {
                expect_eq!("changed-unavailable", report.signed_version(doc).is_err(), true);
                continue;
            }
            expect_eq!("signer", v.fingerprint.as_ref(), Some(&self.identity.fingerprint));
            expect_eq!("offline-trust", v.trust.as_str(), if trust_fixture { "trusted" } else { "not_checked" });
            expect_eq!("trust-source", v.trust_reason.as_deref(), trust_fixture.then_some("explicit_root"));
            expect_eq!("offline-timestamp", v.timestamp.as_str(), "absent");
            expect_eq!("reason", report.reason, Some(format!("Approval {}", i + 1)));
            let extracted = if bug { self.copies.last().unwrap().clone() } else { ok("extract", report.signed_version(doc))? };
            expect_eq!("exact-signed-version", extracted == *original, true);
        }
        Ok(())
    }
}

// A later revision that rotates every page through the page-tree node they inherit from,
// or frees the page's content stream (a freed object reads as null in the current
// revision), redraws the page: under a certification that is forbidden.
fn check_redrawn(latest: &[u8], model: &Model) -> Result<(), Failure> {
    let src = ok("source", reader_ops::pdf::Source::open(Arc::new(Bytes::Owned(latest.to_vec())), None, 0))?;
    let prev = src.trailer.startxref.ok_or_else(|| Failure::assert("startxref", "missing"))?;
    let (size, at) = (src.trailer.size, latest.len());
    let tail = |xref: usize| format!("trailer\n<< /Size {size} /Root 1 0 R /Prev {prev} >>\nstartxref\n{xref}\n%%EOF\n");
    let mut rotated = latest.to_vec();
    rotated.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 /Rotate 90 >>\nendobj\n");
    let xref = rotated.len();
    rotated.extend_from_slice(format!("xref\n2 1\n{at:010} 00000 n\r\n{}", tail(xref)).as_bytes());
    let mut freed = latest.to_vec();
    freed.extend_from_slice(format!("xref\n4 1\n0000000000 65535 f\r\n{}", tail(at)).as_bytes());
    for bytes in [rotated, freed] {
        let reports = ok("verify-redrawn", certificate::verify(&open(&bytes)?, &Trust::default()))?;
        expect_eq!("redrawn-count", reports.len(), model.fields.len());
        for report in &reports {
            let changes = report.changes.as_ref().ok_or_else(|| Failure::assert("redrawn-changes", &report.field))?;
            expect_eq!("redrawn-page", changes.page_content, true);
            expect_eq!("redrawn-permissions", changes.permissions.as_str(), if report.doc_mdp.is_some() { "forbidden" } else { "unrestricted" });
        }
    }
    Ok(())
}

// A certification whose /P is present but not 1, 2 or 3 (here 4, written in place of the
// signer's level) grants no edit: not the most permissive level the value is closest to.
fn check_malformed_level(bytes: &[u8], level: u8) -> Result<(), Failure> {
    let written = format!("/TransformParams<</Type/TransformParams/P {level}/");
    let at = bytes.windows(written.len()).position(|w| w == written.as_bytes()).ok_or_else(|| Failure::assert("certification-level", &written))?;
    let mut malformed = bytes.to_vec();
    malformed[at + written.len() - 2] = b'4';
    let mut doc = open(&malformed)?;
    expect_eq!("malformed-level", forms::certification(&doc), Some(1));
    let field = forms::fields(&doc).into_iter().find(|f| f.name == "Comment").ok_or_else(|| Failure::assert("missing-field", "Comment"))?;
    ok("malformed-fill", doc.apply(Op::SetFields { values: vec![(field.field, forms::Value::Text("Accepted".into()))] }))?;
    expect_eq!("malformed-fill-refused", doc.requires_signed_copy(), true);
    Ok(())
}

// Branch from, rather than replace, the live copy. The certification policy
// governs a form fill from P2, but a new comment only from P3.
fn check_edit(bytes: &[u8], level: u8, edit: usize) -> Result<(), Failure> {
    check_malformed_level(bytes, level)?;
    let mut doc = open(bytes)?;
    let annotate = edit == 0;
    let permitted = if annotate {
        let markup = edit::annots::Markup { shape: edit::annots::Shape::Note([260.0, 100.0]), ..Default::default() };
        ok("annotate", doc.apply(Op::AddMarkup { page: 0, markup, id: "review".into(), date: "D:20261220000000Z".into() }))?;
        level == 3
    } else if edit == 1 {
        let field =
            forms::fields(&doc).into_iter().find(|f| f.name == "Comment").ok_or_else(|| Failure::assert("missing-field", "Comment"))?;
        ok("fill", doc.apply(Op::SetFields { values: vec![(field.field, forms::Value::Text("Accepted".into()))] }))?;
        level >= 2
    } else {
        // The format script draws a value; changing a field flag is authoring.
        let value = if edit == 2 { "Accepted" } else { "Require" };
        let fill = reader_js::fill(&mut doc, &[("Comment".into(), forms::Value::Text(value.into()))], &Default::default());
        if level == 1 {
            expect_eq!("read-only-script", fill.is_err(), true);
            return Ok(());
        }
        ok("scripted-fill", fill)?;
        edit == 2
    };
    let result = doc.to_bytes(&SaveOptions { mode: SaveMode::Incremental, ..Default::default() });
    expect_eq!("certified-edit", result.is_ok(), permitted);
    if let Ok(copy) = result {
        expect_eq!("edit-preserves-revision", copy.starts_with(bytes), true);
        let reports = ok("inspect-edits", certificate::verify(&open(&copy)?, &Trust::default()))?;
        let certifier = reports.iter().find(|s| s.doc_mdp.is_some()).ok_or_else(|| Failure::assert("certifier", "absent"))?;
        let changes = certifier.changes.as_ref().ok_or_else(|| Failure::assert("edit-report", "absent"))?;
        expect_eq!("edit-permissions", changes.permissions.as_str(), "permitted");
        expect_eq!("annotated", changes.annotations, annotate);
        expect_eq!("filled", changes.form_fields.iter().any(|f| f == "Comment"), !annotate);
    }
    Ok(())
}

fn check_reference(dir: &Path, index: usize) -> Result<(), Failure> {
    let profile = ["pkcs7", "b-t", "b-lt", "b-lta"][index];
    let root = dir.join("root.pem");
    let trust = ok("reference-trust", Trust::new(Some(&root), Some(&root)))?;
    let bytes = ok("reference-pdf", fs::read(dir.join(format!("{profile}.pdf"))))?;
    let doc = open(&bytes)?;
    let reports = ok("reference-check", certificate::verify(&doc, &trust))?;
    expect_eq!("reference-count", reports.len(), if index == 3 { 2 } else { 1 });
    for report in reports {
        let v = &report.verification;
        expect_eq!("reference-integrity", report.valid(), true);
        expect_eq!("reference-trusted", v.trust.as_str(), "trusted");
        expect_eq!("reference-timestamp", v.timestamp.as_str(), if index == 0 { "absent" } else { "valid" });
        if !report.document_timestamp {
            expect_eq!("reference-ltv", v.ltv, index >= 2);
            expect_eq!("reference-crl", v.revocation == "good", index >= 2);
            expect_eq!("reference-archive", report.changes.as_ref().is_some_and(|c| !c.document_timestamps.is_empty()), index == 3);
        }
        let original = ok("reference-extract", report.signed_version(&doc))?;
        expect_eq!("reference-prefix", bytes.starts_with(&original), true);
    }
    Ok(())
}

struct PlainProfile(Name, Name);

impl BuilderProfile for PlainProfile {
    fn get_issuer(&self, _: &Name) -> Name {
        self.0.clone()
    }

    fn get_subject(&self) -> Name {
        self.1.clone()
    }

    fn build_extensions(
        &self,
        _: SubjectPublicKeyInfoRef<'_>,
        _: SubjectPublicKeyInfoRef<'_>,
        _: &TbsCertificate,
    ) -> BuildResult<Vec<Extension>> {
        Ok(Vec::new())
    }
}

fn build_tsa_cert(
    issuer: Name,
    subject: Name,
    serial: u8,
    key: &SigningKey,
    signer: &SigningKey,
    ca: bool,
) -> Result<(Certificate, Vec<u8>), Failure> {
    let now = SystemTime::now();
    let not_before = ok("tsa-nb", (now - Duration::from_secs(86_400)).try_into())?;
    let not_after = ok("tsa-na", (now + Duration::from_secs(86_400 * 365)).try_into())?;
    let validity = Validity::new(not_before, not_after);
    let public = ok("tsa-spki", SubjectPublicKeyInfo::from_key(key.verifying_key()))?;
    let serial = ok("tsa-serial", SerialNumber::new(&[serial]))?;
    let mut builder = ok("tsa-builder", CertificateBuilder::new(PlainProfile(issuer, subject), serial, validity, public))?;
    ok("tsa-bc", builder.add_extension(&BasicConstraints { ca, path_len_constraint: None }))?;
    if ca {
        ok("tsa-ku", builder.add_extension(&KeyUsage(KeyUsages::KeyCertSign | KeyUsages::CRLSign)))?;
    } else {
        ok("tsa-ku", builder.add_extension(&KeyUsage(KeyUsages::DigitalSignature.into())))?;
        ok("tsa-eku", builder.add_extension((true, &ExtendedKeyUsage(vec![OID_TIME_STAMPING]))))?;
    }
    let cert = ok("tsa-sign-cert", builder.build::<_, DerSignature>(signer))?;
    let der = ok("tsa-cert-der", cert.to_der())?;
    Ok((cert, der))
}

#[derive(Sequence)]
struct TstImprint {
    algorithm: AlgorithmIdentifierOwned,
    hash: OctetString,
}

#[derive(Sequence)]
struct TstInfo {
    version: u8,
    policy: ObjectIdentifier,
    imprint: TstImprint,
    serial: Int,
    time: Any,
}

#[derive(Sequence)]
struct EssCertIdV2 {
    cert_hash: OctetString,
}

#[derive(Sequence)]
struct SigningCertificateV2 {
    certs: Vec<EssCertIdV2>,
}

struct Tsa {
    cert: Certificate,
    der: Vec<u8>,
    key: SigningKey,
    root_der: Vec<u8>,
}

impl Tsa {
    fn new() -> Result<Self, Failure> {
        let root_key = ok("tsa-root-key", SigningKey::from_slice(&[11; 32]))?;
        let root_name: Name = ok("tsa-root-name", "CN=Timestamp Root".parse())?;
        let (_root, root_der) = build_tsa_cert(root_name.clone(), root_name.clone(), 1, &root_key, &root_key, true)?;
        let key = ok("tsa-key", SigningKey::from_slice(&[12; 32]))?;
        let subject: Name = ok("tsa-name", "CN=Timestamp Signer".parse())?;
        let (cert, der) = build_tsa_cert(root_name, subject, 2, &key, &root_key, false)?;
        Ok(Self { cert, der, key, root_der })
    }

    fn token_der(&self, imprint: &[u8]) -> Result<Vec<u8>, Failure> {
        self.token_der_with_serial(imprint, 1)
    }

    fn token_der_with_serial(&self, imprint: &[u8], serial: i32) -> Result<Vec<u8>, Failure> {
        let secs = ok("tsa-now", SystemTime::now().duration_since(UNIX_EPOCH))?.as_secs();
        let gen_time = ok("tsa-time", GeneralizedTime::from_unix_duration(Duration::from_secs(secs)))?;
        let info = TstInfo {
            version: 1,
            policy: ObjectIdentifier::new_unwrap("1.2.3.4"),
            imprint: TstImprint {
                algorithm: AlgorithmIdentifierOwned { oid: OID_SHA256, parameters: None },
                hash: ok("tsa-hash", OctetString::new(imprint.to_vec()))?,
            },
            serial: ok("tsa-serial", Int::try_from(serial))?,
            time: ok("tsa-time-any", Any::encode_from(&gen_time))?,
        };
        let info_der = ok("tsa-info-der", info.to_der())?;
        let digest = ok("tsa-digest", OctetString::new(Sha256::digest(&info_der).to_vec()))?;
        let binding = SigningCertificateV2 {
            certs: vec![EssCertIdV2 { cert_hash: ok("tsa-cert-hash", OctetString::new(Sha256::digest(&self.der).to_vec()))? }],
        };
        let mk_attr = |oid, val| -> Result<Attribute, Failure> {
            Ok(Attribute { oid, values: ok("tsa-attr", vec![val].try_into())? })
        };
        let attrs = ok(
            "tsa-attrs",
            Attributes::try_from(vec![
                mk_attr(OID_CONTENT_TYPE, ok("tsa-ct", Any::encode_from(&OID_TST_INFO))?)?,
                mk_attr(OID_MESSAGE_DIGEST, ok("tsa-md", Any::encode_from(&digest))?)?,
                mk_attr(OID_SIGNING_CERT_V2, ok("tsa-sc", Any::encode_from(&binding))?)?,
            ]),
        )?;
        let attrs_der = ok("tsa-attrs-der", attrs.to_der())?;
        let sig: DerSignature = self.key.sign(&attrs_der);
        let tbs = self.cert.tbs_certificate();
        let digest_alg = AlgorithmIdentifierOwned { oid: OID_SHA256, parameters: None };
        let signer = SignerInfo {
            version: CmsVersion::V1,
            sid: SignerIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
                issuer: tbs.issuer().clone(),
                serial_number: tbs.serial_number().clone(),
            }),
            digest_alg: digest_alg.clone(),
            signed_attrs: Some(attrs),
            signature_algorithm: AlgorithmIdentifierOwned { oid: OID_ECDSA_SHA256, parameters: None },
            signature: ok("tsa-sig", OctetString::new(sig.as_bytes().to_vec()))?,
            unsigned_attrs: None,
        };
        let signed = SignedData {
            version: CmsVersion::V1,
            digest_algorithms: ok("tsa-algs", vec![digest_alg].try_into())?,
            encap_content_info: EncapsulatedContentInfo {
                econtent_type: OID_TST_INFO,
                econtent: Some(ok("tsa-ec", Any::encode_from(&ok("tsa-ec-os", OctetString::new(info_der))?))?),
            },
            certificates: Some(ok("tsa-certs", vec![CertificateChoices::Certificate(self.cert.clone())].try_into())?),
            crls: None,
            signer_infos: ok("tsa-signers", vec![signer].try_into())?,
        };
        let ci = ContentInfo { content_type: OID_SIGNED_DATA, content: ok("tsa-sd", Any::encode_from(&signed))? };
        ok("tsa-ci-der", ci.to_der())
    }
}

#[derive(Clone)]
enum Asn1 {
    Primitive(u8, Vec<u8>),
    Constructed { tag: u8, indefinite: bool, unclosed: bool, children: Vec<Asn1> },
}

impl Asn1 {
    fn parse_partial(bytes: &[u8]) -> Result<(Asn1, &[u8]), Failure> {
        if bytes.len() < 2 {
            return Err(Failure::assert("asn1-parse", "truncated TLV header"));
        }
        let tag = bytes[0];
        if tag & 0x1f == 0x1f {
            return Err(Failure::assert("asn1-parse", "unexpected high tag number"));
        }
        let (len, used) = parse_der_len(&bytes[1..])?;
        let end = 1 + used + len;
        if end > bytes.len() {
            return Err(Failure::assert("asn1-parse", "TLV length exceeds input"));
        }
        let value = &bytes[1 + used..end];
        let rest = &bytes[end..];
        if tag & 0x20 != 0 {
            let mut children = Vec::new();
            let mut cur = value;
            while !cur.is_empty() {
                let (child, rem) = Self::parse_partial(cur)?;
                children.push(child);
                cur = rem;
            }
            Ok((Asn1::Constructed { tag, indefinite: false, unclosed: false, children }, rest))
        } else {
            Ok((Asn1::Primitive(tag, value.to_vec()), rest))
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode_into(&mut out);
        out
    }

    fn encode_into(&self, out: &mut Vec<u8>) {
        match self {
            Asn1::Primitive(tag, value) => {
                out.push(*tag);
                encode_der_len(value.len(), out);
                out.extend_from_slice(value);
            }
            Asn1::Constructed { tag, indefinite, unclosed, children } => {
                let mut body = Vec::new();
                for child in children {
                    child.encode_into(&mut body);
                }
                out.push(*tag);
                if *indefinite {
                    out.push(0x80);
                    out.extend_from_slice(&body);
                    if !*unclosed {
                        out.extend_from_slice(&[0, 0]);
                    }
                } else {
                    encode_der_len(body.len(), out);
                    out.extend_from_slice(&body);
                }
            }
        }
    }

    fn node_mut(&mut self, path: &[usize]) -> Result<&mut Asn1, Failure> {
        let mut node = self;
        for &index in path {
            let Asn1::Constructed { children, .. } = node else {
                return Err(Failure::assert("asn1-path", format!("expected constructed node at {path:?}")));
            };
            node = children.get_mut(index).ok_or_else(|| Failure::assert("asn1-path", format!("missing child {index} at {path:?}")))?;
        }
        Ok(node)
    }

    fn set_indefinite(&mut self, path: &[usize], on: bool, drop_eoc: bool) -> Result<(), Failure> {
        match self.node_mut(path)? {
            Asn1::Constructed { indefinite, unclosed, .. } => {
                *indefinite = on;
                *unclosed = on && drop_eoc;
                Ok(())
            }
            Asn1::Primitive(..) => Err(Failure::assert("asn1-indef", format!("primitive node at {path:?}"))),
        }
    }

    fn apply_cms_ber_mask(&mut self, mask: u8) -> Result<(), Failure> {
        if mask & 1 != 0 {
            self.set_indefinite(&[], true, false)?;
            self.set_indefinite(&[1], true, false)?;
        }
        if mask & 2 != 0 {
            self.set_indefinite(&[1, 0], true, false)?;
            self.set_indefinite(&[1, 0, 2], true, false)?;
        }
        if mask & 4 != 0 {
            self.set_indefinite(&[1, 0, 3], true, false)?;
        }
        if mask & 8 != 0 {
            self.set_indefinite(&[1, 0, 4], true, false)?;
            self.set_indefinite(&[1, 0, 4, 0], true, false)?;
        }
        Ok(())
    }

    fn octet_to_constructed_indefinite(&mut self, path: &[usize]) -> Result<(), Failure> {
        let node = self.node_mut(path)?;
        let value = match node {
            Asn1::Primitive(0x04, v) => v.clone(),
            _ => return Err(Failure::assert("asn1-octet", format!("expected OCTET STRING at {path:?}"))),
        };
        let mid = value.len() / 2;
        let mut children = Vec::new();
        if mid > 0 {
            children.push(Asn1::Primitive(0x04, value[..mid].to_vec()));
        }
        children.push(Asn1::Primitive(0x04, value[mid..].to_vec()));
        *node = Asn1::Constructed { tag: 0x24, indefinite: true, unclosed: false, children };
        Ok(())
    }

    fn flip_last_byte(&mut self) -> Result<(), Failure> {
        match self {
            Asn1::Primitive(_, v) => {
                let last = v.last_mut().ok_or_else(|| Failure::assert("asn1-flip", "empty primitive"))?;
                *last ^= 1;
                Ok(())
            }
            Asn1::Constructed { children, .. } => {
                children.last_mut().ok_or_else(|| Failure::assert("asn1-flip", "empty constructed"))?.flip_last_byte()
            }
        }
    }

    fn attribute_value_mut(&mut self, attrs_path: &[usize], oid: &ObjectIdentifier) -> Result<&mut Asn1, Failure> {
        let Asn1::Constructed { children, .. } = self.node_mut(attrs_path)? else {
            return Err(Failure::assert("asn1-attr", "expected constructed attributes"));
        };
        let attr = children
            .iter_mut()
            .find(|a| {
                let Asn1::Constructed { children, .. } = a else { return false };
                matches!(children.first(), Some(Asn1::Primitive(0x06, v)) if v.as_slice() == oid.as_bytes())
            })
            .ok_or_else(|| Failure::assert("asn1-attr", format!("missing attribute {oid}")))?;
        let Asn1::Constructed { children, .. } = attr else { unreachable!() };
        let Asn1::Constructed { children: vals, .. } = &mut children[1] else {
            return Err(Failure::assert("asn1-attr", "expected attribute values SET"));
        };
        vals.first_mut().ok_or_else(|| Failure::assert("asn1-attr", "empty attribute values SET"))
    }
}

fn parse_der_len(bytes: &[u8]) -> Result<(usize, usize), Failure> {
    let first = *bytes.first().ok_or_else(|| Failure::assert("asn1-len", "empty length"))?;
    if first < 0x80 {
        Ok((usize::from(first), 1))
    } else {
        let count = usize::from(first & 0x7f);
        if count == 0 || 1 + count > bytes.len() || count > 4 {
            return Err(Failure::assert("asn1-len", "invalid DER length"));
        }
        let mut len = 0usize;
        for &b in &bytes[1..1 + count] {
            len = (len << 8) | usize::from(b);
        }
        Ok((len, 1 + count))
    }
}

fn encode_der_len(len: usize, out: &mut Vec<u8>) {
    if len < 0x80 {
        out.push(len as u8);
    } else {
        let bytes = len.to_be_bytes();
        let start = bytes.iter().position(|&b| b != 0).unwrap();
        out.push(0x80 | (bytes.len() - start) as u8);
        out.extend_from_slice(&bytes[start..]);
    }
}

fn hex_decode(text: &[u8]) -> Result<Vec<u8>, Failure> {
    if !text.len().is_multiple_of(2) {
        return Err(Failure::assert("hex", "odd-length hex string"));
    }
    let digit = |b: u8| match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(Failure::assert("hex", "invalid hex digit")),
    };
    let mut out = Vec::with_capacity(text.len() / 2);
    for pair in text.as_chunks::<2>().0 {
        out.push((digit(pair[0])? << 4) | digit(pair[1])?);
    }
    Ok(out)
}

fn hex_encode(bytes: &[u8]) -> Vec<u8> {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = Vec::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(DIGITS[usize::from(b >> 4)]);
        out.push(DIGITS[usize::from(b & 0xf)]);
    }
    out
}

/// Finds the last signature `/Contents <...>` hex payload range (the newest incremental signature).
fn last_contents_hex_range(pdf: &[u8]) -> Result<(usize, usize), Failure> {
    let key = b"/Contents";
    let mut search = 0;
    let mut found = None;
    while let Some(offset) = pdf[search..].windows(key.len()).position(|w| w == key) {
        let mut pos = search + offset + key.len();
        while pos < pdf.len() && pdf[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos < pdf.len() && pdf[pos] == b'<' {
            let start = pos + 1;
            let rel = pdf[start..].iter().position(|&b| b == b'>').ok_or_else(|| Failure::assert("contents", "unclosed hex string"))?;
            let end = start + rel;
            if end - start > 1024 && pdf[start..end].iter().all(u8::is_ascii_hexdigit) {
                found = Some((start, end));
            }
            search = end;
        } else {
            search = pos;
        }
    }
    found.ok_or_else(|| Failure::assert("contents", "signature /Contents hex string not found"))
}

fn write_cms_slot(pdf: &[u8], start: usize, end: usize, cms: &[u8]) -> Result<Vec<u8>, Failure> {
    let slot = (end - start) / 2;
    if cms.len() > slot {
        return Err(Failure::assert("ber-slot", format!("BER CMS {} bytes exceeds reserved slot {slot}", cms.len())));
    }
    let mut padded = cms.to_vec();
    padded.resize(slot, 0);
    let hex = hex_encode(&padded);
    let mut out = pdf.to_vec();
    out[start..end].copy_from_slice(&hex);
    Ok(out)
}

/// Applies one of the CMS-level negative mutations (1..=4) to a BER-wrapped CMS tree.
/// Mutation 4 keeps the outer `ContentInfo` and `[0]` definite-length while dropping `SignedData`'s
/// `00 00` EOC so zero padding in a PDF `/Contents` slot cannot accidentally close the `0x80`.
fn mutate_cms_tree(tree: &mut Asn1, mutation: usize) -> Result<(), Failure> {
    match mutation {
        1 => tree.attribute_value_mut(&[1, 0, 4, 0, 3], &OID_MESSAGE_DIGEST)?.flip_last_byte(),
        2 => match tree.node_mut(&[1, 0, 4, 0, 3])? {
            Asn1::Constructed { children, .. } if children.len() >= 2 => {
                children.swap(0, 1);
                Ok(())
            }
            _ => Err(Failure::assert("ber-mutate", "expected >=2 signedAttrs")),
        },
        3 => tree.set_indefinite(&[1, 0, 4, 0, 3], true, false),
        4 => {
            tree.set_indefinite(&[], false, false)?;
            tree.set_indefinite(&[1], false, false)?;
            tree.set_indefinite(&[1, 0], true, true)
        }
        _ => Ok(()),
    }
}

/// Builds a 1-page PDF with an `/ETSI.RFC3161` `/DocTimeStamp` dictionary whose `/Contents` hex
/// string reserves exactly `slot` bytes. Returns `(pdf_bytes, hex_start, hex_end)`.
fn rfc3161_pdf_shell(slot: usize) -> (Vec<u8>, usize, usize) {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    let push_obj = |out: &mut Vec<u8>, offs: &mut Vec<usize>, body: &[u8]| {
        offs.push(out.len());
        let id = offs.len();
        out.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    };
    push_obj(&mut out, &mut offs, b"<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R] /SigFlags 3 >> >>");
    push_obj(&mut out, &mut offs, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    push_obj(&mut out, &mut offs, b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 500] /Contents 4 0 R /Annots [5 0 R] >>");
    let stream = format!("<< /Length {} >>\nstream\n{PAGE}\nendstream", PAGE.len());
    push_obj(&mut out, &mut offs, stream.as_bytes());
    push_obj(&mut out, &mut offs, b"<< /Type /Annot /Subtype /Widget /P 3 0 R /FT /Sig /T (DocStamp) /Rect [0 0 0 0] /V 6 0 R >>");

    offs.push(out.len());
    out.extend_from_slice(b"6 0 obj\n<< /Type /DocTimeStamp /Filter /Adobe.PPKLite /SubFilter /ETSI.RFC3161 /ByteRange [0 ");
    let br_pos = out.len();
    // Three fixed-width 10-byte decimal fields separated by single spaces (32 bytes total).
    out.extend_from_slice(b"0000000000 0000000000 0000000000] /Contents ");
    let left = out.len();
    out.push(b'<');
    let hex_start = out.len();
    out.resize(out.len() + slot * 2, b'0');
    let hex_end = out.len();
    out.push(b'>');
    let right = out.len();
    out.extend_from_slice(b" >>\nendobj\n");

    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", offs.len() + 1).as_bytes());
    for o in &offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offs.len() + 1).as_bytes());
    let tail = out.len() - right;
    let br = format!("{left:<10} {right:<10} {tail:<10}");
    debug_assert_eq!(br.len(), 32);
    out[br_pos..br_pos + 32].copy_from_slice(br.as_bytes());
    (out, hex_start, hex_end)
}

impl Session {
    #[allow(clippy::too_many_arguments)]
    fn check_ber_detached(
        &self,
        latest: &[u8],
        field: &str,
        pkcs7: bool,
        trust_fixture: bool,
        mask: u8,
        with_timestamp: bool,
        mutation: usize,
        bug_signed_attrs: bool,
    ) -> Result<(), Failure> {
        let (start, end) = last_contents_hex_range(latest)?;
        let padded = hex_decode(&latest[start..end])?;
        let (mut tree, padding) = Asn1::parse_partial(&padded)?;
        expect_eq!("ber-der-padding-zero", padding.iter().all(|&b| b == 0), true);

        if with_timestamp {
            let sig_bytes = match tree.node_mut(&[1, 0, 4, 0, 5])? {
                Asn1::Primitive(0x04, v) => v.clone(),
                _ => return Err(Failure::assert("ber-ts", "expected OCTET STRING signature")),
            };
            let imprint = Sha256::digest(&sig_bytes);
            let token_der = self.tsa.token_der(&imprint)?;
            let (mut token_tree, rem) = Asn1::parse_partial(&token_der)?;
            expect_eq!("ber-ts-trailing", rem.is_empty(), true);
            token_tree.apply_cms_ber_mask(mask)?;
            token_tree.set_indefinite(&[1, 0, 2, 1], true, false)?;
            token_tree.octet_to_constructed_indefinite(&[1, 0, 2, 1, 0])?;
            let attr = Asn1::Constructed {
                tag: 0x30,
                indefinite: false,
                unclosed: false,
                children: vec![
                    Asn1::Primitive(0x06, OID_SIGNATURE_TIMESTAMP.as_bytes().to_vec()),
                    Asn1::Constructed { tag: 0x31, indefinite: false, unclosed: false, children: vec![token_tree] },
                ],
            };
            let unsigned = Asn1::Constructed { tag: 0xA1, indefinite: true, unclosed: false, children: vec![attr] };
            let Asn1::Constructed { children, .. } = tree.node_mut(&[1, 0, 4, 0])? else {
                return Err(Failure::assert("ber-ts", "expected constructed SignerInfo"));
            };
            children.push(unsigned);
        }

        tree.apply_cms_ber_mask(mask)?;
        let mut valid_tree = tree.clone();
        if bug_signed_attrs {
            valid_tree.set_indefinite(&[1, 0, 4, 0, 3], true, false)?;
        }
        let ber = valid_tree.encode();
        let repacked = write_cms_slot(latest, start, end, &ber)?;
        let unchecked = Trust::default();
        let trust = match (trust_fixture, with_timestamp) {
            (true, true) => &self.root_with_tsa,
            (true, false) => &self.root,
            (false, true) => &self.tsa_only,
            (false, false) => &unchecked,
        };
        let reports = ok("ber-verify", certificate::verify(&open(&repacked)?, trust))?;
        let report = reports.iter().find(|r| r.field == field).ok_or_else(|| Failure::assert("ber-missing", field))?;
        let v = &report.verification;
        let want_filter = if pkcs7 { "adbe.pkcs7.detached" } else { "ETSI.CAdES.detached" };
        expect_eq!("ber-subfilter", report.subfilter.as_deref(), Some(want_filter));
        expect_eq!("ber-integrity", v.integrity.as_str(), "valid");
        expect_eq!("ber-valid", report.valid(), true);
        expect_eq!("ber-error", v.error.as_deref(), None::<&str>);
        expect_eq!("ber-signer", v.signer.as_deref(), Some(self.identity.subject.as_str()));
        expect_eq!("ber-fingerprint", v.fingerprint.as_ref(), Some(&self.identity.fingerprint));
        expect_eq!("ber-trust", v.trust.as_str(), if trust_fixture { "trusted" } else { "not_checked" });
        expect_eq!("ber-timestamp", v.timestamp.as_str(), if with_timestamp { "valid" } else { "absent" });

        // Negative mutation must fail cleanly on the real verifier.
        let bad_pdf = if mutation == 0 {
            let mut changed = repacked;
            let at = changed.windows(PAGE.len()).position(|w| w == PAGE.as_bytes()).ok_or_else(|| Failure::assert("ber-page", "missing page text"))?;
            changed[at] ^= 1;
            changed
        } else {
            let mut bad_tree = tree;
            mutate_cms_tree(&mut bad_tree, mutation)?;
            write_cms_slot(latest, start, end, &bad_tree.encode())?
        };
        let bad_reports = ok("ber-verify-bad", certificate::verify(&open(&bad_pdf)?, trust))?;
        let bad = bad_reports.iter().find(|r| r.field == field).ok_or_else(|| Failure::assert("ber-bad-missing", field))?;
        expect_eq!("ber-bad-integrity", bad.verification.integrity.as_str(), "invalid");
        expect_eq!("ber-bad-valid", bad.valid(), false);
        expect_eq!("ber-bad-has-error", bad.verification.error.is_some(), true);
        Ok(())
    }

    fn check_ber_rfc3161(&self, mask: u8, mutation: usize, bug_signed_attrs: bool) -> Result<(), Failure> {
        let (shell, start, end) = rfc3161_pdf_shell(4096);
        let (left, right) = (start - 1, end + 1);
        let mut hasher = Sha256::new();
        hasher.update(&shell[..left]);
        hasher.update(&shell[right..]);
        let imprint = hasher.finalize();
        let token_der = self.tsa.token_der(&imprint)?;
        let (mut tree, rem) = Asn1::parse_partial(&token_der)?;
        expect_eq!("rfc3161-trailing", rem.is_empty(), true);
        tree.apply_cms_ber_mask(mask)?;
        tree.set_indefinite(&[1, 0, 2, 1], true, false)?;
        tree.octet_to_constructed_indefinite(&[1, 0, 2, 1, 0])?;

        let mut valid_tree = tree.clone();
        if bug_signed_attrs {
            valid_tree.set_indefinite(&[1, 0, 4, 0, 3], true, false)?;
        }
        let ber = valid_tree.encode();
        let pdf_bytes = write_cms_slot(&shell, start, end, &ber)?;
        let reports = ok("rfc3161-verify", certificate::verify(&open(&pdf_bytes)?, &self.tsa_only))?;
        expect_eq!("rfc3161-count", reports.len(), 1);
        let r = &reports[0];
        let v = &r.verification;
        expect_eq!("rfc3161-subfilter", r.subfilter.as_deref(), Some("ETSI.RFC3161"));
        expect_eq!("rfc3161-is-doc-ts", r.document_timestamp, true);
        expect_eq!("rfc3161-integrity", v.integrity.as_str(), "valid");
        expect_eq!("rfc3161-valid", r.valid(), true);
        expect_eq!("rfc3161-timestamp", v.timestamp.as_str(), "valid");
        expect_eq!("rfc3161-trust", v.trust.as_str(), "trusted");
        expect_eq!("rfc3161-signer", v.signer.as_deref(), Some("Timestamp Signer"));
        expect_eq!("rfc3161-error", v.error.as_deref(), None::<&str>);

        let bad_pdf = if mutation == 0 {
            let mut changed = pdf_bytes;
            let at = changed.windows(PAGE.len()).position(|w| w == PAGE.as_bytes()).ok_or_else(|| Failure::assert("rfc3161-page", "missing page text"))?;
            changed[at] ^= 1;
            changed
        } else {
            let mut bad_tree = tree.clone();
            mutate_cms_tree(&mut bad_tree, mutation)?;
            write_cms_slot(&shell, start, end, &bad_tree.encode())?
        };
        let bad_reports = ok("rfc3161-verify-bad", certificate::verify(&open(&bad_pdf)?, &self.tsa_only))?;
        expect_eq!("rfc3161-bad-count", bad_reports.len(), 1);
        expect_eq!("rfc3161-bad-integrity", bad_reports[0].verification.integrity.as_str(), "invalid");
        expect_eq!("rfc3161-bad-valid", bad_reports[0].valid(), false);
        expect_eq!("rfc3161-bad-has-error", bad_reports[0].verification.error.is_some(), true);

        // Also test an unclosed outer `30 80` in an exact-length (unpadded) `/Contents` slot so
        // there are no trailing `00 00` padding bytes to terminate the outer ContentInfo. Issue the
        // token over the exact-length shell's own ByteRange (varying the 1-byte serial to match the
        // P-256 DER signature's 70-72 byte length) so the ONLY defect is the missing `00 00` EOC.
        if mutation == 4 {
            let mut sample = tree;
            sample.set_indefinite(&[], true, false)?;
            // Anchor the slot on the modal 71-byte P-256 DER signature length (~50% per serial) so
            // a rare 68/69-byte sample signature cannot cause the 64-serial search to miss.
            let sample_sig_len = match sample.node_mut(&[1, 0, 4, 0, 5])? {
                Asn1::Primitive(0x04, v) => v.len(),
                _ => 71,
            };
            let slot = sample.encode().len() - sample_sig_len + 71 - 2;
            let (exact, es, ee) = rfc3161_pdf_shell(slot);
            let mut h = Sha256::new();
            h.update(&exact[..es - 1]);
            h.update(&exact[ee + 1..]);
            let exact_imprint = h.finalize();
            let mut matched = None;
            for serial in 1..=64i32 {
                let der = self.tsa.token_der_with_serial(&exact_imprint, serial)?;
                let (mut t, rem) = Asn1::parse_partial(&der)?;
                expect_eq!("rfc3161-exact-trailing", rem.is_empty(), true);
                t.apply_cms_ber_mask(mask)?;
                t.set_indefinite(&[1, 0, 2, 1], true, false)?;
                t.octet_to_constructed_indefinite(&[1, 0, 2, 1, 0])?;
                t.set_indefinite(&[], true, false)?;
                let mut encoded = t.encode();
                if encoded.len() == slot + 2 {
                    encoded.truncate(slot);
                    matched = Some(encoded);
                    break;
                }
            }
            let raw = matched.ok_or_else(|| Failure::assert("rfc3161-exact-len", format!("no token matched exact slot {slot}")))?;
            let exact_pdf = write_cms_slot(&exact, es, ee, &raw)?;
            let er = ok("rfc3161-verify-unclosed-outer", certificate::verify(&open(&exact_pdf)?, &self.tsa_only))?;
            expect_eq!("rfc3161-unclosed-outer-integrity", er[0].verification.integrity.as_str(), "invalid");
            expect_eq!("rfc3161-unclosed-outer-valid", er[0].valid(), false);
            let err = er[0].verification.error.as_deref().unwrap_or("");
            if err.is_empty() || err.contains("mismatch") {
                return Err(Failure::assert("rfc3161-unclosed-outer-decode-error", format!("expected CMS decode error, got {err:?}")));
            }
        }
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(Suite)]
}
