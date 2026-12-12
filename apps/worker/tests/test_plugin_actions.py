from __future__ import annotations

import logging

import pytest
from pydantic import BaseModel, ValidationError

from urm_worker.plugins.actions import FormCheckResult, action, action_spec
from urm_worker.plugins.context import (
    ActionContext,
    Secret,
    SecretRef,
    secret_ref,
    secret_ref_name,
)

# Значение, которое резолвер тестов отдаёт на любую ссылку — и которое не
# должно появиться в логах вызова действия.
RESOLVED_VALUE = "very-secret-bind-password-value"


async def _resolver(_ref: SecretRef) -> Secret:
    return Secret(RESOLVED_VALUE)


def _ctx() -> ActionContext:
    return ActionContext(secret_resolver=_resolver)


class GreetIn(BaseModel):
    name: str


class GreetOut(BaseModel):
    message: str


@action(
    "test.greet",
    inputs=GreetIn,
    outputs=GreetOut,
    undo="test.ungreet",
    example_output={"message": "hi"},
)
async def greet(_ctx: ActionContext, inp: GreetIn) -> GreetOut:
    return GreetOut(message=f"hi {inp.name}")


def test_decorator_attaches_a_retrievable_action_spec() -> None:
    spec = action_spec(greet)

    assert spec is not None
    assert spec.name == "test.greet"
    assert spec.inputs is GreetIn
    assert spec.outputs is GreetOut
    assert spec.undo == "test.ungreet"
    assert spec.example_output == {"message": "hi"}


def test_action_spec_is_none_for_an_undecorated_function() -> None:
    def plain(x: int) -> int:
        return x

    assert action_spec(plain) is None


def test_form_check_is_explicit_not_inferred_from_an_action_name() -> None:
    @action("directory.check_available", inputs=GreetIn, outputs=FormCheckResult)
    async def handler(_ctx: ActionContext, _inp: GreetIn) -> FormCheckResult:
        return FormCheckResult(valid=True, issues=[])

    spec = action_spec(handler)
    assert spec is not None
    assert not spec.form_check


@pytest.mark.parametrize("undo", [None, "test.undo"])
def test_form_checks_reject_noncanonical_outputs_or_compensation(undo: str | None) -> None:
    decorate = action("test.check", inputs=GreetIn, outputs=GreetOut, undo=undo, form_check=True)
    with pytest.raises(ValueError, match="FormCheckResult outputs and no undo"):
        decorate(greet)
    if undo is not None:
        compensate = action(
            "test.check", inputs=GreetIn, outputs=FormCheckResult, undo=undo, form_check=True
        )
        with pytest.raises(ValueError, match="FormCheckResult outputs and no undo"):
            compensate(greet)


@pytest.mark.parametrize(
    "result",
    [
        {"valid": True, "issues": []},
        {"valid": False, "issues": [{"input_path": "/name", "reason_code": "occupied"}]},
    ],
)
@pytest.mark.asyncio
async def test_form_check_returns_only_typed_bounded_issues(result: dict[str, object]) -> None:
    @action("test.check", inputs=GreetIn, outputs=FormCheckResult, form_check=True)
    async def handler(_ctx: ActionContext, _inp: GreetIn) -> FormCheckResult:
        return FormCheckResult.model_validate(result)

    spec = action_spec(handler)
    assert spec is not None
    assert spec.form_check
    returned = await spec.invoke(_ctx(), {"name": "candidate"})
    assert returned.model_dump() == result


@pytest.mark.asyncio
async def test_form_check_dry_run_never_invokes_or_claims_availability() -> None:
    @action(
        "test.check",
        inputs=GreetIn,
        outputs=FormCheckResult,
        form_check=True,
        example_output={"valid": True, "issues": []},
    )
    async def handler(_ctx: ActionContext, _inp: GreetIn) -> FormCheckResult:
        raise AssertionError("external check handler must not run")

    spec = action_spec(handler)
    assert spec is not None
    context = _ctx()
    with pytest.raises(ValueError, match="cannot claim availability in dry-run"):
        await spec.invoke(context, {"name": "candidate"}, dry_run=True)


