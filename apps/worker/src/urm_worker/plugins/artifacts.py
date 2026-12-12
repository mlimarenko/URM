"""Bounded file capture for trusted plugins, not a binary sanitizer or sandbox.

Only exact UTF-8 secret values are rejected. The plugin owns safety of other
encodings, compressed/encrypted contents and format-specific embedded data.
"""

from __future__ import annotations

import errno
import os
import stat
import unicodedata
from collections.abc import Callable, Sequence
from dataclasses import dataclass, field
from pathlib import Path

from urm_worker.run_contract import (
    MAX_TOOL_ARTIFACT_BYTES,
    MAX_TOOL_ARTIFACTS,
    ArtifactUnavailableReason,
)

MAX_ARTIFACT_NAME_CHARS = 160


@dataclass(frozen=True)
class ToolArtifact:
    """A plugin-selected path and a display name, declared before tool execution.

    Relative paths are relative to the tool's ``cwd``. Names never become HTTP
    filenames. Symlinks and non-regular files are not captured.
    """

    name: str = field(repr=False)
    path: Path = field(repr=False)

    def __post_init__(self) -> None:
        if not isinstance(self.path, Path):
            message = "artifact path must be a Path"
            raise TypeError(message)
        try:
            encoded_path = os.fsencode(self.path)
            self.name.encode("utf-8")
        except ValueError:
            message = "artifact path and name must have valid encodings"
            raise ValueError(message) from None
        if b"\0" in encoded_path:
            message = "artifact path must not contain NUL"
            raise ValueError(message)
        if (
            not self.name.strip()
            or len(self.name) > MAX_ARTIFACT_NAME_CHARS
            or self.name in {".", ".."}
            or any(unicodedata.category(c) == "Cc" or c in "/\\" for c in self.name)
        ):
            message = "artifact name must be a display name of 1..160 characters"
            raise ValueError(message)


@dataclass(frozen=True)
class ArtifactRecord:
    """Private in-memory capture; repr never exposes names, paths or bytes."""

    name: str = field(repr=False)
    content: bytes | None = field(default=None, repr=False)
    reason: ArtifactUnavailableReason | None = None


def prepare_artifacts(
    artifacts: Sequence[ToolArtifact], cwd: Path | None
) -> tuple[ToolArtifact, ...]:
    if len(artifacts) > MAX_TOOL_ARTIFACTS:
        message = "at most 4 artifacts per invocation"
        raise ValueError(message)
    base = (cwd or Path.cwd()).absolute()
    return tuple(ToolArtifact(name=a.name, path=base / a.path) for a in artifacts)


def safe_artifact(record: ArtifactRecord, secrets: Sequence[str]) -> ArtifactRecord:
    """Reject, never redact, binary contents: changing bytes would corrupt a file."""
    if any(value and value in record.name for value in secrets):
        return ArtifactRecord(name="Артефакт", reason="sensitive_content")
    if record.content is not None and any(
        value and value.encode("utf-8") in record.content for value in secrets
    ):
        return ArtifactRecord(name=record.name, reason="sensitive_content")
    return record


def unavailable_artifacts(
    artifacts: Sequence[ToolArtifact],
    sensitive_values: Callable[[], Sequence[str]] | None,
    *,
    reason: ArtifactUnavailableReason = "not_captured",
) -> tuple[ArtifactRecord, ...]:
    return safe_artifacts(
        [ArtifactRecord(name=a.name, reason=reason) for a in artifacts], sensitive_values
    )


def capture_artifacts(
    artifacts: Sequence[ToolArtifact],
    sensitive_values: Callable[[], Sequence[str]] | None,
) -> tuple[ArtifactRecord, ...]:
    """Runs off the event loop. I/O failures cannot turn a tool effect into a retry."""
    return safe_artifacts([_read_artifact(a) for a in artifacts], sensitive_values)


def safe_artifacts(
    records: Sequence[ArtifactRecord],
    sensitive_values: Callable[[], Sequence[str]] | None,
) -> tuple[ArtifactRecord, ...]:
    try:
        secrets = tuple(sensitive_values()) if sensitive_values else ()
        return tuple(safe_artifact(record, secrets) for record in records)
    except Exception:
        # A failed safety check is not permission to publish bytes or names.
        return tuple(ArtifactRecord(name="Артефакт", reason="not_captured") for _ in records)


def _read_artifact(artifact: ToolArtifact) -> ArtifactRecord:
    def unavailable(reason: ArtifactUnavailableReason) -> ArtifactRecord:
        return ArtifactRecord(name=artifact.name, reason=reason)

    try:
        fd = os.open(artifact.path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
        try:
            info = os.fstat(fd)
            if not stat.S_ISREG(info.st_mode):
                return unavailable("not_regular")
            if info.st_size > MAX_TOOL_ARTIFACT_BYTES:
                return unavailable("too_large")
            with os.fdopen(fd, "rb", closefd=False) as file:
                content = file.read(MAX_TOOL_ARTIFACT_BYTES + 1)
            if len(content) > MAX_TOOL_ARTIFACT_BYTES:
                return unavailable("too_large")
        finally:
            os.close(fd)
    except FileNotFoundError:
        return unavailable("not_found")
    except OSError as error:
        return unavailable("not_regular" if error.errno == errno.ELOOP else "read_failed")
    return ArtifactRecord(name=artifact.name, content=content)
