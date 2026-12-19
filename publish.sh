#!/usr/bin/env bash
# Публикация проекта в GitHub одной командой.
#
# Использование:
#   ./publish.sh https://github.com/USER/scanner-app.git
#
# Что делает:
#   1. git init (если ещё не репозиторий) + первый коммит;
#   2. привязывает remote и пушит main;
#   3. ставит тег v<версия из Cargo.toml> (сейчас v0.2.0) и пушит его —
#      по тегу CI соберёт RPM и офлайн-архив и прикрепит их к GitHub Release.
#
# Аутентификация (любой вариант):
#   - git credential helper / GitHub CLI (gh auth login);
#   - HTTPS с персональным токеном (PAT, права repo + workflow):
#       git remote set-url origin https://<TOKEN>@github.com/USER/scanner-app.git
#   - SSH-ключ: ssh-keygen && настройте ключ в GitHub, используйте
#       git@github.com:USER/scanner-app.git
#
# Примечание: vendor/ и .cargo/config.toml в git не попадают (.gitignore) —
# их при необходимости создаёт packaging/vendor.sh, а CI вендорит сам.
set -euo pipefail
cd "$(dirname "$0")"

REMOTE="${1:?Укажите URL репозитория: ./publish.sh https://github.com/USER/scanner-app.git}"
BRANCH="main"

if [ ! -d .git ]; then
    git init -b "$BRANCH"
    git add -A
    git commit -m "scanner-app 0.2.0: SANE-сканер для РЕД ОС (GTK4/libadwaita)"
else
    git add -A
    git commit -m "scanner-app: обновление" || echo "нечего коммитить"
fi

git remote remove origin 2>/dev/null || true
git remote add origin "$REMOTE"
git push -u origin "$BRANCH"

VER="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
TAG="v${VER}"
if git rev-parse "$TAG" >/dev/null 2>&1; then
    echo "Тег $TAG уже существует — пропускаю (сборка релиза уже запущена)."
else
    git tag "$TAG"
    git push origin "$TAG"
    echo "Тег $TAG отправлен: Actions соберут RPM и прикрепят к Release."
fi

echo
echo "Готово. Дальше:"
echo "  - вкладка Actions: джобы check / mock-smoke / rpm (RPM — в артефактах джобы rpm);"
echo "  - Releases: после тега $TAG появится релиз с RPM и офлайн-архивом."
