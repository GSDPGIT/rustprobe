import { fromBase64Url } from "./webauthn.ts"

const PRIVATE_KEY_SLOT = "ops_ed25519_privkey"

export type OpsAction = "inspect_top" | "restart_unit" | "upgrade_agent"

export type OpsIdentity = { node: string; deployment: string }

export type OpsPayload = OpsIdentity & {
  v: 2
  req_id: string
  action: OpsAction; target: string
  exp: number
}

export type SignedOpsEnvelope = {
  payload_b64: string
  sig_b64: string
  pubkey_b64: string
}

/** Normalizes a 32-byte Ed25519 public key (64-char hex or 43/44-char base64/base64url) into lowercase hex. */
export function normalizePubkeyHex(input: string): string {
  const trimmed = input.trim()
  if (!trimmed) return ""
  if (/^[0-9a-fA-F]{64}$/.test(trimmed)) return trimmed.toLowerCase()
  const raw = fromBase64Url(trimmed)
  if (raw.length !== 32) throw new Error("Ed25519 公钥长度必须为 32 字节（64 位十六进制或 43 位 Base64URL）")
  return Array.from(raw, (b) => b.toString(16).padStart(2, "0")).join("")
}

export async function verifyOpsEnvelope(envelope: SignedOpsEnvelope): Promise<OpsPayload> {
  const pubBytes = fromBase64Url(envelope.pubkey_b64)
  const pubKey = await crypto.subtle.importKey("raw", pubBytes, { name: "Ed25519" }, false, ["verify"])
  const payloadBytes = fromBase64Url(envelope.payload_b64)
  const sigBytes = fromBase64Url(envelope.sig_b64)
  const ok = await crypto.subtle.verify({ name: "Ed25519" }, pubKey, sigBytes, payloadBytes)
  if (!ok) throw new Error("Ed25519 签名验证失败")
  return JSON.parse(new TextDecoder().decode(payloadBytes)) as OpsPayload
}

export function clearSessionPrivateKey(): void {
  try {
    for (const namespace of ["lp", "rustprobe"]) {
      sessionStorage.removeItem([namespace, PRIVATE_KEY_SLOT].join("_"))
    }
  } catch { /* storage unavailable */ }
}
