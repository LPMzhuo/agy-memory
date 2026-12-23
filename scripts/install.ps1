<#
.SYNOPSIS
    Installs agy-memory binaries and Antigravity plugin files on Windows.

.DESCRIPTION
    Creates runtime directories, copies the compiled agy-memory.exe binary,
    deploys plugin assets (plugin.json, rules, skills, agents) with rewritten
    Windows paths, and generates Windows-adapted mcp_config.json and hooks.json
    inside the target Antigravity plugin directory.

    This script never reads or modifies %USERPROFILE%\.gemini\config\config.json.

.PARAMETER InstallDir
    Directory where agy-memory.exe and engram.exe live.
    Defaults to %LOCALAPPDATA%\agy-memory\bin.

.PARAMETER DataDir
    Runtime agy-memory workspace root (AGY_MEMORY_HOME).
    Defaults to %USERPROFILE%\.agy-memory.

.PARAMETER EngramDataDir
    Runtime Engram SQLite data directory (ENGRAM_DATA_DIR).
    Defaults to %USERPROFILE%\.engram.

.PARAMETER PluginDir
    Destination Antigravity plugin directory.
    Defaults to %USERPROFILE%\.gemini\config\plugins\agy-memory.

.PARAMETER SourceDir
    Root of the agy-memory repository. Defaults to the parent of scripts\.

.PARAMETER DisableAutoConsolidate
    Sets AGY_MEMORY_AUTO_CONSOLIDATE=0 in mcp_config.json and sets
    auto_consolidate.enabled=false in <DataDir>\config.json.

.PARAMETER Build
    Runs `cargo build --release -p agy-memory-cli` in SourceDir before installing.
#>
[CmdletBinding()]
param(
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'agy-memory\bin'),
    [string]$DataDir = (Join-Path $env:USERPROFILE '.agy-memory'),
    [string]$EngramDataDir = (Join-Path $env:USERPROFILE '.engram'),
    [string]$PluginDir = (Join-Path $env:USERPROFILE '.gemini\config\plugins\agy-memory'),
    [string]$SourceDir = (Split-Path -Parent $PSScriptRoot),
    [switch]$DisableAutoConsolidate,
    [switch]$Build
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$Utf8NoBom = New-Object System.Text.UTF8Encoding($false)

function Resolve-NormalizedPath {
    param([Parameter(Mandatory)][string]$Path)
    return [System.IO.Path]::GetFullPath($Path)
}

function Test-SamePath {
    param(
        [Parameter(Mandatory)][string]$PathA,
        [Parameter(Mandatory)][string]$PathB
    )
    $normA = (Resolve-NormalizedPath -Path $PathA).TrimEnd('\', '/')
    $normB = (Resolve-NormalizedPath -Path $PathB).TrimEnd('\', '/')
    return [string]::Equals($normA, $normB, [System.StringComparison]::OrdinalIgnoreCase)
}

function Format-CommandExe {
    param([Parameter(Mandatory)][string]$ExePath)
    if ($ExePath -match '\s') {
        return ('"{0}"' -f $ExePath)
    }
    return $ExePath
}

function Write-Utf8NoBom {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$Content
    )
    $parent = Split-Path -Parent $Path
    if ($parent -and -not (Test-Path -LiteralPath $parent)) {
        New-Item -ItemType Directory -Path $parent -Force | Out-Null
    }
    [System.IO.File]::WriteAllText($Path, $Content, $Utf8NoBom)
}

function Write-JsonUtf8NoBom {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)]$Object
    )
    $json = ($Object | ConvertTo-Json -Depth 10) + "`n"
    Write-Utf8NoBom -Path $Path -Content $json
}

function Copy-CleanDirectory {
    param(
        [Parameter(Mandatory)][string]$Source,
        [Parameter(Mandatory)][string]$Destination
    )
    if (-not (Test-Path -LiteralPath $Source -PathType Container)) {
        throw "Required source directory not found: $Source"
    }
    if (Test-Path -LiteralPath $Destination) {
        Remove-Item -LiteralPath $Destination -Recurse -Force
    }
    Copy-Item -LiteralPath $Source -Destination $Destination -Recurse -Force
}

function Set-ObjectProperty {
    param(
        [Parameter(Mandatory)][PSCustomObject]$Object,
        [Parameter(Mandatory)][string]$Name,
        $Value
    )
    if ($Object.PSObject.Properties.Match($Name).Count -gt 0) {
        $Object.$Name = $Value
    } else {
        $Object | Add-Member -NotePropertyName $Name -NotePropertyValue $Value
    }
}

