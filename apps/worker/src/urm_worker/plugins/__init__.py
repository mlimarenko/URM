"""Публичные контракты, ``@action`` и загрузчик плагинов worker."""

from __future__ import annotations

from urm_worker.plugins.actions import (
    ActionSpec,
    FormCheckIssue,
    FormCheckResult,
    action,
    action_spec,
)
from urm_worker.plugins.artifacts import ToolArtifact
from urm_worker.plugins.capabilities import Capabilities, DirectoryProvider, Provider
from urm_worker.plugins.context import (
    SECRET_REF_SCHEME,
    ActionContext,
    Secret,
    SecretRef,
    SecretResolver,
    secret_ref,
    secret_ref_name,
)
from urm_worker.plugins.loader import (
    PLUGIN_GROUP,
    PluginLoadError,
    configure_plugin_directory,
    find_action,
    find_action_async,
    load_manifest,
)
from urm_worker.plugins.manifest import Manifest, PluginManifest
from urm_worker.plugins.tools import (
    CAPTURE_ERROR_CATEGORIES,
    CAPTURE_LIMIT_BYTES,
    MAX_LINE_CHARS,
    REDACTED,
    SensitiveValues,
    ToolLaunchError,
    ToolLine,
    ToolLogWriter,
    ToolNotConfiguredError,
    ToolRedactor,
    ToolResult,
    ToolResultRecord,
    ToolResultSink,
    ToolTruncation,
    normalize_capture_errors,
    require_sync_sink,
    run_tool,
)

__all__ = [
    "CAPTURE_ERROR_CATEGORIES",
    "CAPTURE_LIMIT_BYTES",
    "MAX_LINE_CHARS",
    "PLUGIN_GROUP",
    "REDACTED",
    "SECRET_REF_SCHEME",
    "ActionContext",
    "ActionSpec",
    "Capabilities",
    "DirectoryProvider",
    "FormCheckIssue",
    "FormCheckResult",
    "Manifest",
    "PluginLoadError",
    "PluginManifest",
    "Provider",
    "Secret",
    "SecretRef",
    "SecretResolver",
    "SensitiveValues",
    "ToolArtifact",
    "ToolLaunchError",
    "ToolLine",
    "ToolLogWriter",
    "ToolNotConfiguredError",
    "ToolRedactor",
    "ToolResult",
    "ToolResultRecord",
    "ToolResultSink",
    "ToolTruncation",
    "action",
    "action_spec",
    "configure_plugin_directory",
    "find_action",
    "find_action_async",
    "load_manifest",
    "normalize_capture_errors",
    "require_sync_sink",
    "run_tool",
    "secret_ref",
    "secret_ref_name",
]
