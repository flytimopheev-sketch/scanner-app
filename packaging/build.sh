#!/usr/bin/env bash
# Сборка «Сканера документов» (РЕД ОС / любой Linux с GTK4).
# Использование:
#   ./packaging/build.sh              # debug-сборка
#   ./packaging/build.sh --release    # release-сборка
set -euo pipefail

cd "$(dirname "$0")/.."

PROFILE="debug"
if [[ "${1:-}" == "--release" ]]; then
    PROFILE="release"
fi

# Пакеты для сборки (РЕД ОС / Fedora / ALT):
#   sudo dnf install dnf-plugins-core
#   sudo dnf config-manager --set-enabled crb      # CRB: там libadwaita-devel (EL9)
#   sudo dnf install rust cargo clang gtk4-devel libadwaita-devel \
#                    sane-backends sane-airscan ipp-usb
# Для FFI-бэкенда libsane дополнительно: sane-backends-devel
# и собрать с фичей: cargo build --features sane-ffi

echo "==> cargo build --$PROFILE"

# pango в EL9 / РЕД ОС 9 — 1.48.7, а gtk4-rs 0.9 требует >= 1.50 (фича v4_6).
# Проверку версии отключаем: прямых ссылок на pango-символы в бинарниках нет
# (все вызовы pango идут через libgtk-4.so.1). На системах с новым pango
# (Debian/Fedora) это тоже безвредно.
export SYSTEM_DEPS_PANGO_NO_PKG_CONFIG=1
export SYSTEM_DEPS_PANGO_LIB=pango-1.0

cargo build "--$PROFILE"

BIN_DIR="target/$PROFILE"
echo
echo "==> Готово:"
echo "    $BIN_DIR/scanner-gui     — GUI"
echo "    $BIN_DIR/scanner-worker  — воркер SANE (кладите рядом с GUI)"
echo
echo "==> Проверка окружения SANE на машине со сканером:"
echo "    scanimage -L          # обнаружение устройств"
echo "    scanimage -T          # тест устройства"
echo "    airscan-discover      # сетевые eSCL/WSD-устройства"
echo
echo "==> Запуск:"
echo "    $BIN_DIR/scanner-gui"
echo
echo "    Без сканера можно смотреть интерфейс на мок-устройствах:"
echo "    SCANNER_BACKEND=mock $BIN_DIR/scanner-gui"
