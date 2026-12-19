#!/usr/bin/env bash
# Заготовка зависимостей для сборки из git-клона (для закрытой сети).
# На машине с интернетом:
#   ./packaging/vendor.sh
#   tar czf scanner-app-offline.tar.gz --exclude target --exclude .git .
# Перенесите архив в закрытую сеть: внутри будет vendor/ и .cargo/config.toml,
# сборка: cargo build --release --offline (см. OFFLINE_BUILD.md).
set -euo pipefail
cd "$(dirname "$0")/.."

echo "==> cargo vendor vendor"
cargo vendor vendor

echo "==> .cargo/config.toml"
mkdir -p .cargo
cat > .cargo/config.toml <<'EOF'
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "vendor"
EOF

echo "Готово: vendor/ (197 крейтов) + .cargo/config.toml. Проверка комплектности:"
cargo check --offline -p scanner-core
