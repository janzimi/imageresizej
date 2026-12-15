use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

static CONFIG_TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    Jpg,
    Png,
    Webp,
    Avif,
}

impl OutputFormat {
    pub fn extension(self) -> &'static str {
        match self {
            OutputFormat::Jpg => "jpg",
            OutputFormat::Png => "png",
            OutputFormat::Webp => "webp",
            OutputFormat::Avif => "avif",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResizeMode {
    #[default]
    Width,
    MaxSide,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LanguageMode {
    #[default]
    Auto,
    Ru,
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResolvedLanguage {
    Ru,
    En,
}

#[cfg(windows)]
pub fn detect_system_language() -> ResolvedLanguage {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }

    let lang_id = unsafe { GetUserDefaultUILanguage() };
    if (lang_id & 0x03FF) == 0x19 {
        ResolvedLanguage::Ru
    } else {
        ResolvedLanguage::En
    }
}

#[cfg(any(not(windows), test))]
fn detect_locale_from_env<F>(get_var: F) -> ResolvedLanguage
where
    F: Fn(&str) -> Option<String>,
{
    let parse_tag = |tag: &str| {
        if tag.trim().to_ascii_lowercase().starts_with("ru") {
            ResolvedLanguage::Ru
        } else {
            ResolvedLanguage::En
        }
    };

    if let Some(lc_all) = get_var("LC_ALL").filter(|v| !v.trim().is_empty()) {
        return parse_tag(&lc_all);
    }

    if let Some(language) = get_var("LANGUAGE")
        && let Some(first) = language.split(':').map(str::trim).find(|s| !s.is_empty())
    {
        return parse_tag(first);
    }

    for key in ["LC_MESSAGES", "LANG"] {
        if let Some(val) = get_var(key).filter(|v| !v.trim().is_empty()) {
            return parse_tag(&val);
        }
    }

    ResolvedLanguage::En
}

#[cfg(not(windows))]
pub fn detect_system_language() -> ResolvedLanguage {
    detect_locale_from_env(|key| std::env::var(key).ok())
}

impl LanguageMode {
    pub fn resolve(self) -> ResolvedLanguage {
        match self {
            LanguageMode::Auto => detect_system_language(),
            LanguageMode::Ru => ResolvedLanguage::Ru,
            LanguageMode::En => ResolvedLanguage::En,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub format: OutputFormat,
    pub target_width: u32,
    pub resize_mode: ResizeMode,
    pub no_upscale: bool,
    pub quality: u8,
    pub delete_originals: bool,
    pub pdf_multipage_folder: bool,
    pub delete_pdf_originals: bool,
    pub pdf_compress_dpi: u32,
    pub pdf_compress_quality: u8,
    pub pdf_compress_replace: bool,
    pub enable_images_to_pdf: bool,
    pub images_to_pdf_use_originals: bool,
    pub theme: ThemeMode,
    pub language: LanguageMode,
    pub show_notifications: bool,
    pub hint_dismissed: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            format: OutputFormat::Jpg,
            target_width: 1024,
            resize_mode: ResizeMode::Width,
            no_upscale: true,
            quality: 90,
            delete_originals: true,
            pdf_multipage_folder: true,
            delete_pdf_originals: false,
            pdf_compress_dpi: 144,
            pdf_compress_quality: 75,
            pdf_compress_replace: false,
            enable_images_to_pdf: true,
            images_to_pdf_use_originals: false,
            theme: ThemeMode::System,
            language: LanguageMode::Auto,
            show_notifications: true,
            hint_dismissed: false,
        }
    }
}

impl AppConfig {
    pub fn resolved_language(&self) -> ResolvedLanguage {
        self.language.resolve()
    }

    pub fn normalized(mut self) -> Self {
        self.target_width = self.target_width.max(1);
        self.quality = self.quality.clamp(1, 100);
        self.pdf_compress_dpi = self.pdf_compress_dpi.clamp(36, 600);
        self.pdf_compress_quality = self.pdf_compress_quality.clamp(1, 100);
        self
    }

    pub fn config_path() -> PathBuf {
        if let Some(dirs) = ProjectDirs::from("", "", "ImageResizerJ") {
            dirs.config_dir().join("config.json")
        } else {
            PathBuf::from("config.json")
        }
    }

    pub fn webview_data_dir(subdir: &str) -> PathBuf {
        let base = if let Some(dirs) = ProjectDirs::from("", "", "ImageResizerJ") {
            dirs.data_local_dir().to_path_buf()
        } else {
            std::env::temp_dir().join("ImageResizerJ")
        };
        let dir = base.join(subdir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    pub fn load_or_create() -> Self {
        Self::load_or_create_at(&Self::config_path())
    }

    pub fn load_or_create_at(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(text) => {
                let clean = text.strip_prefix('\u{feff}').unwrap_or(&text);
                serde_json::from_str::<AppConfig>(clean)
                    .map(AppConfig::normalized)
                    .unwrap_or_default()
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let default_cfg = Self::default();
                let _ = default_cfg.save_to(path);
                default_cfg
            }
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> io::Result<()> {
        self.save_to(&Self::config_path())
    }

    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let normalized = self.clone().normalized();
        let json = serde_json::to_string_pretty(&normalized)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config.json");
        let seq = CONFIG_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".{file_name}.tmp.{}.{seq}", std::process::id());
        let tmp_path = match path.parent() {
            Some(parent) => parent.join(tmp_name),
            None => PathBuf::from(tmp_name),
        };

        if let Err(err) = fs::write(&tmp_path, json) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        if let Err(err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_DIR_COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct TestDir {
        path: PathBuf,
    }

    impl TestDir {
        fn new(label: &str) -> Self {
            let seq = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "imageresizej_cfg_test_{}_{}_{}",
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

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn load_or_create_writes_default_when_missing() {
        let dir = TestDir::new("missing");
        let cfg_path = dir.path().join("nested").join("config.json");

        let cfg = AppConfig::load_or_create_at(&cfg_path);
        assert_eq!(cfg, AppConfig::default());
        assert!(cfg_path.is_file());

        let reloaded = AppConfig::load_or_create_at(&cfg_path);
        assert_eq!(reloaded, AppConfig::default());
    }

    #[test]
    fn load_or_create_preserves_corrupted_file() {
        let dir = TestDir::new("corrupted");
        let cfg_path = dir.path().join("config.json");
        let broken = "{ not valid json";
        fs::write(&cfg_path, broken).unwrap();

        let cfg = AppConfig::load_or_create_at(&cfg_path);
        assert_eq!(cfg, AppConfig::default());
        assert_eq!(fs::read_to_string(&cfg_path).unwrap(), broken);
    }

    #[test]
    fn load_or_create_normalizes_bounds_and_strips_bom() {
        let dir = TestDir::new("normalize");
        let cfg_path = dir.path().join("config.json");
        fs::write(&cfg_path, "\u{feff}{\"target_width\": 0, \"quality\": 250}").unwrap();

        let cfg = AppConfig::load_or_create_at(&cfg_path);
        assert_eq!(cfg.target_width, 1);
        assert_eq!(cfg.quality, 100);

        fs::write(&cfg_path, "{\"quality\": 0}").unwrap();
        let cfg_low = AppConfig::load_or_create_at(&cfg_path);
        assert_eq!(cfg_low.quality, 1);
    }

    #[test]
    fn save_to_replaces_atomically_without_temp_leftovers() {
        let dir = TestDir::new("atomic");
        let cfg_path = dir.path().join("config.json");

        let first = AppConfig {
            format: OutputFormat::Png,
            target_width: 800,
            quality: 85,
            ..AppConfig::default()
        };
        first.save_to(&cfg_path).unwrap();

        let second = AppConfig {
            format: OutputFormat::Avif,
            target_width: 1920,
            quality: 120,
            hint_dismissed: true,
            ..AppConfig::default()
        };
        second.save_to(&cfg_path).unwrap();

        let loaded = AppConfig::load_or_create_at(&cfg_path);
        assert_eq!(loaded.format, OutputFormat::Avif);
        assert_eq!(loaded.target_width, 1920);
        assert_eq!(loaded.quality, 100);
        assert!(loaded.hint_dismissed);

        let entries: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0], "config.json");
    }

    #[test]
    fn partial_json_uses_serde_defaults() {
        let dir = TestDir::new("partial");
        let cfg_path = dir.path().join("config.json");
        fs::write(&cfg_path, "{\"format\": \"webp\"}").unwrap();

        let cfg = AppConfig::load_or_create_at(&cfg_path);
        assert_eq!(cfg.format, OutputFormat::Webp);
        assert_eq!(cfg.target_width, 1024);
        assert_eq!(cfg.resize_mode, ResizeMode::Width);
        assert_eq!(cfg.quality, 90);
        assert!(cfg.no_upscale);
        assert!(cfg.delete_originals);
        assert!(cfg.pdf_multipage_folder);
        assert!(!cfg.delete_pdf_originals);
        assert_eq!(cfg.pdf_compress_dpi, 144);
        assert_eq!(cfg.pdf_compress_quality, 75);
        assert!(!cfg.pdf_compress_replace);
        assert!(cfg.enable_images_to_pdf);
        assert!(!cfg.images_to_pdf_use_originals);
    }

    #[test]
    fn pdf_compress_bounds_are_normalized() {
        let dir = TestDir::new("pdf_compress_bounds");
        let cfg_path = dir.path().join("config.json");

        fs::write(
            &cfg_path,
            "{\"pdf_compress_dpi\": 0, \"pdf_compress_quality\": 0}",
        )
        .unwrap();
        let low = AppConfig::load_or_create_at(&cfg_path);
        assert_eq!(low.pdf_compress_dpi, 36);
        assert_eq!(low.pdf_compress_quality, 1);

        fs::write(
            &cfg_path,
            "{\"pdf_compress_dpi\": 2400, \"pdf_compress_quality\": 250, \"pdf_compress_replace\": true}",
        )
        .unwrap();
        let high = AppConfig::load_or_create_at(&cfg_path);
        assert_eq!(high.pdf_compress_dpi, 600);
        assert_eq!(high.pdf_compress_quality, 100);
        assert!(high.pdf_compress_replace);
    }

    #[test]
    fn resize_mode_roundtrips_max_side() {
        let dir = TestDir::new("resize_mode");
        let cfg_path = dir.path().join("config.json");
        let cfg = AppConfig {
            resize_mode: ResizeMode::MaxSide,
            ..AppConfig::default()
        };
        cfg.save_to(&cfg_path).unwrap();

        let loaded = AppConfig::load_or_create_at(&cfg_path);
        assert_eq!(loaded.resize_mode, ResizeMode::MaxSide);
    }

    #[test]
    fn images_to_pdf_options_roundtrip() {
        let dir = TestDir::new("images_to_pdf_opts");
        let cfg_path = dir.path().join("config.json");
        let cfg = AppConfig {
            enable_images_to_pdf: false,
            images_to_pdf_use_originals: true,
            ..AppConfig::default()
        };
        cfg.save_to(&cfg_path).unwrap();

        let loaded = AppConfig::load_or_create_at(&cfg_path);
        assert!(!loaded.enable_images_to_pdf);
        assert!(loaded.images_to_pdf_use_originals);
    }

    #[test]
    fn detect_locale_respects_kde_language_list() {
        let kde_ru = |k: &str| match k {
            "LANGUAGE" => Some("ru_RU:en_US".to_string()),
            "LANG" => Some("en_US.UTF-8".to_string()),
            _ => None,
        };
        assert_eq!(detect_locale_from_env(kde_ru), ResolvedLanguage::Ru);

        let lc_all_override = |k: &str| match k {
            "LC_ALL" => Some("C.UTF-8".to_string()),
            "LANGUAGE" => Some("ru_RU:en_US".to_string()),
            _ => None,
        };
        assert_eq!(detect_locale_from_env(lc_all_override), ResolvedLanguage::En);
    }
}