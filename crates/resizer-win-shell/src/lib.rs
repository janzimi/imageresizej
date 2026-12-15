#![cfg(windows)]

use std::ffi::{OsString, c_void};
use std::fs;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use windows::Win32::Foundation::{
    BOOL, CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_INVALIDARG, E_NOTIMPL, E_OUTOFMEMORY,
    E_POINTER, HMODULE, S_FALSE, S_OK, TRUE,
};
use windows::Win32::System::Com::{
    CoTaskMemAlloc, CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl,
};
use windows::Win32::System::LibraryLoader::{DisableThreadLibraryCalls, GetModuleFileNameW};
use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows::Win32::UI::Shell::{
    IEnumExplorerCommand, IEnumExplorerCommand_Impl, IExplorerCommand, IExplorerCommand_Impl,
    IShellItemArray, SIGDN_FILESYSPATH, SIGDN_PARENTRELATIVEPARSING,
};
use windows::core::{GUID, HRESULT, IUnknown, Interface, PWSTR, Result, implement};

const CLSID_IMAGE_RESIZER_J: GUID = GUID::from_u128(0x7d4b3c9e_5a1f_4e82_9b6a_3c8d1f2e4a50);
const CLSID_PDF_COMPRESS_J: GUID = GUID::from_u128(0x7d4b3c9e_5a1f_4e82_9b6a_3c8d1f2e4a51);
const CLSID_PDF_MENU_J: GUID = GUID::from_u128(0x7d4b3c9e_5a1f_4e82_9b6a_3c8d1f2e4a52);
const CLSID_IMAGES_TO_PDF_J: GUID = GUID::from_u128(0x7d4b3c9e_5a1f_4e82_9b6a_3c8d1f2e4a53);
const CLSID_IMAGE_MENU_J: GUID = GUID::from_u128(0x7d4b3c9e_5a1f_4e82_9b6a_3c8d1f2e4a54);

const ECF_DEFAULT: u32 = 0;
const ECF_HASSUBCOMMANDS: u32 = 0x0000_0001;
const ECS_ENABLED: u32 = 0;
const ECS_HIDDEN: u32 = 2;

static DLL_HMODULE: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_OBJECTS: AtomicUsize = AtomicUsize::new(0);
static SERVER_LOCKS: AtomicUsize = AtomicUsize::new(0);
static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommandKind {
    Convert,
    CompressPdf,
    PdfMenu,
    ImagesToPdf,
    ImageMenu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectionKind {
    Empty,
    PdfOnly,
    ImagesOnly,
    Mixed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MenuConfig {
    format: &'static str,
    target_width: u32,
    max_side: bool,
    quality: u8,
    pdf_compress_dpi: u32,
    pdf_compress_quality: u8,
    enable_images_to_pdf: bool,
    images_to_pdf_use_originals: bool,
    is_ru: bool,
}

fn decrement_saturated(counter: &AtomicUsize) {
    let _ = counter.try_update(Ordering::AcqRel, Ordering::Acquire, |val| val.checked_sub(1));
}

fn detect_system_is_ru() -> bool {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }

    (unsafe { GetUserDefaultUILanguage() } & 0x03FF) == 0x19
}

fn extract_json_string<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let mut rest = json.strip_prefix('\u{feff}').unwrap_or(json);
    while let Some(pos) = rest.find(&needle) {
        rest = &rest[pos + needle.len()..];
        let Some(after_colon) = rest.trim_start().strip_prefix(':') else {
            continue;
        };
        let Some(after_quote) = after_colon.trim_start().strip_prefix('"') else {
            continue;
        };
        let end = after_quote.find('"')?;
        return Some(&after_quote[..end]);
    }
    None
}

fn extract_json_u32(json: &str, key: &str) -> Option<u32> {
    let needle = format!("\"{key}\"");
    let mut rest = json.strip_prefix('\u{feff}').unwrap_or(json);
    while let Some(pos) = rest.find(&needle) {
        rest = &rest[pos + needle.len()..];
        let Some(after_colon) = rest.trim_start().strip_prefix(':') else {
            continue;
        };
        let trimmed = after_colon.trim_start();
        let digits_len = trimmed
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digits_len == 0 {
            continue;
        }
        if let Some(next) = trimmed.as_bytes().get(digits_len)
            && !matches!(next, b',' | b'}' | b' ' | b'\t' | b'\r' | b'\n')
        {
            continue;
        }
        if let Ok(val) = trimmed[..digits_len].parse::<u32>() {
            return Some(val);
        }
    }
    None
}

fn extract_json_bool(json: &str, key: &str) -> Option<bool> {
    let needle = format!("\"{key}\"");
    let mut rest = json.strip_prefix('\u{feff}').unwrap_or(json);
    while let Some(pos) = rest.find(&needle) {
        rest = &rest[pos + needle.len()..];
        let Some(after_colon) = rest.trim_start().strip_prefix(':') else {
            continue;
        };
        let trimmed = after_colon.trim_start();
        if let Some(after_val) = trimmed.strip_prefix("true")
            && after_val
                .as_bytes()
                .first()
                .is_none_or(|b| matches!(b, b',' | b'}' | b' ' | b'\t' | b'\r' | b'\n'))
        {
            return Some(true);
        }
        if let Some(after_val) = trimmed.strip_prefix("false")
            && after_val
                .as_bytes()
                .first()
                .is_none_or(|b| matches!(b, b',' | b'}' | b' ' | b'\t' | b'\r' | b'\n'))
        {
            return Some(false);
        }
    }
    None
}

