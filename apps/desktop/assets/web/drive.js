// Google Drive for the browser app (src/drive): Google's sign-in, and a file's bytes between this
// page and Drive. The app imports this module only when Drive opened the page (its `?state=`
// launch) or the person asks for Save as (Drive)…, so any other visit loads nothing from Google. Files go straight from the browser to
// Google and back; nothing passes through Anomaly.
//
// The scopes are Drive's per-file ones: drive.file reaches only the files the person opens or
// creates with the app, and drive.install lists the app in Drive's Open with and New menus.
//
// The access token stays in this module's memory only, for its hour: never in the browser's
// storage or on disk, and gone with the tab. Once the person signs in, the browser's local storage
// keeps only that Drive is connected and the Drive user's ID (KEPT, no secret): a later visit
// offers Save as (Drive)… (the app reads the key without loading this module, src/drive), and a new
// sign-in names the user to Google so it can skip the account chooser. Disconnect Google Drive
// removes it.

const SCOPE_FILE = "https://www.googleapis.com/auth/drive.file";
const SCOPES = `${SCOPE_FILE} https://www.googleapis.com/auth/drive.install`;
const SIGN_IN = "https://accounts.google.com/gsi/client";
const FILES = "https://www.googleapis.com/drive/v3/files";
const UPLOAD = "https://www.googleapis.com/upload/drive/v3/files";
// A token this close to its end counts as gone: an upload started on it could be refused halfway.
const MARGIN_MS = 60_000;

// Google may ask the person nothing more than they've granted: `prompt: ""` skips the account
// chooser for the Drive user the launch named. Answers that mean it has to ask (consent, picking
// an account) go once more with the chooser, and from then on.
const ASK_AGAIN = new Set(["consent_required", "interaction_required", "access_denied", "login_required", "account_selection_required"]);

const KEPT = "reader-drive-auth";

let ready = null;
let client = null;
let hinted = false;
let token = null;
let until = 0;
let waiting = null;
// The Drive user signed in as (Drive's userId), when a launch named one.
let user = null;
// A launch for another Drive user than the one kept: Google's account chooser, not `prompt: ""`.
let switched = false;

/** That Drive is connected, and its user: never the token. */
function keep() {
  try {
    localStorage.setItem(KEPT, JSON.stringify(user ? { connected: true, hint: user } : { connected: true }));
  } catch {}
}

// An earlier build kept the token here too: the hint alone stays, the token is wiped unused (the
// app wipes it as well at start, src/drive, without loading this module).
try {
  const kept = JSON.parse(localStorage.getItem(KEPT) ?? "null");
  if (kept && typeof kept === "object") {
    if (typeof kept.hint === "string" && kept.hint) user = kept.hint;
    if ("token" in kept || "until" in kept) keep();
  }
} catch {}

/** An error the app reads by its code: cancelled (the sign-in window closed), signIn (Drive wants
 *  a new token), notPdf (the message is the file's name) or failed. */
const failure = (code, message) => Object.assign(new Error(message), { code });

// The site's OAuth clients, by host: an ID each and no secret, as a browser's client is. The dev
// site's is in Anomaly's internal Google Cloud project 587457122772 (Workspace users only, no
// review); the released site's, and any other host's, in project 192833156404. Both ask only for
// drive.file and drive.install.
const CLIENTS = { "dev.anoma.ly": "587457122772-h3ekje4ag8ks4ks6uocksh5aahvjgnu8.apps.googleusercontent.com" };
const CLIENT = "192833156404-ia7dn3cgnr5iffg1jash54vm7riq14tc.apps.googleusercontent.com";

/** The OAuth client: the one scripts/web.sh stamped into the page (READER_GOOGLE_CLIENT_ID, a
 *  test's or a fork's), else this host's. */
export function clientId() {
  const stamped = document.querySelector('meta[name="google-client-id"]')?.content?.trim() ?? "";
  if (stamped && !stamped.startsWith("%")) return stamped;
  return CLIENTS[location.hostname] ?? CLIENT;
}

/** Google's sign-in script, loaded once, and its token client, offered for `hint` (Drive's user,
 *  else the one kept). Another user than the one kept: the account chooser, and no token of the
 *  other's. */
export function prepare(hint) {
  if (hint && user && hint !== user) {
    token = null;
    until = 0;
    switched = true;
  }
  if (hint) user = hint;
  hinted ||= Boolean(user);
  ready ??= new Promise((resolve, reject) => {
    const script = document.createElement("script");
    script.src = SIGN_IN;
    script.async = true;
    script.onload = resolve;
    script.onerror = () => reject(failure("failed", "Google's sign-in didn't load"));
    document.head.append(script);
  }).then(() => {
    client = globalThis.google.accounts.oauth2.initTokenClient({
      client_id: clientId(),
      scope: SCOPES,
      ...(user ? { login_hint: user } : {}),
      callback: (response) => {
        const w = waiting;
        waiting = null;
        if (w?.quiet && ASK_AGAIN.has(response.error)) {
          hinted = false;
          waiting = { ...w, quiet: false };
          client.requestAccessToken({ prompt: "select_account" });
          return;
        }
        if (response.error || !globalThis.google.accounts.oauth2.hasGrantedAllScopes(response, SCOPE_FILE)) {
          w?.reject(failure("failed", response.error_description || response.error || "Google Drive access wasn't granted"));
          return;
        }
        token = response.access_token;
        until = Date.now() + Number(response.expires_in) * 1000;
        switched = false;
        keep();
        w?.resolve();
      },
      error_callback: (error) => {
        const w = waiting;
        waiting = null;
        w?.reject(failure(error?.type === "popup_closed" ? "cancelled" : "failed", error?.message || error?.type || "sign-in failed"));
      },
    });
  });
  ready.catch(() => {
    ready = null;
  });
  return ready;
}

