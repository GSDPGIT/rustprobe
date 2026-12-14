#Requires -Version 5.1

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$installer = Join-Path (Split-Path -Parent $PSScriptRoot) "install.ps1"
$tokens = $null
$errors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile($installer, [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw ($errors -join "`n") }

# Exercise the installer functions against NTFS files on the runner. SCM and
# Task Scheduler stand-ins keep this test independent of an elevated token.
$needed = @("Set-AgentFile", "Save-AgentTransaction", "Start-AgentReplacement", "Restore-AgentTransaction", "Wait-AgentReady")
$functions = $ast.FindAll({
    param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -in $needed
}, $false)
if ($functions.Count -ne $needed.Count) { throw "installer transaction functions are missing" }
foreach ($function in $functions) { . ([ScriptBlock]::Create($function.Extent.Text)) }

function Assert-Equal($Actual, $Expected) {
    if ($Actual -cne $Expected) { throw "expected '$Expected', got '$Actual'" }
}

function Assert-TrustedPath([string]$Path) {
    if (-not ([IO.Path]::GetFullPath($Path)).StartsWith("$Fixture\", [StringComparison]::OrdinalIgnoreCase)) {
        throw "test path escaped its fixture directory: $Path"
    }
}

function Protect-ServiceDirectory([string]$Path, [string]$ServiceRights) {
    Assert-TrustedPath $Path
    Assert-Equal $ServiceRights ""
    [void][IO.Directory]::CreateDirectory($Path)
}

function Protect-AgentFile([string]$Path) {
    Assert-TrustedPath $Path
    if (-not [IO.File]::Exists($Path)) { throw "candidate file is missing: $Path" }
}

function Stop-AgentService { if ($script:ServiceState) { $script:ServiceState = "Stopped" } }
function Get-AgentServiceState { return $script:ServiceState }
function Wait-AgentServiceState([string]$State) { Assert-Equal $script:ServiceState $State }
function Get-LegacyAgentTask {
    return [PSCustomObject]@{ State = $(if ($script:LegacyRunning) { "Running" } else { "Ready" }) }
}

function Start-Service([string]$Name) {
    Assert-Equal $Name $ServiceName
    if ($script:StartFails) { throw "simulated SCM start failure" }
    $script:ServiceState = "Running"
}

function Invoke-SC {
    switch ($args[0]) {
        "config" {
            Assert-Equal $args[1] $ServiceName
            if ($args[2] -eq "binPath=") { $script:ServiceImage = $args[3] }
            $script:ServiceMode = $args[-1]
        }
        "delete" { $script:ServiceState = $null }
        default { throw "unexpected service command: $args" }
    }
}

function Enable-ScheduledTask([string]$TaskName, [string]$TaskPath) {
    Assert-Equal $TaskName $LegacyTaskName
    $script:LegacyEnabled = $true
}

function Start-ScheduledTask([string]$TaskName, [string]$TaskPath) {
    Assert-Equal $TaskName $LegacyTaskName
    $script:LegacyRunning = $true
}

function Get-CimInstance([string]$ClassName, [string]$Filter, [int]$OperationTimeoutSec) {
    Assert-Equal $ClassName "Win32_Service"
    Assert-Equal $Filter "Name='$ServiceName'"
    return [PSCustomObject]@{ State = "Running"; ProcessId = 42 }
}

$Fixture = [IO.Path]::Combine([IO.Path]::GetTempPath(), ("lee-probe-install-test-" + [Guid]::NewGuid().ToString("N")))
[void][IO.Directory]::CreateDirectory($Fixture)
try {
    $Stage = Join-Path $Fixture "stage"
    [void][IO.Directory]::CreateDirectory($Stage)
    $BinPath = Join-Path $Fixture "rustprobe-agent.exe"
    $EnvFile = Join-Path $Fixture "agent.env"
    $ReleaseFile = Join-Path $Fixture "agent.release-version"
    $RecoveryDir = Join-Path $Fixture ".agent-recovery"
    $ReadyPid = Join-Path $Fixture "ready.pid"
    $ServiceName = "FixtureAgent"
    $LegacyTaskName = "FixtureTask"
    $script:ServiceState = "Running"
    $script:StartFails = $true
    $script:LegacyEnabled = $false
    $script:LegacyRunning = $false

    $settings = [PSCustomObject]@{
        ServicePresent = $true; Running = $true; ImagePath = '"C:\Old Agent\agent.exe"'; Account = "LocalSystem"
        Start = "delayed-auto"; LegacyEnabled = $true; LegacyRunning = $true
    }
    [IO.File]::WriteAllText($BinPath, "previous binary")
    [IO.File]::WriteAllText($EnvFile, "previous config")
    [IO.File]::WriteAllText($ReleaseFile, "5.0.0")
    Save-AgentTransaction $settings $Stage
    Start-AgentReplacement

    $candidate = Join-Path $Stage "candidate.exe"
    [IO.File]::WriteAllText($candidate, "new binary")
    Set-AgentFile $candidate $BinPath
    Assert-Equal ([IO.File]::ReadAllText($BinPath)) "new binary"
    [IO.File]::WriteAllText($EnvFile, "new config")
    [IO.File]::WriteAllText($ReleaseFile, "5.1.0")

    try { Restore-AgentTransaction $Stage; throw "partial rollback should have failed" }
    catch { Assert-Equal $_.Exception.Message "simulated SCM start failure" }
    Assert-Equal ([IO.Directory]::Exists($RecoveryDir)) $true

    # Next invocation has a new temporary stage and reuses the same journal.
    $script:StartFails = $false
    $retryStage = Join-Path $Fixture "retry"
    [void][IO.Directory]::CreateDirectory($retryStage)
    Restore-AgentTransaction $retryStage
    Assert-Equal ([IO.Directory]::Exists($RecoveryDir)) $false
    Assert-Equal ([IO.File]::ReadAllText($BinPath)) "previous binary"
    Assert-Equal ([IO.File]::ReadAllText($EnvFile)) "previous config"
    Assert-Equal ([IO.File]::ReadAllText($ReleaseFile)) "5.0.0"
    Assert-Equal $script:ServiceImage $settings.ImagePath
    Assert-Equal $script:ServiceMode "delayed-auto"
    Assert-Equal $script:ServiceState "Running"
    Assert-Equal $script:LegacyEnabled $true
    Assert-Equal $script:LegacyRunning $true

    [IO.File]::WriteAllText($ReadyPid, "42`n")
    Wait-AgentReady

    Remove-Item -LiteralPath $BinPath, $EnvFile, $ReleaseFile
    $settings.ServicePresent = $false
    $settings.LegacyEnabled = $false
    $settings.LegacyRunning = $false
    Save-AgentTransaction $settings $Stage
    Start-AgentReplacement
    [IO.File]::WriteAllText($candidate, "first install")
    Set-AgentFile $candidate $BinPath
    Restore-AgentTransaction $Stage
    Assert-Equal ([IO.File]::Exists($BinPath)) $false
    Assert-Equal ([IO.Directory]::Exists($RecoveryDir)) $false
    Assert-Equal $script:ServiceState $null

    # Before file replacement, recovery must leave an already running service alone.
    $beforeStopStage = Join-Path $Fixture "before-stop"
    [void][IO.Directory]::CreateDirectory($beforeStopStage)
    $settings.ServicePresent = $true
    $script:ServiceState = "Running"
    $script:StartFails = $true
    [IO.File]::WriteAllText($BinPath, "unchanged binary")
    Save-AgentTransaction $settings $beforeStopStage
    Restore-AgentTransaction $beforeStopStage
    Assert-Equal ([IO.File]::ReadAllText($BinPath)) "unchanged binary"
    Assert-Equal $script:ServiceState "Running"

    Write-Host "Windows agent file transaction, retry, and readiness checks passed"
} finally {
    $temporaryRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\') + '\'
    if (([IO.Path]::GetFullPath($Fixture)).StartsWith($temporaryRoot, [StringComparison]::OrdinalIgnoreCase)) {
        Remove-Item -LiteralPath $Fixture -Force -Recurse
    }
}
