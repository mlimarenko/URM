"""Synthetic test pins and actual installed-package expectations, never production backfill."""

from __future__ import annotations

from collections.abc import Callable

from urm_worker.graph import (
    ActionNode,
    CatalogFormDefinition,
    FormNode,
    Graph,
    InlineFormDefinition,
)
from urm_worker.plugins import ActionSpec
from urm_worker.plugins.loader import load_manifest
from urm_worker.plugins.manifest import PluginManifest
from urm_worker.template_contract import (
    ActionExecutable,
    ActionPin,
    InlineFormOrigin,
    PinnedExecutionManifest,
    SubflowPin,
)

TEST_PACKAGE = "tests"
TEST_CONTENT_DIGEST = "sha256:" + "a" * 64
EMPTY_LAUNCH_FORM = {
    "type": "object",
    "title": "Launch",
    "properties": {},
    "required": [],
    "additionalProperties": False,
}
EMPTY_OUTPUTS_FORM = {
    "type": "object",
    "title": "Outputs",
    "properties": {},
    "required": [],
    "additionalProperties": False,
}
TEST_TEMPLATE_ID = "00000000-0000-4000-8000-000000000001"


def command_pin(name: str) -> ActionPin:
    """Explicit synthetic pin for tests that replace the executable handler."""
    return ActionPin(
        name=name,
        package=TEST_PACKAGE,
        content_digest=TEST_CONTENT_DIGEST,
        inputs_schema={},
        outputs_schema={},
        form_check=False,
        undo=None,
    )


def _executable(
    spec: ActionSpec, *, package: str = TEST_PACKAGE, digest: str = TEST_CONTENT_DIGEST
) -> ActionExecutable:
    return ActionExecutable(
        name=spec.name,
        package=package,
        content_digest=digest,
        inputs_schema=spec.inputs.model_json_schema(),
        outputs_schema=spec.outputs.model_json_schema(),
        form_check=spec.form_check,
    )


def _pin(spec: ActionSpec, resolve: Callable[[str], ActionSpec]) -> ActionPin:
    undo = _executable(resolve(spec.undo)) if spec.undo is not None else None
    return ActionPin(**_executable(spec).model_dump(), undo=undo)


def pin_for_spec(spec: ActionSpec) -> ActionPin:
    def resolve(name: str) -> ActionSpec:
        return (
            spec
            if name == spec.name
            else ActionSpec(
                name=name,
                inputs=spec.inputs,
                outputs=spec.outputs,
                handler=spec.handler,
            )
        )

    return _pin(spec, resolve)


def manifest_from_test_specs(
    graph: Graph, resolve: Callable[[str], ActionSpec]
) -> PinnedExecutionManifest:
    _require_inline_forms(graph)
    names = sorted(
        {node.action for node in graph.nodes if isinstance(node, ActionNode)}
        | {
            check.action
            for node in graph.nodes
            if isinstance(node, FormNode)
            for check in node.checks
        }
    )
    return PinnedExecutionManifest(
        launch_form_origin=InlineFormOrigin(kind="inline"),
        late_form_origins={
            node.id: InlineFormOrigin(kind="inline")
            for node in graph.nodes
            if isinstance(node, FormNode)
        },
        actions=[_pin(resolve(name), resolve) for name in names],
        late_forms={
            node.id: node.form.schema_
            for node in graph.nodes
            if isinstance(node, FormNode) and isinstance(node.form, InlineFormDefinition)
        },
        launch_form=graph.launch_form.schema_
        if isinstance(graph.launch_form, InlineFormDefinition)
        else EMPTY_LAUNCH_FORM,
        subflows={},
    )


def _registered_executable(plugin: PluginManifest, name: str) -> ActionExecutable:
    spec = next(spec for spec in plugin.actions if spec.name == name)
    return _executable(spec, package=plugin.package, digest=plugin.content_digest)


def manifest_from_registered(graph: Graph) -> PinnedExecutionManifest:
    _require_inline_forms(graph)
    plugins = {spec.name: plugin for plugin in load_manifest().plugins for spec in plugin.actions}
    pins = []
    for name in sorted(
        {node.action for node in graph.nodes if isinstance(node, ActionNode)}
        | {
            check.action
            for node in graph.nodes
            if isinstance(node, FormNode)
            for check in node.checks
        }
    ):
        plugin = plugins[name]
        spec = next(spec for spec in plugin.actions if spec.name == name)
        undo = _registered_executable(plugins[spec.undo], spec.undo) if spec.undo else None
        pins.append(ActionPin(**_registered_executable(plugin, name).model_dump(), undo=undo))
    return PinnedExecutionManifest(
        launch_form_origin=InlineFormOrigin(kind="inline"),
        late_form_origins={
            node.id: InlineFormOrigin(kind="inline")
            for node in graph.nodes
            if isinstance(node, FormNode)
        },
        actions=pins,
        late_forms={
            node.id: node.form.schema_
            for node in graph.nodes
            if isinstance(node, FormNode) and isinstance(node.form, InlineFormDefinition)
        },
        launch_form=graph.launch_form.schema_
        if isinstance(graph.launch_form, InlineFormDefinition)
        else EMPTY_LAUNCH_FORM,
        subflows={},
    )


def subflow_pin(
    child_graph: Graph,
    child_manifest: PinnedExecutionManifest,
    *,
    template_name: str,
    template_revision: int = 1,
    template_id: str = TEST_TEMPLATE_ID,
) -> SubflowPin:
    """Explicit frozen child pin for tests; no catalog lookup and no backfill."""
    return SubflowPin(
        template_id=template_id,
        template_name=template_name,
        template_revision=template_revision,
        body=child_graph,
        execution_manifest=child_manifest,
        inputs_schema=child_manifest.launch_form,
        outputs_schema=child_graph.outputs_schema or EMPTY_OUTPUTS_FORM,
    )


def _require_inline_forms(graph: Graph) -> None:
    if isinstance(graph.launch_form, CatalogFormDefinition) or any(
        isinstance(node, FormNode) and isinstance(node.form, CatalogFormDefinition)
        for node in graph.nodes
    ):
        raise ValueError("Catalog fixtures require explicit frozen schemas and genuine revisions")
