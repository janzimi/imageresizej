# ImageResizerJ

**Русский** | [English](README.en.md)

Быстрая нативная утилита на **Rust** для пакетного сжатия и конвертации изображений, экспорта страниц PDF в изображения и сжатия PDF-документов прямо из контекстного меню файлового менеджера.

![Version](https://img.shields.io/badge/version-0.4.0-orange)
![Platform](https://img.shields.io/badge/platform-Windows%2010%2F11%20%7C%20Linux-blue)
![License](https://img.shields.io/badge/license-MIT-green)

![Настройки ImageResizerJ](assets/screenshot.png)

## Возможности

* **Пакетная обработка изображений в один клик:**
  * **Чтение:** JPG (`jpg`, `jpeg`, `jpe`, `jfif`), PNG, WebP, HEIC/HEIF (`heic`, `heif`, `hif`), AVIF, BMP, TIFF.
  * **Сохранение:** JPG, PNG, WebP, AVIF.
  * Пропорциональный ресайз по ширине, защита от увеличения маленьких фото, исправление EXIF-ориентации, регулировка качества, удаление или сохранение оригиналов.
* **PDF → изображения (PDFium):**
  * Потоковый многопоточный рендеринг страниц PDF с 2× суперсэмплингом.
  * Автоматическая раскладка многостраничных документов в отдельную папку (`документ/документ_001.jpg`) или рядом с файлом.
* **Сжатие PDF → PDF (чистый Rust):**
  * Пережатие встроенных растровых изображений (сканов и фото) до заданных DPI и качества JPEG с полным сохранением выделяемого текста, шрифтов, векторной графики и ссылок.
  * Безопасный пропуск 1-битных ч/б сканов, масок и уже оптимальных файлов (если размер не уменьшился — файл остаётся без изменений).
  * Сохранение копии рядом (`документ_144_75.pdf`) или замена исходного файла.
* **Нативная интеграция с ОС:**
  * **Windows 10 / 11:** контекстное меню Проводника с динамическими подписями текущих параметров (`Сжать в JPG · 1024px · 90%`, `PDF → JPG · 1024px · 90%`, `Сжать PDF · 144 DPI · 75%`); в Windows 11 — единое каскадное подменю **ImageResizerJ** для PDF (Sparse MSIX + COM `IExplorerCommand`), в Windows 10 — два отдельных пункта. Интерфейс на WebView2 и компактные уведомления с показом экономии размера (`10.0 МБ → 2.0 МБ (-80%)`).
  * **Linux (KDE Plasma 6 / Dolphin):** сервисные меню верхнего уровня — **«Сжать с ImageResizerJ»** для изображений и два пункта для PDF (**«PDF в изображения (ImageResizerJ)»** и **«Сжать PDF (ImageResizerJ)»**), интерфейс на WebKitGTK 4.1 (X11/Wayland) и нативные уведомления D-Bus.
* **Интерфейс без лишней нагрузки:** нативные бинарники без тяжёлых рантаймов; мгновенное переключение языка (RU / EN) и темы (светлая / тёмная) прямо в заголовке окна.

---

## Установка

Готовые установочные файлы доступны в разделе [Releases](https://github.com/janzimi/imageresizej/releases/latest) (зеркало на [GitVerse](https://gitverse.ru/1oblivka/imageresizej/releases)).

### Windows 10 / Windows 11 (x64)

1. Скачайте `ImageResizerJ_Setup_0.4.0.exe` со страницы релизов.
2. Запустите установщик — он установит приложение вместе с `pdfium.dll`, зарегистрирует пункты контекстного меню Проводника и добавит ярлык настроек в меню «Пуск».

### Альт Образование 11.2 / Альт Рабочая станция K (x86_64, KDE Plasma 6)

Скачайте `.rpm`-пакет и установите через `apt-get` (системные библиотеки `libheif` и `webkit2gtk` подтянутся автоматически):

```bash
su -
apt-get install -y /путь/к/imageresizej-0.4.0-alt1.x86_64.rpm
```

### Debian 13 (Trixie) / Ubuntu 24.04+ (x64, KDE Plasma)

Скачайте `.deb`-пакет и установите через `apt` (системные библиотеки `libheif`, плагины HEIC/AVIF и `webkit2gtk` подтянутся автоматически):

```bash
sudo apt install ./imageresizej_0.4.0_amd64.deb
```

### Универсальный архив для Linux (x86_64, KDE Plasma)

Подходит для систем с совместимыми системными библиотеками (`glibc`, `libheif`, `webkit2gtk-4.1`):

```bash
tar -xf imageresizej-0.4.0-linux-x86_64.tar.xz
cd imageresizej-0.4.0-linux-x86_64
./install.sh        # установка для текущего пользователя (~/.local)
# или sudo ./install.sh для установки в /usr/local
```

Для удаления выполните `./uninstall.sh` из той же папки.

**После установки в Linux:**
* В Dolphin доступны пункты верхнего уровня: **«Сжать с ImageResizerJ»** на изображениях, а также **«PDF в изображения (ImageResizerJ)»** и **«Сжать PDF (ImageResizerJ)»** на PDF-файлах.
* Настройки открываются из меню приложений → **Графика → ImageResizerJ**.

---

## Настройки

При первом запуске создаётся файл конфигурации со следующими параметрами по умолчанию:

| Параметр | Значение по умолчанию |
| --- | --- |
| Формат сохранения | JPG |
| Качество сжатия изображений | 90% |
| Целевая ширина | 1024 px |
| Не увеличивать маленькие | Включено |
| Удалять оригиналы (изображения) | Включено |
| Многостраничный PDF в папку | Включено |
| Удалять исходные PDF (после экспорта) | Выключено |
| Разрешение картинок при сжатии PDF | 144 DPI |
| Качество картинок при сжатии PDF | 75% |
| Заменять исходный PDF при сжатии | Выключено (`*_144_75.pdf`) |
| Уведомления о завершении | Включено |
| Язык интерфейса | Авто (RU / EN по языку ОС) |
| Тема оформления | Авто (системная) |

**Расположение файла конфигурации:**
* **Windows:** `%APPDATA%\ImageResizerJ\config\config.json`
* **Linux:** `~/.config/imageresizerj/config.json`

---

## Структура проекта

* `crates/resizer-core` — пакетная обработка изображений (`image`, `libheif-rs`, `webp`), экспорт PDF → изображения (`pdfium-render`), сжатие PDF → PDF (`lopdf` + `rayon`) и конфигурация.
* `crates/resizer-worker` — фоновый обработчик пакетных задач (`--from-file`, `--compress-pdf`) и отправка уведомлений.
* `crates/resizer-ui` — безрамочное окно настроек и toast-уведомление для Windows на базе `wry` / `tao`.
* `crates/resizer-win-shell` — COM-расширение Проводника (`IExplorerCommand` / `IEnumExplorerCommand`, 3 CLSID) для контекстного меню Windows 10/11.
* `packaging/windows` — манифест Sparse MSIX, скрипт сборки/подписи (`build_msix.ps1`) и сценарий Inno Setup 6 (`installer.iss`).
* `packaging/linux` — `.spec`-файл для ALT Linux, `.desktop`-файлы KDE/Dolphin, загрузка `libpdfium.so` и скрипты сборки `.rpm`, `.deb` и `.tar.xz`.

---

## Сборка из исходников

Скрипты упаковки автоматически скачивают и кэшируют `pdfium.dll` / `libpdfium.so` (сборка `chromium/8193`).

### Windows 10 / 11

**Требования:** Rust (MSVC toolchain), Visual Studio Build Tools (C++ и Windows SDK), `vcpkg`, Inno Setup 6.

```powershell
# Установка статической библиотеки libheif (с декодерами HEIC и AVIF)
vcpkg install "libheif[libde265,dav1d]:x64-windows-static-md" --recurse

# Сборка всех компонентов
cargo build --release --workspace

# Сборка Sparse MSIX и установщика
powershell -ExecutionPolicy Bypass -File .\packaging\windows\build_msix.ps1
& "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe" .\packaging\windows\installer.iss
```

### Debian 13 / Ubuntu 24.04+ (x64)

**Требования:** Rust, `build-essential`, `curl`, `pkg-config`, `dpkg-dev`, `xz-utils`, `libgtk-3-dev`, `libwebkit2gtk-4.1-dev`, `libheif-dev`.

```bash
# Сборка .deb-пакета и .tar.xz-архива в каталог dist/
./packaging/linux/build_deb.sh
./packaging/linux/build_tarball.sh
```

### Альт Linux (x86_64)

**Требования:** Rust, `gcc`, `curl`, `pkg-config`, `rpm-build`, пакеты разработки `libheif`, `gtk+3` и `webkit2gtk4.1`.

```bash
# Сборка бинарников и RPM-пакета в каталог dist/
./packaging/linux/build_rpm.sh
```

---

## Лицензия

Проект распространяется под лицензией [MIT](LICENSE).