fn normalize_format_label(raw: &str) -> &'static str {
    if raw.eq_ignore_ascii_case("png") {
        "PNG"
    } else if raw.eq_ignore_ascii_case("webp") {
        "WebP"
    } else if raw.eq_ignore_ascii_case("avif") {
        "AVIF"
    } else {
        "JPG"
    }
}

fn parse_menu_config(json: Option<&str>, system_is_ru: bool) -> MenuConfig {
    let text = json.unwrap_or("");
    let is_ru = match extract_json_string(text, "language") {
        Some(lang) if lang.eq_ignore_ascii_case("ru") => true,
        Some(lang) if lang.eq_ignore_ascii_case("en") => false,
        _ => system_is_ru,
    };

    let format = extract_json_string(text, "format")
        .map(normalize_format_label)
        .unwrap_or("JPG");
    let target_width = extract_json_u32(text, "target_width")
        .unwrap_or(1024)
        .max(1);
    let max_side = extract_json_string(text, "resize_mode")
        .is_some_and(|mode| mode.eq_ignore_ascii_case("max_side"));
    let quality = extract_json_u32(text, "quality")
        .unwrap_or(90)
        .clamp(1, 100) as u8;
    let pdf_compress_dpi = extract_json_u32(text, "pdf_compress_dpi")
        .unwrap_or(144)
        .clamp(36, 600);
    let pdf_compress_quality = extract_json_u32(text, "pdf_compress_quality")
        .unwrap_or(75)
        .clamp(1, 100) as u8;
    let enable_images_to_pdf = extract_json_bool(text, "enable_images_to_pdf").unwrap_or(true);
    let images_to_pdf_use_originals =
        extract_json_bool(text, "images_to_pdf_use_originals").unwrap_or(false);

    MenuConfig {
        format,
        target_width,
        max_side,
        quality,
        pdf_compress_dpi,
        pdf_compress_quality,
        enable_images_to_pdf,
        images_to_pdf_use_originals,
        is_ru,
    }
}

fn load_menu_config() -> MenuConfig {
    let text = std::env::var_os("APPDATA").and_then(|appdata| {
        let cfg_path = PathBuf::from(appdata)
            .join("ImageResizerJ")
            .join("config")
            .join("config.json");
        fs::read_to_string(cfg_path).ok()
    });
    parse_menu_config(text.as_deref(), detect_system_is_ru())
}

fn format_size_label(cfg: &MenuConfig) -> String {
    if cfg.max_side {
        format!("≤{}px", cfg.target_width)
    } else {
        format!("{}px", cfg.target_width)
    }
}

fn format_convert_title(cfg: &MenuConfig, pdf_only: bool) -> String {
    let has_compression = cfg.format != "PNG" && cfg.quality < 100;
    let size_label = format_size_label(cfg);
    if pdf_only {
        if has_compression {
            format!("PDF → {} · {size_label} · {}%", cfg.format, cfg.quality)
        } else {
            format!("PDF → {} · {size_label}", cfg.format)
        }
    } else if has_compression {
        let prefix = if cfg.is_ru {
            "Сжать в"
        } else {
            "Compress to"
        };
        format!("{prefix} {} · {size_label} · {}%", cfg.format, cfg.quality)
    } else {
        let prefix = if cfg.is_ru {
            "Конвертировать в"
        } else {
            "Convert to"
        };
        format!("{prefix} {} · {size_label}", cfg.format)
    }
}

fn format_pdf_compress_title(cfg: &MenuConfig) -> String {
    let prefix = if cfg.is_ru {
        "Сжать PDF"
    } else {
        "Compress PDF"
    };
    format!("{prefix} · {} DPI · {}%", cfg.pdf_compress_dpi, cfg.pdf_compress_quality)
}

fn format_images_to_pdf_title(cfg: &MenuConfig) -> String {
    let prefix = if cfg.is_ru {
        "Собрать в PDF"
    } else {
        "Merge to PDF"
    };
    if cfg.images_to_pdf_use_originals {
        let orig = if cfg.is_ru { "оригиналы" } else { "originals" };
        return format!("{prefix} · {orig}");
    }
    let size_label = format_size_label(cfg);
    if cfg.quality < 100 {
        format!("{prefix} · {size_label} · {}%", cfg.quality)
    } else {
        format!("{prefix} · {size_label}")
    }
}

fn alloc_pwstr(text: &str) -> Result<PWSTR> {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len() * std::mem::size_of::<u16>();
    let ptr = unsafe { CoTaskMemAlloc(byte_len) } as *mut u16;
    if ptr.is_null() {
        return Err(E_OUTOFMEMORY.into());
    }
    unsafe {
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
    }
    Ok(PWSTR(ptr))
}

