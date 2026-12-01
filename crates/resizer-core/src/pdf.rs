use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use image::{DynamicImage, RgbImage};
use pdfium_render::prelude::*;

use crate::config::ResolvedLanguage;
use crate::to_fs_path;

const SUPERSAMPLE_CAP: u32 = 4096;
const MAX_RENDER_DIM: u32 = 8192;

fn tr(lang: ResolvedLanguage, ru: &'static str, en: &'static str) -> &'static str {
    match lang {
        ResolvedLanguage::Ru => ru,
        ResolvedLanguage::En => en,
    }
}

pub fn is_pdf_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
}

pub fn compute_render_width(target_width: u32, page_w_pt: f32, page_h_pt: f32) -> u32 {
    let target_w = target_width.clamp(1, MAX_RENDER_DIM);
    let mut render_w = target_w
        .saturating_mul(2)
        .min(SUPERSAMPLE_CAP)
        .max(target_w);

    if page_w_pt > 0.0 && page_h_pt > 0.0 {
        let ratio = page_h_pt as f64 / page_w_pt as f64;
        let est_h = render_w as f64 * ratio;
        if est_h > MAX_RENDER_DIM as f64 {
            render_w = ((MAX_RENDER_DIM as f64) / ratio).floor().max(1.0) as u32;
        }
    }

    render_w.max(1)
}

pub fn format_page_filename(
    stem: &str,
    page_number: usize,
    total_pages: usize,
    ext: &str,
) -> String {
    let digits = total_pages.max(1).to_string().len().max(3);
    format!("{stem}_{page_number:0digits$}.{ext}")
}

pub fn pdfium_search_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();

    if let Some(env_path) = env::var_os("IMAGERESIZEJ_PDFIUM_PATH") {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            candidates.push(p);
        } else if p.is_dir() {
            candidates.push(Pdfium::pdfium_platform_library_name_at_path(&p));
        }
    }

    if let Ok(exe) = env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        candidates.push(Pdfium::pdfium_platform_library_name_at_path(exe_dir));

        #[cfg(target_os = "linux")]
        if let Some(prefix) = exe_dir.parent() {
            candidates.push(Pdfium::pdfium_platform_library_name_at_path(
                &prefix.join("lib64").join("imageresizej"),
            ));
            candidates.push(Pdfium::pdfium_platform_library_name_at_path(
                &prefix.join("lib").join("imageresizej"),
            ));
        }
    }

    #[cfg(target_os = "linux")]
    {
        candidates.push(Pdfium::pdfium_platform_library_name_at_path(
            "/usr/lib64/imageresizej",
        ));
        candidates.push(Pdfium::pdfium_platform_library_name_at_path(
            "/usr/lib/imageresizej",
        ));
    }

    candidates
}

pub fn load_pdfium(lang: ResolvedLanguage) -> Result<Pdfium, String> {
    for candidate in pdfium_search_candidates() {
        if candidate.is_file()
            && let Ok(bindings) = Pdfium::bind_to_library(&candidate)
        {
            return Ok(Pdfium::new(bindings));
        }
    }

    if let Ok(bindings) = Pdfium::bind_to_system_library() {
        return Ok(Pdfium::new(bindings));
    }

    Err(tr(
        lang,
        "Библиотека PDFium не найдена (pdfium.dll / libpdfium.so)",
        "PDFium library not found (pdfium.dll / libpdfium.so)",
    )
    .to_string())
}

pub fn bitmap_to_rgb_image(
    width: usize,
    height: usize,
    format: PdfBitmapFormat,
    raw: &[u8],
) -> Result<RgbImage, String> {
    if width == 0 || height == 0 {
        return Err("PDF page rendered to zero dimensions".to_string());
    }

    let bpp = match format {
        PdfBitmapFormat::BGRA | PdfBitmapFormat::BGRx => 4usize,
        PdfBitmapFormat::BGR => 3usize,
        PdfBitmapFormat::Gray => 1usize,
        _ => return Err(format!("Unsupported PDFium bitmap format: {format:?}")),
    };

    let row_bytes = width
        .checked_mul(bpp)
        .ok_or_else(|| "PDF bitmap row size overflow".to_string())?;
    if !raw.len().is_multiple_of(height) {
        return Err("Invalid PDF bitmap buffer size".to_string());
    }
    let stride = raw.len() / height;
    if stride < row_bytes {
        return Err("PDF bitmap stride is smaller than row width".to_string());
    }

    let rgb_len = width
        .checked_mul(height)
        .and_then(|px| px.checked_mul(3))
        .ok_or_else(|| "RGB buffer size overflow".to_string())?;
    let mut out = Vec::with_capacity(rgb_len);

    for y in 0..height {
        let row = &raw[y * stride..y * stride + row_bytes];
        match format {
            PdfBitmapFormat::BGRA | PdfBitmapFormat::BGRx => {
                for px in row.chunks_exact(4) {
                    out.push(px[2]);
                    out.push(px[1]);
                    out.push(px[0]);
                }
            }
            PdfBitmapFormat::BGR => {
                for px in row.chunks_exact(3) {
                    out.push(px[2]);
                    out.push(px[1]);
                    out.push(px[0]);
                }
            }
            PdfBitmapFormat::Gray => {
                for &g in row {
                    out.push(g);
                    out.push(g);
                    out.push(g);
                }
            }
            _ => unreachable!(),
        }
    }

    RgbImage::from_raw(width as u32, height as u32, out)
        .ok_or_else(|| "Failed to build RGB image from PDF bitmap".to_string())
}

