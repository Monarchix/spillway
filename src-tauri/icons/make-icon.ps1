# Generates icons/icon.ico — a funnel mark in the Spillway brand blue with an
# amber droplet, matching the palette the UI uses.
#
# Re-run only if the brand mark changes; the .ico is committed.

Add-Type -AssemblyName System.Drawing

$sizes = @(16, 32, 48, 64, 128, 256)
$pngs = @()

foreach ($s in $sizes) {
    $bmp = New-Object System.Drawing.Bitmap($s, $s, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.Clear([System.Drawing.Color]::Transparent)

    $u = $s / 32.0  # design is authored on a 32-unit grid, then scaled

    # Rounded-square field in the primary blue.
    $blue = [System.Drawing.Color]::FromArgb(255, 37, 99, 235)
    $r = [int](6 * $u)
    $path = New-Object System.Drawing.Drawing2D.GraphicsPath
    $d = $r * 2
    $path.AddArc(0, 0, $d, $d, 180, 90)
    $path.AddArc($s - $d, 0, $d, $d, 270, 90)
    $path.AddArc($s - $d, $s - $d, $d, $d, 0, 90)
    $path.AddArc(0, $s - $d, $d, $d, 90, 90)
    $path.CloseFigure()
    $g.FillPath((New-Object System.Drawing.SolidBrush($blue)), $path)

    # Funnel: wide mouth tapering to a spout — the spillway itself.
    $white = [System.Drawing.Color]::FromArgb(255, 255, 255, 255)
    $funnel = New-Object System.Drawing.Drawing2D.GraphicsPath
    $pts = @(
        (New-Object System.Drawing.PointF((7 * $u), (9 * $u))),
        (New-Object System.Drawing.PointF((25 * $u), (9 * $u))),
        (New-Object System.Drawing.PointF((18 * $u), (17 * $u))),
        (New-Object System.Drawing.PointF((18 * $u), (23 * $u))),
        (New-Object System.Drawing.PointF((14 * $u), (20 * $u))),
        (New-Object System.Drawing.PointF((14 * $u), (17 * $u)))
    )
    $funnel.AddPolygon($pts)
    $g.FillPath((New-Object System.Drawing.SolidBrush($white)), $funnel)

    # Amber droplet leaving the spout — the "file" half of the folder/file pair.
    if ($s -ge 32) {
        $amber = [System.Drawing.Color]::FromArgb(255, 217, 119, 6)
        $g.FillEllipse(
            (New-Object System.Drawing.SolidBrush($amber)),
            (14.5 * $u), (24.5 * $u), (3.5 * $u), (4.5 * $u))
    }

    $g.Dispose()

    $ms = New-Object System.IO.MemoryStream
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $pngs += , $ms.ToArray()
    $ms.Dispose()
    $bmp.Dispose()
}

# Pack the PNGs into an ICO container. Windows has accepted PNG-compressed
# entries since Vista, which keeps the 256px frame from bloating the file.
$out = New-Object System.IO.MemoryStream
$w = New-Object System.IO.BinaryWriter($out)

$w.Write([UInt16]0)               # reserved
$w.Write([UInt16]1)               # type: icon
$w.Write([UInt16]$sizes.Count)

$offset = 6 + (16 * $sizes.Count)
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $s = $sizes[$i]
    # 256 is encoded as 0 in the single-byte dimension fields.
    $dim = if ($s -ge 256) { 0 } else { $s }
    $w.Write([Byte]$dim)
    $w.Write([Byte]$dim)
    $w.Write([Byte]0)             # palette size (0 = truecolor)
    $w.Write([Byte]0)             # reserved
    $w.Write([UInt16]1)           # colour planes
    $w.Write([UInt16]32)          # bits per pixel
    $w.Write([UInt32]$pngs[$i].Length)
    $w.Write([UInt32]$offset)
    $offset += $pngs[$i].Length
}
foreach ($png in $pngs) { $w.Write($png) }

$w.Flush()
$target = Join-Path $PSScriptRoot 'icon.ico'
[System.IO.File]::WriteAllBytes($target, $out.ToArray())
$w.Dispose(); $out.Dispose()

Write-Output "wrote $target ($((Get-Item $target).Length) bytes, $($sizes.Count) sizes)"
