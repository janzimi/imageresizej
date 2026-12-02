#![cfg(windows)]

use std::ffi::{OsString, c_void};
use std::fs;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use windows::Win32::Foundation::{
    BOOL, CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_NOTIMPL, E_OUTOFMEMORY, E_POINTER,
    HMODULE, S_FALSE, S_OK, TRUE,
};
use windows::Win32::System::Com::{
    CoTaskMemAlloc, CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl,
};
use windows::Win32::System::LibraryLoader::{DisableThreadLibraryCalls, GetModuleFileNameW};
use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows::Win32::UI::Shell::{
    IEnumExplorerCommand, IExplorerCommand, IExplorerCommand_Impl, IShellItemArray,
    SIGDN_FILESYSPATH, SIGDN_PARENTRELATIVEPARSING,
};
use windows::core::{GUID, HRESULT, IUnknown, Interface, PWSTR, Result, implement};

const CLSID_IMAGE_RESIZER_J: GUID = GUID::from_u128(0x7d4b3c9e_5a1f_4e82_9b6a_3c8d1f2e4a50);

static DLL_HMODULE: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_OBJECTS: AtomicUsize = AtomicUsize::new(0);
static SERVER_LOCKS: AtomicUsize = AtomicUsize::new(0);
static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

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

fn extract_language_setting(json: &str) -> Option<&str> {
    let mut rest = json;
    while let Some(pos) = rest.find("\"language\"") {
        rest = &rest[pos + "\"language\"".len()..];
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

fn is_russian() -> bool {
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let cfg_path = PathBuf::from(appdata)
            .join("ImageResizerJ")
            .join("config")
            .join("config.json");
        if let Ok(text) = fs::read_to_string(cfg_path)
            && let Some(lang) = extract_language_setting(&text)
        {
            if lang.eq_ignore_ascii_case("ru") {
                return true;
            }
            if lang.eq_ignore_ascii_case("en") {
                return false;
            }
        }
    }
    detect_system_is_ru()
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
    let raw = DLL_HMODULE.load(Ordering::Relaxed);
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

fn selection_is_pdf_only(psiitemarray: Option<&IShellItemArray>) -> bool {
    let Some(items) = psiitemarray else {
        return false;
    };
    let Ok(count) = (unsafe { items.GetCount() }) else {
        return false;
    };
    if count == 0 {
        return false;
    }

    let limit = count.min(256);
    for i in 0..limit {
        let Ok(item) = (unsafe { items.GetItemAt(i) }) else {
            return false;
        };
        let Ok(pwstr) = (unsafe { item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING) }) else {
            return false;
        };
        let Some(name) = (unsafe { take_co_task_os_string(pwstr) }) else {
            return false;
        };
        if !is_pdf_name(&name.to_string_lossy()) {
            return false;
        }
    }

    true
}

#[implement(IExplorerCommand)]
struct ImageResizerCommand;

impl ImageResizerCommand {
    fn new() -> Self {
        ACTIVE_OBJECTS.fetch_add(1, Ordering::Relaxed);
        Self
    }
}

impl Drop for ImageResizerCommand {
    fn drop(&mut self) {
        decrement_saturated(&ACTIVE_OBJECTS);
    }
}

impl IExplorerCommand_Impl for ImageResizerCommand_Impl {
    fn GetTitle(&self, psiitemarray: Option<&IShellItemArray>) -> Result<PWSTR> {
        let title = match (is_russian(), selection_is_pdf_only(psiitemarray)) {
            (true, true) => "Конвертировать PDF с ImageResizerJ",
            (true, false) => "Сжать с ImageResizerJ",
            (false, true) => "Convert PDF with ImageResizerJ",
            (false, false) => "Compress with ImageResizerJ",
        };
        alloc_pwstr(title)
    }

    fn GetIcon(&self, _psiitemarray: Option<&IShellItemArray>) -> Result<PWSTR> {
        if let Some(dir) = dll_dir() {
            let icon_ref = format!("{},0", dir.join("imageresizej.exe").display());
            return alloc_pwstr(&icon_ref);
        }
        Err(E_NOTIMPL.into())
    }

    fn GetToolTip(&self, psiitemarray: Option<&IShellItemArray>) -> Result<PWSTR> {
        let tip = match (is_russian(), selection_is_pdf_only(psiitemarray)) {
            (true, true) => "Сохранить страницы PDF как сжатые изображения",
            (true, false) => "Уменьшить и конвертировать выделенные изображения и PDF",
            (false, true) => "Convert PDF pages into compressed images",
            (false, false) => "Resize and convert selected images and PDFs",
        };
        alloc_pwstr(tip)
    }

    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(CLSID_IMAGE_RESIZER_J)
    }

    fn GetState(&self, _psiitemarray: Option<&IShellItemArray>, _foktobeslow: BOOL) -> Result<u32> {
        Ok(0)
    }

    fn Invoke(
        &self,
        psiitemarray: Option<&IShellItemArray>,
        _pbc: Option<&IBindCtx>,
    ) -> Result<()> {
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
            if Command::new(&worker)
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
        Ok(0)
    }

    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(IClassFactory)]
struct ClassFactory;

impl ClassFactory {
    fn new() -> Self {
        ACTIVE_OBJECTS.fetch_add(1, Ordering::Relaxed);
        Self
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

        let cmd: IExplorerCommand = ImageResizerCommand::new().into();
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
        DLL_HMODULE.store(hinst.0 as usize, Ordering::Relaxed);
        let _ = unsafe { DisableThreadLibraryCalls(hinst) };
    }
    TRUE
}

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

    if rclsid.is_null() || unsafe { *rclsid } != CLSID_IMAGE_RESIZER_J {
        return CLASS_E_CLASSNOTAVAILABLE;
    }

    let factory: IClassFactory = ClassFactory::new().into();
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
    fn extract_language_setting_parses_values() {
        assert_eq!(
            extract_language_setting(r#"{"format":"jpg","language":"ru"}"#),
            Some("ru")
        );
        assert_eq!(
            extract_language_setting("{\n  \"language\" : \"en\"\n}"),
            Some("en")
        );
        assert_eq!(
            extract_language_setting(r#"{"language": 123, "language": "auto"}"#),
            Some("auto")
        );
        assert_eq!(extract_language_setting(r#"{"format":"png"}"#), None);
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
    fn dll_get_class_object_rejects_null_and_unknown_args() {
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
    }

    #[test]
    fn take_co_task_os_string_handles_null_and_allocated_pwstr() {
        assert_eq!(unsafe { take_co_task_os_string(PWSTR::null()) }, None);

        let allocated = alloc_pwstr("scan_01.pdf").unwrap();
        let extracted = unsafe { take_co_task_os_string(allocated) };
        assert_eq!(extracted, Some(OsString::from("scan_01.pdf")));
    }
}