pub fn render_pdf_pages<F>(
    pdfium: &Pdfium,
    file_path: &Path,
    target_width: u32,
    lang: ResolvedLanguage,
    mut on_page: F,
) -> Result<usize, String>
where
    F: FnMut(usize, usize, DynamicImage) -> Result<(), String>,
{
    let bytes = fs::read(to_fs_path(file_path)).map_err(|e| {
        let prefix = tr(lang, "Не удалось прочитать PDF", "Failed to read PDF");
        format!("{prefix}: {e}")
    })?;

    let document = pdfium
        .load_pdf_from_byte_slice(&bytes, None)
        .map_err(|e| {
            let prefix = tr(lang, "Не удалось открыть PDF", "Failed to open PDF");
            format!("{prefix}: {e}")
        })?;

    let total_pages = document.pages().len() as usize;
    if total_pages == 0 {
        return Err(tr(lang, "PDF не содержит страниц", "PDF contains no pages").to_string());
    }

    for (idx, page) in document.pages().iter().enumerate() {
        let render_w = compute_render_width(target_width, page.width().value, page.height().value);
        let config = PdfRenderConfig::new()
            .set_target_width(render_w as Pixels)
            .set_clear_color(PdfColor::WHITE);

        let bitmap = page.render_with_config(&config).map_err(|e| {
            let prefix = tr(
                lang,
                "Ошибка рендеринга страницы PDF",
                "Failed to render PDF page",
            );
            format!("{prefix} {}: {e}", idx + 1)
        })?;

        let width = usize::try_from(bitmap.width())
            .map_err(|_| "Invalid PDF bitmap width".to_string())?;
        let height = usize::try_from(bitmap.height())
            .map_err(|_| "Invalid PDF bitmap height".to_string())?;
        let format = bitmap
            .format()
            .map_err(|e| format!("Failed to read PDF bitmap format: {e}"))?;
        let raw = bitmap.as_raw_bytes();
        let rgb = bitmap_to_rgb_image(width, height, format, &raw)?;

        on_page(idx + 1, total_pages, DynamicImage::ImageRgb8(rgb))?;
    }

    Ok(total_pages)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_pdf_path_matches_case_insensitively() {
        assert!(is_pdf_path(Path::new("doc.pdf")));
        assert!(is_pdf_path(Path::new("C:\\scan\\BOOK.PDF")));
        assert!(!is_pdf_path(Path::new("photo.jpg")));
        assert!(!is_pdf_path(Path::new("pdf")));
    }

    #[test]
    fn compute_render_width_supersamples_and_caps() {
        assert_eq!(compute_render_width(1024, 595.0, 842.0), 2048);
        assert_eq!(compute_render_width(2500, 595.0, 842.0), 4096);
        assert_eq!(compute_render_width(5000, 842.0, 595.0), 5000);
        assert_eq!(compute_render_width(1024, 100.0, 1000.0), 819);
    }

    #[test]
    fn format_page_filename_pads_digits() {
        assert_eq!(
            format_page_filename("lesson", 1, 5, "jpg"),
            "lesson_001.jpg"
        );
        assert_eq!(
            format_page_filename("lesson", 42, 120, "webp"),
            "lesson_042.webp"
        );
        assert_eq!(
            format_page_filename("book", 7, 1200, "png"),
            "book_0007.png"
        );
    }

    #[test]
    fn bitmap_to_rgb_image_converts_bgra_bgr_and_gray() {
        let bgra = [30u8, 20, 10, 255, 60, 50, 40, 255];
        let img = bitmap_to_rgb_image(2, 1, PdfBitmapFormat::BGRA, &bgra).unwrap();
        assert_eq!(img.get_pixel(0, 0).0, [10, 20, 30]);
        assert_eq!(img.get_pixel(1, 0).0, [40, 50, 60]);

        let bgr_padded = [30u8, 20, 10, 0, 60, 50, 40, 0];
        let img2 = bitmap_to_rgb_image(1, 2, PdfBitmapFormat::BGR, &bgr_padded).unwrap();
        assert_eq!(img2.get_pixel(0, 0).0, [10, 20, 30]);
        assert_eq!(img2.get_pixel(0, 1).0, [40, 50, 60]);

        let gray = [128u8, 200];
        let img3 = bitmap_to_rgb_image(2, 1, PdfBitmapFormat::Gray, &gray).unwrap();
        assert_eq!(img3.get_pixel(0, 0).0, [128, 128, 128]);
        assert_eq!(img3.get_pixel(1, 0).0, [200, 200, 200]);
    }
}