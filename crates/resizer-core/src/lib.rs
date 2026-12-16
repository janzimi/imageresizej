pub mod config;
pub mod pdf;
pub mod pdf_compress;
pub mod pdf_merge;

use std::borrow::Cow;
use std::collections::HashSet;
use std::error::Error;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{PixelType, Resizer};
use image::codecs::avif::AvifEncoder;
use image::codecs::png::PngEncoder;
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{DynamicImage, GrayImage, ImageDecoder, ImageReader, Rgb, RgbImage, RgbaImage};
use libheif_rs::{ColorSpace, HeifContext, LibHeif, RgbChroma};
use pdfium_render::prelude::Pdfium;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

pub use config::{
    AppConfig, LanguageMode, OutputFormat, ResizeMode, ResolvedLanguage, ThemeMode,
    detect_system_language,
};

const WEBP_MAX_DIMENSION: u32 = 16_383;
const AVIF_ENCODE_SPEED: u8 = 6;

static TEMP_FILE_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchMode {
    #[default]
    Convert,
    PdfCompress,
    ImagesToPdf,
}

#[derive(Debug, Clone)]
pub struct BatchSummary {
    pub total: usize,
    pub succeeded: usize,
    pub skipped: usize,
    pub failed: usize,
    pub warnings: usize,
    pub bytes_before: u64,
    pub bytes_after: u64,
    pub elapsed: Duration,
    pub errors: Vec<String>,
    pub log_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToastPayload {
    pub succeeded: usize,
    #[serde(default)]
    pub skipped: usize,
    pub failed: usize,
    #[serde(default)]
    pub warnings: usize,
    pub elapsed_ms: u64,
    pub format: OutputFormat,
    #[serde(default)]
    pub mode: BatchMode,
    #[serde(default)]
    pub bytes_before: u64,
    #[serde(default)]
    pub bytes_after: u64,
    pub theme: ThemeMode,
    #[serde(default = "detect_system_language")]
    pub language: ResolvedLanguage,
    pub log_path: Option<String>,
}

fn tr(lang: ResolvedLanguage, ru: &'static str, en: &'static str) -> &'static str {
    match lang {
        ResolvedLanguage::Ru => ru,
        ResolvedLanguage::En => en,
    }
}

#[cfg(windows)]
pub(crate) fn to_fs_path(path: &Path) -> Cow<'_, Path> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::Component;

    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if abs.components().any(|c| matches!(c, Component::ParentDir)) {
        return Cow::Borrowed(path);
    }

    let wide: Vec<u16> = abs.as_os_str().encode_wide().collect();
    if wide.len() < 200 {
        return Cow::Borrowed(path);
    }

    let backslash = b'\\' as u16;
    let qmark = b'?' as u16;
    let dot = b'.' as u16;
    let colon = b':' as u16;

    if wide.len() >= 4
        && wide[0] == backslash
        && wide[1] == backslash
        && (wide[2] == qmark || wide[2] == dot)
        && wide[3] == backslash
    {
        return Cow::Owned(abs);
    }

    if wide.len() >= 2 && wide[0] == backslash && wide[1] == backslash {
        let mut pref: Vec<u16> = r"\\?\UNC\".encode_utf16().collect();
        pref.extend_from_slice(&wide[2..]);
        return Cow::Owned(PathBuf::from(OsString::from_wide(&pref)));
    }

    if wide.len() >= 2 && wide[1] == colon {
        let mut pref: Vec<u16> = r"\\?\".encode_utf16().collect();
        pref.extend_from_slice(&wide);
        return Cow::Owned(PathBuf::from(OsString::from_wide(&pref)));
    }

    Cow::Owned(abs)
}

#[cfg(not(windows))]
pub(crate) fn to_fs_path(path: &Path) -> Cow<'_, Path> {
    Cow::Borrowed(path)
}

fn normalize_key(path: &Path) -> String {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy().replace('/', "\\");
        let trimmed = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{rest}")
        } else if let Some(rest) = s.strip_prefix(r"\\?\") {
            rest.to_string()
        } else {
            s
        };
        trimmed.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        path.to_string_lossy().into_owned()
    }
}

fn is_same_extension(path: &Path, target_ext: &str) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(target_ext))
}

fn is_jpeg_path(path: &Path) -> bool {
    path.extension().is_some_and(|ext| {
        ext.eq_ignore_ascii_case("jpg")
            || ext.eq_ignore_ascii_case("jpeg")
            || ext.eq_ignore_ascii_case("jpe")
            || ext.eq_ignore_ascii_case("jfif")
    })
}

fn clear_readonly(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    let mut perms = meta.permissions();
    if !perms.readonly() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        perms.set_mode(perms.mode() | 0o200);
    }
    #[cfg(not(unix))]
    {
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
    }
    fs::set_permissions(path, perms).is_ok()
}

fn remove_file_force(path: &Path) -> io::Result<()> {
    let fs_path = to_fs_path(path);
    match fs::remove_file(&fs_path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied && clear_readonly(&fs_path) => {
            fs::remove_file(&fs_path)
        }
        Err(err) => Err(err),
    }
}

fn format_utc_timestamp(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs_of_day = unix_secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }

    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

fn current_utc_timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_utc_timestamp(secs)
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unexpected panic".to_string()
    }
}

fn reserve_named_output_path(
    parent: &Path,
    stem: &str,
    ext: &str,
    reserved: &Mutex<HashSet<String>>,
) -> PathBuf {
    let mut guard = reserved.lock().unwrap_or_else(|e| e.into_inner());
    let mut candidate = parent.join(format!("{stem}.{ext}"));
    let mut counter = 1u32;

    loop {
        let key = normalize_key(&candidate);
        if !to_fs_path(&candidate).exists() && !guard.contains(&key) {
            guard.insert(key);
            return candidate;
        }
        candidate = parent.join(format!("{stem} ({counter}).{ext}"));
        counter += 1;
    }
}

fn reserve_output_path(
    file_path: &Path,
    config: &AppConfig,
    reserved: &Mutex<HashSet<String>>,
) -> PathBuf {
    let ext = config.format.extension();

    if config.delete_originals && is_same_extension(file_path, ext) {
        return file_path.to_path_buf();
    }

    let parent = file_path.parent().unwrap_or_else(|| Path::new(""));
    let stem = file_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "image".to_string());

    reserve_named_output_path(parent, &stem, ext, reserved)
}

fn reserve_output_dir(
    file_path: &Path,
    reserved: &Mutex<HashSet<String>>,
    lang: ResolvedLanguage,
) -> Result<PathBuf, String> {
    let parent = file_path.parent().unwrap_or_else(|| Path::new(""));
    let stem = file_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "document".to_string());

    let mut guard = reserved.lock().unwrap_or_else(|e| e.into_inner());
    let mut candidate = parent.join(&stem);
    let mut counter = 1u32;

    loop {
        let key = normalize_key(&candidate);
        if !to_fs_path(&candidate).exists() && !guard.contains(&key) {
            fs::create_dir_all(to_fs_path(&candidate)).map_err(|e| {
                let prefix = tr(
                    lang,
                    "Не удалось создать папку для страниц PDF",
                    "Failed to create folder for PDF pages",
                );
                format!("{prefix}: {e}")
            })?;
            guard.insert(key);
            return Ok(candidate);
        }
        candidate = parent.join(format!("{stem} ({counter})"));
        counter += 1;
    }
}

pub(crate) fn resize_rgb_fast(img: &RgbImage, dst_w: u32, dst_h: u32) -> RgbImage {
    let (src_w, src_h) = img.dimensions();
    if src_w == dst_w && src_h == dst_h {
        return img.clone();
    }
    if let Ok(src) = ImageRef::new(src_w, src_h, img.as_raw(), PixelType::U8x3) {
        let mut dst = Image::new(dst_w, dst_h, PixelType::U8x3);
        let mut resizer = Resizer::new();
        if resizer.resize(&src, &mut dst, None).is_ok()
            && let Some(out) = RgbImage::from_raw(dst_w, dst_h, dst.into_vec())
        {
            return out;
        }
    }
    image::imageops::resize(img, dst_w, dst_h, FilterType::Lanczos3)
}

pub(crate) fn resize_rgba_fast(img: &RgbaImage, dst_w: u32, dst_h: u32) -> RgbaImage {
    let (src_w, src_h) = img.dimensions();
    if src_w == dst_w && src_h == dst_h {
        return img.clone();
    }
    if let Ok(src) = ImageRef::new(src_w, src_h, img.as_raw(), PixelType::U8x4) {
        let mut dst = Image::new(dst_w, dst_h, PixelType::U8x4);
        let mut resizer = Resizer::new();
        if resizer.resize(&src, &mut dst, None).is_ok()
            && let Some(out) = RgbaImage::from_raw(dst_w, dst_h, dst.into_vec())
        {
            return out;
        }
    }
    image::imageops::resize(img, dst_w, dst_h, FilterType::Lanczos3)
}

pub(crate) fn resize_gray_fast(img: &GrayImage, dst_w: u32, dst_h: u32) -> GrayImage {
    let (src_w, src_h) = img.dimensions();
    if src_w == dst_w && src_h == dst_h {
        return img.clone();
    }
    if let Ok(src) = ImageRef::new(src_w, src_h, img.as_raw(), PixelType::U8) {
        let mut dst = Image::new(dst_w, dst_h, PixelType::U8);
        let mut resizer = Resizer::new();
        if resizer.resize(&src, &mut dst, None).is_ok()
            && let Some(out) = GrayImage::from_raw(dst_w, dst_h, dst.into_vec())
        {
            return out;
        }
    }
    image::imageops::resize(img, dst_w, dst_h, FilterType::Lanczos3)
}

