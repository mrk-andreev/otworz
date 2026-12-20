# Checks the Windows release archive as a user receives it, before upload: its
# files, that otworz.exe is an x64 GUI-subsystem program (D-2), that it imports
# only DLLs every Windows 10 and 11 has, and that it runs.
#
# Usage: pwsh packaging/verify/windows.ps1 -Archive ZIP -Version VERSION
# Needs llvm-objdump on PATH (GitHub's Windows images have LLVM).
param(
    [Parameter(Mandatory)] [string] $Archive,
    [Parameter(Mandatory)] [string] $Version
)
$ErrorActionPreference = 'Stop'
$name = Split-Path $Archive -Leaf
function Fail([string] $Message) {
    Write-Output "::error title=Windows package::${name}: $Message"
    exit 1
}
function Step([string] $Message) { Write-Output "--- $Message" }

$work = Join-Path ([IO.Path]::GetTempPath()) ([Guid]::NewGuid().ToString())
New-Item -ItemType Directory -Path $work | Out-Null

Step 'archive contents'
Expand-Archive -Path $Archive -DestinationPath $work
$files = @(Get-ChildItem -Path $work -Recurse -File |
    ForEach-Object { $_.FullName.Substring($work.Length + 1).Replace('\', '/') } | Sort-Object)
$expected = @('otworz-assoc.reg', 'otworz.exe')
if (($files -join ',') -ne ($expected -join ',')) {
    Fail "holds '$($files -join ', ')', expected '$($expected -join ', ')'"
}
$exe = Join-Path $work 'otworz.exe'

Step 'PE header'
$bytes = [IO.File]::ReadAllBytes($exe)
if ($bytes.Length -lt 0x40 -or $bytes[0] -ne 0x4D -or $bytes[1] -ne 0x5A) { Fail 'otworz.exe is not a PE file' }
$pe = [BitConverter]::ToInt32($bytes, 0x3C)
if ([BitConverter]::ToUInt32($bytes, $pe) -ne 0x00004550) { Fail 'otworz.exe has no PE signature' }
$machine = [BitConverter]::ToUInt16($bytes, $pe + 4)
if ($machine -ne 0x8664) { Fail ('otworz.exe is for machine 0x{0:X4}, expected x64 (0x8664)' -f $machine) }
# The subsystem is at offset 68 of the optional header, in PE32 and PE32+ alike.
$subsystem = [BitConverter]::ToUInt16($bytes, $pe + 24 + 68)
if ($subsystem -ne 2) { Fail "otworz.exe has subsystem $subsystem, expected 2 (Windows GUI, D-2)" }

Step 'imported DLLs'
$dump = & llvm-objdump -p $exe
if ($LASTEXITCODE -ne 0) { Fail 'llvm-objdump cannot read otworz.exe' }
$dlls = @($dump | Select-String -Pattern 'DLL Name: (.+)$' |
    ForEach-Object { $_.Matches[0].Groups[1].Value.Trim() } | Sort-Object -Unique)
if ($dlls.Count -eq 0) { Fail 'found no imported DLLs; the llvm-objdump output format may have changed' }
Write-Output "imports: $($dlls -join ', ')"
# The Visual C++ runtime comes with the VC++ Redistributable, not with Windows.
# CI machines have it, so the exe runs here and fails on a clean PC; link the CRT
# statically (+crt-static) instead.
$redistributable = @($dlls | Where-Object { $_ -match '^(vcruntime|msvcp|concrt|vccorlib|ucrtbased)' })
if ($redistributable.Count -gt 0) {
    Fail "imports the Visual C++ runtime ($($redistributable -join ', ')), which clean Windows installs lack; build with -C target-feature=+crt-static"
}
# Anything else must be a DLL of Windows itself. API sets (api-ms-*, ext-ms-*) are
# resolved by the loader and are not files.
$system32 = Join-Path $env:SystemRoot 'System32'
$foreign = @($dlls | Where-Object {
    $_ -notmatch '^(api|ext)-ms-' -and -not (Test-Path (Join-Path $system32 $_))
})
if ($foreign.Count -gt 0) { Fail "imports DLLs that are not part of Windows: $($foreign -join ', ')" }

Step 'otworz-assoc.reg'
$reg = Get-Content -Path (Join-Path $work 'otworz-assoc.reg')
if ($reg[0] -ne 'Windows Registry Editor Version 5.00') { Fail 'otworz-assoc.reg lacks the regedit header' }
if (-not ($reg -match 'otworz\.exe')) { Fail 'otworz-assoc.reg does not mention otworz.exe' }

Step 'runs and reports its version'
# Output redirected to a file reaches it even from a GUI-subsystem program: the
# handles are passed in at start and AttachConsole leaves them alone (console.rs).
$out = Join-Path $work 'version.txt'
$err = Join-Path $work 'version-err.txt'
$proc = Start-Process -FilePath $exe -ArgumentList '--version' -Wait -NoNewWindow -PassThru `
    -RedirectStandardOutput $out -RedirectStandardError $err
if ($proc.ExitCode -ne 0) { Fail "--version exited with $($proc.ExitCode): $(Get-Content -Raw $err)" }
$printed = (Get-Content -Raw $out).Trim()
if ($printed -ne "otworz $Version") { Fail "--version printed '$printed', expected 'otworz $Version'" }

Remove-Item -Recurse -Force $work
Write-Output "OK: $name"
