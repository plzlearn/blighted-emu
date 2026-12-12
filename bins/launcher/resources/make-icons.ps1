# SPDX-License-Identifier: GPL-3.0-or-later
#
# make-icons.ps1 - make the launcher icons and page logo from the Project NP logo.
# Run: powershell -NoProfile -ExecutionPolicy Bypass -File make-icons.ps1 -Launcher <path to bins\launcher>
# It writes icons: 32x32.png, 128x128.png, 128x128@2x.png, icon.png, icon.ico, and ui/img/logo.png.
#
# Cuts the emblem (the NP in its ring) out of resources/projectnp-logo.png with System.Drawing
# and writes the PNG icons and a multi-size ICO. ui/img/logo.png is the whole logo, scaled down.
param(
    [Parameter(Mandatory = $true)][string]$Launcher,
    [string]$Logo = ''
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

if (-not $Logo) { $Logo = Join-Path (Split-Path -Parent $MyInvocation.MyCommand.Path) 'projectnp-logo.png' }
$source = [System.Drawing.Image]::FromFile((Resolve-Path $Logo))
# The emblem in the 1254x1254 logo: a square around the ring, above the PROJECT NP lettering.
$crop = New-Object System.Drawing.RectangleF 197, 55, 860, 860

function New-Mark([int]$Size) {
    $bitmap = New-Object System.Drawing.Bitmap $Size, $Size, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bitmap)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.Clear([System.Drawing.Color]::Transparent)

    # The logo is already cut out (transparent ground), so the emblem is drawn as it is.
    $target = New-Object System.Drawing.RectangleF 0, 0, $Size, $Size
    $g.DrawImage($source, $target, $crop, [System.Drawing.GraphicsUnit]::Pixel)
    $g.Dispose()
    return $bitmap
}

# The whole logo (emblem and lettering) for the page, scaled to $Size square.
function Save-Logo([int]$Size, [string]$Path) {
    $bitmap = New-Object System.Drawing.Bitmap $Size, $Size, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bitmap)
    $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.Clear([System.Drawing.Color]::Transparent)
    $g.DrawImage($source, 0, 0, $Size, $Size)
    $g.Dispose()
    $bitmap.Save($Path, [System.Drawing.Imaging.ImageFormat]::Png)
    $bitmap.Dispose()
    Write-Host ("wrote {0} ({1}x{1})" -f $Path, $Size)
}

function Save-Png([int]$Size, [string]$Path) {
    $bitmap = New-Mark $Size
    $bitmap.Save($Path, [System.Drawing.Imaging.ImageFormat]::Png)
    $bitmap.Dispose()
    Write-Host ("wrote {0} ({1}x{1})" -f $Path, $Size)
}

function Get-PngBytes([int]$Size) {
    $bitmap = New-Mark $Size
    $stream = New-Object System.IO.MemoryStream
    $bitmap.Save($stream, [System.Drawing.Imaging.ImageFormat]::Png)
    $bitmap.Dispose()
    return , $stream.ToArray()
}

# One ICO image as a 32-bit device-independent bitmap: BITMAPINFOHEADER (height doubled), the
# BGRA rows bottom-up, then the 1-bit AND mask (all zero: the alpha channel is used).
function Get-DibBytes([int]$Size) {
    $bitmap = New-Mark $Size
    $stream = New-Object System.IO.MemoryStream
    $writer = New-Object System.IO.BinaryWriter $stream
    $writer.Write([uint32]40)
    $writer.Write([int32]$Size)
    $writer.Write([int32]($Size * 2))
    $writer.Write([uint16]1)
    $writer.Write([uint16]32)
    $writer.Write([uint32]0)
    $writer.Write([uint32]($Size * $Size * 4))
    $writer.Write([int32]0)
    $writer.Write([int32]0)
    $writer.Write([uint32]0)
    $writer.Write([uint32]0)
    for ($y = $Size - 1; $y -ge 0; $y--) {
        for ($x = 0; $x -lt $Size; $x++) {
            $c = $bitmap.GetPixel($x, $y)
            $writer.Write([byte]$c.B)
            $writer.Write([byte]$c.G)
            $writer.Write([byte]$c.R)
            $writer.Write([byte]$c.A)
        }
    }
    $maskRow = [int]([math]::Ceiling($Size / 32.0)) * 4
    $writer.Write((New-Object byte[] ($maskRow * $Size)))
    $writer.Flush()
    $bitmap.Dispose()
    return , $stream.ToArray()
}

function Save-Ico([string]$Path) {
    $images = @()
    foreach ($size in 16, 24, 32, 48, 64, 128) {
        $images += , @($size, (Get-DibBytes $size))
    }
    $images += , @(256, (Get-PngBytes 256))

    $stream = New-Object System.IO.MemoryStream
    $writer = New-Object System.IO.BinaryWriter $stream
    $writer.Write([uint16]0)
    $writer.Write([uint16]1)
    $writer.Write([uint16]$images.Count)
    $offset = 6 + 16 * $images.Count
    foreach ($image in $images) {
        $size = [int]$image[0]
        $bytes = [byte[]]$image[1]
        $dimension = if ($size -ge 256) { 0 } else { $size }
        $writer.Write([byte]$dimension)
        $writer.Write([byte]$dimension)
        $writer.Write([byte]0)
        $writer.Write([byte]0)
        $writer.Write([uint16]1)
        $writer.Write([uint16]32)
        $writer.Write([uint32]$bytes.Length)
        $writer.Write([uint32]$offset)
        $offset += $bytes.Length
    }
    foreach ($image in $images) {
        $writer.Write([byte[]]$image[1])
    }
    $writer.Flush()
    [System.IO.File]::WriteAllBytes($Path, $stream.ToArray())
    Write-Host ("wrote {0} ({1} images)" -f $Path, $images.Count)
}

$icons = Join-Path $Launcher 'icons'
Save-Png 32 (Join-Path $icons '32x32.png')
Save-Png 128 (Join-Path $icons '128x128.png')
Save-Png 256 (Join-Path $icons '128x128@2x.png')
Save-Png 512 (Join-Path $icons 'icon.png')
Save-Logo 640 (Join-Path $Launcher 'ui\img\logo.png')
Save-Ico (Join-Path $icons 'icon.ico')