pub(crate) fn encode_jpeg_rgb<W: Write>(
    img: &RgbImage,
    writer: W,
    quality: u8,
) -> Result<(), Box<dyn Error>> {
    let w = u16::try_from(img.width()).map_err(|_| "JPEG width exceeds 65535 px")?;
    let h = u16::try_from(img.height()).map_err(|_| "JPEG height exceeds 65535 px")?;
    let mut encoder = jpeg_encoder::Encoder::new(writer, quality.clamp(1, 100));
    encoder.set_optimized_huffman_tables(true);
    encoder.encode(img.as_raw(), w, h, jpeg_encoder::ColorType::Rgb)?;
    Ok(())
}

pub(crate) fn encode_jpeg_gray<W: Write>(
    img: &GrayImage,
    writer: W,
    quality: u8,
) -> Result<(), Box<dyn Error>> {
    let w = u16::try_from(img.width()).map_err(|_| "JPEG width exceeds 65535 px")?;
    let h = u16::try_from(img.height()).map_err(|_| "JPEG height exceeds 65535 px")?;
    let mut encoder = jpeg_encoder::Encoder::new(writer, quality.clamp(1, 100));
    encoder.set_optimized_huffman_tables(true);
    encoder.encode(img.as_raw(), w, h, jpeg_encoder::ColorType::Luma)?;
    Ok(())
}

fn compute_target_dimensions(
    w: u32,
    h: u32,
    target_size: u32,
    mode: ResizeMode,
    no_upscale: bool,
) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (w, h);
    }
    let target = target_size.max(1);
    match mode {
        ResizeMode::Width => {
            if w == target || (no_upscale && w < target) {
                return (w, h);
            }
            let new_h = (((target as f64 / w as f64) * h as f64).round() as u32).max(1);
            (target, new_h)
        }
        ResizeMode::MaxSide => {
            let long_side = w.max(h);
            if long_side == target || (no_upscale && long_side < target) {
                return (w, h);
            }
            if w >= h {
                let new_h = (((target as f64 / w as f64) * h as f64).round() as u32).max(1);
                (target, new_h)
            } else {
                let new_w = (((target as f64 / h as f64) * w as f64).round() as u32).max(1);
                (new_w, target)
            }
        }
    }
}

pub(crate) fn resize_to_target(
    img: DynamicImage,
    target_size: u32,
    mode: ResizeMode,
    no_upscale: bool,
) -> DynamicImage {
    let (w, h) = (img.width(), img.height());
    let (new_w, new_h) = compute_target_dimensions(w, h, target_size, mode, no_upscale);
    if new_w == w && new_h == h {
        return img;
    }
    if img.color().has_alpha() {
        let rgba = img.into_rgba8();
        DynamicImage::ImageRgba8(resize_rgba_fast(&rgba, new_w, new_h))
    } else {
        let rgb = img.into_rgb8();
        DynamicImage::ImageRgb8(resize_rgb_fast(&rgb, new_w, new_h))
    }
}

fn open_standard_image(file_path: &Path) -> Result<DynamicImage, Box<dyn Error>> {
    let fs_path = to_fs_path(file_path);
    let mut decoder = ImageReader::open(&fs_path)?
        .with_guessed_format()?
        .into_decoder()?;

    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder)?;
    img.apply_orientation(orientation);

    Ok(img)
}

fn open_heic_image(file_path: &Path, lang: ResolvedLanguage) -> Result<DynamicImage, Box<dyn Error>> {
    let bytes = fs::read(to_fs_path(file_path))?;
    let ctx = HeifContext::read_from_bytes(&bytes)?;
    let handle = ctx.primary_image_handle()?;

    let has_alpha = handle.has_alpha_channel();
    let (chroma, channels) = if has_alpha {
        (RgbChroma::Rgba, 4usize)
    } else {
        (RgbChroma::Rgb, 3usize)
    };

    let lib_heif = LibHeif::new();
    let heif_img = lib_heif.decode(&handle, ColorSpace::Rgb(chroma), None)?;

    let planes = heif_img.planes();
    let interleaved = planes.interleaved.ok_or(tr(
        lang,
        "Не удалось получить пиксельные данные из HEIC/AVIF",
        "Failed to get pixel data from HEIC/AVIF",
    ))?;

    let width = interleaved.width;
    let height = interleaved.height;
    let stride = interleaved.stride;
    let data = interleaved.data;

    let row_bytes = (width as usize).checked_mul(channels).ok_or(tr(
        lang,
        "Переполнение размера строки изображения",
        "Image row size overflow",
    ))?;
    let total_bytes = row_bytes.checked_mul(height as usize).ok_or(tr(
        lang,
        "Переполнение размера буфера изображения",
        "Image buffer size overflow",
    ))?;

    let mut buf = Vec::with_capacity(total_bytes);
    for y in 0..(height as usize) {
        let start = y * stride;
        let row = data.get(start..start + row_bytes).ok_or(tr(
            lang,
            "Некорректный размер буфера HEIC/AVIF",
            "Invalid HEIC/AVIF buffer size",
        ))?;
        buf.extend_from_slice(row);
    }

    if has_alpha {
        let rgba_img = RgbaImage::from_raw(width, height, buf).ok_or(tr(
            lang,
            "Не удалось собрать RGBA-изображение из буфера HEIC/AVIF",
            "Failed to build RGBA image from HEIC/AVIF buffer",
        ))?;
        Ok(DynamicImage::ImageRgba8(rgba_img))
    } else {
        let rgb_img = RgbImage::from_raw(width, height, buf).ok_or(tr(
            lang,
            "Не удалось собрать RGB-изображение из буфера HEIC/AVIF",
            "Failed to build RGB image from HEIC/AVIF buffer",
        ))?;
        Ok(DynamicImage::ImageRgb8(rgb_img))
    }
}

fn has_ftyp_signature(file_path: &Path) -> bool {
    let Ok(mut file) = File::open(to_fs_path(file_path)) else {
        return false;
    };
    let mut header = [0u8; 12];
    file.read_exact(&mut header).is_ok() && &header[4..8] == b"ftyp"
}

pub(crate) fn open_any_image(
    file_path: &Path,
    lang: ResolvedLanguage,
) -> Result<DynamicImage, Box<dyn Error>> {
    match open_standard_image(file_path) {
        Ok(img) => Ok(img),
        Err(std_err) => {
            if !has_ftyp_signature(file_path) {
                let prefix = tr(lang, "Не удалось открыть файл", "Failed to open file");
                return Err(format!("{prefix} ({std_err})").into());
            }
            open_heic_image(file_path, lang).map_err(|heic_err| {
                let prefix = tr(lang, "Не удалось открыть файл", "Failed to open file");
                format!("{prefix} ({std_err}; HEIC: {heic_err})").into()
            })
        }
    }
}

pub(crate) fn flatten_to_rgb_white(img: &DynamicImage) -> RgbImage {
    if !img.color().has_alpha() {
        return img.to_rgb8();
    }

    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut rgb = RgbImage::new(w, h);

    for (src, dst) in rgba.pixels().zip(rgb.pixels_mut()) {
        let a = src[3] as u16;
        let inv_a = 255 - a;
        let r = ((src[0] as u16 * a + 255 * inv_a + 127) / 255) as u8;
        let g = ((src[1] as u16 * a + 255 * inv_a + 127) / 255) as u8;
        let b = ((src[2] as u16 * a + 255 * inv_a + 127) / 255) as u8;
        *dst = Rgb([r, g, b]);
    }

    rgb
}

fn encode_image_to_path(
    img: &DynamicImage,
    path: &Path,
    config: &AppConfig,
    lang: ResolvedLanguage,
) -> Result<(), Box<dyn Error>> {
    let quality = config.quality.clamp(1, 100);
    let has_alpha = img.color().has_alpha();

    match config.format {
        OutputFormat::Jpg => {
            let rgb = flatten_to_rgb_white(img);
            let file = File::create(path)?;
            let mut writer = BufWriter::new(file);
            encode_jpeg_rgb(&rgb, &mut writer, quality)?;
            writer.flush()?;
        }
        OutputFormat::Png => {
            let file = File::create(path)?;
            let mut writer = BufWriter::new(file);
            let encoder = PngEncoder::new(&mut writer);
            if has_alpha {
                img.to_rgba8().write_with_encoder(encoder)?;
            } else {
                img.to_rgb8().write_with_encoder(encoder)?;
            }
            writer.flush()?;
        }
        OutputFormat::Webp => {
            if img.width() > WEBP_MAX_DIMENSION || img.height() > WEBP_MAX_DIMENSION {
                return Err(tr(
                    lang,
                    "WebP не поддерживает изображения больше 16383 px по стороне",
                    "WebP does not support dimensions larger than 16383 px",
                )
                .into());
            }
            let webp_data = if has_alpha {
                let rgba = img.to_rgba8();
                webp::Encoder::from_rgba(rgba.as_raw(), rgba.width(), rgba.height())
                    .encode(quality as f32)
            } else {
                let rgb = img.to_rgb8();
                webp::Encoder::from_rgb(rgb.as_raw(), rgb.width(), rgb.height())
                    .encode(quality as f32)
            };
            if webp_data.is_empty() {
                return Err(tr(
                    lang,
                    "Кодировщик WebP вернул пустой результат",
                    "WebP encoder returned empty data",
                )
                .into());
            }
            fs::write(path, &*webp_data)?;
        }
        OutputFormat::Avif => {
            let file = File::create(path)?;
            let mut writer = BufWriter::new(file);
            let encoder = AvifEncoder::new_with_speed_quality(
                &mut writer,
                AVIF_ENCODE_SPEED,
                quality,
            );
            if has_alpha {
                img.to_rgba8().write_with_encoder(encoder)?;
            } else {
                img.to_rgb8().write_with_encoder(encoder)?;
            }
            writer.flush()?;
        }
    }

    Ok(())
}

