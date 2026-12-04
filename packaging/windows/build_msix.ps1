$ErrorActionPreference = "Stop"

$Root = (Resolve-Path "$PSScriptRoot\..\..").Path
$CargoMeta = cargo metadata --manifest-path "$Root\Cargo.toml" --no-deps --format-version 1 | ConvertFrom-Json
$TargetDir = $CargoMeta.target_directory
$ReleaseDir = Join-Path $TargetDir "release"
$StageDir = Join-Path $TargetDir "stage"

$SparseDir = "$PSScriptRoot\sparse"
$SparseStageDir = Join-Path $StageDir "sparse_tmp"
$SparseStageAssets = Join-Path $SparseStageDir "Assets"
$PfxPath = if ($env:IMAGERESIZEJ_PFX) { $env:IMAGERESIZEJ_PFX } else { "C:\Keys\ImageResizerJ.pfx" }
$MsixPath = "$StageDir\ImageResizerJ.msix"

$CargoVersion = ($CargoMeta.packages | Where-Object { $_.name -eq "resizer-ui" } | Select-Object -First 1).version
[xml]$ManifestXml = Get-Content -Raw "$SparseDir\AppxManifest.xml"
$ManifestVersion = $ManifestXml.Package.Identity.Version
if ($ManifestVersion -ne "$CargoVersion.0") {
    throw "Version mismatch: Cargo.toml=$CargoVersion, AppxManifest.xml=$ManifestVersion"
}

$IssContent = Get-Content -Raw "$PSScriptRoot\installer.iss"
if ($IssContent -match '#define\s+AppVersion\s+"([^"]+)"') {
    $IssVersion = $Matches[1]
    if ($IssVersion -ne $CargoVersion) {
        throw "Version mismatch: Cargo.toml=$CargoVersion, installer.iss=$IssVersion"
    }
} else {
    throw "Failed to read AppVersion from installer.iss"
}

foreach ($bin in @("imageresizej.exe", "resizer-worker.exe", "resizer_win_shell.dll")) {
    $binPath = Join-Path $ReleaseDir $bin
    if (-not (Test-Path $binPath)) {
        throw "Missing release binary: $binPath. Run 'cargo build --release --workspace' first."
    }
}

$SdkBins = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin\*\x64\makeappx.exe" -ErrorAction SilentlyContinue |
    Sort-Object {
        $verName = Split-Path -Leaf (Split-Path -Parent $_.DirectoryName)
        $parsed = $null
        if ([version]::TryParse($verName, [ref]$parsed)) { $parsed } else { [version]"0.0.0.0" }
    } -Descending
if (-not $SdkBins) {
    throw "makeappx.exe not found in Windows Kits. Install Windows 10/11 SDK in Visual Studio Installer."
}
$SdkDir = $SdkBins[0].DirectoryName
$MakeAppx = Join-Path $SdkDir "makeappx.exe"
$SignTool = Join-Path $SdkDir "signtool.exe"
Write-Host "Using Windows SDK: $SdkDir" -ForegroundColor Cyan

$CertPass = $env:IMAGERESIZEJ_CERT_PASS
if (-not $CertPass) {
    $sec = Read-Host "Enter PFX certificate password" -AsSecureString
    $CertPass = (New-Object System.Net.NetworkCredential("", $sec)).Password
}

Add-Type -AssemblyName System.Drawing
$IconPath = Join-Path $Root "assets\icon.ico"
if (-not (Test-Path $IconPath)) {
    throw "Icon not found: $IconPath"
}
$PdfIconPath = Join-Path $Root "assets\icon-pdf.ico"
if (-not (Test-Path $PdfIconPath)) {
    throw "PDF icon not found: $PdfIconPath"
}
$PdfMenuIconPath = Join-Path $Root "assets\icon-pdf-menu.ico"
if (-not (Test-Path $PdfMenuIconPath)) {
    throw "PDF menu icon not found: $PdfMenuIconPath"
}

function Save-IconPng([string]$SrcIco, [string]$OutPng, [int]$Size) {
    $ico = New-Object System.Drawing.Icon($SrcIco, $Size, $Size)
    $srcBmp = $null
    $dstBmp = $null
    $g = $null
    try {
        $srcBmp = $ico.ToBitmap()
        $dstBmp = New-Object System.Drawing.Bitmap($Size, $Size)
        $g = [System.Drawing.Graphics]::FromImage($dstBmp)
        $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $g.Clear([System.Drawing.Color]::Transparent)
        $g.DrawImage($srcBmp, 0, 0, $Size, $Size)
        $dstBmp.Save($OutPng, [System.Drawing.Imaging.ImageFormat]::Png)
    } finally {
        if ($g) { $g.Dispose() }
        if ($dstBmp) { $dstBmp.Dispose() }
        if ($srcBmp) { $srcBmp.Dispose() }
        if ($ico) { $ico.Dispose() }
    }
}

