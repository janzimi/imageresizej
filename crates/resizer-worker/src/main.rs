#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use resizer_core::{
    AppConfig, BatchMode, ToastPayload, compress_pdf_batch, images_to_pdf_batch, process_batch,
};

#[derive(Debug, PartialEq, Eq)]
enum WorkerInput {
    OpenSettings,
    Process {
        mode: BatchMode,
        paths: Vec<PathBuf>,
    },
    ExitSilent,
}

fn find_ui_binary() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    let dir = exe.parent()?;
    let name = if cfg!(target_os = "windows") {
        "imageresizej.exe"
    } else {
        "imageresizej"
    };
    let candidate = dir.join(name);
    candidate.is_file().then_some(candidate)
}

fn spawn_detached(mut cmd: Command) {
    let _ = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

#[cfg(not(target_os = "linux"))]
fn show_toast(payload: &ToastPayload) {
    if let Some(ui_bin) = find_ui_binary()
        && let Ok(json) = serde_json::to_string(payload)
    {
        let mut cmd = Command::new(ui_bin);
        cmd.arg("--toast").arg(json);
        spawn_detached(cmd);
    }
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, PartialEq, Eq)]
struct LinuxNotification {
    title: String,
    body: String,
    timeout_ms: u32,
    critical: bool,
}

#[cfg(any(target_os = "linux", test))]
fn escape_notification_markup(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(any(target_os = "linux", test))]
fn format_bytes(bytes: u64, is_ru: bool) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        let unit = if is_ru { "ГБ" } else { "GB" };
        format!("{:.2} {unit}", b / GB)
    } else if b >= MB {
        let unit = if is_ru { "МБ" } else { "MB" };
        format!("{:.1} {unit}", b / MB)
    } else if b >= KB {
        let unit = if is_ru { "КБ" } else { "KB" };
        format!("{:.0} {unit}", b / KB)
    } else {
        let unit = if is_ru { "Б" } else { "B" };
        format!("{bytes} {unit}")
    }
}

#[cfg(any(target_os = "linux", test))]
fn format_size_delta(before: u64, after: u64, is_ru: bool) -> Option<String> {
    if before == 0 {
        return None;
    }
    let before_str = format_bytes(before, is_ru);
    let after_str = format_bytes(after, is_ru);
    if after < before {
        let pct = (((before - after) as f64 / before as f64) * 100.0).round() as u64;
        if pct > 0 {
            Some(format!("{before_str} → {after_str} (-{pct}%)"))
        } else {
            Some(format!("{before_str} → {after_str}"))
        }
    } else if after > before {
        let pct = (((after - before) as f64 / before as f64) * 100.0).round() as u64;
        if pct > 0 {
            Some(format!("{before_str} → {after_str} (+{pct}%)"))
        } else {
            Some(format!("{before_str} → {after_str}"))
        }
    } else {
        Some(format!("{before_str} → {after_str}"))
    }
}