/** Google's sign-in window. Called from a click or a key: a browser lets a page open a window
 *  only then. */
export function signIn() {
  const ask = () =>
    new Promise((resolve, reject) => {
      waiting?.reject(failure("cancelled", "another sign-in started"));
      const quiet = hinted && !switched;
      waiting = { resolve, reject, quiet };
      client.requestAccessToken(switched ? { prompt: "select_account" } : quiet ? { prompt: "" } : {});
    });
  return client ? ask() : prepare().then(ask);
}

/** Whether Google's window can open now, without the app's dialog: the sign-in is loaded and the
 *  person just clicked or pressed a key (the browser's user activation). */
export function canSignIn() {
  return client !== null && navigator.userActivation?.isActive === true;
}

export function signedIn() {
  return token !== null && Date.now() < until - MARGIN_MS;
}

/** A request to Drive with the token, and the file's resource key when it has one. */
async function drive(url, init, keys) {
  if (!signedIn()) throw failure("signIn", "not signed in");
  const headers = new Headers(init.headers);
  headers.set("Authorization", `Bearer ${token}`);
  if (keys) headers.set("X-Goog-Drive-Resource-Keys", keys);
  const response = await fetch(url, { ...init, headers, cache: "no-store" });
  if (response.ok) return response;
  if (response.status === 401) {
    // Refused (revoked, or ended early): the next request signs in again.
    token = null;
    until = 0;
  }
  let message = `${response.status} ${response.statusText}`.trim();
  try {
    message = (await response.json())?.error?.message || message;
  } catch {}
  throw failure(response.status === 401 ? "signIn" : "failed", message);
}

/** A file Drive asked to open: its name, whether the person may change it, its folder (where Save
 *  as (Drive)… puts a new file) and its bytes. A Google
 *  Docs, Sheets or Slides file (`exported`) comes as Drive's PDF of it. */
export async function open(id, keys, exported) {
  const file = `${FILES}/${encodeURIComponent(id)}`;
  const meta = await (await drive(`${file}?fields=id,name,mimeType,parents,capabilities(canEdit)&supportsAllDrives=true`, {}, keys)).json();
  if (!exported && meta.mimeType !== "application/pdf") throw failure("notPdf", String(meta.name ?? ""));
  const content = exported ? `${file}/export?mimeType=application%2Fpdf` : `${file}?alt=media&supportsAllDrives=true`;
  const bytes = new Uint8Array(await (await drive(content, {}, keys)).arrayBuffer());
  const folder = Array.isArray(meta.parents) && typeof meta.parents[0] === "string" ? meta.parents[0] : null;
  return { name: String(meta.name ?? ""), canEdit: meta.capabilities?.canEdit === true, folder, bytes };
}

/** A save: the PDF over file `id`, or, without one yet, a new file named `name` in `folder`
 *  (Drive's root without one). The file's ID. */
export async function upload(id, folder, keys, name, bytes) {
  if (id) {
    const url = `${UPLOAD}/${encodeURIComponent(id)}?uploadType=media&supportsAllDrives=true&fields=id`;
    await drive(url, { method: "PATCH", headers: { "Content-Type": "application/pdf" }, body: bytes }, keys);
    return id;
  }
  const boundary = `reader-${crypto.randomUUID()}`;
  const meta = JSON.stringify({ name, mimeType: "application/pdf", ...(folder ? { parents: [folder] } : {}) });
  const body = new Blob([
    `--${boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n${meta}\r\n`,
    `--${boundary}\r\nContent-Type: application/pdf\r\n\r\n`,
    bytes,
    `\r\n--${boundary}--\r\n`,
  ]);
  const url = `${UPLOAD}?uploadType=multipart&supportsAllDrives=true&fields=id`;
  const made = await (await drive(url, { method: "POST", headers: { "Content-Type": `multipart/related; boundary=${boundary}` }, body }, keys)).json();
  return String(made.id ?? "");
}

/** Disconnect Google Drive: the token and the user forgotten, here and in the browser. */
export function disconnect() {
  token = null;
  until = 0;
  user = null;
  hinted = false;
  switched = false;
  try {
    localStorage.removeItem(KEPT);
  } catch {}
}

/** Drive's launch taken: the address without it, so a reload starts the app as any visit does. */
export function forget() {
  const url = new URL(location.href);
  url.searchParams.delete("state");
  history.replaceState(history.state, "", url);
}