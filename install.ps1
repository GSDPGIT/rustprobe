#Requires -Version 5.1
<#
.SYNOPSIS
    Installs, upgrades, or uninstalls RustProbe Agent on Windows.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\install.ps1 -Server https://hub.example.com -Token <TOKEN>
    powershell -ExecutionPolicy Bypass -File .\install.ps1 -Server https://hub.example.com -Register <KEY> -Name "Win-HKG-01"
    powershell -ExecutionPolicy Bypass -File .\install.ps1 -Upgrade
    powershell -ExecutionPolicy Bypass -File .\install.ps1 -Uninstall
#>
[CmdletBinding()]
param(
    [string]$Server = "",
    [string]$Token = "",
    [string]$Register = "",
    [string]$Name = "",
    [string]$Iface = "",
    [int]$Interval = 0,
    [string]$Binary = "",
    [string]$OpenSsl = "",
    [string]$AdminPubkey = "",
    [switch]$Insecure,
    [switch]$AllowPrivatePing,
    [switch]$NoCbor,
    [switch]$Upgrade,
    [switch]$Uninstall
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$Repo = if ($env:RUSTPROBE_REPO) { $env:RUSTPROBE_REPO } elseif ($env:LEE_PROBE_REPO) { $env:LEE_PROBE_REPO } else { "GSDPGIT/rustprobe" }
$Root = Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::CommonApplicationData)) "RustProbe"
$BinPath = Join-Path $Root "rustprobe-agent.exe"
$OldBinPath = Join-Path $Root "rustprobe-agent.exe.old"
$EnvFile = Join-Path $Root "agent.env"
$ReleaseFile = Join-Path $Root "agent.release-version"
$StateDir = Join-Path $Root "state"
$ReadyPid = Join-Path $StateDir "ready.pid"
$RecoveryDir = Join-Path $Root ".agent-recovery"
$ServiceName = "RustProbeAgent"
$LegacyTaskName = "LeeProbeAgent"
$ServiceAccount = "NT SERVICE\$ServiceName"
$ServiceKey = "HKLM:\SYSTEM\CurrentControlSet\Services\$ServiceName"
$SystemSid = [System.Security.Principal.SecurityIdentifier]::new("S-1-5-18")
$AdministratorsSid = [System.Security.Principal.SecurityIdentifier]::new("S-1-5-32-544")

function Test-Administrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Fail([string]$Message) {
    [Console]::Error.WriteLine("error: $Message")
    exit 1
}

function Invoke-SC {
    $info = [System.Diagnostics.ProcessStartInfo]::new()
    $info.FileName = Join-Path ([Environment]::SystemDirectory) "sc.exe"
    $info.Arguments = ($args | ForEach-Object {
        '"' + [regex]::Replace([string]$_, '(\\*)("|$)', {
            param($m)
            $m.Groups[1].Value + $m.Groups[1].Value + $(if ($m.Groups[2].Value) { '\"' })
        }) + '"'
    }) -join ' '
    $info.UseShellExecute = $false
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $process = [System.Diagnostics.Process]::Start($info)
    try {
        $output = $process.StandardOutput.ReadToEnd()
        $errors = $process.StandardError.ReadToEnd()
        $process.WaitForExit()
        if ($process.ExitCode -ne 0) { throw "sc.exe $($args[0]) failed ($($process.ExitCode)): $output $errors" }
        return $output
    } finally {
        $process.Dispose()
    }
}

