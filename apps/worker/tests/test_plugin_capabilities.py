from __future__ import annotations

import pytest
from pydantic import BaseModel

from urm_worker.plugins.capabilities import Capabilities, DirectoryProvider, Provider


def test_provider_cannot_be_instantiated_directly() -> None:
    with pytest.raises(TypeError, match="abstract"):
        Provider()  # type: ignore[abstract]


def test_directory_provider_requires_a_capabilities_implementation() -> None:
    class ConfigStub(BaseModel):
        pass

    class Incomplete(DirectoryProvider):
        kind = "directory.incomplete"
        config_schema = ConfigStub

    with pytest.raises(TypeError, match="abstract"):
        Incomplete()  # type: ignore[abstract]


def test_a_provider_implementing_capabilities_can_be_instantiated() -> None:
    class ConfigStub(BaseModel):
        pass

    class Complete(DirectoryProvider):
        kind = "directory.complete"
        config_schema = ConfigStub

        def capabilities(self) -> Capabilities:
            return Capabilities(actions=("directory.create_user",))

    provider = Complete()

    assert provider.capabilities().actions == ("directory.create_user",)
    assert provider.kind == "directory.complete"


def test_capabilities_defaults_to_no_actions() -> None:
    assert Capabilities().actions == ()
