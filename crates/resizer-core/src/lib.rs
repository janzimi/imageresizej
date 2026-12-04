pub mod config;
pub mod pdf;
pub mod pdf_compress;

use std::borrow::Cow;
use std::collections::HashSet;
use std::error::Error;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Write};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use image::codecs::avif::AvifEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageReader, Rgb, RgbImage, RgbaImage};
use libheif_rs::{ColorSpace, HeifContext, LibHeif, RgbChroma};
use pdfium_render::prelude::Pdfium;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

pub use config::{
    AppConfig, LanguageMode, OutputFormat, ResolvedLanguage, ThemeMode, detect_system_language,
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
}

#[derive(Debug, Clone)]
pub struct BatchSummary {
    pub total: usize,
    pub succeeded: usize,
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

fn resize_to_target(img: DynamicImage, target_width: u32, no_upscale: bool) -> DynamicImage {
    let w = img.width();
    let h = img.height();
    let target_w = target_width.max(1);
    if w == target_w || (no_upscale && w < target_w) {
        return img;
    }
    let new_height = (((target_w as f64 / w as f64) * h as f64).round() as u32).max(1);
    img.resize_exact(target_w, new_height, FilterType::Lanczos3)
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

fn open_any_image(file_path: &Path, lang: ResolvedLanguage) -> Result<DynamicImage, Box<dyn Error>> {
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

fn flatten_to_rgb_white(img: &DynamicImage) -> RgbImage {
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
            let encoder = JpegEncoder::new_with_quality(&mut writer, quality);
            rgb.write_with_encoder(encoder)?;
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

fn save_image_atomic(
    img: &DynamicImage,
    target_path: &Path,
    config: &AppConfig,
    lang: ResolvedLanguage,
) -> Result<(), Box<dyn Error>> {
    let parent = target_path.parent().unwrap_or_else(|| Path::new(""));
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".imageresizej_tmp_{}_{}", std::process::id(), seq));
    let fs_tmp = to_fs_path(&tmp_path);
    let fs_target = to_fs_path(target_path);

    if let Err(err) = encode_image_to_path(img, &fs_tmp, config, lang) {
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
            return Err(err.into());
        }
    }

    Ok(())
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

fn process_single(
    file_path: &Path,
    config: &AppConfig,
    lang: ResolvedLanguage,
    reserved: &Mutex<HashSet<String>>,
) -> Result<Option<String>, Box<dyn Error>> {
    if !to_fs_path(file_path).is_file() {
        return Err(tr(lang, "Файл не найден", "File not found").into());
    }

    let img = open_any_image(file_path, lang)?;
    if img.width() == 0 || img.height() == 0 {
        return Err(tr(lang, "Изображение имеет нулевой размер", "Image has zero dimensions").into());
    }

    let resized = resize_to_target(img, config.target_width, config.no_upscale);
    let new_path = reserve_output_path(file_path, config, reserved);
    save_image_atomic(&resized, &new_path, config, lang)?;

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

    Ok(warning)
}

fn process_single_pdf(
    pdfium: &Pdfium,
    file_path: &Path,
    config: &AppConfig,
    lang: ResolvedLanguage,
    reserved: &Mutex<HashSet<String>>,
) -> Result<Option<String>, String> {
    if !to_fs_path(file_path).is_file() {
        return Err(tr(lang, "Файл не найден", "File not found").to_string());
    }

    let parent = file_path.parent().unwrap_or_else(|| Path::new(""));
    let stem = file_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "document".to_string());
    let ext = config.format.extension();
    let target_w = config.target_width.max(1);

    let channel_cap = (rayon::current_num_threads() * 2).clamp(4, 16);
    let (tx, rx) = mpsc::sync_channel::<(PathBuf, DynamicImage)>(channel_cap);
    let mut output_dir: Option<PathBuf> = None;

    let pipeline_res = std::thread::scope(|scope| {
        let consumer = scope.spawn(move || {
            rx.into_iter()
                .par_bridge()
                .try_for_each(|(out_path, rendered)| -> Result<(), String> {
                    let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
                        let resized = resize_to_target(rendered, target_w, true);
                        save_image_atomic(&resized, &out_path, config, lang)
                    }));
                    match outcome {
                        Ok(Ok(())) => Ok(()),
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

    Ok(warning)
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

    let mut results: Vec<(&Path, Result<Option<String>, String>)> = image_paths
        .par_iter()
        .map(|path| {
            let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
                process_single(path, config, lang, &reserved)
            }));
            let res = match outcome {
                Ok(Ok(warning)) => Ok(warning),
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
    let mut warnings = 0;
    let mut errors = Vec::new();
    let mut log_path = None;

    for (path, res) in results {
        match res {
            Ok(warning) => {
                succeeded += 1;
                if let Some(warn_msg) = warning {
                    warnings += 1;
                    let written = append_log_entry(path, &warn_msg, true, lang);
                    if log_path.is_none() {
                        log_path = written;
                    }
                }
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
        failed: errors.len(),
        warnings,
        bytes_before: 0,
        bytes_after: 0,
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
    Skipped(String),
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
        pdf_compress::PdfCompressOutcome::NotSmaller { .. } => Ok(
            PdfCompressFileOutcome::Skipped(
                tr(
                    lang,
                    "Не удалось уменьшить размер PDF (файл оставлен без изменений)",
                    "Could not reduce PDF size (file left unchanged)",
                )
                .to_string(),
            ),
        ),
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
    let mut warnings = 0;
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
            Ok(PdfCompressFileOutcome::Skipped(warn_msg)) => {
                warnings += 1;
                let written = append_log_entry(path, &warn_msg, true, lang);
                if log_path.is_none() {
                    log_path = written;
                }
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
        failed: errors.len(),
        warnings,
        bytes_before,
        bytes_after,
        elapsed: start.elapsed(),
        errors,
        log_path,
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
        assert_eq!(summary.failed, 0);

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
        RgbImage::from_pixel(100, 100, Rgb([10, 20, 30]))
            .save(&jpg)
            .unwrap();

        let cfg = AppConfig {
            format: OutputFormat::Jpg,
            delete_originals: false,
            ..AppConfig::default()
        };
        let summary = process_batch(&[png, jpg], &cfg);
        assert_eq!(summary.succeeded, 2);
        assert_eq!(summary.failed, 0);
        assert!(dir.path().join("photo (1).jpg").is_file());
        assert!(dir.path().join("photo (2).jpg").is_file());
    }

    #[test]
    fn readonly_file_overwrite_in_place() {
        let dir = TempWorkDir::new("readonly");
        let jpg = dir.path().join("locked.jpg");
        RgbImage::from_pixel(300, 150, Rgb([80, 90, 100]))
            .save(&jpg)
            .unwrap();

        let mut perms = fs::metadata(&jpg).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&jpg, perms).unwrap();

        let cfg = AppConfig {
            format: OutputFormat::Jpg,
            target_width: 120,
            no_upscale: true,
            delete_originals: true,
            ..AppConfig::default()
        };
        let summary = process_batch(std::slice::from_ref(&jpg), &cfg);
        assert_eq!(summary.succeeded, 1);
        assert_eq!(summary.failed, 0);

        let updated = image::open(&jpg).unwrap();
        assert_eq!((updated.width(), updated.height()), (120, 60));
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
        assert_eq!(summary.warnings, 0);
        assert_eq!(summary.failed, 0);
        assert!(fs::metadata(&src).unwrap().len() < original.len() as u64);
        assert!(!dir.path().join("locked_scan_144_75.pdf").exists());
    }

    #[test]
    fn compress_pdf_batch_skips_non_compressible_with_warning_and_log() {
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
        assert_eq!(summary.warnings, 1);
        assert_eq!(summary.failed, 0);
        assert!(!dir.path().join("vector_144_75.pdf").exists());
        assert_eq!(fs::read(&src).unwrap(), original);

        let log_path = summary.log_path.expect("log_path should be set");
        let log_text = fs::read_to_string(&log_path).unwrap();
        assert!(log_text.contains("Warning for file"));
        assert!(log_text.contains("vector.pdf"));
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
        assert_eq!(summary.warnings, 0);
        assert_eq!(summary.failed, 1);
        assert!(summary.errors[0].contains("not a PDF"));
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