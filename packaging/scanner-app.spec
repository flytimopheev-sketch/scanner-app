# RPM spec для РЕД ОС / RPM-based дистрибутивов.
# Сборка: rpmbuild -bb packaging/scanner-app.spec
# Требуются пакеты разработки: rust cargo gtk4-devel libadwaita-devel clang
# Сборка идёт с --offline: Source0 должен содержать каталог vendor/
# (197 крейтов) и .cargo/config.toml — см. OFFLINE_BUILD.md.
# Подойдёт архив scanner-app-0.2.1-offline.tar.gz как есть.

%global _enable_debug_package 0
%global debug_package %{nil}

Name:           scanner-app
Version:        0.3.6
Release:        1%{?dist}
Summary:        Document scanner frontend for SANE (NAPS2-like)
License:        GPL-3.0-or-later
URL:            https://example.local/scanner-app

# Исходники: tar с корнем проекта (Cargo.toml, crates/, packaging/...)
Source0:        %{name}-%{version}.tar.gz
Source1:        scanner-app.desktop
Source2:        scanner-app.svg

BuildRequires:  rust
BuildRequires:  cargo
BuildRequires:  clang
BuildRequires:  gcc
BuildRequires:  pkgconfig(gtk4) >= 4.6
BuildRequires:  pkgconfig(libadwaita-1) >= 1.4
Requires:       sane-backends
Recommends:     sane-airscan
Recommends:     ipp-usb
Recommends:     airscan-discover
Recommends:     tesseract
Recommends:     tesseract-rus
Recommends:     xdg-email

# Rust std (rustc, собранный на новом glibc) ссылается на слабые символы
# pidfd_spawnp/pidfd_getpid (GLIBC_2.39, есть fallback на старых glibc) —
# авто-Requires(GLIBC_2.39) ложный и ломает установку на РЕД ОС 9 (glibc 2.34).
%global __requires_exclude ^libc\.so\.6\(GLIBC_2\.3[5-9]\).*$

%description
Универсальный фронтенд для SANE: USB-сканеры, сетевые устройства
(eSCL/AirScan, WSD), МФУ с автоподатчиком (ADF), аппаратным и ручным
дуплексом. Профили сканирования, обработка страниц (поворот, интерактивная
обрезка, авто-выправление, автоконтраст, пропуск пустых страниц), OCR
через локальный Tesseract (поисковый PDF), экспорт PDF/PNG/JPEG/TIFF,
шаблоны имён, отправка в папку/почту, наблюдаемая папка, консольный
режим scanner-cli. GUI отделён от scanner-worker, что защищает интерфейс
от зависаний и падений драйверов.

%prep
%setup -q

%build
export CARGO_NET_OFFLINE=true

# Шим совместимости glibc (packaging/glibc-compat.c):
#   hypot -> самодостаточная реализация через --wrap (см. файл),
#   pidfd_spawnp/pidfd_getpid -> заглушки ENOSYS (fallback в std).
# Бинарники собираются с требованием glibc >= 2.34 (РЕД ОС 9 / EL9),
# независимо от glibc, на котором собран сам rustc.
gcc -O2 -fno-math-errno -c packaging/glibc-compat.c -o packaging/glibc-compat.o
export RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=$PWD/packaging/glibc-compat.o -C link-arg=-Wl,--wrap=hypot"

# pango в EL9 / РЕД ОС 9 — 1.48.7, а gtk4-rs 0.9 требует >= 1.50 (фича v4_6).
# Отключаем проверку версии pango: в бинарники прямые ссылки на pango-символы
# не попадают (nm -D: все вызовы pango идут через libgtk-4.so.1, которая на
# EL9 сама собрана против pango 1.48). Проверено локальной release-сборкой.
export SYSTEM_DEPS_PANGO_NO_PKG_CONFIG=1
export SYSTEM_DEPS_PANGO_LIB=pango-1.0

cargo build --release --offline

%install
install -Dm 0755 target/release/scanner-gui    %{buildroot}%{_bindir}/scanner-gui
install -Dm 0755 target/release/scanner-worker %{buildroot}%{_bindir}/scanner-worker
install -Dm 0755 target/release/scanner-cli    %{buildroot}%{_bindir}/scanner-cli
install -Dm 0644 %{SOURCE1} %{buildroot}%{_datadir}/applications/%{name}.desktop
install -Dm 0644 %{SOURCE2} %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/%{name}.svg

%files
%license LICENSE
%doc README.md
%{_bindir}/scanner-gui
%{_bindir}/scanner-worker
%{_bindir}/scanner-cli
%{_datadir}/applications/%{name}.desktop
%{_datadir}/icons/hicolor/scalable/apps/%{name}.svg