fn encode_to_temp_file(
    img: &DynamicImage,
    parent: &Path,
    config: &AppConfig,
    lang: ResolvedLanguage,
) -> Result<(PathBuf, u64), Box<dyn Error>> {
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".imageresizej_tmp_{}_{}", std::process::id(), seq));
    let fs_tmp = to_fs_path(&tmp_path);

    if let Err(err) = encode_image_to_path(img, &fs_tmp, config, lang) {
        let _ = fs::remove_file(&fs_tmp);
        return Err(err);
    }

    let out_bytes = match fs::metadata(&fs_tmp) {
        Ok(meta) => meta.len(),
        Err(err) => {
            let _ = fs::remove_file(&fs_tmp);
            return Err(err.into());
        }
    };

    Ok((tmp_path, out_bytes))
}

fn commit_temp_file(tmp_path: &Path, target_path: &Path) -> io::Result<()> {
    let fs_tmp = to_fs_path(tmp_path);
    let fs_target = to_fs_path(target_path);

    if let Err(err) = fs::rename(&fs_tmp, &fs_target) {
        let retry = if err.kind() == io::ErrorKind::PermissionDenied && clear_readonly(&fs_target) {
            fs::rename(&fs_tmp, &fs_target)
        } else {
            Err(err)
        };
        if let Err(err) = retry {
            let _ = fs::remove_file(&fs_tmp);
            return Err(err);
        }
    }

    Ok(())
}

fn save_image_atomic(
    img: &DynamicImage,
    target_path: &Path,
    config: &AppConfig,
    lang: ResolvedLanguage,
) -> Result<u64, Box<dyn Error>> {
    let parent = target_path.parent().unwrap_or_else(|| Path::new(""));
    let (tmp_path, out_bytes) = encode_to_temp_file(img, parent, config, lang)?;
    commit_temp_file(&tmp_path, target_path)?;
    Ok(out_bytes)
}

fn save_bytes_atomic(bytes: &[u8], target_path: &Path) -> io::Result<()> {
    let parent = target_path.parent().unwrap_or_else(|| Path::new(""));
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".imageresizej_tmp_{}_{}", std::process::id(), seq));
    let fs_tmp = to_fs_path(&tmp_path);
    let fs_target = to_fs_path(target_path);

    if let Err(err) = fs::write(&fs_tmp, bytes) {
        let _ = fs::remove_file(&fs_tmp);
        return Err(err);
    }

    if let Err(err) = fs::rename(&fs_tmp, &fs_target) {
        let retry = if err.kind() == io::ErrorKind::PermissionDenied && clear_readonly(&fs_target) {
            fs::rename(&fs_tmp, &fs_target)
        } else {
            Err(err)
        };
        if let Err(err) = retry {
            let _ = fs::remove_file(&fs_tmp);
            return Err(err);
        }
    }

    Ok(())
}

const IJG_STD_LUMA_QUANT: [u32; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61,
    12, 12, 14, 19, 26, 58, 60, 55,
    14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62,
    18, 22, 37, 56, 68, 109, 103, 77,
    24, 35, 55, 64, 81, 104, 113, 92,
    49, 64, 78, 87, 103, 121, 120, 101,
    72, 92, 95, 98, 112, 100, 103, 99,
];

fn ijg_luma_table_sum(quality: u8) -> u32 {
    let q = quality.clamp(1, 100) as u32;
    let scale = if q < 50 { 5000 / q } else { 200 - 2 * q };
    IJG_STD_LUMA_QUANT
        .iter()
        .map(|&v| ((v * scale + 50) / 100).clamp(1, 255))
        .sum()
}

fn quality_from_luma_sum(sum: u32) -> u8 {
    let mut best_q = 1u8;
    let mut best_diff = u32::MAX;
    for q in 1u8..=100 {
        let diff = ijg_luma_table_sum(q).abs_diff(sum);
        if diff < best_diff {
            best_diff = diff;
            best_q = q;
        }
    }
    best_q
}

fn read_exact_byte<R: Read>(reader: &mut R) -> Option<u8> {
    let mut b = [0u8; 1];
    reader.read_exact(&mut b).ok()?;
    Some(b[0])
}

fn parse_jpeg_dqt_quality<R: Read>(reader: &mut R) -> Option<u8> {
    let mut soi = [0u8; 2];
    reader.read_exact(&mut soi).ok()?;
    if soi != [0xFF, 0xD8] {
        return None;
    }

    for _ in 0..1024 {
        let mut marker = read_exact_byte(reader)?;
        if marker != 0xFF {
            return None;
        }
        while marker == 0xFF {
            marker = read_exact_byte(reader)?;
        }

        if marker == 0xD9 || marker == 0xDA {
            return None;
        }
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue;
        }

        let mut len_bytes = [0u8; 2];
        reader.read_exact(&mut len_bytes).ok()?;
        let seg_len = u16::from_be_bytes(len_bytes) as usize;
        if seg_len < 2 {
            return None;
        }
        let payload_len = seg_len - 2;

        if marker == 0xDB {
            if payload_len > 4096 {
                return None;
            }
            let mut payload = vec![0u8; payload_len];
            reader.read_exact(&mut payload).ok()?;
            let mut offset = 0;
            while offset < payload.len() {
                let pq_tq = payload[offset];
                offset += 1;
                let precision = pq_tq >> 4;
                let table_id = pq_tq & 0x0F;
                let table_bytes = match precision {
                    0 => 64,
                    1 => 128,
                    _ => return None,
                };
                if offset + table_bytes > payload.len() {
                    return None;
                }
                if table_id == 0 {
                    let sum: u32 = if precision == 0 {
                        payload[offset..offset + 64]
                            .iter()
                            .map(|&v| v as u32)
                            .sum()
                    } else {
                        payload[offset..offset + 128]
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .map(|pair| u16::from_be_bytes(*pair) as u32)
                            .sum()
                    };
                    return Some(quality_from_luma_sum(sum));
                }
                offset += table_bytes;
            }
        } else {
            let skipped =
                io::copy(&mut reader.by_ref().take(payload_len as u64), &mut io::sink()).ok()?;
            if skipped < payload_len as u64 {
                return None;
            }
        }
    }

    None
}

fn estimate_jpeg_quality(file_path: &Path) -> Option<u8> {
    let file = File::open(to_fs_path(file_path)).ok()?;
    let mut reader = BufReader::new(file);
    parse_jpeg_dqt_quality(&mut reader)
}

fn encode_jpeg_rgb_to_vec(img: &RgbImage, quality: u8) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut buf = Vec::new();
    encode_jpeg_rgb(img, &mut buf, quality)?;
    Ok(buf)
}

fn fit_downscaled_jpeg(
    img: &RgbImage,
    initial_bytes: Vec<u8>,
    target_quality: u8,
    original_bytes: u64,
    estimated_orig_quality: Option<u8>,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let limit = usize::try_from(original_bytes).unwrap_or(usize::MAX);
    if limit == 0 || initial_bytes.len() < limit {
        return Ok(initial_bytes);
    }

    let upper = target_quality.clamp(1, 100).saturating_sub(1);
    if upper == 0 {
        return Ok(initial_bytes);
    }

    let floor_q = estimated_orig_quality
        .map_or(35, |q| q.clamp(20, 45))
        .min(upper);

    let mut best_fitting: Option<Vec<u8>> = None;
    let mut smallest = initial_bytes;
    let mut low = floor_q;
    let mut high = upper;

    if let Some(orig_q) = estimated_orig_quality
        && orig_q >= floor_q
        && orig_q <= upper
    {
        let probe = encode_jpeg_rgb_to_vec(img, orig_q)?;
        if probe.len() < limit {
            best_fitting = Some(probe);
            low = orig_q.saturating_add(1);
        } else {
            if probe.len() < smallest.len() {
                smallest = probe;
            }
            high = orig_q.saturating_sub(1);
        }
    }

    while low <= high {
        let mid = low.midpoint(high);
        let candidate = encode_jpeg_rgb_to_vec(img, mid)?;
        if candidate.len() < limit {
            best_fitting = Some(candidate);
            low = mid.saturating_add(1);
        } else {
            if candidate.len() < smallest.len() {
                smallest = candidate;
            }
            if mid == 0 {
                break;
            }
            high = mid - 1;
        }
    }

    Ok(best_fitting.unwrap_or(smallest))
}

enum BatchFileOutcome {
    Processed {
        original_bytes: u64,
        output_bytes: u64,
        warning: Option<String>,
    },
    Skipped,
}

fn process_single(
    file_path: &Path,
    config: &AppConfig,
    lang: ResolvedLanguage,
    reserved: &Mutex<HashSet<String>>,
) -> Result<BatchFileOutcome, Box<dyn Error>> {
    let fs_path = to_fs_path(file_path);
    if !fs_path.is_file() {
        return Err(tr(lang, "Файл не найден", "File not found").into());
    }
    let original_bytes = fs::metadata(&fs_path)?.len();

    let img = open_any_image(file_path, lang)?;
    let (orig_w, orig_h) = (img.width(), img.height());
    if orig_w == 0 || orig_h == 0 {
        return Err(tr(lang, "Изображение имеет нулевой размер", "Image has zero dimensions").into());
    }

    let resized = resize_to_target(
        img,
        config.target_width,
        config.resize_mode,
        config.no_upscale,
    );
    let (new_w, new_h) = (resized.width(), resized.height());
    let was_resized = new_w != orig_w || new_h != orig_h;
    let was_downscaled = new_w < orig_w || new_h < orig_h;

    let is_jpg_to_jpg_compress = config.format == OutputFormat::Jpg
        && config.quality.clamp(1, 100) < 100
        && is_jpeg_path(file_path);

    let (new_path, output_bytes) = if is_jpg_to_jpg_compress {
        let rgb = flatten_to_rgb_white(&resized);
        let quality = config.quality.clamp(1, 100);
        let initial = encode_jpeg_rgb_to_vec(&rgb, quality)?;

        let final_bytes = if !was_resized {
            if original_bytes > 0 && (initial.len() as u64) >= original_bytes {
                return Ok(BatchFileOutcome::Skipped);
            }
            initial
        } else if was_downscaled && original_bytes > 0 && (initial.len() as u64) >= original_bytes {
            let est_q = estimate_jpeg_quality(file_path);
            fit_downscaled_jpeg(&rgb, initial, quality, original_bytes, est_q)?
        } else {
            initial
        };

        let target_path = reserve_output_path(file_path, config, reserved);
        save_bytes_atomic(&final_bytes, &target_path)?;
        (target_path, final_bytes.len() as u64)
    } else {
        let parent = file_path.parent().unwrap_or_else(|| Path::new(""));
        let (tmp_path, out_bytes) = encode_to_temp_file(&resized, parent, config, lang)?;
        let target_path = reserve_output_path(file_path, config, reserved);
        commit_temp_file(&tmp_path, &target_path)?;
        (target_path, out_bytes)
    };

    let mut warning = None;
    if config.delete_originals
        && normalize_key(file_path) != normalize_key(&new_path)
        && let Err(err) = remove_file_force(file_path)
    {
        let msg = tr(
            lang,
            "Файл сохранён, но не удалось удалить оригинал",
            "Saved output, but failed to delete original",
        );
        warning = Some(format!("{msg}: {err}"));
    }

    Ok(BatchFileOutcome::Processed {
        original_bytes,
        output_bytes,
        warning,
    })
}

