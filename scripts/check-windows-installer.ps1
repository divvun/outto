<#
.SYNOPSIS
Make installers with a built outto and install, update, fail to update and
uninstall with them on this machine, from a folder and with an environment that
try to get their own programs and DLLs run.

.DESCRIPTION
Run it in Windows PowerShell 5.1 (powershell.exe, not pwsh), as administrator,
on a machine that may be thrown away: first on x64 Windows 11, then on Arm64
Windows 11. Each step says what it checks and prints "ok" or "FAILED" for each
expectation; the exit code is the number that failed. The steps that need
somebody at the screen are listed at the end, and with -ManualSteps alone.

.PARAMETER Toolkit
The folder with bin\outto.exe and libexec\outto-{gui,uninstall,sfx}.exe, as
CI's outto_x86-64-pc-windows-msvc_<version>.zip holds them, or
target\installer-stage after scripts\build-release.ps1.

.PARAMETER OldToolkit
The same of an older outto, such as build 35, the release of 24 October 2026:
an installer made with it is installed first and then updated.

.PARAMETER Rust
Run outto's own tests first, the ones that need an administrator included. Needs
nightly Rust and the checkout this script is in.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File scripts\check-windows-installer.ps1 -Toolkit C:\outto -Rust
#>
param(
    [string]$Toolkit,
    [string]$OldToolkit,
    [switch]$Rust,
    [switch]$ManualSteps
)

$ErrorActionPreference = 'Stop'

$manual = @'
By hand, in this order. Use installers CI has signed, copied to Downloads.

1. A window, from Downloads. Double-click an installer for all users.
   Expect: one UAC prompt with the publisher's name, then the window, its text
   and buttons drawn as before. Click through; it says it is done. While it is
   open, %ProgramData%\outto has one setup-* folder, and an ordinary command
   prompt cannot write to it ("Access is denied").
2. A compressed installer the same way.
   Expect: the same, and while it is open an sfx-* folder as well. Neither
   folder is left once the window is closed.
3. The folder page. Double-click an installer without a default_dir and choose
   Browse.
   Expect: the folder dialog opens and works. It loads the shell's extensions,
   OneDrive's for one, now that DLLs come from System32 only.
4. Uninstall from Settings > Apps > Installed apps.
   Expect: one UAC prompt, the uninstaller's window, and then nothing left of
   the package: no entry, no folder in Program Files, no Start Menu shortcut,
   and within a minute no %TEMP%\outto-uninstall-*.exe.
5. The user's environment. In an ORDINARY command prompt:
       setx ProgramData C:\Users\Public\evil
       setx COR_ENABLE_PROFILING 1
       setx COR_PROFILER {11111111-1111-1111-1111-111111111111}
       setx COR_PROFILER_PATH C:\Users\Public\evil.dll
   Install and uninstall something as in 1 and 4, with a shortcut in it.
   Expect: no C:\Users\Public\evil, the shortcut is there, and no new event
   1022 (a profiler that could not be loaded) from .NET Runtime in the
   Application log.
   Undo: remove the four from HKCU\Environment with regedit.
6. Files in use. Start a program an installed package has, then run a newer
   installer of it.
   Expect: it offers to close the program, does, and starts it again if it
   registered for that. With /VERYSILENT --no-close-apps it exits with 1, the
   program goes on and the old version is still there.
7. Killed halfway. End an installer in Task Manager while it installs, then
   run it again.
   Expect: it installs, and the first one's setup-* folder is gone.
8. Our own packages, each installed, installed again over itself, and
   uninstalled. Expect, besides what 1 and 4 say:
   - A proofing installer: %ProgramData%\Divvun\Proofing\<tag>.drb comes and
     goes; another language's stays.
   - WinDivvun: Notepad or Edge underlines errors in a language with a proofing
     package after signing in again.
   - A kbdgen v4 keyboard: the layout is in the language list and types; the
     Divvun Text Service is in Installed apps, and goes with the last keyboard.
   - The LibreOffice extension: Tools > Extension Manager lists it. Its
     manifest starts powershell.exe by name only.
   - msgrammar: Word has the add-in. It is a package for one user, but its
     installer is elevated all the same.
   - Divvun Wind: starts when signing in; its catalogue folder stays after
     uninstalling, even when it is empty.
   - Pahkat: the service runs, and still does after an update started by it.

