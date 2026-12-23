# Starts the app, takes a picture of the screen and fails if the app ends by itself.
param(
    [Parameter(Mandatory)] [string] $Exe,
    [Parameter(Mandatory)] [string] $OutDir
)
$ErrorActionPreference = 'Stop'

$profileDir = Join-Path ([IO.Path]::GetTempPath()) "feather-smoke-$PID"
New-Item -ItemType Directory -Force $profileDir | Out-Null
$env:USERPROFILE = $profileDir

$app = Start-Process -FilePath (Resolve-Path $Exe) -PassThru
Start-Sleep -Seconds 10
$app.Refresh()
if ($app.HasExited) { throw "the app ended by itself with status $($app.ExitCode)" }
try {
    Add-Type -AssemblyName System.Windows.Forms, System.Drawing
    $area = [Windows.Forms.Screen]::PrimaryScreen.Bounds
    $picture = [Drawing.Bitmap]::new($area.Width, $area.Height)
    [Drawing.Graphics]::FromImage($picture).CopyFromScreen($area.Location, [Drawing.Point]::Empty, $area.Size)
    $picture.Save((Join-Path (Resolve-Path $OutDir) 'smoke-windows.png'))
} catch {
    Write-Warning "no screenshot: $_"
}
"window title: '$($app.MainWindowTitle)'"
if ($app.MainWindowHandle -eq 0) { throw 'the app shows no window' }
Stop-Process -Id $app.Id
