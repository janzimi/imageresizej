use std::cmp::Ordering;
use std::fs;
use std::io::Write;
use std::path::Path;

use lopdf::{Dictionary, Document, Object, Stream};

use crate::config::{AppConfig, ResolvedLanguage};
use crate::{
    encode_jpeg_rgb, flatten_to_rgb_white, open_any_image, pdf, resize_to_target, to_fs_path,
};

const A4_SHORT_SIDE_PT: f64 = 595.28;
const MAX_PDF_PAGE_PT: f64 = 14_400.0;
const ORIGINALS_JPEG_QUALITY: u8 = 95;

#[derive(Debug, Clone)]
pub struct PreparedPage {
    pub width: u32,
    pub height: u32,
    pub jpeg_bytes: Vec<u8>,
}

fn tr(lang: ResolvedLanguage, ru: &'static str, en: &'static str) -> &'static str {
    match lang {
        ResolvedLanguage::Ru => ru,
        ResolvedLanguage::En => en,
    }
}

pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ca = a.chars().peekable();
    let mut cb = b.chars().peekable();

    while let (Some(&xa), Some(&xb)) = (ca.peek(), cb.peek()) {
        if xa.is_ascii_digit() && xb.is_ascii_digit() {
            let mut da = String::new();
            while let Some(&c) = ca.peek() {
                if c.is_ascii_digit() {
                    da.push(c);
                    ca.next();
                } else {
                    break;
                }
            }

            let mut db = String::new();
            while let Some(&c) = cb.peek() {
                if c.is_ascii_digit() {
                    db.push(c);
                    cb.next();
                } else {
                    break;
                }
            }

            let sa = da.trim_start_matches('0');
            let sb = db.trim_start_matches('0');
            let ord = sa.len().cmp(&sb.len()).then_with(|| sa.cmp(sb));
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            ca.next();
            cb.next();
            let ord = xa.to_lowercase().cmp(xb.to_lowercase());
            if ord != Ordering::Equal {
                return ord;
            }
        }
    }

    ca.next()
        .is_some()
        .cmp(&cb.next().is_some())
        .then_with(|| a.cmp(b))
}

pub fn compare_paths_naturally(a: &Path, b: &Path) -> Ordering {
    let name_a = a
        .file_name()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    let name_b = b
        .file_name()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();

    natural_cmp(&name_a, &name_b).then_with(|| {
        natural_cmp(&a.to_string_lossy(), &b.to_string_lossy())
    })
}

pub fn compute_page_size_pt(width: u32, height: u32) -> (f64, f64) {
    let w = width.max(1) as f64;
    let h = height.max(1) as f64;

    let (mut page_w, mut page_h) = if w <= h {
        (A4_SHORT_SIDE_PT, A4_SHORT_SIDE_PT * (h / w))
    } else {
        (A4_SHORT_SIDE_PT * (w / h), A4_SHORT_SIDE_PT)
    };

    let max_dim = page_w.max(page_h);
    if max_dim > MAX_PDF_PAGE_PT {
        let scale = MAX_PDF_PAGE_PT / max_dim;
        page_w *= scale;
        page_h *= scale;
    }

    (page_w.max(1.0), page_h.max(1.0))
}

pub fn prepare_image_page(
    file_path: &Path,
    config: &AppConfig,
    lang: ResolvedLanguage,
) -> Result<(PreparedPage, u64), String> {
    let fs_path = to_fs_path(file_path);
    if !fs_path.is_file() {
        return Err(tr(lang, "Файл не найден", "File not found").to_string());
    }
    if pdf::is_pdf_path(file_path) {
        return Err(tr(
            lang,
            "Файл является PDF, а не изображением",
            "File is a PDF, not an image",
        )
        .to_string());
    }

    let original_bytes = fs::metadata(&fs_path)
        .map(|m| m.len())
        .map_err(|e| e.to_string())?;

    let img = open_any_image(file_path, lang).map_err(|e| e.to_string())?;
    if img.width() == 0 || img.height() == 0 {
        return Err(tr(
            lang,
            "Изображение имеет нулевой размер",
            "Image has zero dimensions",
        )
        .to_string());
    }

    let (prepared, quality) = if config.images_to_pdf_use_originals {
        (img, ORIGINALS_JPEG_QUALITY)
    } else {
        let resized = resize_to_target(
            img,
            config.target_width,
            config.resize_mode,
            config.no_upscale,
        );
        (resized, config.quality.clamp(1, 100))
    };
    let rgb = flatten_to_rgb_white(&prepared);

    let mut jpeg_bytes = Vec::new();
    encode_jpeg_rgb(&rgb, &mut jpeg_bytes, quality).map_err(|e| e.to_string())?;

    Ok((
        PreparedPage {
            width: rgb.width(),
            height: rgb.height(),
            jpeg_bytes,
        },
        original_bytes,
    ))
}

