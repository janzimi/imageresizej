# ImageResizerJ

[Русский](README.md) | **English**

A fast native **Rust** desktop utility for batch image resizing and conversion, PDF-to-image export, PDF compression, and merging images into PDF directly from your file manager context menu.

![Version](https://img.shields.io/badge/version-0.5.0-orange)
![Platform](https://img.shields.io/badge/platform-Windows%2010%2F11%20%7C%20Linux-blue)
![License](https://img.shields.io/badge/license-MIT-green)

![ImageResizerJ Settings](assets/screenshot-en.png)

## Features

* **One-click batch image processing:**
  * **Input:** JPG (`jpg`, `jpeg`, `jpe`, `jfif`), PNG, WebP, HEIC/HEIF (`heic`, `heif`, `hif`), AVIF, BMP, TIFF.
  * **Output:** JPG, PNG, WebP, AVIF.
  * SIMD-accelerated resizing (`fast_image_resize`) in **By width** and **By long side** modes, no-upscale protection, EXIF orientation fix, optimized Huffman tables for JPEG, adaptive JPEG quality when downscaling heavily compressed JPGs (unchanged JPGs are skipped if size is not reduced), and optional original deletion.
* **PDF to images (PDFium):**
  * Streaming parallel PDF page rendering with 2× supersampling respecting the active resize mode.
  * Automatic subfolder output for multi-page documents (`document/document_001.jpg`) or flat output alongside the PDF.
* **PDF to PDF compression (pure Rust):**
  * Re-encodes embedded raster images (scans and photos) to target DPI and JPEG quality while preserving selectable text, fonts, vector graphics, and links.
  * Safely skips 1-bit monochrome streams, masked images, and already optimal PDFs (files are left untouched if size cannot be reduced).
  * Saves a copy alongside (`document_144_75.pdf`) or replaces the original file.
* **Images to PDF merging (pure Rust):**
  * Combines selected images into a single PDF with natural filename sorting (including Cyrillic and numbers), EXIF auto-rotation, and A4 short-side page scaling with zero white margins.
  * Supports current size/quality settings or **Build from originals** mode without resizing; source images are never deleted.
* **Native OS integration:**
  * **Windows 10 / 11:** Explorer context menu with live labels reflecting your active settings (`Compress to JPG · 1024px · 90%`, `Compress to JPG · ≤1024px · 90%`, `PDF → JPG · 1024px · 90%`, `Compress PDF · 144 DPI · 75%`, `Merge to PDF · 1024px · 90%`); cascading **ImageResizerJ** submenus for images and PDFs on Windows 11 (disabling "Merge to PDF" collapses the image menu into a one-click action), and top-level entries on Windows 10. WebView2 settings UI and compact toast notifications showing bidirectional size delta (`10.0 MB → 2.0 MB (-80%)`) and unchanged file count.
  * **Linux (KDE Plasma 6 / Dolphin):** top-level service menus — **Compress with ImageResizerJ** and **Merge to PDF (ImageResizerJ)** (toggleable in settings) for images, plus **PDF to Images (ImageResizerJ)** and **Compress PDF (ImageResizerJ)** for PDFs; WebKitGTK 4.1 UI (X11/Wayland) and native D-Bus notifications.
* **Lightweight footprint:** native binaries with no heavy runtime; instant language (RU / EN), theme (light / dark), and an **About** dialog (`ⓘ`) with update checking right in the titlebar.

---

## Installation

Prebuilt installers and packages are available on the [Releases](https://github.com/janzimi/imageresizej/releases/latest) page (mirror on [GitVerse](https://gitverse.ru/1oblivka/imageresizej/releases)).

### Windows 10 / Windows 11 (x64)

1. Download `ImageResizerJ_Setup_0.5.0.exe` from the latest release.
2. Run the installer — it installs the app along with `pdfium.dll`, registers the Explorer context menu, and adds a Start Menu shortcut for settings.

### ALT Linux (Education 11.2 / Workstation K, x86_64, KDE Plasma 6)

Download the `.rpm` package and install via `apt-get` (`libheif` and `webkit2gtk` dependencies are resolved automatically):

```bash
su -
apt-get install -y /path/to/imageresizej-0.5.0-alt1.x86_64.rpm
```

### Debian 13 (Trixie) / Ubuntu 24.04+ (x64, KDE Plasma)

Download the `.deb` package and install via `apt` (`libheif`, HEIC/AVIF plugins, and `webkit2gtk` are installed automatically):

```bash
sudo apt install ./imageresizej_0.5.0_amd64.deb
```

### Generic Linux Tarball (x86_64, KDE Plasma)

For distributions with compatible system libraries (`glibc`, `libheif`, `webkit2gtk-4.1`):

```bash
tar -xf imageresizej-0.5.0-linux-x86_64.tar.xz
cd imageresizej-0.5.0-linux-x86_64
./install.sh        # per-user install (~/.local)
# or sudo ./install.sh for system-wide install (/usr/local)
```

To uninstall, run `./uninstall.sh` from the same directory.

**After installing on Linux:**
* Dolphin shows top-level context actions: **Compress with ImageResizerJ** and **Merge to PDF (ImageResizerJ)** on images, plus **PDF to Images (ImageResizerJ)** and **Compress PDF (ImageResizerJ)** on PDF files.
* Open settings from the application launcher → **Graphics → ImageResizerJ**.

---

## Settings

A configuration file with the following defaults is created on first launch:

| Setting | Default |
| --- | --- |
| Output format | JPG |
| Image compression quality | 90% |
| Resize mode | By width (`width`) |
| Target size | 1024 px |
| Don't upscale smaller | Enabled |
| Delete originals (images) | Enabled |
| Multi-page PDF into folder | Enabled |
| Delete original PDFs (after export) | Disabled |
| PDF compression image resolution | 144 DPI |
| PDF compression image quality | 75% |
| Replace original PDF on compression | Disabled (`*_144_75.pdf`) |
| Show "Merge to PDF" in menu | Enabled |
| Build PDF from originals | Disabled |
| Completion notifications | Enabled |
| Interface language | Auto (RU / EN from OS) |
| Theme | Auto (system) |

**Configuration file location:**
* **Windows:** `%APPDATA%\ImageResizerJ\config\config.json`
* **Linux:** `~/.config/imageresizerj/config.json`

---

## Project Structure

* `crates/resizer-core` — batch image processing (`image`, `fast_image_resize`, `jpeg-encoder`, `libheif-rs`, `webp`), PDF-to-image export (`pdfium-render`), PDF-to-PDF compression and images-to-PDF merging (`lopdf` + `rayon`), and configuration.
* `crates/resizer-worker` — background batch processor (`--from-file`, `--compress-pdf`, `--images-to-pdf`) and notification dispatcher.
* `crates/resizer-ui` — frameless settings window with About dialog and update checker (`ureq`), plus Windows toast notification (`wry` / `tao`).
* `crates/resizer-win-shell` — Explorer COM extension (`IExplorerCommand` / `IEnumExplorerCommand`, 5 CLSIDs) for Windows 10/11 context menus.
* `packaging/windows` — Sparse MSIX manifest, signing/staging script (`build_msix.ps1`), and Inno Setup 6 installer (`installer.iss`).
* `packaging/linux` — ALT Linux `.spec`, KDE/Dolphin `.desktop` files, `libpdfium.so` fetcher, and `.rpm`, `.deb`, `.tar.xz` build scripts.

---

## Building from Source

Packaging scripts automatically download and cache `pdfium.dll` / `libpdfium.so` (`chromium/8193`).

### Windows 10 / 11

**Requirements:** Rust (MSVC toolchain), Visual Studio Build Tools (C++ and Windows SDK), `vcpkg`, Inno Setup 6.

```powershell
# Install static libheif with HEIC and AVIF decoders
vcpkg install "libheif[libde265,dav1d]:x64-windows-static-md" --recurse

# Build all workspace crates
cargo build --release --workspace

# Build Sparse MSIX and installer
powershell -ExecutionPolicy Bypass -File .\packaging\windows\build_msix.ps1
& "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe" .\packaging\windows\installer.iss
```

### Debian 13 / Ubuntu 24.04+ (x64)

**Requirements:** Rust, `build-essential`, `curl`, `pkg-config`, `dpkg-dev`, `xz-utils`, `libgtk-3-dev`, `libwebkit2gtk-4.1-dev`, `libheif-dev`.

```bash
# Build .deb package and .tar.xz archive into dist/
./packaging/linux/build_deb.sh
./packaging/linux/build_tarball.sh
```

### ALT Linux (x86_64)

**Requirements:** Rust, `gcc`, `curl`, `pkg-config`, `rpm-build`, development packages for `libheif`, `gtk+3`, and `webkit2gtk4.1`.

```bash
# Build binaries and RPM package into dist/
./packaging/linux/build_rpm.sh
```

---

## License

Released under the [MIT](LICENSE) license.