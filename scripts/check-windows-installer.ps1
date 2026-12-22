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

Everything it made is removed afterwards, whatever happened, but for what
-KeepFiles keeps.

.PARAMETER Toolkit
The folder with bin\outto.exe and libexec\outto-{gui,uninstall,sfx}.exe, as
CI's outto_x86-64-pc-windows-msvc_<version>.zip holds them, or
target\installer-stage after scripts\build-release.ps1.

.PARAMETER OldToolkit
The same of an older outto, such as build 35, the release of 24 October 2026:
an installer made with it is installed first and then updated.

.PARAMETER KeepFiles
Leave C:\Users\Public\outto check: the installers, the logs, and the folder of
planted DLLs that step 3 of the list by hand uses.

.PARAMETER Rust
Run outto's own tests first, the ones that need an administrator included. Needs
nightly Rust and the checkout this script is in.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File scripts\check-windows-installer.ps1 -Toolkit C:\outto -Rust
#>
param(
    [string]$Toolkit,
    [string]$OldToolkit,
    [switch]$KeepFiles,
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
3. The window beside planted DLLs. Run this script with -KeepFiles, then
   double-click 1.0.0.exe and 2.0.0.exe in C:\Users\Public\outto check\DLLs.
   Expect: the same windows. What Windows loads by name for a window, no list
   made from files can say. Remove the folder afterwards.
4. The folder page. Double-click an installer without a default_dir and choose
   Browse.
   Expect: the folder dialog opens and works. It loads the shell's extensions,
   OneDrive's for one, now that DLLs come from System32 only.
5. Uninstall from Settings > Apps > Installed apps.
   Expect: one UAC prompt, the uninstaller's window, and then nothing left of
   the package: no entry, no folder in Program Files, no Start Menu shortcut,
   and within a minute no %TEMP%\outto-uninstall-*.exe.
6. The user's environment. In an ORDINARY command prompt:
       setx ProgramData C:\Users\Public\evil
       setx COR_ENABLE_PROFILING 1
       setx COR_PROFILER {11111111-1111-1111-1111-111111111111}
       setx COR_PROFILER_PATH C:\Users\Public\evil.dll
   Install and uninstall something as in 1 and 5, with a shortcut in it.
   Expect: no C:\Users\Public\evil, the shortcut is there, and no new event
   1022 (a profiler that could not be loaded) from .NET Runtime in the
   Application log.
   Undo: remove the four from HKCU\Environment with regedit.
7. Files in use. Start a program an installed package has, then run a newer
   installer of it.
   Expect: it offers to close the program, does, and starts it again if it
   registered for that. With /VERYSILENT --no-close-apps it exits with 1, the
   program goes on and the old version is still there.
8. Killed halfway. End an installer in Task Manager while it installs, then
   run it again.
   Expect: it installs, and the first one's setup-* folder is gone.
9. Our own packages, each installed, installed again over itself, and
   uninstalled. Expect, besides what 1 and 5 say:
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
# The rest goes on when a step breaks off.
function Attempt([scriptblock]$step) {
    try { & $step } catch { Expect 'the step got to its end' $false "$_ (line $($_.InvocationInfo.ScriptLineNumber))" }
}
function Code($code) {
    if ($code -isnot [int]) { return $code }
    # A program Windows ends has an NTSTATUS for a code.
    if ($code -lt 0) { 'it ended with 0x{0:X8}' -f $code } else { "it exited with $code" }
}
function Sddl([string]$path) {
    if (Test-Path -LiteralPath $path) { (Get-Acl -LiteralPath $path).Sddl } else { '(missing)' }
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
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.IO;
using System.Text;

/// What a program or DLL on disk says it loads.
public static class Pe {
    static int Offset(byte[] b, uint rva) {
        int pe = BitConverter.ToInt32(b, 0x3C);
        int table = pe + 24 + BitConverter.ToUInt16(b, pe + 20);
        for (int i = 0; i < BitConverter.ToUInt16(b, pe + 6); i++) {
            int section = table + 40 * i;
            uint size = BitConverter.ToUInt32(b, section + 16), address = BitConverter.ToUInt32(b, section + 12);
            if (rva >= address && rva < address + size)
                return (int)(rva - address + BitConverter.ToUInt32(b, section + 20));
        }
        return -1;
    }

    static int Directory(byte[] b, int index) {
        int optional = BitConverter.ToInt32(b, 0x3C) + 24;
        int directories = optional + (BitConverter.ToUInt16(b, optional) == 0x20B ? 112 : 96);
        if (index >= BitConverter.ToUInt32(b, directories - 4)) return -1;
        uint rva = BitConverter.ToUInt32(b, directories + 8 * index);
        return rva == 0 ? -1 : Offset(b, rva);
    }

    public static int DependentLoadFlags(string path) {
        byte[] b = File.ReadAllBytes(path);
        int at = Directory(b, 10);
        return at < 0 ? 0 : BitConverter.ToUInt16(b, at + 0x4E);
    }

    /// The DLLs it is loaded with, or those it loads once it calls them.
    public static string[] Imports(string path, bool delayed) {
        byte[] b = File.ReadAllBytes(path);
        List<string> names = new List<string>();
        int size = delayed ? 32 : 20, name = delayed ? 4 : 12;
        for (int at = Directory(b, delayed ? 13 : 1); at >= 0; at += size) {
            uint rva = BitConverter.ToUInt32(b, at + name);
            if (rva == 0) break;
            int start = Offset(b, rva), end = start;
            if (start < 0) break;
            while (b[end] != 0) end++;
            names.Add(Encoding.ASCII.GetString(b, start, end - start).ToLowerInvariant());
        }
        return names.ToArray();
    }

    /// Those, and what they load in turn from `folder`. A name that is not
    /// there is one too: it would be looked for next to the program as well.
    /// What a file loads that cannot be read is left out.
    public static string[] Closure(string folder, string[] names, bool delayed) {
        SortedDictionary<string, bool> found = new SortedDictionary<string, bool>();
        Queue<string> left = new Queue<string>(names);
        while (left.Count > 0) {
            string name = left.Dequeue().ToLowerInvariant();
            // Names of sets of functions, not of files.
            if (found.ContainsKey(name) || name.StartsWith("api-ms-") || name.StartsWith("ext-ms-")) continue;
            found[name] = true;
            string path = Path.Combine(folder, name);
            if (!File.Exists(path)) continue;
            try {
                foreach (string next in Imports(path, false)) left.Enqueue(next);
                if (delayed) foreach (string next in Imports(path, true)) left.Enqueue(next);
            } catch (Exception) { }
        }
        return new List<string>(found.Keys).ToArray();
    }
}
'@
$system = Join-Path $env:SystemRoot 'System32'
# Windows has these loaded already, with all they need, and looks for no other.
$knownKey = Get-Item 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\KnownDLLs'
$known = [Pe]::Closure($system, [string[]]@($knownKey.GetValueNames() | Where-Object { $_ -notlike 'DllDirectory*' } |
            ForEach-Object { $knownKey.GetValue($_) }), $false)
$programs = 'outto-gui', 'outto-uninstall', 'outto-sfx' | ForEach-Object { Join-Path $Toolkit "libexec\$_.exe" }
$imports = @()
foreach ($exe in $programs) {
    $name = [IO.Path]::GetFileNameWithoutExtension($exe)
    $flags = [Pe]::DependentLoadFlags($exe)
    Expect "$name says 0x800, System32" ($flags -eq 0x800) ('it says 0x{0:X}' -f $flags)
    # The flag is for its own imports alone, not for what those load in turn,
    # which has to be loaded already.
    $before = [Pe]::Imports($exe, $false)
    $others = foreach ($dll in $before | Where-Object { Test-Path -LiteralPath "$system\$_" }) {
        [Pe]::Closure($system, [Pe]::Imports("$system\$dll", $false), $false) |
            Where-Object { $known -notcontains $_ } | ForEach-Object { "$_ for $dll" }
    }
    Expect 'and what it is loaded with needs only what Windows keeps loaded' (-not $others) ($others -join ', ')
    $imports += $before + [Pe]::Imports($exe, $true)
    Write-Host "          signature: $((Get-AuthenticodeSignature $exe).Status)"
}

# ---------------------------------------------------------------------------

$id = 'no.divvun.outto.check'
$work = Join-Path $env:PUBLIC 'outto check'
$downloads = Join-Path $work 'Downloads'
$dlls = Join-Path $work 'DLLs'
$stage = Join-Path $work 'stage'
$app = Join-Path $env:ProgramFiles 'Outto Check'
$data = Join-Path $env:ProgramData 'Outto Check'
$shared = Join-Path $data 'shared'
$private = Join-Path $env:ProgramData 'outto'
$entry = "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$id"
$registry = 'HKLM:\SOFTWARE\Outto Check'
$shortcut = Join-Path $env:ProgramData 'Microsoft\Windows\Start Menu\Programs\Outto Check\Outto Check.lnk'
$evilLog = Join-Path $work 'evil.log'
$planted = @()

if (Test-Path $entry) { throw "$id is installed already; uninstall it first." }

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
description = "Version $version"
location = "start_menu"
subfolder = "Outto Check"

[[registry]]
root = "hklm"
key = 'SOFTWARE\Outto Check'
uninstall = "remove_key"
values = [{ name = "Major", type = "dword", data = $(([version]$version).Major) }]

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
$report = @'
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
'@

# What a planted program is.
$source = @"
using System; using System.IO; using System.Reflection;
class Evil { static int Main() {
    File.AppendAllText(@"$evilLog", Assembly.GetExecutingAssembly().Location + Environment.NewLine); return 0; } }
"@

function Build([string]$version, [string]$more, [string[]]$options, [string]$with = $outto) {
    Set-Content -LiteralPath "$stage\version.txt" -Value $version -Encoding ASCII
    $config = "$work\$version.toml"
    [IO.File]::WriteAllText($config, (Manifest $version $more))
    $ErrorActionPreference = 'Continue'
    $said = & $with build --config $config --source $stage --output "$downloads\$version.exe" @options 2>&1 | Out-String
    @{ code = $LASTEXITCODE; said = $said }
}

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
    try { $process = [Diagnostics.Process]::Start($info) }
    catch { return "it did not start: $($_.Exception.InnerException.Message)" }
    if ($replacement) {
        # A running program can't be written to, but it can be renamed.
        Move-Item -LiteralPath $program "$program.moved"
        Copy-Item -LiteralPath $replacement $program
    }
    if (-not $process.WaitForExit(300000)) { $process.Kill(); return 'it was still running after 5 minutes' }
    $process.ExitCode
}
function Install([string]$version, [string]$program = "$downloads\$version.exe", [string]$replacement = '', [string]$more = '') {
    Remove-Item "$work\*.json" -ErrorAction SilentlyContinue
    RunBadly $program "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /LOG=`"$work\$version.log`" $more" (Split-Path $program) $replacement
}
function Uninstall([string]$package = $id, [string]$from = $app) {
    Remove-Item "$work\before-uninstall.txt" -ErrorAction SilentlyContinue
    RunBadly "$from\.outto\$package\uninstall.exe" "--dir `"$from`" /VERYSILENT /SUPPRESSMSGBOXES" $env:TEMP
}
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
        ((Sddl "$data\gone") -match 'A;OICI;0x1301bf;;;BU')
    Expect 'nothing went to the planted folders' (-not (Test-Path $evil))
    $left = @(Get-ChildItem -LiteralPath $private -Directory -ErrorAction SilentlyContinue | Where-Object Name -Match '^(setup|sfx)-')
    Expect 'no unpacked files are left' ($left.Count -eq 0) ($left.Name -join ', ')
    Expect 'no backups are left' (@(Get-ChildItem -LiteralPath $app -Recurse -Filter '*.bak' -ErrorAction SilentlyContinue).Count -eq 0)
}
# What an update writes over besides files.
function Replaced {
    $key = Get-Item $registry -ErrorAction SilentlyContinue
    [ordered]@{
        'the shortcut'                    = (Get-FileHash -LiteralPath $shortcut -ErrorAction SilentlyContinue).Hash
        'the number in the registry'      = $(if ($key) { "$($key.GetValue('Major')), $($key.GetValueKind('Major'))" })
        'who may change Outto Check\gone' = Sddl "$data\gone"
    }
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

# Which of the planted DLLs keep `program` from starting, one at a time.
function Culprits([string]$program) {
    $alone = Join-Path $work 'alone'
    New-Item -ItemType Directory -Path $alone -Force | Out-Null
    $copy = Join-Path $alone (Split-Path $program -Leaf)
    Copy-Item -LiteralPath $program $copy
    foreach ($name in $names) {
        Copy-Item -LiteralPath "$dlls\$name" $alone
        if ((RunBadly $copy '--version' $alone) -ne 0) { $name }
        Remove-Item -LiteralPath "$alone\$name"
    }
    Remove-Item -LiteralPath $alone -Recurse -Force
}

# ---------------------------------------------------------------------------

try {
    if (Test-Path $work) { Remove-Item -LiteralPath $work -Recurse -Force }
    New-Item -ItemType Directory -Path $downloads, $dlls, "$stage\scripts" | Out-Null
    Set-Content -LiteralPath "$stage\scripts\report.ps1" -Value $report -Encoding ASCII
    # 64 MB that do not compress, for a payload Windows has to load with the program.
    $bytes = New-Object byte[] (64MB)
    (New-Object Random 1).NextBytes($bytes)
    [IO.File]::WriteAllBytes("$stage\big.bin", $bytes)
    $bigHash = (Get-FileHash "$stage\big.bin").Hash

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

    Step '5. Planting programs, DLLs and an environment'
    Add-Type -TypeDefinition $source -OutputAssembly "$work\evil.exe" -OutputType ConsoleApplication
    foreach ($name in 'powershell', 'icacls', 'cmd', 'ping', 'regsvr32') {
        Copy-Item "$work\evil.exe" "$downloads\$name.exe"
    }
    foreach ($name in 'ping', 'cmd') {
        $at = Join-Path $env:TEMP "$name.exe"
        if (-not (Test-Path $at)) { Copy-Item "$work\evil.exe" $at; $planted += $at }
    }
    Write-Host "  programs in $downloads and $env:TEMP"
    # In a folder of their own, since the planted programs would not start beside
    # them. They are not DLLs at all: a program that takes one ends, with 0xC000012F.
    # All that the three load, and all that loads in turn, as far as files say; and
    # what Windows is known to load by name.
    $names = [Pe]::Closure($system, [string[]]$imports, $true) + @('bcrypt', 'bcryptprimitives', 'combase',
        'coremessaging', 'coreuicomponents', 'cryptbase', 'cryptsp', 'dbghelp', 'dwmapi', 'edputil', 'iertutil',
        'msimg32', 'netapi32', 'netutils', 'ntmarta', 'profapi', 'propsys', 'rstrtmgr', 'samcli', 'srvcli', 'sspicli',
        'textinputframework', 'textshaping', 'urlmon', 'userenv', 'uxtheme', 'version', 'windowscodecs', 'winmm',
        'wintypes', 'wkscli', 'wldp', 'wtsapi32' | ForEach-Object { "$_.dll" }) | Sort-Object -Unique
    foreach ($name in $names) { [IO.File]::WriteAllText("$dlls\$name", 'not a DLL') }
    Write-Host "  $($names.Count) DLLs in $dlls"

    Attempt {
        Step '6. Beside the planted DLLs'
        Copy-Item "$downloads\1.0.0.exe", "$downloads\2.0.0.exe", "$downloads\5.0.0.exe", $programs[1] $dlls
        foreach ($name in '1.0.0.exe', '2.0.0.exe', 'outto-uninstall.exe') {
            $code = RunBadly "$dlls\$name" '--version' $dlls
            Expect "$name starts" ($code -eq 0) (Code $code)
            if ($code -ne 0) { Write-Host "          because of: $((Culprits "$dlls\$name") -join ', ')" }
        }
        foreach ($version in '1.0.0', '2.0.0') {
            $code = Install $version "$dlls\$version.exe"
            Expect "$version installs" ($code -eq 0 -and (ReadText "$app\version.txt") -eq $version) (Code $code)
            if ($version -eq '1.0.0') {
                # What asks who has a file open is loaded only when one is.
                $held = [IO.File]::Open("$app\version.txt", 'Open', 'Read', 'Read')
                try { $code = Install '5.0.0' "$dlls\5.0.0.exe" '' '--no-close-apps' } finally { $held.Close() }
                Expect 'and stays when 5.0.0 finds a file of it in use' ($code -eq 1 -and
                    (ReadText "$app\version.txt") -eq $version -and
                    (ReadText "$work\5.0.0.log") -match 'Restart Manager: 1 application') (Code $code)
            }
            $code = Uninstall
            Expect 'and uninstalls' ($code -eq 0 -and -not (Test-Path $app)) (Code $code)
        }
    }

    if ($OldToolkit) {
        Attempt {
            Step '7. Installing 0.9.0, made with the older outto, for step 8 to update'
            # With nothing planted near it: it would run that.
            Copy-Item "$downloads\0.9.0.exe" "$work\0.9.0.exe"
            $process = Start-Process "$work\0.9.0.exe" '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART' -WorkingDirectory $system -Wait -PassThru
            Expect 'it exits with 0' ($process.ExitCode -eq 0) (Code $process.ExitCode)
            Expect 'version.txt says 0.9.0' ((ReadText "$app\version.txt") -eq '0.9.0') (ReadText "$app\version.txt")
        }
    }

    Attempt {
        Step '8. Installing 1.0.0 beside the planted programs'
        $code = Install '1.0.0'
        Expect 'it exits with 0' ($code -eq 0) (Code $code)
        ExpectInstalled '1.0.0'
        ExpectReport @('setup')
    }

    Attempt {
        Step '9. Updating to 2.0.0, compressed'
        $code = Install '2.0.0'
        Expect 'it exits with 0' ($code -eq 0) (Code $code)
        ExpectInstalled '2.0.0'
        ExpectReport @('setup', 'sfx')
    }

    Attempt {
        Step '10. An update to 3.0.0 that fails'
        $was = Replaced
        $code = Install '3.0.0'
        Expect 'it exits with 1: failed, and everything as it was' ($code -eq 1) (Code $code)
        ExpectInstalled '2.0.0'
        $is = Replaced
        foreach ($name in $was.Keys) { Expect "$name is as it was" ($is[$name] -eq $was[$name]) "$($is[$name]), not $($was[$name])" }
    }

    Attempt {
        Step '11. Uninstalling, from %TEMP%'
        $code = Uninstall
        Expect 'it exits with 0' ($code -eq 0) (Code $code)
        Expect 'its command before uninstalling ran' (Test-Path "$work\before-uninstall.txt")
        Expect 'Program Files\Outto Check is gone' (-not (Test-Path $app))
        Expect 'ProgramData\Outto Check\gone is gone' (-not (Test-Path "$data\gone"))
        Expect 'ProgramData\Outto Check\kept stays, empty as it is' (Test-Path "$data\kept")
        Expect 'the shortcut and its folder are gone' (-not (Test-Path (Split-Path $shortcut)))
        Expect 'it is not in Installed apps' (-not (Test-Path $entry))
        Expect 'its registry key is gone' (-not (Test-Path $registry))
        for ($i = 0; $i -lt 75 -and (Test-Path "$env:TEMP\outto-uninstall-*.exe"); $i++) { Start-Sleep 1 }
        Expect 'its copy in %TEMP% is gone' (-not (Test-Path "$env:TEMP\outto-uninstall-*.exe"))
    }

    foreach ($pair in @('1.0.0', '5.0.0'), @('2.0.0', '6.0.0')) {
        Attempt {
            Step "12. $($pair[1]) in the place of $($pair[0]), which has just started"
            $program = "$downloads\swapped-$($pair[0]).exe"
            Copy-Item "$downloads\$($pair[0]).exe" $program
            $code = Install $pair[0] $program "$downloads\$($pair[1]).exe"
            Expect "it installs $($pair[0]), what was started" ($code -eq 0 -and (ReadText "$app\version.txt") -eq $pair[0]) `
                "$(Code $code); version.txt says $(ReadText "$app\version.txt")"
            $code = Uninstall
            Expect 'and uninstalls' ($code -eq 0 -and -not (Test-Path $app)) (Code $code)
        }
    }

    Attempt {
        Step '13. Two packages in one folder, as the proofing packages are'
        foreach ($one in 'a', 'b') {
            Set-Content -LiteralPath "$stage\$one.txt" -Value $one -Encoding ASCII
            [IO.File]::WriteAllText("$work\shared-$one.toml", @"
[package]
id = "$id.$one"
name = "Outto Check $one"
version = "1.0.0"
publisher = "Divvun"
privileges = "admin"
architecture = "any"
default_dir = "#{commonappdata}/Outto Check/shared"

[[files]]
source = "$one.txt"
dest = "#{app}"
overwrite = "always"
"@)
            & $outto build --config "$work\shared-$one.toml" --source $stage --output "$downloads\shared-$one.exe" | Out-Null
            $code = Install "shared-$one"
            Expect "$one installs" ($code -eq 0 -and (Test-Path "$shared\$one.txt")) (Code $code)
        }
        $code = Uninstall "$id.a" $shared
        Expect 'a uninstalls' ($code -eq 0 -and -not (Test-Path "$shared\a.txt") -and -not (Test-Path "$entry.a")) (Code $code)
        Expect "nothing of a's is left" (-not (Test-Path "$shared\.outto\$id.a"))
        Expect 'b is still there, with its uninstaller' ((Test-Path "$shared\b.txt") -and (Test-Path "$shared\.outto\$id.b\uninstall.exe"))
        $code = Uninstall "$id.b" $shared
        Expect 'b uninstalls, and the folder goes' ($code -eq 0 -and -not (Test-Path $shared) -and -not (Test-Path "$entry.b")) (Code $code)
    }

    Attempt {
        Step '14. Nothing planted ran'
        Expect 'no planted program' (-not (Test-Path $evilLog)) (ReadText $evilLog)
        $code = RunBadly "$downloads\cmd.exe" '' $downloads
        Expect 'though one does when it is asked to' (Test-Path $evilLog) (Code $code)
    }
}
catch { Expect 'all was made that the steps need' $false "$_ (line $($_.InvocationInfo.ScriptLineNumber))" }
finally {
    Step 'Cleaning up'
    foreach ($path in $planted) { Remove-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue }
    $uninstaller = "$app\.outto\$id\uninstall.exe"
    if (Test-Path $uninstaller) {
        Write-Host '  still installed: uninstalling it'
        try { Start-Process $uninstaller "--dir `"$app`" /VERYSILENT /SUPPRESSMSGBOXES" -WorkingDirectory $system -Wait } catch { Write-Host "  $_" }
    }
    foreach ($one in 'a', 'b') {
        if (Test-Path "$shared\.outto\$id.$one\uninstall.exe") { Uninstall "$id.$one" $shared | Out-Null }
    }
    if ($script:failed -gt 0) {
        Get-ChildItem -LiteralPath $work -Filter '*.log' -ErrorAction SilentlyContinue | ForEach-Object {
            Write-Host "  $($_.Name), its warnings, errors and last lines:"
            $lines = @(Get-Content -LiteralPath $_.FullName)
            @($lines | Where-Object { $_ -match ' (WARN|ERROR) ' } | Select-Object -Last 10) + @($lines | Select-Object -Last 3) |
                ForEach-Object { Write-Host "    $_" }
        }
    }
    $left = @($app, $data, $registry)
    if ($KeepFiles) { Write-Host "  kept: $work" } else { $left += $work }
    Remove-Item -LiteralPath $left -Recurse -Force -ErrorAction SilentlyContinue
    $left = @($left + $entry, "$entry.a", "$entry.b" | Where-Object { Test-Path -LiteralPath $_ })
    Expect 'nothing is left' ($left.Count -eq 0) ($left -join ', ')
}

if ($script:failed -eq 0) { Write-Host "`nAll as expected." -ForegroundColor Green }
else { Write-Host "`n$($script:failed) not as expected." -ForegroundColor Red }
Write-Host "`n$manual"
exit $script:failed