# Resolve and validate paths
$InstallDir = Resolve-NormalizedPath -Path $InstallDir
$DataDir = Resolve-NormalizedPath -Path $DataDir
$EngramDataDir = Resolve-NormalizedPath -Path $EngramDataDir
$PluginDir = Resolve-NormalizedPath -Path $PluginDir
$SourceDir = Resolve-NormalizedPath -Path $SourceDir

if (Test-SamePath -PathA $SourceDir -PathB $PluginDir) {
    throw "SourceDir and PluginDir must not be the same directory: $SourceDir"
}

if (-not (Test-Path -LiteralPath (Join-Path $SourceDir 'plugin.json') -PathType Leaf)) {
    throw "plugin.json not found in SourceDir: $SourceDir"
}

# Optional release build
if ($Build) {
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw 'cargo was not found on PATH. Install Rust (1.89+) before running with -Build.'
    }
    Write-Host "Building agy-memory-cli (release) in $SourceDir ..."
    Push-Location -LiteralPath $SourceDir
    try {
        & cargo build --release -p agy-memory-cli
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build failed with exit code $LASTEXITCODE"
        }
    } finally {
        Pop-Location
    }
}

# Ensure target directories exist
foreach ($dir in @($InstallDir, $DataDir, $EngramDataDir, $PluginDir)) {
    if (-not (Test-Path -LiteralPath $dir)) {
        New-Item -ItemType Directory -Path $dir -Force | Out-Null
    }
}

# Install agy-memory.exe
$builtExe = Join-Path $SourceDir 'target\release\agy-memory.exe'
$agyExe = Join-Path $InstallDir 'agy-memory.exe'

if (Test-Path -LiteralPath $builtExe -PathType Leaf) {
    if (-not (Test-SamePath -PathA $builtExe -PathB $agyExe)) {
        Copy-Item -LiteralPath $builtExe -Destination $agyExe -Force
    }
} elseif (-not (Test-Path -LiteralPath $agyExe -PathType Leaf)) {
    throw "agy-memory.exe was not found at '$agyExe' or '$builtExe'. Build it first or re-run with -Build."
}

# Check engram.exe (warn only so users can place it afterward)
$engramExe = Join-Path $InstallDir 'engram.exe'
if (-not (Test-Path -LiteralPath $engramExe -PathType Leaf)) {
    Write-Warning (
        "engram.exe was not found at '$engramExe'. " +
        "Download engram_<ver>_windows_amd64.zip from " +
        "https://github.com/Gentleman-Programming/engram/releases, " +
        "verify checksums.txt (SHA-256), and extract engram.exe there."
    )
}

# Copy plugin manifest and asset directories into PluginDir
Copy-Item -LiteralPath (Join-Path $SourceDir 'plugin.json') -Destination (Join-Path $PluginDir 'plugin.json') -Force
foreach ($dirName in @('rules', 'skills', 'agents')) {
    Copy-CleanDirectory `
        -Source (Join-Path $SourceDir $dirName) `
        -Destination (Join-Path $PluginDir $dirName)
}

# Rewrite /usr/local/bin/agy-memory references in deployed Markdown files (UTF-8 no BOM)
$agyCmd = Format-CommandExe -ExePath $agyExe
$rewriteTargets = @(
    (Join-Path $PluginDir 'skills\consolidate-memory\SKILL.md'),
    (Join-Path $PluginDir 'agents\agy-memory-phase2-consolidator.md')
)
foreach ($target in $rewriteTargets) {
    if (-not (Test-Path -LiteralPath $target -PathType Leaf)) {
        throw "Expected deployed plugin file not found: $target"
    }
    $text = [System.IO.File]::ReadAllText($target, $Utf8NoBom)
    $updated = $text.Replace('/usr/local/bin/agy-memory', $agyCmd)
    Write-Utf8NoBom -Path $target -Content $updated
}

# Generate Windows-adapted mcp_config.json (UTF-8 no BOM)
$memoryUiEnv = [ordered]@{
    AGY_MEMORY_HOME = $DataDir
    ENGRAM_DATA_DIR = $EngramDataDir
}
if ($DisableAutoConsolidate) {
    $memoryUiEnv['AGY_MEMORY_AUTO_CONSOLIDATE'] = '0'
}

