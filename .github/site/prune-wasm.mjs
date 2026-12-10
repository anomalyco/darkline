// Prunes old content-addressed wasm builds from the stage's R2 bucket after a
// successful Worker deploy. Always keeps the currently deployed SHA-256 plus
// the N most recent previous builds so in-flight tabs never see a 404, while
// ensuring a live build is never expired by age even if production is not
// redeployed for months.
//
// Uses only Cloudflare's bucket-scoped `Workers R2 Storage Bucket Item Write`
// permission (covers GET /objects list and DELETE /objects bulk delete).

const API = "https://api.cloudflare.com/client/v4";
const WASM_KEY = /^wasm\/([0-9a-f]{64})\/app_bg\.wasm(?:\.br)?$/;
const DEFAULT_KEEP_PREVIOUS = 10;
const DELETE_BATCH = 1000;

export function selectKeysToDelete(objects, currentSha, keepPrevious = DEFAULT_KEEP_PREVIOUS) {
  if (!/^[0-9a-f]{64}$/.test(currentSha)) {
    throw new Error(`Invalid current wasm sha256: ${currentSha}`);
  }
  const bySha = new Map();
  for (const obj of objects) {
    const match = WASM_KEY.exec(obj.key || "");
    if (!match) continue;
    const sha = match[1];
    const ts = Date.parse(obj.last_modified || "") || 0;
    const entry = bySha.get(sha) ?? { sha, newestTs: 0, keys: [] };
    entry.newestTs = Math.max(entry.newestTs, ts);
    entry.keys.push(obj.key);
    bySha.set(sha, entry);
  }

  const others = [...bySha.values()]
    .filter((e) => e.sha !== currentSha)
    .sort((a, b) => b.newestTs - a.newestTs || b.sha.localeCompare(a.sha));

  const keep = new Set([currentSha, ...others.slice(0, keepPrevious).map((e) => e.sha)]);
  const toDelete = [];
  for (const entry of bySha.values()) {
    if (!keep.has(entry.sha)) toDelete.push(...entry.keys);
  }
  return { totalBuilds: bySha.size, keptBuilds: keep.size, toDelete };
}

export async function pruneBucket({ accountId, bucket, token, currentSha, keepPrevious = DEFAULT_KEEP_PREVIOUS, fetchFn = fetch }) {
  const base = `${API}/accounts/${encodeURIComponent(accountId)}/r2/buckets/${encodeURIComponent(bucket)}/objects`;
  const auth = { authorization: `Bearer ${token}` };

  const objects = [];
  let cursor = "";
  for (let page = 0; page < 100; page++) {
    const params = new URLSearchParams({ prefix: "wasm/", per_page: "1000" });
    if (cursor) params.set("cursor", cursor);
    const res = await fetchFn(`${base}?${params}`, { headers: auth });
    const data = await res.json();
    if (!res.ok || !data.success || !Array.isArray(data.result)) {
      throw new Error(`R2 list failed (HTTP ${res.status}): ${JSON.stringify(data.errors || data)}`);
    }
    objects.push(...data.result);
    if (!data.result_info?.is_truncated || !data.result_info?.cursor) break;
    cursor = data.result_info.cursor;
  }

  const { totalBuilds, keptBuilds, toDelete } = selectKeysToDelete(objects, currentSha, keepPrevious);
  for (let i = 0; i < toDelete.length; i += DELETE_BATCH) {
    const batch = toDelete.slice(i, i + DELETE_BATCH);
    const res = await fetchFn(base, {
      method: "DELETE",
      headers: { ...auth, "content-type": "application/json" },
      body: JSON.stringify(batch),
    });
    const data = await res.json();
    if (!res.ok || !data.success) {
      throw new Error(`R2 bulk delete failed (HTTP ${res.status}): ${JSON.stringify(data.errors || data)}`);
    }
  }
  return { totalBuilds, keptBuilds, deletedKeys: toDelete.length };
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const accountId = process.env.CLOUDFLARE_ACCOUNT_ID || "";
  const bucket = process.env.R2_BUCKET || "";
  const token = process.env.CLOUDFLARE_API_TOKEN || "";
  const currentSha = process.env.WASM_DIGEST || "";
  const keepPrevious = Number(process.env.KEEP_PREVIOUS || DEFAULT_KEEP_PREVIOUS);
  if (!accountId || !bucket || !token || !currentSha) {
    console.error("Missing CLOUDFLARE_ACCOUNT_ID, R2_BUCKET, CLOUDFLARE_API_TOKEN, or WASM_DIGEST");
    process.exit(1);
  }
  const summary = await pruneBucket({ accountId, bucket, token, currentSha, keepPrevious });
  console.log(
    `R2 prune (${bucket}): ${summary.totalBuilds} builds found, kept ${summary.keptBuilds} (live + up to ${keepPrevious} previous), deleted ${summary.deletedKeys} old object(s).`,
  );
}
