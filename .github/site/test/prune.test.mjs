// prune-wasm.mjs: which builds it keeps, and that it walks every ListObjectsV2 page and deletes
// in DeleteObjects batches, against an in-memory S3 bucket.
import { test } from "node:test";
import assert from "node:assert/strict";
import { r2Bucket } from "../r2.mjs";
import { pruneBucket, selectKeysToDelete } from "../prune-wasm.mjs";
import { ACCOUNT, CREDENTIALS, mockR2 } from "./mock-r2.mjs";

const sha = (n) => n.toString(16).padStart(64, "0");
const build = (n, minute) => {
  const lastModified = new Date(Date.UTC(2026, 11, 1, 0, minute)).toISOString();
  return [{ key: `wasm/${sha(n)}/app_bg.wasm`, lastModified }, { key: `wasm/${sha(n)}/app_bg.wasm.br`, lastModified }];
};

test("keeps the live build and the ten newest others, deleting each pruned build's .wasm and .br", () => {
  const objects = [];
  for (let n = 1; n <= 15; n++) objects.push(...build(n, n));
  objects.push({ key: "wasm/readme.txt", lastModified: "2026-12-01T00:00:00Z" });
  const live = sha(2); // an old build still live: never pruned by age
  const { totalBuilds, keptBuilds, toDelete } = selectKeysToDelete(objects, live);
  assert.equal(totalBuilds, 15);
  assert.equal(keptBuilds, 11);
  const deleted = new Set(toDelete.map((k) => k.split("/")[1]));
  assert.deepEqual([...deleted].sort(), [sha(1), sha(3), sha(4), sha(5)]);
  assert.equal(toDelete.length, 8);
  assert.ok(!toDelete.includes("wasm/readme.txt"));
});

test("keeps the live build even when the listing doesn't have it yet", () => {
  const objects = [...build(1, 1), ...build(2, 2)];
  assert.deepEqual(selectKeysToDelete(objects, sha(9), 1).toDelete.sort(), build(1, 1).map((o) => o.key).sort());
});

test("refuses a digest that isn't a SHA-256", () => {
  assert.throws(() => selectKeysToDelete([], "abc"));
});

test("walks every page and deletes in batches of at most 1000 keys", async () => {
  const objects = [];
  for (let n = 1; n <= 1300; n++) objects.push(...build(n, n));
  const r2 = mockR2({ objects, pageSize: 250 });
  const bucket = r2Bucket({ accountId: ACCOUNT, bucket: r2.bucket, credentials: CREDENTIALS, fetchFn: r2.fetchFn });
  const live = sha(1300);
  const summary = await pruneBucket({ bucket, currentSha: live });
  assert.deepEqual(summary, { totalBuilds: 1300, keptBuilds: 11, deletedKeys: 2 * 1289 });
  const lists = r2.calls.filter((c) => c.method === "GET");
  assert.equal(lists.length, Math.ceil(2600 / 250));
  assert.deepEqual(lists.slice(1).map((c) => c.url.searchParams.get("continuation-token")), lists.slice(1).map((_, i) => String((i + 1) * 250)));
  const deletes = r2.calls.filter((c) => c.method === "POST");
  assert.deepEqual(deletes.map((c) => (Buffer.from(c.body).toString().match(/<Key>/g) || []).length), [1000, 1000, 578]);
  const left = [...r2.store.keys()].map((k) => k.split("/")[1]);
  assert.equal(new Set(left).size, 11);
  assert.ok(left.includes(live));
});

test("fails when R2 reports a key it didn't delete", async () => {
  const r2 = mockR2({ objects: [...build(1, 1), ...build(2, 2)] });
  const fetchFn = async (url, init) =>
    init.method === "POST" ? new Response("<DeleteResult><Error><Key>wasm/x</Key><Code>AccessDenied</Code></Error></DeleteResult>") : r2.fetchFn(url, init);
  const bucket = r2Bucket({ accountId: ACCOUNT, bucket: r2.bucket, credentials: CREDENTIALS, fetchFn });
  await assert.rejects(pruneBucket({ bucket, currentSha: sha(2), keepPrevious: 0 }), /left 1 key/);
});