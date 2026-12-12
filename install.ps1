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
    Write-Output "dtective is installed in $dir"
}