#[cfg(any(target_os = "linux", test))]
fn build_linux_notification(payload: &ToastPayload) -> LinuxNotification {
    use resizer_core::ResolvedLanguage;

    let is_ru = payload.language == ResolvedLanguage::Ru;
    let is_pdf_compress = payload.mode == BatchMode::PdfCompress;
    let is_images_to_pdf = payload.mode == BatchMode::ImagesToPdf;
    let delta = format_size_delta(payload.bytes_before, payload.bytes_after, is_ru);

    let (title, body, timeout_ms, critical) = if payload.failed > 0 {
        let title = match (is_ru, payload.succeeded > 0) {
            (true, true) => "Готово с ошибками",
            (true, false) => "Ошибка обработки",
            (false, true) => "Done with errors",
            (false, false) => "Processing failed",
        }
        .to_string();

        let mut body = match (is_ru, payload.skipped > 0) {
            (true, true) => format!(
                "Успешно: {} · Без изм.: {} · Ошибок: {}",
                payload.succeeded, payload.skipped, payload.failed
            ),
            (true, false) => format!(
                "Успешно: {} · Ошибок: {}",
                payload.succeeded, payload.failed
            ),
            (false, true) => format!(
                "Saved: {} · Unchanged: {} · Failed: {}",
                payload.succeeded, payload.skipped, payload.failed
            ),
            (false, false) => format!(
                "Succeeded: {} · Failed: {}",
                payload.succeeded, payload.failed
            ),
        };

        if let Some(log) = &payload.log_path {
            let label = if is_ru { "Лог" } else { "Log" };
            body.push_str(&format!("\n{label}: {log}"));
        }
        (title, body, 6000, true)
    } else if payload.warnings > 0 {
        let title = if is_ru {
            "Готово с предупреждениями"
        } else {
            "Done with warnings"
        }
        .to_string();

        let mut body = match (is_ru, payload.skipped > 0) {
            (true, true) => format!(
                "Сохранено: {} · Без изм.: {} · Предупр.: {}",
                payload.succeeded, payload.skipped, payload.warnings
            ),
            (true, false) => format!(
                "Сохранено: {} · Предупреждений: {}",
                payload.succeeded, payload.warnings
            ),
            (false, true) => format!(
                "Saved: {} · Unchanged: {} · Warnings: {}",
                payload.succeeded, payload.skipped, payload.warnings
            ),
            (false, false) => format!(
                "Saved: {} · Warnings: {}",
                payload.succeeded, payload.warnings
            ),
        };

        if let Some(log) = &payload.log_path {
            let label = if is_ru { "Лог" } else { "Log" };
            body.push_str(&format!("\n{label}: {log}"));
        }
        (title, body, 6000, false)
    } else if payload.succeeded == 0 && payload.skipped > 0 {
        let title = match (is_ru, is_pdf_compress) {
            (true, true) => "Размер PDF не уменьшился",
            (true, false) => "Размер не уменьшился",
            (false, true) => "PDF size not reduced",
            (false, false) => "Size not reduced",
        }
        .to_string();

        let body = if is_ru {
            format!("Оставлено без изменений: {}", payload.skipped)
        } else {
            format!("Left unchanged: {}", payload.skipped)
        };
        (title, body, 4000, false)
    } else if is_pdf_compress {
        let title = match (is_ru, payload.skipped > 0) {
            (true, true) => format!(
                "PDF сжат: {} · без изменений: {}",
                payload.succeeded, payload.skipped
            ),
            (true, false) => format!("PDF сжат · файлов: {}", payload.succeeded),
            (false, true) => format!(
                "PDF compressed: {} · unchanged: {}",
                payload.succeeded, payload.skipped
            ),
            (false, false) => format!("PDF compressed · files: {}", payload.succeeded),
        };

        let body = match delta {
            Some(d) => d,
            None if is_ru => "Сохранено в PDF".to_string(),
            None => "Saved as PDF".to_string(),
        };
        (title, body, 4000, false)
    } else if is_images_to_pdf {
        let title = if is_ru {
            format!("PDF создан · страниц: {}", payload.succeeded)
        } else {
            format!("PDF created · pages: {}", payload.succeeded)
        };
        let body = match delta {
            Some(d) => d,
            None if is_ru => "Сохранено в PDF".to_string(),
            None => "Saved as PDF".to_string(),
        };
        (title, body, 4000, false)
    } else {
        let fmt = payload.format.extension().to_uppercase();
        let title = match (is_ru, payload.skipped > 0) {
            (true, true) => format!(
                "Готово: {} · без изменений: {}",
                payload.succeeded, payload.skipped
            ),
            (true, false) => format!("Готово · файлов: {}", payload.succeeded),
            (false, true) => format!(
                "Done: {} · unchanged: {}",
                payload.succeeded, payload.skipped
            ),
            (false, false) => format!("Done · files: {}", payload.succeeded),
        };

        let body = match delta {
            Some(d) => format!("{fmt} · {d}"),
            None if is_ru => format!("Сохранено в {fmt}"),
            None => format!("Saved as {fmt}"),
        };
        (title, body, 4000, false)
    };

    LinuxNotification {
        title,
        body,
        timeout_ms,
        critical,
    }
}

