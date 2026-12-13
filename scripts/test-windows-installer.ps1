$ErrorActionPreference = 'Stop'
$installer = (Resolve-Path 'out\entropy-windows-x86_64-setup.exe').Path
$dir = Join-Path $env:RUNNER_TEMP ("entropy-smoke-" + [Guid]::NewGuid())
$install = Start-Process -FilePath $installer -ArgumentList "/S /D=$dir" -Wait -PassThru
if ($install.ExitCode -ne 0) { throw "Install failed: $($install.ExitCode)" }
foreach ($file in 'entropy-server.exe','entropy-desktop.exe','controller\web\index.html','Uninstall Entropy.exe') {
    if (!(Test-Path -LiteralPath (Join-Path $dir $file) -PathType Leaf)) { throw "Missing $file" }
}
$remove = Start-Process -FilePath (Join-Path $dir 'Uninstall Entropy.exe') -ArgumentList "/S _?=$dir" -Wait -PassThru
if ($remove.ExitCode -ne 0) { throw "Uninstall failed: $($remove.ExitCode)" }
foreach ($file in 'entropy-server.exe','entropy-desktop.exe','controller\web\index.html') {
    if (Test-Path -LiteralPath (Join-Path $dir $file)) { throw "Uninstall left $file" }
}