fn process_single_pdf(
    pdfium: &Pdfium,
    file_path: &Path,
    config: &AppConfig,
    lang: ResolvedLanguage,
    reserved: &Mutex<HashSet<String>>,
) -> Result<BatchFileOutcome, String> {
    let fs_path = to_fs_path(file_path);
    if !fs_path.is_file() {
        return Err(tr(lang, "Файл не найден", "File not found").to_string());
    }
    let original_bytes = fs::metadata(&fs_path).map(|m| m.len()).unwrap_or(0);

    let parent = file_path.parent().unwrap_or_else(|| Path::new(""));
    let stem = file_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "document".to_string());
    let ext = config.format.extension();
    let target_w = config.target_width.max(1);

    let channel_cap = (rayon::current_num_threads() * 2).clamp(4, 16);
    let (tx, rx) = mpsc::sync_channel::<(PathBuf, DynamicImage)>(channel_cap);
    let output_bytes = AtomicU64::new(0);
    let out_bytes_ref = &output_bytes;
    let mut output_dir: Option<PathBuf> = None;

    let pipeline_res = std::thread::scope(|scope| {
        let consumer = scope.spawn(move || {
            rx.into_iter()
                .par_bridge()
                .try_for_each(|(out_path, rendered)| -> Result<(), String> {
                    let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
                        let resized =
                            resize_to_target(rendered, target_w, config.resize_mode, true);
                        save_image_atomic(&resized, &out_path, config, lang)
                    }));
                    match outcome {
                        Ok(Ok(written)) => {
                            out_bytes_ref.fetch_add(written, Ordering::Relaxed);
                            Ok(())
                        }
                        Ok(Err(err)) => Err(err.to_string()),
                        Err(payload) => {
                            let prefix = tr(lang, "Внутренняя ошибка", "Internal error");
                            Err(format!("{prefix}: {}", panic_message(payload)))
                        }
                    }
                })
        });

        let render_res = pdf::render_pdf_pages(
            pdfium,
            file_path,
            target_w,
            config.resize_mode,
            lang,
            |page_num, total_pages, img| {
                let out_path = if total_pages == 1 {
                    reserve_named_output_path(parent, &stem, ext, reserved)
                } else if config.pdf_multipage_folder {
                    let dir = match &output_dir {
                        Some(d) => d.clone(),
                        None => {
                            let d = reserve_output_dir(file_path, reserved, lang)?;
                            output_dir = Some(d.clone());
                            d
                        }
                    };
                    dir.join(pdf::format_page_filename(&stem, page_num, total_pages, ext))
                } else {
                    let page_stem = pdf::format_page_stem(&stem, page_num, total_pages);
                    reserve_named_output_path(parent, &page_stem, ext, reserved)
                };

                tx.send((out_path, img))
                    .map_err(|_| "Encoding worker stopped".to_string())
            },
        );

        drop(tx);
        let consume_res = match consumer.join() {
            Ok(res) => res,
            Err(payload) => {
                let prefix = tr(lang, "Внутренняя ошибка", "Internal error");
                Err(format!("{prefix}: {}", panic_message(payload)))
            }
        };

        consume_res.and_then(|()| render_res.map(|_| ()))
    });

    if let Err(err) = pipeline_res {
        if let Some(dir) = output_dir {
            let _ = fs::remove_dir(to_fs_path(&dir));
        }
        return Err(err);
    }

    let mut warning = None;
    if config.delete_pdf_originals
        && let Err(err) = remove_file_force(file_path)
    {
        let msg = tr(
            lang,
            "Страницы сохранены, но не удалось удалить исходный PDF",
            "Pages saved, but failed to delete original PDF",
        );
        warning = Some(format!("{msg}: {err}"));
    }

    Ok(BatchFileOutcome::Processed {
        original_bytes,
        output_bytes: output_bytes.into_inner(),
        warning,
    })
}

fn append_log_entry(
    file_path: &Path,
    msg: &str,
    is_warning: bool,
    lang: ResolvedLanguage,
) -> Option<PathBuf> {
    let mut candidates = Vec::with_capacity(2);
    if let Some(parent) = file_path.parent()
        && !parent.as_os_str().is_empty()
    {
        candidates.push(parent.join("log.txt"));
    }
    candidates.push(AppConfig::webview_data_dir("logs").join("log.txt"));

    let ts = current_utc_timestamp();
    let prefix = if is_warning {
        tr(lang, "Предупреждение для файла", "Warning for file")
    } else {
        tr(lang, "Ошибка с файлом", "Error with file")
    };
    let line = format!("[{ts}] {prefix} {}: {msg}", file_path.display());
    for log_path in candidates {
        let fs_log = to_fs_path(&log_path);
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&fs_log)
            && writeln!(file, "{line}").is_ok()
        {
            return Some(log_path);
        }
    }

    None
}

pub fn process_batch(paths: &[PathBuf], config: &AppConfig) -> BatchSummary {
    let start = Instant::now();
    let lang = config.resolved_language();

    let mut seen = HashSet::with_capacity(paths.len());
    let unique_paths: Vec<&PathBuf> = paths
        .iter()
        .filter(|p| seen.insert(normalize_key(p)))
        .collect();

    let mut image_paths = Vec::with_capacity(unique_paths.len());
    let mut pdf_paths = Vec::new();
    for path in &unique_paths {
        if pdf::is_pdf_path(path) {
            pdf_paths.push(*path);
        } else {
            image_paths.push(*path);
        }
    }

    let mut initial_reserved = HashSet::new();
    if config.delete_originals {
        let ext = config.format.extension();
        for path in &image_paths {
            if is_same_extension(path, ext) {
                initial_reserved.insert(normalize_key(path));
            }
        }
    }
    let reserved = Mutex::new(initial_reserved);

    let mut results: Vec<(&Path, Result<BatchFileOutcome, String>)> = image_paths
        .par_iter()
        .map(|path| {
            let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
                process_single(path, config, lang, &reserved)
            }));
            let res = match outcome {
                Ok(Ok(file_outcome)) => Ok(file_outcome),
                Ok(Err(err)) => Err(err.to_string()),
                Err(payload) => {
                    let prefix = tr(lang, "Внутренняя ошибка", "Internal error");
                    Err(format!("{prefix}: {}", panic_message(payload)))
                }
            };
            (path.as_path(), res)
        })
        .collect();

    if !pdf_paths.is_empty() {
        match pdf::load_pdfium(lang) {
            Ok(pdfium) => {
                for path in pdf_paths {
                    let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
                        process_single_pdf(&pdfium, path, config, lang, &reserved)
                    }));
                    let res = match outcome {
                        Ok(inner) => inner,
                        Err(payload) => {
                            let prefix = tr(lang, "Внутренняя ошибка", "Internal error");
                            Err(format!("{prefix}: {}", panic_message(payload)))
                        }
                    };
                    results.push((path.as_path(), res));
                }
            }
            Err(err_msg) => {
                for path in pdf_paths {
                    results.push((path.as_path(), Err(err_msg.clone())));
                }
            }
        }
    }

    let mut succeeded = 0;
    let mut skipped = 0;
    let mut warnings = 0;
    let mut bytes_before = 0u64;
    let mut bytes_after = 0u64;
    let mut errors = Vec::new();
    let mut log_path = None;

    for (path, res) in results {
        match res {
            Ok(BatchFileOutcome::Processed {
                original_bytes,
                output_bytes,
                warning,
            }) => {
                succeeded += 1;
                bytes_before = bytes_before.saturating_add(original_bytes);
                bytes_after = bytes_after.saturating_add(output_bytes);
                if let Some(warn_msg) = warning {
                    warnings += 1;
                    let written = append_log_entry(path, &warn_msg, true, lang);
                    if log_path.is_none() {
                        log_path = written;
                    }
                }
            }
            Ok(BatchFileOutcome::Skipped) => {
                skipped += 1;
            }
            Err(err_msg) => {
                let written = append_log_entry(path, &err_msg, false, lang);
                if log_path.is_none() {
                    log_path = written;
                }
                errors.push(format!("{}: {err_msg}", path.display()));
            }
        }
    }

    BatchSummary {
        total: unique_paths.len(),
        succeeded,
        skipped,
        failed: errors.len(),
        warnings,
        bytes_before,
        bytes_after,
        elapsed: start.elapsed(),
        errors,
        log_path,
    }
}

enum PdfCompressFileOutcome {
    Compressed {
        original_bytes: u64,
        compressed_bytes: u64,
    },
    Skipped,
}

