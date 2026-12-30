<#
.SYNOPSIS
Builds Remu-Setup-<label>.exe from a remu.exe that is already compiled (and
signed, if it is going to be).

.DESCRIPTION
Fetches one exact Inno Setup by its hash instead of using whichever version the
machine has, so the same commit gives the same installer when GitHub changes
its Windows image, and so it can be built on any Windows computer.

  packaging/windows/installer.ps1 -Label 0.4.0 -Exe target/release/remu.exe

.PARAMETER Label
What the file is called after: 0.4.0, or 0.4.0-dev.1a2b3c4 for a dry run.

.PARAMETER Version
The version Windows and the next installer compare. Taken from the label when
not given; the test of the installer gives another to make an upgrade.

.PARAMETER SignCommand
Signs the installer and the uninstaller in it: a command line with $f where the
file goes, as Inno Setup's /S takes it.

.PARAMETER CheckOnly
Compiles the script with a stand-in for remu.exe and keeps nothing. A slip in
the script then takes a minute to find, not a whole release build.
#>
[CmdletBinding()]
param(
  [string]$Label = '0.0.0',
  [string]$Version,
  [string]$Exe,
  [string]$Out = 'dist',
  [string]$SignCommand,
  [switch]$CheckOnly
)
$ErrorActionPreference = 'Stop'

$root = (Resolve-Path "$PSScriptRoot/../..").Path
$work = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [IO.Path]::GetTempPath() }
if (-not $Version) { $Version = $Label.Split('-')[0] }
if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw "'$Version' is not a version like 1.2.3" }

# --- Inno Setup ---------------------------------------------------------------

$inno = '6.7.4'
$innoHash = 'a549929319f9120716677c685535ca4671e4b937b5fdc87e2585f32d8eb30e8c'
$folder = Join-Path $work "innosetup-$inno"
$iscc = Join-Path $folder 'ISCC.exe'
if (-not (Test-Path $iscc)) {
  $package = Join-Path $work "innosetup-$inno.exe"
  $tag = 'is-' + $inno.Replace('.', '_')
  $url = "https://github.com/jrsoftware/issrc/releases/download/$tag/innosetup-$inno.exe"
  # Without the progress bar, which makes Windows PowerShell many times slower.
  $ProgressPreference = 'SilentlyContinue'
  Invoke-WebRequest -Uri $url -OutFile $package -UseBasicParsing
  $got = (Get-FileHash $package -Algorithm SHA256).Hash
  if ($got -ne $innoHash) { throw "innosetup-$inno.exe is not the file it should be: $got" }
  # Portable: into its own folder, and nothing else on the machine changes.
  $setup = Start-Process -FilePath $package -PassThru -Wait -ArgumentList @(
    '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/CURRENTUSER', '/PORTABLE=1', "/DIR=`"$folder`""
  )
  if ($setup.ExitCode -ne 0 -or -not (Test-Path $iscc)) {
    throw "Inno Setup did not unpack (exit code $($setup.ExitCode))"
  }
}

# --- what goes in it ----------------------------------------------------------

$stage = Join-Path $work "remu-setup-$PID"
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force -Path $stage | Out-Null
try {
  if ($CheckOnly) {
    # Any program will do: it is packed, not run.
    Copy-Item "$env:SystemRoot/System32/where.exe" "$stage/remu.exe"
  } else {
    if (-not $Exe) { throw 'which remu.exe? Give -Exe' }
    Copy-Item $Exe "$stage/remu.exe"
    $carries = (Get-Item "$stage/remu.exe").VersionInfo.ProductVersion
    if ($carries -ne $Version -and -not $PSBoundParameters.ContainsKey('Version')) {
      throw "remu.exe says it is $carries, and the installer would say $Version"
    }
  }
  foreach ($file in 'LICENSE-MIT', 'LICENSE-APACHE', 'THIRD-PARTY-NOTICES.md') {
    Copy-Item "$root/$file" $stage
  }
  # crates/remu-update/src/windows.rs reads these two words.
  foreach ($who in 'all-users', 'current-user') {
    [IO.File]::WriteAllText((Join-Path $stage $who), $who)
  }

  New-Item -ItemType Directory -Force -Path $Out | Out-Null
  $Out = (Resolve-Path $Out).Path
  $arguments = @(
    "/DVersion=$Version", "/DLabel=$Label", "/DSource=$stage", "/DOutput=$Out",
    "/DArt=$PSScriptRoot"
  )
  if ($CheckOnly) { $arguments += '/O-' }
  if ($SignCommand) { $arguments += @('/DSign', "/Sremu=$SignCommand") }
  & $iscc @arguments "$PSScriptRoot/remu.iss"
  if ($LASTEXITCODE -ne 0) { throw "the installer script does not compile (exit code $LASTEXITCODE)" }
} finally {
  Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
}

if ($CheckOnly) {
  Write-Host 'The installer script compiles.'
} else {
  Get-Item (Join-Path $Out "Remu-Setup-$Label.exe")
}