#[cfg(target_os = "linux")]
fn show_toast(payload: &ToastPayload) {
    use notify_rust::{Notification, Timeout, Urgency};

    let notif = build_linux_notification(payload);
    let urgency = if notif.critical {
        Urgency::Critical
    } else {
        Urgency::Normal
    };
    let escaped_body = escape_notification_markup(&notif.body);
    let _ = Notification::new()
        .appname("ImageResizerJ")
        .summary(&notif.title)
        .body(&escaped_body)
        .icon("imageresizej")
        .urgency(urgency)
        .timeout(Timeout::Milliseconds(notif.timeout_ms))
        .show();
}

fn parse_path_list(content: &str) -> Vec<PathBuf> {
    let text = content.strip_prefix('\u{feff}').unwrap_or(content);
    text.lines()
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect()
}

fn read_paths_from_file(list_path: &Path) -> Vec<PathBuf> {
    let content = fs::read_to_string(list_path).unwrap_or_default();
    let _ = fs::remove_file(list_path);
    parse_path_list(&content)
}

fn resolve_input(args: Vec<OsString>) -> WorkerInput {
    if args.is_empty() {
        return WorkerInput::OpenSettings;
    }

    let (mode, rest) = if args[0] == "--compress-pdf" {
        (BatchMode::PdfCompress, &args[1..])
    } else if args[0] == "--images-to-pdf" {
        (BatchMode::ImagesToPdf, &args[1..])
    } else {
        (BatchMode::Convert, args.as_slice())
    };

    if rest.is_empty() {
        return WorkerInput::ExitSilent;
    }

    if rest[0] == "--from-file" {
        let Some(list_arg) = rest.get(1) else {
            return WorkerInput::ExitSilent;
        };
        let paths = read_paths_from_file(&PathBuf::from(list_arg));
        return if paths.is_empty() {
            WorkerInput::ExitSilent
        } else {
            WorkerInput::Process { mode, paths }
        };
    }

    let paths: Vec<PathBuf> = rest
        .iter()
        .filter(|arg| !arg.is_empty())
        .map(PathBuf::from)
        .collect();
    if paths.is_empty() {
        WorkerInput::ExitSilent
    } else {
        WorkerInput::Process { mode, paths }
    }
}