fn compress_single_pdf(
    file_path: &Path,
    config: &AppConfig,
    lang: ResolvedLanguage,
    reserved: &Mutex<HashSet<String>>,
) -> Result<PdfCompressFileOutcome, String> {
    if !to_fs_path(file_path).is_file() {
        return Err(tr(lang, "Файл не найден", "File not found").to_string());
    }
    if !pdf::is_pdf_path(file_path) {
        return Err(tr(
            lang,
            "Файл не является PDF-документом",
            "File is not a PDF document",
        )
        .to_string());
    }

    let dpi = config.pdf_compress_dpi.clamp(36, 600);
    let quality = config.pdf_compress_quality.clamp(1, 100);
    let options = pdf_compress::PdfCompressOptions { dpi, quality };

    match pdf_compress::compress_pdf_file_to_bytes(file_path, options, lang)? {
        pdf_compress::PdfCompressOutcome::Compressed {
            bytes,
            original_bytes,
            compressed_bytes,
            ..
        } => {
            let target_path = if config.pdf_compress_replace {
                file_path.to_path_buf()
            } else {
                let parent = file_path.parent().unwrap_or_else(|| Path::new(""));
                let stem = file_path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "document".to_string());
                let out_stem = pdf_compress::format_compressed_stem(&stem, dpi, quality);
                reserve_named_output_path(parent, &out_stem, "pdf", reserved)
            };

            save_bytes_atomic(&bytes, &target_path).map_err(|e| {
                let prefix = tr(lang, "Не удалось сохранить PDF", "Failed to save PDF");
                format!("{prefix}: {e}")
            })?;

            Ok(PdfCompressFileOutcome::Compressed {
                original_bytes,
                compressed_bytes,
            })
        }
        pdf_compress::PdfCompressOutcome::NotSmaller { .. } => Ok(PdfCompressFileOutcome::Skipped),
    }
}

pub fn compress_pdf_batch(paths: &[PathBuf], config: &AppConfig) -> BatchSummary {
    let start = Instant::now();
    let lang = config.resolved_language();

    let mut seen = HashSet::with_capacity(paths.len());
    let unique_paths: Vec<&PathBuf> = paths
        .iter()
        .filter(|p| seen.insert(normalize_key(p)))
        .collect();

    let reserved = Mutex::new(HashSet::new());
    let mut succeeded = 0;
    let mut skipped = 0;
    let mut bytes_before = 0u64;
    let mut bytes_after = 0u64;
    let mut errors = Vec::new();
    let mut log_path = None;

    for path in &unique_paths {
        let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
            compress_single_pdf(path, config, lang, &reserved)
        }));
        let res = match outcome {
            Ok(inner) => inner,
            Err(payload) => {
                let prefix = tr(lang, "Внутренняя ошибка", "Internal error");
                Err(format!("{prefix}: {}", panic_message(payload)))
            }
        };

        match res {
            Ok(PdfCompressFileOutcome::Compressed {
                original_bytes,
                compressed_bytes,
            }) => {
                succeeded += 1;
                bytes_before = bytes_before.saturating_add(original_bytes);
                bytes_after = bytes_after.saturating_add(compressed_bytes);
            }
            Ok(PdfCompressFileOutcome::Skipped) => {
                skipped += 1;
            }
            Err(err_msg) => {
                let written = append_log_entry(path, &err_msg, false, lang);
                if log_path.is_none() {
                    log_path = written;
                }
                errors.push(format!("{}: {err_msg}", path.display()));
            }
        }
    }

    BatchSummary {
        total: unique_paths.len(),
        succeeded,
        skipped,
        failed: errors.len(),
        warnings: 0,
        bytes_before,
        bytes_after,
        elapsed: start.elapsed(),
        errors,
        log_path,
    }
}

fn merged_pdf_stem(first_path: &Path, count: usize) -> String {
    if count > 1
        && let Some(dir_name) = first_path
            .parent()
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().into_owned())
            .filter(|s| !s.trim().is_empty())
    {
        return dir_name;
    }
    first_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "document".to_string())
}

fn save_pdf_atomic(
    pages: Vec<pdf_merge::PreparedPage>,
    target_path: &Path,
    lang: ResolvedLanguage,
) -> Result<u64, String> {
    let parent = target_path.parent().unwrap_or_else(|| Path::new(""));
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".imageresizej_tmp_{}_{}", std::process::id(), seq));
    let fs_tmp = to_fs_path(&tmp_path);

    let write_res = (|| -> Result<(), String> {
        let file = File::create(&fs_tmp).map_err(|e| {
            let prefix = tr(lang, "Не удалось сохранить PDF", "Failed to save PDF");
            format!("{prefix}: {e}")
        })?;
        let mut writer = BufWriter::new(file);
        pdf_merge::write_pdf(pages, &mut writer, lang)
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&fs_tmp);
        return Err(err);
    }

    let out_bytes = match fs::metadata(&fs_tmp) {
        Ok(meta) => meta.len(),
        Err(err) => {
            let _ = fs::remove_file(&fs_tmp);
            let prefix = tr(lang, "Не удалось сохранить PDF", "Failed to save PDF");
            return Err(format!("{prefix}: {err}"));
        }
    };

    commit_temp_file(&tmp_path, target_path).map_err(|e| {
        let prefix = tr(lang, "Не удалось сохранить PDF", "Failed to save PDF");
        format!("{prefix}: {e}")
    })?;

    Ok(out_bytes)
}

