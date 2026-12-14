import { api } from "./controlClient.ts"

export function toBase64Url(input: ArrayBuffer | Uint8Array): string {
  const bytes = input instanceof Uint8Array ? input : new Uint8Array(input)
  let binary = ""
  for (let i = 0; i < bytes.length; i++) binary += String.fromCharCode(bytes[i])
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "")
}

export function fromBase64Url(b64url: string): Uint8Array<ArrayBuffer> {
  const padded = b64url.replace(/-/g, "+").replace(/_/g, "/") + "=".repeat((4 - (b64url.length % 4)) % 4)
  const binary = atob(padded)
  const out = new Uint8Array(new ArrayBuffer(binary.length))
  for (let i = 0; i < binary.length; i++) out[i] = binary.charCodeAt(i)
  return out
}

export function passkeySupported(): boolean {
  return typeof window !== "undefined" && typeof window.PublicKeyCredential !== "undefined" && !!navigator.credentials
}

export function defaultPasskeyName(): string {
  if (typeof navigator === "undefined") return "通行密钥"
  const ua = navigator.userAgent
  if (/Macintosh|Mac OS X/i.test(ua)) return "Mac Touch ID"
  if (/iPhone|iPad/i.test(ua)) return "iCloud 通行密钥"
  if (/Windows/i.test(ua)) return "Windows Hello"
  if (/Android/i.test(ua)) return "Android 通行密钥"
  if (/Linux/i.test(ua)) return "Linux 安全密钥"
  return "此设备的 Passkey"
}

type PasskeyLoginStart = {
  challenge: string
  rp_id: string
  allow_credentials?: string[]
}

export async function loginWithPasskey(): Promise<void> {
  if (!passkeySupported()) throw new Error("当前浏览器或非 HTTPS 环境不支持 WebAuthn Passkey")
  const start = await api<PasskeyLoginStart>("/auth/passkey/login/start", { method: "POST", body: "{}" })
  const allowCredentials = (start.allow_credentials ?? []).map((id) => ({
    type: "public-key" as const,
    id: fromBase64Url(id),
  }))

  let cred: Credential | null
  try {
    cred = await navigator.credentials.get({
      publicKey: {
        challenge: fromBase64Url(start.challenge),
        rpId: start.rp_id,
        ...(allowCredentials.length ? { allowCredentials } : {}),
        userVerification: "required",
        timeout: 60_000,
      },
    })
  } catch (e) {
    if ((e as DOMException)?.name === "NotAllowedError") {
      throw new Error("已取消 Passkey 验证或未找到匹配的通行密钥")
    }
    throw new Error((e as Error).message || "调用系统 Passkey 失败")
  }
  if (!cred || !(cred instanceof PublicKeyCredential)) {
    throw new Error("未获取到有效的 Passkey 凭证")
  }
  const resp = cred.response as AuthenticatorAssertionResponse
  await api("/auth/passkey/login/finish", {
    method: "POST",
    body: JSON.stringify({
      credential_id: toBase64Url(cred.rawId),
      authenticator_data: toBase64Url(resp.authenticatorData),
      client_data_json: toBase64Url(resp.clientDataJSON),
      signature: toBase64Url(resp.signature),
      ...(resp.userHandle ? { user_handle: toBase64Url(resp.userHandle) } : {}),
    }),
  })
}

type PasskeyRegisterStart = {
  challenge: string
  rp_id: string
  user_id: string
  rp_name?: string
  user_name?: string
  exclude_credentials?: string[]
}

export async function registerDevicePasskey(name: string): Promise<void> {
  if (!passkeySupported()) throw new Error("当前浏览器或非 HTTPS 环境不支持 WebAuthn Passkey")
  const start = await api<PasskeyRegisterStart>("/auth/passkey/register/start", { method: "POST", body: "{}" })
  const excludeCredentials = (start.exclude_credentials ?? []).map((id) => ({
    type: "public-key" as const,
    id: fromBase64Url(id),
  }))

  let cred: Credential | null
  try {
    cred = await navigator.credentials.create({
      publicKey: {
        challenge: fromBase64Url(start.challenge),
        rp: {
          id: start.rp_id,
          name: start.rp_name || document.title.replace(/\s*·\s*后台$/, "") || "RustProbe",
        },
        user: {
          id: fromBase64Url(start.user_id),
          name: start.user_name || "admin",
          displayName: "Administrator",
        },
        pubKeyCredParams: [
          { type: "public-key", alg: -7 }, // ES256 (P-256)
          { type: "public-key", alg: -8 }, // EdDSA (Ed25519)
        ],
        ...(excludeCredentials.length ? { excludeCredentials } : {}),
        authenticatorSelection: {
          residentKey: "preferred",
          userVerification: "required",
        },
        attestation: "none",
        timeout: 60_000,
      },
    })
  } catch (e) {
    if ((e as DOMException)?.name === "InvalidStateError") {
      throw new Error("此设备上已经注册过该 Passkey")
    }
    if ((e as DOMException)?.name === "NotAllowedError") {
      throw new Error("已取消 Passkey 绑定操作")
    }
    throw new Error((e as Error).message || "创建 Passkey 失败")
  }
  if (!cred || !(cred instanceof PublicKeyCredential)) {
    throw new Error("未生成有效的 Passkey 凭证")
  }
  const resp = cred.response as AuthenticatorAttestationResponse
  const spki = resp.getPublicKey?.() ?? null
  const alg = resp.getPublicKeyAlgorithm?.()

  await api("/auth/passkey/register/finish", {
    method: "POST",
    body: JSON.stringify({
      name: name.trim() || defaultPasskeyName(),
      credential_id: toBase64Url(cred.rawId),
      client_data_json: toBase64Url(resp.clientDataJSON),
      attestation_object: toBase64Url(resp.attestationObject),
      ...(spki ? { public_key: toBase64Url(spki), spki: toBase64Url(spki) } : {}),
      ...(typeof alg === "number" ? { public_key_alg: alg, alg } : {}),
    }),
  })
}