unsafe fn take_co_task_os_string(pwstr: PWSTR) -> Option<OsString> {
    if pwstr.is_null() {
        return None;
    }
    let wide = unsafe { pwstr.as_wide() };
    let text = OsString::from_wide(wide);
    unsafe { CoTaskMemFree(Some(pwstr.0 as *const c_void)) };
    Some(text)
}

fn dll_dir() -> Option<PathBuf> {
    let raw = DLL_HMODULE.load(Ordering::Acquire);
    if raw == 0 {
        return None;
    }
    let hmod = HMODULE(raw as *mut c_void);
    let mut buf = [0u16; 1024];
    let len = unsafe { GetModuleFileNameW(hmod, &mut buf) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let path = PathBuf::from(OsString::from_wide(&buf[..len]));
    path.parent().map(Path::to_path_buf)
}

fn is_pdf_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
}

fn classify_selection(psiitemarray: Option<&IShellItemArray>) -> SelectionKind {
    let Some(items) = psiitemarray else {
        return SelectionKind::Empty;
    };
    let Ok(count) = (unsafe { items.GetCount() }) else {
        return SelectionKind::Empty;
    };
    if count == 0 {
        return SelectionKind::Empty;
    }

    let mut has_pdf = false;
    let mut has_other = false;
    let limit = count.min(256);
    for i in 0..limit {
        let Ok(item) = (unsafe { items.GetItemAt(i) }) else {
            return SelectionKind::Empty;
        };
        let Ok(pwstr) = (unsafe { item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING) }) else {
            return SelectionKind::Empty;
        };
        let Some(name) = (unsafe { take_co_task_os_string(pwstr) }) else {
            return SelectionKind::Empty;
        };
        if is_pdf_name(&name.to_string_lossy()) {
            has_pdf = true;
        } else {
            has_other = true;
        }
        if has_pdf && has_other {
            return SelectionKind::Mixed;
        }
    }

    match (has_pdf, has_other) {
        (true, false) => SelectionKind::PdfOnly,
        (false, true) => SelectionKind::ImagesOnly,
        (true, true) => SelectionKind::Mixed,
        (false, false) => SelectionKind::Empty,
    }
}

fn command_state(kind: CommandKind, selection: SelectionKind, enable_images_to_pdf: bool) -> u32 {
    match (kind, selection) {
        (CommandKind::CompressPdf, SelectionKind::ImagesOnly | SelectionKind::Mixed) => ECS_HIDDEN,
        (CommandKind::ImagesToPdf, _) if !enable_images_to_pdf => ECS_HIDDEN,
        (CommandKind::ImagesToPdf, SelectionKind::PdfOnly | SelectionKind::Mixed) => ECS_HIDDEN,
        _ => ECS_ENABLED,
    }
}

fn command_flags(kind: CommandKind, enable_images_to_pdf: bool) -> u32 {
    match kind {
        CommandKind::PdfMenu => ECF_HASSUBCOMMANDS,
        CommandKind::ImageMenu if enable_images_to_pdf => ECF_HASSUBCOMMANDS,
        _ => ECF_DEFAULT,
    }
}

#[implement(IEnumExplorerCommand)]
struct EnumExplorerCommands {
    commands: [CommandKind; 2],
    index: AtomicUsize,
}

impl EnumExplorerCommands {
    fn new(commands: [CommandKind; 2], start_index: usize) -> Self {
        ACTIVE_OBJECTS.fetch_add(1, Ordering::Relaxed);
        Self {
            commands,
            index: AtomicUsize::new(start_index.min(2)),
        }
    }
}

impl Drop for EnumExplorerCommands {
    fn drop(&mut self) {
        decrement_saturated(&ACTIVE_OBJECTS);
    }
}

impl IEnumExplorerCommand_Impl for EnumExplorerCommands_Impl {
    fn Next(
        &self,
        celt: u32,
        puicommand: *mut Option<IExplorerCommand>,
        pceltfetched: *mut u32,
    ) -> HRESULT {
        if puicommand.is_null() {
            return E_POINTER;
        }
        if celt > 1 && pceltfetched.is_null() {
            return E_INVALIDARG;
        }

        let mut fetched = 0u32;
        while fetched < celt {
            let idx = self.index.load(Ordering::Relaxed);
            if idx >= self.commands.len() {
                break;
            }
            if self
                .index
                .compare_exchange(idx, idx + 1, Ordering::AcqRel, Ordering::Relaxed)
                .is_err()
            {
                continue;
            }
            let cmd: IExplorerCommand = ImageResizerCommand::new(self.commands[idx]).into();
            unsafe {
                std::ptr::write(puicommand.add(fetched as usize), Some(cmd));
            }
            fetched += 1;
        }

        if !pceltfetched.is_null() {
            unsafe { *pceltfetched = fetched };
        }

        if fetched == celt { S_OK } else { S_FALSE }
    }

    fn Skip(&self, celt: u32) -> Result<()> {
        let len = self.commands.len();
        let mut cur = self.index.load(Ordering::Relaxed);
        loop {
            let next = cur.saturating_add(celt as usize).min(len);
            match self
                .index
                .compare_exchange(cur, next, Ordering::AcqRel, Ordering::Relaxed)
            {
                Ok(_) => return Ok(()),
                Err(actual) => cur = actual,
            }
        }
    }

