<div align="center">

<img src="packaging/scanner-app.svg" width="88" alt="Scanner App" />

# Scanner App

**Сканер документов для РЕД ОС и других Linux-дистрибутивов**

Аналог NAPS2 поверх SANE: USB и сетевые сканеры (eSCL/AirScan, WSD),
МФУ с автоподатчиком и дуплексом, OCR, экспорт в PDF.
Rust + GTK4 / libadwaita.

[![CI](https://github.com/flytimopheev-sketch/scanner-app/actions/workflows/ci.yml/badge.svg)](https://github.com/flytimopheev-sketch/scanner-app/actions/workflows/ci.yml)
[![Release](https://github.com/flytimopheev-sketch/scanner-app/actions/workflows/release.yml/badge.svg)](https://github.com/flytimopheev-sketch/scanner-app/actions/workflows/release.yml)
[![License](https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.75%2B-dea584.svg)](https://www.rust-lang.org)
![Platform](https://img.shields.io/badge/%D0%A0%D0%95%D0%94%20%D0%9E%D0%A1%209%20%7C%20EL9%20%7C%20Fedora-2f6fdb)

<img src="docs/screenshots/01-main-window.png" width="760" alt="Главное окно Scanner App" />

<a href="docs/videos/scanner-app-presentation-2.mp4">
  <img src="docs/videos/scanner-app-poster-2.png" width="700" alt="Видеопрезентация Scanner App: главный экран и рабочий цикл" />
</a>

**▶ Видеопрезентация, 40 с** — [главный экран и рабочий цикл](docs/videos/scanner-app-presentation-2.mp4) · [обзор возможностей](docs/videos/scanner-app-presentation.mp4)

</div>

## Почему это удобно

- **Не боится «кривых» драйверов.** Интерфейс работает в отдельном процессе
  от сервиса сканирования (`scanner-worker`, JSON-lines поверх stdin/stdout):
  зависание или падение драйвера SANE не уносит окно приложения — как в NAPS2.
- **Понимает «капризные» МФУ.** Для mode/source подставляются настоящие
  значения драйвера (`24bit Color`, `Automatic Document Feeder`), геометрия
  кадра повторяется без неё при отказе, URI для устройств по IP подбирается
  автоматически через `airscan-discover`.
- **Ставится офлайн.** RPM собирается на AlmaLinux 9 (glibc 2.34) и
  устанавливается на РЕД ОС 9 без интернета и без компилятора: все
  зависимости SANE-стека — обычные пакеты дистрибутива.

```
┌──────────────────────────────────────────────────────┐
│  GUI: scanner-gui (Rust + GTK4 / libadwaita)         │
│  профили · предпросмотр · страницы · экспорт PDF     │
├──────────────────────────────────────────────────────┤
│  JSON-lines протокол (stdin/stdout)                  │
├──────────────────────────────────────────────────────┤
│  Scan Service: scanner-worker (Rust)                 │
│  очередь · отмена · таймауты · временные файлы       │
├──────────────────────────────────────────────────────┤
│  SANE: scanimage CLI (по умолчанию) | libsane FFI    │
├──────────────────────────────────────────────────────┤
│  USB │ SANE backends │ eSCL/AirScan │ WSD            │
└──────────────────────────────────────────────────────┘
```

## Возможности

| | |
|---|---|
| **Устройства** | автопоиск USB и сетевых сканеров (`scanimage -L`); добавление по IP с проверкой подключения и автоподбором URI — без правки `/etc/sane.d` (временный `SANE_CONFIG_DIR` для sane-airscan); готовый сниппет `airscan.conf` с кнопкой «Скопировать»; профили устройств в SQLite |
| **Профили** | DPI 75–600, режим (цвет / серый / ч-б), источник (планшет / ADF / ADF Duplex), формат A4 / A5 / Letter / A3 / максимум; смешанные форматы в одном документе — PDF по фактическим размерам каждой страницы |
| **Страницы** | галерея с эскизами, поворот, интерактивная обрезка с живым предпросмотром, автоконтраст, авто-выправление перекоса (deskew) с авто-обрезкой полей, удаление и drag&drop-перестановка, «применить ко всем», мультивыбор (Ctrl+щелчок / Ctrl+A) — удалить / сохранить / повернуть выбранные |
| **Дуплекс** | ручной дуплекс «лицевая/оборотная»: сканируете лицевые стороны, приложение просит перевернуть стоп, переплетает страницы автоматически; авторазворот чётных страниц на 180° |
| **Автоматизация** | пропуск пустых страниц с настраиваемым порогом (при скане и кнопкой для готового документа), предпросмотр планшета в 75 DPI без попадания в документ, наблюдаемая папка (запись МФУ напрямую), сторож зависших заданий и таймауты вместо вечных «шестерёнок» |
| **Экспорт** | PDF (JPEG внутри, опционально поисковый слой через локальный Tesseract — для изолированных сетей), PNG, JPEG, многостраничный TIFF; шаблоны имён `{date} {time} {profile} {device}`; отправка в папку (в т.ч. SMB) и по почте (xdg-email); подписание ГОСТ внешним криптоинструментом (КриптоПро и др.) |
| **Интерфейс** | русский и английский (плюс внешние переводы JSON без перекомпиляции), светлая/тёмная темы, анимация сканирования, статусы устройств «доступен / недоступен», горячие клавиши, импорт файлов перетаскиванием в окно |
| **CLI** | `scanner-cli` для скриптов и безлюдных сценариев: список устройств, скан в PDF/PNG, `--ocr`, `--blank-skip`, шаблоны имён, прогресс в stderr |

<details>
<summary>Полный список горячих клавиш</summary>

| Клавиши | Действие |
|---------|----------|
| `Ctrl+O` | импорт изображений |
| `Ctrl+S` | сохранить документ |
| `Ctrl+Enter` | сканировать |
| `Ctrl+R` | предпросмотр |
| `Delete` | удалить страницу |
| `F5` | обновить устройства |
| `Ctrl+A` / `Ctrl+Shift+A` | выделить все / снять выделение |
| `Ctrl+Shift+Delete` | удалить выбранные |

</details>

## Установка

### Готовый RPM (РЕД ОС 9 / CentOS Stream 9 / AlmaLinux 9 / Fedora)

Скачайте пакет со страницы [последнего релиза](https://github.com/flytimopheev-sketch/scanner-app/releases/latest)
(`scanner-app-<версия>-1.el9.x86_64.rpm` + контрольная сумма `.sha256`):

```bash
sudo dnf install ./scanner-app-0.3.5-1.el9.x86_64.rpm
```

Пакет тянет `sane-backends`, рекомендует `sane-airscan`, `ipp-usb`,
`tesseract` — после установки просто запустите «Сканер документов» из меню.

> Для РЕД ОС 8 (glibc 2.28) соберите пакет из офлайн-архива:
> `rpmbuild -bb packaging/scanner-app.spec` после
> `dnf builddep packaging/scanner-app.spec` (см. [OFFLINE_BUILD.md](OFFLINE_BUILD.md)).

### Сборка из исходников

```bash
# РЕД ОС / Fedora / EL9
# libadwaita-devel в EL9 лежит в репозитории CRB:
sudo dnf install dnf-plugins-core
sudo dnf config-manager --set-enabled crb
sudo dnf install rust cargo clang gtk4-devel libadwaita-devel \
                 sane-backends sane-airscan ipp-usb
./packaging/build.sh --release

# Debian / Ubuntu
sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev \
                 sane-utils sane-airscan ipp-usb
cargo build --release
```

Бинарники появятся в `target/release/`: `scanner-gui`, `scanner-worker`
(воркер ищется рядом с GUI, затем в `PATH`), `scanner-cli`.

**Закрытая сеть без интернета:** `./packaging/vendor.sh` создаёт `vendor/`
(197 крейтов) и `.cargo/config.toml`, после чего сборка выполняется командой
`cargo build --release --offline`. Готовый комплект — архив
`scanner-app-*-offline.tar.gz` из релиза. Подробности: [OFFLINE_BUILD.md](OFFLINE_BUILD.md).

### Без сканера (демо-режим)

```bash
SCANNER_BACKEND=mock ./target/release/scanner-gui
```

Три мок-устройства «сканируют» синтетические страницы с анимацией —
удобно оценить интерфейс.

## Видеопрезентация

Два коротких ролика (40 секунд, 1080p, со звуком) лежат в [`docs/videos/`](docs/videos/) и приложены к релизу:

| «Главный экран» — рабочий цикл программы | «Обзор» — возможности и сценарии |
|---|---|
| <a href="docs/videos/scanner-app-presentation-2.mp4"><img src="docs/videos/scanner-app-poster-2.png" width="380" alt="Ролик 2: главный экран" /></a> | <a href="docs/videos/scanner-app-presentation.mp4"><img src="docs/videos/scanner-app-poster.png" width="380" alt="Ролик 1: обзор" /></a> |
| <a href="docs/videos/scanner-app-presentation-2.mp4">scanner-app-presentation-2.mp4</a> | <a href="docs/videos/scanner-app-presentation.mp4">scanner-app-presentation.mp4</a> |

Кадры и анимация собраны кодом на open-source генераторе [cinetic](https://github.com/Leonxlnx/cinetic) (Remotion), музыка и звуки — свободные (mixkit, Kenney CC0); авторские указания — [CREDITS-1.md](docs/videos/CREDITS-1.md) и [CREDITS-2.md](docs/videos/CREDITS-2.md).

## Скриншоты

Снимки сделаны в мок-режиме на виртуальном дисплее (`docs/screenshots/`,
воспроизведение — `bash scripts/screenshots.sh out/`):

| | |
|---|---|
| <img src="docs/screenshots/04-gallery.png" width="380" alt="Галерея страниц" /> | <img src="docs/screenshots/04b-selection.png" width="380" alt="Мультивыбор страниц" /> |
| *Галерея после скана ADF с авто-выправлением* | *Мультивыбор: удалить / сохранить / повернуть* |
| <img src="docs/screenshots/02-add-device.png" width="380" alt="Добавление устройства" /> | <img src="docs/screenshots/07-dark-theme.png" width="380" alt="Тёмная тема" /> |
| *Автопоиск и подключение сканера по IP* | *Тёмная тема* |

Ещё: [профили](docs/screenshots/03-profiles.png) ·
[предпросмотр](docs/screenshots/05-preview.png) ·
[о программе](docs/screenshots/06-about.png)

## Консольный режим

```bash
scanner-cli --list-devices
scanner-cli -p "Договоры" --out /tmp/out.pdf --blank-skip
scanner-cli --device airscan:e0:Brother --dpi 300 --mode gray \
            --source adf --format pdf --ocr --out scan.pdf
SCANNER_BACKEND=mock scanner-cli --out demo.pdf        # без железа
scanner-cli --preview --out preview.png                # низкое DPI
```

Поддерживаются `--template`, `--ocr-langs`, `--blank-skip`; прогресс и
пропуск пустых страниц печатаются в stderr. Коды возврата: 0 / 1 / 2.

## Настройка РЕД ОС для реальных сканеров

Базовая проверка окружения:

```bash
sudo dnf install sane-backends sane-backends-devel
scanimage -L          # обнаружение устройств
scanimage -T          # тест первого устройства
lsusb                 # USB-устройства
sane-find-scanner     # поиск USB-сканеров SANE
```

- **Сетевые eSCL/WSD-сканеры** — пакет `sane-airscan` (проверен с Brother,
  Canon, Epson, HP, Kyocera, Lexmark, Pantum, Ricoh, Samsung, Xerox).
- **USB МФУ с IPP-over-USB** — пакет `ipp-usb`; eSCL-устройства обычно
  работают и через USB, WSD-only — через `ipp-usb` не работают.
- **USB-права**: пользователь должен состоять в группе `lp`; для
  автоматической выдачи прав используйте `packaging/60-scanner-app.rules`:

  ```bash
  sudo cp packaging/60-scanner-app.rules /etc/udev/rules.d/
  sudo udevadm control --reload-rules
  ```

- **Сканер по IP навсегда** — в диалоге «Добавить устройство → По IP»
  есть готовый сниппет с кнопкой «Скопировать»:

  ```
  # /etc/sane.d/airscan.conf
  device "Office MFP" {
      uri = "escl:http://192.168.1.50:8080"
  }
  ```

  После правки проверьте: `scanimage -L`. Приложение также умеет работать
  с устройством по IP вообще без правки системных конфигов (временный
  `SANE_CONFIG_DIR`), но для постоянного использования рекомендуется
  сниппет выше.

Важно: невозможно гарантировать поддержку абсолютно любого сканера. Если
устройству нужен закрытый Windows-драйвер без SANE/eSCL/WSD-интерфейса,
работать с ним приложение не сможет — проверяйте модель в базе SANE.

## Дополнительно

<details>
<summary>Прямой FFI к libsane (feature <code>sane-ffi</code>)</summary>

По умолчанию используется надёжная обёртка CLI `scanimage`. Прямая работа
через SANE API включается cargo-фичей (на машине сборки нужен
`sane-backends-devel` / `libsane-dev`, в рантайме — `SCANNER_BACKEND=sane`):

```bash
sudo dnf install sane-backends-devel
cargo build --release --features sane-ffi
SCANNER_BACKEND=sane ./target/release/scanner-gui
```

</details>

<details>
<summary>Подписание PDF (ГОСТ, контур РЕД ОС)</summary>

Полноценная ГОСТ-подпись выполняется внешним криптоинструментом
(КриптоПро CSP, VipNet и т.п.). В «Настройках» задайте команду-шаблон:

```
cryptcp -signf -detach -cert {file}
# или
tool {file} {out}
```

Плейсхолдеры: `{file}` — путь к PDF, `{out}` — путь результата
(по умолчанию `<имя>-signed.pdf`). Приложение выполняет команду через
`sh -c` после экспорта и показывает результат; ненулевой код возврата
считается ошибкой подписания. Включается флагом «Подписывать после
экспорта» или галочкой «Подписать (ГОСТ)» в диалоге экспорта.

</details>

<details>
<summary>Внешние переводы (L10N без перекомпиляции)</summary>

Положите файл `<код языка>.json` (плоская карта `"ключ": "перевод"`) в
`~/.local/share/scanner-app/l10n/` или `/etc/scanner-app/l10n/` — строки
перекроют встроенные, а новый язык появится в интерфейсе. Шаблон можно
создать пунктом меню «Настройки → Папка переводов». Приоритет:
`$SCANNER_APP_L10N_DIR` → пользовательский каталог → системный.

</details>

<details>
<summary>Протокол worker ↔ GUI</summary>

JSON lines: запросы — в stdin воркера, ответы и события — в stdout.

```jsonc
// Запрос
{"id": 3, "cmd": "scan", "device": "airscan:e0:Brother MFC-L2750DW",
 "options": {"resolution": 300, "mode": "color", "source": "adf_duplex", "format": "a4"},
 "out_dir": "/tmp/scans/job-1"}

// Ответ и события
{"kind":"ok","id":3,"result":{"started":true}}
{"kind":"event","event":{"type":"page_started","page":1}}
{"kind":"event","event":{"type":"page_done","page":1,"path":"/tmp/scans/job-1/page-0001.tiff"}}
{"kind":"event","event":{"type":"finished","pages":2,"files":["..."]}}
```

Команды: `ping`, `list_devices`, `capabilities`, `scan`, `cancel`,
`test_ip`, `shutdown`. Воркер можно использовать и отдельно — напишите
своего клиента на чём угодно, протокол тривиален.

</details>

<details>
<summary>Где хранятся данные</summary>

| Что | Где |
|-----|-----|
| База SQLite (устройства, профили, настройки) | `~/.local/share/scanner-app/scanner-app.db` |
| Временные сканы и эскизы | `~/.local/share/scanner-app/tmp/scans/` (старше 24 ч чистятся при старте) |
| Журнал ошибок GUI | `~/.local/share/scanner-app/logs/gui.log` |
| Внешние переводы | `~/.local/share/scanner-app/l10n/<код>.json`, `/etc/scanner-app/l10n/` |

</details>

## Структура проекта

```
scanner-app/
├── crates/
│   ├── scanner-core/          # ядро: бэкенды, задания, хранилище, экспорт
│   │   └── src/
│   │       ├── lib.rs         # публичный API + тесты
│   │       ├── backend.rs     # трейт ScannerBackend + фабрика
│   │       ├── scanimage.rs   # бэкенд CLI scanimage (по умолчанию)
│   │       ├── sane_ffi.rs    # прямой FFI к libsane (feature "sane-ffi")
│   │       ├── mock.rs        # мок-бэкенд без железа (SCANNER_BACKEND=mock)
│   │       ├── scan_job.rs    # события заданий + протокол worker<->GUI
│   │       ├── store.rs       # SQLite: устройства, профили, настройки
│   │       ├── imageproc.rs   # поворот, обрезка, автоконтраст, эскизы
│   │       ├── export.rs      # PDF (lopdf), PNG/JPEG/TIFF
│   │       ├── ocr.rs         # OCR через локальный Tesseract
│   │       ├── duplex.rs      # ручной дуплекс: переплетение лиц/оборотов
│   │       ├── naming.rs      # шаблоны имён файлов
│   │       ├── sign.rs        # подписание PDF внешним инструментом (ГОСТ)
│   │       ├── i18n.rs        # RU/EN словарь + внешние переводы (*.json)
│   │       └── config.rs      # XDG-пути, журнал, очистка временных файлов
│   ├── scanner-worker/        # отдельный процесс: JSON-lines stdin/stdout
│   ├── scanner-gui/           # GTK4/libadwaita: окно, диалоги, тема
│   └── scanner-cli/           # консольный режим для скриптов и CI
├── .github/workflows/         # CI: check/test/smoke/скриншоты/RPM + Release
├── .gitlab-ci.yml             # тот же конвейер для GitLab CE
├── data/schema.sql            # схема SQLite (справочно)
├── docs/screenshots/          # снимки интерфейса (мок-режим)
├── docs/videos/               # видеопрезентация (ролики + постеры + титры)
├── packaging/
│   ├── scanner-app.spec       # RPM-пакет (AlmaLinux 9 → РЕД ОС 9)
│   ├── glibc-compat.c         # шим glibc 2.35+ → 2.34 (hypot, pidfd_*)
│   ├── vendor.sh              # подготовка офлайн-сборки (cargo vendor)
│   ├── scanner-app.desktop / scanner-app.svg
│   ├── 60-scanner-app.rules   # udev-правила для USB-сканеров
│   └── build.sh
└── scripts/screenshots.sh     # скриншот-сценарий одной командой
```

## Тесты

```bash
cargo test -p scanner-core
```

Покрыты: парсер `scanimage -L`, парсер `scanimage --help` (возможности
устройства, сырые значения mode/source), извлечение IP из имени устройства,
i18n, конвейер правок страницы (поворот+обрезка), сборка и слияние PDF,
многостраничный TIFF, авто-выправление/авто-обрезка, детекция пустых
страниц, переплетение ручного дуплекса, шаблоны имён, команда подписи,
аргументы OCR, миграция БД 0.1 → 0.2, предпросмотр mock-бэкенда,
хранилище профилей. CI дополнительно прогоняет смок-тесты CLI и воркера
на mock-бэкенде и скриншот-сценарий под Xvfb.

## Дорожная карта

- [ ] потоковое ACK для LongDF-событий воркера и приоритетная очередь заданий;
- [ ] выбор качества JPEG при экспорте;
- [ ] OCR-слои для PNG/JPEG/TIFF-экспорта (сейчас OCR только для PDF);
- [ ] встроенное слияние нескольких документов в один;
- [ ] автозапуск по расписанию (timer РЕД ОС) для безлюдного сканирования.

## Участие в проекте

Приветствуются баг-репорты (шаблон «Сообщить о проблеме» — приложите вывод
`scanimage -L` и журнал `gui.log`) и pull request'ы: `cargo fmt`,
`cargo clippy`, `cargo test -p scanner-core` перед отправкой. Подробнее —
[CONTRIBUTING.md](CONTRIBUTING.md).

## История версий

См. [CHANGELOG.md](CHANGELOG.md) — то же, что и в RPM-ченджлоге
(`packaging/scanner-app.spec`).

## Лицензия

GPL-3.0-or-later. Сторонние зависимости — crates.io (см. `Cargo.toml`).
