import { provisioningSite } from "./controlClient.ts"

export type CommandPlatform = "unix" | "windows"

const releaseKey = [
  "-----BEGIN PUBLIC KEY-----",
  "MCowBQYDK2VwAyEAXAlwfRSPPOCakPe7Bf0ty/Usd4RwVf4veSz+FFfrG6U=",
  "-----END PUBLIC KEY-----",
]

const shellQuote = (word: string) => `'${word.replaceAll("'", "'\\''")}'`
const psQuote = (word: string) => `'${word.replaceAll("'", "''")}'`

function scriptCommand(site: string, args: (site: string) => string[]) {
  site = provisioningSite(site)
  if (!site) return ""
  const url = shellQuote(`${site}/install.sh`)
  return [
    '(set -eu; stage=$(mktemp -d); trap \'rm -f "$stage/install.sh" "$stage/install.sig" "$stage/release.pem"; rmdir "$stage"\' EXIT;',
    'curl_bin=${RUSTPROBE_CURL:-$(command -v curl || true)}; case "$curl_bin" in /*) ;; *) echo "Set RUSTPROBE_CURL to an absolute curl path" >&2; exit 1 ;; esac;',
    'openssl_bin=${RUSTPROBE_OPENSSL:-$(command -v openssl || true)}; case "$openssl_bin" in /*) ;; *) echo "Set RUSTPROBE_OPENSSL to an absolute OpenSSL 3 path" >&2; exit 1 ;; esac;',
    `"$curl_bin" -fsSL --proto '=https' --proto-redir '=https' ${url} -o "$stage/install.sh";`,
    `"$curl_bin" -fsSL --proto '=https' --proto-redir '=https' ${shellQuote(`${site}/install.sh.sig`)} -o "$stage/install.sig";`,
    `printf '%s\\n' ${releaseKey.map(shellQuote).join(" ")} > "$stage/release.pem";`,
    '"$openssl_bin" pkeyutl -verify -rawin -pubin -inkey "$stage/release.pem" -in "$stage/install.sh" -sigfile "$stage/install.sig";',
    `sh "$stage/install.sh" ${args(site).join(" ")} --openssl "$openssl_bin" --curl "$curl_bin")`,
  ].join(" ")
}

function psScriptCommand(site: string, args: (site: string) => string[]) {
  site = provisioningSite(site)
  if (!site) return ""
  return [
    "& { $ErrorActionPreference = 'Stop'; $stage = Join-Path $env:LOCALAPPDATA ([Guid]::NewGuid().ToString('N'));",
    "try { [void][IO.Directory]::CreateDirectory($stage); $script = Join-Path $stage 'install.ps1'; $sig = Join-Path $stage 'install.sig'; $pub = Join-Path $stage 'release.pem';",
    `Invoke-WebRequest -Uri ${psQuote(`${site}/install.ps1`)} -OutFile $script -UseBasicParsing -MaximumRedirection 0;`,
    `Invoke-WebRequest -Uri ${psQuote(`${site}/install.ps1.sig`)} -OutFile $sig -UseBasicParsing -MaximumRedirection 0;`,
    `@(${releaseKey.map(psQuote).join(",")}) | Set-Content -LiteralPath $pub -Encoding Ascii;`,
    "& openssl.exe pkeyutl -verify -rawin -pubin -inkey $pub -in $script -sigfile $sig; if ($LASTEXITCODE -ne 0) { throw 'Invalid installer signature' };",
    `& ([scriptblock]::Create([IO.File]::ReadAllText($script))) ${args(site).join(" ")};`,
    "} finally { if (Test-Path -LiteralPath $stage) { Get-ChildItem -LiteralPath $stage -File | Remove-Item -Force; Remove-Item -LiteralPath $stage -Force } } }",
  ].join(" ")
}

const SAFE_PUBKEY = /^[A-Za-z0-9+/=_-]{32,128}$/

function pubkeyArg(pubkey: string | undefined, ps = false) {
  const clean = pubkey?.trim() ?? ""
  if (pubkey === "") return [ps ? "-AdminPubkey ''" : "--admin-pubkey ''"]
  if (!clean || !SAFE_PUBKEY.test(clean)) return []
  return [ps ? `-AdminPubkey '${clean}'` : `--admin-pubkey ${clean}`]
}

export function installCommand(
  site: string,
  token: string,
  seconds: number | undefined,
  iface: string | undefined,
  platform: CommandPlatform = "unix",
  adminPubkey?: string,
) {
  if (platform === "windows") {
    return psScriptCommand(site, (s) => [
      `-Server ${psQuote(s)}`,
      `-Token ${psQuote(token)}`,
      ...psIntervalArg(seconds),
      ...psIfaceArg(iface),
      ...pubkeyArg(adminPubkey, true),
    ])
  }
  return scriptCommand(site, (s) => [
    `--server ${shellQuote(s)}`,
    `--token ${shellQuote(token)}`,
    ...intervalArg(seconds),
    ...ifaceArg(iface),
    ...pubkeyArg(adminPubkey, false),
  ])
}

function intervalArg(seconds: number | undefined) {
  return seconds === undefined ? [] : [`--interval ${seconds}`]
}

function psIntervalArg(seconds: number | undefined) {
  return seconds === undefined ? [] : [`-Interval ${seconds}`]
}

function ifaceArg(iface: string | undefined) {
  return iface === undefined ? [] : [`--iface ${shellQuote(iface)}`]
}

function psIfaceArg(iface: string | undefined) {
  return iface === undefined ? [] : [`-Iface ${psQuote(iface)}`]
}

function nameArg(name: string | undefined) {
  const clean = name?.replace(/[\r\n]+/g, " ").trim() ?? ""
  return clean ? [`--name ${shellQuote(clean)}`] : []
}

function psNameArg(name: string | undefined) {
  const clean = name?.replace(/[\r\n]+/g, " ").trim() ?? ""
  return clean ? [`-Name ${psQuote(clean)}`] : []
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
  if (platform === "windows") {
    return psScriptCommand(site, (s) => [
      `-Server ${psQuote(s)}`,
      `-Register ${psQuote(key)}`,
      ...psNameArg(name),
      ...psIntervalArg(seconds),
      ...psIfaceArg(iface),
      ...pubkeyArg(adminPubkey, true),
    ])
  }
  return scriptCommand(site, (s) => [
    `--server ${shellQuote(s)}`,
    `--register ${shellQuote(key)}`,
    ...nameArg(name),
    ...intervalArg(seconds),
    ...ifaceArg(iface),
    ...pubkeyArg(adminPubkey, false),
  ])
}

export function uninstallCommand(site: string, platform: CommandPlatform = "unix") {
  return platform === "windows"
    ? psScriptCommand(site, () => ["-Uninstall"])
    : scriptCommand(site, () => ["--uninstall"])
}

export function upgradeCommand(site: string, platform: CommandPlatform = "unix") {
  return platform === "windows"
    ? psScriptCommand(site, () => ["-Upgrade"])
    : scriptCommand(site, () => ["--upgrade"])
}