%changelog
* Sun Dec 21 2026 Scanner App Team <dev@example.local> - 0.3.6-1
- Многостраничный скан ADF и дуплекс: сбой драйвера в середине пакета
  («Invalid argument», «Error during device I/O» на второй и далее
  страницах — типично для sane-airscan) больше не удаляет отсканированные
  страницы: повтор без геометрии кадра выполняется только если не записано
  ни одной страницы, а страницы, успевшие записаться до сбоя, добавляются
  в документ из списка воркера
- Пакет, завершённый драйвером ошибкой «податчик пуст» после записи всех
  страниц, считается успешным (скан не помечается ошибкой)
- При смерти воркера во время скана страницы из каталога задания
  восстанавливаются в галерею

* Sat Dec 19 2026 Scanner App Team <dev@example.local> - 0.3.5-1
- Реальные значения mode/source из возможностей драйвера: канонический
  «Color» у некоторых МФУ называется «24bit Color[Fast]», «ADF» —
  «Automatic Document Feeder»; scanimage/libsane получают точное значение
  из списка ограничений (pick_option_value, параллельные mode_names/
  source_names) — исправляет ошибки mode/source у Ricoh, Pantum, Kyocera
- Планшет без --source, если драйвер его не называет (драйвер мог
  оставаться в режиме ADF по умолчанию)
- Дедупликация эскизов в галерее (thumbs_pending): при перестройке
  после каждой страницы не плодятся задачи рендера; готовый эскиз
  ищется по пути кэша, а не по сместившемуся индексу плитки
- Очистка временных сканов старше 24 ч при старте GUI
  (job/preview/send/cli/edit, каталоги sane-cfg-*)

* Tue Oct 20 2026 Scanner App Team <dev@example.local> - 0.3.4-1
- Страницы больше не теряются после успешного скана («пока нет страниц»):
  планшет теперь шлёт событие готовности страницы, последняя страница ADF
  добавляется из финального списка задания (reconcile по Finished).
- «Шестерёнка» больше не крутится бесконечно: галерея перестраивается
  при завершении/ошибке/отмене задания.
- Сторож интерфейса: зависшее задание отменяется автоматически (4 мин без
  событий, воркер шлёт сердцебиение каждые 10 с), блокировка UI снимается
  ещё через 90 с; устройство с потерянным ответом честно помечается
  недоступным через 45 с вместо вечной «Проверки сканера…».
- Замерзание окна при открытии предпросмотра страницы устранено: декод
  больших TIFF перенесён из главного потока в пул потоков.
- Дубли страниц при повторе задания без геометрии кадра исключены.
- Для устройств по IP без URI точный URI подтягивается из airscan-discover
  (кэш 10 мин) — помогает Ricoh/Pantum с нестандартным портом eSCL.
- Корректное закрытие: при закрытии окна воркеру отправляются Cancel/Shutdown.
* Tue Oct 13 2026 Scanner App Team <dev@example.local> - 0.3.3-1
- Устранено «замерзание» интерфейса после потери связи с воркером:
  GUI-клиент теперь лениво перезапускает процесс воркера по первому
  новому запросу (анти-шторм 2 с), а каждый запрос либо доставлен
  (id), либо честно отклонён — вызывающий код сбрасывает ожидания.
- Смерть воркера больше не оставляет интерфейс заблокированным:
  сбрасываются все ожидания (проверка сканера, спиннер диалога
  проверки IP, кнопки на время скана), тост об ошибке — не чаще
  раза в 10 с.
- Повторный выбор сканера при потерянном ответе «возможностей»
  снова отправляет запрос через 25 с (записи caps_pending с меткой
  времени и id; устаревший ответ не отменяет новый запрос).
- Зависание скана и потерянный запрос «Сканировать» больше не
  блокируют кнопки навсегда: при недоставке запроса блокировка
  снимается, показывается ошибка.
- Возможности устройств: недоступное устройство теперь честно
  возвращает ошибку SANE (статус «Недоступен» + текст в строке
  состояния), а не пустые возможности со статусом «ОК».
- run_capture читает stderr дочернего процесса (защита от
  переполнения пайпа при большом выводе).
* Tue Oct 13 2026 Scanner App Team <dev@example.local> - 0.3.2-1
- Исправлено «зависание» при выборе сканера из списка: воркер выполнял
  опрос устройств и чтение возможностей синхронно в главном цикле — пока
  scanimage стучался в недоступный сетевой МФУ (до 30-90 с), воркер не
  отвечал ни на что. Теперь ListDevices/Capabilities/TestIp/Scan/Preview
  идут в фоновых потоках, главный цикл всегда принимает Cancel/Shutdown.