pub fn images_to_pdf_batch(paths: &[PathBuf], config: &AppConfig) -> BatchSummary {
    let start = Instant::now();
    let lang = config.resolved_language();

    let mut seen = HashSet::with_capacity(paths.len());
    let mut unique_paths: Vec<&PathBuf> = paths
        .iter()
        .filter(|p| seen.insert(normalize_key(p)))
        .collect();
    unique_paths.sort_by(|a, b| pdf_merge::compare_paths_naturally(a.as_path(), b.as_path()));

    let results: Vec<_> = unique_paths
        .par_iter()
        .map(|path| {
            let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
                pdf_merge::prepare_image_page(path, config, lang)
            }));
            let res = match outcome {
                Ok(inner) => inner,
                Err(payload) => {
                    let prefix = tr(lang, "Внутренняя ошибка", "Internal error");
                    Err(format!("{prefix}: {}", panic_message(payload)))
                }
            };
            (path.as_path(), res)
        })
        .collect();

    let mut pages = Vec::with_capacity(results.len());
    let mut first_ok_path: Option<&Path> = None;
    let mut bytes_before = 0u64;
    let mut errors = Vec::new();
    let mut log_path = None;

    for (path, res) in results {
        match res {
            Ok((page, orig_bytes)) => {
                if first_ok_path.is_none() {
                    first_ok_path = Some(path);
                }
                bytes_before = bytes_before.saturating_add(orig_bytes);
                pages.push(page);
            }
            Err(err_msg) => {
                let written = append_log_entry(path, &err_msg, false, lang);
                if log_path.is_none() {
                    log_path = written;
                }
                errors.push(format!("{}: {err_msg}", path.display()));
            }
        }
    }

    let Some(anchor_path) = first_ok_path else {
        return BatchSummary {
            total: unique_paths.len(),
            succeeded: 0,
            skipped: 0,
            failed: errors.len(),
            warnings: 0,
            bytes_before: 0,
            bytes_after: 0,
            elapsed: start.elapsed(),
            errors,
            log_path,
        };
    };

    let page_count = pages.len();
    let parent = anchor_path.parent().unwrap_or_else(|| Path::new(""));
    let stem = merged_pdf_stem(anchor_path, page_count);
    let reserved = Mutex::new(HashSet::new());
    let target_path = reserve_named_output_path(parent, &stem, "pdf", &reserved);

    match save_pdf_atomic(pages, &target_path, lang) {
        Ok(bytes_after) => BatchSummary {
            total: unique_paths.len(),
            succeeded: page_count,
            skipped: 0,
            failed: errors.len(),
            warnings: 0,
            bytes_before,
            bytes_after,
            elapsed: start.elapsed(),
            errors,
            log_path,
        },
        Err(err_msg) => {
            let written = append_log_entry(&target_path, &err_msg, false, lang);
            if log_path.is_none() {
                log_path = written;
            }
            errors.push(format!("{}: {err_msg}", target_path.display()));
            BatchSummary {
                total: unique_paths.len(),
                succeeded: 0,
                skipped: 0,
                failed: errors.len(),
                warnings: 0,
                bytes_before: 0,
                bytes_after: 0,
                elapsed: start.elapsed(),
                errors,
                log_path,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    static CORE_TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct TempWorkDir {
        path: PathBuf,
    }

    impl TempWorkDir {
        fn new(label: &str) -> Self {
            let seq = CORE_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "imageresizej_core_test_{}_{}_{}",
                label,
                std::process::id(),
                seq
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempWorkDir {
        fn drop(&mut self) {
            #[cfg(windows)]
            {
                let mut stack = vec![self.path.clone()];
                let mut dirs = Vec::new();
                while let Some(dir) = stack.pop() {
                    let fs_dir = force_verbatim(&dir);
                    if let Ok(entries) = fs::read_dir(&fs_dir) {
                        for entry in entries.flatten() {
                            let child = dir.join(entry.file_name());
                            let fs_child = force_verbatim(&child);
                            if fs_child.is_dir() {
                                stack.push(child);
                            } else {
                                let _ = clear_readonly(&fs_child);
                                let _ = fs::remove_file(&fs_child);
                            }
                        }
                    }
                    dirs.push(dir);
                }
                for dir in dirs.into_iter().rev() {
                    let _ = fs::remove_dir(force_verbatim(&dir));
                }
            }
            #[cfg(not(windows))]
            {
                let _ = fs::remove_dir_all(&self.path);
            }
        }
    }

    #[cfg(windows)]
    fn force_verbatim(path: &Path) -> PathBuf {
        use std::ffi::OsString;
        use std::os::windows::ffi::{OsStrExt, OsStringExt};

        let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let wide: Vec<u16> = abs.as_os_str().encode_wide().collect();
        let backslash = b'\\' as u16;
        let qmark = b'?' as u16;
        if wide.len() >= 4
            && wide[0] == backslash
            && wide[1] == backslash
            && wide[2] == qmark
            && wide[3] == backslash
        {
            return abs;
        }
        let mut pref: Vec<u16> = r"\\?\".encode_utf16().collect();
        pref.extend_from_slice(&wide);
        PathBuf::from(OsString::from_wide(&pref))
    }

    fn write_test_png(path: &Path, w: u32, h: u32) {
        let img = RgbImage::from_pixel(w, h, Rgb([40, 120, 200]));
        let fs_path = to_fs_path(path);
        let file = File::create(&fs_path).unwrap();
        let mut writer = BufWriter::new(file);
        img.write_with_encoder(PngEncoder::new(&mut writer))
            .unwrap();
        writer.flush().unwrap();
    }

    fn write_noisy_jpeg(path: &Path, w: u32, h: u32, quality: u8) {
        let mut img = RgbImage::new(w, h);
        let mut state = 0x51a7_29c3u32;
        for (x, y, px) in img.enumerate_pixels_mut() {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let n = ((state >> 24) as u8) & 0x3F;
            *px = Rgb([
                ((x * 255 / w.max(1)) as u8).wrapping_add(n),
                ((y * 255 / h.max(1)) as u8).wrapping_add(n),
                (((x ^ y) & 0xFF) as u8).wrapping_add(n),
            ]);
        }
        let fs_path = to_fs_path(path);
        let file = File::create(&fs_path).unwrap();
        let mut writer = BufWriter::new(file);
        encode_jpeg_rgb(&img, &mut writer, quality).unwrap();
        writer.flush().unwrap();
    }

    #[test]
    fn fast_resize_helpers_preserve_dimensions_and_colors() {
        let rgb = RgbImage::from_pixel(120, 60, Rgb([20, 140, 220]));
        let rgb_out = resize_rgb_fast(&rgb, 40, 20);
        assert_eq!(rgb_out.dimensions(), (40, 20));
        assert_eq!(rgb_out.get_pixel(20, 10).0, [20, 140, 220]);

        let rgba = RgbaImage::from_pixel(80, 80, Rgba([200, 50, 10, 128]));
        let rgba_out = resize_rgba_fast(&rgba, 32, 32);
        assert_eq!(rgba_out.dimensions(), (32, 32));
        let px = rgba_out.get_pixel(16, 16).0;
        assert!(px[0].abs_diff(200) <= 1);
        assert!(px[1].abs_diff(50) <= 1);
        assert!(px[2].abs_diff(10) <= 1);
        assert_eq!(px[3], 128);

        let gray = GrayImage::from_pixel(90, 45, image::Luma([180]));
        let gray_out = resize_gray_fast(&gray, 30, 15);
        assert_eq!(gray_out.dimensions(), (30, 15));
        assert_eq!(gray_out.get_pixel(15, 7).0, [180]);
    }

    #[test]
    fn optimized_huffman_jpeg_is_smaller_and_decodable() {
        let mut img = RgbImage::new(256, 256);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = Rgb([(x % 256) as u8, (y % 256) as u8, ((x ^ y) % 256) as u8]);
        }

        let mut opt_buf = Vec::new();
        encode_jpeg_rgb(&img, &mut opt_buf, 85).unwrap();

        let mut std_buf = Vec::new();
        img.write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(
            &mut std_buf,
            85,
        ))
        .unwrap();

        assert!(opt_buf.len() < std_buf.len());
        let decoded = image::load_from_memory_with_format(&opt_buf, image::ImageFormat::Jpeg)
            .unwrap();
        assert_eq!((decoded.width(), decoded.height()), (256, 256));
    }

    #[test]
    fn format_utc_timestamp_known_dates() {
        assert_eq!(format_utc_timestamp(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(
            format_utc_timestamp(1_709_210_096),
            "2024-02-29 12:34:56 UTC"
        );
    }

    #[test]
    fn resize_and_no_upscale_behavior() {
        let dir = TempWorkDir::new("resize");
        let src = dir.path().join("sample.png");
        write_test_png(&src, 400, 200);

        let downscale_cfg = AppConfig {
            format: OutputFormat::Png,
            target_width: 200,
            no_upscale: true,
            delete_originals: false,
            ..AppConfig::default()
        };
        let summary = process_batch(std::slice::from_ref(&src), &downscale_cfg);
        assert_eq!(summary.succeeded, 1);
        assert_eq!(summary.skipped, 0);
        assert_eq!(summary.failed, 0);
        assert!(summary.bytes_before > 0);
        assert!(summary.bytes_after > 0);

        let resized_path = dir.path().join("sample (1).png");
        let resized = image::open(&resized_path).unwrap();
        assert_eq!((resized.width(), resized.height()), (200, 100));

        let no_up_cfg = AppConfig {
            format: OutputFormat::Png,
            target_width: 1024,
            no_upscale: true,
            delete_originals: false,
            ..AppConfig::default()
        };
        let summary2 = process_batch(std::slice::from_ref(&src), &no_up_cfg);
        assert_eq!(summary2.succeeded, 1);

        let kept_path = dir.path().join("sample (2).png");
        let kept = image::open(&kept_path).unwrap();
        assert_eq!((kept.width(), kept.height()), (400, 200));
    }

    #[test]
    fn max_side_resize_handles_portrait_landscape_and_no_upscale() {
        let dir = TempWorkDir::new("max_side");
        let portrait = dir.path().join("portrait.png");
        let landscape = dir.path().join("landscape.png");
        write_test_png(&portrait, 400, 800);
        write_test_png(&landscape, 800, 400);

        let downscale_cfg = AppConfig {
            format: OutputFormat::Png,
            target_width: 500,
            resize_mode: ResizeMode::MaxSide,
            no_upscale: true,
            delete_originals: false,
            ..AppConfig::default()
        };
        let summary = process_batch(&[portrait.clone(), landscape.clone()], &downscale_cfg);
        assert_eq!(summary.succeeded, 2);
        assert_eq!(summary.failed, 0);

        let p_out = image::open(dir.path().join("portrait (1).png")).unwrap();
        assert_eq!((p_out.width(), p_out.height()), (250, 500));

        let l_out = image::open(dir.path().join("landscape (1).png")).unwrap();
        assert_eq!((l_out.width(), l_out.height()), (500, 250));

        let no_up_cfg = AppConfig {
            format: OutputFormat::Png,
            target_width: 1000,
            resize_mode: ResizeMode::MaxSide,
            no_upscale: true,
            delete_originals: false,
            ..AppConfig::default()
        };
        let summary_no_up = process_batch(std::slice::from_ref(&portrait), &no_up_cfg);
        assert_eq!(summary_no_up.succeeded, 1);
        let p_kept = image::open(dir.path().join("portrait (2).png")).unwrap();
        assert_eq!((p_kept.width(), p_kept.height()), (400, 800));

        let upscale_cfg = AppConfig {
            no_upscale: false,
            ..no_up_cfg
        };
        let summary_up = process_batch(std::slice::from_ref(&portrait), &upscale_cfg);
        assert_eq!(summary_up.succeeded, 1);
        let p_up = image::open(dir.path().join("portrait (3).png")).unwrap();
        assert_eq!((p_up.width(), p_up.height()), (500, 1000));
    }

    #[test]
    fn flatten_alpha_to_white_on_jpg() {
        let dir = TempWorkDir::new("alpha");
        let src = dir.path().join("alpha.png");
        let mut rgba = RgbaImage::new(2, 2);
        rgba.put_pixel(0, 0, Rgba([0, 0, 0, 0]));
        rgba.put_pixel(1, 0, Rgba([255, 0, 0, 255]));
        rgba.put_pixel(0, 1, Rgba([0, 0, 0, 0]));
        rgba.put_pixel(1, 1, Rgba([0, 0, 0, 0]));
        rgba.save(&src).unwrap();

        let cfg = AppConfig {
            format: OutputFormat::Jpg,
            target_width: 1024,
            no_upscale: true,
            quality: 100,
            delete_originals: false,
            ..AppConfig::default()
        };
        let summary = process_batch(&[src], &cfg);
        assert_eq!(summary.succeeded, 1);

        let out = image::open(dir.path().join("alpha.jpg")).unwrap().to_rgb8();
        let bg = out.get_pixel(0, 0);
        assert!(bg[0] >= 245 && bg[1] >= 245 && bg[2] >= 245);
    }

    #[test]
    fn batch_collision_preserves_existing_files() {
        let dir = TempWorkDir::new("collision");
        let png = dir.path().join("photo.png");
        let jpg = dir.path().join("photo.jpg");
        write_test_png(&png, 100, 100);
        write_noisy_jpeg(&jpg, 100, 100, 95);

        let cfg = AppConfig {
            format: OutputFormat::Jpg,
            quality: 100,
            delete_originals: false,
            ..AppConfig::default()
        };
        let summary = process_batch(&[png, jpg], &cfg);
        assert_eq!(summary.succeeded, 2);
        assert_eq!(summary.skipped, 0);
        assert_eq!(summary.failed, 0);
        assert!(dir.path().join("photo (1).jpg").is_file());
        assert!(dir.path().join("photo (2).jpg").is_file());
    }

    #[test]
    fn readonly_file_overwrite_in_place() {
        let dir = TempWorkDir::new("readonly");
        let jpg = dir.path().join("locked.jpg");
        write_noisy_jpeg(&jpg, 300, 150, 95);

        let mut perms = fs::metadata(&jpg).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&jpg, perms).unwrap();

        let cfg = AppConfig {
            format: OutputFormat::Jpg,
            target_width: 120,
            no_upscale: true,
            quality: 90,
            delete_originals: true,
            ..AppConfig::default()
        };
        let summary = process_batch(std::slice::from_ref(&jpg), &cfg);
        assert_eq!(summary.succeeded, 1);
        assert_eq!(summary.skipped, 0);
        assert_eq!(summary.failed, 0);
        assert!(summary.bytes_after < summary.bytes_before);

        let updated = image::open(&jpg).unwrap();
        assert_eq!((updated.width(), updated.height()), (120, 60));
    }

    #[test]
    fn jpg_to_jpg_skips_when_not_smaller_and_quality_below_100() {
        let dir = TempWorkDir::new("jpg_skip");
        let jpg = dir.path().join("small.jpg");
        let jpeg = dir.path().join("small_alt.jpeg");
        write_noisy_jpeg(&jpg, 120, 120, 30);
        write_noisy_jpeg(&jpeg, 120, 120, 30);
        let orig_jpg = fs::read(&jpg).unwrap();
        let orig_jpeg = fs::read(&jpeg).unwrap();

        let compress_cfg = AppConfig {
            format: OutputFormat::Jpg,
            target_width: 1024,
            no_upscale: true,
            quality: 95,
            delete_originals: true,
            ..AppConfig::default()
        };
        let summary = process_batch(&[jpg.clone(), jpeg.clone()], &compress_cfg);
        assert_eq!(summary.succeeded, 0);
        assert_eq!(summary.skipped, 2);
        assert_eq!(summary.warnings, 0);
        assert_eq!(summary.failed, 0);
        assert_eq!(summary.bytes_before, 0);
        assert_eq!(summary.bytes_after, 0);
        assert!(summary.log_path.is_none());
        assert!(!dir.path().join("log.txt").exists());
        assert_eq!(fs::read(&jpg).unwrap(), orig_jpg);
        assert_eq!(fs::read(&jpeg).unwrap(), orig_jpeg);
        assert!(!dir.path().join("small_alt.jpg").exists());

        let convert_cfg = AppConfig {
            format: OutputFormat::Jpg,
            target_width: 1024,
            no_upscale: true,
            quality: 100,
            delete_originals: false,
            ..AppConfig::default()
        };
        let summary_full = process_batch(&[jpg.clone(), jpeg.clone()], &convert_cfg);
        assert_eq!(summary_full.succeeded, 2);
        assert_eq!(summary_full.skipped, 0);
        assert!(summary_full.bytes_after > summary_full.bytes_before);
        assert!(dir.path().join("small (1).jpg").is_file());
        assert!(dir.path().join("small_alt.jpg").is_file());
    }

    #[test]
    fn resize_rgba_fast_avoids_dark_fringe_on_transparent_edges() {
        let mut rgba = RgbaImage::new(64, 32);
        for (x, _, px) in rgba.enumerate_pixels_mut() {
            *px = if x < 32 {
                Rgba([0, 0, 0, 0])
            } else {
                Rgba([255, 0, 0, 255])
            };
        }

        let resized = resize_rgba_fast(&rgba, 31, 16);
        let mut saw_partial = false;
        for px in resized.pixels() {
            if px[3] > 20 && px[3] < 235 {
                saw_partial = true;
                assert!(px[0] >= 240, "expected bright red edge, got {:?}", px.0);
                assert!(px[1] <= 10 && px[2] <= 10);
            }
        }
        assert!(saw_partial);
    }

    #[test]
    fn parse_jpeg_dqt_quality_estimates_encoded_quality() {
        let img = RgbImage::from_pixel(64, 64, Rgb([120, 80, 200]));
        for target_q in [30u8, 75, 92] {
            let buf = encode_jpeg_rgb_to_vec(&img, target_q).unwrap();
            let estimated = parse_jpeg_dqt_quality(&mut buf.as_slice()).unwrap();
            assert!(
                estimated.abs_diff(target_q) <= 2,
                "target={target_q}, estimated={estimated}"
            );
        }
        assert_eq!(parse_jpeg_dqt_quality(&mut b"not jpeg".as_slice()), None);
    }

    #[test]
    fn jpg_to_jpg_downscale_adapts_quality_and_upscale_does_not_skip() {
        let dir = TempWorkDir::new("jpg_adaptive");
        let src = dir.path().join("heavy.jpg");
        write_noisy_jpeg(&src, 600, 600, 25);
        let orig_len = fs::metadata(&src).unwrap().len();

        let downscale_cfg = AppConfig {
            format: OutputFormat::Jpg,
            target_width: 450,
            no_upscale: true,
            quality: 95,
            delete_originals: true,
            ..AppConfig::default()
        };
        let summary = process_batch(std::slice::from_ref(&src), &downscale_cfg);
        assert_eq!(summary.succeeded, 1);
        assert_eq!(summary.skipped, 0);
        assert_eq!(summary.failed, 0);
        assert_eq!(summary.bytes_before, orig_len);
        assert!(summary.bytes_after < orig_len);
        let out_img = image::open(&src).unwrap();
        assert_eq!((out_img.width(), out_img.height()), (450, 450));

        let small = dir.path().join("small.jpg");
        write_noisy_jpeg(&small, 120, 120, 30);
        let upscale_cfg = AppConfig {
            format: OutputFormat::Jpg,
            target_width: 240,
            no_upscale: false,
            quality: 90,
            delete_originals: true,
            ..AppConfig::default()
        };
        let up_summary = process_batch(std::slice::from_ref(&small), &upscale_cfg);
        assert_eq!(up_summary.succeeded, 1);
        assert_eq!(up_summary.skipped, 0);
        let up_img = image::open(&small).unwrap();
        assert_eq!((up_img.width(), up_img.height()), (240, 240));
    }

    #[test]
    fn jpg_to_jpg_saves_when_smaller_and_tracks_bytes() {
        let dir = TempWorkDir::new("jpg_smaller");
        let src = dir.path().join("photo.jpg");
        write_noisy_jpeg(&src, 400, 400, 98);
        let orig_len = fs::metadata(&src).unwrap().len();

        let cfg = AppConfig {
            format: OutputFormat::Jpg,
            target_width: 200,
            no_upscale: true,
            quality: 75,
            delete_originals: true,
            ..AppConfig::default()
        };
        let summary = process_batch(std::slice::from_ref(&src), &cfg);
        assert_eq!(summary.succeeded, 1);
        assert_eq!(summary.skipped, 0);
        assert_eq!(summary.failed, 0);
        assert_eq!(summary.bytes_before, orig_len);
        assert!(summary.bytes_after > 0 && summary.bytes_after < orig_len);
        assert_eq!(fs::metadata(&src).unwrap().len(), summary.bytes_after);
    }

    #[test]
    fn png_to_jpg_converts_even_when_output_is_larger() {
        let dir = TempWorkDir::new("png_to_jpg_larger");
        let src = dir.path().join("tiny.png");
        write_test_png(&src, 16, 16);

        let cfg = AppConfig {
            format: OutputFormat::Jpg,
            target_width: 1024,
            no_upscale: true,
            quality: 95,
            delete_originals: false,
            ..AppConfig::default()
        };
        let summary = process_batch(std::slice::from_ref(&src), &cfg);
        assert_eq!(summary.succeeded, 1);
        assert_eq!(summary.skipped, 0);
        assert!(summary.bytes_after > summary.bytes_before);
        assert!(dir.path().join("tiny.jpg").is_file());
    }

    #[test]
    fn webp_dimension_limit_returns_error_without_panic() {
        let dir = TempWorkDir::new("webp_limit");
        let out = dir.path().join("wide.webp");
        let huge = DynamicImage::ImageRgb8(RgbImage::new(WEBP_MAX_DIMENSION + 1, 1));
        let cfg = AppConfig {
            format: OutputFormat::Webp,
            ..AppConfig::default()
        };

        let err = encode_image_to_path(&huge, &out, &cfg, ResolvedLanguage::En).unwrap_err();
        assert!(err.to_string().contains("16383"));
        assert!(!out.exists());
    }

    #[test]
    fn missing_file_writes_timestamped_log() {
        let dir = TempWorkDir::new("missing_log");
        let missing = dir.path().join("absent.png");
        let cfg = AppConfig {
            language: LanguageMode::En,
            ..AppConfig::default()
        };

        let summary = process_batch(&[missing], &cfg);
        assert_eq!(summary.succeeded, 0);
        assert_eq!(summary.failed, 1);

        let log_path = summary.log_path.expect("log_path should be set");
        let log_text = fs::read_to_string(&log_path).unwrap();
        assert!(log_text.contains("UTC]"));
        assert!(log_text.contains("absent.png"));
    }

    #[test]
    fn reserve_output_dir_avoids_existing_folder_collision() {
        let dir = TempWorkDir::new("pdf_dir");
        let pdf_path = dir.path().join("report.pdf");
        let existing = dir.path().join("report");
        fs::create_dir(&existing).unwrap();

        let reserved = Mutex::new(HashSet::new());
        let first = reserve_output_dir(&pdf_path, &reserved, ResolvedLanguage::En).unwrap();
        assert_eq!(first, dir.path().join("report (1)"));
        assert!(first.is_dir());

        let second = reserve_output_dir(&pdf_path, &reserved, ResolvedLanguage::En).unwrap();
        assert_eq!(second, dir.path().join("report (2)"));
        assert!(second.is_dir());
    }

    #[test]
    fn mixed_batch_processes_png_when_pdf_fails() {
        let dir = TempWorkDir::new("mixed_pdf");
        let png = dir.path().join("ok.png");
        let broken_pdf = dir.path().join("broken.pdf");
        write_test_png(&png, 200, 100);
        fs::write(&broken_pdf, b"not a valid pdf").unwrap();

        let cfg = AppConfig {
            format: OutputFormat::Jpg,
            target_width: 100,
            delete_originals: false,
            language: LanguageMode::En,
            ..AppConfig::default()
        };
        let summary = process_batch(&[png, broken_pdf.clone()], &cfg);
        assert_eq!(summary.total, 2);
        assert_eq!(summary.succeeded, 1);
        assert_eq!(summary.failed, 1);
        assert!(dir.path().join("ok.jpg").is_file());
        assert!(broken_pdf.is_file());
        assert!(summary.log_path.is_some());
    }

    #[test]
    fn ftyp_signature_check_skips_heif_fallback_for_plain_corrupted_files() {
        let dir = TempWorkDir::new("ftyp");
        let broken = dir.path().join("broken.jpg");
        let fake_heic = dir.path().join("sample.heic");
        let short_file = dir.path().join("short.bin");

        fs::write(&broken, b"not a valid jpeg").unwrap();
        fs::write(&fake_heic, b"\x00\x00\x00\x18ftypheic").unwrap();
        fs::write(&short_file, b"ftyp").unwrap();

        assert!(!has_ftyp_signature(&broken));
        assert!(has_ftyp_signature(&fake_heic));
        assert!(!has_ftyp_signature(&short_file));

        let cfg = AppConfig {
            language: LanguageMode::En,
            ..AppConfig::default()
        };
        let summary = process_batch(&[broken], &cfg);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.warnings, 0);
        assert!(!summary.errors[0].contains("HEIC:"));
    }

    #[test]
    fn toast_payload_defaults_warnings_when_omitted() {
        let json = r#"{"succeeded":3,"failed":0,"elapsed_ms":120,"format":"jpg","theme":"system","language":"en","log_path":null}"#;
        let payload: ToastPayload = serde_json::from_str(json).unwrap();
        assert_eq!(payload.skipped, 0);
        assert_eq!(payload.warnings, 0);
        assert_eq!(payload.mode, BatchMode::Convert);
        assert_eq!(payload.bytes_before, 0);
        assert_eq!(payload.bytes_after, 0);
    }

    #[test]
    fn compress_pdf_batch_creates_suffixed_copy_and_handles_collisions() {
        let dir = TempWorkDir::new("pdf_compress_copy");
        let src = dir.path().join("scan.pdf");
        let original = pdf_compress::tests::sample_compressible_pdf();
        fs::write(&src, &original).unwrap();

        let cfg = AppConfig {
            pdf_compress_dpi: 144,
            pdf_compress_quality: 75,
            pdf_compress_replace: false,
            language: LanguageMode::En,
            ..AppConfig::default()
        };

        let first = compress_pdf_batch(std::slice::from_ref(&src), &cfg);
        assert_eq!(first.succeeded, 1);
        assert_eq!(first.skipped, 0);
        assert_eq!(first.warnings, 0);
        assert_eq!(first.failed, 0);
        assert_eq!(first.bytes_before, original.len() as u64);
        assert!(first.bytes_after > 0 && first.bytes_after < first.bytes_before);

        let copy1 = dir.path().join("scan_144_75.pdf");
        assert!(copy1.is_file());
        assert!(fs::metadata(&copy1).unwrap().len() < original.len() as u64);
        assert_eq!(fs::read(&src).unwrap(), original);

        let second = compress_pdf_batch(std::slice::from_ref(&src), &cfg);
        assert_eq!(second.succeeded, 1);
        assert!(dir.path().join("scan_144_75 (1).pdf").is_file());
    }

    #[test]
    fn compress_pdf_batch_replaces_readonly_original_in_place() {
        let dir = TempWorkDir::new("pdf_compress_replace");
        let src = dir.path().join("locked_scan.pdf");
        let original = pdf_compress::tests::sample_compressible_pdf();
        fs::write(&src, &original).unwrap();

        let mut perms = fs::metadata(&src).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&src, perms).unwrap();

        let cfg = AppConfig {
            pdf_compress_dpi: 144,
            pdf_compress_quality: 75,
            pdf_compress_replace: true,
            language: LanguageMode::En,
            ..AppConfig::default()
        };

        let summary = compress_pdf_batch(std::slice::from_ref(&src), &cfg);
        assert_eq!(summary.succeeded, 1, "errors: {:?}", summary.errors);
        assert_eq!(summary.skipped, 0);
        assert_eq!(summary.warnings, 0);
        assert_eq!(summary.failed, 0);
        assert!(fs::metadata(&src).unwrap().len() < original.len() as u64);
        assert!(!dir.path().join("locked_scan_144_75.pdf").exists());
    }

    #[test]
    fn compress_pdf_batch_skips_non_compressible_without_log() {
        let dir = TempWorkDir::new("pdf_compress_skip");
        let src = dir.path().join("vector.pdf");
        let original = pdf_compress::tests::sample_text_only_pdf();
        fs::write(&src, &original).unwrap();

        let cfg = AppConfig {
            pdf_compress_dpi: 144,
            pdf_compress_quality: 75,
            pdf_compress_replace: false,
            language: LanguageMode::En,
            ..AppConfig::default()
        };

        let summary = compress_pdf_batch(std::slice::from_ref(&src), &cfg);
        assert_eq!(summary.succeeded, 0);
        assert_eq!(summary.skipped, 1);
        assert_eq!(summary.warnings, 0);
        assert_eq!(summary.failed, 0);
        assert!(summary.log_path.is_none());
        assert!(!dir.path().join("log.txt").exists());
        assert!(!dir.path().join("vector_144_75.pdf").exists());
        assert_eq!(fs::read(&src).unwrap(), original);
    }

    #[test]
    fn compress_pdf_batch_rejects_non_pdf_file() {
        let dir = TempWorkDir::new("pdf_compress_non_pdf");
        let png = dir.path().join("photo.png");
        write_test_png(&png, 64, 64);

        let cfg = AppConfig {
            language: LanguageMode::En,
            ..AppConfig::default()
        };
        let summary = compress_pdf_batch(&[png], &cfg);
        assert_eq!(summary.succeeded, 0);
        assert_eq!(summary.skipped, 0);
        assert_eq!(summary.warnings, 0);
        assert_eq!(summary.failed, 1);
        assert!(summary.errors[0].contains("not a PDF"));
    }

    #[test]
    fn images_to_pdf_batch_merges_in_natural_order_and_preserves_originals() {
        let dir = TempWorkDir::new("images_to_pdf_order");
        let scans = dir.path().join("Scans");
        fs::create_dir(&scans).unwrap();

        let p10 = scans.join("page_10.png");
        let p2 = scans.join("page_2.png");
        let p1 = scans.join("page_1.png");
        write_test_png(&p10, 100, 100);
        write_test_png(&p2, 200, 100);
        write_test_png(&p1, 300, 100);

        let cfg = AppConfig {
            target_width: 1024,
            no_upscale: true,
            quality: 85,
            delete_originals: true,
            language: LanguageMode::En,
            ..AppConfig::default()
        };

        let summary = images_to_pdf_batch(&[p10.clone(), p2.clone(), p1.clone()], &cfg);
        assert_eq!(summary.total, 3);
        assert_eq!(summary.succeeded, 3);
        assert_eq!(summary.failed, 0);
        assert!(summary.bytes_before > 0);
        assert!(summary.bytes_after > 0);
        assert!(summary.log_path.is_none());

        assert!(p1.is_file());
        assert!(p2.is_file());
        assert!(p10.is_file());

        let out_pdf = scans.join("Scans.pdf");
        assert!(out_pdf.is_file());
        let doc = lopdf::Document::load(&out_pdf).unwrap();
        let page_ids: Vec<_> = doc.get_pages().into_values().collect();
        assert_eq!(page_ids.len(), 3);

        let widths: Vec<f32> = page_ids
            .into_iter()
            .map(|id| {
                let page_dict = doc.get_object(id).unwrap().as_dict().unwrap();
                let media_box = page_dict.get(b"MediaBox").unwrap().as_array().unwrap();
                media_box[2].as_float().unwrap()
            })
            .collect();
        assert!(widths[0] > widths[1] && widths[1] > widths[2]);

        let second = images_to_pdf_batch(&[p1, p2], &cfg);
        assert_eq!(second.succeeded, 2);
        assert!(scans.join("Scans (1).pdf").is_file());
    }

    #[test]
    fn images_to_pdf_batch_uses_file_stem_for_single_and_logs_invalid() {
        let dir = TempWorkDir::new("images_to_pdf_single");
        let single = dir.path().join("certificate.png");
        write_test_png(&single, 160, 120);

        let cfg = AppConfig {
            language: LanguageMode::En,
            ..AppConfig::default()
        };
        let ok = images_to_pdf_batch(std::slice::from_ref(&single), &cfg);
        assert_eq!(ok.succeeded, 1);
        assert_eq!(ok.failed, 0);
        assert!(dir.path().join("certificate.pdf").is_file());

        let missing = dir.path().join("absent.jpg");
        let pdf_src = dir.path().join("already.pdf");
        fs::write(&pdf_src, b"%PDF-1.5").unwrap();
        let bad = images_to_pdf_batch(&[missing, pdf_src], &cfg);
        assert_eq!(bad.succeeded, 0);
        assert_eq!(bad.failed, 2);
        assert_eq!(bad.bytes_before, 0);
        assert_eq!(bad.bytes_after, 0);
        assert!(bad.log_path.is_some());
    }

    #[cfg(windows)]
    #[test]
    fn long_path_processing_succeeds() {
        let dir = TempWorkDir::new("longpath");
        let mut deep = dir.path().to_path_buf();
        for i in 0..8 {
            deep.push(format!("segment_{i:02}_0123456789abcdef0123456789"));
        }
        fs::create_dir_all(to_fs_path(&deep)).unwrap();

        let src = deep.join("deep_photo.png");
        assert!(src.to_string_lossy().len() > 265);
        write_test_png(&src, 320, 160);

        let cfg = AppConfig {
            format: OutputFormat::Jpg,
            target_width: 160,
            no_upscale: true,
            delete_originals: true,
            ..AppConfig::default()
        };
        let summary = process_batch(std::slice::from_ref(&src), &cfg);
        assert_eq!(summary.succeeded, 1, "errors: {:?}", summary.errors);
        assert_eq!(summary.failed, 0);

        let out = deep.join("deep_photo.jpg");
        assert!(to_fs_path(&out).is_file());
        assert!(!to_fs_path(&src).exists());
    }
}