    fn Reset(&self) -> Result<()> {
        self.index.store(0, Ordering::Release);
        Ok(())
    }

    fn Clone(&self) -> Result<IEnumExplorerCommand> {
        let idx = self.index.load(Ordering::Acquire);
        Ok(EnumExplorerCommands::new(self.commands, idx).into())
    }
}

#[implement(IExplorerCommand)]
struct ImageResizerCommand {
    kind: CommandKind,
}

impl ImageResizerCommand {
    fn new(kind: CommandKind) -> Self {
        ACTIVE_OBJECTS.fetch_add(1, Ordering::Relaxed);
        Self { kind }
    }
}

impl Drop for ImageResizerCommand {
    fn drop(&mut self) {
        decrement_saturated(&ACTIVE_OBJECTS);
    }
}

impl IExplorerCommand_Impl for ImageResizerCommand_Impl {
    fn GetTitle(&self, psiitemarray: Option<&IShellItemArray>) -> Result<PWSTR> {
        let title = match self.kind {
            CommandKind::PdfMenu => "ImageResizerJ".to_string(),
            CommandKind::ImageMenu => {
                let cfg = load_menu_config();
                if cfg.enable_images_to_pdf {
                    "ImageResizerJ".to_string()
                } else {
                    let pdf_only = classify_selection(psiitemarray) == SelectionKind::PdfOnly;
                    format_convert_title(&cfg, pdf_only)
                }
            }
            CommandKind::Convert => {
                let cfg = load_menu_config();
                let pdf_only = classify_selection(psiitemarray) == SelectionKind::PdfOnly;
                format_convert_title(&cfg, pdf_only)
            }
            CommandKind::CompressPdf => {
                let cfg = load_menu_config();
                format_pdf_compress_title(&cfg)
            }
            CommandKind::ImagesToPdf => {
                let cfg = load_menu_config();
                format_images_to_pdf_title(&cfg)
            }
        };
        alloc_pwstr(&title)
    }

    fn GetIcon(&self, _psiitemarray: Option<&IShellItemArray>) -> Result<PWSTR> {
        if let Some(dir) = dll_dir() {
            let icon_ref = match self.kind {
                CommandKind::PdfMenu => {
                    let menu_ico = dir.join("icon-pdf-menu.ico");
                    let pdf_ico = dir.join("icon-pdf.ico");
                    if menu_ico.is_file() {
                        format!("{},0", menu_ico.display())
                    } else if pdf_ico.is_file() {
                        format!("{},0", pdf_ico.display())
                    } else {
                        format!("{},0", dir.join("imageresizej.exe").display())
                    }
                }
                CommandKind::CompressPdf | CommandKind::ImagesToPdf => {
                    let pdf_ico = dir.join("icon-pdf.ico");
                    if pdf_ico.is_file() {
                        format!("{},0", pdf_ico.display())
                    } else {
                        format!("{},0", dir.join("imageresizej.exe").display())
                    }
                }
                CommandKind::Convert | CommandKind::ImageMenu => {
                    format!("{},0", dir.join("imageresizej.exe").display())
                }
            };
            return alloc_pwstr(&icon_ref);
        }
        Err(E_NOTIMPL.into())
    }

