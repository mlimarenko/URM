"""Шаблоны каталога ``templates/`` репозитория как графы — для тестов.

Worker не читает каталог с диска: шаблоны ему присылает API. Тесты разбирают
шипуемые документы той же моделью ``Graph``, что и интерпретатор.
"""

from __future__ import annotations

from pathlib import Path
from uuid import NAMESPACE_URL, uuid5

from urm_worker.graph import Graph

CATALOG_DIR = Path(__file__).resolve().parents[3] / "templates"


def catalog_source_id(name: str) -> str:
    """Неизменяемый UUID источника для согласованных каталожных fixtures."""
    return str(uuid5(NAMESPACE_URL, f"urn:urm-test-source:{name}"))


def load_template(name: str) -> Graph:
    """Один документ каталога; пропавший файл падает ``FileNotFoundError`` с путём."""
    return Graph.model_validate_json((CATALOG_DIR / f"{name}.json").read_bytes())


def load_catalog() -> dict[str, Graph]:
    """Все ``*.json`` каталога по имени файла; порядок обхода не влияет на набор."""
    return {path.stem: load_template(path.stem) for path in sorted(CATALOG_DIR.glob("*.json"))}
