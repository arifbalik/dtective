# Installs the Windows binary of the latest dtective release into %LOCALAPPDATA%\Programs\dtective, or
# into DTECTIVE_INSTALL_DIR, once it matches the release's SHA256SUMS, and puts that folder on the user's PATH:
#   irm https://github.com/arifbalik/dtective/releases/latest/download/install.ps1 | iex
# iex runs this in the caller's session; the script block keeps its settings and variables out of that session.
& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    $base = 'https://github.com/arifbalik/dtective/releases/latest/download'
    $asset = 'dtective-x86_64-windows.exe'
    $dir = if ($env:DTECTIVE_INSTALL_DIR) { $env:DTECTIVE_INSTALL_DIR } else { "$env:LOCALAPPDATA\Programs\dtective" }
    $exe = "$dir\dtective.exe"

    $tmp = New-Item -ItemType Directory (Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid()))
    try {
        Invoke-WebRequest "$base/$asset" -OutFile "$tmp\$asset" -UseBasicParsing
        Invoke-WebRequest "$base/SHA256SUMS" -OutFile "$tmp\SHA256SUMS" -UseBasicParsing
        $line = Get-Content "$tmp\SHA256SUMS" | Where-Object { $_ -like "* $asset" }
        if (-not $line) { throw "$asset is not in SHA256SUMS" }
        if ((Get-FileHash "$tmp\$asset" -Algorithm SHA256).Hash -ne ($line -split ' ')[0]) {
            throw "$asset does not match SHA256SUMS"
        }
        New-Item -ItemType Directory -Force $dir | Out-Null
        # Windows cannot replace a running dtective.exe, such as an editor's language server, but it can rename it.
        Remove-Item -Force "$exe.old" -ErrorAction SilentlyContinue
        if (Test-Path $exe) { Move-Item -Force $exe "$exe.old" }
        Move-Item -Force "$tmp\$asset" $exe
        Remove-Item -Force "$exe.old" -ErrorAction SilentlyContinue
    } finally {
        Remove-Item -Recurse -Force $tmp
    }

    # Read the user's Path with %VARIABLES% unexpanded and write it back the same way.
    $path = [string](Get-Item 'HKCU:\Environment').GetValue('Path', '', 'DoNotExpandEnvironmentNames')
    if (($path -split ';') -notcontains $dir) {
        Set-ItemProperty 'HKCU:\Environment' Path ($path.TrimEnd(';') + ";$dir").TrimStart(';') -Type ExpandString
        # Deleting a variable broadcasts the environment change, so new terminals get the new Path.
        [Environment]::SetEnvironmentVariable('DTECTIVE_INSTALL_UNUSED', $null, 'User')
        $env:Path += ";$dir"
    }
    # logo start: docs/media/logo.py writes this block, two hex digits for each braille character, the dot in brackets
    $logo = @'
b9ff67242424840000c4c004000020c0e0000060242424bcff4f
09090100000000750b000100000000080019ae00000000080909
0000000000000d04008014120000122240002029000000000000
000000000000010400bd0000[8040]00006f002008000000000000
f9ff470000304100304100[30ffff06]0088060088060000b8ffcf
000000000000400200fa0000[0801]0000d7001080000000000000
000000000000c2020008222400002414010010d0000000000000
c0c0400000000073c40040000000008000e09e0000000080c0c0
f8ff571212120a00000b09020000100919000011121212baffc7
'@
    # logo end
    # Hex keeps this file ASCII, as Windows PowerShell reads a downloaded script as Latin-1.
    foreach ($line in $logo -split "`r?`n") {
        $parts = $line -split '[\[\]]'
        for ($i = 0; $i -lt $parts.Count; $i++) {
            $text = [regex]::Replace($parts[$i], '..', { [string][char](0x2800 + [Convert]::ToInt32($args[0].Value, 16)) })
            $color = if ($i % 2 -and -not $env:NO_COLOR) { @{ ForegroundColor = 'DarkYellow' } } else { @{} }
            Write-Host -NoNewline @color $text
        }
        Write-Host
    }
    Write-Host
    Write-Output "dtective is installed in $dir"
}