$mcpConfig = [ordered]@{
    mcpServers = [ordered]@{
        engram = [ordered]@{
            command = $engramExe
            args    = @('mcp', '--tools=agent,mem_timeline,mem_stats')
            env     = [ordered]@{
                ENGRAM_NO_UPDATE_CHECK = '1'
                ENGRAM_DATA_DIR        = $EngramDataDir
            }
        }
        'memory-ui' = [ordered]@{
            command = $agyExe
            args    = @('mcp-ui')
            env     = $memoryUiEnv
        }
    }
}
$mcpConfigPath = Join-Path $PluginDir 'mcp_config.json'
Write-JsonUtf8NoBom -Path $mcpConfigPath -Object $mcpConfig

# Generate Windows-adapted hooks.json (UTF-8 no BOM)
$hooksConfig = [ordered]@{
    'agy-memory' = [ordered]@{
        enabled      = $true
        SessionStart = @(
            [ordered]@{
                type    = 'command'
                command = "$agyCmd hook session-start"
                timeout = 5
            }
        )
        PreToolUse   = @(
            [ordered]@{
                matcher = 'call_mcp_tool|mcp_.*|engram.*|mem_.*'
                hooks   = @(
                    [ordered]@{
                        type    = 'command'
                        command = "$agyCmd hook pre-tool-use"
                        timeout = 3
                    }
                )
            }
        )
        PostToolUse  = @(
            [ordered]@{
                matcher = 'read_file|run_command|call_mcp_tool|mcp_.*|engram.*|mem_.*'
                hooks   = @(
                    [ordered]@{
                        type    = 'command'
                        command = "$agyCmd hook post-tool-use"
                        timeout = 3
                    }
                )
            }
        )
    }
}
$hooksConfigPath = Join-Path $PluginDir 'hooks.json'
Write-JsonUtf8NoBom -Path $hooksConfigPath -Object $hooksConfig

# Persist auto_consolidate.enabled=false in <DataDir>\config.json when requested
$dataConfigPath = Join-Path $DataDir 'config.json'
$dataConfigUpdated = $false
if ($DisableAutoConsolidate) {
    if (Test-Path -LiteralPath $dataConfigPath -PathType Leaf) {
        $existingRaw = [System.IO.File]::ReadAllText($dataConfigPath, $Utf8NoBom)
        try {
            $cfgObj = $existingRaw | ConvertFrom-Json
        } catch {
            throw "Existing config file is invalid JSON and was not modified: $dataConfigPath ($($_.Exception.Message))"
        }
        if ($null -eq $cfgObj -or $cfgObj -isnot [PSCustomObject]) {
            throw "Existing config file must be a JSON object and was not modified: $dataConfigPath"
        }
        if ($cfgObj.PSObject.Properties.Match('version').Count -eq 0) {
            Set-ObjectProperty -Object $cfgObj -Name 'version' -Value 1
        }
        if (
            $cfgObj.PSObject.Properties.Match('auto_consolidate').Count -gt 0 -and
            $cfgObj.auto_consolidate -is [PSCustomObject]
        ) {
            Set-ObjectProperty -Object $cfgObj.auto_consolidate -Name 'enabled' -Value $false
        } else {
            Set-ObjectProperty -Object $cfgObj -Name 'auto_consolidate' -Value ([PSCustomObject]@{ enabled = $false })
        }
        $configToWrite = $cfgObj
    } else {
        $configToWrite = [ordered]@{
            version          = 1
            auto_consolidate = [ordered]@{
                enabled = $false
            }
        }
    }

    $tmpConfigPath = "$dataConfigPath.tmp"
    Write-JsonUtf8NoBom -Path $tmpConfigPath -Object $configToWrite
    Move-Item -LiteralPath $tmpConfigPath -Destination $dataConfigPath -Force
    $dataConfigUpdated = $true
}

Write-Host ''
Write-Host 'agy-memory Windows installation complete.'
Write-Host "  InstallDir    : $InstallDir"
Write-Host "  agy-memory    : $agyExe"
Write-Host "  engram        : $engramExe $(if (Test-Path -LiteralPath $engramExe -PathType Leaf) { '(found)' } else { '(missing)' })"
Write-Host "  DataDir       : $DataDir"
Write-Host "  EngramDataDir : $EngramDataDir"
Write-Host "  PluginDir     : $PluginDir"
Write-Host "  mcp_config    : $mcpConfigPath"
Write-Host "  hooks         : $hooksConfigPath"
if ($dataConfigUpdated) {
    Write-Host "  config.json   : $dataConfigPath (auto_consolidate.enabled = false)"
}
Write-Host ''
Write-Host 'Next step: enable or verify the plugin in Antigravity via customization://agy-memory'
Write-Host '(This script did not read or modify %USERPROFILE%\.gemini\config\config.json.)'
