// Prunes old content-addressed wasm builds from the stage's R2 bucket after a successful Worker
// deploy. Always keeps the currently deployed SHA-256 plus the N most recent previous builds so
// in-flight tabs never see a 404, while ensuring a live build is never expired by age even if
// production is not redeployed for months. Lists and deletes through R2's S3 API (r2.mjs says
// why not the REST API): ListObjectsV2 page by page, DeleteObjects 1000 keys at a time.

import { r2Bucket, r2CredentialsFromEnv } from "./r2.mjs";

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
    const ts = Date.parse(obj.lastModified || "") || 0;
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

export async function pruneBucket({ bucket, currentSha, keepPrevious = DEFAULT_KEEP_PREVIOUS }) {
  const objects = await bucket.list("wasm/");
  const { totalBuilds, keptBuilds, toDelete } = selectKeysToDelete(objects, currentSha, keepPrevious);
  for (let i = 0; i < toDelete.length; i += DELETE_BATCH) {
    await bucket.delete(toDelete.slice(i, i + DELETE_BATCH));
  }
  return { totalBuilds, keptBuilds, deletedKeys: toDelete.length };
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const env = process.env;
  const keepPrevious = Number(env.KEEP_PREVIOUS || DEFAULT_KEEP_PREVIOUS);
  const bucket = r2Bucket({ accountId: env.CLOUDFLARE_ACCOUNT_ID, bucket: env.R2_BUCKET, credentials: r2CredentialsFromEnv(env) });
  const summary = await pruneBucket({ bucket, currentSha: env.WASM_DIGEST || "", keepPrevious });
  console.log(
    `R2 prune (${env.R2_BUCKET}): ${summary.totalBuilds} builds found, kept ${summary.keptBuilds} (live + up to ${keepPrevious} previous), deleted ${summary.deletedKeys} old object(s).`,
  );
}