    fn GetToolTip(&self, psiitemarray: Option<&IShellItemArray>) -> Result<PWSTR> {
        let cfg = load_menu_config();
        let tip = match self.kind {
            CommandKind::PdfMenu => {
                if cfg.is_ru {
                    "Конвертировать или сжать PDF с ImageResizerJ"
                } else {
                    "Convert or compress PDF with ImageResizerJ"
                }
            }
            CommandKind::ImageMenu if cfg.enable_images_to_pdf => {
                if cfg.is_ru {
                    "Сжать изображения или собрать их в PDF с ImageResizerJ"
                } else {
                    "Resize images or merge them into PDF with ImageResizerJ"
                }
            }
            CommandKind::CompressPdf => {
                if cfg.is_ru {
                    "Сжать PDF-документы с сохранением выделяемого текста"
                } else {
                    "Compress PDF documents while preserving selectable text"
                }
            }
            CommandKind::ImagesToPdf => {
                if cfg.is_ru {
                    "Объединить выбранные изображения в один PDF-документ"
                } else {
                    "Merge selected images into a single PDF document"
                }
            }
            CommandKind::Convert | CommandKind::ImageMenu => {
                let pdf_only = classify_selection(psiitemarray) == SelectionKind::PdfOnly;
                match (cfg.is_ru, pdf_only) {
                    (true, true) => "Сохранить страницы PDF как сжатые изображения",
                    (true, false) => "Уменьшить и конвертировать выделенные изображения и PDF",
                    (false, true) => "Convert PDF pages into compressed images",
                    (false, false) => "Resize and convert selected images and PDFs",
                }
            }
        };
        alloc_pwstr(tip)
    }

    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(match self.kind {
            CommandKind::Convert => CLSID_IMAGE_RESIZER_J,
            CommandKind::CompressPdf => CLSID_PDF_COMPRESS_J,
            CommandKind::PdfMenu => CLSID_PDF_MENU_J,
            CommandKind::ImagesToPdf => CLSID_IMAGES_TO_PDF_J,
            CommandKind::ImageMenu => CLSID_IMAGE_MENU_J,
        })
    }

    fn GetState(&self, psiitemarray: Option<&IShellItemArray>, _foktobeslow: BOOL) -> Result<u32> {
        match self.kind {
            CommandKind::CompressPdf => Ok(command_state(
                self.kind,
                classify_selection(psiitemarray),
                true,
            )),
            CommandKind::ImagesToPdf => {
                let enabled = load_menu_config().enable_images_to_pdf;
                Ok(command_state(
                    self.kind,
                    classify_selection(psiitemarray),
                    enabled,
                ))
            }
            _ => Ok(ECS_ENABLED),
        }
    }

    fn Invoke(
        &self,
        psiitemarray: Option<&IShellItemArray>,
        _pbc: Option<&IBindCtx>,
    ) -> Result<()> {
        if self.kind == CommandKind::PdfMenu {
            return Ok(());
        }
        if self.kind == CommandKind::ImageMenu && load_menu_config().enable_images_to_pdf {
            return Ok(());
        }

        let Some(items) = psiitemarray else {
            return Ok(());
        };
        let count = unsafe { items.GetCount()? };
        if count == 0 {
            return Ok(());
        }

        let mut paths = Vec::with_capacity(count as usize);
        for i in 0..count {
            let item = unsafe { items.GetItemAt(i)? };
            if let Ok(pwstr) = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }
                && let Some(os_path) = unsafe { take_co_task_os_string(pwstr) }
            {
                paths.push(PathBuf::from(os_path));
            }
        }

        if paths.is_empty() {
            return Ok(());
        }

        let Some(dir) = dll_dir() else {
            return Ok(());
        };
        let worker = dir.join("resizer-worker.exe");
        if !worker.is_file() {
            return Ok(());
        }

        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let list_file = std::env::temp_dir().join(format!(
            "imageresizej_batch_{}_{}.txt",
            std::process::id(),
            id
        ));

        let payload: String = paths
            .iter()
            .map(|p| p.to_string_lossy())
            .collect::<Vec<_>>()
            .join("\n");

        if fs::write(&list_file, payload).is_ok() {
            let mut cmd = Command::new(&worker);
            match self.kind {
                CommandKind::CompressPdf => {
                    cmd.arg("--compress-pdf");
                }
                CommandKind::ImagesToPdf => {
                    cmd.arg("--images-to-pdf");
                }
                _ => {}
            }
            if cmd
                .arg("--from-file")
                .arg(&list_file)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .is_err()
            {
                let _ = fs::remove_file(&list_file);
            }
        } else {
            let _ = fs::remove_file(&list_file);
        }

        Ok(())
    }

    fn GetFlags(&self) -> Result<u32> {
        let enable_images_to_pdf = if self.kind == CommandKind::ImageMenu {
            load_menu_config().enable_images_to_pdf
        } else {
            true
        };
        Ok(command_flags(self.kind, enable_images_to_pdf))
    }

    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        match self.kind {
            CommandKind::PdfMenu => Ok(EnumExplorerCommands::new(
                [CommandKind::Convert, CommandKind::CompressPdf],
                0,
            )
            .into()),
            CommandKind::ImageMenu if load_menu_config().enable_images_to_pdf => {
                Ok(EnumExplorerCommands::new(
                    [CommandKind::Convert, CommandKind::ImagesToPdf],
                    0,
                )
                .into())
            }
            _ => Err(E_NOTIMPL.into()),
        }
    }
}

#[implement(IClassFactory)]
struct ClassFactory {
    kind: CommandKind,
}

impl ClassFactory {
    fn new(kind: CommandKind) -> Self {
        ACTIVE_OBJECTS.fetch_add(1, Ordering::Relaxed);
        Self { kind }
    }
}

impl Drop for ClassFactory {
    fn drop(&mut self) {
        decrement_saturated(&ACTIVE_OBJECTS);
    }
}

impl IClassFactory_Impl for ClassFactory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Option<&IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> Result<()> {
        if ppvobject.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *ppvobject = std::ptr::null_mut() };

        if riid.is_null() {
            return Err(E_POINTER.into());
        }

        if punkouter.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }

        let cmd: IExplorerCommand = ImageResizerCommand::new(self.kind).into();
        unsafe { cmd.query(riid, ppvobject).ok() }
    }

    fn LockServer(&self, flock: BOOL) -> Result<()> {
        if flock.as_bool() {
            SERVER_LOCKS.fetch_add(1, Ordering::Relaxed);
        } else {
            decrement_saturated(&SERVER_LOCKS);
        }
        Ok(())
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn DllMain(hinst: HMODULE, reason: u32, _reserved: *mut c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        DLL_HMODULE.store(hinst.0 as usize, Ordering::Release);
        let _ = unsafe { DisableThreadLibraryCalls(hinst) };
    }
    TRUE
}

