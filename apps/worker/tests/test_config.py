from __future__ import annotations

import pytest
from pydantic import ValidationError

from urm_worker.cli import EXIT_BAD_CONFIG, run
from urm_worker.config import (
    WorkerConfig,
    format_config_error,
    load_config,
    split_host_port,
)


def test_defaults_match_contract() -> None:
    config = load_config()

    assert str(config.api_url) == "http://api:8080/"
    assert config.temporal_address == "temporal:7233"
    assert config.temporal_namespace == "default"
    assert config.task_queue == "urm"
    assert config.health_listen == "0.0.0.0:8081"
    assert config.log_level == "info"
    assert config.health_endpoint == ("0.0.0.0", 8081)


def test_reads_environment(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("URM_WORKER_API_URL", "http://127.0.0.1:9000")
    monkeypatch.setenv("URM_WORKER_TEMPORAL_ADDRESS", "temporal.internal:7234")
    monkeypatch.setenv("URM_WORKER_TEMPORAL_NAMESPACE", "urm-prod")
    monkeypatch.setenv("URM_WORKER_TASK_QUEUE", "urm-onboarding")
    monkeypatch.setenv("URM_WORKER_HEALTH_LISTEN", "127.0.0.1:9101")
    monkeypatch.setenv("URM_WORKER_LOG_LEVEL", "debug")

    config = load_config()

    assert str(config.api_url) == "http://127.0.0.1:9000/"
    assert config.temporal_address == "temporal.internal:7234"
    assert config.temporal_namespace == "urm-prod"
    assert config.task_queue == "urm-onboarding"
    assert config.health_endpoint == ("127.0.0.1", 9101)
    assert config.log_level == "debug"


@pytest.mark.parametrize(
    "value",
    ["8081", "127.0.0.1", "127.0.0.1:http", "127.0.0.1:-1", "127.0.0.1:70000", ":8081"],
)
def test_rejects_malformed_listen_address(
    monkeypatch: pytest.MonkeyPatch,
    value: str,
) -> None:
    monkeypatch.setenv("URM_WORKER_HEALTH_LISTEN", value)

    with pytest.raises(ValidationError):
        load_config()


def test_rejects_unknown_log_level(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("URM_WORKER_LOG_LEVEL", "verbose")

    with pytest.raises(ValidationError):
        load_config()


def test_rejects_non_http_api_url(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("URM_WORKER_API_URL", "not-a-url")

    with pytest.raises(ValidationError):
        load_config()


def test_split_host_port_parses_ipv4() -> None:
    assert split_host_port("10.0.0.1:8081") == ("10.0.0.1", 8081)


def test_error_message_names_the_variable() -> None:
    with pytest.raises(ValidationError) as caught:
        WorkerConfig(health_listen="oops")

    message = format_config_error(caught.value)

    assert "URM_WORKER_HEALTH_LISTEN" in message
    assert "host:port" in message


def test_describe_has_no_unexpected_keys() -> None:
    described = load_config().describe()

    assert set(described) == {
        "api_url",
        "temporal_address",
        "temporal_namespace",
        "task_queue",
        "health_listen",
        "log_level",
        "internal_token_configured",
    }


def test_internal_token_defaults_to_none_so_a_missing_token_never_blocks_startup() -> None:
    """Отсутствие токена не должно ронять весь процесс —
    только регистрацию манифеста, которая деградирует отдельно."""
    config = load_config()

    assert config.internal_token is None
    assert config.describe()["internal_token_configured"] == "False"


def test_internal_token_reads_the_unprefixed_shared_env_var(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Без префикса URM_WORKER_ — тот же секрет, что читает apps/api напрямую
    из URM_INTERNAL_WORKER_TOKEN (internal::INTERNAL_WORKER_TOKEN_ENV)."""
    monkeypatch.setenv("URM_INTERNAL_WORKER_TOKEN", "shared-secret-value")

    config = load_config()

    assert config.internal_token == "shared-secret-value"
    assert config.describe()["internal_token_configured"] == "True"
    assert "shared-secret-value" not in str(config.describe())


def test_cli_exits_with_code_two_on_bad_config(
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.setenv("URM_WORKER_TEMPORAL_ADDRESS", "temporal")

    exit_code = run()

    assert exit_code == EXIT_BAD_CONFIG
    assert "URM_WORKER_TEMPORAL_ADDRESS" in capsys.readouterr().err
