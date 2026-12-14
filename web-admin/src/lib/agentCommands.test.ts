/// <reference types="node" />
import assert from "node:assert/strict"
import { installCommand, registerCommand, uninstallCommand, upgradeCommand } from "./agentCommands.ts"

const PUB = "8f3a19c204b1e7d08f3a19c204b1e7d08f3a19c204b1e7d08f3a19c204b1e7d0"

const site = "https://probe.example.com"
const unix = installCommand(site, "tok123", 2, "eth0,-docker0", "unix", PUB)
assert.ok(unix.includes("https://probe.example.com/install.sh.sig"))
assert.ok(unix.indexOf('"$openssl_bin" pkeyutl -verify') < unix.indexOf('sh "$stage/install.sh"'))
assert.ok(unix.includes("RUSTPROBE_OPENSSL"))
assert.ok(unix.includes("RUSTPROBE_CURL"))
assert.ok(unix.endsWith("--server 'https://probe.example.com' --token 'tok123' --interval 2 --iface 'eth0,-docker0' --admin-pubkey " + PUB + ' --openssl "$openssl_bin" --curl "$curl_bin")'))
assert.ok(registerCommand(site, "reg456", undefined, "", "unix", PUB).includes("--register 'reg456' --iface ''"))
const unixNamed = registerCommand(site, "reg456", 5, undefined, "unix", PUB, "HK 'Core' 01")
assert.ok(unixNamed.includes("--register 'reg456' --name 'HK '\\''Core'\\'' 01' --interval 5"))
assert.ok(unixNamed.endsWith('--openssl "$openssl_bin" --curl "$curl_bin")'))
assert.ok(!registerCommand(site, "reg456", undefined, undefined, "unix", PUB, "   ").includes("--name"))
assert.ok(upgradeCommand(site, "unix").endsWith('--upgrade --openssl "$openssl_bin" --curl "$curl_bin")'))
assert.ok(uninstallCommand(site, "unix").endsWith('--uninstall --openssl "$openssl_bin" --curl "$curl_bin")'))

const windows = installCommand(site, "tok123", 5, "Ethernet", "windows", PUB)
assert.ok(windows.includes("https://probe.example.com/install.ps1.sig"))
assert.ok(windows.indexOf("openssl.exe pkeyutl -verify") < windows.indexOf("[scriptblock]::Create"))
assert.ok(windows.includes("-Server 'https://probe.example.com' -Token 'tok123' -Interval 5 -Iface 'Ethernet' -AdminPubkey '" + PUB + "'"))
assert.ok(registerCommand(site, "reg789", undefined, undefined, "windows", PUB).includes("-Register 'reg789'"))
const winNamed = registerCommand(site, "reg789", 10, undefined, "windows", PUB, "Win 'Edge' 01")
assert.ok(winNamed.includes(`-Register 'reg789' -Name 'Win ''Edge'' 01' -Interval 10 -AdminPubkey '${PUB}'; } finally {`))
assert.ok(!registerCommand(site, "reg789", undefined, undefined, "windows", PUB, "  ").includes("-Name"))
assert.ok(upgradeCommand(site, "windows").includes("[IO.File]::ReadAllText($script))) -Upgrade;"))
assert.ok(uninstallCommand(site, "windows").includes("[IO.File]::ReadAllText($script))) -Uninstall;"))

assert.ok(installCommand(site, "tok123", undefined, undefined, "unix", "").includes("--admin-pubkey ''"))
assert.ok(installCommand(site, "tok123", undefined, undefined, "windows", "").includes("-AdminPubkey ''"))
assert.ok(!installCommand(site, "tok123", undefined, undefined, "unix").includes("admin-pubkey"))
assert.ok(!installCommand(site, "tok123", undefined, undefined, "unix", "invalid public key").includes("admin-pubkey"))
assert.equal(installCommand("http://127.0.0.1:9911", "tok123", undefined, undefined), "")

console.log("Unix & Windows PowerShell command builder checks passed")
