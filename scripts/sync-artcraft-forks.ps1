<#
.SYNOPSIS
    Syncs all 22 ArtCraft Suite personal forks under cuongdm75/* with their upstream repositories.

.DESCRIPTION
    Runs `gh repo sync <owner>/<repo>` for all 12 core Craft Apps and 10 extra ArtCraft Suite
    repositories forked into cuongdm75/*, printing per-repository sync status and a final summary.

.PARAMETER Owner
    GitHub account or organization owning the forks. Defaults to "cuongdm75".

.PARAMETER DryRun
    If specified, prints the commands that would run without executing `gh repo sync`.

.EXAMPLE
    .\scripts\sync-artcraft-forks.ps1
#>
[CmdletBinding()]
param(
    [string]$Owner = "cuongdm75",
    [switch]$DryRun
)

$ErrorActionPreference = "Continue"

if (-not (Get-Command gh -ErrorAction SilentlyContinue)) {
    Write-Error "GitHub CLI (gh) is not installed or not in PATH. Install from https://cli.github.com/"
    exit 1
}

$null = gh auth status 2>&1
if ($LASTEXITCODE -ne 0) {
    Write-Error "GitHub CLI is not authenticated. Run 'gh auth login' first."
    exit 1
}

$Forks = @(
    # Core 12 Craft Apps
    @{ App = "word";           Repo = "wordcraft";      Upstream = "storytold/wordcraft";           Tier = "core" },
    @{ App = "grid";           Repo = "gridcraft";      Upstream = "storytold/gridcraft";           Tier = "core" },
    @{ App = "deck";           Repo = "deckcraft";      Upstream = "storytold/deckcraft";           Tier = "core" },
    @{ App = "pdf";            Repo = "pdfcraft";       Upstream = "storytold/pdfcraft";            Tier = "core" },
    @{ App = "mail";           Repo = "mailcraft";      Upstream = "UCSLabs/mailcraft";             Tier = "core" },
    @{ App = "note";           Repo = "notecraft";      Upstream = "AlienTechSoftware/notecraft";   Tier = "core" },
    @{ App = "cad";            Repo = "cadcraft";       Upstream = "storytold/cadcraft";            Tier = "core" },
    @{ App = "solid";          Repo = "solidcraft";     Upstream = "tangency-labs/solidcraft";      Tier = "core" },
    @{ App = "photo";          Repo = "photocraft";     Upstream = "storytold/photocraft";          Tier = "core" },
    @{ App = "vector";         Repo = "vectorcraft";    Upstream = "storytold/vectorcraft";         Tier = "core" },
    @{ App = "fig";            Repo = "figcraft";       Upstream = "storytold/figcraft";            Tier = "core" },
    @{ App = "film";           Repo = "filmcraft";      Upstream = "storytold/filmcraft";           Tier = "core" },
    @{ App = "zalo";           Repo = "ctdozlite";      Upstream = "ctdoteam1110/ctdozlite";        Tier = "core" },

    # Extra 10 ArtCraft Suite Apps
    @{ App = "light";          Repo = "lightcraft";     Upstream = "storytold/lightcraft";          Tier = "extra" },
    @{ App = "effect";         Repo = "effectcraft";    Upstream = "storytold/effectcraft";         Tier = "extra" },
    @{ App = "ani";            Repo = "anicraft";       Upstream = "storytold/anicraft";            Tier = "extra" },
    @{ App = "design";         Repo = "designcraft";    Upstream = "storytold/designcraft";         Tier = "extra" },
    @{ App = "sound";          Repo = "soundcraft";     Upstream = "storytold/soundcraft";          Tier = "extra" },
    @{ App = "texture";        Repo = "texturecraft";   Upstream = "storytold/texturecraft";        Tier = "extra" },
    @{ App = "material";       Repo = "materialcraft";  Upstream = "storytold/materialcraft";       Tier = "extra" },
    @{ App = "craft-anything"; Repo = "craft-anything"; Upstream = "storytold/craft-anything";      Tier = "extra" },
    @{ App = "stencil";        Repo = "stencilcraft";   Upstream = "storytold/stencilcraft";        Tier = "extra" },
    @{ App = "loop";           Repo = "loopcraft";      Upstream = "storytold/loopcraft";           Tier = "extra" }
)

Write-Host "Syncing $($Forks.Count) ArtCraft Suite forks under '$Owner'..." -ForegroundColor Cyan

$results = @()
$failedCount = 0

foreach ($item in $Forks) {
    $forkSlug = "$Owner/$($item.Repo)"
    $prefix = "[$($item.Tier.ToUpper())][$($item.App)]"

    if ($DryRun) {
        Write-Host "$prefix DRY-RUN: gh repo sync $forkSlug (upstream: $($item.Upstream))" -ForegroundColor Yellow
        $results += [PSCustomObject]@{
            App      = $item.App
            Fork     = $forkSlug
            Upstream = $item.Upstream
            Status   = "DRY-RUN"
            Detail   = "Skipped"
        }
        continue
    }

    $output = gh repo sync $forkSlug 2>&1
    $exitCode = $LASTEXITCODE
    $detail = ($output | ForEach-Object { $_.ToString().Trim() } | Where-Object { $_ -ne "" }) -join " | "

    if ($exitCode -eq 0) {
        if ([string]::IsNullOrWhiteSpace($detail)) {
            $detail = "Up to date / synced"
        }
        Write-Host "$prefix [OK] $forkSlug <- $($item.Upstream) : $detail" -ForegroundColor Green
        $results += [PSCustomObject]@{
            App      = $item.App
            Fork     = $forkSlug
            Upstream = $item.Upstream
            Status   = "OK"
            Detail   = $detail
        }
    } else {
        $failedCount++
        if ([string]::IsNullOrWhiteSpace($detail)) {
            $detail = "gh repo sync exited with code $exitCode"
        }
        Write-Host "$prefix [FAIL] $forkSlug <- $($item.Upstream) : $detail" -ForegroundColor Red
        $results += [PSCustomObject]@{
            App      = $item.App
            Fork     = $forkSlug
            Upstream = $item.Upstream
            Status   = "FAIL"
            Detail   = $detail
        }
    }
}

Write-Host ""
Write-Host "=== Sync Summary ===" -ForegroundColor Cyan
$results | Format-Table -AutoSize

$okCount = ($results | Where-Object { $_.Status -eq "OK" }).Count
Write-Host "Total: $($Forks.Count) | Synced: $okCount | Failed: $failedCount" -ForegroundColor Cyan

if ($failedCount -gt 0) {
    exit 1
}
exit 0