@pytest.mark.parametrize(
    "result",
    [
        {"valid": True, "issues": [{"input_path": "/name", "reason_code": "occupied"}]},
        {"valid": False, "issues": []},
        {"valid": "true", "issues": []},
        {"valid": False, "issues": [{"input_path": "/absent", "reason_code": "occupied"}]},
        {"valid": False, "issues": [{"input_path": "/name", "reason_code": "raw private error"}]},
        {"valid": False, "issues": [{"input_path": "/name", "reason_code": "occupied"}] * 33},
        {"valid": True, "issues": [], "provider_error": "raw private error"},
    ],
)
@pytest.mark.asyncio
async def test_invalid_form_check_output_does_not_echo_provider_data(
    result: dict[str, object],
) -> None:
    @action("test.check", inputs=GreetIn, outputs=FormCheckResult, form_check=True)
    async def handler(_ctx: ActionContext, _inp: GreetIn) -> FormCheckResult:
        # Invalid provider return deliberately crosses the SDK boundary.
        return result  # type: ignore[return-value]

    spec = action_spec(handler)
    assert spec is not None
    context = _ctx()
    with pytest.raises(ValueError, match=r"^form check returned an invalid result$"):
        await spec.invoke(context, {"name": "candidate"})


def test_transport_secret_reference_preserves_its_name() -> None:
    reference = secret_ref("first")

    assert reference == "secret://first"
    assert secret_ref_name(reference) == "first"
    assert secret_ref_name("config-time-bare-name") == "config-time-bare-name"


@pytest.mark.asyncio
async def test_invoke_validates_input_and_runs_the_handler() -> None:
    spec = action_spec(greet)
    assert spec is not None

    result = await spec.invoke(_ctx(), {"name": "мир"})

    assert result == GreetOut(message="hi мир")


@pytest.mark.asyncio
async def test_invoke_rejects_input_missing_a_required_field() -> None:
    spec = action_spec(greet)
    assert spec is not None
    ctx = _ctx()

    with pytest.raises(ValidationError):
        await spec.invoke(ctx, {})


@pytest.mark.asyncio
async def test_invoke_coerces_a_plain_return_value_into_the_outputs_model() -> None:
    @action("test.raw-dict", inputs=GreetIn, outputs=GreetOut)
    async def handler(_ctx: ActionContext, inp: GreetIn) -> GreetOut:
        return {"message": f"raw {inp.name}"}  # type: ignore[return-value]

    spec = action_spec(handler)
    assert spec is not None

    result = await spec.invoke(_ctx(), {"name": "x"})

    assert result == GreetOut(message="raw x")


class ResolveSecretIn(BaseModel):
    username: str
    bind_password_ref: SecretRef


class ResolveSecretOut(BaseModel):
    created: bool


@action("test.resolve-secret", inputs=ResolveSecretIn, outputs=ResolveSecretOut)
async def resolve_secret(ctx: ActionContext, inp: ResolveSecretIn) -> ResolveSecretOut:
    await ctx.secret(inp.bind_password_ref)
    return ResolveSecretOut(created=True)


@pytest.mark.asyncio
async def test_invoking_an_action_that_resolves_a_secret_never_logs_its_value(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """«Значение секрета не появляется в логах вызова
    действия». Резолвер отдаёт ``RESOLVED_VALUE`` — он должен остаться вне
    ``caplog``, тогда как строка вызова из ``ActionSpec.invoke`` (имя действия)
    обязана в нём присутствовать: иначе тест прошёл бы просто потому, что
    ничего не логируется вовсе."""
    spec = action_spec(resolve_secret)
    assert spec is not None
    ctx = _ctx()
    ref = "very-secret-bind-password-ref"

    with caplog.at_level(logging.DEBUG):
        await spec.invoke(ctx, {"username": "jdoe", "bind_password_ref": ref})

    assert RESOLVED_VALUE not in caplog.text
    assert "test.resolve-secret" in caplog.text


def test_action_spec_attached_to_a_non_spec_attribute_raises_type_error() -> None:
    def broken() -> None:
        pass

    broken.__urm_action_spec__ = object()  # type: ignore[attr-defined]

    with pytest.raises(TypeError, match="ActionSpec"):
        action_spec(broken)
