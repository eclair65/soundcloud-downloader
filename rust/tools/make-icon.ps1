# Builds an .ico (PNG-compressed entries, Vista+) from a PNG file.
# usage: powershell -ExecutionPolicy Bypass -File make-icon.ps1 -Source app-icon.png -Dest icons\icon.ico
param(
    [Parameter(Mandatory = $true)][string]$Source,
    [Parameter(Mandatory = $true)][string]$Dest
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$sizes = @(16, 24, 32, 48, 64, 128, 256)
$srcImage = [System.Drawing.Image]::FromFile((Resolve-Path $Source))

$pngs = New-Object System.Collections.ArrayList
foreach ($size in $sizes) {
    $bmp = New-Object System.Drawing.Bitmap($size, $size, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
    $g.Clear([System.Drawing.Color]::Transparent)
    $destRect = New-Object System.Drawing.Rectangle(0, 0, $size, $size)
    $g.DrawImage($srcImage, $destRect)
    $g.Dispose()

    $ms = New-Object System.IO.MemoryStream
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
    [void]$pngs.Add(@{ Size = $size; Data = $ms.ToArray() })
    $ms.Dispose()
}
$srcImage.Dispose()

$out = New-Object System.IO.MemoryStream
$writer = New-Object System.IO.BinaryWriter($out)
$writer.Write([UInt16]0)                 # reserved
$writer.Write([UInt16]1)                 # type: icon
$writer.Write([UInt16]$pngs.Count)       # image count

$offset = 6 + (16 * $pngs.Count)
foreach ($entry in $pngs) {
    $dim = if ($entry.Size -ge 256) { 0 } else { $entry.Size }
    $writer.Write([Byte]$dim)            # width
    $writer.Write([Byte]$dim)            # height
    $writer.Write([Byte]0)               # palette colours
    $writer.Write([Byte]0)               # reserved
    $writer.Write([UInt16]1)             # colour planes
    $writer.Write([UInt16]32)            # bits per pixel
    $writer.Write([UInt32]$entry.Data.Length)
    $writer.Write([UInt32]$offset)
    $offset += $entry.Data.Length
}
foreach ($entry in $pngs) { $writer.Write($entry.Data) }
$writer.Flush()

$destPath = [System.IO.Path]::GetFullPath($Dest)
$dir = [System.IO.Path]::GetDirectoryName($destPath)
if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
[System.IO.File]::WriteAllBytes($destPath, $out.ToArray())
$writer.Dispose()
$out.Dispose()

Write-Host "icon written: $destPath ($([System.IO.File]::ReadAllBytes($destPath).Length) bytes)"