/// # Safety
/// Non-null `rclsid`, `riid`, and `ppv` must point to valid, aligned COM arguments.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = std::ptr::null_mut() };

    if riid.is_null() {
        return E_POINTER;
    }

    if rclsid.is_null() {
        return CLASS_E_CLASSNOTAVAILABLE;
    }

    let clsid = unsafe { *rclsid };
    let kind = if clsid == CLSID_IMAGE_RESIZER_J {
        CommandKind::Convert
    } else if clsid == CLSID_PDF_COMPRESS_J {
        CommandKind::CompressPdf
    } else if clsid == CLSID_PDF_MENU_J {
        CommandKind::PdfMenu
    } else if clsid == CLSID_IMAGES_TO_PDF_J {
        CommandKind::ImagesToPdf
    } else if clsid == CLSID_IMAGE_MENU_J {
        CommandKind::ImageMenu
    } else {
        return CLASS_E_CLASSNOTAVAILABLE;
    };

    let factory: IClassFactory = ClassFactory::new(kind).into();
    unsafe { factory.query(riid, ppv) }
}

#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if ACTIVE_OBJECTS.load(Ordering::Acquire) == 0 && SERVER_LOCKS.load(Ordering::Acquire) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_json_fields_parses_values_and_bom() {
        let json = "\u{feff}{\n  \"format\": \"webp\",\n  \"target_width\": 1600,\n  \"quality\": 85,\n  \"pdf_compress_dpi\": 200,\n  \"pdf_compress_quality\": 70,\n  \"enable_images_to_pdf\": false,\n  \"images_to_pdf_use_originals\": true,\n  \"language\" : \"en\"\n}";
        assert_eq!(extract_json_string(json, "format"), Some("webp"));
        assert_eq!(extract_json_string(json, "language"), Some("en"));
        assert_eq!(extract_json_u32(json, "target_width"), Some(1600));
        assert_eq!(extract_json_u32(json, "quality"), Some(85));
        assert_eq!(extract_json_u32(json, "pdf_compress_dpi"), Some(200));
        assert_eq!(extract_json_u32(json, "pdf_compress_quality"), Some(70));
        assert_eq!(extract_json_bool(json, "enable_images_to_pdf"), Some(false));
        assert_eq!(
            extract_json_bool(json, "images_to_pdf_use_originals"),
            Some(true)
        );
        assert_eq!(
            extract_json_bool(r#"{"flag": "false", "flag": false}"#, "flag"),
            Some(false)
        );
        assert_eq!(extract_json_bool(r#"{"flag": trueish}"#, "flag"), None);
        assert_eq!(
            extract_json_u32(r#"{"quality": "bad", "quality": 80}"#, "quality"),
            Some(80)
        );
        assert_eq!(extract_json_string(r#"{"format":"png"}"#, "language"), None);
    }

    #[test]
    fn parse_menu_config_applies_defaults_and_clamps_bounds() {
        let defaults = parse_menu_config(None, true);
        assert_eq!(
            defaults,
            MenuConfig {
                format: "JPG",
                target_width: 1024,
                max_side: false,
                quality: 90,
                pdf_compress_dpi: 144,
                pdf_compress_quality: 75,
                enable_images_to_pdf: true,
                images_to_pdf_use_originals: false,
                is_ru: true,
            }
        );

        let clamped = parse_menu_config(
            Some(
                r#"{"format":"png","target_width":0,"resize_mode":"max_side","quality":200,"pdf_compress_dpi":10,"pdf_compress_quality":0,"enable_images_to_pdf":false,"images_to_pdf_use_originals":true,"language":"en"}"#,
            ),
            true,
        );
        assert_eq!(
            clamped,
            MenuConfig {
                format: "PNG",
                target_width: 1,
                max_side: true,
                quality: 100,
                pdf_compress_dpi: 36,
                pdf_compress_quality: 1,
                enable_images_to_pdf: false,
                images_to_pdf_use_originals: true,
                is_ru: false,
            }
        );
    }

    #[test]
    fn dynamic_titles_match_variant_a_for_ru_and_en() {
        let ru_jpg = parse_menu_config(None, true);
        assert_eq!(format_convert_title(&ru_jpg, false), "Сжать в JPG · 1024px · 90%");
        assert_eq!(format_convert_title(&ru_jpg, true), "PDF → JPG · 1024px · 90%");
        assert_eq!(format_pdf_compress_title(&ru_jpg), "Сжать PDF · 144 DPI · 75%");
        assert_eq!(
            format_images_to_pdf_title(&ru_jpg),
            "Собрать в PDF · 1024px · 90%"
        );

        let ru_png = parse_menu_config(
            Some(r#"{"format":"png","target_width":1920,"language":"ru"}"#),
            false,
        );
        assert_eq!(
            format_convert_title(&ru_png, false),
            "Конвертировать в PNG · 1920px"
        );
        assert_eq!(format_convert_title(&ru_png, true), "PDF → PNG · 1920px");
        assert_eq!(
            format_images_to_pdf_title(&ru_png),
            "Собрать в PDF · 1920px · 90%"
        );

        let ru_jpg_full = parse_menu_config(
            Some(r#"{"format":"jpg","target_width":1600,"quality":100,"language":"ru"}"#),
            false,
        );
        assert_eq!(
            format_convert_title(&ru_jpg_full, false),
            "Конвертировать в JPG · 1600px"
        );
        assert_eq!(
            format_convert_title(&ru_jpg_full, true),
            "PDF → JPG · 1600px"
        );
        assert_eq!(
            format_images_to_pdf_title(&ru_jpg_full),
            "Собрать в PDF · 1600px"
        );

        let en_webp = parse_menu_config(
            Some(
                r#"{"format":"webp","target_width":1280,"quality":82,"pdf_compress_dpi":120,"pdf_compress_quality":65,"language":"en"}"#,
            ),
            true,
        );
        assert_eq!(
            format_convert_title(&en_webp, false),
            "Compress to WebP · 1280px · 82%"
        );
        assert_eq!(
            format_convert_title(&en_webp, true),
            "PDF → WebP · 1280px · 82%"
        );
        assert_eq!(
            format_pdf_compress_title(&en_webp),
            "Compress PDF · 120 DPI · 65%"
        );
        assert_eq!(
            format_images_to_pdf_title(&en_webp),
            "Merge to PDF · 1280px · 82%"
        );

        let en_avif_full = parse_menu_config(
            Some(r#"{"format":"avif","target_width":1280,"quality":100,"language":"en"}"#),
            true,
        );
        assert_eq!(
            format_convert_title(&en_avif_full, false),
            "Convert to AVIF · 1280px"
        );
        assert_eq!(
            format_convert_title(&en_avif_full, true),
            "PDF → AVIF · 1280px"
        );
        assert_eq!(
            format_images_to_pdf_title(&en_avif_full),
            "Merge to PDF · 1280px"
        );

        let ru_max_side = parse_menu_config(
            Some(r#"{"format":"jpg","target_width":1600,"resize_mode":"max_side","quality":85,"language":"ru"}"#),
            false,
        );
        assert_eq!(
            format_convert_title(&ru_max_side, false),
            "Сжать в JPG · ≤1600px · 85%"
        );
        assert_eq!(
            format_convert_title(&ru_max_side, true),
            "PDF → JPG · ≤1600px · 85%"
        );
        assert_eq!(
            format_images_to_pdf_title(&ru_max_side),
            "Собрать в PDF · ≤1600px · 85%"
        );

        let ru_orig = parse_menu_config(
            Some(r#"{"images_to_pdf_use_originals":true,"language":"ru"}"#),
            false,
        );
        assert_eq!(
            format_images_to_pdf_title(&ru_orig),
            "Собрать в PDF · оригиналы"
        );

        let en_orig = parse_menu_config(
            Some(r#"{"images_to_pdf_use_originals":true,"language":"en"}"#),
            true,
        );
        assert_eq!(
            format_images_to_pdf_title(&en_orig),
            "Merge to PDF · originals"
        );
    }

    #[test]
    fn is_pdf_name_matches_pdf_extension() {
        assert!(is_pdf_name("document.pdf"));
        assert!(is_pdf_name("SCAN_01.PDF"));
        assert!(!is_pdf_name("photo.jpg"));
        assert!(!is_pdf_name("pdf"));
    }

    #[test]
    fn decrement_saturated_never_underflows() {
        let counter = AtomicUsize::new(2);
        decrement_saturated(&counter);
        assert_eq!(counter.load(Ordering::Acquire), 1);
        decrement_saturated(&counter);
        assert_eq!(counter.load(Ordering::Acquire), 0);
        decrement_saturated(&counter);
        assert_eq!(counter.load(Ordering::Acquire), 0);
    }

    #[test]
    fn dll_get_class_object_handles_all_clsids_and_rejects_invalid() {
        let mut out: *mut c_void = std::ptr::null_mut();

        let hr_null_ppv = unsafe {
            DllGetClassObject(
                &CLSID_IMAGE_RESIZER_J,
                &IClassFactory::IID,
                std::ptr::null_mut(),
            )
        };
        assert_eq!(hr_null_ppv, E_POINTER);

        let hr_null_riid =
            unsafe { DllGetClassObject(&CLSID_IMAGE_RESIZER_J, std::ptr::null(), &mut out) };
        assert_eq!(hr_null_riid, E_POINTER);
        assert!(out.is_null());

        let hr_null_clsid =
            unsafe { DllGetClassObject(std::ptr::null(), &IClassFactory::IID, &mut out) };
        assert_eq!(hr_null_clsid, CLASS_E_CLASSNOTAVAILABLE);

        let wrong = GUID::from_u128(1);
        let hr_wrong = unsafe { DllGetClassObject(&wrong, &IClassFactory::IID, &mut out) };
        assert_eq!(hr_wrong, CLASS_E_CLASSNOTAVAILABLE);

        for clsid in [
            CLSID_IMAGE_RESIZER_J,
            CLSID_PDF_COMPRESS_J,
            CLSID_PDF_MENU_J,
            CLSID_IMAGES_TO_PDF_J,
            CLSID_IMAGE_MENU_J,
        ] {
            let mut ptr: *mut c_void = std::ptr::null_mut();
            let hr = unsafe { DllGetClassObject(&clsid, &IClassFactory::IID, &mut ptr) };
            assert_eq!(hr, S_OK);
            assert!(!ptr.is_null());
            let factory = unsafe { IClassFactory::from_raw(ptr) };
            drop(factory);
        }
    }

    #[test]
    fn cascading_menus_enumerate_expected_subcommands() {
        let pdf_menu: IExplorerCommand = ImageResizerCommand::new(CommandKind::PdfMenu).into();
        assert_eq!(unsafe { pdf_menu.GetFlags() }.unwrap(), ECF_HASSUBCOMMANDS);

        let pdf_enum = unsafe { pdf_menu.EnumSubCommands() }.unwrap();
        let mut pdf_items: [Option<IExplorerCommand>; 2] = [None, None];
        let mut fetched = 0u32;
        let hr = unsafe { pdf_enum.Next(&mut pdf_items, Some(&mut fetched)) };
        assert_eq!(hr, S_OK);
        assert_eq!(fetched, 2);
        assert_eq!(
            unsafe { pdf_items[0].as_ref().unwrap().GetCanonicalName() }.unwrap(),
            CLSID_IMAGE_RESIZER_J
        );
        assert_eq!(
            unsafe { pdf_items[1].as_ref().unwrap().GetCanonicalName() }.unwrap(),
            CLSID_PDF_COMPRESS_J
        );

        let mut extra: [Option<IExplorerCommand>; 1] = [None];
        let mut extra_fetched = 0u32;
        let hr_end = unsafe { pdf_enum.Next(&mut extra, Some(&mut extra_fetched)) };
        assert_eq!(hr_end, S_FALSE);
        assert_eq!(extra_fetched, 0);

        assert_eq!(command_flags(CommandKind::ImageMenu, true), ECF_HASSUBCOMMANDS);
        assert_eq!(command_flags(CommandKind::ImageMenu, false), ECF_DEFAULT);

        let img_enum: IEnumExplorerCommand =
            EnumExplorerCommands::new([CommandKind::Convert, CommandKind::ImagesToPdf], 0).into();
        let mut img_items: [Option<IExplorerCommand>; 2] = [None, None];
        let mut img_fetched = 0u32;
        let hr_img = unsafe { img_enum.Next(&mut img_items, Some(&mut img_fetched)) };
        assert_eq!(hr_img, S_OK);
        assert_eq!(img_fetched, 2);
        assert_eq!(
            unsafe { img_items[0].as_ref().unwrap().GetCanonicalName() }.unwrap(),
            CLSID_IMAGE_RESIZER_J
        );
        assert_eq!(
            unsafe { img_items[1].as_ref().unwrap().GetCanonicalName() }.unwrap(),
            CLSID_IMAGES_TO_PDF_J
        );
    }

    #[test]
    fn take_co_task_os_string_handles_null_and_allocated_pwstr() {
        assert_eq!(unsafe { take_co_task_os_string(PWSTR::null()) }, None);

        let allocated = alloc_pwstr("scan_01.pdf").unwrap();
        let extracted = unsafe { take_co_task_os_string(allocated) };
        assert_eq!(extracted, Some(OsString::from("scan_01.pdf")));
    }

    #[test]
    fn command_state_hides_pdf_and_image_only_commands_appropriately() {
        assert_eq!(command_state(CommandKind::Convert, SelectionKind::Mixed, true), ECS_ENABLED);
        assert_eq!(command_state(CommandKind::PdfMenu, SelectionKind::Mixed, true), ECS_ENABLED);
        assert_eq!(command_state(CommandKind::ImageMenu, SelectionKind::Mixed, true), ECS_ENABLED);

        assert_eq!(command_state(CommandKind::CompressPdf, SelectionKind::PdfOnly, true), ECS_ENABLED);
        assert_eq!(command_state(CommandKind::CompressPdf, SelectionKind::Empty, true), ECS_ENABLED);
        assert_eq!(command_state(CommandKind::CompressPdf, SelectionKind::ImagesOnly, true), ECS_HIDDEN);
        assert_eq!(command_state(CommandKind::CompressPdf, SelectionKind::Mixed, true), ECS_HIDDEN);

        assert_eq!(command_state(CommandKind::ImagesToPdf, SelectionKind::ImagesOnly, true), ECS_ENABLED);
        assert_eq!(command_state(CommandKind::ImagesToPdf, SelectionKind::Empty, true), ECS_ENABLED);
        assert_eq!(command_state(CommandKind::ImagesToPdf, SelectionKind::ImagesOnly, false), ECS_HIDDEN);
        assert_eq!(command_state(CommandKind::ImagesToPdf, SelectionKind::Empty, false), ECS_HIDDEN);
        assert_eq!(command_state(CommandKind::ImagesToPdf, SelectionKind::PdfOnly, true), ECS_HIDDEN);
        assert_eq!(command_state(CommandKind::ImagesToPdf, SelectionKind::Mixed, true), ECS_HIDDEN);
    }
}