fn main() {
    let config = AppConfig::load_or_create();
    let args: Vec<OsString> = env::args_os().skip(1).collect();

    let (mode, paths) = match resolve_input(args) {
        WorkerInput::OpenSettings => {
            if let Some(ui_bin) = find_ui_binary() {
                spawn_detached(Command::new(ui_bin));
            }
            return;
        }
        WorkerInput::ExitSilent => return,
        WorkerInput::Process { mode, paths } => (mode, paths),
    };

    let summary = match mode {
        BatchMode::Convert => process_batch(&paths, &config),
        BatchMode::PdfCompress => compress_pdf_batch(&paths, &config),
        BatchMode::ImagesToPdf => images_to_pdf_batch(&paths, &config),
    };

    if config.show_notifications {
        let payload = ToastPayload {
            succeeded: summary.succeeded,
            skipped: summary.skipped,
            failed: summary.failed,
            warnings: summary.warnings,
            elapsed_ms: summary.elapsed.as_millis() as u64,
            format: config.format,
            mode,
            bytes_before: summary.bytes_before,
            bytes_after: summary.bytes_after,
            theme: config.theme,
            language: config.resolved_language(),
            log_path: summary.log_path.map(|p| p.display().to_string()),
        };
        show_toast(&payload);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use resizer_core::{OutputFormat, ResolvedLanguage, ThemeMode};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static LIST_TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_list_path(label: &str) -> PathBuf {
        let seq = LIST_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "imageresizej_worker_test_{}_{}_{}.txt",
            label,
            std::process::id(),
            seq
        ))
    }

    fn base_payload() -> ToastPayload {
        ToastPayload {
            succeeded: 0,
            skipped: 0,
            failed: 0,
            warnings: 0,
            elapsed_ms: 420,
            format: OutputFormat::Jpg,
            mode: BatchMode::Convert,
            bytes_before: 0,
            bytes_after: 0,
            theme: ThemeMode::System,
            language: ResolvedLanguage::Ru,
            log_path: None,
        }
    }

    #[test]
    fn empty_args_opens_settings() {
        assert_eq!(resolve_input(Vec::new()), WorkerInput::OpenSettings);
    }

    #[test]
    fn direct_paths_parsed_as_process() {
        let args = vec![
            OsString::from("a.jpg"),
            OsString::from(""),
            OsString::from("b.png"),
        ];
        assert_eq!(
            resolve_input(args),
            WorkerInput::Process {
                mode: BatchMode::Convert,
                paths: vec![PathBuf::from("a.jpg"), PathBuf::from("b.png")],
            }
        );
    }

    #[test]
    fn from_file_reads_and_deletes_list_with_bom_and_crlf() {
        let list_path = temp_list_path("bom");
        fs::write(&list_path, "\u{feff}C:\\img\\one.jpg\r\n\r\nC:\\img\\two.png\n").unwrap();

        let args = vec![OsString::from("--from-file"), list_path.clone().into_os_string()];
        let result = resolve_input(args);

        assert_eq!(
            result,
            WorkerInput::Process {
                mode: BatchMode::Convert,
                paths: vec![
                    PathBuf::from("C:\\img\\one.jpg"),
                    PathBuf::from("C:\\img\\two.png"),
                ],
            }
        );
        assert!(!list_path.exists());
    }

    #[test]
    fn compress_pdf_direct_paths_and_empty_flag() {
        assert_eq!(
            resolve_input(vec![OsString::from("--compress-pdf")]),
            WorkerInput::ExitSilent
        );

        let args = vec![
            OsString::from("--compress-pdf"),
            OsString::from("scan1.pdf"),
            OsString::from("scan2.pdf"),
        ];
        assert_eq!(
            resolve_input(args),
            WorkerInput::Process {
                mode: BatchMode::PdfCompress,
                paths: vec![PathBuf::from("scan1.pdf"), PathBuf::from("scan2.pdf")],
            }
        );
    }

    #[test]
    fn compress_pdf_from_file_reads_and_deletes_list() {
        let list_path = temp_list_path("compress_pdf");
        fs::write(&list_path, "C:\\scans\\doc1.pdf\r\nC:\\scans\\doc2.pdf\n").unwrap();

        let args = vec![
            OsString::from("--compress-pdf"),
            OsString::from("--from-file"),
            list_path.clone().into_os_string(),
        ];
        let result = resolve_input(args);

        assert_eq!(
            result,
            WorkerInput::Process {
                mode: BatchMode::PdfCompress,
                paths: vec![
                    PathBuf::from("C:\\scans\\doc1.pdf"),
                    PathBuf::from("C:\\scans\\doc2.pdf"),
                ],
            }
        );
        assert!(!list_path.exists());
    }

    #[test]
    fn from_file_missing_or_empty_exits_silently() {
        let missing = temp_list_path("missing");
        let args = vec![OsString::from("--from-file"), missing.into_os_string()];
        assert_eq!(resolve_input(args), WorkerInput::ExitSilent);

        let empty = temp_list_path("empty");
        fs::write(&empty, "\u{feff}\r\n\n").unwrap();
        let args_empty = vec![OsString::from("--from-file"), empty.clone().into_os_string()];
        assert_eq!(resolve_input(args_empty), WorkerInput::ExitSilent);
        assert!(!empty.exists());
    }

    #[test]
    fn from_file_without_argument_exits_silently() {
        let args = vec![OsString::from("--from-file")];
        assert_eq!(resolve_input(args), WorkerInput::ExitSilent);
    }

    #[test]
    fn escape_notification_markup_escapes_special_chars() {
        assert_eq!(
            escape_notification_markup("Log: /home/Photos & <Scans>/log.txt"),
            "Log: /home/Photos &amp; &lt;Scans&gt;/log.txt"
        );
    }

    #[test]
    fn format_size_delta_handles_shrink_growth_and_equal() {
        assert_eq!(
            format_size_delta(10 * 1024 * 1024, 2 * 1024 * 1024, true).as_deref(),
            Some("10.0 МБ → 2.0 МБ (-80%)")
        );
        assert_eq!(
            format_size_delta(2 * 1024 * 1024, 5 * 1024 * 1024, false).as_deref(),
            Some("2.0 MB → 5.0 MB (+150%)")
        );
        assert_eq!(
            format_size_delta(500 * 1024, 500 * 1024, false).as_deref(),
            Some("500 KB → 500 KB")
        );
        assert_eq!(format_size_delta(0, 100, true), None);
    }

    #[test]
    fn build_linux_notification_formats_savings_and_skipped_without_time() {
        let convert_ok = ToastPayload {
            succeeded: 4,
            skipped: 1,
            bytes_before: 10 * 1024 * 1024,
            bytes_after: 2 * 1024 * 1024,
            ..base_payload()
        };
        let n1 = build_linux_notification(&convert_ok);
        assert_eq!(n1.title, "Готово: 4 · без изменений: 1");
        assert_eq!(n1.body, "JPG · 10.0 МБ → 2.0 МБ (-80%)");
        assert!(!n1.critical);

        let pdf_skipped = ToastPayload {
            skipped: 2,
            mode: BatchMode::PdfCompress,
            language: ResolvedLanguage::En,
            ..base_payload()
        };
        let n2 = build_linux_notification(&pdf_skipped);
        assert_eq!(n2.title, "PDF size not reduced");
        assert_eq!(n2.body, "Left unchanged: 2");
        assert!(!n2.critical);

        let img_skipped = ToastPayload {
            skipped: 3,
            ..base_payload()
        };
        let n3 = build_linux_notification(&img_skipped);
        assert_eq!(n3.title, "Размер не уменьшился");
        assert_eq!(n3.body, "Оставлено без изменений: 3");

        let with_err = ToastPayload {
            succeeded: 2,
            skipped: 1,
            failed: 1,
            log_path: Some("/tmp/log.txt".to_string()),
            ..base_payload()
        };
        let n4 = build_linux_notification(&with_err);
        assert_eq!(n4.title, "Готово с ошибками");
        assert_eq!(
            n4.body,
            "Успешно: 2 · Без изм.: 1 · Ошибок: 1\nЛог: /tmp/log.txt"
        );
        assert!(n4.critical);

        let merged_ru = ToastPayload {
            succeeded: 5,
            mode: BatchMode::ImagesToPdf,
            bytes_before: 8 * 1024 * 1024,
            bytes_after: 2 * 1024 * 1024,
            ..base_payload()
        };
        let n5 = build_linux_notification(&merged_ru);
        assert_eq!(n5.title, "PDF создан · страниц: 5");
        assert_eq!(n5.body, "8.0 МБ → 2.0 МБ (-75%)");
    }

    #[test]
    fn images_to_pdf_flag_parses_direct_empty_and_from_file() {
        assert_eq!(
            resolve_input(vec![OsString::from("--images-to-pdf")]),
            WorkerInput::ExitSilent
        );

        let direct = resolve_input(vec![
            OsString::from("--images-to-pdf"),
            OsString::from("1.jpg"),
            OsString::from("2.png"),
        ]);
        assert_eq!(
            direct,
            WorkerInput::Process {
                mode: BatchMode::ImagesToPdf,
                paths: vec![PathBuf::from("1.jpg"), PathBuf::from("2.png")],
            }
        );

        let list_path = temp_list_path("images_to_pdf");
        fs::write(&list_path, "C:\\img\\a.jpg\r\nC:\\img\\b.png\n").unwrap();
        let from_file = resolve_input(vec![
            OsString::from("--images-to-pdf"),
            OsString::from("--from-file"),
            list_path.clone().into_os_string(),
        ]);
        assert_eq!(
            from_file,
            WorkerInput::Process {
                mode: BatchMode::ImagesToPdf,
                paths: vec![PathBuf::from("C:\\img\\a.jpg"), PathBuf::from("C:\\img\\b.png")],
            }
        );
        assert!(!list_path.exists());
    }
}