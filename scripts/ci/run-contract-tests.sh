#!/bin/sh
set -eu

# Контрактный набор воркера из его venv; runner e2e-temporal исполняет его
# внутри каждого контейнера каталога с локальным CA и выбранным диалектом.
# Аргументы — пути к наборам; маркер contract и -v заданы здесь.

export PATH="$HOME/.local/bin:$PATH"
cd "$CI_PROJECT_DIR/apps/worker"
exec uv run pytest -v -m contract "$@"
