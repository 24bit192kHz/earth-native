<#
earth-native installer for Windows 10 and 11 (this user only, no administrator).
In PowerShell:

  irm https://github.com/24bit192kHz/earth-native/releases/latest/download/install.ps1 | iex

It fetches the ready-made program and the ready-made textures, and starts the
wallpaper, now and at each sign-in. It writes to
  %LOCALAPPDATA%\Programs\earth-native   the program (added to your PATH)
  %LOCALAPPDATA%\earth-native            textures, settings, log

Options, in the form
  & ([scriptblock]::Create((irm https://github.com/24bit192kHz/earth-native/releases/latest/download/install.ps1))) -Light
    -Light        the Earth at 1.2 km instead of 0.3 km, planets at 4K, 0.7 GB instead of 6 GB
    -NoTextures   the program only (your textures stay)
    -NoStart      install, but do not start it, now or at sign-in
    -Uninstall    remove everything but the textures (-Purge: those too)
#>
param([switch]$Light, [switch]$NoTextures, [switch]$NoStart, [switch]$Uninstall, [switch]$Purge)

# Everything runs from the function, called on the last line: a download cut
# short does nothing. It never calls `exit`, which would close the window.
function Install-EarthNative {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    $releases = if ($env:EARTH_NATIVE_RELEASES) { $env:EARTH_NATIVE_RELEASES } else { 'https://github.com/24bit192kHz/earth-native/releases/latest/download' }
    $programs = Join-Path $env:LOCALAPPDATA 'Programs\earth-native'
    $exe = Join-Path $programs 'earth-native.exe'
    $data = Join-Path $env:LOCALAPPDATA 'earth-native'
    $run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    function Say($text) { Write-Host "==> $text" -ForegroundColor Cyan }

    function Stop-Running {
        if (-not (Get-Process earth-native -ErrorAction SilentlyContinue)) { return }
        # What it says does not matter: it may be of another version, or stuck.
        if (Test-Path $exe) { Start-Process $exe 'stop' -WindowStyle Hidden -Wait }
        foreach ($wait in 1..20) {
            if (-not (Get-Process earth-native -ErrorAction SilentlyContinue)) { return }
            Start-Sleep -Milliseconds 250
        }
        Get-Process earth-native -ErrorAction SilentlyContinue | Stop-Process -Force
        Start-Sleep 1
    }

    # Some hosts turn what a program says on its error output, such as its
    # progress, into errors: those must not stop the installer.
    function Invoke-Program($program) {
        $ErrorActionPreference = 'Continue'
        & $program @args
    }

    # A folder that a terminal stands in cannot be deleted, but emptied.
    function Clear-Folder($folder) {
        if (Test-Path $folder) { Get-ChildItem $folder -Force | Remove-Item -Recurse -Force }
    }

    # The user's PATH, without expanding the variables in it.
    function Edit-UserPath([bool]$add) {
        $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
        $old = [string]$key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
        $parts = @($old -split ';' | Where-Object { $_ -and $_ -ne $programs })
        if ($add) { $parts += $programs }
        if (($parts -join ';') -ne $old.TrimEnd(';')) {
            $key.SetValue('Path', ($parts -join ';'), 'ExpandString')
            # Tells Explorer, so that new windows know it.
            [Environment]::SetEnvironmentVariable('EARTH_NATIVE_INSTALLER', $null, 'User')
        }
        $key.Close()
    }

    if ($Uninstall) {
        Stop-Running
        Remove-ItemProperty $run 'earth-native' -ErrorAction SilentlyContinue
        Edit-UserPath $false
        foreach ($folder in @($programs) + @($data | Where-Object { $Purge })) {
            Clear-Folder $folder
            Remove-Item $folder -ErrorAction SilentlyContinue
        }
        Say $(if ($Purge) { 'earth-native and its textures are removed.' } else { "earth-native is removed. Your textures stay in $data (-Purge removes them)." })
        return
    }

    if (-not [Environment]::Is64BitOperatingSystem -or [Environment]::OSVersion.Version.Build -lt 17763) {
        throw 'earth-native needs 64-bit Windows 10 (1809) or newer.'
    }
    if (-not (Get-Command curl.exe -ErrorAction SilentlyContinue)) { throw 'curl.exe is missing (it is part of Windows 10 and 11).' }
    if (-not (Test-Path "$env:SystemRoot\System32\vulkan-1.dll")) {
        Write-Warning 'Vulkan is missing. It comes with the graphics driver: install the newest one from NVIDIA, AMD or Intel.'
    }

    $work = Join-Path ([IO.Path]::GetTempPath()) ('earth-native-' + [Guid]::NewGuid())
    New-Item -ItemType Directory $work | Out-Null
    try {
        $zip = 'earth-native-windows-x86_64.zip'
        Say 'downloading earth-native for Windows'
        foreach ($file in 'SHA256SUMS', $zip) {
            Invoke-Program curl.exe --fail --location --silent --show-error --output (Join-Path $work $file) "$releases/$file"
            if ($LASTEXITCODE -ne 0) { throw "could not download $file" }
        }
        $line = Get-Content (Join-Path $work 'SHA256SUMS') | Where-Object { $_ -match "\s\*?$([regex]::Escape($zip))$" }
        $hash = (Get-FileHash (Join-Path $work $zip) -Algorithm SHA256).Hash
        if (-not $line -or ($line -split '\s+')[0] -ne $hash) { throw 'the download does not match its checksum; run this again' }
        Expand-Archive (Join-Path $work $zip) $work
        Stop-Running
        Clear-Folder $programs
        New-Item -ItemType Directory $programs -Force | Out-Null
        Move-Item (Join-Path $work 'earth-native\*') $programs
    } finally {
        Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
    }
    Say "installed $(& $exe --version) to $programs"
    Edit-UserPath $true
    if (-not (($env:Path -split ';') -contains $programs)) { $env:Path += ";$programs" }

    New-Item -ItemType Directory $data -Force | Out-Null
    # The live clouds need the feed, which is for Linux: the maximum-realism
    # look has clouds of its own.
    $look = Join-Path $data 'cloud-look'
    if (-not (Test-Path $look)) { [IO.File]::WriteAllText($look, 'unreal') }

    function Start-Wallpaper {
        if ($NoStart) { return }
        # (conhost --headless: no console window at sign-in.)
        Set-ItemProperty $run 'earth-native' "`"$env:SystemRoot\System32\conhost.exe`" --headless `"$exe`" start"
        Invoke-Program $exe start | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "it does not start; see $data\earth-native.log" }
    }

    if (-not $NoTextures) {
        # The small set first: with it there is something to look at while the
        # rest arrives.
        Invoke-Program $exe data get base
        if ($LASTEXITCODE -ne 0) { throw 'the textures are not complete: run this again, it continues where it stopped' }
        Start-Wallpaper
        if ($Light) { Invoke-Program $exe data get light } else { Invoke-Program $exe data get earth planets }
        if ($LASTEXITCODE -ne 0) { throw 'the textures are not complete: run this again, it continues where it stopped' }
        if (-not $NoStart) { Stop-Running }
    }
    Start-Wallpaper

    Write-Host "`nearth-native is installed. The little Earth beside the clock has its menu, and in a new window:"
    Write-Host '  earth-native control        steer it: drag, scroll, C, Ctrl+Left/Right, Esc to leave'
    Write-Host '  earth-native body saturn    fly to another world'
    Write-Host '  earth-native --help         everything else'
}

Install-EarthNative