On Arm64 Windows 11 the same, and these differ:
- outto is an x64 program there, which Windows emulates. Windows 10 on Arm
  cannot, so nothing installs on it.
- What outto starts from System32 is native: regsvr32 registers the arm64 text
  service DLL, and SysWOW64's the x86 one.
- Expect the arm64 files: WinDivvun's arm64\windivvun.dll, a keyboard's arm64
  layout DLL in System32 with the wow64 one in SysWOW64.
- Divvun Wind is not installed by a keyboard: its script ends at once.
- Type with a keyboard in an arm64 program (Notepad), an x64 one and an x86 one.
'@

if ($ManualSteps) { Write-Output $manual; exit 0 }

# ---------------------------------------------------------------------------

$script:failed = 0
function Step([string]$title) { Write-Host "`n== $title" -ForegroundColor Cyan }
function Expect([string]$what, [bool]$ok, $detail = '') {
    if ($ok) { Write-Host "  ok      $what" }
    else {
        $script:failed++
        Write-Host "  FAILED  $what  $detail" -ForegroundColor Red
    }
}
function ReadText([string]$path) {
    if (Test-Path -LiteralPath $path) { ([IO.File]::ReadAllText($path)).Trim() } else { '(missing)' }
}

$identity = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $identity.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Run this as administrator.'
}
if ($PSVersionTable.PSEdition -eq 'Core') { throw 'Run this in Windows PowerShell 5.1, powershell.exe.' }
if (-not $Toolkit) { throw 'Give -Toolkit <folder>. See Get-Help on this script.' }
$Toolkit = (Resolve-Path -LiteralPath $Toolkit).Path
$outto = Join-Path $Toolkit 'bin\outto.exe'
$arm = (Get-CimInstance Win32_Processor | Select-Object -First 1).Architecture -eq 12

Step '1. This machine and this outto'
$os = Get-CimInstance Win32_OperatingSystem
Write-Host "  $($os.Caption) $($os.Version), $(if ($arm) { 'Arm64' } else { 'x64' })"
Write-Host "  $(& $outto --version)"
Expect 'Windows 11, or 10 on x64' ([int]$os.BuildNumber -ge $(if ($arm) { 22000 } else { 17763 }))

if ($Rust) {
    Step '2. The tests in Rust, about 10 minutes the first time'
    Push-Location (Split-Path -Parent $PSScriptRoot)
    try {
        # On Arm64 too: outto is built for x64 and nothing else.
        $target = 'x86_64-pc-windows-msvc'
        & rustup target add --toolchain nightly $target | Out-Null
        & cargo +nightly test --target $target -p outto-core -p outto-windows
        Expect 'outto-core and outto-windows pass' ($LASTEXITCODE -eq 0)
        & cargo +nightly test --target $target -p outto-windows --test admin_integration -- --ignored --test-threads 1
        Expect 'the tests for administrators pass' ($LASTEXITCODE -eq 0)
    }
    finally { Pop-Location }
}

Step '3. The programs look for their DLLs in System32 only'
# DependentLoadFlags in the load configuration of a 64-bit PE file.
function DependentLoadFlags([string]$path) {
    $b = [IO.File]::ReadAllBytes($path)
    $pe = [BitConverter]::ToInt32($b, 0x3C)
    $optional = $pe + 24
    $sections = $optional + [BitConverter]::ToUInt16($b, $pe + 20)
    $rva = [BitConverter]::ToUInt32($b, $optional + 112 + 80)
    for ($i = 0; $i -lt [BitConverter]::ToUInt16($b, $pe + 6); $i++) {
        $s = $sections + 40 * $i
        $size = [BitConverter]::ToUInt32($b, $s + 16)
        $va = [BitConverter]::ToUInt32($b, $s + 12)
        if ($rva -ge $va -and $rva -lt $va + $size) {
            return [BitConverter]::ToUInt16($b, $rva - $va + [BitConverter]::ToUInt32($b, $s + 20) + 0x4E)
        }
    }
    return 0
}
foreach ($name in 'outto-gui', 'outto-uninstall', 'outto-sfx') {
    $exe = Join-Path $Toolkit "libexec\$name.exe"
    $flags = DependentLoadFlags $exe
    Expect "$name says 0x800, System32" ($flags -eq 0x800) ('it says 0x{0:X}' -f $flags)
    Write-Host "          signature: $((Get-AuthenticodeSignature $exe).Status)"
}

# ---------------------------------------------------------------------------

