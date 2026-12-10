// AWS Signature Version 4 against AWS's published vectors, and the R2 credentials a Cloudflare
// token makes (its id, and the SHA-256 of its value).
import { test } from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { r2Credentials, r2CredentialsFromEnv, sha256Hex, sign, parseList } from "../r2.mjs";

const signature = (headers) => /Signature=([0-9a-f]{64})$/.exec(headers.authorization)[1];
const signedHeaders = (headers) => /SignedHeaders=([^,]+),/.exec(headers.authorization)[1];

// AWS's SigV4 test suite (as botocore ships it: tests/unit/auth/aws4_testsuite/<case>/<case>.authz).
const SUITE = { accessKeyId: "AKIDEXAMPLE", secretAccessKey: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY" };
const suite = (method, path, headers, body, expected) => () => {
  const out = sign({
    method, url: `https://example.amazonaws.com${path}`, body, credentials: SUITE, region: "us-east-1", service: "service",
    headers: { "X-Amz-Date": "20150830T123600Z", ...headers }, contentSha256: false,
  });
  assert.equal(signature(out), expected);
};
test("sigv4 suite: get-vanilla", suite("GET", "/", {}, undefined, "5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"));
test("sigv4 suite: get-vanilla-query-order-key-case", suite("GET", "/?Param2=value2&Param1=value1", {}, undefined, "b97d918cfa904a5beff61c982a1b6f458b799221646efd99d3219ec94cdf2500"));
test("sigv4 suite: get-vanilla-query-unreserved", suite("GET", `/?${"-._~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"}=${"-._~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"}`, {}, undefined, "9c3e54bfcdf0b19771a7f523ee5669cdf59bc7cc0884027167c21bb143a40197"));
test("sigv4 suite: get-utf8", suite("GET", "/ሴ", {}, undefined, "8318018e0b0f223aa2bbf98705b62bb787dc9c0e678f255a891fd03141be5d85"));
test("sigv4 suite: get-header-value-trim", suite("GET", "/", { "My-Header1": " value1", "My-Header2": ' "a   b   c"' }, undefined, "acc3ed3afb60bb290fc8d2dd0098b9911fcaa05412b367055dee359757a9c736"));
test("sigv4 suite: post-x-www-form-urlencoded", suite("POST", "/", { "Content-Type": "application/x-www-form-urlencoded" }, "Param1=value1", "ff11897932ad3f4e8b18135d722051e5ac45fc38421b1da7b9d196a0fe09473a"));

// S3's own examples (Amazon S3 API reference, "Signature Calculations for the Authorization
// Header: Transferring Payload in a Single Chunk"), with x-amz-content-sha256 signed.
const S3 = { accessKeyId: "AKIAIOSFODNN7EXAMPLE", secretAccessKey: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY" };
const s3 = (opts) => sign({ credentials: S3, region: "us-east-1", service: "s3", now: new Date("2013-05-24T00:00:00Z"), ...opts });
test("s3 example: GET Object with a range", () => {
  const out = s3({ method: "GET", url: "https://examplebucket.s3.amazonaws.com/test.txt", headers: { Range: "bytes=0-9" } });
  assert.equal(signedHeaders(out), "host;range;x-amz-content-sha256;x-amz-date");
  assert.equal(signature(out), "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41");
});
test("s3 example: PUT Object", () => {
  const out = s3({
    method: "PUT", url: "https://examplebucket.s3.amazonaws.com/test$file.text", body: "Welcome to Amazon S3.",
    headers: { Date: "Fri, 24 May 2013 00:00:00 GMT", "x-amz-storage-class": "REDUCED_REDUNDANCY" },
  });
  assert.equal(out["x-amz-content-sha256"], "44ce7dd67c959e0d3524ffac1771dfbba87d2b6b4b4e99e42034a8b803f8b072");
  assert.equal(signedHeaders(out), "date;host;x-amz-content-sha256;x-amz-date;x-amz-storage-class");
  assert.equal(signature(out), "98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd");
});
test("s3 example: GET Bucket (list objects)", () => {
  const out = s3({ method: "GET", url: "https://examplebucket.s3.amazonaws.com/?max-keys=2&prefix=J" });
  assert.equal(signature(out), "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7");
});

test("the R2 secret is the hex SHA-256 of the token's value", () => {
  // FIPS 180-2's SHA-256 example: "abc".
  const abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
  assert.equal(sha256Hex("abc"), abc);
  assert.deepEqual(r2Credentials("0123456789abcdef0123456789abcdef", "abc"), { accessKeyId: "0123456789abcdef0123456789abcdef", secretAccessKey: abc });
});

test("cloudflare-token.sh derives the same secret, with no newline hashed in", () => {
  const script = readFileSync(new URL("../cloudflare-token.sh", import.meta.url), "utf8");
  const line = `r2_secret=$(printf '%s' "$token" | sha256sum | cut -d' ' -f1)`;
  assert.ok(script.includes(line), "cloudflare-token.sh no longer derives r2_secret as tested");
  const token = "x".repeat(40) + "é";
  const out = execFileSync("bash", ["-c", `token=$1; ${line}; printf %s "$r2_secret"`, "_", token], { encoding: "utf8" });
  assert.equal(out, r2Credentials("0123456789abcdef0123456789abcdef", token).secretAccessKey);
});

test("only a token id and a SHA-256 pass as R2 credentials", () => {
  const ok = { R2_ACCESS_KEY_ID: "0123456789abcdef0123456789abcdef", R2_SECRET_ACCESS_KEY: "a".repeat(64) };
  assert.deepEqual(r2CredentialsFromEnv(ok), { accessKeyId: ok.R2_ACCESS_KEY_ID, secretAccessKey: ok.R2_SECRET_ACCESS_KEY });
  assert.throws(() => r2CredentialsFromEnv({ ...ok, R2_ACCESS_KEY_ID: "" }));
  assert.throws(() => r2CredentialsFromEnv({ ...ok, R2_ACCESS_KEY_ID: "0123456789ABCDEF0123456789ABCDEF" }));
  assert.throws(() => r2CredentialsFromEnv({ ...ok, R2_SECRET_ACCESS_KEY: "the token itself" }));
  assert.throws(() => r2Credentials("not-an-id", "abc"));
  assert.throws(() => r2Credentials("0123456789abcdef0123456789abcdef", ""));
});

test("ListObjectsV2 pages parse, escaped keys and continuation included", () => {
  const xml = `<?xml version="1.0"?><ListBucketResult><IsTruncated>true</IsTruncated><Contents><Key>wasm/a&amp;b</Key><LastModified>2026-12-10T00:00:00.000Z</LastModified><Size>3</Size></Contents><NextContinuationToken>t&lt;1</NextContinuationToken></ListBucketResult>`;
  assert.deepEqual(parseList(xml), { objects: [{ key: "wasm/a&b", lastModified: "2026-12-10T00:00:00.000Z", size: 3 }], next: "t<1" });
  assert.equal(parseList(xml.replace("<IsTruncated>true", "<IsTruncated>false")).next, undefined);
});