function Assert-TrustedPath([string]$Path) {
    $entry = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    if (-not $entry) { return }
    if (($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "reparse points are not permitted in the service installation: $Path"
    }
    $owner = (Get-Acl -LiteralPath $Path).GetOwner([System.Security.Principal.SecurityIdentifier])
    if ($owner -ne $AdministratorsSid -and $owner -ne $SystemSid) {
        $current = [Security.Principal.WindowsIdentity]::GetCurrent().User
        if ($owner -ne $current) { throw "untrusted owner for $Path ($owner)" }
    }
}

function Protect-ServiceDirectory([string]$Path, [string]$ServiceRights) {
    Assert-TrustedPath $Path
    $serviceSidOutput = (Invoke-SC showsid $ServiceName) -join [Environment]::NewLine
    $sidText = [regex]::Match($serviceSidOutput, 'S-1-5-80(?:-\d+){5}').Value
    if (-not $sidText) { throw "could not determine service SID" }
    $serviceSid = [System.Security.Principal.SecurityIdentifier]::new($sidText)
    $inherits = [System.Security.AccessControl.InheritanceFlags]"ContainerInherit, ObjectInherit"
    $acl = [System.Security.AccessControl.DirectorySecurity]::new()
    $acl.SetOwner($AdministratorsSid)
    $acl.SetAccessRuleProtection($true, $false)
    $acl.AddAccessRule([System.Security.AccessControl.FileSystemAccessRule]::new($SystemSid, "FullControl", $inherits, "None", "Allow"))
    $acl.AddAccessRule([System.Security.AccessControl.FileSystemAccessRule]::new($AdministratorsSid, "FullControl", $inherits, "None", "Allow"))
    if ($ServiceRights) {
        $acl.AddAccessRule([System.Security.AccessControl.FileSystemAccessRule]::new($serviceSid, $ServiceRights, $inherits, "None", "Allow"))
    }
    if (Test-Path -LiteralPath $Path -PathType Container) {
        Set-Acl -LiteralPath $Path -AclObject $acl
    } elseif (Test-Path -LiteralPath $Path) {
        throw "$Path is not a directory"
    } elseif ($PSVersionTable.PSVersion.Major -le 5) {
        [void][IO.Directory]::CreateDirectory($Path, $acl)
    } else {
        [void][System.IO.FileSystemAclExtensions]::CreateDirectory($acl, $Path)
    }
    Assert-TrustedPath $Path
    $actual = Get-Acl -LiteralPath $Path
    if (-not $actual.AreAccessRulesProtected -or
        $actual.GetOwner([System.Security.Principal.SecurityIdentifier]) -ne $AdministratorsSid) {
        throw "unable to establish a protected service ACL on $Path"
    }
    $trusted = @($SystemSid.Value, $AdministratorsSid.Value)
    if ($ServiceRights) { $trusted += $serviceSid.Value }
    foreach ($rule in $actual.GetAccessRules($true, $true, [System.Security.Principal.SecurityIdentifier])) {
        if ($rule.IdentityReference.Value -notin $trusted) { throw "unexpected service directory ACL on $Path" }
    }
}

function Protect-AgentFile([string]$Path) {
    $result = & (Join-Path ([Environment]::SystemDirectory) "icacls.exe") $Path /reset 2>&1
    if ($LASTEXITCODE -ne 0) { throw "could not apply the protected directory ACL: $($result -join ' ')" }
    Assert-TrustedPath $Path
}

function Assert-ValidToken([string]$Value) {
    if ([string]::IsNullOrEmpty($Value) -or $Value -notmatch '^[A-Za-z0-9._~+/=-]+$') {
        Fail "invalid token: must be non-empty and contain only [A-Za-z0-9._~+/-=]"
    }
}

function Assert-ValidServer([string]$Value) {
    if ([string]::IsNullOrWhiteSpace($Value) -or $Value -match '[\s\x00-\x1f\x7f"''$`;&|()<>]') {
        Fail "invalid server URL: must not contain whitespace, quotes, or shell metacharacters"
    }
}

function Assert-ValidIface([string]$Value) {
    if ([string]::IsNullOrEmpty($Value)) { return }
    if ($Value -notmatch '^[A-Za-z0-9._, ()#-]+$' -or ",$Value," -match ',-,' -or ",$Value," -match ',--') {
        Fail "-Iface takes full adapter names separated by commas, each optionally led by -"
    }
}

function Assert-ValidPubkey([string]$Value) {
    if ([string]::IsNullOrEmpty($Value)) { return }
    if ($Value -notmatch '^[A-Za-z0-9+/=_-]{32,128}$') {
        Fail "-AdminPubkey must be a 64-char hex or Base64URL 32-byte Ed25519 public key"
    }
}

function Read-EnvMap([string]$Path) {
    $map = @{}
    if (-not (Test-Path -LiteralPath $Path)) { return $map }
    foreach ($line in Get-Content -LiteralPath $Path -Encoding UTF8) {
        $idx = $line.IndexOf('=')
        if ($idx -gt 0) {
            $k = $line.Substring(0, $idx).Trim()
            $v = $line.Substring($idx + 1)
            $map[$k] = $v
        }
    }
    return $map
}

function Get-AgentServiceState {
    $service = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
    if (-not $service) { return }
    try { return [string]$service.Status } finally { $service.Dispose() }
}

function Get-LegacyAgentTask {
    Get-ScheduledTask -TaskName $LegacyTaskName -TaskPath "\" -ErrorAction SilentlyContinue
}

function Wait-AgentServiceState([string]$State) {
    $limit = [DateTime]::UtcNow.AddSeconds(30)
    do {
        if ((Get-AgentServiceState) -eq $State) { return }
        Start-Sleep -Milliseconds 250
    } while ([DateTime]::UtcNow -lt $limit)
    throw "service $ServiceName did not reach the $State state"
}

function Stop-AgentService {
    $state = Get-AgentServiceState
    if (-not $state -or $state -eq "Stopped") { return }
    if ($state -ne "StopPending") { Stop-Service -Name $ServiceName -NoWait }
    Wait-AgentServiceState "Stopped"
}

function Get-AgentSnapshot {
    $state = Get-AgentServiceState
    if ($state -and $state -notin @("Running", "Stopped")) { throw "service must settle before installation: $state" }
    $config = if ($state) { Get-ItemProperty -LiteralPath $ServiceKey }
    if ($config -and $config.ObjectName -notin @("LocalSystem", $ServiceAccount)) {
        throw "migrate the service from its custom account before replacing it"
    }
    $start = if ($config) {
        switch ([int]$config.Start) {
            2 {
                if ($config.PSObject.Properties["DelayedAutoStart"] -and $config.DelayedAutoStart) { "delayed-auto" }
                else { "auto" }
            }
            3 { "demand" }
            4 { "disabled" }
            default { throw "unsupported service startup type: $($config.Start)" }
        }
    }
    $legacy = Get-LegacyAgentTask
    return [PSCustomObject]@{
        ServicePresent = [bool]$config
        Running = $state -eq "Running"
        ImagePath = $(if ($config) { [string]$config.ImagePath })
        Account = $(if ($config) { [string]$config.ObjectName })
        Start = $start
        LegacyRunning = [bool]($legacy -and $legacy.State -eq "Running")
        LegacyEnabled = [bool]($legacy -and $legacy.Settings.Enabled)
    }
}

function Set-AgentFile([string]$Source, [string]$Destination) {
    if ([IO.File]::Exists($Destination)) {
        [IO.File]::Replace($Source, $Destination, [NullString]::Value)
    } else {
        [IO.File]::Move($Source, $Destination)
    }
    Protect-AgentFile $Destination
}

function Save-AgentTransaction($Snapshot, [string]$Stage) {
    $prepared = Join-Path $Stage "previous"
    Protect-ServiceDirectory $prepared ""
    foreach ($file in @($BinPath, $EnvFile, $ReleaseFile)) {
        if (Test-Path -LiteralPath $file) { Copy-Item -LiteralPath $file -Destination $prepared }
    }
    $Snapshot | ConvertTo-Json -Compress | Set-Content -LiteralPath (Join-Path $prepared "service.json") -Encoding UTF8
    # Publish only a complete recovery directory. Everything before this rename can be discarded.
    [IO.Directory]::Move($prepared, $RecoveryDir)
}

function Start-AgentReplacement {
    # Before this point recovery only needs to resume the original processes.
    $marker = [IO.File]::Open((Join-Path $RecoveryDir "replacing"), "CreateNew", "Write", "None")
    $marker.Dispose()
}

function Restore-AgentTransaction([string]$Stage) {
    Assert-TrustedPath $RecoveryDir
    $snapshot = Get-Content -LiteralPath (Join-Path $RecoveryDir "service.json") -Raw | ConvertFrom-Json
    if ([IO.File]::Exists((Join-Path $RecoveryDir "replacing"))) {
        Stop-AgentService
        foreach ($file in @($BinPath, $EnvFile, $ReleaseFile)) {
            $name = Split-Path -Leaf $file
            $backup = Join-Path $RecoveryDir $name
            if (Test-Path -LiteralPath $backup) {
                $replacement = Join-Path $Stage "$name.restore"
                Copy-Item -LiteralPath $backup -Destination $replacement -Force
                Set-AgentFile $replacement $file
            } elseif (Test-Path -LiteralPath $file) {
                Remove-Item -LiteralPath $file -Force
            }
        }
        if ($snapshot.ServicePresent) {
            Invoke-SC config $ServiceName binPath= $snapshot.ImagePath obj= $snapshot.Account start= $snapshot.Start | Out-Null
        } elseif (Get-AgentServiceState) {
            Invoke-SC delete $ServiceName | Out-Null
        }
    }
    if ($snapshot.ServicePresent -and $snapshot.Running -and (Get-AgentServiceState) -ne "Running") {
        if ($snapshot.Start -eq "disabled") { Invoke-SC config $ServiceName start= demand | Out-Null }
        try {
            if ((Get-AgentServiceState) -eq "StopPending") { Wait-AgentServiceState "Stopped" }
            Start-Service -Name $ServiceName
            Wait-AgentServiceState "Running"
        } finally {
            if ($snapshot.Start -eq "disabled") { Invoke-SC config $ServiceName start= disabled | Out-Null }
        }
    }
    if ($snapshot.LegacyEnabled) { Enable-ScheduledTask -TaskName $LegacyTaskName -TaskPath "\" | Out-Null }
    if ($snapshot.LegacyRunning -and (Get-LegacyAgentTask).State -ne "Running") {
        Start-ScheduledTask -TaskName $LegacyTaskName -TaskPath "\"
    }
    [IO.Directory]::Move($RecoveryDir, (Join-Path $Stage "restored"))
}

function Wait-AgentReady {
    $limit = [DateTime]::UtcNow.AddSeconds(45)
    do {
        $entry = Get-Item -LiteralPath $ReadyPid -Force -ErrorAction SilentlyContinue
        if ($entry -and -not $entry.PSIsContainer -and
            ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0 -and $entry.Length -le 24) {
            try { $marker = Get-Content -LiteralPath $ReadyPid -Raw -ErrorAction Stop }
            catch [System.IO.IOException] { $marker = $null }
            if ($marker -and $marker.Trim() -match '^[1-9][0-9]*$') {
                $service = Get-CimInstance -ClassName Win32_Service -Filter "Name='$ServiceName'" -OperationTimeoutSec 5
                if ($service -and $service.State -eq "Running" -and $marker.Trim() -eq [string]$service.ProcessId) { return }
            }
        }
        Start-Sleep -Seconds 1
    } while ([DateTime]::UtcNow -lt $limit)
    throw "new agent did not reach authenticated Hub readiness within 45 seconds"
}

if (-not (Test-Administrator)) {
    Fail "run PowerShell as Administrator"
}

Protect-ServiceDirectory $Root "ReadAndExecute"
$installLockPath = Join-Path $Root ".agent-install.lock"
Assert-TrustedPath $installLockPath
try { $installLock = [IO.File]::Open($installLockPath, "OpenOrCreate", "ReadWrite", "None") }
catch [System.IO.IOException] { throw "could not lock the agent installation: $($_.Exception.Message)" }
$Stage = $null

try {
    foreach ($file in @($BinPath, $OldBinPath, $EnvFile, $ReleaseFile)) {
        Assert-TrustedPath $file
        if (Test-Path -LiteralPath $file -PathType Container) { throw "expected an installation file at $file" }
        if ([IO.File]::Exists($file)) { Protect-AgentFile $file }
    }
    Assert-TrustedPath $StateDir
    Assert-TrustedPath $RecoveryDir
    $Stage = Join-Path $Root (".agent-stage-" + [Guid]::NewGuid().ToString("N"))
    Protect-ServiceDirectory $Stage ""
    if (Test-Path -LiteralPath $RecoveryDir) {
        Write-Host "restoring the previous installation after an interrupted update"
        Restore-AgentTransaction $Stage
    }

    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    } catch {
        # Ignore on runtimes where system TLS defaults are enforced by the OS.
    }

    if ($Uninstall) {
        if (Get-AgentServiceState) {
            Stop-AgentService
            Invoke-SC delete $ServiceName | Out-Null
        }
        $legacy = Get-LegacyAgentTask
        if ($legacy) {
            if ($legacy.Settings.Enabled) { Disable-ScheduledTask -TaskName $LegacyTaskName -TaskPath "\" | Out-Null }
            if ($legacy.State -eq "Running") { Stop-ScheduledTask -TaskName $LegacyTaskName -TaskPath "\" }
            Unregister-ScheduledTask -TaskName $LegacyTaskName -TaskPath "\" -Confirm:$false
        }
        Get-Process -Name "rustprobe-agent" -ErrorAction SilentlyContinue |
            Where-Object { $_.Path -eq $BinPath } |
            Stop-Process -Force -PassThru |
            Wait-Process -Timeout 15
        foreach ($f in @($BinPath, $OldBinPath, $EnvFile, $ReleaseFile)) {
            if (Test-Path -LiteralPath $f) {
                Remove-Item -LiteralPath $f -Force
            }
        }
        Write-Host "rustprobe-agent uninstalled"
        exit 0
    }

    $prevEnv = Read-EnvMap -Path $EnvFile

    if ($Upgrade) {
        if ($Token -or $Register) {
            Fail "-Upgrade takes neither -Token nor -Register; it reuses $EnvFile"
        }
        if (-not $Server -and $prevEnv.ContainsKey("RUSTPROBE_SERVER")) {
            $Server = $prevEnv["RUSTPROBE_SERVER"]
        }
        if ($prevEnv.ContainsKey("RUSTPROBE_TOKEN")) {
            $Token = $prevEnv["RUSTPROBE_TOKEN"]
        }
        if (-not $Server -or -not $Token) {
            Fail "no existing installation found in $EnvFile; run a full install first"
        }
        Assert-ValidToken $Token
    }

    if (-not $Server -or (-not $Token -and -not $Register) -or ($Token -and $Register)) {
        Fail "usage: install.ps1 -Server URL (-Token TOKEN | -Register KEY) [-Name NAME] [-Interval SECONDS] [-Iface LIST] [-Binary FILE] [-OpenSsl FILE] [-Insecure] [-AllowPrivatePing]"
    }

    if ($Name -and $Token) {
        Fail "-Name applies only with -Register; rename an existing node in the hub panel"
    }
    if ($Binary -and -not (Test-Path -LiteralPath $Binary -PathType Leaf)) {
        Fail "-Binary file does not exist: $Binary"
    }
    if ($OpenSsl -and (-not [IO.Path]::IsPathRooted($OpenSsl) -or -not (Test-Path -LiteralPath $OpenSsl -PathType Leaf))) {
        Fail "-OpenSsl must be an absolute path to an openssl.exe executable: $OpenSsl"
    }

    if ($Interval -eq 0) {
        if ($prevEnv.ContainsKey("RUSTPROBE_INTERVAL") -and $prevEnv["RUSTPROBE_INTERVAL"] -match '^\d+$') {
            $Interval = [int]$prevEnv["RUSTPROBE_INTERVAL"]
            Write-Host "keeping -Interval $Interval from previous install"
        } else {
            $Interval = 1
        }
    }
    if ($Interval -lt 1 -or $Interval -gt 3600) {
        Fail "-Interval must be between 1 and 3600"
    }

    if (-not $PSBoundParameters.ContainsKey("Iface") -and $prevEnv.ContainsKey("RUSTPROBE_IFACE")) {
        $Iface = $prevEnv["RUSTPROBE_IFACE"]
        if ($Iface) { Write-Host "keeping -Iface '$Iface' from previous install" }
    }
    Assert-ValidIface $Iface

    if (-not $AllowPrivatePing -and $prevEnv["RUSTPROBE_ALLOW_PRIVATE_PING"] -eq "1") {
        $AllowPrivatePing = [switch]::Present
        Write-Host "keeping -AllowPrivatePing from previous install"
    }
    if (-not $NoCbor -and $prevEnv.ContainsKey("RUSTPROBE_CBOR") -and $prevEnv["RUSTPROBE_CBOR"] -match '^(0|false|no|off)$') {
        $NoCbor = [switch]::Present
        Write-Host "keeping -NoCbor from previous install"
    }
    if ($Upgrade -and -not $PSBoundParameters.ContainsKey("Insecure") -and $prevEnv["RUSTPROBE_INSECURE"] -eq "1") {
        $Insecure = [switch]::Present
        Write-Host "keeping -Insecure from previous install"
    }
    if (-not $PSBoundParameters.ContainsKey("AdminPubkey") -and $prevEnv.ContainsKey("RUSTPROBE_ADMIN_PUBKEY")) {
        $AdminPubkey = $prevEnv["RUSTPROBE_ADMIN_PUBKEY"]
        if ($AdminPubkey) { Write-Host "keeping -AdminPubkey from previous install" }
    }
    Assert-ValidPubkey $AdminPubkey

    Assert-ValidServer $Server
    if ($Server -notmatch '^[A-Za-z][A-Za-z0-9+.-]*://') {
        $scheme = if ($Insecure) { "http" } else { "https" }
        $Server = "${scheme}://$Server"
    }
    $Server = $Server.TrimEnd('/')
    $uri = $null
    if (-not [Uri]::TryCreate($Server, [UriKind]::Absolute, [ref]$uri)) {
        Fail "invalid server URL: $Server"
    }
    if (-not [string]::IsNullOrEmpty($uri.UserInfo)) {
        Fail "server URL must not contain userinfo ('@')"
    }
    $isLoopback = $uri.IsLoopback
    if ($uri.Scheme -eq "http" -and -not $isLoopback -and -not $Insecure) {
        Fail "refusing plaintext http:// to a remote hub; use https://, or pass -Insecure if it has no TLS"
    }
    if ($uri.Scheme -ne "https" -and $uri.Scheme -ne "http") {
        Fail "server URL scheme must be https:// or http://"
    }
    if ($Token) {
        Assert-ValidToken $Token
    } else {
        Assert-ValidToken $Register
    }

    $archRaw = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
    $Arch = switch ($archRaw.ToUpperInvariant()) {
        "AMD64" { "x86_64" }
        "ARM64" { "aarch64" }
        default { Fail "unsupported Windows architecture: $archRaw" }
    }

    $AssetName = "rustprobe-agent-$Arch-pc-windows-msvc.exe"
    $HubDownloadUrl = "$Server/agent/windows-$Arch"
    $GhDownloadUrl = "https://github.com/$Repo/releases/latest/download/$AssetName"

    $StageExe = Join-Path $Stage "rustprobe-agent.exe"
    $SigFile = Join-Path $Stage "agent.sig"
    $ManifestFile = Join-Path $Stage "agent.release"
    $ManifestSig = Join-Path $Stage "agent.release.sig"
    $releasePem = Join-Path $Stage "release.pem"
    $version = $null

    if ($Binary) {
        Write-Host "installing operator-supplied binary $Binary"
        Copy-Item -LiteralPath $Binary -Destination $StageExe
    } else {
        $opensslPath = if ($OpenSsl) {
            $OpenSsl
        } else {
            $opensslCmd = Get-Command openssl.exe -CommandType Application -ErrorAction SilentlyContinue
            if (-not $opensslCmd) {
                throw "OpenSSL 3+ from a trusted installation is required to verify the release; install OpenSSL 3+ or pass -OpenSsl C:\path\to\openssl.exe"
            }
            $opensslCmd.Source
        }
        $opensslVersion = ""
        try {
            $opensslVersion = [string]((& $opensslPath version 2>$null) | Select-Object -First 1)
        } catch {
            $opensslVersion = ""
        }
        $opensslVersion = $opensslVersion.Trim()
        if ($LASTEXITCODE -ne 0 -or $opensslVersion -notmatch '^OpenSSL ([3-9]|[1-9][0-9]+)\.') {
            throw "OpenSSL 3+ is required to verify release signatures (found '$opensslVersion' at $opensslPath); install OpenSSL 3+ or pass -OpenSsl C:\path\to\openssl.exe"
        }
        @(
            '-----BEGIN PUBLIC KEY-----',
            'MCowBQYDK2VwAyEAXAlwfRSPPOCakPe7Bf0ty/Usd4RwVf4veSz+FFfrG6U=',
            '-----END PUBLIC KEY-----'
        ) | Set-Content -LiteralPath $releasePem -Encoding Ascii

        Write-Host "downloading rustprobe-agent (windows/$Arch)"
        $download = $null
        try {
            $download = Invoke-WebRequest -Uri $HubDownloadUrl -OutFile $StageExe -PassThru -UseBasicParsing -TimeoutSec 300 -MaximumRedirection 0
        } catch {
            Write-Host "hub binary endpoint unavailable; fetching the signed GitHub release"
        }
        if ($download) {
            foreach ($proof in @(
                @("x-lee-probe-signature", $SigFile),
                @("x-lee-probe-release", $ManifestFile),
                @("x-lee-probe-release-signature", $ManifestSig)
            )) {
                $encoded = [string]($download.Headers[$proof[0]] | Select-Object -First 1)
                if (-not $encoded) { throw "hub omitted $($proof[0]); upgrade the hub first" }
                [IO.File]::WriteAllBytes($proof[1], [Convert]::FromBase64String($encoded))
            }
        } else {
            Invoke-WebRequest -Uri $GhDownloadUrl -OutFile $StageExe -UseBasicParsing -TimeoutSec 300
            Invoke-WebRequest -Uri "$GhDownloadUrl.sig" -OutFile $SigFile -UseBasicParsing -TimeoutSec 30
            Invoke-WebRequest -Uri "$GhDownloadUrl.release" -OutFile $ManifestFile -UseBasicParsing -TimeoutSec 30
            Invoke-WebRequest -Uri "$GhDownloadUrl.release.sig" -OutFile $ManifestSig -UseBasicParsing -TimeoutSec 30
        }
        foreach ($proof in @(@($StageExe, $SigFile), @($ManifestFile, $ManifestSig))) {
            if ((Get-Item -LiteralPath $proof[1]).Length -ne 64) { throw "invalid Ed25519 release signature length" }
            & $opensslPath pkeyutl -verify -rawin -pubin -inkey $releasePem -in $proof[0] -sigfile $proof[1] | Out-Null
            if ($LASTEXITCODE -ne 0) { throw "agent release signature is invalid or OpenSSL 3+ is unavailable" }
        }
        $manifest = @(Get-Content -LiteralPath $ManifestFile -Encoding Ascii)
        $sha256 = (Get-FileHash -Algorithm SHA256 -LiteralPath $StageExe).Hash.ToLowerInvariant()
        if ($manifest.Count -ne 2 -or $manifest[0] -notmatch '^v[0-9]+\.[0-9]+\.[0-9]+$' -or
            $manifest[1] -cne "$sha256  $AssetName") { throw "signed release does not match this agent binary or platform" }
        $version = $manifest[0].Substring(1)
        if (Test-Path -LiteralPath $ReleaseFile) {
            $installed = (Get-Content -LiteralPath $ReleaseFile -Raw).Trim()
            if ([System.Version]$installed -gt [System.Version]$version) { throw "refusing to replace $installed with older release $version" }
        }
    }

    $fs = [System.IO.File]::OpenRead($StageExe)
    $reader = [System.IO.BinaryReader]::new($fs)
    try {
        if ($fs.Length -lt 64 -or $reader.ReadUInt16() -ne 0x5a4d) { throw "missing MZ executable header" }
        $fs.Position = 0x3c
        $pe = $reader.ReadUInt32()
        if ($pe -lt 64 -or [long]$pe + 6 -gt $fs.Length) { throw "invalid Windows executable header" }
        $fs.Position = $pe
        $expectedMachine = if ($Arch -eq "aarch64") { 0xaa64 } else { 0x8664 }
        if ($reader.ReadUInt32() -ne 0x00004550 -or $reader.ReadUInt16() -ne $expectedMachine) {
            throw "agent executable is not a Windows PE file for $Arch"
        }
    } finally {
        $reader.Dispose()
    }

    if (-not $Token) {
        $held = ""
        if ($prevEnv.ContainsKey("RUSTPROBE_SERVER") -and $prevEnv["RUSTPROBE_SERVER"].TrimEnd('/') -ieq $Server) {
            $cand = $prevEnv["RUSTPROBE_TOKEN"]
            if ($cand -and $cand -match '^[A-Za-z0-9._~+/=-]+$') {
                $held = $cand
            }
        }
        Write-Host ("registering {0} with the hub" -f $(if ($Name) { $Name } else { "this machine" }))
        $headers = @{
            "Authorization" = "Bearer $Register"
            "X-Node-Token"  = $held
        }
        $bodyBytes = [System.Text.Encoding]::UTF8.GetBytes($Name)
        $resp = Invoke-WebRequest -Uri "$Server/api/agent/register" -Method Post -Headers $headers -Body $bodyBytes -UseBasicParsing -TimeoutSec 30 -MaximumRedirection 0
        $Token = $resp.Content.Trim()
        Assert-ValidToken $Token
    }

    Protect-ServiceDirectory $StateDir "Modify"
    $snapshot = Get-AgentSnapshot
    $stagedEnv = Join-Path $Stage "agent.env"
    $stagedVersion = Join-Path $Stage "agent.release-version"

    $envLines = @(
        "RUSTPROBE_SERVER=$Server"
        "RUSTPROBE_TOKEN=$Token"
        "RUSTPROBE_INTERVAL=$Interval"
        "RUSTPROBE_OPS_STATE_DIR=$StateDir"
    )
    if ($Iface) { $envLines += "RUSTPROBE_IFACE=$Iface" }
    if ($Insecure) { $envLines += "RUSTPROBE_INSECURE=1" }
    if ($AllowPrivatePing) { $envLines += "RUSTPROBE_ALLOW_PRIVATE_PING=1" }
    if ($NoCbor) { $envLines += "RUSTPROBE_CBOR=0" }
    if ($AdminPubkey) { $envLines += "RUSTPROBE_ADMIN_PUBKEY=$AdminPubkey" }
    if ($prevEnv.ContainsKey("RUSTPROBE_OPS_RESTART_ALLOWLIST") -and $prevEnv["RUSTPROBE_OPS_RESTART_ALLOWLIST"]) {
        $allowlist = $prevEnv["RUSTPROBE_OPS_RESTART_ALLOWLIST"]
        if ($allowlist -match '[\x00-\x1f\x7f]') {
            Fail "invalid RUSTPROBE_OPS_RESTART_ALLOWLIST in ${EnvFile}: must not contain control characters"
        }
        $envLines += "RUSTPROBE_OPS_RESTART_ALLOWLIST=$allowlist"
    }
    if ($prevEnv.ContainsKey("RUSTPROBE_PATH_CONFIG") -and $prevEnv["RUSTPROBE_PATH_CONFIG"]) {
        $pathConfig = $prevEnv["RUSTPROBE_PATH_CONFIG"]
        if ($pathConfig -match '[\x00-\x1f\x7f]') {
            Fail "invalid RUSTPROBE_PATH_CONFIG in ${EnvFile}: must not contain control characters"
        }
        $envLines += "RUSTPROBE_PATH_CONFIG=$pathConfig"
    }
    [System.IO.File]::WriteAllLines($stagedEnv, $envLines, [System.Text.UTF8Encoding]::new($false))
    if ($version) { [IO.File]::WriteAllText($stagedVersion, $version) }

    Save-AgentTransaction $snapshot $Stage
    try {
        if ($snapshot.LegacyEnabled) { Disable-ScheduledTask -TaskName $LegacyTaskName -TaskPath "\" | Out-Null }
        if ($snapshot.LegacyRunning) { Stop-ScheduledTask -TaskName $LegacyTaskName -TaskPath "\" }
        Stop-AgentService
        Start-AgentReplacement
        Set-AgentFile $StageExe $BinPath
        Set-AgentFile $stagedEnv $EnvFile
        if (Test-Path -LiteralPath $ReadyPid) {
            $entry = Get-Item -LiteralPath $ReadyPid -Force
            if ($entry.PSIsContainer -or ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                throw "unexpected readiness marker in the agent state directory"
            }
            Remove-Item -LiteralPath $ReadyPid -Force
        }

        $svcBinCmd = '"{0}" --service --env-file "{1}"' -f $BinPath, $EnvFile
        if ($snapshot.ServicePresent) {
            $start = if ($snapshot.Start -eq "disabled") { "demand" } else { $snapshot.Start }
            Invoke-SC config $ServiceName binPath= $svcBinCmd obj= $ServiceAccount start= $start | Out-Null
        } else {
            Invoke-SC create $ServiceName binPath= $svcBinCmd obj= $ServiceAccount start= auto DisplayName= "RustProbe Agent" | Out-Null
            Invoke-SC description $ServiceName "RustProbe lightweight cross-platform telemetry agent" | Out-Null
            Invoke-SC failure $ServiceName reset= 86400 actions= restart/5000/restart/5000/restart/5000 | Out-Null
        }
        Start-Service -Name $ServiceName
        Wait-AgentReady
        if ($snapshot.Start -eq "disabled") { Invoke-SC config $ServiceName start= disabled | Out-Null }
        if ($snapshot.Start -eq "disabled" -or ($Upgrade -and $snapshot.ServicePresent -and -not $snapshot.Running)) {
            Stop-AgentService
        }
        if ($version) { Set-AgentFile $stagedVersion $ReleaseFile }
        [IO.Directory]::Move($RecoveryDir, (Join-Path $Stage "committed"))
    } catch {
        $failure = $_
        try {
            Restore-AgentTransaction $Stage
        } catch {
            throw "service update and rollback failed; run the installer again to retry recovery from $RecoveryDir. Update error: $failure. Recovery error: $_"
        }
        throw $failure
    }

    if (Get-LegacyAgentTask) {
        try { Unregister-ScheduledTask -TaskName $LegacyTaskName -TaskPath "\" -Confirm:$false }
        catch { Write-Warning "the old scheduled task could not be removed: $_" }
    }
    if (Test-Path -LiteralPath $OldBinPath) { Remove-Item -LiteralPath $OldBinPath -Force -ErrorAction Continue }
    if ((Get-AgentServiceState) -eq "Running") {
        Write-Host "rustprobe-agent installed, running, and connected to the Hub"
    } else {
        Write-Host "rustprobe-agent connected to the Hub during verification; existing stopped service state preserved"
    }
} finally {
    try {
        if ($Stage -and (Test-Path -LiteralPath $Stage)) {
            Assert-TrustedPath $Stage
            Remove-Item -LiteralPath $Stage -Force -Recurse -ErrorAction Continue
        }
    } finally {
        $installLock.Dispose()
    }
}
