<#
.SYNOPSIS
  Draws the program icon into assets/msi-hotkeys.ico.

.DESCRIPTION
  The fan the tray draws in code (src/glyph.rs), in white on a dark rounded
  tile: the tray glyph alone is one colour on transparent, which disappears on a
  white Explorer window. Rendered at the four sizes Windows asks for and packed
  into one .ico with PNG payloads, which Windows has understood since Vista.

  The shape is computed exactly as in glyph.rs — same radii, twist and widths,
  same 4x4 sampling — so the two must be changed together.

.PARAMETER PreviewPath
  Also writes the largest size as a PNG, to look at.

.EXAMPLE
  .\make-icon.ps1
#>
[CmdletBinding()]
param(
    [string] $OutPath = (Join-Path (Split-Path $PSScriptRoot -Parent) 'assets\msi-hotkeys.ico'),
    [int[]]  $Sizes   = @(16, 32, 48, 256),
    [string] $PreviewPath
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

Add-Type -TypeDefinition @'
using System;
public static class FanGlyph {
    static bool Inside(double u, double v) {
        double radius = Math.Sqrt(u * u + v * v);
        if ((radius >= 0.83 && radius <= 0.99) || radius < 0.22) return true;
        if (radius > 0.72) return false;
        double twisted = Math.Atan2(v, u) + 1.6 * radius;
        double sector = 2 * Math.PI / 3;
        double phase = ((twisted % sector) + sector) % sector;
        return phase < 0.15 + 1.0 * radius;
    }

    // Coverage 0..255 of pixel (x, y) for a glyph `size` pixels square.
    public static byte[] Coverage(int size) {
        const int grid = 4;
        double scale = size / 2.0;
        byte[] result = new byte[size * size];
        for (int y = 0; y < size; y++)
            for (int x = 0; x < size; x++) {
                int hits = 0;
                for (int sy = 0; sy < grid; sy++)
                    for (int sx = 0; sx < grid; sx++) {
                        double u = (x + (sx + 0.5) / grid) / scale - 1.0;
                        double v = (y + (sy + 0.5) / grid) / scale - 1.0;
                        if (Inside(u, v)) hits++;
                    }
                result[y * size + x] = (byte)(hits * 255 / (grid * grid));
            }
        return result;
    }
}
'@

$tile = [System.Drawing.Color]::FromArgb(255, 32, 34, 38)

function New-Icon {
    param([int] $Size)

    $bitmap = [System.Drawing.Bitmap]::new($Size, $Size, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bitmap)
    try {
        $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
        $g.Clear([System.Drawing.Color]::Transparent)

        # The tile: a square with corners rounded to a fifth of the side.
        $r = [Math]::Max(2, [Math]::Round($Size / 5))
        $d = 2 * $r
        $e = $Size - 1
        $path = [System.Drawing.Drawing2D.GraphicsPath]::new()
        $path.AddArc(0, 0, $d, $d, 180, 90)
        $path.AddArc($e - $d, 0, $d, $d, 270, 90)
        $path.AddArc($e - $d, $e - $d, $d, $d, 0, 90)
        $path.AddArc(0, $e - $d, $d, $d, 90, 90)
        $path.CloseFigure()
        $brush = [System.Drawing.SolidBrush]::new($tile)
        $g.FillPath($brush, $path)
        $brush.Dispose()
        $path.Dispose()
    }
    finally {
        $g.Dispose()
    }

    # The fan, inset so it does not touch the tile's edge, blended in white.
    $inset = [Math]::Max(1, [Math]::Round($Size * 0.12))
    $inner = $Size - 2 * $inset
    $cover = [FanGlyph]::Coverage($inner)
    for ($y = 0; $y -lt $inner; $y++) {
        for ($x = 0; $x -lt $inner; $x++) {
            $a = $cover[$y * $inner + $x]
            if ($a -eq 0) { continue }
            $under = $bitmap.GetPixel($x + $inset, $y + $inset)
            $mix = { param($c) [int]($c + ((255 - $c) * $a / 255)) }
            $bitmap.SetPixel($x + $inset, $y + $inset, [System.Drawing.Color]::FromArgb(
                    $under.A, (& $mix $under.R), (& $mix $under.G), (& $mix $under.B)))
        }
    }

    $stream = [System.IO.MemoryStream]::new()
    $bitmap.Save($stream, [System.Drawing.Imaging.ImageFormat]::Png)
    $bitmap.Dispose()
    , $stream.ToArray()
}

$images = foreach ($size in $Sizes) {
    [pscustomobject]@{ Size = $size; Png = (New-Icon -Size $size) }
}

if ($PreviewPath) {
    $largest = $images | Sort-Object Size | Select-Object -Last 1
    [System.IO.File]::WriteAllBytes($PreviewPath, $largest.Png)
}

# ICONDIR, then one 16-byte ICONDIRENTRY per image, then the PNG payloads.
$out = [System.IO.MemoryStream]::new()
$w = [System.IO.BinaryWriter]::new($out)

$w.Write([uint16]0)                 # reserved
$w.Write([uint16]1)                 # type: icon
$w.Write([uint16]$images.Count)

$offset = 6 + 16 * $images.Count
foreach ($image in $images) {
    # 256 is written as 0: the field is one byte wide.
    $dimension = if ($image.Size -ge 256) { 0 } else { $image.Size }
    $w.Write([byte]$dimension)      # width
    $w.Write([byte]$dimension)      # height
    $w.Write([byte]0)               # palette size
    $w.Write([byte]0)               # reserved
    $w.Write([uint16]1)             # colour planes
    $w.Write([uint16]32)            # bits per pixel
    $w.Write([uint32]$image.Png.Length)
    $w.Write([uint32]$offset)
    $offset += $image.Png.Length
}
foreach ($image in $images) {
    $w.Write($image.Png)
}

$w.Flush()
$bytes = $out.ToArray()
$w.Dispose()
$out.Dispose()

$dir = Split-Path $OutPath -Parent
if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir | Out-Null }
[System.IO.File]::WriteAllBytes($OutPath, $bytes)

Write-Host ("{0}: {1} bytes, sizes {2}" -f $OutPath, $bytes.Length, ($Sizes -join ', ')) -ForegroundColor Green
