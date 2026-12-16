%add_debuginfo_skiplist %_bindir/*
%add_debuginfo_skiplist %_libdir/imageresizej/*
%add_verify_elf_skiplist %_libdir/imageresizej/*
%add_findprov_skiplist %_libdir/imageresizej/*

Name:           imageresizej
Version:        0.5.0
Release:        alt1
Summary:        Fast batch image and PDF resizer and converter
License:        MIT
Group:          Graphics
ExclusiveArch:  x86_64

%{!?target_dir:%define target_dir %{proj_root}/target}
%{!?pdfium_so:%define pdfium_so %{target_dir}/pdfium/linux-x64/libpdfium.so}

%description
ImageResizerJ is a fast desktop utility for batch resizing and converting
images (JPG, PNG, WebP, AVIF, HEIC), exporting PDF pages, compressing PDF
documents, and merging images into PDF with KDE Dolphin context menu integration.

%install
install -Dm0755 "%{target_dir}/release/imageresizej" \
    "%buildroot%_bindir/imageresizej"
install -Dm0755 "%{target_dir}/release/resizer-worker" \
    "%buildroot%_bindir/resizer-worker"
install -Dm0644 "%{pdfium_so}" \
    "%buildroot%_libdir/imageresizej/libpdfium.so"
install -Dm0644 "%{proj_root}/assets/imageresizej.svg" \
    "%buildroot%_datadir/icons/hicolor/scalable/apps/imageresizej.svg"
install -Dm0644 "%{proj_root}/assets/imageresizej-pdf.svg" \
    "%buildroot%_datadir/icons/hicolor/scalable/apps/imageresizej-pdf.svg"
install -Dm0644 "%{proj_root}/packaging/linux/imageresizej.desktop" \
    "%buildroot%_datadir/applications/imageresizej.desktop"
install -Dm0644 "%{proj_root}/packaging/linux/imageresizej-servicemenu.desktop" \
    "%buildroot%_datadir/kio/servicemenus/imageresizej.desktop"
install -Dm0644 "%{proj_root}/packaging/linux/imageresizej-pdf-servicemenu.desktop" \
    "%buildroot%_datadir/kio/servicemenus/imageresizej-pdf.desktop"

%post
touch -c /usr/share/icons/hicolor >/dev/null 2>&1 || :
gtk-update-icon-cache -f -t /usr/share/icons/hicolor >/dev/null 2>&1 || :
update-desktop-database -q /usr/share/applications >/dev/null 2>&1 || :

%postun
touch -c /usr/share/icons/hicolor >/dev/null 2>&1 || :
gtk-update-icon-cache -f -t /usr/share/icons/hicolor >/dev/null 2>&1 || :
update-desktop-database -q /usr/share/applications >/dev/null 2>&1 || :

%files
%_bindir/imageresizej
%_bindir/resizer-worker
%dir %_libdir/imageresizej
%_libdir/imageresizej/libpdfium.so
%_datadir/icons/hicolor/scalable/apps/imageresizej.svg
%_datadir/icons/hicolor/scalable/apps/imageresizej-pdf.svg
%_datadir/applications/imageresizej.desktop
%_datadir/kio/servicemenus/imageresizej.desktop
%_datadir/kio/servicemenus/imageresizej-pdf.desktop

%changelog
* Wed Dec 16 2026 Vladimir Piskov <1oblivka@mail.ru> 0.5.0-alt1
- Add images-to-PDF merging with natural sorting, originals mode, and optional context menu toggle
- Add resize mode switcher (by width / by longest side)
- Accelerate resizing (fast_image_resize SIMD) and JPEG compression (optimized Huffman + adaptive JPG quality)
- Improve notifications with bidirectional size delta and separate unchanged counter
- Add About dialog with version info, repository links, and update checker

* Wed Dec 02 2026 Vladimir Piskov <1oblivka@mail.ru> 0.4.0-alt1
- Add PDF to images conversion via PDFium with streaming parallel pipeline
- Add PDF-to-PDF compression (lopdf + rayon) preserving selectable text and separate Dolphin menu action
- Move language (RUS/USA SVG flags) and theme (sun/moon) toggles into titlebar
- Improve error/warning reporting in notifications and harden shell/PDF edge cases

* Sun Nov 29 2026 Vladimir Piskov <1oblivka@mail.ru> 0.3.4-alt1
- Sync version with Windows 11 classic context menu fix

* Mon Nov 23 2026 Vladimir Piskov <1oblivka@mail.ru> 0.3.3-alt1
- Add .deb and .tar.xz Linux packaging scripts and CI workflow
- Add .jfif, .jpe, and .hif context menu associations on Windows

* Sun Nov 22 2026 Vladimir Piskov <1oblivka@mail.ru> 0.3.2-alt1
- Add dismissible first-run usage hint in settings
- Fix frameless window minimize/restore on Windows and refine titlebar layout

* Sun Nov 22 2026 Vladimir Piskov <1oblivka@mail.ru> 0.3.1-alt1
- Add RU/EN localization with automatic OS language detection

* Sat Nov 21 2026 Vladimir Piskov <1oblivka@mail.ru> 0.3.0-alt1
- Initial ALT Education 11.2 (KDE Plasma 6) package
