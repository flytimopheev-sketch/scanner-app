# Сборка в закрытой сети (РЕД ОС без интернета)

Проект собирается в сети без доступа к интернету **без каких-либо изменений
в коде**. Все зависимости с crates.io уже скачаны в каталог `vendor/`
(197 крейтов), а файл `.cargo/config.toml` приказывает cargo брать их
оттуда и не обращаться в сеть. Системные библиотеки GTK4/SANE ставятся
из локального репозитория РЕД ОС (или RPM-пакетами).

## Что нужно на машине РЕД ОС

### 1. Инструментарий Rust

Подойдёт любой rustc **не старше 1.75** (в workspace задан
`rust-version = "1.75"`). Проверено на rustc/cargo **1.98.1**.

* Если в репозитории РЕД ОС есть пакеты `rust` и `cargo` версии ≥ 1.75 —
  ставьте их: `sudo dnf install rust cargo`.
* Если версия в репозитории старее или репозиторий недоступен — поставьте
  Rust офлайн с дистрибутивного tarball (см. раздел «Установка Rust
  офлайн» ниже).

### 2. Компилятор и системные библиотеки (из репо РЕД ОС или RPM)

```bash
# libadwaita-devel в EL9 / РЕД ОС 9 лежит в репозитории CRB:
sudo dnf install dnf-plugins-core
sudo dnf config-manager --set-enabled crb
sudo dnf install gcc gcc-c++ clang pkgconf-pkg-config make \
                 gtk4-devel libadwaita-devel \
                 sane-backends sane-airscan ipp-usb
```

* `gtk4-devel` ≥ 4.6 и `libadwaita-devel` ≥ 1.4 — обязательны для GUI
  (подтягивают glib/pango/cairo/gdk-pixbuf и прочее автоматически).
* `sane-airscan` / `ipp-usb` — рантайм для сетевых сканеров (eSCL/AirScan,
  WSD, driverless); в машину **сборки** они не обязательны, но рекомендованы.
* Дополнительно, только если нужен FFI-бэкенд libsane
  (`cargo build --features sane-ffi`): `sane-backends-devel`.
  Обычная сборка его не требует.

## Шаги сборки

```bash
tar -xzf scanner-app-0.2.1-offline.tar.gz
cd scanner-app-0.2.1
# pango в EL9 / РЕД ОС 9 — 1.48.7, а gtk4-rs 0.9 требует >= 1.50:
# отключаем проверку (прямых ссылок на pango-символы в бинарниках нет)
export SYSTEM_DEPS_pango_NO_PKG_CONFIG=1
export SYSTEM_DEPS_pango_LIB=pango-1.0

cargo build --release --offline
```

или то же самое скриптом (он делает этот export сам):

```bash
./packaging/build.sh --release
```

Результат в `target/release/`: `scanner-gui`, `scanner-worker`,
`scanner-cli`. Установка вручную:

```bash
sudo install -m755 target/release/scanner-{gui,worker,cli} /usr/local/bin/
sudo cp packaging/scanner-app.desktop /usr/share/applications/
sudo cp packaging/scanner-app.svg /usr/share/icons/hicolor/scalable/apps/
```

Готовый RPM (машина сборки может совпадать с рабочей):

```bash
rpmbuild -bb packaging/scanner-app.spec
```

Spec уже собирает с `--offline` и ожидает, что исходники содержат `vendor/`
(именно так устроен архив `scanner-app-0.2.1-offline.tar.gz`).

## Проверка без сканера

```bash
SCANNER_BACKEND=mock ./target/release/scanner-gui
```

Три мок-устройства сканируют синтетические страницы — удобно проверить
установку на машине без железа. Юнит-тесты: `cargo test -p scanner-core
--offline`.

## Установка Rust офлайн

Если в закрытой сети нет подходящего rustc:

1. На машине с интернетом (любой ОС) скачайте дистрибутивный tarball:
   `https://static.rust-lang.org/dist/rust-1.98.1-x86_64-unknown-linux-gnu.tar.xz`
   (одна папка, внутри `install.sh`; Cargo.lock и `vendor/` уже гарантируют
   совместимость версий крейтов, rustc достаточно любого ≥ 1.75).
2. Перенесите файл на машину РЕД ОС (флешка/файл-помойка/СКЗИ-канал —
   как принято в вашей сети).
3. Установите (без root тоже работает: `--prefix=$HOME/rust`):

   ```bash
   tar -xJf rust-1.98.1-x86_64-unknown-linux-gnu.tar.xz
   cd rust-1.98.1-x86_64-unknown-linux-gnu
   sudo ./install.sh            # или ./install.sh --prefix=$HOME/rust
   ```

4. Проверьте: `rustc --version`. Если ставили в `$HOME/rust`, добавьте
   `$HOME/rust/bin` в `PATH`.

## Как это проверено

Воспроизведён сценарий «машина без сети и без кэша cargo»: пустой
`CARGO_HOME`, чистый `CARGO_TARGET_DIR`, флаг `--offline`:

* `cargo build --workspace --offline` — успех (debug);
* `cargo test -p scanner-core --offline` — 35/35;
* `cargo build --release --offline` — 3 м 59 с, три бинарника.

То есть cargo не обращался ни к crates.io, ни к локальному кэшу — только
`vendor/`. На машине сборки дополнительно нужны лишь системные пакеты
из раздела «Что нужно» (gtk4-devel и т. д.) — это зона dnf, не cargo.

## Обновление зависимостей (будущее)

Если позже понадобится новая версия крейта:

1. На машине с интернетом: правите `Cargo.toml` → `cargo update` →
   `cargo vendor vendor` → коммитите обновлённые `Cargo.lock` и `vendor/`.
2. Переносите дельту в закрытую сеть обычным порядком.

## Альтернатива: внутреннее зеркало crates.io

Если в сети уже есть внутренний registry (Artifactory/Nexus/Gitea),
vendor можно не использовать — замените `.cargo/config.toml` на:

```toml
[source.crates-io]
replace-with = "mirror"

[source.mirror]
registry = "https://mirror.local/example/crates.io-index"
```

`vendor/` при этом можно удалить из архива — сборка станет легче.
Не используйте одновременно и vendor, и зеркало.

## Контроль целостности

SHA-256 архива с vendor указан рядом с файлом (`scanner-app-0.2.1-offline.tar.gz.sha256`).
Проверка на машине РЕД ОС:

```bash
sha256sum -c scanner-app-0.2.1-offline.tar.gz.sha256
```