pub fn write_pdf<W: Write>(
    pages: Vec<PreparedPage>,
    writer: &mut W,
    lang: ResolvedLanguage,
) -> Result<(), String> {
    if pages.is_empty() {
        return Err(tr(
            lang,
            "Нет изображений для создания PDF",
            "No images available to build PDF",
        )
        .to_string());
    }

    let page_count = pages.len();
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let mut page_refs = Vec::with_capacity(page_count);

    for page in pages {
        let mut img_dict = Dictionary::new();
        img_dict.set("Type", Object::Name(b"XObject".to_vec()));
        img_dict.set("Subtype", Object::Name(b"Image".to_vec()));
        img_dict.set("Width", Object::Integer(page.width as i64));
        img_dict.set("Height", Object::Integer(page.height as i64));
        img_dict.set("ColorSpace", Object::Name(b"DeviceRGB".to_vec()));
        img_dict.set("BitsPerComponent", Object::Integer(8));
        img_dict.set("Filter", Object::Name(b"DCTDecode".to_vec()));
        img_dict.set("Length", Object::Integer(page.jpeg_bytes.len() as i64));

        let mut img_stream = Stream::new(img_dict, page.jpeg_bytes);
        img_stream.allows_compression = false;
        let img_id = doc.add_object(Object::Stream(img_stream));

        let (raw_w, raw_h) = compute_page_size_pt(page.width, page.height);
        let page_w = (raw_w * 100.0).round() / 100.0;
        let page_h = (raw_h * 100.0).round() / 100.0;
        let content_bytes = format!("q {page_w:.2} 0 0 {page_h:.2} 0 0 cm /Im0 Do Q").into_bytes();
        let content_id = doc.add_object(Object::Stream(Stream::new(
            Dictionary::new(),
            content_bytes,
        )));

        let mut xobjects = Dictionary::new();
        xobjects.set("Im0", Object::Reference(img_id));

        let mut resources = Dictionary::new();
        resources.set("XObject", Object::Dictionary(xobjects));

        let mut page_dict = Dictionary::new();
        page_dict.set("Type", Object::Name(b"Page".to_vec()));
        page_dict.set("Parent", Object::Reference(pages_id));
        page_dict.set(
            "MediaBox",
            Object::Array(vec![
                0.into(),
                0.into(),
                Object::Real(page_w as f32),
                Object::Real(page_h as f32),
            ]),
        );
        page_dict.set("Resources", Object::Dictionary(resources));
        page_dict.set("Contents", Object::Reference(content_id));

        let page_id = doc.add_object(Object::Dictionary(page_dict));
        page_refs.push(Object::Reference(page_id));
    }

    let mut pages_dict = Dictionary::new();
    pages_dict.set("Type", Object::Name(b"Pages".to_vec()));
    pages_dict.set("Kids", Object::Array(page_refs));
    pages_dict.set("Count", Object::Integer(page_count as i64));
    doc.objects.insert(pages_id, Object::Dictionary(pages_dict));

    let mut catalog = Dictionary::new();
    catalog.set("Type", Object::Name(b"Catalog".to_vec()));
    catalog.set("Pages", Object::Reference(pages_id));
    let catalog_id = doc.add_object(Object::Dictionary(catalog));
    doc.trailer.set("Root", Object::Reference(catalog_id));

    doc.compress();

    doc.save_to(writer).map_err(|e| {
        let prefix = tr(lang, "Не удалось сохранить PDF", "Failed to save PDF");
        format!("{prefix}: {e}")
    })?;
    writer.flush().map_err(|e| {
        let prefix = tr(lang, "Не удалось сохранить PDF", "Failed to save PDF");
        format!("{prefix}: {e}")
    })?;

    Ok(())
}