$PfxDir = Split-Path -Parent $PfxPath
New-Item -ItemType Directory -Force $PfxDir | Out-Null
if (-not (Test-Path $PfxPath)) {
    Write-Host "Creating self-signed certificate CN=ImageResizerJ at $PfxPath..." -ForegroundColor Cyan
    $cert = New-SelfSignedCertificate `
        -Type Custom `
        -Subject "CN=ImageResizerJ" `
        -KeyUsage DigitalSignature `
        -FriendlyName "ImageResizerJ Code Signing" `
        -CertStoreLocation "Cert:\CurrentUser\My" `
        -NotAfter (Get-Date).AddYears(10) `
        -TextExtension @("2.5.29.37={text}1.3.6.1.5.5.7.3.3", "2.5.29.19={text}")

    try {
        $secPass = ConvertTo-SecureString -String $CertPass -Force -AsPlainText
        Export-PfxCertificate -Cert $cert -FilePath $PfxPath -Password $secPass | Out-Null
    } finally {
        Remove-Item "Cert:\CurrentUser\My\$($cert.Thumbprint)" -ErrorAction SilentlyContinue
    }
}

$PdfiumCacheDir = Join-Path $TargetDir "pdfium\win-x64"
$PdfiumDll = if ($env:IMAGERESIZEJ_PDFIUM_DLL) {
    $env:IMAGERESIZEJ_PDFIUM_DLL
} else {
    Join-Path $PdfiumCacheDir "pdfium.dll"
}

if (-not (Test-Path $PdfiumDll)) {
    if ($env:IMAGERESIZEJ_PDFIUM_DLL) {
        throw "PDFium DLL not found at IMAGERESIZEJ_PDFIUM_DLL: $PdfiumDll"
    }
    $PdfiumTag = if ($env:IMAGERESIZEJ_PDFIUM_TAG) { $env:IMAGERESIZEJ_PDFIUM_TAG } else { "chromium/8193" }
    $PdfiumUrl = "https://github.com/bblanchon/pdfium-binaries/releases/download/$PdfiumTag/pdfium-win-x64.tgz"
    Write-Host "Downloading pdfium-win-x64.tgz ($PdfiumTag)..." -ForegroundColor Cyan
    New-Item -ItemType Directory -Force $PdfiumCacheDir | Out-Null
    $tmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("imageresizej_pdfium_" + [guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force $tmpDir | Out-Null
    try {
        $archive = Join-Path $tmpDir "pdfium-win-x64.tgz"
        & curl.exe -fsSL -o $archive $PdfiumUrl
        if ($LASTEXITCODE -ne 0) { throw "Failed to download $PdfiumUrl" }
        & tar.exe -xzf $archive -C $tmpDir
        if ($LASTEXITCODE -ne 0) { throw "Failed to extract $archive" }
        $found = Get-ChildItem -Path $tmpDir -Filter "pdfium.dll" -Recurse | Select-Object -First 1
        if (-not $found) { throw "pdfium.dll not found inside archive" }
        Copy-Item $found.FullName $PdfiumDll -Force
    } finally {
        Remove-Item $tmpDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

New-Item -ItemType Directory -Force $StageDir | Out-Null
Copy-Item "$ReleaseDir\imageresizej.exe" $StageDir -Force
Copy-Item "$ReleaseDir\resizer-worker.exe" $StageDir -Force
Copy-Item "$ReleaseDir\resizer_win_shell.dll" $StageDir -Force
Copy-Item $PdfiumDll "$StageDir\pdfium.dll" -Force
Copy-Item $PdfIconPath "$StageDir\icon-pdf.ico" -Force
Copy-Item $PdfMenuIconPath "$StageDir\icon-pdf-menu.ico" -Force

$pfxCert = New-Object System.Security.Cryptography.X509Certificates.X509Certificate2($PfxPath, $CertPass)
try {
    [System.IO.File]::WriteAllBytes(
        "$StageDir\ImageResizerJ.cer",
        $pfxCert.Export([System.Security.Cryptography.X509Certificates.X509ContentType]::Cert)
    )
} finally {
    $pfxCert.Dispose()
}

Write-Host "Packing ImageResizerJ.msix..." -ForegroundColor Cyan
Remove-Item $SparseStageDir -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $SparseStageAssets | Out-Null
try {
    Copy-Item "$SparseDir\AppxManifest.xml" "$SparseStageDir\AppxManifest.xml" -Force
    Save-IconPng $IconPath "$SparseStageAssets\StoreLogo.png" 50
    Save-IconPng $IconPath "$SparseStageAssets\Square44x44Logo.png" 44
    Save-IconPng $IconPath "$SparseStageAssets\Square150x150Logo.png" 150

    & $MakeAppx pack /o /d $SparseStageDir /nv /p $MsixPath
    if ($LASTEXITCODE -ne 0) { throw "makeappx.exe failed" }
} finally {
    Remove-Item $SparseStageDir -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host "Signing ImageResizerJ.msix..." -ForegroundColor Cyan
& $SignTool sign /fd SHA256 /f $PfxPath /p $CertPass $MsixPath
if ($LASTEXITCODE -ne 0) { throw "signtool.exe failed" }

Write-Host "`nDone! All files are ready in: $StageDir" -ForegroundColor Green