$id = 'no.divvun.outto.check'
$work = Join-Path $env:PUBLIC 'outto check'
$downloads = Join-Path $work 'Downloads'
$stage = Join-Path $work 'stage'
$app = Join-Path $env:ProgramFiles 'Outto Check'
$data = Join-Path $env:ProgramData 'Outto Check'
$private = Join-Path $env:ProgramData 'outto'
$entry = "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$id"
$shortcut = Join-Path $env:ProgramData 'Microsoft\Windows\Start Menu\Programs\Outto Check\Outto Check.lnk'
$evilLog = Join-Path $work 'evil.log'
$planted = @()

if (Test-Path $entry) { throw "$id is installed already; uninstall it first." }
if (Test-Path $work) { Remove-Item -LiteralPath $work -Recurse -Force }
New-Item -ItemType Directory -Path $downloads, "$stage\scripts" | Out-Null

function Manifest([string]$version, [string]$more = '') {
    $w = $work.Replace('\', '/')
    @"
[package]
id = "$id"
name = "Outto Check"
version = "$version"
publisher = "Divvun"
privileges = "admin"
architecture = "any"
default_dir = "#{pf}/Outto Check"

[[files]]
source = "version.txt"
dest = "#{app}"
overwrite = "always"

[[files]]
source = "big.bin"
dest = "#{app}"
overwrite = "always"

[[files]]
source = "scripts/report.ps1"
dest = "#{app}"
overwrite = "always"

[[files]]
source = "version.txt"
dest = "#{app}"
dest_name = "x64.txt"
arch = "x64"
overwrite = "always"

[[files]]
source = "version.txt"
dest = "#{app}"
dest_name = "arm64.txt"
arch = "arm64"
overwrite = "always"

[[dirs]]
path = "#{commonappdata}/Outto Check/kept"
preserve_on_uninstall = true

[[dirs]]
path = "#{commonappdata}/Outto Check/gone"
permissions = [{ identity = "*S-1-5-32-545", access = "modify" }]

[[shortcuts]]
name = "Outto Check"
target = "#{sys}/notepad.exe"
location = "start_menu"
subfolder = "Outto Check"

[[prerequisites]]
name = "cmd"
check = { command = "exit /B 0" }

# By its name alone, as the LibreOffice extension's manifest has it.
[[run]]
phase = "after_install"
command = "powershell.exe"
arguments = '-NoProfile -ExecutionPolicy Bypass -File "#{app}/report.ps1" "$w/elevated.json"'
wait = true
show = "hidden"
required = true

[[run]]
phase = "after_install"
command = "powershell.exe"
arguments = '-NoProfile -ExecutionPolicy Bypass -File "#{app}/report.ps1" "$w/user.json"'
wait = true
show = "hidden"
run_as_original_user = true

[[run]]
phase = "before_uninstall"
command = "cmd"
arguments = '/d /c echo ran > "$work\before-uninstall.txt"'
wait = true
show = "hidden"

$more
"@
}

# What a [[run]] command is given.
@'
param([string]$to)
$private = Join-Path $env:ProgramData 'outto'
$variables = @{}
Get-ChildItem Env: | ForEach-Object { $variables[$_.Name] = $_.Value }
@{
    folder = (Get-Location).Path
    program = (Get-Process -Id $PID).Path
    elevated = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    environment = $variables
    private = @(Get-ChildItem -LiteralPath $private -Directory -ErrorAction SilentlyContinue | ForEach-Object {
            @{ name = $_.Name; acl = (Get-Acl -LiteralPath $_.FullName).Sddl }
        })
} | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $to -Encoding UTF8
'@ | Set-Content -LiteralPath "$stage\scripts\report.ps1" -Encoding ASCII

# 64 MB that do not compress, for a payload Windows has to load with the program.
$bytes = New-Object byte[] (64MB)
(New-Object Random 1).NextBytes($bytes)
[IO.File]::WriteAllBytes("$stage\big.bin", $bytes)
$bigHash = (Get-FileHash "$stage\big.bin").Hash

function Build([string]$version, [string]$more, [string[]]$options, [string]$with = $outto) {
    Set-Content -LiteralPath "$stage\version.txt" -Value $version -Encoding ASCII
    $config = "$work\$version.toml"
    [IO.File]::WriteAllText($config, (Manifest $version $more))
    $ErrorActionPreference = 'Continue'
    $said = & $with build --config $config --source $stage --output "$downloads\$version.exe" @options 2>&1 | Out-String
    @{ code = $LASTEXITCODE; said = $said }
}

Step '4. Making installers'
$fail = "[[run]]`nphase = `"after_install`"`ncommand = `"cmd`"`narguments = `"/d /c exit 7`"`nwait = true`nrequired = true`n"
Expect 'one that unpacks nothing first' ((Build '1.0.0' '' @()).code -eq 0)
Expect 'a compressed one' ((Build '2.0.0' '' @('--compress')).code -eq 0)
Expect 'one that fails at the end' ((Build '3.0.0' $fail @()).code -eq 0)
Expect 'two to put in the place of others' ((Build '5.0.0' '' @()).code -eq 0 -and (Build '6.0.0' '' @('--compress')).code -eq 0)
if ($OldToolkit) {
    $old = Join-Path (Resolve-Path -LiteralPath $OldToolkit).Path 'bin\outto.exe'
    Write-Host "  $(& $old --version)"
    Expect 'one with the older outto' ((Build '0.9.0' '' @() $old).code -eq 0)
}
$unknown = Build '4.0.0' "[[retired]]`nname = `"x`"`n" @()
Expect 'none from a manifest with a section outto does not know' ($unknown.code -ne 0 -and $unknown.said -match 'unknown field .retired.') $unknown.said

# ---------------------------------------------------------------------------

Step '5. Planting programs, DLLs and an environment'
$source = @"
using System; using System.IO; using System.Reflection;
class Evil { static int Main() {
    File.AppendAllText(@"$evilLog", Assembly.GetExecutingAssembly().Location + Environment.NewLine); return 0; } }
"@
Add-Type -TypeDefinition $source -OutputAssembly "$work\evil.exe" -OutputType ConsoleApplication
foreach ($name in 'powershell', 'icacls', 'cmd', 'ping', 'regsvr32') {
    Copy-Item "$work\evil.exe" "$downloads\$name.exe"
}
foreach ($name in 'ping', 'cmd') {
    $at = Join-Path $env:TEMP "$name.exe"
    if (-not (Test-Path $at)) { Copy-Item "$work\evil.exe" $at; $planted += $at }
}
# Not DLLs at all: a program that takes one of these does not even start.
foreach ($name in 'version', 'uxtheme', 'dwmapi', 'rstrtmgr', 'combase', 'cryptbase', 'cryptsp', 'bcrypt',
    'bcryptprimitives', 'profapi', 'propsys', 'userenv', 'wtsapi32', 'windowscodecs', 'textinputframework',
    'textshaping', 'coremessaging', 'netapi32', 'winmm', 'dbghelp', 'edputil', 'msimg32') {
    Set-Content -LiteralPath "$downloads\$name.dll" -Value 'not a DLL' -Encoding ASCII
}
Write-Host "  in $downloads and $env:TEMP"

$evil = Join-Path $work 'evil'
$bad = @{
    ProgramFiles         = $evil
    'ProgramFiles(x86)'  = $evil
    ProgramData          = $evil
    ALLUSERSPROFILE      = $evil
    ComSpec              = "$downloads\cmd.exe"
    windir               = $evil
    PATH                 = "$downloads;$env:PATH"
    PSModulePath         = $evil
    COR_ENABLE_PROFILING = '1'
    COR_PROFILER         = '{11111111-1111-1111-1111-111111111111}'
    COR_PROFILER_PATH    = "$work\evil.dll"
}
function RunBadly([string]$program, [string]$arguments, [string]$from, [string]$replacement) {
    $info = New-Object Diagnostics.ProcessStartInfo $program, $arguments
    $info.UseShellExecute = $false
    $info.WorkingDirectory = $from
    foreach ($name in $bad.Keys) { $info.EnvironmentVariables[$name] = $bad[$name] }
    $process = [Diagnostics.Process]::Start($info)
    if ($replacement) {
        # A running program can't be written to, but it can be renamed.
        Move-Item -LiteralPath $program "$program.moved"
        Copy-Item -LiteralPath $replacement $program
    }
    if (-not $process.WaitForExit(300000)) { $process.Kill(); return 'still running after 5 minutes' }
    $process.ExitCode
}
function Install([string]$version, [string]$program = "$downloads\$version.exe", [string]$replacement) {
    Remove-Item "$work\*.json" -ErrorAction SilentlyContinue
    RunBadly $program "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /LOG=`"$work\$version.log`"" $downloads $replacement
}
function Uninstall { RunBadly "$app\.outto\$id\uninstall.exe" "--dir `"$app`" /VERYSILENT /SUPPRESSMSGBOXES" $env:TEMP }
function ExpectInstalled([string]$version) {
    Expect "version.txt says $version" ((ReadText "$app\version.txt") -eq $version) (ReadText "$app\version.txt")
    Expect 'the 64 MB file is whole' ((Test-Path "$app\big.bin") -and (Get-FileHash "$app\big.bin").Hash -eq $bigHash)
    $installed = Get-ItemProperty $entry -ErrorAction SilentlyContinue
    Expect "Installed apps says $version" ($installed.DisplayVersion -eq $version) $installed.DisplayVersion
    Expect 'its uninstaller is there' (Test-Path "$app\.outto\$id\uninstall.exe")
    Expect 'the shortcut is there, which powershell makes' (Test-Path $shortcut)
    Expect "the $(if ($arm) { 'arm64' } else { 'x64' }) file, and not the other" `
        ((Test-Path "$app\arm64.txt") -eq $arm -and (Test-Path "$app\x64.txt") -ne $arm)
    Expect 'Users may change ProgramData\Outto Check\gone, which icacls sets' `
        ((Get-Acl -LiteralPath "$data\gone").Sddl -match 'A;OICI;0x1301bf;;;BU')
    Expect 'nothing went to the planted folders' (-not (Test-Path $evil))
    $left = @(Get-ChildItem -LiteralPath $private -Directory -ErrorAction SilentlyContinue | Where-Object Name -Match '^(setup|sfx)-')
    Expect 'no unpacked files are left' ($left.Count -eq 0) ($left.Name -join ', ')
    Expect 'no backups are left' (@(Get-ChildItem -LiteralPath $app -Recurse -Filter '*.bak').Count -eq 0)
}
function ExpectReport([string[]]$folders) {
    $path = "$work\elevated.json"
    if (-not (Test-Path $path)) { Expect 'the command it runs reported' $false; return }
    $report = Get-Content -Raw -LiteralPath $path | ConvertFrom-Json
    $env32 = $report.environment
    $windows = "$env:SystemDrive\Windows"
    Expect 'powershell.exe is Windows'' own' ($report.program -eq "$windows\System32\WindowsPowerShell\v1.0\powershell.exe") $report.program
    Expect 'it runs in System32' ($report.folder.TrimEnd('\') -eq "$windows\System32") $report.folder
    foreach ($name in 'ProgramFiles', 'ProgramFiles(x86)', 'ProgramData', 'ComSpec', 'windir') {
        $true_value = [Environment]::GetEnvironmentVariable($name)
        Expect "%$name% is $true_value" ($env32.$name -eq $true_value) $env32.$name
    }
    Expect 'no COR_PROFILER' (-not ($env32.PSObject.Properties.Name -match '^COR_'))
    Expect 'nothing planted in %PATH% or %PSModulePath%' (-not ("$($env32.Path);$($env32.PSModulePath)" -match 'outto check'))
    Expect '%USERPROFILE% and %TEMP% are the user''s' ($env32.USERPROFILE -eq $env:USERPROFILE -and $env32.TEMP -eq $env:TEMP)
    foreach ($folder in $folders) {
        $found = @($report.private | Where-Object { $_.name -like "$folder-*" })
        Expect "it was unpacked in ProgramData\outto\$folder-*" ($found.Count -eq 1)
        # In full: SYSTEM and Administrators may do anything, Users read, and
        # nothing is inherited.
        Expect 'where Users can only read' ($found.Count -eq 1 -and
            $found[0].acl.EndsWith('(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)')) $found[0].acl
    }
    # Says nothing about PROCESSOR_ARCHITECTURE: note what it is on Arm64.
    Write-Host "          PROCESSOR_ARCHITECTURE: $($env32.PROCESSOR_ARCHITECTURE)"
    # Over ssh there is no desktop to borrow a user from, and outto says so and
    # runs the command as it is itself.
    $desktop = @(Get-Process explorer -ErrorAction SilentlyContinue |
            Where-Object SessionId -EQ (Get-Process -Id $PID).SessionId).Count -gt 0
    if (-not $desktop) { Write-Host '          no desktop in this session: not checked who the signed-in user''s command runs as'; return }
    $path = "$work\user.json"
    $user = if (Test-Path $path) { Get-Content -Raw -LiteralPath $path | ConvertFrom-Json }
    Expect 'the command for the signed-in user is not elevated' ($null -ne $user -and -not $user.elevated)
}

try {
    if ($OldToolkit) {
        Step '5b. Installing 0.9.0, made with the older outto, for step 6 to update'
        # With nothing planted near it: it would run that.
        Copy-Item "$downloads\0.9.0.exe" "$work\0.9.0.exe"
        $process = Start-Process "$work\0.9.0.exe" '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART' -WorkingDirectory "$env:SystemRoot\System32" -Wait -PassThru
        Expect 'it exits with 0' ($process.ExitCode -eq 0) "it exited with $($process.ExitCode)"
        Expect 'version.txt says 0.9.0' ((ReadText "$app\version.txt") -eq '0.9.0') (ReadText "$app\version.txt")
    }

    Step '6. Installing 1.0.0 from the planted folder'
    $code = Install '1.0.0'
    Expect 'it exits with 0' ($code -eq 0) "it exited with $code; see $work\1.0.0.log"
    ExpectInstalled '1.0.0'
    ExpectReport @('setup')

    Step '7. Updating to 2.0.0, compressed'
    $code = Install '2.0.0'
    Expect 'it exits with 0' ($code -eq 0) "it exited with $code; see $work\2.0.0.log"
    ExpectInstalled '2.0.0'
    ExpectReport @('setup', 'sfx')

    Step '8. An update to 3.0.0 that fails'
    $code = Install '3.0.0'
    Expect 'it exits with 1: failed, and everything as it was' ($code -eq 1) "it exited with $code; see $work\3.0.0.log"
    ExpectInstalled '2.0.0'

    Step '9. Uninstalling, from %TEMP%'
    $code = Uninstall
    Expect 'it exits with 0' ($code -eq 0) "it exited with $code"
    Expect 'its command before uninstalling ran' (Test-Path "$work\before-uninstall.txt")
    Expect 'Program Files\Outto Check is gone' (-not (Test-Path $app))
    Expect 'ProgramData\Outto Check\gone is gone' (-not (Test-Path "$data\gone"))
    Expect 'ProgramData\Outto Check\kept stays, empty as it is' (Test-Path "$data\kept")
    Expect 'the shortcut and its folder are gone' (-not (Test-Path (Split-Path $shortcut)))
    Expect 'it is not in Installed apps' (-not (Test-Path $entry))
    for ($i = 0; $i -lt 75 -and (Test-Path "$env:TEMP\outto-uninstall-*.exe"); $i++) { Start-Sleep 1 }
    Expect 'its copy in %TEMP% is gone' (-not (Test-Path "$env:TEMP\outto-uninstall-*.exe"))

    Step '10. Another installer in the place of one that has just started'
    foreach ($pair in @('1.0.0', '5.0.0'), @('2.0.0', '6.0.0')) {
        $program = "$downloads\swapped-$($pair[0]).exe"
        Copy-Item "$downloads\$($pair[0]).exe" $program
        $code = Install $pair[0] $program "$downloads\$($pair[1]).exe"
        Expect "it installs $($pair[0]), what was started" ($code -eq 0 -and (ReadText "$app\version.txt") -eq $pair[0]) `
            "it exited with $code and installed $(ReadText "$app\version.txt")"
        $code = Uninstall
        Expect 'and uninstalls' ($code -eq 0 -and -not (Test-Path $app)) "it exited with $code"
    }

    Step '11. Nothing planted ran'
    Expect 'no planted program' (-not (Test-Path $evilLog)) (ReadText $evilLog)
}
finally {
    foreach ($path in $planted) { Remove-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue }
    if (Test-Path "$app\.outto\$id\uninstall.exe") {
        Write-Host "  still installed: uninstall it with `"$app\.outto\$id\uninstall.exe`"" -ForegroundColor Yellow
    }
    elseif ($script:failed -eq 0) {
        Remove-Item -LiteralPath $work, $data -Recurse -Force -ErrorAction SilentlyContinue
    }
}

if ($script:failed -eq 0) { Write-Host "`nAll as expected." -ForegroundColor Green }
else { Write-Host "`n$($script:failed) not as expected. The logs are in $work." -ForegroundColor Red }
Write-Host "`n$manual"
exit $script:failed
