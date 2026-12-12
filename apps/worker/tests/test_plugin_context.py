from __future__ import annotations

import json
import logging

import pytest
from pydantic import BaseModel

from urm_worker.plugins.context import ActionContext, Secret, SecretRef


async def _resolver(ref: SecretRef) -> Secret:
    return Secret(f"resolved:{ref}")


def test_idempotency_key_defaults_to_a_fresh_uuid_per_instance() -> None:
    first = ActionContext(secret_resolver=_resolver)
    second = ActionContext(secret_resolver=_resolver)

    assert first.idempotency_key != second.idempotency_key


@pytest.mark.asyncio
async def test_secret_delegates_to_the_injected_resolver() -> None:
    """У контекста нет собственного источника секретов — только
    резолвер, который передал вызывающий (в бою — `/internal/secrets`)."""
    seen: list[SecretRef] = []

    async def resolver(ref: SecretRef) -> Secret:
        seen.append(ref)
        return Secret("hunter2")

    ctx = ActionContext(secret_resolver=resolver)

    secret = await ctx.secret(SecretRef("bind-password-ref"))

    assert isinstance(secret, Secret)
    assert secret.get_secret_value() == "hunter2"
    assert seen == ["bind-password-ref"]


def test_secret_str_and_repr_never_expose_the_raw_value() -> None:
    secret = Secret("hunter2")

    assert "hunter2" not in str(secret)
    assert "hunter2" not in repr(secret)
    assert "hunter2" not in f"{secret}"


def test_secret_concatenation_raises_instead_of_leaking() -> None:
    secret = Secret("hunter2")

    with pytest.raises(TypeError):
        _ = "prefix=" + secret  # type: ignore[operator]


def test_secret_json_dump_raises_instead_of_leaking() -> None:
    secret = Secret("hunter2")

    with pytest.raises(TypeError):
        json.dumps({"password": secret})


def test_secret_survives_accidental_percent_style_logging_without_leaking(
    caplog: pytest.LogCaptureFixture,
) -> None:
    secret = Secret("hunter2")
    logger = logging.getLogger("urm_worker.plugins.test")

    with caplog.at_level(logging.INFO, logger="urm_worker.plugins.test"):
        logger.info("resolved secret=%s", secret)

    assert "hunter2" not in caplog.text


def test_get_secret_value_reveals_the_raw_value() -> None:
    secret = Secret("hunter2")

    assert secret.get_secret_value() == "hunter2"


def test_secret_ref_field_is_distinguishable_from_a_plain_string_in_json_schema() -> None:
    """UI строит форму по JSON-схеме манифеста — без метки поле
    ``bind_password_ref`` неотличимо в схеме от произвольного текста."""

    class HasSecretRef(BaseModel):
        bind_password_ref: SecretRef
        plain: str

    schema = HasSecretRef.model_json_schema()

    assert schema["properties"]["bind_password_ref"]["format"] == "urm-secret-ref"
    assert "format" not in schema["properties"]["plain"]
