from __future__ import annotations

from pydantic import BaseModel

from urm_worker.plugins.actions import action, action_spec
from urm_worker.plugins.capabilities import Capabilities, DirectoryProvider
from urm_worker.plugins.context import ActionContext
from urm_worker.plugins.manifest import Manifest, PluginManifest

#: Канонический вид ``content_digest`` на проводе: ``sha256:`` и 64 строчные
#: hex-цифры (см. ``identity.is_content_digest``).
_DIGEST_A = "sha256:" + "a" * 64
_DIGEST_B = "sha256:" + "b" * 64


class _ConfigStub(BaseModel):
    pass


class _ProviderA(DirectoryProvider):
    kind = "directory.a"
    config_schema = _ConfigStub

    def capabilities(self) -> Capabilities:
        return Capabilities()


class _ProviderB(DirectoryProvider):
    kind = "directory.b"
    config_schema = _ConfigStub

    def capabilities(self) -> Capabilities:
        return Capabilities()


@action("test.a", inputs=_ConfigStub, outputs=_ConfigStub)
async def _action_a(_ctx: ActionContext, inp: _ConfigStub) -> _ConfigStub:
    return inp


@action("test.b", inputs=_ConfigStub, outputs=_ConfigStub)
async def _action_b(_ctx: ActionContext, inp: _ConfigStub) -> _ConfigStub:
    return inp


def test_manifest_flattens_providers_and_actions_across_plugins() -> None:
    spec_a = action_spec(_action_a)
    spec_b = action_spec(_action_b)
    assert spec_a is not None
    assert spec_b is not None

    manifest = Manifest(
        plugins=(
            PluginManifest(
                package="plugin-a",
                providers=(_ProviderA,),
                actions=(spec_a,),
                content_digest=_DIGEST_A,
            ),
            PluginManifest(
                package="plugin-b",
                providers=(_ProviderB,),
                actions=(spec_b,),
                content_digest=_DIGEST_B,
            ),
        ),
    )

    assert manifest.providers == (_ProviderA, _ProviderB)
    assert manifest.actions == (spec_a, spec_b)


def test_manifest_with_no_plugins_is_empty() -> None:
    manifest = Manifest(plugins=())

    assert manifest.providers == ()
    assert manifest.actions == ()