- Повторные выборы одного сканера больше не копят очередь запросов
  (дедупликация Capabilities), устаревшие ответы отбрасываются по имени
  устройства (раньше возможности одного сканера могли примениться к другому)
- Сканирование получило предохранитель: зависший scanimage (полуоткрытый
  TCP, недоступное устройство) прерывается по таймауту 30 минут вместо
  вечного прогресса
- Длинные операции бэкенда сериализованы: отмена больше не может убить
  чужой процесс scanimage
* Mon Oct 12 2026 Scanner App Team <dev@example.local> - 0.3.1-1
- A4 вместо «большого листа»: геометрия кадра (-l/-t/-x/-y) передаётся и
  автоподатчику (раньше — только планшету), при отказе драйвера скан
  повторяется без геометрии, а страницы, отсканированные больше выбранного
  формата, автоматически обрезаются до формата (A4/A3/A5/Letter) —
  «выбрал A4 — получил A4» даже если драйвер отдал всё стекло
- Поворот больше не «режет» изображение: рамка обрезки и доворот
  переносятся вместе с поворотом страницы (90/180/270)
- Добавление сканера по IP: точный URI от airscan-discover или eSCL-проба
  (GET /eSCL) сохраняется в устройстве; порт подбирается автоматически
  (80/8080/9090/5357), TCP-проверка перед запуском scanimage; корректная
  диагностика, когда sane-airscan уже установлен (вместо ложного
  «установите sane-airscan» при ошибке Invalid argument)

* Mon Oct 12 2026 Scanner App Team <dev@example.local> - 0.2.1-1
- Исправлена установка/запуск на РЕД ОС 9 (glibc 2.34): link-time шим
  привязывает hypot к GLIBC_2.2.5 и заменяет pidfd_* заглушками (fallback
  в std) — бинарники требуют только glibc >= 2.34 независимо от того,
  на каком glibc собран rustc; ложные авто-Requires(GLIBC_2.39) исчезают
- Исправлена невидимая надпись строк настроек на системах с патченной
  темой (РЕД ОС): светлая/тёмная палитры полностью фиксируют цвета текста
- Ошибка запуска scanner-worker больше не прерывает запуск приложения —
  показывается тост и запись в журнале; stderr воркера пишется в worker.log
- Диагностика поиска устройств: stderr scanimage -L попадает в журнал;
  fallback-пути поиска scanimage; подсказки по sane-airscan при добавлении
  устройства по IP (двуязычные сообщения)

* Fri Oct 09 2026 Scanner App Team <dev@example.local> - 0.2.0-3
- Мультивыбор страниц (Ctrl+щелчок / Ctrl+A): удалить, сохранить
  и повернуть выбранные; панель «Выделено: N» с бейджами на плитках
- «Убрать пустые страницы» — автоудаление пустых листов уже
  отсканированного документа (порог из настроек)
- Смешанные форматы страниц: A4, затем A3 добавляются в конец документа,
  PDF экспортируется по фактическим размерам каждой страницы (тест)

* Tue Sep 08 2026 Scanner App Team <dev@example.local> - 0.2.0-2
- scanner-cli: --out теперь задаёт точное имя файла (раньше подменялось шаблоном),
  каталог назначения создаётся автоматически; исправлен смок-тест CI
- CI: RPM собирается в контейнере AlmaLinux 9 (glibc 2.34 — совместимость
  с РЕД ОС 9), артефакт выкладывается в Actions; сборка через vendor/--offline

* Fri Sep 05 2025 Scanner App Team <dev@example.local> - 0.2.0
- OCR через локальный Tesseract (поисковый PDF, merge постраничных PDF)
- Ручной дуплекс «лицевая/оборотная» с диалогом переворота стопа
- Автопропуск пустых страниц с настраиваемым порогом
- Предпросмотр планшета в низком DPI (не попадает в документ)
- Drag&drop переупорядочивание страниц, анимация сканирования
- Статус устройств (доступен/недоступен) в списке и шапке
- Интерактивная обрезка ручками по углам; заголовки у всех диалогов
- Диалог экспорта: шаблоны имён, OCR, отправка в папку/почту, подпись ГОСТ
- Наблюдаемая папка (запись МФУ), внешние переводы (JSON), scanner-cli
- Новый бинарник scanner-cli; сборка требует libadwaita >= 1.4

* Wed Sep 03 2025 Scanner App Team <dev@example.local> - 0.1.0
- Initial package: scanner-core, scanner-worker, scanner-gui (GTK4/libadwaita)