pub fn build_pdf_bytes(
    pages: Vec<PreparedPage>,
    lang: ResolvedLanguage,
) -> Result<Vec<u8>, String> {
    let mut out_bytes = Vec::new();
    write_pdf(pages, &mut out_bytes, lang)?;
    Ok(out_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    use image::{Rgb, RgbImage, Rgba, RgbaImage};

    use crate::config::ResizeMode;

    static MERGE_TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = MERGE_TEST_COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "imageresizej_merge_test_{}_{}_{}",
                label,
                std::process::id(),
                seq
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn natural_cmp_sorts_numbers_and_cyrillic_naturally() {
        let mut names = vec![
            "scan_10.jpg",
            "scan_2.jpg",
            "scan_1.jpg",
            "Scan_20.jpg",
            "скан 12.png",
            "скан 3.png",
        ];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            vec![
                "scan_1.jpg",
                "scan_2.jpg",
                "scan_10.jpg",
                "Scan_20.jpg",
                "скан 3.png",
                "скан 12.png",
            ]
        );
    }

    #[test]
    fn compute_page_size_pt_normalizes_portrait_landscape_and_caps_extremes() {
        let (pw, ph) = compute_page_size_pt(600, 800);
        assert!((pw - A4_SHORT_SIDE_PT).abs() < 1e-3);
        assert!((ph - A4_SHORT_SIDE_PT * (800.0 / 600.0)).abs() < 1e-3);

        let (lw, lh) = compute_page_size_pt(1600, 800);
        assert!((lh - A4_SHORT_SIDE_PT).abs() < 1e-3);
        assert!((lw - A4_SHORT_SIDE_PT * 2.0).abs() < 1e-3);

        let (ew, eh) = compute_page_size_pt(100, 10_000);
        assert!((eh - MAX_PDF_PAGE_PT).abs() < 1e-2);
        assert!((ew - 144.0).abs() < 1e-2);
    }

    #[test]
    fn build_pdf_bytes_creates_valid_multipage_pdf_with_dct_images() {
        let img1 = RgbImage::from_pixel(300, 400, Rgb([220, 40, 40]));
        let img2 = RgbImage::from_pixel(400, 200, Rgb([40, 140, 220]));

        let mut jpg1 = Vec::new();
        let mut jpg2 = Vec::new();
        encode_jpeg_rgb(&img1, &mut jpg1, 85).unwrap();
        encode_jpeg_rgb(&img2, &mut jpg2, 85).unwrap();

        let pages = vec![
            PreparedPage {
                width: 300,
                height: 400,
                jpeg_bytes: jpg1,
            },
            PreparedPage {
                width: 400,
                height: 200,
                jpeg_bytes: jpg2,
            },
        ];

        let pdf_bytes = build_pdf_bytes(pages, ResolvedLanguage::En).unwrap();
        let doc = Document::load_mem(&pdf_bytes).unwrap();
        assert_eq!(doc.get_pages().len(), 2);

        let first_page_id = *doc.get_pages().values().next().unwrap();
        let first_dict = doc.get_object(first_page_id).unwrap().as_dict().unwrap();
        let media_box = first_dict.get(b"MediaBox").unwrap().as_array().unwrap();
        assert!((media_box[2].as_float().unwrap() - 595.28).abs() < 1e-3);
        assert!((media_box[3].as_float().unwrap() - 793.71).abs() < 1e-3);
        let first_content_bytes = doc.get_page_content(first_page_id);
        let first_content = String::from_utf8_lossy(&first_content_bytes);
        assert!(first_content.contains("595.28 0 0 793.71"));

        let image_streams = doc
            .objects
            .values()
            .filter_map(|o| o.as_stream().ok())
            .filter(|s| {
                s.dict
                    .get(b"Subtype")
                    .ok()
                    .and_then(|v| v.as_name().ok())
                    == Some(b"Image")
            })
            .collect::<Vec<_>>();
        assert_eq!(image_streams.len(), 2);
        for s in image_streams {
            assert_eq!(
                s.dict.get(b"Filter").unwrap().as_name().unwrap(),
                b"DCTDecode"
            );
        }
    }

    #[test]
    fn prepare_image_page_resizes_flattens_alpha_and_rejects_pdf() {
        let dir = TempDir::new("prepare");
        let png = dir.path.join("alpha.png");
        let pdf_file = dir.path.join("doc.pdf");

        let mut rgba = RgbaImage::new(400, 800);
        for px in rgba.pixels_mut() {
            *px = Rgba([0, 0, 0, 0]);
        }
        rgba.save(&png).unwrap();
        fs::write(&pdf_file, b"%PDF-1.5").unwrap();

        let cfg = AppConfig {
            target_width: 400,
            resize_mode: ResizeMode::MaxSide,
            no_upscale: true,
            quality: 90,
            ..AppConfig::default()
        };

        let (page, orig_bytes) = prepare_image_page(&png, &cfg, ResolvedLanguage::En).unwrap();
        assert_eq!((page.width, page.height), (200, 400));
        assert!(orig_bytes > 0);
        assert!(!page.jpeg_bytes.is_empty());

        let decoded = image::load_from_memory(&page.jpeg_bytes).unwrap().to_rgb8();
        let px = decoded.get_pixel(10, 10).0;
        assert!(px[0] >= 245 && px[1] >= 245 && px[2] >= 245);

        let err = prepare_image_page(&pdf_file, &cfg, ResolvedLanguage::En).unwrap_err();
        assert!(err.contains("not an image"));
    }

    #[test]
    fn prepare_image_page_preserves_original_dimensions_when_enabled() {
        let dir = TempDir::new("originals");
        let png = dir.path.join("photo.png");
        let img = RgbImage::from_pixel(400, 800, Rgb([60, 120, 180]));
        img.save(&png).unwrap();

        let cfg = AppConfig {
            target_width: 200,
            resize_mode: ResizeMode::Width,
            no_upscale: true,
            quality: 60,
            images_to_pdf_use_originals: true,
            ..AppConfig::default()
        };

        let (page, orig_bytes) = prepare_image_page(&png, &cfg, ResolvedLanguage::En).unwrap();
        assert_eq!((page.width, page.height), (400, 800));
        assert!(orig_bytes > 0);
        assert!(!page.jpeg_bytes.is_empty());
    }
}