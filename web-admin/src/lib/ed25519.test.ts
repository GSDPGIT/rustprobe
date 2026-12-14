/// <reference types="node" />
import assert from "node:assert/strict"
import { generateKeyPairSync, sign } from "node:crypto"
import { normalizePubkeyHex, type OpsPayload, verifyOpsEnvelope } from "./ed25519.ts"

const { privateKey, publicKey } = generateKeyPairSync("ed25519")
const pubkeyB64 = publicKey.export({ format: "jwk" }).x!
const pubkeyHex = Buffer.from(pubkeyB64, "base64url").toString("hex")

assert.equal(normalizePubkeyHex(pubkeyHex.toUpperCase()), pubkeyHex)
assert.equal(normalizePubkeyHex(pubkeyB64), pubkeyHex)
assert.equal(normalizePubkeyHex(""), "")
assert.throws(() => normalizePubkeyHex("abcd1234"), /32/)

const payload: OpsPayload = {
  v: 2,
  req_id: "request-1",
  node: "node-fingerprint-1",
  deployment: "deployment-fingerprint-1",
  action: "restart_unit",
  target: "systemd:nginx.service",
  exp: 1764615120,
}
const encoded = Buffer.from(JSON.stringify(payload))
const envelope = {
  payload_b64: encoded.toString("base64url"),
  sig_b64: sign(null, encoded, privateKey).toString("base64url"),
  pubkey_b64: pubkeyB64,
}
assert.deepEqual(await verifyOpsEnvelope(envelope), payload)

const differentNode = Buffer.from(JSON.stringify({ ...payload, node: "different-node" }))
await assert.rejects(
  () => verifyOpsEnvelope({ ...envelope, payload_b64: differentNode.toString("base64url") }),
  /Ed25519/,
)

console.log("Ed25519 public-key normalization and external signature verification passed")
