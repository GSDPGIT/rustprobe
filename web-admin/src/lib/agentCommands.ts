import { provisioningSite } from "./controlClient.ts"

export type CommandPlatform = "unix" | "windows"

const releaseKey = [
  "-----BEGIN PUBLIC KEY-----",
  "MCowBQYDK2VwAyEAXAlwfRSPPOCakPe7Bf0ty/Usd4RwVf4veSz+FFfrG6U=",
  "-----END PUBLIC KEY-----",
]

const shellQuote = (word: string) => `'${word.replaceAll("'", "'\\''")}'`
const psQuote = (word: string) => `'${word.replaceAll("'", "''")}'`

function unixScript(site: string, args: string[]) {
  const url = shellQuote(`${site}/install.sh`)
  return [
    '(set -eu; stage=$(mktemp -d); trap \'rm -f "$stage/install.sh" "$stage/install.sig" "$stage/release.pem"; rmdir "$stage"\' EXIT;',
    'curl_bin=${RUSTPROBE_CURL:-$(command -v curl || true)}; case "$curl_bin" in /*) ;; *) echo "Set RUSTPROBE_CURL to an absolute curl path" >&2; exit 1 ;; esac;',
    'openssl_bin=${RUSTPROBE_OPENSSL:-$(command -v openssl || true)}; case "$openssl_bin" in /*) ;; *) echo "Set RUSTPROBE_OPENSSL to an absolute OpenSSL 3 path" >&2; exit 1 ;; esac;',
    `"$curl_bin" -fsSL --proto '=https' --proto-redir '=https' ${url} -o "$stage/install.sh";`,
    `"$curl_bin" -fsSL --proto '=https' --proto-redir '=https' ${shellQuote(`${site}/install.sh.sig`)} -o "$stage/install.sig";`,
    `printf '%s\\n' ${releaseKey.map(shellQuote).join(" ")} > "$stage/release.pem";`,
    '"$openssl_bin" pkeyutl -verify -rawin -pubin -inkey "$stage/release.pem" -in "$stage/install.sh" -sigfile "$stage/install.sig";',
    `sh "$stage/install.sh" ${args.join(" ")} --openssl "$openssl_bin" --curl "$curl_bin")`,
  ].join(" ")
}

function windowsScript(site: string, args: string[]) {
  return [
    "& { $ErrorActionPreference = 'Stop'; $stage = Join-Path $env:LOCALAPPDATA ([Guid]::NewGuid().ToString('N'));",
    "try { [void][IO.Directory]::CreateDirectory($stage); $script = Join-Path $stage 'install.ps1'; $sig = Join-Path $stage 'install.sig'; $pub = Join-Path $stage 'release.pem';",
    `Invoke-WebRequest -Uri ${psQuote(`${site}/install.ps1`)} -OutFile $script -UseBasicParsing -MaximumRedirection 0;`,
    `Invoke-WebRequest -Uri ${psQuote(`${site}/install.ps1.sig`)} -OutFile $sig -UseBasicParsing -MaximumRedirection 0;`,
    `@(${releaseKey.map(psQuote).join(",")}) | Set-Content -LiteralPath $pub -Encoding Ascii;`,
    "& openssl.exe pkeyutl -verify -rawin -pubin -inkey $pub -in $script -sigfile $sig; if ($LASTEXITCODE -ne 0) { throw 'Invalid installer signature' };",
    `& ([scriptblock]::Create([IO.File]::ReadAllText($script))) ${args.join(" ")};`,
    "} finally { if (Test-Path -LiteralPath $stage) { Get-ChildItem -LiteralPath $stage -File | Remove-Item -Force; Remove-Item -LiteralPath $stage -Force } } }",
  ].join(" ")
}

const SAFE_PUBKEY = /^[A-Za-z0-9+/=_-]{32,128}$/
const installers = {
  unix: { script: unixScript, quote: shellQuote, flag: (name: string) => "--" + (name === "AdminPubkey" ? "admin-pubkey" : name.toLowerCase()) },
  windows: { script: windowsScript, quote: psQuote, flag: (name: string) => "-" + name },
}

type Enrollment = {
  mode: "Token" | "Register"
  credential: string
  name?: string
  seconds?: number
  iface?: string
  adminPubkey?: string
}

function command(rawSite: string, platform: CommandPlatform, request: Enrollment | "Upgrade" | "Uninstall") {
  const site = provisioningSite(rawSite)
  if (!site) return ""
  const { quote, flag, script } = installers[platform]
  if (typeof request === "string") return script(site, [flag(request)])

  const { mode, credential, name, seconds, iface, adminPubkey } = request
  const args = [`${flag("Server")} ${quote(site)}`, `${flag(mode)} ${quote(credential)}`]
  const label = name?.replace(/[\r\n]+/g, " ").trim()
  if (label) args.push(`${flag("Name")} ${quote(label)}`)
  if (seconds !== undefined) args.push(`${flag("Interval")} ${seconds}`)
  if (iface !== undefined) args.push(`${flag("Iface")} ${quote(iface)}`)
  const key = adminPubkey?.trim()
  if (adminPubkey === "") args.push(`${flag("AdminPubkey")} ''`)
  else if (key && SAFE_PUBKEY.test(key)) args.push(`${flag("AdminPubkey")} ${platform === "windows" ? quote(key) : key}`)
  return script(site, args)
}

export function installCommand(
  site: string,
  token: string,
  seconds: number | undefined,
  iface: string | undefined,
  platform: CommandPlatform = "unix",
  adminPubkey?: string,
) {
  return command(site, platform, { mode: "Token", credential: token, seconds, iface, adminPubkey })
}

export function registerCommand(
  site: string,
  key: string,
  seconds: number | undefined,
  iface: string | undefined,
  platform: CommandPlatform = "unix",
  adminPubkey?: string,
  name?: string,
) {
  return command(site, platform, { mode: "Register", credential: key, name, seconds, iface, adminPubkey })
}

export const uninstallCommand = (site: string, platform: CommandPlatform = "unix") => command(site, platform, "Uninstall")
export const upgradeCommand = (site: string, platform: CommandPlatform = "unix") => command(site, platform, "Upgrade")
